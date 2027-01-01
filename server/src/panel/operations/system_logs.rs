//! Bound the response before reading and leave open writer inodes intact on clear.
mod writer;
use super::{Call, Result};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::{
    io::{Read, Seek, SeekFrom},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    time::UNIX_EPOCH,
};
pub(crate) use writer::{attach, event, flush, info, request, startup, text, warn};
fn files(root: &Path) -> Result<Vec<(u64, PathBuf)>> {
    let mut out = vec![];
    if !root.symlink_metadata()?.is_dir() {
        return Err("bad log directory".into());
    }
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.path().extension().is_none_or(|x| x != "log") {
            continue;
        }
        let meta = fs::symlink_metadata(entry.path())?;
        if meta.is_file() && meta.nlink() == 1 {
            let born = meta
                .created()
                .or_else(|_| meta.modified())?
                .duration_since(UNIX_EPOCH)?
                .as_millis() as u64;
            out.push((born, entry.path()));
        }
    }
    out.sort();
    Ok(out)
}
fn open(path: &Path, write: bool) -> Result<fs::File> {
    let handle = fs::OpenOptions::new()
        .read(!write)
        .write(write)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = handle.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err("unexpected log file".into());
    }
    Ok(handle)
}
pub(super) fn clear(dir: &Path) -> Result<Value> {
    let _guard = writer::clear_pending()?;
    for (_, path) in files(&dir.join("syslog"))? {
        open(&path, true)?.set_len(0)?;
    }
    Ok(json!({"code":200}))
}
pub(super) fn read(c: &Call, db: &Connection) -> Result<Response> {
    let day = |key: &str| -> Result<String> {
        let date = match c.params.get(key).map(String::as_str) {
            Some(raw) if !raw.is_empty() => db.query_row("SELECT date(?1)", [raw], |r| r.get(0))?,
            _ => db.query_row("SELECT date('now','localtime')", [], |r| r.get(0))?,
        };
        Ok(date)
    };
    let start = day("startTime")?;
    let end = day("endTime")?;
    let limit = c
        .params
        .get("limit")
        .map(|s| s.parse::<u64>())
        .transpose()?
        .unwrap_or(1048576);
    if !(1..=1048576).contains(&limit) {
        return Ok(StatusCode::BAD_REQUEST.into_response());
    }
    writer::flush();
    let mut total = 0;
    let mut chunks = vec![];
    let mut remaining = limit;
    for (born, path) in files(&c.data.join("syslog"))?.into_iter().rev() {
        let current: String = db.query_row(
            "SELECT date(?1,'unixepoch','localtime')",
            [born / 1000],
            |r| r.get(0),
        )?;
        if !(start <= current && current <= end) {
            continue;
        }
        let mut stream = open(&path, false)?;
        let len = stream.metadata()?.len();
        total += len;
        if remaining == 0 {
            continue;
        }
        let take = remaining.min(len);
        stream.seek(SeekFrom::Start(len - take))?;
        let mut bytes = vec![0; take as usize];
        stream.read_exact(&mut bytes)?;
        remaining -= take;
        chunks.push(bytes);
    }
    chunks.reverse();
    Ok((
        [
            ("x-ql-log-total", total.to_string()),
            ("x-ql-log-truncated", (total > limit).to_string()),
        ],
        chunks.concat(),
    )
        .into_response())
}
