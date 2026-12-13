//! Native panel sessions. SockJS transports share one store read per check,
//! irrespective of the number of browser tabs or outstanding HTTP polls.
#[path = "sockjs.rs"]
mod sockjs;
#[cfg(test)]
#[path = "realtime_tests.rs"]
mod tests;

use super::{Database, PanelJson, Sessions, decode, live, now, platform, valid_at};
use axum::{
    Extension, Router,
    extract::{Request, State},
    http::{HeaderMap, Method, Uri},
    middleware::{self, Next},
    response::Response,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{Notify, Semaphore, mpsc, watch};

const MAX_CLIENTS: usize = 256;
const DETACH_TIMEOUT: Duration = Duration::from_secs(5);
const HEARTBEAT: Duration = Duration::from_secs(25);
const MAX_MESSAGE: usize = 128 * 1024;

#[derive(Clone, PartialEq, Eq, Hash)]
struct Identity {
    token: Arc<str>,
    device: &'static str,
}

impl Identity {
    fn from_request(uri: &Uri, headers: &HeaderMap) -> Self {
        // The Node loader matches the entire query, without decoding or
        // stripping the legacy platform markers used by some HTTP routes.
        Self {
            token: uri
                .query()
                .and_then(|s| s.strip_prefix("token="))
                .unwrap_or("")
                .into(),
            device: platform(headers),
        }
    }
}

// Drop the permit when a frame leaves the queue, including on disconnect.
// A count limit alone still lets a stalled tab retain megabytes of log data.
type Queued = (Arc<str>, tokio::sync::OwnedSemaphorePermit);

struct Inbox {
    messages: mpsc::Receiver<Queued>,
    closed: watch::Receiver<Option<&'static str>>,
    opening: bool,
}

struct Peer {
    session: Option<String>,
    identity: Identity,
    claims: Value,
    messages: mpsc::Sender<Queued>,
    budget: Arc<Semaphore>,
    closed: watch::Sender<Option<&'static str>>,
    // Only one HTTP receiver owns the inbox. It is returned even on a
    // cancelled request, allowing the following poll to take over.
    detached: Mutex<Option<(Inbox, Instant)>>,
}

impl Peer {
    fn new(
        session: Option<String>,
        identity: Identity,
        claims: Value,
        error: Option<&'static str>,
    ) -> Arc<Self> {
        let (messages, rx) = mpsc::channel(16);
        let (closed, state) = watch::channel(error);
        let inbox = Inbox {
            messages: rx,
            closed: state,
            opening: true,
        };
        Arc::new(Self {
            session,
            identity,
            claims,
            messages,
            budget: Arc::new(Semaphore::new(MAX_MESSAGE)),
            closed,
            detached: Mutex::new(Some((inbox, Instant::now()))),
        })
    }

    fn expired(&self) -> bool {
        self.detached
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() >= DETACH_TIMEOUT)
    }

    fn attach(self: &Arc<Self>) -> Option<Receiver> {
        let (inbox, _) = self.detached.lock().unwrap().take()?;
        Some(Receiver {
            peer: self.clone(),
            inbox: Some(inbox),
        })
    }

    fn active(&self) -> bool {
        self.closed.borrow().is_none()
    }

    fn close(&self, code: &'static str) {
        self.closed.send_replace(Some(code));
    }

    fn enqueue(&self, msg: Arc<str>) {
        if !self.active() {
            return;
        }
        if msg.len() <= MAX_MESSAGE
            && let Ok(permit) = self.budget.clone().try_acquire_many_owned(msg.len() as u32)
            && self.messages.try_send((msg, permit)).is_ok()
        {
            return;
        }
        self.close("3000");
    }
}

struct Receiver {
    peer: Arc<Peer>,
    inbox: Option<Inbox>,
}

impl Drop for Receiver {
    fn drop(&mut self) {
        let inbox = self.inbox.take().unwrap();
        if self.peer.session.is_none() {
            self.peer.close("1000");
        }
        *self.peer.detached.lock().unwrap() = Some((inbox, Instant::now()));
    }
}

enum Event {
    Open,
    Close(&'static str),
    Message(Arc<str>),
    Heartbeat,
}

impl Receiver {
    async fn next(&mut self) -> Event {
        let inbox = self.inbox.as_mut().unwrap();
        if std::mem::take(&mut inbox.opening) {
            return Event::Open;
        }
        if let Some(code) = *inbox.closed.borrow_and_update() {
            return Event::Close(code);
        }
        tokio::select! {
            biased;
            _ = inbox.closed.changed() => Event::Close(inbox.closed.borrow().unwrap_or("401")),
            Some((msg, _permit)) = inbox.messages.recv() => Event::Message(msg),
            _ = tokio::time::sleep(HEARTBEAT) => Event::Heartbeat,
        }
    }
}

#[derive(Clone)]
pub(crate) struct Hub {
    sessions: Sessions,
    peers: Arc<Mutex<Vec<Arc<Peer>>>>,
    wake: Arc<Notify>,
}

impl Hub {
    fn register(&self, peer: Arc<Peer>) -> Result<Arc<Peer>, ()> {
        let mut peers = self.peers.lock().unwrap();
        // Discard stale HTTP sessions before ID reuse, even between two
        // sweeps. Replacing the final peer must not start a second monitor.
        let idle = peers.is_empty();
        peers.retain(|p| !p.expired() && (p.session.is_some() || p.active()));
        if let Some(name) = &peer.session
            && let Some(found) = peers.iter().find(|p| p.session.as_ref() == Some(name))
        {
            return Ok(found.clone());
        }
        if peers.len() >= MAX_CLIENTS {
            return Err(());
        }
        peers.push(peer.clone());
        if idle {
            tokio::spawn(self.clone().monitor());
        }
        Ok(peer)
    }

    async fn connect(&self, session: Option<String>, identity: Identity) -> Result<Arc<Peer>, ()> {
        let claims = decode::<Value>(
            &identity.token,
            &self.sessions.key,
            &self.sessions.validation,
        )
        .map(|jwt| jwt.claims)
        .unwrap_or(Value::Null);
        let error = if !valid_at(&claims, now()) {
            Some("404")
        } else {
            match self.sessions.snapshot().await {
                Err(_) => Some("401"),
                Ok(PanelJson(record)) if !authorized(&record, &identity, &claims, now()) => {
                    Some("404")
                }
                _ => None,
            }
        };
        self.register(Peer::new(session, identity, claims, error))
    }

    fn find(&self, session: &str) -> Option<Arc<Peer>> {
        self.peers
            .lock()
            .unwrap()
            .iter()
            .find(|p| p.session.as_deref() == Some(session) && !p.expired())
            .cloned()
    }

    // Called only by internal producers. Browser writes are echoed to the
    // originating peer and never enter this broadcast path.
    pub(crate) fn publish(&self, event: &Value) {
        let msg: Arc<str> = event.to_string().into();
        for peer in self.peers.lock().unwrap().iter() {
            peer.enqueue(msg.clone());
        }
    }

    async fn monitor(self) {
        // A burst of ordinary HTTP requests must not consume the poller's
        // database slot and evict otherwise valid browser sessions.
        let mut monitor = self.sessions.clone();
        monitor.db.slots = Arc::new(Semaphore::new(1));
        loop {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(1)) => (),
                _ = self.wake.notified() => (),
            }
            let batch: Vec<_> = {
                let mut peers = self.peers.lock().unwrap();
                peers.retain(|p| !p.expired() && (p.session.is_some() || p.active()));
                // Only the monitor leaves an empty registry behind. The
                // next insertion starts one monitor under the same lock.
                if peers.is_empty() {
                    return;
                }
                peers.iter().filter(|p| p.active()).cloned().collect()
            };
            if batch.is_empty() {
                continue;
            }
            let snapshot = monitor.snapshot().await.ok().map(|value| value.0);
            let instant = now();
            let mut checked = HashMap::new();
            for peer in &batch {
                let ok = checked.entry(&peer.identity).or_insert_with(|| {
                    snapshot.as_ref().is_some_and(|value| {
                        authorized(value, &peer.identity, &peer.claims, instant)
                    })
                });
                if !*ok {
                    peer.close("401");
                }
            }
        }
    }
}

fn authorized(record: &Value, identity: &Identity, claims: &Value, instant: f64) -> bool {
    valid_at(claims, instant)
        && !record["expires"]
            .as_f64()
            .is_some_and(|ms| ms < (instant * 1000.).floor())
        && live(&record["value"], &identity.token, identity.device, instant)
}

async fn after_write(State(hub): State<Hub>, req: Request, next: Next) -> Response {
    let check = req.method() != Method::GET
        && req.method() != Method::HEAD
        && req.uri().path().starts_with("/api/user");
    let response = next.run(req).await;
    if check && response.status().is_success() && !hub.peers.lock().unwrap().is_empty() {
        hub.wake.notify_one();
    }
    response
}

pub(super) fn mount(api: Router<Database>, sessions: Sessions) -> Router<Database> {
    let hub = Hub {
        sessions,
        peers: Default::default(),
        wake: Default::default(),
    };
    if crate::bootstrap::enabled() {
        super::operations::subscriptions::connect(hub.clone());
        super::operations::dependencies::connect(hub.clone());
        super::operations::system::connect(hub.clone());
    }
    api.layer(Extension(hub.clone()))
        .layer(middleware::from_fn_with_state(hub.clone(), after_write))
        .merge(sockjs::routes(hub))
}
