//! Native avatar writes and public static reads share the same upload directory.
use super::{Verified, active_account, begin, denied, open_writer, save_account};
use crate::{Database, PanelJson};
use axum::{
    Extension,
    body::Body,
    extract::{FromRequest, Multipart, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::json;
use std::{
    io,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};
use tempfile::{NamedTempFile, TempPath};
use tokio::{
    fs::{self, File},
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    sync::Semaphore,
};

static UPLOADS: Semaphore = Semaphore::const_new(2);
const LIMIT: usize = 5 * 1024 * 1024;

fn image_type(name: &str) -> Option<(&str, &'static str)> {
    let ext = Path::new(name).extension()?.to_str()?;
    Some((
        ext,
        match ext.to_ascii_lowercase().as_str() {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "webp" => "image/webp",
            "avif" => "image/avif",
            _ => return None,
        },
    ))
}

async fn directory(path: &Path, create: bool) -> Option<PathBuf> {
    let dir = path.parent()?.parent()?.join("upload");
    if create {
        fs::create_dir_all(&dir).await.ok()?;
    }
    fs::symlink_metadata(&dir)
        .await
        .ok()?
        .is_dir()
        .then_some(dir)
}

fn filename(extension: &str) -> Option<String> {
    Some(format!("{}.{extension}", super::uuid()?))
}

async fn receive(dir: &Path, request: Request) -> Option<(TempPath, String)> {
    let mut form = Multipart::from_request(request, &()).await.ok()?;
    let mut result = None;
    while let Some(mut field) = form.next_field().await.ok()? {
        let Some(original) = field.file_name() else {
            continue;
        };
        if result.is_some() || field.name() != Some("avatar") {
            return None;
        }
        let (ext, mime) = image_type(original)?;
        if !field.content_type()?.eq_ignore_ascii_case(mime) {
            return None;
        }
        let name = filename(ext)?;
        let (file, path) = NamedTempFile::new_in(dir).ok()?.into_parts();
        let mut file = File::from_std(file);
        let mut size = 0;
        while let Some(bytes) = field.chunk().await.ok()? {
            size += bytes.len();
            if size > LIMIT {
                return None;
            }
            file.write_all(&bytes).await.ok()?;
        }
        file.flush().await.ok()?;
        file.sync_all().await.ok()?;
        result = Some((path, name));
    }
    result
}

pub(in crate::panel) async fn upload(
    State(db): State<Database>,
    Extension(session): Extension<Verified>,
    Extension(en): Extension<bool>,
    request: Request,
) -> Response {
    let Ok(permit) = UPLOADS.try_acquire() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Some(dir) = directory(&db.path, true).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let Some((temp, name)) = receive(&dir, request).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let Ok(slot) = db.slots.clone().acquire_owned().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let result = tokio::task::spawn_blocking(
        move || -> Result<Option<String>, Box<dyn std::error::Error + Send + Sync>> {
            let _permits = (permit, slot);
            let mut conn = open_writer(&db.path)?;
            let tx = begin(&mut conn)?;
            let Some(mut envelope) = active_account(&tx, &session)? else {
                return Ok(None);
            };
            envelope["value"]["avatar"] = json!(name);
            save_account(&tx, &mut envelope)?;
            // Publish before committing either reference. A hard crash between
            // these operations may orphan a file but cannot expose a partial image.
            let dest = dir.join(&name);
            temp.persist_noclobber(&dest)?;
            if let Err(err) = std::fs::File::open(&dir).and_then(|d| d.sync_all()) {
                let _ = std::fs::remove_file(dest);
                return Err(err.into());
            }
            if let Err(err) = tx.commit() {
                let _ = std::fs::remove_file(dest);
                return Err(err.into());
            }
            Ok(Some(name))
        },
    )
    .await;
    match result {
        Ok(Ok(Some(name))) => PanelJson(
            json!({"code":200,"data":name,"message":if en{"Update successful"}else{"更新成功"}}),
        )
        .into_response(),
        Ok(Ok(None)) => denied("invalid_token"),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

// One satisfiable byte range. Ignore malformed or multiple ranges.
fn range(value: &str, len: u64) -> Option<(u64, u64)> {
    let (left, right) = value.strip_prefix("bytes=")?.split_once('-')?;
    if left.is_empty() {
        let count = right.parse::<u64>().ok()?.min(len);
        return Some((len - count, count));
    }
    let start = left.parse::<u64>().ok()?;
    let end = if right.is_empty() {
        len
    } else {
        right.parse::<u64>().ok()?.saturating_add(1).min(len)
    };
    Some((start, end.saturating_sub(start)))
}

pub(crate) async fn read(
    db: &Path,
    name: &str,
    headers: &HeaderMap,
    head: bool,
    no_cache: bool,
) -> Option<Response> {
    let name = percent_encoding::percent_decode_str(name)
        .decode_utf8()
        .ok()?;
    if name.starts_with('.')
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    {
        return None;
    }
    let (_, mime) = image_type(&name)?;
    // The mime table bundled with the reference Express image predates AVIF.
    let mime = if mime == "image/avif" {
        "application/octet-stream"
    } else {
        mime
    };
    let path = directory(db, false).await?.join(name.as_ref());
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .await
        .ok()?;
    file_response(file, mime, headers, head, no_cache).await
}

// The caller has already checked access and opened this file. Stream from
// that descriptor so a path change cannot switch the download mid-response.
pub(crate) async fn file_response(
    mut file: File,
    mime: &str,
    headers: &HeaderMap,
    head: bool,
    no_cache: bool,
) -> Option<Response> {
    let meta = file.metadata().await.ok()?;
    if !meta.is_file() {
        return None;
    }
    let len = meta.len();
    let modified = meta.modified().ok()?;
    let time = modified.duration_since(UNIX_EPOCH).ok()?;
    // Node fs.Stats rounds mtime to the nearest millisecond for its Date.
    // Express uses that same Date for both ETag and Last-Modified.
    let ms = (time.as_secs() as f64 * 1000.0 + f64::from(time.subsec_nanos()) / 1e6).round() as u64;
    let time = std::time::Duration::from_millis(ms);
    let modified = UNIX_EPOCH + time;
    let tag = format!("W/\"{len:x}-{:x}\"", ms);
    let get = |key| headers.get(key).and_then(|v| v.to_str().ok());
    let recent = |date: &str| {
        httpdate::parse_http_date(date)
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .is_some_and(|t| t.as_secs() >= time.as_secs())
    };
    let fresh = !no_cache
        && get(header::IF_NONE_MATCH).map_or_else(
            || get(header::IF_MODIFIED_SINCE).is_some_and(recent),
            |v| {
                v.split(',')
                    .any(|s| s.trim() == "*" || s.trim().trim_start_matches("W/") == &tag[2..])
            },
        );
    let mut builder = Response::builder()
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(
            header::CONTENT_SECURITY_POLICY,
            "sandbox; default-src 'none'",
        )
        .header(header::LAST_MODIFIED, httpdate::fmt_http_date(modified))
        .header(header::ETAG, &tag)
        .header(header::CACHE_CONTROL, "public, max-age=0")
        .header(header::ACCEPT_RANGES, "bytes");
    if fresh {
        return builder
            .status(StatusCode::NOT_MODIFIED)
            .body(Body::empty())
            .ok();
    }
    let bytes = get(header::RANGE)
        .and_then(|s| range(s, len))
        .filter(|_| get(header::IF_RANGE).is_none_or(|v| v == tag || recent(v)));
    let count = match bytes {
        None => len,
        Some((_, 0)) => {
            return builder
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{len}"))
                .body(Body::empty())
                .ok();
        }
        Some((start, count)) => {
            file.seek(io::SeekFrom::Start(start)).await.ok()?;
            builder = builder.status(StatusCode::PARTIAL_CONTENT).header(
                header::CONTENT_RANGE,
                format!("bytes {start}-{}/{len}", start + count - 1),
            );
            count
        }
    };
    let body = if head {
        Body::empty()
    } else {
        Body::from_stream(futures_util::stream::try_unfold(
            (file, count),
            |(mut file, left)| async move {
                if left == 0 {
                    return Ok::<_, io::Error>(None);
                }
                let mut buf = vec![0; left.min(64 * 1024) as usize];
                file.read_exact(&mut buf).await?;
                let remaining = left - buf.len() as u64;
                Ok(Some((buf, (file, remaining))))
            },
        ))
    };
    builder
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, count)
        .body(body)
        .ok()
}

#[test]
fn byte_ranges_clamp_to_the_file() {
    assert_eq!(range("bytes=2-9", 5), Some((2, 3)));
    assert_eq!(range("bytes=-2", 5), Some((3, 2)));
    assert_eq!(range("bytes=0-", 0), Some((0, 0)));
    assert_eq!(range("bytes=5-", 5), Some((5, 0)));
    assert_eq!(range("bytes=0-1,3-4", 5), None);
}
