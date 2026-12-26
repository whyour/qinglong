//! Uploads are streamed to a private scratch tree. Never extract to the live volume.
use super::{Admin, Result, bad, denied, fail, reply};
use crate::PanelJson;
use crate::panel::operations::success;
use axum::extract::Request;
use axum::extract::{FromRequest, Multipart};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::{io, os::unix::fs::OpenOptionsExt};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
pub(in crate::panel) static IMPORT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
pub(super) const ALLOWED: &[&str] = &[
    "db",
    "upload",
    "config",
    "scripts",
    "log",
    "deps",
    "syslog",
    "dep_cache",
    "raw",
    "repo",
    "ssh.d",
    "script-history",
];

pub(super) fn scratch(admin: &Admin) -> Result<PathBuf> {
    let root = admin.root.join(".tmp");
    fs::create_dir_all(&root)?;
    if !root.symlink_metadata()?.is_dir() {
        return Err("invalid scratch directory".into());
    }
    Ok(root)
}
pub(super) fn snapshot(dir: &Path, to: &Path) -> io::Result<()> {
    let links = matches!(
        dir.file_name().and_then(|n| n.to_str()),
        Some("scripts" | "repo" | "deps" | "dep_cache")
    );
    copy_tree(dir, to, links.then_some(dir))
}

fn copy_tree(dir: &Path, to: &Path, links: Option<&Path>) -> io::Result<()> {
    if !dir.symlink_metadata()?.is_dir() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    fs::DirBuilder::new().mode(0o700).create(to)?;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let name = entry.file_name();
        let dest = to.join(&name);
        if ty.is_dir() {
            copy_tree(&entry.path(), &dest, links)?;
        } else if ty.is_symlink()
            && let Some(root) = links
        {
            // The upload can be staged for a long time. Check it again and
            // never follow a symlink to copy its target into the live volume.
            use std::path::Component;
            let link = fs::read_link(entry.path())?;
            let mut target = dir.to_path_buf();
            for part in link.components() {
                match part {
                    Component::Normal(name) => {
                        target.push(name);
                        if target.symlink_metadata()?.is_symlink() {
                            return Err(io::ErrorKind::InvalidData.into());
                        }
                    }
                    Component::ParentDir if target != root => {
                        target.pop();
                    }
                    Component::CurDir => (),
                    _ => return Err(io::ErrorKind::InvalidData.into()),
                }
            }
            if dir.starts_with(&target) || !target.starts_with(root) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            std::os::unix::fs::symlink(link, dest)?;
        } else if ty.is_file() {
            let mut input = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(entry.path())?;
            let mut output = fs::OpenOptions::new()
                .mode(0o600)
                .write(true)
                .create_new(true)
                .open(dest)?;
            io::copy(&mut input, &mut output)?;
            output.set_permissions(fs::Permissions::from_mode(
                input.metadata()?.permissions().mode() & 0o777,
            ))?;
            output.sync_all()?;
        } else {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    fs::File::open(to)?.sync_all()
}
pub(super) async fn export(admin: &Admin, body: &Value) -> Result<Response> {
    if body.as_object().unwrap().keys().any(|key| key != "type") {
        return Ok(bad());
    }
    let mut dirs = vec!["db", "upload"];
    if let Some(value) = body.get("type") {
        let Some(list) = value.as_array() else {
            return Ok(bad());
        };
        for v in list {
            let Some(key) = v.as_str() else {
                return Ok(bad());
            };
            if key == "base" {
                continue;
            }
            if !ALLOWED.contains(&key) {
                return Ok((StatusCode::BAD_REQUEST,PanelJson(json!({"code":400,"message":if admin.en{"Invalid parameter"}else{"参数错误"}}))).into_response());
            }
            if !dirs.contains(&key) {
                dirs.push(key);
            }
        }
    }
    if dirs.contains(&"scripts") && !dirs.contains(&"script-history") {
        dirs.push("script-history");
    }
    dirs.retain(|d| *d != "script-history" || admin.data.join(d).exists());
    let temp = tempfile::tempdir_in(scratch(admin)?)?;
    let owner = admin.clone();
    let dbdir = temp.path().join("db");
    // A single IMMEDIATE transaction fences main and Keyv while copying only
    // their files. Do not hold that lock while compressing the rest of the data.
    if tokio::task::spawn_blocking(move || {
        owner.commit(|_, _| {
            snapshot(&owner.data.join("db"), &dbdir)?;
            Ok(())
        })
    })
    .await??
    .is_none()
    {
        return Ok(denied());
    }
    let out = temp.path().join("data.tgz");
    let result = Command::new("python3")
        .args(["-I", "-c", ARCHIVE, "pack"])
        .arg(&out)
        .arg(&admin.data)
        .args(dirs)
        .kill_on_drop(true)
        .output()
        .await?;
    if !result.status.success() {
        return Ok(fail(admin.en, "数据导出失败", "Data export failed"));
    }
    if !admin.valid().await? {
        return Ok(denied());
    }
    let file = tokio::fs::File::open(out).await?;
    let mut res = crate::panel::avatar::file_response(
        file,
        "application/gzip",
        &Default::default(),
        false,
        true,
    )
    .await
    .ok_or("invalid archive")?;
    res.headers_mut().insert(
        "content-disposition",
        "attachment; filename=\"data.tgz\"".parse()?,
    );
    Ok(res)
}
const ARCHIVE: &str = include_str!("archive.py");
pub(super) async fn import(admin: &Admin, req: Request) -> Result<Response> {
    let _guard = IMPORT.lock().await;
    let Ok(mut form) = Multipart::from_request(req, &()).await else {
        return Ok(bad());
    };
    let tmp = scratch(admin)?;
    let staging = tempfile::tempdir_in(&tmp)?;
    let archive = staging.path().join("data.tgz");
    let mut received = false;
    while let Some(mut field) = match form.next_field().await {
        Ok(x) => x,
        Err(_) => return Ok(bad()),
    } {
        if field.name() != Some("data") || field.file_name().is_none() || received {
            return Ok(bad());
        }
        let mut out = tokio::fs::File::create_new(&archive).await?;
        while let Some(bytes) = match field.chunk().await {
            Ok(x) => x,
            Err(_) => return Ok(bad()),
        } {
            out.write_all(&bytes).await?;
        }
        out.sync_all().await?;
        received = true;
    }
    if !received {
        return Ok(bad());
    }
    let result = Command::new("python3")
        .args(["-I", "-c", ARCHIVE, "unpack"])
        .arg(staging.path())
        .args(ALLOWED)
        .kill_on_drop(true)
        .output()
        .await?;
    if !result.status.success() {
        return Ok(fail(admin.en, "数据导入失败", "Data import failed"));
    }
    if !admin.valid().await? {
        return Ok(denied());
    }
    let old = staging.path().join("previous");
    let dest = tmp.join("data");
    let existed = dest.symlink_metadata().is_ok();
    if existed {
        fs::rename(&dest, &old)?;
    }
    if let Err(err) = fs::rename(staging.path().join("data"), &dest) {
        if existed {
            fs::rename(old, &dest)?;
        }
        return Err(err.into());
    }
    if let Err(err) = fs::rename(&archive, tmp.join("data.tgz")) {
        fs::rename(&dest, staging.path().join("data"))?;
        if existed {
            fs::rename(old, &dest)?;
        }
        return Err(err.into());
    }
    Ok(reply(success(json!(String::from_utf8(result.stdout)?))))
}
