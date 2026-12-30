//! First start and reopen for the foreground panel. The schema is a
//! snapshot of develop after sequelize.sync() and migrateSchema().
mod migrations;
mod paths;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use serde_json::{Value, json};
use std::{env, error::Error, fs, path::Path, time::Duration};

pub(crate) static PANEL: std::sync::OnceLock<()> = std::sync::OnceLock::new();

pub(crate) fn enabled() -> bool {
    PANEL.get().is_some()
}

pub(crate) enum Target {
    Live,
    Staged,
}

pub(crate) fn prepare(path: &Path, target: Target) -> Result<(), Box<dyn Error>> {
    if env::var("JWT_SECRET").map_or(true, |s| s.is_empty()) {
        return Err("missing standalone panel settings".into());
    }
    let data = path
        .parent()
        .and_then(Path::parent)
        .ok_or("missing data directory")?;
    if !data.join("config/.rust-scheduler").is_dir() {
        return Err("missing ownership marker".into());
    }
    if !Path::new(&env::var("QL_DIR")?)
        .join("static/dist/index.html")
        .is_file()
    {
        return Err("missing built UI".into());
    }
    prepare_database(path, data, target, false)
}

fn prepare_database(path: &Path, data: &Path, target: Target, preflight: bool) -> Result<(), Box<dyn Error>> {
    let cache = path.with_file_name("keyv.sqlite");
    let absent = |file: &Path| matches!(
        file.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound
    );
    let empty = |file: &Path| absent(file) || file.symlink_metadata().is_ok_and(|m| m.is_file() && m.len() == 0);
    let live = matches!(target, Target::Live);
    let allow_seed = live && !preflight && empty(path) && empty(&cache);
    let recover = (preflight || live) && absent(&cache);
    // Don't attach a new file to a journal from another database.
    for file in [path, &cache] {
        if !absent(file) && !file.symlink_metadata()?.is_file() {
            return Err("unsafe database path".into());
        }
        if empty(file) && ["-wal", "-shm", "-journal"].iter().any(|suffix| {
            !absent(&file.with_extension(format!("sqlite{suffix}")))
        }) {
            return Err("orphaned database journal".into());
        }
    }
    let mut db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute(
        "ATTACH DATABASE ?1 AS cache",
        [path
            .with_file_name("keyv.sqlite")
            .to_str()
            .ok_or("invalid path")?],
    )?;
    db.execute_batch("PRAGMA main.synchronous=EXTRA;PRAGMA cache.synchronous=EXTRA;")?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for sql in ["PRAGMA main.journal_mode", "PRAGMA cache.journal_mode"] {
        let mode: String = tx.query_row(sql, [], |r| r.get(0))?;
        if !matches!(mode.as_str(), "delete" | "truncate" | "persist") {
            return Err("unsupported database journal".into());
        }
    }
    let fresh = tx.query_row(
        "SELECT count(*) FROM main.sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
        [],
        |r| r.get::<_, i64>(0),
    )? == 0;
    let mut seed = None;
    if fresh {
        if preflight {
            return Err("existing volume has no panel schema".into());
        }
        if tx.query_row(
            "SELECT count(*) FROM cache.sqlite_master WHERE type='table'",
            [],
            |r| r.get::<_, i64>(0),
        )? > 0
        {
            return Err("incomplete data volume, refusing account reset".into());
        }
        let file = data.join("config/auth.json");
        match fs::symlink_metadata(&file) {
            Ok(_) if allow_seed => {
                seed = Some(read_account(&data.join("config"))?);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err("incomplete data volume, refusing account reset".into()),
        }
        tx.execute_batch(include_str!("db/sql/panel_schema.sql"))?;
    } else {
        migrations::upgrade(&tx)?;
    }
    tx.prepare(&format!(
        "SELECT {} FROM Crontabs LIMIT 0",
        super::TASK_COLUMNS
    ))?;
    tx.prepare(&format!(
        "SELECT {} FROM CrontabViews LIMIT 0",
        super::VIEW_COLUMNS
    ))?;
    tx.prepare("SELECT id,owner,counted FROM CronTriggers LIMIT 0")?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS cache.keyv(key VARCHAR(255) PRIMARY KEY,value TEXT)",
    )?;
    let auth: Option<String> = tx
        .query_row(
            "SELECT info FROM Auths WHERE type='authConfig' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let mut auth: Value = match auth {
        Some(raw) => serde_json::from_str(&raw)?,
        None if fresh => seed.unwrap_or_else(|| json!({"username":"admin","password":"admin"})),
        _ => return Err("missing account on existing volume".into()),
    };
    if !auth["username"].is_string() || !auth["password"].is_string() {
        return Err("invalid account".into());
    }
    if recover && !fresh {
        if auth["username"].as_str().unwrap_or_default().trim().is_empty()
            || auth["password"].as_str().unwrap_or_default().trim().is_empty()
            || (auth["username"] == "admin" && auth["password"] == "admin")
        {
            return Err("cannot recover an uninitialized account".into());
        }
        super::panel::reset_sessions(&mut auth);
        if tx.execute(
            "UPDATE Auths SET info=?1,updatedAt=CURRENT_TIMESTAMP WHERE type='authConfig'",
            [auth.to_string()],
        )? != 1 {
            return Err("ambiguous account on existing volume".into());
        }
        if preflight {
            eprintln!("Missing keyv.sqlite: recovering account from primary and revoking sessions");
        }
    }
    for (kind, v) in [
        ("authConfig", auth.to_string()),
        ("systemConfig", "{}".into()),
        ("notification", "{}".into()),
    ] {
        tx.execute("INSERT INTO Auths(type,info,createdAt,updatedAt) SELECT ?1,?2,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP WHERE NOT EXISTS(SELECT 1 FROM Auths WHERE type=?1)",[kind,&v])?;
    }
    if fresh || recover {
        tx.execute(
            "INSERT INTO cache.keyv(key,value) VALUES('keyv:authInfo',?1)",
            [json!({"value":auth,"expires":null}).to_string()],
        )?;
    } else {
        // Never overwrite a logout, a rotation or an expiry on a live volume.
        let raw: String = tx.query_row(
            "SELECT value FROM cache.keyv WHERE key='keyv:authInfo'",
            [],
            |r| r.get(0),
        ).optional()?.ok_or("missing Keyv account snapshot; recover the stopped Node volume first")?;
        let envelope: Value = serde_json::from_str(&raw)?;
        if !super::panel::matching_snapshot(&auth, &envelope)? {
            return Err("inconsistent account snapshots".into());
        }
    }
    tx.execute("INSERT OR IGNORE INTO CrontabViews(name,type,position,createdAt,updatedAt) SELECT '全部任务',1,2250000000000000,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP WHERE NOT EXISTS(SELECT 1 FROM CrontabViews WHERE name='全部任务')",[])?;
    if !fresh && matches!(target, Target::Live) {
        paths::restore(&tx, data)?;
    }
    // Only the owner of the live volume may replace task inputs. Restoring a
    // backup also prepares a candidate database while current tasks can run.
    match target {
        Target::Live => super::panel::data::publish_startup(tx).map_err(|e| e.to_string())?,
        Target::Staged => tx.commit()?,
    }
    drop(db);
    if live && crate::startup::log::previous_phase().is_none() {
        use crate::startup::log;
        if fresh {
            log::info("数据库初始化完成", "Database initialized");
        } else {
            log::info("数据库检查及迁移完成", "Database checks and migrations complete");
            if recover {
                log::warn("已从主库恢复账号缓存，旧登录会话已失效", "Account cache recovered from primary, previous sessions revoked");
            }
        }
    }
    super::panel::system_command(path, true, false).map_err(|e| e.to_string())?;
    for dir in [
        "scripts",
        "log",
        "upload",
        "syslog",
        "config",
        "repo",
        "bak",
        "dep_cache",
        "preload",
    ] {
        fs::create_dir_all(data.join(dir))?;
    }
    Ok(())
}

/// Offline check. Never let SQLite open the source or create journals on it.
pub(crate) fn preflight(data: &Path) -> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::OpenOptionsExt;
    if data.join(".rust-restore-pending").try_exists()? {
        return Err("complete the pending restore before migration".into());
    }
    let source = data.join("db");
    if !source.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err("missing or unsafe db directory; legacy auth.json alone is insufficient".into());
    }
    let scratch = tempfile::tempdir()?;
    let db = scratch.path().join("db");
    fs::create_dir(&db)?;
    for name in ["database.sqlite", "keyv.sqlite"] {
        let missing = name == "keyv.sqlite" && matches!(
            source.join(name).symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound
        );
        for suffix in ["-wal", "-journal", "-shm"] {
            match source.join(format!("{name}{suffix}")).symlink_metadata() {
                Ok(m) if !missing && m.is_file() && m.len() == 0 => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                _ => return Err(format!("unsettled {name}{suffix}; recover and stop the source first").into()),
            }
        }
        if missing {
            continue;
        }
        let mut input = fs::OpenOptions::new().read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(source.join(name)).map_err(|_| format!("missing or unreadable db/{name}"))?;
        if !input.metadata()?.is_file() || input.metadata()?.len() == 0 {
            return Err(format!("invalid db/{name}").into());
        }
        let copy = db.join(name);
        let mut output = fs::File::create_new(&copy)?;
        std::io::copy(&mut input, &mut output)?;
        drop(output);
        let check = Connection::open(&copy)?;
        check.execute_batch("PRAGMA trusted_schema=OFF")?;
        if check.query_row("PRAGMA quick_check(1)", [], |row| row.get::<_, String>(0))? != "ok" {
            return Err(format!("invalid SQLite database: {name}").into());
        }
    }
    prepare_database(&db.join("database.sqlite"), scratch.path(), Target::Staged, true)
}

// Accept projected Secret links only when the opened file stays within config.
// Validate the descriptor before reading, even if a link changes during open.
fn read_account(config: &Path) -> Result<Value, Box<dyn Error>> {
    use std::{io::Read, os::unix::{fs::OpenOptionsExt, io::AsRawFd}};
    if !config.symlink_metadata()?.is_dir() {
        return Err("unsafe config directory".into());
    }
    let root = config.canonicalize()?;
    let file = fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(root.join("auth.json"))?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > 16384
        || !fs::canonicalize(format!("/proc/self/fd/{}", file.as_raw_fd()))?.starts_with(&root)
    {
        return Err("unsafe account file".into());
    }
    let mut bytes = Vec::new();
    file.take(16385).read_to_end(&mut bytes)?;
    if bytes.len() > 16384 {
        return Err("oversize account file".into());
    }
    demo_credentials(&bytes)
}

fn demo_credentials(bytes: &[u8]) -> Result<Value, Box<dyn Error>> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Credentials {
        username: String,
        password: String,
    }
    let Credentials { username, password } =
        serde_json::from_slice(bytes).map_err(|_| "invalid account file")?;
    if username.trim().is_empty()
        || password.trim().is_empty()
        || (username == "admin" && password == "admin")
    {
        return Err("unsafe account".into());
    }
    Ok(json!({ "username": username, "password": password }))
}

#[test]
fn demo_credentials_are_not_sessions() {
    assert!(demo_credentials(br#"{"username":"visitor","password":"example"}"#).is_ok());
    for raw in [
        "",
        r#"{"username":"admin","password":"admin"}"#,
        r#"{"username":"visitor","password":" "}"#,
        r#"{"username":"visitor","password":"pw","token":"old"}"#,
        r#"{"username":"visitor","password":"a","password":"b"}"#,
    ] {
        assert!(demo_credentials(raw.as_bytes()).is_err());
    }
}
