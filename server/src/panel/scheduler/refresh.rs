//! SQLite data_version remains authoritative. Filesystem events only shorten
//! the wait for the next check, including WAL and rollback-journal writes.
use std::{path::Path, time::Duration};
use tokio::time::{Instant, sleep_until};

const FAST: Duration = Duration::from_millis(250);
// After a filesystem hint, keep one short follow-up check: the write
// may precede COMMIT. Only a complete quiet window earns a longer sleep.
const FOLLOW_UP: Duration = Duration::from_secs(2);
const IDLE: Duration = Duration::from_secs(10);

pub(super) struct Refresh {
    quiet: bool,
    next: Instant,
    earliest: Instant,
    #[cfg(target_os = "linux")]
    changes: Option<tokio::io::unix::AsyncFd<std::fs::File>>,
}

impl Refresh {
    pub(super) fn new(path: &Path) -> Self {
        Self {
            quiet: false,
            next: Instant::now(),
            earliest: Instant::now(),
            #[cfg(target_os = "linux")]
            changes: watch(path).ok(),
        }
    }

    pub(super) fn arm(&mut self, busy: bool, subscription: Option<i64>) {
        let until_due = subscription.map_or(IDLE, |at| {
            Duration::from_millis(at.saturating_sub(super::now()).max(1) as u64)
        });
        #[cfg(target_os = "linux")]
        let fast = busy || self.changes.is_none();
        #[cfg(not(target_os = "linux"))]
        let fast = true;
        let now = Instant::now();
        self.earliest = now + FAST;
        let limit = if fast {
            FAST
        } else if self.quiet {
            IDLE
        } else {
            FOLLOW_UP
        };
        let wait = until_due.min(limit);
        self.next = now + wait;
        // If a control message arms us again before this sleep completes
        // we have no evidence that the interval was quiet.
        self.quiet = false;
    }

    pub(super) async fn tick(&mut self) {
        #[cfg(target_os = "linux")]
        if let Some(changes) = &self.changes
            && self.next > Instant::now() + FAST
        {
            tokio::select! {
                _ = sleep_until(self.next) => {
                    self.quiet = self.next.duration_since(self.earliest) >= FOLLOW_UP - FAST;
                    return;
                }
                result = changed(changes) => {
                    if result.is_err() {
                        self.changes = None;
                    }
                    // Persist the coalescing deadline across cancelled select!
                    // futures. New events and probes cannot postpone it.
                    self.next = self.next.min(self.earliest.max(Instant::now() + Duration::from_millis(50)));
                }
            }
        }
        sleep_until(self.next).await;
    }
}

#[cfg(target_os = "linux")]
fn watch(path: &Path) -> std::io::Result<tokio::io::unix::AsyncFd<std::fs::File>> {
    use std::{
        ffi::CString,
        fs::File,
        io,
        os::fd::{AsRawFd, FromRawFd},
    };
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let dir = CString::new(parent.as_os_str().as_encoded_bytes())?;
    // SAFETY: the fresh descriptor is owned by File on every success path.
    let raw = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe { File::from_raw_fd(raw) };
    let events = libc::IN_MODIFY
        | libc::IN_CLOSE_WRITE
        | libc::IN_MOVED_TO
        | libc::IN_DELETE
        | libc::IN_MOVE_SELF
        | libc::IN_DELETE_SELF
        | libc::IN_ONLYDIR;
    // SAFETY: dir is NUL terminated and fd remains live for the call.
    if unsafe { libc::inotify_add_watch(fd.as_raw_fd(), dir.as_ptr(), events) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: File transfers sole ownership of this open descriptor to
    // AsyncFd. Reads borrow it and never replace or close the descriptor.
    unsafe { Ok(tokio::io::unix::AsyncFd::register(fd)?) }
}

#[cfg(target_os = "linux")]
async fn changed(fd: &tokio::io::unix::AsyncFd<std::fs::File>) -> std::io::Result<()> {
    use std::io::{self, Read};
    loop {
        let mut ready = fd.readable().await?;
        // One bounded batch per wake. Keep the readiness flag until EAGAIN
        // so writes arriving while the scheduler runs cannot be lost.
        let mut buf = [0u8; 4096];
        if let Ok(result) = ready.try_io(|fd| fd.get_ref().read(&mut buf)) {
            let mut events = &buf[..result?];
            while events.len() >= size_of::<libc::inotify_event>() {
                // SAFETY: the header fits and contains only integer fields.
                let event = unsafe {
                    events
                        .as_ptr()
                        .cast::<libc::inotify_event>()
                        .read_unaligned()
                };
                if event.mask
                    & (libc::IN_IGNORED
                        | libc::IN_MOVE_SELF
                        | libc::IN_DELETE_SELF
                        | libc::IN_UNMOUNT)
                    != 0
                {
                    return Err(io::ErrorKind::NotFound.into());
                }
                events = &events[size_of::<libc::inotify_event>() + event.len as usize..];
            }
            return Ok(());
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[tokio::test]
    async fn only_back_off_after_a_quiet_window() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let writer = Connection::open(&path).unwrap();
        let mut refresh = Refresh::new(&path);
        refresh.arm(false, None);
        assert!(refresh.next <= Instant::now() + FOLLOW_UP);
        refresh.tick().await;
        refresh.arm(false, None);
        assert!(refresh.next > Instant::now() + FOLLOW_UP);
        // Neither a real commit nor losing the watched directory should
        // wait for the long safety timeout.
        writer.execute_batch("CREATE TABLE t(x)").unwrap();
        tokio::time::timeout(Duration::from_secs(1), refresh.tick())
            .await
            .unwrap();
        refresh.arm(false, None);
        assert!(refresh.next <= Instant::now() + FOLLOW_UP);
        refresh.quiet = true;
        refresh.arm(false, Some(super::super::now() + 70));
        assert!(refresh.next <= Instant::now() + Duration::from_millis(70));
        refresh.quiet = true;
        refresh.arm(true, None);
        assert!(refresh.next <= Instant::now() + FAST);
        drop(writer);
        refresh.quiet = true;
        refresh.arm(false, None);
        dir.close().unwrap();
        tokio::time::timeout(Duration::from_secs(1), refresh.tick())
            .await
            .unwrap();
        assert!(refresh.changes.is_none());
    }

    #[tokio::test]
    async fn idle_wakes_on_external_commits_and_falls_back_without_a_watch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let writer = Connection::open(&path).unwrap();
        for mode in ["WAL", "DELETE"] {
            writer.pragma_update(None, "journal_mode", mode).unwrap();
            let mut refresh = Refresh::new(&path);
            refresh.arm(false, None);
            assert!(refresh.next > Instant::now() + FAST);
            writer
                .execute_batch("CREATE TABLE IF NOT EXISTS t(x); INSERT INTO t VALUES(1)")
                .unwrap();
            tokio::time::timeout(Duration::from_secs(1), refresh.tick())
                .await
                .unwrap();
            refresh.arm(true, None);
            assert!(refresh.next <= Instant::now() + FAST);
            refresh.arm(false, Some(super::super::now() + 75));
            assert!(refresh.next <= Instant::now() + Duration::from_millis(75));
        }
        let mut fallback = Refresh::new(&path.join("absent"));
        fallback.arm(false, None);
        assert!(fallback.next <= Instant::now() + FAST);
    }
}
