//! Only attached to explicit open handlers. An app credential is never
//! published as a panel session, even if the same handler serves both paths.
use super::{Database, PanelJson, denied};
use axum::{
    extract::Request,
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use rusqlite::OptionalExtension;
use serde_json::json;
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) const RESET: &str = "/open/system/auth/reset";

// A capability for shell/api.sh only. The caller must check it again using
// the live app record inside the transaction that changes credentials.
#[derive(Clone)]
pub(super) struct SystemReset(String);

impl SystemReset {
    pub(super) fn live(&self, apps: &serde_json::Value) -> bool {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        apps["value"].as_array().into_iter().flatten().any(|app| {
            app["name"] == "system"
                && app["scopes"]
                    .as_array()
                    .is_some_and(|s| s.iter().any(|v| v == "system"))
                && app["tokens"].as_array().is_some_and(|tokens| {
                    tokens.iter().any(|t| {
                        t["value"] == self.0.as_str()
                            && t["expiration"]
                                .as_f64()
                                .is_some_and(|exp| exp >= now.as_secs_f64().round())
                    })
                })
        })
    }
}

#[cfg(test)]
#[test]
fn reset_requires_an_unexpired_builtin_system_token() {
    let auth = SystemReset("fixture".to_owned());
    let mut apps = json!({"value":[{"name":"system","scopes":["system"],
        "tokens":[{"value":"fixture","expiration":9999999999u64}]}]});
    assert!(auth.live(&apps));
    apps["value"][0]["name"] = json!("custom");
    assert!(!auth.live(&apps));
    apps["value"][0]["name"] = json!("system");
    apps["value"][0]["scopes"] = json!(["crons"]);
    assert!(!auth.live(&apps));
    apps["value"][0]["scopes"] = json!(["system"]);
    apps["value"][0]["tokens"][0]["expiration"] = json!(1);
    assert!(!auth.live(&apps));
    apps["value"][0]["tokens"] = json!([]);
    assert!(!auth.live(&apps));
}

pub(super) enum Access {
    Granted,
    Session,
    Denied(Response),
}

pub(super) async fn authorize(db: &Database, request: &mut Request) -> Access {
    let Some(token) = request
        .headers()
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
    else {
        return Access::Denied(denied("credentials_required"));
    };
    let token = token.replacen("mobile-", "", 1).replacen("desktop-", "", 1);
    if token.is_empty() {
        return Access::Denied(denied("credentials_required"));
    }
    let Ok(PanelJson(envelope)) = db
        .read(|conn| {
            let raw: Option<String> = conn
                .query_row("SELECT value FROM keyv WHERE key='keyv:apps'", [], |r| {
                    r.get(0)
                })
                .optional()?;
            match raw {
                Some(s) => serde_json::from_str(&s).map_err(|_| rusqlite::Error::InvalidQuery),
                None => Ok(json!(null)),
            }
        })
        .await
    else {
        return Access::Denied(StatusCode::SERVICE_UNAVAILABLE.into_response());
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    if !envelope["expires"]
        .as_f64()
        .is_some_and(|v| v < now.as_millis() as f64)
    {
        for app in envelope["value"].as_array().into_iter().flatten() {
            let Some(credential) = app["tokens"]
                .as_array()
                .and_then(|list| list.iter().find(|v| v["value"] == token))
            else {
                continue;
            };
            let has = |name: &str| {
                app["scopes"]
                    .as_array()
                    .is_some_and(|s| s.iter().any(|v| v == name))
            };
            let operation = super::operations::app_scope(request.uri().path());
            let allowed = if operation == Some("system") {
                // Only the built-in CLI can read configuration and set the timer budget.
                // The writer rechecks identity, expiry and scope inside BEGIN IMMEDIATE.
                app["name"] == "system" && has("system")
            } else if let Some(key) = operation {
                has(key)
                    || (matches!(
                        *request.method(),
                        axum::http::Method::GET | axum::http::Method::HEAD
                    ) && has(&format!("{key}:read")))
            } else {
                match request.uri().path() {
                    RESET => {
                        request.method() == axum::http::Method::PUT
                            && app["name"] == "system"
                            && has("system")
                    }
                    "/open/system" => {
                        has("system")
                            && matches!(
                                *request.method(),
                                axum::http::Method::GET | axum::http::Method::HEAD
                            )
                    }
                    path if path.starts_with("/open/scripts/") || path == "/open/scripts" => {
                        has("scripts")
                            || (has("scripts:read")
                                && super::scripts::read_only(request.method(), path))
                    }
                    path if super::data::namespace(path).is_some() => {
                        let key = super::data::namespace(path).unwrap();
                        if key == "system" {
                            has(key) && app["name"] == "system"
                        } else if key == "logs" {
                            has(key)
                                || (has("logs:read")
                                    && super::scripts::read_only(request.method(), path))
                        } else {
                            has(key)
                                || (matches!(
                                    *request.method(),
                                    axum::http::Method::GET | axum::http::Method::HEAD
                                ) && has(&format!("{key}:read")))
                        }
                    }
                    "/open/crons/import" => has("crons"),
                    "/open/crons/run" | "/open/crons/stop" => {
                        has("crons") && request.method() == axum::http::Method::PUT
                    }
                    path if path.starts_with("/open/crons/") && path.ends_with("/stop") => {
                        has("crons") && request.method() == axum::http::Method::POST
                    }
                    path if path == "/open/crons" || path.starts_with("/open/crons/") => {
                        has("crons")
                            || (matches!(
                                *request.method(),
                                axum::http::Method::GET | axum::http::Method::HEAD
                            ) && has("crons:read"))
                    }
                    "/open/system/notify" => {
                        request.method() == axum::http::Method::PUT && has("system")
                    }
                    "/open/system/notify-log" => has("system") && app["name"] == "system",
                    _ => false,
                }
            };
            if !allowed {
                return Access::Denied(denied("credentials_bad_scheme"));
            }
            if !credential["expiration"]
                .as_f64()
                .is_some_and(|exp| exp >= now.as_secs_f64().round())
            {
                return Access::Denied(denied("invalid_token"));
            }
            if request.uri().path() == RESET {
                request.extensions_mut().insert(SystemReset(token));
            } else if let Some(scope) = super::data::write_scope(request).or(operation) {
                request
                    .extensions_mut()
                    .insert(super::data::Writer::App { token, scope });
            }
            return Access::Granted;
        }
    }
    // The existing CLI and browser may also send a current panel JWT to
    // /open. Only unrecognized app tokens reach the normal JWT verifier.
    let Ok(value) = HeaderValue::from_str(&format!("Bearer {token}")) else {
        return Access::Denied(denied("invalid_token"));
    };
    request
        .headers_mut()
        .insert(axum::http::header::AUTHORIZATION, value);
    Access::Session
}
