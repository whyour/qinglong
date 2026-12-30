//! Independent panel dependency API. The caller commits only code 200,
//! atomically with session validation and the durable queue entry.
use super::catalog::{DEP, ids, item};
use super::{Call, Result, invalid};
use crate::panel::operations::success;
use crate::panel::{account::uuid, data::timestamp};
use rusqlite::OptionalExtension;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
mod package;
mod worker;
pub(crate) use worker::{Worker, connect};

const STAMP: &str = "strftime('%Y-%m-%d %H:%M:%f +00:00','now')";
const QUEUED: i64 = 6;
const CANCELLED: i64 = 7;

fn fetch(db: &Connection, id: i64) -> Result<Option<Value>> {
    Ok(db
        .query_row(
            &format!("SELECT {DEP} FROM Dependences WHERE id=?1"),
            [id],
            item,
        )
        .optional()?)
}

fn busy() -> Value {
    json!({"code":409,"message":"Dependency operation in progress"})
}

fn queued(db: &Connection, id: i64) -> Result<Option<bool>> {
    Ok(db
        .query_row(
            "SELECT started FROM RustDependencyQueue WHERE id=?1",
            [id],
            |r| r.get(0),
        )
        .optional()?)
}

fn schedule(db: &Connection, id: i64, remove: bool, force: bool, en: bool) -> Result<()> {
    db.execute(
        "INSERT INTO RustDependencyQueue(id,remove,force,en) VALUES(?1,?2,?3,?4)",
        params![id, remove, force, en],
    )?;
    Ok(())
}

fn save(db: &Connection, c: &Call) -> Result<Value> {
    let update = c.method == "PUT";
    let list = if update {
        std::slice::from_ref(&c.body)
    } else if let Some(list) = c.body.as_array() {
        list.as_slice()
    } else {
        return Ok(invalid());
    };
    let mut results = Vec::with_capacity(list.len());
    for v in list {
        let Some(obj) = v.as_object() else {
            return Ok(invalid());
        };
        if obj
            .keys()
            .any(|k| !matches!(k.as_str(), "type" | "name" | "remark") && !(update && k == "id"))
            || obj.get("remark").is_some_and(|v| !v.is_string())
        {
            return Ok(invalid());
        }
        let Some(kind) = number(&v["type"]) else {
            return Ok(invalid());
        };
        let name = v["name"].as_str().unwrap_or("").trim();
        if !package::valid(&c.data, kind, name) {
            return Ok(invalid());
        }
        let time = timestamp(db)?;
        let remark = v["remark"].as_str();
        let id = if update {
            let Some(id) = number(&v["id"]) else {
                return Ok(invalid());
            };
            if queued(db, id)?.is_some() {
                return Ok(busy());
            }
            let changed=db.execute(&format!("UPDATE Dependences SET name=?1,type=?2,remark=coalesce(?3,remark,''),timestamp=?4,status=?5,log=coalesce(log,'[]'),updatedAt={STAMP} WHERE id=?6"),
                params![name,kind,remark,time,QUEUED,id])?;
            if changed == 0 {
                return Ok(json!({"code":404,"message":"Dependency not found"}));
            }
            id
        } else {
            db.execute(&format!("INSERT INTO Dependences(name,type,remark,timestamp,status,log,createdAt,updatedAt) VALUES(?1,?2,?3,?4,?5,'[]',{STAMP},{STAMP})"),
                params![name,kind,remark.unwrap_or(""),time,QUEUED])?;
            db.last_insert_rowid()
        };
        schedule(db, id, false, false, c.en)?;
        results.push(fetch(db, id)?.ok_or("missing dependency")?);
    }
    Ok(success(if update {
        results.pop().unwrap()
    } else {
        Value::Array(results)
    }))
}

fn number(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str()?.trim().parse().ok())
}

fn refresh(db: &Connection, c: &Call, tail: &str) -> Result<Value> {
    let active = || -> rusqlite::Result<Option<Value>> {
        db.query_row(
            "SELECT id,type,state FROM RustDependencyRefresh WHERE state='running'",
            [],
            crate::record,
        )
        .optional()
    };
    if c.method == "GET" {
        if tail == "/refresh/active" {
            // Only the dependency worker owns the refresh table. In demo
            // there is no active job, even on a volume with a stale row.
            return Ok(success(if crate::panel::demo() {
                Value::Null
            } else {
                active()?.unwrap_or(Value::Null)
            }));
        }
        let id = tail.trim_start_matches("/refresh/");
        if id.len() != 36
            || !id.bytes().enumerate().all(|(i, ch)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    ch == b'-'
                } else {
                    ch.is_ascii_hexdigit()
                }
            })
        {
            return Ok(invalid());
        }
        let job = if crate::panel::demo() {
            None
        } else {
            db.query_row(
                "SELECT id,type,state FROM RustDependencyRefresh WHERE id=?1",
                [id],
                crate::record,
            )
            .optional()?
        };
        return Ok(match job {
            Some(job) => success(job),
            None => json!({"code":404,"message":"Dependency refresh job not found"}),
        });
    }
    let kind = c.body["type"].as_str().unwrap_or_default();
    if !matches!(kind, "nodejs" | "python3") || c.body.as_object().is_none_or(|o| o.len() != 1) {
        return Ok(invalid());
    }
    if let Some(job) = active()? {
        return Ok(if job["type"] == kind {
            success(job)
        } else {
            json!({"code":409,"message":"Another dependency refresh is already running"})
        });
    }
    let id = uuid().ok_or("randomness unavailable")?;
    db.execute(
        "INSERT INTO RustDependencyRefresh(id,type,state) VALUES(?1,?2,'running')",
        params![id, kind],
    )?;
    db.execute("DELETE FROM RustDependencyRefresh WHERE rowid IN (SELECT rowid FROM RustDependencyRefresh ORDER BY rowid DESC LIMIT -1 OFFSET 20)",[])?;
    Ok(success(json!({"id":id,"type":kind,"state":"running"})))
}

pub(super) fn serve(db: &Connection, c: &Call, tail: &str) -> Result<Value> {
    if tail.starts_with("/refresh") {
        return refresh(db, c, tail);
    }
    if tail.is_empty() && matches!(c.method.as_str(), "POST" | "PUT") {
        return save(db, c);
    }
    if !ids(&c.body) {
        return Ok(invalid());
    }
    let values = c.body.to_string();
    let mut docs=db.prepare(&format!("SELECT {DEP} FROM Dependences WHERE id IN (SELECT value FROM json_each(?1)) ORDER BY id"))?
        .query_map([&values],item)?.collect::<rusqlite::Result<Vec<_>>>()?;
    for doc in &mut docs {
        let id = doc["id"].as_i64().ok_or("missing id")?;
        let state = queued(db, id)?;
        if tail == "/cancel" {
            if state == Some(true) {
                db.execute(
                    "UPDATE RustDependencyQueue SET cancelled=1 WHERE id=?1",
                    [id],
                )?;
            } else {
                db.execute("DELETE FROM RustDependencyQueue WHERE id=?1", [id])?;
            }
            db.execute(
                &format!("UPDATE Dependences SET status=?1,updatedAt={STAMP} WHERE id=?2"),
                params![CANCELLED, id],
            )?;
            continue;
        }
        if state == Some(true) {
            return Ok(busy());
        }
        db.execute("DELETE FROM RustDependencyQueue WHERE id=?1", [id])?;
        let remove = c.method == "DELETE";
        let source = doc["type"] == 1 && package::source(doc["name"].as_str().unwrap_or_default());
        if remove && doc["status"] != 1 && !(source && doc["status"] == 2) {
            db.execute("DELETE FROM Dependences WHERE id=?1", [id])?;
            continue;
        }
        db.execute(
            &format!("UPDATE Dependences SET status=?1,log='[]',updatedAt={STAMP} WHERE id=?2"),
            params![QUEUED, id],
        )?;
        schedule(db, id, remove, tail == "/force" || !remove, c.en)?;
        if !remove {
            *doc = fetch(db, id)?.ok_or("missing dependency")?
        }
    }
    Ok(if tail == "/cancel" {
        json!({"code":200})
    } else {
        success(Value::Array(docs))
    })
}

pub(super) fn wait_cancel(db: &Connection, list: &Value) -> Result<bool> {
    use std::time::{Duration, Instant};
    let start = Instant::now();
    let list = list.to_string();
    while db.query_row("SELECT EXISTS(SELECT 1 FROM RustDependencyQueue WHERE cancelled=1 AND id IN (SELECT value FROM json_each(?1)))",[&list],|r|r.get::<_,bool>(0))?{
        if start.elapsed()>Duration::from_secs(5){return Ok(false)}
        std::thread::sleep(Duration::from_millis(30));
    }
    Ok(true)
}
