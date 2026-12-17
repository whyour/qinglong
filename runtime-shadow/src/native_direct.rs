//! Fast path for the scheduler's pre-bound 'task' envelope. Accept a small
//! language of argv literals, never split or interpret arbitrary shell syntax.
#[path = "native_task_env.rs"]
mod stock;
pub(crate) use stock::{STAMP, bundle};

use super::now;
use std::{
    env,
    ffi::OsStr,
    fs::{self, File},
    io::{self, Write},
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

const SCRIPTS: &str = "/ql/data/scripts";

struct Invocation<'a> {
    log: &'a str,
    env: Vec<(&'a str, &'a str)>,
    program: &'a str,
    args: Vec<&'a str>,
}

fn literal(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-/".contains(&b))
}
fn relative(s: &str) -> bool {
    literal(s) && !s.split('/').any(|p| matches!(p, "" | "." | ".."))
}
fn script(s: &str) -> bool {
    matches!(
        s.rsplit_once('.'),
        Some((_, "sh" | "js" | "mjs" | "py" | "pyc" | "ts"))
    )
}

fn parse(text: &str, manual: bool) -> Option<Invocation<'_>> {
    let (log, rest) = text.strip_prefix("real_log_path='")?.split_once("' ")?;
    if !relative(log) || !log.ends_with(".log") {
        return None;
    }
    let (prefix, body) = rest.split_once("task ")?;
    let mut fields = prefix
        .split_ascii_whitespace()
        .map(|s| s.split_once('='))
        .collect::<Option<Vec<_>>>()?;
    let mut items = fields.iter().copied().peekable();
    if manual && items.next()? != ("no_delay", "true") {
        return None;
    }
    if let Some((_, rev)) = items.next_if(|(k, _)| *k == "QL_CRON_REVISION") {
        rev.parse::<u64>().ok()?;
    }
    if items.next()? != ("real_time", if manual { "true" } else { "false" })
        || items.next()? != ("no_tee", "true")
    {
        return None;
    }
    let ("ID", id) = items.next()? else {
        return None;
    };
    if id.parse::<u64>().ok()? == 0 {
        return None;
    }
    match items.next() {
        Some(("log_name", name)) if relative(name) && log.rsplit_once('/')?.0 == name => {}
        None if manual => {}
        _ => return None,
    }
    if items.next().is_some()
        || !prefix.ends_with(' ')
        || !prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./-= ".contains(&b))
    {
        return None;
    }
    fields.push(("real_log_path", log));
    let mut words = body.split(' ').filter(|s| !s.is_empty());
    let program = words.next()?;
    // Exclude shell builtins, task functions, implicit script interpreters and
    // special task options. None of these commands source the user's script.
    let args: Vec<_> = words.collect();
    if !args
        .iter()
        .all(|a| literal(a) && !matches!(*a, "--" | "now" | "desi" | "conc" | "-c"))
    {
        return None;
    }
    match program {
        "bash" | "sh" | "python" | "python3" | "node" => {
            if args.first()?.starts_with('-') || !script(args[0]) {
                return None;
            }
        }
        "sleep" | "cat" | "date" | "uname" | "id" | "whoami" | "hostname" | "uptime" | "ls"
        | "df" | "du" | "free" | "stat" | "wc" | "head" | "tail" | "sort" | "uniq" | "touch"
        | "mkdir" | "printenv" | "env" | "curl" | "wget" | "git" | "tar" | "gzip" | "rsync"
        | "cp" | "mv" | "find" | "grep" | "sed" | "awk" => {}
        _ => return None,
    }
    Some(Invocation {
        log,
        env: fields,
        program,
        args,
    })
}

impl Invocation<'_> {
    fn command(&self) -> Option<Command> {
        let path = stock::executable(self.program)?;
        let mut cmd = Command::new(&path);
        cmd.arg0(self.program)
            .env("_", &path)
            .envs(self.env.iter().copied());
        // otask.sh run_else changes directory for the first script operand
        // and replaces every equal operand. Preserve both logical directories.
        let mut cwd = PathBuf::from(SCRIPTS);
        let mut old = "/ql";
        let mut args = self.args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        if let Some(file) = self.args.iter().find(|a| script(a))
            && let Some((dir, name)) = file.rsplit_once('/')
        {
            if dir.is_empty() || dir.starts_with('-') || dir.starts_with("//") {
                return None;
            }
            if dir != "." {
                let clean = dir.strip_prefix("./").unwrap_or(dir);
                if !relative(clean.trim_start_matches('/')) {
                    return None;
                }
                cwd.push(clean);
            }
            old = SCRIPTS;
            for arg in &mut args {
                if arg.as_str() == *file {
                    *arg = format!("./{name}")
                }
            }
        }
        if cwd.canonicalize().ok()? != cwd {
            return None;
        }
        cmd.current_dir(&cwd).env("PWD", &cwd).env("OLDPWD", old);
        if matches!(self.program, "python3" | "node") {
            let file = cwd.join(args.first()?);
            if file.is_file() {
                let id = env::var("QL_TRIGGER_ID").ok()?;
                cmd.env("QL_SCRIPT_START_FILE", format!("/ql/.tmp/cron-start-{id}"))
                    .env("QL_SCRIPT_ENTRY", file.canonicalize().ok()?);
            }
        }
        cmd.args(args).stdin(Stdio::null());
        Some(cmd)
    }
}

fn local(seconds: i64) -> String {
    let value = seconds as libc::time_t;
    // SAFETY: localtime_r initializes 'tm' on success and retains no pointers.
    let mut tm = std::mem::MaybeUninit::uninit();
    let t = unsafe {
        if libc::localtime_r(&value, tm.as_mut_ptr()).is_null() {
            return String::new();
        }
        tm.assume_init()
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        t.tm_year + 1900,
        t.tm_mon + 1,
        t.tm_mday,
        t.tm_hour,
        t.tm_min,
        t.tm_sec
    )
}

pub(super) struct Session {
    start: i64,
    en: bool,
    scheduled: Option<File>,
}

impl Session {
    fn line(&mut self, s: &str) {
        match &mut self.scheduled {
            Some(file) => {
                let _ = writeln!(file, "{s}");
            }
            None => {
                let _ = writeln!(io::stderr(), "{s}");
            }
        }
    }
    fn header(&mut self) {
        let title = if self.en { "Starting" } else { "开始执行" };
        self.line(&format!("## {title}... {}\n", local(self.start)));
    }
    pub(super) fn finish(mut self, code: i32, signal: Option<i32>, finished: i64) {
        // Match Bash's foreground termination diagnostic for ordinary kills.
        match signal {
            Some(libc::SIGTERM) => self.line("Terminated"),
            Some(libc::SIGKILL) => self.line("Killed"),
            Some(libc::SIGHUP) => self.line("Hangup"),
            _ => {}
        }
        let end = finished / 1000;
        let elapsed = match end - self.start {
            0 => 1,
            n => n,
        };
        let title = match (self.en, code) {
            (true, 0) => "Completed ✅".to_owned(),
            (true, _) => format!("Failed ❌(exit code {code})"),
            (false, 0) => "完成 ✅".to_owned(),
            (false, _) => format!("失败 ❌(退出码 {code})"),
        };
        let duration = if self.en {
            format!("took {elapsed} seconds")
        } else {
            format!("耗时 {elapsed} 秒")
        };
        self.line(&format!(
            "\n## {title}... {}  {duration}　　　　　",
            local(end)
        ));
    }
}

pub(super) fn launch(
    text: &OsStr,
    shared: bool,
) -> Option<(Child, Option<io::PipeReader>, Session)> {
    if env::var("QL_SUPERVISOR_LOG_BOUND").as_deref() != Ok("1")
        || env::var("QL_SUPERVISOR_RECEIPT").as_deref() != Ok("1")
        || env::var_os(STAMP).is_none()
    {
        return None;
    }
    let task = parse(text.to_str()?, shared)?;
    let mut cmd = task.command()?;
    let en = stock::prepare(&mut cmd)?;
    let mut session = Session {
        start: now() / 1000,
        en,
        scheduled: None,
    };
    if shared {
        let (input, output) = io::pipe().ok()?;
        cmd.stdout(output.try_clone().ok()?).stderr(output);
        let child = cmd.spawn().ok()?;
        // The pipe cannot be drained until the header is committed.
        session.header();
        return Some((child, Some(input), session));
    }
    // Scheduled wrappers redirect to a regular file. Open relative to a
    // pinned directory and never replace or truncate an existing run.
    let (folder, name) = task.log.rsplit_once('/')?;
    let root = Path::new("/ql/data/log");
    crate::panel::files::mkdir(root, Path::new(folder)).ok()?;
    let dir = crate::panel::scripts::Directory::open(root, Path::new(folder)).ok()?;
    let file = fs::OpenOptions::new()
        .create_new(true)
        .append(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.path().join(name))
        .ok()?;
    cmd.stdout(file.try_clone().ok()?)
        .stderr(file.try_clone().ok()?);
    session.scheduled = Some(file);
    session.header();
    let child = match cmd.spawn() {
        Ok(child) => child,
        Err(_) => {
            // No user code ran. Undo our own header before the original
            // wrapper appends to this newly created log.
            let _ = session.scheduled.as_ref()?.set_len(0);
            return None;
        }
    };
    Some((child, None, session))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_prebound_simple_commands() {
        let manual = "real_log_path='job/1.log' no_delay=true QL_CRON_REVISION=4 real_time=true no_tee=true ID=8 ";
        let scheduled = "real_log_path='job/1.log' real_time=false no_tee=true ID=8 log_name=job ";
        let job = format!("{manual}task bash /bench/work.sh 1");
        let run = parse(&job, true).unwrap();
        assert_eq!(run.args, ["/bench/work.sh", "1"]);
        assert!(parse(&job, false).is_none());
        assert!(parse(&format!("{scheduled}task sleep 3"), false).is_some());
        for body in [
            "task test.sh",
            "task task.js",
            "task foo.py now",
            "task -m 1 sleep 3",
            "task echo hi",
            "task bash -c id",
            "task bash test.sh -- x",
            "task sleep 1 | cat",
            "task cat ~/x",
            "task ls *",
            "task cat 'foo'",
            "task sleep $x",
            "task id\nid",
            "task id >tmp",
            "task_before='hi' task id",
            "work_dir='dir' task id",
            "ql check",
        ] {
            assert!(parse(&format!("{manual}{body}"), true).is_none(), "{body}");
        }
        for bad in ["../a", "a/./b", "a//b", "/dev/null", "a$", ""] {
            assert!(parse(&format!("{scheduled}task id").replace("job", bad), false).is_none());
        }
    }
}
