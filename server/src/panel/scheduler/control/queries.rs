//! Mirror the develop display projection without writing scheduler state.
use super::super::{calendar::Calendar, now, zone};
use super::{Database, Extension, Reply, Response, Uri, validation};
use crate::panel::task_reads::{Searches, Window};
use crate::{TASK_COLUMNS, panel::data::encode_uri, record};
use axum::{
    body::Bytes,
    extract::{Path, State},
    response::IntoResponse,
};
use rusqlite::{Connection, OptionalExtension, params_from_iter, types::Value as Sql};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const STATUS:&str="CASE WHEN EXISTS(SELECT 1 FROM CronTriggers WHERE cron_id=Crontabs.id AND state='running') THEN 0
 WHEN status=1 AND EXISTS(SELECT 1 FROM CronTriggers WHERE cron_id=Crontabs.id AND state='queued') THEN 3 ELSE status END";
// Unary + is a no-op in SQLite. Match the expression index only on this
// path so live-status and custom sorts retain their previous tie order.
const STORED_ORDER: &str =
    "ORDER BY +isPinned DESC,isDisabled ASC,status ASC,createdAt DESC,id ASC";
fn columns() -> String {
    TASK_COLUMNS.replace(",status,", &format!(",{STATUS} AS status,"))
}
fn params(uri: &Uri) -> BTreeMap<String, String> {
    form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .into_owned()
        .collect()
}
fn upcoming(row: &mut Value, at: i64, cache: &mut BTreeMap<String, Option<i64>>) {
    // Match develop's withNextRun on older SQLite projections. Never
    // rewrite the stored definition or relax scheduler validation here.
    if let Some(extra) = row.get_mut("extra_schedules").filter(|v| !v.is_null()) {
        if let Value::String(text) = extra {
            *extra = serde_json::from_str(text).unwrap_or(Value::Null);
        }
        match extra {
            Value::Array(items) => items.retain(|item| item["schedule"].is_string()),
            _ => *extra = json!([]),
        }
    }
    let next = (|| {
        if row["isDisabled"] == 1 || row["saved"] == false {
            return None;
        }
        let mut first = i64::MAX;
        for s in std::iter::once(&row["schedule"]).chain(
            row["extra_schedules"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|v| &v["schedule"]),
        ) {
            let rule = s.as_str()?;
            let t = *cache
                .entry(rule.to_owned())
                .or_insert_with(|| Calendar::parse(rule)?.next(at));
            first = first.min(t?);
        }
        Some(first)
    })();
    row["nextRunTime"] = json!(next);
}
pub(super) async fn preview(uri: Uri, Extension(en): Extension<bool>) -> Response {
    let args = params(&uri);
    let Some(source) = args.get("schedule").filter(|s| !s.is_empty()) else {
        return validation("query", json!(["schedule"]), "\"schedule\" is required");
    };
    let mut times = vec![];
    if let Some(calendar) = Calendar::parse(source) {
        let mut after = now();
        for _ in 0..3 {
            let Some(t) = calendar.next(after) else { break };
            times.push(t);
            after = t;
        }
    }
    if times.len() != 3 {
        return Reply::error(
            400,
            if en {
                "Invalid cron expression"
            } else {
                "Cron表达式格式有误"
            },
        )
        .response();
    }
    Reply::new(json!({"code":200,"data":{"times":times,"timezone":zone()}})).response()
}
pub(super) fn missing(id: i64) -> Reply {
    Reply::error(500, &format!("Cron {} not found", json!({"id":id})))
}
pub(super) async fn one(State(db): State<Database>, Path(key): Path<String>) -> Response {
    let Ok(id) = key.parse::<i64>() else {
        return validation("params", json!(["id"]), "\"id\" must be a number");
    };
    let result = db
        .read(move |conn| {
            let row = conn
                .query_row(
                    &format!("SELECT {} FROM Crontabs WHERE id=?1", columns()),
                    [id],
                    record,
                )
                .optional()?;
            let Some(mut row) = row else {
                return Ok(missing(id).body);
            };
            upcoming(&mut row, now(), &mut BTreeMap::new());
            Ok(json!({"code":200,"data":row}))
        })
        .await;
    match result {
        Ok(body) => Reply::new(body.0).response(),
        Err(status) => status.into_response(),
    }
}

// Only schema columns, fixed operators and direction keywords can enter SQL.
// Bind every value, including JSON arrays and the encoded search alternative.
fn field(name: &str) -> Option<&str> {
    if name == "status" {
        Some(STATUS)
    } else {
        TASK_COLUMNS.split(',').find(|&s| s == name)
    }
}
#[derive(Default)]
struct Query {
    simple_search: bool,
    conditions: Vec<String>,
    order: Vec<String>,
    args: Vec<Sql>,
}
impl Query {
    fn bind(&mut self, value: impl Into<Sql>) -> String {
        self.args.push(value.into());
        format!("?{}", self.args.len())
    }
    fn contains(&mut self, column: &str, s: &str, negative: bool) -> String {
        // Sequelize quotes LIKE values on JSON attributes. The view builder
        // also compares the raw SQLite column, unlike the search box.
        let pattern = |text: &str| {
            let p = format!("%{text}%");
            if matches!(column, "labels" | "extra_schedules") {
                json!(p).to_string()
            } else {
                p
            }
        };
        let a = self.bind(pattern(s));
        let encoded = encode_uri(s);
        if encoded == s {
            return if negative {
                format!("({column} NOT LIKE {a})")
            } else {
                format!("({column} LIKE {a})")
            };
        }
        let b = self.bind(pattern(&encoded));
        if negative {
            format!("({column} NOT LIKE {a} AND {column} NOT LIKE {b})")
        } else {
            format!("({column} LIKE {a} OR {column} LIKE {b})")
        }
    }
    fn filter(&mut self, name: &str, value: &Value, op: &str) -> Option<String> {
        let col = field(name)?;
        if matches!(op, "Reg" | "NotReg") {
            let s = value.as_str()?;
            let not = op == "NotReg";
            let attr = self.contains(col, s, not);
            if matches!(col, "labels" | "extra_schedules") {
                let raw = self.contains(&format!("Crontabs.{col}"), s, not);
                return Some(format!("({attr} OR {raw})"));
            }
            return Some(attr);
        }
        if !matches!(op, "In" | "Nin") {
            return None;
        }
        if col == "labels" {
            // A saved view may contain a scalar, an array or legacy nested arrays.
            // Compare decoded strings exactly, even for quotes and LIKE wildcards.
            let arg = self.bind(value.to_string());
            let negate = if op == "Nin" { "NOT " } else { "" };
            return Some(format!(
                "{negate}EXISTS (SELECT 1 FROM json_each(
                    CASE WHEN json_valid(labels) AND substr(ltrim(labels),1,1)='['
                         THEN labels ELSE '[]' END
                 ) AS label WHERE label.type='text' AND label.value IN
                    (SELECT atom FROM json_tree({arg}) WHERE type='text'))"
            ));
        }
        let values = if value.is_array() {
            value.clone()
        } else {
            json!([value])
        };
        let disabled = values.as_array()?.contains(&json!(2));
        let arg = self.bind(values.to_string());
        let set = format!("(SELECT value FROM json_each({arg}))");
        Some(match (op, name, disabled) {
            ("Nin", "status", true) => {
                format!("(({col} NOT IN {set} OR {col} IS NULL) AND isDisabled<>1)")
            }
            ("Nin", _, _) => format!("({col} NOT IN {set} OR {col} IS NULL)"),
            (_, "status", true) => format!("({col} IN {set} OR isDisabled=1)"),
            (_, "status", false) => format!("({col} IN {set} AND isDisabled=0)"),
            _ => format!("{col} IN {set}"),
        })
    }
    fn sort(&mut self, item: &Value, key: &str) -> Option<()> {
        let col = field(item[key].as_str()?)?;
        let dir = item["type"].as_str()?.to_ascii_uppercase();
        if !matches!(dir.as_str(), "ASC" | "DESC") {
            return None;
        }
        self.order.insert(0, format!("{col} {dir}"));
        Some(())
    }
    fn search(&mut self, s: &str) -> String {
        let mut it = s.split(':');
        let name = it.next().unwrap_or_default();
        let mut terms = vec![];
        if matches!(name, "name" | "command" | "schedule" | "label") {
            terms.push(self.contains(
                if name == "label" { "labels" } else { name },
                it.next().unwrap_or("undefined"),
                false,
            ))
        } else {
            for col in ["name", "command", "schedule", "labels"] {
                terms.push(self.contains(col, s, false))
            }
        }
        format!("({})", terms.join(" OR "))
    }
    fn search_pages<T>(
        db: &mut Connection,
        terms: Vec<String>,
        size: i64,
        encode: impl Fn(Selection) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<Vec<T>> {
        let mut pages = Vec::with_capacity(terms.len());
        while pages.len() < terms.len() {
            let selected = Self::search_slice(db, &terms[pages.len()..], size)?;
            for page in selected {
                pages.push(encode(page)?);
            }
        }
        Ok(pages)
    }

    fn search_slice(
        db: &mut Connection,
        terms: &[String],
        size: i64,
    ) -> rusqlite::Result<Vec<Selection>> {
        if !(1..=500).contains(&size) || !(1..=8).contains(&terms.len()) {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let tx = db.transaction()?;
        let mut counter = Self::default();
        let predicates = terms
            .iter()
            .map(|term| counter.search(term))
            .collect::<Vec<_>>();
        // Look up a sparse set of hits directly. The same numbered parameters
        // serve the filter and the bit mask, so matching semantics (including
        // NULL, LIKE and URI encoding) are identical to the ungrouped search.
        // Do not pull a large or unselective result across the SQLite boundary.
        const PREFIX: usize = 32;
        let mask = predicates
            .iter()
            .enumerate()
            .map(|(i, expr)| format!("CASE WHEN {expr} THEN {} ELSE 0 END", 1usize << i))
            .collect::<Vec<_>>()
            .join(" | ");
        let mut counts = vec![0i64; terms.len()];
        let mut ids = vec![None; terms.len()];
        let mut resume = None;
        {
            let sql = format!(
                "SELECT id,{mask} FROM Crontabs WHERE {} ORDER BY id LIMIT {PREFIX}",
                predicates.join(" OR ")
            );
            let mut stmt = tx.prepare_cached(&sql)?;
            let mut cursor = stmt.query(params_from_iter(&counter.args))?;
            for seen in 1..=PREFIX {
                let Some(row) = cursor.next()? else { break };
                let id: i64 = row.get(0)?;
                let mut hits = row.get::<_, u32>(1)?;
                while hits != 0 {
                    let i = hits.trailing_zeros() as usize;
                    counts[i] += 1;
                    ids[i] = Some(id);
                    hits &= hits - 1;
                }
                if seen == PREFIX {
                    resume = Some(id);
                }
            }
        }
        // Count only the unseen suffix in the same read transaction. A sole
        // hit in that suffix has no remembered id and uses the normal SELECT.
        if let Some(last) = resume {
            let fields = predicates
                .iter()
                .map(|expr| format!("count(*) FILTER (WHERE {expr})"))
                .collect::<Vec<_>>();
            let after = counter.bind(last);
            let sql = format!(
                "SELECT {} FROM Crontabs WHERE id > {after}",
                fields.join(",")
            );
            tx.prepare_cached(&sql)?
                .query_row(params_from_iter(&counter.args), |row| {
                    for (i, count) in counts.iter_mut().enumerate() {
                        *count += row.get::<_, i64>(i)?;
                    }
                    Ok(())
                })?;
        }
        let mut pages = Vec::with_capacity(terms.len());
        let by_id = format!("SELECT {} FROM Crontabs WHERE id=?1", columns());
        // Charge hits, not requested page sizes. If several terms are dense,
        // finish this prefix outside SQLite and recount the remaining terms
        // in a fresh snapshot. Never mix a count with rows from another read.
        let mut remaining = 1000;
        for ((term, count), id) in terms.iter().zip(counts).zip(ids) {
            let needed = count.min(size);
            if needed > remaining {
                break;
            }
            remaining -= needed;
            if count == 0 {
                pages.push(Selection::empty(0));
                continue;
            }
            if count == 1
                && let Some(id) = id
            {
                // No sorting or second LIKE scan is needed for a unique hit.
                let row = tx.prepare_cached(&by_id)?.query_row([id], record)?;
                pages.push(Selection {
                    rows: SelectedRows::Projected(vec![row]),
                    total: Some(1),
                });
                continue;
            }
            let args = BTreeMap::from([("searchValue".to_owned(), term.clone())]);
            let q = Self::build(&args).ok_or(rusqlite::Error::InvalidQuery)?;
            pages.push(q.select(&tx, 1, size, 1, Some(count))?);
        }
        tx.commit()?;
        if size > 100 {
            crate::readers::wake_writer();
        }
        Ok(pages)
    }
    fn build(args: &BTreeMap<String, String>) -> Option<Self> {
        let decode = |key: &str| {
            args.get(key)
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .unwrap_or_default()
        };
        let view = decode("queryString");
        let mut q = Self::default();
        let mut parts = Vec::new();
        for item in view["filters"].as_array().into_iter().flatten() {
            parts.push(q.filter(
                item["property"].as_str()?,
                &item["value"],
                item["operation"].as_str()?,
            )?);
        }
        if !parts.is_empty() {
            q.conditions.push(format!(
                "({})",
                parts.join(if view["filterRelation"] == "or" {
                    " OR "
                } else {
                    " AND "
                })
            ))
        }
        if let Some(s) = args.get("searchValue").filter(|s| !s.is_empty()) {
            q.simple_search = args
                .keys()
                .all(|k| matches!(k.as_str(), "page" | "size" | "searchValue"));
            let condition = q.search(s);
            q.conditions.push(condition);
        }
        if let Some(filters) = decode("filters").as_object() {
            for (name, v) in filters {
                if v.is_null() {
                    continue;
                }
                let term = q.filter(name, v, "In")?;
                q.conditions.push(term);
            }
        }
        for sort in view["sorts"].as_array().into_iter().flatten() {
            q.sort(sort, "property")?
        }
        let sort = decode("sorter");
        if sort["field"].is_string() && sort["type"].is_string() {
            q.sort(&sort, "field")?
        }
        q.order.push(format!(
            "isPinned DESC,isDisabled ASC,{STATUS} ASC,createdAt DESC"
        ));
        Some(q)
    }
    #[cfg(test)]
    fn read(self, db: &mut Connection, page: i64, size: i64) -> rusqlite::Result<Value> {
        self.read_window(db, page, size, 1)?.finish()
    }
    fn read_window(
        self,
        db: &mut Connection,
        page: i64,
        size: i64,
        width: i64,
    ) -> rusqlite::Result<Selection> {
        let tx = db.transaction()?;
        let page = self.select(&tx, page, size, width, None)?;
        tx.commit()?;
        if size > 100 {
            crate::readers::wake_writer();
        }
        Ok(page)
    }
    fn select(
        mut self,
        tx: &Connection,
        page: i64,
        size: i64,
        width: i64,
        known_count: Option<i64>,
    ) -> rusqlite::Result<Selection> {
        let mut source = "FROM Crontabs".to_owned();
        if !self.conditions.is_empty() {
            source.push_str(&format!(" WHERE {}", self.conditions.join(" AND ")))
        }
        let common = self.conditions.is_empty() && self.order.len() == 1;
        let order = self.order.join(",");
        let projection = columns();
        let mut sql = format!("SELECT {projection} {source} ORDER BY {order}");
        let mut total = None;
        if page > 0 && size > 0 {
            let count: i64 = if let Some(n) = known_count {
                n
            } else if self.conditions.is_empty() {
                tx.prepare_cached("SELECT count(*) FROM Crontabs")?
                    .query_row([], |r| r.get(0))?
            } else {
                tx.query_row(
                    &format!("SELECT count(*) {source}"),
                    params_from_iter(&self.args),
                    |r| r.get(0),
                )?
            };
            total = Some(count);
            let offset = (page - 1).saturating_mul(size);
            if offset >= count {
                return Ok(Selection::empty(count));
            }
            let limit = format!(
                "LIMIT {} OFFSET {}",
                self.bind(size.saturating_mul(width)),
                self.bind(offset)
            );
            // Keep commands and hooks out of the offset sorter. For small results
            // the extra page lookup costs more than sorting the projected rows.
            // Custom sorts keep their original plan, including ties on indexed fields.
            // Both existence probes and the page are read under the same
            // transaction. Never sort on a stored status when a trigger can
            // override it. Probe each partial trigger index independently.
            // A plain LIKE search can walk the same ordered index. Retain
            // the predicate and its bindings, and never bypass live status.
            if (common || self.simple_search)
                && count >= 1024
                && !tx
                    .prepare_cached(
                        "SELECT EXISTS(SELECT 1 FROM CronTriggers WHERE state='running') OR
                 EXISTS(SELECT 1 FROM CronTriggers WHERE state='queued')",
                    )?
                    .query_row([], |r| r.get::<_, bool>(0))?
            {
                sql = format!("SELECT {TASK_COLUMNS} {source} {STORED_ORDER} {limit}");
            } else if self.order.len() == 1 && count > size.saturating_mul(4) {
                sql = format!(
                    "SELECT {projection} FROM Crontabs WHERE id IN \
                     (SELECT id {source} ORDER BY {order},id ASC {limit}) \
                     ORDER BY {order},id ASC"
                );
            } else {
                sql.push(' ');
                sql.push_str(&limit);
            }
        }
        let collect = |stmt: &mut rusqlite::Statement<'_>| {
            stmt.query_map(params_from_iter(&self.args), record)?
                .collect::<rusqlite::Result<Vec<_>>>()
        };
        // Only cache fixed shapes. Filter values, view definitions and response
        // data must not accumulate across requests on pooled readers.
        // Release the shared lock before converting dates, JSON and
        // schedules, including dense pages. Keep the existing 1,000-row
        // materialization bound and avoid caching arbitrary query shapes.
        let span = size.saturating_mul(width);
        let rows = if (common || self.simple_search || known_count.is_some())
            && total.is_some()
            && (1..=500).contains(&size)
            && (1..=1000).contains(&span)
        {
            let names: Vec<_> = TASK_COLUMNS.split(',').collect();
            let cells = {
                let mut stmt = tx.prepare_cached(&sql)?;
                let mut cursor = stmt.query(params_from_iter(&self.args))?;
                let capacity = span.min(total.unwrap_or_default()).max(0) as usize;
                let mut cells = Vec::with_capacity(names.len() * capacity);
                while let Some(row) = cursor.next()? {
                    for col in 0..names.len() {
                        let raw = row.get_ref(col)?;
                        cells.push(match raw {
                            rusqlite::types::ValueRef::Text(_) => {
                                Sql::Text(raw.as_str()?.to_owned())
                            }
                            other => Sql::from(other),
                        });
                    }
                }
                cells
            };
            SelectedRows::Raw(cells)
        } else if common {
            SelectedRows::Projected(collect(&mut *tx.prepare_cached(&sql)?)?)
        } else {
            SelectedRows::Projected(collect(&mut tx.prepare(&sql)?)?)
        };
        Ok(Selection { rows, total })
    }
}

enum SelectedRows {
    Raw(Vec<Sql>),
    Projected(Vec<Value>),
}
struct Selection {
    rows: SelectedRows,
    total: Option<i64>,
}
impl Selection {
    fn empty(count: i64) -> Self {
        Self {
            rows: SelectedRows::Projected(Vec::new()),
            total: Some(count),
        }
    }
    // Keep one projection per large result, after releasing the read
    // transaction. A repeated cell is reusable only within this snapshot.
    // The ordinary path handles short, filtered and unbounded results.
    fn packed(&self, width: i64, size: i64) -> rusqlite::Result<Option<Vec<Bytes>>> {
        let (SelectedRows::Raw(cells), Some(total)) = (&self.rows, self.total) else {
            return Ok(None);
        };
        let columns = TASK_COLUMNS
            .as_bytes()
            .iter()
            .filter(|&&c| c == b',')
            .count()
            + 1;
        if cells.len() < 64 * columns {
            return Ok(None);
        }
        let names: Vec<_> = TASK_COLUMNS.split(',').collect();
        let mut row = crate::project(&names, |_| Ok(rusqlite::types::ValueRef::Null))?;
        let mut previous: Option<&[Sql]> = None;
        let mut rows = cells.chunks_exact(columns);
        let mut pages = Vec::with_capacity(width as usize);
        let mut cache = BTreeMap::new();
        let at = now();
        for _ in 0..width {
            let mut body = Vec::new();
            body.extend_from_slice(br#"{"code":200,"data":{"data":["#);
            for (offset, next) in rows.by_ref().take(size as usize).enumerate() {
                // project() inserted the fixed TASK_COLUMNS in order.
                // upcoming() appends nextRunTime and normalizes extra_schedules.
                // Always restore the latter, even when adjacent SQL values match.
                let fields = row.as_object_mut().unwrap().values_mut();
                for (i, (field, &name)) in fields.zip(&names).enumerate() {
                    if name == "extra_schedules" || previous.is_none_or(|old| old[i] != next[i]) {
                        *field = crate::project_cell(i, name, (&next[i]).into())?;
                    }
                }
                previous = Some(next);
                upcoming(&mut row, at, &mut cache);
                if offset != 0 {
                    body.push(b',');
                }
                crate::response::write_value(&row, &mut body);
            }
            body.extend_from_slice(br#"],"total":"#);
            crate::response::write_value(&json!(total), &mut body);
            body.extend_from_slice(b"}}");
            pages.push(Bytes::from(body));
        }
        debug_assert!(rows.next().is_none());
        Ok(Some(pages))
    }

    fn bytes(self, size: i64) -> rusqlite::Result<Bytes> {
        if let Some(mut pages) = self.packed(1, size)? {
            return pages.pop().ok_or(rusqlite::Error::InvalidQuery);
        }
        Ok(crate::response::encode(&self.finish()?).into())
    }

    fn finish(self) -> rusqlite::Result<Value> {
        let total = self.total;
        let mut rows = match self.rows {
            SelectedRows::Projected(rows) => rows,
            SelectedRows::Raw(cells) => {
                let names: Vec<_> = TASK_COLUMNS.split(',').collect();
                cells
                    .chunks_exact(names.len())
                    .map(|row| crate::project(&names, |i| Ok((&row[i]).into())))
                    .collect::<rusqlite::Result<Vec<_>>>()?
            }
        };
        let mut cache = BTreeMap::new();
        let at = now();
        for row in &mut rows {
            upcoming(row, at, &mut cache)
        }
        let total = total.unwrap_or(rows.len() as i64);
        let mut body = json!({"code":200,"data":{"data":null,"total":total}});
        body["data"]["data"] = Value::Array(rows);
        Ok(body)
    }
}
pub(super) async fn list(
    State(db): State<Database>,
    uri: Uri,
    window: Option<Extension<Window>>,
    search: Option<Extension<Searches>>,
) -> Response {
    let args = params(&uri);
    let Some(q) = Query::build(&args) else {
        return Reply::error(400, "Invalid task filter or sort").response();
    };
    let integer = |k: &str| {
        args.get(k)
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or_default()
    };
    let (page, size) = (integer("page"), integer("size"));
    if let Some(Extension(group)) = search {
        // Keep the same bounded group open until a reader actually
        // starts. No batching timer or extra place in the admission queue.
        return match db
            .read_result(move |db| {
                Query::search_pages(db, group.seal(), size, |page| page.bytes(size))
            })
            .await
        {
            Ok(pages) => Searches::response(pages),
            Err(status) => status.into_response(),
        };
    }
    if let Some(Extension(w)) = window {
        return db
            .read_result(move |db| {
                let selection = q.read_window(db, w.first, size, w.width)?;
                if let Some(pages) = selection.packed(w.width, size)? {
                    return Ok(w.packed(pages));
                }
                selection.finish().map(|doc| w.response(doc))
            })
            .await
            .into_response();
    }
    // Initial readers do not have a group yet. Avoid scanning a second
    // time for a single sparse match, using the very same snapshot plan.
    if page == 1
        && (1..=500).contains(&size)
        && args.len() == 3
        && let Some(term) = args
            .get("searchValue")
            .filter(|v| !v.is_empty() && v.len() <= 256)
    {
        let terms = vec![term.clone()];
        return db
            .read_result(move |db| {
                Query::search_pages(db, terms, size, |page| page.bytes(size))?
                    .pop()
                    .map(json_body)
                    .ok_or(rusqlite::Error::InvalidQuery)
            })
            .await
            .into_response();
    }
    db.read_result(move |db| q.read_window(db, page, size, 1)?.bytes(size).map(json_body))
        .await
        .into_response()
}

fn json_body(bytes: Bytes) -> Response {
    (
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        bytes,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_normalizes_legacy_rules_even_for_disabled_tasks() {
        let valid = json!({"schedule":"* * * * *"});
        let mut cache = BTreeMap::new();
        for (extra, expected) in [
            (Value::Null, Value::Null),
            (json!([{}, null, valid]), json!([valid])),
            (json!(json!([valid]).to_string()), json!([valid])),
            (json!("malformed"), json!([])),
            (json!({"schedule": 3}), json!([])),
        ] {
            let mut row = json!({"isDisabled":1,"extra_schedules":extra});
            upcoming(&mut row, 0, &mut cache);
            assert_eq!(row["extra_schedules"], expected);
            assert!(row["nextRunTime"].is_null());
        }
    }

    #[test]
    fn saved_views_compare_whole_labels_and_include_unlabelled_tasks() -> rusqlite::Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("../../../db/sql/panel_schema.sql"))?;
        for (id, labels) in [
            (1, Some(json!(["已封号"]))),
            (2, Some(json!(["已封号", "工具"]))),
            (3, Some(json!(["未已封号", "VIP"]))),
            (4, Some(json!(["a\"b", "50%", "vip"]))),
            (5, Some(json!([]))),
            (6, None),
        ] {
            db.execute(
                "INSERT INTO Crontabs(id,name,command,labels,status,saved,isPinned,isDisabled,createdAt,updatedAt)
                 VALUES(?1,'job'||?1,'true',?2,1,0,0,0,'2026-01-01','2026-01-01')",
                rusqlite::params![id, labels.map(|v| v.to_string())],
            )?;
        }
        let mut check = |view: Value, expected: Vec<i64>| -> rusqlite::Result<()> {
            let args = BTreeMap::from([("queryString".into(), view.to_string())]);
            let result = Query::build(&args).unwrap().read(&mut db, 1, 10)?;
            let mut ids: Vec<_> = result["data"]["data"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["id"].as_i64().unwrap())
                .collect();
            ids.sort_unstable();
            assert_eq!(ids, expected, "{view}");
            assert_eq!(result["data"]["total"], ids.len());
            Ok(())
        };
        for (value, matches) in [
            (json!(["已封号"]), vec![1, 2]),
            (json!("已封号"), vec![1, 2]),
            (json!([["已封号"]]), vec![1, 2]),
            (json!(["工具", "VIP"]), vec![2, 3]),
            (json!(["a\"b"]), vec![4]),
            (json!(["50%"]), vec![4]),
            (json!(["%"]), vec![]),
            (json!([]), vec![]),
        ] {
            for op in ["In", "Nin"] {
                let view = json!({"filters":[{"property":"labels","operation":op,"value":value}]});
                let expected = (1..=6)
                    .filter(|id| matches.contains(id) == (op == "In"))
                    .collect();
                check(view, expected)?;
            }
        }
        let filters = json!([
            {"property":"labels","operation":"In","value":["已封号"]},
            {"property":"labels","operation":"Nin","value":["工具"]}
        ]);
        check(json!({"filters":filters}), vec![1])?;
        check(
            json!({"filters":filters,"filterRelation":"or"}),
            (1..=6).collect(),
        )
    }

    #[test]
    fn single_search_matches_independent_count_and_page() -> rusqlite::Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("../../../db/sql/panel_schema.sql"))?;
        db.execute_batch("WITH RECURSIVE ids(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM ids WHERE i<67)
            INSERT INTO Crontabs(id,name,command,status,saved,isPinned,isDisabled,createdAt,updatedAt)
            SELECT i,'作业'||i,'echo '||i,1,0,i%7=0,0,'2026-01-01','2026-01-01' FROM ids;")?;
        for term in [
            "name:作业67",
            "作业",
            "command:echo 2",
            "label:X",
            "%",
            "_",
            "no hits",
        ] {
            for size in [1, 10, 32, 500] {
                let q =
                    Query::build(&BTreeMap::from([("searchValue".into(), term.into())])).unwrap();
                let pages =
                    Query::search_pages(&mut db, vec![term.into()], size, Selection::finish)?;
                assert_eq!(pages[0], q.read(&mut db, 1, size)?);
            }
        }
        Ok(())
    }

    #[test]
    fn grouped_search_and_large_pages_match_independent_reads() -> rusqlite::Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("../../../db/sql/panel_schema.sql"))?;
        for limit in [135, 1050] {
            db.execute_batch(&format!("DELETE FROM Crontabs;
              WITH RECURSIVE ids(id) AS (VALUES(1) UNION ALL SELECT id+1 FROM ids WHERE id<{limit})
              INSERT INTO Crontabs(id,name,command,status,saved,isPinned,isDisabled,createdAt,updatedAt)
              SELECT id,'job'||id,'echo '||id,1,0,id%11=0,id%9=0,'2026-01-01','2026-01-01' FROM ids;
              UPDATE Crontabs SET name='中文 空格' WHERE id=2;
              UPDATE Crontabs SET name='%E4%B8%AD%E6%96%87' WHERE id=3;"))?;
            if limit == 1050 {
                let dense = ["job", "command:echo", "%", "name:job"].map(String::from);
                assert_eq!(Query::search_slice(&mut db, &dense, 500)?.len(), 2);
                let sparse = ["job135", "job134", "job133", "missing"].map(String::from);
                assert_eq!(Query::search_slice(&mut db, &sparse, 500)?.len(), 4);
            }
            for terms in [
                [
                    "job",
                    "command:echo",
                    "%",
                    "name:job",
                    "missing",
                    "job134",
                    "job133",
                    "_",
                ],
                [
                    "name:job135",
                    "name:job4",
                    "name:job135",
                    "name:job133",
                    "name:job109",
                    "command:echo 101",
                    "job124",
                    "missing",
                ],
                [
                    "%",
                    "name:job135",
                    "name:job31",
                    "name:job32",
                    "name:job33",
                    "name:job34",
                    "name:job130",
                    "name:job999",
                ],
                [
                    "name:job135",
                    "name:job1",
                    "%",
                    "空格",
                    "中文",
                    "missing",
                    "command:echo 9",
                    "job_",
                ],
                [
                    "job133",
                    "job133",
                    "name:job12",
                    "schedule:1",
                    "label:X",
                    "a'b",
                    "name:job99",
                    "命令",
                ],
            ] {
                for size in [10, 13, 20, 50, 100, 200, 500] {
                    let width = (100usize / size as usize).clamp(4, 8);
                    for chunk in terms.chunks(width) {
                        let searches = chunk.iter().map(|term| (*term).to_owned()).collect();
                        let batch =
                            Query::search_pages(&mut db, searches, size, Selection::finish)?;
                        for (i, term) in chunk.iter().enumerate() {
                            let q = Query::build(&BTreeMap::from([(
                                "searchValue".to_owned(),
                                term.to_string(),
                            )]))
                            .unwrap();
                            assert_eq!(batch[i], q.read(&mut db, 1, size)?, "term {term}, {size}");
                        }
                    }
                }
            }
            for size in [51, 100, 200, 500] {
                for first in [1, 3, 119] {
                    let q = || Query::build(&BTreeMap::new()).unwrap();
                    let pair = q().read_window(&mut db, first, size, 2)?.finish()?;
                    let mut expected = vec![];
                    for page in [first, first + 1] {
                        let doc = q().read(&mut db, page, size)?;
                        expected.extend_from_slice(doc["data"]["data"].as_array().unwrap());
                        assert_eq!(doc["data"]["total"], pair["data"]["total"]);
                    }
                    assert_eq!(pair["data"]["data"], Value::Array(expected));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn packed_rows_match_single_reads_across_changes_and_partial_pages() -> rusqlite::Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("../../../db/sql/panel_schema.sql"))?;
        db.execute_batch(r#"WITH RECURSIVE ids(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM ids WHERE i<99)
          INSERT INTO Crontabs(id,name,command,saved,status,isDisabled,createdAt,updatedAt)
          SELECT i,'任务"' || i,'echo ' || i,0,1,i%2,'2026-01-01 10:20:30.123 +08:00',
            '2026-01-01 00:00:00' FROM ids;
          UPDATE Crontabs SET labels='["x",{"9":1,"1":2}]',extra_schedules='[null,{"schedule":"0 0 * * *"}]' WHERE id%3=0;
          UPDATE Crontabs SET work_dir='/', pid=9007199254740993 WHERE id%5=0;"#)?;
        let query = || Query::build(&BTreeMap::new()).unwrap();
        for size in [64, 80, 100] {
            let window = query().read_window(&mut db, 1, size, 2)?;
            let packed = window.packed(2, size)?.unwrap();
            assert_eq!(packed.len(), 2);
            for (i, bytes) in packed.iter().enumerate() {
                let expected = query().read(&mut db, i as i64 + 1, size)?;
                assert_eq!(bytes.as_ref(), crate::response::encode(&expected));
            }
        }
        db.execute("UPDATE Crontabs SET labels='broken' WHERE id=99", [])?;
        let bad = query().read_window(&mut db, 1, 100, 1)?;
        assert!(bad.packed(1, 100).is_err());
        assert!(bad.finish().is_err());
        Ok(())
    }

    #[test]
    fn large_default_pages_preserve_live_order() -> rusqlite::Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("../../../db/sql/panel_schema.sql"))?;
        db.execute_batch(
            "WITH RECURSIVE ids(id) AS (VALUES(1) UNION ALL SELECT id+1 FROM ids WHERE id<2049)
             INSERT INTO Crontabs(id,name,command,status,saved,isPinned,isDisabled,createdAt,updatedAt)
             SELECT id,'row'||id,'true',1,0,id%11=0,id%9=0,'2026-01-01','2026-01-01' FROM ids;",
        )?;
        let plan = db
            .prepare(&format!(
                "EXPLAIN QUERY PLAN SELECT {TASK_COLUMNS} FROM Crontabs {STORED_ORDER} LIMIT 1000 OFFSET 1000"
            ))?
            .query_map([], |r| r.get::<_, String>(3))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert!(plan.iter().any(|s| s.contains("cron_list_stored_status")));
        assert!(!plan.iter().any(|s| s.contains("TEMP B-TREE")));
        for change in [
            "",
            "INSERT INTO CronTriggers(id,cron_id,state,source,observed_at) VALUES ('q',1,'queued','manual',0)",
            "INSERT INTO CronTriggers(id,cron_id,state,source,observed_at) VALUES ('r',2,'running','manual',0)",
            "DELETE FROM CronTriggers WHERE id='q'",
            "DELETE FROM CronTriggers",
            "DROP INDEX cron_list_stored_status",
        ] {
            db.execute_batch(change)?;
            for args in [
                BTreeMap::new(),
                BTreeMap::from([("searchValue".into(), "name:row".into())]),
                BTreeMap::from([("searchValue".into(), "echo 1".into())]),
            ] {
                let query = || Query::build(&args).unwrap();
                let all = query().read(&mut db, 0, 0)?;
                let rows = all["data"]["data"].as_array().unwrap();
                for (i, expected) in rows.chunks(1000).enumerate() {
                    let selection = query().read_window(&mut db, 2 * i as i64 + 1, 500, 2)?;
                    let packed = selection.packed(2, 500)?;
                    let part = selection.finish()?;
                    if let Some(pages) = packed {
                        for (offset, bytes) in pages.iter().enumerate() {
                            let doc = query().read(&mut db, (2 * i + offset + 1) as i64, 500)?;
                            assert_eq!(bytes.as_ref(), crate::response::encode(&doc));
                        }
                    }
                    assert_eq!(part["data"]["total"], rows.len());
                    assert_eq!(part["data"]["data"].as_array().unwrap(), expected);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn paged_tasks_match_full_projection_across_trigger_changes() -> rusqlite::Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("../../../db/sql/panel_schema.sql"))?;
        db.execute_batch(
            "WITH RECURSIVE ids(id) AS (VALUES(1) UNION ALL SELECT id+1 FROM ids WHERE id<137)
             INSERT INTO Crontabs(id,name,command,status,saved,isPinned,isDisabled,createdAt,updatedAt)
             SELECT id,'job'||id,'echo '||id,1,0,id%11=0,id%9=0,'2026-01-01','2026-01-01' FROM ids;
             INSERT INTO CronTriggers(id,cron_id,state,source,observed_at) VALUES
             ('a',1,'running','manual',0),('b',1,'queued','manual',0),('c',2,'queued','manual',0);",
        )?;
        for args in [
            BTreeMap::new(),
            BTreeMap::from([("searchValue".into(), "name:job1".into())]),
            BTreeMap::from([("filters".into(), r#"{"status":[0,3]}"#.into())]),
            BTreeMap::from([("sorter".into(), r#"{"field":"name","type":"DESC"}"#.into())]),
        ] {
            let query = || Query::build(&args).unwrap();
            let all = query().read(&mut db, 0, 0)?;
            let rows = all["data"]["data"].as_array().unwrap();
            assert_eq!(all["data"]["total"], rows.len());
            for (i, chunk) in rows.chunks(7).enumerate() {
                let part = query().read(&mut db, i as i64 + 1, 7)?;
                assert_eq!(part["data"]["total"], rows.len());
                assert_eq!(part["data"]["data"].as_array().unwrap(), chunk);
            }
            let empty = query().read(&mut db, i64::MAX, 7)?;
            assert_eq!(empty["data"]["data"], json!([]));
            assert_eq!(empty["data"]["total"], rows.len());
        }
        let status = |db: &mut Connection, page| -> rusqlite::Result<Option<Value>> {
            let result = Query::build(&BTreeMap::new()).unwrap().read(db, page, 20)?;
            Ok(result["data"]["data"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == 1)
                .map(|row| row["status"].clone()))
        };
        assert_eq!(status(&mut db, 1)?, Some(json!(0)));
        db.execute("DELETE FROM CronTriggers WHERE id='a'", [])?;
        assert_eq!(status(&mut db, 1)?, None);
        assert_eq!(status(&mut db, 7)?, Some(json!(3)));
        db.execute("DELETE FROM CronTriggers", [])?;
        assert_eq!(status(&mut db, 1)?, Some(json!(1)));
        Ok(())
    }
}
