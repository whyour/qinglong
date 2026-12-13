//! Task-scoped history. Uncertain exits stay hidden until the receipt ledger
//! has enough evidence. Reads never update the lifecycle or its statistics.
use super::{Database, Path, Response, Router, Uri, validation};
use crate::{panel::scripts::query_integer, record};
use axum::{extract::State, response::IntoResponse, routing::get};
use rusqlite::{Connection, Params, params};
use serde_json::{Value, json};

pub(super) fn routes(app: Router<Database>, base: &str) -> Router<Database> {
    app.route(&format!("{base}/{{cron}}/instances"), get(instances))
        .route(&format!("{base}/{{cron}}/triggers"), get(triggers))
        .route(&format!("{base}/{{cron}}/daily-results"), get(daily))
}

fn input(key: &str, msg: &str) -> Response {
    validation("query", json!([key]), &format!("\"{key}\" {msg}"))
}
fn integer(args: &Value, key: &str, min: i64, max: i64) -> Result<Option<i64>, Response> {
    let Some(v) = args.get(key) else {
        return Ok(None);
    };
    let Some(n) = v.as_str().and_then(query_integer) else {
        return Err(input(key, "must be a number"));
    };
    if n < min {
        return Err(input(
            key,
            &format!("must be greater than or equal to {min}"),
        ));
    }
    if n > max {
        return Err(input(key, &format!("must be less than or equal to {max}")));
    }
    Ok(Some(n))
}
const SAFE: i64 = 9007199254740991;
fn task_id(s: &str) -> Result<i64, Response> {
    query_integer(s)
        .filter(|n| *n > 0)
        .ok_or_else(|| validation("params", json!(["id"]), "\"id\" must be a positive integer"))
}
fn rows(db: &Connection, sql: &str, bind: impl Params) -> rusqlite::Result<Vec<Value>> {
    db.prepare(sql)?.query_map(bind, record)?.collect()
}
const INSTANCES: &str = "SELECT id,cron_id,pid,log_path,started_at,status,
    createdAt AS created,updatedAt AS updated,
    CASE WHEN provisional THEN NULL ELSE finished_at END AS finished_at,
    CASE WHEN provisional THEN NULL ELSE exit_code END AS exit_code
 FROM (SELECT i.*,EXISTS (SELECT 1 FROM CronTriggers t WHERE t.instance_id=i.id
    AND (t.exit_pending=1 OR (t.state='unknown' AND t.reason='restart'))) AS provisional
    FROM RunningInstances i WHERE i.cron_id=?1)";
async fn instances(
    State(db): State<Database>,
    Path(key): Path<String>,
    uri: Uri,
) -> Result<Response, Response> {
    let id = query_integer(&key)
        .ok_or_else(|| validation("params", json!(["id"]), "\"id\" must be a number"))?;
    let args = crate::panel::scripts::query(&uri);
    let mut sql = INSTANCES.to_owned();
    let mut values = vec![rusqlite::types::Value::Integer(id)];
    let mut page = None;
    if args["paged"] == "true" {
        if let Some(ids) = args.get("ids") {
            if args.get("limit").is_some() || args.get("before").is_some() {
                return Err(input("ids", "cannot be combined with pagination"));
            }
            let parsed = ids
                .as_str()
                .and_then(|s| {
                    s.split(',')
                        .map(|v| {
                            if !v.bytes().all(|c| c.is_ascii_digit()) {
                                return None;
                            }
                            v.parse::<i64>().ok()
                        })
                        .collect::<Option<Vec<_>>>()
                })
                .filter(|ids| ids.len() <= 100)
                .ok_or_else(|| input("ids", "must contain up to 100 integer IDs"))?;
            sql.push_str(" WHERE id IN (SELECT value FROM json_each(?2)) ORDER BY id DESC");
            values.push(json!(parsed).to_string().into());
        } else {
            let limit = integer(&args, "limit", 1, 100)?.unwrap_or(25);
            let before = integer(&args, "before", 1, SAFE)?;
            if let Some(bound) = before {
                sql.push_str(" WHERE id < ?");
                values.push(bound.into());
            }
            sql.push_str(" ORDER BY id DESC LIMIT ?");
            values.push((limit + 1).into());
            page = Some(limit as usize);
        }
    } else {
        // Older callers send unrelated query arguments. Only paged=true opts in.
        sql.push_str(" ORDER BY started_at DESC,id DESC");
    }
    Ok(db
        .read(move |conn| {
            let mut items = rows(&conn, &sql, rusqlite::params_from_iter(values))?;
            let mut response = json!({"code":200});
            if let Some(size) = page {
                response["next"] = if items.len() > size {
                    items[size - 1]["id"].clone()
                } else {
                    Value::Null
                };
                items.truncate(size);
            }
            // Sequelize raw reads preserve SQLite timestamp strings.
            for item in &mut items {
                let object = item.as_object_mut().unwrap();
                for (key, name) in [("created", "createdAt"), ("updated", "updatedAt")] {
                    if let Some(value) = object.remove(key) {
                        object.insert(name.into(), value);
                    }
                }
            }
            response["data"] = Value::Array(items);
            Ok(response)
        })
        .await
        .into_response())
}

const TRIGGERS: &str = r#"SELECT id,cron_id,source,state,queue_context,queue_live_context,dequeued_at,scheduled_at,queued_at,started_at,command_started_at,script_started_at,
  CASE WHEN exit_pending=1 OR (state='unknown' AND reason='restart') THEN NULL ELSE finished_at END AS finished_at,
  CASE WHEN exit_pending=1 THEN CASE WHEN EXISTS (SELECT 1 FROM CronExitObservations
    WHERE trigger_id=CronTriggers.id LIMIT 1 OFFSET 1) OR EXISTS (SELECT 1 FROM CronBoundExitConflicts
    WHERE trigger_id=CronTriggers.id) THEN 'exit_conflict' ELSE 'exit_pending' END ELSE reason END AS reason,
  EXISTS(SELECT 1 FROM CronLegacyExitBookings WHERE trigger_id=CronTriggers.id) AS legacy_exit_booking,
  CASE WHEN exit_pending=1 OR (state='unknown' AND reason='restart') THEN NULL ELSE exit_code END AS exit_code,log_path,observed_at FROM CronTriggers WHERE cron_id=?1"#;
async fn triggers(
    State(db): State<Database>,
    Path(key): Path<String>,
    uri: Uri,
) -> Result<Response, Response> {
    let id = task_id(&key)?;
    let args = crate::panel::scripts::query(&uri);
    let limit = integer(&args, "limit", 1, 26)?.unwrap_or(25);
    let offset = integer(&args, "offset", 0, SAFE)?;
    let before = integer(&args, "beforeTime", 0, SAFE)?;
    let cursor = args.get("beforeId");
    if before.is_some() != cursor.is_some()
        || cursor.is_some_and(|v| {
            v.as_str()
                .is_none_or(|s| s.is_empty() || s.encode_utf16().count() > 256)
        })
    {
        return Err(input(
            "beforeId",
            "requires beforeTime and a nonempty cursor",
        ));
    }
    let ids: Vec<_> = form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .filter(|(k, _)| matches!(k.as_ref(), "ids" | "ids[]"))
        .map(|(_, v)| v.into_owned())
        .collect();
    if ids.len() > 25
        || ids
            .iter()
            .any(|x| x.is_empty() || x.encode_utf16().count() > 256)
    {
        return Err(input("ids", "must contain at most 25 nonempty IDs"));
    }
    if [!ids.is_empty(), before.is_some(), offset.is_some()]
        .into_iter()
        .filter(|v| *v)
        .count()
        > 1
    {
        return Err(input("offset", "cannot be combined with a cursor or IDs"));
    }
    let older = cursor.and_then(Value::as_str).map(str::to_owned);
    let wait = args["withQueueWait"] == "true";
    Ok(db
        .read(move |conn| {
            let mut items = if !ids.is_empty() {
                rows(
                    &conn,
                    &format!("{TRIGGERS} AND id IN (SELECT value FROM json_each(?2))"),
                    params![id, json!(ids).to_string()],
                )?
            } else {
                rows(
                    &conn,
                    &format!(
                        "{TRIGGERS} AND (?2 IS NULL OR (observed_at,id)<(?2,?3))
                ORDER BY observed_at DESC,id DESC LIMIT ?4 OFFSET ?5"
                    ),
                    params![id, before, older, limit, offset.unwrap_or_default()],
                )?
            };
            if wait {
                let now = super::super::now();
                for item in &mut items {
                    if item["state"] == "queued"
                        && let Some(start) = item["queued_at"].as_i64()
                    {
                        item["queue_wait_ms"] = json!(
                            item["dequeued_at"]
                                .as_i64()
                                .unwrap_or(now)
                                .saturating_sub(start)
                                .max(0)
                        );
                    }
                }
            }
            Ok(json!({"code":200,"data":items}))
        })
        .await
        .into_response())
}

// Calendar days, not fixed 24-hour windows. SQLite converts each local midnight
// independently, including the two different offsets across a DST transition.
const DAILY: &str = r#"WITH results AS (
    SELECT date(t.finished_at/1000,'unixepoch','localtime') AS day,
      SUM(t.state='finished') AS exitSuccess,SUM(t.state='failed') AS exitFail,
      0 AS bookedSuccess,0 AS bookedFail,0 AS supplement
    FROM CronTriggers t LEFT JOIN RunningInstances i ON i.id=t.instance_id
    WHERE t.cron_id=?1 AND t.finished_at >= unixepoch(date('now','localtime','-6 days'),'utc')*1000 AND t.finished_at < unixepoch(date('now','localtime','1 days'),'utc')*1000
      AND t.reason IS NOT 'spawn' AND t.started_at IS NOT NULL AND t.finished_at>=t.started_at
  AND t.state IN ('finished','failed')
  AND (t.source<>'legacy' OR (
    ((t.state='finished' AND t.exit_code=0) OR (t.state='failed' AND t.exit_code<>0))
    AND NOT EXISTS (SELECT 1 FROM RunningInstances sibling
      LEFT JOIN CronTriggers linked ON linked.instance_id=sibling.id
      WHERE sibling.cron_id=i.cron_id AND sibling.pid=i.pid AND sibling.finished_at=i.finished_at
        AND sibling.id<>i.id AND sibling.status IN (1,3)
        AND (linked.id IS NULL OR (linked.source='legacy' AND linked.owner IS NULL))
        AND (sibling.started_at<>i.started_at OR COALESCE(sibling.log_path,'')<>COALESCE(i.log_path,'')
          OR sibling.status<>i.status OR sibling.exit_code IS NOT i.exit_code OR linked.id IS NOT NULL)))) GROUP BY day
    UNION ALL
    SELECT date,0,0,COALESCE(success_count,0),COALESCE(fail_count,0),untimed_count
    FROM CrontabStats WHERE ref_id=?1 AND date >= date('now','localtime','-6 days') AND date < date('now','localtime','1 days')
  ) SELECT day,SUM(exitSuccess) AS exitSuccess,SUM(exitFail) AS exitFail,
    SUM(bookedSuccess) AS bookedSuccess,SUM(bookedFail) AS bookedFail,SUM(supplement) AS supplement
    FROM results GROUP BY day ORDER BY day DESC"#;
async fn daily(State(db): State<Database>, Path(key): Path<String>) -> Result<Response, Response> {
    let id = task_id(&key)?;
    Ok(db
        .read(move |conn| {
            let items = rows(&conn, DAILY, [id])?;
            Ok(json!({"code":200,"data":items}))
        })
        .await
        .into_response())
}
