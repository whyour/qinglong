//! Validate pre-existing plans before the native scheduler takes ownership.
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;

pub(super) type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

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
    pub(super) rules: Vec<String>,
}
#[derive(PartialEq)]
pub(super) struct Snapshot {
    pub(super) plans: Vec<Plan>,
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
        match &info["cronConcurrency"] {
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
            command(r, id, revision)?;
            if let Some(raw) = r.get::<_, Option<String>>(3)? {
                let extra: Option<Vec<Value>> = serde_json::from_str(&raw)?;
                for entry in extra.unwrap_or_default() {
                    let rule = entry["schedule"].as_str().ok_or("bad extra schedule")?;
                    rules.push(rule.to_owned())
                }
            }
            plans.push(Plan { rules })
        }
        Ok(Self { plans })
    }
}
