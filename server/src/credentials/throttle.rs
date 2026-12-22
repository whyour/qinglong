use axum::{Json, Router, extract::State, http::StatusCode, routing::post};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
};

const MAX_SOURCES: usize = 10_000;
const TTL_MS: i64 = 15 * 60 * 1000;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum Operation {
    RetryAfter { source: String, now: i64 },
    Fail { source: String, now: i64 },
    Reset { source: String },
    Clear,
}

struct Entry {
    failures: u32,
    last_failure: i64,
    sequence: u64,
}

#[derive(Default)]
pub(crate) struct LoginThrottle {
    sources: HashMap<String, Entry>,
    // Age is insertion order, including reinsertion of a source on failure.
    // Equal timestamps and backwards clock adjustments must not change eviction.
    oldest: BTreeMap<u64, String>,
    sequence: u64,
}

impl LoginThrottle {
    fn remove(&mut self, source: &str) {
        if let Some(entry) = self.sources.remove(source) {
            self.oldest.remove(&entry.sequence);
        }
    }

    fn entry(&mut self, source: &str, now: i64) -> Option<&Entry> {
        if self
            .sources
            .get(source)
            .is_some_and(|s| now.saturating_sub(s.last_failure) >= TTL_MS)
        {
            self.remove(source);
        }
        self.sources.get(source)
    }

    pub(crate) fn apply(&mut self, op: Operation) -> i64 {
        match op {
            Operation::RetryAfter { source, now } => {
                let Some(entry) = self.entry(&source, now) else {
                    return 0;
                };
                if entry.failures < 3 {
                    return 0;
                }
                let delay = 3_i64.pow(entry.failures).min(300) * 1000;
                let remaining = entry.last_failure.saturating_add(delay).saturating_sub(now);
                remaining.max(0).saturating_add(999) / 1000
            }
            Operation::Fail { source, now } => {
                let failures = self
                    .entry(&source, now)
                    .map_or(1, |s| (s.failures + 1).min(6));
                self.remove(&source);
                if self.sources.len() >= MAX_SOURCES {
                    if let Some((_, key)) = self.oldest.pop_first() {
                        self.sources.remove(&key);
                    }
                }
                let sequence = self.sequence;
                self.sequence += 1;
                self.oldest.insert(sequence, source.clone());
                self.sources.insert(
                    source,
                    Entry {
                        failures,
                        last_failure: now,
                        sequence,
                    },
                );
                i64::from(failures)
            }
            Operation::Reset { source } => {
                self.remove(&source);
                0
            }
            Operation::Clear => {
                *self = Self::default();
                0
            }
        }
    }
}

async fn update(
    State(state): State<Arc<Mutex<LoginThrottle>>>,
    Json(op): Json<Operation>,
) -> Result<Json<i64>, StatusCode> {
    let mut state = state.lock().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(state.apply(op)))
}

pub(super) fn router() -> Router {
    Router::new()
        .route("/panel/v1/login/throttle", post(update))
        .with_state(Arc::new(Mutex::new(LoginThrottle::default())))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refreshing_an_entry_updates_its_eviction_order() {
        let mut throttle = LoginThrottle::default();
        let fail = |n: usize| Operation::Fail {
            source: n.to_string(),
            now: 100,
        };
        for n in 0..MAX_SOURCES {
            throttle.apply(fail(n));
        }
        assert_eq!(throttle.apply(fail(0)), 2);
        throttle.apply(fail(MAX_SOURCES));
        assert!(!throttle.sources.contains_key("1"));
        assert_eq!(throttle.apply(fail(0)), 3);
        assert_eq!(throttle.sources.len(), MAX_SOURCES);
        assert_eq!(throttle.oldest.len(), MAX_SOURCES);
    }
}
