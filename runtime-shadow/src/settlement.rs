//! Reconcile one execution in the caller's transaction. The execution id
//! (never the pid or log path) owns the statistic and any later correction.
#[path = "resolve_exit.rs"]
mod resolution;
pub(crate) use resolution::interrupted_cli;
use super::{Evidence, Exit};
use rusqlite::{OptionalExtension, Result, Transaction, params};
use std::collections::BTreeSet;

fn update_instance(tx: &Transaction, id: &str, status: i32) -> Result<()> {
    let Some((instance, task)) = tx
        .prepare_cached(
            "SELECT instance_id,cron_id FROM CronTriggers WHERE id=?1 AND instance_id IS NOT NULL",
        )?
        .query_row([id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
        .optional()?
    else {
        return Ok(());
    };
    let update = "UPDATE RunningInstances SET status=?1,updatedAt=CURRENT_TIMESTAMP,
 (finished_at,exit_code)=(SELECT finished_at/1000,exit_code FROM CronTriggers WHERE id=?2)
 WHERE cron_id=?3 AND id=?4 AND status=?5";
    if tx
        .prepare_cached(update)?
        .execute(params![status, id, task, instance, 0])?
        == 0
    {
        if status != 4 {
            tx.execute(update, params![status, id, task, instance, 4])?;
        }
        return Ok(());
    }
    // A newer manual queue token or a replacement run must survive a late exit.
    let active: bool = tx
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM RunningInstances WHERE cron_id=?1 AND status=0)",
        )?
        .query_row([task], |r| r.get(0))?;
    if active {
        tx.execute(
            "UPDATE Crontabs SET status=0,(pid,log_path)=
 (SELECT pid,log_path FROM RunningInstances WHERE cron_id=?1 AND status=0 ORDER BY id DESC LIMIT 1)
 WHERE id=?1 AND status IS NOT 3",
            [task],
        )?;
    } else {
        tx.prepare_cached(
            "UPDATE Crontabs SET status=1,pid=NULL,queued_token=NULL WHERE id=?1 AND status=0
 AND log_path IS (SELECT log_path FROM CronTriggers WHERE id=?2)",
        )?
        .execute(params![task, id])?;
    }
    Ok(())
}

fn defer(tx: &Transaction, id: &str, damaged_copy: bool) -> Result<()> {
    tx.execute("UPDATE CronTriggers SET exit_pending=1 WHERE id=?1 AND counted=0 AND started_at IS NOT NULL
 AND (state='unknown' OR (state='running' AND NOT ?2))",params![id,damaged_copy])?;
    if !damaged_copy && tx.execute("UPDATE CronTriggers SET state='unknown',reason=NULL,exit_code=NULL,
 finished_at=COALESCE(finished_at,CAST(unixepoch('subsec')*1000 AS INTEGER)) WHERE id=?1 AND state='running' AND exit_pending=1
 AND NOT EXISTS(SELECT 1 FROM CronStopRequests WHERE instance_id=CronTriggers.instance_id AND targets IS NOT NULL AND signalled=1)",[id])?>0{
 update_instance(tx,id,4)?;
 }
    Ok(())
}

fn withdraw(tx: &Transaction, id: &str) -> Result<()> {
    // Only debit the original row. Retention may already have removed it.
    tx.execute("UPDATE CrontabStats AS stats SET run_count=run_count-1,
 success_count=success_count-(b.stopped=0 AND b.outcome='0'),
 fail_count=fail_count-(b.stopped=0 AND b.outcome<>'0'),
 total_time=total_time-MAX(0,b.finished_at-b.started_at),updatedAt=CURRENT_TIMESTAMP,
 max_time=MAX(COALESCE(stats.fixed_max_time,0),COALESCE((SELECT MAX(MAX(0,x.finished_at-x.started_at))
 FROM CronLegacyExitBookings x WHERE x.stat_id=b.stat_id AND x.trigger_id<>?1),0))
 FROM CronLegacyExitBookings b WHERE b.trigger_id=?1 AND stats.id=b.stat_id",[id])?;
    tx.execute("DELETE FROM CrontabStats WHERE id=(SELECT stat_id FROM CronLegacyExitBookings WHERE trigger_id=?1) AND run_count=0",[id])?;
    tx.execute(
        "DELETE FROM CronLegacyExitBookings WHERE trigger_id=?1",
        [id],
    )?;
    tx.execute("UPDATE RunningInstances SET status=4,exit_code=NULL,updatedAt=CURRENT_TIMESTAMP WHERE (id,cron_id) IN
 (SELECT instance_id,cron_id FROM CronTriggers WHERE id=?1 AND state<>'running' AND started_at IS NOT NULL)",[id])?;
    tx.execute("UPDATE Crontabs SET last_running_time=NULL WHERE (id,last_instance_id) IN
 (SELECT cron_id,instance_id FROM CronTriggers WHERE id=?1 AND state<>'running' AND started_at IS NOT NULL)",[id])?;
    tx.execute("UPDATE CronTriggers SET counted=0,exit_pending=1,exit_code=NULL,reason=NULL,stop_exit_verified=NULL,stop_exit_at=NULL,
 state=CASE WHEN state='running' THEN state ELSE 'unknown' END WHERE id=?1 AND started_at IS NOT NULL",[id])?;
    Ok(())
}

struct Run {
    task: i64,
    source: String,
    start: i64,
    stopped: bool,
}
impl Run {
    fn row(r: &rusqlite::Row) -> Result<Self> {
        Ok(Self {
            task: r.get(0)?,
            source: r.get(1)?,
            start: r.get(2)?,
            stopped: r.get(3)?,
        })
    }
    fn book(&self, tx: &Transaction, id: &str, exit: &Exit, bound: bool) -> Result<()> {
        tx.prepare_cached("INSERT OR IGNORE INTO CronLegacyExitBookings(trigger_id,cron_id,source,started_at,finished_at,outcome,day,bound,stopped)
 VALUES(?1,?2,?3,?4,?5,?6,date(?5/1000,'unixepoch','localtime'),?7,?8)")?.execute(params![id,self.task,self.source,self.start,exit.time,exit.outcome,bound,self.stopped])?;
        Ok(())
    }
    fn credit(&self, tx: &Transaction, id: &str, state: &str, end: i64) -> Result<()> {
        self.credit_duration(tx, id, state, end, end.saturating_sub(self.start).max(0))
    }
    fn credit_duration(
        &self,
        tx: &Transaction,
        id: &str,
        state: &str,
        end: i64,
        elapsed: i64,
    ) -> Result<()> {
        tx.prepare_cached("INSERT INTO CrontabStats(ref_id,date,run_count,success_count,fail_count,total_time,max_time,fixed_max_time,createdAt,updatedAt)
 SELECT ?1,date(?2/1000,'unixepoch','localtime'),1,?3,?4,?5,?5,
 CASE WHEN EXISTS(SELECT 1 FROM CronLegacyExitBookings WHERE trigger_id=?6) THEN 0 ELSE ?5 END,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP
 WHERE NOT EXISTS(SELECT 1 FROM CronStatRetention WHERE id=1 AND first_day>date(?2/1000,'unixepoch','localtime'))
 ON CONFLICT(ref_id,date) DO UPDATE SET run_count=COALESCE(run_count,0)+1,
 success_count=COALESCE(success_count,0)+excluded.success_count,fail_count=COALESCE(fail_count,0)+excluded.fail_count,
 total_time=COALESCE(total_time,0)+excluded.total_time,max_time=MAX(COALESCE(max_time,0),excluded.max_time),
 fixed_max_time=MAX(COALESCE(fixed_max_time,max_time,0),excluded.fixed_max_time),updatedAt=excluded.updatedAt")?.execute(params![self.task,end,state=="finished",state=="failed",elapsed,id])?;
        tx.prepare_cached("UPDATE CronLegacyExitBookings SET stopped=?1,stat_id=(SELECT id FROM CrontabStats
 WHERE ref_id=?2 AND date=date(?3/1000,'unixepoch','localtime') AND NOT EXISTS
 (SELECT 1 FROM CronStatRetention WHERE id=1 AND first_day>date(?3/1000,'unixepoch','localtime'))) WHERE trigger_id=?4")?.execute(params![state=="stopped",self.task,end,id])?;
        Ok(())
    }
}

fn reconcile(tx: &Transaction, id: &str, proofs: &mut BTreeSet<Exit>) -> Result<bool> {
    let mut stmt = tx.prepare_cached(
        "SELECT outcome,finished_at FROM CronLegacyExitBookings WHERE trigger_id=?1 AND bound=1
 UNION SELECT outcome,finished_at FROM CronUnmatchedBoundExits WHERE trigger_id=?1",
    )?;
    for row in stmt.query_map([id], |r| {
        Ok(Exit {
            outcome: r.get(0)?,
            time: r.get(1)?,
        })
    })? {
        proofs.insert(row?);
    }
    let disputed: bool = tx
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM CronBoundExitConflicts WHERE trigger_id=?1)")?
        .query_row([id], |r| r.get(0))?;
    if !disputed && proofs.len() < 2 {
        return Ok(false);
    }
    for exit in proofs.iter() {
        tx.execute("INSERT OR IGNORE INTO CronBoundExitConflicts(trigger_id,outcome,finished_at) VALUES(?1,?2,?3)",params![id,exit.outcome,exit.time])?;
    }
    tx.execute(
        "DELETE FROM CronUnmatchedBoundExits WHERE trigger_id=?1",
        [id],
    )?;
    if !disputed {
        withdraw(tx, id)?;
    }
    defer(tx, id, false)?;
    Ok(true)
}

pub(super) fn apply(tx: &Transaction, id: &str, e: &Evidence) -> Result<bool> {
    if let Some(time) = e.sample {
        tx.execute("UPDATE CronTriggers SET script_started_at=?1 WHERE id=?2 AND script_started_at IS NULL AND started_at<=?1
 AND ?1<=unixepoch('subsec')*1000 AND (finished_at IS NULL OR state='unknown' OR ?1<=finished_at)",params![time,id])?;
    }
    // A truncated canonical exit must block pruning even if this execution
    // already has a terminal state. Never invent an exit from a broken file.
    if e.damaged && e.verified.is_empty() && e.legacy.is_none() {
        defer(tx, id, !e.canonical)?;
        return Ok(false);
    }
    let mut proofs = e.verified.clone();
    if reconcile(tx, id, &mut proofs)? {
        return Ok(true);
    }
    let bound = e.verified.first();
    let legacy = tx
        .prepare_cached(
            "SELECT cron_id,source,started_at,stopped FROM CronLegacyExitBookings
 WHERE trigger_id=?1 AND bound=0",
        )?
        .query_row([id], Run::row)
        .optional()?;
    let exists: bool = tx
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM CronTriggers WHERE id=?1)")?
        .query_row([id], |r| r.get(0))?;
    if bound.is_some() && legacy.is_some() {
        withdraw(tx, id)?;
    }
    if !exists {
        let Some(exit) = bound else {
            return Ok(!e.damaged);
        };
        tx.execute("INSERT OR IGNORE INTO CronUnmatchedBoundExits(trigger_id,outcome,finished_at) VALUES(?1,?2,?3)",params![id,exit.outcome,exit.time])?;
        let pruned = tx
            .prepare_cached(
                "SELECT cron_id,source,started_at,0 FROM CronPrunedUnknownRuns WHERE trigger_id=?1",
            )?
            .query_row([id], Run::row)
            .optional()?;
        if let Some(run) = legacy.or(pruned) {
            let state = if run.stopped {
                "stopped"
            } else if exit.code() == Some(0) {
                "finished"
            } else {
                "failed"
            };
            run.book(tx, id, exit, true)?;
            run.credit(tx, id, state, exit.time)?;
            tx.execute(
                "DELETE FROM CronPrunedUnknownRuns WHERE trigger_id=?1",
                [id],
            )?;
        }
        return Ok(true);
    }
    let row=tx.prepare_cached("SELECT cron_id,source,started_at,COALESCE(stop_requested,0),state,finished_at,exit_code,
 COALESCE(stop_exit_verified,0),stop_exit_at FROM CronTriggers
 WHERE id=?1 AND counted=0 AND owner IS NOT NULL AND started_at IS NOT NULL")?.query_row([id],|r|Ok((Run::row(r)?,r.get::<_,String>(4)?,r.get::<_,Option<i64>>(5)?,r.get::<_,Option<i64>>(6)?,r.get::<_,bool>(7)?,r.get::<_,Option<i64>>(8)?))).optional()?;
    let Some((run, state, end, code, verified, stop_time)) = row else {
        let counted: bool =
            tx.query_row("SELECT counted FROM CronTriggers WHERE id=?1", [id], |r| {
                r.get(0)
            })?;
        return Ok(counted && !e.damaged);
    };
    let terminal = matches!(state.as_str(), "finished" | "failed" | "stopped") && end.is_some();
    let (state, time, changed) = if let Some(time) = end.filter(|_| terminal) {
        (state, time, false)
    } else {
        let (outcome, time, code, reason) = if let Some(time) = stop_time.filter(|_| verified) {
            ("stopped", time, code, Some("cancelled"))
        } else {
            let Some(exit) = bound.or(e.legacy.as_ref()) else {
                defer(tx, id, !e.canonical)?;
                return Ok(false);
            };
            if bound.is_none() {
                let observed:bool=tx.query_row("SELECT COUNT(*)=1 AND MAX(outcome)=?2 AND MAX(finished_at)=?3 FROM CronExitObservations WHERE trigger_id=?1",params![id,exit.outcome,exit.time],|r|r.get(0))?;
                if exit.time < run.start || !observed {
                    defer(tx, id, false)?;
                    return Ok(false);
                }
            }
            run.book(tx, id, exit, bound.is_some())?;
            tx.prepare_cached("DELETE FROM CronExitObservations WHERE trigger_id=?1")?
                .execute([id])?;
            tx.prepare_cached("DELETE FROM CronUnmatchedBoundExits WHERE trigger_id=?1")?
                .execute([id])?;
            if run.stopped {
                ("stopped", exit.time, exit.code(), Some("cancelled"))
            } else if exit.code() == Some(0) {
                ("finished", exit.time, exit.code(), None)
            } else {
                ("failed", exit.time, exit.code(), exit.signal())
            }
        };
        if run.stopped&&tx.execute("UPDATE CronTriggers SET stop_exit_at=?1,exit_code=?2,stop_exit_verified=1
 WHERE id=?3 AND state='running' AND instance_id IN(SELECT instance_id FROM CronStopRequests WHERE targets IS NOT NULL AND signalled=1)",
 params![time,code,id])?>0{return Ok(false)}
        let changed = tx
            .prepare_cached(
                "UPDATE CronTriggers SET state=?1,finished_at=?2,exit_code=?3,reason=?4
 WHERE id=?5 AND state IN('running','queued','unknown') AND counted=0",
            )?
            .execute(params![outcome, time, code, reason, id])?;
        if changed != 1 {
            return Ok(false);
        }
        (outcome.into(), time, true)
    };
    finish(tx, id, &run, &state, time, changed)
}

// No real exit and no permission to requeue. Only a durable stop request
// can turn this uncertainty into a counted cancellation.
pub(super) fn interrupted(tx: &Transaction, id: &str, cancelled: bool) -> Result<()> {
    if !cancelled {
        tx.execute(
            "UPDATE CronTriggers SET state='unknown',reason='restart',exit_code=NULL,
 finished_at=CAST(unixepoch('subsec')*1000 AS INTEGER) WHERE id=?1 AND state='running'",
            [id],
        )?;
        return update_instance(tx, id, 4);
    }
    let (run,time)=tx.query_row("UPDATE CronTriggers SET state='stopped',reason='cancelled',
 finished_at=COALESCE(stop_exit_at,CAST(unixepoch('subsec')*1000 AS INTEGER)) WHERE id=?1 AND state='running' AND stop_requested=1
 RETURNING cron_id,source,started_at,stop_requested,finished_at",[id],|r|Ok((Run::row(r)?,r.get(4)?)))?;
    finish(tx, id, &run, "stopped", time, true)?;
    Ok(())
}

fn finish(
    tx: &Transaction,
    id: &str,
    run: &Run,
    state: &str,
    time: i64,
    changed: bool,
) -> Result<bool> {
    settle(
        tx,
        id,
        run,
        state,
        time,
        changed,
        time.saturating_sub(run.start).max(0),
    )
}

fn settle(
    tx: &Transaction,
    id: &str,
    run: &Run,
    state: &str,
    time: i64,
    changed: bool,
    elapsed: i64,
) -> Result<bool> {
    update_instance(
        tx,
        id,
        match state {
            "finished" => 1,
            "stopped" => 2,
            _ => 3,
        },
    )?;
    if changed {
        tx.prepare_cached(
            "UPDATE Crontabs SET last_running_time=?1 WHERE id=?2 AND last_execution_time=?3 AND
 (last_instance_id=(SELECT instance_id FROM CronTriggers WHERE id=?4) OR
 (last_instance_id IS NULL AND (SELECT instance_id FROM CronTriggers WHERE id=?4)=
 (SELECT id FROM RunningInstances WHERE cron_id=?2 ORDER BY started_at DESC,id DESC LIMIT 1)))",
        )?
        .execute(params![elapsed / 1000, run.task, run.start / 1000, id])?;
    }
    if tx.prepare_cached("UPDATE CronTriggers SET counted=1,exit_pending=NULL WHERE id=?1 AND counted=0 AND started_at IS NOT NULL AND state IN('finished','failed','stopped')")?.execute([id])?==1{
 run.credit_duration(tx,id,state,time,elapsed)?;
 }
    Ok(true)
}

// A shell can publish the wrapper's log but only an unowned execution may
// settle from its HTTP callback. Managed executions need supervisor evidence.
pub(in crate::panel) fn shell_exit(
    tx: &Transaction,
    id: &str,
    task: i64,
    code: Option<i64>,
    stopped: bool,
    elapsed: Option<i64>,
    reported_end: Option<i64>,
    now: i64,
) -> Result<()> {
    let row = tx
        .query_row(
            "SELECT cron_id,source,started_at,coalesce(stop_requested,0)
        FROM CronTriggers WHERE id=?1 AND cron_id=?2 AND owner IS NULL AND started_at IS NOT NULL
        AND NOT EXISTS(SELECT 1 FROM CronBoundExitConflicts WHERE trigger_id=?1)",
            params![id, task],
            Run::row,
        )
        .optional()?;
    let Some(run) = row else { return Ok(()) };
    if run.stopped
        && tx.execute(
            "UPDATE CronTriggers SET
        exit_code=CASE WHEN stop_exit_at IS NULL THEN ?2 ELSE exit_code END,
        stop_exit_at=coalesce(stop_exit_at,?3)
        WHERE id=?1 AND state='running' AND instance_id IN
        (SELECT instance_id FROM CronStopRequests WHERE targets IS NOT NULL AND signalled=1)",
            params![id, code, reported_end.unwrap_or(now)],
        )? != 0
    {
        return Ok(());
    }
    let state = if run.stopped || stopped {
        "stopped"
    } else {
        match code {
            None => "unknown",
            Some(0) => "finished",
            Some(_) => "failed",
        }
    };
    let changed=tx.execute("UPDATE CronTriggers SET state=?2,reason=?3,exit_code=?4,
        finished_at=coalesce(CASE WHEN ?5>=started_at THEN ?5 END,CASE WHEN state='unknown' THEN finished_at END,?6)
        WHERE id=?1 AND (state IN ('running','queued') OR (state='unknown' AND ?2<>'unknown'))",
        params![id,state,run.stopped.then_some("cancelled"),code,reported_end,now])?>0;
    let Some((state,end,counted))=tx.query_row(
        "SELECT state,finished_at,counted FROM CronTriggers WHERE id=?1 AND finished_at IS NOT NULL",
        [id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,bool>(2)?))).optional()? else{return Ok(())};
    if state == "unknown" {
        return update_instance(tx, id, 4);
    }
    if !matches!(state.as_str(), "finished" | "failed" | "stopped") {
        return Ok(());
    }
    let duration = elapsed
        .unwrap_or_else(|| end.saturating_sub(run.start))
        .max(0);
    settle(tx, id, &run, &state, end, changed && !counted, duration)?;
    Ok(())
}

// A stats-only receipt must never create a trigger or displace an active
// supervisor. The owner and counted bit are checked under the caller's lock.
pub(in crate::panel) fn record_stats(
    tx: &Transaction,
    id: &str,
    task: i64,
    code: i64,
    elapsed: i64,
    finished: Option<i64>,
    now: i64,
) -> Result<bool> {
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM CronBoundExitConflicts WHERE trigger_id=?1)",
        [id],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(true);
    }
    let row=tx.query_row("SELECT state,owner IS NULL,started_at,coalesce(finished_at,?3),source,coalesce(stop_requested,0)
  FROM CronTriggers WHERE id=?1 AND cron_id=?2",params![id,task,now],|r|Ok((r.get::<_,String>(0)?,r.get::<_,bool>(1)?,r.get::<_,Option<i64>>(2)?,r.get::<_,i64>(3)?,r.get::<_,String>(4)?,r.get::<_,bool>(5)?))).optional()?;
    let Some((state, unowned, start, end, source, stopped)) = row else {
        return tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM CronHistoryRetention WHERE id=1 AND cutoff>?1)",
            [finished],
            |r| r.get(0),
        );
    };
    if unowned&&matches!(state.as_str(),"running"|"unknown"){
  shell_exit(tx,id,task,Some(code),false,Some(elapsed),finished,now)?;
 }else if let Some(start)=start && tx.execute("UPDATE CronTriggers SET counted=1,exit_pending=NULL WHERE id=?1 AND cron_id=?2 AND counted=0 AND started_at IS NOT NULL AND state IN ('finished','failed','stopped')",params![id,task])?==1{
   Run{task,source,start,stopped}.credit_duration(tx,id,&state,end,elapsed)?;
 }
    Ok(true)
}
