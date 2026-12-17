//! A bounded idle pool for the standalone panel. Never cache session values,
//! transactions or a handle to a previous generation of the database.
use rusqlite::Connection;
use std::{
    collections::VecDeque,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Mutex,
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

// SQLite's default busy timeout can sleep for another 100 ms after a
// short exclusive commit has ended. Retry only lock acquisition, never the
// user's query, and count time lost to CPU throttling against the same budget.
fn retry_read(attempt: i32) -> bool {
    use std::time::{Duration, Instant};
    thread_local! {
        static START: std::cell::Cell<Instant> = std::cell::Cell::new(Instant::now());
    }
    START.with(|start| {
        if attempt == 0 {
            start.set(Instant::now());
        }
        let left = crate::READ_BUSY_TIMEOUT.saturating_sub(start.get().elapsed());
        if left.is_zero() {
            return false;
        }
        let delay = Duration::from_millis(1 << attempt.clamp(0, 3));
        std::thread::sleep(delay.min(left));
        true
    })
}

pub(super) fn query<T>(
    path: &Path,
    read: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    let Some(key) = identity(path) else {
        return read(&mut super::open(path)?);
    };
    // Neither open, query nor close under the pool mutex. A lease is
    // exclusive to the same blocking worker until its final statement ends.
    let cached = IDLE.lock().ok().and_then(|mut idle| {
        let index = idle
            .iter()
            .rposition(|r| r.path == path && r.identity == key)?;
        idle.remove(index)
    });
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
            db.pragma_update(None, "cache_size", -256)?;
            Reader {
                path: path.to_owned(),
                identity: key,
                db,
            }
        }
    };
    let out = read(&mut reader.db)?;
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
