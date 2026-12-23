//! The old wire format does not carry a trigger ID. Match exactly one
//! plausible instance and never treat a recycled PID as a live replacement.
use super::{Report, Result, attach, claim, now, queue, receipts};
use ring::digest::{SHA256, digest};
use rusqlite::{Transaction, params};
use serde_json::json;
use std::{collections::HashSet, fs};

fn identity(pid: i64, start: i64) -> Result<Option<String>> {
    let Ok(pid) = u32::try_from(pid) else {
        return Ok(None);
    };
    let key = match queue::identity(pid) {
        Ok(v) => v,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let birth = key
        .split(':')
        .nth(2)
        .ok_or("missing process start")?
        .parse::<i64>()?;
    let boot = fs::read_to_string("/proc/stat")?
        .lines()
        .find_map(|l| l.strip_prefix("btime ")?.parse::<i64>().ok())
        .ok_or("missing boot time")?;
    // SAFETY: sysconf only reads the kernel's tick frequency.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if hz <= 0 {
        return Err("invalid clock frequency".into());
    }
    Ok((boot + birth / hz as i64 <= start + 1).then_some(key))
}
fn descendant(mut pid: i64, root: &str) -> bool {
    let mut seen = HashSet::new();
    while pid > 1 && seen.insert(pid) {
        if u32::try_from(pid)
            .ok()
            .and_then(|n| queue::identity(n).ok())
            .as_deref()
            == Some(root)
        {
            return true;
        }
        let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        let Some(parent) = stat
            .rsplit_once(") ")
            .and_then(|(_, s)| s.split_whitespace().nth(1)?.parse::<i64>().ok())
        else {
            return false;
        };
        pid = parent;
    }
    false
}
struct Old {
    instance: i64,
    status: i64,
    finished: Option<i64>,
    code: Option<i64>,
    log: Option<String>,
    id: Option<String>,
    source: Option<String>,
}
impl Report {
    pub(super) fn legacy(&self, tx: &Transaction, task: i64, pid: i64) -> Result<()> {
        let seconds = self.seconds;
        let start = seconds.saturating_mul(1000);
        let running = self.status == 0;
        let key = json!([task, pid, seconds, self.log]).to_string();
        let receipt = format!(
            "legacy-{}",
            data_encoding::HEXLOWER.encode(digest(&SHA256, key.as_bytes()).as_ref())
        );
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM CronShellBindings WHERE receipt=?1)",
            [&receipt],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(());
        }
        let mut matches = tx
            .prepare(
                "SELECT i.id,i.status,i.finished_at,i.exit_code,i.log_path,t.id,t.source
            FROM RunningInstances i LEFT JOIN CronTriggers t ON t.instance_id=i.id
            WHERE i.cron_id=?1 AND i.pid=?2 AND i.started_at=?3 AND
             (t.id IS NULL OR (t.cron_id=?1 AND (t.source='legacy' OR t.owner IS NOT NULL)))
             AND (?4 IS NULL OR i.log_path IS NULL OR i.log_path=?4) LIMIT 2",
            )?
            .query_map(params![task, pid, seconds, self.log], |r| {
                Ok(Old {
                    instance: r.get(0)?,
                    status: r.get(1)?,
                    finished: r.get(2)?,
                    code: r.get(3)?,
                    log: r.get(4)?,
                    id: r.get(5)?,
                    source: r.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if matches.len() > 1 {
            return Ok(());
        }
        let old = matches.pop();
        let cutoff: i64 = tx.query_row(
            "SELECT coalesce((SELECT cutoff FROM CronHistoryRetention WHERE id=1),0)",
            [],
            |r| r.get(0),
        )?;
        let mut birth = None;
        if let Some(row) = &old {
            if row.id.is_none()
                && row.status == 4
                && cutoff > row.finished.unwrap_or(seconds).saturating_mul(1000)
            {
                return Ok(());
            }
            if row.status != 0 && row.status != 4 {
                // Import an already-booked old-panel exit without counting it twice.
                if row.id.is_none()
                    && let Some(end) = row
                        .finished
                        .filter(|&s| s >= seconds && s.saturating_mul(1000) >= cutoff)
                {
                    let inserted=tx.execute("INSERT OR IGNORE INTO CronTriggers(id,cron_id,source,state,observed_at,started_at,finished_at,instance_id,log_path,exit_code,counted)
                      SELECT ?1,?2,'legacy',?3,?4,?4,?5,?6,?7,?8,1 WHERE NOT EXISTS(
                        SELECT 1 FROM RunningInstances i LEFT JOIN CronTriggers t ON t.instance_id=i.id
                        WHERE i.cron_id=?2 AND i.pid=?9 AND i.finished_at=?5/1000 AND i.id<>?6
                        AND i.status IN(1,3) AND (t.id IS NULL OR (t.source='legacy' AND t.owner IS NULL)))",
                        params![receipt,task,match row.status{1=>"finished",2=>"stopped",_=>"failed"},start,end.saturating_mul(1000),row.instance,row.log,row.code,pid])?;
                    if inserted > 0 {
                        claim(tx, task, row.instance, seconds, true, Some(end - seconds))?
                    }
                }
                return Ok(());
            }
            if running && (row.id.is_some() || row.status == 4)
                || row.id.is_some() && row.source.as_deref() != Some("legacy")
            {
                return Ok(());
            }
        } else {
            if cutoff > start
                || tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM CronTriggers WHERE id=?1)",
                    [&receipt],
                    |r| r.get::<_, bool>(0),
                )?
            {
                return Ok(());
            }
            birth = identity(pid, seconds)?;
            if birth.is_some() {
                let mut roots=tx.prepare("SELECT id,command_identity FROM CronTriggers WHERE cron_id=?1 AND state='running'
                    AND command_identity IS NOT NULL AND started_at<?2")?;
                for root in roots.query_map(params![task, start + 1000], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })? {
                    let (id, owner) = root?;
                    if !descendant(pid, &owner) {
                        continue;
                    }
                    tx.execute(
                        "INSERT INTO CronShellBindings(receipt,trigger_id) VALUES(?1,?2)",
                        params![receipt, id],
                    )?;
                    if running && let Some(log) = &self.log {
                        attach(tx, &id, task, log)?
                    }
                    return Ok(());
                }
            }
        }
        let link = old.as_ref().and_then(|r| r.id.as_deref());
        let id = link.unwrap_or(&receipt);
        if link.is_none() {
            let others=tx.prepare("SELECT t.id,i.started_at FROM RunningInstances i LEFT JOIN CronTriggers t ON t.instance_id=i.id
              WHERE i.cron_id=?1 AND i.pid=?2 AND i.started_at<>?3
              AND (i.started_at>?3 OR (i.status=0 AND t.source='legacy'))")?
              .query_map(params![task,pid,seconds],|r|Ok((r.get::<_,Option<String>>(0)?,r.get::<_,i64>(1)?)))?
              .collect::<rusqlite::Result<Vec<_>>>()?;
            if running && old.is_some() {
                birth = identity(pid, seconds)?
            }
            let unknown = !running || birth.is_none() || others.iter().any(|(_, at)| *at > seconds);
            let at = now();
            let instance = if let Some(r) = &old {
                r.instance
            } else {
                tx.execute("INSERT INTO RunningInstances(cron_id,pid,log_path,started_at,status,finished_at,createdAt,updatedAt)
                   VALUES(?1,?2,?3,?4,?5,?6,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
                    params![task,pid,self.log,seconds,if unknown{4}else{0},unknown.then_some(at/1000)])?;
                tx.last_insert_rowid()
            };
            let end = old
                .as_ref()
                .and_then(|r| r.finished)
                .map(|s| s.saturating_mul(1000))
                .unwrap_or(at);
            let log = old
                .as_ref()
                .and_then(|r| r.log.as_ref())
                .or(self.log.as_ref());
            tx.execute("INSERT INTO CronTriggers(id,cron_id,source,state,observed_at,started_at,finished_at,instance_id,log_path,process_identity,reason)
                VALUES(?1,?2,'legacy',?3,?4,?4,?5,?6,?7,?8,?9)",params![id,task,if unknown{"unknown"}else{"running"},start,unknown.then_some(end),instance,log,
                if unknown{None}else{birth},(old.is_some()&&!unknown).then_some("restart")])?;
            claim(
                tx,
                task,
                instance,
                seconds,
                old.as_ref().is_some_and(|r| r.status == 0) || !unknown,
                None,
            )?;
            for (other, when) in others {
                if when < seconds
                    && let Some(other) = other
                {
                    receipts::shell_exit(tx, &other, task, None, false, None, None, at)?;
                }
            }
            if !unknown {
                tx.execute("UPDATE Crontabs SET status=0,pid=?2,log_path=?3 WHERE id=?1 AND status IS NOT 3 AND ?4=(
                   SELECT id FROM RunningInstances WHERE cron_id=?1 AND status=0 ORDER BY id DESC LIMIT 1)",params![task,pid,self.log,instance])?;
            } else if running && old.as_ref().is_some_and(|r| r.status == 0) {
                receipts::shell_exit(tx, id, task, None, false, None, None, at)?;
            }
        }
        if !running {
            receipts::shell_exit(
                tx,
                id,
                task,
                self.code,
                false,
                Some(self.elapsed.unwrap_or_default()),
                None,
                now(),
            )?;
        }
        Ok(())
    }
}
