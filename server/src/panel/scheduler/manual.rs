//! Manual submissions share the global budget but are independent of the
//! calendar. A disabled timer can still be run manually.
use super::{Result, Selection, Task, command, now, queue, receipts};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::OpenOptionsExt,
    path::{Component, Path},
};

pub(super) fn submit(tx: &Transaction, ids: &Selection, owner: &str) -> Result<Value> {
    submit_as(tx, ids, owner, "manual", None)
}
pub(super) fn submit_as(
    tx: &Transaction,
    ids: &Selection,
    owner: &str,
    source: &str,
    scheduled: Option<i64>,
) -> Result<Value> {
    let token = queue::token()?;
    let mut result = vec![];
    let mut query = tx.prepare_cached(&format!(
        "SELECT {} FROM Crontabs WHERE id=?1",
        crate::TASK_COLUMNS
    ))?;
    for &id in ids {
        let Some(row) = query.query_row([id], crate::record).optional()? else {
            continue;
        };
        let trigger = format!("{token}-{id}");
        let overlap = row["allow_multiple_instances"] != 1
            && tx
                .prepare_cached(
                    "SELECT EXISTS(SELECT 1 FROM CronTriggers WHERE cron_id=?1 AND state='running')
             OR EXISTS(SELECT 1 FROM Crontabs WHERE id=?1 AND status IN (0,3) AND pid>0)",
                )?
                .query_row([id], |r| r.get::<_, bool>(0))?;
        let (state, reason) = if overlap {
            ("skipped", Some("overlap"))
        } else {
            ("queued", None)
        };
        tx.prepare_cached("INSERT INTO CronTriggers(id,cron_id,source,state,owner,observed_at,queued_at,finished_at,reason,scheduled_at)
            VALUES(?1,?2,?6,?3,'rust-timer',?4,?4,CASE WHEN ?3='skipped' THEN ?4 END,?5,?7)")?.execute(params![trigger,id,state,now(),reason,source,scheduled])?;
        if !overlap {
            tx.prepare_cached(
                "INSERT INTO CronManualSubmissions(trigger_id,token,snapshot) VALUES(?1,?2,?3)",
            )?
            .execute(params![trigger, token, row.to_string()])?;
            tx.prepare_cached("UPDATE Crontabs SET status=3,queued_token=?2,updatedAt=CURRENT_TIMESTAMP WHERE id=?1")?.execute(params![id,token])?;
            queue::register(tx, &trigger, owner)?;
        }
        result.push(json!({"taskId":id,"triggerId":trigger,"state":state,"reason":reason}));
    }
    Ok(json!({"code":200,"data":result}))
}

// The queue scan and the final live read must agree on superseded tokens,
// including the distinct rule for tasks that allow concurrent instances.
const CURRENT: &str = "m.trigger_id=m.token||'-'||c.id AND json_extract(m.snapshot,'$.id')=c.id
        AND json_extract(m.snapshot,'$.command')=c.command
        AND json_extract(m.snapshot,'$.recovery_from') IS c.recovery_from
        AND json_extract(m.snapshot,'$.isDisabled') IS c.isDisabled
        AND ((c.allow_multiple_instances=1 AND json_extract(m.snapshot,'$.allow_multiple_instances')=1)
         OR (c.status=3 AND c.queued_token=m.token))";

// After the last permit is bound there is no command to construct for
// the remaining manual jobs. Check them together, in the same transaction.
// A mixed queue, foreign owner or even one stale row needs normal handling.
pub(super) fn current_tail(tx: &Transaction, owner: &str) -> Result<bool> {
    static QUERY: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        format!(
            "SELECT NOT EXISTS(
             SELECT 1 FROM CronConcurrencyWaiters w
             LEFT JOIN CronTriggers t ON t.id=w.trigger_id
             LEFT JOIN Crontabs c ON c.id=t.cron_id
             LEFT JOIN CronManualSubmissions m ON m.trigger_id=t.id
             WHERE w.owner IS NOT ?1 OR t.source IS NOT 'manual' OR t.state IS NOT 'queued'
             OR COALESCE(t.stop_requested,0)<>0 OR ({CURRENT}) IS NOT TRUE)"
        )
    });
    Ok(tx.prepare_cached(&QUERY)?.query_row([owner], |r| r.get(0))?)
}

// Read the current row, never interpret a command copied from the journal.
pub(super) fn task(db: &Connection, id: i64, trigger: &str) -> Result<Option<Task>> {
    static QUERY: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        format!(
            "SELECT c.* FROM Crontabs c JOIN CronManualSubmissions m ON m.trigger_id=?2
             WHERE c.id=?1 AND {CURRENT}"
        )
    });
    Ok(db
        .prepare_cached(&QUERY)?
        .query_row(params![id, trigger], |r| {
            let rev = r.get::<_, Option<u64>>("recovery_from")?;
            Ok(Task {
                id,
                command: command(r, id, rev)?.replacen("real_time=false ", "real_time=true ", 1),
                revision: rev.unwrap_or_default() as i64,
                rules: vec![],
                catchup: 0,
                wait: 0,
                skip_pending: false,
                multiple: r.get::<_, Option<i64>>("allow_multiple_instances")? == Some(1),
            })
        })
        .optional()?)
}

pub(super) fn restore(db: &mut Connection, scope: &Selection, owner: &str) -> Result<()> {
    const WAITING: &str = "SELECT t.id,t.cron_id,w.owner FROM CronTriggers t
        JOIN CronManualSubmissions m ON m.trigger_id=t.id
        LEFT JOIN CronConcurrencyWaiters w ON w.trigger_id=t.id
        WHERE t.owner='rust-timer' AND t.source IN ('manual','boot') AND t.state='queued'
        AND t.started_at IS NULL AND COALESCE(t.stop_requested,0)=0 AND w.owner IS NOT ?1";
    // Most completions have nothing to recover. A read can rule out work,
    // but only a fresh scan under the writer lock may transfer ownership.
    if !db.prepare_cached(WAITING)?.exists([owner])? {
        return Ok(());
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let waiting = tx
        .prepare_cached(WAITING)?
        .query_map([owner], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, cron, old) in waiting {
        if !scope.contains(&cron) {
            continue;
        }
        if let Some(old) = old {
            if receipts::dead_owner(&old)?.is_none() {
                continue;
            }
            tx.execute(
                "DELETE FROM CronConcurrencyWaiters WHERE trigger_id=?1 AND owner=?2",
                params![id, old],
            )?;
        }
        queue::register(&tx, &id, owner)?;
    }
    tx.commit()?;
    Ok(())
}

pub(super) fn clear_queue(db: &Connection, trigger: &str) -> Result<()> {
    db.execute("UPDATE Crontabs SET queued_token=NULL,
        status=CASE WHEN EXISTS(SELECT 1 FROM RunningInstances WHERE cron_id=Crontabs.id AND status=0) THEN 0 ELSE 1 END,
        pid=(SELECT pid FROM RunningInstances WHERE cron_id=Crontabs.id AND status=0 ORDER BY id DESC LIMIT 1),
        log_path=CASE WHEN EXISTS(SELECT 1 FROM RunningInstances WHERE cron_id=Crontabs.id AND status=0)
          THEN (SELECT log_path FROM RunningInstances WHERE cron_id=Crontabs.id AND status=0 ORDER BY id DESC LIMIT 1)
          ELSE log_path END
        WHERE status=3 AND id=(SELECT cron_id FROM CronTriggers WHERE id=?1) AND queued_token=(SELECT token FROM CronManualSubmissions WHERE trigger_id=?1)",[trigger])?;
    Ok(())
}

pub(super) fn operand(command: &str, task_only: bool) -> Option<String> {
    let mut active = false;
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut chars = command.trim().chars();
    while let Some(c) = chars.next() {
        if quote == Some(c) {
            quote = None;
            continue;
        }
        if quote.is_none() {
            if matches!(c, '\'' | '"') {
                quote = Some(c);
                active = true;
                continue;
            }
            if ";&|<>()\n".contains(c) || c == '#' && !active {
                break;
            }
            if c.is_whitespace() {
                if active {
                    active = false;
                    words.push(std::mem::take(&mut word))
                }
                continue;
            }
        }
        if c == '\\' && quote != Some('\'') {
            let Some(next) = chars.next() else {
                quote = Some('"');
                break;
            };
            if quote == Some('"') && !"$\x60\"\\\n".contains(next) {
                word.push('\\')
            }
            if next != '\n' {
                active = true;
                word.push(next)
            }
        } else {
            active = true;
            word.push(c)
        }
    }
    if quote.is_some() {
        words.clear()
    } else if active {
        words.push(word)
    }
    let mut words = words.iter().map(String::as_str).peekable();
    if words.next_if_eq(&"task").is_none() && task_only && words.peek() == Some(&"ql") {
        return None;
    }
    while let Some(option) = words.next_if(|x| matches!(*x, "-l" | "-m")) {
        if option == "-m" {
            words.next();
        }
    }
    let mut arg = words.next()?;
    if matches!(
        arg.rsplit('/').next(),
        Some("node" | "python" | "python3" | "bash" | "sh" | "ts-node" | "ts-node-transpile-only")
    ) {
        arg = words.next().unwrap_or(arg)
    }
    Some(arg.to_owned())
}

pub(super) fn log_folder(command: &str, id: i64) -> String {
    let operand = operand(command, false);
    let arg = operand
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("task");
    let stem = arg.rsplit_once('.').map_or(arg, |(s, _)| s);
    let mut name = String::new();
    let mut invalid = false;
    let suffix = if id > 0 {
        format!("_{id}")
    } else {
        String::new()
    };
    let path = stem.rsplitn(3, '/').take(2).collect::<Vec<_>>();
    for ch in path.into_iter().rev().collect::<Vec<_>>().join("_").chars() {
        if name.chars().count() + suffix.len() >= 100 {
            break;
        }
        if ch.is_ascii_alphanumeric() || "_.-".contains(ch) || ('一'..='龥').contains(&ch) {
            name.push(ch);
            invalid = false
        } else if !invalid {
            name.push('_');
            invalid = true;
        }
    }
    if name.trim_matches('.').is_empty() {
        name = "task".into()
    }
    name + &suffix
}

// Have the supervisor relay stdout and stderr to the already opened file.
// Never reopen a stored path by name after checking its directory.
pub(super) fn log(db: &Connection, database: &Path, cron: i64) -> Result<(String, fs::File)> {
    let (command, custom) = db.query_row(
        "SELECT command,log_name FROM Crontabs WHERE id=?1",
        [cron],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
    )?;
    let folder = custom
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| log_folder(&command, cron));
    if folder == "/dev/null" {
        return Ok((
            folder,
            fs::OpenOptions::new().write(true).open("/dev/null")?,
        ));
    }
    let root = database
        .parent()
        .and_then(Path::parent)
        .ok_or("missing data root")?
        .join("log");
    let relative = Path::new(&folder);
    if !relative
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
        || folder.contains('\0')
    {
        return Err("invalid log directory".into());
    }
    crate::panel::files::mkdir(&root, relative)?;
    let dir = crate::panel::scripts::Directory::open(&root, relative)?;
    let time:String=db.query_row("SELECT strftime('%Y-%m-%d-%H-%M-%S-', 'now', 'localtime') || substr(strftime('%f','now'),4)",[],|row|row.get(0))?;
    let name = format!("{time}-{}.log", queue::token()?);
    let file = fs::OpenOptions::new()
        .create_new(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.path().join(&name))?;
    Ok((format!("{folder}/{name}"), file))
}

#[test]
fn manual_log_operands() {
    assert_eq!(
        log_folder("task -l -m abc node 'abc/hello world.js' && true", 13),
        "abc_hello_world_13"
    );
    assert_eq!(log_folder("python3 中文.py", 3), "中文_3");
    assert_eq!(log_folder("task .", 9), "task_9");
}
