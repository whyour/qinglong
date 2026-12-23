//! Bring supported pre-standalone volumes forward in the same transaction
//! as account and Keyv validation. Never use the fresh-install ledger as
//! evidence that a data repair has already run.
use rusqlite::{Transaction, params};
use std::{collections::HashSet, error::Error};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const SCHEMA: &str = include_str!("../db/sql/panel_schema.sql");

// Static identifiers and SQLite affinities from back/data/schemaMigrations.ts
// and back/cron/schema.ts. Do not infer types from the user's database.
const ADDITIONS: &[(&str, &[(&str, &str)])] = &[
    (
        "CrontabViews",
        &[("filterRelation", "VARCHAR(255)"), ("type", "NUMBER")],
    ),
    (
        "Subscriptions",
        &[
            ("proxy", "VARCHAR(255)"),
            ("autoAddCron", "NUMBER"),
            ("autoDelCron", "NUMBER"),
        ],
    ),
    (
        "Crontabs",
        &[
            ("sub_id", "NUMBER"),
            ("extra_schedules", "JSON"),
            ("task_before", "TEXT"),
            ("task_after", "TEXT"),
            ("log_name", "VARCHAR(255)"),
            ("allow_multiple_instances", "NUMBER"),
            ("work_dir", "VARCHAR(255)"),
            ("queued_token", "VARCHAR(255)"),
            ("max_queue_wait", "INTEGER"),
            ("catchup_seconds", "INTEGER"),
            ("skip_if_pending", "BOOLEAN"),
            ("recovery_from", "BIGINT"),
            ("last_instance_id", "INTEGER"),
        ],
    ),
    ("Envs", &[("isPinned", "NUMBER"), ("labels", "JSON")]),
    (
        "CrontabStats",
        &[
            ("untimed_count", "INTEGER NOT NULL DEFAULT 0"),
            ("fixed_max_time", "NUMBER"),
        ],
    ),
    (
        "CronPlanRules",
        &[("opened_by", "TEXT"), ("closed_by", "TEXT")],
    ),
    (
        "CronLegacyExitBookings",
        &[("bound", "INTEGER NOT NULL DEFAULT 0")],
    ),
    (
        "CronStopBatches",
        &[("status_code", "INTEGER NOT NULL DEFAULT 200")],
    ),
    (
        "CronStopRequests",
        &[
            ("signalled_at", "INTEGER"),
            ("root_identity", "TEXT"),
            ("namespace_owner", "TEXT"),
        ],
    ),
    (
        "CronTriggers",
        &[
            ("queue_live_context", "TEXT"),
            ("dequeued_at", "INTEGER"),
            ("system_dispatch_at", "INTEGER"),
            ("queue_context", "TEXT"),
            ("system_rule", "TEXT"),
            ("command_started_at", "INTEGER"),
            ("instance_id", "INTEGER"),
            ("script_started_at", "INTEGER"),
            ("stop_requested", "INTEGER"),
            ("resume_pending", "INTEGER"),
            ("process_identity", "TEXT"),
            ("command_identity", "TEXT"),
            ("stop_exit_at", "INTEGER"),
            ("stop_exit_verified", "INTEGER"),
            ("exit_pending", "INTEGER"),
        ],
    ),
];

fn columns(tx: &Transaction<'_>, table: &str) -> Result<HashSet<String>> {
    Ok(tx
        .prepare("SELECT name FROM pragma_table_info(?1)")?
        .query_map([table], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

pub(super) fn upgrade(tx: &Transaction<'_>) -> Result<()> {
    let (tables, rest) = SCHEMA
        .split_once("-- Secondary objects")
        .ok_or("missing index section")?;
    let (indexes, ledger) = rest
        .split_once("-- Migration ledger")
        .ok_or("missing ledger section")?;
    // Never silently replace missing user data or a lost execution journal.
    let existing: HashSet<String> = tx
        .prepare("SELECT name FROM main.sqlite_master WHERE type='table'")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for table in [
        "Auths",
        "Apps",
        "Crontabs",
        "CrontabViews",
        "Subscriptions",
        "Envs",
        "Dependences",
    ] {
        if !existing.contains(table) {
            return Err(format!("missing panel table: {table}").into());
        }
    }
    tx.execute_batch(tables)?;
    let applied: HashSet<String> = tx
        .prepare("SELECT id FROM SchemaMigrations")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let repaired = applied.contains("repair-legacy-daily-statistics-v3");
    let prior = if applied.contains("repair-legacy-daily-statistics-v2") {
        2
    } else if applied.contains("repair-legacy-daily-statistics-v1") {
        1
    } else {
        0
    };
    let retained = applied.contains("preserve-cron-stat-retention-v1");
    let bound = applied.contains("preserve-pruned-bound-exits-v1");
    let require = |table: &str| -> Result<()> {
        if !existing.contains(table) {
            return Err(format!("missing execution history: {table}").into());
        }
        Ok(())
    };
    if repaired || prior != 0 || retained || bound {
        for table in ["CronTriggers", "CrontabStats", "RunningInstances"] {
            require(table)?;
        }
    }
    if retained {
        require("CronStatRetention")?;
    }
    if bound {
        for table in [
            "CronLegacyExitBookings",
            "CronBoundExitConflicts",
            "CronUnmatchedBoundExits",
        ] {
            require(table)?;
        }
    }

    if columns(tx, "CronBoundExitConflicts")?.contains("other_outcome") {
        tx.execute_batch(
            "ALTER TABLE CronBoundExitConflicts RENAME TO CronBoundExitConflictPairs",
        )?;
        tx.execute_batch(tables)?;
        tx.execute_batch(
            "INSERT INTO CronBoundExitConflicts(trigger_id,outcome,finished_at)
          SELECT trigger_id,outcome,finished_at FROM CronBoundExitConflictPairs UNION
          SELECT trigger_id,other_outcome,other_finished_at FROM CronBoundExitConflictPairs;
          DROP TABLE CronBoundExitConflictPairs;",
        )?;
    }
    for &(table, additions) in ADDITIONS {
        let fields = columns(tx, table)?;
        for &(column, ty) in additions {
            if !fields.contains(column) {
                tx.execute_batch(&format!(
                    "ALTER TABLE \"{table}\" ADD COLUMN \"{column}\" {ty}"
                ))?;
            }
        }
    }
    tx.execute_batch(indexes)?;
    if !retained && (prior != 0 || repaired) {
        tx.execute_batch("INSERT OR IGNORE INTO CronStatRetention(id,first_day)
          SELECT 1, MIN(COALESCE(MIN(date),date('now','localtime','-1 day')),date('now','localtime','-1 day')) FROM CrontabStats")?;
    }
    if !repaired {
        repair_daily(tx, prior)?;
    }
    if !bound {
        tx.execute_batch(
            "INSERT OR IGNORE INTO CronUnmatchedBoundExits(trigger_id,outcome,finished_at)
          SELECT b.trigger_id,b.outcome,b.finished_at FROM CronLegacyExitBookings b
          WHERE b.bound=1 AND NOT EXISTS (SELECT 1 FROM CronTriggers WHERE id=b.trigger_id)
          AND NOT EXISTS (SELECT 1 FROM CronBoundExitConflicts WHERE trigger_id=b.trigger_id)",
        )?;
    }
    tx.execute_batch(
        "UPDATE Envs SET labels='[]' WHERE CASE WHEN json_valid(labels)
        THEN json_type(labels)<>'array' ELSE 1 END",
    )?;
    tx.execute_batch(ledger)?;
    Ok(())
}

// Match anonymous credits newest day first, separately for each outcome.
// A v2 volume may have had older days deliberately cleared. Only add the
// increased lower bound established by the later-than-booking check.
#[derive(Default)]
struct Credits {
    current: i64,
    previous: i64,
}

impl Credits {
    fn missing(&mut self, exits: i64, saved: i64, later: i64, prior: u8) -> i64 {
        let take = |credit: &mut i64, after: i64| {
            let local = saved.min(exits - after);
            let deficit = exits - local;
            let borrowed = deficit.min(*credit);
            *credit = *credit - borrowed + saved - local;
            deficit - borrowed
        };
        let count = take(&mut self.current, later);
        if prior == 2 {
            (count - take(&mut self.previous, 0)).max(0)
        } else {
            count
        }
    }
}

fn repair_daily(tx: &Transaction<'_>, prior: u8) -> Result<()> {
    // SELECTs and import criteria match back/cron/settlement/legacyDailyStatistics.ts.
    if tx.execute(include_str!("../db/sql/legacy_import.sql"), [])? != 0 {
        tx.execute_batch(include_str!("../db/sql/legacy_last_run.sql"))?;
    }
    // Materialize evidence before writing to the source table. SQLite can
    // spill the ordered result to disk rather than retaining all days in Rust.
    tx.execute_batch(include_str!("../db/sql/legacy_evidence.sql"))?;
    let mut query = tx.prepare("SELECT * FROM temp.ql_daily_evidence ORDER BY cron_id,day DESC")?;
    let mut rows = query.query([])?;
    let mut update = tx.prepare(
        "INSERT INTO CrontabStats
      (ref_id,date,run_count,success_count,fail_count,untimed_count,total_time,max_time,createdAt,updatedAt)
      VALUES (?1,?2,?3,?4,?5,?3,0,0,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)
      ON CONFLICT(ref_id,date) DO UPDATE SET run_count=COALESCE(run_count,0)+excluded.run_count,
        success_count=COALESCE(success_count,0)+excluded.success_count,
        fail_count=COALESCE(fail_count,0)+excluded.fail_count,
        untimed_count=untimed_count+excluded.untimed_count,updatedAt=CURRENT_TIMESTAMP",
    )?;
    let mut task = None;
    let mut success = Credits::default();
    let mut failure = Credits::default();
    while let Some(row) = rows.next()? {
        let id: i64 = row.get("cron_id")?;
        if task != Some(id) {
            task = Some(id);
            success = Credits::default();
            failure = Credits::default();
        }
        let wins = success.missing(
            row.get("successes")?,
            row.get("saved_successes")?,
            row.get("later_successes")?,
            prior,
        );
        let losses = failure.missing(
            row.get("failures")?,
            row.get("saved_failures")?,
            row.get("later_failures")?,
            prior,
        );
        if (prior != 0 && !row.get::<_, bool>("has_bookings")?) || (wins == 0 && losses == 0) {
            continue;
        }
        update.execute(params![
            id,
            row.get::<_, String>("day")?,
            wins + losses,
            wins,
            losses
        ])?;
    }
    drop(rows);
    drop(query);
    tx.execute_batch("DROP TABLE temp.ql_daily_evidence")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn repair_once_and_preserve_history() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(SCHEMA)?;
        db.execute_batch("DELETE FROM SchemaMigrations;
            ALTER TABLE Crontabs DROP COLUMN last_instance_id;
            ALTER TABLE CronTriggers DROP COLUMN queue_live_context;
            ALTER TABLE CrontabStats DROP COLUMN untimed_count;
            INSERT INTO Envs(labels,createdAt,updatedAt) VALUES('old',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
            INSERT INTO Crontabs(id,command,createdAt,updatedAt) VALUES (9,'echo ok',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
            INSERT INTO RunningInstances(cron_id,pid,started_at,finished_at,status,exit_code,createdAt,updatedAt)
            VALUES (9,42,unixepoch()-3,unixepoch(),1,0,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP),
                   (9,42,unixepoch()-3,unixepoch(),1,0,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP),
                   (9,43,unixepoch()-3,unixepoch(),3,7,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);")?;
        for _ in 0..2 {
            let tx = db.transaction()?;
            upgrade(&tx)?;
            assert!(columns(&tx, "CronTriggers")?.contains("queue_live_context"));
            assert_eq!(
                tx.query_row("SELECT labels FROM Envs", [], |r| r.get::<_, String>(0))?,
                "[]"
            );
            assert_eq!(
                tx.query_row("SELECT last_instance_id FROM Crontabs", [], |r| r
                    .get::<_, i64>(0))?,
                3
            );
            assert_eq!(
                tx.query_row("SELECT count(*) FROM CronTriggers", [], |r| r
                    .get::<_, i64>(0))?,
                2
            );
            assert_eq!(
                tx.query_row(
                    "SELECT run_count,success_count,fail_count,untimed_count FROM CrontabStats",
                    [],
                    |r| Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?
                    ))
                )?,
                (2, 1, 1, 2)
            );
            tx.commit()?;
        }
        Ok(())
    }

    #[test]
    fn broken_schema_rolls_back_columns_and_ledger() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(SCHEMA)?;
        db.execute_batch(
            "DELETE FROM SchemaMigrations;
            ALTER TABLE Crontabs DROP COLUMN queued_token;
            ALTER TABLE RunningInstances DROP COLUMN exit_code;",
        )?;
        let tx = db.transaction()?;
        assert!(upgrade(&tx).is_err());
        tx.rollback()?;
        let tx = db.transaction()?;
        assert!(!columns(&tx, "Crontabs")?.contains("queued_token"));
        assert_eq!(
            tx.query_row("SELECT count(*) FROM SchemaMigrations", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
        Ok(())
    }

    #[test]
    fn never_recreate_a_lost_trigger_journal() -> Result<()> {
        for table in [
            "CronTriggers",
            "CrontabStats",
            "RunningInstances",
            "CronStatRetention",
            "CronLegacyExitBookings",
            "CronBoundExitConflicts",
            "CronUnmatchedBoundExits",
        ] {
            let mut db = Connection::open_in_memory()?;
            db.execute_batch(SCHEMA)?;
            db.execute_batch(&format!("DROP TABLE {table}"))?;
            let tx = db.transaction()?;
            assert!(upgrade(&tx).is_err(), "{table}");
            tx.rollback()?;
        }
        Ok(())
    }
}
