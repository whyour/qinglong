#[path = "account.rs"]
mod account;
pub(crate) use account::{matching_snapshot, operations, uuid as execution_uuid};
#[path = "panel_data.rs"]
pub(crate) mod data;
#[path = "script_files.rs"]
mod files;
use account::applications;
pub(crate) use account::applications::{maintain_system_token, system_command};
pub(crate) use account::avatar;
#[path = "health.rs"]
mod health;
#[path = "initialization.rs"]
pub(crate) mod initialization;
#[path = "open_read.rs"]
mod open_read;
#[path = "realtime.rs"]
pub(crate) mod realtime;
#[path = "receipts.rs"]
pub(crate) mod receipts;
#[path = "scheduler.rs"]
mod scheduler;
pub(crate) use scheduler::native;
#[path = "script_api.rs"]
pub(crate) mod script_api;
#[path = "scripts.rs"]
pub(crate) mod scripts;
#[path = "task_reads.rs"]
mod task_reads;
use super::{ApiResult, Database, PanelJson, open, record, views};
use axum::{
    Extension, Router,
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use rusqlite::OptionalExtension;
use serde_json::{Map, Value, json};
use std::{
    env,
    error::Error,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
pub(super) use task_reads::list_backlog;

#[derive(Clone)]
struct Sessions {
    pending: Arc<PendingAuth>,
    db: Database,
    key: Arc<DecodingKey>,
    validation: Arc<Validation>,
}

pub(super) fn router(db: Database, native: bool) -> Result<Router, Box<dyn Error>> {
    let secret = env::var("JWT_SECRET")?;
    if secret.is_empty() || secret.contains("-----BEGIN ") {
        return Err("panel mode requires a symmetric JWT_SECRET".into());
    }
    let mut validation = Validation::new(Algorithm::HS384);
    // Match Node's exact numeric-date checks, including no clock tolerance.
    validation.validate_exp = false;
    validation.validate_aud = false;
    validation.required_spec_claims.clear();
    let store = Database {
        path: db.path.with_file_name("keyv.sqlite"),
        slots: db.slots.clone(),
    };
    open(&store.path)?.prepare("SELECT value FROM keyv WHERE key=?1")?;
    let sessions = Sessions {
        pending: Default::default(),
        db: store.clone(),
        key: Arc::new(DecodingKey::from_secret(secret.as_bytes())),
        validation: Arc::new(validation),
    };
    let prefix = if native { "/api" } else { "/panel/v1" };
    let mut routes = Router::new()
        .route(&format!("{prefix}/apps"), get(apps))
        .route(&format!("{prefix}/user"), get(profile))
        .route(&format!("{prefix}/user/ip-blacklist"), get(blacklist))
        .route(&format!("{prefix}/user/notification"), get(notification))
        .route(&format!("{prefix}/crons/views"), get(views));
    if native {
        if env::var("QL_RUST_SCHEDULER").as_deref() == Ok("native") {
            routes = routes.merge(scheduler::native::routes());
        }
        if crate::bootstrap::enabled() {
            routes = routes.merge(operations::routes(store.clone()));
        }
        let login = account::LoginState::create(&secret);
        let token = get(applications::issue).route_layer(middleware::from_fn_with_state(
            initialization::Gate::new(store.clone()),
            initialization::gate,
        ));
        let edits = post(applications::edit)
            .put(applications::edit)
            .delete(applications::edit);
        routes = routes
            .merge(scripts::routes(&db))
            .merge(health::routes(&db))
            .merge(data::routes(&db))
            .route("/api/auth/token", token.clone())
            .route("/open/auth/token", token.clone())
            // Express matches this variant after the exact public whitelist.
            .route("/open/auth/token/", token)
            .route("/api/apps", edits.clone())
            .route("/open/apps", edits.get(apps))
            .route("/api/apps/{id}/reset-secret", put(applications::reset))
            .route("/open/apps/{id}/reset-secret", put(applications::reset))
            .route(
                "/api/user/login",
                post(account::login).route_layer(middleware::from_fn_with_state(
                    initialization::Gate::new(store.clone()),
                    initialization::gate,
                )),
            )
            .route(
                "/api/user/two-factor/login",
                put(account::login).route_layer(middleware::from_fn_with_state(
                    initialization::Gate::new(store.clone()),
                    initialization::gate,
                )),
            )
            .route(
                "/api/user/notification",
                put(account::notifications::configure),
            )
            .route(
                "/api/user/avatar",
                put(avatar::upload).layer(axum::extract::DefaultBodyLimit::max(6 * 1024 * 1024)),
            )
            .route(
                "/api/static/{*name}",
                get(|| async {
                    (
                        StatusCode::NOT_FOUND,
                        PanelJson(json!({"code":404,"message":"Not Found"})),
                    )
                }),
            )
            .route("/api/system/notify", put(account::notifications::send))
            .route("/open/system/notify", put(account::notifications::send))
            .route("/open/crons/views", get(views))
            .route(
                "/open/system/notify-log",
                get(account::notification_history),
            )
            .route("/api/user/login-log", get(account::login_history))
            .route("/api/system/notify-log", get(account::notification_history))
            .route(
                "/api/user/init",
                put(account::initialize).route_layer(middleware::from_fn_with_state(
                    initialization::Gate::new(store.clone()),
                    initialization::gate,
                )),
            )
            .route("/api/user", put(account::rotate))
            .route(
                "/api/user/ip-blacklist",
                put(account::change_blocklist).delete(account::change_blocklist),
            )
            .route("/api/user/logout", post(account::logout))
            .route("/api/user/two-factor/init", get(account::enroll))
            .route("/api/user/two-factor/active", put(account::activate))
            .route("/api/user/two-factor/deactivate", put(account::deactivate))
            .layer(Extension(login));
    } else {
        routes = routes.route(
            "/panel/v1/session",
            get(|| async { StatusCode::NO_CONTENT }),
        );
    }
    let routes = routes.route_layer(middleware::from_fn_with_state(
        sessions.clone(),
        authenticate,
    ));
    let routes = if native {
        let api = routes.layer(middleware::from_fn_with_state(
            Arc::new(tokio::sync::Semaphore::new(1)),
            account::validate_body,
        ));
        realtime::mount(api, sessions)
    } else {
        routes
    };
    Ok(routes.with_state(db))
}

fn platform(headers: &HeaderMap) -> &'static str {
    let ua = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if [
        "windows",
        "win32",
        "win64",
        "wow32",
        "wow64",
        "macintosh",
        "macintel",
        "x11",
    ]
    .iter()
    .any(|s| ua.contains(s))
    {
        return "desktop";
    }
    if [
        "android",
        "adr",
        "ios",
        "iphone",
        "ipad",
        "ipod",
        "iwatch",
        "openharmony",
        "mobile",
    ]
    .iter()
    .any(|s| ua.contains(s))
    {
        "mobile"
    } else {
        "desktop"
    }
}

fn denied(reason: &'static str) -> Response {
    (StatusCode::UNAUTHORIZED, [("x-ql-auth-error", reason)]).into_response()
}

fn live(auth: &Value, token: &str, platform: &str, now: f64) -> bool {
    if auth["token"].as_str() == Some(token) {
        return true;
    }
    match &auth["tokens"][platform] {
        Value::String(value) => value == token,
        Value::Array(tokens) => tokens.iter().any(|t| {
            t["value"].as_str() == Some(token)
                && t.get("expiration")
                    .is_none_or(|v| v.as_f64().is_some_and(|exp| exp > now))
        }),
        _ => false,
    }
}

fn valid_at(claims: &Value, now: f64) -> bool {
    claims["exp"].as_f64().is_some_and(|exp| now.floor() < exp)
        && claims
            .get("nbf")
            .is_none_or(|v| v.as_f64().is_some_and(|nbf| now.floor() >= nbf))
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

// Only an overlapping task-list GET can join, and only before the
// SQLite statement starts. This holds no completed auth record.
type Snapshot = Option<Arc<Value>>;
#[derive(Default)]
struct PendingAuth {
    open: std::sync::Mutex<Option<tokio::sync::watch::Receiver<Snapshot>>>,
}

struct SealAuth(Arc<PendingAuth>);

impl Drop for SealAuth {
    fn drop(&mut self) {
        self.0.open.lock().unwrap().take();
    }
}

enum AuthRead {
    First(SealAuth, tokio::sync::watch::Sender<Snapshot>),
    Joined(tokio::sync::watch::Receiver<Snapshot>),
}

impl PendingAuth {
    fn join(self: &Arc<Self>) -> AuthRead {
        let mut open = self.open.lock().unwrap();
        if let Some(rx) = open.as_ref() {
            return AuthRead::Joined(rx.clone());
        }
        let (tx, rx) = tokio::sync::watch::channel(None);
        *open = Some(rx);
        AuthRead::First(SealAuth(self.clone()), tx)
    }
}

fn read_session(conn: &mut rusqlite::Connection) -> rusqlite::Result<Value> {
    let raw: Option<String> = conn
        .prepare_cached("SELECT value FROM keyv WHERE key=?1")?
        .query_row(["keyv:authInfo"], |row| row.get(0))
        .optional()?;
    raw.map_or(Ok(Value::Null), |raw| {
        serde_json::from_str(&raw).map_err(|err| {
            rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Text,
                Box::new(err),
            )
        })
    })
}

impl Sessions {
    async fn snapshot(&self) -> ApiResult {
        self.db.read(read_session).await
    }

    async fn queued_list_snapshot(&self) -> Result<Arc<Value>, StatusCode> {
        self.pending.queued(&self.db, read_session).await
    }
}

// Each pending group belongs to one key and one router. Never let a
// language lookup join a session read, even if both use the same database.
#[derive(Clone, Default)]
pub(super) struct PendingLocale(Arc<PendingAuth>);

pub(super) fn read_language(conn: &mut rusqlite::Connection) -> rusqlite::Result<Value> {
    let raw: Option<String> = conn
        .prepare_cached("SELECT value FROM keyv WHERE key=?1")?
        .query_row(["keyv:lang"], |row| row.get(0))
        .optional()?;
    Ok(raw
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .unwrap_or(Value::Null))
}

impl PendingLocale {
    pub(super) async fn read(&self, db: &Database) -> Result<Arc<Value>, StatusCode> {
        self.0.queued(db, read_language).await
    }
}

impl PendingAuth {
    async fn queued(
        self: &Arc<Self>,
        db: &Database,
        query: fn(&mut rusqlite::Connection) -> rusqlite::Result<Value>,
    ) -> Result<Arc<Value>, StatusCode> {
        const BUSY: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
        match self.join() {
            AuthRead::Joined(mut rx) => {
                let _ticket = crate::WAITING.try_acquire().map_err(|_| BUSY)?;
                let end = crate::readers::read_deadline();
                tokio::time::timeout_at(end.into(), rx.changed())
                    .await
                    .map_err(|_| BUSY)?
                    .map_err(|_| BUSY)?;
                rx.borrow_and_update().clone().ok_or(BUSY)
            }
            AuthRead::First(seal, tx) => {
                let PanelJson(record) = db
                    .read(move |conn| {
                        // Dropping the closure on cancellation also closes admission.
                        drop(seal);
                        query(conn)
                    })
                    .await?;
                let record = Arc::new(record);
                let _ = tx.send(Some(record.clone()));
                Ok(record)
            }
        }
    }
}

#[cfg(test)]
mod pending_auth_tests {
    use super::*;

    #[tokio::test]
    async fn list_read_seals_before_sql_and_cannot_replay_a_snapshot() {
        let state = Arc::new(PendingAuth::default());
        let AuthRead::First(seal, tx) = state.join() else { panic!() };
        let AuthRead::Joined(mut rx) = state.join() else { panic!() };
        drop(seal);
        let AuthRead::First(next, second) = state.join() else { panic!() };
        let AuthRead::Joined(mut later) = state.join() else { panic!() };
        tx.send(Some(Arc::new(json!(1)))).unwrap();
        rx.changed().await.unwrap();
        assert_eq!(rx.borrow().as_deref(), Some(&json!(1)));
        assert!(!later.has_changed().unwrap());
        drop(next);
        drop(second);
        assert!(later.changed().await.is_err());
        assert!(matches!(state.join(), AuthRead::First(..)));
    }

    #[tokio::test]
    async fn cancelled_list_owner_releases_waiters_without_authorizing_them() {
        let state = Arc::new(PendingAuth::default());
        let owner = state.join();
        let AuthRead::Joined(mut rx) = state.join() else { panic!() };
        drop(owner);
        assert!(rx.changed().await.is_err());
        assert!(matches!(state.join(), AuthRead::First(..)));
    }
}

// Only allowlisted public profile fields leave the authentication layer.
struct Profile(Value);

async fn authenticate(
    State(sessions): State<Sessions>,
    mut request: Request,
    next: Next,
) -> Response {
    // Only the open alias accepts client credentials without a panel session.
    // A supplied Bearer credential must still pass the existing authorization.
    if request.uri().path() == "/open/auth/token"
        && !request
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| s == "Bearer" || s.starts_with("Bearer "))
    {
        return next.run(request).await;
    }
    if request.uri().path().starts_with("/open/") {
        match open_read::authorize(&sessions.db, &mut request).await {
            open_read::Access::Granted => return next.run(request).await,
            open_read::Access::Denied(response) => return response,
            open_read::Access::Session => {}
        }
    }
    let headers = request.headers();
    let header = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let public = initialization::is_credential_request(&request)
        || matches!(
            request.uri().path(),
            "/api/health" | "/api/system" | "/open/system"
        );
    if public {
        // Public credential endpoints skip express-jwt. An explicitly supplied
        // Bearer token still goes through the live-session check.
        let supplied = header.strip_prefix("Bearer ").unwrap_or("");
        if header != "Bearer" && supplied.is_empty() {
            return next.run(request).await;
        }
        if header == "Bearer" {
            return denied("invalid_token");
        }
        let token = supplied
            .replacen("mobile-", "", 1)
            .replacen("desktop-", "", 1);
        if token.is_empty() {
            return next.run(request).await;
        }
        let Ok(value) = format!("Bearer {token}").parse() else {
            return denied("invalid_token");
        };
        request
            .headers_mut()
            .insert(axum::http::header::AUTHORIZATION, value);
    }
    let header = request
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if header.is_empty() {
        return denied("credentials_required");
    }
    let parts: Vec<_> = header.split(' ').collect();
    if parts.len() != 2 {
        return denied("invalid_token");
    }
    if !parts[0].eq_ignore_ascii_case("Bearer") {
        return denied("credentials_bad_scheme");
    }
    let token = parts[1];
    if token.is_empty() {
        return denied("credentials_required");
    }
    let Ok(jwt) = decode::<Value>(token, &sessions.key, &sessions.validation) else {
        return denied("invalid_token");
    };
    if !valid_at(&jwt.claims, now()) {
        return denied("invalid_token");
    }
    if parts[0] != "Bearer" {
        return denied("credentials_required");
    }
    // Node checks the raw JWT first, then getToken removes these legacy markers.
    // A modified payload/signature is no longer a verified session credential.
    if token.contains("mobile-") || token.contains("desktop-") {
        return denied("invalid_token");
    }
    let device = platform(request.headers());
    let list = crate::bootstrap::enabled()
        && request.method() == axum::http::Method::GET
        && request.uri().path() == "/api/crons"
        && request
            .uri()
            .query()
            .is_none_or(|query| query.len() <= 4096);
    let auth_wait = crate::timing::start(crate::timing::Auth);
    // Only combine initial list reads when all slots are occupied. Leave
    // probes, writes, other routes and post-query revocation checks independent.
    let (shared, direct);
    // Once SQLite reports a lock, keep the existing per-reader admission
    // path. A single busy session read must not fail an entire waiting group.
    let result = if list
        && sessions.db.slots.available_permits() == 0
        && crate::readers::CACHE_PRESSURE.observed().is_none()
    {
        shared = sessions.queued_list_snapshot().await;
        shared.as_deref()
    } else {
        direct = if matches!(request.uri().path(), "/api/health" | "/open/health") {
            crate::PROBE_AUTH.scope((), sessions.snapshot()).await
        } else {
            sessions.snapshot().await
        };
        direct.as_ref().map(|PanelJson(value)| value)
    };
    drop(auth_wait);
    let Ok(record) = result else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let auth = &record["value"];
    let instant = now();
    if record["expires"]
        .as_f64()
        .is_some_and(|ms| ms < instant.mul_add(1000., 0.).floor())
        || !valid_at(&jwt.claims, instant)
        || !live(auth, token, device, instant)
    {
        return denied("invalid_token");
    }
    if list {
        let token = token.to_owned();
        return task_reads::list(sessions, token, device, jwt.claims, request, next).await;
    }
    if data::write_scope(&request).is_some() {
        let session = account::Verified {
            token: token.to_owned(),
            device,
            expires: jwt.claims["exp"].as_f64().expect("validated JWT expiry"),
        };
        request
            .extensions_mut()
            .insert(data::Writer::Panel(session));
        return next.run(request).await;
    }
    if matches!(
        request.uri().path(),
        "/api/apps"
            | "/open/apps"
            | "/api/auth/token"
            | "/open/auth/token"
            | "/open/auth/token/"
            | "/api/user/logout"
            | "/api/user/two-factor/deactivate"
            | "/api/user/two-factor/init"
            | "/api/user/two-factor/active"
    ) || operations::matches(request.uri().path())
        || request.uri().path().ends_with("/reset-secret")
        || (matches!(
            request.uri().path(),
            "/api/user" | "/api/user/notification" | "/api/user/avatar"
        ) && request.method() == axum::http::Method::PUT)
        || (request.uri().path() == "/api/user/ip-blacklist"
            && matches!(
                *request.method(),
                axum::http::Method::PUT | axum::http::Method::DELETE
            ))
    {
        let session = account::Verified {
            token: token.to_owned(),
            device,
            expires: jwt.claims["exp"].as_f64().expect("validated JWT expiry"),
        };
        request.extensions_mut().insert(session);
        return next.run(request).await;
    }
    if request.uri().path().ends_with("/session") || public {
        return next.run(request).await;
    }
    if request.uri().path().ends_with("/ip-blacklist") {
        let mut ips = Vec::new();
        if let Some(items) = auth["blockedIps"].as_array() {
            for item in items.iter().filter_map(Value::as_str) {
                let ip = normalize_ip(item.strip_prefix(':').unwrap_or(item));
                if !ip.is_empty() && !ips.contains(&ip) {
                    ips.push(ip);
                }
            }
        }
        request.extensions_mut().insert(BlockedIps(ips));
        return next.run(request).await;
    }
    let mut fields = Map::new();
    for key in ["username", "avatar", "twoFactorActivated"] {
        if let Some(v) = auth.get(key) {
            let value = v
                .as_str()
                .and_then(|s| s.strip_prefix(':'))
                .map_or_else(|| v.clone(), |s| json!(s));
            fields.insert(key.to_owned(), value);
        }
    }
    request
        .extensions_mut()
        .insert(Arc::new(Profile(Value::Object(fields))));
    next.run(request).await
}

async fn profile(Extension(profile): Extension<Arc<Profile>>) -> PanelJson {
    PanelJson(json!({"code":200, "data":profile.0}))
}

fn normalize_ip(value: &str) -> String {
    let lower = value.trim().to_lowercase();
    let ip = lower
        .strip_prefix('[')
        .and_then(|v| v.strip_suffix(']'))
        .unwrap_or(&lower);
    let ip = ip.split('%').next().unwrap_or("");
    ip.strip_prefix("::ffff:").unwrap_or(ip).to_owned()
}

#[derive(Clone)]
struct BlockedIps(Vec<String>);

async fn blacklist(Extension(ips): Extension<BlockedIps>) -> PanelJson {
    PanelJson(json!({"code":200,"data":ips.0}))
}

async fn notification(State(db): State<Database>) -> ApiResult {
    db.read(|conn| {
        let value = conn.query_row(
            "SELECT info FROM Auths WHERE type = 'notification' LIMIT 1",
            [],
            |row| {
                use rusqlite::types::ValueRef;
                let raw = row.get_ref(0)?;
                match raw {
                    ValueRef::Null => Ok(Value::Null),
                    ValueRef::Integer(n) => Ok(json!(n)),
                    ValueRef::Real(n) if n.is_finite() => Ok(json!(n)),
                    ValueRef::Real(_) => Err(rusqlite::Error::InvalidColumnType(
                        0,
                        "info".into(),
                        raw.data_type(),
                    )),
                    ValueRef::Text(bytes) | ValueRef::Blob(bytes) => serde_json::from_slice(bytes)
                        .map_err(|err| {
                            rusqlite::Error::FromSqlConversionFailure(
                                0,
                                raw.data_type(),
                                Box::new(err),
                            )
                        }),
                }
            },
        )?;
        // Sequelize returns already-decoded JSON, and the service applies info || {}.
        let data = if value.is_null()
            || value == false
            || value.as_f64() == Some(0.)
            || value.as_str() == Some("")
        {
            json!({})
        } else {
            value
        };
        Ok(json!({"code":200, "data":data}))
    })
    .await
}

async fn apps(State(db): State<Database>) -> ApiResult {
    db.read(|conn| {
        let mut statement = conn.prepare(
            "SELECT id,name,scopes,client_id,client_secret,tokens,createdAt,updatedAt FROM Apps",
        )?;
        let mut rows = statement.query([])?;
        let mut items = Vec::new();
        while let Some(row) = rows.next()? {
            let mut item = record(row)?;
            if item["name"] != "system" {
                item["tokens"] = json!([]);
                items.push(item);
            }
        }
        Ok(json!({"code":200,"data":items}))
    })
    .await
}
