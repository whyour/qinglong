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
const WIDTH: usize = 3;
const PACK: u64 = 8 * CHUNK;

// A pack may only cover holes. Never fetch a completed segment twice.
fn pack_count(size: u64, missing: &std::collections::VecDeque<Segment>) -> usize {
    let Some(first) = missing.front() else { return 0 };
    if first.start % PACK != 0 || size - first.start <= CHUNK {
        return 0;
    }
    let count = (size - first.start).min(PACK).div_ceil(CHUNK) as usize;
    if missing.len() >= count && missing.iter().take(count).enumerate()
        .all(|(i, part)| part.start == first.start + i as u64 * CHUNK && part.prefix.is_none())
    {
        count
    } else {
        0
    }
}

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
        self.previous_rate = rate;
        if interrupted || regression {
            self.width = 1;
            self.clean = 0;
            return;
        }
        // Allow two streams on a steady slow link. Only probe a third
        // when both workers are well above the per-range time budget.
        self.clean = self.clean.saturating_add(1);
        let fast = rate >= 32 * 1024 * self.width as u64;
        if fast || (self.width == 1 && self.clean >= 2) {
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
        if !out.status.success() {
            if super::interrupted(out.status.code())
                || (out.status.code() == Some(22)
                    && (super::transient_http(status) || status == b"403" || status == b"404")
                    && (self.url.starts_with("https://github.com/whyour/qinglong/releases/download/upgrade-rust-")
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
    // The static host serves independent, content-addressed objects. A
    // successful response must have exactly one segment, even without Range.
    fn replica(&self, base: &str, part: &mut Segment) -> Result<Transfer> {
        let n = self.length(part.start);
        let dir = tempfile::tempdir_in(self.cache)?;
        let file = dir.path().join("segment");
        match receive(
            &format!("{base}/{}", part.start),
            &file,
            n,
            None,
            self.seconds()?.min(120),
            "Accept: application/octet-stream",
        ) {
            Ok(_) if file.metadata()?.len() == n => {
                fs::rename(file, self.cache.join(part.start.to_string()))?;
                Ok(Transfer::Complete)
            }
            Ok(_) => Err(INVALID.into()),
            Err(e) if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::WouldBlock) =>
            {
                Ok(Transfer::Throttled)
            }
            Err(e) if super::mirrors::unavailable(e.as_ref()) => {
                part.stalls += 1;
                Ok(Transfer::Retry)
            }
            Err(e) => Err(e),
        }
    }

    fn pack(&self, base: &str, start: u64) -> Result<Option<Transfer>> {
        let dir = tempfile::tempdir_in(self.cache)?;
        let file = dir.path().join("pack");
        let bytes = (self.size - start).min(PACK);
        if let Err(e) = receive(
            &format!("{base}/pack-{start}"), &file, bytes, None,
            self.seconds()?.min(120), "Accept: application/octet-stream",
        ) {
            let kind = e.downcast_ref::<io::Error>().map(io::Error::kind);
            return match kind {
                Some(io::ErrorKind::Unsupported) => Ok(None),
                Some(io::ErrorKind::WouldBlock) => Ok(Some(Transfer::Throttled)),
                _ if super::mirrors::unavailable(e.as_ref()) => Ok(Some(Transfer::Retry)),
                _ => Err(e),
            };
        }
        let mut input = fs::File::open(file)?;
        if input.metadata()?.len() != bytes {
            return Err(INVALID.into());
        }
        for offset in (start..start + bytes).step_by(CHUNK as usize) {
            let mut part = tempfile::NamedTempFile::new_in(self.cache)?;
            let n = self.length(offset);
            if io::copy(&mut (&mut input).take(n), part.as_file_mut())? != n {
                return Err(INVALID.into());
            }
            part.persist(self.cache.join(offset.to_string()))?;
        }
        Ok(Some(Transfer::Complete))
    }

    fn collect(
        &self,
        job: &mut Job,
        mut fallback: Option<impl FnOnce() -> Result<String>>,
    ) -> Result<bool> {
        // Only an official, already bound package may use static replicas.
        let mut replicas = super::mirrors::segments(self.url, self.cache, fallback.is_some());
        let mut replica: Option<String> = None;
        let mut alternate = None;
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
        let mut probing = true;
        let mut cooldowns = 0;
        let mut packs = true;
        while !missing.is_empty() {
            let gitlab = replica.as_deref().filter(|url| url.starts_with("https://gitlab.com/"));
            let mut interrupted_pack = None;
            if let Some(base) = gitlab.filter(|_| packs) {
                let count = pack_count(self.size, &missing);
                if count > 0 {
                    match self.pack(base, missing[0].start)? {
                        Some(Transfer::Complete) => {
                            for part in missing.drain(..count) {
                                done += self.length(part.start);
                            }
                            job.progress(done, self.size)?;
                            probing = false;
                            continue;
                        }
                        None => packs = false,
                        Some(outcome) => {
                            missing[0].stalls = u8::from(matches!(outcome, Transfer::Retry));
                            interrupted_pack = Some(outcome);
                        }
                    }
                }
            }
            // One stream on the quota-limited mirror also keeps gaps ordered.
            let width = if cooldowns > 0 || gitlab.is_some() { 1 } else { window.width };
            let mut batch: Vec<_> = missing.drain(..width.min(missing.len())).collect();
            let started = Instant::now();
            // Join every started worker, even if a sibling failed or a
            // later spawn was refused. No worker can commit after settlement.
            let source = Package {
                url: alternate.as_deref().unwrap_or(self.url),
                ..*self
            };
            let source = &source;
            let primary = replica.is_none() && alternate.is_none();
            let current = replica.as_deref();
            let results = if let Some(outcome) = interrupted_pack {
                vec![Ok(outcome)]
            } else { std::thread::scope(|scope| {
                let workers: Vec<_> = batch
                    .iter_mut()
                    .map(|part| {
                        std::thread::Builder::new().spawn_scoped(scope, move || {
                            match current {
                                Some(base) => source.replica(base, part),
                                None => source.range(part),
                            }
                        })
                    })
                    .collect();
                workers
                    .into_iter()
                    .map(|worker| -> Result<Transfer> {
                        worker?.join().map_err(|_| "download worker interrupted")?
                    })
                    .collect::<Vec<_>>()
            }) };
            let mut failure = None;
            let mut received = 0;
            let mut retry = false;
            let mut stalls = 0;
            let mut throttled = false;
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
                    Ok(Transfer::NoRanges) if probing && alternate.is_none() => return Ok(false),
                    Ok(Transfer::NoRanges) => {
                        failure.get_or_insert_with(|| INVALID.into());
                    }
                    Err(error) => {
                        failure.get_or_insert(error);
                    }
                }
            }
            if received > 0 {
                done += received;
                job.progress(done, self.size)?;
                probing = false;
            }
            if let Some(error) = failure {
                return Err(error);
            }
            // Prefer a fresh mirror. If the last one is rate limited, wait
            // once for the whole batch, then keep one stream. The budget is
            // per package, never per segment, and never extends the deadline.
            if throttled
                && replicas.is_empty()
                && cooldowns < 2
                && missing.iter().all(|part| part.stalls == 0)
                && self.seconds()? > 60
            {
                cooldowns += 1;
                eprintln!("Upgrade mirror rate limited, retaining completed segments");
                std::thread::sleep(Duration::from_secs(60));
                continue;
            }
            // One isolated reset is common under parallel load. Shrink the
            // window and retry just the missing suffix before spending a
            // mirror or an anonymous API request. Never retry a bad digest.
            if stalls == 1 && ((primary && !replicas.is_empty()) || alternate.is_some()) {
                window.observe(received, started.elapsed(), true);
                continue;
            }
            if stalls > 0 {
                // Only change sources after every sibling has settled.
                // Each alternate is consumed once. The last leg uses the
                // original bound URL, with no new lookup or deadline.
                if let Some(base) = replicas.pop_front() {
                    missing.make_contiguous().sort_unstable_by_key(|part| part.start);
                    replica = Some(base);
                    eprintln!("Resuming verified upgrade segments via a static mirror");
                } else if let Some(resolve) = fallback.take() {
                    replica = None;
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
            window.observe(received, started.elapsed(), retry);
        }
        Ok(true)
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
    let actual = if (size > CHUNK || official) && package.collect(job, fallback)? {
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
    } else {
        receive(
            url,
            file,
            size,
            Some(job),
            package.seconds()?,
            "Accept: */*",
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
    assert_eq!(w.width, 2);
    w.observe(CHUNK * 2, fast, false);
    assert_eq!(w.width, 3);
    w.observe(CHUNK * 3, fast, false);
    assert_eq!(w.width, 3);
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
            .unwrap()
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
    assert!(package.collect(&mut job, Some(|| Ok(format!("{url}/backup"))))?);
    server.join().unwrap();
    assert_eq!(job.state["downloadedBytes"], 6);
    assert_eq!(fs::read(cache.path().join("0"))?, b"abcdef");
    Ok(())
}

#[test]
fn static_replica_accepts_an_exact_segment_without_range_support() -> Result<()> {
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let base = format!("http://{}", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        for body in ["bad", "abcdef"] {
            let (mut stream, _) = listener.accept().unwrap();
            let request: Vec<_> = BufReader::new(&stream).lines()
                .map(|s| s.unwrap()).take_while(|s| !s.is_empty()).collect();
            assert!(request[0].starts_with("GET /524288 "));
            assert!(!request.iter().any(|v| v.to_lowercase().starts_with("range:")));
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        }
    });
    let cache = tempfile::tempdir()?;
    let package = Package {url: &base, cache: cache.path(), size: CHUNK+6, until: Instant::now()+Duration::from_secs(12)};
    let mut part = Segment {start: CHUNK, prefix: None, stalls: 0};
    let target = cache.path().join(CHUNK.to_string());
    assert!(package.replica(&base,&mut part).is_err());
    assert!(!target.exists());
    assert!(matches!(package.replica(&base,&mut part)?, Transfer::Complete));
    server.join().unwrap();
    assert_eq!(fs::read(target)?, b"abcdef");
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
    }))?);
    server.join().unwrap();
    assert_eq!(calls, 1);
    assert_eq!(fs::read(root.path().join("0"))?, b"abcdef");
    Ok(())
}

#[test]
fn mirror_rate_limit_is_distinct_from_missing_segments() -> Result<()> {
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let base = format!("http://{}", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        for status in [
            "429 Error",
            "429 Error\r\nRetry-After: 60",
            "429 Error\r\nRetry-After: 3600",
            "429 Error\r\nRetry-After: Wed, 21 Oct 2037 07:28:00 GMT",
            "404 Error",
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            for line in BufReader::new(&stream).lines() {
                if line.unwrap().is_empty() {
                    break;
                }
            }
            let response = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            stream.write_all(response.as_bytes()).unwrap();
        }
    });
    let cache = tempfile::tempdir()?;
    let package = Package {
        url: &base,
        cache: cache.path(),
        size: 6,
        until: Instant::now() + Duration::from_secs(10),
    };
    let mut segment = Segment { start: 0, prefix: None, stalls: 0 };
    for _ in 0..2 {
        assert!(matches!(package.replica(&base, &mut segment)?, Transfer::Throttled));
    }
    for _ in 0..3 {
        assert!(matches!(package.replica(&base, &mut segment)?, Transfer::Retry));
    }
    server.join().unwrap();
    assert!(!cache.path().join("0").exists());
    Ok(())
}

#[test]
fn gitlab_packs_preserve_cache_gaps_and_partial_tails() {
    let mut missing: std::collections::VecDeque<_> = (0..10)
        .map(|i| Segment { start: i * CHUNK, prefix: None, stalls: 0 })
        .collect();
    let size = 9 * CHUNK + 7;
    assert_eq!(pack_count(size, &missing), 8);
    missing.remove(3);
    assert_eq!(pack_count(size, &missing), 0);
    missing.drain(..7);
    assert_eq!(pack_count(size, &missing), 2);
    assert_eq!(pack_count(9 * CHUNK, &missing), 0);
    missing[1].prefix = Some(tempfile::NamedTempFile::new().unwrap());
    assert_eq!(pack_count(size, &missing), 0);
}

#[test]
fn packed_replica_validates_before_splitting_into_resume_files() -> Result<()> {
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let base = format!("http://{}", listener.local_addr()?);
    let size = CHUNK * 2 + 5;
    let server = std::thread::spawn(move || {
        for n in [size - 1, size] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = BufReader::new(&stream).lines();
            assert!(request.next().unwrap().unwrap().starts_with("GET /pack-0 "));
            for line in request {
                if line.unwrap().is_empty() { break; }
            }
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {n}\r\nConnection: close\r\n\r\n").unwrap();
            stream.write_all(&vec![42; n as usize]).unwrap();
        }
    });
    let cache = tempfile::tempdir()?;
    let package = Package { url: &base, cache: cache.path(), size, until: Instant::now() + Duration::from_secs(15) };
    assert!(package.pack(&base, 0).is_err());
    assert_eq!(fs::read_dir(cache.path())?.count(), 0);
    assert!(matches!(package.pack(&base, 0)?, Some(Transfer::Complete)));
    server.join().unwrap();
    for start in [0, CHUNK, 2 * CHUNK] {
        assert_eq!(fs::read(cache.path().join(start.to_string()))?, vec![42; package.length(start) as usize]);
    }
    Ok(())
}
