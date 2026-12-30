//! Only an authenticated panel session can acknowledge a single interrupted
//! claim. Neither a PID from an old container nor a callback proves completion.
use super::{
    Call, Connection, Result, STAMP, Value, arm, enqueue, find, invalid, json, params, ready,
    success,
};
use rusqlite::OptionalExtension;

pub(super) fn adopt(db: &Connection, at: i64) -> Result<()> {
    // In Node onBefore commits status=running before any hook or process.
    // A queued row with a PID may be an overlapping request. Never signal it.
    let mut rows = db.prepare(
        "SELECT id,status,pid IS NULL OR pid='' FROM Subscriptions
        WHERE status IN (0,3) AND NOT EXISTS (
           SELECT 1 FROM RustSubscriptionQueue q WHERE q.id=Subscriptions.id)
        ORDER BY updatedAt,id",
    )?;
    let legacy = rows
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, bool>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    // Preserve the order of Node's durable queue entries without colliding
    // with one another at the same restart timestamp.
    let first = at.saturating_sub(legacy.len() as i64);
    for (index, (id, status, no_pid)) in legacy.into_iter().enumerate() {
        if status == 3
            && no_pid
            && find(db, id)?.is_some_and(|doc| doc["is_disabled"] != 1 && ready(&doc))
        {
            enqueue(db, id, first + index as i64)?;
        } else {
            db.execute(
                "INSERT INTO RustSubscriptionQueue(id,queued,started) VALUES(?1,?2,2)",
                params![id, at],
            )?;
        }
    }
    db.execute("UPDATE RustSubscriptionQueue SET review=lower(hex(randomblob(16))) WHERE started=2 AND review IS NULL",[])?;
    // Do not advance the clock or repeatedly wake the timer while quarantined.
    db.execute("DELETE FROM RustSubscriptionClock WHERE id IN(SELECT id FROM RustSubscriptionQueue WHERE started=2)",[])?;
    Ok(())
}

pub(in crate::panel::operations) fn annotate(db: &Connection, docs: &mut [Value]) -> Result<()> {
    // Demo never starts the subscription worker. It has no queue to review
    // and must not expose recovery tokens from a previously active volume.
    if crate::panel::demo() {
        return Ok(());
    }
    let mut query = db.prepare(
        "SELECT id,review,CASE WHEN cancelled=0 THEN pending_due END
         FROM RustSubscriptionQueue WHERE started=2 AND review IS NOT NULL",
    )?;
    let mut rows = query.query([])?;
    let mut reviews = std::collections::HashMap::new();
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let token: String = row.get(1)?;
        let pending: Option<i64> = row.get(2)?;
        reviews.insert(id, (token, pending));
    }
    if reviews.is_empty() {
        return Ok(());
    }
    for doc in docs {
        if let Some((token, pending)) = doc["id"].as_i64().and_then(|id| reviews.remove(&id)) {
            doc["recovery"] = json!({"token":token,"pendingDue":if doc["is_disabled"] == 1 {None} else {pending}});
        }
    }
    Ok(())
}

pub(super) fn reconcile(db: &Connection, c: &Call, at: i64) -> Result<Value> {
    if !c.panel_request || c.session.is_none() {
        return Ok(json!({"code":403}));
    }
    let body = &c.body;
    let (Some(id), Some(token), Some(pending)) = (
        body["id"].as_i64(),
        body["token"].as_str(),
        body["runPending"].as_bool(),
    ) else {
        return Ok(invalid());
    };
    if id <= 0
        || token.len() != 32
        || body["reviewed"] != true
        || body.as_object().map_or(0, |v| v.len()) != 4
    {
        return Ok(invalid());
    }
    acknowledge(db, id, token, pending, at)
}

// The caller holds BEGIN IMMEDIATE and rechecks the account in this transaction.
// Consume this review once. The interrupted claim itself is never replayed.
fn acknowledge(db: &Connection, id: i64, token: &str, run_pending: bool, at: i64) -> Result<Value> {
    let stale = || json!({"code":409,"message":"Subscription recovery changed. Refresh and review it again."});
    let Some(due) = db
        .query_row(
            "SELECT CASE WHEN cancelled=0 THEN pending_due END FROM RustSubscriptionQueue
        WHERE id=?1 AND started=2 AND review=?2",
            params![id, token],
            |r| r.get::<_, Option<i64>>(0),
        )
        .optional()?
    else {
        return Ok(stale());
    };
    let Some(doc) = find(db, id)? else {
        return Ok(stale());
    };
    if run_pending && (due.is_none() || doc["is_disabled"] == 1 || !ready(&doc)) {
        return Ok(stale());
    }
    if db.execute(
        "DELETE FROM RustSubscriptionQueue WHERE id=?1 AND started=2 AND review=?2",
        params![id, token],
    )? != 1
    {
        return Ok(stale());
    }
    if let Some(queued) = due.filter(|_| run_pending) {
        enqueue(db, id, queued)?;
    } else {
        db.execute(
            &format!("UPDATE Subscriptions SET status=1,pid=NULL,updatedAt={STAMP} WHERE id=?1"),
            [id],
        )?;
    }
    arm(db, &doc, at)?;
    Ok(success(json!({"id":id,"queued":run_pending})))
}

#[cfg(test)]
mod tests {
    use super::super::worker::initialize_queue;
    use super::*;

    fn initial() -> Result<Connection> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("../../../db/sql/panel_schema.sql"))?;
        db.execute_batch("CREATE TABLE RustSubscriptionQueue(id INTEGER PRIMARY KEY,queued INTEGER NOT NULL,
          started INTEGER NOT NULL DEFAULT 0,cancelled INTEGER NOT NULL DEFAULT 0, pending_due INTEGER);
          INSERT INTO RustSubscriptionQueue VALUES(1,10,1,0,20),(2,11,0,0,NULL),(3,12,2,0,NULL),(4,13,1,1,20);")?;
        for (id, status, pid, disabled) in [
            (1, 0, Some(44), 0),
            (2, 3, None, 0),
            (3, 0, None, 0),
            (4, 0, Some(123), 0),
            (5, 3, None, 0),
            (6, 0, None, 0),
            (7, 3, Some(100), 0),
            (8, 3, None, 1),
            (9, 1, None, 0),
        ] {
            db.execute("INSERT INTO Subscriptions(id,type,url,alias,status,pid,is_disabled,schedule_type,interval_schedule,createdAt,updatedAt)
            VALUES(?1,'file','https://example.invalid/'||?1,'sub'||?1,?2,?3,?4,'interval','{\"type\":\"seconds\",\"value\":2}',1,1)",params![id,status,pid,disabled])?;
        }
        initialize_queue(&db)?;
        adopt(&db, 100)?;
        Ok(db)
    }

    fn review(db: &Connection, id: i64) -> Result<Value> {
        let mut docs = [find(db, id)?.unwrap()];
        annotate(db, &mut docs)?;
        Ok(docs[0]["recovery"].clone())
    }

    #[test]
    fn adopt_queued_once_and_hold_uncertain_legacy_claims() -> Result<()> {
        let db = initial()?;
        let token = review(&db, 1)?;
        initialize_queue(&db)?;
        adopt(&db, 200)?;
        assert_eq!(token, review(&db, 1)?);
        for (id, at) in [(2, 11), (5, 96)] {
            assert!(db.query_row(
                "SELECT started=0 AND queued=?2 FROM RustSubscriptionQueue WHERE id=?1",
                params![id, at],
                |r| r.get::<_, bool>(0)
            )?);
            assert!(review(&db, id)?.is_null());
        }
        for id in [1, 3, 4, 6, 7, 8] {
            assert_eq!(review(&db, id)?["token"].as_str().unwrap().len(), 32);
        }
        assert!(review(&db, 9)?.is_null());
        Ok(())
    }

    #[test]
    fn review_is_bound_to_one_interruption_and_rearms_from_now() -> Result<()> {
        let mut db = initial()?;
        let tx = db.transaction()?;
        let token = review(&tx, 1)?["token"].as_str().unwrap().to_owned();
        assert_eq!(acknowledge(&tx, 3, &token, false, 200)?["code"], 409);
        assert_eq!(acknowledge(&tx, 1, &token, true, 200)?["code"], 200);
        assert!(tx.query_row("SELECT q.started=0 AND q.queued=20 AND q.pending_due IS NULL AND s.pid IS NULL
            AND s.status=3 AND c.due=2200 FROM RustSubscriptionQueue q JOIN Subscriptions s USING(id)
            JOIN RustSubscriptionClock c USING(id) WHERE q.id=1",[],|r|r.get::<_,bool>(0))?);
        assert_eq!(acknowledge(&tx, 1, &token, true, 200)?["code"], 409);
        tx.execute("UPDATE RustSubscriptionQueue SET started=1 WHERE id=1", [])?;
        initialize_queue(&tx)?;
        adopt(&tx, 300)?;
        assert_eq!(acknowledge(&tx, 1, &token, false, 300)?["code"], 409);
        let next = review(&tx, 1)?;
        assert_eq!(
            acknowledge(&tx, 1, next["token"].as_str().unwrap(), false, 300)?["code"],
            200
        );
        assert!(review(&tx, 1)?.is_null());
        assert_eq!(find(&tx, 1)?.unwrap()["status"], 1);
        tx.rollback()?;
        assert_eq!(review(&db, 1)?["token"], token);
        Ok(())
    }

    #[test]
    fn cancelled_or_disabled_claim_never_requeues_and_pending_can_be_discarded() -> Result<()> {
        let db = initial()?;
        for id in [4, 8] {
            let doc = review(&db, id)?;
            assert!(doc["pendingDue"].is_null());
            let token = doc["token"].as_str().unwrap();
            assert_eq!(acknowledge(&db, id, token, true, 200)?["code"], 409);
            assert_eq!(acknowledge(&db, id, token, false, 200)?["code"], 200);
        }
        assert!(!db.query_row(
            "SELECT EXISTS(SELECT 1 FROM RustSubscriptionClock WHERE id=8)",
            [],
            |r| r.get::<_, bool>(0)
        )?);
        let doc = review(&db, 1)?;
        assert_eq!(doc["pendingDue"], 20);
        assert_eq!(
            acknowledge(&db, 1, doc["token"].as_str().unwrap(), false, 200)?["code"],
            200
        );
        assert!(!super::super::busy(&db, 1)?);
        Ok(())
    }
}
