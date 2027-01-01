//! Panel diagnostics only. Never persist URLs, user input, commands or error bodies.
use chrono::NaiveDate;
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, OnceLock, atomic::{AtomicU32, Ordering}},
    time::Duration,
};

const LIMIT: u64 = 20 * 1024 * 1024;
const MAX_PENDING: usize = 256;
static DIR: OnceLock<PathBuf> = OnceLock::new();
static WRITER: Mutex<()> = Mutex::new(());
static BUFFER: Mutex<Buffer> = Mutex::new(Buffer {
    lines: Vec::new(),
    dropped: 0,
    scheduled: false,
});

struct Buffer {
    lines: Vec<(NaiveDate, String)>,
    dropped: usize,
    scheduled: bool,
}

impl Buffer {
    fn push(&mut self, day: NaiveDate, line: String) {
        if self.lines.len() < MAX_PENDING {
            self.lines.push((day, line));
        } else {
            self.dropped = self.dropped.saturating_add(1);
        }
    }
}

pub(crate) fn text(zh: &'static str, en: &'static str) -> &'static str {
    static EN: LazyLock<bool> = LazyLock::new(crate::startup::log::english);
    if *EN { en } else { zh }
}

fn enabled(level: &str) -> bool {
    static LEVEL: LazyLock<String> = LazyLock::new(|| {
        std::env::var("LOG_LEVEL").unwrap_or_default().to_ascii_lowercase()
    });
    allowed(&LEVEL, level)
}

fn allowed(filter: &str, level: &str) -> bool {
    match filter {
        "error" => level == "error",
        "warn" => matches!(level, "warn" | "error"),
        _ => level != "debug" || filter == "debug",
    }
}

// Startup events precede directory creation on a fresh volume. Only the live
// panel binds a destination, after validating the volume and before TZ exec.
pub(crate) fn attach(data: &Path) {
    let _ = DIR.set(data.join("syslog"));
    flush();
}

pub(crate) fn info(zh: &'static str, en: &'static str) {
    event("info", text(zh, en));
}

pub(crate) fn warn(zh: &'static str, en: &'static str) {
    let message = text(zh, en);
    eprintln!("{message}");
    event("warn", message);
}

pub(crate) fn startup(elapsed: Duration) {
    if std::env::var("QL_STARTUP_TIMING").as_deref() == Ok("1") {
        let message = format!(
            "[boot:timing] rust:http {}ms (PID: {})",
            elapsed.as_millis(),
            std::process::id()
        );
        eprintln!("{message}");
        event("info", &message);
    }
}

fn request_level(status: u16, elapsed: Duration, debug: bool) -> Option<&'static str> {
    static OFFSET: AtomicU32 = AtomicU32::new(0);
    if status >= 500 {
        Some("error")
    } else if elapsed > Duration::from_secs(1) {
        Some("warn")
    } else if debug && OFFSET.fetch_add(1, Ordering::Relaxed).is_multiple_of(10) {
        Some("debug")
    } else {
        None
    }
}

pub(crate) fn request(method: &str, route: &str, status: u16, elapsed: Duration) {
    let Some(level) = request_level(status, elapsed, enabled("debug")) else {
        return;
    };
    if !enabled(level) {
        return;
    }
    // This middleware runs before route matching. Only allow known constants.
    let method = match method {
        "GET" | "POST" | "PUT" | "DELETE" | "PATCH" | "HEAD" => method,
        _ => "?",
    };
    let area = match route.split('/').nth(2) {
        Some(s @ ("crons" | "scripts" | "subscriptions" | "envs" | "logs" | "system"
            | "dependencies" | "apps" | "user" | "auth" | "configs")) => s,
        _ => "?",
    };
    let label = match level {
        "error" => text("请求失败", "HTTP request failed"),
        "warn" => text("慢请求", "Slow request detected"),
        _ => text("请求采样", "http_request"),
    };
    event(level, &format!("{label} {method} {area} HTTP {status} {} ms", elapsed.as_millis()));
}

pub(crate) fn event(level: &'static str, message: &str) {
    if !crate::bootstrap::enabled() || !enabled(level) {
        return;
    }
    let Some((day, line)) = format_line(level, message) else { return };
    let Ok(mut buffer) = BUFFER.lock() else { return };
    buffer.push(day, line);
    if buffer.scheduled || DIR.get().is_none() {
        return;
    }
    // No idle polling, permanent thread or unbounded blocking-pool queue.
    // Errors outside the runtime are drained by the launcher before exit.
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        buffer.scheduled = true;
        runtime.spawn(async {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let _ = tokio::task::spawn_blocking(|| drain(true)).await;
        });
    }
}

fn format_line(level: &str, message: &str) -> Option<(NaiveDate, String)> {
    let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: localtime_r initializes our tm only on success.
    let t = unsafe {
        let now = libc::time(std::ptr::null_mut());
        if libc::localtime_r(&now, local.as_mut_ptr()).is_null() {
            return None;
        }
        local.assume_init()
    };
    let day = NaiveDate::from_ymd_opt(t.tm_year + 1900, t.tm_mon as u32 + 1, t.tm_mday as u32)?;
    let icon = match level {
        "error" => "❌",
        "warn" => "⚠️",
        "debug" => "🐛",
        _ => "ℹ️",
    };
    let line = format!(
        "[{icon}{level} {day} {:02}:{:02}:{:02}]: {message}\n",
        t.tm_hour, t.tm_min, t.tm_sec
    );
    Some((day, line))
}

pub(crate) fn flush() {
    drain(false);
}

fn drain(worker: bool) {
    let Some(dir) = DIR.get() else { return };
    let Ok(_guard) = WRITER.lock() else { return };
    let (mut lines, dropped) = {
        let Ok(mut buffer) = BUFFER.lock() else { return };
        if worker {
            buffer.scheduled = false;
        }
        (std::mem::take(&mut buffer.lines), std::mem::take(&mut buffer.dropped))
    };
    if dropped > 0 {
        let label = text("系统日志缓冲区已满，省略条数", "System log buffer full, dropped");
        let level = if enabled("warn") { "warn" } else { "error" };
        if let Some(line) = format_line(level, &format!("{label} {dropped}")) {
            lines.push(line);
        }
    }
    for chunk in lines.chunk_by(|a, b| a.0 == b.0) {
        let mut bytes = Vec::new();
        for (_, line) in chunk {
            bytes.extend_from_slice(line.as_bytes());
        }
        if append(dir, chunk[0].0, &bytes, LIMIT).is_err() {
            eprintln!("{}", text("无法写入系统日志", "Could not write system log"));
        }
    }
}

pub(super) fn clear_pending() -> io::Result<std::sync::MutexGuard<'static, ()>> {
    let guard = WRITER.lock().map_err(|_| io::Error::other("writer unavailable"))?;
    let mut buffer = BUFFER.lock().map_err(|_| io::Error::other("buffer unavailable"))?;
    buffer.lines.clear();
    buffer.dropped = 0;
    Ok(guard)
}

fn name(day: NaiveDate, part: u32) -> String {
    format!("panel-{day}-{part:05}.log")
}
fn managed(file: &str) -> Option<(NaiveDate, u32)> {
    let (date, sequence) = file
        .strip_prefix("panel-")?
        .strip_suffix(".log")?
        .rsplit_once('-')?;
    let day = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    let part = sequence.parse().ok()?;
    (part < 100000 && name(day, part) == file).then_some((day, part))
}
fn append(dir: &Path, day: NaiveDate, line: &[u8], limit: u64) -> io::Result<()> {
    if !dir.symlink_metadata()?.is_dir() {
        return Err(io::Error::other("invalid log directory"));
    }
    let mut part = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let Some((date, n)) = entry.file_name().to_str().and_then(managed) else {
            continue;
        };
        let meta = fs::symlink_metadata(entry.path())?;
        if !meta.is_file() || meta.nlink() != 1 {
            continue;
        }
        if date == day && n >= part {
            part = n + u32::from(meta.len().saturating_add(line.len() as u64) > limit);
        } else if (day - date).num_days() >= 7 {
            // Never expire files owned by Node, the user, or other writers.
            let _ = fs::remove_file(entry.path());
        }
    }
    if part >= 100000 {
        return Err(io::Error::other("too many log segments"));
    }
    let mut file = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join(name(day, part)))?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(io::Error::other("invalid log target"));
    }
    file.write_all(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filters_and_formats_panel_levels() {
        for (level, prefix) in [
            ("error", "[❌error "),
            ("warn", "[⚠️warn "),
            ("info", "[ℹ️info "),
            ("debug", "[🐛debug "),
        ] {
            let (_, line) = format_line(level, "测试").unwrap();
            assert!(line.starts_with(prefix) && line.ends_with("]: 测试\n"));
            assert_eq!(allowed("error", level), level == "error");
            assert_eq!(allowed("warn", level), matches!(level, "warn" | "error"));
            assert_eq!(allowed("", level), level != "debug");
            assert!(allowed("debug", level));
        }
        assert_eq!(request_level(200, Duration::from_secs(1), false), None);
        assert_eq!(request_level(200, Duration::from_millis(1001), false), Some("warn"));
        assert_eq!(request_level(503, Duration::ZERO, false), Some("error"));
        assert_eq!(request_level(500, Duration::from_secs(2), true), Some("error"));
    }

    #[test]
    fn pending_diagnostics_remain_bounded() {
        let mut buffer = Buffer { lines: vec![], dropped: 0, scheduled: false };
        let day = NaiveDate::from_ymd_opt(2026, 3, 11).unwrap();
        for _ in 0..MAX_PENDING + 7 {
            buffer.push(day, "task".into());
        }
        assert_eq!(buffer.lines.len(), MAX_PENDING);
        assert_eq!(buffer.dropped, 7);
    }

    #[test]
    fn rotates_retains_clears_and_reopens() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("syslog");
        fs::create_dir(&dir).unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 3, 11).unwrap();
        let old = day - chrono::Days::new(7);
        let kept = day - chrono::Days::new(6);
        for file in [name(old, 0), name(kept, 0), "other.log".into()] {
            fs::write(dir.join(file), "one").unwrap();
        }
        append(&dir, day, b"abc", 3).unwrap();
        append(&dir, day, b"def", 3).unwrap();
        assert!(!dir.join(name(old, 0)).exists());
        assert!(dir.join(name(kept, 0)).exists() && dir.join("other.log").exists());
        assert_eq!(fs::read(dir.join(name(day, 1))).unwrap(), b"def");
        super::super::clear(root.path()).unwrap();
        append(&dir, day, b"ghi", 3).unwrap();
        assert_eq!(fs::read(dir.join(name(day, 1))).unwrap(), b"ghi");
        let target = root.path().join("target");
        fs::write(&target, b"safe").unwrap();
        std::os::unix::fs::symlink(&target, dir.join(name(day, 2))).unwrap();
        assert!(append(&dir, day, b"new", 3).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"safe");
    }
}
