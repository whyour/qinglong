//! Task projections shared by native HTTP and the compatibility socket.
use crate::{ApiResult, Database, TASK_COLUMNS, VIEW_COLUMNS, record};
use axum::extract::{Query, State};
use serde::Deserialize;
use serde_json::json;

pub(crate) async fn views(State(db): State<Database>) -> ApiResult {
    db.read(|connection| {
        let mut stmt = connection.prepare(&format!(
            "SELECT {VIEW_COLUMNS} FROM CrontabViews ORDER BY position DESC"
        ))?;
        let rows = stmt
            .query_map([], record)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({"code":200,"data":rows}))
    })
    .await
}

#[derive(Deserialize)]
pub(crate) struct DetailQuery {
    log_path: String,
}

pub(crate) async fn detail(
    State(db): State<Database>,
    Query(query): Query<DetailQuery>,
) -> ApiResult {
    db.read(move |connection| {
        let mut stmt = connection.prepare(&format!(
            "SELECT {TASK_COLUMNS} FROM Crontabs WHERE log_path = ?1 LIMIT 1"
        ))?;
        let mut rows = stmt.query([query.log_path])?;
        Ok(match rows.next()? {
            Some(row) => json!({"code":200,"data":record(row)?}),
            None => json!({"code":200}),
        })
    })
    .await
}

// Apply only to the standalone HTTP process. Exporting MALLOC_* would
// also change the allocator policy of user commands and upgrade helpers.
