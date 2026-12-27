use axum::extract::State;
//! Manually run a temporary editor buffer with the existing task wrapper.
//! Never pass client-supplied command text to a shell or signal a caller's PID.
use super::{
    Directory, Extension, Input, PanelJson, Reply, Request, Scripts, failure, forbidden, invalid,
    param, relative, required, unknown,
};
use crate::panel::realtime::Hub;
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::fd::AsRawFd,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    sync::{Semaphore, watch},
};

#[derive(Clone)]
pub(super) struct Jobs {
    executable: Option<PathBuf>,
    slots: Arc<Semaphore>,
    active: Arc<Mutex<HashMap<PathBuf, Running>>>,
}

struct Running {
    pid: u32,
    cancel: watch::Sender<bool>,
}

impl Jobs {
    pub(super) fn new() -> Self {
        let executable = std::env::var_os("QL_EXPERIMENTAL_SCRIPT_TASK")
            .map(PathBuf::from)
            .filter(|file| file.is_absolute());
        let parallel = std::thread::available_parallelism()
            .map_or(4, usize::from)
            .max(4);
        Self {
            executable,
            slots: Arc::new(Semaphore::new(parallel)),
            active: Default::default(),
        }
    }
}

fn swap_path(body: &Value, stop: bool, en: bool) -> Result<PathBuf, Response> {
    let filename = required(body, "body", "filename")?;
    if !stop {
        param(body, "body", "content")?;
    }
    let parent = param(body, "body", "path")?;
    unknown(
        body,
        "body",
        &["filename", "path", if stop { "pid" } else { "content" }],
    )?;
    let name = Path::new(filename);
    let mut file = name
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| forbidden(en))?
        .to_owned();
    file.push_str(".swap");
    if let Some(ext) = name.extension() {
        file.push('.');
        file.push_str(ext.to_str().unwrap());
    }
    let path = relative(parent).ok_or_else(|| forbidden(en))?.join(file);
    // task.sh interprets its arguments again. Only pass ordinary script names.
    if !path.iter().all(|part| {
        let s = part.to_string_lossy();
        !s.starts_with('-')
            && s.chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-'))
    }) {
        return Err(forbidden(en));
    }
    Ok(path)
}

// A pre-existing editor file is never overwritten. Keep the parent open and
// verify the inode on cleanup in case the file was replaced during execution.
struct Swap {
    _directory: Directory,
    _owners: Directory,
    owner: PathBuf,
    path: PathBuf,
    file: fs::File,
}

impl Swap {
    fn create(root: &Path, name: &Path, contents: &str) -> io::Result<Self> {
        let directory = Directory::open(root, name.parent().unwrap())?;
        let path = directory.path().join(name.file_name().unwrap());
        // A hard link outside the editable tree is durable proof of ownership.
        // No glob cleanup or trust in a stale PID. Never unlink an unmarked file.
        let data = if root.ends_with("scripts") { root.parent().unwrap() } else { root };
        let base = data.join(".rust-editor");
        fs::create_dir_all(&base)?;
        let owners = Directory::open(&base, Path::new(""))?;
        let key = ring::digest::digest(&ring::digest::SHA256, name.as_os_str().as_encoded_bytes());
        let owner = owners.path().join(data_encoding::HEXLOWER.encode(key.as_ref()));
        let mut guard = Self::claim(directory, owners, owner, path)?;
        guard.file.write_all(contents.as_bytes())?;
        guard.file.sync_all()?;
        // Publish only a complete script. A crash before this point leaves just
        // the private link; the next attempt reclaims it under the same lock.
        match fs::hard_link(&guard.owner, &guard.path) {
            Ok(()) => (),
            Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                // Separately mounted scripts cannot share an inode with data.
                // Retain exclusive creation and fail closed on an orphan.
                let script = OpenOptions::new().write(true).create_new(true)
                    .custom_flags(libc::O_NOFOLLOW).mode(0o600).open(&guard.path)?;
                script.try_lock().map_err(io::Error::from)?;
                fs::remove_file(&guard.owner)?;
                guard.file = script;
                guard.file.write_all(contents.as_bytes())?;
            }
            Err(e) => return Err(e),
        }
        Ok(guard)
    }

    fn claim(directory: Directory, owners: Directory, owner: PathBuf, path: PathBuf) -> io::Result<Self> {
        let conflict = || io::Error::from(io::ErrorKind::AlreadyExists);
        let file = OpenOptions::new().write(true).create(true).truncate(false)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).mode(0o600).open(&owner)?;
        file.try_lock().map_err(|_| conflict())?;
        let meta = file.metadata()?;
        let linked = |m: &fs::Metadata| (m.dev(), m.ino()) == (meta.dev(), meta.ino());
        if !meta.is_file() || !linked(&owner.symlink_metadata()?) {
            return Err(conflict());
        }
        match path.symlink_metadata() {
            Ok(m) if linked(&m) && meta.nlink() == 2 => fs::remove_file(&path)?,
            Ok(_) => {
                if meta.nlink() == 1 { fs::remove_file(&owner)?; }
                return Err(conflict());
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound && meta.nlink() == 1 => (),
            Err(e) => return Err(e),
            _ => return Err(conflict()),
        }
        file.set_len(0)?;
        Ok(Self { _directory: directory, _owners: owners, owner, path, file })
    }
}
impl Drop for Swap {
    fn drop(&mut self) {
        if let (Ok(old), Ok(current)) = (self.file.metadata(), fs::symlink_metadata(&self.path))
            && old.dev() == current.dev()
            && old.ino() == current.ino()
        {
            let _ = fs::remove_file(&self.path);
        }
        if let (Ok(old), Ok(marker)) = (self.file.metadata(), fs::symlink_metadata(&self.owner))
            && old.dev() == marker.dev() && old.ino() == marker.ino()
        {
            let _ = fs::remove_file(&self.owner);
        }
    }
}

// Preserve partial UTF-8 sequences between reads, like Node's StringDecoder.
fn complete_prefix(bytes: &[u8]) -> usize {
    // A malformed byte earlier in a chunk does not make an incomplete
    // trailing character complete. Inspect only the possible UTF-8 suffix.
    let start = bytes.len().saturating_sub(3);
    for i in start..bytes.len() {
        if bytes[i] >= 0xc2
            && let Err(error) = std::str::from_utf8(&bytes[i..])
            && error.valid_up_to() == 0
            && error.error_len().is_none()
        {
            return i;
        }
    }
    bytes.len()
}

fn publish_chunk(hub: &Hub, bytes: &mut Vec<u8>, eof: bool) {
    let end = if eof {
        bytes.len()
    } else {
        complete_prefix(bytes)
    };
    if end != 0 {
        let text = String::from_utf8_lossy(&bytes[..end]);
        hub.publish(&json!({"type":"manuallyRunScript","message":text}));
        bytes.drain(..end);
    }
}

async fn pipe(mut stream: impl AsyncRead + Unpin, hub: &Hub) {
    let mut buf = vec![0; 8192];
    let mut pending = Vec::new();
    loop {
        let len = match stream.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(len) => len,
        };
        pending.extend_from_slice(&buf[..len]);
        publish_chunk(hub, &mut pending, false);
    }
    publish_chunk(hub, &mut pending, true);
}

struct Group(Option<u32>);
impl Group {
    fn signal(&self, signal: i32) {
        if let Some(pid) = self.0
            && pid > 1
        {
            // SAFETY: this is the unreaped child we just launched in its
            // own group. The request PID is only compared to the registry.
            unsafe {
                libc::killpg(pid as libc::pid_t, signal);
            }
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.signal(libc::SIGKILL);
    }
}

pub(super) async fn run(
    State(scripts): State<Scripts>,
    Extension(hub): Extension<Hub>,
    Extension(en): Extension<bool>,
    mut request: Request,
) -> Reply {
    let Input(mut body) = request
        .extensions_mut()
        .remove::<Input>()
        .ok_or_else(failure)?;
    let name = swap_path(&body, false, en)?;
    let content = match body["content"].take() {
        Value::String(s) => s,
        _ => String::new(),
    };
    let unavailable = || StatusCode::SERVICE_UNAVAILABLE.into_response();
    let executable = scripts.jobs.executable.ok_or_else(unavailable)?;
    // Reject overflow before writing. Do not keep unbounded buffers or
    // start a stale request after a session has been revoked in a queue.
    let slot = scripts
        .jobs
        .slots
        .try_acquire_owned()
        .map_err(|_| unavailable())?;
    let root = scripts.root.clone();
    let filename = name.clone();
    let swap = tokio::task::spawn_blocking(move || Swap::create(&root, &filename, &content))
        .await
        .map_err(|_| failure())?
        .map_err(|e| match e.kind() {
            io::ErrorKind::AlreadyExists => (
                StatusCode::CONFLICT,
                PanelJson(json!({"code":409,"message":"Script already exists"})),
            )
                .into_response(),
            io::ErrorKind::NotADirectory | io::ErrorKind::PermissionDenied => forbidden(en),
            _ => failure(),
        })?;
    let active = scripts.jobs.active;
    let (cancel, mut receiver) = watch::channel(false);
    let mut child = {
        let mut registry = active.lock().unwrap();
        if registry.contains_key(&name) {
            return Err(StatusCode::CONFLICT.into_response());
        }
        let mut command = Command::new(&executable);
        command
            .arg(&name)
            .arg("now")
            .env("real_time", "true")
            .env("QL_DATA_DIR", scripts.root.parent().unwrap())
            .env_remove("JWT_SECRET")
            .env_remove("QL_EXPERIMENTAL_SCRIPT_TASK")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true);
        // Keep the flock while the wrapper survives a panel crash. Only
        // change this descriptor in the forked child, never in other jobs.
        let fd = swap.file.as_raw_fd();
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().map_err(|_| failure())?;
        let pid = child.id().ok_or_else(failure)?;
        registry.insert(name.clone(), Running { pid, cancel });
        child
    };
    let pid = child.id().unwrap();
    let mut group = Group(Some(pid));
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    tokio::spawn(async move {
        let supervise = async {
            tokio::select! {
                biased;
                _ = child.wait() => (),
                _ = receiver.changed() => {
                    group.signal(libc::SIGTERM);
                    // Keep the leader unreaped until the final group signal,
                    // even if it exits before a descendant has stopped.
                    tokio::time::sleep(Duration::from_millis(350)).await;
                    group.signal(libc::SIGKILL);
                    let _ = child.wait().await;
                }
            }
            group.0 = None;
        };
        tokio::join!(supervise, pipe(stdout, &hub), pipe(stderr, &hub));
        drop(swap);
        active.lock().unwrap().remove(&name);
        drop(slot);
        drop(receiver);
    });
    Ok(PanelJson(json!({"code":200,"data":pid})))
}

pub(super) async fn stop(
    State(scripts): State<Scripts>,
    Extension(en): Extension<bool>,
    mut request: Request,
) -> Reply {
    let input = request
        .extensions_mut()
        .remove::<Input>()
        .ok_or_else(failure)?;
    let body = &input.0;
    let name = swap_path(body, true, en)?;
    let pid = match body.get("pid") {
        None => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(v) => Some(
            v.as_u64()
                .or_else(|| v.as_str()?.parse().ok())
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| invalid("body", "pid", "\"pid\" must be a number".into()))?,
        ),
    };
    let cancel = scripts
        .jobs
        .active
        .lock()
        .unwrap()
        .get(&name)
        .filter(|job| pid.is_none_or(|id| id == 0 || id == job.pid))
        .map(|job| job.cancel.clone());
    if let Some(cancel) = cancel {
        cancel.send_replace(true);
        tokio::time::timeout(Duration::from_secs(5), cancel.closed())
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
    }
    Ok(PanelJson(json!({"code":200})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_never_removes_a_replacement() {
        let root = tempfile::tempdir().unwrap();
        let name = Path::new("test.swap.sh");
        let first = Swap::create(root.path(), name, "old").unwrap();
        assert!(Swap::create(root.path(), name, "busy").is_err());
        fs::remove_file(root.path().join(name)).unwrap();
        fs::write(root.path().join(name), "replaced").unwrap();
        drop(first);
        assert_eq!(
            fs::read_to_string(root.path().join(name)).unwrap(),
            "replaced"
        );
    }

    #[test]
    fn only_reclaim_proven_unlocked_editor_files() {
        let root = tempfile::tempdir().unwrap();
        let name = Path::new("aborted.swap.sh");
        let first = Swap::create(root.path(), name, "original").unwrap();
        let child = first.file.try_clone().unwrap();
        // Release the parent's descriptor without running Drop, as on SIGKILL.
        let mut first = first;
        first.file = fs::File::open("/dev/null").unwrap();
        drop(first);
        assert!(Swap::create(root.path(), name, "too early").is_err());
        drop(child);
        let replacement = Swap::create(root.path(), name, "second").unwrap();
        assert_eq!(fs::read(root.path().join(name)).unwrap(), b"second");
        drop(replacement);
        fs::write(root.path().join(name), "unowned").unwrap();
        assert!(Swap::create(root.path(), name, "unsafe").is_err());
        assert_eq!(fs::read(root.path().join(name)).unwrap(), b"unowned");
    }

    #[test]
    fn alias_parent_is_not_followed() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("alias")).unwrap();
        assert!(Swap::create(root.path(), Path::new("alias/file.swap.sh"), "unused").is_err());
        assert!(!outside.path().join("file.swap.sh").exists());
    }

    #[test]
    fn runner_uses_a_relative_task_argument() {
        let sample = json!({"filename":"你好.test.js","path":"jobs/sub"});
        assert_eq!(
            swap_path(&sample, false, false).unwrap(),
            Path::new("jobs/sub/你好.test.swap.js")
        );
        for path in ["../config", "/tmp", "-option", "split words"] {
            assert!(swap_path(&json!({"filename":"job.sh","path":path}), false, false).is_err());
        }
    }

    #[test]
    fn multibyte_characters_can_cross_pipe_reads() {
        let bytes = "a青龙".as_bytes();
        for (len, expected) in [
            (0, 0),
            (1, 1),
            (2, 1),
            (3, 1),
            (4, 4),
            (5, 4),
            (6, 4),
            (7, 7),
        ] {
            assert_eq!(complete_prefix(&bytes[..len]), expected);
        }
        assert_eq!(complete_prefix(&[0xff, 0xe9, 0x9d]), 1);
    }
}
