mod bootstrap;
mod credentials;
mod frontend;
mod http;
mod http_probe;
mod panel;
mod password;
mod readers;
mod response;
mod timing;
use axum::{
    Router,
    extract::{Query, State},
    http::StatusCode,
    routing::get,
};
use chrono::{DateTime, NaiveDateTime};
use response::PanelJson;
use rusqlite::{
    Connection, OpenFlags, Row,
    types::{Type, ValueRef},
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    env,
    error::Error,
    fs::Permissions,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{net::UnixListener, sync::Semaphore};

#[derive(Clone)]
struct Database {
    path: PathBuf,
    slots: Arc<Semaphore>,
}

const READ_BUSY_TIMEOUT: Duration = Duration::from_secs(2);

fn open(path: &Path) -> rusqlite::Result<Connection> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(READ_BUSY_TIMEOUT)?;
    Ok(connection)
}

// Project the same fields as Sequelize. An added SQLite column is private until
// the corresponding API model and contract fixture explicitly include it.
const VIEW_COLUMNS: &str =
    "id,name,position,isDisabled,filters,sorts,filterRelation,type,createdAt,updatedAt";
const TASK_COLUMNS: &str = "id,name,command,schedule,timestamp,saved,status,isSystem,pid,isDisabled,isPinned,log_path,queued_token,labels,last_instance_id,last_running_time,last_execution_time,sub_id,extra_schedules,task_before,task_after,log_name,allow_multiple_instances,skip_if_pending,max_queue_wait,catchup_seconds,recovery_from,work_dir,createdAt,updatedAt";

fn record(row: &Row<'_>) -> rusqlite::Result<Value> {
    project(&row.as_ref().column_names(), |index| row.get_ref(index))
}

fn project<'a>(
    names: &[&str],
    raw: impl Fn(usize) -> rusqlite::Result<ValueRef<'a>>,
) -> rusqlite::Result<Value> {
    let mut object = Map::with_capacity(names.len());
    for (index, &name) in names.iter().enumerate() {
        let raw = raw(index)?;
        let value = project_cell(index, name, raw)?;
        object.insert(name.to_owned(), value);
    }
    Ok(Value::Object(object))
}

fn project_cell(index: usize, name: &str, raw: ValueRef<'_>) -> rusqlite::Result<Value> {
    let value = match (raw, name) {
        (ValueRef::Null, _) => Value::Null,
        (ValueRef::Integer(n), "saved" | "skip_if_pending") => Value::Bool(n != 0),
        (ValueRef::Integer(n), _) => json!(n),
        (ValueRef::Real(n), _) => json!(n),
        (
            ValueRef::Text(_),
            "filters" | "sorts" | "labels" | "extra_schedules" | "scopes" | "tokens",
        ) => serde_json::from_str(raw.as_str()?).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(index, Type::Text, Box::new(e))
        })?,
        (ValueRef::Text(_), "createdAt" | "updatedAt") => {
            let s = raw.as_str()?;
            // Sequelize's SQLite dialect appends its configured UTC offset to
            // unzoned timestamps, including SQLite CURRENT_TIMESTAMP values.
            let date = DateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f %:z")
                .or_else(|_| DateTime::parse_from_rfc3339(s))
                .map(|date| date.to_utc())
                .or_else(|_| {
                    NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f")
                        .map(|date| date.and_utc())
                });
            json!(
                date.ok()
                    .map(|date| date.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
            )
        }
        (ValueRef::Text(_), _) => json!(raw.as_str()?),
        (ValueRef::Blob(_), _) => {
            return Err(rusqlite::Error::InvalidColumnType(
                index,
                name.into(),
                Type::Blob,
            ));
        }
    };
    Ok(value)
}

type ApiResult = Result<PanelJson, StatusCode>;

#[derive(Debug, PartialEq)]
enum ReadRefusal {
    Busy,
    QueueFull,
    Timeout,
    Closed,
}

impl ReadRefusal {
    fn status(self, operation: &'static str) -> StatusCode {
        use std::sync::atomic::{AtomicUsize, Ordering};
        // Count each cause independently. Avoid logging user data or flooding
        // stderr during a prolonged outage. The operation is a Rust type name.
        static FULL: AtomicUsize = AtomicUsize::new(0);
        static TIMEOUT: AtomicUsize = AtomicUsize::new(0);
        static CLOSED: AtomicUsize = AtomicUsize::new(0);
        let counter = match self {
            Self::Busy => return StatusCode::SERVICE_UNAVAILABLE,
            Self::QueueFull => &FULL,
            Self::Timeout => &TIMEOUT,
            Self::Closed => &CLOSED,
        };
        let n = counter.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        if n.is_power_of_two() {
            eprintln!("standalone read refused cause={self:?} total={n} operation={operation}");
        }
        StatusCode::SERVICE_UNAVAILABLE
    }
}

// Keep a short, bounded FIFO for standalone reads only. The queue holds
// neither a SQLite connection nor a blocking worker. A cancelled request
// drops both its waiting permit and its reservation on the work semaphore.
async fn read_slot(
    slots: Arc<Semaphore>,
    waiting: Option<&Semaphore>,
    timeout: Duration,
) -> Result<tokio::sync::OwnedSemaphorePermit, ReadRefusal> {
    use tokio::sync::TryAcquireError;
    match slots.clone().try_acquire_owned() {
        Ok(slot) => return Ok(slot),
        Err(TryAcquireError::Closed) => return Err(ReadRefusal::Closed),
        Err(TryAcquireError::NoPermits) => {}
    }
    let _waiting = waiting
        .ok_or(ReadRefusal::Busy)?
        .try_acquire()
        .map_err(|e| match e {
            TryAcquireError::NoPermits => ReadRefusal::QueueFull,
            TryAcquireError::Closed => ReadRefusal::Closed,
        })?;
    tokio::time::timeout(timeout, slots.acquire_owned())
        .await
        .map_err(|_| ReadRefusal::Timeout)?
        .map_err(|_| ReadRefusal::Closed)
}

#[cfg(test)]
#[tokio::test]
async fn standalone_read_pressure_stays_bounded() {
    let slots = Arc::new(Semaphore::new(1));
    let queue = Semaphore::new(1);
    let held = slots.clone().acquire_owned().await.unwrap();
    let timeout = Duration::from_secs(1);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert_eq!(
        read_slot(slots.clone(), None, timeout).await.unwrap_err(),
        ReadRefusal::Busy
    );
    let mut first = Box::pin(read_slot(slots.clone(), Some(&queue), timeout));
    assert!(first.as_mut().poll(&mut cx).is_pending());
    assert_eq!(queue.available_permits(), 0);
    assert_eq!(
        read_slot(slots.clone(), Some(&queue), timeout)
            .await
            .unwrap_err(),
        ReadRefusal::QueueFull
    );
    drop(first);
    assert_eq!(queue.available_permits(), 1);
    assert_eq!(
        read_slot(slots.clone(), Some(&queue), Duration::ZERO)
            .await
            .unwrap_err(),
        ReadRefusal::Timeout
    );
    let mut next = Box::pin(read_slot(slots.clone(), Some(&queue), timeout));
    assert!(next.as_mut().poll(&mut cx).is_pending());
    drop(held);
    let active = next.await.unwrap();
    assert_eq!(queue.available_permits(), 1);
    assert_eq!(slots.available_permits(), 0);
    drop(active);
    assert_eq!(slots.available_permits(), 1);
    slots.close();
    assert_eq!(
        read_slot(slots.clone(), Some(&queue), timeout)
            .await
            .unwrap_err(),
        ReadRefusal::Closed
    );
    assert_eq!(queue.available_permits(), 1);
    for why in [
        ReadRefusal::Busy,
        ReadRefusal::QueueFull,
        ReadRefusal::Timeout,
        ReadRefusal::Closed,
    ] {
        assert_eq!(why.status("test"), StatusCode::SERVICE_UNAVAILABLE);
    }
}

// A cold or uncontended cache shares the original four DB slots. Check
// pressure *after* admission so even a burst already queued when SQLite
// first reports BUSY observes it. Never pin a DB slot while waiting for
// the narrower FIFO. Both waits use the same queue and absolute deadline.
async fn cache_slot(
    slots: &Arc<Semaphore>,
    waiting: &Semaphore,
    deadline: std::time::Instant,
) -> Result<tokio::sync::OwnedSemaphorePermit, ReadRefusal> {
    let _wait = timing::start(timing::Narrow);
    read_slot(
        slots.clone(),
        Some(waiting),
        deadline.saturating_duration_since(std::time::Instant::now()),
    )
    .await
}

#[cfg(test)]
#[tokio::test]
async fn contended_cache_shares_the_wait_limit_and_does_not_bypass_older_reads() {
    let slots = Arc::new(Semaphore::new(2));
    let waiting = Semaphore::new(2);
    let end = std::time::Instant::now() + Duration::from_secs(1);
    let acquire = || cache_slot(&slots, &waiting, end);
    let first = acquire().await.unwrap();
    let second = acquire().await.unwrap();
    let mut older = Box::pin(acquire());
    let mut profile = Box::pin(acquire());
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(older.as_mut().poll(&mut cx).is_pending());
    assert!(profile.as_mut().poll(&mut cx).is_pending());
    assert_eq!(acquire().await.unwrap_err(), ReadRefusal::QueueFull);
    drop(first);
    assert!(profile.as_mut().poll(&mut cx).is_pending());
    let held = older.await.unwrap();
    drop(second);
    drop(profile.await.unwrap());
    drop(held);
    assert_eq!(waiting.available_permits(), 2);
    assert_eq!(slots.available_permits(), 2);
}

// A signed health probe must check the current keyv record. Under a real
// keyv lock it may wait for the contending list readers, but it should not
// then have to wait behind ordinary auth readers holding both narrow slots.
tokio::task_local! {
    pub(crate) static PROBE_AUTH: ();
}

#[derive(Default)]
struct ListActivity {
    active: std::sync::atomic::AtomicUsize,
    changed: tokio::sync::Notify,
}

struct ListGuard<'a>(&'a ListActivity);

impl ListActivity {
    fn enter(&self) -> ListGuard<'_> {
        self.active.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        ListGuard(self)
    }

    async fn wait_for_progress(
        &self,
        pressure: &readers::CachePressure,
        waiting: &Semaphore,
        deadline: std::time::Instant,
    ) -> Result<(), ReadRefusal> {
        // Charge the existing global wait budget. Never hold a DB permit or
        // a blocking thread while the list is waiting on the same file lock.
        let _ticket = waiting.try_acquire().map_err(|err| match err {
            tokio::sync::TryAcquireError::Closed => ReadRefusal::Closed,
            tokio::sync::TryAcquireError::NoPermits => ReadRefusal::QueueFull,
        })?;
        loop {
            // Register before checking the condition so a drain or a successful
            // read between the check and await cannot be missed.
            let changed = self.changed.notified();
            if self.active.load(std::sync::atomic::Ordering::Acquire) == 0
                || pressure.observed().is_none()
            {
                return Ok(());
            }
            tokio::time::timeout_at(deadline.into(), changed)
                .await
                .map_err(|_| ReadRefusal::Timeout)?;
        }
    }
}

impl Drop for ListGuard<'_> {
    fn drop(&mut self) {
        if self.0.active.fetch_sub(1, std::sync::atomic::Ordering::AcqRel) == 1 {
            self.0.changed.notify_waiters();
        }
    }
}

// Readers waiting for a DB slot and followers of a pending session read
// draw from the same budget. Neither holds a connection or blocking thread.
static WAITING: Semaphore = Semaphore::const_new(256);

enum OnRecovery<T> {
    Read,
    Defer(T),
}

impl Database {
    async fn read<F>(&self, query: F) -> ApiResult
    where
        F: FnOnce(&mut Connection) -> rusqlite::Result<Value> + Send + 'static,
    {
        self.read_result(query).await.map(PanelJson)
    }

    // Allow list readers to finish encoding on their existing blocking
    // worker after COMMIT. Keep the same permits, deadline and error mapping.
    async fn read_result<T, F>(&self, query: F) -> Result<T, StatusCode>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
    {
        self.read_with_admission(query, OnRecovery::Read).await
    }

    async fn read_with_admission<T, F>(
        &self,
        query: F,
        on_recovery: OnRecovery<T>,
    ) -> Result<T, StatusCode>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
    {
        let standalone = bootstrap::enabled();
        let deadline = readers::read_deadline();
        let keyv = standalone && self.path.file_name().is_some_and(|name| name == "keyv.sqlite");
        let list_cache = keyv && readers::LIST_DEADLINE.try_with(|_| ()).is_ok();
        static LIST_CACHE: std::sync::LazyLock<Arc<Semaphore>> =
            std::sync::LazyLock::new(|| Arc::new(Semaphore::new(2)));
        let acquire = || async {
            let _wait = timing::start(if keyv { timing::CacheSlot } else { timing::DbSlot });
            read_slot(
                self.slots.clone(),
                standalone.then_some(&WAITING),
                deadline.saturating_duration_since(std::time::Instant::now()),
            )
            .await
            .map_err(|reason| reason.status(std::any::type_name::<F>()))
        };
        let mut slot = acquire().await?;
        let pressure = if keyv { readers::CACHE_PRESSURE.observed() } else { None };
        static ACTIVE_LISTS: std::sync::LazyLock<ListActivity> =
            std::sync::LazyLock::new(ListActivity::default);
        static PROBE: std::sync::LazyLock<Arc<Semaphore>> =
            std::sync::LazyLock::new(|| Arc::new(Semaphore::new(1)));
        let activity = (list_cache && pressure.is_some()).then(|| ACTIVE_LISTS.enter());
        let cache_slot = if pressure.is_some() {
            drop(slot);
            let permit = if PROBE_AUTH.try_with(|_| ()).is_ok() {
                // At most one authenticated probe can leave the narrow lane.
                // It still uses one of the same four shared DB slots and the
                // original deadline. Anonymous probes never reach this path.
                let permit = read_slot(
                    PROBE.clone(),
                    Some(&WAITING),
                    deadline.saturating_duration_since(std::time::Instant::now()),
                )
                .await
                .map_err(|reason| reason.status("probe admission"))?;
                ACTIVE_LISTS
                    .wait_for_progress(&readers::CACHE_PRESSURE, &WAITING, deadline)
                    .await
                    .map_err(|reason| reason.status("probe wait"))?;
                permit
            } else {
                cache_slot(&LIST_CACHE, &WAITING, deadline)
                    .await
                    .map_err(|reason| reason.status(std::any::type_name::<F>()))?
            };
            // Let the original FIFO and busy probes run throughout the lock.
            // Only a dispensable list preference can finish at its turn after
            // another reader has confirmed recovery. Never skip authentication.
            if list_cache
                && let OnRecovery::Defer(value) = on_recovery
                && readers::CACHE_PRESSURE.observed().is_none()
            {
                return Ok(value);
            }
            slot = acquire().await?;
            Some(permit)
        } else {
            None
        };
        let path = self.path.clone();
        let queued = timing::start(timing::ReaderStart);
        let trace = timing::current();
        tokio::task::spawn_blocking(move || {
            drop(queued);
            let _slot = slot;
            let _cache_slot = cache_slot;
            let _activity = activity;
            if standalone {
                timing::blocking(trace, || {
                    let _query = timing::start(if keyv { timing::CacheQuery } else { timing::DbQuery });
                    let result = readers::within_budget(deadline, || {
                        readers::query_with_cache_deadline(&path, list_cache.then_some(deadline), query)
                    });
                    if let (Some(generation), Ok(_)) = (pressure, &result) {
                        readers::CACHE_PRESSURE.recovered(generation);
                        if readers::CACHE_PRESSURE.observed().is_none() {
                            ACTIVE_LISTS.changed.notify_waiters();
                        }
                    }
                    result
                })
            } else {
                open(&path).and_then(|mut db| query(&mut db))
            }
        })
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map_err(|err| {
            if standalone
                && matches!(
                    err.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                )
            {
                return ReadRefusal::Timeout.status(std::any::type_name::<F>());
            }
            eprintln!("shadow database read failed: {err}");
            StatusCode::INTERNAL_SERVER_ERROR
        })
    }
}

async fn views(State(db): State<Database>) -> ApiResult {
    db.read(|connection| {
        let mut stmt = connection.prepare(&format!(
            "SELECT {VIEW_COLUMNS} FROM CrontabViews ORDER BY position DESC"
        ))?;
        let rows = stmt
            .query_map([], record)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({"code":200,"data":rows}))
    })
    .await
}

#[derive(Deserialize)]
struct DetailQuery {
    log_path: String,
}

async fn detail(State(db): State<Database>, Query(query): Query<DetailQuery>) -> ApiResult {
    db.read(move |connection| {
        let mut stmt = connection.prepare(&format!(
            "SELECT {TASK_COLUMNS} FROM Crontabs WHERE log_path = ?1 LIMIT 1"
        ))?;
        let mut rows = stmt.query([query.log_path])?;
        Ok(match rows.next()? {
            Some(row) => json!({"code":200,"data":record(row)?}),
            None => json!({"code":200}),
        })
    })
    .await
}

// Apply only to the standalone HTTP process. Exporting MALLOC_* would
// also change the allocator policy of user commands and upgrade helpers.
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

fn main() -> Result<(), Box<dyn Error>> {
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--healthcheck")) {
        return http_probe::run();
    }
    #[cfg(target_os = "linux")]
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--supervise")) {
        return panel::native::supervisor::run().map_err(|e| e.to_string().into());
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
    if let Err(error) = &result && !panel::native::draining() {
        panel::operations::system::release::rollback(&error.to_string())
            .map_err(|e| e.to_string())?;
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
        return panel::operations::system::release::download::self_test()
            .map_err(|e| e.to_string().into());
    }
    if let [mode] = args.as_slice()
        && mode == "--stage-upgrade"
    {
        return panel::operations::system::release::download::run()
            .map_err(|e| e.to_string().into());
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
                "usage: qinglong-runtime-shadow [--panel] DATABASE | --http DATABASE PORT | --cron-slots | --native-scheduler DATABASE IDS | --recover-exits DATABASE | --execution-uuid | --init-apps DATABASE | --system-token DATABASE [--renew]".into(),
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
            panel::operations::system::release::boot().map_err(|e| e.to_string())?;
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
                    panel::operations::system::release::confirm(control)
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
