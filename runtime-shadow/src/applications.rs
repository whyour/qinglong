//! OpenService compatibility. Serialize all writers across the old and new
//! processes. Apps and Keyv must become visible together at commit.
#[path = "app_lock.rs"]
pub(in crate::panel) mod app_lock;
#[path = "app_input.rs"]
mod validation;

use super::{Verified, active_account, begin, denied, input::Input, open_writer, uuid};
use crate::{Database, PanelJson, record};
use app_lock::Lock;
use axum::{
    Extension,
    extract::{Path as RoutePath, RawQuery, State},
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::Semaphore;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
static WRITER: Semaphore = Semaphore::const_new(1);
const FIELDS: &str = "id,name,scopes,client_id,client_secret,tokens,createdAt,updatedAt";

enum Action {
    Create(Value),
    Update(f64, Value),
    Reset(f64),
    Remove(Vec<f64>),
    Issue(String, String),
    Initialize,
    SystemToken { renew: bool, minimum: u64 },
}

enum Outcome {
    Success(Option<Value>),
    Denied,
    Revoked,
    InvalidCredentials,
}

pub(in crate::panel) async fn edit(
    State(db): State<Database>,
    Extension(session): Extension<Verified>,
    Extension(en): Extension<bool>,
    Extension(input): Extension<Input>,
    method: Method,
) -> Response {
    match validation::change(method, input.0) {
        Ok(action) => dispatch(db, Some(session), en, action).await,
        Err(error) => error,
    }
}

pub(in crate::panel) async fn reset(
    State(db): State<Database>,
    Extension(session): Extension<Verified>,
    Extension(en): Extension<bool>,
    RoutePath(id): RoutePath<String>,
) -> Response {
    match validation::reset(&id) {
        Ok(action) => dispatch(db, Some(session), en, action).await,
        Err(error) => error,
    }
}

pub(in crate::panel) async fn issue(
    State(db): State<Database>,
    session: Option<Extension<Verified>>,
    Extension(en): Extension<bool>,
    RawQuery(query): RawQuery,
) -> Response {
    match validation::credentials(query.as_deref().unwrap_or("")) {
        Ok(action) => dispatch(db, session.map(|x| x.0), en, action).await,
        Err(error) => error,
    }
}

async fn dispatch(db: Database, session: Option<Verified>, en: bool, action: Action) -> Response {
    let Ok(slot) = WRITER.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let result = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        run(&db.path, session.as_ref(), action)
    })
    .await;
    let error = |status: StatusCode, zh: &str, english: &str| {
        (
            status,
            PanelJson(json!({"code":status.as_u16(),"message":if en{english}else{zh}})),
        )
            .into_response()
    };
    match result {
        Ok(Ok(Outcome::Success(Some(data)))) => {
            PanelJson(json!({"code":200,"data":data})).into_response()
        }
        Ok(Ok(Outcome::Success(None))) => PanelJson(json!({"code":200})).into_response(),
        Ok(Ok(Outcome::InvalidCredentials)) => {
            let message = if en {
                "Invalid client_id or client_secret"
            } else {
                "client_id 或 client_seret 有误"
            };
            PanelJson(json!({"code":400,"message":message})).into_response()
        }
        Ok(Ok(Outcome::Denied)) => error(StatusCode::FORBIDDEN, "暂无权限", "Access denied"),
        Ok(Ok(Outcome::Revoked)) => denied("invalid_token"),
        Ok(Err(e)) if duplicate(e.as_ref()) => error(
            StatusCode::CONFLICT,
            "资源已存在，请检查重复的名称或值",
            "Resource already exists; check for duplicate names or values",
        ),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn duplicate(error: &(dyn std::error::Error + 'static)) -> bool {
    matches!(error.downcast_ref::<rusqlite::Error>(),
        Some(rusqlite::Error::SqliteFailure(err,_))
        if err.extended_code==rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE)
}

fn new_key(len: usize) -> Result<String> {
    const ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ-_";
    let random = SystemRandom::new();
    let mut bytes = vec![0; len];
    loop {
        random
            .fill(&mut bytes)
            .map_err(|_| "randomness unavailable")?;
        for byte in &mut bytes {
            *byte = ALPHABET[(*byte & 63) as usize];
        }
        if bytes.iter().any(u8::is_ascii_digit)
            && bytes.iter().any(u8::is_ascii_uppercase)
            && bytes.iter().any(u8::is_ascii_lowercase)
            && bytes.iter().any(|b| b"-_".contains(b))
        {
            return Ok(String::from_utf8(bytes)?);
        }
    }
}

fn find(db: &Connection, id: f64) -> Result<Option<Value>> {
    Ok(db
        .query_row(
            &format!("SELECT {FIELDS} FROM Apps WHERE id=?1"),
            [id],
            record,
        )
        .optional()?)
}

// Keyv uses json-buffer. Escape leading colons in strings, including custom
// scope names and legacy token fields, without altering the raw database.
fn escape_cache(value: &mut Value) {
    match value {
        Value::String(s) if s.starts_with(':') => s.insert(0, ':'),
        Value::Array(items) => items.iter_mut().for_each(escape_cache),
        Value::Object(obj) => obj.values_mut().for_each(escape_cache),
        _ => {}
    }
}

fn publish(db: &Connection) -> Result<()> {
    let mut stmt = db.prepare(&format!("SELECT {FIELDS} FROM Apps"))?;
    let mut cache = Vec::from(b"{\"value\":[".as_slice());
    for (i, row) in stmt.query_map([], record)?.enumerate() {
        let mut app = row?;
        escape_cache(&mut app);
        if i > 0 {
            cache.push(b',');
        }
        serde_json::to_writer(&mut cache, &app)?;
    }
    cache.extend_from_slice(b"],\"expires\":null}");
    let cache = String::from_utf8(cache)?;
    db.execute("INSERT INTO cache.keyv(key,value) VALUES('keyv:apps',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value WHERE value IS NOT excluded.value",[cache])?;
    Ok(())
}

fn insert(db: &Connection, fields: &Value) -> Result<Value> {
    let name = fields["name"].as_str();
    let scopes = fields.get("scopes").map(Value::to_string);
    db.execute("INSERT INTO Apps(name,scopes,client_id,client_secret,createdAt,updatedAt)
        VALUES(?1,?2,?3,?4,strftime('%Y-%m-%d %H:%M:%f +00:00','now'),strftime('%Y-%m-%d %H:%M:%f +00:00','now'))",
        params![name,scopes,new_key(12)?,new_key(24)?])?;
    let row = find(db, db.last_insert_rowid() as f64)?.ok_or("missing app")?;
    // Unlike a later SELECT, Sequelize create omits unspecified attributes.
    let mut out = json!({"id":row["id"]});
    for field in [
        "name",
        "scopes",
        "client_id",
        "client_secret",
        "updatedAt",
        "createdAt",
    ] {
        if !row[field].is_null() {
            out[field] = row[field].clone();
        }
    }
    out["tokens"] = json!([]);
    Ok(out)
}

fn now_seconds() -> u64 {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    ((ms + 500) / 1000) as u64
}

fn issue_for(db: &Connection, app: &Value, now: u64) -> Result<Value> {
    let expiration = now + 2_592_000;
    let mut tokens: Vec<Value> = app["tokens"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["expiration"].as_u64().is_some_and(|exp| exp >= now))
        .take(5)
        .cloned()
        .collect();
    if tokens.len() == 5 {
        tokens[4]["expiration"] = json!(expiration);
    } else {
        tokens
            .push(json!({"value":uuid().ok_or("randomness unavailable")?,"expiration":expiration}));
    }
    let token = tokens
        .last()
        .and_then(|v| v["value"].as_str())
        .ok_or("invalid token")?;
    db.execute("UPDATE Apps SET tokens=?1,updatedAt=strftime('%Y-%m-%d %H:%M:%f +00:00','now') WHERE id=?2",
        params![serde_json::to_string(&tokens)?,app["id"].as_i64().ok_or("invalid id")?])?;
    Ok(json!({"token":token,"token_type":"Bearer","expiration":expiration}))
}

fn system_app(db: &Connection) -> Result<Option<Value>> {
    Ok(db
        .query_row(
            &format!("SELECT {FIELDS} FROM Apps WHERE name='system' LIMIT 1"),
            [],
            record,
        )
        .optional()?)
}

fn initialize(db: &Connection) -> Result<()> {
    match system_app(db)? {
        None => {
            insert(
                db,
                &json!({"name":"system","scopes":["crons","system","dashboard"]}),
            )?;
        }
        Some(mut app) => {
            let scopes = app["scopes"]
                .as_array_mut()
                .ok_or("invalid system scopes")?;
            if !scopes.iter().any(|s| s == "dashboard") {
                scopes.push(json!("dashboard"));
                db.execute("UPDATE Apps SET scopes=?1,updatedAt=strftime('%Y-%m-%d %H:%M:%f +00:00','now') WHERE name='system'",[serde_json::to_string(scopes)?])?;
            }
        }
    }
    Ok(())
}

fn system_token(db: &Connection, renew: bool, minimum: u64) -> Result<Value> {
    let app = system_app(db)?.ok_or("missing system app")?;
    let now = now_seconds();
    if !renew
        && let Some(current) = app["tokens"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| {
                t["expiration"]
                    .as_u64()
                    .is_some_and(|n| n > now.saturating_add(minimum))
            })
            .min_by_key(|t| std::cmp::Reverse(t["expiration"].as_u64()))
    {
        return Ok(current.clone());
    }
    let issued = issue_for(db, &app, now)?;
    Ok(json!({"value":issued["token"],"expiration":issued["expiration"]}))
}

fn run(path: &Path, session: Option<&Verified>, action: Action) -> Result<Outcome> {
    let dir = path
        .parent()
        .and_then(Path::parent)
        .ok_or("invalid database location")?
        .join("config");
    let lock = Lock::acquire(&dir)?;
    let mut conn = open_writer(path)?;
    let tx = begin(&mut conn)?;
    if let Some(session) = session
        && active_account(&tx, session)?.is_none()
    {
        return Ok(Outcome::Revoked);
    }
    let write_file = matches!(&action, Action::SystemToken { .. });
    let result = match action {
        Action::Create(fields) => Some(insert(&tx, &fields)?),
        Action::Update(id, fields) => {
            if fields["name"] == "system" || find(&tx, id)?.is_some_and(|a| a["name"] == "system") {
                return Ok(Outcome::Denied);
            }
            tx.execute(
                "UPDATE Apps SET name=COALESCE(?1,name),scopes=COALESCE(?2,scopes),
                updatedAt=strftime('%Y-%m-%d %H:%M:%f +00:00','now') WHERE id=?3",
                params![
                    fields["name"].as_str(),
                    fields.get("scopes").map(Value::to_string),
                    id
                ],
            )?;
            let mut item = find(&tx, id)?.unwrap_or(json!({}));
            item["tokens"] = json!([]);
            Some(item)
        }
        Action::Reset(id) => {
            if find(&tx, id)?.is_some_and(|a| a["name"] == "system") {
                return Ok(Outcome::Denied);
            }
            tx.execute("UPDATE Apps SET client_secret=?1,tokens='[]',updatedAt=strftime('%Y-%m-%d %H:%M:%f +00:00','now') WHERE id=?2",
                params![new_key(24)?,id])?;
            find(&tx, id)?
        }
        Action::Remove(ids) => {
            if let Some(app) = system_app(&tx)?
                && app["id"].as_f64().is_some_and(|id| ids.contains(&id))
            {
                return Ok(Outcome::Denied);
            }
            let mut delete = tx.prepare("DELETE FROM Apps WHERE id=?1")?;
            for id in ids {
                delete.execute([id])?;
            }
            None
        }
        Action::Issue(client, secret) => {
            let app = tx
                .query_row(
                    &format!(
                        "SELECT {FIELDS} FROM Apps WHERE client_id=?1 AND client_secret=?2 LIMIT 1"
                    ),
                    params![client, secret],
                    record,
                )
                .optional()?;
            let Some(app) = app else {
                return Ok(Outcome::InvalidCredentials);
            };
            Some(issue_for(&tx, &app, now_seconds())?)
        }
        Action::Initialize => {
            initialize(&tx)?;
            None
        }
        Action::SystemToken { renew, minimum } => Some(system_token(&tx, renew, minimum)?),
    };
    publish(&tx)?;
    lock.check()?;
    tx.commit()?;
    // A file error cannot undo a committed token. Ordinary acquisition rereads
    // the database and republishes the newest valid credential on retry.
    if write_file {
        app_lock::write_token(&dir, &lock, result.as_ref().ok_or("missing token")?)?;
    }
    Ok(Outcome::Success(result))
}

// A 30-day token is due for renewal after 28 days. Derive the deadline
// from the committed credential, so restarts cannot postpone it indefinitely.
const RENEW_BEFORE: u64 = 2 * 86400;
fn publish_current(path: &Path) -> Result<u64> {
    let action = Action::SystemToken {
        renew: false,
        minimum: RENEW_BEFORE,
    };
    let Outcome::Success(Some(token)) = run(path, None, action)? else {
        return Err("system token unavailable".into());
    };
    let expiry = token["expiration"].as_u64().ok_or("invalid expiration")?;
    Ok(expiry
        .saturating_sub(now_seconds())
        .saturating_sub(RENEW_BEFORE)
        .clamp(1, 28 * 86400))
}

pub(crate) fn maintain_system_token(
    path: &Path,
) -> Result<impl Future<Output = ()> + Send + 'static> {
    // First publication must succeed before any tasks can run. A failed
    // refresh retries under the same lock, including after file I/O failure.
    let mut wait = publish_current(path)?;
    let path = path.to_owned();
    Ok(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
            let file = path.clone();
            wait = match tokio::task::spawn_blocking(move || publish_current(&file)).await {
                Ok(Ok(delay)) => delay,
                _ => {
                    eprintln!("system token refresh failed, retrying in 60s");
                    60
                }
            };
        }
    })
}

#[test]
fn system_token_renewal_uses_expiry_and_keeps_cli_semantics() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("panel_schema.sql"))?;
    initialize(&db)?;
    let old = json!({"value":"existing","expiration":now_seconds()+3600});
    db.execute(
        "UPDATE Apps SET tokens=?1 WHERE name='system'",
        [json!([old]).to_string()],
    )?;
    assert!(system_token(&db, false, 0)? == old);
    let new = system_token(&db, false, RENEW_BEFORE)?;
    assert!(new != old);
    assert!(new["expiration"].as_u64().unwrap() >= now_seconds() + 29 * 86400);
    assert!(system_token(&db, false, RENEW_BEFORE)? == new);
    let forced = system_token(&db, true, 0)?;
    assert!(forced != new);
    assert_eq!(
        system_app(&db)?.unwrap()["tokens"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    Ok(())
}

pub(crate) fn system_command(path: &Path, initialize: bool, renew: bool) -> Result<Option<String>> {
    let action = if initialize {
        Action::Initialize
    } else {
        Action::SystemToken { renew, minimum: 0 }
    };
    match run(path, None, action)? {
        Outcome::Success(Some(token)) => {
            Ok(Some(token["value"].as_str().ok_or("missing value")?.into()))
        }
        Outcome::Success(None) if initialize => Ok(None),
        _ => Err("system command failed".into()),
    }
}

#[test]
fn client_credentials_have_the_legacy_alphabet_and_complexity() {
    for len in [12, 24] {
        for _ in 0..24 {
            let text = new_key(len).unwrap();
            assert_eq!(text.len(), len);
            assert!(
                text.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            );
            assert!(text.bytes().any(|b| b"-_".contains(&b)));
        }
    }
}
