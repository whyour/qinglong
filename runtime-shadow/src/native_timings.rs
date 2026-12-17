//! Command start times travel over the same supervisor socket. Bind them
//! through the existing scheduler writer rather than opening a new writer
//! and syncing a separate rollback journal per child.
use super::Result;
use rusqlite::{Connection, TransactionBehavior, params};
use tokio::sync::mpsc;

pub(super) struct Stamp {
    pub id: String,
    pub identity: String,
    pub time: i64,
}

const LIMIT: usize = 64;

pub(super) struct Timings {
    pub sender: mpsc::Sender<Stamp>,
    receiver: mpsc::Receiver<Stamp>,
    pending: Vec<Stamp>,
}

impl Timings {
    pub fn new() -> Self {
        let (sender, receiver) = mpsc::channel(LIMIT);
        Self {
            sender,
            receiver,
            pending: Vec::new(),
        }
    }

    pub async fn receive(&mut self) {
        let available = LIMIT - self.pending.len();
        if available == 0 {
            std::future::pending::<()>().await;
        }
        self.receiver.recv_many(&mut self.pending, available).await;
    }

    // Stay inside select! so a completion, cancellation, probe or deadline
    // always interrupts the collection window. flush drains the channel
    // before settlement even if this future was cancelled after receive().
    pub async fn receive_group(&mut self, concurrent: bool) {
        self.receive().await;
        if concurrent && self.pending.len() < LIMIT {
            tokio::time::sleep(std::time::Duration::from_millis(4)).await;
        }
    }

    pub fn flush(&mut self, db: &mut Connection) -> Result<()> {
        // A completed child can win select! before receive(). Drain first
        // so that its timestamp is visible when reconciling the exit.
        loop {
            while self.pending.len() < LIMIT {
                let Ok(stamp) = self.receiver.try_recv() else {
                    break;
                };
                self.pending.push(stamp);
            }
            if self.pending.is_empty() {
                return Ok(());
            }
            self.commit_batch(db)?;
        }
    }

    fn commit_batch(&mut self, db: &mut Connection) -> Result<()> {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let mut update = tx.prepare_cached("UPDATE CronTriggers SET command_started_at=?3
                WHERE id=?1 AND command_identity=?2 AND command_started_at IS NULL AND started_at<=?3")?;
            for stamp in &self.pending {
                update.execute(params![stamp.id, stamp.identity, stamp.time])?;
            }
        }
        tx.commit()?;
        self.pending.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn submit(timings: &Timings, id: &str, identity: &str, time: i64) {
        assert!(
            timings
                .sender
                .try_send(Stamp {
                    id: id.into(),
                    identity: identity.into(),
                    time
                })
                .is_ok()
        );
    }

    #[tokio::test]
    async fn interrupted_collection_keeps_start_stamps() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE CronTriggers(id TEXT PRIMARY KEY,command_identity TEXT,
            started_at INTEGER,command_started_at INTEGER);
            INSERT INTO CronTriggers VALUES ('a','x',100,NULL),('b','y',100,NULL);",
        )?;
        let mut times = Timings::new();
        submit(&times, "a", "x", 101);
        tokio::select! {
            biased;
            _ = times.receive_group(true) => panic!("should have yielded"),
            _ = std::future::ready(()) => {}
        }
        assert_eq!(times.pending.len(), 1);
        submit(&times, "b", "y", 102);
        times.flush(&mut db)?;
        assert_eq!(
            db.query_row(
                "SELECT sum(command_started_at) FROM CronTriggers",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            203
        );
        Ok(())
    }

    #[tokio::test]
    async fn flush_is_atomic_and_checks_identity_and_order() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE CronTriggers(id TEXT PRIMARY KEY,command_identity TEXT,
            started_at INTEGER,command_started_at INTEGER);
            INSERT INTO CronTriggers VALUES ('a','x',100,NULL),('b','y',100,NULL);
            CREATE TRIGGER fail BEFORE UPDATE ON CronTriggers WHEN NEW.id='b'
                BEGIN SELECT RAISE(ABORT,'injected'); END;",
        )?;
        let mut times = Timings::new();
        submit(&times, "a", "old", 115);
        submit(&times, "a", "x", 99);
        submit(&times, "a", "x", 123);
        times.receive().await;
        submit(&times, "a", "x", 125);
        submit(&times, "b", "y", 144);
        assert!(times.flush(&mut db).is_err());
        assert!(db.is_autocommit());
        let values = |db: &Connection| {
            db.query_row(
            "SELECT COUNT(command_started_at), COALESCE(SUM(command_started_at),0) FROM CronTriggers",
            [], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
        };
        assert_eq!(values(&db)?, (0, 0));
        db.execute_batch("DROP TRIGGER fail")?;
        times.flush(&mut db)?;
        assert_eq!(values(&db)?, (2, 267));
        assert!(times.pending.is_empty());

        // A full channel may refill after the select branch has consumed
        // the previous batch. Do not leave the last child behind at shutdown.
        for _ in 0..LIMIT {
            submit(&times, "a", "x", 200);
        }
        times.receive().await;
        submit(&times, "b", "y", 250);
        times.flush(&mut db)?;
        assert!(times.receiver.is_empty());
        assert_eq!(values(&db)?, (2, 267));
        Ok(())
    }
}
