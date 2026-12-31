//! Share the existing budget with Node manual, system and scheduled workers.
//! The read probe never grants a permit. Selection, lease and supervisor
//! binding are rechecked inside the same SQLite IMMEDIATE transaction.
use super::{Result, Selection, Task, Tasks, execution, manual, now, receipts};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, io};
use tokio::task::JoinSet;

pub(in crate::panel) fn identity(pid: u32) -> io::Result<String> {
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
    if tx.prepare_cached("INSERT INTO CronTriggers(id,cron_id,source,state,owner,observed_at,queued_at,scheduled_at)
 VALUES(?1,?2,?3,'queued','rust-timer',?4,?4,?5)
 ON CONFLICT(id) DO UPDATE SET state='queued',source='recovery',owner='rust-timer',
 reason=NULL,resume_pending=NULL,finished_at=NULL,queued_at=excluded.queued_at,
 dequeued_at=NULL,queue_live_context=NULL,queue_context=NULL
 WHERE excluded.source='recovery' AND state='skipped' AND reason='restart' AND started_at IS NULL
 AND COALESCE(stop_requested,0)=0 AND command_identity IS NULL AND process_identity IS NULL")?.execute(params![id, task.id, source, queued, slot],
    )? == 0
    {
        return Ok(());
    }
    // Probe each partial index separately. An IN predicate scans this
    // task's entire history while the scheduler holds the writer lock.
    let (count, pending) = tx
        .prepare_cached(
            "SELECT COUNT(*),COALESCE(MAX(pending),0) FROM (
             SELECT 1 AS pending FROM CronTriggers WHERE cron_id=?1 AND id<>?2
              AND state='running' AND source IN ('node','recovery','system')
             UNION ALL
             SELECT queued_at>=?3 FROM CronTriggers WHERE cron_id=?1 AND id<>?2
              AND state='queued' AND source IN ('node','recovery','system'))",
        )?
        .query_row(params![task.id, id, task.revision], |r| {
            Ok((r.get::<_, u64>(0)?, r.get::<_, bool>(1)?))
        })?;
    if task.skip_pending && pending {
        return skip(tx, id, "pending");
    }
    // The existing timer admits one running plus five repeats per task.
    if count >= 6 {
        return skip(tx, id, "capacity");
    }
    if super::production::enabled()
        && crate::bootstrap::enabled()
        && std::env::var_os("QL_RUST_CROND_DIR").is_some()
        && super::spool::portable(task)
    {
        offer_system_slot(tx, id, task)?;
    }
    register(tx, id, owner)
}

// BusyBox has no persistent queue. Supply the old panel's recoverQueued
// reader with the original, unstarted slot. Its token and revision checks
// must still apply, and a real user submission always takes precedence.
fn offer_system_slot(tx: &Transaction, id: &str, task: &Task) -> Result<()> {
    let token = format!("rust-slot:{id}");
    tx.prepare_cached(
        "INSERT INTO CronManualSubmissions(trigger_id,token,snapshot)
         SELECT ?1,?2,json_object('id',id,'command',command,'name',name,
             'recovery_from',recovery_from,'isDisabled',isDisabled,
             'allow_multiple_instances',allow_multiple_instances)
         FROM Crontabs WHERE id=?3 AND isDisabled IS NOT 1 AND coalesce(recovery_from,0)=?4
         ON CONFLICT(trigger_id) DO NOTHING",
    )?
    .execute(params![id, token, task.id, task.revision])?;
    Ok(())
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
 WHERE state='queued' AND owner='rust-timer' AND source IN ('node','recovery','system')
 AND NOT EXISTS(SELECT 1 FROM CronManualSubmissions m WHERE m.trigger_id=CronTriggers.id)
 AND id IN(SELECT trigger_id FROM CronConcurrencyWaiters WHERE owner=?1)",params![owner,now()])?;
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
const ORDER: &str = "SELECT w.trigger_id,w.token,w.owner,t.cron_id,t.queued_at,t.source IN ('manual','boot'),
 CASE WHEN t.queued_at>?1 AND t.owner='rust-timer' AND t.source IN ('node','system')
 AND c.allow_multiple_instances IS NOT 1 AND NOT EXISTS(SELECT 1 FROM CronTriggers active
 WHERE active.cron_id=t.cron_id AND active.state='running') THEN t.scheduled_at END,
 CASE WHEN c.last_execution_time>0 AND c.last_running_time IS NOT NULL
 AND previous.state IN('finished','failed') AND previous.observed_at>=COALESCE(c.recovery_from,0)
 AND previous.command_started_at>=previous.started_at AND previous.finished_at>=previous.command_started_at
 THEN CAST(previous.finished_at-previous.command_started_at AS INTEGER) END AS elapsed_ms
 FROM CronConcurrencyWaiters w JOIN CronTriggers t ON t.id=w.trigger_id
 LEFT JOIN Crontabs c ON c.id=t.cron_id
 LEFT JOIN CronTriggers previous ON previous.instance_id=c.last_instance_id AND previous.cron_id=c.id
 WHERE t.state='queued' AND COALESCE(t.stop_requested,0)=0
 AND (?2=0 OR t.source IS NOT 'boot' OR COALESCE(c.schedule,'') NOT GLOB '@boot*')
 AND NOT EXISTS(SELECT 1 FROM CronConcurrencyLeases l WHERE l.trigger_id=w.trigger_id)
 ORDER BY CASE WHEN t.queued_at<=?1 THEN 0 ELSE 1 END,
 CASE WHEN t.queued_at<=?1 THEN t.queued_at
 WHEN c.last_execution_time>0 AND c.last_running_time IS NOT NULL AND c.last_instance_id IS NULL
 THEN MAX(0,c.last_running_time)*1000
 ELSE COALESCE((elapsed_ms/1000)*1000,10000) END,t.queued_at,t.observed_at,t.id";

struct Waiter {
    id: String,
    key: String,
    worker: String,
    cron: i64,
    queued: i64,
    is_manual: bool,
    slot: Option<i64>,
    elapsed_ms: Option<i64>,
}

fn ready_waiters(db: &Connection, at: i64, hold_boot: bool) -> rusqlite::Result<Vec<Waiter>> {
    db.prepare_cached(ORDER)?
        .query_map(params![at - 30000, hold_boot], |r| {
            Ok(Waiter {
                id: r.get(0)?,
                key: r.get(1)?,
                worker: r.get(2)?,
                cron: r.get(3)?,
                queued: r.get(4)?,
                is_manual: r.get(5)?,
                slot: r.get(6)?,
                elapsed_ms: r.get(7)?,
            })
        })?
        .collect()
}

// The shared Node budget ranks short jobs first for 30 seconds. A periodic
// job can miss several slots in that interval. Only the sole Rust owner may
// deviate from that ordering, and only for one place per admission pass.
fn promote_waiter(ready: &mut [Waiter], free: usize, owner: &str) {
    if free == 0 || free >= ready.len() || ready.iter().any(|w| w.worker != owner) {
        return;
    }
    let Some(first) = ready[..free].iter().position(|w| w.slot.is_some()) else {
        return;
    };
    // Preserve shortest-first within the same wave on a single permit.
    // With spare parallelism start one known long job alongside short jobs.
    let parallel = ready[first + 1..free].iter().any(|w| w.slot.is_some());
    let best = (first..ready.len())
        .filter(|&i| ready[i].slot.is_some())
        .min_by_key(|&i| {
            let w = &ready[i];
            let cost = if parallel {
                w.elapsed_ms.unwrap_or(0)
            } else {
                0
            };
            (w.queued, w.slot, std::cmp::Reverse(cost))
        })
        .unwrap_or(first);
    if best < free {
        return;
    }
    // Rotate only eligible positions. Aged, manual, boot, multi-instance
    // and recovery requests keep their exact positions in the budget.
    let mut pos = best;
    for i in (first..best).rev() {
        if ready[i].slot.is_some() {
            ready.swap(i, pos);
            pos = i;
        }
    }
}

// After a stall, two periods of a single job may both be in the
// admission window. Binding the first would make the second immediately
// conflict before either gate opens. Give that position to the next
// distinct eligible job, if any. Every job still goes through the same
// live overlap, deadline and revision checks below.
fn spread_periods(ready: &mut [Waiter], free: usize, owner: &str) {
    if free < 2
        || free >= ready.len()
        || ready[..free].iter().all(|w| w.queued == ready[0].queued)
        || ready.iter().any(|w| w.worker != owner)
    {
        return;
    }

    let mut selected = BTreeMap::new();
    let (admitted, rest) = ready.split_at_mut(free);
    let mut repeats = Vec::new();
    for (i, w) in admitted.iter().enumerate() {
        if let Some(slot) = w.slot {
            let (queued, previous) = *selected.entry(w.cron).or_insert((w.queued, slot));
            if w.queued > queued && slot > previous {
                repeats.push(i);
            }
        }
    }
    let mut candidates = rest.iter_mut();
    for pos in repeats {
        for w in candidates.by_ref() {
            if let Some(slot) = w.slot
                && let std::collections::btree_map::Entry::Vacant(entry) = selected.entry(w.cron)
            {
                entry.insert((w.queued, slot));
                std::mem::swap(&mut admitted[pos], w);
                break;
            }
        }
    }
}

fn pending(db: &Connection, owner: &str) -> Result<bool> {
    Ok(db
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM CronConcurrencyWaiters WHERE owner=?1)")?
        .query_row([owner], |r| r.get(0))?)
}

#[derive(PartialEq, Eq)]
pub(super) enum Pump {
    Idle,
    Waiting,
    ManualBacklog,
}

pub(super) async fn pump(
    db: &mut Connection,
    timers: &super::Timers,
    owner: &str,
    paths: &execution::Paths,
    children: &mut JoinSet<()>,
    timings: &super::timings::Timings,
    polling: bool,
    hold_boot: bool,
) -> Result<Pump> {
    if !pending(db, owner)? {
        return Ok(Pump::Idle);
    }
    // Only the periodic capacity poll expects no change. After an arrival
    // or settlement, inspect process identities once under the writer lock.
    if (polling || !crate::bootstrap::enabled())
        && let View {
            context: Some(ref ctx),
            ref stale,
            ..
        } = snapshot(db)?
        && stale.is_empty()
    {
        let changes: bool = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM CronConcurrencyWaiters w
 LEFT JOIN CronTriggers t ON t.id=w.trigger_id LEFT JOIN Crontabs c ON c.id=t.cron_id
 WHERE w.owner=?1 AND (t.state IS NOT 'queued' OR COALESCE(t.stop_requested,0)<>0 OR c.id IS NULL
 OR t.queue_live_context IS NOT ?2 OR (t.source IN ('manual','boot') AND NOT EXISTS(
 SELECT 1 FROM CronManualSubmissions m WHERE m.trigger_id=t.id AND json_extract(m.snapshot,'$.command')=c.command
 AND json_extract(m.snapshot,'$.recovery_from') IS c.recovery_from AND json_extract(m.snapshot,'$.isDisabled') IS c.isDisabled
 AND (c.allow_multiple_instances=1 OR c.queued_token=m.token)))
 OR (t.source NOT IN ('manual','boot') AND (c.isDisabled=1 OR t.queued_at<COALESCE(c.recovery_from,0)
 OR (c.max_queue_wait>0 AND t.queued_at+c.max_queue_wait*1000<=?3)))))")?.query_row(params![owner, ctx, now()],
            |r| r.get(0),
        )?;
        if !changes {
            return Ok(Pump::Waiting);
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
    tx.prepare_cached("DELETE FROM CronConcurrencyWaiters WHERE owner=?1 AND NOT EXISTS(SELECT 1 FROM CronTriggers
 WHERE id=trigger_id AND state='queued' AND COALESCE(stop_requested,0)=0)")?.execute([owner])?;
    // A drain has no synchronized calendar. Never infer freshness across
    // connections: check data_version inside this IMMEDIATE transaction.
    let current = super::production::enabled()
        && !super::draining()
        && timers.snapshot.as_ref().map(|s| s.0) == Some(super::data_version(&tx)?);
    // Keep the accepted boot trigger and its queue position. A held job
    // consumes no permit and never blocks manual or calendar work. The
    // dependency worker wakes us when the last startup operation settles.
    let mut ready = ready_waiters(&tx, now(), hold_boot)?;
    if hold_boot && ready.is_empty() {
        tx.commit()?;
        return Ok(Pump::Idle);
    }
    if super::production::enabled() {
        promote_waiter(&mut ready, view.free, owner);
        spread_periods(&mut ready, view.free, owner);
    }
    // Use the snapshot already needed for ordering, never a second count
    // query. This is a hint for the next control turn, not a permit.
    let wave = children.len() + view.free;
    let backlog = wave.max(1).saturating_mul(4);
    let crowded = ready.len() >= backlog
        && ready.iter().filter(|w| w.is_manual && w.worker == owner).nth(backlog - 1).is_some();
    let mut live = BTreeMap::new();
    let tasks = &timers.tasks;
    let mut free = view.free;
    let mut launches = vec![];
    let mut ready = ready.into_iter();
    while let Some(Waiter {
        id,
        key,
        worker,
        cron,
        queued,
        is_manual,
        ..
    }) = ready.next()
    {
        let remove = || {
            tx.prepare_cached(
                "DELETE FROM CronConcurrencyWaiters WHERE trigger_id=?1 AND token=?2",
            )?
            .execute(params![id, key])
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
                    || (((current && free == 0) || Task::load(&tx, cron)?.as_ref() == Some(t))
                        && queued >= t.revision) =>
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
                tx.prepare_cached("UPDATE CronTriggers SET queue_context=COALESCE(queue_context,?2),queue_live_context=?2
 WHERE id=?1 AND state='queued' AND queue_live_context IS NOT ?2")?.execute(params![id,ctx])?;
            }
            continue;
        }
        let task = task.unwrap();
        if !task.multiple
            && tx
                .prepare_cached(
                    "SELECT EXISTS(SELECT 1 FROM CronTriggers WHERE cron_id=?1 AND state='running')
 OR EXISTS(SELECT 1 FROM Crontabs WHERE id=?1 AND status IN (0,3) AND pid>0)",
                )?
                .query_row([cron], |r| r.get::<_, bool>(0))?
        {
            // A cold drain admits no new timer slots. Two accepted periods
            // can regain their permits together after a crash. Keep the
            // later one in place until the first settles, without taking
            // another permit or bypassing its revision and deadline checks.
            if !is_manual && super::draining() {
                continue;
            }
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
        // Only a dispatch which consumed the last permit may take this
        // shortcut. Already-saturated turns must still publish queue context.
        if free == 0
            && is_manual
            && !launches.is_empty()
            && ready.len() > 1
            && ready.as_slice().iter().all(|w| w.is_manual && w.worker == owner)
            && manual::current_tail(&tx, owner)?
        {
            break;
        }
    }
    tx.commit()?;
    for launch in launches {
        launch.authorize(db, children, timings).await
    }
    Ok(if !pending(db, owner)? {
        Pump::Idle
    } else if crowded && free == 0 {
        Pump::ManualBacklog
    } else {
        Pump::Waiting
    })
}

#[cfg(test)]
mod fairness_tests {
    use super::*;

    fn fixture() -> Result<Connection> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("../../db/sql/panel_schema.sql"))?;
        db.execute_batch(
            "WITH RECURSIVE ids(id) AS (VALUES(1) UNION ALL SELECT id+1 FROM ids WHERE id<6)
             INSERT INTO Crontabs(id,name,last_instance_id,last_execution_time,last_running_time,createdAt,updatedAt)
             SELECT id,'job'||id,id,1,1,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP FROM ids;
             INSERT INTO CronTriggers(id,cron_id,instance_id,source,state,observed_at,
                                      started_at,command_started_at,finished_at)
             SELECT 'prev'||id,id,id,'node','finished',50000,50000,50100,
                    50100+CASE WHEN id=6 THEN 2900 ELSE 300 END FROM Crontabs;
             INSERT INTO CronTriggers(id,cron_id,source,state,owner,observed_at,queued_at,scheduled_at)
             SELECT 'job'||id,id,'node','queued','rust-timer',99000,99000,99000 FROM Crontabs;
             INSERT INTO CronConcurrencyWaiters SELECT id,id,'owner' FROM CronTriggers WHERE state='queued';",
        )?;
        Ok(db)
    }

    #[test]
    fn dependency_restore_holds_only_boot_without_losing_position() -> Result<()> {
        let db = fixture()?;
        db.execute_batch(
            "UPDATE Crontabs SET schedule='@boot' WHERE id IN(1,2);
        UPDATE CronTriggers SET source='boot' WHERE id IN ('job1','job3');
        UPDATE CronTriggers SET source='manual' WHERE id='job2';",
        )?;
        let ids = |hold| -> Result<Vec<i64>> {
            Ok(ready_waiters(&db, 100000, hold)?
                .iter()
                .map(|w| w.cron)
                .collect())
        };
        let before = ids(false)?;
        assert!(before.contains(&1) && before.contains(&2) && before.contains(&3));
        assert_eq!(
            ids(true)?,
            before
                .iter()
                .copied()
                .filter(|id| *id != 1)
                .collect::<Vec<_>>()
        );
        assert_eq!(ids(false)?, before);
        Ok(())
    }

    fn order(db: &Connection, free: usize) -> Result<Vec<i64>> {
        let mut ready = ready_waiters(db, 100000, false)?;
        promote_waiter(&mut ready, free, "owner");
        Ok(ready.iter().map(|w| w.cron).collect())
    }

    #[test]
    fn spread_only_separately_queued_periods_with_alternatives() -> Result<()> {
        let db = fixture()?;
        db.execute_batch(
            "UPDATE CronTriggers SET source='manual' WHERE id='job3';
             UPDATE CronTriggers SET source='recovery' WHERE id='job4';",
        )?;
        let order = |free, queued, slot, owner: &str| -> Result<Vec<String>> {
            let mut ready = ready_waiters(&db, 100000, false)?;
            ready[1].cron = ready[0].cron;
            ready[1].queued = queued;
            ready[1].slot = slot;
            ready[5].worker = owner.into();
            spread_periods(&mut ready, free, "owner");
            Ok(ready.into_iter().map(|w| w.id).collect())
        };
        let original = ["job1", "job2", "job3", "job4", "job5", "job6"];
        // Manual and recovery positions cannot be borrowed.
        assert_eq!(
            order(2, 99900, Some(99900), "owner")?,
            ["job1", "job5", "job3", "job4", "job2", "job6"]
        );
        for free in [0, 1, 6, 7] {
            assert_eq!(order(free, 99900, Some(99900), "owner")?, original);
        }
        assert_eq!(order(2, 99900, Some(99900), "foreign")?, original);
        assert_eq!(order(2, 99900, None, "owner")?, original);
        assert_eq!(order(2, 99000, Some(99900), "owner")?, original);
        assert_eq!(order(2, 99900, Some(99000), "owner")?, original);
        Ok(())
    }

    #[test]
    fn a_backlog_cannot_borrow_the_same_alternative_twice() -> Result<()> {
        let db = fixture()?;
        let mut ready = ready_waiters(&db, 100000, false)?;
        for (i, job) in ready.iter_mut().enumerate() {
            job.cron = [1, 2, 1, 2, 3, 3][i];
            job.queued += i as i64;
            job.slot = Some(job.queued);
        }
        spread_periods(&mut ready, 4, "owner");
        assert_eq!(
            ready.iter().map(|w| w.cron).collect::<Vec<_>>(),
            [1, 2, 3, 2, 1, 3]
        );
        assert_eq!(ready[2].id, "job5");
        assert_eq!(ready[3].id, "job4");
        Ok(())
    }

    #[test]
    fn single_instance_heavy_job_gets_one_parallel_place() -> Result<()> {
        let db = fixture()?;
        let original = vec![1, 2, 3, 4, 5, 6];
        for free in [0, 1, 6, 7] {
            assert_eq!(order(&db, free)?, original);
        }
        assert_eq!(order(&db, 2)?, [6, 1, 2, 3, 4, 5]);
        db.execute("UPDATE Crontabs SET recovery_from=60000 WHERE id=6", [])?;
        assert_eq!(order(&db, 2)?, original);
        db.execute(
            "UPDATE Crontabs SET recovery_from=0,allow_multiple_instances=1 WHERE id=6",
            [],
        )?;
        assert_eq!(order(&db, 2)?, original);
        Ok(())
    }

    #[test]
    fn older_wave_beats_new_short_jobs_without_moving_protected_work() -> Result<()> {
        let db = fixture()?;
        db.execute_batch(
            "UPDATE CronTriggers SET queued_at=93000,scheduled_at=93000 WHERE id='job6';
             UPDATE CronTriggers SET queued_at=70000 WHERE id='job1';
             UPDATE CronTriggers SET source='manual' WHERE id='job3';
             UPDATE CronTriggers SET source='recovery' WHERE id='job4';
             UPDATE CronTriggers SET source='boot' WHERE id='job5';",
        )?;
        assert_eq!(order(&db, 1)?, [1, 2, 3, 4, 5, 6]);
        assert_eq!(order(&db, 2)?, [1, 6, 3, 4, 5, 2]);
        db.execute(
            "DELETE FROM CronConcurrencyWaiters WHERE trigger_id='job1'",
            [],
        )?;
        assert_eq!(order(&db, 1)?, [6, 3, 4, 5, 2]);
        db.execute(
            "UPDATE CronConcurrencyWaiters SET owner='node' WHERE trigger_id='job4'",
            [],
        )?;
        assert_eq!(order(&db, 2)?, [2, 3, 4, 5, 6]);
        Ok(())
    }

    #[test]
    fn running_cancelled_and_leased_jobs_cannot_take_the_early_place() -> Result<()> {
        let db = fixture()?;
        db.execute_batch(
            "INSERT INTO CronTriggers(id,cron_id,source,state,owner,observed_at)
             VALUES('running',6,'node','running','rust-timer',97000);
             UPDATE CronTriggers SET queued_at=98000 WHERE id='job6';
             UPDATE CronTriggers SET stop_requested=1 WHERE id='job1';
             INSERT INTO CronConcurrencyLeases(trigger_id,token,owner) VALUES('job2','token','owner');",
        )?;
        assert_eq!(order(&db, 2)?, [3, 4, 5, 6]);
        db.execute("DELETE FROM CronTriggers WHERE id='running'", [])?;
        assert_eq!(order(&db, 2)?, [6, 3, 4, 5]);
        Ok(())
    }

    #[test]
    fn active_checks_respect_replay_revision_and_repeat_limit() -> Result<()> {
        let mut db = fixture()?;
        let tx = db.transaction()?;
        let mut task = Task {
            id: 1,
            command: "true".into(),
            rules: vec!["*/6 * * * * *".into()],
            revision: 100000,
            catchup: 0,
            wait: 0,
            skip_pending: true,
            multiple: false,
        };
        let submit = |task: &Task, id: &str| -> Result<Option<String>> {
            publish(&tx, task, id, 101000, 101000, "owner", "node")?;
            Ok(
                tx.query_row("SELECT reason FROM CronTriggers WHERE id=?1", [id], |r| {
                    r.get(0)
                })?,
            )
        };
        // An older queued revision counts towards capacity but not pending.
        assert!(super::super::durable::busy(&tx, 1, true, None)?);
        assert!(!super::super::durable::busy(&tx, 1, false, None)?);
        assert_eq!(submit(&task, "fresh")?, None);
        assert_eq!(submit(&task, "repeat")?.as_deref(), Some("pending"));
        tx.execute(
            "UPDATE CronTriggers SET source='manual' WHERE id='fresh'",
            [],
        )?;
        tx.execute(
            "UPDATE CronTriggers SET source='recovery' WHERE id='job1'",
            [],
        )?;
        assert!(super::super::durable::busy(&tx, 1, false, None)?);
        let pulse_busy = |replay, epoch| super::super::durable::busy(&tx, 1, replay, Some(epoch));
        assert!(pulse_busy(false, 99000)?);
        assert!(pulse_busy(true, 98000)?);
        assert!(!pulse_busy(false, 98000)?);
        tx.execute(
            "UPDATE CronTriggers SET scheduled_at=39000 WHERE id='job1'",
            [],
        )?;
        assert!(pulse_busy(false, 38000)?);
        tx.execute(
            "UPDATE CronTriggers SET scheduled_at=99000 WHERE id='job1'",
            [],
        )?;
        tx.execute(
            "UPDATE CronTriggers SET state='running' WHERE id='job1'",
            [],
        )?;
        assert!(super::super::durable::busy(&tx, 1, false, None)?);
        assert!(pulse_busy(false, 98000)?);
        assert_eq!(submit(&task, "running")?.as_deref(), Some("pending"));
        task.skip_pending = false;
        for n in 1..=5 {
            assert_eq!(submit(&task, &format!("more-{n}"))?, None);
        }
        assert_eq!(submit(&task, "full")?.as_deref(), Some("capacity"));
        task.skip_pending = true;
        assert_eq!(submit(&task, "both")?.as_deref(), Some("pending"));
        tx.execute(
            "UPDATE CronTriggers SET state='finished' WHERE cron_id=1",
            [],
        )?;
        assert!(!super::super::durable::busy(&tx, 1, true, None)?);
        Ok(())
    }
}
