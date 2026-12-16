//! Linux standalone task supervisor. Use the already mapped panel executable
//! instead of paging in another interpreter for each scheduled command.
use super::{Result, now, queue, receipts};
use ring::digest::{SHA256, digest};
use std::{
    env, fs,
    io::{self, Read, Write},
    os::unix::{
        fs::{FileTypeExt, OpenOptionsExt},
        process::ExitStatusExt,
    },
    path::Path,
    process::{Command, Stdio},
    thread,
    time::Duration,
};

fn signal_name(signal: i32) -> String {
    macro_rules! signals {
        ($($name:ident),*) => {
            match signal {
                $(libc::$name => stringify!($name).to_owned(),)*
                _ => format!("SIG{signal}"),
            }
        };
    }
    signals!(
        SIGHUP, SIGINT, SIGQUIT, SIGILL, SIGTRAP, SIGABRT, SIGBUS, SIGFPE, SIGKILL, SIGUSR1,
        SIGSEGV, SIGUSR2, SIGPIPE, SIGALRM, SIGTERM, SIGSTKFLT, SIGCHLD, SIGCONT, SIGSTOP,
        SIGTSTP, SIGTTIN, SIGTTOU, SIGURG, SIGXCPU, SIGXFSZ, SIGVTALRM, SIGPROF, SIGWINCH,
        SIGIO, SIGPWR, SIGSYS
    )
}

fn drain(mut input: impl Read, mut output: impl Write) {
    // A failed log destination must neither truncate the user's run via
    // SIGPIPE nor leave its children blocked on an unread pipe.
    if io::copy(&mut input, &mut output).is_err() {
        let _ = io::copy(&mut input, &mut io::sink());
    }
}

// Only a pre-bound, shared append log can use one pipe. Keep distinct
// destinations independent so a blocked stderr cannot stall stdout.
fn shared_log() -> bool {
    use std::os::unix::fs::MetadataExt;
    let target = |fd: i32| {
        let meta = fs::metadata(format!("/proc/self/fd/{fd}")).ok()?;
        // SAFETY: F_GETFL reads flags for an existing descriptor.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        (meta.is_file() && flags >= 0 && flags & libc::O_APPEND != 0)
            .then_some((meta.dev(), meta.ino()))
    };
    env::var("QL_SUPERVISOR_LOG_BOUND").as_deref() == Ok("1")
        && target(1).is_some_and(|file| target(2) == Some(file))
}

fn reap_descendants() -> io::Result<()> {
    loop {
        // This is a separate process with no children other than the task.
        if unsafe { libc::waitpid(-1, std::ptr::null_mut(), 0) } == -1 {
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(libc::ECHILD) => return Ok(()),
                Some(libc::EINTR) => continue,
                _ => return Err(err),
            }
        }
    }
}

fn set_up_child() -> io::Result<()> {
    // Do not let the timing socket or ambient descriptors reach the shell.
    for entry in fs::read_dir("/proc/self/fd")? {
        let entry = entry?;
        let Some(fd) = entry.file_name().to_str().and_then(|v| v.parse::<i32>().ok()) else {
            continue;
        };
        if fd >= 3 && unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    // Keep descendants even when they call setsid() or close both outputs.
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn run() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(2).collect();
    let [command, owner, marker, reporter] = args.as_slice() else {
        return Err("invalid supervisor arguments".into());
    };
    let owner = owner.to_str().ok_or("invalid parent")?.parse::<i32>()?;
    let marker = Path::new(marker);
    let dir = marker.parent().ok_or("missing receipt directory")?;
    let id = env::var("QL_TRIGGER_ID")?;
    if marker.file_name() != Some(id.as_ref()) || !receipts::valid_id(&id) {
        return Err("invalid receipt identity".into());
    }
    let birth = queue::identity(std::process::id())?;
    // New gates pass a duplex socket on stdin. Keep the original pipe
    // and fd 3 protocol for older launchers. Bash gets /dev/null in both.
    let timing_fd = if fs::metadata("/proc/self/fd/0")?.file_type().is_socket() {
        libc::STDIN_FILENO
    } else {
        3
    };
    let mut permission = Vec::new();
    io::stdin().take(5).read_to_end(&mut permission)?;
    if permission != b"run\n" {
        let hash = data_encoding::HEXLOWER.encode(digest(&SHA256, birth.as_bytes()).as_ref());
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(dir.join(format!(".unstarted.{id}.{hash}")))?;
        receipts::sync_publication(dir)?;
        std::process::exit(125);
    }
    set_up_child()?;
    let (mut child, merged) = {
        let mut shell = Command::new("/bin/bash");
        shell.arg("-c").arg(command).stdin(Stdio::null());
        let merged = if shared_log() {
            let (input, output) = io::pipe()?;
            shell.stdout(output.try_clone()?).stderr(output);
            Some(input)
        } else {
            shell.stdout(Stdio::piped()).stderr(Stdio::piped());
            None
        };
        // Drop Command and its pipe writers before waiting for EOF.
        (shell.spawn()?, merged)
    };
    let stamp = now().to_string();
    // The parent may have disappeared since authorizing the launch.
    unsafe {
        libc::send(
            timing_fd,
            stamp.as_ptr().cast(),
            stamp.len(),
            libc::MSG_NOSIGNAL,
        );
        libc::close(timing_fd);
    }
    let stdout = child.stdout.take();
    let output = thread::spawn(move || match merged {
        Some(input) => drain(input, io::stderr().lock()),
        None => drain(stdout.unwrap(), io::stdout().lock()),
    });
    let errors = child
        .stderr
        .take()
        .map(|stderr| thread::spawn(move || drain(stderr, io::stderr().lock())));
    let status = child.wait()?;
    reap_descendants()?;
    let finished = now();
    let outcome = match status.signal() {
        Some(signal) => signal_name(signal),
        None => status.code().ok_or("unknown command outcome")?.to_string(),
    };
    let receipt = receipts::Publication::new(&id, outcome, finished)?;
    loop {
        let published = receipt.publish(dir);
        if published.is_ok() && unsafe { libc::getppid() } == owner {
            break;
        }
        // Preserve the legacy emergency reporter. An orphan with a durable
        // marker can also be collected on reopen without a Node executable.
        let reported = Command::new("node")
            .arg(reporter)
            .arg(&receipt.body)
            .env_remove("NODE_OPTIONS")
            .status();
        if published.is_ok() || reported.as_ref().is_ok_and(|s| s.success()) {
            break;
        }
        let error = published.unwrap_err();
        if !matches!(error.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT)) {
            return Err(error.into());
        }
        thread::sleep(Duration::from_secs(2));
    }
    let _ = output.join();
    if let Some(errors) = errors {
        let _ = errors.join();
    }
    if let Some(sig) = status.signal() {
        unsafe {
            libc::signal(sig, libc::SIG_DFL);
            libc::raise(sig);
        }
    }
    std::process::exit(status.code().unwrap_or(1));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_names_match_python_receipts() {
        assert_eq!(signal_name(libc::SIGTERM), "SIGTERM");
        assert_eq!(signal_name(libc::SIGKILL), "SIGKILL");
        assert_eq!(signal_name(39), "SIG39");
    }
}
