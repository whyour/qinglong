//! A closed authorization pipe can prove that a specific supervisor never
//! launched. Only a matching proof can make a submission runnable again.
use super::{Batch, Result, Witness, sample, settlement};
use ring::digest::{SHA256, digest};
use rusqlite::{Transaction, params};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
};

pub(super) fn proof(name: &str) -> Option<(&str, &str)> {
    let (id, hash) = name.strip_prefix(".unstarted.")?.split_once('.')?;
    (super::valid_id(id)
        && hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then_some((id, hash))
}

// Linux can reap a child between open(2) and read(2) of its stat file.
// Treat ESRCH like a missing proc entry only here. Errors reading the
// boot ID, permission failures and malformed identities remain distinct.
fn missing_process(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::NotFound || err.raw_os_error() == Some(libc::ESRCH)
}

#[test]
fn only_absent_proc_entries_prove_exit() {
    for code in [libc::ESRCH, libc::ENOENT] {
        assert!(missing_process(&io::Error::from_raw_os_error(code)));
    }
    for code in [libc::EACCES, libc::EIO, libc::EINTR] {
        assert!(!missing_process(&io::Error::from_raw_os_error(code)));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn stat_opened_before_reaping_cannot_keep_a_dead_owner_alive() {
    use std::io::Read;
    let mut child = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg("exit 0")
        .spawn()
        .unwrap();
    let mut stat = fs::File::open(format!("/proc/{}/stat", child.id())).unwrap();
    assert!(child.wait().unwrap().success());
    let error = stat.read_to_string(&mut String::new()).unwrap_err();
    assert!(missing_process(&error), "{error}");
}

// A PID alone is never evidence of a process birth. Leave live processes
// alone even when a file with the expected digest already exists.
pub(in crate::panel) fn dead_owner(identity: &str) -> io::Result<Option<u32>> {
    let mut parts = identity.split(':');
    let (Some("crond"), Some(pid), Some(start), Some(boot), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return Ok(None);
    };
    let Some(pid) = pid.parse::<u32>().ok().filter(|p| *p > 0) else {
        return Ok(None);
    };
    if start.parse::<u64>().is_err() || boot.len() != 36 {
        return Ok(None);
    }
    let stat = match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(text) => text,
        Err(e) if missing_process(&e) => return Ok(Some(pid)),
        Err(e) => return Err(e),
    };
    let mut fields = stat
        .rsplit_once(") ")
        .ok_or_else(|| io::Error::other("invalid proc stat"))?
        .1
        .split_whitespace();
    let state = fields.next();
    let ticks = fields
        .nth(18)
        .ok_or_else(|| io::Error::other("missing birth"))?;
    let gone = matches!(state, Some("Z" | "X" | "x"))
        || start != ticks
        || boot != fs::read_to_string("/proc/sys/kernel/random/boot_id")?.trim();
    Ok(gone.then_some(pid))
}

pub(super) fn recover<'a>(
    tx: &Transaction,
    batch: &'a Batch,
    scope: Option<&BTreeSet<i64>>,
) -> Result<Vec<&'a Witness>> {
    let mut gates = BTreeMap::new();
    let mut exits = BTreeSet::new();
    for w in &batch.files {
        if let Some((id, hash)) = proof(&w.name) {
            if w.len == 0 {
                gates.insert((id, hash), w);
            }
        } else {
            exits.insert(w.id.as_str());
        }
    }
    let mut retire = Vec::new();
    let mut statement=tx.prepare("SELECT t.id,t.command_identity,t.instance_id,t.cron_id,COALESCE(t.stop_requested,0),
 t.reason IS 'restart',t.script_started_at IS NULL AND t.command_started_at IS NULL
 FROM CronTriggers t LEFT JOIN CronManualSubmissions m ON m.trigger_id=t.id
 WHERE ((t.source IN ('manual','boot') AND m.trigger_id IS NOT NULL)
 OR (?1 AND t.owner='rust-timer' AND t.source IN ('node','system','recovery') AND t.scheduled_at IS NOT NULL))
 AND t.state='running' AND t.counted=0 AND t.command_identity IS NOT NULL
 AND t.started_at IS NOT NULL AND t.owner IS NOT NULL AND t.exit_pending IS NOT 1
 AND NOT EXISTS(SELECT 1 FROM CronStopRequests WHERE instance_id=t.instance_id AND targets IS NOT NULL)
 AND NOT EXISTS(SELECT 1 FROM CronBoundExitConflicts WHERE trigger_id=t.id)
 AND NOT EXISTS(SELECT 1 FROM CronLegacyExitBookings WHERE trigger_id=t.id)")?;
    // Finish enumerating before changing the table underneath the cursor.
    let rows = statement
        .query_map([scope.is_some()], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, bool>(4)?,
                r.get::<_, bool>(5)?,
                r.get::<_, bool>(6)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, owner, instance, cron, cancelled, restart, unobserved) in rows {
        if let Some(scope) = scope
            && (!scope.contains(&cron)
                || !tx.query_row(
                    "SELECT owner='rust-timer' FROM CronTriggers WHERE id=?1",
                    [&id],
                    |r| r.get::<_, bool>(0),
                )?)
        {
            continue;
        }
        if !super::valid_id(&id) || exits.contains(id.as_str()) {
            continue;
        }
        let hash = data_encoding::HEXLOWER.encode(digest(&SHA256, owner.as_bytes()).as_ref());
        let gate = gates.get(&(id.as_str(), hash.as_str())).copied();
        if !restart && gate.is_none() {
            continue;
        }
        let Some(pid) = dead_owner(&owner)? else {
            continue;
        };
        if let Some(w) = gate
            && !cancelled
            && unobserved
            && sample(&id).is_none()
            && w.read(&batch.root)?.is_empty()
        {
            tx.execute("UPDATE RunningInstances SET status=2,finished_at=unixepoch() WHERE id=?1 AND cron_id=?2 AND status=0",params![instance,cron])?;
            tx.execute("UPDATE Crontabs SET status=3,pid=NULL WHERE id=?1 AND (status=3 OR (status=0 AND pid=?2))
 AND queued_token=(SELECT token FROM CronManualSubmissions WHERE trigger_id=?3)",params![cron,pid,id])?;
            tx.execute("UPDATE Crontabs SET status=1,pid=NULL WHERE id=?1 AND pid=?2 AND last_instance_id=?3 AND status=0
 AND NOT EXISTS(SELECT 1 FROM CronManualSubmissions WHERE trigger_id=?4)",params![cron,pid,instance,id])?;
            tx.execute(
                "DELETE FROM CronConcurrencyLeases WHERE trigger_id=?1 AND command_identity=?2",
                params![id, owner],
            )?;
            if tx.execute("UPDATE CronTriggers SET state='queued',started_at=NULL,finished_at=NULL,reason=NULL,
 command_identity=NULL,process_identity=NULL,instance_id=NULL,log_path=NULL,dequeued_at=NULL
 WHERE id=?1 AND state='running' AND command_identity=?2",params![id,owner])?!=1{return Err("lost launch binding".into())}
            retire.push(w);
        } else {
            settlement::interrupted(tx, &id, cancelled)?;
        }
    }
    Ok(retire)
}
pub(super) fn retire(batch: &Batch, w: &Witness) -> io::Result<()> {
    let d = super::Directory::open(&batch.root, &w.dir)?;
    let file = d.path().join(&w.slot);
    if w.stamp(&fs::symlink_metadata(&file)?) && w.len == 0 {
        fs::remove_file(file)?;
        fs::File::open(d.path())?.sync_all()?;
    }
    Ok(())
}
#[test]
fn a_live_supervisor_cannot_be_requeued() {
    let pid = std::process::id();
    let stat = fs::read_to_string("/proc/self/stat").unwrap();
    let start = stat
        .rsplit_once(") ")
        .unwrap()
        .1
        .split_whitespace()
        .nth(19)
        .unwrap();
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap();
    let identity = format!("crond:{pid}:{start}:{}", boot.trim());
    assert_eq!(dead_owner(&identity).unwrap(), None);
    assert_eq!(dead_owner("crond:1").unwrap(), None);
    assert!(proof(".unstarted.x.bad").is_none());
}
