//! Dedicated BusyBox spool. crond can only send a hint for a calendar slot,
//! never run a task. The SQLite cursor is authoritative even for late pulses.
use super::{Result, Task};
use std::{
    env,
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::MetadataExt,
    path::PathBuf,
    time::UNIX_EPOCH,
};

pub(super) const MARKER: &str = "# Qinglong Rust managed pulse spool\n";
pub(super) struct Spool {
    dir: PathBuf,
    _lock: File,
}
pub(super) fn portable(task: &Task) -> bool {
    if task.catchup != 0 || task.wait != 0 || task.skip_pending || task.rules.len() != 1 {
        return false;
    }
    let rule = &task.rules[0];
    let fields: Vec<_> = rule.split_ascii_whitespace().collect();
    fields.len() == 5
        && rule
            .bytes()
            .all(|c| c.is_ascii_digit() || b" \t*,-/".contains(&c))
        && !fields.iter().any(|field| {
            field.split(',').any(|p| {
                p.split_once('/')
                    .is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
            })
        })
        && !fields[4].contains('7')
        && !fields[2].contains('/')
        && (fields[2] == "*" || fields[4] == "*")
}
impl Spool {
    pub(super) fn open() -> Result<Option<Self>> {
        let Some(raw) = env::var_os("QL_RUST_CROND_DIR") else {
            return Ok(None);
        };
        let dir = PathBuf::from(raw);
        let meta = fs::symlink_metadata(&dir)?;
        if !dir.is_absolute()
            || dir.canonicalize()? != dir
            || !meta.is_dir()
            || meta.uid() != 0
            || meta.mode()
                & (if super::production::enabled() {
                    0o022
                } else {
                    0o077
                })
                != 0
            || !dir
                .as_os_str()
                .as_encoded_bytes()
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || b"/_-.".contains(b))
        {
            return Err("expected a dedicated absolute root-only BusyBox spool".into());
        }
        let lock = File::open(&dir)?;
        lock.try_lock()
            .map_err(|_| "BusyBox spool already in use")?;
        let spool = Self { dir, _lock: lock };
        spool.read()?;
        Ok(Some(spool))
    }
    pub(super) fn directory(&self) -> &std::path::Path {
        &self.dir
    }
    pub(super) fn read(&self) -> Result<Option<String>> {
        let root = self.dir.join("root");
        match fs::symlink_metadata(&root) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Ok(m)
                if m.is_file()
                    && m.uid() == 0
                    && m.nlink() == 1
                    && m.mode() & 0o022 == 0
                    && m.len() <= 4 * 1024 * 1024 =>
            {
                let text = fs::read_to_string(root)?;
                if !super::production::enabled() && !text.starts_with(MARKER) {
                    return Err("refusing unmanaged crontab".into());
                }
                Ok(Some(text))
            }
            _ => Err("invalid crond spool entry".into()),
        }
    }
    pub(super) fn write(&self, name: &str, text: &str) -> Result<()> {
        self.write_if(name, text, || Ok(()))
    }
    pub(super) fn write_if(
        &self,
        name: &str,
        text: &str,
        verify: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let mut temp = tempfile::NamedTempFile::new_in(&self.dir)?;
        temp.write_all(text.as_bytes())?;
        temp.as_file().sync_all()?;
        // An external crontab writer does not share our directory lock.
        // Recheck after the slow write/fsync, immediately before rename.
        verify()?;
        temp.persist(self.dir.join(name))?;
        self._lock.sync_all()?;
        Ok(())
    }
    pub(super) fn install(
        &self,
        pulses: &std::collections::BTreeMap<i64, String>,
        changed: bool,
        db: &rusqlite::Connection,
    ) -> Result<()> {
        // The disk plan may have changed externally since preflight. Skip
        // rendering only if the last complete publication is still installed.
        if !changed
            && super::production::enabled()
            && let Some(current) = self.read()?
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM RustCronProduction WHERE id=1
                 AND pending IS NULL AND installed=?1)",
                [&current],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Ok(());
        }
        let mut text = MARKER.to_string();
        for (id, rule) in pulses {
            text.push_str(&format!("{rule} : > {}/.pulse-{id}\n", self.dir.display()));
        }
        if super::production::enabled() {
            return super::production::publish(db, self, &text);
        }
        if self.read()?.as_deref() != Some(&text) {
            self.write("root", &text)?;
            if self.read()?.as_deref() != Some(&text) {
                return Err("failed to verify BusyBox spool".into());
            }
        }
        // Re-notify even if a previous worker died between the two renames.
        self.write("cron.update", "root\n")
    }
    pub(super) fn signal(&self, task: &Task, slot: i64, at: i64) -> Option<&'static str> {
        if !portable(task) {
            return Some("node");
        }
        let pulse = fs::symlink_metadata(self.dir.join(format!(".pulse-{}", task.id)))
            .ok()
            .filter(|m| m.is_file())
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64);
        if pulse.is_some_and(|t| t >= slot && t < slot + 60000 && t <= at) {
            Some("system")
        } else if at >= slot + 2500 {
            Some("recovery")
        } else {
            None
        }
    }
}

#[test]
fn portable_subset() {
    let mut task = Task {
        id: 1,
        command: String::new(),
        rules: vec!["0 */2 * * 1-5".into()],
        revision: 0,
        catchup: 0,
        wait: 0,
        skip_pending: false,
        multiple: false,
    };
    assert!(portable(&task));
    for rule in [
        "@daily",
        "* * * * * *",
        "0 0 * * 7",
        "5/2 * * * *",
        "0 0 */2 * *",
        "0 0 1 * 1",
        "* * * * *\n",
    ] {
        task.rules[0] = rule.into();
        assert!(!portable(&task));
    }
}
