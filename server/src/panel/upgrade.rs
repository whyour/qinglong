//! Switch a standalone installation by exec, never by launching a second scheduler.
//! The original container entrypoint stays runnable. Only a healthy trial can
//! replace the active pointer. A cold start ignores uncommitted candidates.
pub(super) mod status;
use super::operations::system::{Admin, archive, restore};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
use std::{
    env,
    io::{self, Read, Write},
    os::unix::process::CommandExt,
    sync::atomic::{AtomicBool, Ordering},
};
const BIN: &str = "static/build/qinglong-runtime-shadow";
const JOB: &str = ".tmp/panel-upgrade.json";
const SLOTS: &str = ".rust-releases";
static NEXT: OnceLock<Value> = OnceLock::new();
static TRIAL: AtomicBool = AtomicBool::new(false);
static BUSY: AtomicBool = AtomicBool::new(false);

pub(super) fn busy() -> bool {
    BUSY.load(Ordering::SeqCst) || TRIAL.load(Ordering::SeqCst)
}
fn base() -> Result<PathBuf> {
    Ok(PathBuf::from(
        env::var_os("QL_RUST_BASE")
            .or_else(|| env::var_os("QL_DIR"))
            .ok_or("missing panel root")?,
    ))
}
fn slot(base: &Path, job: &Value) -> Result<PathBuf> {
    let id = job["id"].as_str().ok_or("missing release ID")?;
    if id.len() != 36 || !id.bytes().all(|b| b == b'-' || b.is_ascii_hexdigit()) {
        return Err("invalid release ID".into());
    }
    Ok(base.join(SLOTS).join(id))
}
fn active(base: &Path) -> Result<Option<Value>> {
    let path = base.join(SLOTS).join("active.json");
    match fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
fn write(path: &Path, value: &Value) -> Result<()> {
    let parent = path.parent().ok_or("missing parent")?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(value.to_string().as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}
fn terminal(job: &Value, reason: Option<&str>) -> Result<Value> {
    let mut state = job.clone();
    let status = if reason.is_some() {
        "failed"
    } else {
        "completed"
    };
    state["status"] = json!(status);
    state["phase"] = json!(status);
    state["updatedAt"] = json!(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis() as u64
    );
    if let Some(message) = reason {
        state["error"] = json!(message);
    }
    Ok(state)
}
fn finish(root: &Path, job: &Value, reason: Option<&str>) -> Result<Value> {
    let state = terminal(job, reason)?;
    write(&root.join(JOB), &state)?;
    Ok(state)
}
fn digest(path: &Path) -> Result<String> {
    use ring::digest::{Context, SHA256};
    let mut f = fs::File::open(path)?;
    let mut h = Context::new(&SHA256);
    let mut buf = [0; 32768];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(data_encoding::HEXLOWER.encode(h.finish().as_ref()))
}
// Only the immutable running image can be memoized. A candidate on disk
// is verified afresh before every exec, including rollback.
pub(crate) fn running_digest() -> Result<String> {
    static HASH: OnceLock<String> = OnceLock::new();
    if let Some(hash) = HASH.get() {
        return Ok(hash.clone());
    }
    let hash = digest(Path::new("/proc/self/exe"))?;
    let _ = HASH.set(hash.clone());
    Ok(hash)
}

fn verify_running(root: &Path, job: &Value) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let bin = root.join(BIN);
    let active = bin.symlink_metadata()?;
    let running = fs::metadata("/proc/self/exe")?;
    if !active.is_file()
        || bin.canonicalize()? != bin
        || (active.dev(), active.ino()) != (running.dev(), running.ino())
        || running_digest()? != job["backendSha256"]
    {
        return Err("native binary checksum mismatch".into());
    }
    Ok(())
}

fn verify(root: &Path, job: &Value) -> Result<()> {
    let bin = root.join(BIN);
    if !bin.symlink_metadata()?.is_file()
        || bin.canonicalize()? != bin
        || digest(&bin)? != job["backendSha256"]
    {
        return Err("native binary checksum mismatch".into());
    }
    Ok(())
}
mod lock;
mod package;
pub(crate) use package::{download, release_branch, version};

async fn prepare(admin: &Admin, job: &Value) -> Result<()> {
    let (root, data, ticket) = (admin.root.clone(), admin.data.clone(), job.clone());
    tokio::task::spawn_blocking(move || package::prepare(&root, &data, &ticket)).await??;
    let _guard = archive::IMPORT.lock().await;
    if !admin.valid().await? || restore::restarting() {
        return Err("upgrade cancelled".into());
    }
    let mut next = job.clone();
    next["phase"] = json!("restarting");
    next["status"] = json!("restarting");
    let target = slot(&base()?, job)?;
    write(&target.join(JOB), &next)?;
    write(&admin.root.join(JOB), &next)?;
    NEXT.set(next).map_err(|_| "upgrade already armed")?;
    restore::schedule();
    Ok(())
}
pub(super) async fn apply(admin: Admin, download_id: Value) -> Result<Value> {
    let _guard = archive::IMPORT.lock().await;
    if restore::restarting() || TRIAL.load(Ordering::SeqCst) || !admin.valid().await? {
        return Err("upgrade unavailable".into());
    }
    if busy() {
        let job: Value = serde_json::from_slice(&fs::read(admin.root.join(JOB))?)?;
        if job["downloadId"] != download_id {
            return Err("different upgrade already running".into());
        }
        return Ok(job);
    }
    let (root, data) = (admin.root.clone(), admin.data.clone());
    let reply =
        tokio::task::spawn_blocking(move || package::admit(&root, &data, download_id)).await??;
    let job = reply["job"].clone();
    if reply["created"] == true {
        BUSY.store(true, Ordering::SeqCst);
        let ticket = job.clone();
        tokio::spawn(async move {
            if let Err(e) = prepare(&admin, &ticket).await {
                let _ = finish(&admin.root, &ticket, Some(&e.to_string()));
                BUSY.store(false, Ordering::SeqCst);
            }
        });
    }
    Ok(job)
}

fn launch(home: &Path, release: Option<&Value>, trial: bool) -> Result<()> {
    let original = env::var_os("QL_RUST_ORIGINAL")
        .map(PathBuf::from)
        .unwrap_or(env::current_exe()?);
    let (root, bin) = if let Some(job) = release {
        let root = slot(home, job)?;
        verify(&root, job)?;
        let bin = root.join(BIN);
        (root, bin)
    } else {
        (home.to_owned(), original.clone())
    };
    let mut cmd = std::process::Command::new(&bin);
    cmd.args(env::args_os().skip(1))
        .current_dir(&root)
        .env("QL_RUST_BASE", home)
        .env("QL_RUST_ORIGINAL", original)
        .env("QL_RUST_BIN", &bin)
        .env("QL_DIR", &root)
        .env("dir_static", root.join("static"))
        .env("dir_tmp", root.join(".tmp"))
        .env_remove("QL_RUST_TRIAL")
        .env_remove(crate::startup::log::TZ_ELAPSED);
    // Executables from the previous Rust package format require these process
    // settings. They only apply to that verified Rust executable, never PID 1's
    // initial configuration or a user-selectable dispatcher.
    if release.is_some() && root.join("static/build/app.js").is_file() {
        cmd.env("QL_RUST_STARTUP", "1")
            .env("QL_RUST_SCHEDULER", "native")
            .env("QL_RUST_CRON_IDS", "all")
            .env("QL_RUST_DURABLE", "1")
            .env("QL_RUST_CRON_HANDOFF", "standalone")
            .env("QL_SCHEDULER", "node");
    }
    if trial {
        cmd.env("QL_RUST_TRIAL", "1");
    }
    Err(cmd.exec().into())
}
pub(crate) fn switch() -> Result<()> {
    if let Some(job) = NEXT.get() {
        let home = base()?;
        if let Err(e) = launch(&home, Some(job), true) {
            let root = PathBuf::from(env::var("QL_DIR")?);
            finish(&root, job, Some(&e.to_string()))?;
            crate::startup::log::warn("无法启动升级版本，正在回退", "Cannot start the upgrade, rolling back");
            launch(&home, active(&home)?.as_ref(), false)?;
        }
    }
    Ok(())
}
fn active_root(home: &Path) -> Result<PathBuf> {
    active(home)?
        .as_ref()
        .map_or_else(|| Ok(home.to_owned()), |j| slot(home, j))
}
fn interrupted(root: &Path, committed: Option<&Value>) -> Result<()> {
    if let Ok(data) = fs::read(root.join(JOB))
        && let Ok(job) = serde_json::from_slice::<Value>(&data)
        && job["rust"] == true
        && matches!(job["status"].as_str(), Some("running" | "restarting"))
    {
        // The pointer is durable before the job can report completion. Only
        // repair the matching trial after boot has verified the running binary.
        if let Some(done) = committed
            && job["status"] == "restarting"
            && done["status"] == "completed"
            && done["rust"] == true
            && ["id", "sourceCommit", "backendSha256"]
                .iter()
                .all(|k| job[*k].is_string() && job[*k] == done[*k])
        {
            write(&root.join(JOB), done)?;
            crate::startup::log::info("已恢复已激活版本的升级记录", "Recovered the active release record");
        } else {
            finish(
                root,
                &job,
                Some("Native upgrade interrupted before activation"),
            )?;
            crate::startup::log::warn("上次升级在激活前中断，继续使用原版本", "Upgrade interrupted before activation, keeping the previous release");
        }
    }
    Ok(())
}
// Called while holding the standalone volume lock, before opening SQLite.
pub(crate) fn boot() -> Result<()> {
    let home = base()?;
    let root = PathBuf::from(env::var("QL_DIR")?);
    if env::var_os("QL_RUST_TRIAL").is_none() {
        let committed = active(&home)?;
        if let Some(job) = committed.as_ref() {
            let target = slot(&home, job)?;
            if root != target {
                return launch(&home, Some(job), false);
            }
            verify_running(&root, job)?;
        }
        package::recover(&home, &root);
        return interrupted(&root, committed.as_ref());
    }
    TRIAL.store(true, Ordering::SeqCst);
    let job: Value = serde_json::from_slice(&fs::read(root.join(JOB))?)?;
    let version = fs::read_to_string(root.join("version.yaml"))?;
    let version = version
        .trim_start_matches('\u{feff}')
        .lines()
        .find_map(|s| s.strip_prefix("version:"))
        .and_then(|v| v.split_whitespace().next())
        .map(|v| v.trim_matches(['\'', '"']));
    if root != slot(&home, &job)?
        || job["status"] != "restarting"
        || job["rust"] != true
        || job["sourceCommit"].as_str() != option_env!("QL_RUST_SOURCE_COMMIT")
        || version.is_none()
        || version != job["version"].as_str()
        || running_digest()? != job["backendSha256"]
    {
        return Err("trial identity does not match staged build".into());
    }
    Ok(())
}
fn activate(home: &Path, root: &Path, job: &Value) -> Result<Value> {
    if slot(home, job)? != root || job["status"] != "restarting" || job["rust"] != true {
        return Err("invalid activation ticket".into());
    }
    let done = terminal(job, None)?;
    write(&home.join(SLOTS).join("active.json"), &done)?;
    write(&root.join(JOB), &done)?;
    Ok(done)
}

pub(crate) async fn confirm(control: crate::panel::native::Control) -> Result<()> {
    if !TRIAL.load(Ordering::SeqCst) {
        return Ok(());
    }
    if !control.healthy().await {
        return Err("candidate scheduler not ready".into());
    }
    let root = PathBuf::from(env::var("QL_DIR")?);
    let home = base()?;
    let old = active_root(&home)?;
    let job: Value = serde_json::from_slice(&fs::read(root.join(JOB))?)?;
    let done = activate(&home, &root, &job)?;
    // Keep new downloads out until the current slot has the durable state.
    let _ = write(&old.join(JOB), &done);
    TRIAL.store(false, Ordering::SeqCst);
    Ok(())
}
pub(crate) fn rollback(reason: &str) -> Result<()> {
    if TRIAL.load(Ordering::SeqCst) {
        let home = base()?;
        let old = active_root(&home)?;
        // An error after the pointer rename (including directory fsync)
        // must never mark the selected binary failed. Cold boot reconciles it.
        if old == PathBuf::from(env::var("QL_DIR")?) {
            return Ok(());
        }
        if let Ok(raw) = fs::read(old.join(JOB))
            && let Ok(job) = serde_json::from_slice::<Value>(&raw)
        {
            let _ = finish(&old, &job, Some(reason));
        }
        crate::startup::log::warn("升级验证失败，正在回退到原版本", "Upgrade validation failed, rolling back to the previous release");
        launch(&home, active(&home)?.as_ref(), false)?;
    }
    Ok(())
}

#[cfg(test)]
mod activation_tests {
    use super::*;

    #[test]
    fn pointer_precedes_completion_and_cold_boot_repairs_only_its_job() -> Result<()> {
        let home = tempfile::tempdir()?;
        let home = home.path();
        let job = json!({"rust":true,"id":"11111111-1111-1111-1111-111111111111",
            "sourceCommit":"abc","backendSha256":"def","status":"restarting"});
        let root = slot(home, &job)?;
        fs::create_dir_all(root.join(".tmp"))?;
        let state = root.join(JOB);
        let pointer = home.join(SLOTS).join("active.json");
        let read = || -> Result<Value> { Ok(serde_json::from_slice(&fs::read(&state)?)?) };
        write(&state, &job)?;
        fs::create_dir(&pointer)?;
        assert!(activate(home, &root, &job).is_err());
        assert_eq!(read()?, job);
        fs::remove_dir(&pointer)?;
        interrupted(&root, None)?;
        assert_eq!(read()?["status"], "failed");

        write(&state, &job)?;
        let done = terminal(&job, None)?;
        write(&pointer, &done)?;
        interrupted(&root, active(home)?.as_ref())?;
        assert_eq!(read()?, done);
        interrupted(&root, active(home)?.as_ref())?;
        assert_eq!(read()?, done);

        for field in ["id", "sourceCommit", "backendSha256"] {
            let mut other = job.clone();
            other[field] = json!("different");
            write(&state, &other)?;
            interrupted(&root, Some(&done))?;
            assert_eq!(read()?["status"], "failed");
        }
        write(&state, &job)?;
        let result = activate(home, &root, &job)?;
        assert_eq!(active(home)?, Some(result.clone()));
        assert_eq!(read()?, result);
        Ok(())
    }
}
