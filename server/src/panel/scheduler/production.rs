//! Persistent scheduler ownership, including direct replacement by an older image.
use super::{Result, Task, durable, now, spool::Spool};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::{
    collections::BTreeSet,
    env,
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Child, Command},
};

pub(super) fn enabled() -> bool {
    crate::bootstrap::enabled()
}

pub(super) fn check(db: &Connection) -> Result<()> {
    if !enabled() {
        if db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='RustCronProduction')",
            [],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(
                "persistent production scheduler requires the original startup mode".into(),
            );
        }
        return Ok(());
    }
    if !durable::enabled() || env::var_os("QL_RUST_BOOT_ID").is_none() {
        return Err("incomplete production scheduler configuration".into());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn bind_parent(parent: u32) -> io::Result<()> {
    // The parent may already have exited between fork and prctl.
    unsafe {
        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
            return Err(io::Error::last_os_error());
        }
        if libc::getppid() as u32 != parent {
            return Err(io::Error::other("scheduler parent changed"));
        }
    }
    Ok(())
}
#[cfg(not(target_os = "linux"))]
fn bind_parent(_: u32) -> io::Result<()> {
    Err(io::Error::other("production scheduling requires Linux"))
}

fn legacy_line(task: &Task) -> String {
    let rule = &task.rules[0];
    let mut escaped = String::new();
    for ch in task.command.chars() {
        if matches!(ch, '\\' | '\n' | '\r' | '#' | '%') {
            escaped.push_str(&format!("\\0{:03o}", ch as u32))
        } else {
            escaped.push(ch)
        }
    }
    format!(
        r#"{rule} QL_SYSTEM_DISPATCHED=$(date +\%s) QL_SYSTEM_RULE={} ID={} QL_TRIGGER_SOURCE=system bash "$QL_DIR/shell/system-cron.sh" --command-octal {}"#,
        crate::panel::compat::quote(rule),
        task.id,
        crate::panel::compat::quote(&escaped)
    )
}

// 2.23/2.24 wrote the exact generated task command without the revision
// or system-cron wrapper. Rebuild it from this transaction, never from the
// text in crontab.list. Older panels cannot acknowledge an online transfer.
fn known_plans(db: &Connection, offline: bool) -> Result<BTreeSet<String>> {
    let mut known = BTreeSet::new();
    for id in super::selection(db, "all", true)? {
        if let Some(task) = Task::load(db, id)?
            && super::spool::portable(&task)
        {
            known.insert(legacy_line(&task));
            if offline {
                let raw = task
                    .command
                    .strip_prefix(&format!("QL_CRON_REVISION={} ", task.revision))
                    .unwrap_or(&task.command);
                if !raw.contains(['\r', '\n']) {
                    known.insert(format!("{} {raw}", task.rules[0]));
                }
            }
        }
    }
    Ok(known)
}

// Compare whole lines, including command quoting and revision. Never parse or
// execute the command in an old spool. Preserve external entries byte-for-byte.
fn filter(text: &str, expected: &BTreeSet<String>, comment: bool) -> Result<String> {
    let mut keep = String::new();
    for line in text.split_inclusive('\n') {
        let s = line.trim_end_matches('\n');
        if expected.contains(s) {
            if comment {
                keep.push_str("# retired by Rust: ");
                keep.push_str(line)
            }
            continue;
        }
        if !s.trim_start().starts_with('#')
            && (s.contains("QL_TRIGGER_SOURCE=")
                || s.contains("system-cron.sh")
                || s.contains("QL_SYSTEM_RULE=")
                || s.contains("real_time=false no_tee=true ID="))
        {
            return Err("unrecognized Qinglong schedule; original crontab retained".into());
        }
        keep.push_str(line)
    }
    Ok(keep)
}
fn read(path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Ok(m) if m.is_file() && m.nlink() == 1 && m.len() <= 4 * 1024 * 1024 => {
            Ok(Some(fs::read_to_string(path)?))
        }
        _ => Err("unsafe or oversized crontab".into()),
    }
}
fn config(database: &Path) -> Result<PathBuf> {
    Ok(database
        .parent()
        .and_then(Path::parent)
        .ok_or("invalid database path")?
        .join("config/crontab.list"))
}

fn install_fence(tx: &Transaction) -> Result<()> {
    // Upgrade the original Rust-only fence once, atomically with acquisition.
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='trigger'
         AND name='RustCronFence' AND tbl_name='CronTriggers'
         AND instr(sql,'RustCronProduction')>0 AND instr(sql,'RustCronTransfer')=0)",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        tx.execute_batch("DROP TRIGGER RustCronFence")?;
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS RustCronProduction(
        id INTEGER PRIMARY KEY CHECK(id=1),directory TEXT NOT NULL,original TEXT,original_list TEXT,
        external TEXT NOT NULL, retired TEXT,installed TEXT,pending TEXT);
        CREATE TRIGGER IF NOT EXISTS RustCronFence BEFORE INSERT ON CronTriggers
        WHEN NEW.source='system' AND NEW.owner IS NOT 'rust-timer'
        AND EXISTS(SELECT 1 FROM RustCronProduction WHERE id=1)
        AND NOT EXISTS(SELECT 1 FROM RustCronTransfer WHERE id=1 AND phase='legacy')
        BEGIN SELECT RAISE(IGNORE); END;",
    )?;
    if cfg!(test) || crate::bootstrap::enabled() {
        tx.execute_batch(include_str!("../../db/sql/cold_node.sql"))?;
    }
    Ok(())
}

// Mark an orderly idle shutdown. A Rust restart without an intervening
// Node acknowledgement retains its original cursors.
pub(super) fn park(db: &mut Connection, check: impl FnOnce() -> Result<()>) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM CronTriggers WHERE state IN ('queued','running')
             OR resume_pending=1 OR exit_pending=1)
         OR EXISTS(SELECT 1 FROM RustSubscriptionQueue)
         OR EXISTS(SELECT 1 FROM RustDependencyQueue)
         OR NOT EXISTS(SELECT 1 FROM RustCronSpecial WHERE kind='once-mode' AND epoch='manual')
         OR NOT EXISTS(SELECT 1 FROM RustCronProduction WHERE id=1 AND pending IS NULL)",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        eprintln!("cold Node handback unavailable; resume Rust to drain pending work");
        return Ok(());
    }
    if tx.execute(
        "UPDATE RustCronTransfer SET phase='parked' WHERE id=1 AND phase='active'",
        [],
    )? != 1
    {
        return Err("unexpected ownership phase at shutdown".into());
    }
    // The registration witness was armed before the first dispatch. Never
    // depend on reaching this shutdown hook to let an old image recover.
    check()?;
    tx.commit()?;
    Ok(())
}

// Node republishes crontab.list under its scheduler lease. Only accept its
// generated commands for current database rows. Never replay an old Rust
// cursor through an interval already handled by the previous image.
fn resume_cold(tx: &Transaction, path: &Path, offline: bool) -> Result<()> {
    let phase: String = tx.query_row(
        "SELECT COALESCE((SELECT phase FROM RustCronTransfer WHERE id=1),'')",
        [],
        |r| r.get(0),
    )?;
    // Earlier images write the list but no CronPlanSwitches or confirmation.
    // An interrupted Rust cutover can also leave its own original list here.
    let unconfirmed = offline && phase == "active";
    if !unconfirmed && !matches!(phase.as_str(), "parked" | "legacy") {
        return Ok(());
    }
    let current = read(&config(path)?)?;
    let changed: bool = tx.query_row(
        "SELECT retired IS NOT ?1 FROM RustCronProduction WHERE id=1",
        [&current],
        |r| r.get(0),
    )?;
    if unconfirmed
        && (!changed
            || tx.query_row(
                "SELECT original_list IS ?1 FROM RustCronProduction WHERE id=1",
                [&current],
                |r| r.get::<_, bool>(0),
            )?)
    {
        return Ok(());
    }
    if changed {
        let text = current.as_deref().ok_or("missing Node plan")?;
        let known = known_plans(tx, offline)?;
        if unconfirmed
            && !text.lines().any(|line| {
                line.contains(" real_time=false no_tee=true ID=") && known.contains(line)
            })
        {
            return Err("unconfirmed historical Node plan".into());
        }
        let other = filter(text, &known, false)?;
        if other
            .lines()
            .any(|line| !line.trim().is_empty() && !line.starts_with('#'))
        {
            return Err("unexpected external command in Node plan".into());
        }
        let retired = filter(text, &known, true)?;
        tx.execute(
            "UPDATE RustCronProduction SET original_list=?1,retired=?2 WHERE id=1",
            params![text, retired],
        )?;
    }
    if phase == "legacy" || changed {
        tx.execute("DELETE FROM RustCronCursors", [])?;
    }
    Ok(())
}

// A fresh Debian container has no Alpine spool. Only discard the image's
// built-in periodic jobs, never user commands or an unsettled publication.
fn detach_alpine_spool(db: &Connection) -> Result<()> {
    let external: Option<String> = db
        .query_row(
            "SELECT external FROM RustCronProduction
             WHERE id=1 AND directory='/etc/crontabs' AND pending IS NULL",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let Some(text) = external else {
        return Ok(());
    };
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        if !matches!(
            fields.as_slice(),
            ["*/15", "*", "*", "*", "*", "run-parts", "/etc/periodic/15min"]
                | ["0", "*", "*", "*", "*", "run-parts", "/etc/periodic/hourly"]
                | ["0", "2", "*", "*", "*", "run-parts", "/etc/periodic/daily"]
                | ["0", "3", "*", "*", "6", "run-parts", "/etc/periodic/weekly"]
                | ["0", "5", "1", "*", "*", "run-parts", "/etc/periodic/monthly"]
        ) {
            return Err("cannot detach Alpine crond with external jobs".into());
        }
    }
    db.execute(
        "UPDATE RustCronProduction SET directory='',original=NULL,external='',installed=NULL WHERE id=1",
        [],
    )?;
    Ok(())
}

pub(super) fn withdraw(
    db: &Connection,
    path: &Path,
    spool: Option<&Spool>,
    offline: bool,
    check: impl FnOnce() -> Result<()>,
) -> Result<()> {
    if !enabled() {
        return durable::withdrawing(db);
    }
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let dir = spool
        .map(|s| s.directory().to_string_lossy().into_owned())
        .unwrap_or_default();
    // A legacy wrapper inserts a random ID *before* acquiring its permit.
    // Fence that insert in the same transaction that establishes our floor.
    install_fence(&tx)?;
    resume_cold(&tx, path, offline)?;
    if offline {
        // A *second* Node epoch may also have left work behind.
        super::takeover::adopt(&tx, path)?;
    }
    if tx.query_row("SELECT EXISTS(SELECT 1 FROM RustCronProduction)", [], |r| {
        r.get::<_, bool>(0)
    })? {
        if spool.is_none() && env::var("QL_RUST_AUTO_CROND").as_deref() == Ok("0") {
            detach_alpine_spool(&tx)?;
        }
        // An older Alpine preview defaulted to the internal timer. Only an
        // automatic first adoption may attach a spool to such a volume.
        if let Some(system) = spool
            && env::var("QL_RUST_AUTO_CROND").as_deref() == Ok("1")
            && tx.query_row(
                "SELECT directory='' AND pending IS NULL AND installed IS NULL FROM RustCronProduction WHERE id=1",
                [], |r| r.get::<_, bool>(0),
            )?
        {
            let original = system.read()?;
            let external = filter(original.as_deref().unwrap_or_default(), &known_plans(&tx, offline)?, false)?;
            check_external(&external)?;
            tx.execute("UPDATE RustCronProduction SET directory=?1,original=?2,external=?3 WHERE id=1", params![dir, original, external])?;
        }
        if !tx.query_row(
            "SELECT directory=?1 FROM RustCronProduction WHERE id=1",
            [&dir],
            |r| r.get::<_, bool>(0),
        )? {
            return Err("changed production crond directory".into());
        }
    } else {
        let known = known_plans(&tx, offline)?;
        let original = match spool {
            Some(s) => s.read()?,
            None => None,
        };
        let list = read(&config(path)?)?;
        let external = filter(original.as_deref().unwrap_or_default(), &known, false)?;
        let retired = list
            .as_deref()
            .map(|s| filter(s, &known, true))
            .transpose()?;
        check_external(&external)?;
        if tx.query_row("SELECT EXISTS(SELECT 1 FROM CronTriggers WHERE state IN ('queued','running') AND owner IS NOT 'rust-timer')",[],|r|r.get::<_,bool>(0))?{
            return Err("legacy jobs still draining".into())
        }
        tx.execute("INSERT INTO RustCronProduction(id,directory,original,original_list,external,retired) VALUES(1,?1,?2,?3,?4,?5)",params![dir,original,list,external,retired])?;
        // A newly acquired volume starts with Node's manual-only semantics.
        tx.execute(
            "INSERT OR IGNORE INTO RustCronSpecial VALUES('once-mode','manual')",
            [],
        )?;
        // Container entrypoint holds crond down until this transaction. The
        // old service may have already dispatched deterministic Node slots.
        let start = env::var("QL_RUST_START_AT")?.parse::<i64>()?;
        if start <= 0 || start > now() {
            return Err("invalid startup boundary".into());
        }
        tx.execute(
            "INSERT OR IGNORE INTO RustCronTransfer VALUES(1,'withdrawing',?1)",
            [start],
        )?;
    }
    // Sticky for this ownership epoch. A subsequent cold boot with the
    // opt-in unset must not silently discard pending timed submissions.
    if env::var("QL_RUST_ONCE_AT").as_deref() == Ok("1") {
        tx.execute("DELETE FROM RustCronSpecial WHERE kind='once-mode'", [])?;
    }
    durable::withdrawing(&tx)?;
    check()?;
    tx.commit()?;
    Ok(())
}

pub(super) fn retire(db: &Connection, path: &Path) -> Result<()> {
    if !enabled() {
        return Ok(());
    }
    let (before, after): (Option<String>, Option<String>) = db.query_row(
        "SELECT original_list,retired FROM RustCronProduction WHERE id=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let list = config(path)?;
    let current = read(&list)?;
    if current == after {
        return Ok(());
    }
    if current != before {
        return Err("crontab.list changed during cutover".into());
    }
    let dir = list.parent().ok_or("missing crontab directory")?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(after.ok_or("missing retired plan")?.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(&list)?;
    File::open(dir)?.sync_all()?;
    Ok(())
}

fn check_external(text: &str) -> Result<()> {
    if text.contains(super::spool::MARKER.trim_end()) || text.contains("/.pulse-") {
        return Err("untracked managed spool".into());
    }
    Ok(())
}

// Preserve hand-edited external lines only when the complete last managed
// block is still present, including every pulse. Never interpret shell text.
fn external_edit(current: &str, installed: &str) -> Result<String> {
    let marker = super::spool::MARKER;
    let start = installed
        .find(marker)
        .ok_or("missing installed pulse block")?;
    // The pre-rename snapshot may already have external lines appended
    // after the pulses. Only the recorded marker and pulses are managed.
    let pulses = &installed[start + marker.len()..];
    let len: usize = pulses
        .split_inclusive('\n')
        .take_while(|line| line.contains("/.pulse-"))
        .map(str::len)
        .sum();
    let (before, after) = current
        .split_once(&installed[start..start + marker.len() + len])
        .ok_or("modified managed crontab")?;
    if !before.is_empty() && !before.ends_with('\n') {
        return Err("invalid managed crontab boundary".into());
    }
    let external = format!("{before}{after}");
    check_external(&external)?;
    filter(&external, &BTreeSet::new(), false)
}

pub(super) fn unmanaged_plan(text: &str) -> Result<String> {
    check_external(text)?;
    filter(text, &BTreeSet::new(), false)
}

// Explicit import is the only operation that may adopt a fully replaced
// user crontab. Never accept stale Qinglong wrappers or partial pulse blocks.
pub(super) fn import_external(db: &Connection, source: &str, keep: &str) -> Result<String> {
    filter(source, &BTreeSet::new(), false)?;
    if source.contains(super::spool::MARKER) {
        let installed: String = db.query_row(
            "SELECT installed FROM RustCronProduction WHERE id=1 AND pending IS NULL",
            [],
            |r| r.get(0),
        )?;
        external_edit(source, &installed)?;
        return external_edit(keep, &installed);
    }
    check_external(source)?;
    Ok(keep.to_owned())
}

// A live edit may only extend an intact managed block. On startup the
// container can also have a fresh spool, or either side of a pending rename.
pub(super) fn external_plan(
    db: &Connection,
    current: Option<&str>,
    startup: bool,
) -> Result<String> {
    let (external, original, installed, pending): (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = db.query_row(
        "SELECT external, original, installed,pending FROM RustCronProduction WHERE id=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    if current == installed.as_deref() && installed.is_some()
        || startup
            && (current.is_none()
                || current == original.as_deref()
                || current == pending.as_deref())
    {
        return Ok(external);
    }
    let current = current.ok_or("missing root plan")?;
    // A concurrent external edit can abort publication after the intent
    // commit but before rename. In that case the old pulses are still live.
    // Never splice fragments from the two versions into one accepted block.
    if let Some(old) = installed.as_deref()
        && let Ok(edited) = external_edit(current, old)
    {
        let previous = external_edit(old, old)?;
        if previous != external && previous.strip_suffix('\n') != Some(external.as_str()) {
            // Import has transferred lines to panel tasks. Adopting the old
            // external text here would run those commands a second time.
            return Err("root plan changed during transfer".into());
        }
        return Ok(edited);
    }
    external_edit(current, pending.as_deref().ok_or("unrecognized root plan")?)
}

pub(super) fn publish(db: &Connection, spool: &Spool, pulses: &str) -> Result<()> {
    let current = spool.read()?;
    let external = external_plan(db, current.as_deref(), true)?;
    let mut text = external.clone();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n')
    }
    text.push_str(pulses);
    // Ordinary seconds-based edits need no crond reload. Skip the two
    // metadata commits and fsync only for a verified, fully published plan.
    // A pending rename still needs verification and re-notification.
    if current.as_ref() == Some(&text)
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM RustCronProduction WHERE id=1
             AND pending IS NULL AND installed=?1 AND external=?2)",
            params![text, external],
            |r| r.get::<_, bool>(0),
        )?
        && spool.read()? == current
    {
        return Ok(());
    }
    // Both sides of the atomic rename are valid recovery images. A second
    // interruption must not erase the only record of the on-disk version.
    db.execute(
        "UPDATE RustCronProduction SET installed=?1,pending=?2,external=?3 WHERE id=1",
        params![current, text, external],
    )?;
    if current.as_ref() != Some(&text) {
        spool.write_if("root", &text, || {
            if spool.read()? != current {
                return Err("root plan changed".into());
            }
            Ok(())
        })?;
    }
    if spool.read()?.as_ref() != Some(&text) {
        return Err("root plan verification failed".into());
    }
    spool.write("cron.update", "root\n")?;
    db.execute(
        "UPDATE RustCronProduction SET installed=pending,pending=NULL WHERE id=1",
        [],
    )?;
    Ok(())
}

pub(super) struct Daemon {
    child: Child,
    exit: Option<tokio::io::unix::AsyncFd<File>>,
}

#[cfg(target_os = "linux")]
fn watch_exit(child: &Child) -> Option<tokio::io::unix::AsyncFd<File>> {
    use std::os::fd::FromRawFd;
    // SAFETY: the unreaped child still owns this PID. pidfd_open returns
    // a new descriptor, never borrowed from Child.
    let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, child.id(), 0u32) };
    if raw < 0 {
        return None;
    }
    // SAFETY: sole ownership moves from the syscall to File, then to AsyncFd.
    let fd = unsafe { File::from_raw_fd(raw as i32) };
    unsafe { tokio::io::unix::AsyncFd::register(fd).ok() }
}

impl Daemon {
    pub(super) fn launch(spool: &Spool) -> Result<Self> {
        use std::os::unix::process::CommandExt;
        let mut cmd = Command::new("crond");
        let pid = std::process::id();
        cmd.arg("-f").arg("-c").arg(spool.directory());
        // Only the liveness check and prctl are used on the successful path.
        unsafe {
            cmd.pre_exec(move || bind_parent(pid));
        }
        let child = cmd.spawn()?;
        #[cfg(target_os = "linux")]
        let exit = watch_exit(&child);
        #[cfg(not(target_os = "linux"))]
        let exit = None;
        Ok(Self { child, exit })
    }
    pub(super) fn alive(&mut self) -> Result<bool> {
        Ok(self.child.try_wait()?.is_none())
    }
    pub(super) fn polling(&self) -> bool {
        self.exit.is_none()
    }
    pub(super) async fn exited(&mut self) {
        let Some(fd) = &self.exit else {
            return std::future::pending().await;
        };
        // The main loop still calls try_wait and owns reaping/relaunch.
        // Fall back to the original 250 ms tick if readiness fails.
        let failed = fd.readable().await.is_err();
        if failed {
            self.exit = None;
        }
    }
}
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod cold_tests {
    use super::*;

    fn database() -> Result<Connection> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("../../db/sql/panel_schema.sql"))?;
        db.execute_batch(
            "CREATE TABLE RustDependencyQueue(id);
             CREATE TABLE RustSubscriptionQueue(id);
             CREATE TABLE RustCronTransfer(id INTEGER PRIMARY KEY,phase TEXT,since INTEGER);
             CREATE TABLE RustCronSpecial(kind TEXT,epoch TEXT);
             INSERT INTO RustCronTransfer VALUES(1,'active',1);
             INSERT INTO RustCronSpecial VALUES('once-mode','manual');
             CREATE TRIGGER RustCronFence BEFORE INSERT ON CronTriggers
               WHEN NEW.source='system' AND EXISTS(SELECT 1 FROM RustCronProduction WHERE id=1)
               BEGIN SELECT RAISE(IGNORE); END;",
        )?;
        let tx = db.transaction()?;
        install_fence(&tx)?;
        tx.execute(
            "INSERT INTO RustCronProduction(id,directory,external) VALUES(1,'','')",
            [],
        )?;
        tx.commit()?;
        Ok(db)
    }

    const LEGACY: &str = "INSERT INTO CronTriggers(id,cron_id,source,owner,state,observed_at) VALUES(hex(randomblob(16)),1,'system','legacy','queued',1)";

    #[test]
    fn default_spool_only() -> Result<()> {
        let db = database()?;
        db.execute("UPDATE RustCronProduction SET directory='/custom',installed='old'", [])?;
        detach_alpine_spool(&db)?;
        db.execute("UPDATE RustCronProduction SET directory='/etc/crontabs',pending='writing' WHERE directory='/custom'", [])?;
        detach_alpine_spool(&db)?;
        db.execute("UPDATE RustCronProduction SET pending=NULL,external='0 2 * * * run-parts /etc/periodic/daily && custom'", [])?;
        assert!(detach_alpine_spool(&db).is_err());
        db.execute("UPDATE RustCronProduction SET external='# default\n0 2 * * * run-parts /etc/periodic/daily' WHERE installed='old'", [])?;
        detach_alpine_spool(&db)?;
        assert!(db.query_row(
            "SELECT directory='' AND installed IS NULL AND external='' FROM RustCronProduction",
            [],
            |r| r.get::<_, bool>(0),
        )?);
        Ok(())
    }

    #[test]
    fn recover_external_edits_for_either_side_of_rename() -> Result<()> {
        let db = database()?;
        let marker = super::super::spool::MARKER;
        let first = "* * * * * : > /etc/crontabs/.pulse-1\n";
        let second = "0 0 * * * : > /etc/crontabs/.pulse-2\n";
        let old = format!("{marker}{first}# user\n");
        let new = format!("# user\n{marker}{first}{second}");
        db.execute(
            "UPDATE RustCronProduction SET installed=?1, pending=?2, external=?3",
            params![old, new, "# user\n"],
        )?;
        for startup in [true, false] {
            for live in [&old, &new] {
                let edited = format!("{live}# added\n");
                assert_eq!(
                    external_plan(&db, Some(&edited), startup)?,
                    "# user\n# added\n"
                );
            }
            for damaged in [
                format!("{marker}{second}"),
                format!("{old}{new}"),
                format!("{old}* * * * * bash system-cron.sh\n"),
            ] {
                assert!(external_plan(&db, Some(&damaged), startup).is_err());
            }
        }
        db.execute("UPDATE RustCronProduction SET external=''", [])?;
        let changed = format!("{old}# concurrent\n");
        assert!(external_plan(&db, Some(&changed), true).is_err());
        Ok(())
    }

    #[test]
    fn pre_wrapper_plan_requires_offline_and_exact_current_command() -> Result<()> {
        let db = database()?;
        db.execute(
            "INSERT INTO Crontabs(id,name,command,schedule,recovery_from,createdAt,updatedAt)
             VALUES(7,'old','task check.sh','* * * * *',456,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
            [],
        )?;
        let old = "* * * * * real_time=false no_tee=true ID=7 task check.sh\n";
        assert!(filter(old, &known_plans(&db, false)?, false).is_err());
        let known = known_plans(&db, true)?;
        assert_eq!(filter(old, &known, false)?, "");
        assert!(filter(&old.replace("check", "other"), &known, false).is_err());
        assert!(filter(&old.replace("ID=7", "ID=8"), &known, false).is_err());
        assert!(filter(&old.replace("* * * * *", "0 * * * *"), &known, false).is_err());
        Ok(())
    }

    #[test]
    fn only_confirmed_node_plans_can_dispatch_after_clean_stop() -> Result<()> {
        let mut db = database()?;
        db.execute(
            "INSERT INTO CronSystemPlans(id,staged,zone,rules) VALUES(1,1,'UTC','[]')",
            [],
        )?;
        // Staging is not an acknowledgement, including after a crash.
        assert_eq!(db.execute(LEGACY, [])?, 0);
        park(&mut db, || Ok(()))?;
        db.execute(
            "INSERT INTO CronSystemPlans(id,staged,zone,rules) VALUES(2,2,'UTC','[]')",
            [],
        )?;
        assert_eq!(db.execute(LEGACY, [])?, 0);
        db.execute("UPDATE CronSystemPlans SET confirmed=2 WHERE id=1", [])?;
        assert_eq!(db.execute(LEGACY, [])?, 0);
        db.execute("UPDATE CronSystemPlans SET confirmed=2 WHERE id=2", [])?;
        assert_eq!(db.execute(LEGACY, [])?, 1);
        db.execute("UPDATE RustCronTransfer SET phase='withdrawing'", [])?;
        assert_eq!(db.execute(LEGACY, [])?, 0);
        Ok(())
    }

    #[test]
    fn failed_lease_and_unfinished_work_keep_fence_closed() -> Result<()> {
        let mut db = database()?;
        assert!(park(&mut db, || Err("lost lease".into())).is_err());
        for pending in [
            "INSERT INTO CronTriggers(id,cron_id,state,source,observed_at) VALUES('run',1,'running','manual',1)",
            "INSERT INTO CronTriggers(id,cron_id,state,source,observed_at,resume_pending) VALUES('run',1,'skipped','node',1,1)",
            "INSERT INTO RustSubscriptionQueue VALUES(1)",
            "INSERT INTO RustDependencyQueue VALUES(1)",
            "DELETE FROM RustCronSpecial",
        ] {
            let mut db = database()?;
            db.execute(pending, [])?;
            park(&mut db, || Ok(()))?;
            db.execute(
                "INSERT INTO CronSystemPlans(id,staged,zone,rules) VALUES(1,1,'UTC','[]')",
                [],
            )?;
            // Staging is not an acknowledgement, including after a crash.
            assert_eq!(db.execute(LEGACY, [])?, 0);
            assert_eq!(
                db.query_row("SELECT phase FROM RustCronTransfer", [], |r| r
                    .get::<_, String>(0))?,
                "active"
            );
        }
        Ok(())
    }

    #[test]
    fn legacy_permits_before_and_after_confirmation_are_distinct() -> Result<()> {
        let db = database()?;
        db.execute_batch(
            "INSERT INTO Crontabs(id,status,createdAt,updatedAt) VALUES(1,1,1,1);
             INSERT INTO CronTriggers(id,cron_id,source,owner,state,scheduled_at,observed_at)
                VALUES('a',1,'system','rust-timer','queued',60000,1),
                      ('b',1,'system','rust-timer','queued',120000,2),
                      ('c',1,'system','rust-timer','queued',180000,3);
             INSERT INTO CronManualSubmissions SELECT id,'rust-slot:'||id,'{}' FROM CronTriggers;
             UPDATE CronTriggers SET state='running',started_at=180001 WHERE id='c';
             INSERT INTO CronConcurrencyLeases VALUES('a','key','node',NULL);
             UPDATE CronTriggers SET state='running',started_at=190001 WHERE id='a';
             INSERT INTO CronSystemPlans(id,staged,zone,rules) VALUES(1,1,'UTC','[]');
             UPDATE CronSystemPlans SET confirmed=2 WHERE id=1;",
        )?;
        let token = || {
            db.query_row("SELECT queued_token FROM Crontabs", [], |r| {
                r.get::<_, String>(0)
            })
        };
        assert_eq!(token()?, "rust-slot:a");
        assert_eq!(
            db.query_row("SELECT count(*) FROM CronManualSubmissions", [], |r| r
                .get::<_, i64>(0))?,
            2
        );
        assert_eq!(
            db.query_row(
                "SELECT owner||state FROM CronTriggers WHERE id='a'",
                [],
                |r| r.get::<_, String>(0)
            )?,
            "httprunning"
        );
        assert_eq!(
            db.query_row("SELECT state FROM CronTriggers WHERE id='c'", [], |r| {
                r.get::<_, String>(0)
            })?,
            "unknown"
        );
        db.execute_batch(
            "UPDATE Crontabs SET status=1,queued_token=NULL;
             INSERT INTO CronConcurrencyLeases VALUES('b','key2','node',NULL);",
        )?;
        assert_eq!(token()?, "rust-slot:b");
        let dispatch =
            "INSERT INTO CronTriggers(id,cron_id,source,owner,state,observed_at,system_dispatch_at)
                        VALUES('busybox',1,'system','legacy','queued',1,?1)";
        assert_eq!(db.execute(dispatch, [60010])?, 0);
        assert_eq!(db.execute(dispatch, [120020])?, 0);
        // Old Node first reserves a random trigger and only then UPSERTs
        // the same ID with its BusyBox dispatch timestamp.
        db.execute_batch(
            "INSERT INTO CronTriggers(id,cron_id,source,state,owner,observed_at)
             VALUES('late',1,'system','queued','crond:old',190001);
             INSERT INTO CronConcurrencyLeases VALUES('late','late-key','crond:old','original');",
        )?;
        let claim = "INSERT INTO CronTriggers(id,cron_id,source,state,owner,observed_at,
                     system_dispatch_at,command_identity)
                     VALUES('late',1,'system','queued','crond:old',190001,60010,?1)
                     ON CONFLICT(id) DO UPDATE SET command_identity=excluded.command_identity";
        let pending = || {
            db.query_row(
                "SELECT count(*) FROM CronConcurrencyLeases WHERE trigger_id='late'",
                [],
                |r| r.get::<_, i64>(0),
            )
        };
        assert_eq!(db.execute(claim, ["wrong"])?, 0);
        assert_eq!(pending()?, 1);
        assert_eq!(db.execute(claim, ["original"])?, 0);
        assert_eq!(pending()?, 0);
        assert!(db.query_row(
            "SELECT state='skipped' AND reason='overlap' AND started_at IS NULL
             FROM CronTriggers WHERE id='late'",
            [],
            |r| r.get::<_, bool>(0),
        )?);
        assert_eq!(db.execute(dispatch, [240030])?, 1);
        Ok(())
    }
}

#[test]
fn preserves_only_external_crontab_edits() {
    let block = format!(
        "{}* * * * * : > /etc/crontabs/.pulse-7\n",
        super::spool::MARKER
    );
    let installed = format!("# keep\n{block}");
    let added = "* * * * * date >> /tmp/log\n";
    assert_eq!(
        external_edit(&format!("{installed}{added}"), &installed).unwrap(),
        format!("# keep\n{added}")
    );
    assert_eq!(
        external_edit(&format!("{added}{block}"), &installed).unwrap(),
        added
    );
    for bad in [
        installed.replace("pulse-7", "pulse-8"),
        format!("{block}{block}"),
        format!("# {block}"),
        format!("{block}* * * * * bash system-cron.sh\n"),
        format!("{block}* * * * * : > /etc/crontabs/.pulse-8\n"),
    ] {
        assert!(external_edit(&bad, &installed).is_err());
    }
}
