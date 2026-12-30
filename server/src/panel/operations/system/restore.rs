//! Complete an explicitly requested import before opening any live SQLite handles.
//! Only selected directories move. Every rename is on the data volume. After a
//! crash the remaining entries in next/ identify exactly what is still pending.
use super::{Admin, Result, archive, denied, fail, release, reply, update};
use axum::response::Response;
use serde_json::json;
use std::fs;
use std::path::Path;
use std::time::Duration;
use std::{
    fs::File,
    io,
    os::unix::fs::OpenOptionsExt,
    sync::atomic::{AtomicBool, Ordering},
};
static RESTART: AtomicBool = AtomicBool::new(false);
const PENDING: &str = ".rust-restore-pending";
fn sync(dir: &Path) -> Result<()> {
    File::open(dir)?.sync_all()?;
    Ok(())
}

pub(crate) struct VolumeGuard {
    _apps: crate::panel::applications::app_lock::Lock,
    _volume: File,
}

pub(crate) fn acquire(database: &Path) -> Result<VolumeGuard> {
    let data = database
        .parent()
        .and_then(Path::parent)
        .ok_or("missing volume")?;
    let owner = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(data.join(".rust-panel.lock"))?;
    owner
        .try_lock()
        .map_err(|_| "another standalone panel owns this volume")?;
    #[cfg(target_os = "linux")]
    check_database_idle(database)?;
    activate(data)?;
    // Restore can replace config. Acquire the final inode before bootstrap.
    let apps = crate::panel::applications::app_lock::Lock::standalone_apps(&data.join("config"))?;
    #[cfg(target_os = "linux")]
    check_database_idle(database)?;
    Ok(VolumeGuard {
        _apps: apps,
        _volume: owner,
    })
}
// A pre-Rust Node container holds no lifetime scheduler lock, but keeps its
// SQLite file open. Probe *before* opening SQLite or activating a restore.
// Linux checks conflicting opens across PID namespaces. Release immediately:
// the normal Rust volume and scheduler guards still serialize actual writes.
#[cfg(target_os = "linux")]
fn check_database_idle(database: &Path) -> Result<()> {
    use std::os::fd::AsRawFd;
    let file = match fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(database)
    {
        Ok(file) if file.metadata()?.is_file() => file,
        Ok(_) => return Err("invalid panel database".into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    // No lease is held after this descriptor is dropped.
    if unsafe {
        libc::fcntl(
            file.as_raw_fd(),
            libc::F_SETLEASE,
            libc::F_WRLCK as libc::c_int,
        )
    } < 0
    {
        let e = io::Error::last_os_error();
        if e.kind() == io::ErrorKind::WouldBlock {
            return Err("panel database already open; stop the other panel before takeover".into());
        }
        // Some bind mounts do not support leases. Only an explicit offline
        // takeover can substitute for the kernel check on those mounts.
        if !matches!(
            e.raw_os_error(),
            Some(libc::EINVAL | libc::EOPNOTSUPP | libc::EPERM | libc::EACCES)
        ) || std::env::var("QL_RUST_NODE_TAKEOVER").as_deref() != Ok("offline")
        {
            return Err(format!("cannot verify exclusive panel database access: {e}").into());
        }
    }
    Ok(())
}

fn activate(data: &Path) -> Result<()> {
    let pending = data.join(PENDING);
    if !pending.try_exists()? {
        return Ok(());
    }
    let next = pending.join("next");
    let old = pending.join("previous");
    for path in [&pending, &next, &old] {
        if !path.symlink_metadata()?.is_dir() {
            return Err("unsafe restore directory".into());
        }
    }
    let name = fs::read_to_string(pending.join("backup"))?;
    if !name.starts_with(".rust-previous-")
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-_".contains(&c))
    {
        return Err("invalid backup name".into());
    }
    let backup = data.join(name);
    if backup.try_exists()? {
        return Err("backup already exists".into());
    }
    for folder in archive::ALLOWED {
        let from = next.join(folder);
        if !from.try_exists()? {
            continue;
        }
        let live = data.join(folder);
        let saved = old.join(folder);
        if !from.symlink_metadata()?.is_dir() {
            return Err("invalid restore entry".into());
        }
        if *folder == "db" && !saved.try_exists()? {
            crate::panel::scheduler::prepare_restore(
                &live.join("database.sqlite"),
                &from.join("database.sqlite"),
            )?;
        }
        if live.try_exists()? {
            if !live.symlink_metadata()?.is_dir() {
                return Err("invalid live entry".into());
            }
            // The container entrypoint may recreate a directory after an interrupted rename.
            if saved.try_exists()? {
                let temp = tempfile::tempdir_in(&old)?;
                fs::rename(&live, temp.path().join(folder))?;
                sync(temp.path())?;
                let _ = temp.keep();
            } else {
                fs::rename(&live, saved)?;
            }
            sync(&old)?;
            sync(data)?;
        }
        fs::rename(from, live)?;
        sync(data)?;
        sync(&next)?;
    }
    fs::rename(pending, backup)?;
    sync(data)
}
fn stage(admin: &Admin) -> Result<tempfile::TempDir> {
    let source = archive::scratch(admin)?.join("data");
    if !source.symlink_metadata()?.is_dir() {
        return Err("missing imported volume".into());
    }
    let job = tempfile::Builder::new()
        .prefix(".rust-previous-")
        .tempdir_in(&admin.data)?;
    let next = job.path().join("next");
    fs::create_dir(&next)?;
    let mut selected = Vec::new();
    for folder in archive::ALLOWED {
        let src = source.join(folder);
        if !src.try_exists()? {
            continue;
        }
        archive::snapshot(&src, &next.join(folder))?;
        selected.push(*folder);
    }
    for file in ["db/database.sqlite", "db/keyv.sqlite"] {
        let path = next.join(file);
        if !path.is_file() {
            return Err("missing SQLite file".into());
        }
        let db = crate::open(&path)?;
        db.execute_batch("PRAGMA trusted_schema=OFF;")?;
        if db.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0))? != "ok" {
            return Err("corrupt database".into());
        }
        if file == "db/database.sqlite" {
            db.prepare("SELECT info FROM Auths WHERE type='authConfig'")?;
        }
    }
    // Run the same schema, journal and dual-account checks as a cold start
    // against the staging copy. Keep unselected live folders intact.
    fs::create_dir_all(next.join("config/.rust-scheduler"))?;
    crate::bootstrap::prepare(
        &next.join("db/database.sqlite"),
        crate::bootstrap::Target::Staged,
    )
    .map_err(|e| e.to_string())?;
    for item in fs::read_dir(&next)? {
        let entry = item?;
        if !selected.contains(&entry.file_name().to_str().ok_or("invalid name")?) {
            fs::remove_dir_all(entry.path())?;
        }
    }
    fs::create_dir(job.path().join("previous"))?;
    let mut label = fs::File::create_new(job.path().join("backup"))?;
    use std::io::Write;
    label.write_all(job.path().file_name().unwrap().as_encoded_bytes())?;
    label.sync_all()?;
    sync(&next)?;
    sync(job.path())?;
    Ok(job)
}
pub(super) async fn request(admin: &Admin, data: bool) -> Result<Response> {
    let _lock = archive::IMPORT.lock().await;
    if restarting() || release::busy() || update::DOWNLOAD.try_lock().is_err() {
        return Ok(fail(admin.en, "正在重启", "Restart in progress"));
    }
    if data {
        let copy = admin.clone();
        let Ok(job) = tokio::task::spawn_blocking(move || stage(&copy)).await? else {
            return Ok(fail(admin.en, "数据导入失败", "Data import failed"));
        };
        if !admin.valid().await? {
            return Ok(denied());
        }
        fs::rename(job.path(), admin.data.join(PENDING))?;
        let _ = job.keep();
        sync(&admin.data)?;
    }
    schedule();
    Ok(reply(json!({"code":200})))
}
pub(in crate::panel) fn restarting() -> bool {
    RESTART.load(Ordering::SeqCst)
}
pub(in crate::panel) fn schedule() {
    RESTART.store(true, Ordering::SeqCst);
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(150)).await;
        unsafe {
            libc::raise(libc::SIGTERM);
        }
    });
}

pub(crate) fn restart() -> io::Result<()> {
    use std::os::unix::process::CommandExt;
    if !RESTART.load(Ordering::SeqCst) {
        return Ok(());
    }
    release::switch().map_err(|e| io::Error::other(e.to_string()))?;
    let error = std::process::Command::new(std::env::current_exe()?)
        .env_remove("QL_RUST_TRIAL")
        .env_remove(crate::startup::log::TZ_ELAPSED)
        .args(std::env::args_os().skip(1))
        .exec();
    Err(error)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resume_between_renames() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path();
        let job = data.join(PENDING);
        fs::create_dir_all(job.join("next/config")).unwrap();
        fs::create_dir_all(job.join("previous/config")).unwrap();
        fs::write(job.join("backup"), ".rust-previous-test").unwrap();
        fs::write(job.join("previous/config/value"), "old").unwrap();
        fs::write(job.join("next/config/value"), "new").unwrap();
        fs::create_dir(data.join("config")).unwrap();
        activate(data).unwrap();
        activate(data).unwrap();
        assert_eq!(fs::read(data.join("config/value")).unwrap(), b"new");
        assert_eq!(
            fs::read(data.join(".rust-previous-test/previous/config/value")).unwrap(),
            b"old"
        );
    }
}
