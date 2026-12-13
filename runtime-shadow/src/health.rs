//! Runtime identity is captured once. Never report the on-disk Node backend
//! hash as the identity of the Rust process serving a request.
use super::{Database, PanelJson};
use axum::{
    Extension, Router,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::Instant,
};
use tokio::sync::Mutex;

struct Probe {
    build: Value,
    start: Instant,
    certs: PathBuf,
    port: Option<u16>,
    last: Arc<Mutex<Option<(Instant, bool)>>>,
}

fn executable_hash() -> Option<String> {
    let mut file = fs::File::open("/proc/self/exe").ok()?;
    let mut sha = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = [0; 32768];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        sha.update(&buf[..n]);
    }
    Some(data_encoding::HEXLOWER.encode(sha.finish().as_ref()))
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

pub(super) fn routes(db: &Database) -> Router<Database> {
    let probe = Probe {
        start: Instant::now(),
        build: identity(),
        certs: db
            .path
            .parent()
            .and_then(Path::parent)
            .unwrap_or(Path::new("."))
            .join("config/grpc"),
        port: std::env::var("GRPC_PORT")
            .unwrap_or_else(|_| "5500".into())
            .parse()
            .ok(),
        last: Arc::new(Mutex::new(None)),
    };
    Router::new()
        .route("/api/health", get(check))
        .route("/open/health", get(check))
        .layer(Extension(Arc::new(probe)))
}

fn serving(headers: &[u8], body: &[u8]) -> bool {
    let text = String::from_utf8_lossy(headers).to_ascii_lowercase();
    let mut status = text
        .lines()
        .filter_map(|line| line.strip_prefix("grpc-status:"));
    text.starts_with("http/2 200")
        && text
            .lines()
            .any(|s| s.starts_with("content-type: application/grpc"))
        && status.next().map(str::trim) == Some("0")
        && status.next().is_none()
        && body == b"\0\0\0\0\x02\x08\x01"
}

fn scheduler(certs: &Path, port: Option<u16>) -> Option<bool> {
    // The scheduler service probes only its local state. Asking for "cron"
    // here would call this very endpoint recursively.
    let payload = b"\0\0\0\0\x0b\x0a\x09scheduler";
    let body = tempfile::NamedTempFile::new().ok()?;
    let mut proc = Command::new("/usr/bin/curl")
        .env_clear()
        .args([
            "-q",
            "--silent",
            "--http2",
            "--proto",
            "=https",
            "--noproxy",
            "*",
            "--connect-timeout",
            "1",
            "--max-time",
            "2",
            "--max-filesize",
            "1024",
            "--dump-header",
            "-",
            "--output",
        ])
        .arg(body.path())
        .arg("--cacert")
        .arg(certs.join("ca.crt"))
        .arg("--cert")
        .arg(certs.join("client.crt"))
        .arg("--key")
        .arg(certs.join("client.key"))
        .args([
            "-H",
            "content-type: application/grpc",
            "-H",
            "te: trailers",
            "--data-binary",
            "@-",
        ])
        .arg(format!(
            "https://localhost:{}/com.ql.health.Health/Check",
            port?
        ))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let sent = proc.stdin.take()?.write_all(payload).is_ok();
    let result = proc.wait_with_output().ok()?;
    Some(sent && result.status.success() && serving(&result.stdout, &fs::read(body.path()).ok()?))
}

async fn check(Extension(probe): Extension<Arc<Probe>>) -> Response {
    let mut last = probe.last.clone().lock_owned().await;
    let grpc = match *last {
        Some((at, result)) if at.elapsed().as_millis() < 100 => {
            drop(last);
            result
        }
        _ => {
            // Keep the probe serialized even if the requesting client disconnects.
            let p = probe.clone();
            tokio::task::spawn_blocking(move || {
                let result = scheduler(&p.certs, p.port).unwrap_or(false);
                *last = Some((Instant::now(), result));
                result
            })
            .await
            .unwrap_or(false)
        }
    };
    let status = if grpc {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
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

#[test]
fn requires_successful_grpc_trailers() {
    let payload = b"\0\0\0\0\x02\x08\x01";
    let head = "HTTP/2 200\r\ncontent-type: application/grpc\r\n\r\n";
    assert!(!serving(head.as_bytes(), payload));
    assert!(!serving(
        format!("{head}grpc-status: 14\r\n").as_bytes(),
        payload
    ));
    assert!(serving(
        format!("{head}grpc-status: 0\r\n").as_bytes(),
        payload
    ));
}
