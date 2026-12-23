//! An offline operator can bind a verified external result to one interrupted
//! instance. Never infer an exit from a PID, a log line or the absence of a file.
use super::super::{Result, collector, dead_owner, scan, valid_id};
use super::{Exit, Run, finish};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};
use serde_json::{Value, json};
use std::{env, ffi::OsString, fs, os::unix::fs::OpenOptionsExt, path::Path};

const ELIGIBLE: &str = "
 FROM CronTriggers t JOIN RunningInstances i ON i.id=t.instance_id AND i.cron_id=t.cron_id
 WHERE t.state='unknown' AND t.reason='restart' AND t.counted=0 AND t.exit_code IS NULL
 AND t.started_at>0 AND t.finished_at>=t.started_at
 AND i.status=4 AND i.exit_code IS NULL AND i.started_at=t.started_at/1000
 AND i.finished_at=t.finished_at/1000
 AND (t.owner='rust-timer' AND t.command_identity IS NOT NULL
      AND t.command_identity=t.process_identity
      OR t.owner IS NULL AND t.source='legacy' AND t.id='legacy-db-'||i.id)
 AND coalesce(t.stop_requested,0)=0 AND coalesce(t.exit_pending,0)=0
 AND coalesce(t.resume_pending,0)=0 AND t.stop_exit_at IS NULL
 AND NOT EXISTS(SELECT 1 FROM CronStopRequests WHERE instance_id=i.id)
 AND NOT EXISTS(SELECT 1 FROM CronConcurrencyLeases WHERE trigger_id=t.id)
 AND NOT EXISTS(SELECT 1 FROM CronConcurrencyWaiters WHERE trigger_id=t.id)
 AND NOT EXISTS(SELECT 1 FROM CronExitObservations WHERE trigger_id=t.id)
 AND NOT EXISTS(SELECT 1 FROM CronLegacyExitBookings WHERE trigger_id=t.id)
 AND NOT EXISTS(SELECT 1 FROM CronBoundExitConflicts WHERE trigger_id=t.id)
 AND NOT EXISTS(SELECT 1 FROM CronUnmatchedBoundExits WHERE trigger_id=t.id)";

struct Decision<'a> {
    id: &'a str,
    instance: i64,
    start: i64,
    code: u8,
    end: i64,
    reference: &'a str,
}

impl Decision<'_> {
    fn record(&self, tx: &Transaction) -> Result<Value> {
        let Self {
            id,
            instance,
            start,
            code,
            end,
            reference,
        } = *self;
        if !valid_id(id)
            || instance <= 0
            || start <= 0
            || end < start
            || !(1..=128).contains(&reference.len())
            || !reference
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:/".contains(&b))
        {
            return Err("invalid interruption decision".into());
        }
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS RustCronResolutions(
                trigger_id TEXT PRIMARY KEY, instance_id INTEGER NOT NULL,
                started_at INTEGER NOT NULL, finished_at INTEGER NOT NULL,
                exit_code INTEGER NOT NULL, reference TEXT NOT NULL, recorded_at INTEGER NOT NULL
             ) WITHOUT ROWID;",
        )?;
        let state = if code == 0 { "finished" } else { "failed" };
        if let Some(same) = tx
            .query_row(
                "SELECT r.instance_id=?2 AND r.started_at=?3 AND r.exit_code=?4
                AND r.finished_at=?5 AND r.reference=?6 AND EXISTS(
                  SELECT 1 FROM CronTriggers WHERE id=r.trigger_id AND instance_id=?2
                  AND state=?7 AND counted=1 AND started_at=?3 AND exit_code=?4 AND finished_at=?5)
             FROM RustCronResolutions r WHERE trigger_id=?1",
                params![id, instance, start, code, end, reference, state],
                |r| r.get::<_, bool>(0),
            )
            .optional()?
        {
            if !same {
                return Err("conflicting or superseded decision".into());
            }
            return Ok(json!({"id":id, "state":state, "changed":false}));
        }
        let query = format!(
            "SELECT t.cron_id,t.source,t.started_at,0,t.command_identity,i.pid {ELIGIBLE}
              AND t.id=?1 AND t.instance_id=?2 AND t.started_at=?3
              AND ?4 BETWEEN max(t.started_at,coalesce(t.script_started_at,0),
                coalesce(t.command_started_at,0)) AND min(t.finished_at,unixepoch('subsec')*1000)"
        );
        let (run, birth, pid) = tx
            .query_row(&query, params![id, instance, start, end], |r| {
                Ok((
                    Run::row(r)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, u32>(5)?,
                ))
            })
            .optional()?
            .ok_or("not an eligible interrupted execution")?;
        if let Some(identity) = birth {
            if dead_owner(&identity)? != Some(pid) {
                return Err("live or mismatched supervisor".into());
            }
        } else if pid <= 1 || Path::new(&format!("/proc/{pid}")).try_exists()? {
            return Err("live or reused historical PID".into());
        }
        // Register a trigger-bound outcome so a contradictory late receipt
        // follows the normal conflict and statistics reversal path.
        run.book(
            tx,
            id,
            &Exit {
                outcome: code.to_string(),
                time: end,
            },
            true,
        )?;
        if tx.execute(
            "UPDATE CronTriggers SET state=?2,exit_code=?3,finished_at=?4,reason=NULL
             WHERE id=?1 AND state='unknown' AND counted=0",
            params![id, state, code, end],
        )? != 1
            || !finish(tx, id, &run, state, end, true)?
        {
            return Err("interrupted execution changed".into());
        }
        tx.execute(
            "INSERT INTO RustCronResolutions VALUES(?1,?2,?3,?4,?5,?6,CAST(unixepoch('subsec')*1000 AS INTEGER))",
            params![id, instance, start, end, code, reference],
        )?;
        Ok(json!({"id":id,"state":state,"changed":true}))
    }
}

pub(crate) fn interrupted_cli(args: &[OsString]) -> Result<Value> {
    let (path, options) = args.split_first().ok_or("missing database")?;
    let path = Path::new(path);
    if options.is_empty() {
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let query = format!(
            "SELECT t.id,t.instance_id,t.cron_id,t.source,t.started_at,t.finished_at
             {ELIGIBLE} ORDER BY t.started_at,t.id"
        );
        let rows = db
            .prepare(&query)?
            .query_map([], |r| {
                Ok(json!({
                    "trigger":r.get::<_,String>(0)?, "instance":r.get::<_,i64>(1)?,
                    "task":r.get::<_,i64>(2)?, "source":r.get::<_,String>(3)?,
                    "startedMs":r.get::<_,i64>(4)?, "interruptionObservedMs":r.get::<_,i64>(5)?,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        return Ok(json!(rows));
    }
    let args = options
        .iter()
        .map(|s| s.to_str().ok_or("invalid arguments"))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let ["resolve", id, instance, start, code, end, reference] = args.as_slice() else {
        return Err(
            "expected resolve TRIGGER INSTANCE START_MS EXIT_CODE END_MS EVIDENCE_REF".into(),
        );
    };
    let decision = Decision {
        id,
        instance: instance.parse()?,
        start: start.parse()?,
        code: code.parse()?,
        end: end.parse()?,
        reference,
    };
    let dir = path.parent().ok_or("invalid database path")?;
    if env::var("QL_RUST_NODE_TAKEOVER").as_deref() != Ok("offline")
        || !cfg!(target_os = "linux")
        || !fs::symlink_metadata(path)?.is_file()
        || dir
            .parent()
            .ok_or("missing data volume")?
            .join(".rust-restore-pending")
            .try_exists()?
    {
        return Err("stop all writers and confirm offline ownership".into());
    }
    let _volume = crate::panel::operations::system::restore::acquire(path)?;
    let timer = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path.with_extension("rust-timer.lock"))?;
    timer.try_lock().map_err(|_| "scheduler is still online")?;
    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.execute_batch("PRAGMA synchronous=EXTRA; PRAGMA foreign_keys=ON;")?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let _collector = collector(dir)?;
    if scan(dir)?.iter().any(|w| w.id == decision.id) {
        return Err("recover the existing supervisor receipt first".into());
    }
    let report = decision.record(&tx)?;
    if scan(dir)?.iter().any(|w| w.id == decision.id) {
        return Err("new supervisor receipt during reconciliation".into());
    }
    tx.commit()?;
    Ok(report)
}
