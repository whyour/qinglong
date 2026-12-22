//! Drain accepted work in the outgoing image, without @boot, calendars,
//! crond, cursor advancement or an upgrade confirmation.
use super::{
    Connection, Inbox, Result, Selection, Task, Timers, TransactionBehavior, control, durable,
    execution, handoff, manual, now, production, queue, timings,
};
use std::{env, fs, path::Path, time::Duration};
use tokio::{
    signal::unix::{SignalKind, signal},
    task::JoinSet,
};

pub(crate) fn draining() -> bool {
    env::var_os("QL_RUST_LEGACY_DRAIN").is_some()
}

pub(crate) fn check_drain(path: &Path, http: bool) -> Result<()> {
    if !http
        || env::var("QL_RUST_LEGACY_DRAIN").as_deref() != Ok("1")
        || env::var("QL_RUST_NODE_TAKEOVER").as_deref() != Ok("offline")
        || env::var("QL_RUST_SCHEDULER").as_deref() != Ok("native")
        || env::var("QL_RUST_CRON_IDS").as_deref() != Ok("all")
        || !crate::bootstrap::enabled()
        || !production::enabled()
        || production::returning()
        || env::var_os("QL_RUST_ONCE_AT").is_some()
        || !fs::symlink_metadata(path)?.is_file()
    {
        return Err("legacy drain requires an existing offline Rust installation".into());
    }
    let data = path
        .parent()
        .and_then(Path::parent)
        .ok_or("missing data volume")?;
    if data.join(".rust-restore-pending").try_exists()? {
        return Err("complete the pending restore before handback".into());
    }
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM RustCronProduction WHERE id=1 AND pending IS NULL)
          AND EXISTS(SELECT 1 FROM RustCronTransfer WHERE id=1 AND phase IN ('active','parked','withdrawing'))
          AND EXISTS(SELECT 1 FROM RustCronSpecial WHERE kind='once-mode' AND epoch='manual')
          AND NOT EXISTS(SELECT 1 FROM RustSubscriptionQueue)
          AND NOT EXISTS(SELECT 1 FROM RustDependencyQueue)
          AND NOT EXISTS(SELECT 1 FROM CronStopRequests)",
        [], |r| r.get::<_, bool>(0),
    )? {
        return Err("incomplete transfer, stop, subscription or dependency operation".into());
    }
    Ok(())
}

pub(super) async fn drain(
    db: &mut Connection,
    mut scope: Selection,
    owner: &str,
    paths: &execution::Paths,
    guard: &handoff::Handoff,
    inbox: &mut Inbox,
) -> Result<()> {
    let mut jobs = JoinSet::new();
    let mut stamps = timings::Timings::new();
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut timers = Timers::default();
    let mut reload = true;
    let mut polling = false;
    loop {
        guard.check()?;
        stamps.flush(db)?;
        if reload {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "UPDATE RustCronTransfer SET phase='active' WHERE id=1 AND phase='withdrawing'",
                [],
            )?;
            let mut tasks = super::Tasks::new();
            for &id in &scope {
                if let Some(task) = Task::load(&tx, id)? {
                    tasks.insert(id, task);
                }
            }
            queue::restore(&tx, &tasks, &timers.tasks, &scope, owner, now())?;
            tx.commit()?;
            timers.tasks = tasks;
            manual::restore(db, &scope, owner)?;
            reload = false;
            polling = false;
        }
        let pending =
            queue::pump(db, &timers.tasks, owner, paths, &mut jobs, &stamps, polling).await?;
        polling = pending;
        if jobs.is_empty() {
            if pending
                || db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM CronConcurrencyLeases)
                 OR EXISTS(SELECT 1 FROM CronConcurrencyWaiters)
                 OR EXISTS(SELECT 1 FROM CronStopRequests)
                 OR EXISTS(SELECT 1 FROM Crontabs WHERE status IN (0,3))
                 OR EXISTS(SELECT 1 FROM RunningInstances WHERE status=0)",
                    [],
                    |r| r.get::<_, bool>(0),
                )?
            {
                return Err("legacy handback has blocked submissions or live owners".into());
            }
            production::park(db, || guard.check())?;
            if durable::phase(db)?.as_deref() != Some("parked") {
                return Err("legacy handback still has outstanding work".into());
            }
            println!("legacy handback parked");
            return Ok(());
        }
        tokio::select! {
            _ = term.recv() => return Err("legacy drain interrupted".into()),
            _ = interrupt.recv() => return Err("legacy drain interrupted".into()),
            _ = stamps.receive() => {},
            Some(request) = inbox.recv() => {
                if let Some(report) = request.drain_report() {
                    control::handle(report, db, &mut scope, true, &mut timers, owner, false, paths);
                }
            }
            Some(done) = jobs.join_next() => {
                done?;
                stamps.flush(db)?;
                if !execution::settle(&paths.db, db, &scope, owner).await?.is_empty() {
                    return Err("foreign job during legacy handback".into());
                }
                reload = true;
            }
            _ = tokio::time::sleep(Duration::from_millis(250)) => {}
        }
    }
}
