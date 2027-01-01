use super::*;

fn database() -> Result<Connection> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../../db/sql/panel_schema.sql"))?;
    db.execute_batch(
        "INSERT INTO Crontabs(id,name,command,schedule,recovery_from,isDisabled,status,createdAt,updatedAt)
         VALUES(1,'one','echo 1','0 * * * * *',1,0,1,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP),
               (2,'two','echo 2','0 * * * * *',1,0,1,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);",
    )?;
    Ok(db)
}

#[test]
fn single_edit_preserves_other_due_slots_and_audit_history() -> Result<()> {
    let mut db = database()?;
    let mut timers = Timers::load(
        &mut db,
        &Selection::from([1, 2]),
        "test",
        &Timers::default(),
        true,
    )?;
    // This task is already due. An unrelated edit must not move its slot.
    let old = timers.cursors.insert((2, 0), 1).unwrap();
    assert!(timers.next.remove(&(old, 2, 0)));
    timers.next.insert((1, 2, 0));
    db.execute("UPDATE CronPlanRules SET since=42 WHERE cron_id='2'", [])?;
    db.execute(
        "INSERT INTO CronPlanRules(cron_id,rule_index,schedule,zone,since,until)
         VALUES('9',0,'historical','UTC',1,2)",
        [],
    )?;
    let scope = Selection::from([1]);
    let tx = db.transaction()?;
    tx.execute(
        r#"UPDATE Crontabs SET schedule='1 * * * * *',extra_schedules='[{"schedule":"2 * * * * *"}]',recovery_from=2 WHERE id=1"#,
        [],
    )?;
    let next = Timers::stage_scope(&tx, &scope, "test", &timers, Some(1))?;
    audit_scope(&tx, &scope, &next, true, Some(1))?;
    tx.commit()?;
    timers.install_one(1, next);
    assert_eq!(timers.next.first(), Some(&(1, 2, 0)));
    assert_eq!(timers.next.len(), 3);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM CronPlanRules WHERE cron_id='9'",
            [],
            |r| r.get::<_, u32>(0)
        )?,
        0
    );
    assert_eq!(timers.parsed.len(), 3);
    assert_eq!(timers.cursors.len(), 3);
    assert_eq!(timers.parsed["0 * * * * *"].1, 1);
    assert_eq!(timers.tasks[&1].revision, 2);
    assert_eq!(timers.tasks[&2].revision, 1);
    assert_eq!(
        db.query_row(
            "SELECT since FROM CronPlanRules WHERE cron_id='2' AND until IS NULL",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        42
    );
    let tx = db.transaction()?;
    tx.execute("UPDATE Crontabs SET schedule='invalid' WHERE id=1", [])?;
    assert!(Timers::stage_scope(&tx, &scope, "test", &timers, Some(1)).is_err());
    tx.rollback()?;
    assert_eq!(timers.tasks[&1], Task::load(&db, 1)?.unwrap());
    let tx = db.transaction()?;
    tx.execute("UPDATE Crontabs SET isDisabled=1 WHERE id=1", [])?;
    let next = Timers::stage_scope(&tx, &scope, "test", &timers, Some(1))?;
    audit_scope(&tx, &scope, &next, true, Some(1))?;
    tx.commit()?;
    timers.install_one(1, next);
    assert_eq!(timers.next.len(), 1);
    assert_eq!(timers.parsed.len(), 1);
    assert_eq!(timers.cursors, BTreeMap::from([((2, 0), 1)]));
    assert!(timers.parsed.contains_key("0 * * * * *"));
    assert_eq!(timers.next.first(), Some(&(1, 2, 0)));
    Ok(())
}

#[test]
fn manual_submission_still_rejects_a_superseded_token() -> Result<()> {
    let mut db = database()?;
    let tx = db.transaction()?;
    let jobs = manual::submit(&tx, &Selection::from([1]), "test")?;
    let first = jobs["data"][0]["triggerId"].as_str().unwrap();
    assert!(manual::task(&tx, 1, first)?.is_some());
    manual::submit(&tx, &Selection::from([1]), "test")?;
    assert!(manual::task(&tx, 1, first)?.is_none());
    Ok(())
}

#[test]
fn manual_tail_checks_every_snapshot_before_skipping_command_builds() -> Result<()> {
    let mut db = database()?;
    db.execute("UPDATE Crontabs SET allow_multiple_instances=1 WHERE id=1", [])?;
    let tx = db.transaction()?;
    manual::submit(&tx, &Selection::from([1, 2]), "test")?;
    manual::submit(&tx, &Selection::from([1]), "test")?;
    assert!(manual::current_tail(&tx, "test")?);
    assert!(!manual::current_tail(&tx, "foreign")?);
    for change in [
        "UPDATE Crontabs SET queued_token='new' WHERE id=2",
        "UPDATE Crontabs SET command='different' WHERE id=2",
        "UPDATE Crontabs SET isDisabled=1 WHERE id=1",
        "UPDATE Crontabs SET recovery_from=NULL WHERE id=2",
        "UPDATE Crontabs SET status=1 WHERE id=2",
        "UPDATE CronConcurrencyWaiters SET owner='foreign' WHERE trigger_id LIKE '%-1'",
        "UPDATE CronTriggers SET source='boot' WHERE cron_id=1",
        "UPDATE CronTriggers SET stop_requested=1 WHERE cron_id=2",
        "UPDATE CronManualSubmissions SET snapshot='{}' WHERE trigger_id LIKE '%-2'",
        "DELETE FROM CronManualSubmissions WHERE trigger_id LIKE '%-1'",
    ] {
        tx.execute_batch("SAVEPOINT changes")?;
        assert!(tx.execute(change, [])? > 0);
        assert!(!manual::current_tail(&tx, "test")?, "{change}");
        tx.execute_batch("ROLLBACK TO changes; RELEASE changes")?;
    }
    assert!(manual::current_tail(&tx, "test")?);
    manual::submit(&tx, &Selection::from([2]), "test")?;
    assert!(!manual::current_tail(&tx, "test")?);
    Ok(())
}

#[test]
fn manual_restore_only_locks_for_missing_waiters() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("restore.sqlite");
    let mut db = Connection::open(&file)?;
    db.execute_batch(include_str!("../../db/sql/panel_schema.sql"))?;
    db.busy_timeout(Duration::ZERO)?;
    db.execute_batch(
        "INSERT INTO Crontabs(id,command,createdAt,updatedAt)
         VALUES(1,'echo ok',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
    )?;
    let scope = Selection::from([1]);
    let tx = db.transaction()?;
    manual::submit(&tx, &scope, "test")?;
    tx.commit()?;
    let mut other = Connection::open(&file)?;
    let lock = other.transaction_with_behavior(TransactionBehavior::Immediate)?;
    manual::restore(&mut db, &scope, "test")?;
    lock.rollback()?;
    db.execute("DELETE FROM CronConcurrencyWaiters", [])?;
    manual::restore(&mut db, &scope, "test")?;
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM CronConcurrencyWaiters WHERE owner='test'",
            [],
            |r| r.get::<_, i64>(0),
        )?,
        1
    );
    Ok(())
}
