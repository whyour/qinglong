//! A manual run must not look rejected when SQLite may already be committing.
//! The HTTP deadline and the writer race for one decision, never for a second
//! place in the scheduler queue. No database work runs under the decision lock.
use super::{REPLY_TIMEOUT, Reply};
use serde_json::json;
use std::sync::{Arc, OnceLock};
use tokio::{sync::oneshot, time::Instant};

pub(super) struct Submission {
    deadline: Instant,
    en: bool,
    // None cancels the transaction. Some identifies a commit in progress.
    decision: OnceLock<Option<Vec<(i64, String)>>>,
}

impl Submission {
    pub(super) fn new(en: bool) -> Arc<Self> {
        Arc::new(Self {
            deadline: Instant::now() + REPLY_TIMEOUT,
            en,
            decision: OnceLock::new(),
        })
    }

    // Called only after the final authorization check, immediately before COMMIT.
    pub(super) fn begin_commit(&self, response: &Reply) -> bool {
        let Some(rows) = response.body["data"].as_array() else {
            return false;
        };
        let receipts = rows
            .iter()
            .map(|row| Some((row["taskId"].as_i64()?, row["triggerId"].as_str()?.to_owned())))
            .collect::<Option<Vec<_>>>();
        receipts.is_some()
            && Instant::now() < self.deadline
            && self.decision.set(receipts).is_ok()
    }

    pub(super) async fn receive(&self, mut rx: oneshot::Receiver<Reply>) -> Reply {
        if let Ok(Ok(reply)) = tokio::time::timeout_at(self.deadline, &mut rx).await {
            return reply;
        }
        // Preserve a definitive response sent in the same turn as the timeout.
        rx.close();
        if let Ok(reply) = rx.try_recv() {
            return reply;
        }
        let Some(receipts) = self.decision.get_or_init(|| None) else {
            return Reply::unavailable();
        };
        // The writer won. Neither claim success nor suggest retrying a job
        // that may already be durable. IDs can be looked up via /:id/triggers.
        let data: Vec<_> = receipts
            .iter()
            .map(|(id, trigger)| {
                json!({"taskId": id, "triggerId": trigger, "state": "pending", "reason": null})
            })
            .collect();
        let message = if self.en {
            "Submission outcome pending. Check task history before submitting again."
        } else {
            "任务提交结果待确认，请先查看任务执行记录，勿重复提交。"
        };
        Reply::new(json!({"code": 202, "message": message, "data": data}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::native::{Result, Selection, manual};
    use rusqlite::Connection;

    fn database() -> Result<Connection> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("../../../db/sql/panel_schema.sql"))?;
        db.execute_batch(
            "INSERT INTO Crontabs(id,name,command,schedule,recovery_from,isDisabled,status,createdAt,updatedAt)
             VALUES(1,'one','echo 1','0 * * * * *',1,0,1,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP),
                   (2,'two','echo 2','0 * * * * *',1,0,1,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);",
        )?;
        Ok(db)
    }

    #[tokio::test]
    async fn expired_submission_rolls_back_all_queue_writes() -> Result<()> {
        let mut db = database()?;
        let mut gate = Submission::new(true);
        Arc::get_mut(&mut gate).unwrap().deadline = Instant::now();
        let (_tx, rx) = oneshot::channel();
        let tx = db.transaction()?;
        let reply = Reply::new(manual::submit(&tx, &Selection::from([1, 2]), "test")?);
        assert_eq!(gate.receive(rx).await.body["code"], 503);
        assert!(!gate.begin_commit(&reply));
        drop(tx);
        for table in ["CronTriggers", "CronManualSubmissions", "CronConcurrencyWaiters"] {
            assert!(!db.prepare(&format!("SELECT 1 FROM {table}"))?.exists([])?);
        }
        assert!(!db.prepare("SELECT 1 FROM Crontabs WHERE status=3 OR queued_token IS NOT NULL")?.exists([])?);
        Ok(())
    }

    #[tokio::test]
    async fn deadline_during_commit_returns_only_correlatable_pending_receipts() -> Result<()> {
        let mut db = database()?;
        let mut gate = Submission::new(false);
        let (sender, rx) = oneshot::channel();
        let tx = db.transaction()?;
        let reply = Reply::new(manual::submit(&tx, &Selection::from([1, 2]), "test")?);
        assert!(gate.begin_commit(&reply));
        Arc::get_mut(&mut gate).unwrap().deadline = Instant::now();
        let response = gate.receive(rx).await;
        assert_eq!(response.body["code"], 202);
        assert_eq!(response.body["data"].as_array().unwrap().len(), 2);
        tx.commit()?;
        assert!(sender.send(reply).is_err());
        for item in response.body["data"].as_array().unwrap() {
            assert_eq!(item["state"], "pending");
            assert!(db.prepare("SELECT 1 FROM CronTriggers WHERE id=?1 AND cron_id=?2")?
                .exists(rusqlite::params![item["triggerId"].as_str().unwrap(), item["taskId"].as_i64().unwrap()])?);
        }
        Ok(())
    }

    #[tokio::test]
    async fn cancellation_before_deadline_blocks_commit_and_final_reply_wins() {
        let gate = Submission::new(true);
        let (sender, rx) = oneshot::channel();
        drop(sender);
        assert_eq!(gate.receive(rx).await.body["code"], 503);
        let reply = Reply::new(json!({"code":200,"data":[]}));
        assert!(!gate.begin_commit(&reply));
        for code in [200, 503] {
            let gate = Submission::new(true);
            let (sender, rx) = oneshot::channel();
            assert!(gate.begin_commit(&reply));
            assert!(sender.send(Reply::new(json!({"code":code}))).is_ok());
            assert_eq!(gate.receive(rx).await.body["code"], code);
        }
    }
}
