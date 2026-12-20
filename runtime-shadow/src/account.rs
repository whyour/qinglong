#[path = "applications.rs"]
pub(super) mod applications;
#[path = "audit.rs"]
mod audit;
#[path = "avatar.rs"]
pub(crate) mod avatar;
#[path = "login.rs"]
mod login;
#[path = "notifications.rs"]
pub(super) mod notifications;
#[path = "operations.rs"]
pub(crate) mod operations;
pub(super) use audit::{login_history, notification_history};
pub(super) use login::{LoginState, login};
// Only mounted on the independent HTTP listener. The hybrid process continues
// to serialize its own mutations in UserService.
#[path = "account_input.rs"]
mod input;
use super::{Database, PanelJson, denied, live};
use axum::{
    Extension,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use input::credentials;
pub(super) use input::{Input, validate_body};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

// Share a single scrypt slot across initialization, password changes and
// both login paths. Waiters must not reserve a connection or a writer lock.
static PASSWORD_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

#[derive(Clone)]
pub(super) struct Verified {
    pub(super) token: String,
    pub(super) device: &'static str,
    pub(super) expires: f64,
}

enum Change {
    Logout,
    Blocklist {
        ip: String,
        add: bool,
        english: bool,
    },
    Enroll,
    Activate(String),
    Deactivate,
    Rotate {
        username: String,
        password: String,
        english: bool,
    },
}

pub(super) async fn change_blocklist(
    State(db): State<Database>,
    Extension(session): Extension<Verified>,
    Extension(english): Extension<bool>,
    method: axum::http::Method,
    Extension(input): Extension<Input>,
) -> Response {
    match input::ip_address(&input.0) {
        Ok(ip) => {
            mutate(
                db,
                session,
                Change::Blocklist {
                    ip,
                    add: method == axum::http::Method::PUT,
                    english,
                },
            )
            .await
        }
        Err(response) => response,
    }
}

pub(super) async fn logout(
    State(db): State<Database>,
    Extension(session): Extension<Verified>,
) -> Response {
    mutate(db, session, Change::Logout).await
}

pub(super) async fn deactivate(
    State(db): State<Database>,
    Extension(session): Extension<Verified>,
) -> Response {
    mutate(db, session, Change::Deactivate).await
}

pub(super) async fn enroll(
    State(db): State<Database>,
    Extension(session): Extension<Verified>,
) -> Response {
    mutate(db, session, Change::Enroll).await
}

pub(super) async fn activate(
    State(db): State<Database>,
    Extension(session): Extension<Verified>,
    Extension(input): Extension<Input>,
) -> Response {
    match input::activation_code(&input.0) {
        Ok(code) => mutate(db, session, Change::Activate(code)).await,
        Err(error) => error,
    }
}

enum Operation {
    Signed(Verified, Change),
    Initialize {
        username: String,
        hash: String,
        english: bool,
    },
}

async fn mutate(db: Database, session: Verified, change: Change) -> Response {
    write(db, Operation::Signed(session, change)).await
}

async fn write(db: Database, op: Operation) -> Response {
    let Ok(slot) = db.slots.clone().acquire_owned().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    match tokio::task::spawn_blocking(move || {
        let _slot = slot;
        persist(&db.path, op)
    })
    .await
    {
        Ok(Ok(Some(body))) => PanelJson(body).into_response(),
        Ok(Ok(None)) => denied("invalid_token"),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

// The Keyv json-buffer representation escapes leading colons and encodes Node
// Buffers. Keep the original representation for Keyv and project the JSON that
// Sequelize would write for the authConfig recovery copy.
fn sequelize_json(value: &mut Value) -> rusqlite::Result<()> {
    match value {
        Value::String(s) => {
            if let Some(text) = s.strip_prefix(":base64:") {
                let data = STANDARD
                    .decode(text)
                    .map_err(|_| rusqlite::Error::InvalidQuery)?;
                *value = json!({"type":"Buffer", "data":data});
            } else if s.starts_with(':') {
                s.remove(0);
            }
        }
        Value::Array(items) => {
            for item in items {
                sequelize_json(item)?;
            }
        }
        Value::Object(fields) => {
            for item in fields.values_mut() {
                sequelize_json(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn matching_snapshot(auth: &Value, envelope: &Value) -> rusqlite::Result<bool> {
    let mut cached = envelope["value"].clone();
    sequelize_json(&mut cached)?;
    Ok(envelope["expires"].is_null() && &cached == auth)
}

fn open_writer(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_secs(15))?;
    let store = path.with_file_name("keyv.sqlite");
    db.execute(
        "ATTACH DATABASE ?1 AS cache",
        [store
            .to_str()
            .ok_or(rusqlite::Error::InvalidPath(store.clone()))?],
    )?;
    db.execute_batch("PRAGMA main.synchronous=EXTRA; PRAGMA cache.synchronous=EXTRA;")?;
    Ok(db)
}

fn begin(db: &mut Connection) -> rusqlite::Result<rusqlite::Transaction<'_>> {
    // SQLite's super-journal commits both disk files together, including after a
    // process crash. Never silently perform a cross-file write in WAL mode.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for query in ["PRAGMA main.journal_mode", "PRAGMA cache.journal_mode"] {
        let mode: String = tx.query_row(query, [], |r| r.get(0))?;
        if !matches!(mode.as_str(), "delete" | "truncate" | "persist") {
            return Err(rusqlite::Error::InvalidQuery);
        }
    }
    Ok(tx)
}

// Use the attached cache in the same transaction as the account write.
fn current_record(tx: &Connection, key: &str) -> rusqlite::Result<Option<Value>> {
    let raw: Option<String> = tx
        .query_row("SELECT value FROM cache.keyv WHERE key=?1", [key], |r| r.get(0))
        .optional()?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let envelope: Value = serde_json::from_str(&raw).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    if envelope["expires"].as_f64().is_some_and(|v| v < now.as_millis() as f64) {
        return Ok(None);
    }
    Ok(Some(envelope))
}

// Recheck the current session after slow I/O, inside the transaction that
// publishes the result. Never overwrite a concurrent logout or rotation.
fn active_account(tx: &Connection, session: &Verified) -> rusqlite::Result<Option<Value>> {
    let Some(envelope) = current_record(tx, "keyv:authInfo")? else {
        return Ok(None);
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    if now.as_secs_f64().floor() >= session.expires
        || !live(
            &envelope["value"],
            &session.token,
            session.device,
            now.as_secs_f64(),
        )
    {
        return Ok(None);
    }
    Ok(Some(envelope))
}

fn persist(path: &Path, op: Operation) -> rusqlite::Result<Option<Value>> {
    let mut db = open_writer(path)?;
    let tx = begin(&mut db)?;
    let raw: Option<String> = tx
        .query_row(
            "SELECT value FROM cache.keyv WHERE key='keyv:authInfo'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw) = raw else {
        return Ok(match op {
            Operation::Initialize { english, .. } => {
                Some(super::initialization::unavailable(english))
            }
            Operation::Signed(..) => None,
        });
    };
    let mut envelope: Value =
        serde_json::from_str(&raw).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let ms = now.as_millis() as u64;
    let expired = envelope["expires"].as_f64().is_some_and(|t| t < ms as f64);
    let (session, change) = match op {
        Operation::Signed(session, change) => {
            if expired
                || now.as_secs_f64().floor() >= session.expires
                || !live(
                    &envelope["value"],
                    &session.token,
                    session.device,
                    now.as_secs_f64(),
                )
            {
                return Ok(None);
            }
            (Some(session), change)
        }
        Operation::Initialize {
            username,
            hash,
            english,
        } => {
            if expired || !super::initialization::default_account(&envelope["value"]) {
                return Ok(Some(super::initialization::unavailable(english)));
            }
            (
                None,
                Change::Rotate {
                    username,
                    password: hash,
                    english,
                },
            )
        }
    };
    let auth = &mut envelope["value"];
    let result = match change {
        Change::Blocklist { ip, add, english } => {
            let mut entries = Vec::new();
            let mut seen = std::collections::HashSet::new();
            let target = super::normalize_ip(&ip);
            if let Some(items) = auth["blockedIps"].as_array() {
                for value in items {
                    // The store escapes leading colons in strings; falsy legacy items
                    // normalize to the empty string. Reject unexpected objects before writing.
                    let raw = match value.as_str() {
                        Some(s) => s.strip_prefix(':').unwrap_or(s),
                        None if value.is_null() || value == false || value.as_f64() == Some(0.) => {
                            ""
                        }
                        None => return Err(rusqlite::Error::InvalidQuery),
                    };
                    let value = super::normalize_ip(raw);
                    if !value.is_empty()
                        && ((add && seen.insert(value.clone())) || (!add && value != target))
                    {
                        entries.push(value);
                    }
                }
            } else if !auth["blockedIps"].is_null()
                && auth["blockedIps"] != false
                && auth["blockedIps"].as_str() != Some("")
                && auth["blockedIps"].as_f64() != Some(0.)
            {
                return Err(rusqlite::Error::InvalidQuery);
            }
            if add && seen.insert(target.clone()) {
                entries.push(target);
            }
            auth["blockedIps"] = json!(
                entries
                    .iter()
                    .map(|s| if s.starts_with(':') {
                        format!(":{s}")
                    } else {
                        s.clone()
                    })
                    .collect::<Vec<_>>()
            );
            let msg = match (add, english) {
                (true, true) => "IP address added to the blacklist",
                (true, false) => "已加入 IP 黑名单",
                (false, true) => "IP address removed from the blacklist",
                (false, false) => "已移出 IP 黑名单",
            };
            json!({"code":200,"data":entries,"message":msg})
        }
        Change::Logout => {
            let session = session.as_ref().ok_or(rusqlite::Error::InvalidQuery)?;
            let devices = auth["tokens"]
                .as_object_mut()
                .ok_or(rusqlite::Error::InvalidQuery)?;
            for (device, sessions) in devices {
                normalize_device(device, sessions, ms);
                if device == session.device {
                    let entries = sessions
                        .as_array_mut()
                        .ok_or(rusqlite::Error::InvalidQuery)?;
                    entries.retain(|entry| entry["value"].as_str() != Some(session.token.as_str()));
                }
            }
            if auth["token"].as_str() == Some(session.token.as_str()) {
                auth["token"] = json!("");
            }
            json!({"code":200})
        }
        Change::Rotate {
            username,
            password,
            english,
        } => {
            let username = if username.starts_with(':') {
                format!(":{username}")
            } else {
                username
            };
            auth["username"] = json!(username);
            auth["password"] = json!(password);
            reset_sessions(auth);
            json!({"code":200,"message":if english {"Update successful"} else {"更新成功"}})
        }
        Change::Enroll => {
            use ring::rand::{SecureRandom, SystemRandom};
            let active = &auth["twoFactorActivated"];
            // Imported records may use numbers or strings for this flag.
            if !active.is_null()
                && active != false
                && active.as_f64() != Some(0.)
                && active.as_str() != Some("")
            {
                return Err(rusqlite::Error::InvalidQuery);
            }
            let username = auth["username"]
                .as_str()
                .ok_or(rusqlite::Error::InvalidQuery)?;
            let username = username.strip_prefix(':').unwrap_or(username);
            let mut bytes = [0u8; 10];
            SystemRandom::new()
                .fill(&mut bytes)
                .map_err(|_| rusqlite::Error::InvalidQuery)?;
            let secret = data_encoding::BASE32_NOPAD.encode(&bytes);
            const COMPONENT: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
                .remove(b'-')
                .remove(b'_')
                .remove(b'.')
                .remove(b'!')
                .remove(b'~')
                .remove(b'*')
                .remove(b'\'')
                .remove(b'(')
                .remove(b')');
            let label = percent_encoding::utf8_percent_encode(username, COMPONENT);
            let url = format!(
                "otpauth://totp/qinglong:{label}?secret={secret}&period=30&digits=6&algorithm=SHA1&issuer=qinglong"
            );
            auth["twoFactorSecret"] = json!(secret);
            json!({"code":200,"data":{"secret":secret,"url":url}})
        }
        Change::Activate(code) => {
            let valid = auth["twoFactorSecret"]
                .as_str()
                .is_some_and(|seed| matches_seed(&code, seed, ms / 30000));
            if !valid {
                return Ok(Some(json!({"code":200,"data":false})));
            }
            auth["twoFactorActivated"] = json!(true);
            reset_sessions(auth);
            json!({"code":200,"data":true})
        }
        Change::Deactivate => {
            auth["twoFactorActivated"] = json!(false);
            auth["twoFactorSecret"] = json!("");
            reset_sessions(auth);
            json!({"code":200, "data":true})
        }
    };
    save_account(&tx, &mut envelope)?;
    tx.commit()?;
    Ok(Some(result))
}

fn save_account(tx: &Connection, envelope: &mut Value) -> rusqlite::Result<()> {
    let mut info = envelope["value"].clone();
    sequelize_json(&mut info)?;
    envelope["expires"] = Value::Null;
    tx.execute(
        "INSERT INTO cache.keyv(key,value) VALUES('keyv:authInfo',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [envelope.to_string()],
    )?;
    let time = "strftime('%Y-%m-%d %H:%M:%f +00:00','now')";
    let id: Option<i64> = tx
        .query_row(
            "SELECT id FROM main.Auths WHERE type='authConfig' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    match id {
        Some(id) => tx.execute(&format!("UPDATE main.Auths SET info=?1,updatedAt={time} WHERE id=?2"), params![info.to_string(), id])?,
        None => tx.execute(&format!("INSERT INTO main.Auths(type,info,createdAt,updatedAt) VALUES('authConfig',?1,{time},{time})"), [info.to_string()])?,
    };
    Ok(())
}

// otplib's SHA-1 preset pads a short *hex string* by repeating its decoded
// bytes. Node-generated seeds and imported padded or lowercase RFC 4648 seeds
// can therefore be checked by the same authenticator after switching runtimes.
fn matches_seed(code: &str, seed: &str, counter: u64) -> bool {
    let text = seed.trim_end_matches('=').to_ascii_uppercase();
    let Ok(mut bytes) = data_encoding::BASE32_NOPAD.decode(text.as_bytes()) else {
        return false;
    };
    if bytes.is_empty() {
        return false;
    }
    let hex_len = 2 * bytes.len();
    if hex_len < 20 {
        bytes = bytes.repeat(20 - hex_len);
        bytes.truncate(20);
    }
    crate::credentials::valid_code(code, &bytes, counter)
}

fn reset_sessions(auth: &mut Value) {
    auth["token"] = json!("");
    auth["tokens"] = json!({});
    auth["isTwoFactorChecking"] = json!(false);
    auth["twoFactorExpiresAt"] = json!(0);
}

pub(super) async fn rotate(
    State(db): State<Database>,
    Extension(session): Extension<Verified>,
    Extension(english): Extension<bool>,
    Extension(input): Extension<Input>,
) -> Response {
    let (username, password) = match credentials(&input.0) {
        Ok(pair) => pair,
        Err(response) => return response,
    };
    if std::env::var("DeployEnv").as_deref() == Ok("demo") {
        return PanelJson(
            json!({"code":450,"message":if english {"Unknown error"} else {"未知错误"}}),
        )
        .into_response();
    }
    update_credentials(db, Some(session), username, password, english).await
}

pub(super) async fn initialize(
    State(db): State<Database>,
    Extension(english): Extension<bool>,
    Extension(input): Extension<Input>,
) -> Response {
    let (username, password) = match credentials(&input.0) {
        Ok(pair) => pair,
        Err(response) => return response,
    };
    update_credentials(db, None, username, password, english).await
}

async fn update_credentials(
    db: Database,
    session: Option<Verified>,
    username: String,
    password: String,
    english: bool,
) -> Response {
    if password == "admin" {
        return PanelJson(json!({"code":400,"message":if english {"Password cannot be admin"} else {"密码不能设置为admin"}})).into_response();
    }
    // Perform the expensive KDF off the HTTP loop, outside the SQLite writer
    // transaction. Recheck the caller's live session after the writer lock.
    let Ok(slot) = PASSWORD_SLOT.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let hash = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        hash_password(&password)
    })
    .await;
    let Ok(Some(password)) = hash else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let op = match session {
        Some(session) => Operation::Signed(
            session,
            Change::Rotate {
                username,
                password,
                english,
            },
        ),
        None => Operation::Initialize {
            username,
            hash: password,
            english,
        },
    };
    write(db, op).await
}

fn normalize_device(device: &str, sessions: &mut Value, ms: u64) {
    if let Some(value) = sessions.as_str() {
        *sessions = if value.is_empty() {
            json!([])
        } else {
            json!([{"value":value, "timestamp":ms, "ip":"", "address":"", "platform":device}])
        };
    } else if sessions.is_null() || *sessions == false || *sessions == 0 {
        *sessions = json!([]);
    }
}

fn hash_password(password: &str) -> Option<String> {
    use ring::rand::{SecureRandom, SystemRandom};
    use scrypt::{Params, scrypt};
    let mut salt = [0u8; 16];
    SystemRandom::new().fill(&mut salt).ok()?;
    let hex = |buf: &[u8]| buf.iter().map(|n| format!("{n:02x}")).collect::<String>();
    let salt = hex(&salt);
    let mut key = [0u8; 64];
    scrypt(
        password.as_bytes(),
        salt.as_bytes(),
        &Params::new(14, 8, 1, 64).ok()?,
        &mut key,
    )
    .ok()?;
    Some(format!("scrypt${salt}${}", hex(&key)))
}

pub(crate) fn uuid() -> Option<String> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut id = [0u8; 16];
    SystemRandom::new().fill(&mut id).ok()?;
    id[6] = (id[6] & 0x0f) | 0x40;
    id[8] = (id[8] & 0x3f) | 0x80;
    let hex = data_encoding::HEXLOWER.encode(&id);
    Some(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}
