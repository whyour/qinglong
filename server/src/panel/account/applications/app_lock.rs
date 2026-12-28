//! Interoperate with Node's proper-lockfile marker. Keep the directory
//! empty so Node can reclaim it after a killed writer's 10 second lease.
use std::{
    fs::{self, File, Permissions},
    io::{self, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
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
    // Keep the kernel lock until Drop finishes removing the directory.
    fence: Option<File>,
    pulse: Option<(mpsc::Sender<()>, thread::JoinHandle<io::Result<()>>)>,
}

impl Lock {
    pub(super) fn acquire(dir: &Path) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        if !fs::symlink_metadata(dir)?.is_dir() {
            return Err(io::Error::other("invalid config directory"));
        }
        // The standalone panel holds Node's outer lock for its lifetime.
        // Serialize token publication (including --system-token subprocesses)
        // and application mutations separately inside that ownership epoch.
        // CLI token refresh is a separate process and cannot observe the
        // HTTP process's OnceLock. Only a live kernel lease selects this path.
        let marker = if Self::panel_owned(dir)? {
            ".rust-apps-state.lock"
        } else {
            ".apps-state.lock"
        };
        Self::at(dir.join(marker), 12, Duration::from_secs(3))
    }

    fn panel_owned(dir: &Path) -> io::Result<bool> {
        use std::{fs::TryLockError, os::unix::fs::OpenOptionsExt};
        let path = dir
            .parent()
            .ok_or_else(|| io::Error::other("missing volume"))?;
        let file = match File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path.join(".rust-panel.lock"))
        {
            Ok(file) if file.metadata()?.is_file() => file,
            Ok(_) => return Err(io::Error::other("invalid panel lock")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        match file.try_lock_shared() {
            Ok(()) => Ok(false),
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(e)) => Err(e),
        }
    }

    // develop initializes its system app under this lease before reconciling
    // instances, recovering manual submissions or serving HTTP. The scheduler
    // lock alone does not protect those startup actions.
    pub(in crate::panel) fn standalone_apps(config: &Path) -> io::Result<Self> {
        fs::create_dir_all(config)?;
        let path = config.join(".apps-state.lock");
        Self::standalone(config, path.clone(), || {
            Self::at(path, 12, Duration::from_secs(3))
        })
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
    // Called only with the database's exclusive Rust timer lock held.
    pub(in crate::panel) fn standalone_scheduler(config: &Path) -> io::Result<Self> {
        Self::standalone(config, config.join("crontab.list.scheduler.lock"), || {
            Self::scheduler(config)
        })
    }

    fn standalone(
        config: &Path,
        path: PathBuf,
        acquire: impl FnOnce() -> io::Result<Self>,
    ) -> io::Result<Self> {
        #[cfg(target_os = "linux")]
        {
            if !fs::symlink_metadata(config)?.is_dir() {
                return Err(io::Error::other("invalid scheduler directory"));
            }
            if let Some(file) = standalone::open(&path)
                && standalone::tagged(&file)
            {
                // Even a stale timestamp cannot displace a live Rust owner.
                file.try_lock().map_err(io::Error::from)?;
                let owner = identity(&file.metadata()?);
                if identity(&fs::symlink_metadata(&path)?) != owner
                    || fs::read_dir(&path)?.next().is_some()
                {
                    return Err(io::Error::other("invalid scheduler lease"));
                }
                file.set_modified(SystemTime::now())?;
                return Self::maintain(path, owner, Some(file));
            }
            // The tag goes on the directory inode only after taking both locks.
            // Node can still rmdir the empty marker after its usual timeout.
            let mut guard = acquire()?;
            if let Some(file) = standalone::open(&guard.path)
                && identity(&file.metadata()?) == guard.owner
                && file.try_lock().is_ok()
                && standalone::mark(&file)
            {
                guard.fence = Some(file);
            }
            guard.check()?;
            Ok(guard)
        }
        #[cfg(not(target_os = "linux"))]
        acquire()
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
        let marker = fs::symlink_metadata(&path)?;
        if !marker.is_dir() {
            return Err(io::Error::other("invalid application lock"));
        }
        let owner = identity(&marker);
        Self::maintain(path, owner, None)
    }

    fn maintain(path: PathBuf, owner: Identity, fence: Option<File>) -> io::Result<Self> {
        let mut guard = Self {
            owner,
            path,
            fence,
            pulse: None,
        };
        // Never follow a swapped marker or block on a non-directory.
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
            .open(&guard.path)?;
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

#[cfg(target_os = "linux")]
mod standalone {
    use std::{
        fs::File,
        os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
        path::Path,
    };

    const NAME: &std::ffi::CStr = c"user.qinglong.scheduler";
    const TAG: &[u8] = b"flock-v1";

    pub(super) fn open(path: &Path) -> Option<File> {
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)
            .ok()?;
        // Limit fast recovery to known local filesystems. A remote filesystem
        // may emulate flock or provide locks local to a single client.
        let mut info = std::mem::MaybeUninit::uninit();
        // SAFETY: the fd stays open and the buffer is read only on success.
        let kind = unsafe {
            if libc::fstatfs(file.as_raw_fd(), info.as_mut_ptr()) != 0 {
                return None;
            }
            info.assume_init().f_type as u32
        };
        // ext*, XFS, btrfs, tmpfs, overlayfs, ZFS.
        matches!(
            kind,
            0xef53 | 0x58465342 | 0x9123683e | 0x01021994 | 0x794c7630 | 0x2fc12fc1
        )
        .then_some(file)
    }

    pub(super) fn mark(file: &File) -> bool {
        // SAFETY: NAME is NUL terminated and TAG is valid for the given length.
        unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                NAME.as_ptr(),
                TAG.as_ptr().cast(),
                TAG.len(),
                libc::XATTR_CREATE,
            ) == 0
        }
    }

    pub(super) fn tagged(file: &File) -> bool {
        let mut buf = [0u8; TAG.len()];
        // SAFETY: the buffer's capacity matches the length passed to the kernel.
        let n = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                NAME.as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        };
        n == TAG.len() as isize && buf == TAG
    }

    #[test]
    fn takeover_requires_the_original_unlocked_marker() -> std::io::Result<()> {
        use super::{Lock, SystemTime, fs, identity};
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("crontab.list.scheduler.lock");
        let node = Lock::scheduler(dir.path())?;
        let Some(old) = open(&path) else {
            return Ok(());
        };
        assert!(!tagged(&old));
        drop(node);
        let live = Lock::standalone_scheduler(dir.path())?;
        let file = open(&path).unwrap();
        if live.fence.is_none() {
            assert!(!tagged(&file));
            return Ok(());
        }
        assert!(tagged(&file));
        file.set_modified(SystemTime::UNIX_EPOCH)?;
        assert!(
            matches!(Lock::standalone_scheduler(dir.path()),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock)
        );
        live.check()?;
        // Model process death: release descriptors without removing this inode.
        let saved = dir.path().join("saved");
        fs::rename(&path, &saved)?;
        fs::create_dir(&path)?;
        assert!(live.check().is_err());
        drop(live);
        assert!(!tagged(&open(&path).unwrap()));
        fs::remove_dir(&path)?;
        std::os::unix::fs::symlink(&saved, &path)?;
        assert!(open(&path).is_none());
        fs::remove_file(&path)?;
        fs::rename(&saved, &path)?;
        fs::write(path.join("unexpected"), [])?;
        assert!(Lock::standalone_scheduler(dir.path()).is_err());
        fs::remove_file(path.join("unexpected"))?;
        let recovered = Lock::standalone_scheduler(dir.path())?;
        assert_eq!(recovered.owner, identity(&file.metadata()?));
        assert!(file.metadata()?.modified()? > SystemTime::UNIX_EPOCH);
        recovered.check()?;
        drop(recovered);
        assert!(!path.exists());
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

#[test]
fn token_helper_uses_the_live_volume_lease() -> io::Result<()> {
    let volume = tempfile::tempdir()?;
    let dir = volume.path().join("config");
    fs::create_dir(&dir)?;
    let owner = File::create(volume.path().join(".rust-panel.lock"))?;
    owner.try_lock()?;
    {
        let outer = Lock::standalone_apps(&dir)?;
        let helper = Lock::acquire(&dir)?;
        outer.check()?;
        helper.check()?;
        assert_eq!(helper.path, dir.join(".rust-apps-state.lock"));
    }
    drop(owner);
    assert_eq!(Lock::acquire(&dir)?.path, dir.join(".apps-state.lock"));
    Ok(())
}

#[test]
fn lease_rejects_link_even_when_it_points_at_the_expected_inode() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let marker = dir.path().join("marker");
    let owner = identity(&fs::metadata(dir.path())?);
    std::os::unix::fs::symlink(dir.path(), &marker)?;
    assert!(Lock::maintain(marker.clone(), owner, None).is_err());
    assert!(marker.is_symlink());
    Ok(())
}
