//! Definition changes run on the scheduler owner. An HTTP thread never
//! installs a heap or dispatches a command on its own.
use super::super::{calendar::Calendar, durable, now};
use super::{
    Action, Control, Database, Extension, Input, Paths, Reply, Response, Result, Router, Selection,
    Uri, Writer, manual, post, put, queries, validation,
};
use axum::{http::Method, routing::get};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::path::Path;
mod import;

pub(super) fn routes(app: Router<Database>, base: &str) -> Router<Database> {
    let mut app = app
        .route(
            base,
            get(queries::list).post(change).put(change).delete(change),
        )
        .route(
            &format!("{base}/import"),
            get(import::read).head(|| async { axum::http::StatusCode::OK }),
        )
        .route(&format!("{base}/detail"), get(crate::panel::tasks::detail))
        .route(&format!("{base}/preview"), get(queries::preview))
        .route(&format!("{base}/{{cron}}"), get(queries::one))
        .route(&format!("{base}/labels"), post(change).delete(change));
    for name in ["enable", "disable", "pin", "unpin"] {
        app = app.route(&format!("{base}/{name}"), put(change));
    }
    app
}

#[derive(Clone, Copy)]
enum Op {
    Import,
    Create,
    Update,
    Remove,
    Enable(bool),
    Pin(bool),
    Labels(bool),
}

pub(super) struct Change {
    pub(super) ids: Selection,
    op: Op,
    body: Value,
    en: bool,
}
fn number(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_str()?.trim().parse().ok())
        .filter(|id| id.unsigned_abs() <= 9007199254740991)
}
fn id(v: &Value) -> Option<i64> {
    number(v).filter(|id| *id > 0)
}
fn text(v: &Value) -> bool {
    v.as_str()
        .is_some_and(|s| !s.is_empty() && !s.contains('\0'))
}
fn special(rule: &str) -> bool {
    rule.starts_with("@once") || rule.starts_with("@boot")
}
fn valid(rule: &Value) -> bool {
    rule.as_str()
        .and_then(Calendar::parse)
        .and_then(|c| c.next(now()))
        .is_some()
}
fn invalid(key: &str, msg: &str) -> Response {
    validation(
        "body",
        if key.is_empty() {
            json!([])
        } else {
            json!([key])
        },
        msg,
    )
}
fn definition(v: &mut Value, update: bool) -> std::result::Result<(), Response> {
    let Some(fields) = v.as_object_mut() else {
        return Err(invalid("", "\"value\" must be of type object"));
    };
    for (key, item) in fields.iter_mut() {
        let ok = match key.as_str() {
            "id" if update => id(item).is_some(),
            "command" | "name" => text(item),
            "schedule" => true,
            "labels" => item.is_null() || item.is_array(),
            "task_before" | "task_after" | "work_dir" | "log_name" => {
                item.is_null() || item.as_str().is_some_and(|s| !s.contains('\0'))
            }
            "extra_schedules" => {
                item.is_null()
                    || item
                        .as_array()
                        .is_some_and(|rs| rs.iter().all(|r| valid(&r["schedule"])))
            }
            "skip_if_pending" => {
                if let Some(s) = item.as_str() {
                    if let Ok(b) = s.to_ascii_lowercase().parse::<bool>() {
                        *item = json!(b)
                    }
                }
                item.is_boolean() || item.is_null()
            }
            "max_queue_wait" | "catchup_seconds" | "allow_multiple_instances" | "sub_id" => {
                if let Some(n) = number(item) {
                    *item = json!(n);
                    match key.as_str() {
                        "sub_id" => true,
                        "allow_multiple_instances" => (0..=1).contains(&n),
                        _ => (0..=86400).contains(&n),
                    }
                } else {
                    item.is_null()
                }
            }
            _ => return Err(invalid(key, &format!("\"{key}\" is not allowed"))),
        };
        if !ok {
            return Err(invalid(key, &format!("\"{key}\" is invalid")));
        }
    }
    if !text(&v["command"]) {
        return Err(invalid("command", "\"command\" is required"));
    }
    if update && id(&v["id"]).is_none() {
        return Err(invalid("id", "\"id\" is required"));
    }
    if v["schedule"].as_str().is_some_and(durable::supported) {
        if v["extra_schedules"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
        {
            return Err(invalid(
                "extra_schedules",
                "Special schedules cannot include extra rules",
            ));
        }
        return Ok(());
    }
    if v["schedule"].as_str().is_some_and(special) {
        return Err(Reply::error(409, "Special schedules require the legacy scheduler").response());
    }
    if !valid(&v["schedule"]) {
        return Err(invalid(
            "schedule",
            if text(&v["schedule"]) {
                "无效的定时规则"
            } else {
                "定时规则不能为空"
            },
        ));
    }
    Ok(())
}

async fn change(
    Extension(control): Extension<Control>,
    Extension(writer): Extension<Writer>,
    Extension(input): Extension<Input>,
    Extension(en): Extension<bool>,
    uri: Uri,
    method: Method,
) -> Response {
    let mut body = input.0;
    let op = match (uri.path().rsplit('/').next().unwrap_or(""), method) {
        ("crons", Method::POST) => Op::Create,
        ("crons", Method::PUT) => Op::Update,
        ("crons", Method::DELETE) => Op::Remove,
        ("enable", _) => Op::Enable(true),
        ("disable", _) => Op::Enable(false),
        ("pin", _) => Op::Pin(true),
        ("unpin", _) => Op::Pin(false),
        ("labels", m) => Op::Labels(m == Method::POST),
        _ => unreachable!(),
    };
    let mut ids = Selection::new();
    if matches!(op, Op::Create | Op::Update) {
        if let Err(response) = definition(&mut body, matches!(op, Op::Update)) {
            return response;
        }
        if let Some(n) = id(&body["id"]) {
            ids.insert(n);
        }
    } else {
        let items = if matches!(op, Op::Labels(_)) {
            if !body["labels"]
                .as_array()
                .is_some_and(|labels| !labels.is_empty() && labels.iter().all(text))
                || body.as_object().is_none_or(|o| o.len() != 2)
            {
                return invalid("labels", "\"labels\" must contain strings");
            }
            &body["ids"]
        } else {
            &body
        };
        let Some(items) = items.as_array().filter(|xs| !xs.is_empty()) else {
            return invalid("", "\"value\" must contain at least 1 items");
        };
        for (i, x) in items.iter().enumerate() {
            let n = if matches!(op, Op::Remove) && x.is_object() {
                if !text(&x["script"])
                    || !x
                        .as_object()
                        .unwrap()
                        .iter()
                        .all(|(key, val)| match key.as_str() {
                            "id" | "script" => true,
                            "revision" => number(val).is_some(),
                            "command" => text(val),
                            "sub_id" => val.is_null() || number(val).is_some(),
                            _ => false,
                        })
                {
                    return invalid(&i.to_string(), "Invalid task guard");
                }
                id(&x["id"])
            } else {
                id(x)
            };
            let Some(n) = n else {
                return invalid(&i.to_string(), &format!("\"[{i}]\" must be a number"));
            };
            ids.insert(n);
        }
    }
    control
        .execute(Action::Edit(writer, Change { ids, op, body, en }))
        .await
}

fn current(db: &Connection, n: i64) -> rusqlite::Result<Option<Value>> {
    db.query_row(
        &format!("SELECT {} FROM Crontabs WHERE id=?1", crate::TASK_COLUMNS),
        [n],
        crate::record,
    )
    .optional()
}

fn matches_guard(row: &Value, g: &Value) -> bool {
    let command = row["command"].as_str().unwrap_or("");
    manual::operand(command, true).as_deref() == g["script"].as_str()
        && g.get("command").is_none_or(|v| v == command)
        && g.get("revision")
            .is_none_or(|v| number(v) == row["recovery_from"].as_i64())
        && g.get("sub_id")
            .is_none_or(|v| number(v) == row["sub_id"].as_i64())
}

fn folder(paths: &Paths, row: &Value, n: i64) -> Option<String> {
    let root = paths.db.parent()?.parent()?.join("log");
    let value = row["log_name"].as_str().unwrap_or("");
    if value == "/dev/null" {
        return Some(value.into());
    }
    let relative = if value.is_empty() {
        manual::log_folder(row["command"].as_str()?, n)
    } else {
        if value.encode_utf16().count() > 100
            || value.contains("//")
            || value.split('/').any(|part| matches!(part, "." | ".."))
        {
            return None;
        }
        let path = Path::new(value);
        let name = if path.is_absolute() {
            path.strip_prefix(&root).ok()?.to_str()?
        } else {
            value
        };
        name.trim_end_matches('/').to_owned()
    };
    if relative.is_empty() || !relative.split('/').all(|s| !s.is_empty()&&s!="."&&s!=".."&&s.chars().all(|c|
        c.is_ascii_alphanumeric()||"_-.".contains(c)||matches!(c,'\u{3400}'..='\u{4dbf}'|'\u{4e00}'..='\u{9fff}'|'\u{20000}'..='\u{323af}'))){return None}
    crate::panel::files::mkdir(&root, Path::new(&relative)).ok()?;
    Some(relative)
}

const STAMP: &str = "strftime('%Y-%m-%d %H:%M:%f +00:00','now')";
impl Change {
    pub(super) fn check_spool(&mut self, db: &Connection, current: Option<&str>) -> Result<()> {
        use super::super::production;
        if matches!(self.op, Op::Import) {
            let source = self.body["source"]
                .as_str()
                .ok_or("invalid import source")?;
            if current.unwrap_or_default() != source {
                // A second import may read the old user file just before
                // our first publication renames it. Only accept a replay
                // against the exact installed image. The transaction must
                // still find every requested row, without creating any.
                if current.is_some() && db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM RustCronProduction WHERE id=1 AND installed=?1 AND pending IS NULL)",
                    [current], |row| row.get::<_,bool>(0),
                )? {
                    self.body["replay"]=Value::Bool(true);
                    return Ok(());
                }
                return Err("crontab changed during import".into());
            }
            let keep = self.body["retained"]
                .as_str()
                .ok_or("invalid import remainder")?;
            let external = production::import_external(db, source, keep)?;
            self.body["transfer"] = Value::String(external);
        } else {
            production::external_plan(db, current, false)?;
        }
        Ok(())
    }

    pub(super) fn saved_id(&self, response: &Value) -> Option<i64> {
        match self.op {
            Op::Create | Op::Update => id(&response["data"]["id"]),
            _ => None,
        }
    }

    pub(super) fn log_committed(&self, response: &Value) {
        use crate::panel::operations::system_logs::{event, text};
        let action = match self.op {
            Op::Create => text("创建定时任务", "Task created"),
            Op::Update => text("更新定时任务", "Task updated"),
            Op::Remove => text("删除定时任务", "Tasks deleted"),
            Op::Enable(true) => text("启用定时任务", "Tasks enabled"),
            Op::Enable(false) => text("禁用定时任务", "Tasks disabled"),
            Op::Import => {
                event("info", text("已导入定时任务", "Tasks imported"));
                return;
            }
            Op::Pin(_) | Op::Labels(_) => return,
        };
        if let Some(id) = self.saved_id(response) {
            event("info", &format!("{action} #{id}"));
        } else {
            event("info", &format!("{action} ({})", self.ids.len()));
        }
    }

    pub(super) fn affects_timers(&self) -> bool {
        !matches!(self.op, Op::Pin(_) | Op::Labels(_))
    }
    pub(super) fn apply(&self, tx: &Transaction, paths: &Paths) -> Result<Reply> {
        match self.op {
            Op::Import => return import::apply(tx, paths, &self.body, self.en),
            Op::Create | Op::Update => {
                return match self.save(tx, paths) {
                    Err(err) if matches!(err.downcast_ref::<rusqlite::Error>(),Some(rusqlite::Error::SqliteFailure(e,_)) if e.extended_code==rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE) => {
                        Ok(Reply::error(
                            409,
                            if self.en {
                                "Resource already exists; check for duplicate names or values"
                            } else {
                                "资源已存在，请检查重复的名称或值"
                            },
                        ))
                    }
                    result => result,
                };
            }
            Op::Remove => {
                // Validate every guarded row against the same write snapshot.
                for guard in self
                    .body
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|v| v.is_object())
                {
                    let row = current(tx, id(&guard["id"]).unwrap())?;
                    if !row.is_some_and(|row| matches_guard(&row, guard)) {
                        return Ok(Reply::error(
                            409,
                            if self.en {
                                "The task has changed. Refresh and try again."
                            } else {
                                "任务已修改，请刷新后重试"
                            },
                        ));
                    }
                }
                tx.execute(
                    "DELETE FROM Crontabs WHERE id IN (SELECT value FROM json_each(?1))",
                    [json!(self.ids).to_string()],
                )?;
            }
            Op::Pin(pin) => {
                tx.execute(&format!("UPDATE Crontabs SET isPinned=?1,updatedAt={STAMP} WHERE id IN (SELECT value FROM json_each(?2))"),params![pin,json!(self.ids).to_string()])?;
            }
            Op::Enable(enabled) => {
                let ids = json!(self.ids).to_string();
                if enabled {
                    let mut query=tx.prepare("SELECT schedule FROM Crontabs WHERE id IN (SELECT value FROM json_each(?1)) AND (schedule GLOB '@once*' OR schedule GLOB '@boot*')")?;
                    for row in query.query_map([&ids], |r| r.get::<_, String>(0))? {
                        if !durable::supported(&row?) {
                            return Ok(Reply::error(
                                409,
                                "Special schedules require the legacy scheduler",
                            ));
                        }
                    }
                }
                tx.execute(&format!("UPDATE Crontabs SET isDisabled=?1,saved=1,updatedAt={STAMP},
                    recovery_from=CASE WHEN ?1=0 THEN max(?2,coalesce(recovery_from,0)+1) ELSE recovery_from END
                    WHERE id IN (SELECT value FROM json_each(?3))"),params![!enabled,now(),ids])?;
            }
            Op::Labels(add) => {
                let labels = self.body["labels"].as_array().unwrap();
                let mut update = tx.prepare(&format!(
                    "UPDATE Crontabs SET labels=?1,updatedAt={STAMP} WHERE id=?2"
                ))?;
                for &n in &self.ids {
                    let Some(row) = current(tx, n)? else { continue };
                    let mut values = row["labels"].as_array().cloned().unwrap_or_default();
                    if add {
                        let mut seen = std::collections::HashSet::new();
                        values.extend(labels.iter().cloned());
                        values.retain(|v| seen.insert(v.clone()));
                    } else {
                        values.retain(|v| !labels.contains(v))
                    }
                    update.execute(params![json!(values).to_string(), n])?;
                }
            }
        }
        Ok(Reply::new(json!({"code":200})))
    }

    fn save(&self, tx: &Transaction, paths: &Paths) -> Result<Reply> {
        let mut n = self.ids.first().copied().unwrap_or(0);
        let mut row = if n == 0 {
            json!({})
        } else {
            let Some(row) = current(tx, n)? else {
                return Ok(queries::missing(n));
            };
            row
        };
        row.as_object_mut()
            .unwrap()
            .extend(self.body.as_object().unwrap().clone());
        row["command"] = json!(row["command"].as_str().unwrap().trim());
        if !text(&row["command"]) {
            return Ok(Reply::error(400, "Empty command"));
        }
        let Some(log) = folder(paths, &row, n) else {
            return Ok(Reply::error(400, "Invalid log directory"));
        };
        let stamp = crate::panel::data::timestamp(tx)?;
        let revision = now().max(
            row["recovery_from"]
                .as_i64()
                .unwrap_or_default()
                .saturating_add(1),
        );
        let optional = |k: &str| row[k].as_str();
        let args = params![
            optional("name"),
            optional("command"),
            optional("schedule"),
            stamp,
            row["labels"]
                .as_array()
                .map_or("[]".to_owned(), |a| json!(a).to_string()),
            row["sub_id"].as_i64(),
            row["extra_schedules"]
                .as_array()
                .map(|a| json!(a).to_string()),
            optional("task_before"),
            optional("task_after"),
            log,
            optional("work_dir"),
            row["allow_multiple_instances"].as_i64().unwrap_or_default(),
            row["skip_if_pending"].as_bool().unwrap_or(false),
            row["max_queue_wait"].as_i64().unwrap_or_default(),
            row["catchup_seconds"].as_i64().unwrap_or_default(),
            revision
        ];
        if n == 0 {
            tx.execute(&format!("INSERT INTO Crontabs(name,command,schedule,timestamp,labels,sub_id,extra_schedules,task_before,task_after,log_name,work_dir,allow_multiple_instances,skip_if_pending,max_queue_wait,catchup_seconds,recovery_from,saved,status,isSystem,isDisabled,isPinned,log_path,last_running_time,last_execution_time,createdAt,updatedAt)
              VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,1,1,0,0,0,'',0,0,{STAMP},{STAMP})"),args)?;
            n = tx.last_insert_rowid();
        } else {
            // Runtime fields belong to the execution/receipt writer.
            let mut values = args.to_vec();
            values.push(&n);
            tx.execute(&format!("UPDATE Crontabs SET name=?1,command=?2,schedule=?3,timestamp=?4,labels=?5,sub_id=?6,extra_schedules=?7,task_before=?8,task_after=?9,log_name=?10,work_dir=?11,allow_multiple_instances=?12,skip_if_pending=?13,max_queue_wait=?14,catchup_seconds=?15,recovery_from=?16,saved=1,updatedAt={STAMP} WHERE id=?17"),values.as_slice())?;
        }
        let mut saved = current(tx, n)?;
        if matches!(self.op, Op::Create)
            && let Some(row) = &mut saved
        {
            created_fields(row, &self.body);
        }
        Ok(Reply::new(json!({"code":200,"data":saved})))
    }
}

// Sequelize returns the new instance before a reload. It includes explicit
// nulls and model defaults, but omits undefined attributes. Detail and update
// still return the complete stored row.
fn created_fields(row: &mut Value, input: &Value) {
    if let Some(fields) = row.as_object_mut() {
        for key in ["pid", "queued_token", "last_instance_id"] {
            fields.remove(key);
        }
        for key in [
            "name",
            "sub_id",
            "extra_schedules",
            "task_before",
            "task_after",
            "work_dir",
        ] {
            if input.get(key).is_none() {
                fields.remove(key);
            }
        }
    }
}

#[test]
fn created_task_distinguishes_missing_and_null() {
    let stored = json!({
        "id": 1, "name": null, "labels": [], "pid": null, "queued_token": null,
        "last_instance_id": null, "sub_id": 0, "extra_schedules": [], "task_before": "",
        "task_after": null, "work_dir": null, "skip_if_pending": false, "catchup_seconds": 0
    });
    let mut row = stored.clone();
    let supplied = json!({"sub_id":0,"extra_schedules":[],"task_before":"","work_dir":null});
    created_fields(&mut row, &supplied);
    assert_eq!(
        row,
        json!({
            "id":1,"labels":[],"skip_if_pending":false,"catchup_seconds":0,
            "sub_id":0,"extra_schedules":[],"task_before":"","work_dir":null
        })
    );
    let mut minimal = stored;
    created_fields(&mut minimal, &json!({}));
    assert_eq!(
        minimal,
        json!({"id":1,"labels":[],"skip_if_pending":false,"catchup_seconds":0})
    );
}
