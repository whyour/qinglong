//! Opt-in, whole-database continuity. A cursor denotes the first slot which
//! has NOT been admitted. Its advance commits with the corresponding trigger.
use super::{Result, Selection, Task, manual, now, zone};
use ring::digest::{SHA256, digest};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::{collections::BTreeMap, env};

pub(super) fn enabled() -> bool {
    super::production::enabled()
}
pub(super) fn initialize(db: &Connection, all: bool) -> Result<()> {
    let configured = super::production::enabled();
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
    (boot && rule.starts_with("@boot")) || rule == "@once" || (!timed && rule.starts_with("@once"))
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
    deadlines_for(db, None)
}

pub(super) fn deadlines_for(db: &Connection, single: Option<i64>) -> Result<BTreeMap<i64, i64>> {
    let mut times = BTreeMap::new();
    if enabled() && env::var("QL_RUST_ONCE_AT").as_deref() == Ok("1") {
        let mut statement = db.prepare_cached(if single.is_some() {
            "SELECT id,schedule FROM Crontabs WHERE id=?1 AND isDisabled IS NOT 1 AND schedule GLOB '@once *'"
        } else {
            "SELECT id,schedule FROM Crontabs WHERE id>0 AND isDisabled IS NOT 1 AND schedule GLOB '@once *'"
        })?;
        let mut rows = statement.query(rusqlite::params_from_iter(single))?;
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
        let ids = boot_ids(tx)?;
        manual::submit_as(tx, &ids, owner, "boot", None)?;
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Resume {
    pub(super) slots: BTreeMap<(i64, usize), (String, i64, i64)>,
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
        if initial {
            tx.execute("UPDATE RustCronTransfer SET phase='active' WHERE id=1", [])?;
        }
        Ok(Self { slots })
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

pub(super) fn busy(
    tx: &Transaction,
    id: i64,
    replay: bool,
    pulse_epoch: Option<i64>,
) -> Result<bool> {
    // A missing live crond pulse is reported as recovery. It can queue
    // alongside the next live minute, just like a timely pulse. Do not
    // exempt catch-up, older boots, long stalls or a running recovery.
    Ok(tx
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM CronTriggers WHERE cron_id=?1
             AND state='queued' AND (?2 OR (source='recovery' AND owner='rust-timer'
             AND NOT coalesce(scheduled_at>?3 AND queued_at>=scheduled_at
                              AND queued_at<scheduled_at+60000,0))))
             OR EXISTS(SELECT 1 FROM CronTriggers WHERE cron_id=?1
             AND state='running' AND (?2 OR (source='recovery' AND owner='rust-timer')))",
        )?
        .query_row(params![id, replay, pulse_epoch], |r| r.get(0))?)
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

// Legacy subscription commands are also boot jobs. Select once even when
// the command matches both patterns or has an explicit @boot schedule.
// An explicit @once remains controlled exclusively by its durable deadline.
fn boot_ids(tx: &Transaction<'_>) -> Result<Selection> {
    Ok(tx
        .prepare(
            // Preserve an accepted single-instance submission and its
            // queue token across a restart instead of superseding it.
            "SELECT id FROM Crontabs c WHERE id>0 AND isDisabled IS NOT 1
                 AND (schedule GLOB '@boot*' OR (coalesce(schedule,'') NOT GLOB '@once*'
                    AND (command LIKE '%ql repo%' OR command LIKE '%ql raw%')))
                 AND (allow_multiple_instances=1 OR NOT EXISTS(
                    SELECT 1 FROM CronTriggers t JOIN CronManualSubmissions m ON m.trigger_id=t.id
                    WHERE t.cron_id=c.id AND t.state='queued' AND m.token=c.queued_token))",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<Selection>>()?)
}

#[test]
fn legacy_boot_jobs_preserve_pending_submissions_and_one_shot_deadlines() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    db.execute_batch("CREATE TABLE Crontabs(id INTEGER PRIMARY KEY, schedule TEXT, command TEXT, isDisabled INTEGER, allow_multiple_instances INTEGER, queued_token TEXT);
        CREATE TABLE CronTriggers(id TEXT, cron_id INTEGER, state TEXT);
        CREATE TABLE CronManualSubmissions(trigger_id TEXT, token TEXT);
        INSERT INTO Crontabs VALUES
        (1, '0 2 * * *','ql raw x',0,0,NULL),
        (2, '0 3 * * *','cd /ql && ql repo x',0,0,NULL),
        (3, '@boot','ql repo x && ql raw y',0,0,NULL),
        (4, '@boot','echo boot',0,0,NULL),
        (5, '0 4 * * *','ql repo x',1,0,NULL),
        (6, '@once 2040-01-01','ql raw x',0,0,NULL),
        (7, '0 4 * * *','echo daily',0,0,NULL),
        (8, '0 5 * * *','ql repo x',0,0,'current'),
        (9, '@boot','ql raw x',0,1,'both');
        INSERT INTO CronTriggers VALUES('a',8,'queued'),('b',9,'queued');
        INSERT INTO CronManualSubmissions VALUES('a','current'),('b','both');")?;
    let tx = db.transaction()?;
    assert_eq!(boot_ids(&tx)?, Selection::from([1, 2, 3, 4, 9]));
    Ok(())
}
