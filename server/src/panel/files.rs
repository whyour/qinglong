//! Pin the checked parents for the whole operation, including lock waits.
//! Saves follow in-tree aliases. Rename and deletion act on the alias itself.
use super::{
    applications::app_lock::Lock,
    scripts::{Directory, relative},
};
use std::{
    fs::{self, File, Metadata, OpenOptions, Permissions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, fchown},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub(super) const CONFIG_SECRETS: &[&str] = &[
    ".apps-state.lock",
    ".rust-apps-state.lock",
    "crontab.list.scheduler.lock",
    ".rust-scheduler",
    "auth.json",
    "config.sh.sample",
    "cookie.sh",
    "crontab.list",
    "dependence-proxy.sh",
    "env.sh",
    "env.js",
    "env.py",
    "token.json",
    "grpc",
    "__pycache__",
];

fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

fn checked(path: &Path, config: bool) -> io::Result<()> {
    if config
        && path
            .iter()
            .any(|p| CONFIG_SECRETS.iter().any(|key| p.eq_ignore_ascii_case(key)))
    {
        return Err(denied());
    }
    Ok(())
}

// Resolve the longest existing prefix, including symlinks. Never treat a
// dangling symlink as a missing component that could be created later.
fn resolve(root: &Path, path: &Path, config: bool) -> io::Result<PathBuf> {
    checked(path, config)?;
    let mut actual = PathBuf::new();
    for component in path.iter() {
        actual.push(component);
        let candidate = root.join(&actual);
        match fs::symlink_metadata(&candidate) {
            Ok(m) if m.is_symlink() => {
                let resolved = candidate.canonicalize().map_err(|_| denied())?;
                actual = resolved
                    .strip_prefix(root)
                    .map_err(|_| denied())?
                    .to_owned();
                checked(&actual, config)?;
            }
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
    }
    Ok(actual)
}

pub(super) fn mkdir(root: &Path, path: &Path) -> io::Result<()> {
    let mut dir = Directory::open(root, Path::new(""))?;
    for part in path.iter() {
        let next = dir.path().join(part);
        match fs::create_dir(&next) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => (),
        }
        dir = Directory::open(&next, Path::new(""))?;
    }
    Ok(())
}

pub(super) struct Target {
    root: PathBuf,
    entry: PathBuf,
    pub(super) actual: PathBuf,
}

impl Target {
    pub(super) fn new(root: &Path, parent: &str, name: &str, config: bool) -> io::Result<Self> {
        // Do not allow a substituted scripts/config root to redefine the boundary.
        if !fs::symlink_metadata(root)?.is_dir() {
            return Err(denied());
        }
        let root = root.canonicalize()?;
        let parent = Path::new(parent);
        let parent = if parent.is_absolute() {
            parent.strip_prefix(&root).map_err(|_| denied())?
        } else {
            parent
        };
        let path = parent.join(name);
        let path = if path.is_absolute() {
            path.strip_prefix(&root).map_err(|_| denied())?
        } else {
            &path
        };
        let path = relative(path.to_str().ok_or_else(denied)?).ok_or_else(denied)?;
        let entry = resolve(&root, path.parent().ok_or_else(denied)?, config)?
            .join(path.file_name().ok_or_else(denied)?);
        let actual = resolve(&root, &entry, config)?;
        if actual.as_os_str().is_empty() {
            return Err(denied());
        }
        Ok(Self {
            root,
            entry,
            actual,
        })
    }

    pub(super) fn create_dir(&self) -> io::Result<()> {
        mkdir(&self.root, &self.actual)
    }

    fn lock_path(&self) -> io::Result<PathBuf> {
        let path = self.root.join(&self.actual);
        let sanitized = path
            .to_str()
            .ok_or_else(denied)?
            .replace(['<', '>', ':', '"', '/', '\\', '|', '?', '*'], "_");
        Ok(std::env::temp_dir().join(format!(
            "{}.ql_lock",
            sanitized.strip_prefix('_').unwrap_or(&sanitized)
        )))
    }

    pub(super) fn pin(&self, create: bool) -> io::Result<Pinned> {
        let parent = self.actual.parent().ok_or_else(denied)?;
        if create {
            mkdir(&self.root, parent)?;
        }
        let dir = Directory::open(&self.root, parent)?;
        let path = dir.path().join(self.actual.file_name().ok_or_else(denied)?);
        Ok(Pinned { _parent: dir, path })
    }

    pub(super) fn link(&self) -> io::Result<Pinned> {
        let parent = Directory::open(&self.root, self.entry.parent().ok_or_else(denied)?)?;
        let path = parent
            .path()
            .join(self.entry.file_name().ok_or_else(denied)?);
        Ok(Pinned {
            _parent: parent,
            path,
        })
    }

    pub(super) fn rename(&self, to: &Self) -> io::Result<()> {
        let source = self.link()?;
        let dest = to.link()?;
        fs::rename(&source.path, &dest.path)
    }

    pub(super) fn remove(&self) -> io::Result<()> {
        let remove = || {
            let pin = self.link()?;
            if fs::symlink_metadata(&pin.path)?.is_dir() {
                fs::remove_dir_all(pin.path)
            } else {
                fs::remove_file(pin.path)
            }
        };
        match remove() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
}

pub(super) struct Pinned {
    _parent: Directory,
    pub(super) path: PathBuf,
}

pub(super) fn lock_all(targets: &[&Target]) -> io::Result<Vec<Lock>> {
    let mut paths = targets
        .iter()
        .map(|t| t.lock_path())
        .collect::<io::Result<Vec<_>>>()?;
    // Sort after sanitizing: multiple spellings can map to the same marker.
    paths.sort();
    paths.dedup();
    paths.into_iter().map(Lock::script).collect()
}

pub(super) fn check(locks: &[Lock]) -> io::Result<()> {
    locks.iter().try_for_each(Lock::check)
}

// A user may also edit through a shell that does not take Node's locks.
// Compare the name's current inode and change time, not only its size.
pub(super) fn unchanged(path: &Path, old: &Metadata) -> bool {
    fs::symlink_metadata(path).is_ok_and(|new| {
        (
            old.dev(),
            old.ino(),
            old.ctime(),
            old.ctime_nsec(),
            old.len(),
        ) == (
            new.dev(),
            new.ino(),
            new.ctime(),
            new.ctime_nsec(),
            new.len(),
        )
    })
}

pub(super) fn regular(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

// Keep the temporary file on the destination filesystem, even if /tmp is
// another mount. Persist uses rename, so partial writes are never visible.
pub(super) fn stage(
    path: &Path,
    mut bytes: impl Read,
    prior: Option<&Metadata>,
    mode: u32,
) -> io::Result<NamedTempFile> {
    let mut temp = NamedTempFile::new_in(path.parent().ok_or_else(denied)?)?;
    io::copy(&mut bytes, &mut temp)?;
    temp.flush()?;
    if let Some(old) = prior {
        let new = temp.as_file().metadata()?;
        if (new.uid(), new.gid()) != (old.uid(), old.gid()) {
            fchown(temp.as_file(), Some(old.uid()), Some(old.gid()))?;
        }
    }
    temp.as_file().set_permissions(Permissions::from_mode(
        prior.map_or(mode, |m| m.mode() & 0o7777),
    ))?;
    temp.as_file().sync_all()?;
    Ok(temp)
}

pub(super) fn publish(
    path: &Path,
    bytes: impl Read,
    prior: Option<&Metadata>,
    mode: u32,
    locks: &[Lock],
) -> io::Result<()> {
    let tmp = stage(path, bytes, prior, mode)?;
    check(locks)?;
    if prior.is_some_and(|old| !unchanged(path, old)) {
        return Err(io::Error::other("script changed before commit"));
    }
    tmp.persist(path)?;
    Ok(())
}
