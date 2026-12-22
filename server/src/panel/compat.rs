//! Restore a complete replacement snapshot through develop's scheduler.
//! Registration is explicitly opt-in: an ordinary shadow process must not
//! own timers or modify a scheduler shared with the production HTTP worker.
pub(super) use super::{
    applications::app_lock::Lock,
    health::{Probe, rpc, scheduler},
    receipts,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde_json::Value;
use std::{collections::BTreeSet, time::Duration};

pub(super) type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

// Length-delimited fields and unsigned varints from back/protos/cron.proto.
// The scheduler remains the authority for calendar grammar, DST and slot ids.
fn varint(out: &mut Vec<u8>, mut n: u64) {
    while n >= 128 {
        out.push((n as u8) | 0x80);
        n >>= 7
    }
    out.push(n as u8)
}
fn data(out: &mut Vec<u8>, field: u8, bytes: &[u8]) {
    out.push((field << 3) | 2);
    varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes)
}
pub(super) fn number(out: &mut Vec<u8>, field: u8, value: u64) {
    out.push(field << 3);
    varint(out, value)
}
pub(super) fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}
fn hook(s: &str) -> String {
    let mut out = String::new();
    for line in s.split_inclusive('\n') {
        if let Some(prefix) = line.strip_suffix('\n') {
            let trimmed = prefix.trim_end_matches(' ');
            out.push_str(trimmed.strip_suffix(';').unwrap_or(trimmed));
            out.push(';');
        } else {
            out.push_str(line)
        }
    }
    quote(out.trim())
}
pub(super) fn command(
    row: &rusqlite::Row,
    id: i64,
    revision: Option<u64>,
) -> rusqlite::Result<String> {
    let mut text = String::new();
    if let Some(rev) = revision.filter(|v| *v != 0) {
        text.push_str(&format!("QL_CRON_REVISION={rev} "))
    }
    text.push_str(&format!("real_time=false no_tee=true ID={id} "));
    for key in ["log_name", "task_before", "task_after", "work_dir"] {
        if let Some(value) = row.get::<_, Option<String>>(key)?.filter(|s| !s.is_empty()) {
            let v = match key {
                "log_name"
                    if value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_./-".contains(&b)) =>
                {
                    value
                }
                "task_before" | "task_after" => hook(&value),
                _ => quote(&value),
            };
            text.push_str(&format!("{key}={v} "));
        }
    }
    let raw: String = row.get("command")?;
    let cmd = raw.trim();
    if cmd.starts_with("ql ") || cmd.starts_with("task ") {
        text.push_str(cmd)
    } else {
        text.push_str("task ");
        text.push_str(&raw)
    }
    if text.contains('\0') {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(text)
}
#[derive(PartialEq)]
pub(super) struct Plan {
    id: i64,
    bytes: Vec<u8>,
    pub(super) rules: Vec<String>,
}
#[derive(PartialEq)]
pub(super) struct Snapshot {
    pub(super) plans: Vec<Plan>,
    limit: u32,
}
impl Snapshot {
    pub(super) fn load(db: &Connection) -> Result<Self> {
        let info: Option<String> = db
            .query_row(
                "SELECT info FROM Auths WHERE type='systemConfig' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let info: Value = serde_json::from_str(info.as_deref().unwrap_or("{}"))?;
        let limit = match &info["cronConcurrency"] {
            Value::Null => 0,
            v => v
                .as_u64()
                .filter(|x| *x <= i32::MAX as u64)
                .ok_or("invalid concurrency")? as u32,
        };
        let mut statement = db.prepare(
            "SELECT id,schedule,command,extra_schedules,name,max_queue_wait,catchup_seconds,
 recovery_from,skip_if_pending,log_name,task_before,task_after,work_dir
 FROM Crontabs WHERE isDisabled IS NOT 1 ORDER BY id",
        )?;
        let mut rows = statement.query([])?;
        let mut plans = Vec::new();
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let Some(rule) = r.get::<_, Option<String>>(1)? else {
                continue;
            };
            if rule.starts_with("@boot") || rule.starts_with("@once") {
                continue;
            }
            let revision = r.get::<_, Option<u64>>(7)?;
            let mut rules = vec![rule];
            let mut bytes = vec![];
            data(&mut bytes, 1, id.to_string().as_bytes());
            data(&mut bytes, 2, rules[0].as_bytes());
            data(&mut bytes, 3, command(r, id, revision)?.as_bytes());
            if let Some(raw) = r.get::<_, Option<String>>(3)? {
                let extra: Option<Vec<Value>> = serde_json::from_str(&raw)?;
                for entry in extra.unwrap_or_default() {
                    let rule = entry["schedule"].as_str().ok_or("bad extra schedule")?;
                    let mut item = vec![];
                    data(&mut item, 1, rule.as_bytes());
                    data(&mut bytes, 4, &item);
                    rules.push(rule.to_owned())
                }
            }
            if let Some(name) = r.get::<_, Option<String>>(4)? {
                data(&mut bytes, 5, name.as_bytes())
            }
            for (index, field) in [(5, 6), (6, 7)] {
                if let Some(n) = r.get::<_, Option<u32>>(index)? {
                    number(&mut bytes, field, n.into());
                }
            }
            if let Some(n) = revision {
                number(&mut bytes, 8, n)
            }
            number(
                &mut bytes,
                9,
                r.get::<_, Option<bool>>(8)?.unwrap_or(false) as u64,
            );
            plans.push(Plan { id, bytes, rules })
        }
        Ok(Self { plans, limit })
    }
    pub(super) fn request(&self, invalid: &BTreeSet<i64>) -> Vec<u8> {
        let mut payload = vec![];
        for plan in &self.plans {
            if !invalid.contains(&plan.id) {
                data(&mut payload, 1, &plan.bytes)
            }
        }
        // Even an empty database must remove obsolete timers.
        number(&mut payload, 2, 1);
        payload
    }

    // addCron validates the whole batch before installing timers. Omit only
    // rules explicitly rejected in that preflight. Never retry a partial write
    // or infer a task id from arbitrary diagnostic text.
    fn rejected(&self, details: &str) -> Option<BTreeSet<i64>> {
        let mut rejected = BTreeSet::new();
        for line in details.lines() {
            let item = line
                .strip_prefix("Task ID ")
                .or_else(|| line.strip_prefix("任务ID "))?;
            let (key, desc) = item.split_once(": ")?;
            let extra = key.ends_with(" (extra_schedule)");
            let id = key
                .trim_end_matches(" (extra_schedule)")
                .parse::<i64>()
                .ok()?;
            let rule = desc
                .strip_prefix("invalid cron expression \"")
                .or_else(|| desc.strip_prefix("无效的 cron 表达式 \""))?
                .strip_suffix('"')?;
            let plan = self.plans.iter().find(|p| p.id == id)?;
            if !plan
                .rules
                .iter()
                .enumerate()
                .any(|(i, r)| (i > 0) == extra && r == rule)
            {
                return None;
            }
            rejected.insert(id);
        }
        (!rejected.is_empty()).then_some(rejected)
    }
}

pub(super) fn restore(probe: &Probe) -> Result<()> {
    if std::env::var("QL_SCHEDULER").as_deref() != Ok("node")
        || std::env::var("DeployEnv").as_deref() == Ok("demo")
    {
        return Err("requires exclusive node scheduler mode".into());
    }
    let port = probe.port.ok_or("invalid port")?;
    let path = &probe.database;
    let config = probe.certs.parent().ok_or("missing config")?;
    let lock = Lock::scheduler(config)?;
    if !scheduler(&probe.certs, Some(port)).unwrap_or(false) {
        return Err("scheduler offline".into());
    }
    let replay = receipts::recover(path)?;
    if replay["unresolved"] != 0 {
        return Err("unsettled exits".into());
    }
    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.busy_timeout(Duration::from_secs(2))?;
    db.execute_batch("PRAGMA synchronous=EXTRA; PRAGMA foreign_keys=ON;")?;
    let tx = db.transaction()?;
    let snapshot = Snapshot::load(&tx)?;
    tx.commit()?;
    lock.check()?;
    let mut limit = vec![];
    number(&mut limit, 1, snapshot.limit.into());
    let concurrency = rpc(
        &probe.certs,
        port,
        "/com.ql.cron.Cron/setConcurrency",
        &limit,
        5,
    )
    .ok_or("no limit reply")?;
    if concurrency.status != 0 || !concurrency.payload.is_empty() {
        return Err("concurrency was not acknowledged".into());
    }
    let count = snapshot.plans.iter().map(|p| p.rules.len()).sum::<usize>();
    let timeout = (5 + count.div_ceil(200)).min(120);
    let mut invalid = BTreeSet::new();
    for attempt in 0..2 {
        lock.check()?;
        let response = rpc(
            &probe.certs,
            port,
            "/com.ql.cron.Cron/addCron",
            &snapshot.request(&invalid),
            timeout,
        )
        .ok_or("no schedule acknowledgement")?;
        if response.status == 0 && response.payload.is_empty() {
            break;
        }
        if attempt != 0 || response.status != 3 {
            return Err("registration failed".into());
        }
        invalid = snapshot
            .rejected(&response.message)
            .ok_or("unrecognized validation failure")?;
    }
    if !scheduler(&probe.certs, Some(port)).unwrap_or(false) {
        return Err("scheduler lost during recovery".into());
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if Snapshot::load(&tx)? != snapshot {
        return Err("schedule changed".into());
    }
    for plan in snapshot.plans {
        if !invalid.contains(&plan.id) {
            tx.execute("UPDATE Crontabs SET saved=1,updatedAt=strftime('%Y-%m-%d %H:%M:%f +00:00','now') WHERE id=?1 AND saved=0",[plan.id])?;
        }
    }
    lock.check()?;
    tx.commit()?;
    Ok(())
}
#[test]
fn snapshot_wire_contract() {
    let empty = Snapshot {
        plans: vec![],
        limit: 0,
    };
    assert_eq!(empty.request(&BTreeSet::new()), vec![16, 1]);
    let mut encoded = vec![];
    number(&mut encoded, 1, 300);
    assert_eq!(encoded, vec![8, 172, 2]);
    assert_eq!(hook("a; \nb'c"), "'a;b'\\''c'");
    let one = Snapshot {
        plans: vec![Plan {
            id: 7,
            bytes: vec![],
            rules: vec!["bad".into()],
        }],
        limit: 1,
    };
    assert_eq!(
        one.rejected("Task ID 7: invalid cron expression \"bad\""),
        Some(BTreeSet::from([7]))
    );
    assert!(
        one.rejected("Task ID 8: invalid cron expression \"bad\"")
            .is_none()
    )
}
