//! Fence a previous image on the shared volume before taking ownership.
use super::{Result, calendar::Calendar, durable, now, production, spool::Spool};
use crate::panel::{applications::app_lock::Lock, compat::Snapshot};
use rusqlite::Connection;
use std::{env, path::Path};

pub(super) struct Handoff {
    lock: Lock,
}
impl Handoff {
    pub(super) fn take(
        db: &Connection,
        path: &Path,
        all: bool,
        spool: Option<&Spool>,
    ) -> Result<Option<Self>> {
        if !production::enabled() {
            return Ok(None);
        }
        if !all {
            return Err("exclusive scheduler ownership required".into());
        }
        let config = path
            .parent()
            .and_then(Path::parent)
            .ok_or("missing data root")?
            .join("config");
        let mut retries = if durable::phase(db)?.is_some() { 7 } else { 0 };
        let lock = loop {
            match Lock::standalone_scheduler(&config) {
                Ok(lease) => break lease,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && retries > 0 => {
                    retries -= 1
                }
                Err(e) => return Err(e.into()),
            }
        };
        let guard = Self { lock };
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
        let offline = env::var("QL_RUST_NODE_TAKEOVER").as_deref() == Ok("offline");
        if !offline {
            Self::drained(db)?;
        }
        guard.lock.check()?;
        production::withdraw(db, path, spool, offline, || guard.check())?;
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
}
