//! Interoperate with Node's proper-lockfile marker. Keep the directory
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

pub(in crate::panel) struct Lock {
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
        Self::at(dir.join(".apps-state.lock"), 12, Duration::from_secs(3))
    }

    pub(in crate::panel) fn subscription(data: &Path) -> io::Result<Self> {
        Self::lease(
            data.join("scripts.subscriptions.lock"),
            50,
            Duration::from_millis(100),
            Duration::from_secs(30),
        )
    }
    pub(in crate::panel) fn script(path: PathBuf) -> io::Result<Self> {
        Self::at(path, 20, Duration::from_millis(250))
    }

    fn at(path: PathBuf, retries: usize, max_wait: Duration) -> io::Result<Self> {
        Self::lease(path, retries, max_wait, STALE)
    }
    pub(in crate::panel) fn scheduler(config: &Path) -> io::Result<Self> {
        if !fs::symlink_metadata(config)?.is_dir() {
            return Err(io::Error::other("invalid scheduler directory"));
        }
        Self::lease(
            config.join("crontab.list.scheduler.lock"),
            50,
            Duration::from_millis(100),
            Duration::from_secs(30),
        )
    }
    fn lease(
        path: PathBuf,
        retries: usize,
        max_wait: Duration,
        stale: Duration,
    ) -> io::Result<Self> {
        let mut wait = Duration::from_millis(50);
        for retry in 0..=retries {
            match fs::create_dir(&path) {
                Ok(()) => break,
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists && retry < retries => {
                    let meta = match fs::symlink_metadata(&path) {
                        Ok(m) => m,
                        Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                        Err(e) => return Err(e),
                    };
                    if !meta.is_dir() {
                        return Err(err);
                    }
                    if meta.modified()?.elapsed().is_ok_and(|age| age > stale) {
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
                    wait = (wait * 2).min(max_wait);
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
            .name("panel-lease".into())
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

    pub(in crate::panel) fn check(&self) -> io::Result<()> {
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
