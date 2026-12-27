//! 2.23/2.24 have RunningInstances and queue tokens, but no trigger ledger.
//! Only the standalone offline takeover transaction can reconcile these rows.
use super::{Result, gone, manual, receipts};
use rusqlite::{Transaction, params};
use std::{fs, io, path::Path};

pub(super) fn reconcile(tx: &Transaction<'_>, database: &Path) -> Result<()> {
    // 2.24 can leave the last completed PID on an idle task. A subsequent
    // manual submission sets status=queued, making that PID look like a live
    // overlap. Only retire an exact completed instance during offline takeover.
    tx.execute_batch(
        "UPDATE Crontabs AS c SET pid=NULL
         WHERE c.status=1 AND c.pid>0
           AND EXISTS(SELECT 1 FROM RunningInstances i
                      WHERE i.cron_id=c.id AND i.pid=c.pid AND i.started_at=c.last_execution_time
                        AND i.status IN (1,3) AND i.finished_at>=i.started_at
                        AND NOT EXISTS(SELECT 1 FROM RunningInstances n
                                       WHERE n.cron_id=c.id AND n.id>i.id))
           AND NOT EXISTS(SELECT 1 FROM RunningInstances WHERE cron_id=c.id AND status=0)
           AND NOT EXISTS(SELECT 1 FROM CronTriggers WHERE cron_id=c.id
                          AND (state IN ('running','queued') OR resume_pending=1 OR exit_pending=1))
           AND NOT EXISTS(SELECT 1 FROM CronStopRequests WHERE cron_id=c.id);",
    )?;
    let at = super::super::now();
    // Never infer a successful exit from a dead PID. A matching, unbound
    // instance is required. A modern execution belongs to normal settlement.
    let mut old = tx.prepare(
        "SELECT c.id,c.pid,i.id,i.started_at,
                i.pid IS c.pid AND i.finished_at IS NULL AND i.exit_code IS NULL
                AND NOT EXISTS(SELECT 1 FROM RunningInstances r
                    WHERE r.cron_id=c.id AND r.status=0 AND r.id<>i.id)
                AND NOT EXISTS(SELECT 1 FROM CronStopRequests s
                    WHERE s.cron_id=c.id OR s.instance_id=i.id)
         FROM Crontabs c JOIN RunningInstances i ON i.cron_id=c.id AND i.status=0
         WHERE c.status=0 AND c.pid>0 AND c.allow_multiple_instances IS NOT 1
           AND NOT EXISTS(SELECT 1 FROM CronTriggers WHERE instance_id=i.id)
           AND NOT EXISTS(SELECT 1 FROM CronTriggers WHERE cron_id=c.id
               AND (state IN ('running','queued') OR exit_pending=1 OR resume_pending=1))",
    )?;
    let orphans = old
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, u32>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, bool>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(old);
    for (cron, pid, instance, started, isolated) in orphans {
        if !isolated
            || cron <= 0
            || instance <= 0
            || pid <= 1
            || pid > i32::MAX as u32
            || !(1..=at / 1000).contains(&started)
        {
            return Err("ambiguous pre-ledger Node instance".into());
        }
        // Exclusive mount and stopped prior container are operator attestations
        // for offline takeover. Local liveness can only veto, never prove them.
        fs::metadata("/proc/self/stat")?;
        match fs::symlink_metadata(format!("/proc/{pid}")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
            Ok(_) => return Err("live or reused pre-ledger Node PID".into()),
        }
        tx.execute(
            "INSERT INTO CronTriggers(id,cron_id,source,state,reason,observed_at,
                 started_at,finished_at,instance_id,log_path,counted)
             SELECT 'legacy-db-'||id,cron_id,'legacy','unknown','restart',
                    started_at*1000,started_at*1000,?2,id,log_path,0
             FROM RunningInstances WHERE id=?1",
            params![instance, at],
        )?;
        if tx.execute(
            "UPDATE RunningInstances SET status=4,finished_at=?2,updatedAt=CURRENT_TIMESTAMP
             WHERE id=?1 AND status=0 AND pid=?3",
            params![instance, at / 1000, pid],
        )? != 1
            || tx.execute(
                "UPDATE Crontabs SET status=1,pid=NULL,queued_token=NULL
                 WHERE id=?1 AND status=0 AND pid=?2",
                params![cron, pid],
            )? != 1
        {
            return Err("lost pre-ledger Node instance".into());
        }
    }

    // Old initData resets status but preserves the token. A cancellation
    // clears it, and a new submission replaces it. Never recreate a token or
    // infer a request from a command, task ID, or an idle row alone.
    let mut stmt = tx.prepare(
        "SELECT t.id,c.id,m.token,w.owner,
                t.started_at IS NULL AND t.dequeued_at IS NULL AND t.instance_id IS NULL
                AND t.script_started_at IS NULL AND t.command_started_at IS NULL
                AND t.process_identity IS NULL AND t.command_identity IS NULL
                AND t.finished_at IS NULL AND t.exit_code IS NULL AND t.counted=0
                AND coalesce(t.stop_requested,0)=0 AND coalesce(t.exit_pending,0)=0
                AND NOT EXISTS(SELECT 1 FROM CronConcurrencyLeases WHERE trigger_id=t.id)
                AND NOT EXISTS(SELECT 1 FROM CronStopRequests WHERE cron_id=c.id)
                AND NOT EXISTS(SELECT 1 FROM RunningInstances WHERE cron_id=c.id
                               AND (status=0 OR started_at>=t.queued_at/1000))
                AND NOT EXISTS(SELECT 1 FROM CronTriggers WHERE cron_id=c.id AND state='running')
                AND NOT EXISTS(SELECT 1 FROM CronBoundExitConflicts WHERE trigger_id=t.id)
                AND NOT EXISTS(SELECT 1 FROM CronLegacyExitBookings WHERE trigger_id=t.id)
                AND NOT EXISTS(SELECT 1 FROM CronExitObservations WHERE trigger_id=t.id)
         FROM CronTriggers t JOIN Crontabs c ON c.id=t.cron_id
         JOIN CronManualSubmissions m ON m.trigger_id=t.id
         LEFT JOIN CronConcurrencyWaiters w ON w.trigger_id=t.id
         WHERE t.state='queued' AND t.owner='rust-timer' AND t.source IN ('manual','boot')
           AND t.queued_at>0 AND c.status=1 AND c.pid IS NULL AND c.allow_multiple_instances IS NOT 1
           AND c.queued_token=m.token AND t.id=m.token||'-'||c.id
           AND json_extract(m.snapshot,'$.id')=c.id
           AND json_extract(m.snapshot,'$.command')=c.command
           AND json_extract(m.snapshot,'$.schedule') IS c.schedule
           AND json_extract(m.snapshot,'$.recovery_from') IS c.recovery_from
           AND json_extract(m.snapshot,'$.isDisabled') IS c.isDisabled
           AND json_extract(m.snapshot,'$.allow_multiple_instances') IS c.allow_multiple_instances
           AND json_extract(m.snapshot,'$.task_before') IS c.task_before
           AND json_extract(m.snapshot,'$.task_after') IS c.task_after
           AND json_extract(m.snapshot,'$.work_dir') IS c.work_dir
           AND json_extract(m.snapshot,'$.last_instance_id') IS c.last_instance_id
           AND json_extract(m.snapshot,'$.last_execution_time') IS c.last_execution_time",
    )?;
    let candidates = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, bool>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    for (id, _, _, owner, clean) in &candidates {
        if !clean || !receipts::valid_id(id) {
            return Err("ambiguous legacy queue reset".into());
        }
        if let Some(owner) = owner {
            gone(owner)?;
        }
    }
    receipts::check_unstarted(database, &candidates.iter().map(|r| r.0.as_str()).collect())?;
    for (id, cron, token, _, _) in candidates {
        if tx.execute(
            "UPDATE Crontabs SET status=3 WHERE id=?1 AND status=1 AND queued_token=?2",
            params![cron, token],
        )? != 1
            || manual::task(tx, cron, &id)?.is_none()
        {
            return Err("lost legacy queue reset".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn seed() -> Result<Connection> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("../../../db/sql/panel_schema.sql"))?;
        db.execute_batch(
            "INSERT INTO Crontabs(id,command,schedule,status,queued_token,createdAt,updatedAt)
                 VALUES(1,'task original.sh','* * * * *',1,'abc',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
             INSERT INTO CronTriggers(id,cron_id,source,state,owner,queued_at,observed_at)
                 VALUES('abc-1',1,'manual','queued','rust-timer',2000,2000);
             INSERT INTO CronManualSubmissions VALUES('abc-1','abc',
                 json_object('id',1,'command','task original.sh','schedule','* * * * *'));",
        )?;
        Ok(db)
    }

    #[test]
    fn completed_node_pid_is_not_a_running_instance() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("database.sqlite");
        let mut db = seed()?;
        let tx = db.transaction()?;
        tx.execute_batch(
            "INSERT INTO Crontabs(id,command,status,pid,last_execution_time,createdAt,updatedAt)
             SELECT value,'task check.js',1,42,100,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP
             FROM json_each('[2,3,4,5,6]');
             INSERT INTO RunningInstances(cron_id,pid,started_at,finished_at,status,createdAt,updatedAt)
             SELECT id,42,100,102,1,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP FROM Crontabs WHERE id>1;
             UPDATE Crontabs SET pid=43 WHERE id=3;
             UPDATE Crontabs SET last_execution_time=101 WHERE id=4;
             UPDATE RunningInstances SET status=0,finished_at=NULL WHERE cron_id=5;
             UPDATE Crontabs SET status=3 WHERE id=6;",
        )?;
        reconcile(&tx, &path)?;
        reconcile(&tx, &path)?;
        assert!(tx.query_row(
            "SELECT count(*)=4 AND min(id)=3 FROM Crontabs WHERE pid>0",
            [],
            |r| r.get::<_, bool>(0),
        )?);
        assert!(tx.query_row(
            "SELECT status=1 AND pid IS NULL FROM Crontabs WHERE id=2",
            [],
            |r| r.get::<_, bool>(0),
        )?);
        Ok(())
    }

    #[test]
    fn idle_token_recovers_only_the_unchanged_submission() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("database.sqlite");
        for change in [
            "UPDATE Crontabs SET queued_token=NULL",
            "UPDATE Crontabs SET queued_token='another'",
            "UPDATE Crontabs SET command='task edited.sh'",
            "UPDATE Crontabs SET isDisabled=1",
            "UPDATE Crontabs SET task_before='echo changed'",
            "UPDATE CronTriggers SET state='stopped',reason='cancelled'",
            "UPDATE CronTriggers SET owner='http'",
        ] {
            let mut db = seed()?;
            db.execute_batch(change)?;
            let tx = db.transaction()?;
            reconcile(&tx, &path)?;
            assert_eq!(
                tx.query_row("SELECT status FROM Crontabs", [], |r| r.get::<_, i64>(0))?,
                1
            );
        }
        let mut db = seed()?;
        let tx = db.transaction()?;
        reconcile(&tx, &path)?;
        assert!(manual::task(&tx, 1, "abc-1")?.is_some());
        reconcile(&tx, &path)?;
        assert_eq!(
            tx.query_row("SELECT count(*) FROM CronTriggers", [], |r| r
                .get::<_, i64>(0))?,
            1
        );
        Ok(())
    }

    #[test]
    fn evidence_or_a_live_waiter_blocks_rebinding() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("database.sqlite");
        for change in [
            "UPDATE CronTriggers SET script_started_at=3000",
            "UPDATE CronTriggers SET stop_requested=1",
            "INSERT INTO CronConcurrencyLeases VALUES('abc-1','token','owner',NULL)",
            "INSERT INTO CronStopRequests(instance_id,cron_id,pid) VALUES(1,1,123)",
        ] {
            let mut db = seed()?;
            db.execute_batch(change)?;
            assert!(reconcile(&db.transaction()?, &path).is_err());
        }
        let mut db = seed()?;
        let birth = super::super::super::queue::identity(std::process::id())?;
        db.execute(
            "INSERT INTO CronConcurrencyWaiters VALUES('abc-1','key',?1)",
            [birth],
        )?;
        assert!(reconcile(&db.transaction()?, &path).is_err());
        Ok(())
    }

    #[test]
    fn pre_ledger_exit_is_unknown_and_never_replayed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("database.sqlite");
        let mut db = seed()?;
        db.execute_batch(
            "INSERT INTO Crontabs(id,command,schedule,status,pid,createdAt,updatedAt)
                 VALUES(2,'task old.sh','* * * * *',0,2147483000,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
             INSERT INTO RunningInstances(id,cron_id,status,pid,started_at,createdAt,updatedAt)
                 VALUES(7,2,0,2147483000,1,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);",
        )?;
        for change in [
            "UPDATE RunningInstances SET pid=123",
            "UPDATE RunningInstances SET finished_at=2",
            "INSERT INTO CronStopRequests(instance_id,cron_id,pid) VALUES(7,2,2147483000)",
            "UPDATE CronTriggers SET exit_pending=1",
        ] {
            let tx = db.transaction()?;
            tx.execute_batch(change)?;
            assert!(reconcile(&tx, &path).is_err());
            tx.rollback()?;
        }
        {
            let tx = db.transaction()?;
            tx.execute(
                "UPDATE Crontabs SET pid=?1 WHERE id=2",
                [std::process::id()],
            )?;
            tx.execute("UPDATE RunningInstances SET pid=?1", [std::process::id()])?;
            assert!(reconcile(&tx, &path).is_err());
        }
        let tx = db.transaction()?;
        reconcile(&tx, &path)?;
        reconcile(&tx, &path)?;
        assert!(tx.query_row(
            "SELECT count(*)=1 FROM CronTriggers t JOIN RunningInstances i ON t.instance_id=i.id
             JOIN Crontabs c ON c.id=t.cron_id WHERE c.id=2 AND c.status=1 AND c.pid IS NULL
             AND i.status=4 AND i.exit_code IS NULL AND t.state='unknown' AND t.reason='restart'
             AND t.counted=0 AND t.exit_code IS NULL",
            [],
            |r| r.get::<_, bool>(0),
        )?);
        Ok(())
    }
}
