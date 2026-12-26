//! Runs only inside the owner of the standalone timer lock. Never signal a
//! process from a PID supplied over HTTP or reconstructed from a database.
use super::{Result, STAMP, SUB, access, arm, enqueue, find, item, ready, string};
use crate::panel::{files, realtime::Hub, scripts::Directory};
use rusqlite::OptionalExtension;
use rusqlite::TransactionBehavior;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Write},
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
    process::{Child, Command, Stdio},
    sync::OnceLock,
    time::{SystemTime, UNIX_EPOCH},
};
static EVENTS: OnceLock<Hub> = OnceLock::new();
pub(crate) fn connect(hub: Hub) {
    let _ = EVENTS.set(hub);
}

pub(super) fn millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn stamp(db: &Connection, pattern: &str) -> Result<String> {
    Ok(
        db.query_row("SELECT strftime(?1,'now','localtime')", [pattern], |r| {
            r.get(0)
        })?,
    )
}

// The returned text is display-only. Build it from the actual child argv.
pub(super) fn display(doc: &Value) -> String {
    let args = cli(doc)
        .get_args()
        .map(|arg| format!("'{}'", arg.to_string_lossy().replace('\'', r"'\''")))
        .collect::<Vec<_>>();
    format!("SUB_ID='{}' ql {}", doc["id"], args.join(" "))
}

fn cli(doc: &Value) -> Command {
    // Same argv as develop formatCommand. Subscription URLs and filters
    // are literal arguments, never interpolated into shell source.
    let mut cmd = Command::new("ql");
    cmd.env("SUB_ID", doc["id"].to_string());
    if doc["type"] == "file" {
        cmd.args(["raw", string(doc, "url"), string(doc, "proxy")]);
    } else {
        cmd.arg("repo").arg(access::remote(doc));
        for k in [
            "whitelist",
            "blacklist",
            "dependences",
            "branch",
            "extensions",
            "proxy",
        ] {
            cmd.arg(string(doc, k));
        }
    }
    for k in ["autoAddCron", "autoDelCron"] {
        cmd.arg(if doc[k] == 0 || doc[k] == false {
            "false"
        } else {
            "true"
        });
    }
    cmd
}

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Before,
    Pull,
    After,
    Done,
}

struct Job {
    doc: Value,
    log: File,
    access: access::Access,
    child: Option<Child>,
    step: Step,
    start: Instant,
    closed: bool,
}
impl Drop for Job {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = terminate(&mut child);
        }
    }
}
fn terminate(child: &mut Child) -> io::Result<()> {
    // The leader has not been reaped, so the group number cannot be reused.
    let rc = unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    if rc != 0 && io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
        return Err(io::Error::last_os_error());
    }
    child.wait()?;
    Ok(())
}

impl Job {
    fn create(db: &Connection, root: &Path, doc: Value) -> Result<(Self, String)> {
        let alias = string(&doc, "alias");
        if !ready(&doc) {
            return Err("invalid subscription".into());
        }
        files::mkdir(root, Path::new(alias))?;
        let dir = Directory::open(root, Path::new(alias))?;
        let time = stamp(db, "%Y-%m-%d-%H-%M-%S")?;
        let mut count = 0;
        let (mut log, path) = loop {
            let name = if count == 0 {
                format!("{time}.log")
            } else {
                format!("{time}-{count}.log")
            };
            let output = fs::OpenOptions::new()
                .create_new(true)
                .append(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(dir.path().join(&name));
            match output {
                Ok(f) => break (f, format!("{alias}/{name}")),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && count < 99 => count += 1,
                Err(e) => return Err(e.into()),
            }
        };
        writeln!(log, "## 开始执行... {}", stamp(db, "%Y-%m-%d %H:%M:%S")?)?;
        Ok((
            Self {
                doc,
                log,
                access: access::Access::default(),
                child: None,
                step: Step::Before,
                start: Instant::now(),
                closed: false,
            },
            path,
        ))
    }

    fn poll(&mut self, db: &Connection, id: i64, cancel: bool) -> Result<bool> {
        if let Some(child) = self.child.as_mut() {
            if cancel {
                terminate(child)?;
            } else if child.try_wait()?.is_none() {
                return Ok(false);
            }
            self.child = None;
            self.access = access::Access::default();
        }
        if cancel {
            self.step = Step::Done;
        }
        loop {
            let mut cmd = match self.step {
                Step::Before | Step::After => {
                    let which = if self.step == Step::Before {
                        "before"
                    } else {
                        "after"
                    };
                    self.step = if self.step == Step::Before {
                        Step::Pull
                    } else {
                        Step::Done
                    };
                    let hook = string(&self.doc, &format!("sub_{which}"));
                    if hook.is_empty() {
                        continue;
                    }
                    writeln!(self.log, "\n## 执行{which}命令...\n")?;
                    let mut cmd = Command::new("/bin/bash");
                    cmd.args(["-c", hook]);
                    cmd
                }
                Step::Pull => {
                    self.step = Step::After;
                    let mut cmd = cli(&self.doc);
                    self.access.configure(&self.doc, &mut cmd)?;
                    cmd
                }
                Step::Done => {
                    if !self.closed {
                        self.closed = true;
                        let _ = write!(
                            self.log,
                            "\n## 执行结束... {}  耗时 {} 秒　　　　　",
                            stamp(db, "%Y-%m-%d %H:%M:%S")?,
                            self.start.elapsed().as_secs()
                        );
                    }
                    return Ok(true);
                }
            };
            cmd.process_group(0)
                .stdin(Stdio::null())
                .stdout(self.log.try_clone()?)
                .stderr(self.log.try_clone()?);
            match cmd.spawn() {
                Ok(child) => {
                    let pid = child.id();
                    self.child = Some(child);
                    db.execute(
                        "UPDATE Subscriptions SET pid=?1 WHERE id=?2",
                        params![pid, id],
                    )?;
                    return Ok(false);
                }
                Err(e) => {
                    writeln!(self.log, "## {e}")?;
                }
            }
        }
    }
}

pub(crate) struct Worker {
    root: PathBuf,
    limit: usize,
    active: BTreeMap<i64, Job>,
    version: i64,
    wake: i64,
}

pub(super) fn initialize_queue(db: &Connection) -> Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS RustSubscriptionClock(id INTEGER PRIMARY KEY,due INTEGER NOT NULL);
        CREATE INDEX IF NOT EXISTS RustSubscriptionDeadline ON RustSubscriptionClock(due);
        CREATE TABLE IF NOT EXISTS RustSubscriptionQueue(id INTEGER PRIMARY KEY,queued INTEGER NOT NULL,started INTEGER NOT NULL DEFAULT 0,cancelled INTEGER NOT NULL DEFAULT 0, pending_due INTEGER, review TEXT);")?;
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('RustSubscriptionQueue') WHERE name='pending_due')",[], |r| r.get::<_,bool>(0))? {
        db.execute("ALTER TABLE RustSubscriptionQueue ADD COLUMN pending_due INTEGER", [])?;
    }
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('RustSubscriptionQueue') WHERE name='review')",[], |r| r.get::<_,bool>(0))? {
        db.execute("ALTER TABLE RustSubscriptionQueue ADD COLUMN review TEXT", [])?;
    }
    db.execute_batch(
        "DELETE FROM RustSubscriptionClock;
        UPDATE RustSubscriptionQueue SET started=2 WHERE started=1;
        DELETE FROM RustSubscriptionQueue WHERE id NOT IN (SELECT id FROM Subscriptions);",
    )?;
    Ok(())
}

// Only a clock tick can request a follow-up. An unclaimed row already
// represents the next pull. Keep the first missed deadline for FIFO order.
fn schedule_due(db: &Connection, doc: &Value, id: i64, due: i64) -> Result<()> {
    if doc["status"] == 0 {
        db.execute(
            "UPDATE RustSubscriptionQueue SET pending_due=?1
            WHERE id=?2 AND started=1 AND cancelled=0 AND pending_due IS NULL",
            params![due, id],
        )?;
    } else if doc["status"] != 3 {
        enqueue(db, id, due)?;
    }
    Ok(())
}

impl Worker {
    pub(crate) fn start(db: &mut Connection, path: &Path) -> Result<Option<Self>> {
        if !crate::bootstrap::enabled() {
            return Ok(None);
        }
        let root = path
            .parent()
            .and_then(Path::parent)
            .ok_or("missing data directory")?
            .join("log");
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        initialize_queue(&tx)?;
        // Re-arm from startup, as develop does. A claimed operation with no
        // local child handle is ambiguous. Never issue another pull for it.
        let at = millis();
        {
            let mut list = tx.prepare(&format!(
                "SELECT {SUB} FROM Subscriptions WHERE is_disabled IS NOT 1"
            ))?;
            for row in list.query_map([], item)? {
                arm(&tx, &row?, at)?;
            }
        }
        super::recovery::adopt(&tx, at)?;
        tx.commit()?;
        Ok(Some(Self {
            root,
            limit: unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }.max(4) as usize,
            active: BTreeMap::new(),
            version: -1,
            wake: 0,
        }))
    }

    pub(crate) fn busy(&self) -> bool {
        !self.active.is_empty()
    }

    pub(crate) fn deadline(&self) -> i64 {
        self.wake
    }

    pub(crate) fn tick(&mut self, db: &mut Connection, version: i64, stopping: bool) -> Result<()> {
        let at = millis();
        if !stopping && self.active.is_empty() && self.version == version && self.wake > at {
            return Ok(());
        }
        for id in self.active.keys().copied().collect::<Vec<_>>() {
            let cancel = stopping
                || db
                    .query_row(
                        "SELECT cancelled FROM RustSubscriptionQueue WHERE id=?1",
                        [id],
                        |r| r.get::<_, bool>(0),
                    )
                    .optional()?
                    .unwrap_or(true);
            if self.active.get_mut(&id).unwrap().poll(db, id, cancel)? {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                Self::finish(&tx, id)?;
                tx.commit()?;
                self.active.remove(&id);
                if let Some(hub) = EVENTS.get() {
                    hub.publish(&json!({"type":"runSubscriptionEnd","message":"订阅执行完成","references":[id]}));
                }
            }
        }
        if stopping {
            return Ok(());
        }
        if self.version != version || self.wake <= at {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let due = tx
                .prepare(
                    "SELECT id,due FROM RustSubscriptionClock WHERE due<=?1 ORDER BY due,id LIMIT 128",
                )?
                .query_map([at], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (id, deadline) in due {
                if let Some(doc) = find(&tx, id)? {
                    if ready(&doc) && doc["is_disabled"] != 1 {
                        schedule_due(&tx, &doc, id, deadline)?;
                    }
                    arm(&tx, &doc, at)?;
                } else {
                    tx.execute("DELETE FROM RustSubscriptionClock WHERE id=?1", [id])?;
                }
            }
            let cancelled = tx
                .prepare("SELECT id FROM RustSubscriptionQueue WHERE started=0 AND cancelled=1")?
                .query_map([], |r| r.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for id in cancelled {
                Self::finish(&tx, id)?;
            }
            let wake = tx
                .query_row("SELECT min(due) FROM RustSubscriptionClock", [], |r| {
                    r.get::<_, Option<i64>>(0)
                })?
                .unwrap_or(i64::MAX);
            tx.commit()?;
            self.wake = wake;
            self.version = version;
        }
        while self.active.len() < self.limit {
            let next=db.query_row("SELECT id FROM RustSubscriptionQueue WHERE started=0 AND cancelled=0 ORDER BY queued,id LIMIT 1",[],|r|r.get::<_,i64>(0)).optional()?;
            let Some(id) = next else { break };
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if tx.execute("UPDATE RustSubscriptionQueue SET started=1 WHERE id=?1 AND started=0 AND cancelled=0",[id])?!=1{break;}
            let Some(doc) = find(&tx, id)? else {
                Self::finish(&tx, id)?;
                tx.commit()?;
                continue;
            };
            let (job, path) = match Job::create(&tx, &self.root, doc) {
                Ok(pair) => pair,
                Err(e) => {
                    eprintln!("subscription {id} log unavailable: {e}");
                    Self::finish(&tx, id)?;
                    tx.commit()?;
                    continue;
                }
            };
            tx.execute(&format!("UPDATE Subscriptions SET status=0,log_path=?1,pid=NULL,updatedAt={STAMP} WHERE id=?2"),params![path,id])?;
            tx.commit()?;
            // Launch immediately after the durable claim. Waiting for another
            // timer tick makes a never-started job look in-flight on restart.
            let active = self.active.entry(id).or_insert(job);
            active.poll(db, id, false)?;
        }
        Ok(())
    }
    fn finish(db: &Connection, id: i64) -> Result<()> {
        // Settle and requeue in the same transaction. A stop or disable
        // committed during the final poll must win over the deferred run.
        let queued = db.execute(
            "UPDATE RustSubscriptionQueue SET started=0,queued=pending_due,pending_due=NULL
             WHERE id=?1 AND started=1 AND pending_due IS NOT NULL AND cancelled=0
             AND EXISTS(SELECT 1 FROM Subscriptions WHERE id=?1 AND is_disabled IS NOT 1)",
            [id],
        )? == 1;
        db.execute(
            &format!("UPDATE Subscriptions SET status=?1,pid=NULL,updatedAt={STAMP} WHERE id=?2"),
            params![if queued { 3 } else { 1 }, id],
        )?;
        if !queued {
            db.execute("DELETE FROM RustSubscriptionQueue WHERE id=?1", [id])?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running() -> Result<Connection> {
        let db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE Subscriptions(id INTEGER PRIMARY KEY,status INTEGER,pid INTEGER,is_disabled INTEGER,updatedAt TEXT);
            INSERT INTO Subscriptions VALUES(1,0,100,0,NULL);
            CREATE TABLE RustSubscriptionQueue(id INTEGER PRIMARY KEY,queued INTEGER NOT NULL,started INTEGER NOT NULL DEFAULT 0,cancelled INTEGER NOT NULL DEFAULT 0);
            INSERT INTO RustSubscriptionQueue VALUES(1,10,0,0);")?;
        initialize_queue(&db)?;
        db.execute("UPDATE RustSubscriptionQueue SET started=1", [])?;
        Ok(db)
    }

    #[test]
    fn busy_periods_become_one_fifo_follow_up_and_survive_restart() -> Result<()> {
        let mut db = running()?;
        let tx = db.transaction()?;
        enqueue(&tx, 1, 15)?;
        let doc = json!({"status":0});
        for at in [20, 30, 40] {
            schedule_due(&tx, &doc, 1, at)?;
        }
        tx.execute(
            "INSERT INTO RustSubscriptionQueue(id,queued) VALUES(2,18),(3,25)",
            [],
        )?;
        Worker::finish(&tx, 1)?;
        tx.commit()?;
        db.execute("INSERT INTO Subscriptions(id) VALUES(2),(3)", [])?;
        initialize_queue(&db)?;
        assert_eq!(db.query_row("SELECT group_concat(id) FROM (SELECT id FROM RustSubscriptionQueue ORDER BY queued,id)",[],|r|r.get::<_,String>(0))?, "2,1,3");
        schedule_due(&db, &json!({"status":3}), 1, 50)?;
        assert!(db.query_row("SELECT started=0 AND queued=20 AND pending_due IS NULL AND status=3 AND pid IS NULL FROM RustSubscriptionQueue JOIN Subscriptions USING(id) WHERE id=1",[],|r|r.get::<_,bool>(0))?);
        db.execute("UPDATE RustSubscriptionQueue SET started=1 WHERE id=1", [])?;
        enqueue(&db, 1, 60)?;
        Worker::finish(&db, 1)?;
        assert!(!super::super::busy(&db, 1)?);
        Ok(())
    }

    #[test]
    fn cancelled_disabled_and_unresolved_pulls_do_not_replay() -> Result<()> {
        let doc = json!({"status":0});
        for change in [
            "UPDATE RustSubscriptionQueue SET cancelled=1",
            "UPDATE Subscriptions SET is_disabled=1",
        ] {
            let db = running()?;
            schedule_due(&db, &doc, 1, 20)?;
            db.execute(change, [])?;
            Worker::finish(&db, 1)?;
            assert!(!super::super::busy(&db, 1)?);
        }
        let db = running()?;
        schedule_due(&db, &doc, 1, 20)?;
        initialize_queue(&db)?;
        schedule_due(&db, &doc, 1, 30)?;
        assert!(db.query_row(
            "SELECT started=2 AND pending_due=20 FROM RustSubscriptionQueue WHERE id=1",
            [],
            |r| r.get::<_, bool>(0)
        )?);
        Ok(())
    }
}
