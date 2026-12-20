//! Opt-in, whole-database continuity. A cursor denotes the first slot which
//! has NOT been admitted. Its advance commits with the corresponding trigger.
use super::{Result, Selection, Task, manual, now, zone};
use ring::digest::{SHA256, digest};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::{collections::BTreeMap, env};

pub(super) fn enabled() -> bool {
    env::var("QL_RUST_DURABLE").as_deref() == Ok("1")
}
pub(super) fn initialize(db: &Connection, all: bool) -> Result<()> {
    let configured = env::var_os("QL_RUST_CRON_HANDOFF").is_some();
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='RustCronTransfer')",
        [],
        |r| r.get(0),
    )?;
    if exists
        && db.query_row("SELECT EXISTS(SELECT 1 FROM RustCronTransfer)", [], |r| {
            r.get::<_, bool>(0)
        })?
        && !(configured && enabled())
    {
        return Err("resume unfinished durable Node handoff before changing scheduler mode".into());
    }
    if !enabled() {
        if [
            "QL_RUST_BOOT_ID",
            "QL_RUST_ONCE_AT",
            "QL_RUST_CROND_DIR",
            "QL_RUST_DURABLE",
        ]
        .iter()
        .any(|n| env::var_os(n).is_some())
        {
            return Err("special schedules require QL_RUST_DURABLE=1".into());
        }
        return Ok(());
    }
    if !all {
        return Err("durable scheduling requires full HTTP ownership".into());
    }
    if env::var_os("QL_RUST_BOOT_ID").is_some()
        && env::var("QL_RUST_BOOT_ID").map_or(true, |s| s.trim().is_empty() || s.len() > 256)
    {
        return Err("missing or invalid logical boot identifier".into());
    }
    db.execute_batch("CREATE TABLE IF NOT EXISTS RustCronTransfer(
        id INTEGER PRIMARY KEY CHECK(id=1), phase TEXT NOT NULL, since INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS RustCronCursors(
        cron_id INTEGER NOT NULL, idx INTEGER NOT NULL, rule TEXT NOT NULL, revision INTEGER NOT NULL,
        zone TEXT NOT NULL, next_at INTEGER NOT NULL, PRIMARY KEY(cron_id,idx));
        CREATE TABLE IF NOT EXISTS RustCronSpecial(
        kind TEXT NOT NULL, epoch TEXT NOT NULL, PRIMARY KEY(kind,epoch));")?;
    Ok(())
}
pub(super) fn phase(db: &Connection) -> Result<Option<String>> {
    if !enabled() {
        return Ok(None);
    }
    Ok(db
        .query_row("SELECT phase FROM RustCronTransfer WHERE id=1", [], |r| {
            r.get(0)
        })
        .optional()?)
}
pub(super) fn withdrawing(db: &Connection) -> Result<()> {
    if enabled() {
        // Retain the original boundary across lost replies and repeated deaths.
        db.execute(
            "INSERT INTO RustCronTransfer VALUES(1,'withdrawing',?1)
        ON CONFLICT(id) DO UPDATE SET phase='withdrawing'",
            [now()],
        )?;
    }
    Ok(())
}

pub(super) fn timestamp(rule: &str) -> Option<i64> {
    if env::var("QL_RUST_ONCE_AT").as_deref() != Ok("1") {
        return None;
    }
    let s = rule.strip_prefix("@once ")?;
    if !s.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    match s.len() {
        10 => s.parse::<i64>().ok()?.checked_mul(1000),
        13 => s.parse().ok(),
        _ => None,
    }
}
// Node treats both markers as prefixes. A suffix on @once is opaque
// unless the operator explicitly enables Rust's timestamp extension.
fn legacy_special(rule: &str, boot: bool, timed: bool) -> bool {
    (boot && rule.starts_with("@boot"))
        || rule == "@once"
        || (!timed && rule.starts_with("@once"))
}

pub(super) fn supported(rule: &str) -> bool {
    enabled()
        && (legacy_special(
            rule,
            env::var_os("QL_RUST_BOOT_ID").is_some(),
            env::var("QL_RUST_ONCE_AT").as_deref() == Ok("1"),
        ) || timestamp(rule).is_some())
}

pub(super) fn deadlines(db: &Connection) -> Result<BTreeMap<i64, i64>> {
    let mut times = BTreeMap::new();
    if enabled() && env::var("QL_RUST_ONCE_AT").as_deref() == Ok("1") {
        let mut statement=db.prepare("SELECT id,schedule FROM Crontabs WHERE id>0 AND isDisabled IS NOT 1 AND schedule GLOB '@once *'")?;
        let mut rows = statement.query([])?;
        let mut used = db.prepare(
            "SELECT EXISTS(SELECT 1 FROM RustCronSpecial WHERE kind='once' AND epoch=?1)",
        )?;
        while let Some(row) = rows.next()? {
            let id = row.get::<_, i64>(0)?;
            if let Some(at) = timestamp(&row.get::<_, String>(1)?)
                && !used.query_row([format!("{id}:{at}")], |r| r.get::<_, bool>(0))?
            {
                times.insert(id, at);
            }
        }
    }
    Ok(times)
}
pub(super) fn submit_due(tx: &Transaction, owner: &str, at: i64) -> Result<()> {
    for (id, time) in deadlines(tx)? {
        if time <= at
            && tx.execute(
                "INSERT OR IGNORE INTO RustCronSpecial VALUES('once',?1)",
                [format!("{id}:{time}")],
            )? == 1
        {
            manual::submit_as(tx, &Selection::from([id]), owner, "manual", Some(time))?;
        }
    }
    Ok(())
}
pub(super) fn boot(tx: &Transaction, owner: &str) -> Result<()> {
    let Ok(epoch) = env::var("QL_RUST_BOOT_ID") else {
        return Ok(());
    };
    let key = data_encoding::HEXLOWER.encode(digest(&SHA256, epoch.as_bytes()).as_ref());
    if tx.execute(
        "INSERT OR IGNORE INTO RustCronSpecial VALUES('boot',?1)",
        [key],
    )? == 1
    {
        let ids = tx
            .prepare(
                // Preserve an accepted single-instance submission and its
                // queue token across a restart instead of superseding it.
                "SELECT id FROM Crontabs c WHERE id>0 AND schedule GLOB '@boot*' AND isDisabled IS NOT 1
                 AND (allow_multiple_instances=1 OR NOT EXISTS(
                    SELECT 1 FROM CronTriggers t JOIN CronManualSubmissions m ON m.trigger_id=t.id
                    WHERE t.cron_id=c.id AND t.state='queued' AND m.token=c.queued_token))",
            )?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<Selection>>()?;
        manual::submit_as(tx, &ids, owner, "boot", None)?;
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Resume {
    pub(super) slots: BTreeMap<(i64, usize), (String, i64, i64)>,
    pub(super) boundary: Option<i64>,
}
impl Resume {
    pub(super) fn read(tx: &Transaction, initial: bool) -> Result<Self> {
        if !enabled() {
            return Ok(Self::default());
        }
        let slots = tx
            .prepare("SELECT cron_id,idx,rule,revision,next_at FROM RustCronCursors WHERE zone=?1")?
            .query_map([zone()], |r| {
                Ok(((r.get(0)?, r.get(1)?), (r.get(2)?, r.get(3)?, r.get(4)?)))
            })?
            .collect::<rusqlite::Result<_>>()?;
        // Even the removal of disabled rules rolls back on a rejected snapshot.
        tx.execute("DELETE FROM RustCronCursors", [])?;
        let boundary = if initial {
            let since = tx
                .query_row(
                    "SELECT since FROM RustCronTransfer WHERE id=1 AND phase='withdrawing'",
                    [],
                    |r| r.get(0),
                )
                .optional()?;
            tx.execute("UPDATE RustCronTransfer SET phase='active' WHERE id=1", [])?;
            // Standalone startup also fences crond. Its persistent fencing
            // timestamp is not the start of a live scheduler handoff.
            since.filter(|_| env::var("QL_RUST_CRON_HANDOFF").as_deref() == Ok("node"))
        } else {
            None
        };
        Ok(Self { slots, boundary })
    }
}
pub(super) fn save(tx: &Transaction, task: &Task, index: usize, next: i64, tz: &str) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO RustCronCursors VALUES(?1,?2,?3,?4,?5,?6)
    ON CONFLICT(cron_id,idx) DO UPDATE SET next_at=excluded.next_at",
    )?
    .execute(params![
        task.id,
        index,
        task.rules[index],
        task.revision,
        tz,
        next
    ])?;
    Ok(())
}

pub(super) fn busy(tx: &Transaction, id: i64, replay: bool) -> Result<bool> {
    // The first live slot must also wait for the final recovery submission.
    // A live/live pair still goes through the ordinary overlap policy.
    Ok(tx
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM CronTriggers WHERE cron_id=?1
             AND state='queued' AND (?2 OR (source='recovery' AND owner='rust-timer')))
             OR EXISTS(SELECT 1 FROM CronTriggers WHERE cron_id=?1
             AND state='running' AND (?2 OR (source='recovery' AND owner='rust-timer')))",
        )?
        .query_row(params![id, replay], |r| r.get(0))?)
}

#[cfg(test)]
mod tests {
    use super::legacy_special;

    #[test]
    fn legacy_rules_respect_boot_ownership_and_explicit_timestamps() {
        for rule in ["@boot", "@boot legacy", "@boot:old"] {
            assert!(legacy_special(rule, true, false));
            assert!(!legacy_special(rule, false, false));
        }
        for rule in ["@once manual", "@once 2208988800", "@once:old"] {
            assert!(legacy_special(rule, false, false));
            assert!(!legacy_special(rule, false, true));
        }
        assert!(legacy_special("@once", false, true));
        assert!(!legacy_special("@BOOT", true, false));
        assert!(!legacy_special("0 * * * *", true, false));
    }
}
