//! Translate literal paths from pre-2.11.3 volumes without rebuilding shell
//! syntax. Preserve commands with live instances, existing inputs or collisions.
use rusqlite::Transaction;
use std::path::{Component, Path};

pub(super) fn restore(tx: &Transaction<'_>, data: &Path) -> rusqlite::Result<()> {
    let Some(root) = data
        .parent()
        .filter(|_| data.file_name().is_some_and(|s| s == "data"))
    else {
        return Ok(());
    };
    let Some(prefix) = root.to_str().filter(|v| {
        v.starts_with('/')
            && v.chars()
                .all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c))
    }) else {
        return Ok(());
    };
    let mut candidates=tx.prepare(
        "SELECT id,command FROM Crontabs c WHERE typeof(command)='text' AND instr(command,?1)>0
         AND (status IS NULL OR status IN (1,2)) AND queued_token IS NULL
         AND NOT EXISTS (SELECT 1 FROM CronTriggers t WHERE t.cron_id=c.id AND t.finished_at IS NULL AND t.state IN ('queued','running','starting'))
         AND id>?2 ORDER BY id LIMIT 64")?;
    let mut update =
        tx.prepare("UPDATE OR IGNORE Crontabs SET command=?1 WHERE id=?2 AND command=?3")?;
    let mut after = 0i64;
    let root_prefix = format!("{prefix}/");
    loop {
        let batch = candidates
            .query_map(rusqlite::params![root_prefix, after], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        if batch.is_empty() {
            break;
        }
        for (id, cmd) in batch {
            after = id;
            if let Some(revised) = rewrite(&cmd, prefix, |path| {
                let old = root.join(path);
                let new = data.join(path);
                old.symlink_metadata()
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                    && new.is_file()
                    && new.canonicalize().is_ok_and(|p| p.starts_with(data))
            }) {
                update.execute(rusqlite::params![revised, id, cmd])?;
            }
        }
    }
    Ok(())
}

fn rewrite(command: &str, root: &str, exists: impl Fn(&Path) -> bool) -> Option<String> {
    if command.contains([
        '\\', '\n', '\r', '\x60', '$', ';', '|', '&', '<', '>', '#', '(', ')',
    ]) {
        return None;
    }
    let mut revised = String::new();
    let mut quote = None;
    let mut start = 0;
    let mut changed = false;
    for (end, ch) in command
        .char_indices()
        .chain(std::iter::once((command.len(), ' ')))
    {
        if Some(ch) == quote {
            quote = None;
        } else if quote.is_none() && matches!(ch, '\'' | '"') {
            quote = Some(ch);
        }
        if quote.is_some() || !matches!(ch, ' ' | '\t') {
            continue;
        }
        let token = &command[start..end];
        let value = match token.as_bytes().first() {
            Some(b'\'' | b'"')
                if token.len() >= 2 && token.ends_with(token.as_bytes()[0] as char) =>
            {
                &token[1..token.len() - 1]
            }
            _ => token,
        };
        let normalized = if value.starts_with("//") {
            &value[1..]
        } else {
            value
        };
        let relative = normalized
            .strip_prefix(root)
            .and_then(|r| r.strip_prefix('/'));
        if let Some(rel) = relative
            && let Some((area, file)) = rel.split_once('/')
            && matches!(area, "scripts" | "log" | "config" | "db")
            && !file.is_empty()
            && !rel.contains(['\'', '"', '*', '?', '[', ']', '{', '}'])
            && Path::new(rel)
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
            && exists(Path::new(rel))
        {
            let wrapper = &token[..(token.len() - value.len()) / 2];
            revised.push_str(&format!("{wrapper}{root}/data/{rel}{wrapper}"));
            changed = true;
        } else {
            revised.push_str(token);
        }
        if end < command.len() {
            revised.push(ch);
        }
        start = end + 1;
    }
    (changed && quote.is_none()).then_some(revised)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paths_are_local_literal_and_idempotent() {
        let cmd = "task  '//ql/scripts/old script.py' /ql/log/x /ql/config/z /ql/db/d";
        let updated = rewrite(cmd, "/ql", |_| true).unwrap();
        assert_eq!(
            updated,
            "task  '/ql/data/scripts/old script.py' /ql/data/log/x /ql/data/config/z /ql/data/db/d"
        );
        assert!(rewrite(&updated, "/ql", |_| true).is_none());
        assert!(rewrite(cmd, "/ql", |_| false).is_none());
        for input in [
            "echo '/ql/scripts/x",
            "echo https://a/ql/log/a",
            "echo /ql/db/../secret",
            "echo /ql/log/*.log",
            "echo /ql/db/a && echo b",
            "echo $HOME/ql/db/a",
        ] {
            assert!(rewrite(input, "/ql", |_| true).is_none(), "{input}");
        }
    }
    #[test]
    fn only_idle_rows_with_a_real_destination_change() -> rusqlite::Result<()> {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let data = root.join("data");
        std::fs::create_dir_all(data.join("scripts")).unwrap();
        std::fs::write(data.join("scripts/sample.py"), "").unwrap();
        let old = format!("task {}/scripts/sample.py", root.display());
        let mut db = rusqlite::Connection::open_in_memory()?;
        let tx = db.transaction()?;
        tx.execute_batch("CREATE TABLE Crontabs(id INTEGER PRIMARY KEY,command TEXT,status INT,queued_token TEXT);
      CREATE TABLE CronTriggers(cron_id INT,state TEXT,finished_at INT); INSERT INTO CronTriggers VALUES(4,'queued',NULL);")?;
        for status in [1, 0, 3, 1] {
            tx.execute(
                "INSERT INTO Crontabs(command,status) VALUES(?1,?2)",
                rusqlite::params![old, status],
            )?;
        }
        restore(&tx, &data)?;
        restore(&tx, &data)?;
        assert_eq!(
            tx.query_row(
                "SELECT COUNT(*) FROM Crontabs WHERE command=?1",
                [old],
                |r| r.get::<_, i64>(0)
            )?,
            3
        );
        Ok(())
    }
}
