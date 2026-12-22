//! Import accepted develop submissions during an explicitly offline cold start.
//! The previous container must have been fenced by the operator. /proc cannot
//! prove another PID namespace is gone. A local live identity still vetoes it.
mod preledger;

use super::{Result, Task, manual, receipts};
use rusqlite::{Transaction, params};

fn gone(birth: &str) -> Result<u32> {
    let mut parts = birth.split(':');
    let valid = parts.next() == Some("crond")
        && parts.next().is_some_and(|p| {
            p.parse::<u32>()
                .is_ok_and(|pid| pid > 0 && pid <= i32::MAX as u32 && p == pid.to_string())
        })
        && parts
            .next()
            .is_some_and(|v| v.parse::<u64>().is_ok_and(|n| n > 0 && v == n.to_string()))
        && parts.next().is_some_and(|boot| {
            boot.len() == 36
                && boot.bytes().enumerate().all(|(i, c)| {
                    if matches!(i, 8 | 13 | 18 | 23) {
                        c == b'-'
                    } else {
                        c.is_ascii_hexdigit() && !c.is_ascii_uppercase()
                    }
                })
        })
        && parts.next().is_none();
    if valid && let Some(pid) = receipts::dead_owner(birth)? {
        return Ok(pid);
    }
    Err("unverified or live Node process during takeover".into())
}

// Called only inside the IMMEDIATE transaction which installs RustCronFence
// and publishes the ownership journal. Never manufacture a new submission.
pub(super) fn adopt(tx: &Transaction<'_>, database: &std::path::Path) -> Result<()> {
    let mut stmt = tx.prepare(
        "SELECT t.id,t.cron_id,t.source,t.state,t.owner,t.scheduled_at,t.queued_at,
                t.command_identity,t.process_identity,w.owner,l.owner,l.command_identity,
                t.started_at IS NULL AND t.dequeued_at IS NULL AND t.command_started_at IS NULL
                AND t.script_started_at IS NULL AND t.instance_id IS NULL,
                t.started_at IS NOT NULL AND t.instance_id IS NOT NULL,
                t.counted=0 AND t.exit_code IS NULL AND t.finished_at IS NULL
                AND COALESCE(t.stop_requested,0)=0 AND COALESCE(t.exit_pending,0)=0
                AND NOT EXISTS(SELECT 1 FROM CronStopRequests WHERE instance_id=t.instance_id)
                AND NOT EXISTS(SELECT 1 FROM CronBoundExitConflicts WHERE trigger_id=t.id)
                AND NOT EXISTS(SELECT 1 FROM CronLegacyExitBookings WHERE trigger_id=t.id)
         FROM CronTriggers t LEFT JOIN CronConcurrencyWaiters w ON w.trigger_id=t.id
         LEFT JOIN CronConcurrencyLeases l ON l.trigger_id=t.id
         WHERE t.state IN ('queued','running') AND t.owner IS NOT 'rust-timer'
         ORDER BY t.queued_at,t.id",
    )?;
    let mut rows = stmt.query([])?;
    let mut accepted = Vec::new();
    while let Some(row) = rows.next()? {
        let id = row.get::<_, String>(0)?;
        let cron = row.get::<_, i64>(1)?;
        let source = row.get_ref(2)?.as_str()?;
        let state = row.get_ref(3)?.as_str()?;
        let origin = row.get_ref(4)?.as_str()?;
        let slot = row.get::<_, Option<i64>>(5)?;
        let queued = row.get::<_, i64>(6)?;
        let command = row.get::<_, Option<String>>(7)?;
        let process = row.get::<_, Option<String>>(8)?;
        let waiter = row.get::<_, Option<String>>(9)?;
        let holder = row.get::<_, Option<String>>(10)?;
        let leased = row.get::<_, Option<String>>(11)?;
        if !receipts::valid_id(&id)
            || cron <= 0
            || queued <= 0
            || !row.get::<_, bool>(14)?
            || !matches!(
                (origin, source),
                ("http", "manual" | "boot") | ("grpc" | "http", "node" | "recovery")
            )
        {
            return Err("unsupported or ambiguous Node submission".into());
        }
        for identity in [
            waiter.as_ref(),
            holder.as_ref(),
            leased.as_ref(),
            process.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            gone(identity)?;
        }
        if state == "queued" {
            // A crash can occur before waiter registration, or between the
            // permit grant and the atomic start. Neither may have a command.
            if !row.get::<_, bool>(12)?
                || command.is_some()
                || process.is_some()
                || leased.is_some()
                || (waiter.is_some() && holder.is_some())
            {
                return Err("ambiguous queued Node execution".into());
            }
            let valid = match source {
                "manual" | "boot" => slot.is_none() && manual::task(tx, cron, &id)?.is_some(),
                _ => match slot {
                    Some(time) if time > 0 => {
                        Task::load(tx, cron)?.is_some_and(|task| task.owns(&id, time, queued))
                    }
                    _ => false,
                },
            };
            if !valid {
                return Err("changed or unbound Node submission".into());
            }
        } else {
            let birth = command
                .as_deref()
                .ok_or("missing Node supervisor identity")?;
            let pid = gone(birth)?;
            if !row.get::<_, bool>(13)?
                || waiter.is_some()
                || process.as_deref() != Some(birth)
                || leased.as_deref() != Some(birth)
                || !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM RunningInstances r JOIN CronTriggers t
                     ON t.instance_id=r.id AND t.cron_id=r.cron_id
                     WHERE t.id=?1 AND r.pid=?2 AND r.status=0)",
                    params![id, pid],
                    |r| r.get::<_, bool>(0),
                )?
            {
                return Err("unverified Node execution binding".into());
            }
        }
        accepted.push((id, state == "queued"));
    }
    drop(rows);
    let queued_ids = accepted
        .iter()
        .filter(|(_, queued)| *queued)
        .map(|(id, _)| id.as_str())
        .collect();
    receipts::check_unstarted(database, &queued_ids)?;
    preledger::reconcile(tx, database)?;
    for (id, queued) in accepted {
        if queued {
            tx.execute(
                "DELETE FROM CronConcurrencyWaiters WHERE trigger_id=?1",
                [&id],
            )?;
            tx.execute("DELETE FROM CronConcurrencyLeases WHERE trigger_id=?1 AND command_identity IS NULL", [&id])?;
        }
        // Do not change running to queued. The normal startup pass checks
        // receipts and unstarted proofs before marking unknown or dispatching.
        if tx.execute("UPDATE CronTriggers SET owner='rust-timer' WHERE id=?1 AND owner IN ('http','grpc') AND state IN ('running','queued')", [&id])? != 1 {
            return Err("lost Node submission during takeover".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_or_malformed_process_is_not_proof_of_exit() {
        let birth = super::super::queue::identity(std::process::id()).unwrap();
        assert!(gone(&birth).is_err());
        let (prefix, ticks) = birth.rsplit_once(':').unwrap().0.rsplit_once(':').unwrap();
        let boot = birth.rsplit_once(':').unwrap().1;
        assert!(gone(&format!("{prefix}:0{ticks}:{boot}")).is_err());
        assert!(
            gone(&format!(
                "{prefix}:{ticks}:AAAAAAAA-AAAA-AAAA-AAAA-AAAAAAAAAAAA"
            ))
            .is_err()
        );
        for value in [
            "http",
            "crond:0",
            "crond:999:0:invalid",
            "crond:1:123:------------------------------------",
        ] {
            assert!(gone(value).is_err());
        }
    }
}
