//! Import the same five-field or alias entries as CronService.importCrontab.
//! Never execute a line here. The scheduler owner installs one committed snapshot.
use super::{
    Action, Calendar, Change, Control, Op, Paths, Reply, Result, Selection, Transaction, Writer,
    now,
};
use crate::Database;
use axum::Extension;
use axum::extract::State;
use axum::response::Response;
use rusqlite::params;
use serde_json::{Value, json};
use std::{collections::HashSet, io, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command};

const MAX_BYTES: u64 = 1024 * 1024;

async fn listing() -> io::Result<Vec<u8>> {
    let mut child = Command::new("crontab")
        .arg("-l")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut stdout = child.stdout.take().unwrap().take(MAX_BYTES + 1);
    let mut stderr = child.stderr.take().unwrap().take(4097);
    tokio::try_join!(stdout.read_to_end(&mut out), stderr.read_to_end(&mut err))?;
    if out.len() > MAX_BYTES as usize || err.len() > 4096 {
        return Err(io::Error::other("crontab output too large"));
    }
    let status = child.wait().await?;
    if !status.success() {
        // Both Debian cron and BusyBox report a missing user file on stderr.
        let msg = String::from_utf8_lossy(&err).to_ascii_lowercase();
        if !out.is_empty()
            || !(msg.contains("no crontab for") || msg.contains("no such file or directory"))
        {
            return Err(io::Error::other("crontab listing failed"));
        }
    }
    Ok(out)
}

fn entry(line: &str) -> Option<(&str, &str)> {
    if line.is_empty()
        || line.starts_with(char::is_whitespace)
        || line.starts_with('#')
        || line.contains('\0')
    {
        return None;
    }
    let fields = if line.starts_with('@') { 1 } else { 5 };
    let mut rest = line;
    for _ in 0..fields {
        let end = rest.find(char::is_whitespace)?;
        rest = rest[end..].trim_start();
    }
    let rule = line[..line.len() - rest.len()].trim_end();
    let command = rest.trim_end();
    if command.is_empty() || Calendar::parse(rule)?.next(now()).is_none() {
        return None;
    }
    Some((rule, command))
}

fn entries(source: &str) -> Value {
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    let mut retained = Vec::new();
    let prefix = now();
    // Preserve the original bytes of comments, environment, and pulse lines.
    let lines: Vec<_> = source.split_inclusive('\n').collect();
    for (idx, full) in lines.into_iter().rev().enumerate() {
        let index = idx + usize::from(source.ends_with('\n'));
        let raw = full.trim_end_matches('\n');
        let mut line = String::with_capacity(raw.len());
        let mut tab = false;
        for ch in raw.chars() {
            if ch != '\t' {
                line.push(ch)
            } else if !tab {
                line.push(' ')
            }
            tab = ch == '\t';
        }
        if let Some((schedule, command)) = entry(&line)
            && !command.contains("/.pulse-")
        {
            if !seen.insert((schedule.to_owned(), command.to_owned())) {
                continue;
            }
            rows.push(
                json!({"name":format!("{prefix}_{index}"),"schedule":schedule,"command":command}),
            );
        } else {
            retained.push(full);
        }
    }
    retained.reverse();
    json!({"rows":rows,"source":source,"retained":retained.concat()})
}

pub(super) async fn read(
    State(db): State<Database>,
    Extension(control): Extension<Control>,
    Extension(writer): Extension<Writer>,
    Extension(en): Extension<bool>,
) -> Response {
    let Ok(_permit) = db.slots.try_acquire_owned() else {
        return Reply::unavailable().response();
    };
    // Limit the external reader. It must never hold SQLite's write lock.
    let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(3), listing()).await else {
        return Reply::error(503, "Unable to read system crontab").response();
    };
    let Ok(body) =
        tokio::task::spawn_blocking(move || entries(&String::from_utf8_lossy(&out))).await
    else {
        return Reply::unavailable().response();
    };
    control
        .execute(Action::Edit(
            writer,
            Change {
                ids: Selection::new(),
                op: Op::Import,
                body,
                en,
            },
        ))
        .await
}

pub(super) fn apply(tx: &Transaction, paths: &Paths, rows: &Value, en: bool) -> Result<Reply> {
    // The scheduler serializes this transaction across import requests.
    // A matching row may be a manually edited or disabled task. Do not
    // rewrite it, reset its revision or collapse pre-existing user rows.
    let mut lookup =
        tx.prepare("SELECT 1 FROM Crontabs WHERE command=?1 AND schedule=?2 LIMIT 1")?;
    for row in rows["rows"].as_array().ok_or("invalid import batch")? {
        if lookup.exists(params![row["command"].as_str(), row["schedule"].as_str()])? {
            continue;
        }
        if rows["replay"] == true {
            return Ok(Reply::error(409, "System crontab changed during import"));
        }
        let change = Change {
            op: Op::Create,
            ids: Selection::new(),
            body: row.clone(),
            en,
        };
        let result = change.apply(tx, paths)?;
        if result.body["code"] != 200 {
            return Ok(result);
        }
    }
    // A system-mode import transfers ownership of the selected lines.
    // The next publication must not leave a duplicate in the external plan.
    if let Some(external) = rows["transfer"].as_str() {
        if tx.execute(
            "UPDATE RustCronProduction SET installed=?1,external=?2 WHERE id=1 AND pending IS NULL",
            params![rows["source"].as_str(), external],
        )? != 1
        {
            return Ok(Reply::error(409, "System plan changed during import"));
        }
    }
    Ok(Reply::new(json!({"code":200})))
}

#[test]
fn system_entries_follow_the_legacy_five_field_split() {
    let rows = entries(
        "# ignored\nSHELL=/bin/sh\n0 3 * * *\t\ttask a\n@daily task b\n@reboot task c\n0 3 * * * task a\n",
    );
    let items = rows["rows"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["command"], "task a");
    assert!(items[0]["name"].as_str().unwrap().ends_with("_1"));
    assert_eq!(items[1]["schedule"], "@daily");
    assert_eq!(
        entry("0 1 * * * echo '$x'"),
        Some(("0 1 * * *", "echo '$x'"))
    );
    assert!(entry("  0 1 * * * task skip").is_none());
}

#[test]
fn managed_pulses_never_become_imported_commands() {
    let keep = "# header\nSHELL=/bin/sh\n# Qinglong Rust managed pulse spool\n* * * * * : > /etc/crontabs/.pulse-42\n";
    let batch = entries(&format!("{keep}* * * * * echo user\n* * * * * echo user\n"));
    assert_eq!(batch["rows"].as_array().unwrap().len(), 1);
    assert_eq!(batch["retained"], keep);
    assert_eq!(batch["rows"][0]["command"], "echo user");
}

#[test]
fn replay_requires_the_exact_committed_plan() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE RustCronProduction(id INTEGER, installed TEXT, pending TEXT);
        INSERT INTO RustCronProduction VALUES(1,'published',NULL)",
    )
    .unwrap();
    let mut request = Change {
        ids: Selection::new(),
        op: Op::Import,
        body: entries("0 1 * * * echo user\n"),
        en: true,
    };
    assert!(request.check_spool(&db, Some("third-party edit")).is_err());
    request.check_spool(&db, Some("published")).unwrap();
    assert_eq!(request.body["replay"], true);
    assert!(request.body.get("transfer").is_none());
}
