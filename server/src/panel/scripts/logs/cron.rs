//! A viewer pinned to a trigger or instance never falls back to a sibling.
//! Reuse the regular log reader's bounded byte windows and cursor hashes.
use super::super::{Failure, Reply, failure, invalid, query, query_integer, required};
use super::{chunk, file, target};
use crate::panel::scripts::Directory;
use crate::{Database, PanelJson};
use axum::extract::Path as Route;
use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Extension, Router};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::io;
use std::path::Path;
use std::{fs, time::SystemTime};

pub(in crate::panel) fn routes() -> Router<Database> {
    let mut app = Router::new();
    for base in ["/api/crons", "/open/crons"] {
        app = app
            .route(&format!("{base}/{{cron}}/log"), get(read))
            .route(&format!("{base}/{{cron}}/logs"), get(read));
    }
    app.layer(Extension(chunk::Ends::default()))
}

#[derive(Default)]
struct Source {
    path: Option<String>,
    trigger: Option<String>,
    status: i64,
    ignored: bool,
}
fn error(code: StatusCode, message: &str) -> Failure {
    (
        code,
        PanelJson(json!({"code":code.as_u16(),"message":message})),
    )
        .into_response()
}
fn outside() -> Failure {
    error(
        StatusCode::BAD_REQUEST,
        "Log path is outside the log directory",
    )
}
fn lookup(conn: &Connection, id: i64, args: &Value, list: bool) -> Result<Source, Failure> {
    if !list {
        let trigger = if args.get("triggerId").is_some() {
            let trigger = required(args, "query", "triggerId")?;
            if trigger.encode_utf16().count() > 256 {
                return Err(invalid(
                    "query",
                    "triggerId",
                    "\"triggerId\" length must be less than or equal to 256 characters long".into(),
                ));
            }
            Some(trigger)
        } else {
            None
        };
        if args.get("instanceId").is_some() {
            let Some(instance) = args["instanceId"]
                .as_str()
                .and_then(query_integer)
                .filter(|n| *n > 0)
            else {
                return Err(invalid(
                    "query",
                    "instanceId",
                    "\"instanceId\" must be a positive integer".into(),
                ));
            };
            return conn
                .query_row(
                    "SELECT status,log_path FROM RunningInstances WHERE id=?1 AND cron_id=?2",
                    params![instance, id],
                    |r| {
                        Ok(Source {
                            status: if r.get::<_, i64>(0)? == 0 { 0 } else { 1 },
                            path: r.get(1)?,
                            ..Default::default()
                        })
                    },
                )
                .optional()
                .map(|v| {
                    v.unwrap_or(Source {
                        status: 1,
                        ..Default::default()
                    })
                })
                .map_err(|_| failure());
        }
        if let Some(trigger) = trigger {
            let pair=conn.query_row("SELECT CASE state WHEN 'running' THEN 0 WHEN 'queued' THEN 3 ELSE 1 END,log_path
                FROM CronTriggers WHERE id=?1 AND cron_id=?2",params![trigger,id],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(|_|failure())?.unwrap_or((1,None));
            return Ok(Source {
                status: pair.0,
                path: pair.1,
                trigger: Some(trigger.to_owned()),
                ignored: false,
            });
        }
    }
    // A running trigger with a NULL path must mask any earlier completed log.
    conn.query_row("WITH active AS (
        SELECT id,log_path FROM CronTriggers WHERE cron_id=?1 AND state='running' ORDER BY started_at DESC,rowid DESC LIMIT 1
      ), waiting AS (
        SELECT id FROM CronTriggers WHERE cron_id=?1 AND state='queued' ORDER BY observed_at DESC,rowid DESC LIMIT 1
      ) SELECT CASE WHEN EXISTS(SELECT 1 FROM active) THEN 0 WHEN status=1 AND EXISTS(SELECT 1 FROM waiting) THEN 3 ELSE status END,
        CASE WHEN ?2 OR NOT EXISTS(SELECT 1 FROM active) THEN log_path ELSE (SELECT log_path FROM active) END,
        CASE WHEN allow_multiple_instances=1 THEN COALESCE((SELECT id FROM active),(SELECT id FROM waiting)) END,
        log_name IS '/dev/null' FROM Crontabs WHERE id=?1",params![id,list],|r|Ok(Source{
            status:r.get::<_,Option<i64>>(0)?.unwrap_or(1),path:r.get(1)?,trigger:r.get(2)?,ignored:r.get(3)?
        })).optional().map_err(|_|failure())?.ok_or_else(||error(StatusCode::INTERNAL_SERVER_ERROR,&format!("Cron {} not found",json!({"id":id}))))
}
fn listing(root: &Path, path: &str) -> Reply {
    let empty = || Ok(PanelJson(json!({"code":200,"data":[]})));
    if path.is_empty() || path == "/dev/null" {
        return empty();
    }
    let target = target(root, "", path).map_err(|_| outside())?;
    let dir = match Directory::open(root, target.actual.parent().ok_or_else(outside)?) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return empty(),
        Err(_) => return Err(outside()),
    };
    let parent = Path::new(path).parent().unwrap_or(Path::new(""));
    let directory = if parent.as_os_str().is_empty() {
        ".".to_owned()
    } else {
        parent
            .to_string_lossy()
            .replacen(root.to_string_lossy().as_ref(), "", 1)
    };
    let mut items = Vec::new();
    for entry in fs::read_dir(dir.path()).map_err(|_| failure())? {
        let entry = entry.map_err(|_| failure())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let meta = match fs::symlink_metadata(entry.path()) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return Err(failure()),
        };
        let time = meta
            .created()
            .or_else(|_| meta.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH)
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        items.push((time, name));
    }
    items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let data: Vec<_> = items
        .into_iter()
        .map(|(time, name)| {
            json!({"filename":name,"directory":directory,
        "time":time.as_secs() as f64*1000.0+time.subsec_nanos() as f64/1e6})
        })
        .collect();
    Ok(PanelJson(json!({"code":200,"data":data})))
}
fn chunk_response(
    root: &Path,
    doc: Source,
    mut args: Value,
    en: bool,
    cache: &chunk::Ends,
) -> Reply {
    let path = doc.path.as_deref().unwrap_or_default();
    if args.get("previousPath").is_some() && required(&args, "query", "previousPath")? != path {
        chunk::Options::parse(&args)?;
        args.as_object_mut().unwrap().remove("cursor");
        args["offset"] = json!("0");
        let follow = args["follow"]
            .as_str()
            .is_some_and(|v| v.eq_ignore_ascii_case("true"));
        args["tail"] = json!((!follow).to_string());
    }
    let options = chunk::Options::parse(&args)?;
    let placeholder = |status: &str, message: &str| {
        json!({"code":200,"data":message,"logStatus":status,
        "offset":0,"nextOffset":0,"total":0,"truncated":false})
    };
    let mut out = if doc.ignored || path == "/dev/null" {
        placeholder(
            "ignored",
            if en {
                "Log set to ignore"
            } else {
                "日志设置为忽略"
            },
        )
    } else if doc.status == 3 {
        placeholder("running", "")
    } else {
        let handle = if path.is_empty() {
            None
        } else {
            match file(root, "", path) {
                Ok(f) => Some(f),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(_) => return Err(outside()),
            }
        };
        if let Some(handle) = handle {
            let mut body = chunk::read(Some(handle), options, doc.status == 0, cache)?.0;
            body["logStatus"] = json!(if doc.status == 0 {
                "running"
            } else {
                "completed"
            });
            body["logPath"] = json!(path);
            body
        } else if doc.status == 0 {
            placeholder("running", if en { "Running..." } else { "运行中..." })
        } else {
            placeholder(
                "notFound",
                if en {
                    "Log does not exist..."
                } else {
                    "日志不存在..."
                },
            )
        }
    };
    if let Some(trigger) = doc.trigger {
        out["triggerId"] = json!(trigger)
    }
    Ok(PanelJson(out))
}
async fn read(
    State(db): State<Database>,
    Extension(cache): Extension<chunk::Ends>,
    Extension(en): Extension<bool>,
    Route(key): Route<String>,
    uri: Uri,
) -> Reply {
    let id = query_integer(&key)
        .ok_or_else(|| invalid("params", "id", "\"id\" must be a number".into()))?;
    let slot = db
        .slots
        .try_acquire_owned()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
    tokio::task::spawn_blocking(move || {
        let _permit = slot;
        let list = uri.path().ends_with("/logs");
        let args = query(&uri);
        let root = db
            .path
            .parent()
            .and_then(Path::parent)
            .ok_or_else(failure)?
            .join("log");
        let conn = crate::open(&db.path).map_err(|_| failure())?;
        let doc = lookup(&conn, id, &args, list)?;
        drop(conn);
        if list {
            listing(&root, doc.path.as_deref().unwrap_or_default())
        } else {
            chunk_response(&root, doc, args, en, &cache)
        }
    })
    .await
    .map_err(|_| failure())?
}

pub(in crate::panel) fn subscription_log(
    root: &Path,
    path: &str,
    query: &Value,
    list: bool,
) -> Option<Value> {
    if list {
        return listing(root, path).ok().map(|r| r.0);
    }
    let handle = match file(root, "", path) {
        Ok(f) => Some(f),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(_) => return None,
    };
    let mut out = chunk::read(
        handle,
        chunk::Options::parse(query).ok()?,
        false,
        &chunk::Ends::default(),
    )
    .ok()?
    .0;
    out["content"] = out["data"].clone();
    Some(out)
}
