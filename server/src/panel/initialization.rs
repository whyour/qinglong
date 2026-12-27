use super::{Database, PanelJson};
use axum::{
    Extension,
    extract::{ConnectInfo, Request, State},
    http::{HeaderName, HeaderValue, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) enum Trust {
    Hops(usize),
    Networks(Vec<(IpAddr, u32)>),
}

fn subnet(text: &str) -> Option<(IpAddr, u32)> {
    let (addr, n) = text
        .split_once('/')
        .map_or((text, None), |(ip, bits)| (ip, Some(bits)));
    let ip = addr.parse::<IpAddr>().ok()?;
    let max = if ip.is_ipv4() { 32 } else { 128 };
    let bits = match n {
        None => max,
        Some(mask) if ip.is_ipv4() && mask.contains('.') => {
            let mask = u32::from(mask.parse::<std::net::Ipv4Addr>().ok()?);
            if mask.count_ones() != mask.leading_ones() {
                return None;
            }
            mask.leading_ones()
        }
        Some(n) => n.parse().ok()?,
    };
    (bits > 0 && bits <= max).then_some((ip, bits))
}

impl Trust {
    pub(super) fn parse(raw: &str) -> Option<Self> {
        let value = raw.trim();
        if value == "false" {
            return Some(Self::Hops(0));
        }
        if value == "true" {
            return Some(Self::Hops(usize::MAX));
        }
        if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
            return value.parse().ok().map(Self::Hops);
        }
        let mut ranges = Vec::new();
        for name in (if value.is_empty() { "loopback" } else { value })
            .split(',')
            .map(str::trim)
        {
            let list = match name {
                "loopback" => "127.0.0.0/8,::1/128",
                "linklocal" => "169.254.0.0/16,fe80::/10",
                "uniquelocal" => "10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,fc00::/7",
                value => value,
            };
            for cidr in list.split(',') {
                ranges.push(subnet(cidr)?);
            }
        }
        Some(Self::Networks(ranges))
    }

    pub(super) fn permits(&self, value: &str, hop: usize) -> bool {
        match self {
            Self::Hops(n) => hop < *n,
            Self::Networks(nets) => {
                let Ok(ip) = value.parse::<IpAddr>() else {
                    return false;
                };
                nets.iter().any(|(net, bits)| match net {
                    IpAddr::V4(net) => {
                        let address = match ip {
                            IpAddr::V4(x) => Some(x),
                            IpAddr::V6(x) => x.to_ipv4_mapped(),
                        };
                        address.is_some_and(|address| {
                            (u32::from(address) ^ u32::from(*net)).leading_zeros() >= *bits
                        })
                    }
                    IpAddr::V6(net) => {
                        let address = match ip {
                            IpAddr::V6(x) => x,
                            IpAddr::V4(x) => x.to_ipv6_mapped(),
                        };
                        (u128::from(address) ^ u128::from(*net)).leading_zeros() >= *bits
                    }
                })
            }
        }
    }
}

#[derive(Default)]
struct Windows {
    entries: HashMap<String, (u32, u64)>,
    expiry: VecDeque<(String, u64)>,
}
impl Windows {
    fn hit(&mut self, source: String, now: u64) -> Option<(u32, u64)> {
        self.hit_for(source, now, 900_000)
    }
    fn hit_for(&mut self, source: String, now: u64, duration: u64) -> Option<(u32, u64)> {
        while self.expiry.front().is_some_and(|(_, end)| *end <= now) {
            let (key, _) = self.expiry.pop_front()?;
            self.entries.remove(&key);
        }
        if let Some((count, until)) = self.entries.get_mut(&source) {
            *count = count.saturating_add(1);
            return Some((*count, *until));
        }
        // At capacity keep existing rate limits intact. New sources must wait
        // for an expiry instead of evicting active counters or growing forever.
        if self.entries.len() >= 10_000 || source.len() > 128 {
            return None;
        }
        let until = now + duration;
        self.expiry.push_back((source.clone(), until));
        self.entries.insert(source, (1, until));
        Some((1, until))
    }
}

#[derive(Clone)]
pub(super) struct Gate {
    store: Database,

    windows: Arc<Mutex<Windows>>,
}
impl Gate {
    pub(super) fn new(store: Database) -> Self {
        Self {
            store,

            windows: Default::default(),
        }
    }
}

pub(super) fn unavailable(english: bool) -> Value {
    json!({"code":450,"message":if english {"Unknown error"}else{"未知错误"}})
}

pub(super) fn default_account(auth: &Value) -> bool {
    auth["username"] == "admin" && auth["password"] == "admin"
}

#[derive(Clone)]
pub(super) struct ClientIp(pub(super) String);
pub(crate) fn is_credential_request(request: &Request) -> bool {
    use axum::http::Method;
    matches!(
        (request.method(), request.uri().path()),
        (
            &Method::PUT,
            "/api/user/init" | "/api/user/two-factor/login"
        ) | (&Method::POST, "/api/user/login")
    )
}

pub(super) async fn gate(
    State(state): State<Gate>,
    Extension(en): Extension<bool>,
    mut request: Request,
    next: Next,
) -> Response {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    if request.uri().path() == "/api/user/init" {
        let eligible = state
            .store
            .read(move |db| {
                let raw: Option<String> = db
                    .query_row(
                        "SELECT value FROM keyv WHERE key='keyv:authInfo'",
                        [],
                        |r| r.get(0),
                    )
                    .optional()?;
                let Some(raw) = raw else {
                    return Ok(json!(false));
                };
                let record: Value =
                    serde_json::from_str(&raw).map_err(|_| rusqlite::Error::InvalidQuery)?;
                Ok(json!(
                    !record["expires"].as_f64().is_some_and(|n| n < now as f64)
                        && default_account(&record["value"])
                ))
            })
            .await;
        match eligible {
            Ok(PanelJson(v)) if v == true => {}
            Ok(_) => return PanelJson(unavailable(en)).into_response(),
            Err(s) => return s.into_response(),
        }
    }
    let mut setting = std::env::var("QL_TRUST_PROXY").unwrap_or_default();
    if setting.trim().is_empty() && crate::bootstrap::enabled() {
        let db = Database {
            path: state.store.path.with_file_name("database.sqlite"),
            slots: state.store.slots.clone(),
        };
        let Ok(PanelJson(value))=db.read(|conn|{
            conn.query_row("SELECT json_extract(info,'$.trustProxy') FROM Auths WHERE type='systemConfig' LIMIT 1",[],|r| Ok(json!(r.get::<_,Option<String>>(0)?)))
        }).await else{return StatusCode::SERVICE_UNAVAILABLE.into_response()};
        setting = value.as_str().unwrap_or_default().to_string();
    }
    let Some(trust) = Trust::parse(&setting) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Some(ConnectInfo(peer)) = request.extensions().get::<ConnectInfo<SocketAddr>>() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let mut source = peer.ip().to_string();
    // Express walks X-Forwarded-For from the TCP peer towards the client.
    let forwarded = request
        .headers()
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect::<Vec<_>>()
        .join(",");
    for (hop, ip) in forwarded
        .split(',')
        .rev()
        .map(|s| s.trim_matches(' '))
        .filter(|s| !s.is_empty())
        .enumerate()
    {
        if !trust.permits(&source, hop) {
            break;
        }
        source = ip.to_owned();
    }
    // Each limited file operation has a separate minute window shared by its aliases.
    let download = matches!(
        request.uri().path(),
        "/api/logs/download"
            | "/open/logs/download"
            | "/api/scripts/download"
            | "/open/scripts/download"
            | "/api/scripts/rename"
            | "/open/scripts/rename"
            | "/api/configs/files"
            | "/open/configs/files"
            | "/api/configs/save"
            | "/open/configs/save"
    );
    let command = request.uri().path() == "/api/system/command-run";
    let limit = if command
        || matches!(
            request.uri().path(),
            "/api/system/auth/reset" | super::open_read::RESET
        ) {
        60u32
    } else if download {
        600u32
    } else if matches!(
        request.uri().path(),
        "/api/user/login" | "/open/auth/token" | "/open/auth/token/" | "/api/auth/token"
    ) {
        100u32
    } else {
        20u32
    };
    request
        .extensions_mut()
        .insert(ClientIp(super::normalize_ip(&source)));
    let Some((count, until)) = state.windows.lock().ok().and_then(|mut w| {
        if download || command {
            w.hit_for(source, now, 60_000)
        } else {
            w.hit(source, now)
        }
    }) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let mut response = if count > limit {
        (
            StatusCode::TOO_MANY_REQUESTS,
            [("content-type", "text/html; charset=utf-8")],
            "Too many requests, please try again later.",
        )
            .into_response()
    } else {
        next.run(request).await
    };
    let h = response.headers_mut();
    h.insert(
        HeaderName::from_static("x-ratelimit-limit"),
        HeaderValue::from(limit),
    );
    h.insert(
        HeaderName::from_static("x-ratelimit-remaining"),
        HeaderValue::from(limit.saturating_sub(count)),
    );
    h.insert(
        HeaderName::from_static("x-ratelimit-reset"),
        HeaderValue::from(until.div_ceil(1000)),
    );
    if count > limit {
        h.insert(
            HeaderName::from_static("retry-after"),
            HeaderValue::from(until.saturating_sub(now).div_ceil(1000)),
        );
    }
    response
}

#[test]
fn rate_window_has_bounded_memory_and_keeps_active_counters() {
    let mut windows = Windows::default();
    for i in 0..10_000 {
        assert_eq!(windows.hit(i.to_string(), 0), Some((1, 900_000)));
    }
    assert_eq!(windows.hit("next".into(), 1), None);
    assert_eq!(windows.hit("0".into(), 10), Some((2, 900_000)));
    assert_eq!(windows.hit("next".into(), 900_000), Some((1, 1_800_000)));
    assert_eq!(windows.entries.len(), 1);
    assert_eq!(windows.hit("x".repeat(129), 900_001), None);
}
