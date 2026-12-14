//! Share the existing budget with Node manual, system and scheduled workers.
//! The read probe never grants a permit. Selection, lease and supervisor
//! binding are rechecked inside the same SQLite IMMEDIATE transaction.
use super::{Result, Selection, Task, Tasks, execution, manual, now, receipts};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, io};
use tokio::task::JoinSet;

pub(super) fn identity(pid: u32) -> io::Result<String> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let mut fields = stat
        .rsplit_once(") ")
        .ok_or_else(|| io::Error::other("invalid process identity"))?
        .1
        .split_whitespace();
    if matches!(fields.next(), Some("Z" | "X" | "x")) {
        return Err(io::ErrorKind::NotFound.into());
    }
    let birth = fields
        .nth(18)
        .ok_or_else(|| io::Error::other("missing process birth"))?;
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    Ok(format!("crond:{pid}:{birth}:{}", boot.trim()))
}

pub(super) fn token() -> Result<String> {
    crate::panel::account::uuid().ok_or_else(|| "unable to generate lease token".into())
}
fn skip(db: &Connection, id: &str, reason: &str) -> Result<()> {
    db.execute(
        "UPDATE CronTriggers SET state='skipped',reason=?2,finished_at=?3,queue_live_context=NULL
 WHERE id=?1 AND state='queued'",
        params![id, reason, now()],
    )?;
    Ok(())
}
pub(super) fn publish(
    tx: &Transaction,
    task: &Task,
    id: &str,
    slot: i64,
    queued: i64,
    owner: &str,
    source: &str,
) -> Result<()> {
    // Legacy BusyBox uses random trigger IDs. A previously authorized
    // dispatch for this exact task, rule and minute already owns the slot.
    if super::production::enabled()
        && super::spool::portable(task)
        && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM CronTriggers WHERE cron_id=?1 AND source='system'
            AND owner IS NOT 'rust-timer' AND system_rule=?2 AND system_dispatch_at>=?3
            AND system_dispatch_at<?3+60000 AND started_at IS NOT NULL)",
            params![task.id, task.rules[0], slot],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Ok(());
    }
    if tx.execute(
        "INSERT INTO CronTriggers(id,cron_id,source,state,owner,observed_at,queued_at,scheduled_at)
 VALUES(?1,?2,?3,'queued','rust-timer',?4,?4,?5)
 ON CONFLICT(id) DO UPDATE SET state='queued',source='recovery',owner='rust-timer',
 reason=NULL,resume_pending=NULL,finished_at=NULL,queued_at=excluded.queued_at,
 dequeued_at=NULL,queue_live_context=NULL,queue_context=NULL
 WHERE excluded.source='recovery' AND state='skipped' AND reason='restart' AND started_at IS NULL
 AND COALESCE(stop_requested,0)=0 AND command_identity IS NULL AND process_identity IS NULL",
        params![id, task.id, source, queued, slot],
    )? == 0
    {
        return Ok(());
    }
    if task.skip_pending && tx.query_row("SELECT EXISTS(SELECT 1 FROM CronTriggers WHERE cron_id=?1 AND id<>?2
 AND source IN ('node','recovery','system') AND (state='running' OR (state='queued' AND queued_at>=?3)))",
 params![task.id,id,task.revision],|r|r.get::<_,bool>(0))?{
        return skip(tx,id,"pending")
    }
    // The existing timer admits one running plus five repeats per task.
    if tx.query_row(
        "SELECT COUNT(*) FROM CronTriggers WHERE cron_id=?1 AND id<>?2
 AND state IN ('queued','running') AND source IN('node','recovery','system')",
        params![task.id, id],
        |r| r.get::<_, u64>(0),
    )? >= 6
    {
        return skip(tx, id, "capacity");
    }
    register(tx, id, owner)
}
pub(super) fn register(tx: &Transaction, id: &str, owner: &str) -> Result<()> {
    tx.execute(
        "INSERT OR IGNORE INTO CronConcurrencyWaiters(trigger_id,token,owner) VALUES(?1,?2,?3)",
        params![id, token()?, owner],
    )?;
    Ok(())
}

// A restart keeps accepted slots and their original deadline. A changed
// revision or rule index must never run an old command as the new task.
pub(super) fn restore(
    tx: &Transaction,
    tasks: &Tasks,
    previous: &Tasks,
    scope: &Selection,
    owner: &str,
    at: i64,
) -> Result<()> {
    let mut stmt=tx.prepare("SELECT t.id,t.cron_id,t.scheduled_at,t.queued_at,t.state,w.owner,w.token
 FROM CronTriggers t LEFT JOIN CronConcurrencyWaiters w ON w.trigger_id=t.id
 WHERE (t.source IN ('node','recovery') OR (t.source='system' AND t.owner='rust-timer')) AND t.started_at IS NULL AND t.command_identity IS NULL AND t.process_identity IS NULL
 AND ((t.state='queued' AND t.owner='rust-timer') OR (t.state='skipped' AND t.reason='restart' AND t.resume_pending=1))
 AND COALESCE(t.stop_requested,0)=0 AND t.scheduled_at IS NOT NULL AND t.queued_at IS NOT NULL ORDER BY t.queued_at,t.id")?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, cron, slot, queued, state, old, key) in rows {
        if !scope.contains(&cron) {
            continue;
        }
        if let Some(old) = old {
            if old == owner {
                if previous.get(&cron) != tasks.get(&cron)
                    || !tasks.get(&cron).is_some_and(|t| t.owns(&id, slot, queued))
                {
                    skip(tx, &id, "changed")?;
                    tx.execute(
                        "DELETE FROM CronConcurrencyWaiters WHERE trigger_id=?1 AND token=?2",
                        params![id, key],
                    )?;
                }
                continue;
            }
            if receipts::dead_owner(&old)?.is_none() {
                continue;
            }
            tx.execute(
                "DELETE FROM CronConcurrencyWaiters WHERE trigger_id=?1 AND token=?2",
                params![id, key],
            )?;
        }
        let Some(task) = tasks.get(&cron).filter(|t| t.owns(&id, slot, queued)) else {
            skip(tx, &id, "changed")?;
            continue;
        };
        if state == "skipped" {
            publish(tx, task, &id, slot, queued, owner, "recovery")?
        } else if expired(task, queued, at) {
            skip(tx, &id, "queue_timeout")?
        } else {
            register(tx, &id, owner)?
        }
    }
    Ok(())
}
pub(super) fn shutdown(db: &mut Connection, owner: &str) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute("UPDATE CronTriggers SET state='skipped',reason='restart',finished_at=?2,resume_pending=1,queue_live_context=NULL
 WHERE state='queued' AND owner='rust-timer' AND source IN ('node','recovery','system') AND id IN(SELECT trigger_id FROM CronConcurrencyWaiters WHERE owner=?1)",params![owner,now()])?;
    tx.execute("DELETE FROM CronConcurrencyWaiters WHERE owner=?1", [owner])?;
    tx.commit()?;
    Ok(())
}
struct View {
    free: usize,
    stale: Vec<(String, String)>,
    context: Option<String>,
}
fn snapshot(db: &Connection) -> Result<View> {
    let info = db
        .query_row(
            "SELECT info FROM Auths WHERE type='systemConfig' LIMIT 1",
            [],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();
    let settings: Value = serde_json::from_str(info.as_deref().unwrap_or("{}"))?;
    let limit = settings["cronConcurrency"]
        .as_u64()
        .filter(|n| *n > 0 && *n <= 9_007_199_254_740_991)
        .unwrap_or_else(|| unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }.max(4) as u64)
        as usize;
    let mut stmt=db.prepare_cached("WITH occupied(id,token,identity) AS (
 SELECT trigger_id,token,COALESCE(command_identity,owner) FROM CronConcurrencyLeases
 UNION ALL SELECT id,NULL,COALESCE(command_identity,process_identity) FROM CronTriggers t
 WHERE state='running' AND COALESCE(command_identity,process_identity) IS NOT NULL
 AND NOT EXISTS(SELECT 1 FROM CronConcurrencyLeases l WHERE l.trigger_id=t.id))
 SELECT o.id,o.token,o.identity,s.targets,COALESCE(NULLIF(c.name,''),c.command,o.id)
 FROM occupied o LEFT JOIN CronTriggers t ON t.id=o.id LEFT JOIN Crontabs c ON c.id=t.cron_id
 LEFT JOIN CronStopRequests s ON s.instance_id=t.instance_id ORDER BY COALESCE(t.started_at,t.queued_at,t.observed_at),o.id")?;
    let mut rows = stmt.query([])?;
    let mut stale = vec![];
    let mut holders = vec![];
    let mut occupied = 0;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let identity: String = row.get(2)?;
        let mut alive = receipts::dead_owner(&identity)?.is_none();
        if !alive && let Some(raw) = row.get::<_, Option<String>>(3)?.filter(|s| !s.is_empty()) {
            for target in serde_json::from_str::<Vec<String>>(&raw)? {
                if receipts::dead_owner(&target)?.is_none() {
                    alive = true;
                    break;
                }
            }
        }
        if alive {
            occupied += 1;
            if holders.len() < 8 {
                holders.push(json!({"id":id,"name":row.get::<_,String>(4)?}))
            }
        } else if let Some(key) = row.get::<_, Option<String>>(1)? {
            stale.push((id, key))
        }
    }
    let free = limit.saturating_sub(occupied);
    let context = (free == 0).then(|| {
        json!({"queue":"global","limit":limit,"occupied":occupied,"holders":holders}).to_string()
    });
    Ok(View {
        free,
        stale,
        context,
    })
}
pub(super) fn reap(tx: &Transaction) -> Result<()> {
    for (id, key) in snapshot(tx)?.stale {
        tx.execute(
            "DELETE FROM CronConcurrencyLeases WHERE trigger_id=?1 AND token=?2",
            params![id, key],
        )?;
    }
    Ok(())
}
fn expired(task: &Task, queued: i64, time: i64) -> bool {
    task.wait > 0 && time >= queued.saturating_add(task.wait)
}
const ORDER:&str="SELECT w.trigger_id,w.token,w.owner,t.cron_id,t.queued_at,t.source IN ('manual','boot')
 FROM CronConcurrencyWaiters w JOIN CronTriggers t ON t.id=w.trigger_id
 LEFT JOIN Crontabs c ON c.id=t.cron_id
 LEFT JOIN CronTriggers previous ON previous.instance_id=c.last_instance_id AND previous.cron_id=c.id
 WHERE t.state='queued' AND COALESCE(t.stop_requested,0)=0
 AND NOT EXISTS(SELECT 1 FROM CronConcurrencyLeases l WHERE l.trigger_id=w.trigger_id)
 ORDER BY CASE WHEN t.queued_at<=?1 THEN 0 ELSE 1 END,
 CASE WHEN t.queued_at<=?1 THEN t.queued_at
 ELSE CASE WHEN c.last_execution_time>0 AND c.last_running_time IS NOT NULL THEN CASE
 WHEN c.last_instance_id IS NULL THEN MAX(0,c.last_running_time)*1000
 WHEN previous.state IN('finished','failed') AND previous.observed_at>=COALESCE(c.recovery_from,0)
 AND previous.command_started_at>=previous.started_at AND previous.finished_at>=previous.command_started_at
 THEN CAST((previous.finished_at-previous.command_started_at)/1000 AS INTEGER)*1000
 ELSE 10000 END ELSE 10000 END END,t.queued_at,t.observed_at,t.id";
fn pending(db: &Connection, owner: &str) -> Result<bool> {
    Ok(db
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM CronConcurrencyWaiters WHERE owner=?1)")?
        .query_row([owner], |r| r.get(0))?)
}

pub(super) async fn pump(
    db: &mut Connection,
    tasks: &Tasks,
    owner: &str,
    paths: &execution::Paths,
    children: &mut JoinSet<()>,
    timings: &super::timings::Timings,
) -> Result<bool> {
    if !pending(db, owner)? {
        return Ok(false);
    }
    let view = snapshot(db)?;
    // A full queue performs one read poll for the worker. No transaction is
    // opened for a write if neither deadlines nor occupancy changed.
    if let Some(ctx) = view.context.as_ref()
        && view.stale.is_empty()
    {
        let changes: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM CronConcurrencyWaiters w
 LEFT JOIN CronTriggers t ON t.id=w.trigger_id LEFT JOIN Crontabs c ON c.id=t.cron_id
 WHERE w.owner=?1 AND (t.state IS NOT 'queued' OR COALESCE(t.stop_requested,0)<>0 OR c.id IS NULL
 OR t.queue_live_context IS NOT ?2 OR (t.source IN ('manual','boot') AND NOT EXISTS(
 SELECT 1 FROM CronManualSubmissions m WHERE m.trigger_id=t.id AND json_extract(m.snapshot,'$.command')=c.command
 AND json_extract(m.snapshot,'$.recovery_from') IS c.recovery_from AND json_extract(m.snapshot,'$.isDisabled') IS c.isDisabled
 AND (c.allow_multiple_instances=1 OR c.queued_token=m.token)))
 OR (t.source NOT IN ('manual','boot') AND (c.isDisabled=1 OR t.queued_at<COALESCE(c.recovery_from,0)
 OR (c.max_queue_wait>0 AND t.queued_at+c.max_queue_wait*1000<=?3)))))",
            params![owner, ctx, now()],
            |r| r.get(0),
        )?;
        if !changes {
            return Ok(true);
        }
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let view = snapshot(&tx)?;
    for (id, key) in view.stale {
        tx.execute(
            "DELETE FROM CronConcurrencyLeases WHERE trigger_id=?1 AND token=?2",
            params![id, key],
        )?;
    }
    tx.execute("DELETE FROM CronConcurrencyWaiters WHERE owner=?1 AND NOT EXISTS(SELECT 1 FROM CronTriggers
 WHERE id=trigger_id AND state='queued' AND COALESCE(stop_requested,0)=0)",[owner])?;
    let at = now();
    let ready = tx
        .prepare_cached(ORDER)?
        .query_map([at - 30000], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, bool>(5)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut live = BTreeMap::new();
    let mut free = view.free;
    let mut launches = vec![];
    for (id, key, worker, cron, queued, is_manual) in ready {
        let remove = || {
            tx.execute(
                "DELETE FROM CronConcurrencyWaiters WHERE trigger_id=?1 AND token=?2",
                params![id, key],
            )
        };
        if worker != owner {
            let alive = if let Some(&seen) = live.get(&worker) {
                seen
            } else {
                let alive = receipts::dead_owner(&worker)?.is_none();
                live.insert(worker, alive);
                alive
            };
            if alive {
                free = free.saturating_sub(1)
            } else {
                remove()?;
            }
            continue;
        }
        let submitted = if is_manual {
            manual::task(&tx, cron, &id)?
        } else {
            None
        };
        let task = if is_manual {
            submitted.as_ref()
        } else {
            tasks.get(&cron)
        };
        let reason = match task {
            Some(t)
                if is_manual
                    || (Task::load(&tx, cron)?.as_ref() == Some(t) && queued >= t.revision) =>
            {
                if expired(t, queued, now()) {
                    Some("queue_timeout")
                } else {
                    None
                }
            }
            _ => Some("changed"),
        };
        if let Some(reason) = reason {
            skip(&tx, &id, reason)?;
            if is_manual {
                manual::clear_queue(&tx, &id)?;
            }
            remove()?;
            continue;
        }
        if free == 0 {
            if let Some(ctx) = &view.context {
                tx.execute("UPDATE CronTriggers SET queue_context=COALESCE(queue_context,?2),queue_live_context=?2
 WHERE id=?1 AND state='queued' AND queue_live_context IS NOT ?2",params![id,ctx])?;
            }
            continue;
        }
        let task = task.unwrap();
        if !task.multiple
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM CronTriggers WHERE cron_id=?1 AND state='running')
 OR EXISTS(SELECT 1 FROM Crontabs WHERE id=?1 AND status IN (0,3) AND pid>0)",
                [cron],
                |r| r.get::<_, bool>(0),
            )?
        {
            skip(&tx, &id, "overlap")?;
            if is_manual {
                manual::clear_queue(&tx, &id)?;
            }
        } else {
            let log = if is_manual {
                match manual::log(&tx, &paths.db, cron) {
                    Ok(file) => Some(file),
                    Err(e) => {
                        eprintln!("manual log unavailable for {cron}: {e}");
                        skip(&tx, &id, "log_error")?;
                        manual::clear_queue(&tx, &id)?;
                        remove()?;
                        continue;
                    }
                }
            } else {
                None
            };
            let launch = execution::bind(&tx, paths, task, &id, &key, owner, log)?;
            launches.push(launch);
            free -= 1;
        }
        remove()?;
    }
    tx.commit()?;
    for launch in launches {
        launch.authorize(db, children, timings).await
    }
    pending(db, owner)
}
