//! Shared view of upgrade progress for HTTP and package admission.
use super::Result;
use serde_json::{Value, json};
use std::{fs, path::Path};
use std::{
    io::{Read, Seek, SeekFrom},
    time::{SystemTime, UNIX_EPOCH},
};
pub(in crate::panel) fn millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(in crate::panel) fn status(tmp: &Path) -> Result<Value> {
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
