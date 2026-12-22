//! Only the standalone timer owner can start package managers. One mutation
//! at a time. Refresh checks run independently, up to five at a time.
use super::{CANCELLED, Result, STAMP, package};
use crate::panel::operations::config;
use crate::panel::realtime::Hub;
use rusqlite::OptionalExtension;
use rusqlite::TransactionBehavior;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::{
    collections::VecDeque,
    io::{self, Read},
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::{Child, Command, Stdio},
    sync::OnceLock,
    time::{Duration, Instant},
};

static EVENTS: OnceLock<Hub> = OnceLock::new();
pub(crate) fn connect(hub: Hub) {
    let _ = EVENTS.set(hub);
}

struct Process {
    child: Option<Child>,
    output: String,
    success: bool,
    since: Instant,
}
fn nonblocking(file: &impl AsRawFd) -> io::Result<()> {
    let fd = file.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
fn drain(input: &mut impl Read, out: &mut String) -> io::Result<()> {
    let mut data = [0u8; 8192];
    for _ in 0..16 {
        match input.read(&mut data) {
            Ok(0) => break,
            Ok(n) => {
                if out.len() < 1024 * 1024 {
                    out.push_str(&String::from_utf8_lossy(&data[..n]));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
impl Process {
    fn new(command: Option<Command>) -> Self {
        let mut p = Self {
            child: None,
            output: String::new(),
            success: false,
            since: Instant::now(),
        };
        let Some(mut cmd) = command else {
            p.output = "Invalid dependency specification".into();
            return p;
        };
        match cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
        {
            Ok(child) => {
                let result = nonblocking(child.stdout.as_ref().unwrap())
                    .and_then(|_| nonblocking(child.stderr.as_ref().unwrap()));
                p.child = Some(child);
                if let Err(e) = result {
                    p.output = e.to_string();
                    let _ = p.stop();
                }
            }
            Err(e) => p.output = e.to_string(),
        }
        p
    }
    fn stop(&mut self) -> io::Result<()> {
        if let Some(child) = self.child.as_mut() {
            // Only signal a process group whose leader we still own and have
            // not reaped. Never locate processes by command line or stored PID.
            let rc = unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            if rc != 0 && io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
                return Err(io::Error::last_os_error());
            }
            child.wait()?;
            self.child = None;
        }
        Ok(())
    }
    fn poll(&mut self, probe: bool) -> io::Result<bool> {
        let Some(child) = self.child.as_mut() else {
            return Ok(true);
        };
        if probe && self.since.elapsed() > Duration::from_secs(60) {
            self.stop()?;
            return Ok(true);
        }
        let mut discard = String::new();
        drain(
            child.stderr.as_mut().unwrap(),
            if probe {
                &mut discard
            } else {
                &mut self.output
            },
        )?;
        drain(child.stdout.as_mut().unwrap(), &mut self.output)?;
        if let Some(status) = child.try_wait()? {
            // The leader is now reaped. Never target its group again.
            let mut child = self.child.take().unwrap();
            self.success = status.success();
            drain(
                child.stderr.as_mut().unwrap(),
                if probe {
                    &mut discard
                } else {
                    &mut self.output
                },
            )?;
            drain(child.stdout.as_mut().unwrap(), &mut self.output)?;
            return Ok(true);
        }
        Ok(false)
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

struct Check {
    id: i64,
    kind: i64,
    name: String,
    updated: Option<String>,
    process: Process,
}
struct Refresh {
    job: String,
    pending: VecDeque<Value>,
    running: Vec<Check>,
}
impl Refresh {
    fn load(db: &Connection) -> Result<Option<Self>> {
        let Some((job, kind)) = db
            .query_row(
                "SELECT id,type='python3' FROM RustDependencyRefresh WHERE state='running'",
                [],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()?
        else {
            return Ok(None);
        };
        let pending=db.prepare("SELECT id,name,type,updatedAt AS revision FROM Dependences WHERE status=1 AND type=?1")?
            .query_map([kind],crate::record)?.collect::<rusqlite::Result<_>>()?;
        Ok(Some(Self {
            job,
            pending,
            running: vec![],
        }))
    }
    fn tick(&mut self, db: &Connection, root: &Path) -> Result<bool> {
        let mut i = 0;
        while i < self.running.len() {
            let check = &mut self.running[i];
            if !check.process.poll(true)? {
                i += 1;
                continue;
            }
            if !(check.process.success
                && package::installed(check.kind, &check.name, &check.process.output))
            {
                db.execute(&format!("UPDATE Dependences SET status=2,updatedAt={STAMP} WHERE id=?1 AND status=1 AND name=?2 AND type=?3 AND updatedAt IS ?4"),
                params![check.id,check.name,check.kind,check.updated])?;
            }
            self.running.swap_remove(i);
        }
        while self.running.len() < 5 {
            let Some(row) = self.pending.pop_front() else {
                break;
            };
            let name = row["name"].as_str().unwrap_or_default().trim();
            let kind = row["type"].as_i64().ok_or("bad package type")?;
            if !package::valid(root, kind, name) {
                continue;
            }
            let Some(cmd) = package::probe(kind, name) else {
                continue;
            };
            self.running.push(Check {
                id: row["id"].as_i64().ok_or("bad id")?,
                name: name.to_owned(),
                kind,
                updated: row["revision"].as_str().map(String::from),
                process: Process::new(Some(cmd)),
            });
        }
        Ok(self.running.is_empty() && self.pending.is_empty())
    }
}

struct Action {
    id: i64,
    kind: i64,
    name: String,
    remove: bool,
    force: bool,
    en: bool,
    started: Instant,
    process: Process,
    probing: bool,
    proxy: String,
}

fn local_time(db: &Connection) -> rusqlite::Result<String> {
    db.query_row("SELECT datetime('now','localtime')", [], |r| r.get(0))
}
fn append(db: &Connection, id: i64, message: &str) -> rusqlite::Result<usize> {
    db.execute(&format!("UPDATE Dependences SET log=json_insert(coalesce(log,'[]'),'$[#]',?1),updatedAt={STAMP} WHERE id=?2"),params![message,id])
}
impl Action {
    fn verb(&self) -> &'static str {
        match (self.en, self.remove) {
            (true, false) => "Install",
            (true, true) => "Uninstall",
            (false, false) => "安装",
            (false, true) => "删除",
        }
    }
    fn event(&self, message: &str, status: i64) {
        let kind = if self.remove {
            "uninstallDependence"
        } else {
            "installDependence"
        };
        if let Some(hub) = EVENTS.get() {
            hub.publish(
                &json!({"type":kind,"message":message,"references":[self.id],"status":status}),
            );
        }
    }
    fn claim(db: &mut Connection, root: &Path) -> Result<Option<Self>> {
        if !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM RustDependencyQueue WHERE started=0)",
            [],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(None);
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some((id,remove,force,en,kind,name))=tx.query_row(
            "SELECT q.id,q.remove,q.force,q.en,d.type,d.name FROM RustDependencyQueue q JOIN Dependences d ON q.id=d.id WHERE q.started=0 ORDER BY q.seq LIMIT 1",[],
            |r|Ok((r.get::<_,i64>(0)?,r.get::<_,bool>(1)?,r.get::<_,bool>(2)?,r.get::<_,bool>(3)?,r.get::<_,i64>(4)?,r.get::<_,String>(5)?))).optional()?else{return Ok(None)};
        let info = config(&tx)?;
        let proxy = info["info"]["dependenceProxy"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let probe = if !force
            && !remove
            && !(kind == 1 && name.contains('['))
            && package::valid(root, kind, &name)
        {
            package::probe(kind, &name)
        } else {
            None
        };
        let mut action = Self {
            id,
            kind,
            name,
            remove,
            force,
            en,
            started: Instant::now(),
            process: Process::new(None),
            probing: probe.is_some(),
            proxy,
        };
        let time = local_time(&tx)?;
        let verb = action.verb();
        let msg = if en {
            format!(
                "Start {verb} dependency {}, start time {time}\n\n",
                action.name
            )
        } else {
            format!("开始{verb}依赖 {}，开始时间 {time}\n\n", action.name)
        };
        let status = if remove { 3 } else { 0 };
        tx.execute("UPDATE RustDependencyQueue SET started=1 WHERE id=?1", [id])?;
        tx.execute(
            "UPDATE Dependences SET status=?1 WHERE id=?2",
            params![status, id],
        )?;
        append(&tx, id, &msg)?;
        tx.commit()?;
        action.event(&msg, status);
        action.process = Process::new(
            probe.or_else(|| package::change(root, kind, &action.name, remove, &action.proxy)),
        );
        Ok(Some(action))
    }
    fn tick(&mut self, db: &mut Connection, root: &Path, stopping: bool) -> Result<bool> {
        let id = self.id;
        let cancelled = db
            .query_row(
                "SELECT cancelled FROM RustDependencyQueue WHERE id=?1",
                [id],
                |r| r.get::<_, bool>(0),
            )
            .optional()?
            .unwrap_or(true);
        let done = if cancelled || stopping {
            self.process.stop()?;
            true
        } else {
            self.process.poll(self.probing)?
        };
        if self.probing && done && !cancelled && !stopping {
            self.probing = false;
            if self.process.success
                && package::installed(self.kind, &self.name, &self.process.output)
            {
                let info = self.process.output.trim();
                self.process.output = if self.en {
                    format!(
                        "Already installed {}\n\n{info}\n\nSkipping install\n",
                        self.name
                    )
                } else {
                    format!("检测到已经安装 {}\n\n{info}\n\n跳过安装\n", self.name)
                };
            } else {
                self.process = Process::new(package::change(
                    root,
                    self.kind,
                    &self.name,
                    self.remove,
                    &self.proxy,
                ));
                return Ok(false);
            }
        }
        if !self.probing && !self.process.output.is_empty() {
            let msg = &self.process.output;
            append(db, id, msg)?;
            self.event(msg, if self.remove { 3 } else { 0 });
            self.process.output.clear();
        }
        if !done {
            return Ok(false);
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let cancelled = tx
            .query_row(
                "SELECT cancelled FROM RustDependencyQueue WHERE id=?1",
                [id],
                |r| r.get::<_, bool>(0),
            )
            .optional()?
            .unwrap_or(true);
        let ok = self.process.success && !stopping && !cancelled;
        let status = if cancelled {
            CANCELLED
        } else {
            match (self.remove, ok) {
                (false, true) => 1,
                (false, false) => 2,
                (true, true) => 4,
                (true, false) => 5,
            }
        };
        let verb = self.verb();
        let time = local_time(&tx)?;
        let secs = self.started.elapsed().as_secs();
        let msg = if self.en {
            let result = if ok {
                "Succeeded"
            } else if cancelled {
                "Cancelled"
            } else {
                "Failed"
            };
            format!("\nDependency {verb}{result}, end time {time}, elapsed {secs} seconds")
        } else {
            let result = if ok {
                "成功"
            } else if cancelled {
                "取消"
            } else {
                "失败"
            };
            format!("\n依赖{verb}{result}，结束时间 {time}，耗时 {secs} 秒")
        };
        if self.remove && (ok || self.force) && !cancelled && !stopping {
            tx.execute("DELETE FROM Dependences WHERE id=?1", [id])?;
        } else {
            append(&tx, id, &msg)?;
            tx.execute(
                "UPDATE Dependences SET status=?1 WHERE id=?2",
                params![status, id],
            )?;
        }
        tx.execute("DELETE FROM RustDependencyQueue WHERE id=?1", [id])?;
        tx.commit()?;
        self.event(&msg, status);
        Ok(true)
    }
}

pub(crate) struct Worker {
    root: PathBuf,
    action: Option<Action>,
    refresh: Option<Refresh>,
    idle: Option<i64>,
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
            .to_path_buf();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS RustDependencyQueue(
          seq INTEGER PRIMARY KEY,id INTEGER NOT NULL UNIQUE,remove INTEGER NOT NULL,force INTEGER NOT NULL,en INTEGER NOT NULL,
          started INTEGER NOT NULL DEFAULT 0,cancelled INTEGER NOT NULL DEFAULT 0);
          CREATE TABLE IF NOT EXISTS RustDependencyRefresh(id TEXT NOT NULL UNIQUE,type TEXT NOT NULL,state TEXT NOT NULL);
          UPDATE RustDependencyRefresh SET state='failed' WHERE state='running';
          UPDATE Dependences SET status=CASE WHEN status=7 THEN 7 WHEN status=3 THEN 5 ELSE 2 END,
             log=json_insert(coalesce(log,'[]'),'$[#]','Dependency operation interrupted. Check installed packages before retrying.'),
             updatedAt=strftime('%Y-%m-%d %H:%M:%f +00:00','now')
          WHERE id IN(SELECT id FROM RustDependencyQueue WHERE started=1);
          DELETE FROM RustDependencyQueue WHERE started=1 OR id NOT IN (SELECT id FROM Dependences);")?;
        tx.commit()?;
        Ok(Some(Self {
            root,
            action: None,
            refresh: None,
            idle: None,
        }))
    }

    pub(crate) fn busy(&self) -> bool {
        self.action.is_some() || self.refresh.is_some()
    }

    pub(crate) fn tick(&mut self, db: &mut Connection, version: i64, stopping: bool) -> Result<()> {
        if self.idle == Some(version) && !stopping {
            return Ok(());
        }
        if let Some(action) = &mut self.action
            && action.tick(db, &self.root, stopping)?
        {
            self.action = None;
        }
        if stopping {
            self.refresh = None;
            db.execute(
                "UPDATE RustDependencyRefresh SET state='failed' WHERE state='running'",
                [],
            )?;
            return Ok(());
        }
        if self.action.is_none() {
            self.action = Action::claim(db, &self.root)?;
        }
        if self.refresh.is_none() {
            self.refresh = Refresh::load(db)?;
        }
        if let Some(refresh) = &mut self.refresh {
            let state = match refresh.tick(db, &self.root) {
                Ok(false) => return Ok(()),
                Ok(true) => "completed",
                Err(e) => {
                    eprintln!("dependency refresh failed: {e}");
                    "failed"
                }
            };
            db.execute(
                "UPDATE RustDependencyRefresh SET state=?1 WHERE id=?2",
                params![state, refresh.job],
            )?;
            self.refresh = None;
        }
        self.idle = if self.action.is_none() {
            Some(version)
        } else {
            None
        };
        Ok(())
    }
}
