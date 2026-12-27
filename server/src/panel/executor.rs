//! Linux standalone task supervisor. Use the already mapped panel executable
//! instead of paging in another interpreter for each scheduled command.
use super::{
    compat::Result,
    receipts,
    scheduler::{now, queue},
};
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

pub(in crate::panel) mod direct;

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
        SIGSEGV, SIGUSR2, SIGPIPE, SIGALRM, SIGTERM, SIGSTKFLT, SIGCHLD, SIGCONT, SIGSTOP, SIGTSTP,
        SIGTTIN, SIGTTOU, SIGURG, SIGXCPU, SIGXFSZ, SIGVTALRM, SIGPROF, SIGWINCH, SIGIO, SIGPWR,
        SIGSYS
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

// For a shared append log the supervisor can pump the single pipe itself.
// Watch the leader too: an adopted child can keep the pipe open while it
// waits for the leader to be reaped. Never wait for EOF alone in that case.
fn relay_bound_log(pid: u32, mut pipe: io::PipeReader) -> Option<thread::JoinHandle<()>> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    // SAFETY: pidfd_open takes a pid and flags, and returns an owned fd.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) };
    if fd >= 0 {
        let leader = unsafe { OwnedFd::from_raw_fd(fd as i32) };
        let watch = |fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let mut fds = [watch(pipe.as_raw_fd()), watch(leader.as_raw_fd())];
        let mut bytes = [0u8; 8192];
        let mut log = io::stderr().lock();
        loop {
            // SAFETY: both descriptors outlive this two-element poll array.
            if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if fds[0].revents & libc::POLLHUP != 0 {
                drain(pipe, log);
                return None;
            }
            if fds[1].revents != 0 || fds[0].revents != libc::POLLIN {
                break;
            }
            match pipe.read(&mut bytes) {
                Ok(0) => return None,
                Ok(n) => {
                    if log.write_all(&bytes[..n]).is_err() {
                        return Some(thread::spawn(move || drain(pipe, io::sink())));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    }
    // Older kernels, restricted containers, or writers surviving their leader.
    Some(thread::spawn(move || drain(pipe, io::stderr().lock())))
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
    // A single CLOEXEC range avoids opening and walking procfs per launch.
    // Keep the timing socket live until exec and support older kernels and
    // containers whose syscall filters reject close_range.
    // SAFETY: numeric descriptors and flags only. This process is single-threaded.
    if unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3u32,
            u32::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        )
    } != 0
    {
        for entry in fs::read_dir("/proc/self/fd")? {
            let entry = entry?;
            let Some(fd) = entry
                .file_name()
                .to_str()
                .and_then(|v| v.parse::<i32>().ok())
            else {
                continue;
            };
            if fd >= 3 && unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
                return Err(io::Error::last_os_error());
            }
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
    let [command, owner, marker, _legacy_reporter] = args.as_slice() else {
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
    let shared = shared_log();
    let (mut child, merged, session) =
        if let Some((child, pipe, session)) = direct::launch(command, shared) {
            (child, pipe, Some(session))
        } else {
            let mut shell = Command::new("/bin/bash");
            shell.env_remove(direct::STAMP);
            shell.arg("-c").arg(command).stdin(Stdio::null());
            let merged = if shared {
                let (input, output) = io::pipe()?;
                shell.stdout(output.try_clone()?).stderr(output);
                Some(input)
            } else {
                shell.stdout(Stdio::piped()).stderr(Stdio::piped());
                None
            };
            // Drop Command and its pipe writers before waiting for EOF.
            (shell.spawn()?, merged, None)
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
    let mut output = match merged {
        Some(input) => relay_bound_log(child.id(), input),
        None => child
            .stdout
            .take()
            .map(|stdout| thread::spawn(move || drain(stdout, io::stdout().lock()))),
    };
    let errors = child
        .stderr
        .take()
        .map(|stderr| thread::spawn(move || drain(stderr, io::stderr().lock())));
    let status = child.wait()?;
    reap_descendants()?;
    let finished = now();
    // The task wrapper reports a signalled command as 128 + signal.
    // Flush the final output before the footer and durable publication.
    let status = if let Some(session) = session {
        if let Some(output) = output.take() {
            let _ = output.join();
        }
        let code = status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
        session.finish(code, status.signal(), finished);
        std::process::ExitStatus::from_raw(code << 8)
    } else {
        status
    };
    let outcome = match status.signal() {
        Some(signal) => signal_name(signal),
        None => status.code().ok_or("unknown command outcome")?.to_string(),
    };
    let receipt = receipts::Publication::new(&id, outcome, finished)?;
    let mut retries = 0;
    loop {
        let published = receipt.publish(dir);
        if published.is_ok() && unsafe { libc::getppid() } == owner {
            break;
        }
        let reported = receipt.report(dir, &birth, published.is_ok());
        if published.is_ok() || matches!(reported, Ok(true)) {
            break;
        }
        let error = published.unwrap_err();
        // With neither a durable marker nor a committed report, retry a
        // transient database failure. Never relaunch the command.
        if reported.is_err() && retries < 2 {
            retries += 1;
            thread::sleep(Duration::from_millis(100 * retries));
            continue;
        }
        if !matches!(error.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT)) {
            return Err(error.into());
        }
        thread::sleep(Duration::from_secs(2));
    }
    if let Some(output) = output {
        let _ = output.join();
    }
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
