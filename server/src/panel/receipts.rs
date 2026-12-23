//! Read supervisor evidence under a database write transaction. No file is
//! reclaimed until COMMIT. A killed collector leaves a Node-readable name.
use super::{files, scripts::Directory};
use ring::digest::{SHA256, digest};
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

mod launch_recovery;
pub(super) use launch_recovery::dead_owner;
mod settlement;
pub(crate) use settlement::interrupted_cli;
pub(in crate::panel) use settlement::{record_stats, shell_exit};

pub(in crate::panel) fn script_sample(id: &str) -> Option<i64> {
    sample(id).map(|v| v.time)
}
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Exit {
    outcome: String,
    time: i64,
}
impl Exit {
    fn code(&self) -> Option<i64> {
        self.outcome.parse().ok()
    }
    fn signal(&self) -> Option<&str> {
        self.code().is_none().then_some(&self.outcome)
    }
    fn checksum(&self, id: &str) -> String {
        let tuple = json!([id, self.code(), self.signal(), self.time]);
        data_encoding::HEXLOWER.encode(digest(&SHA256, tuple.to_string().as_bytes()).as_ref())
    }
    fn valid(&self) -> bool {
        (1..=8_640_000_000_000_000).contains(&self.time)
            && (self
                .code()
                .is_some_and(|c| (0..=255).contains(&c) && c.to_string() == self.outcome)
                || self.outcome.strip_prefix("SIG").is_some_and(|s| {
                    !s.is_empty()
                        && s.bytes()
                            .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
                }))
    }
}
pub(in crate::panel) fn valid_id(s: &str) -> bool {
    (1..=120).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
#[cfg(target_os = "linux")]
pub(in crate::panel) fn sync_publication(dir: &Path) -> io::Result<()> {
    fs::File::open(dir)?.sync_all()?;
    fs::File::open(dir.parent().ok_or(io::ErrorKind::InvalidInput)?)?.sync_all()
}

#[cfg(target_os = "linux")]
pub(in crate::panel) struct Publication<'a> {
    id: &'a str,
    prefix: String,
    pub(in crate::panel) body: String,
}

#[cfg(target_os = "linux")]
impl<'a> Publication<'a> {
    pub(in crate::panel) fn new(id: &'a str, outcome: String, time: i64) -> Result<Self> {
        let exit = Exit { outcome, time };
        if !valid_id(id) || !exit.valid() {
            return Err("invalid supervisor exit".into());
        }
        let checksum = exit.checksum(id);
        let prefix = format!(".pending.{id}.full-{}-{time}-{checksum}-", exit.outcome);
        let body = json!({"code":exit.code(),"signal":exit.signal(),"time":time,
            "version":1,"checksum":checksum})
        .to_string();
        Ok(Self { id, prefix, body })
    }

    pub(in crate::panel) fn publish(&self, dir: &Path) -> io::Result<()> {
        use std::io::Write;
        // Collectors exclusively lock the database directory through
        // commit and retirement. Finish one publication under a shared
        // lock so a wave of independent exits cannot invalidate every scan.
        // A stale external lock must not indefinitely delay durable proof.
        let parent = fs::File::open(dir.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        let start = std::time::Instant::now();
        while let Err(fs::TryLockError::WouldBlock) = parent.try_lock_shared() {
            if start.elapsed() >= std::time::Duration::from_millis(40) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let mut builder = tempfile::Builder::new();
        builder.prefix(&self.prefix).rand_bytes(16);
        // A complete, checksummed empty name survives an interrupted or
        // out-of-space JSON write. Both formats are readable by develop.
        let marker = builder.tempfile_in(dir)?;
        marker.keep().map_err(|e| e.error)?;
        sync_publication(dir)?;
        let canonical = || -> io::Result<()> {
            let (mut file, name) = builder.tempfile_in(dir)?.keep().map_err(|e| e.error)?;
            file.write_all(self.body.as_bytes())?;
            file.sync_all()?;
            match fs::hard_link(name, dir.join(self.id)) {
                Ok(()) => fs::File::open(dir)?.sync_all(),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::AlreadyExists | io::ErrorKind::NotFound
                    ) =>
                {
                    Ok(())
                }
                Err(e) => Err(e),
            }
        };
        match canonical() {
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT)) => Ok(()),
            result => result,
        }
    }
}

// The marker remains replayable if the database is busy or the owner is
// already collecting it. Never retire a receipt from its own supervisor.
#[cfg(target_os = "linux")]
impl Publication<'_> {
    pub(in crate::panel) fn report(
        &self,
        dir: &Path,
        birth: &str,
        published: bool,
    ) -> Result<bool> {
        let root = dir.parent().ok_or("missing database directory")?;
        if dir.file_name() != Some("cron-exits".as_ref()) {
            return Err("invalid receipt path".into());
        }
        let Some((exit, true)) = decode(self.id, self.body.as_bytes()) else {
            return Err("invalid receipt".into());
        };
        let mut db = Connection::open_with_flags(
            root.join("database.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(std::time::Duration::from_secs(2))?;
        db.execute_batch("PRAGMA synchronous=EXTRA; PRAGMA foreign_keys=ON;")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let owned = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM CronTriggers WHERE id=?1 AND owner='rust-timer'
             AND command_identity=?2 AND started_at<=?3)",
            rusqlite::params![self.id, birth, exit.time],
            |r| r.get::<_, bool>(0),
        )?;
        if !owned {
            return Ok(false);
        }
        let mut proof = Evidence {
            verified: BTreeSet::from([exit]),
            sample: script_sample(self.id),
            ..Default::default()
        };
        // Include conflicting durable observations exactly as on panel recovery.
        // An inaccessible receipt directory is itself a reason for direct reporting.
        let _guard = collector(root)?;
        match scan(root) {
            Ok(files) => {
                for file in files.iter().filter(|w| w.id == self.id) {
                    proof.canonical |= file.name == self.id;
                    proof.add(self.id, &file.name, &file.read(root)?);
                }
            }
            Err(e) if published => return Err(e.into()),
            Err(_) => {}
        }
        let settled = settlement::apply(&tx, self.id, &proof)?;
        tx.commit()?;
        Ok(settled)
    }
}

#[cfg(target_os = "linux")]
#[test]
fn native_publications_survive_missing_body_and_conflicting_canonical() {
    let dir = tempfile::tempdir().unwrap();
    let id = "run-1";
    let path = dir.path().join(id);
    fs::write(&path, b"conflict").unwrap();
    let p = Publication::new(id, "SIGTERM".to_string(), 123).unwrap();
    p.publish(dir.path()).unwrap();
    assert_eq!(fs::read(path).unwrap(), b"conflict");
    let mut sizes = vec![];
    for file in fs::read_dir(dir.path()).unwrap().flatten() {
        let name = file.file_name();
        if name != id {
            let bytes = fs::read(file.path()).unwrap();
            let mut evidence = Evidence::default();
            assert!(evidence.add(id, name.to_str().unwrap(), &bytes));
            assert_eq!(evidence.verified.first().unwrap().signal(), Some("SIGTERM"));
            sizes.push(bytes.len());
        }
    }
    sizes.sort();
    assert_eq!(sizes, vec![0, p.body.len()]);
}

fn metadata(id: &str, name: &str) -> Option<Exit> {
    let text = name.strip_prefix(&format!(".pending.{id}.full-"))?;
    let mut parts = text.split('-');
    let outcome = parts.next()?;
    let end = parts.next()?;
    let hash = parts.next()?;
    let nonce = parts.next()?;
    if parts.next().is_some()
        || nonce.is_empty()
        || !nonce
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        || !end.bytes().all(|b| b.is_ascii_digit())
        || end.len() > 16
    {
        return None;
    }
    let exit = Exit {
        outcome: outcome.into(),
        time: end.parse().ok()?,
    };
    (exit.valid() && exit.checksum(id) == hash).then_some(exit)
}
fn decode(id: &str, bytes: &[u8]) -> Option<(Exit, bool)> {
    if bytes.len() > 1024 {
        return None;
    }
    let value: Value = serde_json::from_slice(bytes).ok()?;
    let outcome = match (value.get("code")?, value.get("signal")?) {
        (Value::Null, Value::String(s)) if s.starts_with("SIG") => s.clone(),
        (n, Value::Null) => n.as_i64()?.to_string(),
        _ => return None,
    };
    let exit = Exit {
        outcome,
        time: value.get("time")?.as_i64()?,
    };
    if !exit.valid() {
        return None;
    }
    if value.get("version").is_none() && value.get("checksum").is_none() {
        return (value.as_object()?.len() == 3).then_some((exit, false));
    }
    (value["version"] == 1 && value["checksum"] == exit.checksum(id)).then_some((exit, true))
}
fn legacy_slot(id: &str, name: &str, exit: &Exit) -> bool {
    if name == id
        || name.starts_with(".claim.")
        || name.starts_with(".collecting.")
        || name.starts_with(".retiring.")
    {
        return true;
    }
    let Some(nonce) = name.strip_prefix(&format!(".pending.{id}.l-{}-", &exit.checksum(id)[..32]))
    else {
        return false;
    };
    nonce.len() == 24
        && nonce
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Default)]
struct Evidence {
    verified: BTreeSet<Exit>,
    legacy: Option<Exit>,
    damaged: bool,
    canonical: bool,
    sample: Option<i64>,
}
impl Evidence {
    fn add(&mut self, id: &str, name: &str, bytes: &[u8]) -> bool {
        let named = metadata(id, name);
        if let Some(exit) = &named {
            let content=json!({"code":exit.code(),"signal":exit.signal(),"time":exit.time,"version":1,"checksum":exit.checksum(id)}).to_string();
            if content.as_bytes().starts_with(bytes) {
                self.verified.insert(exit.clone());
                return true;
            }
        }
        match decode(id, bytes) {
            Some((exit, true)) => {
                self.verified.insert(exit);
                self.verified.extend(named);
                true
            }
            Some((exit, false)) if legacy_slot(id, name, &exit) => {
                if self.legacy.as_ref().is_some_and(|old| old != &exit) {
                    self.damaged = true;
                    return false;
                }
                self.legacy = Some(exit);
                true
            }
            _ => {
                self.damaged = true;
                false
            }
        }
    }
}
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
struct Witness {
    dir: PathBuf,
    slot: String,
    name: String,
    id: String,
    dev: u64,
    ino: u64,
    len: u64,
    mtime: (i64, i64),
}
impl Witness {
    fn stamp(&self, m: &fs::Metadata) -> bool {
        self.dev == m.dev()
            && self.ino == m.ino()
            && self.len == m.len()
            && self.mtime == (m.mtime(), m.mtime_nsec())
    }
    fn read(&self, root: &Path) -> io::Result<Vec<u8>> {
        let d = Directory::open(root, &self.dir)?;
        let f = files::regular(&d.path().join(&self.slot))?;
        if !self.stamp(&f.metadata()?) {
            return Err(io::Error::other("receipt changed"));
        }
        let mut buf = Vec::new();
        f.take(1025).read_to_end(&mut buf)?;
        Ok(buf)
    }
    // Each move keeps its own recovery name. The caller syncs all moves
    // from one pinned directory before verifying and removing any copy.
    fn retire(&self, db: &Directory, dir: &Directory, bytes: &[u8]) -> io::Result<Option<PathBuf>> {
        let source = dir.path().join(&self.slot);
        if !self.stamp(&fs::symlink_metadata(&source)?) {
            return Ok(None);
        }
        let nonce = super::account::uuid().ok_or_else(|| io::Error::other("random"))?;
        let target = if metadata(&self.id, &self.name).is_some() {
            let prefix = self.name.rsplit_once('-').unwrap().0;
            format!("{prefix}-r_{}", &nonce.replace('-', "")[..16])
        } else if let Some((exit, false)) = decode(&self.id, bytes) {
            format!(
                ".pending.{}.l-{}-{}",
                self.id,
                &exit.checksum(&self.id)[..32],
                &nonce.replace('-', "")[..24]
            )
        } else {
            format!(".pending.{}.r-{nonce}", self.id)
        };
        let dest = db.path().join(target);
        capture(&source, &dest)?;
        Ok(Some(dest))
    }

    fn remove_captured(&self, dest: &Path, bytes: &[u8]) -> io::Result<()> {
        let f = files::regular(dest)?;
        if !self.stamp(&f.metadata()?) {
            return Ok(());
        }
        let mut actual = vec![];
        f.take(1025).read_to_end(&mut actual)?;
        if actual == bytes && self.stamp(&fs::symlink_metadata(dest)?) {
            fs::remove_file(dest)?;
        }
        Ok(())
    }
}

fn retire_group(root: &Path, entries: &[(Witness, Vec<u8>)]) -> io::Result<usize> {
    let db = Directory::open(root, Path::new(""))?;
    let dir = Directory::open(root, &entries[0].0.dir)?;
    let mut moved = Vec::with_capacity(entries.len());
    let mut deferred = 0;
    for (w, bytes) in entries {
        match w.retire(&db, &dir, bytes) {
            Ok(Some(path)) => moved.push((w, path, bytes)),
            Err(e) if e.kind() != io::ErrorKind::NotFound => deferred += 1,
            _ => {}
        }
    }
    if moved.is_empty() {
        return Ok(deferred);
    }
    // The ledger has already committed. A crash at either fence leaves
    // original or replayable names. Never unlink after a failed move fence.
    let dest = fs::File::open(db.path())?;
    dest.sync_all()?;
    fs::File::open(dir.path())?.sync_all()?;
    for (w, path, bytes) in moved {
        if let Err(e) = w.remove_captured(&path, bytes)
            && e.kind() != io::ErrorKind::NotFound
        {
            deferred += 1;
        }
    }
    dest.sync_all()?;
    Ok(deferred)
}

#[cfg(target_os = "linux")]
#[test]
fn recover_partial_retirement_without_removing_reused_names() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let exits = root.join("cron-exits");
    fs::create_dir(&exits)?;
    for id in ["run-1", "run-2"] {
        Publication::new(id, "0".into(), 123)?.publish(&exits)?;
    }
    let original = scan(root)?;
    assert_eq!(original.len(), 6);
    let captured = original.iter().find(|w| w.slot == "run-1").unwrap();
    let db = Directory::open(root, Path::new(""))?;
    let source = Directory::open(root, Path::new("cron-exits"))?;
    let body = captured.read(root)?;
    let path = captured.retire(&db, &source, &body)?.unwrap();
    // Simulate restart after the rename, before the unlink.
    let recovered = scan(root)?;
    assert_eq!(recovered.len(), original.len());
    assert!(
        recovered
            .iter()
            .any(|w| w.ino == captured.ino && w.dir.as_os_str().is_empty())
    );
    let copies = recovered
        .into_iter()
        .map(|w| {
            let bytes = w.read(root)?;
            Ok((w, bytes))
        })
        .collect::<io::Result<Vec<_>>>()?;
    // A later publication may reuse either the old slot or a captured name.
    fs::write(exits.join("run-1"), b"new submission")?;
    let replacement = temp.path().join("replacement");
    fs::write(&replacement, b"new claim")?;
    fs::rename(&replacement, &path)?;
    for group in copies.chunk_by(|a, b| a.0.dir == b.0.dir) {
        assert_eq!(retire_group(root, group)?, 0);
    }
    assert_eq!(fs::read(exits.join("run-1"))?, b"new submission");
    assert_eq!(fs::read(&path)?, b"new claim");
    assert_eq!(scan(root)?.len(), 2);
    Ok(())
}

#[cfg(target_os = "linux")]
fn capture(source: &Path, dest: &Path) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let from = CString::new(source.as_os_str().as_bytes())?;
    let to = CString::new(dest.as_os_str().as_bytes())?;
    // Some musl targets omit the libc wrapper. Keep the same atomic
    // NOREPLACE operation and propagate errors from kernels without it.
    // SAFETY: both paths are NUL-terminated and live through this call.
    if unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
#[cfg(not(target_os = "linux"))]
fn capture(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}
fn scan(root: &Path) -> io::Result<BTreeSet<Witness>> {
    let mut found = BTreeSet::new();
    let mut pending = vec![PathBuf::new(), PathBuf::from("cron-exits")];
    while let Some(path) = pending.pop() {
        let d = match Directory::open(root, &path) {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let in_db = path.as_os_str().is_empty();
        let parent = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let claim = parent.starts_with(".claim") || parent.starts_with(".pending.");
        for entry in fs::read_dir(d.path())? {
            let entry = entry?;
            let Ok(slot) = entry.file_name().into_string() else {
                continue;
            };
            if in_db && !slot.starts_with(".pending.") {
                continue;
            }
            if !claim
                && !in_db
                && parent == "cron-exits"
                && entry.file_type()?.is_dir()
                && (slot == ".reclaim"
                    || slot.starts_with(".claim.")
                    || slot.starts_with(".claim-bound.")
                    || slot.starts_with(".pending."))
            {
                pending.push(path.join(slot));
                continue;
            }
            let name = if claim {
                if !matches!(slot.as_str(), "receipt" | ".pending.claimed") {
                    return Err(io::Error::other("unexpected claim"));
                }
                parent
            } else {
                &slot
            };
            let id = if parent == "cron-exits"
                && let Some((id, _)) = launch_recovery::proof(name)
            {
                id
            } else if valid_id(name) {
                name
            } else {
                let mut parts = name.split('.');
                if parts.next() != Some("")
                    || !matches!(
                        parts.next(),
                        Some(
                            "claim"
                                | "claim-bound"
                                | "pending"
                                | "published"
                                | "retiring"
                                | "collecting"
                        )
                    )
                {
                    return Err(io::Error::other("unknown publication"));
                }
                let id = parts
                    .next()
                    .filter(|id| valid_id(id))
                    .ok_or_else(|| io::Error::other("invalid id"))?;
                if parts.next().is_none() {
                    return Err(io::Error::other("invalid publication"));
                }
                id
            };
            let m = fs::symlink_metadata(entry.path())?;
            if !m.is_file() {
                return Err(io::Error::other("not a receipt"));
            }
            found.insert(Witness {
                dir: path.clone(),
                slot: slot.clone(),
                name: name.to_owned(),
                id: id.to_owned(),
                dev: m.dev(),
                ino: m.ino(),
                len: m.len(),
                mtime: (m.mtime(), m.mtime_nsec()),
            });
        }
    }
    Ok(found)
}
struct Sample {
    path: PathBuf,
    slot: String,
    time: i64,
    identity: (u64, u64),
}
impl Sample {
    fn retire(&self) -> io::Result<()> {
        let pinned = Directory::open(&self.path, Path::new(""))?;
        let file = pinned.path().join(&self.slot);
        let f = files::regular(&file)?;
        let mut text = String::new();
        f.take(14).read_to_string(&mut text)?;
        let m = fs::symlink_metadata(&file)?;
        if (m.dev(), m.ino()) == self.identity && text == self.time.to_string() {
            fs::remove_file(file)?;
        }
        Ok(())
    }
}
fn sample(id: &str) -> Option<Sample> {
    let dir = PathBuf::from(std::env::var_os("QL_DIR")?).join(".tmp");
    let pinned = Directory::open(&dir, Path::new("")).ok()?;
    let slot = format!("cron-start-{id}");
    let f = files::regular(&pinned.path().join(&slot)).ok()?;
    let m = f.metadata().ok()?;
    let mut text = String::new();
    f.take(14).read_to_string(&mut text).ok()?;
    if text.len() != 13 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(Sample {
        path: dir,
        slot,
        time: text.parse().ok()?,
        identity: (m.dev(), m.ino()),
    })
}

// SQLite releases its writer lock at COMMIT. Keep the next Rust collector
// out of the namespace until all post-commit moves finish. Unlike a marker
// file, this advisory lock needs no free inode and expires on SIGKILL.
fn collector(dir: &Path) -> io::Result<fs::File> {
    use std::{
        fs::TryLockError,
        time::{Duration, Instant},
    };
    let pinned = Directory::open(dir, Path::new(""))?;
    let file = fs::File::open(pinned.path())?;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10))
            }
            Err(e) => return Err(e.into()),
        }
    }
}

pub(super) struct Batch {
    _guard: fs::File,
    samples: Vec<Sample>,
    root: PathBuf,
    files: BTreeSet<Witness>,
    retired: Vec<(Witness, Vec<u8>)>,
    unresolved: usize,
}
impl Batch {
    pub(super) fn replay(tx: &Transaction, dir: &Path) -> Result<Self> {
        Self::filtered(tx, dir, None)
    }
    pub(super) fn filtered(
        tx: &Transaction,
        dir: &Path,
        scope: Option<&BTreeSet<i64>>,
    ) -> Result<Self> {
        let guard = collector(dir)?;
        let files = scan(dir)?;
        let mut groups = BTreeMap::<&str, Evidence>::new();
        let mut copies = vec![];
        for witness in &files {
            // Manual launch proofs belong to startup recovery, never to retention.
            if launch_recovery::proof(&witness.name).is_some() {
                continue;
            }
            if let Some(scope) = scope {
                use rusqlite::OptionalExtension;
                let task = tx
                    .prepare_cached(
                        "SELECT cron_id FROM CronTriggers WHERE id=?1 AND owner='rust-timer'",
                    )?
                    .query_row([&witness.id], |r| r.get::<_, i64>(0))
                    .optional()?;
                if !task.is_some_and(|id| scope.contains(&id)) {
                    continue;
                }
            }
            let bytes = witness.read(dir)?;
            let group = groups.entry(&witness.id).or_default();
            group.canonical |= witness.id == witness.name;
            if group.add(&witness.id, &witness.name, &bytes) {
                copies.push((witness, bytes))
            }
        }
        let mut samples = vec![];
        let mut settled = BTreeSet::new();
        let mut unresolved = 0;
        for (id, mut evidence) in groups {
            let start = sample(id);
            evidence.sample = start.as_ref().map(|s| s.time);
            if settlement::apply(tx, id, &evidence)? {
                if let Some(s) = start {
                    samples.push(s);
                }
                settled.insert(id);
            } else {
                unresolved += 1;
            }
        }
        let retired = copies
            .into_iter()
            .filter(|(w, _)| settled.contains(w.id.as_str()))
            .map(|(w, b)| (w.clone(), b))
            .collect();
        Ok(Self {
            root: dir.to_owned(),
            _guard: guard,
            samples,
            files,
            retired,
            unresolved,
        })
    }
    pub(super) fn native_gates<'a>(
        &'a self,
        tx: &Transaction,
        scope: &BTreeSet<i64>,
    ) -> Result<impl FnOnce() + 'a + use<'a>> {
        let proofs = launch_recovery::recover(tx, self, Some(scope))?;
        Ok(move || {
            for witness in proofs {
                let _ = launch_recovery::retire(self, witness);
            }
        })
    }
    pub(super) fn interrupted(&self, tx: &Transaction, id: &str, stop: bool) -> Result<()> {
        if !self
            .files
            .iter()
            .any(|w| w.id == id && launch_recovery::proof(&w.name).is_none())
        {
            settlement::interrupted(tx, id, stop)?;
        }
        Ok(())
    }
    pub(super) fn ready(&self) -> bool {
        self.unresolved == 0
    }
    pub(super) fn unchanged(&self) -> bool {
        scan(&self.root).is_ok_and(|files| self.files == files)
    }
    pub(super) fn finish(self) -> Value {
        let mut deferred = 0;
        for sample in self.samples {
            if let Err(e) = sample.retire()
                && e.kind() != io::ErrorKind::NotFound
            {
                deferred += 1;
            }
        }
        // Witnesses are ordered by directory. Bound temporary allocations
        // and the number of in-flight recovery names on a large backlog.
        for group in self.retired.chunk_by(|a, b| a.0.dir == b.0.dir) {
            for part in group.chunks(96) {
                deferred += retire_group(&self.root, part).unwrap_or(part.len());
            }
        }
        json!({"publications":self.files.len(),"unresolved":self.unresolved,"deferred":deferred})
    }
}

// A queued legacy row with a start sample or receipt is not proof of an
// unstarted task. Do not transfer even part of that queue.
pub(in crate::panel) fn check_unstarted(database: &Path, ids: &BTreeSet<&str>) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let dir = database.parent().ok_or("invalid database")?;
    let _guard = collector(dir)?;
    if ids.iter().any(|id| sample(id).is_some())
        || scan(dir)?.iter().any(|w| ids.contains(w.id.as_str()))
    {
        return Err("queued Node task has execution evidence".into());
    }
    Ok(())
}

pub(crate) fn recover(path: &Path) -> Result<Value> {
    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.busy_timeout(std::time::Duration::from_secs(2))?;
    db.execute_batch("PRAGMA synchronous=EXTRA; PRAGMA foreign_keys=ON;")?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let batch = Batch::replay(&tx, path.parent().ok_or("missing database directory")?)?;
    let gates = launch_recovery::recover(&tx, &batch, None)?;
    if !batch.unchanged() {
        return Err("receipt set changed".into());
    }
    tx.commit()?;
    let resumed = gates.len();
    let deferred = gates
        .into_iter()
        .filter(|w| launch_recovery::retire(&batch, w).is_err())
        .count();
    let mut result = batch.finish();
    result["requeued"] = json!(resumed);
    result["deferred"] = json!(deferred + result["deferred"].as_u64().unwrap_or(0) as usize);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    #[test]
    fn capture_preserves_existing_receipts() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("current");
        let dest = dir.path().join("retired");
        fs::write(&source, b"one").unwrap();
        capture(&source, &dest).unwrap();
        fs::write(&source, b"two").unwrap();
        assert_eq!(
            capture(&source, &dest).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&source).unwrap(), b"two");
        assert_eq!(fs::read(&dest).unwrap(), b"one");
    }
    #[test]
    fn version_and_metadata_bind_the_exact_tuple() {
        let id = "node-1";
        let exit = Exit {
            outcome: "SIGTERM".into(),
            time: 1700000000123,
        };
        let hash = exit.checksum(id);
        let name = format!(".pending.{id}.full-SIGTERM-1700000000123-{hash}-ab");
        let raw =
            json!({"code":null,"signal":"SIGTERM","time":exit.time,"version":1,"checksum":hash})
                .to_string();
        assert_eq!(decode(id, raw.as_bytes()), Some((exit.clone(), true)));
        assert_eq!(decode("other", raw.as_bytes()), None);
        for n in 0..=raw.len() {
            let mut e = Evidence::default();
            assert!(e.add(id, &name, &raw.as_bytes()[..n]));
            assert!(e.verified.contains(&exit))
        }
        assert!(!Evidence::default().add(id, &name, b"broken"));
    }
    #[test]
    fn reject_malformed_receipts() {
        for bytes in [
            r#"{"code":256,"signal":null,"time":100}"#,
            r#"{"code":0,"signal":"SIGTERM","time":100}"#,
            r#"{"code":0,"signal":null,"time":100,"extra":0}"#,
        ] {
            assert!(decode("task", bytes.as_bytes()).is_none())
        }
        assert!(decode("task", &[b' '; 1025]).is_none());
        assert!(!valid_id("../trigger"))
    }
}
