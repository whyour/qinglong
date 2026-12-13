use super::*;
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
pub(super) fn cpus() -> f64 {
    let n = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
    let quota = read("/sys/fs/cgroup/cpu.max");
    let mut i = quota
        .split_whitespace()
        .filter_map(|s| s.parse::<f64>().ok());
    match (i.next(), i.next()) {
        (Some(q), Some(p)) if p > 0. => n.min(q / p),
        _ => n,
    }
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
    let total = read("/sys/fs/cgroup/memory.max")
        .trim()
        .parse::<u64>()
        .unwrap_or(host)
        .min(host);
    let free = read("/sys/fs/cgroup/memory.current")
        .trim()
        .parse::<u64>()
        .map(|used| total.saturating_sub(used))
        .unwrap_or_else(|_| size("MemAvailable:"));
    let loads: Vec<f64> = read("/proc/loadavg")
        .split_whitespace()
        .take(3)
        .filter_map(|s| s.parse().ok())
        .collect();
    let stat = read("/proc/self/status");
    let kib = |s: &str| {
        stat.lines()
            .find_map(|l| l.strip_prefix(s))
            .and_then(|s| s.split_whitespace().next()?.parse::<u64>().ok())
            .unwrap_or(0)
            / 1024
    };
    let start = read("/proc/self/stat")
        .split_whitespace()
        .nth(21)
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or_default();
    let up = read("/proc/uptime")
        .split_whitespace()
        .next()
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or_default()
        - start / unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    json!({"platform":std::env::consts::OS,"uptime":up as u64,"cpus":cpus(),"hostCpus":unsafe{libc::sysconf(libc::_SC_NPROCESSORS_ONLN)},"hostMemory":host,"memTotal":total,"memFree":free,"memUsagePercent":format!("{:.1}",(1.-free as f64/total.max(1) as f64)*100.),"heapUsed":kib("VmRSS:"),"heapTotal":kib("VmSize:"),"loadAvg":loads})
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
                "SELECT t.id,t.cron_id cronId,t.queued_at queuedAt,c.name,c.command FROM CronTriggers t LEFT JOIN Crontabs c ON c.id=t.cron_id WHERE t.state='queued' AND t.dequeued_at IS NULL ORDER BY t.queued_at LIMIT 5"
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
            let triggers = db.query_row(
                include_str!("dashboard_metrics.sql"),
                [n(&times, "since")],
                crate::record,
            )?;
            let runs = n(&stats, "runs");
            let ok = n(&stats, "ok");
            let fail = n(&stats, "fail");
            v["serverNow"] = times["sampledAt"].clone();
            v["sampledAt"] = times["sampledAt"].clone();
            v["expiresAt"] = times["expiresAt"].clone();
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
            if c.params.get("live").is_some_and(|v|v=="true") && c.params.get("at").and_then(|s|s.parse::<i64>().ok()).is_some_and(|at|at>0 && db.query_row("SELECT ?1 < unixepoch('now','localtime','start of day','utc')*1000",[at],|r|r.get::<_,bool>(0)).unwrap_or(false)){return Ok(success(json!({"status":"expired"})))}
            return Ok(unsupported());
        }
        "record" => {
            if c.body["ref_id"].is_null() {
                return Ok(json!({"code":400,"message":"ref_id required"}));
            }
            if c.body["trigger_id"].is_null() && c.body["execution_id"].is_null() {
                return Ok(success(
                    json!({"counted":false,"reason":"missing_execution_identity"}),
                ));
            }
            return Ok(unsupported());
        }
        _ => return Ok(unsupported()),
    }
    Ok(success(Value::Array(out)))
}
