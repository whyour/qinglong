//! Same nonempty-directory protocol as the installed CLI's withUpgradeLock.
use super::Result;
use crate::panel::account::uuid;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::{fs, io};

pub(super) fn directory(dir: &Path) -> Result<()> {
    if !dir.symlink_metadata()?.is_dir() {
        return Err("invalid upgrade directory".into());
    }
    Ok(())
}

pub(super) fn ensure(dir: &Path) -> Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => directory(dir),
        Err(e) => Err(e.into()),
    }
}

pub(super) struct Guard(PathBuf);
impl Drop for Guard {
    fn drop(&mut self) {
        if fs::remove_file(&self.0).is_ok() {
            let _ = fs::remove_dir(self.0.parent().unwrap());
        }
    }
}

fn owner(name: &str) -> Option<i32> {
    let (pid, token) = name.strip_prefix("owner-")?.split_once('-')?;
    if token.len() != 36 || !token.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
        return None;
    }
    pid.parse().ok()
}

fn evict(lock: &Path, boot: bool) -> Result<()> {
    directory(lock)?;
    let mut entries = fs::read_dir(lock)?;
    let Some(entry) = entries.next().transpose()? else {
        return Ok(());
    };
    let name = entry.file_name();
    if entries.next().is_some() || !entry.file_type()?.is_file() {
        return Err("invalid upgrade lock".into());
    }
    let pid: i32 = if name == "pid" && !boot {
        fs::read_to_string(entry.path())?.trim().parse()?
    } else {
        name.to_str()
            .and_then(owner)
            .ok_or("unknown upgrade owner")?
    };
    // The volume is exclusively held on cold boot. After a container restart
    // PID 1 is alive again, but it cannot own a lock from the previous process.
    let stale = if boot {
        pid == 1 && std::process::id() == 1
    } else {
        pid > 0
            && unsafe { libc::kill(pid, 0) } == -1
            && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    };
    if !stale {
        return Err("another upgrade is running".into());
    }
    fs::remove_file(entry.path())?;
    let _ = fs::remove_dir(lock);
    Ok(())
}

pub(super) fn recover(tmp: &Path) {
    if directory(tmp).is_ok() {
        let _ = evict(&tmp.join("upgrade.lock"), true);
        let nested = tmp.join("panel-job-launch");
        if directory(&nested).is_ok() {
            let _ = evict(&nested.join("upgrade.lock"), true);
        }
    }
}

fn acquire(parent: &Path) -> Result<Guard> {
    ensure(parent)?;
    let lock = parent.join("upgrade.lock");
    let candidate = tempfile::Builder::new()
        .prefix("upgrade-lock-")
        .tempdir_in(parent)?;
    let name = format!(
        "owner-{}-{}",
        std::process::id(),
        uuid().ok_or("missing lock token")?
    );
    fs::File::create_new(candidate.path().join(&name))?;
    for _ in 0..8 {
        match fs::rename(candidate.path(), &lock) {
            Ok(()) => {
                let _ = candidate.keep();
                return Ok(Guard(lock.join(name)));
            }
            Err(e) if matches!(e.raw_os_error(), Some(libc::EEXIST | libc::ENOTEMPTY)) => {
                if let Err(err) = evict(&lock, false)
                    && !err
                        .downcast_ref::<io::Error>()
                        .is_some_and(|e| e.kind() == io::ErrorKind::NotFound)
                {
                    return Err(err);
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err("upgrade lock contention".into())
}

pub(super) fn acquire_both(tmp: &Path) -> Result<(Guard, Guard)> {
    ensure(tmp)?;
    let launch = acquire(&tmp.join("panel-job-launch"))?;
    Ok((launch, acquire(tmp)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cli_and_native_locks_exclude_each_other() {
        let tmp = tempfile::tempdir().unwrap();
        let lock = tmp.path().join("upgrade.lock");
        let held = acquire_both(tmp.path()).unwrap();
        assert!(acquire_both(tmp.path()).is_err());
        drop(held);
        assert!(!lock.exists());
        fs::create_dir(&lock).unwrap();
        fs::write(lock.join("pid"), std::process::id().to_string()).unwrap();
        assert!(acquire_both(tmp.path()).is_err());
        assert!(!tmp.path().join("panel-job-launch/upgrade.lock").exists());
        fs::write(lock.join("pid"), "2147483647").unwrap();
        drop(acquire_both(tmp.path()).unwrap());
        assert!(!lock.exists());
    }
}
