//! Low-volume panel lifecycle events. Only fixed messages and numeric metrics:
//! never include command lines, request bodies, credentials or download URLs.
use chrono::NaiveDate;
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::Mutex,
};

const LIMIT: u64 = 20 * 1024 * 1024;
static WRITER: Mutex<()> = Mutex::new(());

pub(crate) fn info(data: &Path, message: &'static str) {
    event(data, "info", message);
}
pub(crate) fn warn(data: &Path, message: &'static str) {
    eprintln!("{message}");
    event(data, "warn", message);
}

fn enabled(level: &str) -> bool {
    static LEVEL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        std::env::var("LOG_LEVEL")
            .unwrap_or_default()
            .to_ascii_lowercase()
    });
    match LEVEL.as_str() {
        "error" => false,
        "warn" => level == "warn",
        _ => level != "debug" || LEVEL.as_str() == "debug",
    }
}
pub(crate) fn startup(data: &Path, elapsed: std::time::Duration) {
    if std::env::var("QL_STARTUP_TIMING").as_deref() == Ok("1") {
        let message = format!(
            "[boot:timing] rust:http {}ms (PID: {})",
            elapsed.as_millis(),
            std::process::id()
        );
        eprintln!("{message}");
        event(data, "info", &message)
    }
}
pub(crate) fn request(data: &Path, status: u16, elapsed: std::time::Duration) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static OFFSET: AtomicU32 = AtomicU32::new(0);
    static WRITING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let slow = elapsed > std::time::Duration::from_secs(1);
    let sampled = OFFSET.fetch_add(1, Ordering::Relaxed).is_multiple_of(10);
    if !slow && !(sampled && enabled("debug")) {
        return;
    }
    // Never enqueue a backlog of blocking log jobs while the service is slow.
    let Ok(permit) = WRITING.try_acquire() else {
        return;
    };
    let data = data.to_owned();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let label = if slow {
            "Slow request detected"
        } else {
            "http_request"
        };
        let line = format!("{label} HTTP {status} took {}ms", elapsed.as_millis());
        if slow {
            eprintln!("{line}")
        }
        event(&data, if slow { "warn" } else { "debug" }, &line);
    });
}

fn event(data: &Path, level: &str, message: &str) {
    if !enabled(level) {
        return;
    }
    let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: time takes a null output pointer. localtime_r initializes
    // our caller-owned tm only on success and neither pointer escapes.
    let t = unsafe {
        let now = libc::time(std::ptr::null_mut());
        if libc::localtime_r(&now, local.as_mut_ptr()).is_null() {
            return;
        }
        local.assume_init()
    };
    let Some(day) =
        NaiveDate::from_ymd_opt(t.tm_year + 1900, (t.tm_mon + 1) as u32, t.tm_mday as u32)
    else {
        return;
    };
    let line = format!(
        "[{level} {day} {:02}:{:02}:{:02}] {message}\n",
        t.tm_hour, t.tm_min, t.tm_sec
    );
    if append(&data.join("syslog"), day, line.as_bytes(), LIMIT).is_err() {
        eprintln!("Could not write system log");
    }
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
    let _guard = WRITER
        .lock()
        .map_err(|_| io::Error::other("writer unavailable"))?;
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
