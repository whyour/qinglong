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
use tokio::sync::{OnceCell, Semaphore, oneshot, watch};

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

    // Bound SQL predicates independently from adjacent pagination. The
    // selector charges actual hits to the row budget before fetching them.
    pub(super) fn search_width(self) -> usize {
        (self.width as usize).max(4)
    }

    // The search lane already owns page one. Do not sort, materialize
    // or encode that page again for a request from the rest of its band.
    fn after_search(mut self) -> Self {
        debug_assert!(self.first == 1 && self.index > 0);
        self.first += 1;
        self.index -= 1;
        self.width -= 1;
        self
    }

    pub(super) fn packed(self, pages: Vec<Bytes>) -> Response {
        page_response(pages.into(), self.index)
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
    pub(super) fn response(pages: Vec<Bytes>) -> Response {
        page_response(pages.into(), 0)
    }
}

struct Flight {
    owner: Arc<()>,
    sender: watch::Sender<Result>,
    searches: Option<Searches>,
    // None means the group owns a reader. Waiting groups live only in PENDING.
    turn: Option<oneshot::Sender<()>>,
    arrival: u64,
    last_turn: u64,
}
type Flights = Mutex<Pending>;
static PENDING: LazyLock<Flights> = LazyLock::new(Mutex::default);
// Followers own no connection, blocking thread or independent response buffer.
// Limit distinct work separately so a busy list cannot take all four DB readers.
const MAX_CLIENTS: usize = 512;
static CLIENTS: Semaphore = Semaphore::const_new(MAX_CLIENTS);

pub(crate) fn list_backlog() -> bool {
    CLIENTS.available_permits() <= MAX_CLIENTS - 32
}

const READERS: usize = 2;
const GROUPS: usize = 64;

// Fairness only controls execution order. Never use this coarse comparison to
// share data: joins above/below still require the complete Key and search term.
fn same_lane(left: &Key, right: &Key) -> bool {
    left.session == right.session
        && left.platform == right.platform
        && left.database == right.database
        && match (&left.query, &right.query) {
            (QueryKey::Searches(a, _), QueryKey::Searches(b, _)) => a == b,
            (QueryKey::Window(a, _), QueryKey::Window(b, _)) => {
                a.get("size") == b.get("size")
                    && a.contains_key("searchValue") == b.contains_key("searchValue")
            }
            (QueryKey::Exact(_), QueryKey::Exact(_)) => true,
            _ => false,
        }
}

type Pending = HashMap<Key, Flight>;

// At capacity a previously absent lane may reclaim one unstarted group.
// Never interrupt a reader, or take a lane's only group. The largest lane
// donates its newest waiter, preserving FIFO for older work. Limit this
// scan to a full queue and a new lane, not every search in a burst.
fn reclaim(pending: &mut Pending) -> Option<()> {
    struct Lane<'a> {
        sample: &'a Key,
        groups: usize,
        tail: Option<(&'a Key, u64)>,
    }
    let mut lanes: Vec<Lane<'_>> = Vec::new();
    for (k, f) in pending.iter() {
        let lane = match lanes.iter_mut().find(|lane| same_lane(lane.sample, k)) {
            Some(lane) => lane,
            None => {
                lanes.push(Lane {
                    sample: k,
                    groups: 0,
                    tail: None,
                });
                lanes.last_mut().unwrap()
            }
        };
        lane.groups += 1;
        if f.turn.is_some() && lane.tail.is_none_or(|(_, stamp)| f.arrival > stamp) {
            lane.tail = Some((k, f.arrival));
        }
    }
    let (_, _, victim) = lanes
        .into_iter()
        .filter_map(|lane| {
            let (key, stamp) = lane.tail?;
            (lane.groups > 1).then_some((lane.groups, stamp, key))
        })
        .max_by_key(|&(count, stamp, _)| (count, stamp))?;
    let victim = victim.clone();
    // Dropping the turn closes its receiver. All subscribers get the
    // existing busy response and the discarded query never reaches SQLite.
    pending.remove(&victim)?;
    Some(())
}

fn reserve(
    pending: &mut Pending,
    key: &Key,
    sender: watch::Sender<Result>,
    searches: Option<Searches>,
) -> Option<oneshot::Receiver<()>> {
    let stamp = next_stamp(pending);
    let peer = pending
        .iter()
        .find(|(k, _)| same_lane(k, key))
        .map(|(_, item)| item.last_turn);
    if pending.len() >= GROUPS {
        if peer.is_some() {
            return None;
        }
        reclaim(pending)?;
    }
    let last_turn = peer.unwrap_or(stamp);
    let (tx, rx) = oneshot::channel();
    pending.insert(
        key.clone(),
        Flight {
            owner: Arc::new(()),
            sender,
            searches,
            turn: Some(tx),
            arrival: stamp,
            last_turn,
        },
    );
    if pending.len() <= READERS {
        dispatch(pending);
    }
    Some(rx)
}

// Both counters are relative to the live set, under the same mutex.
fn next_stamp(pending: &Pending) -> u64 {
    pending
        .values()
        .map(|f| f.arrival.max(f.last_turn))
        .max()
        .unwrap_or(0)
        + 1
}

fn dispatch(pending: &mut Pending) {
    // Least recently served lane first, FIFO within it. A new lane starts
    // at the back, so a stream of newcomers cannot starve an existing lane.
    let Some(key) = pending
        .iter()
        .filter(|(_, f)| f.turn.is_some())
        .min_by_key(|(_, f)| (f.last_turn, f.arrival))
        .map(|(k, _)| k.clone())
    else {
        return;
    };
    let stamp = next_stamp(pending);
    for (k, item) in pending.iter_mut() {
        if same_lane(k, &key) {
            item.last_turn = stamp;
        }
    }
    // If the receiver just cancelled, its Registration still owns the slot
    // and will pass it on when dropped.
    let _ = pending.get_mut(&key).unwrap().turn.take().unwrap().send(());
}

// A cancelled group may finish after its key (including a search slot)
// has already been reused. Only its own registration can release a turn.
struct Registration(Option<Key>, Arc<()>);

fn release(pending: &mut Pending, key: Key, owner: &Arc<()>) {
    if let std::collections::hash_map::Entry::Occupied(entry) = pending.entry(key)
        && Arc::ptr_eq(&entry.get().owner, owner)
        && entry.remove().turn.is_none()
    {
        dispatch(pending);
    }
}

impl Registration {
    fn seal(&mut self) {
        if let Some(key) = self.0.take() {
            let mut pending = PENDING.lock().unwrap();
            release(&mut pending, key, &self.1);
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
    let (sender, receiver) = watch::channel(None);
    let turn = reserve(&mut pending, &key, sender.clone(), searches)?;
    let owner = pending[&key].owner.clone();
    drop(pending);
    let mut entry = Registration(Some(key), owner);
    let end = crate::readers::read_deadline();
    // Only the group owner is charged for the turn and the shared query.
    let trace = crate::timing::current();
    let queued = crate::timing::start(crate::timing::ListTurn);
    tokio::spawn(async move {
        let job = async {
            turn.await.ok()?;
            drop(queued);
            let read = crate::timing::scope(trace, read);
            crate::readers::LIST_DEADLINE.scope(end, read).await
        };
        let result = tokio::select! {
            biased;
            _ = sender.closed() => None,
            page = tokio::time::timeout_at(end.into(), job) => page.ok().flatten(),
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
    let mut key = Key {
        database: sessions.db.path.clone(),
        session: digest(&SHA256, token.as_bytes())
            .as_ref()
            .try_into()
            .unwrap(),
        platform,
        query: QueryKey::Exact(raw.to_owned()),
    };
    // A reader started before saturation still owns its exact key. Avoid a
    // second SQL plan for its followers when the other reader becomes busy.
    let group = {
        let pending = PENDING.lock().unwrap();
        pending.len() >= READERS && !pending.contains_key(&key)
    };
    let mut search = None;
    let (query, index) = match group.then(|| Window::parse(raw)).flatten() {
        // Only the three supported arguments. Custom sorts, views and filters
        // always retain their full key and original query plan.
        Some((QueryKey::Window(mut args, _), w))
            if w.first == 1
                && args.len() == 2
                && args
                    .get("searchValue")
                    .is_some_and(|x| !x.is_empty() && x.len() <= 256) =>
        {
            if w.index == 0 {
                let group = Searches::default();
                request.extensions_mut().insert(group.clone());
                search = Some((args.remove("searchValue").unwrap(), group, w.search_width()));
                (QueryKey::Searches(w.size, 0), 0)
            } else {
                let rest = w.after_search();
                request.extensions_mut().insert(rest);
                (QueryKey::Window(args, rest.first), rest.index)
            }
        }
        Some((key, window)) => {
            request.extensions_mut().insert(window);
            (key, window.index)
        }
        _ => (key.query, 0),
    };
    key.query = query;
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
    let wait = crate::timing::start(crate::timing::ListWait);
    if receiver.changed().await.is_err() {
        return busy();
    }
    drop(wait);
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
        for (size, limit) in [(12, 8), (13, 7), (20, 5), (50, 4), (500, 4)] {
            let (_, window) = Window::parse(&format!("page=1&size={size}")).unwrap();
            let width = window.search_width();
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

    #[test]
    fn search_tail_excludes_the_first_page() {
        for size in [1, 13, 20, 50, 500] {
            let (_, first) = Window::parse(&format!("page=1&size={size}")).unwrap();
            for page in 2..=first.width {
                let (_, page_window) = Window::parse(&format!("page={page}&size={size}")).unwrap();
                let tail = page_window.after_search();
                assert_eq!(tail.first + tail.index as i64, page);
                assert_eq!(tail.width, first.width - 1);
                assert!(tail.first > 1 && tail.index < tail.width as usize);
            }
        }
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
    fn busy_lane_leaves_capacity_and_rotates_before_its_tail() {
        let mut set = Pending::new();
        let lane = |size, slot| {
            let mut item = key("");
            item.query = QueryKey::Searches(size, slot);
            item
        };
        let add = |set: &mut Pending, key: Key| reserve(set, &key, watch::channel(None).0, None);
        let mut hot: Vec<_> = (0..GROUPS)
            .map(|i| add(&mut set, lane(500, i)).unwrap())
            .collect();
        assert!(add(&mut set, lane(500, GROUPS)).is_none());
        let recycled = lane(500, GROUPS - 1);
        let old = set[&recycled].owner.clone();
        let mut other: Vec<_> = [20, 10, 50, 100]
            .map(|size| add(&mut set, lane(size, 0)).unwrap())
            .into_iter()
            .collect();
        assert_eq!(set.len(), GROUPS);
        for turn in &mut hot[GROUPS - 4..] {
            assert_eq!(turn.try_recv(), Err(oneshot::error::TryRecvError::Closed));
        }
        for i in 0..3 {
            hot[i].try_recv().unwrap();
            set.remove(&lane(500, i));
            dispatch(&mut set);
        }
        for (i, size) in [20, 10].into_iter().enumerate() {
            other[i].try_recv().unwrap();
            assert!(hot[3].try_recv().is_err());
            set.remove(&lane(size, 0));
            dispatch(&mut set);
        }
        other[2].try_recv().unwrap();
        other[3].try_recv().unwrap();
        set.remove(&lane(50, 0));
        dispatch(&mut set);
        hot[3].try_recv().unwrap();
        let _new = add(&mut set, recycled.clone()).unwrap();
        release(&mut set, recycled.clone(), &old);
        assert!(set.contains_key(&recycled));
        assert_eq!(set.values().filter(|f| f.turn.is_none()).count(), READERS);
    }

    #[test]
    fn one_group_per_lane_cannot_be_displaced() {
        let mut set = Pending::new();
        let mut turns = Vec::new();
        for i in 0..GROUPS {
            let mut k = key("test");
            k.session[0] = i as u8;
            turns.push(reserve(&mut set, &k, watch::channel(None).0, None).unwrap());
        }
        let mut extra = key("test");
        extra.session[0] = GROUPS as u8;
        assert!(reserve(&mut set, &extra, watch::channel(None).0, None).is_none());
        assert_eq!(set.len(), GROUPS);
        assert_eq!(set.values().filter(|f| f.turn.is_none()).count(), READERS);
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
