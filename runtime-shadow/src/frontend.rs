//! Only serve regular files beneath the built UI directory, never panel data.
use axum::{
    body::Body,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::{
    env, io,
    path::{Path, PathBuf},
};
use tokio::{fs, io::AsyncReadExt};

pub(crate) async fn page(route: &str, headers: &HeaderMap, head: bool) -> Response {
    match asset(route, headers, head).await {
        Ok(res) => res,
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn asset(route: &str, headers: &HeaderMap, head: bool) -> io::Result<Response> {
    let path = percent_encoding::percent_decode_str(route)
        .decode_utf8()
        .map_err(|_| io::ErrorKind::InvalidInput)?;
    let name = path.trim_start_matches('/');
    if name
        .split('/')
        .any(|v| v.starts_with('.') || v.contains(['\\', '\0']))
        || matches!(name.split('/').next(), Some("api" | "open"))
    {
        return Err(io::ErrorKind::NotFound.into());
    }
    let root = PathBuf::from(env::var_os("QL_DIR").ok_or(io::ErrorKind::NotFound)?)
        .join("static/dist")
        .canonicalize()?;
    let file = if name.is_empty() || Path::new(name).extension().is_none() {
        "index.html"
    } else {
        name
    };
    let ext = Path::new(file)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let mime = match ext {
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "html" => "text/html; charset=utf-8",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "svg" => "image/svg+xml",
        "json" | "map" => "application/json",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "wasm" => "application/wasm",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    };
    let mut target = root.join(file);
    let gzip = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|h| h.to_str().ok())
        .is_some_and(|v| v.split(',').any(|s| s.trim() == "gzip"))
        && root.join(format!("{file}.gz")).is_file();
    if gzip {
        target = root.join(format!("{file}.gz"));
    }
    let real = fs::canonicalize(target).await?;
    if !real.starts_with(&root) || !fs::metadata(&real).await?.is_file() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let input = fs::File::open(real).await?;
    let meta = input.metadata().await?;
    let tag = format!(
        "W/\"{:x}-{:x}\"",
        meta.len(),
        meta.modified()?
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    let fresh = headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|h| h == tag.as_str());
    let body = if head || fresh {
        Body::empty()
    } else {
        Body::from_stream(futures_util::stream::try_unfold(
            input,
            |mut f| async move {
                let mut buf = vec![0u8; 65536];
                let n = f.read(&mut buf).await?;
                buf.truncate(n);
                Ok::<_, io::Error>((n > 0).then_some((buf, f)))
            },
        ))
    };
    let mut res = body.into_response();
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, mime.parse().unwrap());
    h.insert(header::VARY, "Accept-Encoding".parse().unwrap());
    h.insert(header::ETAG, tag.parse().unwrap());
    h.insert(header::CACHE_CONTROL, "no-cache".parse().unwrap());
    if gzip {
        h.insert(header::CONTENT_ENCODING, "gzip".parse().unwrap());
    }
    if fresh {
        *res.status_mut() = StatusCode::NOT_MODIFIED;
    } else {
        h.insert(header::CONTENT_LENGTH, meta.len().into());
    }
    Ok(res)
}
