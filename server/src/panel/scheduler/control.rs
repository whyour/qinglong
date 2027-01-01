//! The authenticated HTTP listener sends commands to the only owner of the
//! timer lock. There is no second listener or unauthenticated IPC endpoint.
mod history;
mod plans;
mod queries;
mod status;
mod submission;
use submission::Submission;
pub(in crate::panel) use status::execution_id;
mod views;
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
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Notify, mpsc, oneshot, watch};

const CONTROL_CAPACITY: usize = 64;
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

// Readiness is a level, not a command. Concurrent callers share a single
// live observation without using a command slot or caching its result.
#[derive(Default)]
struct Health {
    wake: Arc<Notify>,
    pending: Mutex<Option<watch::Sender<bool>>>,
}

impl Health {
    fn subscribe(&self) -> Option<watch::Receiver<bool>> {
        let mut pending = self.pending.lock().ok()?;
        if let Some(tx) = pending.as_ref() {
            return (tx.receiver_count() < CONTROL_CAPACITY).then(|| tx.subscribe());
        }
        let (tx, rx) = watch::channel(false);
        *pending = Some(tx);
        self.wake.notify_one();
        Some(rx)
    }
}

#[derive(Clone)]
pub(crate) struct Control(mpsc::Sender<Request>, Arc<Health>);
pub(crate) struct Inbox {
    rx: mpsc::Receiver<Request>,
    pending: Option<Request>,
    health: Arc<Health>,
}

impl Request {
    pub(super) fn drain_report(self) -> Option<Self> {
        if matches!(self.action, Action::Report(..)) {
            return Some(self);
        }
        let _ = self.reply.send(Reply::unavailable());
        None
    }

    pub(super) fn single_submission(&self) -> Option<i64> {
        match &self.action {
            Action::Submit(_, ids, _) if ids.len() == 1 => ids.first().copied(),
            _ => None,
        }
    }
}

impl Inbox {
    pub(super) fn health_wake(&self) -> Arc<Notify> {
        self.health.wake.clone()
    }

    // Only take a distinct manual submission already waiting at the front.
    // A duplicate must see the first job's normal overlap/queue decision.
    pub(super) fn next_submission(&mut self, seen: &mut Selection) -> Option<Request> {
        let request = self.pending.take().or_else(|| self.rx.try_recv().ok())?;
        if request
            .single_submission()
            .is_some_and(|id| seen.insert(id))
        {
            return Some(request);
        }
        self.pending = Some(request);
        None
    }

    // probes() has already parked the FIFO head if there was contention.
    // Never dequeue a request before the await: another select branch may
    // win, including an exit which cancels the remaining admission pause.
    pub(super) async fn receive_turn(&mut self, until: Option<tokio::time::Instant>) -> Option<Request> {
        if let Some(deadline) = until
            && self.pending.as_ref().is_some_and(|r| {
                !r.reply.is_closed() && r.single_submission().is_some()
            })
            && deadline > tokio::time::Instant::now()
        {
            tokio::time::sleep_until(deadline).await;
        }
        self.recv().await
    }

    pub(super) async fn recv(&mut self) -> Option<Request> {
        match self.pending.take() {
            Some(r) => Some(r),
            None => self.rx.recv().await,
        }
    }

    // Only service consecutive probes at the head of the FIFO. Do not move
    // mutations across scheduler phases or let a flood of probes stall jobs.
    pub(super) fn probes(
        &mut self,
        db: &Connection,
        ready: bool,
        lease: Option<&super::handoff::Handoff>,
    ) -> Result<()> {
        // Detach before checking the lease and SQLite. A later arrival must
        // see the next observation even if this check blocks on the DB.
        let group = self
            .health
            .pending
            .lock()
            .map_err(|_| "health lock poisoned")?
            .take();
        if let Some(tx) = group
            && !tx.is_closed()
        {
            if let Some(guard) = lease {
                guard.check()?;
            }
            let _ = tx.send(probe(db, ready).body["code"] == 200);
        }
        if self.pending.is_some() {
            return Ok(());
        }
        for _ in 0..8 {
            let Ok(request) = self.rx.try_recv() else {
                break;
            };
            if request.reply.is_closed() {
                continue;
            }
            if !matches!(request.action, Action::Probe) {
                self.pending = Some(request);
                break;
            }
            if let Some(guard) = lease {
                guard.check()?;
            }
            let _ = request.reply.send(probe(db, ready));
        }
        Ok(())
    }
}

// Preserve the public health response. Record a bounded diagnostic only
// when the scheduler really rejected a probe, without SQL or credentials.
fn probe_failure(reason: &'static str) -> Reply {
    use std::{sync::Mutex, time::Instant};
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    if let Ok(mut last) = LAST.try_lock()
        && last.is_none_or(|at| at.elapsed() >= Duration::from_secs(15))
    {
        *last = Some(Instant::now());
        eprintln!("scheduler health unavailable: {reason}");
    }
    Reply::unavailable()
}

fn probe(db: &Connection, ready: bool) -> Reply {
    if !ready {
        return probe_failure("schedule not ready");
    }
    match db
        .prepare_cached("SELECT COUNT(*) FROM Crontabs WHERE id=0")
        .and_then(|mut stmt| stmt.query_row([], |r| r.get::<_, u64>(0)))
    {
        Ok(_) => Reply::new(json!({"code":200})),
        Err(e) if matches!(
            e.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
        ) => probe_failure("database busy"),
        Err(_) => probe_failure("database read failed"),
    }
}

#[test]
fn probe_checks_the_live_schedule_and_recovers_when_the_lock_is_released() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("health.sqlite");
    let writer = Connection::open(&path)?;
    writer.execute_batch("PRAGMA journal_mode=DELETE; CREATE TABLE Crontabs(id INTEGER PRIMARY KEY)")?;
    let reader = Connection::open(&path)?;
    reader.busy_timeout(Duration::ZERO)?;
    assert_eq!(probe(&reader, true).body["code"], 200);
    writer.execute_batch("BEGIN EXCLUSIVE")?;
    assert_eq!(probe(&reader, true).body["code"], 503);
    writer.execute_batch("ROLLBACK")?;
    assert_eq!(probe(&reader, false).body["code"], 503);
    assert_eq!(probe(&reader, true).body["code"], 200);
    Ok(())
}

#[tokio::test]
async fn live_health_shares_one_check_without_displacing_commands() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch("CREATE TABLE Crontabs(id INTEGER PRIMARY KEY)")?;
    let (control, mut inbox) = channel();
    let mut replies = Vec::new();
    for id in 0..64 {
        let (reply, rx) = oneshot::channel();
        let action = Action::Poll(vec![id]);
        assert!(control.0.try_send(Request { action, reply }).is_ok());
        replies.push(rx);
    }
    assert_eq!(control.call(Action::Poll(vec![64])).await.body["code"], 503);
    let wake = inbox.health_wake();
    let (one, two, ()) = tokio::join!(
        biased;
        control.healthy(),
        control.healthy(),
        async {
            wake.notified().await;
            inbox.probes(&db, true, None).unwrap();
        }
    );
    assert!(one && two);
    // A parked FIFO head must not hide a failed check or reuse old success.
    for ready in [false, true] {
        let (ok, ()) = tokio::join!(control.healthy(), async {
            wake.notified().await;
            inbox.probes(&db, ready, None).unwrap();
        });
        assert_eq!(ok, ready);
    }
    db.execute_batch("DROP TABLE Crontabs")?;
    let (ok, ()) = tokio::join!(control.healthy(), async {
        wake.notified().await;
        inbox.probes(&db, true, None).unwrap();
    });
    assert!(!ok);
    for id in 0..64 {
        assert!(matches!(inbox.recv().await.unwrap().action, Action::Poll(ids) if ids == [id]));
    }
    drop(inbox);
    assert!(!control.healthy().await);
    Ok(())
}

#[tokio::test]
async fn cancelled_probe_group_is_bounded_and_does_not_cache_success() -> Result<()> {
    let (control, mut inbox) = channel();
    let listeners: Vec<_> = (0..64).map(|_| control.1.subscribe().unwrap()).collect();
    assert!(control.1.subscribe().is_none());
    drop(listeners);
    let db = Connection::open_in_memory()?;
    inbox.probes(&db, true, None)?;
    let mut first = control.1.subscribe().unwrap();
    inbox.probes(&db, false, None)?;
    first.changed().await?;
    assert!(!*first.borrow());
    let mut next = control.1.subscribe().unwrap();
    db.execute_batch("CREATE TABLE Crontabs(id INTEGER PRIMARY KEY)")?;
    inbox.probes(&db, true, None)?;
    next.changed().await?;
    assert!(*next.borrow());
    Ok(())
}

#[tokio::test]
async fn manual_batches_stop_at_the_first_duplicate_or_other_action() {
    let (control, mut inbox) = channel();
    let submit = |id| {
        Action::Submit(
            Writer::App {
                token: String::new(),
                scope: "crons",
            },
            Selection::from([id]),
            Submission::new(false),
        )
    };
    let mut replies = vec![];
    for action in [submit(2), submit(1), Action::Probe, submit(3)] {
        let (reply, rx) = oneshot::channel();
        assert!(control.0.try_send(Request { action, reply }).is_ok());
        replies.push(rx);
    }
    let mut seen = Selection::from([1]);
    assert_eq!(
        inbox
            .next_submission(&mut seen)
            .unwrap()
            .single_submission(),
        Some(2)
    );
    assert!(inbox.next_submission(&mut seen).is_none());
    assert_eq!(inbox.recv().await.unwrap().single_submission(), Some(1));
    assert!(inbox.next_submission(&mut seen).is_none());
    assert!(matches!(inbox.recv().await.unwrap().action, Action::Probe));
    assert_eq!(inbox.recv().await.unwrap().single_submission(), Some(3));
}

#[tokio::test]
async fn probes_preserve_fifo_readiness_and_live_database_checks() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch("CREATE TABLE Crontabs(id INTEGER PRIMARY KEY)")?;
    let (control, mut inbox) = channel();
    let send = |action| {
        let (reply, rx) = oneshot::channel();
        assert!(control.0.try_send(Request { action, reply }).is_ok());
        rx
    };
    let head = send(Action::Probe);
    let _poll = send(Action::Poll(vec![42]));
    let mut tail = send(Action::Probe);
    inbox.probes(&db, true, None)?;
    assert_eq!(head.await?.body["code"], 200);
    inbox.probes(&db, true, None)?;
    assert!(matches!(
        tail.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    assert!(matches!(inbox.recv().await.unwrap().action,Action::Poll(ids) if ids == [42]));
    inbox.probes(&db, false, None)?;
    assert_eq!(tail.await?.body["code"], 503);
    db.execute_batch("DROP TABLE Crontabs")?;
    let stale = send(Action::Probe);
    inbox.probes(&db, true, None)?;
    assert_eq!(stale.await?.body["code"], 503);
    Ok(())
}
pub(crate) struct Request {
    action: Action,
    reply: oneshot::Sender<Reply>,
}
enum Action {
    Probe,
    Edit(Writer, plans::Change),
    View(Writer, views::Change),
    Report(Writer, Box<status::Report>),
    Submit(Writer, Selection, Arc<Submission>),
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
    let (tx, rx) = mpsc::channel(CONTROL_CAPACITY);
    let health = Arc::new(Health::default());
    (
        Control(tx, health.clone()),
        Inbox { rx, pending: None, health },
    )
}

impl Control {
    async fn call(&self, action: Action) -> Reply {
        let is_probe = matches!(&action, Action::Probe);
        let submission = match &action {
            Action::Submit(_, _, gate) => Some(gate.clone()),
            _ => None,
        };
        let unavailable = |reason| {
            if is_probe { probe_failure(reason) } else { Reply::unavailable() }
        };
        let (reply, rx) = oneshot::channel();
        if let Err(err) = self.0.try_send(Request { action, reply }) {
            return unavailable(match err {
                mpsc::error::TrySendError::Closed(_) => "channel closed",
                mpsc::error::TrySendError::Full(_) => "queue full",
            });
        }
        if let Some(gate) = submission {
            return gate.receive(rx).await;
        }
        match tokio::time::timeout(REPLY_TIMEOUT, rx).await {
            Ok(Ok(response)) => response,
            Ok(Err(_)) => unavailable("reply dropped"),
            Err(_) => unavailable("reply timeout"),
        }
    }
    pub(crate) async fn healthy(&self) -> bool {
        if crate::panel::demo() || super::draining() {
            return self.call(Action::Probe).await.body["code"] == 200;
        }
        let Some(mut result) = self.1.subscribe() else {
            probe_failure("too many concurrent probes");
            return false;
        };
        tokio::select! {
            _ = self.0.closed() => false,
            reply = tokio::time::timeout(REPLY_TIMEOUT, result.changed()) => match reply {
                Ok(Ok(())) => *result.borrow(),
                Ok(Err(_)) => false,
                Err(_) => {
                    probe_failure("reply timeout");
                    false
                }
            },
        }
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

// Reject an existing conflict before changing the job or swapping the
// timer heap. Publication still checks the spool again before rename.
pub(super) fn preflight(
    mut request: Request,
    db: &Connection,
    spool: Option<&super::spool::Spool>,
) -> Option<Request> {
    if let Action::Edit(_, change) = &mut request.action
        && change.affects_timers()
        && super::production::enabled()
        && let Some(system) = spool
        && let Err(err) = system
            .read()
            .and_then(|text| change.check_spool(db, text.as_deref()))
    {
        eprintln!("scheduler refused conflicting crontab edit: {err}");
        let _ = request.reply.send(Reply::error(
            409,
            "System crontab conflict. Restore the managed pulse block before editing tasks.",
        ));
        return None;
    }
    Some(request)
}

pub(super) fn handle(
    request: Request,
    db: &mut Connection,
    scope: &mut Selection,
    all: bool,
    timers: &mut super::Timers,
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
        if crate::panel::demo()
            && !matches!(&action, Action::Probe | Action::Edit(..) | Action::View(..))
        {
            return Ok(Reply::error(403, "Demo mode"));
        }
        let (writer, ids) = match &action {
            Action::Probe => return Ok(probe(db, ready)),
            Action::Poll(ids) => return stop::poll(db, ids),
            // Views are panel metadata. Their IDs do not refer to jobs.
            Action::View(_, change) if !ready && change.needs_ready() => {
                return Ok(Reply::unavailable());
            }
            Action::View(w, _) => (w, None),
            Action::Edit(w, change) => (w, Some(&change.ids)),
            Action::Report(w, report) => (w, Some(&report.ids)),
            Action::Submit(_, _, _) if !ready => return Ok(Reply::unavailable()),
            Action::Submit(w, ids, _) | Action::Stop(w, ids, ..) => (w, Some(ids)),
        };
        if !all && ids.is_some_and(|s| s.is_empty() || !s.is_subset(scope)) {
            return Ok(Reply::error(409, "Task outside native scheduler selection"));
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !writer.active(&paths.db)? {
            return Ok(Reply::error(401, "Token expired"));
        }
        let mut pending = None;
        let response = match &action {
            Action::Edit(_, change) => {
                let response = change.apply(&tx, paths)?;
                if !crate::panel::demo() && response.body["code"] == 200 && change.affects_timers()
                {
                    // Only the sole writer can vouch for a single changed row.
                    // An intervening external commit, import, stale snapshot
                    // or partial scheduler always takes the complete path.
                    let single = if all
                        && ready
                        && timers.initialized
                        && timers.snapshot.as_ref()
                            == Some(&(super::data_version(&tx)?, super::zone()))
                    {
                        change.saved_id(&response.body)
                    } else {
                        None
                    };
                    let replacement = if let Some(id) = single {
                        Selection::from([id])
                    } else if all {
                        super::selection(&tx, "all", true)?
                    } else {
                        scope.clone()
                    };
                    let next =
                        super::Timers::stage_scope(&tx, &replacement, owner, timers, single)?;
                    super::audit_scope(&tx, &replacement, &next, all, single)?;
                    pending = Some((single, replacement, next));
                }
                response
            }
            Action::View(_, change) => change.apply(&tx)?,
            Action::Report(_, report) => report.apply(&tx, paths)?,
            Action::Submit(_, ids, _) => Reply::new(manual::submit(&tx, ids, owner)?),
            Action::Stop(_, ids, instance, key, en) => {
                stop::request(&tx, ids, *instance, key.as_deref(), *en, paths)?
            }
            _ => unreachable!(),
        };
        if response.body["code"] == 200 && !reply.is_closed() {
            if !writer.active(&paths.db)? {
                return Ok(Reply::error(401, "Token expired"));
            }
            if let Action::Submit(_, _, gate) = &action
                && (reply.is_closed() || !gate.begin_commit(&response))
            {
                return Ok(Reply::unavailable());
            }
            tx.commit()?;
            // No await or fallible work between publishing SQLite and the heap.
            if let Some((single, selection, next)) = pending {
                if let Some(id) = single {
                    scope.insert(id);
                    timers.install_one(id, next);
                } else {
                    *scope = selection;
                    *timers = next;
                }
            }
            match &action {
                Action::Edit(_, change) => change.log_committed(&response.body),
                Action::Stop(_, ids, ..) => {
                    use crate::panel::operations::system_logs::{event, text};
                    let label = text("已请求停止任务", "Task stop requested");
                    event("info", &format!("{label} ({})", ids.len()));
                }
                _ => {}
            }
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
        changed
            && matches!(
                action,
                Action::Submit(..) | Action::Edit(..) | Action::Report(..)
            ),
        changed && matches!(action, Action::Stop(..)),
    )
}
pub(crate) fn routes() -> Router<Database> {
    let mut app = crate::panel::scripts::cron_logs();
    for base in ["/api/crons", "/open/crons"] {
        app = views::routes(history::routes(plans::routes(app, base), base), base)
            .route(&format!("{base}/status"), put(status::report))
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
        return validation("body", json!([""]), "\"value\" must be an array");
    };
    if items.is_empty() {
        return validation(
            "body",
            json!([""]),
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
        Action::Submit(writer, ids, Submission::new(en))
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

#[tokio::test]
async fn manual_backpressure_preserves_fifo() {
    let (control, mut inbox) = channel();
    let future = Some(tokio::time::Instant::now() + Duration::from_secs(30));
    let (reply, _response) = oneshot::channel();
    let (next, _probe) = oneshot::channel();
    inbox.pending = Some(Request {
        action: Action::Submit(
            Writer::App {
                token: String::new(),
                scope: "crons",
            },
            Selection::from([42]),
            Submission::new(false),
        ),
        reply,
    });
    assert!(control.0.try_send(Request { action: Action::Probe, reply: next }).is_ok());
    assert!(tokio::time::timeout(Duration::ZERO, inbox.receive_turn(future)).await.is_err());
    assert_eq!(inbox.receive_turn(None).await.unwrap().single_submission(), Some(42));
    inbox.pending = inbox.rx.try_recv().ok();
    let r = tokio::time::timeout(Duration::ZERO, inbox.receive_turn(future))
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(r.action, Action::Probe));
}
