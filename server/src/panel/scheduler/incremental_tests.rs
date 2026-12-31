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
