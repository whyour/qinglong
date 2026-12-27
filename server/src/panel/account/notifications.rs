//! Native panel notifications. No socket, process or database connection
//! stays resident for a channel. Each send uses its own parameter snapshot.
mod providers;
mod transport;

use super::{
    Verified, audit, begin, denied,
    input::{self, Input},
    open_writer,
};
use crate::{Database, PanelJson};
use axum::{
    Extension,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use tokio::sync::Semaphore;

#[derive(Debug)]
struct Failure;
type Sent<T> = Result<T, Failure>;

// Backpressure both background and explicit deliveries on small hosts.
// Login never waits for a slow endpoint and a full queue is audited.
static DELIVERY: Semaphore = Semaphore::const_new(4);

pub(super) fn saved(db: &Connection) -> rusqlite::Result<Option<Value>> {
    let raw: Option<Option<String>> = db
        .query_row(
            "SELECT info FROM Auths WHERE type='notification' LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    raw.map(|data| {
        serde_json::from_str(data.as_deref().unwrap_or("{}"))
            .map_err(|_| rusqlite::Error::InvalidQuery)
    })
    .transpose()
}

pub(super) fn supported(config: &Value) -> bool {
    match config["type"].as_str() {
        None | Some("") => !config["type"].is_number() || config["type"] == 0,
        Some(name) => providers::MODES.contains(&name),
    }
}

fn mode(config: &Value) -> &str {
    config["type"].as_str().unwrap_or("")
}

fn record(db: &mut Connection, title: &str, content: &str, config: &Value, success: bool) {
    if audit::delivery(db, title, content, mode(config), success).is_err() {
        eprintln!("notification audit failed");
    }
}

pub(super) fn background(
    db: &mut Connection,
    title: &'static str,
    content: String,
    en: bool,
    config: Value,
) {
    if mode(&config).is_empty() {
        record(db, title, &content, &config, false);
        return;
    }
    let Ok(slot) = DELIVERY.try_acquire() else {
        record(db, title, &content, &config, false);
        return;
    };
    let Some(path) = db.path().map(PathBuf::from) else {
        record(db, title, &content, &config, false);
        return;
    };
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let ok = providers::deliver(&config, title, &content, en).unwrap_or(false);
        match open_writer(&path) {
            Ok(mut db) => record(&mut db, title, &content, &config, ok),
            Err(_) => eprintln!("notification audit unavailable"),
        }
    });
}

enum Job {
    Send {
        title: String,
        content: String,
        override_config: Option<Value>,
    },
    ScriptLog(Value),
    Save {
        config: Value,
        session: Verified,
    },
}

pub(crate) async fn send(
    State(db): State<Database>,
    Extension(en): Extension<bool>,
    Extension(input): Extension<Input>,
) -> Response {
    let [title, content] = match input::required_fields(&input.0, ["title", "content"], None) {
        Ok(fields) => fields,
        Err(response) => return response,
    };
    dispatch(
        db,
        en,
        Job::Send {
            title,
            content,
            override_config: None,
        },
    )
    .await
}

// Only mounted on the task socket. A caller-supplied channel applies to one
// delivery and must never replace the user's saved notification settings.
pub(crate) async fn script_send(
    State(db): State<Database>,
    Extension(en): Extension<bool>,
    axum::Json(mut request): axum::Json<Value>,
) -> Response {
    let override_config = match request
        .as_object_mut()
        .and_then(|obj| obj.remove("notificationInfo"))
    {
        Some(info) if info.is_object() => Some(info),
        None | Some(Value::Null) => None,
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let [title, content] = match input::required_fields(&request, ["title", "content"], None) {
        Ok(fields) => fields,
        Err(response) => return response,
    };
    dispatch(
        db,
        en,
        Job::Send {
            title,
            content,
            override_config,
        },
    )
    .await
}

pub(crate) async fn script_log(
    State(db): State<Database>,
    axum::Json(entry): axum::Json<Value>,
) -> Response {
    if !entry["success"].is_boolean() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    dispatch(db, false, Job::ScriptLog(entry)).await
}

pub(crate) async fn configure(
    State(db): State<Database>,
    Extension(en): Extension<bool>,
    Extension(input): Extension<Input>,
    Extension(session): Extension<Verified>,
) -> Response {
    if !input.0.is_object() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    dispatch(
        db,
        en,
        Job::Save {
            config: input.0,
            session,
        },
    )
    .await
}

async fn dispatch(db: Database, en: bool, job: Job) -> Response {
    let Ok(slot) = DELIVERY.try_acquire() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let result = tokio::task::spawn_blocking(move || -> rusqlite::Result<Option<Value>> {
        let _slot = slot;
        execute(&db.path, en, job)
    })
    .await;
    match result {
        Ok(Ok(Some(value))) => PanelJson(value).into_response(),
        Ok(Ok(None)) => denied("invalid_token"),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn execute(path: &std::path::Path, en: bool, job: Job) -> rusqlite::Result<Option<Value>> {
    let mut conn = open_writer(path)?;
    match job {
        Job::ScriptLog(entry) => {
            audit::script_delivery(&mut conn, &entry)?;
            Ok(Some(json!({"code":200})))
        }
        Job::Send {
            title,
            content,
            override_config,
        } => {
            let current = match override_config {
                Some(mut config) if mode(&config) == "meowpush" => {
                    // Per-send options override only this provider. Never copy secrets
                    // from another channel or persist a task's overrides.
                    if let Some(defaults) = saved(&conn)?.filter(|v| mode(v) == "meowpush") {
                        for key in ["meowpushKey", "meowpushLevel", "meowpushGroup", "meowpushUrl"] {
                            if config.get(key).is_none() && let Some(v) = defaults.get(key) {
                                config[key] = v.clone();
                            }
                        }
                    }
                    Some(config)
                }
                Some(config) => Some(config),
                None => saved(&conn)?,
            };
            let config = current.as_ref().unwrap_or(&Value::Null);
            let ok = providers::deliver(config, &title, &content, en).unwrap_or(false);
            record(&mut conn, &title, &content, config, ok);
            if current.is_none() {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
            let message = match (ok, en) {
                (true, true) => "Notification sent successfully",
                (true, false) => "通知发送成功",
                (false, true) => "Notification failed, check system settings",
                (false, false) => "通知发送失败，请检查系统设置/通知配置",
            };
            Ok(Some(json!({"code":if ok{200}else{400},"message":message})))
        }
        Job::Save { config, session } => {
            if !mode(&config).is_empty() {
                let (title, body) = if en {
                    (
                        "QingLong",
                        "[JiaoLong] Test notification https://t.me/jiao_long",
                    )
                } else {
                    ("青龙", "【蛟龙】测试通知 https://t.me/jiao_long")
                };
                let result = providers::deliver(&config, title, body, en);
                record(&mut conn, title, body, &config, matches!(result, Ok(true)));
                if !result.map_err(|_| rusqlite::Error::InvalidQuery)? {
                    let message = if en {
                        "Notification failed, check parameters"
                    } else {
                        "通知发送失败，请检查参数"
                    };
                    return Ok(Some(json!({"code":400,"message":message})));
                }
            }
            store(&mut conn, &config, session)
        }
    }
}

// Probe without a database lock. A logout or password change while the
// network call is in progress must prevent the delayed settings write.
fn store(
    db: &mut Connection,
    config: &Value,
    session: Verified,
) -> rusqlite::Result<Option<Value>> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut random = [0; 4];
    SystemRandom::new()
        .fill(&mut random)
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    let code = format!("{:06}", u32::from_le_bytes(random) % 1_000_000);
    let tx = begin(db)?;
    if super::active_account(&tx, &session)?.is_none() {
        return Ok(None);
    }
    let id: Option<i64> = tx
        .query_row(
            "SELECT id FROM Auths WHERE type='notification' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let data = if let Some(id) = id {
        tx.execute(
            "UPDATE Auths SET info=?1,updatedAt=strftime('%Y-%m-%d %H:%M:%f +00:00','now') WHERE id=?2",
            params![config.to_string(),id],
        )?;
        json!({"code":code})
    } else {
        // UserService spreads the Sequelize instance on first create. On
        // SQLite its subsequent returning:true updates only expose the code.
        let stamp: String =
            tx.query_row("SELECT strftime('%Y-%m-%d %H:%M:%f','now')", [], |r| {
                r.get(0)
            })?;
        tx.execute(
            "INSERT INTO Auths(type,info,createdAt,updatedAt) VALUES('notification',?1,?2,?2)",
            params![config.to_string(), format!("{stamp} +00:00")],
        )?;
        let date = format!("{}Z", stamp.replace(' ', "T"));
        let id = tx.last_insert_rowid();
        json!({
            "dataValues":{"id":id,"type":"notification","info":config,"updatedAt":date,"createdAt":date},
            "_previousDataValues":{"type":"notification","info":config,"id":id,"createdAt":date,"updatedAt":date},
            "uniqno":1,"_changed":{},
            "_options":{"isNewRecord":true,"_schema":null,"_schemaDelimiter":""},
            "isNewRecord":false,"code":code
        })
    };
    tx.commit()?;
    Ok(Some(json!({"code":200,"data":data})))
}
