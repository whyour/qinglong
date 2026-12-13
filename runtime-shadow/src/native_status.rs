//! Compatibility with task wrappers and older CLI callbacks. All changes use
//! the scheduler's authenticated write transaction, including statistics.
#[path = "legacy_status.rs"]
mod legacy;
use super::super::{now, queue, receipts};
use super::{
    Action, Control, Extension, HeaderMap, Input, Paths, Reply, Response, Result, Selection,
    Writer, guid, validation,
};
use rusqlite::{Transaction, params};
use serde_json::{Value, json};

pub(super) struct Report {
    pub(super) ids: Selection,
    status: i64,
    pid: Option<i64>,
    log: Option<String>,
    seconds: i64,
    elapsed: Option<i64>,
    code: Option<i64>,
    stopped: bool,
    trigger: Option<String>,
    end: Option<i64>,
}
fn integer(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_str()?.trim().parse().ok())
        .filter(|n| n.unsigned_abs() <= 9007199254740991)
}
pub(in crate::panel) fn execution_id(id: &str) -> Option<String> {
    let key = if let Some(rest) = id.strip_prefix("legacy-system:") {
        let (time, key) = rest.split_once(':')?;
        if time.is_empty() || time.len() > 12 || !time.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        key
    } else {
        id.strip_prefix("client-")?
    };
    if !guid(key) || key.bytes().any(|b| b.is_ascii_uppercase()) {
        return None;
    }
    Some(
        id.replacen("legacy-system:", "system-cli-", 1)
            .replacen(':', "-", 1),
    )
}
fn parse(body: &Value, headers: &HeaderMap) -> std::result::Result<Report, String> {
    let fields = body.as_object().ok_or("value")?;
    for (key, v) in fields {
        let ok = match key.as_str() {
            "ids" | "status" | "execution_id" | "trigger_id" => true,
            "pid" => v.is_null() || v.is_string() && integer(v).is_some(),
            "log_path" => v.is_null() || v.as_str().is_some_and(|s| !s.is_empty()),
            "last_execution_time" | "exit_code" => v.is_null() || integer(v).is_some(),
            "last_running_time" => {
                v.is_null()
                    || v.as_f64()
                        .or_else(|| v.as_str()?.parse().ok())
                        .is_some_and(|n| n.is_finite() && n.abs() <= 9e12)
            }
            "trigger_stopped" => {
                v.is_boolean()
                    || v.as_str().is_some_and(|s| {
                        s.eq_ignore_ascii_case("true") || s.eq_ignore_ascii_case("false")
                    })
            }
            _ => false,
        };
        if !ok {
            return Err(key.clone());
        }
    }
    let ids = body["ids"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or("ids")?
        .iter()
        .map(|v| integer(v).filter(|id| *id > 0).ok_or("ids"))
        .collect::<std::result::Result<Selection, _>>()?;
    let status = body["status"]
        .as_str()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .filter(|n| (0..=3).contains(n))
        .ok_or("status")?;
    let trigger = match (fields.get("execution_id"), fields.get("trigger_id")) {
        (Some(v), None) => {
            Some(execution_id(v.as_str().ok_or("execution_id")?).ok_or("execution_id")?)
        }
        (None, Some(v)) => Some(
            v.as_str()
                .filter(|s| {
                    !s.is_empty()
                        && s.len() <= 120
                        && s.bytes()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
                })
                .ok_or("trigger_id")?
                .to_owned(),
        ),
        (None, None) => None,
        _ => return Err("execution_id".into()),
    };
    let end = headers
        .get("x-ql-finished-at")
        .and_then(|v| v.to_str().ok())
        .filter(|s| s.len() <= 13 && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|&v| v > 0 && v <= now());
    let elapsed = body["last_running_time"]
        .as_f64()
        .or_else(|| body["last_running_time"].as_str()?.parse().ok())
        .map(|n| (n.max(0.) * 1000.) as i64);
    Ok(Report {
        ids,
        status,
        pid: integer(&body["pid"]),
        log: body["log_path"].as_str().map(str::to_owned),
        seconds: integer(&body["last_execution_time"]).unwrap_or(0),
        elapsed,
        code: integer(&body["exit_code"]),
        stopped: body["trigger_stopped"] == true
            || body["trigger_stopped"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("true")),
        trigger,
        end,
    })
}

pub(super) async fn report(
    Extension(control): Extension<Control>,
    Extension(writer): Extension<Writer>,
    Extension(input): Extension<Input>,
    headers: HeaderMap,
) -> Response {
    match parse(&input.0, &headers) {
        Ok(data) => {
            control
                .execute(Action::Report(writer, Box::new(data)))
                .await
        }
        Err(key) => validation("body", json!([key]), &format!("\"{key}\" is invalid")),
    }
}

fn claim(
    tx: &Transaction,
    task: i64,
    instance: i64,
    start: i64,
    observed: bool,
    duration: Option<i64>,
) -> Result<()> {
    tx.execute(
        "UPDATE Crontabs SET last_instance_id=?2,last_execution_time=?3,last_running_time=?5
      WHERE id=?1 AND (last_execution_time IS NULL OR last_execution_time<?3 OR
       (last_execution_time=?3 AND (last_instance_id IS NULL OR (?4 AND last_instance_id<?2))))",
        params![task, instance, start, observed, duration],
    )?;
    Ok(())
}
fn attach(tx: &Transaction, id: &str, task: i64, log: &str) -> Result<()> {
    if tx.execute("UPDATE RunningInstances SET log_path=?3 WHERE status=0 AND log_path IS NULL AND cron_id=?2
        AND id=(SELECT instance_id FROM CronTriggers WHERE id=?1 AND cron_id=?2 AND state='running')",params![id,task,log])?>0{
        tx.execute("UPDATE CronTriggers SET log_path=coalesce(log_path,?3) WHERE id=?1 AND cron_id=?2",params![id,task,log])?;
        tx.execute("UPDATE Crontabs SET log_path=?3 WHERE id=?2 AND status=0 AND pid=(
            SELECT i.pid FROM RunningInstances i JOIN CronTriggers t ON t.instance_id=i.id WHERE t.id=?1 AND t.cron_id=?2)",
            params![id,task,log])?;
    }
    Ok(())
}

impl Report {
    pub(super) fn apply(&self, tx: &Transaction, paths: &Paths) -> Result<Reply> {
        if let Some(path) = &self.log
            && path != "/dev/null"
        {
            let root = paths
                .db
                .parent()
                .and_then(std::path::Path::parent)
                .ok_or("missing data directory")?
                .join("log");
            if crate::panel::files::Target::new(&root, "", path, false).is_err() {
                return Ok(Reply::error(400, "Log path is outside the log directory"));
            }
        }
        for &task in &self.ids {
            if !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM Crontabs WHERE id=?1)",
                [task],
                |r| r.get::<_, bool>(0),
            )? {
                continue;
            }
            if self.status > 1 {
                tx.execute("UPDATE Crontabs SET status=?2,pid=coalesce(?3,pid),log_path=coalesce(?4,log_path),
                    last_execution_time=?5,last_running_time=CASE WHEN ?6>0 THEN ?6/1000.0 ELSE last_running_time END,
                    updatedAt=strftime('%Y-%m-%d %H:%M:%f +00:00','now') WHERE id=?1",
                    params![task,self.status,self.pid,self.log,self.seconds,self.elapsed])?;
            } else if let Some(id) = &self.trigger {
                self.identified(tx, task, id)?;
            } else if let Some(pid) = self.pid.filter(|&n| n > 0)
                && self.seconds > 0
            {
                self.legacy(tx, task, pid)?;
            }
        }
        Ok(Reply::new(json!({"code":200})))
    }

    fn identified(&self, tx: &Transaction, task: i64, id: &str) -> Result<()> {
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM CronBoundExitConflicts WHERE trigger_id=?1)",
            [id],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(());
        }
        let at = now();
        let running = self.status == 0;
        let system = id.starts_with("system-");
        if system || execution_id(id).is_some() {
            let start = if self.seconds > 0 {
                self.seconds.saturating_mul(1000)
            } else {
                at
            };
            let last = if !running && self.seconds > 0 && (!system || id.starts_with("system-cli-"))
            {
                self.end.filter(|&n| n >= start).unwrap_or(start)
            } else {
                start
            };
            tx.execute(
                "INSERT INTO CronTriggers(id,cron_id,source,state,started_at,observed_at)
               SELECT ?1,?2,?3,'running',?4,?4 WHERE NOT EXISTS(
                SELECT 1 FROM CronHistoryRetention WHERE id=1 AND (?5<=0 OR cutoff>?6))
               ON CONFLICT(id) DO NOTHING",
                params![
                    id,
                    task,
                    if system { "system" } else { "client" },
                    start,
                    self.seconds,
                    last
                ],
            )?;
        }
        if tx.execute(
            "UPDATE CronTriggers SET log_path=coalesce(log_path,?3) WHERE id=?1 AND cron_id=?2",
            params![id, task, self.log],
        )? == 0
        {
            return Ok(());
        }
        if !running {
            receipts::shell_exit(
                tx,
                id,
                task,
                self.code,
                self.stopped,
                self.elapsed,
                self.end,
                at,
            )?;
        }
        let (state,start,link,identity,owned):(String,Option<i64>,Option<i64>,Option<String>,bool)=tx.query_row(
            "SELECT state,started_at,instance_id,command_identity,owner IS NOT NULL FROM CronTriggers WHERE id=?1 AND cron_id=?2",
            params![id,task],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
        let seconds = if self.seconds > 0 {
            self.seconds
        } else {
            start.unwrap_or(at) / 1000
        };
        if !owned
            && link.is_none()
            && matches!(
                state.as_str(),
                "finished" | "failed" | "stopped" | "unknown"
            )
        {
            // A final receipt can arrive before the first start. Record the
            // history directly without ever publishing a stale current PID.
            let affected=tx.execute("INSERT INTO RunningInstances(cron_id,pid,log_path,started_at,finished_at,status,exit_code,createdAt,updatedAt)
                SELECT cron_id,nullif(?2,0),log_path,started_at/1000,finished_at/1000,
                CASE state WHEN 'finished' THEN 1 WHEN 'stopped' THEN 2 WHEN 'failed' THEN 3 ELSE 4 END,
                exit_code,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP FROM CronTriggers WHERE id=?1 AND started_at IS NOT NULL",
                params![id,self.pid])?;
            if affected > 0 {
                let instance = tx.last_insert_rowid();
                tx.execute(
                    "UPDATE CronTriggers SET instance_id=?2 WHERE id=?1",
                    params![id, instance],
                )?;
                claim(
                    tx,
                    task,
                    instance,
                    seconds,
                    false,
                    if state == "unknown" {
                        None
                    } else {
                        self.elapsed.map(|v| v / 1000)
                    },
                )?;
            }
            return Ok(());
        }
        if running && state == "running" {
            if link.is_some() {
                if let Some(log) = &self.log {
                    attach(tx, id, task, log)?
                }
            } else {
                let mut pid = self.pid;
                let mut birth = identity;
                if let Some(s) = birth.as_deref().and_then(|s| s.strip_prefix("crond:")) {
                    pid = s.split(':').next().and_then(|s| s.parse().ok())
                } else if let Some(n) = pid.and_then(|n| u32::try_from(n).ok()) {
                    birth = queue::identity(n).ok()
                }
                tx.execute("INSERT INTO RunningInstances(cron_id,pid,log_path,started_at,status,createdAt,updatedAt)
                    VALUES(?1,?2,?3,?4,0,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",params![task,pid,self.log,seconds])?;
                let instance = tx.last_insert_rowid();
                tx.execute(
                    "UPDATE CronTriggers SET instance_id=?2,process_identity=?3 WHERE id=?1",
                    params![id, instance, birth],
                )?;
                claim(tx, task, instance, seconds, true, None)?;
                tx.execute("UPDATE Crontabs SET status=0,pid=?3,log_path=?4 WHERE id=?1 AND (status IS NOT 3 OR queued_token||'-'||id=?2)",
                    params![task,id,pid,self.log])?;
            }
        }
        if !running && let Some(time) = receipts::script_sample(id) {
            tx.execute("UPDATE CronTriggers SET script_started_at=?2 WHERE id=?1 AND script_started_at IS NULL
                AND started_at<=?2 AND ?2<=?3 AND (finished_at IS NULL OR state='unknown' OR ?2<=finished_at)",
                params![id,time,at])?;
        }
        Ok(())
    }
}

#[test]
fn compatible_execution_identity() {
    let k = "13a3b55e-7149-4da7-90ee-24123b3a1e51";
    assert_eq!(
        execution_id(&format!("legacy-system:12:{k}")),
        Some(format!("system-cli-12-{k}"))
    );
    assert_eq!(
        execution_id(&format!("client-{k}")),
        Some(format!("client-{k}"))
    );
    for id in [
        "client-../",
        "legacy-system:12:abc",
        &format!("client-{}", k.to_uppercase()),
    ] {
        assert!(execution_id(id).is_none())
    }
}
