//! Independent experimental worker. Registration is by explicit task ID.
//! Uses develop's existing SQLite schema and supervisor authorization pipe.
mod calendar;
pub(in crate::panel) mod diagnostics;
#[cfg(test)]
mod incremental_tests;
pub(in crate::panel) use control::execution_id;
mod control;
mod legacy_drain;
pub(crate) use legacy_drain::{check_drain, draining};
mod durable;
mod execution;
#[cfg(target_os = "linux")]
use super::executor as supervisor;
mod handoff;
mod manual;
mod production;
pub(super) mod queue;
mod refresh;
mod spool;
mod stop;
mod takeover;
mod timings;
pub(crate) use control::{Control, Inbox, channel, routes};

use super::{
    compat::{Result, command},
    receipts,
};
use calendar::Calendar;
use ring::digest::{SHA256, digest};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, BufRead},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    signal::unix::{SignalKind, signal},
    task::JoinSet,
};

pub(crate) fn system_log_folder(command: &str, id: i64) -> String {
    manual::log_folder(command, id)
}

pub(crate) fn next_subscription(rule: &str, after: i64) -> Option<i64> {
    Calendar::parse(rule)?.next(after)
}
pub(crate) fn preview() -> Result<()> {
    for line in io::stdin().lock().lines() {
        let v: Value = serde_json::from_str(&line?)?;
        let count = v["count"].as_u64().unwrap_or(1).min(1000);
        let mut after = v["after"].as_i64().ok_or("missing cursor")?;
        let mut slots = vec![];
        if let Some(rule) = v["schedule"].as_str().and_then(Calendar::parse) {
            for _ in 0..count {
                let Some(slot) = rule.next(after) else { break };
                slots.push(slot);
                after = slot;
            }
        }
        println!("{}", json!(slots));
    }
    Ok(())
}
pub(super) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
fn slot_id(id: i64, index: usize, rule: &str, time: i64) -> String {
    let tuple = json!([id.to_string(), index, rule, time]).to_string();
    data_encoding::HEXLOWER.encode(digest(&SHA256, tuple.as_bytes()).as_ref())
}
#[derive(Debug, PartialEq)]
struct Task {
    id: i64,
    command: String,
    rules: Vec<String>,
    revision: i64,
    catchup: i64,
    wait: i64,
    skip_pending: bool,
    multiple: bool,
}
impl Task {
    fn load(db: &Connection, id: i64) -> Result<Option<Self>> {
        let task = db
            .prepare_cached(
                "SELECT * FROM Crontabs WHERE id=?1 AND isDisabled IS NOT 1
 AND schedule IS NOT NULL AND schedule NOT GLOB '@boot*' AND schedule NOT GLOB '@once*'",
            )?
            .query_row([id], |r| {
                let revision = r.get::<_, Option<u64>>("recovery_from")?;
                let mut rules = vec![r.get("schedule")?];
                if let Some(raw) = r.get::<_, Option<String>>("extra_schedules")? {
                    let extra: Option<Vec<Value>> =
                        serde_json::from_str(&raw).map_err(|_| rusqlite::Error::InvalidQuery)?;
                    for item in extra.unwrap_or_default() {
                        rules.push(
                            item["schedule"]
                                .as_str()
                                .ok_or(rusqlite::Error::InvalidQuery)?
                                .to_owned(),
                        );
                    }
                }
                Ok(Self {
                    id,
                    command: command(r, id, revision)?,
                    rules,
                    revision: revision.unwrap_or_default() as i64,
                    catchup: r
                        .get::<_, Option<u32>>("catchup_seconds")?
                        .unwrap_or_default() as i64
                        * 1000,
                    wait: r
                        .get::<_, Option<u32>>("max_queue_wait")?
                        .unwrap_or_default() as i64
                        * 1000,
                    skip_pending: r
                        .get::<_, Option<bool>>("skip_if_pending")?
                        .unwrap_or(false),
                    multiple: r.get::<_, Option<i64>>("allow_multiple_instances")? == Some(1),
                })
            })
            .optional()?;
        Ok(task)
    }
    fn owns(&self, id: &str, slot: i64, queued: i64) -> bool {
        queued >= self.revision
            && self
                .rules
                .iter()
                .enumerate()
                .any(|(i, r)| slot_id(self.id, i, r, slot) == id)
    }
}
type Tasks = BTreeMap<i64, Task>;
type Selection = BTreeSet<i64>;
fn selected(scope: &str) -> Result<Selection> {
    let mut ids = Selection::new();
    for part in scope.split(',') {
        let id: i64 = part.parse()?;
        if id <= 0 || !ids.insert(id) {
            return Err("expected distinct positive task IDs".into());
        }
    }
    Ok(ids)
}

#[derive(Default)]
struct Timers {
    initialized: bool,
    snapshot: Option<(i64, String)>,
    published: bool,
    once: BTreeMap<i64, i64>,
    replay_until: i64,
    tasks: Tasks,
    // A slot has two lookup orders: dispatch by deadline, edits by task/rule.
    next: BTreeSet<(i64, i64, usize)>,
    cursors: BTreeMap<(i64, usize), i64>,
    parsed: BTreeMap<String, (Calendar, usize)>,
    pulses: BTreeMap<i64, String>,
    pulses_changed: bool,
}
impl Timers {
    // Build a complete replacement before publishing. No timer is armed for a
    // malformed rule, and no previously active timer is lost on a failed reload.
    fn load(
        db: &mut Connection,
        scope: &Selection,
        owner: &str,
        previous: &Self,
        all: bool,
    ) -> Result<Self> {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = Self::stage(&tx, scope, owner, previous)?;
        audit(&tx, scope, &result, all)?;
        tx.commit()?;
        Ok(result)
    }

    fn stage(
        tx: &rusqlite::Transaction<'_>,
        scope: &Selection,
        owner: &str,
        previous: &Self,
    ) -> Result<Self> {
        Self::stage_scope(tx, scope, owner, previous, None)
    }

    fn stage_scope(
        tx: &rusqlite::Transaction<'_>,
        scope: &Selection,
        owner: &str,
        previous: &Self,
        single: Option<i64>,
    ) -> Result<Self> {
        let at = now();
        let initial = !previous.initialized;
        // A definition edit already holds IMMEDIATE. Remove only this task's
        // old cursor rows (including any dropped extra rules) in that transaction.
        let restore = if let Some(id) = single {
            debug_assert!(!initial && scope.len() == 1 && scope.contains(&id));
            if durable::enabled() {
                tx.execute("DELETE FROM RustCronCursors WHERE cron_id=?1", [id])?;
            }
            durable::Resume::default()
        } else {
            durable::Resume::read(tx, initial)?
        };
        let tz = zone();
        let mut result = Timers {
            initialized: true,
            snapshot: Some((data_version(tx)?, tz.clone())),
            once: durable::deadlines_for(tx, single)?,
            pulses_changed: true,
            replay_until: if initial && durable::enabled() {
                at
            } else {
                previous.replay_until
            },
            ..Timers::default()
        };
        if initial && durable::enabled() {
            durable::boot(tx, owner)?;
        }
        // A write to an unrelated table or task must not advance the cursor
        // past a due slot. Only changed rules start from the new wall clock.
        for &id in scope {
            let Some(task) = Task::load(tx, id)? else {
                continue;
            };
            if spool::portable(&task) {
                result.pulses.insert(id, task.rules[0].clone());
            }
            for (i, rule) in task.rules.iter().enumerate() {
                let (calendar, users) = match result.parsed.entry(rule.clone()) {
                    std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::btree_map::Entry::Vacant(e) => {
                        let parsed = Calendar::parse(rule)
                            .ok_or_else(|| format!("invalid cron for task {id} rule {i}"))?;
                        e.insert((parsed, 0))
                    }
                };
                *users += 1;
                // A restart only replays slots allowed by the per-rule look-back below.
                let next = previous
                    .cursors
                    .get(&(id, i))
                    .copied()
                    .filter(|_| previous.tasks.get(&id) == Some(&task))
                    .or_else(|| calendar.next(at))
                    .ok_or_else(|| format!("no next slot for task {id} rule {i}"))?;
                if durable::enabled() {
                    durable::save(tx, &task, i, next, &tz)?;
                }
                result.next.insert((next, id, i));
                result.cursors.insert((id, i), next);
            }
            result.tasks.insert(id, task);
        }
        queue::restore(tx, &result.tasks, &previous.tasks, scope, owner, at)?;
        // Already-admitted work is recovered above independently of the
        // look-back setting. Unobserved slots are only considered at startup.
        if !initial {
            return Ok(result);
        }
        for task in result.tasks.values() {
            if task.catchup == 0 || task.revision == 0 {
                continue;
            }
            for (index, rule) in task.rules.iter().enumerate() {
                let since = task.revision.max(at - task.catchup);
                if let Some(slot) = result.parsed[rule].0.latest(since, at) {
                    if restore
                        .slots
                        .get(&(task.id, index))
                        .is_some_and(|(r, v, next)| {
                            r == rule && *v == task.revision && *next > slot
                        })
                    {
                        continue;
                    }
                    queue::publish(
                        tx,
                        task,
                        &slot_id(task.id, index, rule, slot),
                        slot,
                        at,
                        owner,
                        "recovery",
                    )?;
                }
            }
        }
        Ok(result)
    }

    // Publish only after the caller commits. Unaffected slots, including
    // overdue slots, must keep their exact heap timestamps.
    fn install_one(&mut self, id: i64, mut staged: Self) {
        if let Some(old) = self.tasks.remove(&id) {
            for (index, rule) in old.rules.iter().enumerate() {
                if let Some(at) = self.cursors.remove(&(id, index)) {
                    self.next.remove(&(at, id, index));
                }
                if let Some((_, users)) = self.parsed.get_mut(rule) {
                    *users -= 1;
                    if *users == 0 {
                        self.parsed.remove(rule);
                    }
                }
            }
        }
        if let Some(task) = staged.tasks.remove(&id) {
            self.tasks.insert(id, task);
        }
        for (rule, (calendar, count)) in staged.parsed {
            self.parsed.entry(rule).or_insert((calendar, 0)).1 += count;
        }
        self.cursors.extend(staged.cursors);
        self.next.extend(staged.next);
        self.once.remove(&id);
        self.once.extend(staged.once);
        self.pulses_changed = !self.published || self.pulses.get(&id) != staged.pulses.get(&id);
        self.pulses.remove(&id);
        self.pulses.extend(staged.pulses);
        self.published = false;
    }

    fn special_due(&mut self, db: &mut Connection, owner: &str, at: i64) -> Result<bool> {
        if !self.once.values().any(|time| *time <= at) {
            return Ok(false);
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        durable::submit_due(&tx, owner, at)?;
        let once = durable::deadlines(&tx)?;
        tx.commit()?;
        self.once = once;
        Ok(true)
    }
    fn due(
        &mut self,
        db: &mut Connection,
        owner: &str,
        at: i64,
        spool: Option<&spool::Spool>,
    ) -> Result<bool> {
        if !self.next.first().is_some_and(|entry| entry.0 <= at) {
            return Ok(false);
        }
        // Only advance the deadline index after a successful commit. Register the whole
        // ready burst before allocating its first permit.
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let tz = zone();
        let mut popped = vec![];
        let mut replacements = vec![];
        let result = (|| -> Result<()> {
            while let Some(&(mut time, id, i)) = self.next.first() {
                if time > at || replacements.len() >= 1024 {
                    break;
                }
                popped.push(self.next.pop_first().unwrap());
                let task = &self.tasks[&id];
                let rule = &task.rules[i];
                let current = Task::load(&tx, id)?.as_ref() == Some(task);
                let mut count = 0;
                while time <= at && count < 256 {
                    if current {
                        let source = if let Some(spool) = spool {
                            let Some(source) = spool.signal(task, time, at) else {
                                break;
                            };
                            source
                        } else {
                            "node"
                        };
                        // Never turn a long outage into an artificial burst of
                        // capacity/overlap skips. Let live rules keep their policy.
                        // Recovery itself can take longer than the six-entry
                        // queue. Include slots that elapsed while draining it.
                        // A BusyBox minute is live even if its pulse arrives after
                        // one second or the calendar has to supply the missing hint.
                        // A closed minute and pre-boot work still drain in order.
                        let pulse = source != "node";
                        let period = if pulse { 60_000 } else { 1_000 };
                        let replay = time <= self.replay_until
                            || (durable::enabled() && at - time >= period);
                        if durable::enabled()
                            && durable::busy(&tx, id, replay, pulse.then_some(self.replay_until))?
                        {
                            break;
                        }
                        queue::publish(
                            &tx,
                            task,
                            &slot_id(id, i, rule, time),
                            time,
                            at,
                            owner,
                            if replay { "recovery" } else { source },
                        )?;
                    }
                    time = self.parsed[rule]
                        .0
                        .next(if current { time } else { at })
                        .ok_or("invalid timer horizon")?;
                    count += 1;
                }
                if current && durable::enabled() && count > 0 {
                    durable::save(&tx, task, i, time, &tz)?;
                }
                replacements.push((time, id, i));
            }
            tx.commit()?;
            Ok(())
        })();
        if let Err(e) = result {
            self.next.extend(popped);
            return Err(e);
        }
        // Keep the reverse lookup at its old value on transaction failure.
        for &(at, id, i) in &replacements {
            self.cursors.insert((id, i), at);
        }
        self.next.extend(replacements);
        Ok(true)
    }
}

// Separate the two states so SQLite can use both partial indexes. The
// Selection set already deduplicates tasks that still have an active slot.
fn selection(db: &Connection, scope: &str, all: bool) -> Result<Selection> {
    if !all {
        return selected(scope);
    }
    Ok(db
        .prepare_cached(
            "SELECT id FROM Crontabs WHERE id>0
             UNION ALL SELECT cron_id FROM CronTriggers WHERE owner='rust-timer' AND state='queued'
             UNION ALL SELECT cron_id FROM CronTriggers WHERE owner='rust-timer' AND state='running'",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

// Check for missing waiters after every settlement. Unary + disqualifies
// the scheduled_at range index for this NULL check. Otherwise SQLite can
// visit the entire slot history even when the queued index is empty.
const MISSING_WAITER: &str = "SELECT EXISTS(
    SELECT 1 FROM CronTriggers t WHERE t.owner='rust-timer' AND t.state='queued'
    AND +t.scheduled_at IS NOT NULL AND t.source IN ('node','system','recovery')
    AND NOT EXISTS(SELECT 1 FROM CronConcurrencyWaiters w WHERE w.trigger_id=t.id))";

#[cfg(test)]
const OUTSTANDING: &str = "SELECT
    EXISTS(SELECT 1 FROM CronTriggers WHERE owner='rust-timer' AND state='queued')
    OR EXISTS(SELECT 1 FROM CronTriggers WHERE owner='rust-timer' AND state='running')";

#[test]
fn live_slot_checks_ignore_history_and_preserve_recovery_scope() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../db/sql/panel_schema.sql"))?;
    db.execute_batch(
        "INSERT INTO Crontabs(id,name,createdAt,updatedAt) VALUES(1,'one',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
         INSERT INTO CronTriggers(id,cron_id,source,state,owner,observed_at,scheduled_at) VALUES
         ('old',2,'node','finished','rust-timer',1,1),
         ('foreign',3,'node','queued','node',1,1);",
    )?;
    let exists = |sql| db.query_row(sql, [], |r| r.get::<_, bool>(0));
    assert!(!exists(MISSING_WAITER)? && !exists(OUTSTANDING)?);
    assert_eq!(selection(&db, "all", true)?, Selection::from([1]));
    db.execute_batch(
        "INSERT INTO CronTriggers(id,cron_id,source,state,owner,observed_at,scheduled_at) VALUES
         ('manual',1,'manual','queued','rust-timer',1,1),
         ('missing',4,'node','queued','rust-timer',1,NULL),
         ('running',5,'node','running','rust-timer',1,1),
         ('ready',5,'system','queued','rust-timer',1,1);
         INSERT INTO CronConcurrencyWaiters(trigger_id,token,owner) VALUES('ready','t','worker');",
    )?;
    assert_eq!(selection(&db, "all", true)?, Selection::from([1, 4, 5]));
    assert_eq!(selection(&db, "2", false)?, Selection::from([2]));
    assert!(!exists(MISSING_WAITER)? && exists(OUTSTANDING)?);
    db.execute(
        "UPDATE CronTriggers SET scheduled_at=0,source='recovery' WHERE id='missing'",
        [],
    )?;
    assert!(exists(MISSING_WAITER)?);
    db.execute(
        "UPDATE CronTriggers SET state='finished' WHERE state='queued'",
        [],
    )?;
    assert!(!exists(MISSING_WAITER)? && exists(OUTSTANDING)?);
    let plan = db
        .prepare(&format!("EXPLAIN QUERY PLAN {MISSING_WAITER}"))?
        .query_map([], |r| r.get::<_, String>(3))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert!(
        plan.iter().any(|s| s.contains("cron_trigger_queued_task")),
        "{plan:?}"
    );
    Ok(())
}

fn data_version(db: &Connection) -> rusqlite::Result<i64> {
    db.prepare_cached("PRAGMA data_version")?
        .query_row([], |r| r.get(0))
}

pub(crate) async fn run(
    path: &Path,
    spec: &str,
    mut control: Option<Inbox>,
    initialized: tokio::sync::oneshot::Sender<crate::startup::log::Ready>,
) -> Result<()> {
    use crate::startup::log::Ready;
    use crate::panel::operations::system_logs::{event, info, text};
    let mut retrying = false;
    if production::enabled() && (control.is_none() || spec != "all") {
        return Err("invalid production scheduler role".into());
    }
    let all = control.is_some() && spec == "all";
    if super::demo() && (!all || !crate::bootstrap::enabled() || draining()) {
        return Err("demo requires a standalone panel without a handoff".into());
    }
    let paths = execution::Paths::new(path)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(path.with_extension("rust-timer.lock"))?;
    lock.try_lock()
        .map_err(|_| "native timer already owns this database")?;
    let owner = queue::identity(std::process::id())?;
    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.busy_timeout(Duration::from_secs(2))?;
    // Only the scheduler's single writer keeps the hot admission, binding
    // and receipt statements. Each use still reads the current transaction.
    db.set_prepared_statement_cache_capacity(48);
    let standalone = crate::bootstrap::enabled() && control.is_some();
    if standalone {
        // Retain the rollback journal protocol and EXTRA durability. Reuse the
        // zero-length file instead of unlinking it on every scheduler commit.
        db.pragma_update(None, "journal_mode", "TRUNCATE")?;
    }
    db.execute_batch("PRAGMA synchronous=EXTRA; PRAGMA foreign_keys=ON;")?;
    let mut hup = signal(SignalKind::hangup())?;
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut seen = data_version(&db)?;
    production::check(&db)?;
    durable::initialize(&db, all)?;
    if super::demo() {
        // Keep the database lock and authenticated control channel, but do
        // not take over cron, reconcile live jobs, dispatch workers or arm timers.
        let inbox = control.as_mut().ok_or("missing demo control channel")?;
        let mut scope = Selection::default();
        let mut timers = Timers::default();
        let _ = initialized.send(Ready::Demo);
        loop {
            tokio::select! {
                _=term.recv()=>return Ok(()),
                _=interrupt.recv()=>return Ok(()),
                request=inbox.recv()=>{
                    let Some(request)=request else { return Ok(()) };
                    control::handle(request,&mut db,&mut scope,all,&mut timers,&owner,true,&paths);
                }
            }
        }
    }
    let spool = spool::Spool::open()?;
    let handoff = handoff::Handoff::take(&db, &paths.db, all, spool.as_ref())?;
    production::retire(&db, &paths.db)?;
    let mut daemon: Option<production::Daemon> = None;
    let mut scope = selection(&db, spec, all)?;
    let mut inherited = execution::settle(path, &mut db, &scope, &owner).await?;
    if standalone && !inherited.is_empty() {
        crate::startup::log::warn(
            &format!("正在核对 {} 个继承的任务进程", inherited.len()),
            &format!("Reconciling {} inherited task processes", inherited.len()),
        );
    }
    if draining() {
        let guard = handoff.as_ref().ok_or("missing offline scheduler lease")?;
        let inbox = control.as_mut().ok_or("missing local report channel")?;
        if !standalone || !all || !inherited.is_empty() {
            return Err("legacy drain requires an exclusive, stopped source".into());
        }
        return legacy_drain::drain(&mut db, scope, &owner, &paths, guard, inbox).await;
    }
    let mut timers = Timers::load(&mut db, &scope, &owner, &Timers::default(), all)?;
    manual::restore(&mut db, &scope, &owner)?;
    let mut subscriptions = crate::panel::operations::subscriptions::Worker::start(&mut db, path)?;
    let mut dependencies = crate::panel::operations::dependencies::Worker::start(&mut db, path)?;
    if crate::bootstrap::enabled() {
        crate::panel::operations::system::restore_cleanup(&db)?;
    }
    if control.is_none() {
        println!(
            "{}",
            json!({"ready":true,"tasks":timers.tasks.len(),"rules":timers.next.len()})
        );
    }
    if standalone {
        startup_hooks();
    }
    let mut watcher = refresh::Refresh::new(&paths.db);
    let mut refresh = false;
    let mut valid = true;
    let mut cancellations = stop::Pending::default();
    let mut cancelling = true;
    let mut children = JoinSet::<()>::new();
    let mut timings = timings::Timings::new();
    let mut repoll = None;
    let mut stopping = false;
    let mut pumping = true;
    let mut manual_backlog = false;
    let mut next_submission = None;
    let mut settle = false;
    let mut initialized = Some(initialized);
    let health_wake = control.as_ref().map(Inbox::health_wake).unwrap_or_default();
    loop {
        if let Some(guard) = &handoff {
            guard.check()?;
        }
        // A burst can keep the writer busy across several independent commits.
        // Answer queued health checks between phases, never inside a transaction.
        if !stopping && let Some(inbox) = control.as_mut() {
            inbox.probes(&db, valid, handoff.as_ref())?;
        }
        let tick = async {
            // A probe, timer or start stamp can win select! even when
            // several children have exited. Drain them before flushing
            // timestamps and deciding whether to reuse a permit.
            while children.try_join_next().is_some() {
                settle = true;
            }
            timings.flush(&mut db)?;
            // Children of a killed worker have no local wait handle. Watch
            // only these inherited identities and stop polling on their exit.
            for birth in &inherited {
                if receipts::dead_owner(birth)?.is_some() {
                    settle = true;
                    break;
                }
            }
            if refresh || stopping {
                // data_version only advances on other connections. Never
                // advance seen past the snapshot used by either worker.
                let current = data_version(&db)?;
                if let Some(worker) = dependencies.as_mut() {
                    let waiting = worker.restoring();
                    worker.tick(&mut db, current, stopping)?;
                    if waiting && !worker.restoring() && !stopping {
                        pumping = true;
                        repoll = None;
                    }
                }
                if let Some(worker) = subscriptions.as_mut() {
                    worker.tick(&mut db, current, stopping)?;
                }
                refresh = false;
                if !stopping {
                    let busy = !valid
                        || daemon.as_ref().is_some_and(production::Daemon::polling)
                        || dependencies.as_ref().is_some_and(|w| w.busy())
                        || subscriptions.as_ref().is_some_and(|w| w.busy());
                    watcher.arm(busy, subscriptions.as_ref().map(|w| w.deadline()));
                }
                if !stopping && (seen != current || !valid) {
                    let replacement = selection(&db, spec, all)?;
                    // Most external commits only change command telemetry. Do not
                    // recompile calendars or take a write lock for those.
                    let unchanged = valid
                        && replacement == scope
                        && timers.once == durable::deadlines(&db)?
                        && replacement.iter().all(|&id| {
                            Task::load(&db, id).is_ok_and(|t| t.as_ref() == timers.tasks.get(&id))
                        });
                    if unchanged {
                        if let Some((version, _)) = timers.snapshot.as_mut() {
                            *version = current;
                        }
                        seen = current;
                    } else {
                        match Timers::load(&mut db, &replacement, &owner, &timers, all) {
                            Ok(next) => {
                                scope = replacement;
                                timers = next;
                                seen = current;
                                repoll = None;
                                valid = true;
                                pumping = true;
                            }
                            Err(e) => {
                                watcher.arm(true, None);
                                if valid {
                                    event("error", text("调度计划重新加载失败", "Scheduler reload rejected"));
                                    eprintln!("scheduler reload rejected: {e}")
                                }
                                valid = false;
                            }
                        }
                    }
                }
            }
            if !stopping
                && production::enabled()
                && let Some(system) = &spool
            {
                if !timers.published {
                    system.install(&timers.pulses, timers.pulses_changed, &db)?;
                    timers.published = true;
                }
                if daemon.as_mut().map(|d| d.alive()).transpose()? != Some(true) {
                    let restarting = daemon.is_some();
                    daemon = Some(production::Daemon::launch(system)?);
                    if restarting {
                        event("warn", text("系统 crond 异常退出，已重新启动", "System crond exited and was restarted"));
                    } else {
                        info("系统 crond 已启动", "System crond started");
                    }
                }
            }
            if !timers.published
                && let Some(system) = &spool
            {
                match system.install(&timers.pulses, timers.pulses_changed, &db) {
                    Ok(()) => timers.published = true,
                    Err(err) => {
                        event("warn", text("系统计划发布失败，使用内置调度", "Crond publication failed, using calendar fallback"));
                        eprintln!("crond publish failed, using calendar fallback: {err}");
                        timers.published = true;
                        valid = false;
                    }
                }
            }
            if cancelling {
                cancelling = cancellations.advance(&db, &scope, &paths)?;
                settle |= cancelling;
            }
            if settle {
                next_submission = None;
                if !stopping && let Some(inbox) = control.as_mut() {
                    inbox.probes(&db, valid, handoff.as_ref())?;
                }
                inherited = execution::settle(path, &mut db, &scope, &owner).await?;
                manual::restore(&mut db, &scope, &owner)?;
                if db
                    .prepare_cached(MISSING_WAITER)?
                    .query_row([], |r| r.get::<_, bool>(0))?
                {
                    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                    queue::restore(&tx, &timers.tasks, &timers.tasks, &scope, &owner, now())?;
                    tx.commit()?;
                }
                settle = false;
                repoll = None;
                pumping = true;
            }
            if !stopping {
                let at = now();
                let special = timers.special_due(&mut db, &owner, at)?;
                if timers.due(&mut db, &owner, at, spool.as_ref())? || special {
                    repoll = None;
                    pumping = true;
                }
                // A probe or a start timestamp cannot free a permit. Preserve the
                // existing 100 ms poll deadline even under a stream of probes.
                // New work, cancellations and completions bypass this delay.
                if pumping
                    && (stopping || repoll.is_none_or(|until| tokio::time::Instant::now() >= until))
                {
                    if !stopping && let Some(inbox) = control.as_mut() {
                        inbox.probes(&db, valid, handoff.as_ref())?;
                    }
                    let turn = queue::pump(
                        &mut db,
                        &timers,
                        &owner,
                        &paths,
                        &mut children,
                        &timings,
                        repoll.is_some(),
                        dependencies
                            .as_ref()
                            .is_some_and(|worker| worker.restoring()),
                    )
                    .await?;
                    pumping = turn != queue::Pump::Idle;
                    manual_backlog = standalone && all && turn == queue::Pump::ManualBacklog;
                    if !manual_backlog {
                        next_submission = None;
                    }
                    repoll =
                        pumping.then(|| tokio::time::Instant::now() + Duration::from_millis(100));
                }
            }
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
        }
        .await;
        if let Err(err) = tick {
            if control.is_some() {
                valid = false;
                watcher.arm(true, None);
            }
            if !retrying {
                event("error", text("调度器运行异常，正在重试", "Scheduler failed, retrying"));
                retrying = true;
            }
            eprintln!("scheduler retry: {err}");
            pumping = true;
            tokio::time::sleep(Duration::from_millis(150)).await;
        } else if valid && !stopping {
            if retrying {
                retrying = false;
                info("调度器已恢复", "Scheduler recovered");
            }
            if let Some(tx) = initialized.take() {
                let _ = tx.send(Ready::Timers {
                    tasks: timers.tasks.len(),
                    rules: timers.next.len(),
                });
            }
        }
        if stopping && children.is_empty() && !settle && !cancelling {
            queue::shutdown(&mut db, &owner)?;
            if standalone && valid && inherited.is_empty() {
                drop(daemon.take());
                let guard = handoff.as_ref().ok_or("missing standalone lease")?;
                production::park(&mut db, || guard.check())?;
            }
            return Ok(());
        }
        let mut delay = if stopping {
            60000
        } else {
            timers
                .next
                .first()
                .map_or(60000, |slot| (slot.0 - now()).clamp(0, 60000) as u64)
        };
        if !stopping && let Some(at) = timers.once.values().min() {
            delay = delay.min((*at - now()).max(0) as u64);
        }
        if delay == 0 && (spool.is_some() || durable::enabled()) {
            delay = 50
        }
        if !inherited.is_empty() || settle {
            delay = delay.min(250)
        }
        if cancelling {
            delay = delay.min(50);
        }
        if pumping && !stopping {
            let remaining = repoll.map_or(100, |until| {
                until
                    .saturating_duration_since(tokio::time::Instant::now())
                    .as_millis() as u64
            });
            delay = delay.min(remaining.max(1))
        }
        tokio::select! {
            // Wake an idle owner. The next turn checks its lease and serves
            // the shared probe without changing the FIFO or admission pause.
            _=health_wake.notified(),if control.is_some() && !stopping=>{},
            _=timings.receive_group(standalone && children.len() > 1)=>{},
            _=async { daemon.as_mut().unwrap().exited().await },if daemon.is_some() && !stopping=>refresh=true,
            _=watcher.tick(),if control.is_some() && !stopping=>refresh=true,
            Some(request)=async {control.as_mut().unwrap().receive_turn(next_submission).await},if control.is_some() && !stopping=>{
                // Amortize the queue scan and supervisor launch, never the
                // authorization check, transaction or reply. Do not wait to fill a batch.
                let first = request.single_submission().filter(|_| all && standalone);
                // Give waiters an earlier dispatch turn without scanning
                // the whole queue separately for every new request.
                let limit = if manual_backlog { 1 } else if pumping { 4 } else { 6 };
                let mut seen = Selection::from_iter(first);
                let started = std::time::Instant::now();
                let mut current = request;
                loop {
                    if let Some(guard)=&handoff {guard.check()?;}
                    let Some(checked)=control::preflight(current,&db,spool.as_ref()) else {break};
                    let (submitted,stopped)=control::handle(checked,&mut db,&mut scope,all,&mut timers,&owner,valid,&paths);
                    if submitted || stopped { repoll = None; }
                    pumping|=submitted || stopped;
                    cancelling|=stopped;
                    settle|=stopped;
                    if all && submitted {refresh=true;}
                    // Give a completion the next turn when several waves
                    // are already waiting. Keep the response immediate.
                    if manual_backlog && submitted && first.is_some() && !children.is_empty() {
                        next_submission = Some(tokio::time::Instant::now()+Duration::from_millis(40));
                    }
                    if !submitted || seen.is_empty() || seen.len() >= limit || started.elapsed() >= Duration::from_millis(10) {
                        break;
                    }
                    let Some(next) = control.as_mut().unwrap().next_submission(&mut seen) else { break };
                    current = next;
                }
            },
            _=term.recv()=>stopping=true,
            _=interrupt.recv()=>stopping=true,
            _=hup.recv(),if !stopping=>match Timers::load(&mut db,&scope,&owner,&timers,all){
                Ok(new)=>{timers=new;repoll=None;pumping=true;valid=true;
                    info("调度计划已重新加载", "Scheduler reloaded");
                    if control.is_none(){println!("{}",json!({"reloaded":true,"rules":timers.next.len()}))}},
                Err(e)=>{
                    event("error", text("调度计划重新加载失败", "Scheduler reload rejected"));
                    eprintln!("scheduler reload rejected: {e}");
                },
            },
            _=children.join_next(),if !children.is_empty()=>{
                settle=true;
            },
            _=tokio::time::sleep(Duration::from_millis(delay))=>{}
        }
    }
}

#[test]
fn explicit_scope_only() {
    for bad in ["", "all", "1,0", "1,1", "-2", "1,a"] {
        assert!(selected(bad).is_err())
    }
    assert_eq!(selected("1,2").unwrap().len(), 2)
}

fn zone() -> String {
    let name = std::env::var("TZ")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            fs::read_to_string("/etc/timezone")
                .ok()
                .map(|s| s.trim().to_owned())
        })
        .unwrap_or_else(|| "UTC".into());
    match name.as_str() {
        "Etc/UTC" | "Etc/GMT" | "GMT" | "UTC0" => "UTC".into(),
        _ => name,
    }
}

// The native deadline index is published synchronously, so no unconfirmed RPC token is
// required. Preserve the original start of every unchanged audit interval.
fn audit(
    tx: &rusqlite::Transaction<'_>,
    scope: &Selection,
    timers: &Timers,
    all: bool,
) -> Result<()> {
    audit_scope(tx, scope, timers, all, None)
}

// A one-task edit narrows only the active rules being reconciled. The
// scheduler still owns global coverage and the three-day history policy.
fn audit_scope(
    tx: &rusqlite::Transaction<'_>,
    scope: &Selection,
    timers: &Timers,
    all: bool,
    single: Option<i64>,
) -> Result<()> {
    let at = now();
    if all {
        tx.execute(
            "INSERT OR IGNORE INTO CronPlanCoverage(id,since) VALUES(1,?1)",
            [at],
        )?;
    }
    let rules: Vec<_> = timers
        .tasks
        .values()
        .flat_map(|t| {
            t.rules
                .iter()
                .enumerate()
                .map(move |(i, rule)| json!([t.id.to_string(), i, rule]))
        })
        .collect();
    let desired = "WITH desired AS (SELECT json_extract(value,'$[0]') AS task,json_extract(value,'$[1]') AS idx,json_extract(value,'$[2]') AS rule FROM json_each(?1))";
    let rows = json!(rules).to_string();
    let tz = zone();
    let filter = match single {
        Some(_) => "cron_id=?4",
        None if all => "1",
        None => "cron_id IN (SELECT CAST(value AS TEXT) FROM json_each(?4))",
    };
    let close = format!(
        "{desired} UPDATE CronPlanRules SET until=?2,closed_by=NULL WHERE until IS NULL
         AND {filter}
         AND (cron_id,rule_index,schedule,zone) NOT IN (SELECT task,idx,rule,?3 FROM desired)"
    );
    let ids = if all {
        String::new()
    } else {
        json!(scope).to_string()
    };
    if let Some(id) = single {
        tx.execute(&close, rusqlite::params![rows, at, tz, id.to_string()])?;
    } else if all {
        tx.execute(&close, rusqlite::params![rows, at, tz])?;
    } else {
        tx.execute(&close, rusqlite::params![rows, at, tz, ids])?;
    }
    tx.execute(
        &format!(
            "{desired} INSERT OR IGNORE INTO CronPlanRules(cron_id,rule_index,schedule,zone,since)
        SELECT task,idx,rule,?3,?2 FROM desired"
        ),
        rusqlite::params![rows, at, tz],
    )?;
    // Match develop retention. Never prune another owner's partial scope.
    tx.execute("DELETE FROM CronPlanRules WHERE until < ?1 AND
        (?2 OR cron_id IN (SELECT CAST(value AS TEXT) FROM json_each(?3))) AND
        (closed_by IS NULL OR closed_by IN (SELECT token FROM CronPlanSwitches WHERE last_at < ?1))",
        rusqlite::params![at-3*86400000,all,if all { "[]" } else { &ids }])?;
    Ok(())
}

// Called under the volume lock, before replacing db/ and before starting
// crond. A restored backup cannot vouch for the local system crontab.
pub(in crate::panel) fn prepare_restore(live: &Path, next: &Path) -> Result<()> {
    if !production::enabled() {
        return Ok(());
    }
    let spool = spool::Spool::open()?;
    let (directory, external) = if let Some(system) = &spool {
        let current = system.read()?;
        let text = current.as_deref().unwrap_or_default();
        let external = if text.contains(spool::MARKER) {
            let previous =
                Connection::open_with_flags(live, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            production::external_plan(&previous, Some(text), false)?
        } else {
            // Also valid when resuming after the atomic spool rename.
            production::unmanaged_plan(text)?
        };
        if text != external {
            if system.read()? != current {
                return Err("crontab changed during restore".into());
            }
            system.write("root", &external)?;
        }
        (system.directory().to_string_lossy().into_owned(), external)
    } else {
        (String::new(), String::new())
    };
    let db = Connection::open_with_flags(next, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.execute_batch("PRAGMA trusted_schema=OFF;")?;
    if db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='RustCronProduction')",[],|r|r.get::<_,bool>(0))? {
        db.execute("UPDATE RustCronProduction SET directory=?1,original=?2,external=?3,installed=NULL,pending=NULL WHERE id=1",
            rusqlite::params![directory,spool.as_ref().map(|_| &external),external])?;
    }
    Ok(())
}

fn startup_hooks() {
    use std::{env, process::Stdio};
    let Some(ticket) = env::var_os("QL_RUST_HOOK_TICKET") else { return };
    let path = Path::new(&ticket);
    if draining() || path.parent() != Some(Path::new("/tmp"))
        || !path.file_name().is_some_and(|name| name.as_encoded_bytes().starts_with(b"ql-start."))
        || fs::remove_dir(path).is_err() {
        return;
    }
    let Some(data) = env::var_os("QL_DATA_DIR") else { return };
    for (setting, action) in [("QL_RUST_START_BOT", "bot"), ("QL_RUST_START_EXTRA", "extra")] {
        if env::var(setting).as_deref() != Ok("true") { continue; }
        let log = Path::new(&data).join("log").join(format!("{action}.log"));
        let start = || -> io::Result<tokio::process::Child> {
            let out = fs::OpenOptions::new().write(true).create(true).truncate(true)
                .custom_flags(libc::O_NOFOLLOW).open(log)?;
            tokio::process::Command::new("nohup").arg("ql").arg(action)
                .env_remove("JWT_SECRET").stdin(Stdio::null())
                .stderr(out.try_clone()?).stdout(out).spawn()
        };
        match start() {
            Ok(mut child) => { tokio::spawn(async move { let _ = child.wait().await; }); }
            Err(error) => eprintln!("Cannot start {action}: {error}"),
        }
    }
}
