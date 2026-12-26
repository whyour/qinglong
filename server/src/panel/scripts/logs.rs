//! The script and log browsers share the wire format, but have different
//! blocklists, ordering and access policies.
use super::super::{data::Writer, files, initialization};
use super::{Reply, directory::Browser, failure, forbidden, param, query, required, unknown};
use super::{directory, download, relative};
use crate::panel::account::Input;
use crate::{Database, PanelJson};
use axum::extract::Request;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Extension, Router};
use serde_json::json;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Semaphore;
mod chunk;
mod cron;
pub(in crate::panel) use cron::{routes as cron_logs, subscription_log};

#[derive(Clone)]
struct Logs {
    root: PathBuf,
    readers: Arc<Semaphore>,
    ends: chunk::Ends,
}

pub(super) fn routes(db: &Database) -> Router<Database> {
    let logs = Logs {
        root: db
            .path
            .parent()
            .and_then(Path::parent)
            .unwrap_or(Path::new("."))
            .join("log"),
        readers: Arc::new(Semaphore::new(4)),
        ends: Default::default(),
    };
    let download = post(download_log).route_layer(axum::middleware::from_fn_with_state(
        initialization::Gate::new(db.clone()),
        initialization::gate,
    ));
    let mut router = Router::new();
    for base in ["/api/logs", "/open/logs"] {
        router = router
            .route(base, get(browse).delete(remove))
            .route(&format!("{base}/entries"), get(browse))
            .route(&format!("{base}/entries/check"), post(browse))
            .route(&format!("{base}/detail"), get(browse))
            .route(&format!("{base}/download"), download.clone())
            .route(&format!("{base}/{{file}}"), get(retired_log));
    }
    router.layer(Extension(logs))
}

async fn retired_log(Extension(en): Extension<bool>) -> PanelJson {
    let message = if en {
        "This endpoint has been retired. Use /logs/detail instead."
    } else {
        "接口已下线，请使用 /logs/detail 接口"
    };
    PanelJson(json!({"code":410, "message":message}))
}

fn target(root: &Path, parent: &str, name: &str) -> io::Result<files::Target> {
    let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
    let raw = Path::new(parent).join(name);
    let raw = if raw.is_absolute() {
        raw.strip_prefix(root).map_err(|_| denied())?
    } else {
        &raw
    };
    let relative = relative(raw.to_str().ok_or_else(denied)?).ok_or_else(denied)?;
    let blocked = |p: &Path| p.iter().any(|c| c.eq_ignore_ascii_case(".tmp"));
    if blocked(&relative) {
        return Err(denied());
    }
    let target = files::Target::new(root, parent, name, false).map_err(|_| denied())?;
    if blocked(&target.actual) {
        return Err(denied());
    }
    Ok(target)
}

pub(super) fn file(root: &Path, parent: &str, name: &str) -> io::Result<File> {
    let pin = target(root, parent, name)?.pin(false)?;
    files::regular(&pin.path)
}

async fn download_log(
    Extension(logs): Extension<Logs>,
    Extension(en): Extension<bool>,
    req: Request,
) -> Result<Response, Response> {
    download::send(logs.root, logs.readers, en, req, true).await
}

async fn browse(
    State(db): State<Database>,
    Extension(logs): Extension<Logs>,
    Extension(en): Extension<bool>,
    mut req: Request,
) -> Reply {
    let input = req.extensions_mut().remove::<Input>();
    let uri = req.uri().clone();
    let permit = logs
        .readers
        .try_acquire_owned()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let root = &logs.root;
        if uri.path().ends_with("/entries/check") {
            let body = input.ok_or_else(failure)?;
            return directory::check_for(Browser::Logs, root, &body.0);
        }
        let values = query(&uri);
        if uri.path().ends_with("/entries") {
            return directory::page_for(
                Browser::Logs,
                root,
                &values,
                param(&values, "query", "path")?,
            );
        }
        if !uri.path().ends_with("/detail") {
            return directory::legacy_for(Browser::Logs, root, "", en);
        }
        let parent = param(&values, "query", "path")?;
        let name = required(&values, "query", "file")?;
        let options = chunk::Options::parse(&values)?;
        let handle = match file(root, parent, name) {
            Ok(f) => Some(f),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(_) => return Err(forbidden(en)),
        };
        let log_path = format!("{}/{name}", values["path"].as_str().unwrap_or("undefined"));
        let running: bool = crate::open(&db.path)
            .and_then(|conn| {
                conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM RunningInstances WHERE log_path=?1 AND status=0)",
                    [log_path],
                    |row| row.get(0),
                )
            })
            .map_err(|_| failure())?;
        chunk::read(handle, options, running, &logs.ends)
    })
    .await
    .map_err(|_| failure())?
}

async fn remove(
    State(db): State<Database>,
    Extension(logs): Extension<Logs>,
    Extension(en): Extension<bool>,
    Extension(writer): Extension<Writer>,
    Extension(body): Extension<Input>,
) -> Reply {
    let name = required(&body.0, "body", "filename")?.to_owned();
    let parent = param(&body.0, "body", "path")?.to_owned();
    if body.0.get("type").is_some() {
        required(&body.0, "body", "type")?;
    }
    unknown(&body.0, "body", &["filename", "path", "type"])?;
    let permit = logs
        .readers
        .try_acquire_owned()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let target = target(&logs.root, &parent, &name).map_err(|_| forbidden(en))?;
        if !writer.active(&db.path).map_err(|_| failure())? {
            return Err(super::super::denied("invalid_token"));
        }
        target.remove().map_err(|_| failure())?;
        Ok(PanelJson(json!({"code":200})))
    })
    .await
    .map_err(|_| failure())?
}
