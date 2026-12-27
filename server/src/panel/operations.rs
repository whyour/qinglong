//! Administrative routes. All writes revalidate the live session in the same
//! SQLite transaction as their mutation. Never forward unsupported actions.
use super::{
    Database, PanelJson,
    account::{Verified, active_account},
};
use crate::db::{begin, open_writer};
use crate::panel::initialization;
use axum::{
    Router,
    body::to_bytes,
    extract::{ConnectInfo, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
};
mod catalog;
mod cache;
pub(in crate::panel) use cache::cache_name;
mod catalog_input;
mod dashboard;
pub(crate) mod dependencies;
pub(crate) mod subscriptions;
pub(crate) mod system;
pub(crate) mod system_logs;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
type Query = HashMap<String, String>;
pub(crate) fn matches(path: &str) -> bool {
    crate::bootstrap::enabled()
        && matches!(
            path.trim_start_matches('/').split('/').nth(1),
            Some("system" | "dashboard" | "dependencies" | "subscriptions" | "update")
        )
}
pub(in crate::panel) fn app_scope(path: &str) -> Option<&'static str> {
    match path.strip_prefix("/open/")?.split('/').next()? {
        "system" if matches!(path, "/open/system/config" | "/open/system/config/cron-concurrency") => Some("system"),
        "dependencies" => Some("dependencies"),
        "subscriptions" => Some("subscriptions"),
        "dashboard" => Some("dashboard"),
        _ => None,
    }
}

pub(crate) fn routes(store: Database) -> Router<Database> {
    let mut r = Router::new()
        .route("/api/subscriptions/reconcile", put(handle))
        .route("/api/system", get(handle))
        .route("/open/system", get(handle))
        .route("/api/system/config", get(handle))
        .route("/open/system/config", get(handle))
        .route("/open/system/config/cron-concurrency", put(handle))
        .route("/api/system/client-ip/config", get(handle).put(handle))
        .route("/api/system/client-ip/diagnose", get(handle))
        .route("/api/system/update-status", get(handle))
        .route("/api/system/log", get(handle).delete(handle));
    for path in [
        "system/config/log-remove-frequency",
        "system/config/cron-concurrency",
        "system/config/dependence-proxy",
        "system/config/node-mirror",
        "system/config/python-mirror",
        "system/config/linux-mirror",
        "system/update-check",
        "system/update",
        "system/reload",
        "system/command-run",
        "system/command-stop",
        "system/data/export",
        "system/data/import",
        "system/auth/reset",
        "system/config/timezone",
        "system/config/lang",
        "system/config/panel-title",
        "system/config/global-ssh-key",
        "system/config/dependence-clean",
        "update/reload",
        "update/system",
        "update/data",
    ] {
        let route = match path {
            "system/command-run" | "system/auth/reset" => {
                put(handle).route_layer(axum::middleware::from_fn_with_state(
                    initialization::Gate::new(store.clone()),
                    initialization::gate,
                ))
            }
            "system/data/import" => {
                put(handle).layer(axum::extract::DefaultBodyLimit::max(1024 * 1024 * 1024))
            }
            _ => put(handle),
        };
        if path == "system/auth/reset" {
            // Share the limiter with the panel route.
            r = r.route(crate::panel::open_read::RESET, route.clone());
        }
        r = r.route(&format!("/api/{path}"), route);
    }
    // Keep the same methods on both surfaces. System maintenance stays on
    // the panel router and is never exposed by the application scopes below.
    for prefix in ["/api", "/open"] {
        r = r
            .route(&format!("{prefix}/dashboard/record"), post(handle))
            .route(
                &format!("{prefix}/dependencies"),
                get(handle).post(handle).put(handle).delete(handle),
            )
            .route(&format!("{prefix}/dependencies/{{id}}"), get(handle))
            .route(&format!("{prefix}/dependencies/refresh"), post(handle))
            .route(
                &format!("{prefix}/dependencies/refresh/active"),
                get(handle),
            )
            .route(
                &format!("{prefix}/dependencies/refresh/{{id}}"),
                get(handle),
            )
            .route(&format!("{prefix}/dependencies/force"), delete(handle))
            .route(
                &format!("{prefix}/subscriptions"),
                get(handle).post(handle).put(handle).delete(handle),
            )
            .route(&format!("{prefix}/subscriptions/{{id}}"), get(handle))
            .route(&format!("{prefix}/subscriptions/{{id}}/log"), get(handle))
            .route(&format!("{prefix}/subscriptions/{{id}}/logs"), get(handle));
        for path in [
            "dependencies/reinstall",
            "dependencies/cancel",
            "subscriptions/run",
            "subscriptions/stop",
            "subscriptions/disable",
            "subscriptions/enable",
            "subscriptions/status",
        ] {
            r = r.route(&format!("{prefix}/{path}"), put(handle));
        }
        for key in [
            "overview",
            "schedule-anomalies",
            "successes",
            "failures",
            "trend",
            "top-time",
            "top-count",
            "runtime",
            "labels",
            "system",
        ] {
            r = r.route(&format!("{prefix}/dashboard/{key}"), get(handle));
        }
    }
    r
}
// The public develop error for a missing subscription is a fixed template,
// never the text of an internal failure.
#[derive(Clone)]
pub(crate) struct MissingSubscription;

fn body_error(key: &str, message: &str) -> Value {
    json!({"statusCode":400,"error":"Bad Request","message":"Validation failed",
        "validation":{"body":{"source":"body","keys":[key],"message":message}}})
}

fn unsupported() -> Value {
    json!({"code":501,"message":"Operation unavailable in standalone Rust mode"})
}
fn invalid() -> Value {
    json!({"code":400,"message":"Invalid parameters"})
}
fn success(data: Value) -> Value {
    json!({"code":200,"data":data})
}
struct Call {
    panel_request: bool,
    path: String,
    method: String,
    params: Query,
    body: Value,
    session: Option<Verified>,
    en: bool,
    peer: String,
    forwarded: Vec<String>,
    root: PathBuf,
    data: PathBuf,
}
async fn operation_input(
    parts: &mut axum::http::request::Parts,
    body: axum::body::Body,
) -> std::result::Result<Value, Response> {
    if let Some(super::account::Input(parsed)) = parts.extensions.remove::<super::account::Input>()
    {
        return Ok(parsed);
    }
    // An absent body is valid for commands such as check and reload. A
    // nonempty body of an unknown media type must not become an empty write.
    if to_bytes(body, 0).await.is_err() {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response());
    }
    Ok(json!({}))
}

async fn handle(State(db): State<Database>, request: Request) -> Response {
    if system::handles(request.uri().path()) {
        return system::handle(db, request).await;
    }
    let (mut parts, body) = request.into_parts();
    let method = parts.method.to_string();
    let stats = method == "POST"
        && matches!(
            parts.uri.path(),
            "/api/dashboard/record" | "/open/dashboard/record"
        );
    let app = parts
        .extensions
        .get::<crate::panel::data::Writer>()
        .cloned();
    let scope = app_scope(parts.uri.path());
    let finished = parts
        .headers
        .get("x-ql-finished-at")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let payload = if method == "GET" {
        Value::Null
    } else {
        match operation_input(&mut parts, body).await {
            Ok(value) => value,
            Err(response) => return response,
        }
    };
    let Some(data) = db.path.parent().and_then(Path::parent) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let mut c = Call {
        panel_request: parts.uri.path().starts_with("/api/"),
        data: data.to_owned(),
        root: std::env::var_os("QL_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| data.to_owned()),
        path: parts.uri.path().replacen("/open/", "/api/", 1),
        method,
        params: form_urlencoded::parse(parts.uri.query().unwrap_or_default().as_bytes())
            .into_owned()
            .collect(),
        body: payload,
        session: parts.extensions.get::<Verified>().cloned(),
        en: parts.extensions.get::<bool>() == Some(&true),
        peer: parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|p| p.0.ip().to_string())
            .unwrap_or_default(),
        forwarded: parts
            .headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|s| s.to_str().ok())
            .flat_map(|v| v.split(','))
            .map(crate::panel::normalize_ip)
            .filter(|s| !s.is_empty())
            .collect(),
    };
    let Ok(_permit) = db.slots.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    if c.method == "GET" && c.path == "/api/system/log" {
        return match tokio::task::spawn_blocking(move || {
            system_logs::read(&c, &crate::open(&db.path)?)
        })
        .await
        {
            Ok(Ok(reply)) => reply,
            _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        };
    }
    let subscription_id = c
        .path
        .strip_prefix("/api/subscriptions/")
        .filter(|_| c.method == "GET")
        .and_then(|id| id.parse::<i64>().ok());
    let no_store = c.method == "GET" && (c.path.starts_with("/api/dependencies/refresh/")
        || c.path.starts_with("/api/subscriptions"));
    let result = tokio::task::spawn_blocking(move || -> Result<Value> {
        if c.method == "GET" {
            let mut conn = crate::open(&db.path)?;
            let tx = conn.transaction()?;
            return c.dispatch(&tx);
        }
        let lock = if c.path == "/api/subscriptions" {
            Some(crate::panel::applications::app_lock::Lock::subscription(
                &c.data,
            )?)
        } else {
            None
        };
        let path = db.path.clone();
        let mut db = open_writer(&path)?;
        let tx = begin(&mut db)?;
        // BEGIN IMMEDIATE also holds the attached Keyv database. A credential
        // revoked while waiting for the writer must not authorize this mutation.
        let authorized = match (&c.session, &app) {
            (Some(session), None) => active_account(&tx, session)?.is_some(),
            (None, Some(identity @ crate::panel::data::Writer::App { scope: granted, .. }))
                if scope == Some(*granted) => identity.active(&path)?,
            _ => false,
        };
        if !authorized {
            return Ok(json!({"code":401}));
        }
        if let Err(error) = catalog_input::validate(&c.path, &c.method, &mut c.body) {
            return Ok(error);
        }
        let Some(cleanup) = subscriptions::Cleanup::plan(&tx, &c)? else {
            return Ok(invalid());
        };
        let output = if stats {
            dashboard::record(&tx, &c.body, finished.as_deref())?
        } else {
            c.dispatch(&tx)?
        };
        if output["code"] == 200 {
            if let Some(guard) = lock.as_ref() {
                guard.check()?;
            }
            tx.commit()?;
            if cleanup.finish(&c.data).is_err() {
                return Ok(json!({"code":500,"message":"Subscription change committed but storage cleanup is incomplete"}));
            }
            if c.path == "/api/dependencies/cancel" && !dependencies::wait_cancel(&db, &c.body)? {
                return Ok(
                    json!({"code":503,"message":"Dependency cancellation is still pending"}),
                );
            }
            if c.path == "/api/subscriptions/stop" && !subscriptions::wait_for_stop(&db, &c)? {
                return Ok(json!({"code":503,"message":"Subscription stop is still pending"}));
            }
        }
        Ok(output)
    })
    .await;
    match result {
        Ok(Ok(v)) => {
            if let Some(id) = subscription_id
                && v["code"] == 404
            {
                let selector = json!({"id":id});
                let body =
                    json!({"code":500,"message":format!("Subscription {selector} not found")});
                let mut response =
                    (StatusCode::INTERNAL_SERVER_ERROR, PanelJson(body)).into_response();
                response.extensions_mut().insert(MissingSubscription);
                return response;
            }
            let status = match v["code"].as_u64() {
                Some(501) => StatusCode::NOT_IMPLEMENTED,
                Some(401) => return crate::panel::denied("invalid_token"),
                Some(403) => StatusCode::FORBIDDEN,
                Some(409) => StatusCode::CONFLICT,
                Some(503) => StatusCode::SERVICE_UNAVAILABLE,
                Some(404) => StatusCode::NOT_FOUND,
                None if v["statusCode"] == 400 => StatusCode::BAD_REQUEST,
                Some(400) if stats || v["message"] == "param schedule error" => StatusCode::OK,
                Some(400) => StatusCode::BAD_REQUEST,
                _ => StatusCode::OK,
            };
            let mut response = (status, PanelJson(v)).into_response();
            if no_store && status == StatusCode::OK {
                response.headers_mut().insert(
                    axum::http::header::CACHE_CONTROL,
                    axum::http::HeaderValue::from_static("no-store"),
                );
            }
            response
        }
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
fn config(db: &Connection) -> Result<Value> {
    let mut v = db.query_row(
        "SELECT id,ip,type,info,createdAt,updatedAt FROM Auths WHERE type='systemConfig' LIMIT 1",
        [],
        crate::record,
    )?;
    let info: Value = serde_json::from_str(v["info"].as_str().unwrap_or("{}"))?;
    if !info.is_object() {
        return Err("invalid system configuration".into());
    }
    v["info"] = info;
    Ok(v)
}
fn file(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    let dir = path.parent().ok_or("missing directory")?;
    fs::create_dir_all(dir)?;
    if !fs::symlink_metadata(dir)?.is_dir() {
        return Err("invalid directory".into());
    }
    let mut out = tempfile::NamedTempFile::new_in(dir)?;
    out.write_all(text.as_bytes())?;
    out.as_file().sync_all()?;
    out.persist(path)?;
    Ok(())
}
fn proxy(info: &Value) -> Value {
    let env = std::env::var("QL_TRUST_PROXY").unwrap_or_default();
    let stored = info["trustProxy"].as_str().unwrap_or_default();
    let (value, source) = if !env.trim().is_empty() {
        (env.trim(), "environment")
    } else if !stored.is_empty() {
        (stored, "system")
    } else {
        ("loopback", "default")
    };
    json!({"trustProxy":value,"source":source,"editable":source!="environment"})
}
impl Call {
    fn dispatch(&self, db: &Connection) -> Result<Value> {
        let path = self.path.as_str();
        if let Some(name) = path.strip_prefix("/api/dashboard/") {
            return dashboard::serve(db, self, name);
        }
        if path.starts_with("/api/dependencies") || path.starts_with("/api/subscriptions") {
            return catalog::serve(db, self);
        }
        match path {
            "/api/system" => self.version(db),
            "/api/system/log" => system_logs::clear(&self.data),
            "/api/system/config" => {
                let mut doc = config(db)?;
                // Present a default without persisting it during unrelated saves.
                if doc["info"]["timezone"]
                    .as_str()
                    .unwrap_or_default()
                    .is_empty()
                {
                    doc["info"]["timezone"] = json!(system::default_timezone());
                }
                let limit = doc["info"]["cronConcurrency"].as_i64().unwrap_or(0);
                doc["effectiveCronConcurrency"] = json!(if limit > 0 {
                    limit
                } else {
                    unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }.max(4) as i64
                });
                doc["availableCpus"] = json!(dashboard::cpus());
                Ok(success(doc))
            }
            "/api/system/client-ip/config" if self.method == "GET" => {
                Ok(success(proxy(&config(db)?["info"])))
            }
            "/api/system/client-ip/diagnose" => {
                let mut v = proxy(&config(db)?["info"]);
                let setting = v["trustProxy"].as_str().unwrap_or_default();
                let trust = initialization::Trust::parse(setting).ok_or("invalid proxy")?;
                let mut chain = vec![self.peer.clone()];
                chain.extend(self.forwarded.iter().rev().cloned());
                let selected = chain
                    .iter()
                    .take(chain.len() - 1)
                    .enumerate()
                    .find(|(i, ip)| !trust.permits(ip, *i))
                    .map_or(chain.len() - 1, |(i, _)| i);
                v["remoteAddress"] = json!(self.peer);
                v["forwardedFor"] = json!(self.forwarded);
                v["expressIps"] = Value::Array(
                    chain
                        .iter()
                        .take(selected + 1)
                        .skip(1)
                        .rev()
                        .map(|x| json!(x))
                        .collect(),
                );
                v["clientIp"] = json!(chain[selected]);
                v["hops"]=Value::Array(chain.iter().enumerate().map(|(i,ip)|json!({"ip":ip,"hop":i,"status":if i==selected{"client"}else if i<selected{"trusted"}else{"not_checked"}})).collect());
                Ok(success(v))
            }
            "/api/system/config/dependence-clean" => {
                let (name, kind) = match self.body["type"].as_str() {
                    Some("node") => ("node", 0),
                    Some("python3") => ("python3", 1),
                    _ => return Ok(invalid()),
                };
                let base = self.data.join("dep_cache");
                if base.exists() {
                    if !base.symlink_metadata()?.is_dir() {
                        return Err("invalid cache".into());
                    }
                    let dir = base.join(cache_name(&self.data, name)?);
                    if dir.exists() {
                        if !dir.symlink_metadata()?.is_dir() {
                            return Err("invalid cache type".into());
                        }
                        fs::remove_dir_all(dir)?;
                    }
                }
                db.execute("UPDATE Dependences SET status=2,updatedAt=CURRENT_TIMESTAMP WHERE type=?1 AND status=1",[kind])?;
                Ok(json!({"code":200}))
            }
            "/api/system/client-ip/config"
            | "/api/system/config/lang"
            | "/api/system/config/panel-title"
            | "/api/system/config/cron-concurrency"
            | "/api/system/config/dependence-proxy" => self.save(db),
            _ => Ok(unsupported()),
        }
    }
    fn save(&self, db: &Connection) -> Result<Value> {
        let mut info = config(db)?["info"].take();
        let key = match self.path.rsplit('/').next().unwrap() {
            "config" => "trustProxy",
            "panel-title" => "panelTitle",
            "cron-concurrency" => "cronConcurrency",
            "dependence-proxy" => "dependenceProxy",
            _ => "lang",
        };
        if self.body.as_object().is_none_or(|p| {
            !(matches!(key, "cronConcurrency" | "lang") && p.is_empty())
                && (p.len() != 1 || !p.contains_key(key))
        }) {
            return Ok(invalid());
        }
        let arg = &self.body[key];
        let Some(text) = arg
            .as_str()
            .or(arg.is_null().then_some(""))
            .or((key == "cronConcurrency").then_some(""))
        else {
            return Ok(invalid());
        };
        let val = match key {
            "trustProxy" => {
                if proxy(&info)["editable"] != true
                    || text.is_empty()
                    || text.len() > 500
                    || text.contains(['\n', '\r'])
                    || text.parse::<usize>().is_ok_and(|n| n > 20)
                    || initialization::Trust::parse(text.trim()).is_none()
                {
                    return Ok(invalid());
                }
                json!(if text.trim().is_empty() {
                    "loopback"
                } else {
                    text.trim()
                })
            }
            "lang" => {
                let lang = if text.is_empty() { "zh" } else { text };
                if !matches!(lang, "zh" | "en") {
                    return Ok(invalid());
                }
                file(
                    &self.root.join("shell/preload/lang_env.sh"),
                    &format!("export QL_LANG='{lang}'\n"),
                )?;
                db.execute("INSERT INTO cache.keyv(key,value) VALUES('keyv:lang',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",[json!({"value":lang}).to_string()])?;
                json!(lang)
            }
            "cronConcurrency" => {
                let n = if arg.is_null() {
                    0
                } else {
                    arg.as_i64().or_else(|| text.parse().ok()).unwrap_or(-1)
                };
                if !(0..=2147483647).contains(&n) {
                    return Ok(invalid());
                }
                json!(n)
            }
            "panelTitle" => {
                if text.encode_utf16().count() > 100 {
                    return Ok(invalid());
                }
                json!(text.trim())
            }
            "dependenceProxy" => {
                let path = self.data.join("config/dependence-proxy.sh");
                if text.is_empty() {
                    if path.exists() {
                        fs::remove_file(path)?;
                    }
                } else {
                    let quoted = text.replace('\'', "'\"'\"'");
                    file(
                        &path,
                        &format!("export http_proxy='{quoted}'\nexport https_proxy='{quoted}'"),
                    )?;
                }
                arg.clone()
            }
            _ => return Ok(invalid()),
        };
        info[key] = val.clone();
        db.execute("UPDATE Auths SET info=?1,updatedAt=strftime('%Y-%m-%d %H:%M:%f +00:00','now') WHERE type='systemConfig'",[info.to_string()])?;
        Ok(success(if key == "trustProxy" {
            proxy(&info)
        } else if key == "cronConcurrency" && arg.is_null() {
            self.body.clone()
        } else {
            json!({(key):val})
        }))
    }
    fn version(&self, db: &Connection) -> Result<Value> {
        let raw: String = db.query_row(
            "SELECT info FROM Auths WHERE type='authConfig' LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let doc: Value = serde_json::from_str(&raw)?;
        let version = fs::read_to_string(self.root.join("version.yaml"))?;
        let field = |key: &str| {
            version
                .lines()
                .find_map(|l| l.strip_prefix(key))
                .unwrap_or_default()
                .trim()
                .trim_matches(['\'', '"'])
        };
        let seconds: i64 = db.query_row(
            "SELECT CAST(strftime('%s',?1,'utc') AS INTEGER)",
            [field("publishTime:")],
            |r| r.get(0),
        )?;
        let log = version
            .split_once("changeLog: |")
            .map(|(_, s)| {
                s.trim_start_matches(['\n', '\r'])
                    .lines()
                    .map(|s| s.strip_prefix("  ").unwrap_or(s))
                    .collect::<Vec<_>>()
                    .join("\n")
                    + "\n"
            })
            .unwrap_or_default();
        Ok(success(
            json!({"isInitialized":!initialization::default_account(&doc),"version":field("version:"),"publishTime":seconds,"branch":std::env::var("QL_BRANCH").unwrap_or_else(|_|"master".into()),"changeLog":log,"changeLogLink":field("changeLogLink:")}),
        ))
    }
}
