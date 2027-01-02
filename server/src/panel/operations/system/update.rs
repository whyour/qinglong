//! The standalone panel supervises a single isolated upgrade worker.
use super::{Admin, Result, archive, bad, fail, release, reply, restore};
use crate::panel::operations::success;
use crate::panel::upgrade::status::{millis, status};
use axum::response::Response;
use serde_json::{Value, json};
use std::fs;
use std::time::Duration;
use tokio::process::Command;
fn field<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    Some(
        s.lines()
            .find_map(|line| line.strip_prefix(name))?
            .trim()
            .trim_matches(['\'', '"']),
    )
}
fn semver(v: &str) -> Option<semver::Version> {
    semver::Version::parse(v).ok()
}

fn is_older(local: &str, remote: &str) -> Option<bool> {
    let installed = semver(field(local, "version:")?)?;
    Some(semver(remote)?.cmp_precedence(&installed).is_lt())
}

fn compare(local: &str, remote: &str) -> Option<Value> {
    let current = semver(field(local, "version:")?)?;
    let version = field(remote, "version:")?;
    let target = semver(version)?;
    // Only stable notes may advertise a release. An installed prerelease can
    // still upgrade to the stable release with the same major/minor/patch.
    if !target.pre.is_empty() {
        return None;
    }
    let mut result = json!({"hasNewVersion":target.cmp_precedence(&current).is_gt(),"lastVersion":version});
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
// Coalesce only overlapping callers. A later check must see new releases
// immediately, including a channel rollback or a missing asset.
async fn preview() -> Option<Value> {
    use std::sync::{Arc, Mutex, Weak};
    type Check = tokio::sync::OnceCell<Option<Value>>;
    static IN_FLIGHT: Mutex<Weak<Check>> = Mutex::new(Weak::new());
    let shared = {
        let mut current = IN_FLIGHT.lock().ok()?;
        current.upgrade().unwrap_or_else(|| {
            let check = Arc::new(Check::new());
            *current = Arc::downgrade(&check);
            check
        })
    };
    shared
        .get_or_init(|| async {
            tokio::task::spawn_blocking(release::download::preview_check)
                .await
                .ok()
                .flatten()
        })
        .await
        .clone()
}

// A rolling channel can offer another commit of the same version. A
// lower version must not expose a confirmation token, even on preview.
fn checked_preview(current: &str, mut latest: Value) -> Option<Value> {
    if is_older(current, latest["lastVersion"].as_str()?)? {
        latest["hasNewVersion"] = json!(false);
        latest["nativeAvailable"] = json!(false);
        latest["olderRelease"] = json!(true);
        latest.as_object_mut()?.remove("upgradeTarget");
    }
    Some(latest)
}

async fn check(admin: &Admin) -> Option<Value> {
    let current = tokio::fs::read_to_string(admin.root.join("version.yaml"))
        .await
        .ok()?;
    // Rolling builds bind the version and commit to the same index used for
    // download. The stable changelog can lag or lead either channel.
    if matches!(release::release_branch(), "rust" | "develop" | "rc") {
        return checked_preview(&current, preview().await?);
    }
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
        .ok();
    // An unavailable notes service can be skipped. A successful response
    // with an invalid version must not silently authorize another target.
    let notes = match output {
        Some(response) if response.status.success() && response.stdout.ends_with(b"\n200") => {
            let body = std::str::from_utf8(&response.stdout).ok()?.strip_suffix("\n200")?;
            Some(compare(&current, body)?)
        }
        _ => None,
    };
    if let Some(latest) = &notes
        && is_older(&current, latest["lastVersion"].as_str()?)?
    {
        return checked_release(&current, notes, None);
    }
    let available = tokio::task::spawn_blocking(release::download::official_available)
        .await
        .ok()
        .flatten();
    checked_release(&current, notes, available)
}

// Release notes are optional. When present, keep their version bound to
// the selected package. Without them, only a validated native index can
// supply a version, and the same downgrade rules still apply.
fn checked_release(
    current: &str,
    notes: Option<Value>,
    available: Option<(String, Value)>,
) -> Option<Value> {
    let mut latest = match notes {
        Some(v) => v,
        None => {
            let (version, binding) = available.as_ref()?;
            if !binding.is_string() {
                return None;
            }
            compare(current, &format!("version: {version}"))?
        }
    };
    let remote = latest["lastVersion"].as_str()?;
    if is_older(current, remote)? {
        latest["nativeAvailable"] = json!(false);
        latest["olderRelease"] = json!(true);
        return Some(latest);
    }
    let target = available.map(|(version, binding)| {
        if version == remote { binding } else { Value::Null }
    });
    latest["nativeAvailable"] = target.as_ref().map_or(Value::Null, |v| json!(v.is_string()));
    latest["upgradeTarget"] = target.unwrap_or_default();
    if !latest["upgradeTarget"].is_string() {
        latest["hasNewVersion"] = json!(false);
    }
    Some(latest)
}

#[test]
fn official_index_works_without_release_notes_but_cannot_change_their_version() {
    let current = "version: 2.25.0";
    let index = |version: &str| Some((version.to_owned(), json!("bound")));
    let newer = checked_release(current, None, index("2.26.0")).unwrap();
    assert_eq!(newer["hasNewVersion"], true);
    assert_eq!(newer["upgradeTarget"], "bound");
    let same = checked_release(current, None, index("2.25.0")).unwrap();
    assert_eq!(same["hasNewVersion"], false);
    assert_eq!(same["nativeAvailable"], true);
    let older = checked_release(current, None, index("2.24.0")).unwrap();
    assert_eq!(older["olderRelease"], true);
    assert!(older["upgradeTarget"].is_null());
    let notes = compare(current, "version: 2.26.0");
    let mismatch = checked_release(current, notes, index("2.25.0")).unwrap();
    assert_eq!(mismatch["nativeAvailable"], false);
    assert!(mismatch["upgradeTarget"].is_null());
    assert!(checked_release(current, None, None).is_none());
    assert!(checked_release(current, None, Some(("2.26.0".into(), Value::Null))).is_none());
}

// Hold the guard until the actual child is reaped. Do not waitpid(-1) here:
// the scheduler and command handlers own their children's exit statuses.
pub(super) static DOWNLOAD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn download_worker(admin: Admin, target: Value) -> Option<Value> {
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
            && active["upgradeTarget"] == target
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
    let mut child = Command::new("/proc/self/exe")
        .arg("--stage-upgrade")
        .env("QL_CHECKED_UPGRADE", target.as_str().unwrap_or_default())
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

async fn start(admin: &Admin, action: &str, binding: Value) -> Option<Value> {
    // Finish admission even if the initiating HTTP request disconnects.
    match action {
        "apply" => tokio::spawn(release::apply(admin.clone(), binding))
            .await
            .ok()?
            .ok(),
        "download" => tokio::spawn(download_worker(admin.clone(), binding))
            .await
            .ok()?,
        _ => None,
    }
}
pub(super) async fn execute(admin: &Admin, route: &str, body: &Value) -> Result<Response> {
    let action = match route {
        "update-status" => return Ok(reply(success(status(&admin.root.join(".tmp"))?))),
        "update-check" => {
            let result = check(admin).await;
            if result.is_none() {
                crate::panel::operations::system_logs::warn(
                    "检查更新失败，无法获取或验证升级索引",
                    "Update check failed during index transfer or validation",
                );
            }
            return Ok(match result {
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
            if body
                .as_object()
                .unwrap()
                .keys()
                .any(|k| k != "type" && k != "downloadId")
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
    let key = if action == "download" {
        "upgradeTarget"
    } else {
        "downloadId"
    };
    let binding = body[key].clone();
    if body.get(key).is_some()
        && !binding.as_str().is_some_and(|s| {
            if action == "download" {
                s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
            } else {
                s.len() == 36 && s.bytes().all(|b| b == b'-' || b.is_ascii_hexdigit())
            }
        })
    {
        return Ok(bad());
    }
    // The local maintenance socket and explicitly configured offline sources
    // remain usable without a browser. Public channels require confirmation.
    if action == "download"
        && binding.is_null()
        && !matches!(admin.authority, super::Authority::Local(_))
        && !["QL_UPGRADE_FILE", "QL_UPGRADE_INDEX_URL"]
            .iter()
            .any(|k| std::env::var_os(k).is_some_and(|s| !s.is_empty()))
    {
        return Ok(fail(
            admin.en,
            "请重新检查并确认更新版本",
            "Check for updates and confirm the release first",
        ));
    }
    Ok(match start(admin, action, binding).await {
        Some(job) => reply(success(job)),
        None if body.get(key).is_some() => fail(
            admin.en,
            "更新任务已变化或不可用，请重新检查",
            "The update changed or is unavailable. Check again.",
        ),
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
    fn preview_blocks_downgrades_but_allows_rolling_builds() {
        let check = |remote| checked_preview(
            "version: 3.0.0",
            json!({"lastVersion":remote,"hasNewVersion":true,"nativeAvailable":true,"upgradeTarget":"bound"}),
        );
        for older in ["2.25.0", "3.0.0-rc.9"] {
            let denied = check(older).unwrap();
            assert_eq!(denied["olderRelease"], true);
            assert_eq!(denied["hasNewVersion"], false);
            assert_eq!(denied["nativeAvailable"], false);
            assert!(denied.get("upgradeTarget").is_none());
        }
        assert_eq!(check("3.0.0+build").unwrap()["upgradeTarget"], "bound");
        assert_eq!(check("3.1.0-rc.1").unwrap()["hasNewVersion"], true);
        assert!(check("3.0").is_none());
    }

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
            compare(current, "version: 2.25.0").unwrap()["hasNewVersion"]
                .as_bool()
                .unwrap()
        );
        assert!(compare(current, "version: 3.0.0-rc.1").is_none());
        for local in ["2.25.0", "2.99.99", "3.0.0-rc.10+build"] {
            let info = compare(&format!("version: {local}"), "version: 3.0.0").unwrap();
            assert_eq!(info["hasNewVersion"], true);
        }
        let same = checked_release(
            "version: 3.0.0+ci.4", None, Some(("3.0.0".into(), json!("pin"))),
        ).unwrap();
        assert_eq!(same["hasNewVersion"], false);
        assert_eq!(same["nativeAvailable"], true);
        let older = checked_release(
            "version: 3.0.0", None, Some(("2.25.0".into(), json!("pin"))),
        ).unwrap();
        assert_eq!(older["olderRelease"], true);
        assert!(older["upgradeTarget"].is_null());
        assert!(compare("version: 3.0.0-rc.01", "version: 3.0.0").is_none());
        assert!(compare(current, "version: 03.0.0").is_none());
    }
}
