//! The task API lives only on a private Unix socket. Never merge this router into HTTP.
use super::{Database, account, data, native};
use axum::{
    Extension, Router,
    extract::Request,
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::post,
};
use std::{
    env, fs, io,
    os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::net::UnixListener;

#[derive(Clone)]
pub(super) struct Access {
    socket: PathBuf,
    identity: (u64, u64),
}

impl Access {
    // A request waiting on the scheduler or SQLite must not retain write
    // authority if the listener has since been replaced.
    pub(super) fn live(&self) -> bool {
        fs::symlink_metadata(&self.socket).is_ok_and(|stat| {
            stat.file_type().is_socket()
                && stat.mode() & 0o777 == 0o600
                && stat.uid() == unsafe { libc::geteuid() }
                && (stat.dev(), stat.ino()) == self.identity
        })
    }
}

fn allowed(method: &str, path: &str) -> bool {
    let number = |s: &str| !s.is_empty() && s.bytes().all(|v| v.is_ascii_digit());
    match (method, path) {
        ("GET" | "POST" | "PUT" | "DELETE", "/api/envs" | "/api/crons")
        | ("GET", "/api/crons/detail")
        | (
            "PUT",
            "/api/envs/disable" | "/api/envs/enable" | "/api/envs/name" | "/api/crons/enable"
            | "/api/crons/disable" | "/api/crons/run",
        )
        | ("POST", "/script/notify" | "/script/audit") => true,
        ("GET", p) => p
            .strip_prefix("/api/envs/")
            .or_else(|| p.strip_prefix("/api/crons/"))
            .is_some_and(number),
        ("PUT", p) => p
            .strip_prefix("/api/envs/")
            .and_then(|v| v.strip_suffix("/move"))
            .is_some_and(number),
        _ => false,
    }
}

async fn guard(request: Request, next: Next) -> Response {
    if !allowed(request.method().as_str(), request.uri().path()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(request).await
}

fn hooks(root: &Path, data: &Path) -> io::Result<()> {
    let config = data.join("config");
    let preload = root.join("shell/preload");
    for ext in ["js", "py"] {
        let hook = config.join(format!("task_before.{ext}"));
        match fs::File::create_new(&hook) {
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
        // Refresh only the internal templates, never the user's sendNotify.js or notify.py.
        let source = root.join(format!("sample/notify.{ext}"));
        let target = preload.join(format!("__ql_notify__.{ext}"));
        if source.is_file() {
            let mut tmp = tempfile::NamedTempFile::new_in(&preload)?;
            io::copy(&mut fs::File::open(source)?, tmp.as_file_mut())?;
            tmp.persist(target).map_err(|e| e.error)?;
        }
    }
    Ok(())
}

fn bind(dir: &Path) -> io::Result<(UnixListener, Access)> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    let st = fs::symlink_metadata(dir)?;
    if !st.is_dir() || st.uid() != unsafe { libc::geteuid() } || st.mode() & 0o077 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let socket = dir.join("api.sock");
    if let Ok(old) = fs::symlink_metadata(&socket) {
        if !old.file_type().is_socket() || old.uid() != st.uid() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        match std::os::unix::net::UnixStream::connect(&socket) {
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => fs::remove_file(&socket)?,
            _ => return Err(io::ErrorKind::AddrInUse.into()),
        }
    }
    let listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    let stat = fs::symlink_metadata(&socket)?;
    Ok((
        listener,
        Access {
            socket,
            identity: (stat.dev(), stat.ino()),
        },
    ))
}

pub(crate) fn start(
    db: Database,
    control: native::Control,
) -> Result<
    impl std::future::Future<Output = io::Result<()>> + Send + 'static,
    Box<dyn std::error::Error>,
> {
    let root = PathBuf::from(env::var("QL_DIR")?);
    let base = env::var_os("QL_RUST_BASE").map_or_else(|| root.clone(), PathBuf::from);
    let data = db
        .path
        .parent()
        .and_then(Path::parent)
        .ok_or("invalid panel database")?;
    hooks(&root, data)?;
    let (listener, access) = bind(&base.join(".qlapi"))?;
    // The shell maintenance socket is private to the panel owner. Keep the
    // QLAPI allow-list and the HTTP authentication boundary independent.
    let (local, owner) = bind(&base.join(".ql-maintenance"))?;
    let maintenance = super::operations::system::maintenance(db.clone(), owner);
    let app = Router::new()
        .merge(native::routes())
        .merge(data::routes(&db))
        .route("/script/audit", post(account::notifications::script_log))
        .route("/script/notify", post(account::notifications::script_send))
        .layer(Extension(control))
        .layer(Extension(data::Writer::Script(access)))
        .layer(Extension(env::var("QL_LANG").as_deref() == Ok("en")))
        .layer(middleware::from_fn_with_state(
            Arc::new(tokio::sync::Semaphore::new(1)),
            account::validate_body,
        ))
        .layer(middleware::from_fn(guard))
        .with_state(db);
    Ok(async move {
        tokio::select! {
            result = async { axum::serve(listener, app).await } => result,
            result = async { axum::serve(local, maintenance).await } => result,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deny_unrelated_actions() {
        assert!(allowed("GET", "/api/crons/27"));
        assert!(allowed("PUT", "/api/envs/4/move"));
        for path in [
            "/api/crons/import",
            "/api/crons/../system",
            "/api/crons/%31",
            "/api/configs/files",
            "/open/envs",
            "/api/apps",
            "/api/envs/upload",
        ] {
            assert!(!allowed("GET", path));
            assert!(!allowed("POST", path));
        }
        assert!(!allowed("PUT", "/api/crons/status"));
    }

    #[tokio::test]
    async fn private_socket_rejects_conflicts_and_recovers_stale_names() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("private");
        let (first, permit) = bind(&dir).unwrap();
        assert!(permit.live());
        assert!(bind(&dir).is_err());
        drop(first);
        let (_next, new) = bind(&dir).unwrap();
        assert!(new.live());
        fs::remove_file(&new.socket).unwrap();
        fs::write(&new.socket, "keep").unwrap();
        assert!(!new.live() && bind(&dir).is_err());
        assert_eq!(fs::read(&new.socket).unwrap(), b"keep");
    }

    #[test]
    fn preserve_user_hooks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for dir in ["config", "shell/preload", "sample"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join("sample/notify.js"), "template").unwrap();
        fs::write(root.join("config/task_before.js"), "original").unwrap();
        hooks(root, root).unwrap();
        hooks(root, root).unwrap();
        assert_eq!(
            fs::read(root.join("config/task_before.js")).unwrap(),
            b"original"
        );
        assert!(root.join("config/task_before.py").is_file());
        assert_eq!(
            fs::read(root.join("shell/preload/__ql_notify__.js")).unwrap(),
            b"template"
        );
    }
}
