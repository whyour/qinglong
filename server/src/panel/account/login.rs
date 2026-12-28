mod region;

use super::{
    audit, begin, hash_password,
    input::{self, Input},
    matches_seed, normalize_device, open_writer, save_account,
};
use crate::{
    Database, PanelJson,
    credentials::throttle::{LoginThrottle, Operation},
    panel::{
        initialization::{ClientIp, default_account, unavailable},
        normalize_ip, platform,
    },
    password,
};
use axum::{
    Extension,
    extract::State,
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::{Connection, Error, OptionalExtension, Result};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone)]
pub(crate) struct LoginState {
    signer: Arc<EncodingKey>,
    pub(in crate::panel) throttle: Arc<Mutex<LoginThrottle>>,
}

impl LoginState {
    pub(crate) fn create(secret: &str) -> jsonwebtoken::errors::Result<Self> {
        Ok(Self {
            signer: Arc::new(EncodingKey::from_secret(secret.as_bytes())?),
            throttle: Default::default(),
        })
    }
}

struct Attempt {
    username: String,
    password: String,
    code: Option<String>,
    ip: String,
    device: &'static str,
    en: bool,
}

pub(crate) async fn login(
    State(db): State<Database>,
    Extension(state): Extension<LoginState>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    Extension(en): Extension<bool>,
    Extension(input): Extension<Input>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let credentials = if method == Method::PUT {
        input::required_fields(&input.0, ["code", "username", "password"], Some(1024))
            .map(|[code, user, pass]| (user, pass, Some(code)))
    } else {
        input::credentials(&input.0).map(|(user, pass)| (user, pass, None))
    };
    let (username, password, code) = match credentials {
        Ok(data) => data,
        Err(response) => return response,
    };
    let attempt = Attempt {
        username,
        password,
        code,
        ip,
        device: platform(&headers),
        en,
    };
    let Ok(permit) = super::PASSWORD_SLOT.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Ok(slot) = db.slots.clone().acquire_owned().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let result = tokio::task::spawn_blocking(move || {
        let _limits = (permit, slot);
        let mut db = open_writer(&db.path)?;
        if audit::needs_sender(&db)? {
            return Ok(None);
        }
        attempt.authenticate(&mut db, &state).map(Some)
    })
    .await;
    match result {
        Ok(Ok(Some(value))) => PanelJson(value).into_response(),
        Ok(Ok(None)) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn active(flag: &Value) -> bool {
    !(flag.is_null() || flag == false || flag.as_f64() == Some(0.) || flag.as_str() == Some(""))
}

fn text(v: &Value) -> Option<&str> {
    let value = v.as_str()?;
    Some(value.strip_prefix(':').unwrap_or(value))
}

fn stored(s: &str) -> String {
    if s.starts_with(':') {
        format!(":{s}")
    } else {
        s.to_owned()
    }
}

// Missing Keyv entries fall back to the same recovery copy used by Node.
// Preserve the distinction between literal strings and json-buffer values.
fn escape_recovery(value: &mut Value) {
    match value {
        Value::String(s) if s.starts_with(':') => s.insert(0, ':'),
        Value::Array(items) => items.iter_mut().for_each(escape_recovery),
        Value::Object(fields) => fields.values_mut().for_each(escape_recovery),
        _ => {}
    }
}

fn load(conn: &Connection, now: u64) -> Result<Value> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM cache.keyv WHERE key='keyv:authInfo'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(raw) = raw {
        let record: Value = serde_json::from_str(&raw).map_err(|_| Error::InvalidQuery)?;
        if record["value"].is_object()
            && !record["expires"].as_f64().is_some_and(|n| n < now as f64)
        {
            return Ok(record);
        }
    }
    let backup: String = conn.query_row(
        "SELECT info FROM main.Auths WHERE type='authConfig' LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    let mut value: Value = serde_json::from_str(&backup).map_err(|_| Error::InvalidQuery)?;
    if !value.is_object() {
        return Err(Error::InvalidQuery);
    }
    escape_recovery(&mut value);
    Ok(json!({"value":value,"expires":null}))
}

fn blocked(auth: &Value, ip: &str) -> bool {
    !ip.is_empty()
        && auth["blockedIps"]
            .as_array()
            .is_some_and(|list| list.iter().filter_map(text).any(|s| normalize_ip(s) == ip))
}

fn current_challenge(auth: &Value, now: u64) -> bool {
    active(&auth["isTwoFactorChecking"])
        && active(&auth["twoFactorActivated"])
        && auth["twoFactorExpiresAt"]
            .as_f64()
            .is_some_and(|n| n > now as f64)
}

impl Attempt {
    fn wait(&self, seconds: i64) -> Value {
        if self.code.is_some() {
            return json!({"code":410,"message":if self.en {"Too many failed attempts. Please try again later."}else{"失败次数过多，请稍后重试"}});
        }
        let message = if self.en {
            format!("Too many failed attempts, please retry in {seconds} seconds")
        } else {
            format!("失败次数过多，请{seconds}秒后重试")
        };
        json!({"code":410,"message":message,"data":seconds})
    }

    fn authenticate(&self, db: &mut Connection, state: &LoginState) -> Result<Value> {
        let now = millis();
        let mut throttle = state.throttle.lock().map_err(|_| Error::InvalidQuery)?;
        let retry = throttle.apply(Operation::RetryAfter {
            source: self.ip.clone(),
            now: now as i64,
        });
        if self.code.is_some() && retry > 0 {
            return Ok(self.wait(retry));
        }
        let snapshot = load(db, now)?;
        let account = &snapshot["value"];
        let otp = self.code.is_some();
        if otp && !current_challenge(account, now) {
            return Ok(unavailable(self.en));
        }
        let denied = blocked(account, &self.ip);
        if !otp && !default_account(account) && !denied && retry > 0 {
            return Ok(self.wait(retry));
        }
        let pass = text(&account["password"]).ok_or(Error::InvalidQuery)?;
        let verified = (otp || (!denied && !default_account(account)))
            && text(&account["username"]) == Some(self.username.as_str())
            && password::matches(&self.password, pass);
        let factor = active(&account["twoFactorActivated"]);
        let upgrade = if verified && !password::is_hash(pass) && (!factor || otp) {
            Some(hash_password(&self.password).ok_or(Error::InvalidQuery)?)
        } else {
            None
        };
        let address = region::lookup(&self.ip);
        let tx = begin(db)?;
        let mut envelope = load(&tx, millis())?;
        let auth = &mut envelope["value"];
        // A reset, new factor, or an IP policy update may have committed during
        // password verification. Recheck the relevant snapshot under the writer lock.
        if [
            "username",
            "password",
            "twoFactorActivated",
            "twoFactorSecret",
            "blockedIps",
        ]
        .iter()
        .any(|k| auth[*k] != account[*k])
        {
            return Ok(unavailable(self.en));
        }
        let step = now / 30000;
        if let Some(code) = &self.code {
            if !current_challenge(auth, millis())
                || auth["twoFactorExpiresAt"] != account["twoFactorExpiresAt"]
            {
                return Ok(unavailable(self.en));
            }
            let valid = verified
                && auth["lastTwoFactorStep"].as_f64() != Some(step as f64)
                && text(&auth["twoFactorSecret"])
                    .is_some_and(|seed| matches_seed(code, seed, step));
            if !valid {
                let failures = throttle.apply(Operation::Fail {
                    source: self.ip.clone(),
                    now: now as i64,
                });
                self.record_attempt(auth, now, &address, failures);
                save_account(&tx, &mut envelope)?;
                tx.commit()?;
                return Ok(
                    json!({"code":430,"message":if self.en {"Verification failed"}else{"验证失败"}}),
                );
            }
            auth["lastTwoFactorStep"] = json!(step);
        }
        if default_account(auth) || denied {
            let result = if default_account(auth) {
                json!({"code":450,"message":if self.en {"Please initialize the panel first"}else{"请先初始化"}})
            } else {
                audit::record(&tx, now, &self.ip, &address, self.device, false)?;
                json!({"code":403,"message":if self.en {"This IP address has been blocked"}else{"该 IP 已被列入黑名单"}})
            };
            if otp {
                save_account(&tx, &mut envelope)?;
            }
            tx.commit()?;
            return Ok(result);
        }
        if verified && factor && !otp {
            auth["isTwoFactorChecking"] = json!(true);
            auth["twoFactorExpiresAt"] = json!(now + 300_000);
            save_account(&tx, &mut envelope)?;
            tx.commit()?;
            return Ok(json!({"code":420,"message":""}));
        }
        let result = if verified {
            let token = issue(&state.signer, factor)?;
            let response = success(auth, &token);
            if let Some(hash) = upgrade {
                auth["password"] = json!(hash);
            }
            self.add_session(auth, &token, now, &address)?;
            self.record_attempt(auth, now, &address, 0);
            response
        } else {
            let failures = throttle.apply(Operation::Fail {
                source: self.ip.clone(),
                now: now as i64,
            });
            self.record_attempt(auth, now, &address, failures);
            if failures > 3 {
                self.wait(throttle.apply(Operation::RetryAfter {
                    source: self.ip.clone(),
                    now: now as i64,
                }))
            } else {
                json!({"code":400,"message":if self.en{"Incorrect username or password, please try again"}else{"错误的用户名密码，请重试"}})
            }
        };
        save_account(&tx, &mut envelope)?;
        audit::record(&tx, now, &self.ip, &address, self.device, verified)?;
        tx.commit()?;
        if verified {
            throttle.apply(Operation::Reset {
                source: self.ip.clone(),
            });
        }
        drop(throttle);
        if audit::notify(db, now, &self.ip, &address, self.device, verified, self.en).is_err() {
            eprintln!("notification audit failed");
        }
        Ok(result)
    }

    fn record_attempt(&self, auth: &mut Value, now: u64, address: &str, retries: i64) {
        auth["retries"] = json!(retries);
        auth["lastlogon"] = json!(now);
        auth["lastip"] = json!(stored(&self.ip));
        auth["lastaddr"] = json!(stored(address));
        auth["platform"] = json!(self.device);
    }

    fn add_session(&self, auth: &mut Value, token: &str, now: u64, address: &str) -> Result<()> {
        if auth["tokens"].is_null() {
            auth["tokens"] = json!({});
        }
        let devices = auth["tokens"].as_object_mut().ok_or(Error::InvalidQuery)?;
        for (device, list) in devices.iter_mut() {
            normalize_device(device, list, now);
        }
        let entries = devices
            .entry(self.device)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or(Error::InvalidQuery)?;
        entries.insert(0,json!({"value":token,"timestamp":now,"ip":stored(&self.ip),"address":stored(address),"platform":self.device}));
        entries.truncate(10);
        auth["token"] = json!(token);
        auth["isTwoFactorChecking"] = json!(false);
        auth["twoFactorExpiresAt"] = json!(0);
        Ok(())
    }
}

fn success(auth: &Value, token: &str) -> Value {
    let mut data = json!({"token":token});
    for field in ["lastip", "lastaddr", "lastlogon", "retries", "platform"] {
        if let Some(value) = auth.get(field) {
            data[field] = text(value).map_or_else(|| value.clone(), |s| json!(s));
        } else if field == "retries" {
            data[field] = json!(0);
        }
    }
    json!({"code":200,"data":data})
}

fn issue(key: &EncodingKey, factor: bool) -> Result<String> {
    let mut bytes = [0; 48];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Error::InvalidQuery)?;
    let data = URL_SAFE_NO_PAD.encode(bytes);
    let iat = millis() / 1000;
    let ttl = match std::env::var("JWT_EXPIRES_IN")
        .ok()
        .filter(|s| !s.is_empty())
    {
        None => {
            if factor {
                60. * 86400.
            } else {
                20. * 86400.
            }
        }
        Some(s) => duration(&s).ok_or(Error::InvalidQuery)?,
    };
    let exp = (iat as f64 + ttl).floor();
    if !exp.is_finite() {
        return Err(Error::InvalidQuery);
    }
    encode(
        &Header::new(Algorithm::HS384),
        &json!({"data":data,"iat":iat,"exp":exp as i64}),
        key,
    )
    .map_err(|_| Error::InvalidQuery)
}

// jsonwebtoken uses the ms duration grammar, including fractional and
// unitless millisecond values. Its expiry is rounded down after adding iat.
fn duration(value: &str) -> Option<f64> {
    if value.len() > 100 {
        return None;
    }
    let value = value.to_ascii_lowercase();
    let n = value
        .find(|c: char| c == ' ' || c.is_ascii_alphabetic())
        .unwrap_or(value.len());
    let (number, unit) = value.split_at(n);
    if number.starts_with('+') || number.ends_with('.') {
        return None;
    }
    let multiplier = match unit.trim_start_matches(' ') {
        "y" | "yr" | "yrs" | "year" | "years" => 31557600.,
        "w" | "week" | "weeks" => 604800.,
        "d" | "day" | "days" => 86400.,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3600.,
        "m" | "min" | "mins" | "minute" | "minutes" => 60.,
        "s" | "sec" | "secs" | "second" | "seconds" => 1.,
        "" | "ms" | "msec" | "msecs" | "millisecond" | "milliseconds" => 0.001,
        _ => return None,
    };
    Some(number.parse::<f64>().ok()? * multiplier)
}

#[test]
fn jwt_lifetime_uses_ms_grammar() {
    assert_eq!(duration("1.5 hours"), Some(5400.0));
    assert_eq!(duration("60d"), Some(5184000.0));
    assert_eq!(duration("1000"), Some(1.0));
    assert_eq!(duration("2.5ms"), Some(0.0025));
    for invalid in ["1e3s", "10months", "one day", "1.s", "1.0.1", "NaN"] {
        assert!(duration(invalid).is_none());
    }
}
