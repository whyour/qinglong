//! A bounded idle pool for the standalone panel. Never cache session values,
//! transactions or a handle to a previous generation of the database.
use rusqlite::Connection;
use std::{
    collections::VecDeque,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

type Identity = (u64, u64, u32, u32, u32);

fn identity(path: &Path) -> Option<Identity> {
    let m = fs::metadata(path).ok()?;
    m.is_file()
        .then(|| (m.dev(), m.ino(), m.mode(), m.uid(), m.gid()))
}

struct Reader {
    path: PathBuf,
    identity: Identity,
    db: Connection,
}

static IDLE: Mutex<VecDeque<Reader>> = Mutex::new(VecDeque::new());

// Only pooled panel reads use this budget. Leave shadow reads and writers
// on their original timeouts.
pub(super) const LOCK_TIMEOUT: Duration = Duration::from_secs(8);

// The list handler and its detached group leader share one absolute deadline.
// No task-local value is inherited by a different request or a blocking thread.
tokio::task_local! {
    pub(crate) static LIST_DEADLINE: Instant;
}

pub(crate) fn read_deadline() -> Instant {
    LIST_DEADLINE
        .try_with(|end| *end)
        .unwrap_or_else(|_| Instant::now() + LOCK_TIMEOUT)
}

// A lock observation only changes admission, never the result of a read.
// Odd generations mean a list read actually hit SQLITE_BUSY in keyv.
// A successful probe clears its own generation only. A stale completion
// cannot clear a later conflict, even if the database unlocked in between.
#[derive(Default)]
pub(crate) struct CachePressure(std::sync::atomic::AtomicUsize);

pub(crate) static CACHE_PRESSURE: CachePressure =
    CachePressure(std::sync::atomic::AtomicUsize::new(0));

impl CachePressure {
    fn busy(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        let _ = self
            .0
            .fetch_update(Relaxed, Relaxed, |v| Some(v.wrapping_add(2) | 1));
    }

    pub(crate) fn observed(&self) -> Option<usize> {
        let generation = self.0.load(std::sync::atomic::Ordering::Relaxed);
        (generation & 1 != 0).then_some(generation)
    }

    pub(crate) fn recovered(&self, generation: usize) {
        use std::sync::atomic::Ordering::Relaxed;
        let _ = self
            .0
            .compare_exchange(generation, generation & !1, Relaxed, Relaxed);
    }
}

#[cfg(test)]
#[test]
fn a_stale_success_cannot_reopen_a_new_lock_generation() {
    let pressure = CachePressure::default();
    assert_eq!(pressure.observed(), None);
    pressure.busy();
    let first = pressure.observed().unwrap();
    pressure.busy();
    pressure.recovered(first);
    let second = pressure.observed().unwrap();
    assert_ne!(first, second);
    pressure.recovered(second);
    assert_eq!(pressure.observed(), None);
}

#[cfg(test)]
#[tokio::test]
async fn probe_wait_is_bounded_and_released_by_the_last_reader() {
    use super::{ListActivity, ReadRefusal, Semaphore};
    let pressure = CachePressure::default();
    let active = ListActivity::default();
    let waiting = Semaphore::new(1);
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let one = active.enter();
    let two = active.enter();
    active
        .wait_for_progress(&pressure, &waiting, deadline)
        .await
        .unwrap();
    pressure.busy();
    let wait = || active.wait_for_progress(&pressure, &waiting, deadline);
    let mut pending = Box::pin(wait());
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(pending.as_mut().poll(&mut cx).is_pending());
    assert_eq!(wait().await.unwrap_err(), ReadRefusal::QueueFull);
    drop(pending);
    assert_eq!(waiting.available_permits(), 1);
    assert_eq!(
        active
            .wait_for_progress(&pressure, &waiting, std::time::Instant::now())
            .await,
        Err(ReadRefusal::Timeout)
    );
    let mut pending = Box::pin(wait());
    assert!(pending.as_mut().poll(&mut cx).is_pending());
    drop(one);
    assert!(pending.as_mut().poll(&mut cx).is_pending());
    drop(two);
    pending.await.unwrap();
    assert_eq!(waiting.available_permits(), 1);
}

// A pooled handle must never keep a short timeout for its next lease. A failed
// read is discarded by query(), so only a successful read needs restoration.
pub(super) fn list_cache_read<T>(
    db: &mut Connection,
    deadline: Instant,
    read: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    let end = deadline.min(Instant::now() + super::READ_BUSY_TIMEOUT);
    db.busy_handler(Some(|attempt| {
        if attempt == 0 {
            CACHE_PRESSURE.busy();
        }
        wait_for_lock(attempt, super::READ_BUSY_TIMEOUT, true)
    }))?;
    let value = within_budget(end, || read(db))?;
    db.busy_timeout(super::READ_BUSY_TIMEOUT)?;
    Ok(value)
}

thread_local! {
    static DEADLINE: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

// SQLite invokes the busy handler synchronously on this blocking worker.
// Charge queueing and every busy callback to the same read. A pooled worker
// must never carry the previous request's deadline into an unrelated query.
pub(super) fn within_budget<T>(deadline: Instant, f: impl FnOnce() -> T) -> T {
    struct Reset(Option<Instant>);
    impl Drop for Reset {
        fn drop(&mut self) {
            DEADLINE.set(self.0);
        }
    }
    let _reset = Reset(DEADLINE.replace(Some(deadline)));
    f()
}

// SQLite's default busy timeout can sleep for another 100 ms after a
// short exclusive commit has ended. Retry only lock acquisition, never the
// user's query, and count time lost to CPU throttling against the same budget.
fn retry_read(attempt: i32) -> bool {
    wait_for_lock(attempt, LOCK_TIMEOUT, crate::panel::list_backlog())
}

// A busy callback retries only SQLite's lock acquisition. It cannot replay
// statements, transactions or publication of the environment files.
pub(super) fn wait_for_lock(attempt: i32, limit: Duration, contended: bool) -> bool {
    backoff(attempt, limit, contended, std::thread::sleep)
}

// Only the serialized environment writer registers here. No SQLite call,
// I/O or backoff sleep runs under this mutex. A reader that observes a
// registered waiter must not lose its signal between registration and
// the condvar's atomic unlock. External lock holders still use the timer.
#[derive(Default)]
struct WriterWake {
    waiting: std::sync::atomic::AtomicBool,
    released: Mutex<bool>,
    changed: std::sync::Condvar,
}

impl WriterWake {
    fn wait(&self, delay: Duration) {
        let mut signal = self.released.lock().unwrap_or_else(|e| e.into_inner());
        *signal = false;
        self.waiting
            .store(true, std::sync::atomic::Ordering::Release);
        let _result = self
            .changed
            .wait_timeout_while(signal, delay, |ready| !*ready);
        self.waiting
            .store(false, std::sync::atomic::Ordering::Release);
    }

    fn notify(&self) {
        use std::sync::atomic::Ordering::Acquire;
        if !self.waiting.load(Acquire) {
            return;
        }
        let mut signal = self.released.lock().unwrap_or_else(|e| e.into_inner());
        if self.waiting.load(Acquire) && !*signal {
            *signal = true;
            self.changed.notify_one();
        }
    }
}

static WRITER: std::sync::LazyLock<WriterWake> = std::sync::LazyLock::new(WriterWake::default);

pub(crate) fn wait_for_writer_lock(attempt: i32, limit: Duration) -> bool {
    backoff(attempt, limit, true, |delay| WRITER.wait(delay))
}

pub(crate) fn wake_writer() {
    WRITER.notify();
}

fn backoff(attempt: i32, limit: Duration, contended: bool, sleep: impl FnOnce(Duration)) -> bool {
    thread_local! {
        static START: std::cell::Cell<Instant> = std::cell::Cell::new(Instant::now());
    }
    START.with(|start| {
        if attempt == 0 {
            start.set(Instant::now());
        }
        let elapsed = start.get().elapsed();
        let remaining = limit.saturating_sub(elapsed);
        let left = DEADLINE.get().map_or(remaining, |end| {
            remaining.min(end.saturating_duration_since(Instant::now()))
        });
        if left.is_zero() {
            return false;
        }
        // When a short exclusive transaction stalls a whole burst, a single
        // 32 ms sleep also delays every follower. Only contended operations
        // poll more often. No background timer, and no extra lock budget.
        let cap = if elapsed < Duration::from_secs(2) && contended {
            2
        } else if elapsed < Duration::from_millis(250) {
            3
        } else {
            5
        };
        let delay = Duration::from_millis(1 << attempt.clamp(0, cap));
        sleep(delay.min(left));
        true
    })
}

pub(crate) fn query<T>(
    path: &Path,
    read: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    query_with_cache_deadline(path, None, read)
}

pub(super) fn query_with_cache_deadline<T>(
    path: &Path,
    cache_deadline: Option<Instant>,
    read: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    let Some(key) = identity(path) else {
        let mut db = super::open(path)?;
        return match cache_deadline {
            Some(end) => list_cache_read(&mut db, end, read),
            None => read(&mut db),
        };
    };
    // Neither open, query nor close under the pool mutex. A lease is
    // exclusive to the same blocking worker until its final statement ends.
    let cached = IDLE.lock().ok().and_then(|mut idle| {
        let index = idle
            .iter()
            .rposition(|r| r.path == path && r.identity == key)?;
        idle.remove(index)
    });
    let fresh = cached.is_none();
    let mut reader = match cached {
        Some(r) => r,
        None => {
            let db = super::open(path)?;
            if path
                .file_name()
                .is_some_and(|name| name == "database.sqlite")
            {
                db.busy_handler(Some(retry_read))?;
            }
            Reader {
                path: path.to_owned(),
                identity: key,
                db,
            }
        }
    };
    // Even PRAGMA cache_size may need the schema lock on a cold connection.
    // Charge initialization and the actual read to the same lease.
    let execute = |db: &mut Connection| {
        if fresh {
            db.pragma_update(None, "cache_size", -256)?;
        }
        read(db)
    };
    let out = match cache_deadline {
        Some(end) => list_cache_read(&mut reader.db, end, execute),
        None => execute(&mut reader.db),
    }?;
    if reader.db.is_autocommit() && path.ends_with("database.sqlite") {
        wake_writer();
    }
    if identity(path) != Some(key) {
        return Err(rusqlite::Error::InvalidPath(path.to_owned()));
    }
    if reader.db.is_autocommit()
        && let Ok(mut idle) = IDLE.lock()
    {
        let evicted = if idle.len() >= 4 {
            idle.pop_front()
        } else {
            None
        };
        idle.push_back(reader);
        drop(idle);
        drop(evicted);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writer_signal_covers_registration_and_is_not_replayed() {
        use std::sync::atomic::Ordering::Release;
        let wake = WriterWake::default();
        let guard = wake.released.lock().unwrap();
        wake.waiting.store(true, Release);
        std::thread::scope(|scope| {
            let reader = scope.spawn(|| wake.notify());
            let (flag, _) = wake
                .changed
                .wait_timeout_while(guard, Duration::from_secs(2), |ready| !*ready)
                .unwrap();
            assert!(*flag);
            wake.waiting.store(false, Release);
            drop(flag);
            reader.join().unwrap();
        });
        wake.wait(Duration::ZERO);
        wake.notify();
        assert!(!*wake.released.lock().unwrap());
    }

    #[test]
    fn busy_wait_does_not_restart_the_queue_budget() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("database.sqlite");
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch("CREATE TABLE sessions(value);INSERT INTO sessions VALUES(1)")
            .unwrap();
        assert_eq!(query(&path, current).unwrap(), 1);
        writer.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let start = Instant::now();
        let err =
            within_budget(start + Duration::from_millis(50), || query(&path, current)).unwrap_err();
        assert_eq!(
            err.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy)
        );
        assert!(start.elapsed() < Duration::from_secs(2));
        assert_eq!(DEADLINE.get(), None);
        writer.execute_batch("ROLLBACK").unwrap();
        assert_eq!(query(&path, current).unwrap(), 1);
    }

    #[test]
    fn nested_deadline_restored_even_when_read_panics() {
        let outer = Instant::now() + LOCK_TIMEOUT;
        within_budget(outer, || {
            let _ = std::panic::catch_unwind(|| within_budget(Instant::now(), || panic!()));
            assert_eq!(DEADLINE.get(), Some(outer));
        });
        assert_eq!(DEADLINE.get(), None);
    }

    fn current(db: &mut Connection) -> rusqlite::Result<i64> {
        db.query_row("SELECT value FROM sessions", [], |r| r.get(0))
    }

    #[test]
    fn locked_pages_observe_committed_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("database.sqlite");
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch("CREATE TABLE sessions(value);INSERT INTO sessions VALUES(1)")
            .unwrap();
        assert_eq!(query(&path, current).unwrap(), 1);
        writer
            .execute_batch("BEGIN EXCLUSIVE;UPDATE sessions SET value=2")
            .unwrap();
        std::thread::scope(|scope| {
            let read = scope.spawn(|| query(&path, current));
            std::thread::sleep(std::time::Duration::from_millis(35));
            writer.execute_batch("COMMIT").unwrap();
            assert_eq!(read.join().unwrap().unwrap(), 2);
        });
    }

    #[tokio::test]
    async fn list_deadline_is_scoped_and_cache_timeout_is_restored() {
        let end = Instant::now() + Duration::from_millis(75);
        LIST_DEADLINE
            .scope(end, async {
                assert_eq!(read_deadline(), end);
                let mut db = Connection::open_in_memory().unwrap();
                db.busy_timeout(super::super::READ_BUSY_TIMEOUT).unwrap();
                let timeout = |db: &mut Connection| {
                    db.query_row("PRAGMA busy_timeout", [], |row| row.get::<_, u64>(0))
                };
                assert!(list_cache_read(&mut db, end, timeout).unwrap() <= 75);
                assert_eq!(
                    timeout(&mut db).unwrap(),
                    super::super::READ_BUSY_TIMEOUT.as_millis() as u64
                );
            })
            .await;
        assert!(read_deadline() > end);
    }

    #[test]
    fn cache_wait_respects_remaining_time_and_restores_outer_budget() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keyv.sqlite");
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch("CREATE TABLE sessions(value);INSERT INTO sessions VALUES(1)")
            .unwrap();
        let outer = Instant::now() + LOCK_TIMEOUT;
        for value in [2, 3] {
            // The first pass starts cold. The successful read after releasing
            // the lock returns a connection for the second pass.
            writer.execute_batch("BEGIN EXCLUSIVE").unwrap();
            within_budget(outer, || {
                let end = Instant::now() + Duration::from_millis(35);
                let error = query_with_cache_deadline(&path, Some(end), current).unwrap_err();
                assert_eq!(
                    error.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy)
                );
                assert!(Instant::now() < end + Duration::from_secs(1));
                assert_eq!(DEADLINE.get(), Some(outer));
            });
            writer
                .execute_batch("UPDATE sessions SET value=value+1;COMMIT")
                .unwrap();
            assert_eq!(
                query_with_cache_deadline(&path, Some(outer), current).unwrap(),
                value
            );
        }
        assert_eq!(DEADLINE.get(), None);
    }

    #[test]
    fn sees_revocations_and_replaced_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keyv.sqlite");
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch("CREATE TABLE sessions(value);INSERT INTO sessions VALUES(1)")
            .unwrap();
        assert_eq!(query(&path, current).unwrap(), 1);
        writer.execute_batch("UPDATE sessions SET value=0").unwrap();
        assert_eq!(query(&path, current).unwrap(), 0);
        assert!(query(&path, |db| db.execute("DELETE FROM sessions", [])).is_err());
        query(&path, |db| {
            db.execute_batch("BEGIN; SELECT * FROM sessions")
        })
        .unwrap();
        writer.execute_batch("UPDATE sessions SET value=2").unwrap();
        assert_eq!(query(&path, current).unwrap(), 2);
        let fresh = dir.path().join("replacement");
        Connection::open(&fresh)
            .unwrap()
            .execute_batch("CREATE TABLE sessions(value); INSERT INTO sessions VALUES(3)")
            .unwrap();
        let result = query(&path, |db| {
            fs::rename(&fresh, &path).unwrap();
            current(db)
        });
        assert!(result.is_err());
        assert_eq!(query(&path, current).unwrap(), 3);
        fs::remove_file(&path).unwrap();
        assert!(query(&path, current).is_err());
    }
}
