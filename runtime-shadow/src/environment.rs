//! SQLite compatibility for back/services/env.ts. Preserve the projection,
//! ordering and positions used by existing tasks and the drag-and-drop UI.
#[path = "env_input.rs"]
mod input;
#[path = "env_preload.rs"]
mod preload;

use super::{
    Database, Extension, PanelJson, Reply, Request, Response, State, StatusCode, Uri, Value,
    Writer, failure, files, home, json, message, query,
};
use crate::record;
use axum::response::IntoResponse;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use std::{path::Path, time::Duration};
use tokio::sync::Semaphore;

const COLUMNS: &str =
    "id,value,timestamp,status,position,name,remarks,isPinned,labels,createdAt,updatedAt";
const ORDER: &str = "COALESCE(isPinned,0) DESC,position DESC,createdAt ASC";
const INITIAL: i64 = 4_500_000_000_000_000;
const STEP: i64 = 10_000_000_000;
const MAX: i64 = 9_000_000_000_000_000;
const MIN: i64 = 100;
static WRITER: Semaphore = Semaphore::const_new(1);
static IMPORTS: Semaphore = Semaphore::const_new(1);
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct Entry {
    name: String,
    value: String,
    remarks: String,
    labels: Vec<String>,
}
enum Batch {
    Delete,
    Pin,
    Unpin,
    Enable,
    Disable,
    Rename(String),
}
enum Action {
    Create(Vec<Entry>),
    Update {
        id: f64,
        name: String,
        value: String,
        remarks: Option<String>,
        labels: Option<Vec<String>>,
    },
    Move(f64, f64, usize),
    Batch(Vec<f64>, Batch),
    Labels(Vec<f64>, Vec<String>, bool),
}

fn valid_name(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

// Keep this list aligned with back/shared/taskEnvName.ts. Legacy rows can
// still be inspected, disabled and removed. They never enter a task file.
fn allowed(name: &str) -> bool {
    if !valid_name(name) {
        return false;
    }
    let upper = name.to_ascii_uppercase();
    if upper.starts_with("QL") {
        return matches!(
            upper.as_str(),
            "QL_URL" | "QL_ACCESS_TOKEN" | "QL_CLIENT_ID" | "QL_CLIENT_SECRET"
        );
    }
    ![
        "BASH_",
        "FILE_",
        "DIR_",
        "LD_",
        "DYLD_",
        "PYTHON",
        "GIT_CONFIG_",
    ]
    .iter()
    .any(|prefix| upper.starts_with(prefix))
        && !matches!(
            upper.as_str(),
            "TASK_BEFORE"
                | "TASK_AFTER"
                | "WORK_DIR"
                | "TASK_SHELL_PARAMS"
                | "SCRIPT_PARAMS"
                | "WHICH_PROGRAM"
                | "ISJSORPYTHONFILE"
                | "EXPORTED_VARIABLES"
                | "FOUND_DOUBLE_DASH"
                | "LOG_DIR"
                | "LOG_PATH"
                | "ID"
                | "BEGIN_TIMESTAMP"
                | "TIME_FORMAT"
                | "MTIME_FORMAT"
                | "IS_MACOS"
                | "RANDOMDELAY"
                | "RANDOMDELAYFILEEXTENSIONS"
                | "RANDOMDELAYIGNOREDMINUTES"
                | "COMMAND_TIMEOUT_TIME"
                | "SET_U_ON"
                | "_TASK_EXIT_CODE"
                | "PATH"
                | "HOME"
                | "SHELL"
                | "ENV"
                | "BASH_ENV"
                | "BASHOPTS"
                | "SHELLOPTS"
                | "IFS"
                | "CDPATH"
                | "GLOBIGNORE"
                | "PROMPT_COMMAND"
                | "PS4"
                | "NODE_OPTIONS"
                | "NODE_PATH"
                | "PERL5OPT"
                | "PERL5DB"
                | "PERL5LIB"
                | "PERLLIB"
                | "PREV_NODE_OPTIONS"
                | "PREV_NODE_PATH"
                | "PREV_PYTHONPATH"
                | "GIT_SSH"
                | "GIT_SSH_COMMAND"
                | "GIT_ASKPASS"
                | "GIT_EXEC_PATH"
                | "GIT_TEMPLATE_DIR"
                | "SSH_ASKPASS"
        )
}

fn reserved(en: bool) -> Response {
    message(
        StatusCode::BAD_REQUEST,
        if en {
            "Environment variable name is reserved or invalid"
        } else {
            "环境变量名称不可使用"
        },
    )
}

pub(in crate::panel) fn encode_uri(value: &str) -> String {
    // encodeURI leaves reserved punctuation intact, unlike form encoding.
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b";,/?:@&=+$-_.!~*'()#".contains(&b) {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            write!(out, "%{b:02X}").unwrap();
        }
    }
    out
}

fn ordered(
    db: &Connection,
    search: Option<&str>,
    positions_only: bool,
) -> rusqlite::Result<Vec<Value>> {
    let fields = if positions_only {
        "id,position"
    } else {
        COLUMNS
    };
    let mut sql = format!("SELECT {fields} FROM Envs");
    let mut args = Vec::new();
    if let Some(text) = search.filter(|s| !s.is_empty()) {
        sql.push_str(" WHERE name LIKE ?1 OR value LIKE ?1 OR remarks LIKE ?1 OR name LIKE ?2 OR value LIKE ?2 OR remarks LIKE ?2");
        args.push(format!("%{text}%"));
        args.push(format!("%{}%", encode_uri(text)));
    }
    sql.push_str(" ORDER BY ");
    sql.push_str(ORDER);
    db.prepare(&sql)?
        .query_map(rusqlite::params_from_iter(args), record)?
        .collect()
}

fn get(db: &Connection, id: f64) -> rusqlite::Result<Value> {
    db.query_row(
        &format!("SELECT {COLUMNS} FROM Envs WHERE id=?1"),
        [id],
        record,
    )
}

pub(super) async fn read(State(db): State<Database>, uri: Uri) -> Reply {
    let segment = uri.path().split_once("/envs/").map(|(_, v)| v);
    let id = segment.map(input::id).transpose()?;
    let args = query(&uri);
    db.read(move |db| {
        if let Some(id) = id {
            return Ok(json!({"code":200,"data":get(&db,id)?}));
        }
        let mut rows = ordered(&db, args["searchValue"].as_str(), false)?;
        for row in &mut rows {
            row["securityBlocked"] = json!(!row["name"].as_str().is_some_and(allowed));
        }
        Ok(json!({"code":200,"data":rows}))
    })
    .await
    .map_err(IntoResponse::into_response)
}

pub(super) async fn upload(
    State(db): State<Database>,
    Extension(en): Extension<bool>,
    Extension(writer): Extension<Writer>,
    req: Request,
) -> Reply {
    let _permit = IMPORTS
        .try_acquire()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
    dispatch(db, input::upload(req, en).await?, en, writer).await
}

pub(super) async fn write(
    State(db): State<Database>,
    Extension(en): Extension<bool>,
    Extension(writer): Extension<Writer>,
    req: Request,
) -> Reply {
    dispatch(db, input::change(req, en)?, en, writer).await
}

async fn dispatch(db: Database, action: Action, en: bool, writer: Writer) -> Reply {
    let wait = crate::timing::start(crate::timing::WriterSlot);
    let permit = WRITER.acquire().await.map_err(|_| failure())?;
    drop(wait);
    let trace = crate::timing::current();
    let queued = crate::timing::start(crate::timing::WriterStart);
    let outcome = tokio::task::spawn_blocking(move || {
        drop(queued);
        let _permit = permit;
        crate::timing::blocking(trace, || {
            let _writer = crate::timing::start(crate::timing::Writer);
            run(&db.path, action, writer)
        })
    })
    .await
    .map_err(|_| failure())?;
    match outcome {
        Err(err) if err.is::<Revoked>() => Err(super::super::denied("invalid_token")),
        Ok(Some(data)) => Ok(PanelJson(json!({"code":200,"data":data}))),
        Ok(None) => Ok(PanelJson(json!({"code":200}))),
        Err(err) if err.is::<Reserved>() => Err(reserved(en)),
        Err(err) if matches!(err.downcast_ref::<rusqlite::Error>(),Some(rusqlite::Error::SqliteFailure(e,_)) if e.extended_code==rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE) => {
            Err(message(
                StatusCode::CONFLICT,
                if en {
                    "Resource already exists; check for duplicate names or values"
                } else {
                    "资源已存在，请检查重复的名称或值"
                },
            ))
        }
        Err(_) => Err(failure()),
    }
}

#[derive(Debug)]
struct Reserved;
impl std::fmt::Display for Reserved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("reserved task variable")
    }
}
impl std::error::Error for Reserved {}

pub(in crate::panel) fn timestamp(db: &Connection) -> rusqlite::Result<String> {
    // Date.toString() uses the panel's local time, unlike Sequelize timestamps.
    let (local, seconds): (String, i64) = db.query_row(
        "SELECT datetime('now','localtime'),unixepoch('now','localtime')-unixepoch('now')",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let date = chrono::NaiveDateTime::parse_from_str(&local, "%Y-%m-%d %H:%M:%S")
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    let zone = match seconds {
        0 => "Coordinated Universal Time".into(),
        28800 => "China Standard Time".into(),
        _ => std::env::var("TZ").unwrap_or_else(|_| "Local Time".into()),
    };
    Ok(format!(
        "{} GMT{}{:02}{:02} ({zone})",
        date.format("%a %b %d %Y %H:%M:%S"),
        if seconds < 0 { '-' } else { '+' },
        seconds.abs() / 3600,
        (seconds.abs() / 60) % 60
    ))
}

fn position(v: &Value) -> i64 {
    v["position"]
        .as_i64()
        .unwrap_or_else(|| v["position"].as_f64().unwrap_or_default() as i64)
}

fn rebalance(db: &Connection, pos: i64, edge: i64) -> Result<()> {
    if !(MIN..=MAX).contains(&pos) || pos.abs_diff(edge) < MIN as u64 {
        let mut stmt=db.prepare("UPDATE Envs SET position=?1,updatedAt=strftime('%Y-%m-%d %H:%M:%f +00:00','now') WHERE id=?2")?;
        for (index, row) in ordered(db, None, true)?.iter().enumerate() {
            stmt.execute(params![
                INITIAL - STEP * (index as i64 + 1),
                row["id"].as_i64()
            ])?;
        }
    }
    Ok(())
}

fn create(db: &Connection, rows: Vec<Entry>) -> Result<Value> {
    let mut position=db.query_row(
        "SELECT CAST(position AS INTEGER) FROM Envs ORDER BY COALESCE(isPinned,0) ASC, position ASC LIMIT 1",
        [],|r|r.get::<_,Option<i64>>(0)).optional()?.flatten().unwrap_or(INITIAL);
    let mut docs = Vec::new();
    let time = timestamp(db)?;
    let mut insert=db.prepare("INSERT INTO Envs(value,timestamp,status,position,name,remarks,isPinned,labels,createdAt,updatedAt)
        VALUES(?1,?2,0,?3,?4,?5,0,?6,strftime('%Y-%m-%d %H:%M:%f +00:00','now'),strftime('%Y-%m-%d %H:%M:%f +00:00','now'))")?;
    for entry in rows {
        position -= STEP;
        insert.execute(params![
            entry.value,
            time,
            position,
            entry.name,
            entry.remarks,
            serde_json::to_string(&entry.labels)?
        ])?;
        let row = get(db, db.last_insert_rowid() as f64)?;
        // Sequelize create and findOne return different attribute orders.
        let mut out = json!({});
        for key in [
            "id",
            "value",
            "status",
            "timestamp",
            "position",
            "name",
            "remarks",
            "isPinned",
            "labels",
            "updatedAt",
            "createdAt",
        ] {
            out[key] = row[key].clone();
        }
        docs.push(out);
    }
    rebalance(db, position, 0)?;
    Ok(Value::Array(docs))
}

fn move_row(db: &Connection, id: f64, from: f64, to: usize) -> Result<Value> {
    let rows = ordered(db, None, true)?;
    let edge = position(rows.get(to).ok_or("invalid target")?);
    let up = from > to as f64;
    let pos = if to == 0 || to == rows.len() - 1 {
        if up {
            position(&rows[0]) + STEP
        } else {
            edge - STEP
        }
    } else {
        let neighbor = position(&rows[if up { to - 1 } else { to + 1 }]);
        // At 16 integral digits JS toPrecision(16) rounds half positions.
        let middle = (neighbor as f64 + edge as f64) / 2.0;
        if middle.abs() >= 1e15 {
            middle.round() as i64
        } else {
            middle.trunc() as i64
        }
    };
    let row = get(db, id)?;
    if !row["name"].as_str().is_some_and(allowed) {
        return Err(Reserved.into());
    }
    db.execute("UPDATE Envs SET position=?1,timestamp=?2,updatedAt=strftime('%Y-%m-%d %H:%M:%f +00:00','now') WHERE id=?3",params![pos,timestamp(db)?,id])?;
    let doc = get(db, id)?;
    rebalance(db, pos, edge)?;
    Ok(doc)
}

fn batch(db: &Connection, ids: Vec<f64>, op: Batch) -> Result<()> {
    let keys = serde_json::to_string(&ids)?;
    let clause = "id IN (SELECT value FROM json_each(?1))";
    let set = match op {
        Batch::Delete => {
            db.execute(&format!("DELETE FROM Envs WHERE {clause}"), [keys])?;
            return Ok(());
        }
        Batch::Enable => {
            let mut stmt = db.prepare(&format!("SELECT name FROM Envs WHERE {clause}"))?;
            for name in stmt.query_map([&keys], |r| r.get::<_, Option<String>>(0))? {
                if !name?.as_deref().is_some_and(allowed) {
                    return Err(Reserved.into());
                }
            }
            "status=0"
        }
        Batch::Disable => "status=1",
        Batch::Pin => "isPinned=1",
        Batch::Unpin => "isPinned=0",
        Batch::Rename(_) => "name=?2",
    };
    let sql = format!(
        "UPDATE Envs SET {set},updatedAt=strftime('%Y-%m-%d %H:%M:%f +00:00','now') WHERE {clause}"
    );
    if let Batch::Rename(name) = op {
        db.execute(&sql, [keys, name])?;
    } else {
        db.execute(&sql, [keys])?;
    }
    Ok(())
}

fn labels(db: &Connection, ids: Vec<f64>, tags: Vec<String>, add: bool) -> Result<Value> {
    let keys = serde_json::to_string(&ids)?;
    let select = || -> rusqlite::Result<Vec<Value>> {
        db.prepare(&format!(
            "SELECT {COLUMNS} FROM Envs WHERE id IN (SELECT value FROM json_each(?1)) ORDER BY id"
        ))?
        .query_map([&keys], record)?
        .collect()
    };
    let mut stmt=db.prepare("UPDATE Envs SET labels=?1,updatedAt=strftime('%Y-%m-%d %H:%M:%f +00:00','now') WHERE id=?2")?;
    for row in select()? {
        let mut current: Vec<String> = if row["labels"].is_null() {
            vec![]
        } else {
            serde_json::from_value(row["labels"].clone())?
        };
        if add {
            let mut seen = std::collections::HashSet::new();
            current.extend(tags.iter().cloned());
            current.retain(|s| seen.insert(s.clone()));
        } else {
            current.retain(|s| !tags.contains(s));
        }
        stmt.execute(params![
            serde_json::to_string(&current)?,
            row["id"].as_i64()
        ])?;
    }
    Ok(Value::Array(select()?))
}

#[derive(Debug)]
struct Revoked;
impl std::fmt::Display for Revoked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("revoked credential")
    }
}
impl std::error::Error for Revoked {}

fn run(path: &Path, action: Action, writer: Writer) -> Result<Option<Value>> {
    let setup = crate::timing::start(crate::timing::Open);
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    // A single serialized writer can otherwise sleep for an extra 100 ms
    // behind a burst of list readers. Preserve the original 15 s ceiling.
    db.busy_handler(Some(|attempt| {
        let _busy = crate::timing::start(crate::timing::WriterBusy);
        crate::readers::wait_for_lock(attempt, Duration::from_secs(15), true)
    }))?;
    db.execute_batch("PRAGMA synchronous=EXTRA;")?;
    drop(setup);
    let begin = crate::timing::start(crate::timing::Begin);
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    drop(begin);
    let publish = !matches!(
        action,
        Action::Labels(..) | Action::Batch(_, Batch::Pin | Batch::Unpin)
    );
    let result = match action {
        Action::Create(rows) => Some(create(&tx, rows)?),
        Action::Update {
            id,
            name,
            value,
            remarks,
            labels,
        } => {
            let row = get(&tx, id)?;
            let remarks =
                remarks.unwrap_or_else(|| row["remarks"].as_str().unwrap_or_default().to_owned());
            let labels = labels.map(|v| json!(v)).unwrap_or_else(|| {
                if row["labels"].is_null() {
                    json!([])
                } else {
                    row["labels"].clone()
                }
            });
            tx.execute("UPDATE Envs SET name=?1,value=?2,remarks=?3,labels=?4,timestamp=?5,updatedAt=strftime('%Y-%m-%d %H:%M:%f +00:00','now') WHERE id=?6",
                params![name,value,remarks,labels.to_string(),timestamp(&tx)?,id])?;
            Some(get(&tx, id)?)
        }
        Action::Move(id, from, to) => Some(move_row(&tx, id, from, to)?),
        Action::Batch(ids, op) => {
            batch(&tx, ids, op)?;
            None
        }
        Action::Labels(ids, tags, add) => Some(labels(&tx, ids, tags, add)?),
    };
    let verify = || -> Result<()> {
        if !writer.active(path)? {
            return Err(Revoked.into());
        }
        Ok(())
    };
    if publish {
        preload::publish(tx, verify)?;
    } else {
        verify()?;
        let _commit = crate::timing::start(crate::timing::Commit);
        tx.commit()?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_are_case_insensitive_for_runner_controls() {
        for key in [
            "pAtH",
            "Bash_env",
            "file_hook",
            "dir_root",
            "QL",
            "QL_FUTURE",
            "GIT_CONFIG_TEST",
            "PYTHONPATH",
            "NODE_OPTIONS",
            "ld_test",
            "1abc",
            "A-B",
        ] {
            assert!(!allowed(key), "{key}");
        }
        for key in [
            "QL_URL",
            "ql_client_id",
            "QL_CLIENT_SECRET",
            "ql_access_token",
            "A_B",
            "_X1",
        ] {
            assert!(allowed(key), "{key}");
        }
    }
    #[test]
    fn uri_encoding_matches_search() {
        assert_eq!(encode_uri("青 #&%[]"), "%E9%9D%92%20#&%25%5B%5D");
    }
}
