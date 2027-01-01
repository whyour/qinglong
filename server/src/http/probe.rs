//! One bounded local request, without initializing the scheduler or Tokio.
use std::{
    env,
    error::Error,
    io::{Read, Write},
    net::{TcpStream, UdpSocket},
    time::{Duration, Instant},
};

const LIMIT: Duration = Duration::from_millis(1500);
const MAX_RESPONSE: usize = 32 * 1024;

pub(crate) fn run() -> Result<(), Box<dyn Error>> {
    let port = env::var("QlPort")
        .ok()
        .filter(|value| !value.is_empty())
        .map_or(Ok(5700), |value| value.parse::<u16>())?;
    let end = Instant::now() + LIMIT;
    for addr in super::binding::configured(port)? {
        let addr = super::binding::probe_target(addr);
        // Do not send a probe off-host when a name resolves to multiple machines.
        if !addr.ip().is_loopback() {
            let mut local = addr;
            local.set_port(0);
            if UdpSocket::bind(local).is_err() {
                continue;
            }
        }
        let remaining = end.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        if let Ok(stream) = TcpStream::connect_timeout(&addr, remaining) {
            return request(stream, end);
        }
    }
    Err("could not connect to local panel".into())
}

fn request(mut stream: TcpStream, end: Instant) -> Result<(), Box<dyn Error>> {
    stream.set_write_timeout(Some(end.saturating_duration_since(Instant::now())))?;
    stream
        .write_all(b"GET /api/health HTTP/1.0\r\nHost: localhost\r\nX-QL-Healthcheck: compact\r\nConnection: close\r\n\r\n")?;
    let mut response = Vec::new();
    let mut buf = [0; 2048];
    loop {
        stream.set_read_timeout(Some(end.saturating_duration_since(Instant::now())))?;
        let n = stream.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if response.len() + n > MAX_RESPONSE {
            return Err("oversized health response".into());
        }
        response.extend_from_slice(&buf[..n]);
    }
    validate(&response)
}

fn validate(response: &[u8]) -> Result<(), Box<dyn Error>> {
    let (headers, body) = std::str::from_utf8(response)?
        .split_once("\r\n\r\n")
        .ok_or("incomplete health response")?;
    if !(headers.starts_with("HTTP/1.0 200 ") || headers.starts_with("HTTP/1.1 200 ")) {
        return Err("unhealthy HTTP response".into());
    }
    let message: serde_json::Value = serde_json::from_str(body)?;
    let data = &message["data"];
    if message["code"] != 200
        || data["status"] != "ok"
        || data["services"]["http"] != true
        || data["services"]["grpc"] != true
    {
        return Err("panel or scheduler not ready".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_false_positives() {
        let ok = "HTTP/1.0 200 OK\r\n\r\n{\"code\":200,\"data\":{\"status\":\"ok\",\"services\":{\"http\":true,\"grpc\":true}}}";
        validate(ok.as_bytes()).unwrap();
        for bad in [
            ok.replace("true", "false"),
            ok.replace("200 OK", "503 Unavailable"),
            ok.replace("ok", "error"),
            ok.replace("grpc", "unrelated"),
            "HTTP/1.1 200 OK\r\n\r\n<html>".to_owned(),
        ] {
            assert!(validate(bad.as_bytes()).is_err());
        }
    }
}
