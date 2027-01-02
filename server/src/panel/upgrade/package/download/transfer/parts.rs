//! Resume only completed ranges. The same exclusive upgrade lock protects
//! the cache across worker restarts. Never trust cached data at activation.
use super::{Job, Result, protocol, receive, regular, snapshot, transfer_error};
use crate::panel::upgrade::lock;
use std::{
    fs,
    io::{self, Read, Seek, Write},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

// A 1 MiB range cannot complete on an 8 KiB/s link in a 120s slice.
const CHUNK: u64 = 512 << 10;
const WIDTH: usize = 6;

const INVALID: &str = "升级包分段响应不匹配，已停止下载";
const TIMEOUT: &str = "下载超时，已保留完整分段，请重试";
const INTERRUPTED: &str = "下载连接中断，已保留完整分段，请重试";

// Older curl builds do not implement %header{...}. Keep headers in memory,
// never in logs or the cache (redirects can include temporary credentials).
fn final_range(headers: &[u8]) -> Result<Option<&str>> {
    let mut value = None;
    for line in headers.rsplit(|&b| b == b'\n') {
        if line.starts_with(b"HTTP/") {
            return Ok(value);
        }
        if let Some((name, rest)) = line.split_at_checked(b"Content-Range:".len())
            && name.eq_ignore_ascii_case(b"Content-Range:")
        {
            if value.is_some() {
                return Err(INVALID.into());
            }
            value = Some(std::str::from_utf8(rest).map_err(|_| INVALID)?.trim());
        }
    }
    Ok(None)
}

#[test]
fn range_metadata_belongs_to_the_last_response() {
    let redirect =
        b"HTTP/1.1 302 Found\r\nContent-Range: bytes 0-2/6\r\n\r\nHTTP/1.1 200 OK\r\n\r\n";
    assert_eq!(final_range(redirect).unwrap(), None);
    assert_eq!(
        final_range(b"HTTP/1.1 206 Partial Content\r\ncontent-range: bytes 3-5/6\r\n\r\n").unwrap(),
        Some("bytes 3-5/6")
    );
    assert!(final_range(b"HTTP/1.1 206\r\ncontent-range: a\r\nContent-Range: b\r\n\r\n").is_err());
}

// Each retry owns the same verified prefix. Only finished segments are
// published to the on-disk cache and counted in the status response.
struct Segment {
    start: u64,
    prefix: Option<tempfile::NamedTempFile>,
    stalls: u8,
}

enum Transfer {
    Complete,
    Retry,
    Throttled,
    NoRanges,
}

struct Window {
    width: usize,
    clean: u8,
    previous_rate: u64,
}

impl Window {
    fn new() -> Self {
        Self {
            width: 1,
            clean: 0,
            previous_rate: 0,
        }
    }

    fn observe(&mut self, bytes: u64, elapsed: Duration, interrupted: bool) {
        let rate = bytes.saturating_mul(1000) / (elapsed.as_millis() as u64).max(1);
        let regression = self.width > 1 && rate < self.previous_rate / 2;
        let growing = self.width > 1 && rate > self.previous_rate + self.previous_rate / 10;
        self.previous_rate = rate;
        if interrupted || regression {
            self.width = 1;
            self.clean = 0;
            return;
        }
        // Per-connection caps can keep every stream below 32 KiB/s.
        // Probe a second stream after two clean batches on slow links,
        // but stop scaling if aggregate throughput has flattened.
        self.clean = self.clean.saturating_add(1);
        let fast = rate >= 32 * 1024 * self.width as u64;
        if fast || growing || (self.width == 1 && self.clean >= 2) {
            self.width = (self.width + 1).min(WIDTH);
            self.clean = 0;
        }
    }
}

struct Package<'a> {
    url: &'a str,
    cache: &'a Path,
    size: u64,
    until: Instant,
}

// Probe only below 32 KiB/s. The eight-second budget requires the
// replica to deliver a full range at least twice as fast.
// A fast concurrent batch must not be mistaken for a slow single stream.
fn slow_primary(bytes: u64, elapsed: Duration) -> bool {
    bytes >= CHUNK && elapsed >= Duration::from_secs(16 * bytes.div_ceil(CHUNK))
}

#[test]
fn probe_slow_primary() {
    assert!(!slow_primary(0, Duration::from_secs(60)));
    assert!(!slow_primary(CHUNK, Duration::from_secs(15)));
    assert!(slow_primary(CHUNK, Duration::from_secs(16)));
    assert!(!slow_primary(2 * CHUNK, Duration::from_secs(20)));
    assert!(slow_primary(2 * CHUNK, Duration::from_secs(32)));
}

impl Package<'_> {
    fn seconds(&self) -> Result<u64> {
        let n = self
            .until
            .saturating_duration_since(Instant::now())
            .as_secs();
        if n == 0 {
            return Err(TIMEOUT.into());
        }
        Ok(n)
    }
    fn length(&self, start: u64) -> u64 {
        (self.size - start).min(CHUNK)
    }
    fn range(&self, part: &mut Segment) -> Result<Transfer> {
        let start = part.start;
        let n = self.length(start);
        let end = start + n - 1;
        let to = self.cache.join(start.to_string());
        let prefix = match &part.prefix {
            Some(tmp) => tmp.as_file().metadata()?.len(),
            None => 0,
        };
        let span = format!("{}-{end}", start + prefix);
        let piece = tempfile::NamedTempFile::new_in(self.cache)?;
        let mut cmd = Command::new("curl");
        cmd.args([
            "--disable",
            "--globoff",
            "--http1.1",
            "--silent",
            "--fail",
            "--location",
            "--proto",
            protocol(self.url)?,
            "--proto-redir",
            "=https",
            "--user-agent",
            "qinglong-server",
            "--connect-timeout",
            "30",
            "--max-time",
            &self.seconds()?.min(120).to_string(),
            "--speed-limit",
            "1024",
            "--speed-time",
            "90",
            "--max-filesize",
            &(n - prefix).to_string(),
            "--range",
            &span,
            "--dump-header",
            "-",
            "--write-out",
            "%{http_code}",
            "--output",
        ])
        .arg(piece.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
        let out = if super::asset::delivery_url(self.url) {
            let mut child = cmd.args(["--config", "-"]).stdin(Stdio::piped()).spawn()?;
            let sent = writeln!(child.stdin.take().unwrap(), "url = \"{}\"", self.url);
            let out = child.wait_with_output()?;
            sent?;
            out
        } else {
            cmd.args(["--url", self.url])
                .stdin(Stdio::null())
                .output()?
        };
        let (headers, status) = out.stdout.split_last_chunk::<3>().ok_or(INVALID)?;
        let range = final_range(headers)?;
        if status == b"200"
            && range.is_none()
            && (out.status.success() || out.status.code() == Some(63))
        {
            return Ok(Transfer::NoRanges);
        }
        let received = piece.as_file().metadata()?.len();
        let expected = format!("bytes {span}/{}", self.size);
        let exact = status == b"206" && range == Some(expected.as_str());
        let registry = self.url.starts_with(super::mirrors::REGISTRY);
        if !out.status.success() {
            if registry && status == b"429" && out.status.code() == Some(22) {
                return Ok(Transfer::Throttled);
            }
            if super::interrupted(out.status.code())
                || (out.status.code() == Some(22)
                    && (super::transient_http(status) || status == b"403" || status == b"404")
                    && (registry || self.url.starts_with("https://github.com/whyour/qinglong/releases/download/upgrade-rust-")
                        || super::asset::delivery_url(self.url)))
            {
                if received > 0 && (!exact || received >= n - prefix) {
                    return Err(INVALID.into());
                }
                // Count consecutive stalls, not successful short reads.
                // Require material progress to reset the counter. The
                // shared package deadline still bounds all attempts.
                if received >= 32 * 1024 {
                    part.stalls = 0;
                } else {
                    part.stalls += 1;
                }
                if part.stalls >= 3 {
                    return Err(if out.status.code() == Some(28) {
                        TIMEOUT
                    } else {
                        INTERRUPTED
                    }
                    .into());
                }
                if received > 0 {
                    if let Some(tmp) = &mut part.prefix {
                        io::copy(&mut piece.as_file(), tmp.as_file_mut())?;
                    } else {
                        // curl wrote through a separate file descriptor.
                        let mut piece = piece;
                        piece.as_file_mut().seek(io::SeekFrom::End(0))?;
                        part.prefix = Some(piece);
                    }
                }
                return Ok(Transfer::Retry);
            }
            return Err(transfer_error(out.status.code(), false));
        }
        if !exact || received != n - prefix {
            return Err(INVALID.into());
        }
        if let Some(mut tmp) = part.prefix.take() {
            io::copy(&mut piece.as_file(), tmp.as_file_mut())?;
            tmp.persist(&to)?;
        } else {
            piece.persist(&to)?;
        }
        Ok(Transfer::Complete)
    }
    fn collect(
        &self,
        job: &mut Job,
        mut fallback: Option<impl FnOnce() -> Result<String>>,
    ) -> Result<Option<String>> {
        // None means all ranges are ready. A server ignoring Range must
        // supply the entire bound archive itself, even after a source switch.
        let mut mirror = super::mirrors::segments(self.url, self.cache, fallback.is_some());
        let mut alternate: Option<String> = None;
        let mut probed = false;
        let mut missing = std::collections::VecDeque::new();
        let mut done = 0;
        for start in (0..self.size).step_by(CHUNK as usize) {
            let path = self.cache.join(start.to_string());
            if path.try_exists()? && regular(&path)?.metadata()?.len() == self.length(start) {
                done += self.length(start);
            } else {
                missing.push_back(Segment {
                    start,
                    prefix: None,
                    stalls: 0,
                });
            }
        }
        job.progress(done, self.size)?;
        let mut window = Window::new();
        while !missing.is_empty() {
            let registry = alternate.as_deref().is_some_and(|url| url.starts_with(super::mirrors::REGISTRY));
            let width = if registry { 1 } else { window.width };
            let mut batch: Vec<_> = missing.drain(..width.min(missing.len())).collect();
            let started = Instant::now();
            // Join every started worker, even if a sibling failed or a
            // later spawn was refused. No worker can commit after settlement.
            let source = Package {
                url: alternate.as_deref().unwrap_or(self.url),
                ..*self
            };
            let source = &source;
            let results = std::thread::scope(|scope| {
                let workers: Vec<_> = batch
                    .iter_mut()
                    .map(|part| {
                        std::thread::Builder::new().spawn_scoped(scope, move || {
                            source.range(part)
                        })
                    })
                    .collect();
                workers
                    .into_iter()
                    .map(|worker| -> Result<Transfer> {
                        worker?.join().map_err(|_| "download worker interrupted")?
                    })
                    .collect::<Vec<_>>()
            });
            let mut failure = None;
            let mut received = 0;
            let mut retry = false;
            let mut stalls = 0;
            let mut throttled = false;
            let mut whole = false;
            for (part, outcome) in batch.into_iter().zip(results) {
                match outcome {
                    Ok(Transfer::Complete) => received += self.length(part.start),
                    Ok(Transfer::Throttled) => {
                        throttled = true;
                        retry = true;
                        stalls = stalls.max(1);
                        missing.push_front(part);
                    }
                    Ok(Transfer::Retry) => {
                        retry = true;
                        stalls = stalls.max(part.stalls);
                        missing.push_front(part);
                    }
                    Ok(Transfer::NoRanges) => whole = true,
                    Err(error) => {
                        failure.get_or_insert(error);
                    }
                }
            }
            if received > 0 {
                done += received;
                job.progress(done, self.size)?;
            }
            if let Some(error) = failure {
                return Err(error);
            }
            if whole {
                return Ok(Some(alternate.unwrap_or_else(|| self.url.to_owned())));
            }
            // A per-connection cap can be slow without ever stalling. Try
            // one missing full range on the pinned replica, not a HEAD or
            // duplicate download. Keep the primary if the probe fails.
            let elapsed = started.elapsed();
            if !probed && !retry && alternate.is_none() && slow_primary(received, elapsed)
                && let Some(url) = mirror.as_deref()
                && let Some(part) = missing.front()
                && part.prefix.is_none() && self.length(part.start) == CHUNK
            {
                probed = true;
                let mut probe = Segment { start: part.start, prefix: None, stalls: 0 };
                let replica = Package {
                    url,
                    until: self.until.min(Instant::now() + Duration::from_secs(8)),
                    ..*self
                };
                if let Ok(Transfer::Complete) = replica.range(&mut probe) {
                    missing.pop_front();
                    done += CHUNK;
                    job.progress(done, self.size)?;
                    alternate = mirror.take();
                    eprintln!("Slow upgrade source, continuing via GitLab packages");
                }
            }
            // One isolated reset is common under parallel load. Shrink the
            // window and retry just the missing suffix before spending a
            // mirror or an anonymous API request. Never retry a bad digest.
            if stalls == 1 && !throttled && (mirror.is_some() || alternate.is_some()) {
                window.observe(received, started.elapsed(), true);
                continue;
            }
            if stalls > 0 {
                // Only change sources after every sibling has settled.
                // Each alternate is consumed once. The last leg uses the
                // original bound URL, with no new lookup or deadline.
                if let Some(url) = mirror.take() {
                    missing.make_contiguous().sort_unstable_by_key(|part| part.start);
                    alternate = Some(url);
                    eprintln!("Resuming upgrade via GitLab packages");
                } else if let Some(resolve) = fallback.take() {
                    alternate = None;
                    match resolve() {
                        Ok(url) => {
                            alternate = Some(url);
                            eprintln!("Resuming upgrade via the official release API");
                        }
                        Err(e) if super::mirrors::unavailable(e.as_ref()) => {
                            eprintln!("Release API unavailable, resuming the original upgrade URL");
                        }
                        Err(e) => return Err(e),
                    }
                } else if alternate.take().is_some() {
                    eprintln!("Release delivery interrupted, resuming the original upgrade URL");
                } else {
                    // No more switches. Keep the per-segment stall bound.
                    window.observe(received, started.elapsed(), true);
                    continue;
                }
                for part in &mut missing {
                    part.stalls = 0;
                }
            }
            window.observe(received, elapsed, retry);
        }
        Ok(None)
    }
}

// Open at most one cached part at a time, including on low-fd systems.
struct Parts<'a> {
    dir: &'a Path,
    next: u64,
    size: u64,
    part: Option<fs::File>,
}
impl Read for Parts<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if let Some(p) = &mut self.part {
                let n = p.read(buf)?;
                if n != 0 {
                    return Ok(n);
                }
                self.part = None;
            }
            if self.next >= self.size {
                return Ok(0);
            }
            self.part =
                Some(regular(&self.dir.join(self.next.to_string())).map_err(io::Error::other)?);
            self.next += CHUNK;
        }
    }
}

pub(super) fn download(
    url: &str,
    file: &Path,
    size: u64,
    hash: &str,
    official: bool,
    job: &mut Job,
) -> Result<()> {
    let until = Instant::now() + Duration::from_secs((size / 8192).clamp(600, 7200));
    // Only a single validated SHA-256 namespace can occupy disk. The worker
    // owns this private cache; it never accepts file names from a response.
    let root = job.root.join(".tmp/upgrade-parts");
    lock::ensure(&root)?;
    let cache = root.join(hash);
    for item in fs::read_dir(&root)? {
        let p = item?;
        let name = p.file_name();
        if name.len() == 64
            && name.as_encoded_bytes().iter().all(u8::is_ascii_hexdigit)
            && p.path() != cache
            && p.file_type()?.is_dir()
        {
            fs::remove_dir_all(p.path())?;
        }
    }
    lock::ensure(&cache)?;
    let package = Package {
        url,
        cache: &cache,
        size,
        until,
    };
    let fallback = official.then_some(|| super::asset::resolve(url, size, hash, until));
    let whole = if size > CHUNK || official {
        package.collect(job, fallback)?
    } else {
        Some(url.to_owned())
    };
    let actual = if let Some(source) = whole {
        receive(&source, file, size, Some(job), package.seconds()?, "Accept: */*")?
    } else {
        snapshot(
            Parts {
                dir: &cache,
                next: 0,
                size,
                part: None,
            },
            file,
            size,
            None,
        )?
    };
    fs::remove_dir_all(&cache)?;
    if actual != hash || file.metadata()?.len() != size {
        return Err("升级包校验失败，请重新检查更新".into());
    }
    Ok(())
}

#[test]
fn interrupted_response_resumes_only_the_matching_suffix() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/asset", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for (first, data) in [(0, "ab"), (2, "cd"), (4, "ef")] {
            let (mut stream, _) = listener.accept().unwrap();
            let request = BufReader::new(&stream)
                .lines()
                .map(|line| line.unwrap())
                .take_while(|s| !s.is_empty())
                .collect::<Vec<_>>();
            assert!(
                request
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case(&format!("range: bytes={first}-5")))
            );
            write!(stream, "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {first}-5/6\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",6-first).unwrap();
        }
    });
    let cache = tempfile::tempdir().unwrap();
    let package = Package {
        url: &url,
        cache: cache.path(),
        size: 6,
        until: Instant::now() + Duration::from_secs(10),
    };
    let mut part = Segment {
        start: 0,
        prefix: None,
        stalls: 0,
    };
    for expected in [b"ab".as_slice(), b"abcd".as_slice()] {
        assert!(matches!(package.range(&mut part).unwrap(), Transfer::Retry));
        assert!(!cache.path().join("0").exists());
        assert_eq!(
            fs::read(part.prefix.as_ref().unwrap().path()).unwrap(),
            expected
        );
    }
    assert!(matches!(
        package.range(&mut part).unwrap(),
        Transfer::Complete
    ));
    server.join().unwrap();
    assert_eq!(fs::read(cache.path().join("0")).unwrap(), b"abcdef");
}

#[test]
fn concurrency_recovers_gradually_and_shrinks_on_loss_or_throughput_collapse() {
    let mut w = Window::new();
    let fast = Duration::from_secs(1);
    let slow = Duration::from_secs(64);
    w.observe(CHUNK, slow, false);
    assert_eq!(w.width, 1);
    w.observe(CHUNK, slow, false);
    assert_eq!(w.width, 2);
    w.observe(CHUNK * 2, slow, false);
    assert_eq!(w.width, 3);
    w.observe(CHUNK * 2, slow, false);
    assert_eq!(w.width, 3);
    w.observe(CHUNK * 2, slow, false);
    assert_eq!(w.width, 3);
    for width in 3..=WIDTH {
        w.observe(CHUNK * width as u64, fast, false);
        assert_eq!(w.width, (width + 1).min(WIDTH));
    }
    w.observe(CHUNK * 3, slow, false);
    assert_eq!(w.width, 1);
    w.observe(CHUNK, fast, false);
    w.observe(CHUNK, fast, true);
    assert_eq!(w.width, 1);
}

#[test]
fn failed_range_settles_successful_sibling_before_reporting_and_resumes_only_the_gap() {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/asset", listener.local_addr().unwrap());
    let size = CHUNK * 2 + 127;
    let server = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for turn in 0..4 {
            let (mut stream, _) = listener.accept().unwrap();
            let range = BufReader::new(&stream)
                .lines()
                .map(|x| x.unwrap().to_ascii_lowercase())
                .take_while(|s| !s.is_empty())
                .find_map(|s| s.strip_prefix("range: bytes=").map(str::to_owned))
                .unwrap();
            let (start, end) = range.split_once('-').unwrap();
            let start: u64 = start.parse().unwrap();
            let length = end.parse::<u64>().unwrap() - start + 1;
            requests.push(start);
            if start == CHUNK && turn < 3 {
                write!(
                    stream,
                    "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
            } else {
                write!(stream,"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {range}/{size}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n").unwrap();
                stream.write_all(&vec![7; length as usize]).unwrap();
            }
        }
        requests
    });
    let root = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join(".tmp")).unwrap();
    let mut job = Job {
        root: root.path().to_owned(),
        state: serde_json::json!({}),
    };
    let package = Package {
        url: &url,
        cache: cache.path(),
        size,
        until: Instant::now() + Duration::from_secs(18),
    };
    assert!(
        package
            .collect(
                &mut job,
                Some(|| panic!("HTTP rejection must not switch sources"))
            )
            .is_err()
    );
    let recorded: serde_json::Value =
        serde_json::from_slice(&fs::read(root.path().join(super::super::super::JOB)).unwrap())
            .unwrap();
    assert_eq!(recorded["downloadedBytes"], CHUNK + 127);
    assert!(!cache.path().join(CHUNK.to_string()).exists());
    assert!(
        package
            .collect(
                &mut job,
                Some(|| panic!("HTTP rejection must not switch sources"))
            )
            .unwrap().is_none()
    );
    assert_eq!(job.state["downloadedBytes"], size);
    let mut starts = server.join().unwrap();
    assert_eq!(starts.pop(), Some(CHUNK));
    starts.sort_unstable();
    assert_eq!(starts, [0, CHUNK, 2 * CHUNK]);
}

#[test]
fn transport_stall_switches_once_and_keeps_the_matching_prefix() -> Result<()> {
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        for (path, start, body) in [
            ("/direct", 0, "ab"),
            ("/backup", 2, "c"),
            ("/backup", 3, "def"),
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            let request = BufReader::new(&stream)
                .lines()
                .map(|s| s.unwrap())
                .take_while(|s| !s.is_empty())
                .collect::<Vec<_>>();
            assert!(request[0].starts_with(&format!("GET {path} ")));
            assert!(
                request
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case(&format!("range: bytes={start}-5")))
            );
            write!(stream,"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-5/6\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",6-start).unwrap();
        }
    });
    let root = tempfile::tempdir()?;
    let cache = tempfile::tempdir()?;
    fs::create_dir(root.path().join(".tmp"))?;
    let mut job = Job {
        root: root.path().to_owned(),
        state: serde_json::json!({}),
    };
    let package = Package {
        url: &format!("{url}/direct"),
        cache: cache.path(),
        size: 6,
        until: Instant::now() + Duration::from_secs(10),
    };
    assert!(package.collect(&mut job, Some(|| Ok(format!("{url}/backup"))))?.is_none());
    server.join().unwrap();
    assert_eq!(job.state["downloadedBytes"], 6);
    assert_eq!(fs::read(cache.path().join("0"))?, b"abcdef");
    Ok(())
}

#[test]
fn unavailable_api_does_not_discard_progress_or_restart_resolution() -> Result<()> {
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}/asset", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        for (offset, body) in [(0, "ab"), (2, "cdef")] {
            let (mut stream, _) = listener.accept().unwrap();
            let headers: Vec<_> = BufReader::new(&stream)
                .lines()
                .map(|line| line.unwrap())
                .take_while(|line| !line.is_empty())
                .collect();
            assert!(headers.iter().any(|s| s.eq_ignore_ascii_case(&format!("range: bytes={offset}-5"))));
            write!(stream, "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {offset}-5/6\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",6-offset).unwrap();
        }
    });
    let root = tempfile::tempdir()?;
    fs::create_dir(root.path().join(".tmp"))?;
    let mut job = Job { root: root.path().to_owned(), state: serde_json::json!({}) };
    let package = Package {
        url: &url,
        cache: root.path(),
        size: 6,
        until: Instant::now() + Duration::from_secs(10),
    };
    let mut calls = 0;
    assert!(package.collect(&mut job, Some(|| {
        calls += 1;
        Err(transfer_error(Some(22), true))
    }))?.is_none());
    server.join().unwrap();
    assert_eq!(calls, 1);
    assert_eq!(fs::read(root.path().join("0"))?, b"abcdef");
    Ok(())
}

#[test]
fn no_range_fallback_keeps_the_selected_source() -> Result<()> {
    use std::io::{BufRead, BufReader};
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let base = format!("http://{}", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        for (path, response) in [
            ("direct", "206 Partial Content\r\nContent-Range: bytes 0-5/6\r\nContent-Length: 6\r\n\r\nab"),
            ("backup", "200 OK\r\nContent-Length: 6\r\n\r\nabcdef"),
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            let request: Vec<_> = BufReader::new(&stream).lines()
                .map(|s| s.unwrap()).take_while(|s| !s.is_empty()).collect();
            assert!(request[0].starts_with(&format!("GET /{path} ")));
            write!(stream, "HTTP/1.1 {response}").unwrap();
        }
    });
    let root = tempfile::tempdir()?;
    fs::create_dir(root.path().join(".tmp"))?;
    let mut job = Job { root: root.path().to_owned(), state: serde_json::json!({}) };
    let package = Package {
        url: &format!("{base}/direct"), cache: root.path(), size: 6,
        until: Instant::now() + Duration::from_secs(10),
    };
    let backup = format!("{base}/backup");
    assert_eq!(package.collect(&mut job, Some(|| Ok(backup.clone())))?, Some(backup));
    server.join().unwrap();
    assert!(!root.path().join("0").exists());
    Ok(())
}
