//! Stream the panel task wrapper without passing the supplied text to a shell.
use super::{Admin, Result, bad, denied, fail, reply};
use crate::panel::{files, scripts::Directory};
use axum::response::Response;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use std::{io, os::unix::fs::OpenOptionsExt, process::Stdio, sync::Arc};
use tokio::process::Command;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{Semaphore, mpsc, watch},
};
struct Job {
    args: Vec<String>,
    stop: watch::Sender<bool>,
}
static JOBS: Mutex<Option<HashMap<u32, Job>>> = Mutex::new(None);
static LIMIT: OnceLock<Arc<Semaphore>> = OnceLock::new();

fn arguments(text: &str) -> Option<Vec<String>> {
    let mut args = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut active = false;
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if matches!(ch, '\0' | '\r' | '\n') {
            return None;
        }
        if Some(ch) == quote {
            quote = None;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            word.push(chars.next()?);
        } else if quote.is_none() && matches!(ch, '\'' | '"') {
            quote = Some(ch)
        } else if quote.is_none() && ch.is_whitespace() {
            if active {
                args.push(std::mem::take(&mut word));
                active = false;
            }
            continue;
        } else if quote.is_none() && ";&|<>()".contains(ch) {
            return None;
        } else {
            word.push(ch)
        }
        active = true;
    }
    if quote.is_some() {
        return None;
    }
    if active {
        args.push(word)
    }
    if args.first().is_some_and(|w| w == "task") {
        args.remove(0);
    }
    (!args.is_empty() && !args[0].is_empty()).then_some(args)
}
fn open_log(a: &Admin, text: &str) -> Result<(String, fs::File)> {
    let cron = fs::read_to_string(a.data.join("config/crontab.list")).unwrap_or_default();
    let id = cron
        .lines()
        .find_map(|line| {
            let (_, tail) = line.split_once("ID=")?;
            let (id, rest) = tail.split_once(char::is_whitespace)?;
            rest.contains(text).then_some(id.parse::<i64>().ok()?)
        })
        .unwrap_or(0);
    let folder = crate::panel::native::system_log_folder(text, id);
    let root = a.data.join("log");
    files::mkdir(&root, Path::new(&folder))?;
    let dir = Directory::open(&root, Path::new(&folder))?;
    let db = crate::open(&a.database)?;
    let name: String = db.query_row(
        "SELECT strftime('%Y-%m-%d-%H-%M-%f','now','localtime')",
        [],
        |r| r.get(0),
    )?;
    let filename = format!("{}.log", name.replace('.', "-"));
    let file = fs::OpenOptions::new()
        .create_new(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.path().join(&filename))?;
    Ok((format!("{folder}/{filename}"), file))
}
struct Owner(u32);
impl Drop for Owner {
    fn drop(&mut self) {
        if let Some(map) = JOBS.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            map.remove(&self.0);
        }
    }
}
pub(super) async fn run(admin: &Admin, body: &Value) -> Result<Response> {
    let Some(text) = body["command"]
        .as_str()
        .filter(|_| body.as_object().unwrap().len() == 1)
    else {
        return Ok(bad());
    };
    let Some(args) = arguments(text) else {
        return Ok(bad());
    };
    let permit = LIMIT
        .get_or_init(|| {
            Arc::new(Semaphore::new(
                unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }.max(4) as usize,
            ))
        })
        .clone()
        .acquire_owned()
        .await?;
    if !admin.valid().await? {
        return Ok(denied());
    }
    let (path, file) = open_log(admin, text)?;
    let mut child = Command::new("task")
        .args(&args)
        .env("real_log_path", &path)
        .env("real_time", "true")
        .process_group(0)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let pid = child.id().ok_or("missing process")?;
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let (stop, mut cancel) = watch::channel(false);
    JOBS.lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(pid, Job { args, stop });
    let (tx, rx) = mpsc::channel::<Vec<u8>>(16);
    tokio::spawn(async move {
        let _permit = permit;
        let _owner = Owner(pid);
        let mut output = tokio::fs::File::from_std(file);
        let mut out = [0; 8192];
        let mut err = [0; 8192];
        let (mut left, mut right) = (true, true);
        let mut streaming = true;
        let mut stopped = false;
        while left || right {
            let bytes = tokio::select! {
                _=cancel.changed(),if !stopped=>{
                    // This child handle has not been reaped. A recycled PID is never signalled.
                    unsafe{libc::kill(-(pid as i32),libc::SIGKILL);}
                    stopped=true;
                    continue;
                }
                res=stdout.read(&mut out),if left=>match res{Ok(n) if n>0=>&out[..n],_=>{left=false;continue}},
                res=stderr.read(&mut err),if right=>match res{Ok(n) if n>0=>&err[..n],_=>{right=false;continue}},
            };
            let _ = output.write_all(bytes).await;
            if streaming {
                streaming = matches!(
                    tokio::time::timeout(Duration::from_secs(1), tx.send(bytes.to_vec())).await,
                    Ok(Ok(()))
                );
            }
        }
        if !stopped {
            tokio::select! {
                biased;
                _=cancel.changed()=>{unsafe{libc::kill(-(pid as i32),libc::SIGKILL);}}
                _=child.wait()=>{}
            }
        }
        let _ = child.wait().await;
        let _ = output.flush().await;
    });
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|chunk| (Ok::<_, io::Error>(chunk), rx))
    });
    Ok(Response::builder()
        .header("content-type", "application/octet-stream")
        .header("ql-task-pid", pid)
        .header(
            "ql-task-log",
            percent_encoding::utf8_percent_encode(&path, percent_encoding::CONTROLS).to_string(),
        )
        .body(axum::body::Body::from_stream(stream))?)
}
pub(super) async fn stop(admin: &Admin, body: &Value) -> Result<Response> {
    if body
        .as_object()
        .unwrap()
        .keys()
        .any(|k| !matches!(k.as_str(), "command" | "pid"))
    {
        return Ok(bad());
    }
    let pid = body
        .get("pid")
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n > 1);
    let args = body
        .get("command")
        .and_then(Value::as_str)
        .and_then(arguments);
    if (body.get("pid").is_some() && pid.is_none())
        || (body.get("command").is_some() && args.is_none())
    {
        return Ok(bad());
    }
    if pid.is_none() && args.is_none() {
        return Ok(fail(admin.en, "参数错误", "Invalid parameter"));
    }
    let notified = JOBS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|map| {
            map.iter()
                .find(|(key, job)| {
                    pid.is_none_or(|v| v == **key) && args.as_ref().is_none_or(|a| *a == job.args)
                })
                .map(|(_, j)| j.stop.send(true).is_ok())
        })
        .unwrap_or(false);
    Ok(if notified {
        reply(json!({"code":200}))
    } else {
        fail(admin.en, "任务未找到", "Task not found")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn task_argv() {
        assert_eq!(
            arguments("task 'abc def.py' \"\" a\\ b").unwrap(),
            ["abc def.py", "", "a b"]
        );
        assert!(arguments("task").is_none());
        assert!(arguments("task one | two").is_none());
        assert!(arguments("'bad").is_none());
    }
}
