//! The child cannot interpret a command until the lease and PID birth
//! identity commit together. Closing the pipe without authorization is safe.
use super::{Result, Selection, Task, now, queue, receipts};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use std::{
    env, fs, io,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    task::JoinSet,
};

pub(super) struct Paths {
    pub(super) db: PathBuf,
    pub(super) supervisor: PathBuf,
    reporter: PathBuf,
    #[cfg(target_os = "linux")]
    bundle: Option<String>,
    pub(super) exits: PathBuf,
}
impl Paths {
    pub(super) fn new(database: &Path) -> Result<Self> {
        let root =
            PathBuf::from(env::var_os("QL_DIR").ok_or("set QL_DIR to the installed runtime")?)
                .canonicalize()?;
        let data = env::var_os("QL_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("data"));
        let db = data.join("db/database.sqlite").canonicalize()?;
        if db != database.canonicalize()? || env::var("DeployEnv").as_deref() == Ok("demo") {
            return Err("native scheduling not allowed for this data directory".into());
        }
        // Only the legacy Python launcher needs files from the Node package.
        let legacy = |name: &str| -> std::io::Result<PathBuf> {
            let file = root.join(name);
            if cfg!(target_os = "linux") && crate::bootstrap::enabled() {
                Ok(file)
            } else {
                file.canonicalize()
            }
        };
        let supervisor = legacy("shell/cron-command.py")?;
        let exits = db.parent().ok_or("invalid database")?.join("cron-exits");
        fs::create_dir_all(&exits)?;
        if !exits.symlink_metadata()?.is_dir() {
            return Err("invalid receipt directory".into());
        }
        let reporter = legacy("back/shared/managedExit.cjs")?;
        Ok(Self {
            db,
            supervisor,
            reporter,
            #[cfg(target_os = "linux")]
            bundle: super::supervisor::direct::bundle(),
            exits,
        })
    }
}
pub(super) struct Gate {
    child: Child,
    timing: tokio::net::UnixStream,
    id: String,
    identity: String,
    deadline: Option<i64>,
}
impl Gate {
    pub(super) async fn authorize(
        mut self,
        db: &Connection,
        children: &mut JoinSet<()>,
        timings: &super::timings::Timings,
    ) {
        // The binding transaction is already committed. Recheck each job at
        // its own gate, without pinning a read snapshot across a pipe write.
        let allowed = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM CronTriggers t JOIN Crontabs c ON c.id=t.cron_id
 WHERE t.id=?1 AND t.command_identity=?2 AND t.state='running' AND COALESCE(t.stop_requested,0)=0
 AND ((t.source NOT IN ('manual','boot') AND c.isDisabled IS NOT 1 AND COALESCE(c.recovery_from,0)<=t.queued_at)
 OR (t.source IN ('manual','boot') AND EXISTS(SELECT 1 FROM CronManualSubmissions m WHERE m.trigger_id=t.id
 AND json_extract(m.snapshot,'$.command')=c.command AND json_extract(m.snapshot,'$.isDisabled') IS c.isDisabled
 AND json_extract(m.snapshot,'$.recovery_from') IS c.recovery_from))))")
            .and_then(|mut statement| statement.query_row(
                params![self.id, self.identity], |r| r.get::<_, bool>(0)))
            .unwrap_or(false);
        let permit = allowed && self.deadline.is_none_or(|deadline| now() < deadline);
        if let Some(mut input) = self.child.stdin.take() {
            // The Python supervisor still uses a separate permission pipe.
            if permit {
                let _ = input.write_all(b"run\n").await;
            }
        } else {
            // EOF seals the exact permission, leaving the read half open
            // for the timestamp. A dropped gate also closes the socket.
            if permit {
                let _ = self.timing.write_all(b"run\n").await;
            }
            let _ = self.timing.shutdown().await;
        }
        let sender = timings.sender.clone();
        children.spawn(async move {
            let mut stamp = [0; 13];
            if self.timing.read_exact(&mut stamp).await.is_ok()
                && let Some(time) = std::str::from_utf8(&stamp)
                    .ok()
                    .and_then(|s| s.parse::<i64>().ok())
            {
                let _ = sender
                    .send(super::timings::Stamp {
                        id: self.id,
                        identity: self.identity,
                        time,
                    })
                    .await;
            }
            let _ = self.child.wait().await;
        });
    }
}

// For a plain scheduled task the wrapper already accepts real_log_path.
// Bind the same local-time/trigger filename with the lease instead of a
// second authenticated HTTP write. Keep shell-selected paths for legacy
// rows, ql subcommands, dynamic commands and special log destinations.
fn scheduled_log(tx: &Transaction, task: &Task, id: &str) -> Result<Option<String>> {
    let (raw, name): (String, Option<String>) = tx
        .prepare_cached("SELECT command,log_name FROM Crontabs WHERE id=?1")?
        .query_row([task.id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let Some(folder) = name.filter(|folder| stable_log(&raw, folder)) else {
        return Ok(None);
    };
    let stamp: String = tx.query_row(
        "SELECT strftime('%Y-%m-%d-%H-%M-%S-', 'now', 'localtime') || substr(strftime('%f','now'),4)",
        [],
        |r| r.get(0),
    )?;
    Ok(Some(format!("{folder}/{stamp}-{id}.log")))
}

fn stable_log(command: &str, folder: &str) -> bool {
    !folder.split('/').any(|p| matches!(p, "" | "." | ".."))
        && folder.len() <= 100
        && folder
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-/".contains(&b))
        && !command.trim_start().starts_with("ql ")
        && (command
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-/ ".contains(&b))
            || literal_schedule(command.trim_matches(' ')))
}

fn literal_schedule(command: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        super::supervisor::direct::literal_task(command)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = command;
        false
    }
}

#[test]
fn only_simple_schedules_prebind_logs() {
    assert!(stable_log("bash /ql/data/scripts/foo.sh", "folder/foo"));
    #[cfg(target_os = "linux")]
    assert!(stable_log("task nested/a.py now -- --name='a b'", "folder"));
    assert!(!stable_log("task nested/a.py -- --name=$HOME", "folder"));
    assert!(!stable_log("task bash a.sh 'foo' | cat", "folder"));
    for name in ["", "/dev/null", "../logs", "a//b", "a/./b", "a b"] {
        assert!(!stable_log("task foo.py", name));
    }
    for cmd in ["ql repo x", "task a; task b", "task $x", "task a\nother"] {
        assert!(!stable_log(cmd, "folder"));
    }
}

pub(super) fn bind(
    tx: &Transaction,
    paths: &Paths,
    task: &Task,
    id: &str,
    key: &str,
    owner: &str,
    log: Option<(String, fs::File)>,
) -> Result<Gate> {
    let valid = if log.is_some() {
        super::control::valid_trigger(id, task.id)
    } else {
        id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
    };
    if !valid {
        return Err("invalid slot identity".into());
    }
    let start = now();
    let queued:i64=tx.prepare_cached("UPDATE CronTriggers SET state='running',started_at=?2,
 dequeued_at=CASE WHEN queued_at<=?2 THEN ?2 END,queue_live_context=NULL
 WHERE id=?1 AND owner='rust-timer' AND state='queued' AND COALESCE(stop_requested,0)=0 RETURNING queued_at")?.query_row(params![id,start],|r|r.get(0))?;
    let (read, write) = UnixStream::pair()?;
    read.set_nonblocking(true)?;
    let timing = tokio::net::UnixStream::from_std(read)?;
    let native = cfg!(target_os = "linux") && crate::bootstrap::enabled();
    let mut log_path = if native && log.is_none() {
        scheduled_log(tx, task, id)?
    } else {
        None
    };
    let command = match log.as_ref().map(|(name, _)| name).or(log_path.as_ref()) {
        Some(name) => format!(
            "real_log_path={} {}{}",
            crate::panel::compat::quote(name),
            if log.is_some() { "no_delay=true " } else { "" },
            task.command
        ),
        None => task.command.clone(),
    };
    let marker = paths.exits.join(id);
    let mut cmd = if native {
        let mut cmd = Command::new("/proc/self/exe");
        #[cfg(target_os = "linux")]
        if let Some(stamp) = &paths.bundle {
            cmd.env(super::supervisor::direct::STAMP, stamp);
        }
        cmd.arg("--supervise")
            .arg(command)
            .arg(std::process::id().to_string())
            .arg(marker)
            .arg("--native-report");
        cmd
    } else {
        let mut cmd = Command::new("python3");
        cmd.args(["-I", "-S"])
            .arg(&paths.supervisor)
            .arg(command)
            .arg(std::process::id().to_string())
            .arg(marker)
            .arg("node")
            .arg(&paths.reporter)
            .arg("report-start");
        cmd
    };
    cmd.env("QL_TRIGGER_ID", id)
        .env("QL_SUPERVISOR_RECEIPT", "1")
        .env("QL_SUPERVISOR_LOG_BOUND", "")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    if log_path.is_some() {
        cmd.env("QL_SUPERVISOR_LOG_BOUND", "1");
    }
    if let Some((name, file)) = log {
        cmd.stdout(Stdio::from(file.try_clone()?))
            .stderr(Stdio::from(file))
            .env("QL_SUPERVISOR_LOG_BOUND", "1");
        log_path = Some(name);
    }
    if native {
        // Let std use posix_spawn where supported. A duplex socket avoids
        // a second pipe and a pre_exec fork of the multi-threaded panel.
        cmd.stdin(Stdio::from(OwnedFd::from(write)));
    } else {
        // SAFETY: dup2 and fcntl are async-signal-safe. The captured socket stays
        // open through fork, and only its duplicate at descriptor 3 survives exec.
        unsafe {
            cmd.pre_exec(move || {
                if libc::dup2(write.as_raw_fd(), 3) < 0 || libc::fcntl(3, libc::F_SETFD, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let child = cmd.spawn()?;
    let pid = child.id().ok_or("supervisor launch failed")?;
    let identity = queue::identity(pid)?;
    tx.prepare_cached("INSERT INTO CronConcurrencyLeases(trigger_id,token,owner,command_identity) VALUES(?1,?2,?3,?4)")?.execute(params![id,key,owner,identity])?;
    let seconds = start / 1000;
    tx.prepare_cached(
        "INSERT INTO RunningInstances(cron_id,pid,started_at,status,createdAt,updatedAt)
 VALUES(?1,?2,?3,0,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
    )?
    .execute(params![task.id, pid, seconds])?;
    let instance = tx.last_insert_rowid();
    tx.prepare_cached("UPDATE CronTriggers SET command_identity=?2,process_identity=?2,instance_id=?3 WHERE id=?1")?.execute(params![id,identity,instance])?;
    tx.prepare_cached("UPDATE Crontabs SET last_instance_id=?2,last_execution_time=?3,last_running_time=NULL
 WHERE id=?1 AND (last_execution_time IS NULL OR last_execution_time<?3 OR (last_execution_time=?3 AND (last_instance_id IS NULL OR last_instance_id<?2)))")?.execute(params![task.id,instance,seconds])?;
    tx.prepare_cached(
        "UPDATE Crontabs SET status=0,pid=?2,log_path=NULL WHERE id=?1 AND status IS NOT 3",
    )?
    .execute(params![task.id, pid])?;
    if let Some(name) = log_path {
        tx.prepare_cached("UPDATE RunningInstances SET log_path=?2 WHERE id=?1")?
            .execute(params![instance, name])?;
        tx.prepare_cached("UPDATE CronTriggers SET log_path=?2 WHERE id=?1")?
            .execute(params![id, name])?;
        tx.prepare_cached("UPDATE Crontabs SET status=0,pid=?2,log_path=?3,updatedAt=CURRENT_TIMESTAMP WHERE id=?1
            AND (status IS NOT 3 OR queued_token=(SELECT token FROM CronManualSubmissions WHERE trigger_id=?4))")?.execute(params![task.id,pid,name,id])?;
    }
    Ok(Gate {
        child,
        timing,
        id: id.to_owned(),
        identity,
        deadline: (task.wait > 0).then(|| queued.saturating_add(task.wait)),
    })
}

pub(super) async fn settle(
    path: &Path,
    db: &mut Connection,
    scope: &Selection,
    owner: &str,
) -> Result<Vec<String>> {
    retry_unstable_batch(|| settle_attempt(path, db, scope, owner)).await
}

// A concurrent publisher can change the witness set before COMMIT. Drop
// the entire attempt (including its write transaction and directory lock)
// and rescan before declaring the scheduler unavailable. Other errors and
// persistent churn must still reach the normal unhealthy/backoff path.
async fn retry_unstable_batch<T>(mut attempt: impl FnMut() -> Result<Option<T>>) -> Result<T> {
    // An overlapping publication can expose a pending file followed by
    // its canonical link. Give the publisher a turn outside both locks.
    // Never retry a failed COMMIT or wait after the final attempt.
    for delay_ms in [0, 2, 4] {
        if delay_ms > 0 {
            use std::sync::atomic::{AtomicUsize, Ordering};
            // The outer scheduler log only sees exhausted retries. Separate
            // transient re-scans without logging receipt names or payloads.
            static RESCANS: AtomicUsize = AtomicUsize::new(0);
            let total = RESCANS.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
            if total <= 8 || total.is_power_of_two() {
                eprintln!("receipt rescan total={total} delay_ms={delay_ms}");
            }
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        }
        if let Some(value) = attempt()? {
            return Ok(value);
        }
    }
    Err("receipt set changed".into())
}

fn settle_attempt(
    path: &Path,
    db: &mut Connection,
    scope: &Selection,
    owner: &str,
) -> Result<Option<Vec<String>>> {
    let mut inherited = Vec::new();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let batch =
        receipts::Batch::filtered(&tx, path.parent().ok_or("invalid database")?, Some(scope))?;
    let gates = batch.native_gates(&tx, scope)?;
    let rows=tx.prepare_cached("SELECT id,cron_id,command_identity,COALESCE(stop_requested,0),
 NOT EXISTS(SELECT 1 FROM CronConcurrencyLeases l WHERE l.trigger_id=t.id AND l.owner=?1) FROM CronTriggers t
 WHERE owner='rust-timer' AND state='running' AND command_identity IS NOT NULL
 AND NOT EXISTS(SELECT 1 FROM CronStopRequests s WHERE s.instance_id=t.instance_id AND s.targets IS NOT NULL)")?
        .query_map([owner],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?,r.get::<_,bool>(3)?,r.get::<_,bool>(4)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, cron, birth, stop, foreign) in rows {
        if !scope.contains(&cron) {
            continue;
        }
        if receipts::dead_owner(&birth)?.is_some() {
            batch.interrupted(&tx, &id, stop)?;
        } else if foreign {
            inherited.push(birth);
        }
    }
    queue::reap(&tx)?;
    if !batch.unchanged() {
        tx.rollback()?;
        return Ok(None);
    }
    tx.commit()?;
    gates();
    batch.finish();
    Ok(Some(inherited))
}

#[tokio::test]
async fn retry_only_uncommitted_receipts() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    db.execute("CREATE TABLE attempts(n INTEGER)", [])?;
    let mut tries = 0;
    {
        let mut scan = std::pin::pin!(retry_unstable_batch(|| {
            tries += 1;
            let tx = db.transaction()?;
            tx.execute("INSERT INTO attempts VALUES(?1)", [tries])?;
            if tries == 1 {
                tx.rollback()?;
                return Ok(None);
            }
            tx.commit()?;
            Ok(Some(()))
        }));
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(scan.as_mut().poll(&mut cx).is_pending());
        scan.await?;
    }
    let rows: (i32, i32) = db.query_row("SELECT count(*), max(n) FROM attempts", [], |r| {
        Ok((r.get(0)?, r.get(1)?))
    })?;
    assert_eq!(rows, (1, 2));
    tries = 0;
    assert!(
        retry_unstable_batch::<()>(|| {
            tries += 1;
            Ok(None)
        })
        .await
        .is_err()
    );
    assert_eq!(tries, 3);
    tries = 0;
    assert!(
        retry_unstable_batch::<()>(|| {
            tries += 1;
            Err("hard error".into())
        })
        .await
        .is_err()
    );
    assert_eq!(tries, 1);
    Ok(())
}
