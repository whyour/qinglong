//! The authenticated HTTP listener sends commands to the only owner of the
//! timer lock. There is no second listener or unauthenticated IPC endpoint.
use super::{Result, Selection, execution::Paths, manual, stop};
use crate::{
    Database, PanelJson,
    panel::{account::Input, data::Writer},
};
use axum::{
    Extension, Router,
    extract::Path,
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{post, put},
};
use rusqlite::{Connection, TransactionBehavior};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

#[derive(Clone)]
pub(crate) struct Control(mpsc::Sender<Request>);
pub(crate) type Inbox = mpsc::Receiver<Request>;
pub(crate) struct Request {
    action: Action,
    reply: oneshot::Sender<Reply>,
}
enum Action {
    Probe,
    Submit(Writer, Selection),
    Stop(Writer, Selection, Option<i64>, Option<String>, bool),
    Poll(Vec<i64>),
}

pub(super) struct Reply {
    pub(super) body: Value,
    wait: Vec<i64>,
}
impl Reply {
    pub(super) fn new(body: Value) -> Self {
        Self { body, wait: vec![] }
    }
    pub(super) fn wait(body: Value, wait: Vec<i64>) -> Self {
        Self { body, wait }
    }
    pub(super) fn error(code: u16, message: &str) -> Self {
        Self::new(json!({"code":code,"message":message}))
    }
    fn unavailable() -> Self {
        Self::error(503, "Scheduler unavailable")
    }
    fn response(self) -> Response {
        let status = self.body["code"]
            .as_u64()
            .and_then(|v| StatusCode::from_u16(v as u16).ok())
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, PanelJson(self.body)).into_response()
    }
}

pub(crate) fn channel() -> (Control, Inbox) {
    let (tx, rx) = mpsc::channel(64);
    (Control(tx), rx)
}

impl Control {
    async fn call(&self, action: Action) -> Reply {
        let (reply, rx) = oneshot::channel();
        if self.0.try_send(Request { action, reply }).is_err() {
            return Reply::unavailable();
        }
        tokio::time::timeout(Duration::from_secs(5), rx)
            .await
            .ok()
            .and_then(|s| s.ok())
            .unwrap_or_else(Reply::unavailable)
    }
    pub(crate) async fn healthy(&self) -> bool {
        self.call(Action::Probe).await.body["code"] == 200
    }
    async fn execute(&self, action: Action) -> Response {
        let response = self.call(action).await;
        if response.wait.is_empty() {
            return response.response();
        }
        // Poll the original instances, never a replacement with the same task ID.
        let until = tokio::time::Instant::now() + Duration::from_secs(8);
        while tokio::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(60)).await;
            let state = self.call(Action::Poll(response.wait.clone())).await;
            if state.body["code"] != 202 {
                return if state.body["code"] == 200 {
                    response.response()
                } else {
                    state.response()
                };
            }
        }
        Reply::unavailable().response()
    }
}

pub(super) fn handle(
    request: Request,
    db: &mut Connection,
    scope: Option<&Selection>,
    owner: &str,
    ready: bool,
    paths: &Paths,
) -> (bool, bool) {
    let Request { action, reply } = request;
    if reply.is_closed() {
        return (false, false);
    }
    let mut changed = false;
    let result = (|| -> Result<Reply> {
        let (writer, ids) = match &action {
            Action::Probe => {
                return Ok(
                    if ready
                        && db
                            .query_row("SELECT COUNT(*) FROM Crontabs WHERE id=0", [], |r| {
                                r.get::<_, u64>(0)
                            })
                            .is_ok()
                    {
                        Reply::new(json!({"code":200}))
                    } else {
                        Reply::unavailable()
                    },
                );
            }
            Action::Poll(ids) => return stop::poll(db, ids),
            Action::Submit(_, _) if !ready => return Ok(Reply::unavailable()),
            Action::Submit(w, ids) | Action::Stop(w, ids, ..) => (w, ids),
        };
        if scope.is_some_and(|allowed| !ids.is_subset(allowed)) {
            return Ok(Reply::error(409, "Task outside native scheduler selection"));
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !writer.active(&paths.db)? {
            return Ok(Reply::error(401, "Token expired"));
        }
        let response = match &action {
            Action::Submit(..) => Reply::new(manual::submit(&tx, ids, owner)?),
            Action::Stop(_, _, instance, key, en) => {
                stop::request(&tx, ids, *instance, key.as_deref(), *en, paths)?
            }
            _ => unreachable!(),
        };
        if response.body["code"] == 200 && !reply.is_closed() {
            tx.commit()?;
            changed = true;
        }
        Ok(response)
    })()
    .unwrap_or_else(|e| {
        eprintln!("scheduler request failed: {e}");
        Reply::unavailable()
    });
    let _ = reply.send(result);
    (
        changed && matches!(action, Action::Submit(..)),
        changed && matches!(action, Action::Stop(..)),
    )
}
pub(crate) fn routes() -> Router<Database> {
    let mut app = Router::new();
    for base in ["/api/crons", "/open/crons"] {
        app = app
            .route(&format!("{base}/run"), put(batch))
            .route(&format!("{base}/stop"), put(batch))
            .route(
                &format!("{base}/{{cron}}/instances/{{instance}}/stop"),
                post(instance),
            );
    }
    app
}

fn guid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}
pub(super) fn valid_trigger(trigger: &str, id: i64) -> bool {
    trigger
        .rsplit_once('-')
        .is_some_and(|(key, task)| guid(key) && task == id.to_string())
}
fn validation(source: &str, keys: Value, msg: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        PanelJson(
            json!({"statusCode":400,"error":"Bad Request","message":"Validation failed",
        "validation":{(source):{"source":source,"keys":keys,"message":msg}}}),
        ),
    )
        .into_response()
}
async fn batch(
    Extension(control): Extension<Control>,
    Extension(writer): Extension<Writer>,
    Extension(body): Extension<Input>,
    Extension(en): Extension<bool>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let Some(items) = body.0.as_array() else {
        return validation("body", json!([]), "\"value\" must be an array");
    };
    if items.is_empty() {
        return validation(
            "body",
            json!([]),
            "\"value\" does not contain 1 required value(s)",
        );
    }
    let mut ids = Selection::new();
    for (i, item) in items.iter().enumerate() {
        let Some(id) = item
            .as_i64()
            .or_else(|| item.as_str()?.trim().parse().ok())
            .filter(|id| *id > 0 && *id <= 9007199254740991)
        else {
            return validation(
                "body",
                json!([i.to_string()]),
                &format!("\"[{i}]\" must be a number"),
            );
        };
        ids.insert(id);
    }
    let action = if uri.path().ends_with("/run") {
        Action::Submit(writer, ids)
    } else {
        let key = if let Some(header) = headers.get("idempotency-key") {
            let text = header.to_str().unwrap_or("");
            if !guid(text) {
                return validation(
                    "headers",
                    json!(["idempotency-key"]),
                    "\"idempotency-key\" must be a valid GUID",
                );
            }
            Some(text.to_owned())
        } else {
            None
        };
        Action::Stop(writer, ids, None, key, en)
    };
    control.execute(action).await
}

async fn instance(
    Extension(control): Extension<Control>,
    Extension(writer): Extension<Writer>,
    Extension(en): Extension<bool>,
    Path((cron, instance)): Path<(i64, i64)>,
) -> Response {
    control
        .execute(Action::Stop(
            writer,
            Selection::from([cron]),
            Some(instance),
            None,
            en,
        ))
        .await
}

#[test]
fn manual_trigger_ids_are_bound_to_one_task() {
    let id = "00000000-0000-4000-8000-000000000000-17";
    assert!(valid_trigger(id, 17));
    assert!(!valid_trigger(id, 7));
    assert!(!valid_trigger("../bad-17", 17));
}
