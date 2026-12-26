//! Validate the entire request before dispatch. Only unlink after a successful
//! transaction, while the subscription lock is still held.
use super::{Call, Result, access, find, ids, item, string, valid_alias};
use crate::panel::scripts::Directory;
use rusqlite::Connection;
use serde_json::Value;
#[cfg(test)]
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::{collections::BTreeSet, io, os::unix::fs::MetadataExt};

fn safe(name: &str) -> bool {
    !name.contains(['\0', '\n', '\r', '\\'])
        && name.split('/').all(|s| !matches!(s, "" | "." | ".."))
}

// Both the Shell and CLI engines may have created artifacts for this row.
// Match back/shared/subscriptionStorage.ts, including raw query suffixes.
fn storage(doc: &Value) -> BTreeSet<PathBuf> {
    let mut paths = BTreeSet::new();
    let url = access::remote(doc);
    let alias = string(doc, "alias");
    if url.is_empty() {
        if safe(alias) {
            for root in ["scripts", "repo"] {
                paths.insert(Path::new(root).join(alias));
            }
        }
        return paths;
    }
    let trimmed = url.strip_suffix('/').unwrap_or(&url);
    let base = trimmed.rsplit('/').next().unwrap();
    let repo = base.rsplit_once('.').map_or(base, |(s, _)| s);
    for cli in [true, false] {
        let source = if cli { trimmed } else { &url };
        let parent = source.rsplit_once('/').map_or_else(
            || {
                if cli {
                    source
                        .get(..source.char_indices().next_back().map_or(0, |(i, _)| i))
                        .unwrap_or("")
                } else {
                    source
                }
            },
            |(p, _)| p,
        );
        let author = parent.rsplit(['/', ':', '.']).next().unwrap();
        let mut stem = format!("{author}_{repo}");
        let (script, root) = if doc["type"] == "file" {
            if cli {
                let Ok(uri) = url.parse::<axum::http::Uri>() else {
                    continue;
                };
                let path = uri.path().rsplit('/').next().unwrap();
                if let Some(dot) = path.rfind('.')
                    && dot > 0
                    && path != ".."
                {
                    stem.push_str(&path[dot..]);
                }
            } else {
                stem.push('.');
                stem.push_str(url.rsplit('.').next().unwrap());
            }
            (format!("raw_{stem}"), "raw")
        } else {
            let branch = string(doc, "branch");
            if !branch.is_empty() {
                stem.push('_');
                stem.push_str(branch);
            }
            (stem.clone(), "repo")
        };
        if safe(&script) && safe(&stem) {
            paths.insert(Path::new("scripts").join(script));
            paths.insert(Path::new(root).join(stem));
        }
    }
    paths
}

fn credentials(doc: &Value, paths: &mut BTreeSet<PathBuf>) {
    let alias = string(doc, "alias");
    if doc["type"] == "private-repo" && doc["pull_type"] == "ssh-key" && valid_alias(alias) {
        let alias = access::ssh_alias(alias);
        paths.insert(Path::new("ssh.d").join(&alias));
        paths.insert(Path::new("ssh.d").join(format!("{alias}.config")));
    }
}

fn inspect(data: &Path, path: &Path) -> io::Result<Option<(Directory, PathBuf, fs::Metadata)>> {
    let open = || -> io::Result<_> {
        let dir = Directory::open(data, path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        let target = dir
            .path()
            .join(path.file_name().ok_or(io::ErrorKind::InvalidInput)?);
        let meta = target.symlink_metadata()?;
        if !meta.is_file() && !(meta.is_dir() && !path.starts_with("ssh.d")) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok((dir, target, meta))
    };
    match open() {
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENAMETOOLONG)) => Ok(None),
        other => other.map(Some),
    }
}
#[derive(Default)]
pub(in super::super) struct Cleanup(Vec<(PathBuf, u64, u64)>);
impl Cleanup {
    pub(in super::super) fn plan(db: &Connection, c: &Call) -> Result<Option<Self>> {
        let mut plan = Self::default();
        if c.path != "/api/subscriptions" {
            return Ok(Some(plan));
        }
        let deleting = c.method == "DELETE";
        let ids: BTreeSet<i64> = if deleting && ids(&c.body) {
            c.body
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_i64)
                .collect()
        } else if c.method == "PUT" {
            c.body["id"].as_i64().into_iter().collect()
        } else {
            return Ok(Some(plan));
        };
        let force = deleting && c.params.get("force").is_some_and(|s| s == "true");
        let mut targets = BTreeSet::new();
        let mut keep = BTreeSet::new();
        for id in &ids {
            let Some(doc) = find(db, *id)? else { continue };
            credentials(&doc, &mut targets);
            if force {
                let alias = string(&doc, "alias");
                if !valid_alias(alias)
                    || ["scripts", "repo"]
                        .into_iter()
                        .any(|root| inspect(&c.data, &Path::new(root).join(alias)).is_err())
                {
                    return Ok(None);
                }
                targets.extend(storage(&doc));
            }
        }
        if targets.is_empty() {
            return Ok(Some(plan));
        }
        let mut query =
            db.prepare("SELECT id,alias,type,pull_type,url,branch FROM Subscriptions")?;
        for row in query.query_map([], item)? {
            let row = row?;
            if row["id"].as_i64().is_some_and(|id| ids.contains(&id)) {
                continue;
            }
            credentials(&row, &mut keep);
            if force {
                keep.extend(storage(&row));
            }
        }
        for path in targets {
            let Ok(found) = inspect(&c.data, &path) else {
                return Ok(None);
            };
            if let Some((_, _, meta)) = found
                && !keep
                    .iter()
                    .any(|p| p.starts_with(&path) || path.starts_with(p))
            {
                plan.0.push((path, meta.dev(), meta.ino()));
            }
        }
        Ok(Some(plan))
    }
    pub(in super::super) fn finish(self, data: &Path) -> Result<()> {
        for (path, dev, ino) in self.0 {
            if let Some((_parent, target, meta)) = inspect(data, &path)? {
                if (dev, ino) != (meta.dev(), meta.ino()) {
                    return Err("subscription storage changed".into());
                }
                if meta.is_dir() {
                    fs::remove_dir_all(target)?
                } else {
                    fs::remove_file(target)?
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn both_storage_engines_and_nested_branches() {
        let mut doc = json!({"type":"private-repo","url":"git@example.net:team/repo.git","branch":"stable/old"});
        let paths = storage(&doc);
        assert!(paths.contains(Path::new("repo/team_repo_stable/old")));
        doc["branch"] = json!("bad/../outside");
        assert!(storage(&doc).is_empty());
        let files = storage(&json!({"type":"file","url":"https://host/team/script.js?v=1"}));
        for p in ["raw/team_script.js", "scripts/raw_team_script.js?v=1"] {
            assert!(files.contains(Path::new(p)))
        }
    }
    #[test]
    fn never_follow_a_link_or_remove_a_replacement() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fs::create_dir(root.join("scripts"))?;
        std::os::unix::fs::symlink(root, root.join("scripts/link"))?;
        assert!(inspect(root, Path::new("scripts/link")).is_err());
        assert!(inspect(root, Path::new("scripts/link/scripts")).is_err());
        let path = PathBuf::from("scripts/item");
        fs::create_dir(root.join(&path))?;
        let meta = root.join(&path).metadata()?;
        let plan = Cleanup(vec![(path.clone(), meta.dev(), meta.ino())]);
        fs::rename(root.join(&path), root.join("old"))?;
        fs::create_dir(root.join(&path))?;
        assert!(plan.finish(root).is_err());
        assert!(root.join(path).is_dir());
        Ok(())
    }
}
