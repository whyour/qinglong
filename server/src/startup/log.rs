//! Localized panel diagnostics on stderr and in the live system log. Stdout is a protocol for launchers.
//! Use fixed translations, validated version strings and numeric values only.
use std::{env, io::Write, net::SocketAddr, path::Path, time::Duration};

// Restoring the persisted timezone execs this process after opening the DB.
// Count both phases once. A real restart or upgrade clears the carry-over.
pub(crate) const TZ_ELAPSED: &str = "QL_RUST_TZ_REEXEC_MS";

pub(crate) fn previous_phase() -> Option<Duration> {
    env::var(TZ_ELAPSED).ok()?.parse().ok().map(Duration::from_millis)
}

pub(crate) enum Ready {
    Demo,
    Timers { tasks: usize, rules: usize },
}

pub(crate) fn english() -> bool {
    let language = env::var("QL_STARTUP_LANG").or_else(|_| env::var("QL_LANG"));
    match language.as_deref() {
        Ok("en") => true,
        Ok("zh") => false,
        _ => crate::http::default_english(),
    }
}

fn emit(level: &str, message: &str) {
    let severity = match level {
        "ERROR" => "error",
        "WARN" => "warn",
        _ => "info",
    };
    crate::panel::operations::system_logs::event(severity, message);
    let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: localtime_r writes to caller-owned memory, read only on success.
    let t = unsafe {
        let now = libc::time(std::ptr::null_mut());
        if libc::localtime_r(&now, local.as_mut_ptr()).is_null() {
            return;
        }
        local.assume_init()
    };
    let _ = writeln!(
        std::io::stderr(),
        "[{:04}-{:02}-{:02} {:02}:{:02}:{:02}] [{level:>7}]  {message}",
        t.tm_year + 1900, t.tm_mon + 1, t.tm_mday, t.tm_hour, t.tm_min, t.tm_sec
    );
}

pub(crate) fn info(zh: &str, en: &str) {
    let level = env::var("LOG_LEVEL").unwrap_or_default().to_ascii_lowercase();
    if !matches!(level.as_str(), "warn" | "error") {
        emit("INFO", if english() { en } else { zh });
    }
}

pub(crate) fn warn(zh: &str, en: &str) {
    if !env::var("LOG_LEVEL").is_ok_and(|v| v.eq_ignore_ascii_case("error")) {
        emit("WARN", if english() { en } else { zh });
    }
}

pub(super) fn start() {
    if previous_phase().is_some() {
        return;
    }
    let version = env::var_os("QL_DIR")
        .and_then(|root| crate::panel::upgrade::version(Path::new(&root)).ok())
        .filter(|s| s.len() <= 80)
        .map(|s| format!(" v{s}"))
        .unwrap_or_default();
    info(
        &format!("正在启动青龙面板{version}，配置已加载"),
        &format!("Starting Qinglong{version}, configuration loaded"),
    );
    if env::var_os("QL_RUST_TRIAL").is_some() {
        info("正在验证升级版本", "Validating the upgrade candidate");
    }
}

pub(super) fn listening(addr: SocketAddr) {
    info(&format!("HTTP 服务已监听 {addr}"), &format!("HTTP listening on {addr}"));
}

pub(super) fn ready(mode: Ready, elapsed: Duration) {
    match mode {
        Ready::Demo => info(
            "演示模式，已禁用任务调度与执行",
            "Demo mode, scheduling and task execution disabled",
        ),
        Ready::Timers { tasks, rules } => info(
            &format!("调度器已就绪，加载 {tasks} 个任务，{rules} 条定时规则"),
            &format!("Scheduler ready, {tasks} tasks and {rules} timer rules loaded"),
        ),
    }
    let ms = elapsed.saturating_add(previous_phase().unwrap_or_default()).as_millis();
    info(&format!("青龙面板启动成功，耗时 {ms} ms"), &format!("Qinglong ready in {ms} ms"));
}

pub(super) fn failure(reason: &str) {
    let (zh, en) = match reason {
        "incomplete data volume, refusing account reset" | "inconsistent account snapshots"
        | "missing account on existing volume" | "cannot recover an uninitialized account"
        | "missing Keyv account snapshot; recover the stopped Node volume first" => (
            "账号数据不完整或不一致，已停止启动。请核对数据卷挂载及数据库备份",
            "Account data is incomplete or inconsistent. Check the data volume and database backup",
        ),
        "unsafe account file" | "invalid account file" | "oversize account file" | "unsafe account" => (
            "预置账号无效，请检查 config/auth.json 的内容、大小和挂载路径",
            "Invalid initial account. Check the contents, size and mount of config/auth.json",
        ),
        "another standalone panel owns this volume" | "native timer already owns this database" => (
            "数据卷已被占用，请确认原面板已停止",
            "Data volume in use. Stop the previous panel first",
        ),
        _ if reason.starts_with("cannot verify exclusive panel database access") => (
            "无法确认数据库独占访问，请检查文件所有者和挂载目录的文件租约支持",
            "Cannot verify exclusive database access. Check file ownership and volume lease support",
        ),
        _ if reason.contains("Address already in use") => (
            "HTTP 端口被占用，请检查监听配置",
            "HTTP port in use. Check the listening address and port",
        ),
        _ => ("面板运行失败，请检查以下错误", "Panel failed. Check the following error"),
    };
    emit("ERROR", if english() { en } else { zh });
}
