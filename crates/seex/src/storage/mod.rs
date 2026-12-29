//! Local DuckLake storage for Seex.

pub mod bootstrap;
pub mod config;
mod lock;
mod metric_query;
mod project;
pub mod rows;
mod sampling;
#[cfg(test)]
mod schema;
mod sql;
pub mod time;
pub mod write;

pub use lock::RunWriterGuard;
pub(crate) use lock::{CatalogWriteGuard, ProjectCreateGuard};
pub use metric_query::{ProjectMetricReader, percent_encode_metric_key};
#[doc(hidden)]
pub use project::ReadInterrupt;
pub use project::{MetricWrite, ProjectConnection};

/// Failures returned by Seex storage operations.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("run already exists: {run_id}")]
    RunAlreadyExists { run_id: String },
    #[error("run not found: {run_id}")]
    RunNotFound { run_id: String },
    #[error("run already has an active writer: {run_id}")]
    RunAlreadyActive { run_id: String },
    #[error("catalog not found: {name}")]
    CatalogNotFound { name: String },
    #[error("timed out waiting for the catalog write lock")]
    CatalogWriteLockTimeout,
    #[error("unsupported native storage format version {found}; expected {expected}")]
    StorageFormatMismatch { expected: i64, found: i64 },
    #[error("storage operation failed while {operation}: {name}")]
    Storage {
        operation: &'static str,
        name: String,
        #[source]
        source: std::io::Error,
    },
    #[error("storage operation failed while {operation}: {name}")]
    StorageDuckDb {
        operation: &'static str,
        name: String,
        #[source]
        source: duckdb::Error,
    },
    #[error("run id and metric key must not be empty")]
    InvalidIdentity,
    #[error("invalid stored run status: {status}")]
    InvalidRunStatus { status: String },
    #[error("invalid stored timestamp for {field}: {millis}")]
    InvalidTimestamp { field: &'static str, millis: i64 },
    #[error("DuckDB storage operation failed: {0}")]
    DuckDb(#[from] duckdb::Error),
}
