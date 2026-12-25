//! Resume only completed ranges. The same exclusive upgrade lock protects
//! the cache across worker restarts. Never trust cached data at activation.
use super::{Job, Result, protocol, receive, regular, snapshot, transfer_error};
use crate::panel::upgrade::lock;
use std::{
    fs,
    io::{self, Read},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const CHUNK: u64 = 1 << 20;
const WIDTH: usize = 3;
const INVALID: &str = "升级包分段响应不匹配，已停止下载";
const TIMEOUT: &str = "下载超时，已保留完整分段，请重试";
const INTERRUPTED: &str = "下载连接中断，已保留完整分段，请重试";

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
    fn range(&self, start: u64) -> Result<bool> {
        let n = self.length(start);
        let end = start + n - 1;
        let span = format!("{start}-{end}");
        let to = self.cache.join(start.to_string());
        for attempt in 0..3 {
            let tmp = tempfile::NamedTempFile::new_in(self.cache)?;
            // curl writes only the final response metadata to stdout, never a
            // redirect URL, signed Location header or body.
            let out = Command::new("curl")
                .args([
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
                    &n.to_string(),
                    "--range",
                    &span,
                    "--write-out",
                    "%{http_code}\n%header{content-range}",
                    "--output",
                ])
                .arg(tmp.path())
                .args(["--url", self.url])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()?;
            let reply = std::str::from_utf8(&out.stdout).map_err(|_| INVALID)?;
            let (status, range) = reply.split_once('\n').ok_or(INVALID)?;
            if status == "200"
                && range.is_empty()
                && (out.status.success() || out.status.code() == Some(63))
            {
                return Ok(false);
            }
            if !out.status.success() {
                if super::interrupted(out.status.code()) {
                    if attempt < 2 {
                        continue;
                    }
                    return Err(if out.status.code() == Some(28) {
                        TIMEOUT
                    } else {
                        INTERRUPTED
                    }
                    .into());
                }
                return Err(transfer_error(out.status.code(), false));
            }
            if status != "206"
                || range != format!("bytes {span}/{}", self.size)
                || tmp.as_file().metadata()?.len() != n
            {
                return Err(INVALID.into());
            }
            tmp.persist(&to)?;
            return Ok(true);
        }
        Err(INTERRUPTED.into())
    }
    fn collect(&self, job: &mut Job) -> Result<bool> {
        let mut missing = Vec::new();
        let mut done = 0;
        for start in (0..self.size).step_by(CHUNK as usize) {
            let path = self.cache.join(start.to_string());
            if path.try_exists()? && regular(&path)?.metadata()?.len() == self.length(start) {
                done += self.length(start);
            } else {
                missing.push(start)
            }
        }
        job.progress(done, self.size)?;
        if let Some((&first, rest)) = missing.split_first() {
            if !self.range(first)? {
                return Ok(false);
            }
            done += self.length(first);
            job.progress(done, self.size)?;
            for group in rest.chunks(WIDTH) {
                std::thread::scope(|threads| -> Result<()> {
                    let mut workers = Vec::new();
                    for &start in group {
                        workers.push((
                            start,
                            std::thread::Builder::new()
                                .spawn_scoped(threads, move || self.range(start))?,
                        ));
                    }
                    for (start, worker) in workers {
                        if !worker.join().map_err(|_| "download worker interrupted")?? {
                            return Err(INVALID.into());
                        }
                        done += self.length(start);
                    }
                    Ok(())
                })?;
                job.progress(done, self.size)?;
            }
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

pub(super) fn download(url: &str, file: &Path, size: u64, hash: &str, job: &mut Job) -> Result<()> {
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
    let actual = if size > CHUNK && package.collect(job)? {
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
