//! Runtime identity is captured once. Never report the on-disk Node backend
//! hash as the identity of the Rust process serving a request.
use super::{Database, PanelJson};
use axum::{
    Extension, Router,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, sync::Arc, time::Instant};

struct Probe {
    build: Value,
    start: Instant,
}

fn executable_hash() -> Option<String> {
    super::upgrade::running_digest().ok()
}

fn identity() -> Value {
    let root = std::env::var_os("QL_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/ql".into());
    let mut build = json!({"instanceId":super::account::uuid().expect("runtime UUID"),"parentPid":unsafe{libc::getppid()}});
    if let Ok(file) = fs::read_to_string(root.join("version.yaml"))
        && let Some(version) = file
            .trim_start_matches('\u{feff}')
            .lines()
            .find_map(|line| line.strip_prefix("version:"))
            .and_then(|v| v.split_whitespace().next())
    {
        let version = version.trim_matches(['\'', '"']);
        if version.split('.').count() >= 3
            && version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".+-_".contains(&b))
        {
            build["version"] = json!(version)
        }
    }
    if let Some(commit) = option_env!("QL_RUST_SOURCE_COMMIT") {
        build["sourceCommit"] = json!(commit)
    }
    if let Some(hash) = executable_hash() {
        build["backendSha256"] = json!(hash)
    }
    build
}

pub(super) fn routes() -> Router<Database> {
    let probe = Arc::new(Probe {
        build: identity(),
        start: Instant::now(),
    });
    Router::new()
        .route("/api/health", get(check))
        .route("/open/health", get(check))
        .layer(Extension(probe))
}

async fn check(
    headers: HeaderMap,
    Extension(probe): Extension<Arc<Probe>>,
    Extension(control): Extension<super::native::Control>,
) -> Response {
    // Retain the public services.grpc field for existing health clients.
    let grpc = control.healthy().await;
    let status = if grpc {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    // The bundled probe only reads readiness. It must make the same
    // live scheduler/lease/SQLite check as a normal health request.
    if headers
        .get("x-ql-healthcheck")
        .is_some_and(|v| v == "compact")
    {
        let body = if grpc {
            r#"{"code":200,"data":{"status":"ok","services":{"http":true,"grpc":true}}}"#
        } else {
            r#"{"code":503,"data":{"status":"error","services":{"http":true,"grpc":false}}}"#
        };
        return (
            status,
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            body,
        )
            .into_response();
    }
    let metrics = fs::read_to_string("/proc/self/status").unwrap_or_default();
    let kib = |key: &str| {
        metrics
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .and_then(|s| s.split_whitespace().next())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0)
            * 1024
    };
    let data = json!({
        "build": probe.build,
        "status": if grpc {"ok"} else {"error"},
        "services": {"http":true, "grpc":grpc},
        "metrics": {
            "uptime":probe.start.elapsed().as_secs(),
            "memory":{"used":kib("VmRSS:"), "total":kib("VmSize:")}
        }
    });
    (
        status,
        PanelJson(json!({"code":status.as_u16(),"data":data})),
    )
        .into_response()
}
