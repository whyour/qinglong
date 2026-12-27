use super::{Reply, Writer, failure, files, home, message, param, query, required, unknown};
use crate::panel::account::Input;
use crate::panel::scripts::Directory;
use crate::{Database, PanelJson};
use axum::Extension;
use axum::extract::{Request, State};
use axum::http::{StatusCode, Uri};
use axum::response::IntoResponse;
use axum::response::Response;
use serde_json::json;
use std::path::Path;
use std::{
    fs,
    io::{self, Read},
    process::{Command, Stdio},
};
use tokio::sync::Semaphore;

const SAMPLES: [(&str, &str); 3] = [
    ("config.sample.sh", "config.sh"),
    ("notify.js", "data/scripts/sendNotify.js"),
    ("notify.py", "data/scripts/notify.py"),
];
const HOOKS: [&str; 6] = [
    "config.sh",
    "task_before.sh",
    "task_after.sh",
    "task_before.js",
    "task_before.py",
    "extra.sh",
];
static ACCESS: Semaphore = Semaphore::const_new(4);

fn denied(en: bool) -> Response {
    PanelJson(json!({"code":403,"message":if en{"File not accessible"}else{"文件无法访问"}}))
        .into_response()
}

pub(super) async fn samples() -> PanelJson {
    let list = SAMPLES.map(
        |(title, target)| json!({"title":title,"value":format!("sample/{title}"),"target":target}),
    );
    PanelJson(json!({"code":200,"data":list}))
}

pub(super) async fn retired(Extension(en): Extension<bool>) -> PanelJson {
    PanelJson(
        json!({"code":410,"message":if en{"This endpoint has been retired. Use /configs/detail instead."}else{"接口已下线，请使用 /configs/detail 接口"}}),
    )
}

async fn access(db: Database, action: impl FnOnce(&Path) -> Reply + Send + 'static) -> Reply {
    let permit = ACCESS
        .try_acquire()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let data = db
            .path
            .parent()
            .and_then(Path::parent)
            .ok_or_else(failure)?;
        action(&data.join("config"))
    })
    .await
    .map_err(|_| failure())?
}

pub(super) async fn files(State(db): State<Database>) -> Reply {
    access(db, |root| {
        let dir = Directory::open(root, Path::new("")).map_err(|_| failure())?;
        let mut entries = Vec::new();
        for item in fs::read_dir(dir.path()).map_err(|_| failure())? {
            let name = item
                .map_err(|_| failure())?
                .file_name()
                .to_string_lossy()
                .into_owned();
            if !files::CONFIG_SECRETS
                .iter()
                .any(|n| n.eq_ignore_ascii_case(&name))
            {
                entries.push(name);
            }
        }
        entries.sort_unstable();
        let list = entries
            .into_iter()
            .map(|name| json!({"title":name,"value":name}))
            .collect::<Vec<_>>();
        Ok(PanelJson(json!({"code":200,"data":list})))
    })
    .await
}

fn read(target: &files::Target) -> io::Result<String> {
    let pin = target.pin(false)?;
    let mut bytes = Vec::new();
    files::regular(&pin.path)?.read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

// Only request the three packaged sample names. Never pass a user-supplied
// path to curl. Keep a hard byte limit even for chunked replies.
fn upstream(title: &str) -> Option<String> {
    const LIMIT: usize = 1024 * 1024;
    let mut cmd = Command::new("/usr/bin/curl");
    cmd.env_clear();
    if let Some(ca) = std::env::var_os("CURL_CA_BUNDLE") {
        cmd.env("CURL_CA_BUNDLE", ca);
    }
    let mut child = cmd
        .args([
            "-q",
            "--silent",
            "--globoff",
            "--proto",
            "=https",
            "--max-time",
            "5",
            "--write-out",
            "%{http_code}",
        ])
        .arg(format!(
            "https://gitlab.com/whyour/qinglong/-/raw/master/sample/{title}"
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut bytes = Vec::new();
    if child
        .stdout
        .take()?
        .take((LIMIT + 4) as u64)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() > LIMIT + 3
    {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    if !child.wait().ok()?.success() || bytes.len() < 3 || bytes[bytes.len() - 3] != b'2' {
        return None;
    }
    bytes.truncate(bytes.len() - 3);
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn sample(name: &str, en: bool) -> Result<String, Response> {
    let missing = || {
        message(
            StatusCode::NOT_FOUND,
            if en {
                "File not found"
            } else {
                "文件不存在"
            },
        )
    };
    let (title, _) = SAMPLES
        .iter()
        .find(|(t, _)| *t == name)
        .ok_or_else(missing)?;
    if let Some(text) = upstream(title) {
        return Ok(text);
    }
    let target = files::Target::new(&home().join("sample"), "", title, true).map_err(|_| {
        message(
            StatusCode::FORBIDDEN,
            if en {
                "File not accessible"
            } else {
                "文件无法访问"
            },
        )
    })?;
    read(&target).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            missing()
        } else {
            failure()
        }
    })
}

pub(super) async fn detail(
    State(db): State<Database>,
    Extension(en): Extension<bool>,
    uri: Uri,
) -> Reply {
    let args = query(&uri);
    access(db, move |root| {
        let name = args["path"].as_str().ok_or_else(|| denied(en))?;
        if name.is_empty() || name.starts_with("data/scripts/") {
            return Err(denied(en));
        }
        let target = files::Target::new(root, "", name, true).map_err(|_| denied(en))?;
        let content = if let Some(sample_name) = name.strip_prefix("sample/") {
            sample(sample_name, en)?
        } else {
            match read(&target) {
                Ok(text) => text,
                Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
                Err(_) => return Err(failure()),
            }
        };
        Ok(PanelJson(json!({"code":200,"data":content})))
    })
    .await
}

fn hook(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| HOOKS.iter().any(|item| name.eq_ignore_ascii_case(item)))
}

pub(super) async fn save(
    State(db): State<Database>,
    Extension(en): Extension<bool>,
    Extension(writer): Extension<Writer>,
    mut req: Request,
) -> Reply {
    let Input(body) = req.extensions_mut().remove::<Input>().ok_or_else(failure)?;
    let database = db.path.clone();
    let open = req.uri().path().starts_with("/open/");
    access(db, move |root| {
        let name = required(&body, "body", "name")?;
        let content = param(&body, "body", "content")?;
        unknown(&body, "body", &["name", "content"])?;
        if name.starts_with("data/scripts/") {
            return Err(denied(en));
        }
        let target = files::Target::new(root, "", name, true).map_err(|_| denied(en))?;
        if open && (hook(Path::new(name)) || hook(&target.actual)) {
            return Err(denied(en));
        }
        if body.get("content").is_none() {
            return Err(failure());
        }
        let locks = files::lock_all(&[&target]).map_err(|_| failure())?;
        let pin = target.pin(false).map_err(|_| failure())?;
        let prior = match files::regular(&pin.path) {
            Ok(file) => Some(file.metadata().map_err(|_| failure())?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(_) => return Err(failure()),
        };
        let draft = files::stage(&pin.path, content.as_bytes(), prior.as_ref(), 0o600)
            .map_err(|_| failure())?;
        if !writer.active(&database).map_err(|_| failure())? {
            return Err(super::super::denied("invalid_token"));
        }
        files::check(&locks).map_err(|_| failure())?;
        if let Some(old) = prior {
            if !files::unchanged(&pin.path, &old) {
                return Err(failure());
            }
            draft.persist(&pin.path).map_err(|_| failure())?;
        } else {
            draft.persist_noclobber(&pin.path).map_err(|_| failure())?;
        }
        Ok(PanelJson(
            json!({"code":200,"message":if en{"Saved successfully"}else{"保存成功"}}),
        ))
    })
    .await
}
