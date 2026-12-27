//! Read the plan and its evidence in the caller's SQLite snapshot. Calendar
//! evaluation uses exactly the timer's local clock and deterministic slot IDs.
use super::{Calendar, Result, slot_id, zone};
use crate::panel::scripts::Directory;
use ring::digest::{Context, SHA256};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

const MINUTE: i64 = 60_000;
const BLOCK: i64 = 15 * MINUTE;
const SIZE: usize = 25;

struct Page<'a> {
    kind: &'a str,
    page: usize,
    previous: Option<&'a str>,
    hash: Context,
    total: usize,
    first: Vec<Value>,
    selected: Vec<Value>,
}
impl<'a> Page<'a> {
    fn new(kind: &'a str, page: usize, previous: Option<&'a str>) -> Self {
        Self {
            kind,
            page,
            previous,
            hash: Context::new(&SHA256),
            total: 0,
            first: vec![],
            selected: vec![],
        }
    }
    fn push(&mut self, row: Value) {
        self.hash.update(row.to_string().as_bytes());
        self.hash.update(b"\n");
        let current = self.total / SIZE + 1;
        self.total += 1;
        if current == 1 {
            self.first.push(row)
        } else if current == self.page {
            self.selected.push(row)
        }
    }
    fn finish(self, db: &Connection, root: &Path) -> Result<Value> {
        let revision = data_encoding::HEXLOWER.encode(self.hash.finish().as_ref());
        let changed = self.previous.is_some_and(|x| x != revision);
        let reset = changed || self.selected.is_empty();
        let mut rows = if reset { self.first } else { self.selected };
        let mut title =
            db.prepare("SELECT coalesce(nullif(name,''),command) FROM Crontabs WHERE id=?1")?;
        for row in &mut rows {
            if row["name"].as_str().is_none_or(str::is_empty)
                && let Some(name) = title
                    .query_row([row["task"].as_i64()], |r| r.get::<_, String>(0))
                    .optional()?
            {
                row["name"] = json!(name);
            }
            let log = row.as_object_mut().unwrap().remove("logPath");
            row["hasLog"] = json!(log.as_ref().and_then(Value::as_str).is_some_and(|s| {
                let p = Path::new(s);
                let (Some(parent), Some(name)) = (p.parent(), p.file_name()) else {
                    return false;
                };
                Directory::open(root, parent).is_ok_and(|d| {
                    d.path()
                        .join(name)
                        .symlink_metadata()
                        .is_ok_and(|m| m.is_file())
                })
            }));
        }
        Ok(
            json!({"rows":rows,"total":self.total,"page":if reset{1}else{self.page},"pageSize":SIZE,"revision":revision,"changed":changed}),
        )
    }
}

struct Window {
    day: i64,
    next: i64,
    now: i64,
    through: i64,
    cutoff: i64,
    zone: String,
}
impl Window {
    fn new(db: &Connection, at: i64) -> Result<Self> {
        let (day, next, cutoff) = db.query_row(
            "SELECT unixepoch(?1/1000,'unixepoch','localtime','start of day','utc')*1000,
   unixepoch(?1/1000,'unixepoch','localtime','start of day','+1 day','utc')*1000,
   coalesce((SELECT cutoff FROM CronHistoryRetention WHERE id=1),0)",
            [at],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get(2)?)),
        )?;
        Ok(Self {
            day,
            next,
            now: at,
            through: (at - 5000).min(next - 1),
            cutoff,
            zone: zone(),
        })
    }
}
fn p95(mut list: Vec<i64>) -> Option<i64> {
    if list.is_empty() {
        return None;
    }
    let i = (list.len() * 95).div_ceil(100) - 1;
    Some(*list.select_nth_unstable(i).1)
}
fn number(v: &Value, k: &str) -> i64 {
    v[k].as_i64().unwrap_or(0)
}
fn range(calendar: &Calendar, first: i64, last: i64) -> Vec<i64> {
    let mut slots = vec![];
    let mut cursor = first - 1;
    while let Some(time) = calendar.next(cursor) {
        if time > last || time <= cursor {
            break;
        }
        slots.push(time);
        cursor = time;
    }
    slots
}
fn panel(db: &Connection, w: &Window, page: &mut Page<'_>) -> Result<Value> {
    let through = w.through;
    let Some(since) = db
        .query_row(
            "SELECT max(since,?1) FROM CronPlanCoverage WHERE id=1",
            [w.day.max(w.cutoff)],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
    else {
        return Ok(Value::Null);
    };
    if since > through {
        return Ok(Value::Null);
    }
    let mut rules=db.prepare("SELECT r.cron_id,r.rule_index,r.schedule,r.zone,COALESCE(o.first_at,r.since) AS begin_at,
 CASE WHEN o.token IS NULL THEN r.since ELSE COALESCE(o.last_at,?1) END AS open_latest,
 COALESCE(c.first_at,r.until) AS end_at,
 CASE WHEN c.token IS NULL THEN COALESCE(r.until,?1) ELSE COALESCE(c.last_at,?1) END AS close_latest
 FROM CronPlanRules r LEFT JOIN CronPlanSwitches o ON o.token=r.opened_by LEFT JOIN CronPlanSwitches c ON c.token=r.closed_by
 WHERE r.since < ?1 AND close_latest >= ?2 ORDER BY r.cron_id,r.rule_index,r.since,r.rowid")?;
    let mut evidence=db.prepare("SELECT id,scheduled_at,observed_at,state,source,reason,log_path,command_started_at,script_started_at,queued_at,
 COALESCE(dequeued_at,started_at) AS started_at, EXISTS(SELECT 1 FROM CronLegacyExitBookings b WHERE b.trigger_id=CronTriggers.id AND b.bound=1) AS verified
 FROM CronTriggers WHERE cron_id=?1 AND scheduled_at BETWEEN ?2 AND ?3 AND source IN ('node','recovery') ORDER BY scheduled_at,id")?;
    let (mut expected, mut dispatched, mut skipped, mut queued, mut on_time) = (0usize, 0, 0, 0, 0);
    let (mut deviations, mut starts, mut scripts, mut waits) = (vec![], vec![], vec![], vec![]);
    let mut partial = false;
    // Use a bounded request-local calendar. A one-second rule needs at most
    // 900 entries per block, even for a full day of missing observations.
    let mut cache = HashMap::new();
    for rule in rules.query_map([through, since], crate::record)? {
        let rule = rule?;
        let first = since.max(number(&rule, "begin_at") + 1);
        let last = through.min(number(&rule, "close_latest"));
        if first > last {
            continue;
        }
        if rule["zone"] != w.zone {
            return Ok(Value::Null);
        }
        let start = first.max(number(&rule, "open_latest") + 1);
        let end = last.min(rule["end_at"].as_i64().unwrap_or(last));
        let task = rule["cron_id"].as_str().ok_or("bad task")?.parse::<i64>()?;
        let index = number(&rule, "rule_index") as usize;
        let schedule = rule["schedule"].as_str().ok_or("missing schedule")?;
        let Some(cal) = Calendar::parse(schedule) else {
            return Ok(Value::Null);
        };
        let mut receipts = HashMap::new();
        for item in evidence.query_map(params![task, start, end], crate::record)? {
            let row = item?;
            let at = number(&row, "scheduled_at");
            if row["id"] == slot_id(task, index, schedule, at) {
                receipts.insert(at, row);
            }
        }
        let mut block = first - first % BLOCK;
        while block <= last {
            if cache.len() >= 128 {
                cache.clear()
            }
            let slots = cache
                .entry((schedule.to_string(), block))
                .or_insert_with(|| range(&cal, block, block + BLOCK - 1));
            let possible =
                slots.partition_point(|&t| t <= last) - slots.partition_point(|&t| t < first);
            let lo = slots.partition_point(|&t| t < start);
            let hi = slots.partition_point(|&t| t <= end).max(lo);
            partial |= hi - lo < possible;
            expected += hi - lo;
            if !receipts.is_empty() || page.kind == "missing" {
                for &at in &slots[lo..hi] {
                    let Some(row) = receipts.remove(&at) else {
                        if page.kind == "missing" {
                            page.push(json!({"task":task,"rule":schedule,"ruleIndex":index,"time":at,"source":"node","trigger":null,"observed":null,"reason":null,"logPath":null}));
                        }
                        continue;
                    };
                    let deviation = number(&row, "observed_at").abs_diff(at) as i64;
                    deviations.push(deviation);
                    if deviation <= 5000 {
                        on_time += 1
                    }
                    let command = row["command_started_at"].as_i64();
                    let script = row["script_started_at"].as_i64();
                    if command.is_some() || script.is_some() || row["verified"] == 1 {
                        dispatched += 1;
                        if let Some(t) = command.filter(|t| *t >= at) {
                            starts.push(t - at)
                        }
                    } else if row["state"] == "queued" {
                        queued += 1
                    } else {
                        let kind = if row["state"] == "skipped" {
                            skipped += 1;
                            "skipped"
                        } else {
                            "unconfirmed"
                        };
                        if page.kind == kind {
                            page.push(json!({"task":task,"rule":schedule,"ruleIndex":index,"time":at,"source":row["source"],"trigger":row["id"],"observed":row["observed_at"],"reason":row["reason"],"logPath":row["log_path"]}));
                        }
                    }
                    if let Some(t) = script.filter(|t| *t >= at) {
                        scripts.push(t - at)
                    }
                    if let (Some(a), Some(b)) =
                        (row["queued_at"].as_i64(), row["started_at"].as_i64())
                        && b >= a
                    {
                        waits.push(b - a);
                    }
                }
            }
            block += BLOCK;
        }
    }
    let observed = deviations.len();
    let count = waits.len();
    let entries = scripts.len();
    Ok(
        json!({"since":since,"through":through,"zone":w.zone,"partial":partial,"expected":expected,"observed":observed,"missing":expected-observed,
 "onTime":on_time,"skipped":skipped,"queued":queued,"dispatched":dispatched,"commandSamples":starts.len(),"unconfirmed":observed-dispatched-skipped-queued,
 "triggerDeviationP95":p95(deviations),"waitP95":p95(waits),"waitSamples":count,"commandStartP95":p95(starts),"scriptStartP95":p95(scripts),"scriptSamples":entries}),
    )
}

struct Install {
    staged: i64,
    confirmed: Option<i64>,
    zone: String,
    tasks: Vec<Value>,
}
fn named(task: i64, name: Option<&str>) -> Value {
    let mut row = json!({"task":task});
    if let Some(s) = name {
        row["name"] = json!(s);
    }
    row
}
fn system(db: &Connection, w: &Window, page: &mut Page<'_>) -> Result<Value> {
    let since = w.day.max(w.cutoff);
    let mut stmt = db.prepare(
        "SELECT staged,confirmed,zone,rules FROM CronSystemPlans WHERE id>=coalesce(
 (SELECT max(id) FROM CronSystemPlans WHERE confirmed<?1-60000),0) AND staged<=?2 ORDER BY id",
    )?;
    let mut plans = vec![];
    for p in stmt.query_map([since, w.now], crate::record)? {
        let p = p?;
        plans.push(Install {
            staged: number(&p, "staged"),
            confirmed: p["confirmed"].as_i64(),
            zone: p["zone"].as_str().unwrap_or_default().to_owned(),
            tasks: serde_json::from_str(p["rules"].as_str().ok_or("missing system plan")?)?,
        });
    }
    let end = w.next.min((w.through / MINUTE + 1) * MINUTE).min(w.now + 1);
    let mut stmt=db.prepare("SELECT id,cron_id,system_rule,system_dispatch_at,observed_at,state,reason,log_path,
 (command_started_at IS NOT NULL OR script_started_at IS NOT NULL OR
 (started_at IS NOT NULL AND EXISTS (SELECT 1 FROM CronLegacyExitBookings b WHERE b.trigger_id=CronTriggers.id AND b.bound=1 AND b.disputed=0))) AS launched
 FROM CronTriggers WHERE source='system' AND coalesce(system_dispatch_at,observed_at)>=?1 AND coalesce(system_dispatch_at,observed_at)<?2 ORDER BY observed_at,id")?;
    let rows = stmt
        .query_map([since, end], crate::record)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if plans.is_empty() && rows.is_empty() {
        return Ok(Value::Null);
    }
    let mut groups = HashMap::new();
    let mut dispatched_tasks = HashSet::new();
    let mut legacy = HashMap::new();
    for (i, r) in rows.iter().enumerate() {
        let task = number(r, "cron_id");
        let rule = r["system_rule"].as_str();
        if let (Some(t), Some(s)) = (
            r["system_dispatch_at"].as_i64(),
            rule.filter(|v| !v.is_empty()),
        ) {
            let at = t - t % MINUTE;
            dispatched_tasks.insert((task, at));
            groups.entry((task, s, at)).or_insert_with(Vec::new).push(i);
        } else {
            legacy.insert((task, rule), number(r, "observed_at"));
        }
    }
    let since = since.max(plans.first().map_or(0, |p| p.staged));
    let mut t = ((since + MINUTE - 1) / MINUTE) * MINUTE;
    let (mut first, mut last, mut confirmed) = (0usize, 0usize, false);
    let mut partial = false;
    let (
        mut expected,
        mut observed,
        mut dispatched,
        mut skipped,
        mut missing,
        mut matched,
        mut uncertain,
        mut awaiting,
        mut switches,
    ) = (0usize, 0, 0, 0, 0, 0, 0, 0, 0);
    let mut recent = vec![];
    let mut calendar = HashMap::<&str, Calendar>::new();
    let mut indexed = vec![None; rows.len()];
    let mut window = None;
    let mut order = vec![];
    let mut tasks = HashMap::new();
    while t <= w.through {
        let time = t;
        t += MINUTE;
        while last < plans.len() && plans[last].staged <= time + 5000 {
            last += 1;
        }
        if last == 0 {
            continue;
        }
        for i in first + usize::from(confirmed)..last {
            if let Some(edge) = plans[i].confirmed {
                if edge >= time - MINUTE {
                    break;
                }
                first = i;
                confirmed = true;
            }
        }
        let possible = &plans[first..last];
        if w.next - w.day != 86_400_000 || possible.iter().any(|p| p.zone != w.zone) {
            partial = true;
            continue;
        }
        if window != Some((first, last)) {
            window = Some((first, last));
            tasks.clear();
            order.clear();
            for plan in possible {
                for rule in &plan.tasks {
                    let id = number(rule, "id");
                    let rules = tasks.entry(id).or_insert_with(Vec::new);
                    if rules.is_empty() {
                        order.push(id)
                    }
                    let s = rule["schedule"].as_str().ok_or("bad rule")?;
                    if !calendar.contains_key(s) {
                        calendar.insert(s, Calendar::parse(s).ok_or("bad system calendar")?);
                    }
                    rules.push((s, rule["name"].as_str(), plan.confirmed.is_some()));
                }
            }
        }
        let mut entries = vec![];
        for &task in &order {
            let rules = &tasks[&task];
            let mut due = vec![];
            for &(s, _, _) in rules {
                if !due.contains(&s) && calendar[s].next(time - 1) == Some(time) {
                    due.push(s);
                }
            }
            let Some(&schedule) = due.first() else {
                continue;
            };
            let name = rules.last().and_then(|r| r.1);
            let stable = confirmed
                && rules.len() == possible.len()
                && rules.iter().all(|r| r.2 && r.0 == schedule);
            let group = due
                .iter()
                .flat_map(|&s| groups.get(&(task, s, time)).into_iter().flatten().copied())
                .collect::<Vec<_>>();
            let launched = group.iter().find(|&&i| rows[i]["launched"] == 1);
            let skip = group
                .iter()
                .find(|&&i| rows[i]["launched"] != 1 && rows[i]["state"] == "skipped");
            let status = if !group.is_empty() {
                expected += 1;
                observed += 1;
                matched += group.len();
                for &i in &group {
                    indexed[i] = Some((time, name));
                }
                if launched.is_some() {
                    dispatched += 1;
                    "started"
                } else if skip.is_some() {
                    skipped += 1;
                    "skipped"
                } else {
                    "unconfirmed"
                }
            } else if !stable {
                switches += 1;
                partial = true;
                "switch"
            } else {
                expected += 1;
                if [None, Some(schedule)]
                    .iter()
                    .any(|s| legacy.get(&(task, *s)).is_some_and(|&at| at >= time))
                    || dispatched_tasks.contains(&(task, time))
                {
                    uncertain += 1;
                    "uncertain"
                } else if t > w.now {
                    awaiting += 1;
                    "awaiting"
                } else {
                    missing += 1;
                    if page.kind == "missing" {
                        let mut row = named(task, name);
                        row["rule"] = json!(schedule);
                        row["time"] = json!(time);
                        row["source"] = json!("system");
                        for k in ["trigger", "observed", "reason", "logPath"] {
                            row[k] = Value::Null;
                        }
                        page.push(row)
                    }
                    "missing"
                }
            };
            let mut entry = json!({"time":time,"task":task,"status":status,"triggerCount":group.len(),
      "startCount":group.iter().filter(|&&i|rows[i]["launched"]==1).count(),
      "skipCount":group.iter().filter(|&&i|rows[i]["launched"]!=1&&rows[i]["state"]=="skipped").count(),
      "unknownExitCount":group.iter().filter(|&&i|rows[i]["launched"]==1&&rows[i]["state"]=="unknown").count()});
            if let Some(n) = name {
                entry["name"] = json!(n)
            }
            if let Some(&i) = launched.or(skip).or(group.first()) {
                entry["id"] = rows[i]["id"].clone()
            }
            entries.push(entry);
        }
        if !entries.is_empty() {
            entries.sort_by_key(|r| number(r, "task"));
            entries.extend(recent);
            entries.truncate(SIZE);
            recent = entries;
        }
    }
    let (mut skips, mut unconfirmed) = (0usize, 0usize);
    for (i, row) in rows.iter().enumerate() {
        if row["launched"] == 1 {
            continue;
        }
        let kind = if row["state"] == "skipped" {
            skips += 1;
            "skipped"
        } else {
            unconfirmed += 1;
            "unconfirmed"
        };
        if page.kind != kind {
            continue;
        }
        let mut item = named(number(row, "cron_id"), indexed[i].and_then(|x| x.1));
        item["rule"] = row["system_rule"].clone();
        item["time"] = json!(indexed[i].map(|x| x.0));
        item["source"] = json!("system");
        item["trigger"] = row["id"].clone();
        item["observed"] = row["observed_at"].clone();
        item["reason"] = row["reason"].clone();
        item["logPath"] = row["log_path"].clone();
        page.push(item);
    }
    Ok(
        json!({"since":since,"through":w.through,"confirmedAt":plans.iter().rev().find_map(|p|p.confirmed),"pending":plans.last().and_then(|p|p.confirmed).is_none(),
 "partial":partial,"expected":expected,"observed":observed,"dispatched":dispatched,"skipped":skipped,"missing":missing,"duplicates":matched-observed,
 "uncertain":uncertain,"awaiting":awaiting,"switchSlots":switches,"actualSkips":skips,"actualUnconfirmed":unconfirmed,
 "actualStarts":rows.len()-skips-unconfirmed,"unmatched":rows.len()-matched,"recent":recent}),
    )
}

pub(in crate::panel) fn overview(db: &Connection, at: i64, metrics: &mut Value) -> Result<()> {
    let w = Window::new(db, at)?;
    let mut summary = Page::new("", 1, None);
    metrics["audit"] = panel(db, &w, &mut summary)?;
    metrics["systemAudit"] = system(db, &w, &mut summary)?;
    Ok(())
}

pub(in crate::panel) fn anomalies(
    db: &Connection,
    params: &HashMap<String, String>,
    root: &Path,
) -> Result<Value> {
    let get = |k: &str| params.get(k).map(String::as_str);
    let bad = json!({"code":400});
    let Some(source @ ("panel" | "system")) = get("source") else {
        return Ok(bad);
    };
    let Some(kind @ ("missing" | "skipped" | "unconfirmed")) = get("kind") else {
        return Ok(bad);
    };
    let Some(at) = get("at")
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|t| *t > 0 && *t <= 9_007_199_254_740_991)
    else {
        return Ok(bad);
    };
    let Ok(index) = get("page").unwrap_or("1").parse::<usize>() else {
        return Ok(bad);
    };
    let revision = get("revision");
    let live = get("live").unwrap_or("false").to_ascii_lowercase();
    if index == 0
        || revision.is_some_and(|v| v.len() != 64 || !v.bytes().all(|b| b.is_ascii_hexdigit()))
        || !matches!(live.as_str(), "true" | "false")
    {
        return Ok(bad);
    }
    let live = live == "true";
    let now = super::now();
    if at > now {
        return Ok(bad);
    }
    let yesterday = db.query_row(
        "SELECT unixepoch('now','localtime','start of day','-1 day','utc')*1000",
        [],
        |r| r.get::<_, i64>(0),
    )?;
    let expired = json!({"code":200,"data":{"status":"expired"}});
    if at < yesterday {
        return Ok(if live { expired } else { bad });
    }
    let w = Window::new(db, at)?;
    if live && now >= w.next {
        return Ok(expired);
    }
    let mut page = Page::new(kind, index, revision);
    let mut summary = json!({});
    if source == "panel" {
        summary["audit"] = panel(db, &w, &mut page)?;
    } else {
        summary["systemAudit"] = system(db, &w, &mut page)?;
    }
    let audit = &summary[if source == "panel" {
        "audit"
    } else {
        "systemAudit"
    }];
    if live && (audit.is_null() || number(audit, "since") > w.through) {
        return Ok(json!({"code":200,"data":{"status":"unavailable"}}));
    }
    if audit.is_null() {
        return Ok(json!({"code":409}));
    }
    let mut data = page.finish(db, &root.join("log"))?;
    if live && super::now() >= w.next {
        return Ok(expired);
    }
    data["serverNow"] = json!(now);
    data["expiresAt"] = json!(w.next);
    data["zone"] = json!(w.zone);
    data["summary"] = summary;
    Ok(json!({"code":200,"data":data}))
}
