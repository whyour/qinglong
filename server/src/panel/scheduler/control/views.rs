//! View changes are serialized with scheduler writes but never install a timer.
use super::{
    Action, Control, Database, Extension, Input, Reply, Response, Result, Router, Uri, Writer,
    post, put, validation,
};
use axum::http::Method;
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};

pub(super) fn routes(app: Router<Database>, base: &str) -> Router<Database> {
    let mut app = app.route(&format!("{base}/views"), post(edit).put(edit).delete(edit));
    for suffix in ["enable", "disable", "move"] {
        app = app.route(&format!("{base}/views/{suffix}"), put(edit));
    }
    app
}

enum Op {
    Create(Value),
    Update(i64, Value),
    Move { id: i64, from: usize, to: usize },
    Remove(Vec<i64>),
    Toggle(Vec<i64>, bool),
}

pub(super) struct Change {
    op: Op,
    en: bool,
}

fn invalid(field: &str, why: &str) -> Response {
    let keys = json!([field]);
    let key = if field.is_empty() { "value" } else { field };
    validation("body", keys, &format!("\"{key}\" {why}"))
}

fn number(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => crate::panel::scripts::query_integer(&n.to_string()),
        Value::String(s) => crate::panel::scripts::query_integer(s),
        _ => None,
    }
}

fn parse(path: &str, method: Method, v: Value) -> std::result::Result<Op, Response> {
    let suffix = path.rsplit('/').next().unwrap();
    if method == Method::DELETE || matches!(suffix, "enable" | "disable") {
        let values = v
            .as_array()
            .ok_or_else(|| invalid("", "must be an array"))?;
        if values.is_empty() {
            return Err(invalid("", "does not contain 1 required value(s)"));
        }
        let ids = values
            .iter()
            .enumerate()
            .map(|(i, x)| {
                number(x).ok_or_else(|| {
                    validation(
                        "body",
                        json!([i.to_string()]),
                        &format!("\"[{i}]\" must be a number"),
                    )
                })
            })
            .collect::<std::result::Result<Vec<_>, _>>()?;
        return Ok(if suffix == "views" {
            Op::Remove(ids)
        } else {
            Op::Toggle(ids, suffix == "disable")
        });
    }
    let fields = v
        .as_object()
        .ok_or_else(|| invalid("", "must be of type object"))?;
    let field = |name: &str| {
        let item = fields
            .get(name)
            .ok_or_else(|| invalid(name, "is required"))?;
        number(item).ok_or_else(|| invalid(name, "must be a number"))
    };
    let moving = suffix == "move";
    if !moving {
        for key in ["name", "filterRelation"] {
            if key == "name" || fields.contains_key(key) {
                let value = fields.get(key).ok_or_else(|| invalid(key, "is required"))?;
                let text = value
                    .as_str()
                    .ok_or_else(|| invalid(key, "must be a string"))?;
                if text.is_empty() {
                    return Err(invalid(key, "is not allowed to be empty"));
                }
            }
        }
        for key in ["sorts", "filters"] {
            if let Some(item) = fields.get(key)
                && !item.is_array()
                && !(key == "sorts" && item.is_null())
            {
                return Err(invalid(key, "must be an array"));
            }
        }
    }
    for k in fields.keys() {
        let ok = if moving {
            matches!(k.as_str(), "id" | "fromIndex" | "toIndex")
        } else {
            matches!(k.as_str(), "name" | "sorts" | "filters" | "filterRelation")
                || (k == "id" && method == Method::PUT)
        };
        if !ok {
            return Err(invalid(k, "is not allowed"));
        }
    }
    if moving {
        let index = |k| {
            usize::try_from(field(k)?).map_err(|_| invalid(k, "must be greater than or equal to 0"))
        };
        return Ok(Op::Move {
            id: field("id")?,
            from: index("fromIndex")?,
            to: index("toIndex")?,
        });
    }
    if method == Method::POST {
        Ok(Op::Create(v))
    } else {
        Ok(Op::Update(field("id")?, v))
    }
}

async fn edit(
    Extension(control): Extension<Control>,
    Extension(writer): Extension<Writer>,
    Extension(input): Extension<Input>,
    Extension(en): Extension<bool>,
    uri: Uri,
    method: Method,
) -> Response {
    let op = match parse(uri.path(), method, input.0) {
        Ok(op) => op,
        Err(res) => return res,
    };
    control
        .execute(Action::View(writer, Change { op, en }))
        .await
}

const INITIAL: f64 = 4_500_000_000_000_000.0;
const STEP: f64 = 10_000_000_000.0;
const STAMP: &str = "strftime('%Y-%m-%d %H:%M:%f +00:00','now')";

fn precision(n: f64) -> f64 {
    // JS toPrecision(16) rounds a positive half towards the larger value.
    if n >= 1e15 {
        n.round()
    } else {
        format!("{n:.15e}").parse().unwrap_or(n)
    }
}
fn positions(tx: &Transaction) -> rusqlite::Result<Vec<(i64, f64)>> {
    tx.prepare("SELECT id,COALESCE(position,0) FROM CrontabViews ORDER BY position DESC")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
}
fn rebalance(tx: &Transaction, position: f64) -> rusqlite::Result<()> {
    if !(100.0..=INITIAL * 2.0).contains(&precision(position)) {
        let mut update = tx.prepare(&format!(
            "UPDATE CrontabViews SET position=?1,updatedAt={STAMP} WHERE id=?2"
        ))?;
        for (i, (id, _)) in positions(tx)?.into_iter().enumerate() {
            update.execute(params![INITIAL - STEP * (i + 1) as f64, id])?;
        }
    }
    Ok(())
}
fn load(tx: &Transaction, id: i64) -> rusqlite::Result<Option<Value>> {
    tx.query_row(
        &format!(
            "SELECT {} FROM CrontabViews WHERE id=?1",
            crate::VIEW_COLUMNS
        ),
        [id],
        crate::record,
    )
    .optional()
}
fn array_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).filter(|x| !x.is_null()).map(Value::to_string)
}
impl Change {
    pub(super) fn needs_ready(&self) -> bool {
        matches!(self.op, Op::Toggle(..))
    }
    pub(super) fn apply(&self, tx: &Transaction) -> Result<Reply> {
        match self.write(tx) {
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE =>
            {
                Ok(Reply::error(
                    409,
                    if self.en {
                        "Resource already exists; check for duplicate names or values"
                    } else {
                        "资源已存在，请检查重复的名称或值"
                    },
                ))
            }
            other => Ok(other?),
        }
    }
    fn write(&self, tx: &Transaction) -> rusqlite::Result<Reply> {
        let ok = || Reply::new(json!({"code":200}));
        let missing = || {
            Reply::error(
                500,
                if self.en {
                    "Unknown error"
                } else {
                    "未知错误"
                },
            )
        };
        let (id, position) = match &self.op {
            Op::Create(v) => {
                let last = tx
                    .query_row(
                        "SELECT position FROM CrontabViews ORDER BY position ASC LIMIT 1",
                        [],
                        |r| r.get::<_, Option<f64>>(0),
                    )
                    .optional()?
                    .flatten();
                let position = last.filter(|n| *n != 0.0).unwrap_or(INITIAL) / 2.0;
                tx.execute(&format!("INSERT INTO CrontabViews(name,position,isDisabled,filters,sorts,filterRelation,type,createdAt,updatedAt)
                    VALUES(?1,?2,0,?3,?4,?5,2,{STAMP},{STAMP})"),
                    params![v["name"].as_str(),position,array_field(v,"filters"),array_field(v,"sorts"),v["filterRelation"].as_str()])?;
                (tx.last_insert_rowid(), Some(position))
            }
            Op::Update(id, v) => {
                tx.execute(&format!("UPDATE CrontabViews SET name=?2,filters=COALESCE(?3,filters),
                    sorts=CASE WHEN ?4 THEN ?5 ELSE sorts END,filterRelation=COALESCE(?6,filterRelation),
                    isDisabled=COALESCE(isDisabled,0),type=COALESCE(NULLIF(type,0),2),updatedAt={STAMP} WHERE id=?1"),
                    params![id,v["name"].as_str(),array_field(v,"filters"),v.get("sorts").is_some(),array_field(v,"sorts"),v["filterRelation"].as_str()])?;
                (*id, None)
            }
            Op::Move { id, from, to } => {
                let rows = positions(tx)?;
                let Some(&(_, edge)) = rows.get(*to) else {
                    return Ok(missing());
                };
                let up = from > to;
                let target = if *to == 0 || *to == rows.len() - 1 {
                    if up { rows[0].1 * 2.0 } else { edge / 2.0 }
                } else {
                    let adjacent = if up { *to - 1 } else { *to + 1 };
                    (edge + rows[adjacent].1) / 2.0
                };
                tx.execute(
                    &format!(
                        "UPDATE CrontabViews SET position=?1,isDisabled=COALESCE(isDisabled,0),
                    type=COALESCE(NULLIF(type,0),2),updatedAt={STAMP} WHERE id=?2"
                    ),
                    params![precision(target), id],
                )?;
                (*id, Some(target))
            }
            Op::Toggle(ids, disabled) => {
                tx.execute(
                    &format!(
                        "UPDATE CrontabViews SET isDisabled=?1,updatedAt={STAMP}
                    WHERE id IN (SELECT value FROM json_each(?2))"
                    ),
                    params![disabled, json!(ids).to_string()],
                )?;
                return Ok(ok());
            }
            Op::Remove(ids) => {
                tx.execute(
                    "DELETE FROM CrontabViews WHERE id IN (SELECT value FROM json_each(?1))",
                    [json!(ids).to_string()],
                )?;
                return Ok(ok());
            }
        };
        let Some(mut data) = load(tx, id)? else {
            return Ok(missing());
        };
        // Sequelize create omits undefined fields, whereas a subsequent read
        // returns null. Move/create return their value *before* renumbering.
        if let Op::Create(v) = &self.op {
            for key in ["filters", "sorts", "filterRelation"] {
                if v.get(key).is_none() {
                    data.as_object_mut().unwrap().remove(key);
                }
            }
        }
        if let Some(p) = position {
            rebalance(tx, p)?;
        }
        Ok(Reply::new(json!({"code":200,"data":data})))
    }
}
