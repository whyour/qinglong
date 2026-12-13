//! HTTP validation and filesystem transactions for script editing.
#[path = "script_files.rs"]
mod files;
#[path = "script_history.rs"]
mod versions;

use super::super::applications::app_lock::Lock;
use super::{
    Directory, Failure, HistoryError, Input, PanelJson, Reply, Scripts, failure, forbidden,
    invalid, param, query, relative, required, unknown,
};
use axum::{
    Extension,
    extract::{FromRequest, Multipart, Request},
    http::{Method, StatusCode, Uri, header},
    response::IntoResponse,
};
use files::Target;
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, Seek},
    path::Path,
};
use tokio::io::AsyncWriteExt;
use versions::{Change, Problem};

fn io_error(e: io::Error, en: bool) -> Failure {
    match e.kind() {
        io::ErrorKind::NotFound => Problem::Missing.response(en),
        io::ErrorKind::InvalidInput => Problem::NotFile.response(en),
        io::ErrorKind::PermissionDenied => Problem::Denied.response(en),
        _ => failure(),
    }
}

fn id<'a>(values: &'a Value, source: &str) -> Result<&'a str, Failure> {
    let s = required(values, source, "id")?;
    let inner = match (s.as_bytes().first(), s.as_bytes().last()) {
        (Some(b'{'), Some(b'}')) | (Some(b'('), Some(b')')) | (Some(b'['), Some(b']')) => {
            &s[1..s.len() - 1]
        }
        _ => s,
    };
    let valid = inner.len() == 32 && inner.bytes().all(|c| c.is_ascii_hexdigit())
        || inner.len() == 36
            && inner.bytes().enumerate().all(|(i, b)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    matches!(b, b'-' | b':') && b == inner.as_bytes()[8]
                } else {
                    b.is_ascii_hexdigit()
                }
            });
    if !valid {
        return Err(invalid(source, "id", "\"id\" must be a valid GUID".into()));
    }
    Ok(s)
}

fn expected(body: &Value, mandatory: bool) -> Result<&str, Failure> {
    if !mandatory && body.get("expectedHash").is_none() {
        return Ok("");
    }
    let s = required(body, "body", "expectedHash")?;
    if !s.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(invalid(
            "body",
            "expectedHash",
            "\"expectedHash\" must only contain hexadecimal characters".into(),
        ));
    }
    if s.len() != 64 {
        return Err(invalid(
            "body",
            "expectedHash",
            "\"expectedHash\" length must be 64 characters long".into(),
        ));
    }
    Ok(s)
}

fn skip_history(body: &Value) -> Result<bool, Failure> {
    match body.get("skipHistory") {
        None => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(Value::String(s)) if s.eq_ignore_ascii_case("true") => Ok(true),
        Some(Value::String(s)) if s.eq_ignore_ascii_case("false") => Ok(false),
        _ => Err(invalid(
            "body",
            "skipHistory",
            "\"skipHistory\" must be a boolean".into(),
        )),
    }
}

pub(super) async fn history(
    Extension(state): Extension<Scripts>,
    Extension(en): Extension<bool>,
    uri: Uri,
) -> Reply {
    let args = query(&uri);
    let permit = state
        .readers
        .try_acquire_owned()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let filename = required(&args, "query", "filename")?;
        let path = param(&args, "query", "path")?;
        let version = uri
            .path()
            .ends_with("/detail")
            .then(|| id(&args, "query"))
            .transpose()?;
        let target = Target::new(&state.root, path, filename, false)
            .map_err(|_| Problem::Denied.response(en))?;
        let pin = target.pin(false).map_err(|e| io_error(e, en))?;
        let mut input = files::regular(&pin.path).map_err(|e| io_error(e, en))?;
        versions::read(
            state.root.parent().ok_or_else(failure)?,
            target.actual.to_str().ok_or_else(failure)?,
            &mut input,
            version,
            en,
        )
    })
    .await
    .map_err(|_| failure())?
}

// Multer accepts fields on either side of the file. Stream bytes into an
// anonymous temporary file until we know and have checked the destination.
async fn multipart(request: Request) -> Result<(Value, Option<File>), Failure> {
    let mut fields = Multipart::from_request(request, &())
        .await
        .map_err(IntoResponse::into_response)?;
    let mut body = json!({});
    let mut upload = None;
    while let Some(mut field) = fields
        .next_field()
        .await
        .map_err(IntoResponse::into_response)?
    {
        let name = field.name().unwrap_or_default().to_owned();
        if field.file_name().is_some() {
            if name != "file" || upload.is_some() {
                return Err(failure());
            }
            let mut file = tokio::fs::File::from_std(tempfile::tempfile().map_err(|_| failure())?);
            while let Some(chunk) = field.chunk().await.map_err(IntoResponse::into_response)? {
                file.write_all(&chunk).await.map_err(|_| failure())?;
            }
            file.flush().await.map_err(|_| failure())?;
            let mut file = file.into_std().await;
            file.rewind().map_err(|_| failure())?;
            upload = Some(file);
        } else {
            let value = field.text().await.map_err(IntoResponse::into_response)?;
            body[&name] = if body.get(&name).is_some() {
                Value::Null
            } else {
                Value::String(value)
            };
        }
    }
    Ok((body, upload))
}

pub(super) async fn write(
    Extension(state): Extension<Scripts>,
    Extension(en): Extension<bool>,
    mut request: Request,
) -> Reply {
    let method = request.method().clone();
    let route = request.uri().path().to_owned();
    let permit = state
        .readers
        .try_acquire_owned()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
    let (body, upload) = if method == Method::POST
        && request
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| {
                s.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("multipart/form-data")
            }) {
        multipart(request).await?
    } else {
        (
            request
                .extensions_mut()
                .remove::<Input>()
                .ok_or_else(failure)?
                .0,
            None,
        )
    };
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        edit(&state.root, &route, method, &body, upload, en)
    })
    .await
    .map_err(|_| failure())?
}

fn ok() -> Reply {
    Ok(PanelJson(json!({"code":200})))
}

fn edit(
    root: &Path,
    route: &str,
    method: Method,
    body: &Value,
    upload: Option<File>,
    en: bool,
) -> Reply {
    let filename = required(body, "body", "filename")?;
    let path = param(body, "body", "path")?;
    let data = root.parent().ok_or_else(failure)?;
    let config = data.join("config");
    // Only the panel's POST endpoint accepts an explicit config directory.
    let is_config =
        method == Method::POST && route == "/api/scripts" && Path::new(path).starts_with(&config);
    let base = if is_config { &config } else { root };
    let target = |name: &str| Target::new(base, path, name, is_config).map_err(|_| forbidden(en));
    if method == Method::DELETE {
        if body.get("type").is_some() {
            required(body, "body", "type")?;
        }
        unknown(body, "body", &["filename", "path", "type"])?;
        let file = target(filename)?;
        let _locks = files::lock_all(&[&file]).map_err(|_| failure())?;
        file.remove().map_err(|_| failure())?;
        return ok();
    }
    if route.ends_with("/rename") {
        let dest = required(body, "body", "newFilename")?;
        unknown(body, "body", &["filename", "path", "newFilename"])?;
        let from = target(filename)?;
        let to = target(dest)?;
        let _locks = files::lock_all(&[&from, &to]).map_err(|_| failure())?;
        from.rename(&to).map_err(|_| failure())?;
        return ok();
    }
    let allow_create = method == Method::POST;
    let restore = route.ends_with("/restore");
    let (change, expected_hash) = if restore {
        let version = id(body, "body")?;
        let digest = expected(body, true)?;
        unknown(body, "body", &["filename", "path", "id", "expectedHash"])?;
        (Change::Restore(version), digest)
    } else {
        if !allow_create && body.get("content").is_none() {
            required(body, "body", "content")?;
        }
        let content = param(body, "body", "content")?;
        let skip = skip_history(body)?;
        let digest = expected(body, skip)?;
        if !allow_create {
            unknown(
                body,
                "body",
                &["filename", "path", "content", "skipHistory", "expectedHash"],
            )?;
        }
        (Change::Save(content, skip), digest)
    };
    let mut source = None;
    if allow_create {
        let origin = param(body, "body", "originFilename")?;
        let directory = param(body, "body", "directory")?;
        param(body, "body", "file")?;
        if let Some(file) = upload {
            let dest = target(filename)?;
            let locks = files::lock_all(&[&dest]).map_err(|_| failure())?;
            let pin = dest.pin(false).map_err(|_| failure())?;
            let prior = match files::regular(&pin.path) {
                Ok(f) => Some(f.metadata().map_err(|_| failure())?),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(_) => return Err(failure()),
            };
            files::publish(&pin.path, file, prior.as_ref(), 0o644, &locks)
                .map_err(|_| failure())?;
            return ok();
        }
        if !directory.is_empty() {
            target(directory)?.create_dir().map_err(|_| failure())?;
            return ok();
        }
        if body.get("content").is_none() {
            return Err(failure());
        }
        if !origin.is_empty() && origin != filename {
            source = Some((origin, target(origin)?));
        }
    }
    let dest = target(filename).map_err(|e| {
        if restore {
            Problem::Denied.response(en)
        } else {
            e
        }
    })?;
    let source = source.filter(|(_, src)| src.actual != dest.actual);
    let mut targets = vec![&dest];
    if let Some((_, src)) = &source {
        targets.push(src);
    }
    let mut locks = files::lock_all(&targets).map_err(|_| failure())?;
    let pin = dest.pin(allow_create).map_err(|e| io_error(e, en))?;
    let input = match files::regular(&pin.path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound && allow_create => {
            let Change::Save(content, _) = change else {
                return Err(failure());
            };
            let tmp =
                files::stage(&pin.path, content.as_bytes(), None, 0o644).map_err(|_| failure())?;
            files::check(&locks).map_err(|_| failure())?;
            tmp.persist_noclobber(&pin.path).map_err(|_| failure())?;
            return ok();
        }
        Err(e) => return Err(io_error(e, en)),
    };
    let saved = if let Some((name, from)) = &source {
        Some(backup(data, name, from, &locks).map_err(|_| failure())?)
    } else {
        if is_config {
            backup(data, filename, &dest, &locks).map_err(|_| failure())?;
        }
        None
    };
    let result = if is_config {
        let Change::Save(content, _) = change else {
            return Err(failure());
        };
        let meta = input.metadata().map_err(|_| failure())?;
        files::publish(&pin.path, content.as_bytes(), Some(&meta), 0o644, &locks)
            .map_err(|_| failure())?;
        ok()?
    } else {
        versions::Script {
            data,
            relative: dest.actual.to_str().ok_or_else(failure)?,
            path: &pin.path,
            source: saved.as_ref(),
            input,
            en,
        }
        .save(change, expected_hash, &mut locks)?
    };
    if let Some(saved) = saved {
        files::check(&locks).map_err(|_| failure())?;
        // A replaced source must survive. Never recurse during save-as.
        if !saved.intact() {
            return Err(Problem::Conflict.response(en));
        }
        fs::remove_file(saved.link.path).map_err(|_| failure())?;
    }
    Ok(result)
}

struct Backup {
    link: files::Pinned,
    link_meta: fs::Metadata,
    pin: files::Pinned,
    meta: fs::Metadata,
}

impl Backup {
    fn intact(&self) -> bool {
        files::unchanged(&self.link.path, &self.link_meta)
            && files::unchanged(&self.pin.path, &self.meta)
    }
}

fn backup(data: &Path, name: &str, from: &Target, locks: &[Lock]) -> io::Result<Backup> {
    let link = from.link()?;
    let link_meta = fs::symlink_metadata(&link.path)?;
    let pin = from.pin(false)?;
    let input = files::regular(&pin.path)?;
    let saved = Backup {
        link,
        link_meta,
        pin,
        meta: input.metadata()?,
    };
    let backup = Directory::open(data, Path::new("bak"))?;
    let name = name.replace('/', "");
    if matches!(name.as_str(), "" | "." | "..") {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let path = backup.path().join(name);
    let draft = files::stage(&path, input, None, 0o600)?;
    files::check(locks)?;
    if !saved.intact() {
        return Err(io::Error::other("source changed during backup"));
    }
    draft.persist(path)?;
    Ok(saved)
}
