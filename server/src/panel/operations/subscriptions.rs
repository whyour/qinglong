//! Subscription writes share the authenticated account transaction. Queue rows
//! are keyed by subscription, independently of cron task IDs.
use super::catalog::{SUB, ids, item};
use super::{Call, Result, invalid, unsupported};
use crate::panel::native::next_subscription;
use crate::panel::operations::success;
use rusqlite::OptionalExtension;
use rusqlite::params_from_iter;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
mod access;
mod cleanup;
pub(super) use cleanup::Cleanup;
pub(super) mod recovery;
mod worker;
pub(crate) use worker::{Worker, connect};

const FIELDS: &[&str] = &[
    "name",
    "url",
    "schedule",
    "interval_schedule",
    "type",
    "whitelist",
    "blacklist",
    "dependences",
    "extensions",
    "sub_before",
    "sub_after",
    "branch",
    "pull_type",
    "pull_option",
    "schedule_type",
    "alias",
    "proxy",
    "autoAddCron",
    "autoDelCron",
];
const STAMP: &str = "strftime('%Y-%m-%d %H:%M:%f +00:00','now')";

fn string<'a>(doc: &'a Value, key: &str) -> &'a str {
    doc[key].as_str().unwrap_or("")
}

fn valid_alias(alias: &str) -> bool {
    alias.encode_utf16().count()<=200 && !alias.starts_with('~')
        && !alias.chars().any(|c| c.is_whitespace() || c.is_control() || c=='\\'
          || matches!(c,'\u{00ad}'|'\u{200b}'..='\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}'))
        && !alias.split('/').any(|s| matches!(s,""|"."|".."))
}

fn interval(doc: &Value) -> Option<i64> {
    let spec = &doc["interval_schedule"];
    let unit = match string(spec, "type") {
        "milliseconds" => 1,
        "seconds" => 1000,
        "minutes" => 60_000,
        "hours" => 3_600_000,
        "days" => 86_400_000,
        _ => return None,
    };
    // The old interval scheduler accepts fractions of the selected unit.
    // Convert before truncating to milliseconds, as Node timers do.
    let value = &spec["value"];
    if let Some(n) = value.as_i64() {
        return n.checked_mul(unit).filter(|n| *n > 0);
    }
    let amount = value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse::<f64>().ok())?;
    let millis = amount * unit as f64;
    (amount >= 1.0 && millis < i64::MAX as f64).then_some(millis as i64)
}

fn ready(doc: &Value) -> bool {
    let url = string(doc, "url");
    (matches!(string(doc, "type"), "file" | "public-repo")
        || (doc["type"] == "private-repo" && access::valid(doc)))
        && !url.is_empty()
        && !url.starts_with('-')
        && !url.contains(['\0', '\r', '\n'])
        && valid_alias(string(doc, "alias"))
}

fn deadline(doc: &Value, at: i64) -> Option<i64> {
    if !ready(doc) || doc["is_disabled"] == 1 {
        return None;
    }
    match string(doc, "schedule_type") {
        "interval" => at.checked_add(interval(doc)?),
        "crontab" => next_subscription(string(doc, "schedule"), at),
        _ => None,
    }
}

fn arm(db: &Connection, doc: &Value, at: i64) -> Result<()> {
    let id = doc["id"].as_i64().ok_or("missing subscription id")?;
    if let Some(due) = deadline(doc, at) {
        db.execute(
            "INSERT INTO RustSubscriptionClock(id,due) VALUES(?1,?2)
          ON CONFLICT(id) DO UPDATE SET due=excluded.due",
            params![id, due],
        )?;
    } else {
        db.execute("DELETE FROM RustSubscriptionClock WHERE id=?1", [id])?;
        if doc["is_disabled"] != 1 {
            eprintln!("No valid schedule for enabled subscription {id}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod interval_tests {
    use super::*;

    #[test]
    fn fractional_intervals_survive_rearming() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE RustSubscriptionClock(id INTEGER PRIMARY KEY,due INTEGER)")?;
        let mut doc = json!({
            "id": 1, "type": "file", "url": "https://example.invalid/test.sh",
            "alias": "test", "schedule_type": "interval", "is_disabled": 0,
            "interval_schedule": {"type": "hours", "value": 1.5}
        });
        let due = || {
            db.query_row("SELECT due FROM RustSubscriptionClock", [], |r| {
                r.get::<_, i64>(0)
            })
            .optional()
        };
        arm(&db, &doc, 1000)?;
        assert_eq!(due()?, Some(5_401_000));
        doc["is_disabled"] = json!(1);
        arm(&db, &doc, 2000)?;
        assert_eq!(due()?, None);
        doc["is_disabled"] = json!(0);
        doc["interval_schedule"] = json!({"type": "seconds", "value": "1.5"});
        arm(&db, &doc, 3000)?;
        assert_eq!(due()?, Some(4500));
        assert!(deadline(&doc, i64::MAX).is_none());
        for bad in [
            json!(0),
            json!(-1),
            json!("NaN"),
            json!("inf"),
            json!(i64::MAX),
        ] {
            doc["interval_schedule"]["value"] = bad;
            assert!(interval(&doc).is_none());
        }
        Ok(())
    }
}

fn find(db: &Connection, id: i64) -> Result<Option<Value>> {
    Ok(db
        .query_row(
            &format!("SELECT {SUB} FROM Subscriptions WHERE id=?1"),
            [id],
            item,
        )
        .optional()?)
}

fn busy(db: &Connection, id: i64) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM RustSubscriptionQueue WHERE id=?1)",
        [id],
        |r| r.get(0),
    )?)
}

fn conflict() -> Value {
    json!({"code":409,"message":"Subscription is busy"})
}

fn save(db: &Connection, c: &Call, at: i64) -> Result<Value> {
    let body = &c.body;
    let updating = c.method == "PUT";
    let Some(fields) = body.as_object() else {
        return Ok(invalid());
    };
    if fields
        .keys()
        .any(|k| !FIELDS.contains(&k.as_str()) && !(updating && k == "id"))
        || !valid_alias(string(body, "alias"))
        || string(body, "url").is_empty()
        || string(body, "type").is_empty()
    {
        return Ok(invalid());
    }
    let mut doc = if updating {
        let Some(id) = body["id"].as_i64() else {
            return Ok(invalid());
        };
        let Some(old) = find(db, id)? else {
            return Ok(json!({"code":404}));
        };
        if busy(db, id)? || old["status"] == 0 || old["status"] == 3 {
            return Ok(conflict());
        }
        old
    } else {
        json!({"status":1,"autoAddCron":0,"autoDelCron":0})
    };
    for (k, value) in fields {
        doc[k] = match k.as_str() {
            "id" => continue,
            "autoAddCron" | "autoDelCron"
                if value.is_boolean() || value.is_null() || value == "" =>
            {
                json!(i64::from(value == true))
            }
            "autoAddCron" | "autoDelCron" => return Ok(invalid()),
            "interval_schedule" | "pull_option"
                if value.is_object() || value.is_null() || value == "" =>
            {
                value.clone()
            }
            "interval_schedule" | "pull_option" => return Ok(invalid()),
            _ if value.is_null() || value.as_str().is_some_and(|s| !s.contains('\0')) => {
                value.clone()
            }
            _ => return Ok(invalid()),
        };
    }
    if !ready(&doc)
        || !matches!(string(&doc, "schedule_type"), "interval" | "crontab")
        || (doc["schedule_type"] == "interval"
            && interval(&doc).and_then(|n| at.checked_add(n)).is_none())
    {
        return Ok(invalid());
    }
    let rule = string(&doc, "schedule");
    if !rule.is_empty() && next_subscription(rule, at).is_none() {
        return Ok(json!({"code":400,"message":"param schedule error"}));
    }
    if string(&doc, "name").is_empty() {
        doc["name"] = doc["alias"].clone();
    }
    let keys: Vec<_> = FIELDS
        .iter()
        .copied()
        .filter(|k| doc.get(k).is_some())
        .collect();
    let mut values = keys
        .iter()
        .map(|k| {
            let v = &doc[*k];
            if matches!(*k, "interval_schedule" | "pull_option") && !v.is_null() {
                json!(v.to_string())
            } else {
                v.clone()
            }
        })
        .collect::<Vec<_>>();
    let sql = if updating {
        values.push(doc["id"].clone());
        let set = keys
            .iter()
            .map(|k| format!("{k}=?"))
            .collect::<Vec<_>>()
            .join(",");
        format!("UPDATE Subscriptions SET {set},updatedAt={STAMP} WHERE id=?")
    } else {
        format!(
            "INSERT INTO Subscriptions({},status,createdAt,updatedAt) VALUES({},1,{STAMP},{STAMP})",
            keys.join(","),
            vec!["?"; keys.len()].join(",")
        )
    };
    let bindings = values
        .drain(..)
        .map(|v| {
            Ok(match v {
                Value::Null => rusqlite::types::Value::Null,
                Value::String(s) => rusqlite::types::Value::Text(s),
                _ => rusqlite::types::Value::Integer(
                    v.as_i64().ok_or("invalid stored subscription number")?,
                ),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    match db.execute(&sql, params_from_iter(bindings)) {
        Err(e) if e.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) => {
            return Ok(json!({"code":409,"message":"Duplicate subscription"}));
        }
        r => {
            r?;
        }
    }
    let id = doc["id"].as_i64().unwrap_or_else(|| db.last_insert_rowid());
    let mut stored = find(db, id)?.ok_or("missing saved subscription")?;
    arm(db, &stored, at)?;
    // Sequelize create returns only attributes supplied to the model.
    if !updating {
        stored.as_object_mut().unwrap().retain(|k, _| {
            doc.get(k).is_some() || matches!(k.as_str(), "id" | "createdAt" | "updatedAt")
        });
    }
    if stored["is_disabled"] != 1 {
        stored["command"] = json!(worker::display(&stored));
    }
    Ok(success(stored))
}

fn enqueue(db: &Connection, id: i64, at: i64) -> Result<()> {
    if db.execute(
        "INSERT OR IGNORE INTO RustSubscriptionQueue(id,queued) VALUES(?1,?2)",
        params![id, at],
    )? == 1
    {
        db.execute(
            &format!("UPDATE Subscriptions SET status=3,pid=NULL,updatedAt={STAMP} WHERE id=?1"),
            [id],
        )?;
    }
    Ok(())
}

pub(super) fn write(db: &Connection, c: &Call, tail: &str) -> Result<Value> {
    let at = worker::millis();
    if tail == "/reconcile" && c.method == "PUT" {
        return recovery::reconcile(db,c,at);
    }
    if tail.is_empty() && matches!(c.method.as_str(), "POST" | "PUT") {
        return save(db, c, at);
    }
    if !ids(&c.body) {
        return Ok(invalid());
    }
    if tail.is_empty() {
        match c.params.get("force").map(String::as_str) {
            None | Some("false" | "true") => (),
            _ => return Ok(invalid()),
        }
    }
    for v in c.body.as_array().unwrap() {
        let id = v.as_i64().unwrap();
        let Some(mut doc) = find(db, id)? else {
            continue;
        };
        let owned = busy(db, id)?;
        if owned
            && db.query_row(
                "SELECT started=2 FROM RustSubscriptionQueue WHERE id=?1",
                [id],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Ok(json!({"code":409,"message":"Unresolved subscription execution"}));
        }
        match tail {
            "/run" => {
                if !ready(&doc) {
                    return Ok(invalid());
                }
                if !owned && (doc["status"] == 0 || doc["status"] == 3) {
                    return Ok(conflict());
                }
                enqueue(db, id, at)?;
            }
            "/stop" => {
                if owned {
                    db.execute(
                        "UPDATE RustSubscriptionQueue SET cancelled=1 WHERE id=?1",
                        [id],
                    )?;
                } else if !doc["pid"].is_null() && doc["pid"] != "" {
                    // Never signal a PID supplied by an untrusted callback or a past owner.
                    return Ok(conflict());
                } else {
                    db.execute(&format!("UPDATE Subscriptions SET status=1,pid=NULL,updatedAt={STAMP} WHERE id=?1"),[id])?;
                }
            }
            "/disable" | "/enable" => {
                let disabled = i64::from(tail == "/disable");
                if disabled == 0 && !ready(&doc) {
                    return Ok(invalid());
                }
                db.execute(
                    &format!(
                        "UPDATE Subscriptions SET is_disabled=?1,updatedAt={STAMP} WHERE id=?2"
                    ),
                    params![disabled, id],
                )?;
                doc["is_disabled"] = json!(disabled);
                arm(db, &doc, at)?;
                if disabled == 1 {
                    db.execute(
                        "UPDATE RustSubscriptionQueue SET pending_due=NULL,
                         cancelled=CASE WHEN started=0 THEN 1 ELSE cancelled END WHERE id=?1",
                        [id],
                    )?;
                }
            }
            "" if c.method == "DELETE" => {
                if owned || doc["status"] == 0 || doc["status"] == 3 {
                    return Ok(conflict());
                }
                db.execute("DELETE FROM RustSubscriptionClock WHERE id=?1", [id])?;
                if c.params.get("force").is_some_and(|s| s == "true") {
                    let active = db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM Crontabs c WHERE c.sub_id=?1 AND
                         (c.status IN (0,3) OR EXISTS(SELECT 1 FROM CronTriggers t
                            WHERE t.cron_id=c.id AND t.state IN ('running','queued'))
                         OR EXISTS(SELECT 1 FROM RunningInstances r WHERE r.cron_id=c.id AND r.status=0)))",
                        [id],
                        |r| r.get::<_, bool>(0),
                    )?;
                    if active {
                        return Ok(conflict());
                    }
                    db.execute("DELETE FROM Crontabs WHERE sub_id=?1", [id])?;
                }
                db.execute("DELETE FROM Subscriptions WHERE id=?1", [id])?;
            }
            _ => return Ok(unsupported()),
        }
    }
    Ok(json!({"code":200}))
}

pub(super) fn wait_for_stop(db: &Connection, c: &Call) -> Result<bool> {
    let start = Instant::now();
    let list = c.body.to_string();
    while db.query_row("SELECT EXISTS(SELECT 1 FROM RustSubscriptionQueue WHERE cancelled=1 AND id IN(SELECT value FROM json_each(?1)))",[&list],|r|r.get::<_,bool>(0))?{
        if start.elapsed()>Duration::from_secs(5){return Ok(false);}
        std::thread::sleep(Duration::from_millis(30));
    }
    Ok(true)
}
