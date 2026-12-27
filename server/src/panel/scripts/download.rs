use axum::extract::State;
use super::{
    Extension, Input, PanelJson, Request, Scripts, failure, forbidden, open_file, param, required,
    unknown,
};
use axum::{
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::json;
use std::{io, path::Path};

fn media(name: &str) -> &'static str {
    match name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_lowercase())
        .as_deref()
    {
        Some("js" | "mjs") => "application/javascript; charset=UTF-8",
        Some("json") => "application/json; charset=UTF-8",
        Some("txt" | "log" | "conf") => "text/plain; charset=UTF-8",
        Some("yaml" | "yml") => "text/yaml; charset=UTF-8",
        Some("md") => "text/markdown; charset=UTF-8",
        Some("css") => "text/css; charset=UTF-8",
        Some("html" | "htm") => "text/html; charset=UTF-8",
        Some("ts") => "video/mp2t",
        Some("sh") => "application/x-sh",
        Some("zip") => "application/zip",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        _ => "application/octet-stream",
    }
}

// Keep the quoted parameter safe for old clients and supply the UTF-8
// filename separately when it cannot be represented in printable ASCII.
fn disposition(name: &str) -> Result<HeaderValue, Response> {
    let fallback: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                '?'
            }
        })
        .collect();
    let quoted = fallback.replace('\\', "\\\\").replace('"', "\\\"");
    let mut value = format!("attachment; filename=\"{quoted}\"");
    if fallback != name || name.contains('%') {
        use std::fmt::Write;
        value.push_str("; filename*=UTF-8''");
        for b in name.bytes() {
            if b.is_ascii_alphanumeric() || b"!#$&+-.^_~".contains(&b) {
                value.push(b as char);
            } else {
                let _ = write!(value, "%{b:02X}");
            }
        }
    }
    HeaderValue::from_str(&value).map_err(|_| failure())
}

pub(super) async fn serve(
    State(scripts): State<Scripts>,
    Extension(en): Extension<bool>,
    req: Request,
) -> Result<Response, Response> {
    send(scripts.root, scripts.readers, en, req, false).await
}
pub(super) async fn send(
    root: std::path::PathBuf,
    readers: std::sync::Arc<tokio::sync::Semaphore>,
    en: bool,
    mut req: Request,
    logs: bool,
) -> Result<Response, Response> {
    let input = req.extensions_mut().remove::<Input>().ok_or_else(failure)?;
    let filename = required(&input.0, "body", "filename")?.to_owned();
    let parent = param(&input.0, "body", "path")?.to_owned();
    unknown(&input.0, "body", &["path", "filename"])?;
    let name = Path::new(&filename)
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| forbidden(en))?;
    let attachment = disposition(name)?;
    let mime = media(name);
    let permit = readers
        .try_acquire_owned()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
    let file = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if logs {
            super::logs::file(&root, &parent, &filename)
        } else {
            open_file(&root, &parent, &filename)
        }
    })
    .await
    .map_err(|_| failure())?
    .map_err(|err| match err.kind() {
        io::ErrorKind::NotFound => (
            StatusCode::NOT_FOUND,
            PanelJson(json!({"code":404,"message":"Not Found"})),
        )
            .into_response(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::NotADirectory => forbidden(en),
        _ if err.raw_os_error() == Some(libc::ELOOP) => forbidden(en),
        _ => failure(),
    })?;
    let mut response = super::super::avatar::file_response(
        tokio::fs::File::from_std(file),
        mime,
        req.headers(),
        false,
        true,
    )
    .await
    .ok_or_else(failure)?;
    response
        .headers_mut()
        .insert(header::CONTENT_DISPOSITION, attachment);
    Ok(response)
}

#[test]
fn filenames_use_one_header_and_no_path_components() {
    let h = disposition("青龙 1.js").unwrap();
    assert_eq!(
        h,
        "attachment; filename=\"?? 1.js\"; filename*=UTF-8''%E9%9D%92%E9%BE%99%201.js"
    );
    assert!(
        !disposition("test\r\n.txt")
            .unwrap()
            .as_bytes()
            .contains(&b'\n')
    );
}
