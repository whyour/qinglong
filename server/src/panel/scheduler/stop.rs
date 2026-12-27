//! Cancel queued work atomically. For a running task keep the subreaper alive:
//! it drains output, waits for descendants and publishes the original receipt.
//! Only pidfds of its verified children receive signals, never a stored PID.
use super::{Result, Selection, control::Reply, execution::Paths, manual, now, queue, receipts};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::{
    fs, io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};

fn outcome(stopped: bool, en: bool) -> Reply {
    let message = match (stopped, en) {
        (true, true) => "Instance stopped",
        (true, false) => "实例已停止",
        (false, true) => "Instance already ended",
        (false, false) => "实例已结束",
    };
    Reply::new(
        json!({"code":200,"data":{"outcome":if stopped{"stopped"}else{"ended"}},"message":message}),
    )
}

fn matches_root(paths: &Paths, pid: u32, birth: &str, trigger: &str) -> bool {
    if pid <= 1 || pid == std::process::id() {
        return false;
    }
    let Ok(raw) = fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    let args: Vec<_> = raw.split(|b| *b == 0).collect();
    let path = paths.exits.join(trigger);
    let marker = Some(&path.as_os_str().as_encoded_bytes());
    let python = args.get(3) == Some(&paths.supervisor.as_os_str().as_encoded_bytes())
        && args.get(6) == marker;
    let native = args.len() == 7
        && args[0] == b"/proc/self/exe"
        && args[1] == b"--supervise"
        && args.get(4) == marker;
    (python || native) && queue::identity(pid).as_deref().ok() == Some(birth)
}

pub(super) fn request(
    tx: &Transaction,
    ids: &Selection,
    instance: Option<i64>,
    key: Option<&str>,
    en: bool,
    paths: &Paths,
) -> Result<Reply> {
    let cron_ids = json!(ids).to_string();
    let missing = if en {
        "Instance does not exist or stopped"
    } else {
        "实例不存在或已停止"
    };
    let conflict = || Reply::error(409, missing);
    if let Some(key) = key
        && let Some((saved, snapshot, status)) = tx
            .query_row(
                "SELECT cron_ids,snapshot,status_code FROM CronStopBatches WHERE request_id=?1",
                [key],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                    ))
                },
            )
            .optional()?
    {
        if saved != cron_ids {
            return Ok(Reply::error(
                409,
                "Idempotency-Key already used for different tasks",
            ));
        }
        if status == Some(409) {
            return Ok(conflict());
        }
        let mut wait = vec![];
        if let Some(raw) = snapshot {
            let batch: Value = serde_json::from_str(&raw)?;
            if batch["native"] != true {
                return Ok(conflict());
            }
            for row in batch["instances"].as_array().ok_or("invalid stop batch")? {
                wait.push(row["id"].as_i64().ok_or("missing stop instance")?);
            }
        }
        return Ok(Reply::wait(json!({"code":200}), wait));
    }
    let mut wait = vec![];
    let mut instances = vec![];
    for &cron in ids {
        if let Some(id) = instance {
            let status = tx
                .query_row(
                    "SELECT status FROM RunningInstances WHERE id=?1 AND cron_id=?2",
                    params![id, cron],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?;
            match status {
                None => return Ok(Reply::error(404, missing)),
                Some(0) => (),
                Some(s) => return Ok(outcome(s == 2, en)),
            }
        } else {
            // Reject a mixed batch rather than claim to have stopped Node work.
            if tx.query_row("SELECT EXISTS(SELECT 1 FROM CronTriggers WHERE cron_id=?1 AND owner IS NOT 'rust-timer' AND state IN ('queued','running'))",[cron],|r|r.get::<_,bool>(0))?{return Ok(conflict())}
            let queued=tx.prepare("SELECT id FROM CronTriggers WHERE owner='rust-timer' AND cron_id=?1
                AND (state='queued' OR (state='skipped' AND reason='restart' AND resume_pending=1 AND started_at IS NULL))")?
                .query_map([cron],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            for id in queued {
                tx.execute("UPDATE CronTriggers SET state='stopped',reason='cancelled',finished_at=?2,resume_pending=NULL,queue_live_context=NULL WHERE id=?1",params![id,now()])?;
                tx.execute(
                    "DELETE FROM CronConcurrencyWaiters WHERE trigger_id=?1",
                    [&id],
                )?;
                manual::clear_queue(tx, &id)?;
            }
        }
        let active=tx.prepare("SELECT i.id,i.pid,t.id,t.command_identity FROM RunningInstances i
            LEFT JOIN CronTriggers t ON t.instance_id=i.id AND t.cron_id=i.cron_id AND t.state='running'
            AND t.owner='rust-timer' AND t.command_identity=t.process_identity
            WHERE i.cron_id=?1 AND i.status=0 AND (?2 IS NULL OR i.id=?2)")?
            .query_map(params![cron,instance],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,Option<u32>>(1)?,r.get::<_,Option<String>>(2)?,r.get::<_,Option<String>>(3)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, pid, trigger, birth) in active {
            let (Some(pid), Some(trigger), Some(birth)) = (pid, trigger, birth) else {
                return Ok(conflict());
            };
            if !matches_root(paths, pid, &birth, &trigger) {
                return Ok(conflict());
            }
            if tx.execute("INSERT INTO CronStopRequests(instance_id,cron_id,pid,root_identity,signalled_at)
                VALUES(?1,?2,?3,?4,?5) ON CONFLICT(instance_id) DO UPDATE SET pid=excluded.pid
                WHERE root_identity=excluded.root_identity AND cron_id=excluded.cron_id AND pid=excluded.pid AND targets IS NULL",
                params![id,cron,pid,birth,now()])?!=1{return Ok(conflict())}
            tx.execute(
                "UPDATE CronTriggers SET stop_requested=1 WHERE id=?1",
                [&trigger],
            )?;
            wait.push(id);
            instances.push(json!({"id":id,"pid":pid,"cron_id":cron}));
        }
    }
    if let Some(key) = key {
        let snapshot =
            (!wait.is_empty()).then(|| json!({"native":true,"docs":[],"instances":instances,"cancelled":[],"identityConflict":false}).to_string());
        tx.execute("INSERT INTO CronStopBatches(request_id,cron_ids,snapshot,status_code) VALUES(?1,?2,?3,200)",params![key,cron_ids,snapshot])?;
    }
    if instance.is_some() {
        return Ok(Reply::wait(outcome(true, en).body, wait));
    }
    Ok(Reply::wait(json!({"code":200}), wait))
}

pub(super) fn poll(db: &Connection, ids: &[i64]) -> Result<Reply> {
    for id in ids {
        let status = db
            .query_row(
                "SELECT status FROM RunningInstances WHERE id=?1",
                [id],
                |r| r.get::<_, i64>(0),
            )
            .optional()?;
        match status {
            Some(0) => return Ok(Reply::new(json!({"code":202}))),
            Some(2) => (),
            _ => return Ok(Reply::error(409, "Instance is no longer active")),
        }
    }
    Ok(Reply::new(json!({"code":200})))
}

#[cfg(target_os = "linux")]
fn signal_child(root: u32, identity: &str, pid: u32, signal: i32) -> io::Result<()> {
    // SAFETY: the syscall returns a fresh process descriptor or a negative error.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful pidfd_open gives this function sole ownership.
    let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let parent = stat
        .rsplit_once(") ")
        .and_then(|(_, s)| s.split_whitespace().nth(1))
        .and_then(|p| p.parse::<u32>().ok());
    if parent != Some(root) || queue::identity(root)? != identity {
        return Ok(());
    }
    // SAFETY: no userspace siginfo is passed. PID recycling cannot redirect a pidfd.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            fd.as_raw_fd(),
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            0u32,
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn signal_child(_: u32, _: &str, _: u32, _: i32) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[derive(Default)]
pub(super) struct Pending {
    sent: std::collections::BTreeSet<(String, u32)>,
}

impl Pending {
    pub(super) fn advance(
        &mut self,
        db: &Connection,
        scope: &Selection,
        paths: &Paths,
    ) -> Result<bool> {
        let mut active = false;
        let mut live = std::collections::BTreeSet::new();
        let mut stmt=db.prepare("SELECT t.id,t.cron_id,s.pid,s.root_identity,s.signalled_at
            FROM CronStopRequests s JOIN CronTriggers t ON t.instance_id=s.instance_id AND t.cron_id=s.cron_id
            JOIN RunningInstances i ON i.id=s.instance_id AND i.cron_id=s.cron_id AND i.pid=s.pid
            WHERE t.owner='rust-timer' AND t.state='running' AND t.stop_requested=1 AND t.command_identity=s.root_identity
            AND s.targets IS NULL AND s.signalled_at IS NOT NULL")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let cron = row.get::<_, i64>(1)?;
            if !scope.contains(&cron) {
                continue;
            }
            let id = row.get::<_, String>(0)?;
            let pid = row.get::<_, u32>(2)?;
            let birth = row.get::<_, String>(3)?;
            active = true;
            if receipts::dead_owner(&birth)?.is_some() || !matches_root(paths, pid, &birth, &id) {
                continue;
            }
            // Linux reparents grandchildren to this supervisor (PR_SET_CHILD_SUBREAPER).
            // Repeat until its verified exit, including late forks and setsid children.
            let hard = now().saturating_sub(row.get::<_, i64>(4)?) >= 600;
            let children = match fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")) {
                Ok(s) => s,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            for child in children.split_whitespace() {
                let target = child.parse::<u32>()?;
                let key = (birth.clone(), target);
                if hard || !self.sent.contains(&key) {
                    match signal_child(
                        pid,
                        &birth,
                        target,
                        if hard { libc::SIGKILL } else { libc::SIGTERM },
                    ) {
                        Ok(()) => (),
                        Err(e)
                            if e.kind() == io::ErrorKind::NotFound
                                || e.raw_os_error() == Some(libc::ESRCH) =>
                        {
                            continue;
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
                live.insert(key);
            }
        }
        self.sent = live;
        drop(rows);
        drop(stmt);
        db.execute("DELETE FROM CronStopRequests WHERE targets IS NULL AND EXISTS(SELECT 1 FROM CronTriggers t
            WHERE t.instance_id=CronStopRequests.instance_id AND t.owner='rust-timer' AND t.state='stopped' AND t.command_identity=CronStopRequests.root_identity)",[])?;
        db.execute("UPDATE CronStopBatches SET snapshot=NULL WHERE snapshot IS NOT NULL AND json_valid(snapshot)
            AND json_extract(snapshot,'$.native')=1 AND NOT EXISTS(SELECT 1 FROM json_each(snapshot,'$.instances') a
            JOIN RunningInstances i ON i.id=json_extract(a.value,'$.id') WHERE i.status=0)",[])?;
        Ok(active)
    }
}
