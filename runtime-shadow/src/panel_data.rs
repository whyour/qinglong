//! Environment variables and configuration on the independent listener.
#[path = "panel_config.rs"]
mod config;
#[path = "environment.rs"]
mod envs;
pub(crate) use envs::publish_startup;
pub(in crate::panel) use envs::{encode_uri, timestamp};
#[path = "retention.rs"]
mod retention;

use super::{
    Database, PanelJson,
    account::Input,
    files, initialization,
    scripts::{Directory, invalid, param, query, required, unknown},
};
use axum::{
    Extension, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{StatusCode, Uri},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

type Reply = Result<PanelJson, Response>;

pub(crate) fn namespace(path: &str) -> Option<&'static str> {
    let sub = path
        .strip_prefix("/api/")
        .or_else(|| path.strip_prefix("/open/"))?;
    match sub.split('/').next()? {
        "envs" => Some("envs"),
        "logs" => Some("logs"),
        "system" if sub.starts_with("system/storage-retention/") => Some("system"),
        "configs" => Some("configs"),
        _ => None,
    }
}

pub(super) fn write_scope(req: &Request) -> Option<&'static str> {
    // The legacy import endpoint mutates the schedule despite its HTTP verb.
    if matches!(req.uri().path(), "/api/crons/import" | "/open/crons/import") {
        return Some("crons");
    }
    if matches!(
        *req.method(),
        axum::http::Method::GET | axum::http::Method::HEAD
    ) {
        return None;
    }
    if matches!(req.uri().path(), "/api/crons" | "/open/crons")
        || req.uri().path().starts_with("/api/crons/")
        || req.uri().path().starts_with("/open/crons/")
    {
        return Some("crons");
    }
    namespace(req.uri().path())
}

#[derive(Clone)]
pub(super) enum Writer {
    Panel(super::account::Verified),
    Script(super::script_api::Access),
    App { token: String, scope: &'static str },
}

// Neither the request's initial snapshot nor a permit obtained before a long
// upload/lock wait is sufficient to publish a change after revocation.
impl Writer {
    pub(in crate::panel) fn active(&self, db: &Path) -> rusqlite::Result<bool> {
        use rusqlite::OptionalExtension;
        let path = db.with_file_name("keyv.sqlite");
        let key = match self {
            Self::Script(access) => return Ok(access.live()),
            Self::Panel(_) => "keyv:authInfo",
            Self::App { .. } => "keyv:apps",
        };
        // Both checks, including the one immediately before commit, read
        // current Keyv data. Never pool a session, result or read transaction.
        let read = |cache: &mut rusqlite::Connection| {
            cache
                .prepare_cached("SELECT value FROM keyv WHERE key=?1")?
                .query_row([key], |r| r.get::<_, String>(0))
                .optional()
        };
        let raw = if crate::bootstrap::enabled() {
            crate::readers::query(&path, read)?
        } else {
            read(&mut crate::open(&path)?)?
        };
        let Some(raw) = raw else { return Ok(false) };
        let envelope: Value =
            serde_json::from_str(&raw).map_err(|_| rusqlite::Error::InvalidQuery)?;
        let now = super::now();
        if envelope["expires"]
            .as_f64()
            .is_some_and(|exp| exp < (now * 1000.).floor())
        {
            return Ok(false);
        }
        let value = &envelope["value"];
        Ok(match self {
            Self::Script(_) => unreachable!("local task authority was checked above"),
            Self::Panel(session) => {
                now.floor() < session.expires
                    && super::live(value, &session.token, session.device, now)
            }
            Self::App { token, scope } => value.as_array().into_iter().flatten().any(|app| {
                (*scope != "system" || app["name"] == "system")
                    && app["scopes"]
                        .as_array()
                        .is_some_and(|s| s.iter().any(|v| v == *scope))
                    && app["tokens"].as_array().is_some_and(|tokens| {
                        tokens.iter().any(|t| {
                            t["value"] == token.as_str()
                                && t["expiration"]
                                    .as_f64()
                                    .is_some_and(|exp| exp >= now.round())
                        })
                    })
            }),
        })
    }
}

fn failure() -> Response {
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}
fn message(status: StatusCode, text: &str) -> Response {
    (
        status,
        PanelJson(json!({"code":status.as_u16(),"message":text})),
    )
        .into_response()
}

fn home() -> PathBuf {
    std::env::var_os("QL_DIR").map_or_else(|| PathBuf::from("/ql"), PathBuf::from)
}

pub(super) fn routes(db: &Database) -> Router<Database> {
    let limit = || {
        middleware::from_fn_with_state(initialization::Gate::new(db.clone()), initialization::gate)
    };
    let files = get(config::files).route_layer(limit());
    let save = post(config::save).route_layer(limit());
    let mut router = Router::new();
    for prefix in ["/api", "/open"] {
        let configs = format!("{prefix}/configs");
        let envs = format!("{prefix}/envs");
        router = router
            .route(&format!("{configs}/samples"), get(config::samples))
            .route(&format!("{configs}/files"), files.clone())
            .route(&format!("{configs}/detail"), get(config::detail))
            .route(&format!("{configs}/save"), save.clone())
            .route(&format!("{configs}/{{file}}"), get(config::retired))
            .route(
                &envs,
                get(envs::read)
                    .post(envs::write)
                    .put(envs::write)
                    .delete(envs::write),
            )
            .route(&format!("{envs}/{{id}}"), get(envs::read))
            .route(&format!("{envs}/{{id}}/move"), put(envs::write))
            .route(
                &format!("{envs}/labels"),
                post(envs::write).delete(envs::write),
            )
            .route(
                &format!("{envs}/upload"),
                post(envs::upload).layer(DefaultBodyLimit::max(6 * 1024 * 1024)),
            );
        for path in ["disable", "enable", "name", "pin", "unpin"] {
            router = router.route(&format!("{envs}/{path}"), put(envs::write));
        }
    }
    router.merge(retention::routes())
}
