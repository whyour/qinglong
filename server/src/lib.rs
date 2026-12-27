//! The standalone panel and compatibility commands share one executable.
mod bootstrap;
mod credentials;
mod db;
mod http;
mod panel;
mod password;
mod startup;
mod timing;

use db::{
    ApiResult, Database, PROBE_AUTH, TASK_COLUMNS, VIEW_COLUMNS, WAITING, open, project,
    project_cell, readers, record,
};
use http::{frontend, response};
use response::PanelJson;

pub use startup::main as run;
