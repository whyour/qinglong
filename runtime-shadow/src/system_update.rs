//! The standalone panel supervises a single isolated upgrade worker.
use super::*;
use std::{
    io::{Read, Seek, SeekFrom},
    time::{SystemTime, UNIX_EPOCH},
};
fn millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn field<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    Some(
        s.lines()
            .find_map(|line| line.strip_prefix(name))?
            .trim()
            .trim_matches(['\'', '"']),
    )
}
fn semver(v: &str) -> Option<[u64; 3]> {
    let mut result = [0; 3];
    let mut parts = v.split('.');
    for n in &mut result {
        let part = parts.next()?;
        if !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *n = part.parse().ok()?;
    }
    parts.next().is_none().then_some(result)
}
fn compare(local: &str, remote: &str) -> Option<Value> {
    let current = semver(field(local, "version:")?.split(['-', '+']).next()?)?;
    let version = field(remote, "version:")?;
    let mut result = json!({"hasNewVersion":current<semver(version)?,"lastVersion":version});
    if let Some(value) = field(remote, "changeLog:") {
        let log = if matches!(value, "|" | "|-" | "|+") {
            let mut text = remote
                .lines()
                .skip_while(|s| !s.starts_with("changeLog:"))
                .skip(1)
                .take_while(|s| s.is_empty() || s.starts_with(' '))
                .map(|s| s.strip_prefix("  ").unwrap_or(s))
                .collect::<Vec<_>>()
                .join("\n");
            if value != "|-" && !text.is_empty() {
                text.push('\n')
            }
            text
        } else {
            value.to_owned()
        };
        result["lastLog"] = json!(log);
    }
    if let Some(link) = field(remote, "changeLogLink:") {
        result["lastLogLink"] = json!(link);
    }
    Some(result)
}
async fn check(admin: &Admin) -> Option<Value> {
    let current = tokio::fs::read_to_string(admin.root.join("version.yaml"))
        .await
        .ok()?;
    let output = Command::new("curl")
        .args([
            "-q",
            "--silent",
            "--fail",
            "--proto",
            "=https",
            "--max-time",
            "15",
            "--max-filesize",
            "1048576",
            "--write-out",
            "\n%{http_code}",
        ])
        .arg(format!("https://qn.whyour.cn/version.yaml?t={}", millis()))
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    compare(
        &current,
        std::str::from_utf8(&output.stdout)
            .ok()?
            .strip_suffix("\n200")?,
    )
}

pub(super) fn status(tmp: &Path) -> Result<Value> {
    let state = tmp.join("panel-upgrade.json");
    let read = || -> Result<Value> {
        match fs::read(&state) {
            Ok(raw) => Ok(serde_json::from_slice(&raw)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({"status":"idle"})),
            Err(e) => Err(e.into()),
        }
    };
    let mut current = read()?;
    if matches!(
        current["status"].as_str(),
        Some("starting" | "running" | "restarting")
    ) {
        let alive = match current["pid"]
            .as_i64()
            .filter(|p| *p > 0 && *p <= i32::MAX as i64)
        {
            Some(pid) => {
                (unsafe { libc::kill(pid as i32, 0) == 0 })
                    || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
            }
            None => millis().saturating_sub(current["startedAt"].as_u64().unwrap_or(0)) < 10000,
        };
        if !alive {
            let latest = read()?;
            if latest == current {
                current["status"] = json!("failed");
                current["error"] = json!("升级任务意外中断，请重试");
            } else {
                current = latest
            }
        }
    }
    use std::os::unix::fs::OpenOptionsExt;
    if let Ok(mut log) = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(tmp.join("panel-upgrade.log"))
        && log.metadata()?.is_file()
    {
        log.seek(SeekFrom::Start(log.metadata()?.len().saturating_sub(32768)))?;
        let mut data = Vec::new();
        log.take(32768).read_to_end(&mut data)?;
        current["log"] = json!(String::from_utf8_lossy(&data));
    }
    // tar can reject a truncated gzip stream with an empty Error.message.
    // Keep the installed worker's log and expose its stable diagnostic code.
    if current["status"] == "failed"
        && current["phase"] == "extracting"
        && current["error"] == ""
        && current["log"]
            .as_str()
            .is_some_and(|s| s.contains("Z_BUF_ERROR"))
    {
        current["error"] = json!("Z_BUF_ERROR: incomplete upgrade archive");
    }
    Ok(current)
}

// Hold the guard until the actual child is reaped. Do not waitpid(-1) here:
// the scheduler and command handlers own their children's exit statuses.
pub(super) static DOWNLOAD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn download_worker(admin: Admin) -> Option<Value> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, BufReader};

    let _lock = archive::IMPORT.lock().await;
    if restore::restarting() || release::busy() || !admin.valid().await.ok()? {
        return None;
    }
    let tmp = admin.root.join(".tmp");
    let Ok(guard) = DOWNLOAD.try_lock() else {
        let active = status(&tmp).ok()?;
        return (active["action"] == "download"
            && matches!(
                active["status"].as_str(),
                Some("starting" | "running" | "ready")
            ))
        .then_some(active);
    };
    fs::create_dir_all(&tmp).ok()?;
    let log = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(tmp.join("panel-upgrade.log"))
        .ok()?;
    if !log.metadata().ok()?.is_file() {
        return None;
    }
    // Preserve the one-time legacy source upgrade for pre-format-2 trees.
    let format_two = std::env::var_os("QL_UPGRADE_FILE").is_some()
        || fs::read(admin.root.join("package.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .is_some_and(|p| p["qinglongUpgradeFormat"] == 2);
    let mut worker = if format_two {
        let mut cmd = Command::new("/proc/self/exe");
        cmd.arg("--stage-upgrade");
        cmd
    } else {
        let mut cmd = Command::new("node");
        cmd.args(["-e", include_str!("download.cjs")]);
        cmd
    };
    let mut child = worker
        .env("QL_DIR", &admin.root)
        .env("dir_tmp", &tmp)
        .env("dir_data", &admin.data)
        .env("dir_config", admin.data.join("config"))
        .env(
            "QlPort",
            std::env::var("QlPort").unwrap_or_else(|_| "5700".into()),
        )
        .env(
            "QlBaseUrl",
            std::env::var("QlBaseUrl").unwrap_or_else(|_| "/".into()),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(log.try_clone().ok()?)
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut stdout = BufReader::new(child.stdout.take()?);
    let mut line = String::new();
    let receipt = tokio::time::timeout(Duration::from_secs(30), stdout.read_line(&mut line)).await;
    let state = match receipt {
        Ok(Ok(n)) if n > 0 => serde_json::from_str::<Value>(&line).ok(),
        _ => None,
    };
    if state.is_none() {
        let _ = child.start_kill();
        let _ = child.wait().await;
        return None;
    }
    tokio::spawn(async move {
        let _guard = guard;
        let mut output = tokio::fs::File::from_std(log);
        let _ = tokio::io::copy(&mut stdout, &mut output).await;
        let _ = child.wait().await;
    });
    state
}

async fn start(admin: &Admin, action: &str) -> Option<Value> {
    // Finish admission even if the initiating HTTP request disconnects.
    match action {
        "apply" => tokio::spawn(release::apply(admin.clone())).await.ok()?.ok(),
        "download" => tokio::spawn(download_worker(admin.clone())).await.ok()?,
        _ => None,
    }
}
pub(super) async fn execute(admin: &Admin, route: &str, body: &Value) -> Result<Response> {
    let action = match route {
        "update-status" => return Ok(reply(success(status(&admin.root.join(".tmp"))?))),
        "update-check" => {
            return Ok(match check(admin).await {
                Some(v) => reply(success(v)),
                None => fail(
                    admin.en,
                    "检查更新失败，请检查网络后重试",
                    "Failed to check for updates. Check your network and try again.",
                ),
            });
        }
        "update" => "download",
        "reload" => {
            if body.as_object().unwrap().keys().any(|k| k != "type")
                || !(body["type"].is_null() || body["type"].is_string())
            {
                return Ok(bad());
            }
            match body["type"].as_str().unwrap_or("") {
                "system" => "apply",
                kind @ ("" | "data") => return restore::request(admin, kind == "data").await,
                _ => return Ok(fail(admin.en, "参数错误", "Invalid parameter")),
            }
        }
        _ => return Ok(bad()),
    };
    Ok(match start(admin, action).await {
        Some(job) => reply(success(job)),
        None => fail(
            admin.en,
            "升级任务启动失败，请检查日志后重试",
            "Failed to start the update. Check the logs and try again.",
        ),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn versions() {
        let current = "version: 2.25.0-rc.8";
        assert_eq!(
            compare(
                current,
                "version: 2.25.1\nchangeLog: |\n  item\nchangeLogLink: url\n"
            )
            .unwrap(),
            json!({"hasNewVersion":true,"lastLog":"item\n","lastLogLink":"url","lastVersion":"2.25.1"})
        );
        assert!(
            !compare(current, "version: 2.25.0").unwrap()["hasNewVersion"]
                .as_bool()
                .unwrap()
        );
        assert!(compare(current, "version: 2.26.0-rc.1").is_none());
    }
}
