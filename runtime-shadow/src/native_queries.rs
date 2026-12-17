//! Mirror the develop display projection without writing scheduler state.
use super::super::{calendar::Calendar, now, zone};
use super::{Database, Extension, Reply, Response, Uri, validation};
use crate::{TASK_COLUMNS, panel::data::encode_uri, record};
use axum::{
    extract::{Path, State},
    response::IntoResponse,
};
use rusqlite::{Connection, OptionalExtension, params_from_iter, types::Value as Sql};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const STATUS:&str="CASE WHEN EXISTS(SELECT 1 FROM CronTriggers WHERE cron_id=Crontabs.id AND state='running') THEN 0
 WHEN status=1 AND EXISTS(SELECT 1 FROM CronTriggers WHERE cron_id=Crontabs.id AND state='queued') THEN 3 ELSE status END";
fn columns() -> String {
    TASK_COLUMNS.replace(",status,", &format!(",{STATUS} AS status,"))
}
fn params(uri: &Uri) -> BTreeMap<String, String> {
    form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .into_owned()
        .collect()
}
fn upcoming(row: &mut Value, at: i64, cache: &mut BTreeMap<String, Option<i64>>) {
    let next = (|| {
        if row["isDisabled"] == 1 || row["saved"] == false {
            return None;
        }
        let mut first = i64::MAX;
        for s in std::iter::once(&row["schedule"]).chain(
            row["extra_schedules"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|v| &v["schedule"]),
        ) {
            let rule = s.as_str()?;
            let t = *cache
                .entry(rule.to_owned())
                .or_insert_with(|| Calendar::parse(rule)?.next(at));
            first = first.min(t?);
        }
        Some(first)
    })();
    row["nextRunTime"] = json!(next);
}
pub(super) async fn preview(uri: Uri, Extension(en): Extension<bool>) -> Response {
    let args = params(&uri);
    let Some(source) = args.get("schedule").filter(|s| !s.is_empty()) else {
        return validation("query", json!(["schedule"]), "\"schedule\" is required");
    };
    let mut times = vec![];
    if let Some(calendar) = Calendar::parse(source) {
        let mut after = now();
        for _ in 0..3 {
            let Some(t) = calendar.next(after) else { break };
            times.push(t);
            after = t;
        }
    }
    if times.len() != 3 {
        return Reply::error(
            400,
            if en {
                "Invalid cron expression"
            } else {
                "Cron表达式格式有误"
            },
        )
        .response();
    }
    Reply::new(json!({"code":200,"data":{"times":times,"timezone":zone()}})).response()
}
pub(super) fn missing(id: i64) -> Reply {
    Reply::error(500, &format!("Cron {} not found", json!({"id":id})))
}
pub(super) async fn one(State(db): State<Database>, Path(key): Path<String>) -> Response {
    let Ok(id) = key.parse::<i64>() else {
        return validation("params", json!(["id"]), "\"id\" must be a number");
    };
    let result = db
        .read(move |conn| {
            let row = conn
                .query_row(
                    &format!("SELECT {} FROM Crontabs WHERE id=?1", columns()),
                    [id],
                    record,
                )
                .optional()?;
            let Some(mut row) = row else {
                return Ok(missing(id).body);
            };
            upcoming(&mut row, now(), &mut BTreeMap::new());
            Ok(json!({"code":200,"data":row}))
        })
        .await;
    match result {
        Ok(body) => Reply::new(body.0).response(),
        Err(status) => status.into_response(),
    }
}

// Only schema columns, fixed operators and direction keywords can enter SQL.
// Bind every value, including JSON arrays and the encoded search alternative.
fn field(name: &str) -> Option<&str> {
    if name == "status" {
        Some(STATUS)
    } else {
        TASK_COLUMNS.split(',').find(|&s| s == name)
    }
}
#[derive(Default)]
struct Query {
    conditions: Vec<String>,
    order: Vec<String>,
    args: Vec<Sql>,
}
impl Query {
    fn bind(&mut self, value: impl Into<Sql>) -> String {
        self.args.push(value.into());
        format!("?{}", self.args.len())
    }
    fn contains(&mut self, column: &str, s: &str, negative: bool) -> String {
        // Sequelize quotes LIKE values on JSON attributes. The view builder
        // also compares the raw SQLite column, unlike the search box.
        let pattern = |text: &str| {
            let p = format!("%{text}%");
            if matches!(column, "labels" | "extra_schedules") {
                json!(p).to_string()
            } else {
                p
            }
        };
        let a = self.bind(pattern(s));
        let b = self.bind(pattern(&encode_uri(s)));
        if negative {
            format!("({column} NOT LIKE {a} AND {column} NOT LIKE {b})")
        } else {
            format!("({column} LIKE {a} OR {column} LIKE {b})")
        }
    }
    fn filter(&mut self, name: &str, value: &Value, op: &str) -> Option<String> {
        let col = field(name)?;
        if matches!(op, "Reg" | "NotReg") {
            let s = value.as_str()?;
            let not = op == "NotReg";
            let attr = self.contains(col, s, not);
            if matches!(col, "labels" | "extra_schedules") {
                let raw = self.contains(&format!("Crontabs.{col}"), s, not);
                return Some(format!("({attr} OR {raw})"));
            }
            return Some(attr);
        }
        if !matches!(op, "In" | "Nin") {
            return None;
        }
        let values = if value.is_array() {
            value.clone()
        } else {
            json!([value])
        };
        let disabled = values.as_array()?.contains(&json!(2));
        let arg = self.bind(values.to_string());
        let set = format!("(SELECT value FROM json_each({arg}))");
        Some(match (op, name, disabled) {
            ("Nin", "status", true) => {
                format!("(({col} NOT IN {set} OR {col} IS NULL) AND isDisabled<>1)")
            }
            ("Nin", _, _) => format!("({col} NOT IN {set} OR {col} IS NULL)"),
            (_, "status", true) => format!("({col} IN {set} OR isDisabled=1)"),
            (_, "status", false) => format!("({col} IN {set} AND isDisabled=0)"),
            _ => format!("{col} IN {set}"),
        })
    }
    fn sort(&mut self, item: &Value, key: &str) -> Option<()> {
        let col = field(item[key].as_str()?)?;
        let dir = item["type"].as_str()?.to_ascii_uppercase();
        if !matches!(dir.as_str(), "ASC" | "DESC") {
            return None;
        }
        self.order.insert(0, format!("{col} {dir}"));
        Some(())
    }
    fn build(args: &BTreeMap<String, String>) -> Option<Self> {
        let decode = |key: &str| {
            args.get(key)
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .unwrap_or_default()
        };
        let view = decode("queryString");
        let mut q = Self::default();
        let mut parts = Vec::new();
        for item in view["filters"].as_array().into_iter().flatten() {
            parts.push(q.filter(
                item["property"].as_str()?,
                &item["value"],
                item["operation"].as_str()?,
            )?);
        }
        if !parts.is_empty() {
            q.conditions.push(format!(
                "({})",
                parts.join(if view["filterRelation"] == "or" {
                    " OR "
                } else {
                    " AND "
                })
            ))
        }
        if let Some(s) = args.get("searchValue").filter(|s| !s.is_empty()) {
            let mut it = s.split(':');
            let name = it.next()?;
            let mut terms = vec![];
            if matches!(name, "name" | "command" | "schedule" | "label") {
                terms.push(q.contains(
                    if name == "label" { "labels" } else { name },
                    it.next().unwrap_or("undefined"),
                    false,
                ))
            } else {
                for col in ["name", "command", "schedule", "labels"] {
                    terms.push(q.contains(col, s, false))
                }
            }
            q.conditions.push(format!("({})", terms.join(" OR ")))
        }
        if let Some(filters) = decode("filters").as_object() {
            for (name, v) in filters {
                if v.is_null() {
                    continue;
                }
                let term = q.filter(name, v, "In")?;
                q.conditions.push(term);
            }
        }
        for sort in view["sorts"].as_array().into_iter().flatten() {
            q.sort(sort, "property")?
        }
        let sort = decode("sorter");
        if sort["field"].is_string() && sort["type"].is_string() {
            q.sort(&sort, "field")?
        }
        q.order.push(format!(
            "isPinned DESC,isDisabled ASC,{STATUS} ASC,createdAt DESC"
        ));
        Some(q)
    }
    fn read(mut self, db: &mut Connection, page: i64, size: i64) -> rusqlite::Result<Value> {
        let tx = db.transaction()?;
        let mut source = "FROM Crontabs".to_owned();
        if !self.conditions.is_empty() {
            source.push_str(&format!(" WHERE {}", self.conditions.join(" AND ")))
        }
        let common = self.conditions.is_empty() && self.order.len() == 1;
        let order = self.order.join(",");
        let projection = columns();
        let mut sql = format!("SELECT {projection} {source} ORDER BY {order}");
        let mut total = None;
        if page > 0 && size > 0 {
            let count: i64 = if self.conditions.is_empty() {
                tx.prepare_cached("SELECT count(*) FROM Crontabs")?
                    .query_row([], |r| r.get(0))?
            } else {
                tx.query_row(
                    &format!("SELECT count(*) {source}"),
                    params_from_iter(&self.args),
                    |r| r.get(0),
                )?
            };
            total = Some(count);
            let offset = (page - 1).saturating_mul(size);
            if offset >= count {
                tx.commit()?;
                return Ok(json!({"code":200,"data":{"data":[],"total":count}}));
            }
            let limit = format!("LIMIT {} OFFSET {}", self.bind(size), self.bind(offset));
            // Keep commands and hooks out of the offset sorter. For small results
            // the extra page lookup costs more than sorting the projected rows.
            // Custom sorts keep their original plan, including ties on indexed fields.
            if self.order.len() == 1 && count > size.saturating_mul(4) {
                sql = format!(
                    "SELECT {projection} FROM Crontabs WHERE id IN \
                     (SELECT id {source} ORDER BY {order},id ASC {limit}) \
                     ORDER BY {order},id ASC"
                );
            } else {
                sql.push(' ');
                sql.push_str(&limit);
            }
        }
        let collect = |stmt: &mut rusqlite::Statement<'_>| {
            stmt.query_map(params_from_iter(&self.args), record)?
                .collect::<rusqlite::Result<Vec<_>>>()
        };
        // Only cache fixed shapes. Filter values, view definitions and response
        // data must not accumulate across requests on pooled readers.
        let mut rows = if common && total.is_some() && size <= 100 {
            // Count and data must come from one snapshot. Release its shared
            // lock before JSON, date and calendar work on the usual small pages.
            let names: Vec<_> = TASK_COLUMNS.split(',').collect();
            let cells = {
                let mut stmt = tx.prepare_cached(&sql)?;
                let mut cursor = stmt.query(params_from_iter(&self.args))?;
                let mut cells = Vec::new();
                while let Some(row) = cursor.next()? {
                    for col in 0..names.len() {
                        let raw = row.get_ref(col)?;
                        cells.push(match raw {
                            rusqlite::types::ValueRef::Text(_) => {
                                Sql::Text(raw.as_str()?.to_owned())
                            }
                            other => Sql::from(other),
                        });
                    }
                }
                cells
            };
            tx.commit()?;
            cells
                .chunks_exact(names.len())
                .map(|row| crate::project(&names, |i| Ok((&row[i]).into())))
                .collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            let rows = if common {
                collect(&mut *tx.prepare_cached(&sql)?)?
            } else {
                collect(&mut tx.prepare(&sql)?)?
            };
            tx.commit()?;
            rows
        };
        let mut cache = BTreeMap::new();
        let at = now();
        for row in &mut rows {
            upcoming(row, at, &mut cache)
        }
        let total = total.unwrap_or(rows.len() as i64);
        let mut body = json!({"code":200,"data":{"data":null,"total":total}});
        body["data"]["data"] = Value::Array(rows);
        Ok(body)
    }
}
pub(super) async fn list(State(db): State<Database>, uri: Uri) -> Response {
    let args = params(&uri);
    let Some(q) = Query::build(&args) else {
        return Reply::error(400, "Invalid task filter or sort").response();
    };
    let integer = |k: &str| {
        args.get(k)
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or_default()
    };
    let (page, size) = (integer("page"), integer("size"));
    db.read(move |db| q.read(db, page, size))
        .await
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paged_tasks_match_full_projection_across_trigger_changes() -> rusqlite::Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("panel_schema.sql"))?;
        db.execute_batch(
            "WITH RECURSIVE ids(id) AS (VALUES(1) UNION ALL SELECT id+1 FROM ids WHERE id<137)
             INSERT INTO Crontabs(id,name,command,status,saved,isPinned,isDisabled,createdAt,updatedAt)
             SELECT id,'job'||id,'echo '||id,1,0,id%11=0,id%9=0,'2026-01-01','2026-01-01' FROM ids;
             INSERT INTO CronTriggers(id,cron_id,state,source,observed_at) VALUES
             ('a',1,'running','manual',0),('b',1,'queued','manual',0),('c',2,'queued','manual',0);",
        )?;
        for args in [
            BTreeMap::new(),
            BTreeMap::from([("searchValue".into(), "name:job1".into())]),
            BTreeMap::from([("filters".into(), r#"{"status":[0,3]}"#.into())]),
            BTreeMap::from([("sorter".into(), r#"{"field":"name","type":"DESC"}"#.into())]),
        ] {
            let query = || Query::build(&args).unwrap();
            let all = query().read(&mut db, 0, 0)?;
            let rows = all["data"]["data"].as_array().unwrap();
            assert_eq!(all["data"]["total"], rows.len());
            for (i, chunk) in rows.chunks(7).enumerate() {
                let part = query().read(&mut db, i as i64 + 1, 7)?;
                assert_eq!(part["data"]["total"], rows.len());
                assert_eq!(part["data"]["data"].as_array().unwrap(), chunk);
            }
            let empty = query().read(&mut db, i64::MAX, 7)?;
            assert_eq!(empty["data"]["data"], json!([]));
            assert_eq!(empty["data"]["total"], rows.len());
        }
        let status = |db: &mut Connection, page| -> rusqlite::Result<Option<Value>> {
            let result = Query::build(&BTreeMap::new()).unwrap().read(db, page, 20)?;
            Ok(result["data"]["data"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == 1)
                .map(|row| row["status"].clone()))
        };
        assert_eq!(status(&mut db, 1)?, Some(json!(0)));
        db.execute("DELETE FROM CronTriggers WHERE id='a'", [])?;
        assert_eq!(status(&mut db, 1)?, None);
        assert_eq!(status(&mut db, 7)?, Some(json!(3)));
        db.execute("DELETE FROM CronTriggers", [])?;
        assert_eq!(status(&mut db, 1)?, Some(json!(1)));
        Ok(())
    }
}
