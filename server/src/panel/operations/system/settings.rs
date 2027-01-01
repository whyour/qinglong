use super::{Admin, EVENTS, Result, bad, denied, fail, reply, schedule};
use crate::panel::operations::{file, success};
use axum::response::Response;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::{
    fs::Permissions,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    process::Stdio,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
static SETTINGS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn tool(name: &str) -> Command {
    // Alpine runs the panel as root without sudo. Keep the delegated path for non-root panels.
    if unsafe { libc::geteuid() } != 0 && std::env::var("QL_CONTAINER").as_deref() == Ok("true") {
        let mut sudo = Command::new("sudo");
        sudo.arg(name);
        sudo
    } else {
        Command::new(name)
    }
}
async fn write_system(path: &Path, contents: &str) -> Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|m| !m.is_file()) {
        return Err("invalid system file".into());
    }
    let mut child = tool("tee")
        .arg(path)
        .stdout(Stdio::null())
        .stdin(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(contents.as_bytes())
        .await?;
    if !child.wait().await?.success() {
        return Err("cannot write system file".into());
    }
    Ok(())
}
fn valid_timezone(value: &str) -> bool {
    if value.is_empty()
        || !value.split('/').all(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_+-".contains(&c))
        })
    {
        return false;
    }
    Path::new("/usr/share/zoneinfo").join(value).is_file()
}

pub(crate) fn default_timezone() -> String {
    std::env::var("TZ")
        .ok()
        .filter(|v| valid_timezone(v))
        .unwrap_or_else(|| "Asia/Shanghai".into())
}

async fn timezone(value: &str) -> Result<bool> {
    let zone = Path::new("/usr/share/zoneinfo").join(value);
    if !valid_timezone(value) {
        return Ok(false);
    }
    if !tool("ln")
        .arg("-sfn")
        .arg(zone)
        .arg("/etc/localtime")
        .status()
        .await?
        .success()
    {
        return Ok(false);
    }
    write_system(Path::new("/etc/timezone"), &format!("{value}\n")).await?;
    Ok(true)
}

fn ssh_home() -> Result<PathBuf> {
    let uid = unsafe { libc::geteuid() }.to_string();
    let user = fs::read_to_string("/etc/passwd")?.lines().find_map(|line| {
        let fields: Vec<_> = line.split(':').collect();
        if fields.get(2) == Some(&uid.as_str()) {
            fields.get(5).map(PathBuf::from)
        } else {
            None
        }
    });
    user.or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .ok_or_else(|| "missing ssh home".into())
}
fn private_dir(path: &Path) -> Result<()> {
    if !path.exists() {
        fs::DirBuilder::new().mode(0o700).create(path)?;
    }
    if !path.symlink_metadata()?.is_dir() {
        return Err("unsafe ssh directory".into());
    }
    Ok(())
}
fn ssh(data: &Path, value: &str) -> Result<()> {
    let dir = data.join("ssh.d");
    private_dir(&dir)?;
    let key = dir.join("~global_global");
    let conf = dir.join("~global_global.config");
    if value.is_empty() {
        for p in [conf, key] {
            match fs::remove_file(p) {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
            }
        }
        return Ok(());
    }
    let home = ssh_home()?.join(".ssh");
    private_dir(&home)?;
    let include = home.join("config");
    if fs::symlink_metadata(&include).is_ok_and(|m| !m.is_file()) {
        return Err("invalid ssh config".into());
    }
    let previous = if include.exists() {
        fs::read_to_string(&include)?
    } else {
        String::new()
    };
    let base = dir.to_str().ok_or("ssh path")?;
    if !dir.is_absolute()
        || base
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '*' | '?' | '%' | '[' | ']' | '#' | '"'))
    {
        return Err("unsupported ssh path".into());
    }
    let header = format!("Include {base}/*.config");
    file(&key, &format!("{value}\n"))?;
    fs::set_permissions(&key, Permissions::from_mode(0o400))?;
    // Leave host verification to the user's existing OpenSSH policy.
    file(
        &conf,
        &format!("Host *\n    IdentityFile {}\n", key.display()),
    )?;
    if !previous.lines().any(|s| s.trim() == header) {
        file(&include, &format!("{header}\n\n{previous}"))?;
    }
    Ok(())
}

// Restore process-local settings only for the live owner, before starting
// the listener, task execution or the subscription workers. Database restore
// may have replaced the config since the container entrypoint ran.
pub(crate) async fn restore_host(database: &Path, started: std::time::Instant) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let data = database
        .parent()
        .and_then(Path::parent)
        .ok_or("missing panel data")?;
    let document = super::config(&crate::open(database)?)?;
    let info = &document["info"];
    if std::env::var("QL_CONTAINER").as_deref() == Ok("true") {
        let saved = info["timezone"].as_str().filter(|s| valid_timezone(s));
        let zone = saved.map(str::to_owned).unwrap_or_else(default_timezone);
        // localtime_r, SQLite, crond and subprocesses must inherit the same
        // zone. Do not mutate environ after Tokio has started other threads.
        if std::env::var("TZ").as_deref() != Ok(zone.as_str()) {
            let err = std::process::Command::new(std::env::current_exe()?)
                .args(std::env::args_os().skip(1))
                .env("TZ", &zone)
                .env(crate::startup::log::TZ_ELAPSED, started.elapsed().as_millis().to_string())
                .exec();
            return Err(err.into());
        }
        if (fs::read_to_string("/etc/timezone")
            .unwrap_or_default()
            .trim()
            != zone
            || fs::canonicalize("/etc/localtime").ok()
                != fs::canonicalize(Path::new("/usr/share/zoneinfo").join(&zone)).ok())
            && !matches!(timezone(&zone).await, Ok(true))
        {
            super::super::system_logs::warn("系统时区文件恢复失败", "Could not restore system time zone files");
        }
    }
    if let Some(key) = info["globalSshKey"].as_str().filter(|s| !s.is_empty())
        && !crate::panel::demo()
        && ssh(data, key).is_err()
    {
        super::super::system_logs::warn("全局 SSH 身份恢复失败", "Could not restore the global SSH identity");
    }
    Ok(())
}

fn repository(value: &str) -> bool {
    matches!(
        value,
        "debian" | "debian-security" | "ubuntu" | "ubuntu-ports" | "armbian" | "alpine"
    )
}
fn mirror_url(url: &str) -> Option<(String, Vec<&str>)> {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return None;
    }
    if url.contains(['#', '?', '@', '\\'])
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let uri = url.parse::<axum::http::Uri>().ok()?;
    let origin = format!("{}://{}", uri.scheme_str()?, uri.authority()?);
    let parts = url
        .split_once("://")?
        .1
        .split('/')
        .skip(1)
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>();
    Some((origin, parts))
}
fn rewrite(content: &str, target: &str) -> Result<String> {
    let (origin, new) = mirror_url(target).ok_or("invalid mirror")?;
    let prefix = &new[..new.iter().position(|s| repository(s)).unwrap_or(new.len())];
    let mut result = String::new();
    for block in content.split_inclusive("\n\n") {
        let signed = block
            .lines()
            .find_map(|l| l.trim().strip_prefix("Signed-By:"));
        for line in block.split_inclusive('\n') {
            let trimmed = line.trim_start();
            let legacy = trimmed.starts_with("deb ") || trimmed.starts_with("deb-src ");
            let key = if legacy {
                line.split_once("signed-by=")
                    .and_then(|(_, s)| s.split([']', ' ', '\t']).next())
            } else {
                signed
            };
            if !(legacy
                || trimmed.starts_with("URIs:")
                || trimmed.starts_with("http://")
                || trimmed.starts_with("https://"))
                || key.is_some_and(|s| {
                    !s.split([',', ' ', '\t', '\r', '\n'])
                        .filter(|k| !k.is_empty())
                        .all(|k| {
                            let Some((_, name)) = k.rsplit_once('/') else {
                                return false;
                            };
                            let Some((d, suffix)) = name.split_once("-archive-keyring.") else {
                                return false;
                            };
                            matches!(d, "debian" | "ubuntu" | "armbian")
                                && matches!(suffix, "asc" | "gpg" | "pgp")
                        })
                })
            {
                result.push_str(line);
                continue;
            }
            let (source, comment) = line.split_at(line.find('#').unwrap_or(line.len()));
            for chunk in source.split_inclusive(char::is_whitespace) {
                let url = chunk.trim_end();
                if let Some((_, old)) = mirror_url(url)
                    && let Some(i) = old.iter().position(|s| repository(s))
                    && (key.is_some()
                        || old[i] == "alpine"
                        || old[..i].iter().all(|s| matches!(*s, "mirror" | "mirrors")))
                {
                    let mut j = i + 1;
                    while j < old.len() && old[j] == old[i] {
                        j += 1;
                    }
                    let mut parts = prefix.to_vec();
                    parts.push(old[i]);
                    parts.extend_from_slice(&old[j..]);
                    result.push_str(&format!(
                        "{origin}/{}{}",
                        parts.join("/"),
                        &chunk[url.len()..]
                    ));
                } else {
                    result.push_str(chunk)
                }
            }
            result.push_str(comment);
        }
    }
    Ok(result)
}
// Rebuild package-manager state from the volume before the first dependency
// probe. Never run a shell or log stored mirror credentials. A slow APT index
// refresh must not hold a SQLite transaction or block the scheduler.
pub(in crate::panel::operations) async fn restore_sources(database: PathBuf, needs_linux: bool) {
    let _guard = SETTINGS.lock().await;
    let config = match crate::open(&database)
        .map_err(|_| ())
        .and_then(|db| super::config(&db).map_err(|_| ()))
    {
        Ok(value) => value,
        Err(()) => {
            eprintln!("Could not read package source settings");
            return;
        }
    };
    let info = &config["info"];
    let mirror = |name: &str| info[name].as_str().filter(|s| !s.is_empty());
    if let Some(text) = mirror("pythonMirror") {
        let mut pip = Command::new("pip3");
        pip.args(["config", "set", "global.index-url", text]);
        restore_command(pip, "Python", 10).await;
    }
    if let Some(text) = mirror("nodeMirror") {
        let mut node = pnpm();
        node.args(["config", "set", "registry", text]);
        restore_command(node, "Node", 10).await;
    }
    let refresh = if let Some(text) = mirror("linuxMirror") {
        match linux(text).await {
            Ok(cmd) => Some(cmd),
            Err(_) => {
                eprintln!("Could not restore Linux package sources");
                None
            }
        }
    } else if needs_linux
        && Path::new("/etc/apt").is_dir()
        && !fs::read_dir("/var/lib/apt/lists").is_ok_and(|mut files| {
            files.any(|f| f.is_ok_and(|f| f.file_name().to_string_lossy().contains("_Packages")))
        })
    {
        Some(linux_index(false))
    } else {
        None
    };
    if let Some(cmd) = refresh {
        restore_command(cmd, "Linux", 90).await;
    }
}

async fn restore_command(mut cmd: Command, source: &str, seconds: u64) {
    let status = cmd
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if !matches!(tokio::time::timeout(std::time::Duration::from_secs(seconds), status).await, Ok(Ok(s)) if s.success())
    {
        eprintln!("Could not restore {source} package source");
    }
}

async fn linux(mirror: &str) -> Result<Command> {
    let os = fs::read_to_string("/etc/os-release")?;
    let field = |key: &str| {
        os.lines()
            .find_map(|s| s.strip_prefix(key))
            .unwrap_or("")
            .trim_matches('"')
    };
    let distro = field("ID=");
    let default = match distro {
        "alpine" => "http://dl-cdn.alpinelinux.org/alpine",
        "ubuntu" => "http://archive.ubuntu.com/ubuntu",
        "debian" => "http://deb.debian.org/debian",
        _ => return Err("unsupported distribution".into()),
    };
    let alpine = distro == "alpine";
    let mut path = if alpine {
        PathBuf::from("/etc/apk/repositories")
    } else {
        PathBuf::from(format!("/etc/apt/sources.list.d/{distro}.sources"))
    };
    if !alpine && !path.exists() && Path::new("/etc/apt/sources.list").exists() {
        path = "/etc/apt/sources.list".into();
    }
    let text = fs::read_to_string(&path)?;
    if text.trim().is_empty() {
        return Err("no source entries".into());
    }
    let next = rewrite(&text, if mirror.is_empty() { default } else { mirror })?;
    write_system(&path, &next).await?;
    Ok(linux_index(alpine))
}

fn linux_index(alpine: bool) -> Command {
    let mut cmd = if alpine {
        Command::new("apk")
    } else {
        tool("apt-get")
    };
    cmd.arg("update");
    if !alpine {
        // Use the signed, compressed package lists without fetching translations.
        // In particular do not turn a partial refresh into a successful mirror switch.
        cmd.args([
            "--error-on=any",
            "-o",
            "Acquire::Languages=none",
            "-o",
            "Acquire::Retries=2",
            "-o",
            "Acquire::CompressionTypes::Order::=xz",
        ]);
    }
    cmd
}
fn publish(node: bool, text: &str, finished: bool) {
    let name = if node {
        "updateNodeMirror"
    } else {
        "updateLinuxMirror"
    };
    let mut event = json!({"type":name,"message":text});
    if finished {
        event["status"] = json!("completed");
    }
    if let Some(hub) = EVENTS.get() {
        hub.publish(&event);
    }
}
async fn output(mut child: tokio::process::Child, node: bool) -> bool {
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let (mut left, mut right) = (true, true);
    let mut stdout = [0; 8192];
    let mut stderr = [0; 8192];
    while left || right {
        tokio::select! {
            r=out.read(&mut stdout),if left=>match r{Ok(n) if n>0=>publish(node,&String::from_utf8_lossy(&stdout[..n]),false),_=>left=false},
            r=err.read(&mut stderr),if right=>match r{Ok(n) if n>0=>publish(node,&String::from_utf8_lossy(&stderr[..n]),false),_=>right=false},
        }
    }
    child.wait().await.is_ok_and(|s| s.success())
}
fn pnpm() -> Command {
    let mut c = Command::new("pnpm");
    if let Some(home) = std::env::var_os("HOME") {
        c.current_dir(home);
    }
    c
}
async fn mirror(
    admin: &Admin,
    node: bool,
    text: &str,
    value: Value,
    guard: tokio::sync::MutexGuard<'static, ()>,
) -> Result<Response> {
    let mut reinstall = false;
    let mut cmd = if node {
        if admin.save("nodeMirror", value.clone()).await?.is_none() {
            return Ok(denied());
        }
        reinstall = crate::open(&admin.database)?.query_row(
            "SELECT EXISTS(SELECT 1 FROM Dependences WHERE status=1 AND type=0)",
            [],
            |r| r.get::<_, bool>(0),
        )?;
        let mut cmd = pnpm();
        if text.is_empty() {
            cmd.args(["config", "delete", "registry"]);
        } else {
            cmd.args(["config", "set", "registry", text]);
        }
        cmd
    } else {
        if !text.is_empty() && mirror_url(text).is_none() {
            return Ok(bad());
        }
        linux(text).await?
    };
    let child = cmd
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let pid = child.id().ok_or("missing pid")?;
    let admin = admin.clone();
    tokio::spawn(async move {
        let _guard = guard;
        if output(child, node).await {
            if node && reinstall {
                if let Ok(c) = pnpm()
                    .args(["i", "-g"])
                    .kill_on_drop(true)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                {
                    output(c, true).await;
                }
            } else if !node {
                let _ = admin.save("linuxMirror", value).await;
            }
        }
        publish(
            node,
            if node {
                "update node mirror end"
            } else {
                "update linux mirror end"
            },
            true,
        );
    });
    Ok(Response::builder()
        .header("content-type", "application/octet-stream")
        .header("ql-task-pid", pid)
        .body(axum::body::Body::empty())?)
}
pub(super) async fn set(admin: &Admin, route: &str, body: &Value) -> Result<Response> {
    let key = match route {
        "timezone" => "timezone",
        "log-remove-frequency" => "logRemoveFrequency",
        "global-ssh-key" => "globalSshKey",
        "python-mirror" => "pythonMirror",
        "linux-mirror" => "linuxMirror",
        "node-mirror" => "nodeMirror",
        _ => return Ok(bad()),
    };
    if body.as_object().unwrap().keys().any(|k| k != key) {
        return Ok(bad());
    }
    let mut value = body[key].clone();
    let guard = SETTINGS.lock().await;
    if !admin.valid().await? {
        return Ok(denied());
    }
    if key == "logRemoveFrequency" {
        if let Some(s) = value.as_str() {
            value = match s.parse::<f64>() {
                Ok(v) if v.is_finite() => json!(v),
                _ => return Ok(bad()),
            };
        }
        if !value.is_null() && !value.is_number() {
            return Ok(bad());
        }
        if admin.save(key, value.clone()).await?.is_none() {
            return Ok(denied());
        }
        schedule(value.clone());
        return Ok(reply(success(json!({(key):value}))));
    }
    let Some(text) = value.as_str().or(value.is_null().then_some("")) else {
        return Ok(bad());
    };
    if text.contains('\0') || (key.ends_with("Mirror") && text.contains(['\r', '\n'])) {
        return Ok(bad());
    }
    match key {
        "timezone" => {
            let tz = if text.is_empty() {
                "Asia/Shanghai"
            } else {
                text
            };
            if !timezone(tz).await? {
                return Ok(fail(admin.en, "设置时区失败", "Failed to set timezone"));
            }
            value = json!(tz);
        }
        "pythonMirror" => {
            let mut cmd = Command::new(if text.is_empty() { "pip" } else { "pip3" });
            if text.is_empty() {
                cmd.args(["config", "unset", "global.index-url"]);
            } else {
                cmd.args(["config", "set", "global.index-url", text]);
            }
            if !cmd.kill_on_drop(true).output().await?.status.success() && !text.is_empty() {
                return Ok(fail(admin.en, "设置失败", "Failed to update mirror"));
            }
        }
        "nodeMirror" | "linuxMirror" => {
            return mirror(admin, key == "nodeMirror", text, value.clone(), guard).await;
        }
        "globalSshKey" => ssh(&admin.data, text)?,
        _ => return Ok(bad()),
    }
    let Some(saved) = admin.save(key, value.clone()).await? else {
        return Ok(denied());
    };
    super::super::system_logs::info("已保存面板设置", "Panel setting saved");
    Ok(reply(success(if key == "globalSshKey" {
        saved
    } else if key == "timezone" {
        json!({"timezone":value,"restartRequired":value.as_str()!=Some(default_timezone().as_str())})
    } else {
        json!({(key):value})
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_boundaries() {
        let input = "URIs: http://deb.debian.org/debian/debian\nSigned-By: /usr/share/keyrings/debian-archive-keyring.gpg\n\ndeb https://third.example/linux/debian stable main # https://deb.example/debian\n";
        let changed = rewrite(input, "https://local.example/mirror/debian").unwrap();
        assert_eq!(
            changed,
            input.replace(
                "http://deb.debian.org/debian/debian",
                "https://local.example/mirror/debian"
            )
        );
        let trixie = "URIs: http://deb.debian.org/debian-security\nSigned-By: /usr/share/keyrings/debian-archive-keyring.pgp\n";
        assert_eq!(
            rewrite(trixie, "http://127.0.0.1:18765").unwrap(),
            trixie.replace("deb.debian.org", "127.0.0.1:18765")
        );
        let other = trixie.replace("debian-archive", "other-archive");
        assert_eq!(rewrite(&other, "https://mirror.test").unwrap(), other);
        assert!(mirror_url("https://user@host/debian").is_none());
        assert!(mirror_url("https://host/debian#ignore").is_none());
    }
}
