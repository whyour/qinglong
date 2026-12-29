//! The transport is curl (also used by the installed CLI). The worker owns
//! selection, redirects policy, byte limits, progress, hashing and exit status.
use super::super::{NATIVE, hex, regular};
use super::{Job, Result, read_json};
use serde_json::{Value, json};
use std::io::Read;
use std::io::Write;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use std::time::Instant;
use std::{env, fs};
const MAX: u64 = 512 << 20;
const INDEX: u64 = 1 << 20;

fn protocol(url: &str) -> Result<&'static str> {
    if url.bytes().any(|b| b.is_ascii_control() || b == b'\\') {
        return Err("invalid upgrade URL".into());
    }
    if url.starts_with("https://") {
        return Ok("=https");
    }
    if let Some(rest) = url.strip_prefix("http://") {
        let (host, _) = rest.split_once('/').ok_or("missing upgrade path")?;
        for allowed in ["127.0.0.1", "[::1]"] {
            if host == allowed
                || host
                    .strip_prefix(allowed)
                    .and_then(|p| p.strip_prefix(':'))
                    .is_some_and(|p| {
                        !p.is_empty()
                            && p.bytes().all(|b| b.is_ascii_digit())
                            && p.parse::<u16>().is_ok()
                    })
            {
                return Ok("=http,https");
            }
        }
    }
    Err("Upgrade URLs require HTTPS".into())
}

pub(super) fn fetch(url: &str, file: &Path, limit: u64, job: Option<&mut Job>) -> Result<String> {
    if limit == INDEX && job.is_none() {
        for branch in ["rust", "develop", "master"] {
            if url == channel(branch) {
                return preview::index(branch, file);
            }
        }
    }
    let timeout = if limit <= INDEX && job.is_none() {
        30
    } else {
        (limit / 8192).clamp(600, 7200)
    };
    receive(url, file, limit, job, timeout, "Accept: */*")
}

mod asset;
mod parts;
mod mirrors;
mod preview;

fn receive(
    url: &str,
    file: &Path,
    limit: u64,
    job: Option<&mut Job>,
    timeout: u64,
    accept: &str,
) -> Result<String> {
    let metadata = accept == "Accept: application/vnd.github+json";
    let index = job.is_none()
        && (metadata || limit <= INDEX || accept == "Accept: application/octet-stream");
    let started = Instant::now();
    // Use a private header file for static segments. This works with curl
    // versions that cannot reliably expand %header on an HTTP failure.
    let headers = if index && accept == "Accept: application/octet-stream" {
        Some(tempfile::NamedTempFile::new_in(file.parent().ok_or("missing download directory")?)?)
    } else {
        None
    };
    let mut child = std::process::Command::new("curl")
        .arg("--disable")
        .args(metadata.then_some("--compressed"))
        .args(index.then_some("--write-out"))
        .args(index.then_some("%{stderr}%{http_code}"))
        .args(headers.as_ref().map(|_| "--dump-header"))
        .args(headers.as_ref().map(|file| file.path()))
        .args([
            "--globoff",
            "--fail",
            "--silent",
            "--location",
            "--proto",
            protocol(url)?,
            "--proto-redir",
            "=https",
            "--header",
            "Cache-Control: no-cache",
            "--header",
            accept,
            "--user-agent",
            "qinglong-server",
            "--connect-timeout",
            if index { "10" } else { "30" },
            "--max-time",
            &timeout.to_string(),
            "--max-filesize",
            &limit.to_string(),
            "--speed-limit",
            "1024",
            "--speed-time",
            "90",
            "--url",
            url,
        ])
        .stdin(Stdio::null())
        .stderr(if index { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .spawn()?;
    let result = snapshot(child.stdout.take().unwrap(), file, limit, job);
    if result.is_err() {
        let _ = child.kill();
    }
    // stdout was already streamed into the bounded snapshot. With --silent
    // the only diagnostic expected on stderr is the final HTTP status.
    let output = child.wait_with_output()?;
    let status = output.status;
    if index && !status.success() {
        // Never log URLs, response bodies, headers or custom hosts.
        let source = match url.split('/').nth(2) {
            Some("github.com") => "github",
            Some("api.github.com") => "github-api",
            Some("gitlab.com") => "gitlab",
            Some("gitee.com") => "gitee",
            _ => "other",
        };
        let http = std::str::from_utf8(&output.stderr).ok()
            .and_then(|s| s.parse::<u16>().ok()).unwrap_or_default();
        eprintln!("Upgrade source={source} http={http} curl={} elapsed_ms={} budget_s={timeout}",
            status.code().unwrap_or(-1), started.elapsed().as_millis());
        if (http == 404 || status.code() == Some(28)) && url.starts_with("https://gitlab.com/whyour/qinglong-static/")
            && url.contains("/pack-")
        {
            return Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "unavailable static pack").into());
        }
    }
    // The public release API also uses 403 for anonymous quota exhaustion.
    // This can only select an independently verified source. A 403 from
    // another host or a missing release remains a hard index failure.
    let quota = url.starts_with("https://api.github.com/repos/whyour/qinglong/releases/")
        && output.stderr == b"403";
    if index && status.code() == Some(22) && (transient_http(&output.stderr) || quota) {
        let mut short_delay = true;
        if output.stderr == b"429" && let Some(headers) = headers {
            // Never retry early on a date, malformed delay, or oversized
            // response. A longer delay switches sources in the same job.
            let mut bytes = Vec::new();
            headers.reopen()?.take(128 * 1024).read_to_end(&mut bytes)?;
            short_delay = bytes.len() < 128 * 1024 && bytes.split(|b| *b == b'\n').all(|line| {
                let Some(pos) = line.iter().position(|b| *b == b':') else {
                    return true;
                };
                !line[..pos].eq_ignore_ascii_case(b"retry-after")
                    || std::str::from_utf8(&line[pos + 1..])
                        .ok()
                        .and_then(|v| v.trim().parse::<u64>().ok())
                        .is_some_and(|seconds| seconds <= 60)
            });
        }
        return Err(std::io::Error::new(
            if output.stderr == b"429" && short_delay {
                std::io::ErrorKind::WouldBlock
            } else {
                std::io::ErrorKind::NotConnected
            },
            "升级源暂时不可用，请稍后重试",
        )
        .into());
    }
    if !status.success() && status.code().is_some() {
        return Err(transfer_error(status.code(), index));
    }
    let hash = result?;
    if !status.success() {
        return Err("upgrade transfer interrupted".into());
    }
    Ok(hash)
}

fn transient_http(status: &[u8]) -> bool {
    status == b"429" || matches!(status, [b'5', b'0'..=b'9', b'0'..=b'9'])
}

#[test]
fn rate_limits_and_server_errors_allow_index_failover() {
    for status in ["429", "500", "503", "599"] {
        assert!(transient_http(status.as_bytes()));
    }
    for status in ["200", "401", "403", "404", "410", "5xx", "503 extra"] {
        assert!(!transient_http(status.as_bytes()));
    }
}

fn interrupted(code: Option<i32>) -> bool {
    matches!(code, Some(5 | 6 | 7 | 16 | 18 | 28 | 35 | 52 | 55 | 56 | 92))
}

fn transfer_error(code: Option<i32>, index: bool) -> Box<dyn std::error::Error + Send + Sync> {
    if index && interrupted(code) {
        return std::io::Error::new(
            std::io::ErrorKind::NotConnected,
            "升级索引网络连接失败，请稍后重试",
        )
        .into();
    }
    match code {
        Some(22) => std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "升级服务器拒绝请求或文件不存在",
        ).into(),
        Some(51 | 60 | 77) => "升级服务器证书验证失败".into(),
        Some(28) => "upgrade transfer timed out (curl 28)".into(),
        Some(63) => "upgrade exceeds expected size".into(),
        _ => format!("upgrade download failed (curl {})", code.unwrap_or(-1)).into(),
    }
}

fn snapshot(
    mut reader: impl Read,
    file: &Path,
    limit: u64,
    mut job: Option<&mut Job>,
) -> Result<String> {
    let mut output = fs::File::create_new(file)?;
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = [0u8; 32768];
    let mut size = 0;
    let mut last = Instant::now();
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        if size > limit {
            return Err("bundle exceeds expected size".into());
        }
        hash.update(&buf[..n]);
        output.write_all(&buf[..n])?;
        if last.elapsed() >= Duration::from_secs(1)
            && let Some(j) = job.as_deref_mut()
        {
            j.progress(size, limit)?;
            last = Instant::now();
        }
    }
    if let Some(j) = job {
        if size != limit {
            return Err("bundle size or checksum mismatch".into());
        }
        j.progress(size, limit)?;
    }
    Ok(data_encoding::HEXLOWER.encode(hash.finish().as_ref()))
}

pub(super) struct Expected {
    commit: String,
    native: Option<Value>,
}

impl Expected {
    pub(super) fn verify(&self, build: &Value) -> Result<()> {
        if self.commit != build["sourceCommit"] {
            return Err("update index and bundle commit differ".into());
        }
        if let Some(stamp) = &self.native
            && (stamp["backendSha256"] != build["files"][NATIVE]
                || stamp["node"] != build["rustUpgrade"]["node"]
                || stamp["nodeSha256"] != build["rustUpgrade"]["nodeSha256"]
                || stamp["napi"] != build["rustUpgrade"]["napi"]
                || build["rustUpgrade"]["format"] != 1)
        {
            return Err("update index and native build differ".into());
        }
        Ok(())
    }
}

fn expected(index: &Value, target: &str) -> Result<Expected> {
    let entry = &index["packages"][target];
    // Older channels omit the optional attestation. Their downloaded archives
    // still undergo all native payload, ABI and executable checks.
    let native = entry.get("rustUpgrade").cloned();
    if let Some(stamp) = &native
        && (stamp["target"] != target
            || stamp["sourceCommit"] != index["sourceCommit"]
            || stamp["format"] != 1
            || !hex(&stamp["backendSha256"], 64)
            || !hex(&stamp["nodeSha256"], 64)
            || !stamp["node"].is_string()
            || !stamp["napi"].is_u64())
    {
        return Err("invalid native package index".into());
    }
    Ok(Expected {
        commit: index["sourceCommit"]
            .as_str()
            .ok_or("missing source commit")?
            .to_owned(),
        native,
    })
}

fn channel(branch: &str) -> String {
    let branch = if branch == "rust" { "preview" } else { branch };
    format!(
        "https://github.com/whyour/qinglong/releases/download/upgrade-rust-{branch}/latest.json"
    )
}

fn candidate(index: &Value, target: &str, official: bool) -> Result<Expected> {
    let entry = &index["packages"][target];
    if index["format"] != 2
        || !hex(&index["sourceCommit"], 40)
        || !(1..=MAX).contains(&entry["size"].as_u64().unwrap_or(0))
        || !hex(&entry["sha256"], 64)
    {
        return Err(format!("No verified update bundle for {target}").into());
    }
    let binding = expected(index, target)?;
    if official && binding.native.is_none() {
        return Err(format!(
            "Official channel has no native Rust package for {target} (missing rustUpgrade)"
        )
        .into());
    }
    Ok(binding)
}

// The rolling preview is independent of the version advertised to stable panels.
// Bind the asset to this channel, commit, build and platform before any transfer.
fn preview_candidate(index: &Value, target: &str) -> Result<Expected> {
    let binding = candidate(index, target, true)?;
    let build = index["buildId"].as_str().ok_or("missing preview build")?;
    let valid_id = build.split_once('-').is_some_and(|(run, attempt)| {
        [run, attempt]
            .iter()
            .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
    });
    let commit = &binding.commit;
    let asset = format!(
        "https://github.com/whyour/qinglong/releases/download/upgrade-rust-preview/qinglong-{commit}-{target}-{build}.tar.gz"
    );
    if !valid_id || index["channel"] != "rust" || index["packages"][target]["url"] != asset {
        return Err("invalid Rust preview channel or package".into());
    }
    Ok(binding)
}

fn older(next: &str, current: &str) -> Result<bool> {
    fn parse(v: &str) -> Option<([u64; 3], Option<&str>)> {
        let core = v.split('+').next()?;
        let (core, pre) = core
            .split_once('-')
            .map_or((core, None), |(a, b)| (a, Some(b)));
        let mut parts = core.split('.');
        let mut n = [0; 3];
        for v in &mut n {
            *v = parts.next()?.parse().ok()?;
        }
        if parts.next().is_some()
            || pre.is_some_and(|p| {
                p.split('.').any(|seg| {
                    seg.is_empty() || !seg.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                })
            })
        {
            return None;
        }
        Some((n, pre))
    }
    let (a, b) = parse(next).ok_or("invalid target version")?;
    let (x, y) = parse(current).ok_or("invalid installed version")?;
    if a != x {
        return Ok(a < x);
    }
    let (Some(b), Some(y)) = (b, y) else {
        return Ok(b.is_some());
    };
    for (l, r) in b.split('.').zip(y.split('.')) {
        if l == r {
            continue;
        }
        let numeric = |s: &str| s.bytes().all(|v| v.is_ascii_digit());
        return Ok(match (numeric(l), numeric(r)) {
            (true, true) => (l.len(), l) < (r.len(), r),
            (false, false) => l < r,
            (n, _) => n,
        });
    }
    Ok(b.split('.').count() < y.split('.').count())
}

#[test]
fn reject_unintentional_downgrades() {
    assert!(older("2.24.9", "2.25.0").unwrap());
    assert!(older("2.25.0-rc.9", "2.25.0-rc.10").unwrap());
    assert!(older("2.25.0-rc.9", "2.25.0").unwrap());
    assert!(!older("2.25.0+2", "2.25.0+3").unwrap());
    assert!(!older("2.25.0", "2.25.0-rc.10").unwrap());
    assert!(older("2.25", "2.24.9").is_err());
}

// Bind the exact validated index bytes (including build, commit, URLs,
// digests and sizes), the running revision, channel and selected ABI.
fn confirmation(branch: &str, target: &str, index_sha: &str) -> String {
    let identity = format!(
        "{}\n{branch}\n{target}\n{index_sha}",
        option_env!("QL_RUST_SOURCE_COMMIT").unwrap_or_default()
    );
    data_encoding::HEXLOWER
        .encode(ring::digest::digest(&ring::digest::SHA256, identity.as_bytes()).as_ref())
}

pub(super) fn preview_check(target: &str) -> Result<Value> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("index.json");
    let url = env::var("QL_UPGRADE_INDEX_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| channel("rust"));
    let sha = fetch(&url, &path, INDEX, None)?;
    let index: Value = read_json(&path, INDEX)?;
    let binding = if url == channel("rust") {
        preview_candidate(&index, target)?
    } else {
        candidate(&index, target, true)?
    };
    let version = index["version"].as_str().ok_or("missing preview version")?;
    let current = option_env!("QL_RUST_SOURCE_COMMIT").ok_or("missing running commit")?;
    let commit = binding.commit;
    Ok(json!({
        "hasNewVersion": current != commit,
        "nativeAvailable": true,
        "upgradeTarget": confirmation("rust",target,&sha),
        "lastVersion": version,
        "sourceCommit": commit,
        "lastLog": format!("Rust · {current} → {commit}"),
        "lastLogLink": format!("https://github.com/whyour/qinglong/commit/{commit}")
    }))
}

#[test]
fn preview_uses_only_its_native_build() {
    let target = "linux-x64-musl";
    let sha = "a".repeat(40);
    let base = "https://github.com/whyour/qinglong/releases/download/upgrade-rust-preview";
    assert_eq!(channel("rust"), format!("{base}/latest.json"));
    assert!(channel("develop").ends_with("/upgrade-rust-develop/latest.json"));
    assert!(channel("master").ends_with("/upgrade-rust-master/latest.json"));
    let mut index = json!({
        "format":2, "channel":"rust", "sourceCommit":sha, "buildId":"10-1",
        "packages":{(target):{
            "size":1, "sha256":"0".repeat(64),
            "url": format!("{base}/qinglong-{sha}-{target}-10-1.tar.gz"),
            "rustUpgrade":{"format":1,"target":target,"sourceCommit":sha,"node":"v24.0.0",
                "nodeSha256":"0".repeat(64),"backendSha256":"1".repeat(64),"napi":10}
        }}
    });
    assert!(preview_candidate(&index, target).is_ok());
    index["channel"] = json!("develop");
    assert!(preview_candidate(&index, target).is_err());
    index["channel"] = json!("rust");
    index["buildId"] = json!("11-1");
    assert!(preview_candidate(&index, target).is_err());
}

fn official_candidate(
    index: &Value,
    branch: &str,
    target: &str,
    version: &str,
) -> Result<Expected> {
    let binding = candidate(index, target, true)?;
    if index["channel"] != branch || index["version"] != version || version.is_empty() {
        return Err("release version or channel mismatch".into());
    }
    let build = index["buildId"].as_str().ok_or("missing release build")?;
    let tag = match branch {
        "master" => format!("v{version}"),
        "develop" => "develop".to_owned(),
        _ => return Err("unknown release channel".into()),
    };
    let url = format!(
        "https://github.com/whyour/qinglong/releases/download/upgrade-rust-{tag}/qinglong-{}-{target}-{build}.tar.gz",
        binding.commit
    );
    if !build.split_once('-').is_some_and(|(run, attempt)| {
        [run, attempt]
            .iter()
            .all(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
    }) || !version
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || b".+-".contains(&c))
        || index["packages"][target]["url"] != url
    {
        return Err("release asset does not match channel and build".into());
    }
    Ok(binding)
}

pub(super) fn official_available(branch: &str, target: &str) -> Result<(String, Value)> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("index.json");
    let sha = fetch(&channel(branch), &path, INDEX, None)?;
    let index: Value = read_json(&path, INDEX)?;
    let version = index["version"].as_str().unwrap_or_default();
    let binding = if official_candidate(&index, branch, target, version).is_ok() {
        json!(confirmation(branch, target, &sha))
    } else {
        Value::Null
    };
    Ok((version.to_owned(), binding))
}

#[test]
fn official_index_rejects_node_only_before_transfer() {
    let target = "linux-x64-musl";
    let mut index = json!({"format":2, "sourceCommit":"a".repeat(40),
        "packages":{(target):{"size":99,"sha256":"b".repeat(64)}}});
    assert!(candidate(&index, target, true).is_err());
    assert!(candidate(&index, target, false).is_ok());
    index["packages"][target]["rustUpgrade"] = json!({"format":1,"sourceCommit":"a".repeat(40),
        "target":target, "backendSha256":"c".repeat(64), "nodeSha256":"d".repeat(64),
        "node":"v24.24.0","napi":10});
    assert!(candidate(&index, target, true).is_ok());
    index["packages"][target]["rustUpgrade"]["target"] = json!("linux-arm64-musl");
    assert!(candidate(&index, target, true).is_err());
}

pub(super) fn download(
    dir: &Path,
    branch: &str,
    target: &str,
    job: &mut Job,
) -> Result<Option<Expected>> {
    let file = dir.join("bundle.tar.gz");
    if let Some(local) = env::var_os("QL_UPGRADE_FILE").filter(|p| !p.is_empty()) {
        if !job.state["upgradeTarget"].is_null() {
            return Err("online target cannot select an offline file".into());
        }
        let path = Path::new(&local);
        if !path.is_absolute() {
            return Err("Offline bundle path must be absolute".into());
        }
        let input = regular(path)?;
        if input.metadata()?.len() > MAX {
            return Err("Bundle is too large".into());
        }
        job.publish(json!({"artifact":"qinglong-bundle"}))?;
        snapshot(input, &file, MAX, None)?;
        return Ok(None);
    }
    let url = env::var("QL_UPGRADE_INDEX_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| channel(branch));
    let path = dir.join("index.json");
    let sha = fetch(&url, &path, INDEX, None)?;
    if !job.state["upgradeTarget"].is_null()
        && job.state["upgradeTarget"] != confirmation(branch, target, &sha)
    {
        return Err("更新版本已变化，请重新检查更新".into());
    }
    let index: Value = read_json(&path, INDEX)?;
    if url == channel(branch) || !job.state["upgradeTarget"].is_null() {
        let version = index["version"].as_str().ok_or("missing release version")?;
        if older(version, &super::super::version(&job.root)?)? {
            return Err("远程版本低于当前版本，已停止更新".into());
        }
        job.state["expectedVersion"] = json!(version);
    }
    let entry = &index["packages"][target];
    let size = entry["size"].as_u64().unwrap_or(0);
    let expected = if branch == "rust" && url == channel(branch) {
        preview_candidate(&index, target)?
    } else if url == channel(branch) {
        official_candidate(
            &index,
            branch,
            target,
            index["version"].as_str().ok_or("missing release version")?,
        )?
    } else {
        candidate(&index, target, false)?
    };
    job.publish(json!({"artifact":"qinglong-bundle"}))?;
    job.progress(0, size)?;
    parts::download(
        entry["url"].as_str().ok_or("missing package URL")?,
        &file,
        size,
        entry["sha256"].as_str().ok_or("missing package hash")?,
        url == channel(branch),
        job,
    )?;
    Ok(Some(expected))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bind_index_to_target_and_installed_build() {
        let platform = "linux-x64-glibc";
        let commit = "a".repeat(40);
        let stamp = json!({"format":1,"target":platform,"sourceCommit":commit,
          "node":"v24.22.3","napi":10,"nodeSha256":"b".repeat(64),"backendSha256":"c".repeat(64)});
        let mut index =
            json!({"sourceCommit":commit,"packages":{(platform):{"rustUpgrade":stamp}}});
        let mut build =
            json!({"sourceCommit":commit,"rustUpgrade":stamp,"files":{(NATIVE):"c".repeat(64)}});
        let want = expected(&index, platform).unwrap();
        want.verify(&build).unwrap();
        build["files"][NATIVE] = json!("d".repeat(64));
        assert!(want.verify(&build).is_err());
        index["packages"][platform]["rustUpgrade"]["target"] = json!("linux-x64-musl");
        assert!(expected(&index, platform).is_err());
        index["packages"][platform] = json!({});
        expected(&index, platform).unwrap().verify(&build).unwrap();
    }

    #[test]
    fn only_secure_downloads_or_loopback() {
        for url in [
            "http://127.0.0.1:18443/bundle",
            "http://[::1]/index",
            "https://example.org/package",
        ] {
            assert!(protocol(url).is_ok());
        }
        for url in [
            "file:///tmp/file",
            "http://127.0.0.1.example.org/",
            "http://127.0.0.1:8@host/b",
            "http://user@127.0.0.1/",
            "http://localhost/",
        ] {
            assert!(protocol(url).is_err());
        }
        let tmp = tempfile::tempdir().unwrap();
        assert!(snapshot(&b"abcd"[..], &tmp.path().join("oversize"), 3, None).is_err());
    }
}

#[test]
fn official_metadata_must_match_release() {
    let target = "linux-x64-musl";
    let commit = "a".repeat(40);
    let mut index = json!({"format":2,"sourceCommit":commit,"version":"2.26.0","channel":"develop","buildId":"11-1",
        "packages":{(target):{"size":99,"sha256":"b".repeat(64),
        "url":format!("https://github.com/whyour/qinglong/releases/download/upgrade-rust-develop/qinglong-{commit}-{target}-11-1.tar.gz"),
        "rustUpgrade":{"format":1,"sourceCommit":commit,"target":target,"backendSha256":"c".repeat(64),
        "nodeSha256":"d".repeat(64),"node":"v24.24.0","napi":10}}}});
    assert!(official_candidate(&index, "develop", target, "2.26.0").is_ok());
    assert!(official_candidate(&index, "develop", target, "2.27.0").is_err());
    assert!(official_candidate(&index, "master", target, "2.26.0").is_err());
    index["buildId"] = json!("12-1");
    assert!(official_candidate(&index, "develop", target, "2.26.0").is_err());
}

#[test]
fn http2_failures_can_switch_sources_but_tls_validation_cannot() {
    for code in [16, 92] {
        let err = transfer_error(Some(code), true);
        assert!(mirrors::network(err.as_ref()));
    }
    for code in [51, 60, 63, 77] {
        let err = transfer_error(Some(code), true);
        assert!(!mirrors::unavailable(err.as_ref()));
    }
}
