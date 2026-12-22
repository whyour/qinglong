//! Opt-in handoff from a live develop Node scheduler. The same scheduler
//! mutation lease fences HTTP re-registration until the final acknowledgement.
use super::{Result, calendar::Calendar, durable, now, production, spool::Spool};
use crate::panel::compat::{Lock, Snapshot, number, rpc, scheduler};
use rusqlite::{Connection, OpenFlags};
use std::{
    env,
    path::{Path, PathBuf},
};
pub(super) struct Handoff {
    lock: Lock,
    certs: PathBuf,
    database: PathBuf,
    port: u16,
    detached: bool,
}
impl Handoff {
    pub(super) fn take(
        db: &Connection,
        path: &Path,
        all: bool,
        spool: Option<&Spool>,
    ) -> Result<Option<Self>> {
        let Some(mode) = env::var_os("QL_RUST_CRON_HANDOFF") else {
            return Ok(None);
        };
        let standalone = mode == "standalone" && production::enabled() && !production::returning();
        if (!standalone && mode != "node")
            || !all
            || env::var("QL_SCHEDULER").as_deref() != Ok("node")
        {
            return Err(
                "handoff requires the full native HTTP worker and QL_SCHEDULER=node".into(),
            );
        }
        let config = path
            .parent()
            .and_then(Path::parent)
            .ok_or("missing data root")?
            .join("config");
        // Only standalone Rust can recover its own fenced marker. An
        // interrupted handoff can still wait through a legacy 30 s lease.
        let acquire = if standalone {
            Lock::standalone_scheduler
        } else {
            Lock::scheduler
        };
        let mut retries = if durable::phase(db)?.is_some() { 7 } else { 0 };
        let lock = loop {
            match acquire(&config) {
                Ok(lease) => break lease,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && retries > 0 => {
                    retries -= 1
                }
                Err(e) => return Err(e.into()),
            }
        };
        let mut guard = Self {
            lock,
            certs: config.join("grpc"),
            database: path.to_owned(),
            port: if standalone {
                0
            } else {
                env::var("GRPC_PORT")?.parse()?
            },
            detached: false,
        };
        if !standalone && !scheduler(&guard.certs, Some(guard.port)).unwrap_or(false) {
            return Err("scheduler offline".into());
        }
        // An invalid snapshot must never disarm a working scheduler.
        let plans = Snapshot::load(db)?;
        for plan in plans.plans {
            for rule in plan.rules {
                if Calendar::parse(&rule).and_then(|c| c.next(now())).is_none() {
                    return Err("unsupported schedule in handoff".into());
                }
            }
        }
        // Only a cold, exclusively mounted data volume can attest that
        // an old container is stopped. A live handoff must always drain.
        let offline = standalone
            && crate::bootstrap::enabled()
            && env::var("QL_RUST_NODE_TAKEOVER").as_deref() == Ok("offline");
        if !offline {
            Self::drained(db)?;
        }
        guard.lock.check()?;
        let mut empty = vec![];
        number(&mut empty, 2, 1);
        // A lost reply is ambiguous. Re-register on error, in serialized RPC
        // order, even if the server may have already applied the withdrawal.
        production::withdraw(db, path, spool, offline, || guard.check())?;
        // The persistent launcher resumes Rust even after a lost reply.
        // Only a temporary handoff may restore the old timers on drop.
        guard.detached = !production::enabled();
        // In the cold native entrypoint the primary never forks a Node
        // scheduler. Keep both ownership locks, but do not touch the network.
        if !standalone {
            guard.replace(&empty, 5)?;
        }
        Self::drained(db)?;
        Ok(Some(guard))
    }
    fn drained(db: &Connection) -> Result<()> {
        if db.query_row("SELECT EXISTS(SELECT 1 FROM CronTriggers WHERE state IN ('queued','running') AND owner IS NOT 'rust-timer')",[],|r|r.get::<_,bool>(0))?{
            return Err("drain Node jobs before handoff".into())
        }
        Ok(())
    }
    pub(super) fn check(&self) -> Result<()> {
        Ok(self.lock.check()?)
    }
    fn replace(&self, payload: &[u8], timeout: usize) -> Result<()> {
        self.check()?;
        let ack = rpc(
            &self.certs,
            self.port,
            "/com.ql.cron.Cron/addCron",
            payload,
            timeout,
        )
        .ok_or("missing replacement reply")?;
        if ack.status != 0 || !ack.payload.is_empty() {
            return Err("replacement rejected".into());
        }
        self.check()
    }
    pub(super) fn release(&mut self) -> Result<()> {
        self.check()?;
        let flags = if durable::enabled() {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        } else {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        };
        let mut db = Connection::open_with_flags(&self.database, flags)?;
        let tx = db.transaction()?;
        let snapshot = Snapshot::load(&tx)?;
        if durable::enabled() {
            tx.execute(
                "UPDATE RustCronTransfer SET phase='returning' WHERE id=1",
                [],
            )?;
        }
        tx.commit()?;
        let timeout = (5 + snapshot.plans.len().div_ceil(200)).min(120);
        self.replace(&snapshot.request(&Default::default()), timeout)?;
        self.detached = false;
        Ok(())
    }
    pub(super) fn finish(&self, db: &mut Connection) -> Result<()> {
        self.check()?;
        if self.detached {
            return Err("handoff has not been acknowledged".into());
        }
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM RustCronCursors", [])?;
        tx.execute("DELETE FROM RustCronTransfer WHERE phase='returning'", [])?;
        tx.commit()?;
        Ok(())
    }
}
impl Drop for Handoff {
    fn drop(&mut self) {
        if self.detached
            && let Err(err) = self.release()
        {
            eprintln!("failed to restore Node timers, explicit recovery required: {err}");
        }
    }
}
