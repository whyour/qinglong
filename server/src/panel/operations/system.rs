//! Administrative endpoints available only on the standalone authenticated listener.
use super::{Result, invalid};
use crate::db::{begin, open_writer};
use crate::panel::account::{
    LoginState, PASSWORD_SLOT, hash_password, reset_sessions, save_account,
};
use crate::panel::account::{Verified, active_account};
use crate::panel::open_read::{RESET, SystemReset};
use crate::panel::operations::config;
use crate::panel::realtime::Hub;
use crate::{Database, PanelJson};
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::{
    sync::{Mutex, OnceLock},
    time::Duration,
};
use tokio::{process::Command, task::JoinHandle};
pub(in crate::panel) mod archive;
mod commands;
use crate::panel::upgrade as release;
pub(crate) mod restore;
mod settings;
pub(super) use settings::restore_sources;
pub(crate) use settings::{default_timezone, restore_host};
mod update;

static EVENTS: OnceLock<Hub> = OnceLock::new();
static CLEANUP: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
pub(crate) fn connect(hub: Hub) {
    let _ = EVENTS.set(hub);
}
const ROOT: &str = "/api/system/";

pub(super) fn handles(path: &str) -> bool {
    matches!(
        path,
        "/api/update/reload" | "/api/update/system" | "/api/update/data" | RESET
    ) || matches!(
        path.strip_prefix(ROOT),
        Some(
            "command-run"
                | "command-stop"
                | "update"
                | "update-status"
                | "update-check"
                | "reload"
                | "auth/reset"
                | "data/export"
                | "data/import"
                | "config/log-remove-frequency"
                | "config/node-mirror"
                | "config/python-mirror"
                | "config/linux-mirror"
                | "config/global-ssh-key"
                | "config/timezone"
        )
    )
}
fn reply(v: Value) -> Response {
    PanelJson(v).into_response()
}
fn fail(en: bool, zh: &str, english: &str) -> Response {
    reply(json!({"code":400,"message":if en{english}else{zh}}))
}
fn bad() -> Response {
    (StatusCode::BAD_REQUEST, PanelJson(invalid())).into_response()
}
fn denied() -> Response {
    crate::panel::denied("invalid_token")
}

#[derive(Clone)]
enum Authority {
    Panel(Verified),
    Reset(SystemReset),
    Local(crate::panel::script_api::Access),
}

impl Authority {
    fn account(&self, db: &Connection) -> rusqlite::Result<Option<Value>> {
        match self {
            Self::Panel(session) => active_account(db, session),
            Self::Local(owner) => {
                if !owner.live() {
                    return Ok(None);
                }
                crate::panel::account::current_record(db, "keyv:authInfo")
            }
            Self::Reset(reset) => {
                let Some(apps) = crate::panel::account::current_record(db, "keyv:apps")? else {
                    return Ok(None);
                };
                if !reset.live(&apps) {
                    return Ok(None);
                }
                crate::panel::account::current_record(db, "keyv:authInfo")
            }
        }
    }
}

#[derive(Clone)]
pub(in crate::panel) struct Admin {
    database: PathBuf,
    pub(in crate::panel) data: PathBuf,
    pub(in crate::panel) root: PathBuf,
    authority: Authority,
    en: bool,
}
impl Admin {
    // Slow subprocesses, hashing and uploads stay outside SQLite transactions.
    fn commit<T>(&self, action: impl FnOnce(&Connection, Value) -> Result<T>) -> Result<Option<T>> {
        let mut db = open_writer(&self.database)?;
        let tx = begin(&mut db)?;
        let Some(user) = self.authority.account(&tx)? else {
            return Ok(None);
        };
        let result = action(&tx, user)?;
        tx.commit()?;
        Ok(Some(result))
    }
    pub(in crate::panel) async fn valid(&self) -> Result<bool> {
        let copy = self.clone();
        tokio::task::spawn_blocking(move || {
            let db = open_writer(&copy.database)?;
            Ok(copy.authority.account(&db)?.is_some())
        })
        .await?
    }
    async fn save(&self, key: &'static str, value: Value) -> Result<Option<Value>> {
        let admin = self.clone();
        tokio::task::spawn_blocking(move||admin.commit(|db,_|{
            let mut info=config(db)?["info"].take();
            info[key]=value;
            db.execute("UPDATE Auths SET info=?1,updatedAt=strftime('%Y-%m-%d %H:%M:%f +00:00','now') WHERE type='systemConfig'",[info.to_string()])?;
            config(db)
        })).await?
    }
}
// This router is mounted exclusively on the owner-only Unix listener.
// It accepts no paths, source URLs, credentials or commands from the client.
pub(in crate::panel) fn maintenance(
    db: Database,
    owner: crate::panel::script_api::Access,
) -> axum::Router {
    use axum::{Router, routing::post};
    let mut router = Router::new();
    for action in ["update", "status", "system", "reload", "data"] {
        let db = db.clone();
        let owner = owner.clone();
        router = router.route(
            &format!("/{action}"),
            post(move || async move {
                if !owner.live() {
                    return denied();
                }
                let Some(dir) = db.path.parent().and_then(Path::parent) else {
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                };
                let admin = Admin {
                    root: std::env::var_os("QL_DIR")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| dir.to_owned()),
                    data: dir.to_owned(),
                    database: db.path.clone(),
                    authority: Authority::Local(owner),
                    en: std::env::var("QL_LANG").as_deref() == Ok("en"),
                };
                let (route, payload) = match action {
                    "status" => ("update-status", json!({})),
                    "update" => ("update", json!({})),
                    "reload" => ("reload", json!({})),
                    kind => ("reload", json!({"type":kind})),
                };
                update::execute(&admin, route, &payload)
                    .await
                    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
            }),
        );
    }
    router
}

pub(super) async fn handle(db: Database, request: Request) -> Response {
    let authority = if let Some(session) = request.extensions().get::<Verified>() {
        Authority::Panel(session.clone())
    } else if request.uri().path() == RESET
        && request.method() == axum::http::Method::PUT
        && let Some(reset) = request.extensions().get::<SystemReset>()
    {
        Authority::Reset(reset.clone())
    } else {
        return denied();
    };
    let Some(dir) = db.path.parent().and_then(Path::parent) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let admin = Admin {
        root: std::env::var_os("QL_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| dir.to_owned()),
        data: dir.to_owned(),
        database: db.path.clone(),
        authority,
        en: request.extensions().get::<bool>() == Some(&true),
    };
    match dispatch(&admin, request).await {
        Ok(response) => response,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
async fn dispatch(admin: &Admin, request: Request) -> Result<Response> {
    if !admin.valid().await? {
        return Ok(denied());
    }
    // Legacy URLs have a fixed target. Never take it from the request body.
    if let Some(alias) = request.uri().path().strip_prefix("/api/update/") {
        let payload = match alias {
            "reload" => json!({}),
            "data" => json!({"type":alias}),
            "system" => {
                let (mut parts, body) = request.into_parts();
                let input = match super::operation_input(&mut parts, body).await {
                    Ok(v) if v.is_object() => v,
                    Ok(_) => return Ok(bad()),
                    Err(response) => return Ok(response),
                };
                let mut payload = json!({"type":"system"});
                if let Some(id) = input.get("downloadId") {
                    payload["downloadId"] = id.clone()
                }
                payload
            }
            _ => return Ok(bad()),
        };
        return update::execute(admin, "reload", &payload).await;
    }
    let route = match request.uri().path() {
        RESET => "auth/reset",
        path => path.strip_prefix(ROOT).ok_or("unexpected system path")?,
    }
    .to_owned();
    if route == "data/import" {
        return archive::import(admin, request).await;
    }
    let login = request.extensions().get::<LoginState>().cloned();
    let (mut parts, body) = request.into_parts();
    let payload = match super::operation_input(&mut parts, body).await {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    if !payload.is_object() {
        return Ok(bad());
    }
    match route.as_str() {
        "auth/reset" => reset(admin, payload, login.ok_or("missing login state")?).await,
        "data/export" => archive::export(admin, &payload).await,
        "command-run" => commands::run(admin, &payload).await,
        "command-stop" => commands::stop(admin, &payload).await,
        key if key.starts_with("config/") => settings::set(admin, &key[7..], &payload).await,
        _ => update::execute(admin, &route, &payload).await,
    }
}
async fn reset(admin: &Admin, mut body: Value, login: LoginState) -> Result<Response> {
    for (key, v) in body.as_object().unwrap() {
        let ok = match key.as_str() {
            "retries" => v.is_number(),
            "twoFactorActivated" => v.is_boolean(),
            "username" | "password" => v.as_str().is_some_and(|s| !s.is_empty() && s.len() <= 4096),
            _ => false,
        };
        if !ok {
            return Ok(bad());
        }
    }
    if body["password"] == "admin" {
        return Ok(fail(
            admin.en,
            "密码不能设置为admin",
            "Password cannot be admin",
        ));
    }
    let revoke = ["username", "password", "twoFactorActivated"]
        .iter()
        .any(|k| body.get(k).is_some());
    let clear =
        body["retries"] == 0 || body.get("username").is_some() || body.get("password").is_some();
    let permit = PASSWORD_SLOT.acquire().await?;
    let owner = admin.clone();
    let applied = tokio::task::spawn_blocking(move || -> Result<bool> {
        let _permit = permit;
        if let Some(pass) = body["password"].as_str() {
            body["password"] = json!(hash_password(pass).ok_or("password hash failed")?);
        }
        // Same lock order as login. A stale writer must not clear the throttle.
        let mut throttle = login
            .throttle
            .lock()
            .map_err(|_| "login throttle unavailable")?;
        let saved = owner
            .commit(|db, mut envelope| {
                for (key, v) in body.as_object().unwrap() {
                    envelope["value"][key] = v.clone();
                }
                if revoke {
                    reset_sessions(&mut envelope["value"]);
                }
                save_account(db, &mut envelope)?;
                Ok(())
            })?
            .is_some();
        if saved && clear {
            throttle.apply(crate::credentials::throttle::Operation::Clear);
        }
        Ok(saved)
    })
    .await??;
    if !applied {
        return Ok(denied());
    }
    Ok(reply(
        json!({"code":200,"message":if admin.en{"Update successful"}else{"更新成功"}}),
    ))
}

pub(crate) fn restore_cleanup(db: &Connection) -> Result<()> {
    let interval = config(db)?["info"]["logRemoveFrequency"].clone();
    schedule(interval);
    Ok(())
}
fn schedule(interval: Value) {
    let mut slot = CLEANUP.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(old) = slot.take() {
        old.abort()
    }
    let Some(days) = interval.as_f64().filter(|n| *n > 0.0) else {
        return;
    };
    let Ok(delay) = Duration::try_from_secs_f64(days * 86400.0) else {
        return;
    };
    if delay < Duration::from_secs(1) {
        return;
    }
    *slot = Some(tokio::spawn(async move {
        loop {
            let _ = Command::new("ql")
                .args(["rmlog", &interval.to_string()])
                .kill_on_drop(true)
                .stdout(std::process::Stdio::null())
                .status()
                .await;
            tokio::time::sleep(delay).await;
        }
    }));
}
