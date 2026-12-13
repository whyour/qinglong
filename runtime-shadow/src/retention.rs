//! Manual storage retention. Keep the watermarks and the history they
//! describe in one SQLite transaction. Never expand a user-supplied path.
use super::*;
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use std::{fs, io, sync::Arc, time::Duration};

const INSTANCES:&str="status != 0 AND id NOT IN
 (SELECT instance_id FROM CronTriggers WHERE instance_id IS NOT NULL AND
 (exit_pending=1 OR state IN ('queued','running') OR finished_at IS NULL OR observed_at>=?1 OR finished_at>=?1))
 AND (finished_at<?1/1000 OR (finished_at IS NULL AND started_at<?1/1000))";
const TRIGGERS:&str="state NOT IN ('queued','running') AND exit_pending IS NOT 1 AND finished_at IS NOT NULL AND observed_at<?1 AND finished_at<?1
 AND NOT EXISTS (SELECT 1 FROM RunningInstances i WHERE i.id=CronTriggers.instance_id AND i.status=0)";
const DAYS: [&str; 2] = ["runningInstanceRetentionDays", "cronStatRetentionDays"];
struct Policy {
    history: u32,
    stats: u32,
    caches: Vec<&'static str>,
    compact: bool,
}

impl Policy {
    fn parse(body: &Value, action: &str) -> Result<Self, Response> {
        let bad = |key: &str, s: &str| invalid("body", key, format!("\"{key}\" {s}"));
        if !body.is_object() {
            return Err(invalid(
                "body",
                "",
                "\"value\" must be of type object".into(),
            ));
        }
        let days = |k: &str| -> Result<u32, Response> {
            let v = body.get(k).ok_or_else(|| bad(k, "is required"))?;
            let n = v
                .as_f64()
                .or_else(|| v.as_str()?.trim().parse::<f64>().ok())
                .filter(|n| n.is_finite())
                .ok_or_else(|| bad(k, "must be a number"))?;
            if n.fract() != 0. {
                return Err(bad(k, "must be an integer"));
            }
            if n < 0. {
                return Err(bad(k, "must be greater than or equal to 0"));
            }
            if n > 3650. {
                return Err(bad(k, "must be less than or equal to 3650"));
            }
            Ok(n as u32)
        };
        let mut p = Self {
            history: days(DAYS[0])?,
            stats: days(DAYS[1])?,
            caches: vec![],
            compact: false,
        };
        let mut keys = DAYS.to_vec();
        if action != "config" {
            let k = "dependenceCacheTypes";
            keys.extend([k, "compactDatabase"]);
            if let Some(list) = body.get(k) {
                for (i, v) in list
                    .as_array()
                    .ok_or_else(|| bad(k, "must be an array"))?
                    .iter()
                    .enumerate()
                {
                    let kind = match v.as_str() {
                        Some("node") => "node",
                        Some("python3") => "python3",
                        _ => {
                            return Err(invalid(
                                "body",
                                &format!("{k}.{i}"),
                                format!("\"{k}[{i}]\" must be one of [node, python3]"),
                            ));
                        }
                    };
                    if p.caches.contains(&kind) {
                        return Err(invalid(
                            "body",
                            &format!("{k}.{i}"),
                            format!("\"{k}[{i}]\" contains a duplicate value"),
                        ));
                    }
                    p.caches.push(kind)
                }
            }
            p.compact = match body.get("compactDatabase") {
                None => false,
                Some(Value::Bool(v)) => *v,
                Some(Value::String(s)) if s.eq_ignore_ascii_case("true") => true,
                Some(Value::String(s)) if s.eq_ignore_ascii_case("false") => false,
                _ => return Err(bad("compactDatabase", "must be a boolean")),
            };
            if action == "cleanup" {
                keys.push("confirmation");
                match body.get("confirmation") {
                    None => return Err(bad("confirmation", "is required")),
                    Some(v) if v == "CLEAN" => (),
                    _ => return Err(bad("confirmation", "must be [CLEAN]")),
                }
            }
        }
        unknown(body, "body", &keys)?;
        Ok(p)
    }
    fn json(&self) -> Value {
        json!({(DAYS[0]):self.history,(DAYS[1]):self.stats})
    }
}

// Open every level relative to a pinned descriptor. Refuse substituted cache
// roots, skip symlinks inside a cache, and never delete their destinations.
fn size(parent: &Directory, depth: usize) -> io::Result<u64> {
    if depth > 256 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut total = 0;
    for entry in fs::read_dir(parent.path())? {
        let entry = entry?;
        let meta = fs::symlink_metadata(entry.path())?;
        if meta.is_dir() {
            total += size(&Directory::open(&entry.path(), Path::new(""))?, depth + 1)?;
        } else if meta.is_file() {
            total += meta.len()
        }
    }
    Ok(total)
}

struct Cache {
    directory: Option<Directory>,
    sizes: Vec<Value>,
    total: u64,
}

impl Cache {
    fn measure(root: &Path, keys: &[&str]) -> io::Result<Self> {
        let mut cache = Self {
            directory: None,
            sizes: vec![],
            total: 0,
        };
        if keys.is_empty() {
            return Ok(cache);
        }
        cache.directory = match Directory::open(&root.join("dep_cache"), Path::new("")) {
            Ok(d) => Some(d),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        for key in keys {
            let bytes = if let Some(dir) = &cache.directory {
                match Directory::open(&dir.path().join(key), Path::new("")) {
                    Ok(inner) => size(&inner, 0)?,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
                    Err(e) => return Err(e),
                }
            } else {
                0
            };
            cache.sizes.push(json!({"type":key,"bytes":bytes}));
            cache.total += bytes;
        }
        Ok(cache)
    }
    fn clear(&self, keys: &[&str]) -> io::Result<()> {
        if let Some(dir) = &self.directory {
            for key in keys {
                if let Err(e) = fs::remove_dir_all(dir.path().join(key))
                    && e.kind() != io::ErrorKind::NotFound
                {
                    return Err(e);
                }
            }
        }
        Ok(())
    }
}

struct Cutoffs {
    history: i64,
    first: String,
}

impl Cutoffs {
    fn new(db: &Connection, p: &Policy) -> rusqlite::Result<Self> {
        // Match dayjs's local calendar subtraction, including DST boundaries.
        db.query_row(
            "SELECT unixepoch('now','localtime',?1,'utc')*1000,date('now','localtime',?2)",
            params![format!("-{} days", p.history), format!("-{} days", p.stats)],
            |r| {
                Ok(Self {
                    history: r.get(0)?,
                    first: r.get(1)?,
                })
            },
        )
    }
    fn preview(&self, db: &Connection, p: &Policy, cache: &Cache) -> rusqlite::Result<Value> {
        let count = |table: &str, condition: &str| -> rusqlite::Result<i64> {
            if p.history == 0 {
                return Ok(0);
            }
            db.query_row(
                &format!("SELECT count(*) FROM {table} WHERE {condition}"),
                [self.history],
                |r| r.get(0),
            )
        };
        let stats: i64 = if p.stats > 0 {
            db.query_row(
                "SELECT count(*) FROM CrontabStats WHERE date<?1",
                [&self.first],
                |r| r.get(0),
            )?
        } else {
            0
        };
        Ok(json!({
            "policy":p.json(),
            "runningInstances":count("RunningInstances",INSTANCES)?,
            "triggers":count("CronTriggers",TRIGGERS)?,
            "cronStats":stats,
            "dependenceCaches":cache.sizes,
            "dependenceCacheBytes":cache.total,
            "compactDatabase":p.compact
        }))
    }
    fn prune(
        &self,
        tx: &rusqlite::Transaction,
        p: &Policy,
    ) -> rusqlite::Result<(usize, usize, usize)> {
        let mut runs = 0;
        let mut stats = 0;
        let mut triggers = 0;
        if p.history > 0 {
            runs = tx.execute(
                &format!("DELETE FROM RunningInstances WHERE {INSTANCES}"),
                [self.history],
            )?;
        }
        if p.stats > 0 {
            stats = tx.execute("DELETE FROM CrontabStats WHERE date<?1", [&self.first])?;
            tx.execute(
                "INSERT INTO CronStatRetention(id,first_day) VALUES(1,?1)
 ON CONFLICT(id) DO UPDATE SET first_day=MAX(first_day,excluded.first_day)",
                [&self.first],
            )?;
            tx.execute("DELETE FROM CronPrunedUnknownRuns WHERE last_possible_day < (SELECT first_day FROM CronStatRetention WHERE id=1)",[])?;
        }
        if p.history > 0 {
            tx.execute(
                "INSERT INTO CronHistoryRetention(id,cutoff) VALUES(1,?1)
 ON CONFLICT(id) DO UPDATE SET cutoff=MAX(cutoff,excluded.cutoff)",
                [self.history],
            )?;
            tx.execute(&format!("INSERT OR IGNORE INTO CronPrunedUnknownRuns(trigger_id,cron_id,source,started_at,last_possible_day)
 SELECT id,cron_id,source,started_at,date(finished_at/1000,'unixepoch','localtime') FROM CronTriggers
 WHERE {TRIGGERS} AND state='unknown' AND reason='restart' AND counted=0 AND owner IS NOT NULL
 AND started_at IS NOT NULL AND EXISTS (SELECT 1 FROM Crontabs WHERE id=CronTriggers.cron_id)
 AND NOT EXISTS (SELECT 1 FROM CronLegacyExitBookings WHERE trigger_id=CronTriggers.id)
 AND NOT EXISTS (SELECT 1 FROM CronStatRetention WHERE first_day>date(finished_at/1000,'unixepoch','localtime'))"),[self.history])?;
            triggers = tx.execute(
                &format!("DELETE FROM CronTriggers WHERE {TRIGGERS}"),
                [self.history],
            )?;
        }
        if p.history > 0 || p.stats > 0 {
            tx.execute("DELETE FROM CronLegacyExitBookings WHERE day < (SELECT first_day FROM CronStatRetention WHERE id=1)
 AND NOT EXISTS (SELECT 1 FROM CronTriggers WHERE id=CronLegacyExitBookings.trigger_id)
 AND ((bound=1 AND EXISTS (SELECT 1 FROM SchemaMigrations WHERE id='preserve-pruned-bound-exits-v1'))
 OR (bound=0 AND NOT EXISTS (SELECT 1 FROM Crontabs WHERE id=CronLegacyExitBookings.cron_id)))",[])?;
        }
        Ok((runs, stats, triggers))
    }
}

// Until the scheduler's receipt settlement transaction is native, leave both
// the evidence and all visible history untouched when a replay may be due.
fn replay_required(db: &Path) -> io::Result<bool> {
    for entry in fs::read_dir(db)? {
        if entry?
            .file_name()
            .as_encoded_bytes()
            .starts_with(b".pending.")
        {
            return Ok(true);
        }
    }
    let exits = db.join("cron-exits");
    match fs::symlink_metadata(&exits) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
        Ok(meta) if !meta.is_dir() => return Ok(true),
        _ => (),
    }
    for entry in fs::read_dir(exits)? {
        let entry = entry?;
        if entry.file_name() != ".reclaim"
            || !entry.file_type()?.is_dir()
            || fs::read_dir(entry.path())?.next().is_some()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn configure(tx: &rusqlite::Transaction, p: &Policy) -> rusqlite::Result<Value> {
    let (id, raw): (i64, Option<String>) = tx.query_row(
        "SELECT id,info FROM Auths WHERE type='systemConfig' LIMIT 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut info: Value = serde_json::from_str(raw.as_deref().unwrap_or("{}"))
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    if info.is_null() {
        info = json!({})
    }
    let patch = p.json();
    info.as_object_mut()
        .ok_or(rusqlite::Error::InvalidQuery)?
        .extend(patch.as_object().unwrap().clone());
    tx.execute(
        "UPDATE Auths SET info=?1,updatedAt=strftime('%Y-%m-%d %H:%M:%f +00:00','now') WHERE id=?2",
        params![info.to_string(), id],
    )?;
    Ok(patch)
}

fn execute(path: &Path, writer: Writer, action: &str, p: Policy) -> Reply {
    let dbdir = path.parent().ok_or_else(failure)?;
    let root = dbdir.parent().ok_or_else(failure)?;
    let cache = Cache::measure(root, &p.caches).map_err(|_| failure())?;
    let preview = action == "preview";
    let mut db = if preview {
        crate::open(path)
    } else {
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
    }
    .map_err(|_| failure())?;
    db.busy_timeout(Duration::from_secs(2))
        .map_err(|_| failure())?;
    if !preview {
        db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=EXTRA;")
            .map_err(|_| failure())?;
    }
    let cutoffs = Cutoffs::new(&db, &p).map_err(|_| failure())?;
    let tx = db
        .transaction_with_behavior(if preview {
            TransactionBehavior::Deferred
        } else {
            TransactionBehavior::Immediate
        })
        .map_err(|_| failure())?;
    if !writer.active(path).map_err(|_| failure())? {
        return Err(super::super::denied("invalid_token"));
    }
    let data = match action {
        "config" => {
            let data = configure(&tx, &p).map_err(|_| failure())?;
            tx.commit().map_err(|_| failure())?;
            data
        }
        "preview" => cutoffs.preview(&tx, &p, &cache).map_err(|_| failure())?,
        "cleanup" => {
            let check_exits = || -> Result<(), Response> {
                if (p.history > 0 || p.stats > 0)
                    && replay_required(dbdir).map_err(|_| failure())?
                {
                    return Err(message(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "Pending scheduler exit settlement",
                    ));
                }
                Ok(())
            };
            check_exits()?;
            let (runs, stats, triggers) = cutoffs.prune(&tx, &p).map_err(|_| failure())?;
            // Filesystem writers can publish while SQLite is pruning a large table.
            check_exits()?;
            tx.commit().map_err(|_| failure())?;
            cache.clear(&p.caches).map_err(|_| failure())?;
            let compact = p.compact && (runs + stats + triggers) > 0;
            if compact {
                db.execute_batch("VACUUM").map_err(|_| failure())?
            }
            json!({
                "deleted":{
                    "runningInstances":runs,"cronStats":stats,"triggers":triggers,
                    "dependenceCaches":cache.sizes,"dependenceCacheBytes":cache.total
                },
                "compactedDatabase":compact
            })
        }
        _ => return Err(failure()),
    };
    Ok(PanelJson(json!({"code":200,"data":data})))
}

#[derive(Clone)]
struct Maintenance(Arc<tokio::sync::Semaphore>);
async fn handle(
    State(db): State<Database>,
    Extension(gate): Extension<Maintenance>,
    Extension(writer): Extension<Writer>,
    Extension(input): Extension<Input>,
    uri: Uri,
) -> Reply {
    let action = uri.path().rsplit('/').next().unwrap_or_default().to_owned();
    let policy = Policy::parse(&input.0, &action)?;
    let permit = gate
        .0
        .try_acquire_owned()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        execute(&db.path, writer, &action, policy)
    })
    .await
    .map_err(|_| failure())?
}

pub(super) fn routes() -> Router<Database> {
    let mut router = Router::new();
    for base in [
        "/api/system/storage-retention",
        "/open/system/storage-retention",
    ] {
        router = router
            .route(&format!("{base}/config"), put(handle))
            .route(&format!("{base}/preview"), post(handle))
            .route(&format!("{base}/cleanup"), post(handle));
    }
    router.layer(Extension(Maintenance(Arc::new(
        tokio::sync::Semaphore::new(1),
    ))))
}

#[test]
fn policy_limits() {
    let mut input = json!({"runningInstanceRetentionDays":0,"cronStatRetentionDays":3650,"confirmation":"CLEAN"});
    assert!(Policy::parse(&input, "cleanup").is_ok());
    input["confirmation"] = json!("clean");
    assert!(Policy::parse(&input, "cleanup").is_err());
    input["confirmation"] = json!("CLEAN");
    input["dependenceCacheTypes"] = json!(["node", "node"]);
    assert!(Policy::parse(&input, "cleanup").is_err());
}
