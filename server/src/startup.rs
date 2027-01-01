//! Dispatch the selected process role before starting HTTP or the scheduler.
pub(crate) mod log;
use crate::http::probe as http_probe;
use crate::{Database, TASK_COLUMNS, VIEW_COLUMNS, bootstrap, http, open, panel};
use std::{
    env,
    error::Error,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::Semaphore;

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn tune_small_panel(cores: usize) {
    if cores > 2
        || env::vars_os().any(|(key, _)| {
            key == "GLIBC_TUNABLES"
                || key == "LD_PRELOAD"
                || key.as_encoded_bytes().starts_with(b"MALLOC_")
        })
    {
        return;
    }
    // SAFETY: called once before the runtime or any worker starts. These
    // glibc options take integer values only. A rejected hint is non-fatal.
    unsafe {
        // Keep subsequent scrypt workspaces mmap-backed after the first
        // 16 MiB free would otherwise raise the dynamic mmap threshold.
        libc::mallopt(libc::M_MMAP_THRESHOLD, 128 * 1024);
        // Bound retained per-arena heaps independently of worker lifetime.
        libc::mallopt(libc::M_ARENA_MAX, (2 * cores) as libc::c_int);
    }
}

pub fn main() -> Result<(), Box<dyn Error>> {
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--healthcheck")) {
        return http_probe::run();
    }
    #[cfg(target_os = "linux")]
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--supervise")) {
        return panel::executor::run().map_err(|e| e.to_string().into());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--interrupted")) {
        let args: Vec<_> = env::args_os().skip(2).collect();
        let report = panel::receipts::interrupted_cli(&args).map_err(|e| e.to_string())?;
        println!("{report}");
        return Ok(());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--preflight-volume")) {
        let args: Vec<_> = env::args_os().skip(2).collect();
        let [data] = args.as_slice() else {
            return Err("usage: qinglong-server --preflight-volume DATA_DIRECTORY".into());
        };
        bootstrap::preflight(Path::new(data))?;
        println!("Offline database migration and account snapshot checks passed");
        return Ok(());
    }
    let standalone = env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--http"));
    // The main block_on thread owns the scheduler's non-Send SQLite state.
    // One worker keeps HTTP, timers and child notifications moving while a
    // scheduler transaction or a receipt publication waits for the filesystem.
    let mut builder = if standalone {
        let mut runtime = tokio::runtime::Builder::new_multi_thread();
        runtime.worker_threads(1);
        runtime
    } else {
        tokio::runtime::Builder::new_current_thread()
    };
    if standalone {
        // Four database readers can be waiting on SQLite. Leave capacity
        // for filesystem work and other handlers even on one-CPU hosts.
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        tune_small_panel(cores);
        builder.max_blocking_threads(cores.saturating_mul(4).clamp(8, 32));
    }
    let runtime = builder.enable_all().build()?;
    let result = runtime.block_on(run_panel());
    if let Err(error) = &result
        && !panel::native::draining()
    {
        if standalone {
            log::failure(&error.to_string());
            panel::operations::system_logs::flush();
        }
        panel::upgrade::rollback(&error.to_string()).map_err(|e| e.to_string())?;
    }
    result
}
async fn run_panel() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if let [mode] = args.as_slice()
        && mode == "--execution-uuid"
    {
        // Public receipt ID, returned only to the invoking wrapper. No token
        // or credential is accepted by this command. Propagate broken pipes.
        use std::io::Write;
        let id = panel::execution_uuid().ok_or("randomness unavailable")?;
        writeln!(std::io::stdout().lock(), "{id}")?;
        return Ok(());
    }
    if let [mode] = args.as_slice()
        && mode == "--upgrade-probe"
    {
        return panel::upgrade::download::self_test().map_err(|e| e.to_string().into());
    }
    if let [mode] = args.as_slice()
        && mode == "--stage-upgrade"
    {
        return panel::upgrade::download::run().map_err(|e| e.to_string().into());
    }
    if let [mode] = args.as_slice()
        && mode == "--cron-slots"
    {
        return panel::native::preview().map_err(|e| e.to_string().into());
    }
    if let [mode, path] = args.as_slice()
        && mode == "--recover-exits"
    {
        let result =
            panel::receipts::recover(Path::new(path)).map_err(|_| "exit recovery failed")?;
        println!("{result}");
        if result["unresolved"] != 0 {
            return Err("unresolved supervisor receipts".into());
        }
        return Ok(());
    }
    if let [mode, path, rest @ ..] = args.as_slice()
        && (mode == "--system-token" || mode == "--init-apps")
    {
        let initialize = mode == "--init-apps";
        let renew = matches!(rest,[flag] if flag=="--renew");
        if !rest.is_empty() && (!renew || initialize) {
            return Err("invalid application command".into());
        }
        if let Some(token) = panel::system_command(Path::new(path), initialize, renew)
            .map_err(|_| "application state update failed")?
        {
            println!("{token}");
        }
        return Ok(());
    }
    let [mode, path, port] = args.as_slice() else {
        return Err("usage: qinglong-server --http DATABASE PORT".into());
    };
    if mode != "--http" {
        return Err("unknown command".into());
    }
    let started = std::time::Instant::now();
    bootstrap::PANEL.get_or_init(|| ());
    let port = port.to_str().ok_or("invalid port")?.parse::<u16>()?;
    let path = PathBuf::from(path);
    let drain = panel::native::draining();
    if drain {
        log::info("离线排空模式，正在核对交接状态", "Offline drain, checking handoff state");
        panel::native::check_drain(&path, true).map_err(|e| e.to_string())?;
    }
    let mut maintenance = tokio::task::JoinSet::new();
    let _volume = {
        let guard =
            panel::operations::system::restore::acquire(&path).map_err(|e| e.to_string())?;
        if !drain {
            panel::upgrade::boot().map_err(|e| e.to_string())?;
            log::start();
            bootstrap::prepare(&path, bootstrap::Target::Live)?;
            let data = path.parent().and_then(Path::parent).ok_or("missing panel data")?;
            panel::operations::system_logs::attach(data);
            panel::operations::system::restore_host(&path, started)
                .await
                .map_err(|e| e.to_string())?;
        }
        maintenance.spawn(
            panel::maintain_system_token(&path)
                .map_err(|_| "could not publish the system token")?,
        );
        guard
    };
    let connection = open(&path)?;
    connection.prepare(&format!("SELECT {VIEW_COLUMNS} FROM CrontabViews LIMIT 0"))?;
    connection.prepare(&format!("SELECT {TASK_COLUMNS} FROM Crontabs LIMIT 0"))?;
    drop(connection);
    let database = Database {
        path: path.clone(),
        slots: Arc::new(Semaphore::new(4)),
    };
    let mut app = http::router(database.clone())?;
    let (control, inbox) = panel::native::channel();
    let script_api = panel::script_api::start(database, control.clone())?;
    maintenance.spawn(async move {
        if let Err(error) = script_api.await {
            eprintln!("script API stopped: {error}");
        }
    });
    app = app.layer(axum::Extension(control.clone()));
    let bind = if drain {
        vec![std::net::SocketAddr::from((
            std::net::Ipv4Addr::LOCALHOST,
            port,
        ))]
    } else {
        http::binding::configured(port)?
    };
    let listener = tokio::net::TcpListener::bind(bind.as_slice()).await?;
    let shutdown = shutdown_signal()?;
    let address = listener.local_addr()?;
    println!("{address}");
    log::listening(address);
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown);
    let (initialized, ready) = tokio::sync::oneshot::channel();
    let scheduler = panel::native::run(&path, "all", Some(inbox), initialized);
    if drain {
        // Only the outgoing jobs' loopback callbacks need HTTP.
        return tokio::select! {
            result = scheduler => result.map_err(|e| e.to_string().into()),
            _ = async { server.await } => Err("interrupted legacy drain".into()),
        };
    }
    panel::operations::system_logs::startup(started.elapsed());
    tokio::try_join!(
        async {
            // Dropping this branch on startup failure also aborts the
            // listener. A detached server must not outlive the panel.
            let mut serving = tokio::task::JoinSet::new();
            serving.spawn(async move { server.await });
            serving
                .join_next()
                .await
                .expect("one HTTP listener")
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())
        },
        async { scheduler.await.map_err(|e| e.to_string()) },
        async {
            let trial = env::var_os("QL_RUST_TRIAL").is_some();
            panel::upgrade::confirm(control).await.map_err(|e| e.to_string())?;
            if trial {
                log::info("升级版本已激活", "Upgrade activated");
            }
            // Binding HTTP alone is not readiness. Never claim success for a
            // failed first tick, interrupted startup or unconfirmed upgrade.
            if let Ok(mode) = ready.await {
                log::ready(mode, started.elapsed());
            }
            Ok::<(), String>(())
        }
    )?;
    panel::operations::system_logs::info("HTTP 服务已停止", "HTTP panel stopped");
    panel::operations::system_logs::flush();
    panel::operations::system::restore::restart()?;
    Ok(())
}

fn shutdown_signal() -> std::io::Result<impl std::future::Future<Output = ()>> {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    Ok(async move {
        tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
    })
}
