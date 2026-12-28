//! Script routes on the independent panel. Only the server selects the task
//! executable. Filesystem operations are relative to the panel's scripts root.
mod directory;
mod download;
mod edit;
mod logs;
pub(in crate::panel) use logs::{cron_logs, subscription_log};
#[derive(Clone)]
pub(crate) struct HistoryError;
mod runner;

use super::{Database, PanelJson, account::Input};
use axum::{
    Extension, Router,
    extract::{Request, State},
    http::{Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use serde_json::{Value, json};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read},
    os::unix::{fs::OpenOptionsExt, io::AsRawFd},
    path::{Component, Path, PathBuf},
    sync::Arc,
};
use tokio::sync::Semaphore;

const BLOCKED: [&str; 6] = [
    "node_modules",
    ".git",
    ".pnpm",
    "pnpm-lock.yaml",
    "yarn.lock",
    "package-lock.json",
];

type Failure = Response;
type Reply = Result<PanelJson, Failure>;

pub(crate) fn is_route(path: &str) -> bool {
    ["/api/scripts", "/open/scripts"].iter().any(|base| {
        path.strip_prefix(base)
            .is_some_and(|p| p.is_empty() || p.starts_with('/'))
    })
}

pub(super) fn read_only(method: &Method, path: &str) -> bool {
    matches!(*method, Method::GET | Method::HEAD)
        || (method == Method::POST
            && (path.ends_with("/entries/check") || path.ends_with("/download")))
}

pub(super) fn has_body(method: &Method, path: &str) -> bool {
    is_route(path) && matches!(*method, Method::POST | Method::PUT | Method::DELETE)
}

#[derive(Clone)]
struct Scripts {
    root: PathBuf,
    readers: Arc<Semaphore>,
    jobs: runner::Jobs,
}

pub(super) fn routes(db: &Database) -> Router<Database> {
    let state = Scripts {
        root: db
            .path
            .parent()
            .and_then(Path::parent)
            .unwrap_or(Path::new("."))
            .join("scripts"),
        readers: Arc::new(Semaphore::new(4)),
        jobs: runner::Jobs::new(),
    };
    let download = post(download::serve).route_layer(axum::middleware::from_fn_with_state(
        super::initialization::Gate::new(db.clone()),
        super::initialization::gate,
    ));
    let rename = put(edit::write).route_layer(axum::middleware::from_fn_with_state(
        super::initialization::Gate::new(db.clone()),
        super::initialization::gate,
    ));
    let mut router = Router::new();
    for base in ["/api/scripts", "/open/scripts"] {
        router = router
            .route(
                base,
                get(read)
                    .put(edit::write)
                    .delete(edit::write)
                    .post(edit::write)
                    .layer(axum::extract::DefaultBodyLimit::max(50 * 1024 * 1024)),
            )
            .route(&format!("{base}/rename"), rename.clone())
            .route(&format!("{base}/history"), get(edit::history))
            .route(&format!("{base}/history/detail"), get(edit::history))
            .route(&format!("{base}/history/restore"), put(edit::write))
            .route(&format!("{base}/entries"), get(read))
            .route(&format!("{base}/entries/check"), post(check))
            .route(&format!("{base}/detail"), get(read))
            .route(&format!("{base}/download"), download.clone())
            .route(&format!("{base}/run"), put(runner::run))
            .route(&format!("{base}/stop"), put(runner::stop))
            .route(&format!("{base}/{{file}}"), get(retired));
    }
    // Only the router supplies filesystem roots and launch configuration.
    // Per-request middleware can still set language and authorization extensions.
    router.with_state(state).merge(logs::routes(db))
}

async fn retired(Extension(en): Extension<bool>) -> Response {
    let message = if en {
        "This endpoint has been retired. Use /scripts/detail instead."
    } else {
        "接口已下线，请使用 /scripts/detail 接口"
    };
    PanelJson(json!({"code":410,"message":message})).into_response()
}

fn failure() -> Failure {
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}

fn forbidden(en: bool) -> Failure {
    PanelJson(json!({"code":403,"message":if en {"Access denied"}else{"暂无权限"}})).into_response()
}

pub(super) fn invalid(source: &str, key: &str, message: String) -> Failure {
    let escaped = key
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;");
    (
        StatusCode::BAD_REQUEST,
        PanelJson(json!({
            "statusCode":400,"error":"Bad Request","message":"Validation failed",
            "validation":{(source):{"source":source,"keys":[escaped],"message":message}}
        })),
    )
        .into_response()
}

pub(super) fn required<'a>(body: &'a Value, source: &str, key: &str) -> Result<&'a str, Failure> {
    let reason = match body.get(key) {
        Some(Value::String(s)) if !s.is_empty() => return Ok(s),
        Some(Value::String(_)) => "is not allowed to be empty",
        Some(_) => "must be a string",
        None => "is required",
    };
    Err(invalid(source, key, format!("\"{key}\" {reason}")))
}

pub(super) fn unknown(body: &Value, source: &str, known: &[&str]) -> Result<(), Failure> {
    if let Some(key) = body
        .as_object()
        .and_then(|map| map.keys().find(|k| !known.contains(&k.as_str())))
    {
        return Err(invalid(source, key, format!("\"{key}\" is not allowed")));
    }
    Ok(())
}

// Numeric query parameters are converted before integer validation in Joi.
pub(crate) fn query_integer(raw: &str) -> Option<i64> {
    let n = raw.trim().parse::<f64>().ok()?;
    (n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0).then_some(n as i64)
}

pub(super) fn query(uri: &Uri) -> Value {
    let mut out = json!({});
    for (key, value) in form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()) {
        let key = key.as_ref();
        if out.get(key).is_some() {
            out[key] = Value::Null;
        } else {
            out[key] = Value::String(value.into_owned());
        }
    }
    out
}

pub(super) fn param<'a>(value: &'a Value, source: &str, key: &str) -> Result<&'a str, Failure> {
    match value.get(key) {
        Some(v) => v
            .as_str()
            .ok_or_else(|| invalid(source, key, format!("\"{key}\" must be a string"))),
        None => Ok(""),
    }
}

// Never treat the configured root as a user file, or accept components
// beyond it. A pinned directory descriptor prevents a renamed parent from
// redirecting a later open or unlink through a newly installed symlink.
pub(super) fn relative(text: &str) -> Option<PathBuf> {
    if text.contains('\0') {
        return None;
    }
    let mut path = PathBuf::new();
    for part in Path::new(text).components() {
        match part {
            Component::Normal(part) => path.push(part),
            Component::CurDir => (),
            Component::ParentDir if path.pop() => (),
            _ => return None,
        }
    }
    Some(path)
}

pub(super) struct Directory(File);

impl Directory {
    pub(super) fn open(root: &Path, path: &Path) -> io::Result<Self> {
        let mut opts = OpenOptions::new();
        opts.read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY);
        let mut dir = Self(opts.open(root)?);
        for part in path.components() {
            let Component::Normal(name) = part else {
                return Err(io::ErrorKind::PermissionDenied.into());
            };
            dir = Self(opts.open(dir.path().join(name))?);
        }
        Ok(dir)
    }

    pub(super) fn path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.0.as_raw_fd()))
    }
}

fn open_file(root: &Path, parent: &str, file: &str) -> io::Result<File> {
    let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
    let path = relative(parent)
        .and_then(|dir| relative(file).map(|f| dir.join(f)))
        .ok_or_else(denied)?;
    let name = path.file_name().ok_or_else(denied)?;
    let dir = Directory::open(root, path.parent().unwrap())?;
    let input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(dir.path().join(name))?;
    if !input.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(input)
}

fn detail(root: &Path, parent: &str, file: &str) -> Reply {
    let mut input = match open_file(root, parent, file) {
        Ok(input) => input,
        Err(err) if err.kind() == io::ErrorKind::InvalidInput => return Err(failure()),
        Err(_) => return Ok(PanelJson(json!({"code":200,"data":""}))),
    };
    let mut bytes = Vec::new();
    input.read_to_end(&mut bytes).map_err(|_| failure())?;
    Ok(PanelJson(
        json!({"code":200,"data":String::from_utf8_lossy(&bytes)}),
    ))
}

async fn read(
    State(scripts): State<Scripts>,
    Extension(en): Extension<bool>,
    uri: Uri,
) -> Reply {
    let values = query(&uri);
    let permit = scripts
        .readers
        .try_acquire_owned()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let parent = param(&values, "query", "path")?;
        if uri.path().ends_with("/detail") {
            return detail(&scripts.root, parent, required(&values, "query", "file")?);
        }
        if uri.path().ends_with("/entries") {
            return directory::page(&scripts.root, &values, parent);
        }
        directory::legacy(&scripts.root, parent, en)
    })
    .await
    .map_err(|_| failure())?
}

async fn check(State(scripts): State<Scripts>, mut request: Request) -> Reply {
    let input = request
        .extensions_mut()
        .remove::<Input>()
        .ok_or_else(failure)?;
    let permit = scripts
        .readers
        .try_acquire_owned()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        directory::check(&scripts.root, &input.0)
    })
    .await
    .map_err(|_| failure())?
}
