//! Dispatch the selected process role before starting HTTP or the scheduler.
use crate::http::probe as http_probe;
use crate::panel::tasks::{detail, views};
use crate::{
    Database, TASK_COLUMNS, VIEW_COLUMNS, bootstrap, credentials, http, open, panel, password,
};
use axum::{Router, routing::get};
use std::{
    env,
    error::Error,
    fs::Permissions,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::{net::UnixListener, sync::Semaphore};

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
    let standalone = bootstrap::enabled()
        && env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--http"));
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
        panel::upgrade::rollback(&error.to_string()).map_err(|e| e.to_string())?;
    }
    result
}
async fn run_panel() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if let [mode] = args.as_slice()
        && mode == "--execution-uuid"
    {
        println!(
            "{}",
            panel::execution_uuid().ok_or("randomness unavailable")?
        );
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
    if let [mode, path, scope] = args.as_slice()
        && mode == "--native-scheduler"
    {
        return panel::native::serve(
            Path::new(path),
            scope.to_str().ok_or("invalid task selection")?,
        )
        .await
        .map_err(|e| e.to_string().into());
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
    let (path, panel_mode, http_port) = match args.as_slice() {
        [path] => (path, false, None),
        [mode, path] if mode == "--panel" => (path, true, None),
        [mode, path, port] if mode == "--http" => (
            path,
            true,
            Some(port.to_str().ok_or("invalid port")?.parse::<u16>()?),
        ),
        _ => {
            return Err(
                "usage: qinglong-server [--panel] DATABASE | --http DATABASE PORT | --cron-slots | --native-scheduler DATABASE IDS | --recover-exits DATABASE | --execution-uuid | --init-apps DATABASE | --system-token DATABASE [--renew]".into(),
            );
        }
    };
    let path = PathBuf::from(path);
    let drain = panel::native::draining();
    if drain {
        panel::native::check_drain(&path, http_port.is_some()).map_err(|e| e.to_string())?;
    }
    let mut maintenance = tokio::task::JoinSet::new();
    let _volume = if bootstrap::enabled() && http_port.is_some() {
        let guard =
            panel::operations::system::restore::acquire(&path).map_err(|e| e.to_string())?;
        if !drain {
            panel::upgrade::boot().map_err(|e| e.to_string())?;
            bootstrap::prepare(&path, bootstrap::Target::Live)?;
        }
        maintenance.spawn(
            panel::maintain_system_token(&path)
                .map_err(|_| "could not publish the system token")?,
        );
        Some(guard)
    } else {
        None
    };
    let connection = open(&path)?;
    connection.prepare(&format!("SELECT {VIEW_COLUMNS} FROM CrontabViews LIMIT 0"))?;
    connection.prepare(&format!("SELECT {TASK_COLUMNS} FROM Crontabs LIMIT 0"))?;
    drop(connection);
    let database = Database {
        path: path.clone(),
        slots: Arc::new(Semaphore::new(4)),
    };
    if let Some(port) = http_port {
        let native = env::var("QL_RUST_SCHEDULER").as_deref() == Ok("native");
        let mut app = http::router(database.clone())?;
        let (control, inbox) = panel::native::channel();
        if native {
            if bootstrap::enabled() {
                let script_api = panel::script_api::start(database, control.clone())?;
                maintenance.spawn(async move {
                    if let Err(error) = script_api.await {
                        eprintln!("script API stopped: {error}");
                    }
                });
            }
            app = app.layer(axum::Extension(control.clone()));
        }
        let bind: std::net::IpAddr = if bootstrap::enabled() && !drain {
            env::var("BIND_HOST")
                .unwrap_or_else(|_| "0.0.0.0".into())
                .parse()?
        } else {
            std::net::Ipv4Addr::LOCALHOST.into()
        };
        let listener = tokio::net::TcpListener::bind((bind, port)).await?;
        let shutdown = shutdown_signal()?;
        println!("{}", listener.local_addr()?);
        let server = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown);
        if native {
            let selection = env::var("QL_RUST_CRON_IDS")?;
            let scheduler = panel::native::run(&path, &selection, Some(inbox));
            if drain {
                // Only the outgoing jobs' loopback callbacks need HTTP.
                return tokio::select! {
                    result = scheduler => result.map_err(|e| e.to_string().into()),
                    _ = async { server.await } => Err("interrupted legacy drain".into()),
                };
            }
            tokio::try_join!(
                async {
                    if !bootstrap::enabled() {
                        return server.await.map_err(|e| e.to_string());
                    }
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
                    panel::upgrade::confirm(control)
                        .await
                        .map_err(|e| e.to_string())
                }
            )?;
            panel::operations::system::restore::restart()?;
        } else {
            server.await?;
        }
        return Ok(());
    }
    let directory = tempfile::Builder::new()
        .prefix("ql-shadow-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir()?;
    let socket = directory.path().join("api.sock");
    let listener = UnixListener::bind(&socket)?;
    let app = if panel_mode {
        panel::router(database, false)?
            .merge(password::router())
            .merge(credentials::router()?)
    } else {
        Router::new()
            .route("/api/crons/views", get(views))
            .route("/api/crons/detail", get(detail))
            .with_state(database)
    };
    let shutdown = shutdown_signal()?;
    println!("{}", socket.display());
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await?;
    Ok(())
}

fn shutdown_signal() -> std::io::Result<impl std::future::Future<Output = ()>> {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    Ok(async move {
        tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
    })
}
