//! Combine only overlapping, already authenticated panel task-list reads.
//! No result is kept for a later request. Open API scopes and writes never enter here.
use super::{Sessions, denied, live, now, valid_at};
use axum::{
    body::{Bytes, to_bytes},
    extract::Request,
    http::{HeaderMap, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use ring::digest::{SHA256, digest};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex},
};
use tokio::sync::{OnceCell, Semaphore, watch};

#[derive(Clone, Eq, PartialEq, Hash)]
struct Key {
    database: PathBuf,
    session: [u8; 32],
    platform: &'static str,
    query: QueryKey,
}

#[derive(Clone, Eq, PartialEq, Hash)]
enum QueryKey {
    Exact(String),
    Searches(i64, usize),
    Window(BTreeMap<String, String>, i64),
}

// Only when both readers have outstanding work: share the SQL count and ordered
// selection for a bounded band of neighbouring pages. Never fetch an
// unbounded list to satisfy a paged request.
#[derive(Clone, Copy)]
pub(super) struct Window {
    pub(super) first: i64,
    pub(super) width: i64,
    size: i64,
    index: usize,
}

impl Window {
    fn parse(raw: &str) -> Option<(QueryKey, Self)> {
        // Same decoding and last-value-wins semantics as native_queries.
        let mut args: BTreeMap<String, String> = form_urlencoded::parse(raw.as_bytes())
            .into_owned()
            .collect();
        let page = args.remove("page")?.parse::<i64>().ok()?;
        let size = args.get("size")?.parse::<i64>().ok()?;
        if page < 1 || !(1..=500).contains(&size) {
            return None;
        }
        // Large pages share a count and a single ordered SELECT with just
        // their neighbour. Keep the small-page cap, and bound the largest
        // paired query at 1,000 rows even for an untrusted size parameter.
        let width = (100 / size).clamp(2, 8);
        let first = (page - 1) / width * width + 1;
        let index = (page - first) as usize;
        Some((
            QueryKey::Window(args, first),
            Self {
                first,
                width,
                size,
                index,
            },
        ))
    }

    // Encode each slice once using the normal Express-compatible serializer.
    // Only per-page bytes reach the outer ETag/compression middleware.
    pub(super) fn response(self, mut value: Value) -> Response {
        let Value::Array(rows) = value["data"]["data"].take() else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        // A band past the end is common during concurrent pagination.
        // Return one immutable body for all pages instead of re-encoding it.
        if rows.is_empty() {
            value["data"]["data"] = Value::Array(rows);
            return page_response(Arc::from([Bytes::from(crate::response::encode(&value))]), 0);
        }
        let mut iter = rows.into_iter();
        let pages: Arc<[Bytes]> = (0..self.width)
            .map(|_| {
                value["data"]["data"] =
                    Value::Array(iter.by_ref().take(self.size as usize).collect());
                crate::response::encode(&value).into()
            })
            .collect();
        page_response(pages, self.index)
    }
}
fn page_response(pages: Arc<[Bytes]>, index: usize) -> Response {
    let mut response = (
        [(header::CONTENT_TYPE, "application/json")],
        pages[index].clone(),
    )
        .into_response();
    response.extensions_mut().insert(pages);
    response
}

#[derive(Clone)]
struct Page(StatusCode, HeaderMap, Arc<[Bytes]>);
// Shared only after the flight has been sealed. A later request can never
// reuse a previous authentication decision, even on the same connection.
type Result = Option<(Page, Arc<OnceCell<Option<bool>>>)>;
// A pending first-page search can contribute a bounded number of predicates
// to one SQLite count. Seal before reading: never append work to a running SQL
// statement. An identical search can still share the response after sealing.
#[derive(Clone, Default)]
pub(super) struct Searches(Arc<Mutex<SearchState>>);
#[derive(Default)]
struct SearchState {
    terms: Vec<String>,
    sealed: bool,
}
impl Searches {
    fn join(&self, term: &str, width: usize) -> Option<usize> {
        let mut state = self.0.lock().unwrap();
        if let Some(i) = state.terms.iter().position(|v| v == term) {
            return Some(i);
        }
        if state.sealed || state.terms.len() >= width {
            return None;
        }
        state.terms.push(term.to_owned());
        Some(state.terms.len() - 1)
    }
    pub(super) fn seal(&self) -> Vec<String> {
        let mut state = self.0.lock().unwrap();
        state.sealed = true;
        state.terms.clone()
    }
    pub(super) fn response(values: Value) -> Response {
        let Value::Array(values) = values else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        let pages: Arc<[Bytes]> = values
            .iter()
            .map(|v| crate::response::encode(v).into())
            .collect();
        page_response(pages, 0)
    }
}

struct Flight {
    sender: watch::Sender<Result>,
    searches: Option<Searches>,
}
type Flights = Mutex<HashMap<Key, Flight>>;
static PENDING: LazyLock<Flights> = LazyLock::new(Mutex::default);
// Followers own no connection, blocking thread or independent response buffer.
// Limit distinct work separately so a busy list cannot take all four DB readers.
const MAX_CLIENTS: usize = 512;
static CLIENTS: Semaphore = Semaphore::const_new(MAX_CLIENTS);

pub(crate) fn list_backlog() -> bool {
    CLIENTS.available_permits() <= MAX_CLIENTS - 32
}

static RUNNING: Semaphore = Semaphore::const_new(2);
const GROUPS: usize = 64;

struct Registration(Option<Key>);

impl Registration {
    fn seal(&mut self) {
        if let Some(key) = self.0.take() {
            PENDING.lock().unwrap().remove(&key);
        }
    }
}
impl Drop for Registration {
    fn drop(&mut self) {
        self.seal();
    }
}

#[cfg(test)]
fn subscribe<F>(key: Key, read: F) -> Option<watch::Receiver<Result>>
where
    F: Future<Output = Option<Page>> + Send + 'static,
{
    subscribe_read(key, read, None, 0).map(|(receiver, _)| receiver)
}
fn subscribe_read<F>(
    mut key: Key,
    read: F,
    search: Option<(String, Searches, usize)>,
    mut index: usize,
) -> Option<(watch::Receiver<Result>, usize)>
where
    F: Future<Output = Option<Page>> + Send + 'static,
{
    let mut pending = PENDING.lock().unwrap();
    while let Some(flight) = pending.get(&key) {
        if let Some((term, _, width)) = &search {
            if let Some(i) = flight.searches.as_ref()?.join(term, *width) {
                return Some((flight.sender.subscribe(), i));
            }
            let QueryKey::Searches(_, slot) = &mut key.query else {
                return None;
            };
            *slot += 1;
        } else {
            return Some((flight.sender.subscribe(), index));
        }
    }
    let searches = if let Some((term, group, width)) = search {
        index = group.join(&term, width)?;
        Some(group)
    } else {
        None
    };
    if pending.len() >= GROUPS {
        return None;
    }
    let (sender, receiver) = watch::channel(None);
    pending.insert(
        key.clone(),
        Flight {
            sender: sender.clone(),
            searches,
        },
    );
    drop(pending);
    let mut entry = Registration(Some(key));
    let end = tokio::time::Instant::now() + crate::readers::LOCK_TIMEOUT;
    tokio::spawn(async move {
        let job = async {
            let _permit = RUNNING.acquire().await.ok()?;
            read.await
        };
        let result = tokio::select! {
            biased;
            _ = sender.closed() => None,
            page = tokio::time::timeout_at(end, job) => page.ok().flatten(),
        };
        entry.seal();
        sender.send_replace(result.map(|page| (page, Arc::new(OnceCell::new()))));
    });
    Some((receiver, index))
}

fn busy() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(header::RETRY_AFTER, "1")],
    )
        .into_response()
}

pub(super) async fn list(
    sessions: Sessions,
    token: String,
    platform: &'static str,
    claims: Value,
    mut request: Request,
    next: Next,
) -> Response {
    let Ok(_client) = CLIENTS.try_acquire() else {
        return busy();
    };
    let raw = request.uri().query().unwrap_or_default();
    let mut search = None;
    let (query, index) = match (RUNNING.available_permits() == 0
        || PENDING.lock().unwrap().len() >= 2)
        .then(|| Window::parse(raw))
        .flatten()
    {
        // Only the three supported arguments. Custom sorts, views and filters
        // always retain their full key and original query plan.
        Some((QueryKey::Window(mut args, _), w))
            if w.first == 1
                && w.index == 0
                && args.len() == 2
                && args
                    .get("searchValue")
                    .is_some_and(|x| !x.is_empty() && x.len() <= 256) =>
        {
            let group = Searches::default();
            request.extensions_mut().insert(group.clone());
            // Use the same row budget as adjacent pages. At size 500 only
            // two predicates can share a snapshot, never eight full pages.
            search = Some((
                args.remove("searchValue").unwrap(),
                group,
                w.width as usize,
            ));
            (QueryKey::Searches(w.size, 0), 0)
        }
        Some((key, window)) => {
            request.extensions_mut().insert(window);
            (key, window.index)
        }
        _ => (QueryKey::Exact(raw.to_owned()), 0),
    };
    let key = Key {
        database: sessions.db.path.clone(),
        session: digest(&SHA256, token.as_bytes())
            .as_ref()
            .try_into()
            .unwrap(),
        platform,
        query,
    };
    let Some((mut receiver, index)) = subscribe_read(
        key,
        async move {
            let response = next.run(request).await;
            if response.status() == StatusCode::SERVICE_UNAVAILABLE {
                return None;
            }
            let (mut parts, body) = response.into_parts();
            let pages = match parts.extensions.remove::<Arc<[Bytes]>>() {
                Some(pages) => {
                    parts.headers.remove(header::CONTENT_LENGTH);
                    pages
                }
                None => Arc::from([to_bytes(body, usize::MAX).await.ok()?]),
            };
            Some(Page(parts.status, parts.headers, pages))
        },
        search,
        index,
    ) else {
        return busy();
    };
    if receiver.changed().await.is_err() {
        return busy();
    }
    let Some((Page(status, headers, pages), authorization)) = receiver.borrow_and_update().clone()
    else {
        return busy();
    };
    // Every participant already passed authentication with this exact JWT
    // and platform. Check revocation once after the read, not once per waiter.
    let current = authorization
        .get_or_init(|| async {
            let super::PanelJson(record) = sessions.snapshot().await.ok()?;
            let instant = now();
            let expired = record["expires"]
                .as_f64()
                .is_some_and(|ms| ms < (instant * 1000.).floor());
            Some(!expired && live(&record["value"], &token, platform, instant))
        })
        .await;
    let Some(active) = *current else {
        return busy();
    };
    if !active || !valid_at(&claims, now()) {
        return denied("invalid_token");
    }
    // A validation failure applies to every participant in that window.
    let page = if pages.len() == 1 { 0 } else { index };
    (status, headers, pages[page].clone()).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[test]
    fn search_count_is_bounded_and_sealed() {
        for (size, limit) in [(12, 8), (13, 7), (20, 5), (50, 2), (500, 2)] {
            let (_, window) = Window::parse(&format!("page=1&size={size}")).unwrap();
            let width = window.width as usize;
            assert_eq!(width, limit);
            let group = Searches::default();
            for i in 0..width {
                assert_eq!(group.join(&i.to_string(), width), Some(i));
            }
            assert_eq!(group.join("another", width), None);
            assert_eq!(group.seal().len(), width);
            assert_eq!(group.join("1", width), Some(1));
        }
        let small = Searches::default();
        assert_eq!(small.join("a", 8), Some(0));
        assert_eq!(small.seal(), ["a"]);
        assert_eq!(small.join("b", 8), None);
    }

    fn key(query: &str) -> Key {
        Key {
            database: "test.db".into(),
            session: [0; 32],
            platform: "desktop",
            query: QueryKey::Exact(query.to_owned()),
        }
    }

    #[test]
    fn page_bands_keep_filters_and_bounds() {
        let parsed = |q: &str| Window::parse(q).unwrap();
        let (a, first) = parsed("page=1&size=10&searchValue=one");
        let (b, last) = parsed("size=10&searchValue=one&page=8");
        assert!(a == b);
        assert_eq!((first.first, first.index, last.index), (1, 0, 7));
        assert!(a != parsed("page=9&size=10&searchValue=one").0);
        assert!(a != parsed("page=2&size=10&searchValue=two").0);
        assert!(a != parsed("page=2&size=11&searchValue=one").0);
        assert!(a != parsed("page=2&size=10&searchValue=one&filters=%7B%7D").0);
        for size in [51, 100, 200, 500] {
            let (a, left) = parsed(&format!("page=119&size={size}"));
            let (b, right) = parsed(&format!("page=120&size={size}"));
            assert!(a == b);
            assert_eq!((left.first, left.width, right.index), (119, 2, 1));
            assert!(left.size * left.width <= 1000);
        }
        for raw in [
            "",
            "page=1",
            "page=1&size=501",
            "page=1&size=1000",
            "page=-2&size=5",
            "page=3&size=0",
        ] {
            assert!(Window::parse(raw).is_none());
        }
        assert!(parsed("page=9223372036854775807&size=2").1.first > 0);
    }

    #[test]
    fn one_encoding_per_page_including_partial_and_empty() {
        let (_, w) = Window::parse("page=2&size=2").unwrap();
        let value = serde_json::json!({"code":200,"data":{"data":[1,2,3],"total":3}});
        let response = w.response(value);
        let pages = response.extensions().get::<Arc<[Bytes]>>().unwrap();
        for (page, rows) in pages.iter().zip([vec![1, 2], vec![3], vec![]]) {
            let expected = serde_json::json!({"code":200,"data":{"data":rows,"total":3}});
            assert_eq!(page.as_ref(), crate::response::encode(&expected));
        }
    }

    #[tokio::test]
    async fn same_page_one_query_no_cached_response() {
        let count = Arc::new(AtomicUsize::new(0));
        let pending = || {
            let count = count.clone();
            async move {
                count.fetch_add(1, Ordering::SeqCst);
                Some(Page(
                    StatusCode::OK,
                    HeaderMap::new(),
                    Arc::from([Bytes::from_static(b"ok")]),
                ))
            }
        };
        let mut group: Vec<_> = (0..300)
            .map(|_| subscribe(key("batch"), pending()).unwrap())
            .collect();
        drop(group.remove(0));
        let checks = AtomicUsize::new(0);
        for mut rx in group {
            rx.changed().await.unwrap();
            let (_, check) = rx.borrow().clone().unwrap();
            check
                .get_or_init(|| async {
                    checks.fetch_add(1, Ordering::SeqCst);
                    Some(false)
                })
                .await;
        }
        assert_eq!(checks.load(Ordering::SeqCst), 1);
        assert_eq!(count.load(Ordering::SeqCst), 1);
        subscribe(key("batch"), pending())
            .unwrap()
            .changed()
            .await
            .unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn sessions_and_queries_do_not_mix_and_cancel_cleans_up() {
        let k = key("cancel");
        let mut other = k.clone();
        other.session[0] = 1;
        let a = subscribe(k.clone(), std::future::pending()).unwrap();
        let b = subscribe(other.clone(), std::future::pending()).unwrap();
        let c = subscribe(key("different"), std::future::pending()).unwrap();
        assert!(!a.same_channel(&b) && !a.same_channel(&c));
        drop((a, b, c));
        tokio::task::yield_now().await;
        assert!(!PENDING.lock().unwrap().contains_key(&k));
        assert!(!PENDING.lock().unwrap().contains_key(&other));
    }
}
