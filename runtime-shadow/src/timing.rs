//! Opt-in timings for isolated load tests. Never include identifiers,
//! credentials, database paths, SQL text or query parameters.
use axum::http::{HeaderMap, HeaderValue};
use std::{
    sync::{Arc, LazyLock, atomic::{AtomicU64, Ordering::Relaxed}},
    time::Instant,
};

pub(crate) use Stage::*;

#[derive(Clone, Copy)]
pub(crate) enum Stage {
    Auth, CacheSlot, DbSlot, Narrow, ReaderStart, CacheQuery, DbQuery,
    ListWait, ListTurn, WriterSlot, WriterStart, Open, Begin, Commit, WriterBusy, Writer, Total,
}

const NAMES: [&str; Total as usize + 1] = [
    "auth", "cache_slot", "db_slot", "narrow", "reader_start", "cache_query", "db_query",
    "list_wait", "list_turn", "writer_slot", "writer_start", "open", "begin", "commit", "writer_busy", "writer", "total",
];

#[derive(Default)]
pub(crate) struct Timings([AtomicU64; NAMES.len()]);

tokio::task_local! {
    static ACTIVE: Arc<Timings>;
}

pub(crate) fn enabled() -> bool {
    static ENABLED: LazyLock<bool> = LazyLock::new(|| {
        std::env::var("QL_RUST_TIMINGS").as_deref() == Ok("1")
    });
    *ENABLED
}

pub(crate) fn current() -> Option<Arc<Timings>> {
    ACTIVE.try_with(Arc::clone).ok()
}

pub(crate) async fn scope<T>(trace: Option<Arc<Timings>>, job: impl Future<Output = T>) -> T {
    match trace {
        Some(t) => ACTIVE.scope(t, job).await,
        None => job.await,
    }
}

pub(crate) fn blocking<T>(trace: Option<Arc<Timings>>, job: impl FnOnce() -> T) -> T {
    match trace {
        Some(t) => ACTIVE.sync_scope(t, job),
        None => job(),
    }
}

// The stage can span a thread handoff. Its absence is distinct from a
// measured, uncontended wait that rounds down to zero microseconds.
pub(crate) struct Timer(Option<(Arc<Timings>, Stage, Instant)>);

pub(crate) fn start(stage: Stage) -> Timer {
    Timer(current().map(|t| (t, stage, Instant::now())))
}

impl Drop for Timer {
    fn drop(&mut self) {
        if let Some((t, stage, start)) = &self.0 {
            let ns = start.elapsed().as_nanos().max(1) as u64;
            t.0[*stage as usize].fetch_add(ns, Relaxed);
        }
    }
}

impl Timings {
    pub(crate) fn attach(&self, headers: &mut HeaderMap) {
        use std::fmt::Write;
        let mut out = String::new();
        for (name, counter) in NAMES.iter().zip(&self.0) {
            let ns = counter.load(Relaxed);
            if ns != 0 {
                if !out.is_empty() {
                    out.push_str(", ");
                }
                let _ = write!(out, "{name};dur={:.3}", ns as f64 / 1e6);
            }
        }
        if let Ok(value) = HeaderValue::try_from(out) {
            headers.insert("server-timing", value);
        }
    }
}

#[cfg(test)]
#[tokio::test]
async fn stages_are_request_local_and_restored_after_blocking() {
    let trace = Arc::new(Timings::default());
    scope(Some(trace.clone()), async {
        let worker = current();
        tokio::task::spawn_blocking(move || {
            blocking(worker, || drop(start(Commit)));
            assert!(current().is_none());
        }).await.unwrap();
        drop(start(Auth));
    }).await;
    assert!(current().is_none());
    let mut headers = HeaderMap::new();
    trace.attach(&mut headers);
    let header = headers["server-timing"].to_str().unwrap();
    assert!(header.contains("auth;dur=") && header.contains("commit;dur="));
    assert!(!header.contains("narrow"));
}
