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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    External,
    Normal,
    Positional,
}

struct Invocation<'a> {
    log: &'a str,
    env: Vec<(&'a str, &'a str)>,
    work_dir: Option<&'a str>,
    program: String,
    mode: Mode,
    args: Vec<String>,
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

// Only concatenate literal fragments within one word. In particular, never
// run a partial parse, do field splitting or evaluate an expansion in Rust.
fn words(input: &str) -> Option<Vec<String>> {
    if input.chars().any(char::is_control) {
        return None;
    }
    let mut chars = input.chars().peekable();
    let mut out = Vec::new();
    while chars.peek().is_some() {
        if chars.next_if_eq(&' ').is_some() {
            continue;
        }
        let mut word = String::new();
        while let Some(c) = chars.next() {
            match c {
                ' ' => break,
                '\'' | '"' => loop {
                    let part = chars.next()?;
                    if part == c {
                        break;
                    }
                    if c == '"' && matches!(part, '$' | '\\' | '\x60') {
                        return None;
                    }
                    word.push(part);
                },
                '\\' => word.push(chars.next_if(|c| matches!(c, ' ' | '\\' | '\'' | '"'))?),
                c if c.is_alphanumeric() || "_./-+:@,%=".contains(c) => word.push(c),
                _ => return None,
            }
        }
        out.push(word);
    }
    Some(out)
}

fn parse(text: &str, manual: bool) -> Option<Invocation<'_>> {
    let (log, rest) = text.strip_prefix("real_log_path='")?.split_once("' ")?;
    if !relative(log) || !log.ends_with(".log") {
        return None;
    }
    let (prefix, body) = rest.split_once("task ")?;
    let (prefix, work_dir) = match prefix.rsplit_once("work_dir=") {
        Some((before, quoted)) => {
            let dir = quoted.strip_prefix('\'')?.strip_suffix("' ")?;
            if !relative(dir.strip_prefix('/').unwrap_or(dir)) {
                return None;
            }
            (before, Some(dir))
        }
        None => (prefix, None),
    };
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
    if let Some(dir) = work_dir {
        fields.push(("work_dir", dir));
    }
    let (program, args, mode) = operands(body)?;
    Some(Invocation {
        log,
        env: fields,
        work_dir,
        program,
        args,
        mode,
    })
}

// Scheduled commands with quoting must pass exactly the same grammar as a
// manual launch before the scheduler may assign a log on their behalf.
pub(crate) fn literal_task(command: &str) -> bool {
    operands(command.strip_prefix("task ").unwrap_or(command)).is_some()
}

fn operands(body: &str) -> Option<(String, Vec<String>, Mode)> {
    let mut argv = words(body)?.into_iter();
    let program = argv.next()?;
    let mut args: Vec<_> = argv.collect();
    let interpreter = match program.rsplit_once('.') {
        Some((_, "js" | "mjs")) => Some("node"),
        Some((_, "py" | "pyc")) => Some("python3"),
        _ => None,
    };
    if let Some(interpreter) = interpreter {
        if program.starts_with('-') {
            return None;
        }
        // task.sh separates script parameters at the first "--". run_normal
        // consumes "now"; run_else receives the original positional arguments.
        let (skip, mode) = match args.first().map(String::as_str) {
            None => (0, Mode::Normal),
            Some("--") => (1, Mode::Normal),
            Some("now") if args.len() == 1 => (1, Mode::Normal),
            Some("now") if args.get(1).is_some_and(|a| a == "--") => (2, Mode::Normal),
            Some("conc" | "desi" | "now") => return None,
            _ if args.iter().any(|s| s == "--") => return None,
            _ => (0, Mode::Positional),
        };
        args.splice(..skip, [program]);
        return Some((interpreter.to_owned(), args, mode));
    }
    if args
        .iter()
        .any(|a| matches!(a.as_str(), "--" | "now" | "desi" | "conc" | "-c"))
    {
        return None;
    }
    match program.as_str() {
        "bash" | "sh" | "python" | "python3" | "node" => {
            let first = match (program.as_str(), args.first()?.as_str()) {
                ("python" | "python3", "-u" | "-B") => args.get(1)?,
                (_, file) => file,
            };
            if first.starts_with('-') || !script(first) {
                return None;
            }
        }
        "sleep" | "cat" | "date" | "uname" | "id" | "whoami" | "hostname" | "uptime" | "ls"
        | "df" | "du" | "free" | "stat" | "wc" | "head" | "tail" | "sort" | "uniq" | "touch"
        | "mkdir" | "printenv" | "env" | "curl" | "wget" | "git" | "tar" | "gzip" | "rsync"
        | "cp" | "mv" | "find" | "grep" | "sed" | "awk" | "cut" | "diff" | "tr" | "tee"
        | "realpath" | "basename" | "dirname" | "sha256sum" | "sha512sum" | "md5sum" | "jq"
        | "xargs" | "which" | "unzip" | "zip" | "nproc" | "timeout" => {}
        _ => return None,
    }
    Some((program, args, Mode::External))
}

impl Invocation<'_> {
    fn command(&self) -> Option<Command> {
        // run_else clears generated names before starting an implicit script.
        // Retain the wrapper when that could change the inherited environment.
        if self.mode == Mode::Positional {
            match fs::symlink_metadata("/ql/shell/preload/env.sh") {
                Ok(meta) if meta.is_file() && meta.len() == 0 => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                _ => return None,
            }
        }
        let path = stock::executable(&self.program)?;
        let mut cmd = Command::new(&path);
        cmd.arg0(&self.program)
            .env("_", &path)
            .envs(self.env.iter().copied());
        // otask.sh run_else changes directory for the first script operand
        // and replaces every equal operand. Preserve both logical directories.
        let mut cwd = PathBuf::from(SCRIPTS);
        let mut old = "/ql";
        let mut args = self.args.clone();
        if let Some(dir) = self.work_dir {
            cwd.push(dir);
        }
        if let Some(file) = self.args.iter().find(|a| script(a))
            && let Some((dir, name)) = file.rsplit_once('/')
        {
            if self.work_dir.is_none() {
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
            }
            match self.mode {
                Mode::Normal if name.starts_with('-') => return None,
                Mode::Normal => args[0] = name.to_owned(),
                Mode::Positional => args[0] = format!("./{name}"),
                Mode::External => {
                    for arg in &mut args {
                        if arg == file {
                            *arg = format!("./{name}")
                        }
                    }
                }
            }
        }
        if cwd.canonicalize().ok()? != cwd {
            return None;
        }
        cmd.current_dir(&cwd).env("PWD", &cwd).env("OLDPWD", old);
        if matches!(self.program.as_str(), "python3" | "node") {
            let file = cwd.join(args.first()?);
            if self.mode != Mode::External && !file.is_file() {
                return None;
            }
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
    let en = stock::prepare(
        &mut cmd,
        (task.mode != Mode::External).then_some(task.program.as_str()),
    )?;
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
    fn literal_arguments_and_automatic_interpreters() {
        let manual =
            "real_log_path='job/1.log' no_delay=true real_time=true no_tee=true ID=8 task ";
        let text = format!("{manual}nested/测试.py -- 'a b' 'literal $x' \"\" nested/测试.py");
        let job = parse(&text, true).unwrap();
        assert_eq!(job.mode, Mode::Normal);
        assert_eq!(job.program, "python3");
        assert_eq!(
            job.args,
            ["nested/测试.py", "a b", "literal $x", "", "nested/测试.py"]
        );
        for body in [
            "foo.js",
            "nested/a.mjs -- --flag",
            "foo.pyc",
            "cat 'a b'",
            "bash \"a b.sh\" 1",
            "python3 -u foo.py",
            "sha256sum data",
        ] {
            assert!(parse(&format!("{manual}{body}"), true).is_some(), "{body}");
        }
    }

    #[test]
    fn script_modes_and_literal_fragments() {
        let job = parse(r#"real_log_path='job/1.log' no_delay=true real_time=true no_tee=true ID=8 work_dir='folder' task nested/test.py now -- --key="two words" a'b' c\ d '' 'x$y' "z"end"#, true).unwrap();
        assert_eq!(job.work_dir, Some("folder"));
        assert_eq!(job.mode, Mode::Normal);
        assert_eq!(
            job.args,
            [
                "nested/test.py",
                "--key=two words",
                "ab",
                "c d",
                "",
                "x$y",
                "zend"
            ]
        );
        let (program, args, mode) =
            operands("nested/test.js --input='a b' nested/test.js").unwrap();
        assert_eq!(mode, Mode::Positional);
        assert_eq!(program, "node");
        assert_eq!(args, ["nested/test.js", "--input=a b", "nested/test.js"]);
    }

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
            "task task.ts",
            "task foo.js conc KEY",
            "task foo.py desi KEY",
            "task foo.py now unexpected",
            "task -m 1 sleep 3",
            "task echo hi",
            "task bash -c id",
            "task bash test.sh -- x",
            "task sleep 1 | cat",
            "task cat ~/x",
            "task ls *",
            "task cat 'foo'bar$x",
            "task cat a*'b'",
            "task cat dir/../$x",
            "task cat ~root/foo",
            "task cat --name=\"$(id)\"",
            "task cat --name={a,b}",
            "task foo.py a -- b",
            "task cat a\\",
            "task cat 'unterminated",
            "task cat \"$HOME\"",
            "task cat \"\x60id\x60\"",
            "task cat 'x' > /tmp/y",
            "task sleep $x",
            "task id\nid",
            "task id >tmp",
            "task_before='hi' task id",
            "work_dir='../dir' task id",
            "work_dir='dir//sub' task id",
            "work_dir='dir' task_before='echo x' task id",
            "ql check",
        ] {
            assert!(parse(&format!("{manual}{body}"), true).is_none(), "{body}");
        }
        for bad in ["../a", "a/./b", "a//b", "/dev/null", "a$", ""] {
            assert!(parse(&format!("{scheduled}task id").replace("job", bad), false).is_none());
        }
    }
}
