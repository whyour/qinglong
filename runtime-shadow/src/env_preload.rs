//! Materialize the three files used by shell/task.sh. Writers take the same
//! per-file markers as Node. Keep old inodes until SQLite confirms COMMIT.
use super::{ORDER, Result, allowed, files};
use rusqlite::Transaction;

use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
};

const NAMES: [&str; 3] = ["env.sh", "env.js", "env.py"];

// Read only the active name/value pairs in UI order. Do not allocate the
// full Sequelize projection or parse labels for every variable on every edit.
fn render(db: &rusqlite::Connection) -> Result<[String; 3]> {
    let mut stmt=db.prepare(&format!("SELECT name,COALESCE(value,'') FROM Envs WHERE status=0 AND name IS NOT NULL ORDER BY {ORDER}"))?;
    let mut rows = stmt.query([])?;
    let mut groups: Vec<(String, String)> = Vec::new();
    let mut indices: HashMap<String, usize> = HashMap::new();
    while let Some(row) = rows.next()? {
        let name = row.get_ref(0)?.as_str()?;
        if !allowed(name) {
            continue;
        }
        let value = row.get_ref(1)?.as_str()?;
        if let Some(&i) = indices.get(name) {
            groups[i].1.push('&');
            groups[i].1.push_str(value);
        } else {
            indices.insert(name.to_owned(), groups.len());
            groups.push((name.to_owned(), value.to_owned()));
        }
    }
    let mut shell = String::new();
    let mut js = String::new();
    let mut python = String::from("import os, json\n");
    for (name, joined) in groups {
        let escaped = joined.replace('\'', "'\\''");
        let text =
            escaped.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'));
        shell.push_str(&format!("export {name}='{text}'\n"));
        let encoded = serde_json::to_string(&joined).unwrap();
        js.push_str(&format!("process.env[\"{name}\"]={encoded};\n"));
        python.push_str(&format!(
            "os.environ['{name}']=json.loads({})\n",
            serde_json::to_string(&encoded).unwrap()
        ));
    }
    Ok([shell, js, python])
}

struct Pending {
    previous: Option<PathBuf>,
    pin: files::Pinned,
    staged: tempfile::NamedTempFile,
}

fn prepare(root: &Path, backup: &Path, name: &str, bytes: &[u8]) -> io::Result<Pending> {
    let target = files::Target::new(root, "", name, false)?;
    if target.actual != Path::new(name) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let pin = target.pin(false)?;
    let old = match fs::symlink_metadata(&pin.path) {
        Ok(m) if m.is_file() => Some(m),
        Ok(_) => return Err(io::ErrorKind::InvalidInput.into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let staged = files::stage(&pin.path, bytes, old.as_ref(), 0o600)?;
    let previous = if old.is_some() {
        let copy = backup.join(name);
        fs::hard_link(&pin.path, &copy)?;
        Some(copy)
    } else {
        None
    };
    Ok(Pending {
        previous,
        pin,
        staged,
    })
}

fn install(
    root: &Path,
    contents: [String; 3],
    verify: impl FnOnce() -> Result<()>,
    commit: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let targets = NAMES
        .iter()
        .map(|name| files::Target::new(root, "", name, false))
        .collect::<io::Result<Vec<_>>>()?;
    let locks = files::lock_all(&targets.iter().collect::<Vec<_>>())?;
    let backup = tempfile::Builder::new()
        .prefix(".ql-env-")
        .tempdir_in(root)?;
    let mut pending = Vec::new();
    for (name, content) in NAMES.into_iter().zip(contents) {
        pending.push(prepare(root, backup.path(), name, content.as_bytes())?);
    }
    verify()?;
    let mut installed = Vec::new();
    let result = (|| -> Result<()> {
        for Pending {
            previous,
            pin,
            staged,
        } in pending
        {
            files::check(&locks)?;
            staged.persist(&pin.path)?;
            installed.push((pin, previous));
        }
        files::check(&locks)?;
        commit()
    })();
    if result.is_err() {
        let mut failed = false;
        for (pin, previous) in installed.into_iter().rev() {
            let restored = match previous {
                Some(old) => fs::rename(old, pin.path),
                None => fs::remove_file(pin.path),
            };
            failed |= restored.is_err();
        }
        if failed {
            // Do not delete the last good copies if the filesystem has failed.
            let _ = backup.keep();
            return Err("preload rollback failed".into());
        }
    }
    result
}

pub(super) fn publish(tx: Transaction<'_>, verify: impl FnOnce() -> Result<()>) -> Result<()> {
    let root = super::home().join("shell/preload");
    let contents = render(&tx)?;
    install(&root, contents, verify, || {
        let _commit = crate::timing::start(crate::timing::Commit);
        tx.commit()?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rollback_restores_prior_files_and_removes_first_install() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::write(root.join("env.sh"), "before").unwrap();
        fs::write(root.join("env.py"), "python").unwrap();
        let result = install(
            root,
            ["shell".into(), "js".into(), "py".into()],
            || Ok(()),
            || {
                assert_eq!(fs::read_to_string(root.join("env.js")).unwrap(), "js");
                Err("commit rejected".into())
            },
        );
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(root.join("env.sh")).unwrap(), "before");
        assert_eq!(fs::read_to_string(root.join("env.py")).unwrap(), "python");
        assert!(!root.join("env.js").exists());
        assert_eq!(root.read_dir().unwrap().count(), 2);
    }
}
