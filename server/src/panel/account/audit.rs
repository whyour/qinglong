use crate::{ApiResult, Database, PanelJson};
use axum::{extract::State, http::StatusCode};
use rusqlite::{Connection, Result, params};
use serde_json::{Value, json};

// The tie breaker follows findAll's id order and JS's stable timestamp sort.
const LOGIN_ROWS: &str = "SELECT id,info FROM Auths WHERE type='loginLog'
    ORDER BY CAST(json_extract(info,'$.timestamp') AS REAL) DESC, id ASC";

fn prune_logins(db: &Connection) -> Result<()> {
    db.execute(
        &format!(
            "DELETE FROM Auths WHERE id IN (SELECT id FROM ({LOGIN_ROWS}) LIMIT -1 OFFSET 100)"
        ),
        [],
    )?;
    Ok(())
}

fn insert(db: &Connection, kind: &str, info: Value) -> Result<()> {
    db.execute(
        "INSERT INTO Auths(type,info,createdAt,updatedAt) VALUES
    (?1,?2,strftime('%Y-%m-%d %H:%M:%f +00:00','now'),strftime('%Y-%m-%d %H:%M:%f +00:00','now'))",
        params![kind, info.to_string()],
    )?;
    Ok(())
}

pub(super) fn record(
    db: &Connection,
    now: u64,
    ip: &str,
    address: &str,
    device: &str,
    success: bool,
) -> Result<()> {
    insert(
        db,
        "loginLog",
        json!({"timestamp":now,"address":address,"ip":ip,"platform":device,"status":u8::from(!success)}),
    )?;
    prune_logins(db)
}

// Keep the legacy guard for unknown channels until their adapter exists.
pub(super) fn needs_sender(db: &Connection) -> Result<bool> {
    Ok(super::notifications::saved(db)?.is_some_and(|v| !super::notifications::supported(&v)))
}

pub(super) fn notify(
    db: &mut Connection,
    now: u64,
    ip: &str,
    address: &str,
    device: &str,
    success: bool,
    english: bool,
) -> Result<()> {
    let stamp: String = db.query_row(
        "SELECT datetime(?1 / 1000,'unixepoch','localtime')",
        [now],
        |r| r.get(0),
    )?;
    let (title, content) = if english {
        let address = if address == "内网IP" {
            "Private IP"
        } else {
            address
        };
        let result = if success {
            "Login successful"
        } else {
            "login failed"
        };
        (
            "Login Notification",
            format!("You at {stamp} in {address} {device} client {result}, IP:  {ip}"),
        )
    } else {
        let result = if success {
            "登录成功"
        } else {
            "登录失败"
        };
        (
            "登录通知",
            format!("你于{stamp}在{address} {device}端 {result}，ip地址 {ip}"),
        )
    };
    let config = super::notifications::saved(db)?.unwrap_or(Value::Null);
    super::notifications::background(db, title, content, english, config);
    Ok(())
}

fn bounded(text: &str, limit: usize) -> String {
    let chars = text.encode_utf16().take(limit).collect::<Vec<_>>();
    String::from_utf16_lossy(&chars)
}

pub(super) fn delivery(
    db: &mut Connection,
    title: &str,
    content: &str,
    channel: &str,
    success: bool,
) -> Result<()> {
    persist_delivery(db, title, content, channel, success, None)
}

pub(super) fn script_delivery(db: &mut Connection, entry: &Value) -> Result<()> {
    let text = |key: &str| entry[key].as_str().unwrap_or("");
    persist_delivery(
        db,
        text("title"),
        text("content"),
        text("notifyType"),
        entry["success"] == true,
        Some(entry),
    )
}

fn persist_delivery(
    db: &mut Connection,
    title: &str,
    content: &str,
    channel: &str,
    success: bool,
    script: Option<&Value>,
) -> Result<()> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let tx = db.transaction()?;
    let mut info = json!({"timestamp":now,"title":bounded(title,512),"content":bounded(content,8192),
        "status":u8::from(!success),"notifyType":bounded(channel,64),"source":"system","scriptName":""});
    if let Some(entry) = script {
        info["source"] = json!("script");
        info["scriptName"] = json!(bounded(entry["scriptName"].as_str().unwrap_or(""), 512));
        if let Some(id) = entry["taskId"].as_str()
            && (1..=32).contains(&id.len())
            && id.bytes().all(|c| c.is_ascii_digit())
        {
            info["taskId"] = json!(id);
        }
    }
    insert(&tx, "notifyLog", info)?;
    tx.execute(
        "DELETE FROM Auths WHERE type='notifyLog' AND id IN
        (SELECT id FROM Auths WHERE type='notifyLog' ORDER BY id DESC LIMIT -1 OFFSET 200)",
        [],
    )?;
    tx.commit()
}

fn rows(db: &Connection, sql: &str, include_id: bool) -> Result<Vec<Value>> {
    db.prepare(sql)?
        .query_map([], |r| {
            let raw: Option<String> = r.get(1)?;
            let mut data: Value = serde_json::from_str(raw.as_deref().unwrap_or("null"))
                .map_err(|_| rusqlite::Error::InvalidQuery)?;
            if include_id {
                if !data.is_object() {
                    data = json!({});
                }
                data["id"] = json!(r.get::<_, i64>(0)?);
            }
            Ok(data)
        })?
        .collect()
}

pub(crate) async fn login_history(State(db): State<Database>) -> ApiResult {
    let permit = db
        .slots
        .try_acquire_owned()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    tokio::task::spawn_blocking(move || -> Result<PanelJson> {
        let _permit = permit;
        let mut connection = super::open_writer(&db.path)?;
        let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let data = rows(&tx, LOGIN_ROWS, false)?;
        // On first read, return the entire legacy list before truncating it.
        if data.len() > 100 {
            prune_logins(&tx)?;
        }
        tx.commit()?;
        Ok(PanelJson(json!({"code":200,"data":data})))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

pub(crate) async fn notification_history(State(db): State<Database>) -> ApiResult {
    db.read(|db| {
        let data = rows(
            &db,
            "SELECT id,info FROM Auths WHERE type='notifyLog' ORDER BY id DESC LIMIT 200",
            true,
        )?;
        Ok(json!({"code":200,"data":data}))
    })
    .await
}
