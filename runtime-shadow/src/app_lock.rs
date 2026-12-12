//! Interoperate with OpenService's proper-lockfile marker. Keep the directory
//! empty so Node can reclaim it after a killed writer's 10 second lease.
use std::{
    fs::{self, File, Permissions},
    io::{self, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, SystemTime},
};
use tempfile::NamedTempFile;

const STALE: Duration = Duration::from_secs(10);
type Identity = (u64, u64);

fn identity(meta: &fs::Metadata) -> Identity {
    (meta.dev(), meta.ino())
}

pub(super) struct Lock {
    path: PathBuf,
    owner: Identity,
    pulse: Option<(mpsc::Sender<()>, thread::JoinHandle<io::Result<()>>)>,
}

impl Lock {
    pub(super) fn acquire(dir: &Path) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        if !fs::symlink_metadata(dir)?.is_dir() {
            return Err(io::Error::other("invalid config directory"));
        }
        let path = dir.join(".apps-state.lock");
        let mut wait = Duration::from_millis(50);
        for retry in 0..=12 {
            match fs::create_dir(&path) {
                Ok(()) => break,
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists && retry < 12 => {
                    let meta = match fs::symlink_metadata(&path) {
                        Ok(m) => m,
                        Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                        Err(e) => return Err(e),
                    };
                    if !meta.is_dir() {
                        return Err(err);
                    }
                    if meta.modified()?.elapsed().is_ok_and(|age| age > STALE) {
                        if let Ok(current) = fs::symlink_metadata(&path)
                            && identity(&current) == identity(&meta)
                            && current.modified()? == meta.modified()?
                        {
                            match fs::remove_dir(&path) {
                                Ok(()) => continue,
                                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                                Err(e) => return Err(e),
                            }
                        }
                    }
                    thread::sleep(wait);
                    wait = (wait * 2).min(Duration::from_secs(3));
                }
                Err(err) => return Err(err),
            }
        }
        let mut guard = Self {
            owner: identity(&fs::symlink_metadata(&path)?),
            path,
            pulse: None,
        };
        let file = File::open(&guard.path)?;
        if identity(&file.metadata()?) != guard.owner {
            return Err(io::Error::other("lost application lock"));
        }
        // Touch the acquired inode, never a replacement writer's directory.
        let (tx, rx) = mpsc::channel();
        let pulse = thread::Builder::new()
            .name("apps-lease".into())
            .spawn(move || {
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    rx.recv_timeout(Duration::from_secs(3))
                {
                    file.set_modified(SystemTime::now())?;
                }
                Ok(())
            })?;
        guard.pulse = Some((tx, pulse));
        Ok(guard)
    }

    pub(super) fn check(&self) -> io::Result<()> {
        if identity(&fs::symlink_metadata(&self.path)?) != self.owner
            || self.pulse.as_ref().is_some_and(|(_, h)| h.is_finished())
        {
            return Err(io::Error::other("lost application lock"));
        }
        Ok(())
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        if let Some((tx, pulse)) = self.pulse.take() {
            drop(tx);
            let _ = pulse.join();
        }
        if self.check().is_ok() {
            let _ = fs::remove_dir(&self.path);
        }
    }
}

pub(super) fn write_token(dir: &Path, lock: &Lock, token: &serde_json::Value) -> io::Result<()> {
    let target = dir.join("token.json");
    let mode = match fs::symlink_metadata(&target) {
        Ok(m) if m.is_file() => m.permissions().mode() & 0o777,
        Ok(_) => return Err(io::Error::other("invalid token file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => 0o600,
        Err(e) => return Err(e),
    };
    let mut temp = NamedTempFile::new_in(dir)?;
    writeln!(temp, "{token}")?;
    temp.as_file()
        .set_permissions(Permissions::from_mode(mode))?;
    temp.as_file().sync_all()?;
    lock.check()?;
    temp.persist(target)?;
    File::open(dir)?.sync_all()
}
