//! Catalog query and state transitions for existing develop records.
use super::*;
const DEP: &str = "id,name,type,timestamp,status,log,remark,createdAt,updatedAt";
pub(super) const SUB: &str = "id,name,url,schedule,interval_schedule,type,whitelist,blacklist,status,dependences,extensions,sub_before,sub_after,branch,pull_type,pull_option,pid,is_disabled,log_path,schedule_type,alias,proxy,autoAddCron,autoDelCron,createdAt,updatedAt";
pub(super) fn item(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let mut v = crate::record(row)?;
    for key in ["log", "interval_schedule", "pull_option"] {
        if let Some(s) = v[key].as_str() {
            v[key] = serde_json::from_str(s).map_err(|_| rusqlite::Error::InvalidQuery)?
        }
    }
    Ok(v)
}
pub(super) fn ids(v: &Value) -> bool {
    v.as_array()
        .is_some_and(|a| !a.is_empty() && a.iter().all(|n| n.as_i64().is_some_and(|i| i > 0)))
}
pub(super) fn serve(db: &Connection, c: &Call) -> Result<Value> {
    let dep = c.path.starts_with("/api/dependencies");
    let (table, fields, root) = if dep {
        ("Dependences", DEP, "/api/dependencies")
    } else {
        ("Subscriptions", SUB, "/api/subscriptions")
    };
    let tail = c.path.strip_prefix(root).ok_or("bad catalog")?;
    if c.method == "GET" && tail.is_empty() {
        let pattern = c.params.get("searchValue").cloned().unwrap_or_default();
        let value = format!("%{pattern}%");
        let encoded = format!("%{}%", crate::panel::data::encode_uri(&pattern));
        let mut out = vec![];
        if dep {
            let kind = c
                .params
                .get("type")
                .and_then(|k| ["nodejs", "python3", "linux"].iter().position(|s| s == k));
            let filter = c.params.get("status").filter(|v| !v.is_empty()).map(|s| {
                s.split(',')
                    .filter_map(|n| n.parse::<i64>().ok())
                    .collect::<Vec<_>>()
            });
            let mut query=db.prepare(&format!("SELECT {fields} FROM {table} WHERE (?1='%%' OR name LIKE ?1 OR name LIKE ?2) AND (?3 IS NULL OR type=?3) ORDER BY createdAt DESC"))?;
            for r in query.query_map(params![value, encoded, kind], item)? {
                let r = r?;
                if filter
                    .as_ref()
                    .is_none_or(|s| s.contains(&r["status"].as_i64().unwrap_or(-1)))
                {
                    out.push(r)
                }
            }
        } else {
            let filter = c
                .params
                .get("ids")
                .map(|s| serde_json::from_str::<Vec<i64>>(s))
                .transpose()?;
            let mut query=db.prepare(&format!("SELECT {fields} FROM {table} WHERE (?1='%%' OR name LIKE ?1 OR name LIKE ?2 OR url LIKE ?1 OR url LIKE ?2) ORDER BY is_disabled ASC,createdAt DESC"))?;
            for r in query.query_map(params![value, encoded], item)? {
                let r = r?;
                if filter
                    .as_ref()
                    .is_none_or(|s| s.contains(&r["id"].as_i64().unwrap_or(-1)))
                {
                    out.push(r)
                }
            }
        }
        return Ok(success(Value::Array(out)));
    }
    if c.method == "GET" {
        if dep && tail == "/refresh/active" {
            return Ok(success(Value::Null));
        }
        if dep && tail.starts_with("/refresh/") {
            return Ok(json!({"code":404,"message":"Dependency refresh job not found"}));
        }
        let mut parts = tail.trim_start_matches('/').split('/');
        let id = parts.next().ok_or("id")?.parse::<i64>()?;
        let row = db
            .query_row(
                &format!("SELECT {fields} FROM {table} WHERE id=?1"),
                [id],
                item,
            )
            .optional()?;
        let Some(row) = row else {
            return Ok(json!({"code":404}));
        };
        return Ok(match parts.next() {
            None => success(row),
            Some("logs") if row["log_path"].as_str().unwrap_or("").is_empty() => {
                json!({"code":200})
            }
            Some("log") if row["log_path"].as_str().unwrap_or("").is_empty() => {
                json!({"code":200,"data":"","content":"","offset":0,"nextOffset":0,"total":0,"truncated":false})
            }
            Some(tail @ ("log" | "logs")) => {
                let Some(path) = row["log_path"].as_str() else {
                    return Ok(invalid());
                };
                crate::panel::scripts::subscription_log(
                    &c.data.join("log"),
                    path,
                    &json!(c.params),
                    tail == "logs",
                )
                .unwrap_or_else(invalid)
            }
            _ => unsupported(),
        });
    }
    if dep && c.method == "DELETE" {
        if !ids(&c.body) {
            return Ok(invalid());
        }
        let values = c.body.to_string();
        let results = db
            .prepare(&format!(
                "SELECT {DEP} FROM Dependences WHERE id IN (SELECT value FROM json_each(?1))"
            ))?
            .query_map([&values], item)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        // Never delete an installed package's ledger entry in lieu of uninstalling it.
        if results
            .iter()
            .any(|r| !matches!(r["status"].as_i64(), Some(4 | 7)))
        {
            return Ok(unsupported());
        }
        db.execute(
            "DELETE FROM Dependences WHERE id IN (SELECT value FROM json_each(?1))",
            [values],
        )?;
        return Ok(success(Value::Array(results)));
    }
    if !dep && tail != "/status" {
        return subscriptions::write(db, c, tail);
    }
    if !dep && tail == "/status" {
        let list = &c.body["ids"];
        if !ids(list) {
            return Ok(invalid());
        }
        if db.query_row("SELECT EXISTS(SELECT 1 FROM RustSubscriptionQueue WHERE id IN (SELECT value FROM json_each(?1)))",[list.to_string()],|r|r.get::<_,bool>(0))?{
            return Ok(json!({"code":409,"message":"Subscription is busy"}));
        }
        let Some(status) = c.body["status"]
            .as_str()
            .and_then(|s| s.parse::<u8>().ok())
            .filter(|n| *n < 4)
        else {
            return Ok(invalid());
        };
        let pid = c.body["pid"].as_str().unwrap_or_default();
        if !(pid.is_empty() || pid.parse::<u32>().is_ok()) {
            return Ok(invalid());
        }
        let path = c.body["log_path"].as_str();
        if path.is_some_and(|s| {
            s.starts_with('/') || s.contains(['\\', '\0']) || s.split('/').any(|p| p == "..")
        }) {
            return Ok(invalid());
        }
        let count=db.execute("UPDATE Subscriptions SET status=?1,pid=?2,log_path=coalesce(?3,log_path),updatedAt=strftime('%Y-%m-%d %H:%M:%f +00:00','now') WHERE id IN(SELECT value FROM json_each(?4))",params![status,pid,path,list.to_string()])?;
        return Ok(success(json!([count])));
    }
    Ok(unsupported())
}
