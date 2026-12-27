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
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncSeekExt},
};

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
    serve_asset(&root, name, headers, head).await
}

async fn serve_asset(
    root: &Path,
    name: &str,
    headers: &HeaderMap,
    head: bool,
) -> io::Result<Response> {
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
    let plain = root.join(file);
    let packed = root.join(format!("{file}.gz"));
    let gzip = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|h| h.to_str().ok())
        .is_some_and(|v| v.split(',').any(|s| s.trim().eq_ignore_ascii_case("gzip")))
        && packed.is_file();
    // Only the compact image omits the originals. An upgraded panel can
    // still have both representations, or an uncompressed file alone.
    let decode = !gzip && matches!(ext, "js" | "css") && !plain.try_exists()?;
    let real = fs::canonicalize(if gzip || decode { packed } else { plain }).await?;
    if !real.starts_with(root) || !fs::metadata(&real).await?.is_file() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let mut input = fs::File::open(real).await?;
    let meta = input.metadata().await?;
    let size = if decode {
        input.seek(io::SeekFrom::End(-4)).await?;
        let length = u64::from(input.read_u32_le().await?);
        if !(1..=32 * 1024 * 1024).contains(&length) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        input.rewind().await?;
        length
    } else {
        meta.len()
    };
    let tag = format!(
        "W/\"{:x}-{:x}{}\"",
        size,
        meta.modified()?
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        if gzip { "-gzip" } else { "" }
    );
    let fresh = headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|h| h == tag.as_str());
    let body = if head || fresh {
        Body::empty()
    } else if decode {
        identity_body(input.into_std().await, size)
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
        h.insert(header::CONTENT_LENGTH, size.into());
    }
    Ok(res)
}

// Pull one chunk at a time so a slow client neither pins a blocking thread
// nor causes the full JavaScript bundle to be buffered in memory.
fn identity_body(input: std::fs::File, size: u64) -> Body {
    use std::io::Read;
    let decoder = flate2::read::GzDecoder::new(io::BufReader::new(input)).take(size);
    Body::from_stream(futures_util::stream::try_unfold(
        decoder,
        |mut reader| async move {
            tokio::task::spawn_blocking(move || {
                let mut buf = vec![0; 65536];
                let n = reader.read(&mut buf)?;
                buf.truncate(n);
                Ok::<_, io::Error>((n > 0).then_some((buf, reader)))
            })
            .await?
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use std::io::Write;

    #[tokio::test]
    async fn compact_assets_keep_both_representations_and_validators() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let data = vec![b'a'; 160_000];
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), Default::default());
        encoder.write_all(&data).unwrap();
        let packed = encoder.finish().unwrap();
        std::fs::write(root.join("chunk.js.gz"), &packed).unwrap();
        let mut tags = vec![];
        for (encoding, expected) in [("gzip", &packed), ("gzip;q=0", &data)] {
            let mut headers = HeaderMap::new();
            headers.insert(header::ACCEPT_ENCODING, encoding.parse().unwrap());
            for head in [true, false] {
                let res = serve_asset(&root, "chunk.js", &headers, head)
                    .await
                    .unwrap();
                assert_eq!(res.status(), StatusCode::OK);
                assert_eq!(
                    res.headers()[header::CONTENT_LENGTH],
                    expected.len().to_string()
                );
                assert_eq!(
                    res.headers().contains_key(header::CONTENT_ENCODING),
                    encoding == "gzip"
                );
                let tag = res.headers()[header::ETAG].clone();
                let body = to_bytes(res.into_body(), data.len()).await.unwrap();
                if head {
                    assert!(body.is_empty());
                } else {
                    assert_eq!(body.as_ref(), expected.as_slice());
                    tags.push(tag.clone());
                    headers.insert(header::IF_NONE_MATCH, tag);
                }
            }
            let res = serve_asset(&root, "chunk.js", &headers, false)
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::NOT_MODIFIED);
        }
        assert_ne!(tags[0], tags[1]);
        std::fs::write(root.join("chunk.js"), b"plain").unwrap();
        let res = serve_asset(&root, "chunk.js", &HeaderMap::new(), false)
            .await
            .unwrap();
        assert_eq!(
            to_bytes(res.into_body(), 5).await.unwrap().as_ref(),
            b"plain"
        );
    }
}
