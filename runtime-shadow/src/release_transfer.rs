//! The transport is curl (also used by the installed CLI). The worker owns
//! selection, redirects policy, byte limits, progress, hashing and exit status.
use super::*;
use std::process::Stdio;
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
    let index = limit <= INDEX && job.is_none();
    let timeout = if index {
        30
    } else {
        (limit / 8192).clamp(600, 7200)
    };
    let mut child = std::process::Command::new("curl")
        .args([
            "--disable",
            "--globoff",
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            protocol(url)?,
            "--proto-redir",
            "=https",
            "--header",
            "Cache-Control: no-cache",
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
        .stdout(Stdio::piped())
        .spawn()?;
    let result = snapshot(child.stdout.take().unwrap(), file, limit, job);
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let hash = result?;
    if !status.success() {
        return Err(format!("upgrade download failed ({status})").into());
    }
    Ok(hash)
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

pub(super) fn download(
    dir: &Path,
    branch: &str,
    target: &str,
    job: &mut Job,
) -> Result<Option<Expected>> {
    let file = dir.join("bundle.tar.gz");
    if let Some(local) = env::var_os("QL_UPGRADE_FILE").filter(|p| !p.is_empty()) {
        let path = Path::new(&local);
        if !path.is_absolute() {
            return Err("Offline bundle path must be absolute".into());
        }
        let input = regular(path)?;
        if input.metadata()?.len() > MAX {
            return Err("Bundle is too large".into());
        }
        snapshot(input, &file, MAX, None)?;
        return Ok(None);
    }
    let url = env::var("QL_UPGRADE_INDEX_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            format!(
                "https://github.com/whyour/qinglong/releases/download/upgrade-{branch}/latest.json"
            )
        });
    let path = dir.join("index.json");
    fetch(&url, &path, INDEX, None)?;
    let index: Value = read_json(&path, INDEX)?;
    let entry = &index["packages"][target];
    let size = entry["size"].as_u64().unwrap_or(0);
    if index["format"] != 2
        || !hex(&index["sourceCommit"], 40)
        || !(1..=MAX).contains(&size)
        || !hex(&entry["sha256"], 64)
    {
        return Err(format!("No verified update bundle for {target}").into());
    }
    let expected = expected(&index, target)?;
    job.progress(0, size)?;
    let checksum = fetch(
        entry["url"].as_str().ok_or("missing package URL")?,
        &file,
        size,
        Some(job),
    )?;
    if checksum != entry["sha256"] {
        return Err("bundle checksum mismatch".into());
    }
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
