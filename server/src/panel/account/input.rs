use super::PanelJson;
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

pub(super) fn credentials(body: &Value) -> Result<(String, String), Response> {
    let [username, password] = required_fields(body, ["username", "password"], Some(1024))?;
    Ok((username, password))
}

pub(super) fn ip_address(body: &Value) -> Result<String, Response> {
    let [ip] = required_fields(body, ["ip"], None)?;
    Ok(ip)
}

// Joi accepts three decimal digits per IPv4 octet, including leading zeroes.
// Normalize only for the syntax check; Node stores the caller's textual address.
fn valid_ip(ip: &str) -> bool {
    if ip.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    let (prefix, dotted) = ip
        .rsplit_once(':')
        .map_or(("", ip), |(p, tail)| (&ip[..p.len() + 1], tail));
    if dotted.len() > 15 || ip.len() > 45 {
        return false;
    }
    let mut octets = Vec::new();
    for part in dotted.split('.') {
        if part.is_empty() || part.len() > 3 || !part.bytes().all(|c| c.is_ascii_digit()) {
            return false;
        }
        let Ok(n) = part.parse::<u8>() else {
            return false;
        };
        octets.push(n.to_string());
    }
    octets.len() == 4
        && (prefix.is_empty()
            || format!("{}{}", prefix, octets.join("."))
                .parse::<std::net::Ipv6Addr>()
                .is_ok())
}

pub(super) fn activation_code(body: &Value) -> Result<String, Response> {
    let [code] = required_fields(body, ["code"], None)?;
    Ok(code)
}

pub(super) fn required_fields<const N: usize>(
    body: &Value,
    names: [&str; N],
    maximum: Option<usize>,
) -> Result<[String; N], Response> {
    let error = |key: &str, message: String| {
        let escaped = key
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&#39;");
        let keys = vec![escaped];
        (
            StatusCode::BAD_REQUEST,
            PanelJson(
                json!({"statusCode":400,"error":"Bad Request","message":"Validation failed",
          "validation":{"body":{"source":"body","keys":keys,"message":message}}}),
            ),
        )
            .into_response()
    };
    let Some(fields) = body.as_object() else {
        return Err(error("", r#""value" must be of type object"#.into()));
    };
    let field = |key: &str| {
        let prefix = format!("\"{key}\"");
        let value = fields
            .get(key)
            .ok_or_else(|| error(key, format!("{prefix} is required")))?;
        let s = value
            .as_str()
            .ok_or_else(|| error(key, format!("{prefix} must be a string")))?;
        if s.is_empty() {
            return Err(error(key, format!("{prefix} is not allowed to be empty")));
        }
        if key != "code" && maximum.is_some_and(|max| s.encode_utf16().count() > max) {
            return Err(error(
                key,
                format!("{prefix} length must be less than or equal to 1024 characters long"),
            ));
        }
        if key == "ip" && !valid_ip(s) {
            return Err(error(
                key,
                format!(
                    "{prefix} must be a valid ip address of one of the following versions [ipv4, ipv6] with a forbidden CIDR"
                ),
            ));
        }
        Ok(s.to_owned())
    };
    let mut values = std::array::from_fn(|_| String::new());
    for (value, name) in values.iter_mut().zip(names) {
        *value = field(name)?;
    }
    if let Some(key) = fields.keys().find(|k| !names.contains(&k.as_str())) {
        return Err(error(key, format!("\"{key}\" is not allowed")));
    }
    Ok(values)
}

#[derive(Clone)]
pub(crate) struct Input(pub(in crate::panel) Value);

fn parse_error(status: StatusCode, message: impl Into<String>) -> Response {
    (
        status,
        PanelJson(json!({"code":status.as_u16(),"message":message.into()})),
    )
        .into_response()
}

// Validate the body before authentication, matching the Express parser order.
pub(crate) async fn validate_body(
    axum::extract::State(slots): axum::extract::State<std::sync::Arc<tokio::sync::Semaphore>>,
    mut request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    use axum::{
        body::{Body, to_bytes},
        http::{Method, header},
    };
    let setup = super::super::initialization::is_credential_request(&request);
    let app_form = matches!(request.uri().path(), "/api/apps" | "/open/apps");
    let limit = if setup { 16 * 1024 } else { BODY_LIMIT };
    let cron = request
        .uri()
        .path()
        .strip_prefix("/api/crons")
        .or_else(|| request.uri().path().strip_prefix("/open/crons"));
    // Never buffer the restore multipart stream here. Other administrative
    // requests share the same bounded parser as task and account writes.
    let operation = super::super::operations::matches(request.uri().path())
        && request.uri().path() != "/api/system/data/import"
        && matches!(
            *request.method(),
            Method::PUT | Method::POST | Method::DELETE
        );
    let write = setup
        || operation
        || matches!(
            (request.method(), cron),
            (
                &Method::PUT,
                Some(
                    "" | "/run"
                        | "/stop"
                        | "/pin"
                        | "/unpin"
                        | "/enable"
                        | "/disable"
                        | "/status"
                        | "/views"
                        | "/views/move"
                        | "/views/disable"
                        | "/views/enable"
                )
            ) | (
                &Method::POST | &Method::DELETE,
                Some("" | "/labels" | "/views")
            )
        )
        || (super::super::data::namespace(request.uri().path()).is_some()
            && matches!(
                *request.method(),
                Method::POST | Method::PUT | Method::DELETE
            ))
        || super::super::scripts::has_body(request.method(), request.uri().path())
        || (request.method() == Method::PUT && request.uri().path().ends_with("/reset-secret"))
        || matches!(
            (request.method(), request.uri().path()),
            (
                &Method::POST | &Method::PUT | &Method::DELETE,
                "/api/apps" | "/open/apps"
            ) | (&Method::POST, "/api/user/logout")
                | (
                    &Method::PUT,
                    "/api/user/notification" | "/api/system/notify" | "/open/system/notify"
                )
                | (&Method::PUT | &Method::DELETE, "/api/user/ip-blacklist")
                | (
                    &Method::PUT,
                    "/api/user/two-factor/deactivate" | "/api/user/two-factor/active" | "/api/user"
                )
        );
    if !write {
        return next.run(request).await;
    }
    if !operation {
        request.extensions_mut().insert(Input(json!({})));
    }
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let mut parameters = content_type.split(';');
    let media = parameters.next().unwrap_or("").trim();
    let json_body = media.eq_ignore_ascii_case("application/json");
    if !json_body && !media.eq_ignore_ascii_case("application/x-www-form-urlencoded") {
        return next.run(request).await;
    }
    let charset = parameters
        .filter_map(|p| p.trim().split_once('='))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("charset"))
        .map_or("utf-8", |(_, v)| v.trim().trim_matches('"'))
        .to_ascii_lowercase();
    if !(charset == "utf-8"
        || json_body && matches!(charset.as_str(), "utf-16le" | "utf-16be" | "utf-16"))
    {
        return parse_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            format!("unsupported charset \"{}\"", charset.to_uppercase()),
        );
    }
    let encoding = request
        .headers()
        .get(header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("identity")
        .to_ascii_lowercase();
    let Ok(slot) = slots.acquire_owned().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let (mut parts, body) = request.into_parts();
    let Ok(raw) = to_bytes(body, limit).await else {
        return parse_error(StatusCode::PAYLOAD_TOO_LARGE, "request entity too large");
    };
    // Decompression and JSON parsing may process 50 MiB. Keep them off the
    // single-threaded HTTP loop and admit one such allocation at a time.
    let parsed = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        parse_body(
            &raw, &encoding, &charset, json_body, limit, !setup, app_form,
        )
    })
    .await;
    let value = match parsed {
        Ok(Ok(v)) => v,
        Ok(Err(error)) => return error,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    parts.extensions.insert(Input(value));
    next.run(axum::extract::Request::from_parts(parts, Body::empty()))
        .await
}

const BODY_LIMIT: usize = 50 * 1024 * 1024;

fn parse_body(
    raw: &[u8],
    encoding: &str,
    charset: &str,
    json_body: bool,
    limit: usize,
    extended: bool,
    app_form: bool,
) -> Result<Value, Response> {
    use std::io::Read;
    let mut decoded = Vec::new();
    let bytes = match encoding {
        "identity" => raw,
        "gzip" | "deflate" => {
            let reader: Box<dyn Read> = if encoding == "gzip" {
                Box::new(flate2::read::MultiGzDecoder::new(raw))
            } else {
                Box::new(flate2::read::ZlibDecoder::new(raw))
            };
            match reader.take((limit + 1) as u64).read_to_end(&mut decoded) {
                Err(_) => {
                    return Err(parse_error(
                        StatusCode::BAD_REQUEST,
                        "incorrect header check",
                    ));
                }
                Ok(n) if n > limit => {
                    return Err(parse_error(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "request entity too large",
                    ));
                }
                _ => &decoded[..],
            }
        }
        _ => {
            return Err(parse_error(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                format!("unsupported content encoding \"{encoding}\""),
            ));
        }
    };
    let text = if charset == "utf-8" {
        String::from_utf8_lossy(bytes).into_owned()
    } else {
        let be = charset == "utf-16be" || charset == "utf-16" && bytes.starts_with(&[0xfe, 0xff]);
        let units = bytes
            .chunks_exact(2)
            .map(|s| {
                if be {
                    u16::from_be_bytes([s[0], s[1]])
                } else {
                    u16::from_le_bytes([s[0], s[1]])
                }
            })
            .collect::<Vec<_>>();
        String::from_utf16_lossy(&units)
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let value = if text.is_empty() {
        json!({})
    } else if json_body {
        match serde_json::from_str::<Value>(text) {
            Ok(body @ (Value::Array(_) | Value::Object(_))) => body,
            _ => return Err(parse_error(StatusCode::BAD_REQUEST, "Invalid JSON")),
        }
    } else {
        if text.bytes().filter(|b| *b == b'&').count() >= 1000 {
            return Err(parse_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "too many parameters",
            ));
        }
        let mut fields = serde_json::Map::new();
        for (k, v) in form_urlencoded::parse(text.as_bytes()) {
            // Nested or duplicate credentials are non-strings in the extended parser.
            if k == "__proto__" {
                continue;
            }
            let nested = k.find('[').filter(|_| extended && k.ends_with(']'));
            let name = nested.map_or(k.as_ref(), |p| &k[..p]);
            if app_form
                && name == "scopes"
                && (k == "scopes[]"
                    || k == "scopes"
                    || k.strip_prefix("scopes[")
                        .and_then(|s| s.strip_suffix(']'))
                        .is_some_and(|s| s.parse::<usize>().is_ok()))
            {
                if k == "scopes" && !fields.contains_key(name) {
                    fields.insert(name.into(), json!(v));
                } else {
                    let values = fields.entry(name).or_insert_with(|| json!([]));
                    if !values.is_array() {
                        *values = json!([values.take()]);
                    }
                    values.as_array_mut().unwrap().push(json!(v));
                }
            } else if fields.contains_key(name) || nested.is_some() {
                fields.insert(name.to_owned(), json!([]));
            } else {
                fields.insert(name.to_owned(), json!(v));
            }
        }
        Value::Object(fields)
    };
    Ok(value)
}
