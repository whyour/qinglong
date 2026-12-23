use super::{Call, Result, unsupported};
use crate::panel::operations::success;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
fn average(total: i64, runs: i64, untimed: i64) -> i64 {
    if runs > untimed {
        (total as f64 / (runs - untimed) as f64).round() as i64
    } else {
        0
    }
}
fn rate(ok: i64, runs: i64) -> String {
    if runs > 0 {
        format!("{:.1}", ok as f64 / runs as f64 * 100.)
    } else {
        "0".into()
    }
}
fn read(path: &str) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

// Node reports V8 allocation, not resident or virtual process size. Preserve
// the MiB contract using the native allocator where that counter is available.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn heap_mib() -> (u64, u64) {
    let info = unsafe { libc::mallinfo2() };
    let mib = |bytes: usize| ((bytes + 524288) / 1048576) as u64;
    (
        mib(info.uordblks + info.hblkhd),
        mib(info.arena + info.hblkhd),
    )
}
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn heap_mib() -> (u64, u64) {
    (0, 0)
}

fn cpu_count(set: &str) -> Option<usize> {
    let mut count = 0usize;
    for part in set.trim().split(',') {
        let (a, b) = part.split_once('-').unwrap_or((part, part));
        let (lo, hi) = (a.parse::<usize>().ok()?, b.parse::<usize>().ok()?);
        count = count.checked_add(hi.checked_sub(lo)?.checked_add(1)?)?;
    }
    Some(count)
}
fn resources(host: u64, available: u64) -> (f64, u64, u64) {
    let mut cpus = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }.max(1) as f64;
    let (mut total, mut free) = (host, available);
    for group in read("/proc/self/cgroup").lines() {
        let Some((_, rest)) = group.split_once(':') else {
            continue;
        };
        let Some((controllers, path)) = rest.split_once(':') else {
            continue;
        };
        let v2 = controllers.is_empty();
        for kind in ["cpu", "cpuset", "memory"] {
            if !v2 && !controllers.split(',').any(|c| c == kind) {
                continue;
            }
            let roots = if v2 || kind == controllers {
                vec![controllers]
            } else {
                vec![controllers, kind]
            };
            for root in roots {
                let base = Path::new("/sys/fs/cgroup").join(root);
                let mut dir = base.clone();
                for p in Path::new(path).components() {
                    if let std::path::Component::Normal(k) = p {
                        dir.push(k);
                    }
                }
                loop {
                    let value = |file: &str| {
                        fs::read_to_string(dir.join(file))
                            .unwrap_or_default()
                            .trim()
                            .to_owned()
                    };
                    match kind {
                        "cpu" => {
                            let budget = if v2 {
                                value("cpu.max")
                            } else {
                                format!(
                                    "{} {}",
                                    value("cpu.cfs_quota_us"),
                                    value("cpu.cfs_period_us")
                                )
                            };
                            if let Some((a, b)) = budget.split_once(' ')
                                && let (Ok(q), Ok(p)) = (a.parse::<u64>(), b.parse::<u64>())
                                && p > 0
                                && q > 0
                            {
                                cpus = cpus.min(q as f64 / p as f64);
                            }
                        }
                        "cpuset" => {
                            if let Some(n) = cpu_count(&value(if v2 {
                                "cpuset.cpus.effective"
                            } else {
                                "cpuset.cpus"
                            })) {
                                cpus = cpus.min(n as f64)
                            }
                        }
                        _ => {
                            if let Ok(limit) = value(if v2 {
                                "memory.max"
                            } else {
                                "memory.limit_in_bytes"
                            })
                            .parse::<u64>()
                                && limit > 0
                                && limit <= total
                                && let Ok(usage) = value(if v2 {
                                    "memory.current"
                                } else {
                                    "memory.usage_in_bytes"
                                })
                                .parse::<u64>()
                            {
                                total = limit;
                                free = total.saturating_sub(usage)
                            }
                        }
                    }
                    if dir == base || !dir.pop() {
                        break;
                    }
                }
            }
        }
    }
    (cpus, total, free)
}
pub(super) fn cpus() -> f64 {
    resources(0, 0).0
}
fn system() -> Value {
    let mem = read("/proc/meminfo");
    let size = |s: &str| {
        mem.lines()
            .find_map(|l| l.strip_prefix(s))
            .and_then(|s| s.split_whitespace().next()?.parse::<u64>().ok())
            .unwrap_or(0)
            * 1024
    };
    let host = size("MemTotal:");
    let (cpus, total, free) = resources(host, size("MemAvailable:"));
    let (used, heap) = heap_mib();
    let loads = load_average(&read("/proc/loadavg"));
    let stat = read("/proc/self/stat");
    let start = stat
        .rsplit_once(") ")
        .and_then(|(_, s)| s.split_whitespace().nth(19))
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or_default();
    let up = read("/proc/uptime")
        .split_whitespace()
        .next()
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or_default()
        - start / unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    json!({"platform":std::env::consts::OS,"uptime":up as u64,"cpus":cpus,"hostCpus":unsafe{libc::sysconf(libc::_SC_NPROCESSORS_ONLN)},"hostMemory":host,"memTotal":total,"memFree":free,"memUsagePercent":format!("{:.1}",(1.-free as f64/total.max(1) as f64)*100.),"heapUsed":used,"heapTotal":heap,"loadAvg":loads})
}
fn name(v: &Value, en: bool) -> String {
    v["name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| v["command"].as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{}#{}", if en { "Task" } else { "任务" }, v["id"]))
}
fn rows(db: &Connection, sql: &str) -> Result<Vec<Value>> {
    Ok(db
        .prepare(sql)?
        .query_map([], crate::record)?
        .collect::<rusqlite::Result<_>>()?)
}
pub(super) fn serve(db: &Connection, c: &Call, kind: &str) -> Result<Value> {
    let n = |v: &Value, k: &str| v[k].as_i64().unwrap_or_default();
    let mut out = vec![];
    match kind {
        "system" => return Ok(success(system())),
        "trend" => {
            let days = c.params.get("days").map(String::as_str).unwrap_or("7");
            let count = days.parse::<i64>().unwrap_or_default();
            if days != count.to_string() || !(1..=365).contains(&count) {
                return Ok(json!({"code":400,"message":if c.en{"Invalid days"}else{"无效的天数"}}));
            }
            out=db.prepare("WITH RECURSIVE dates(n,d) AS (SELECT 1,date('now','localtime') UNION ALL SELECT n+1,date(d,'-1 day') FROM dates WHERE n<?1) SELECT substr(d,6) date,coalesce(sum(run_count),0) total,coalesce(sum(success_count),0) success,coalesce(sum(fail_count),0) fail FROM dates LEFT JOIN CrontabStats ON date=d GROUP BY d ORDER BY d")?.query_map([count],crate::record)?.collect::<rusqlite::Result<_>>()?;
        }
        "runtime" => {
            let mut running = rows(
                db,
                "SELECT r.id instanceId,r.cron_id id,c.name,c.command,r.pid,CASE WHEN r.started_at>0 THEN unixepoch()-r.started_at ELSE 0 END elapsed,r.log_path logPath FROM RunningInstances r LEFT JOIN Crontabs c ON r.cron_id=c.id WHERE r.status=0",
            )?;
            let mut idle = rows(
                db,
                "SELECT id,name,command,coalesce(strftime('%m-%d %H:%M',nullif(last_execution_time,0),'unixepoch','localtime'),'-') lastRun FROM Crontabs WHERE isDisabled=0 AND status=1 AND last_execution_time<unixepoch()-86400 ORDER BY last_execution_time LIMIT 5",
            )?;
            for item in running.iter_mut().chain(idle.iter_mut()) {
                item["name"] = json!(name(item, c.en));
                item.as_object_mut().unwrap().remove("command");
            }
            let mut queued=db.query_row("SELECT count(*) queuedCount,count(distinct cron_id) queuedTasks FROM CronTriggers WHERE state='queued' AND dequeued_at IS NULL",[],crate::record)?;
            queued["runningCount"] = json!(running.len());
            queued["running"] = json!(running);
            queued["idleTasks"] = json!(idle);
            queued["oldestQueued"] = json!(rows(
                db,
                "SELECT t.id,coalesce(nullif(c.name,''),c.command,printf('#%s',t.cron_id)) AS name,t.source,t.queued_at,t.queue_context,t.queue_live_context
 FROM CronTriggers t LEFT JOIN Crontabs c ON c.id=t.cron_id WHERE t.state='queued' AND t.dequeued_at IS NULL AND t.queued_at IS NOT NULL ORDER BY t.queued_at,t.id LIMIT 25"
            )?);
            return Ok(success(queued));
        }
        "labels" => {
            let mut labels = Vec::<(String, [i64; 5])>::new();
            for row in rows(
                db,
                "SELECT c.labels,s.run_count,s.success_count,s.untimed_count,s.total_time FROM Crontabs c LEFT JOIN CrontabStats s ON s.ref_id=c.id AND s.date=date('now','localtime') WHERE c.isDisabled=0 ORDER BY c.id",
            )? {
                let mut keys = vec![];
                for k in row["labels"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    if !k.is_empty() && !keys.contains(&k) {
                        keys.push(k)
                    }
                }
                if keys.is_empty() {
                    keys.push(if c.en { "Uncategorized" } else { "未分类" })
                }
                for key in keys {
                    let i = labels
                        .iter()
                        .position(|(k, _)| k == key)
                        .unwrap_or_else(|| {
                            labels.push((key.into(), [0; 5]));
                            labels.len() - 1
                        });
                    let v = &mut labels[i].1;
                    v[0] += 1;
                    for (i, k) in ["run_count", "success_count", "untimed_count", "total_time"]
                        .iter()
                        .enumerate()
                    {
                        v[i + 1] += n(&row, k)
                    }
                }
            }
            labels.sort_by_key(|x| std::cmp::Reverse(x.1[1]));
            for (label, [count, runs, ok, untimed, total]) in labels {
                out.push(json!({"label":label,"count":count,"todayRuns":runs,"successRate":rate(ok,runs),"avgTime":average(total,runs,untimed)}))
            }
        }
        "top-time" | "top-count" | "successes" | "failures" => {
            let (order, filter) = match kind {
                "top-time" => ("total DESC LIMIT 5", "run_count"),
                "top-count" => ("runs DESC LIMIT 5", "run_count"),
                "successes" => ("ok DESC,s.ref_id", "success_count"),
                _ => ("failed DESC,s.ref_id", "fail_count"),
            };
            let sql = format!(
                "SELECT s.ref_id id,c.name,c.command,c.id present,sum(s.success_count) ok,sum(s.fail_count) failed,sum(s.run_count) runs,sum(s.untimed_count) untimed,sum(s.total_time) total,max(s.max_time) longest FROM CrontabStats s LEFT JOIN Crontabs c ON c.id=s.ref_id WHERE s.date=date('now','localtime') AND s.{filter}>0 GROUP BY s.ref_id ORDER BY {order}"
            );
            for v in rows(db, &sql)? {
                let title = name(&v, c.en);
                let runs = n(&v, "runs");
                let avg = average(n(&v, "total"), runs, n(&v, "untimed"));
                let mut item = json!({"rank":out.len()+1,"name":title,"avgTime":avg});
                match kind {
                    "top-count" => {
                        item["runCount"] = json!(runs);
                        item["successRate"] = json!(rate(n(&v, "ok"), runs));
                    }
                    "top-time" => item["maxTime"] = v["longest"].clone(),
                    _ => {
                        item = json!({"id":v["id"],"name":title,"command":v["command"].as_str().unwrap_or_default(),"deleted":v["present"].is_null()});
                        if kind == "successes" {
                            item["successCount"] = v["ok"].clone()
                        } else {
                            item["failCount"] = v["failed"].clone()
                        }
                    }
                }
                out.push(item)
            }
        }
        "overview" => {
            let mut v=db.query_row("SELECT count(*) total,count(*) FILTER(WHERE isDisabled=0) enabled,count(*) FILTER(WHERE isDisabled=1) disabled FROM Crontabs",[],crate::record)?;
            let times=db.query_row("SELECT CAST(unixepoch('subsec')*1000 AS INTEGER) sampledAt,unixepoch('now','localtime','start of day','utc')*1000 since,unixepoch('now','localtime','start of day','+1 day','utc')*1000 expiresAt",[],crate::record)?;
            let stats=db.query_row("SELECT sum(run_count) runs,sum(success_count) ok,sum(fail_count) fail,sum(total_time) total,sum(untimed_count) untimed FROM CrontabStats WHERE date=date('now','localtime')",[],crate::record)?;
            let mut triggers = db.query_row(
                include_str!("../../db/sql/dashboard_metrics.sql"),
                [n(&times, "since")],
                crate::record,
            )?;
            let runs = n(&stats, "runs");
            let ok = n(&stats, "ok");
            let fail = n(&stats, "fail");
            v["serverNow"] = times["sampledAt"].clone();
            v["sampledAt"] = times["sampledAt"].clone();
            v["expiresAt"] = times["expiresAt"].clone();
            crate::panel::native::diagnostics::overview(db, n(&times, "sampledAt"), &mut triggers)?;
            v["triggers"] = triggers;
            v["todayRuns"] = json!(runs);
            v["todaySuccess"] = json!(ok);
            v["todayFail"] = json!(fail);
            v["todayStopped"] = json!(runs - ok - fail);
            v["successRate"] = json!(rate(ok, runs));
            v["avgTime"] = json!(average(n(&stats, "total"), runs, n(&stats, "untimed")));
            return Ok(success(v));
        }
        "schedule-anomalies" => {
            return crate::panel::native::diagnostics::anomalies(db, &c.params, &c.data);
        }
        _ => return Ok(unsupported()),
    }
    Ok(success(Value::Array(out)))
}

pub(super) fn record(
    tx: &rusqlite::Transaction<'_>,
    body: &Value,
    header: Option<&str>,
) -> Result<Value> {
    let invalid = json!({"code":400});
    let task = &body["ref_id"];
    if task.is_null() || task == false || task == 0 || task == "" {
        return Ok(json!({"code":400,"message":"ref_id required"}));
    }
    let task = task.as_i64().or_else(|| task.as_str()?.trim().parse().ok());
    let id = match (body.get("execution_id"), body.get("trigger_id")) {
        (Some(v), None) => {
            let Some(value) = v.as_str().and_then(crate::panel::native::execution_id) else {
                return Ok(invalid);
            };
            value
        }
        (None, Some(Value::String(s)))
            if !s.is_empty()
                && s.len() <= 120
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') =>
        {
            s.clone()
        }
        (None, None | Some(Value::Null)) => {
            return Ok(success(
                json!({"counted":false,"reason":"missing_execution_identity"}),
            ));
        }
        _ => return Ok(invalid),
    };
    let code = body["code"].as_i64().or_else(|| {
        let raw = body["code"].as_str()?;
        raw.strip_prefix('-')
            .unwrap_or(raw)
            .bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| raw.parse().ok())
            .flatten()
    });
    let seconds = match &body["elapsed"] {
        Value::Null => Some(0.0),
        Value::String(s) if s.trim().is_empty() => Some(0.0),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        v => v.as_f64(),
    };
    let ms = seconds
        .map(|n| n * 1000.)
        .filter(|n| n.is_finite() && *n >= 0. && *n <= 9007199254740991. && n.fract() == 0.);
    let (Some(code), Some(ms)) = (code, ms) else {
        return Ok(json!({"code":400,"message":"invalid exit code or elapsed time"}));
    };
    let at = db_now(tx)?;
    let finish = header
        .filter(|s| s.len() <= 13 && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|n| *n > 0 && *n <= at);
    if let Some(task) = task
        && crate::panel::receipts::record_stats(tx, &id, task, code, ms as i64, finish, at)?
    {
        Ok(json!({"code":200}))
    } else {
        Ok(json!({"code":500}))
    }
}
fn db_now(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row(
        "SELECT cast(unixepoch('subsec')*1000 AS INTEGER)",
        [],
        |r| r.get(0),
    )
}

// JSON.stringify emits integral samples without a decimal suffix.
fn load_average(line: &str) -> Vec<Value> {
    line.split_whitespace()
        .take(3)
        .filter_map(|s| s.parse::<f64>().ok())
        .map(|sample| {
            if sample.fract() == 0.0 {
                Value::from(sample as i64)
            } else {
                Value::from(sample)
            }
        })
        .collect()
}

#[test]
fn load_average_matches_js_number_format() {
    let loads = load_average("0.00 1.50 2.00 1/300 991");
    assert_eq!(serde_json::to_string(&loads).unwrap(), "[0,1.5,2]");
}
