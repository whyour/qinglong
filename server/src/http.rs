pub(crate) mod binding;
pub(crate) mod frontend;
pub(crate) mod probe;
pub(crate) mod response;
use super::{Database, panel};
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::{Engine, engine::general_purpose::STANDARD_NO_PAD};
use ring::digest::{SHA1_FOR_LEGACY_USE_ONLY, digest};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::{env, error::Error, sync::Arc};

#[derive(Clone)]
struct HttpState {
    preferences: Database,
    database: std::path::PathBuf,
    prefix: String,
    env_js: Arc<str>,
    english_default: bool,
    cors_origins: Arc<[String]>,
}

pub(crate) fn default_english() -> bool {
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|k| env::var(k).ok().filter(|s| !s.is_empty()))
        .unwrap_or_default();
    locale.is_empty()
        || locale == "POSIX"
        || locale.split('.').next() == Some("C")
        || locale.starts_with("en")
}

pub(super) fn router(db: Database) -> Result<Router, Box<dyn Error>> {
    let base = env::var("QlBaseUrl").unwrap_or_default();
    let prefix = if base.trim_matches('/').is_empty() {
        String::new()
    } else {
        format!("/{}", base.trim_matches('/'))
    };
    let mut lines = Vec::new();
    for key in ["QlBaseUrl", "DeployEnv", "QL_DIR"] {
        if let Ok(mut value) = env::var(key) {
            if key == "QlBaseUrl" && !value.is_empty() {
                value = format!("{prefix}/");
            }
            lines.push(format!(
                "window.__ENV__{key}={};",
                serde_json::to_string(&value)?
            ));
        }
    }
    let state = HttpState {
        database: db.path.clone(),
        preferences: Database {
            path: db.path.with_file_name("keyv.sqlite"),
            slots: db.slots.clone(),
        },
        prefix,
        env_js: lines.join("\n").into(),
        english_default: default_english(),
        cors_origins: env::var("CORS_ORIGIN")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
    };
    let env_js = state.env_js.clone();
    let app = panel::router(db)?
        .route(
            "/api/env.js",
            get(move || async move {
                (
                    [(
                        header::CONTENT_TYPE,
                        "application/javascript; charset=utf-8",
                    )],
                    env_js.to_string(),
                )
            }),
        )
        .fallback(|| async {
            (
                StatusCode::NOT_FOUND,
                Json(json!({"code":404,"message":"Not Found"})),
            )
        });
    // Normalize before the inner router selects its handler. Only the native HTTP
    // router is reachable on TCP; session-only IPC and shadow reads stay private.
    Ok(Router::new()
        .fallback_service(app)
        .layer(middleware::from_fn_with_state(state, serve)))
}

fn read_language(conn: &mut rusqlite::Connection, default: bool) -> rusqlite::Result<bool> {
    let raw: Option<String> = conn
        .prepare_cached("SELECT value FROM keyv WHERE key=?1")?
        .query_row(["keyv:lang"], |row| row.get(0))
        .optional()?;
    let lang = raw.and_then(|s| serde_json::from_str::<Value>(&s).ok());
    Ok(match lang.as_ref().and_then(|v| v["value"].as_str()) {
        Some("en") => true,
        Some("zh") => false,
        _ => default,
    })
}

async fn english(state: &HttpState) -> bool {
    let default = state.english_default;
    state
        .preferences
        .read_result(move |conn| read_language(conn, default))
        .await
        .unwrap_or(default)
}

async fn list_language(state: &HttpState) -> Option<bool> {
    let default = state.english_default;
    state
        .preferences
        .read_with_admission(
            move |conn| read_language(conn, default).map(Some),
            crate::db::OnRecovery::Defer(None),
        )
        .await
        .unwrap_or(Some(default))
}

// Express shares these handlers with a panel session under /open.
// Keep all app-authorized operations on their own router. In particular,
// never turn an application credential into an authenticated panel session.
fn panel_alias(route: &str) -> Option<String> {
    let suffix = route.strip_prefix("/open/")?;
    match suffix.split('/').next()? {
        "user" | "update" => {}
        "system" => match suffix.strip_suffix('/').unwrap_or(suffix) {
            "system" | "system/notify" | "system/notify-log" | "system/auth/reset" => return None,
            "system/config" | "system/config/cron-concurrency" => return None,
            path if path.starts_with("system/storage-retention/") => return None,
            _ => {}
        },
        _ => return None,
    }
    Some(format!("/api/{suffix}"))
}

#[cfg(test)]
#[test]
fn panel_alias_keeps_separate_app_authority() {
    for route in [
        "/open/auth/token",
        "/open/apps",
        "/open/crons/import",
        "/open/system",
        "/open/system/notify/",
        "/open/system/notify-log",
        "/open/system/auth/reset/",
        "/open/system/storage-retention/logs",
        "/open/system/config",
        "/open/system/config/cron-concurrency/",
        "/open/userinfo",
        "/api/user",
    ] {
        assert_eq!(panel_alias(route), None, "{route}");
    }
    for path in [
        "user",
        "user/login",
        "user/two-factor/login",
        "system/config/lang",
        "update/data",
    ] {
        assert_eq!(
            panel_alias(&format!("/open/{path}")),
            Some(format!("/api/{path}"))
        );
    }
}

async fn serve(State(state): State<HttpState>, mut request: Request, next: Next) -> Response {
    let head = request.method() == Method::HEAD;
    let retrieval = head || request.method() == Method::GET;
    let condition = request.headers().get(header::IF_NONE_MATCH).cloned();
    let no_cache = request
        .headers()
        .get(header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| {
            s.split(',')
                .any(|v| v.trim().eq_ignore_ascii_case("no-cache"))
        });
    let path = request.uri().path().to_owned();
    // SockJS is mounted only below the configured base. Keep session IDs
    // case-sensitive and never buffer an upgrade or a long-lived response.
    if let Some(suffix) = path.strip_prefix(&state.prefix)
        && (suffix == "/api/ws" || suffix.starts_with("/api/ws/"))
    {
        let target = &request.uri().path_and_query().unwrap().as_str()[state.prefix.len()..];
        let Ok(uri) = target.parse::<Uri>() else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        *request.uri_mut() = uri;
        return next.run(request).await;
    }
    if path == "/api/ws" || path.starts_with("/api/ws/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    if retrieval && crate::bootstrap::enabled() {
        let route = path
            .strip_prefix(&state.prefix)
            .filter(|s| s.starts_with('/'))
            .unwrap_or(&path);
        if !matches!(route.split('/').nth(1),Some(p) if p.eq_ignore_ascii_case("api") || p.eq_ignore_ascii_case("open"))
        {
            return crate::frontend::page(route, request.headers(), head).await;
        }
    }
    let origin = request.headers().get(header::ORIGIN).cloned();
    let preflight = request.method() == Method::OPTIONS;
    let headers = request
        .headers()
        .get(header::ACCESS_CONTROL_REQUEST_HEADERS)
        .cloned();
    let lower = path.to_ascii_lowercase();
    let mut response = if preflight {
        StatusCode::NO_CONTENT.into_response()
    } else if path != lower && (lower.starts_with("/api/") || lower.starts_with("/open/")) {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"code":400, "message":"Invalid path format"})),
        )
            .into_response()
    } else {
        let prefixed = !state.prefix.is_empty()
            && path
                .strip_prefix(&state.prefix)
                .is_some_and(|s| s.starts_with('/'));
        let mut route = if prefixed {
            &path[state.prefix.len()..]
        } else {
            &path
        };
        let alias = panel_alias(route);
        if let Some(canonical) = alias.as_deref() {
            route = canonical;
        }
        if matches!(
            route,
            "/api/apps/"
                | "/open/apps/"
                | "/api/auth/token/"
                | "/api/user/"
                | "/api/crons/views/"
                | "/open/crons/views/"
                | "/open/system/notify-log/"
                | "/api/user/ip-blacklist/"
                | "/api/user/notification/"
                | "/api/user/avatar/"
                | "/api/user/login-log/"
                | "/api/system/notify-log/"
                | "/api/system/notify/"
                | "/api/user/logout/"
                | "/api/user/two-factor/init/"
                | "/api/user/two-factor/active/"
                | "/api/user/two-factor/deactivate/"
        ) || ((route.starts_with("/api/apps/") || route.starts_with("/open/apps/"))
            && route.ends_with("/reset-secret/"))
        {
            route = route.trim_end_matches('/');
        }
        let scripts = panel::scripts::is_route(route);
        let data = panel::data::namespace(route).is_some();
        let crons = matches!(route, "/api/crons" | "/open/crons")
            || route.starts_with("/api/crons/")
            || route.starts_with("/open/crons/");
        if (scripts
            || data
            || crons
            || panel::operations::matches(route)
            || route == "/api/health/"
            || route == "/open/health/")
            && route.ends_with('/')
        {
            route = &route[..route.len() - 1];
        }
        // Static images use file metadata and streaming bodies, not the JSON ETag adapter.
        if retrieval
            && let Some(name) = route.strip_prefix("/api/static/")
            && let Some(image) =
                panel::avatar::read(&state.database, name, request.headers(), head, no_cache).await
        {
            return image;
        }
        if prefixed {
            // The Node base-path rewrite uses getToken's legacy platform normalization.
            let auth = request.headers_mut().remove(header::AUTHORIZATION);
            if let Some(bearer) = auth
                .as_ref()
                .and_then(|h| h.to_str().ok())
                .and_then(|s| s.strip_prefix("Bearer "))
            {
                let token = bearer
                    .replacen("mobile-", "", 1)
                    .replacen("desktop-", "", 1);
                if let Ok(value) = HeaderValue::from_str(&format!("Bearer {token}")) {
                    request.headers_mut().insert(header::AUTHORIZATION, value);
                }
            }
        }
        // These handlers ignore query strings. Preserve them for the inner service.
        let target = match request.uri().query() {
            Some(query) => format!("{route}?{query}"),
            None => route.to_owned(),
        };
        let Ok(uri) = target.parse::<Uri>() else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        *request.uri_mut() = uri;
        // A list can otherwise spend a full queue budget on preferences, then
        // another on authentication, then a third on the query and revocation.
        // Only the side-effect-free panel list is cancellable at this boundary.
        let list = retrieval && route == "/api/crons" && crate::bootstrap::enabled();
        let mut locale = None;
        // Environment reads consume no locale extension. Error translation
        // below still resolves the current language if an error is returned.
        let env_read = retrieval
            && crate::bootstrap::enabled()
            && (route == "/api/envs" || route.starts_with("/api/envs/"));
        // Successful panel list reads do not consume a language extension.
        // When the pool is full avoid queueing a preference lookup in front
        // of mandatory authentication. Keep SQLite's lock probe under actual
        // keyv contention and resolve errors within the same list deadline.
        let defer_locale = list
            && state.preferences.slots.available_permits() == 0
            && crate::readers::CACHE_PRESSURE.observed().is_none();
        let localized = scripts
            || (data && !env_read)
            || crons
            || matches!(
                route,
                "/api/auth/token" | "/open/auth/token" | "/open/auth/token/"
            )
            || (!retrieval && matches!(route, "/api/apps" | "/open/apps"))
            || route.ends_with("/reset-secret")
            || panel::initialization::is_credential_request(&request)
            || super::panel::operations::matches(route)
            || (request.method() == Method::PUT
                && matches!(
                    request.uri().path(),
                    "/api/user"
                        | "/api/user/notification"
                        | "/api/user/avatar"
                        | "/api/system/notify"
                        | "/open/system/notify"
                ))
            || (matches!(*request.method(), Method::PUT | Method::DELETE)
                && request.uri().path() == "/api/user/ip-blacklist");
        // Import uses GET for a write. Preserve HEAD so its non-mutating
        // handler can authorize the probe without invoking crontab.
        if head && !matches!(route, "/api/crons/import" | "/open/crons/import") {
            *request.method_mut() = Method::GET;
        }
        let trace = (crate::timing::enabled()
            && (list || route == "/api/envs" || route.starts_with("/api/envs/")))
        .then(|| Arc::new(crate::timing::Timings::default()));
        let monitored = !matches!(route, "/api/health" | "/open/health");
        let started = monitored.then(std::time::Instant::now);
        let handle = crate::timing::scope(trace.clone(), async {
            let _total = crate::timing::start(crate::timing::Total);
            if localized && !defer_locale {
                if list {
                    locale = list_language(&state).await;
                    if let Some(en) = locale {
                        request.extensions_mut().insert(en);
                    }
                } else {
                    request.extensions_mut().insert(english(&state).await);
                }
            }
            let response = next.run(request).await;
            if list
                && locale.is_none()
                && (response.headers().contains_key("x-ql-auth-error")
                    || response.status() == StatusCode::INTERNAL_SERVER_ERROR)
            {
                locale = Some(english(&state).await);
            }
            response
        });
        let mut res = if list {
            let end = crate::readers::read_deadline();
            let read = crate::readers::LIST_DEADLINE.scope(end, handle);
            tokio::time::timeout_at(end.into(), read)
                .await
                .unwrap_or_else(|_| {
                    (
                        StatusCode::SERVICE_UNAVAILABLE,
                        [(header::RETRY_AFTER, "1")],
                    )
                        .into_response()
                })
        } else {
            handle.await
        };
        if let Some(trace) = trace
            && res.status().is_success()
        {
            trace.attach(res.headers_mut());
        }
        if let Some(reason) = res.headers_mut().remove("x-ql-auth-error") {
            let en = match locale {
                Some(en) => en,
                None => english(&state).await,
            };
            let msg = match (reason.to_str().unwrap_or(""), en) {
                ("credentials_required", true) => "Please login first",
                ("credentials_required", false) => "请先登录",
                ("credentials_bad_scheme", true) => "Access denied",
                ("credentials_bad_scheme", false) => "暂无权限",
                (_, true) => "Token expired",
                (_, false) => "Token 已失效",
            };
            res = (
                StatusCode::UNAUTHORIZED,
                Json(json!({"code":401,"message":msg})),
            )
                .into_response();
        }
        // Only explicitly typed public diagnostics may bypass 500 redaction.
        if res.status() == StatusCode::INTERNAL_SERVER_ERROR
            && res
                .extensions()
                .get::<panel::scripts::HistoryError>()
                .is_none()
            && res
                .extensions()
                .get::<panel::operations::MissingSubscription>()
                .is_none()
        {
            let en = match locale {
                Some(en) => en,
                None => english(&state).await,
            };
            let msg = if en { "Unknown error" } else { "未知错误" };
            res = (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"code":500,"message":msg})),
            )
                .into_response();
        }
        if let Some(started) = started
            && let Some(data) = state.database.parent().and_then(std::path::Path::parent)
        {
            panel::operations::system_logs::request(data, res.status().as_u16(), started.elapsed());
        }
        res
    };
    api_headers(
        response.headers_mut(),
        &state.cors_origins,
        origin,
        preflight,
        headers,
    );
    // Streaming files already carry a metadata-based ETag.
    // ETags need the whole body. A caller must be able to read the task PID
    // and stop a running task before the output stream closes.
    if response.headers().contains_key(header::CONTENT_DISPOSITION)
        || response.headers().contains_key("ql-task-log")
    {
        return response;
    }
    if response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|v| v == "application/json")
    {
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
    }
    let (mut parts, body) = response.into_parts();
    // Only in-memory API projections and generated env.js enter this adapter.
    let Ok(bytes) = to_bytes(body, usize::MAX).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let hash = STANDARD_NO_PAD.encode(digest(&SHA1_FOR_LEGACY_USE_ONLY, &bytes));
    let tag = format!(r#"W/"{:x}-{}""#, bytes.len(), hash);
    parts
        .headers
        .insert(header::ETAG, HeaderValue::from_str(&tag).unwrap());
    let fresh = retrieval
        && parts.status.is_success()
        && !no_cache
        && condition
            .as_ref()
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| {
                s.split(',').any(|v| {
                    let value = v.trim();
                    value == "*" || value.trim_start_matches("W/") == &tag[2..]
                })
            });
    if fresh {
        parts.status = StatusCode::NOT_MODIFIED;
        parts.headers.remove(header::CONTENT_LENGTH);
        parts.headers.remove(header::CONTENT_TYPE);
        return Response::from_parts(parts, Body::empty());
    }
    parts
        .headers
        .insert(header::CONTENT_LENGTH, HeaderValue::from(bytes.len()));
    Response::from_parts(
        parts,
        if head {
            Body::empty()
        } else {
            Body::from(bytes)
        },
    )
}

fn api_headers(
    h: &mut axum::http::HeaderMap,
    allow: &[String],
    origin: Option<HeaderValue>,
    preflight: bool,
    requested: Option<HeaderValue>,
) {
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::X_FRAME_OPTIONS,
        HeaderValue::from_static("SAMEORIGIN"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.append(
        header::VARY,
        HeaderValue::from_static("Origin, Accept-Encoding"),
    );
    h.remove(header::ACCESS_CONTROL_ALLOW_ORIGIN);
    if allow.iter().any(|v| v == "*") || origin.is_none() && allow.is_empty() {
        h.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
    } else if let Some(origin) = origin
        && allow.iter().any(|s| s.as_bytes() == origin.as_bytes())
    {
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    }
    if preflight {
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET,POST,PUT,DELETE,OPTIONS"),
        );
        h.append(
            header::VARY,
            HeaderValue::from_static("Access-Control-Request-Headers"),
        );
        if let Some(value) = requested {
            h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, value);
        }
    }
}

#[test]
fn origin_allowlist_is_exact_and_varies_by_request() {
    use axum::http::HeaderMap;
    let origins = ["https://app.invalid".to_owned()];
    for (domain, ok) in [
        ("https://app.invalid", true),
        ("https://other.invalid", false),
    ] {
        let mut h = HeaderMap::new();
        api_headers(
            &mut h,
            &origins,
            Some(HeaderValue::from_static(domain)),
            true,
            Some(HeaderValue::from_static("authorization")),
        );
        assert_eq!(h.contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN), ok);
        assert_eq!(h[header::ACCESS_CONTROL_ALLOW_HEADERS], "authorization");
        assert!(h.contains_key(header::VARY));
    }
}
