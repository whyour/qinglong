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

pub(super) struct Probe {
    pub(super) database: PathBuf,
    restore: bool,
    ready: std::sync::atomic::AtomicBool,
    retry: tokio::sync::Notify,
    build: Value,
    start: Instant,
    pub(super) certs: PathBuf,
    pub(super) port: Option<u16>,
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
    let restore = std::env::var("QL_RUST_SCHEDULER").as_deref() == Ok("restore");
    let probe = Arc::new(Probe {
        database: db.path.clone(),
        restore,
        ready: std::sync::atomic::AtomicBool::new(!restore),
        retry: tokio::sync::Notify::new(),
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
    });
    if restore {
        tokio::spawn(restore_loop(probe.clone()));
    }
    Router::new()
        .route("/api/health", get(check))
        .route("/open/health", get(check))
        .layer(Extension(probe))
}

// One owner of the recovery sequence. Ordinary probes only invalidate a
// previously ready generation. No background polling once restoration succeeds.
async fn restore_loop(probe: Arc<Probe>) {
    loop {
        let worker = probe.clone();
        let ready = tokio::task::spawn_blocking(move || super::scheduler::restore(&worker).is_ok())
            .await
            .unwrap_or(false);
        if ready {
            probe
                .ready
                .store(true, std::sync::atomic::Ordering::Release);
            probe.retry.notified().await;
        } else {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    }
}

pub(super) struct Reply {
    pub status: u32,
    pub message: String,
    pub payload: Vec<u8>,
}
fn parse_rpc(headers: &[u8], body: &[u8]) -> Option<Reply> {
    let text = std::str::from_utf8(headers).ok()?;
    if !text.starts_with("HTTP/2 200")
        || !text.lines().any(|line| {
            line.to_ascii_lowercase()
                .starts_with("content-type: application/grpc")
        })
    {
        return None;
    }
    let mut status = None;
    let mut message = String::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if key.eq_ignore_ascii_case("grpc-status") {
            if status.is_some() {
                return None;
            }
            status = Some(value.trim().parse::<u32>().ok()?);
        } else if key.eq_ignore_ascii_case("grpc-message") {
            message = percent_encoding::percent_decode_str(value.trim())
                .decode_utf8()
                .ok()?
                .into_owned();
        }
    }
    let status = status?;
    if status != 0 {
        return Some(Reply {
            status,
            message,
            payload: vec![],
        });
    }
    if body.len() < 5
        || body[0] != 0
        || u32::from_be_bytes(body[1..5].try_into().ok()?) as usize != body.len() - 5
    {
        return None;
    }
    Some(Reply {
        status,
        message,
        payload: body[5..].to_vec(),
    })
}
#[cfg(test)]
fn serving(headers: &[u8], body: &[u8]) -> bool {
    parse_rpc(headers, body).is_some_and(|r| r.status == 0 && r.payload == [8, 1])
}

pub(super) fn scheduler(certs: &Path, port: Option<u16>) -> Option<bool> {
    let r = rpc(
        certs,
        port?,
        "/com.ql.health.Health/Check",
        b"\x0a\x09scheduler",
        2,
    )?;
    Some(r.status == 0 && r.payload == [8, 1])
}
pub(super) fn rpc(
    certs: &Path,
    port: u16,
    method: &str,
    message: &[u8],
    timeout: usize,
) -> Option<Reply> {
    let mut payload = vec![0];
    payload.extend_from_slice(&u32::try_from(message.len()).ok()?.to_be_bytes());
    payload.extend_from_slice(message);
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
            &timeout.to_string(),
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
        .arg(format!("https://localhost:{port}{method}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let sent = proc.stdin.take()?.write_all(&payload).is_ok();
    let result = proc.wait_with_output().ok()?;
    if !sent || !result.status.success() {
        return None;
    }
    parse_rpc(&result.stdout, &fs::read(body.path()).ok()?)
}

async fn check(
    Extension(probe): Extension<Arc<Probe>>,
    control: Option<Extension<super::native::Control>>,
) -> Response {
    let mut last = probe.last.clone().lock_owned().await;
    let grpc = if let Some(Extension(control)) = control {
        drop(last);
        control.healthy().await
    } else if !probe.ready.load(std::sync::atomic::Ordering::Acquire) {
        false
    } else {
        match *last {
            Some((at, result)) if at.elapsed().as_millis() < 100 => {
                drop(last);
                result
            }
            _ => {
                // Keep the probe serialized even if the requesting client disconnects.
                let p = probe.clone();
                tokio::task::spawn_blocking(move || {
                    let result = scheduler(&p.certs, p.port).unwrap_or(false);
                    if !result
                        && p.restore
                        && p.ready.swap(false, std::sync::atomic::Ordering::AcqRel)
                    {
                        p.retry.notify_one();
                    }
                    *last = Some((Instant::now(), result));
                    result
                })
                .await
                .unwrap_or(false)
            }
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
