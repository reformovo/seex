use std::path::{Path, PathBuf};

use crate::storage::sql::string_literal as sql_string_literal;
use crate::storage::{CatalogWriteGuard, StorageError};

const SQLITE_BUSY_TIMEOUT_MS: u64 = 30_000;
const SQLITE_JOURNAL_MODE: &str = "WAL";
const STORAGE_FORMAT_VERSION: i64 = 5;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NativeConnectionMode {
    Write,
    WriteExisting,
    ReadOnly,
}

impl NativeConnectionMode {
    const fn must_exist(self) -> bool {
        !matches!(self, Self::Write)
    }
}

#[derive(Clone, Debug)]
pub struct NativeStorageConfig {
    catalog_path: PathBuf,
    data_path: PathBuf,
}

impl NativeStorageConfig {
    pub fn new(root: &Path, catalog_path: Option<PathBuf>, data_path: Option<PathBuf>) -> Self {
        let local = root.join(".seex");
        Self {
            catalog_path: catalog_path.unwrap_or_else(|| local.join("catalog.sqlite")),
            data_path: data_path.unwrap_or_else(|| local.join("data")),
        }
    }

    pub(crate) fn catalog_path(&self) -> &Path {
        &self.catalog_path
    }
}

pub(crate) fn catalog_lock_namespace(catalog_path: &Path) -> Result<PathBuf, StorageError> {
    let catalog_path =
        std::fs::canonicalize(catalog_path).map_err(|source| StorageError::Storage {
            operation: "resolving catalog lock identity",
            name: path_basename(catalog_path),
            source,
        })?;
    let parent = catalog_path.parent().ok_or_else(|| StorageError::Storage {
        operation: "resolving catalog lock identity",
        name: path_basename(&catalog_path),
        source: std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "catalog path has no parent",
        ),
    })?;
    let filename = catalog_path.file_name().unwrap_or_default();
    let conventional = parent.file_name().is_some_and(|name| name == ".seex")
        && matches!(
            filename.to_str(),
            Some("catalog.ducklake" | "catalog.sqlite")
        );
    if conventional {
        return Ok(parent.join("locks"));
    }
    let mut namespace = filename.to_os_string();
    namespace.push(".seex-locks");
    Ok(parent.join(namespace))
}

#[cfg(test)]
pub fn open_native_connection(root_path: &Path) -> Result<duckdb::Connection, StorageError> {
    open_native_connection_with_config(NativeStorageConfig::new(root_path, None, None))
}

pub fn open_native_connection_with_config(
    config: NativeStorageConfig,
) -> Result<duckdb::Connection, StorageError> {
    open_native_connection_with_mode(config, NativeConnectionMode::Write)
}

pub fn open_existing_native_connection_with_config(
    config: NativeStorageConfig,
) -> Result<duckdb::Connection, StorageError> {
    open_native_connection_with_mode(config, NativeConnectionMode::ReadOnly)
}

pub(crate) fn open_existing_writer_connection_with_config(
    config: NativeStorageConfig,
) -> Result<duckdb::Connection, StorageError> {
    open_native_connection_with_mode(config, NativeConnectionMode::WriteExisting)
}

fn open_native_connection_with_mode(
    config: NativeStorageConfig,
    mode: NativeConnectionMode,
) -> Result<duckdb::Connection, StorageError> {
    let must_exist = mode.must_exist();
    let _catalog_guard = if must_exist {
        None
    } else {
        Some(CatalogWriteGuard::acquire(
            &config.catalog_path,
            std::time::Duration::from_secs(30),
        )?)
    };
    let catalog_preexisted = config.catalog_path.exists();
    if must_exist {
        verify_catalog_exists(&config.catalog_path)?;
    } else if let Some(catalog_parent) = config.catalog_path.parent() {
        std::fs::create_dir_all(catalog_parent).map_err(|source| StorageError::Storage {
            operation: "creating catalog directory",
            name: path_basename(catalog_parent),
            source,
        })?;
    }
    if !must_exist {
        std::fs::create_dir_all(&config.data_path).map_err(|source| StorageError::Storage {
            operation: "creating data directory",
            name: path_basename(&config.data_path),
            source,
        })?;
    }
    let connection = open_duckdb_connection()?;
    attach_ducklake(&connection, &config.catalog_path, &config.data_path, mode)?;
    if !must_exist && !catalog_preexisted {
        initialize_storage_tables(&connection)?;
    } else {
        validate_storage_format(&connection)?;
    }
    if matches!(mode, NativeConnectionMode::Write) {
        flush_pending_in_locked_connection(&connection)?;
        repair_pending_series(&connection)?;
    }
    Ok(connection)
}

fn repair_pending_series(connection: &duckdb::Connection) -> Result<(), StorageError> {
    let mut pending = connection
        .prepare("SELECT run_id, metric_key FROM seex_series_directory WHERE status = 'pending'")?;
    let rows = pending.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let rows = rows.collect::<Result<Vec<_>, _>>()?;
    drop(pending);
    for (run_id, metric_key) in rows {
        let exists: bool = connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM dl.metric_points WHERE run_id = ? AND metric_key = ?)",
            [&run_id, &metric_key],
            |row| row.get(0),
        )?;
        if exists {
            connection.execute(
                "UPDATE seex_series_directory SET status = 'published' WHERE run_id = ? AND metric_key = ?",
                [&run_id, &metric_key],
            )?;
        } else {
            connection.execute(
                "DELETE FROM seex_series_directory WHERE run_id = ? AND metric_key = ?",
                [&run_id, &metric_key],
            )?;
            connection.execute(
                "DELETE FROM seex_metric_keys WHERE metric_key = ? AND NOT EXISTS (
                     SELECT 1 FROM seex_series_directory WHERE metric_key = ?
                 )",
                [&metric_key, &metric_key],
            )?;
        }
    }
    Ok(())
}

/// Retries a pending terminal flush while the caller holds the catalog write lock.
pub(crate) fn flush_pending_in_locked_connection(
    connection: &duckdb::Connection,
) -> Result<bool, StorageError> {
    let pending = connection.query_row(
        "SELECT value FROM seex_storage_metadata WHERE key = 'flush_pending'",
        [],
        |row| row.get::<_, i64>(0),
    )?;
    if pending == 0 {
        return Ok(false);
    }
    connection
        .execute_batch("CALL ducklake_flush_inlined_data('dl', table_name => 'metric_points');")?;
    connection.execute(
        "UPDATE seex_storage_metadata SET value = 0 WHERE key = 'flush_pending'",
        [],
    )?;
    Ok(true)
}

fn verify_catalog_exists(catalog_path: &Path) -> Result<(), StorageError> {
    match std::fs::metadata(catalog_path) {
        Ok(_) => Ok(()),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
            Err(StorageError::CatalogNotFound {
                name: path_basename(catalog_path),
            })
        }
        Err(source) => Err(StorageError::Storage {
            operation: "checking catalog",
            name: path_basename(catalog_path),
            source,
        }),
    }
}

fn attach_ducklake_statement(
    catalog_path: &Path,
    data_path: &Path,
    mode: NativeConnectionMode,
) -> String {
    let catalog = sql_string_literal(&format!(
        "ducklake:sqlite:{}",
        catalog_path.to_string_lossy()
    ));
    let data = sql_string_literal(&data_path.to_string_lossy());
    let options = match mode {
        NativeConnectionMode::ReadOnly => format!(
            "READ_ONLY, METADATA_PARAMETERS MAP {{'busy_timeout': '{SQLITE_BUSY_TIMEOUT_MS}'}}"
        ),
        NativeConnectionMode::Write | NativeConnectionMode::WriteExisting => format!(
            "METADATA_PARAMETERS MAP {{'busy_timeout': '{SQLITE_BUSY_TIMEOUT_MS}', \
             'journal_mode': '{SQLITE_JOURNAL_MODE}'}}"
        ),
    };
    format!(
        "ATTACH {catalog} AS dl (
             {options},
             DATA_PATH {data},
             OVERRIDE_DATA_PATH true,
             METADATA_CATALOG 'seex_catalog'
         );"
    )
}

fn attach_ducklake(
    connection: &duckdb::Connection,
    catalog_path: &Path,
    data_path: &Path,
    mode: NativeConnectionMode,
) -> Result<(), StorageError> {
    let attach = attach_ducklake_statement(catalog_path, data_path, mode);
    connection
        .execute_batch(&format!(
            "INSTALL ducklake; LOAD ducklake; {attach} USE seex_catalog;"
        ))
        .map_err(|source| StorageError::StorageDuckDb {
            operation: "attaching DuckLake catalog",
            name: format!(
                "{}, {}",
                path_basename(catalog_path),
                path_basename(data_path)
            ),
            source,
        })
}

fn open_duckdb_connection() -> Result<duckdb::Connection, StorageError> {
    Ok(duckdb::Connection::open_in_memory()?)
}

fn initialize_storage_tables(connection: &duckdb::Connection) -> Result<(), StorageError> {
    connection.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS seex_projects (
             project_id VARCHAR NOT NULL,
             name VARCHAR NOT NULL,
             created_at TIMESTAMPTZ NOT NULL
         );
         CREATE TABLE IF NOT EXISTS seex_runs (
             run_id VARCHAR NOT NULL,
             project_id VARCHAR NOT NULL,
             name VARCHAR NOT NULL,
             status VARCHAR NOT NULL,
             created_at TIMESTAMPTZ NOT NULL,
             started_at TIMESTAMPTZ NOT NULL,
             finished_at TIMESTAMPTZ
         );
         CREATE TABLE IF NOT EXISTS dl.metric_points (
             run_id VARCHAR NOT NULL,
             metric_key VARCHAR NOT NULL,
             metric_key_encoded VARCHAR NOT NULL,
             step BIGINT NOT NULL,
             timestamp TIMESTAMPTZ NOT NULL,
             value_f64 DOUBLE NOT NULL,
             ingested_at TIMESTAMPTZ NOT NULL
         );
         ALTER TABLE dl.metric_points SET PARTITIONED BY (run_id, metric_key_encoded);
         CALL dl.set_option(
             'data_inlining_row_limit',
             8192,
             table_name => 'metric_points'
         );
         CREATE TABLE IF NOT EXISTS seex_metric_aggregates (
             run_id VARCHAR NOT NULL,
             metric_key VARCHAR NOT NULL,
             effective_count UBIGINT NOT NULL,
             last_step BIGINT NOT NULL,
             last_value_f64 DOUBLE NOT NULL,
             min_value_f64 DOUBLE NOT NULL,
             max_value_f64 DOUBLE NOT NULL
         );
         CREATE TABLE IF NOT EXISTS seex_storage_metadata (
             key VARCHAR PRIMARY KEY,
             value BIGINT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS seex_runs_project_cursor
             ON seex_runs(project_id, created_at, run_id);
         CREATE UNIQUE INDEX IF NOT EXISTS seex_projects_id
             ON seex_projects(project_id);
         CREATE UNIQUE INDEX IF NOT EXISTS seex_runs_id
             ON seex_runs(run_id);
         CREATE UNIQUE INDEX IF NOT EXISTS seex_aggregates_run_key
             ON seex_metric_aggregates(run_id, metric_key);
         CREATE TABLE IF NOT EXISTS seex_metric_keys (
             metric_key VARCHAR PRIMARY KEY
         );
         CREATE TABLE IF NOT EXISTS seex_series_directory (
             run_id VARCHAR NOT NULL,
             metric_key VARCHAR NOT NULL,
             status VARCHAR NOT NULL,
             PRIMARY KEY (run_id, metric_key)
         );
         CREATE INDEX IF NOT EXISTS seex_series_pending
             ON seex_series_directory(status);
         CREATE INDEX IF NOT EXISTS seex_series_key
             ON seex_series_directory(metric_key, run_id);
         INSERT INTO seex_storage_metadata (key, value)
         SELECT 'format_version', {STORAGE_FORMAT_VERSION}
         WHERE NOT EXISTS (
             SELECT 1 FROM seex_storage_metadata WHERE key = 'format_version'
         );
         INSERT INTO seex_storage_metadata (key, value)
         SELECT 'flush_pending', 0
         WHERE NOT EXISTS (
             SELECT 1 FROM seex_storage_metadata WHERE key = 'flush_pending'
         );",
    ))?;
    Ok(())
}

fn validate_storage_format(connection: &duckdb::Connection) -> Result<(), StorageError> {
    let version = connection
        .query_row(
            "SELECT value FROM seex_storage_metadata WHERE key = 'format_version'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map_err(|source| StorageError::StorageDuckDb {
            operation: "reading native storage format marker",
            name: "seex_storage_metadata".to_owned(),
            source,
        })?;
    if version != STORAGE_FORMAT_VERSION {
        return Err(StorageError::StorageFormatMismatch {
            expected: STORAGE_FORMAT_VERSION,
            found: version,
        });
    }
    connection
        .query_row(
            "SELECT value FROM seex_storage_metadata WHERE key = 'flush_pending'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map_err(|source| StorageError::StorageDuckDb {
            operation: "reading native flush recovery marker",
            name: "seex_storage_metadata".to_owned(),
            source,
        })?;
    Ok(())
}

fn path_basename(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("storage path")
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_creates_project_run_and_sequence_indexes() -> Result<(), Box<dyn std::error::Error>>
    {
        let root = tempfile::tempdir()?;
        let config = NativeStorageConfig::new(root.path(), None, None);
        let connection = open_native_connection_with_config(config.clone())?;
        let catalog = sql_string_literal(config.catalog_path.to_string_lossy().as_ref());
        let index_count: i64 = connection.query_row(
            &format!(
                "SELECT count(*) FROM sqlite_scan({catalog}, 'sqlite_master')
             WHERE type = 'index' AND name IN (
                 'seex_projects_id', 'seex_runs_id', 'seex_runs_project_cursor',
                 'seex_series_pending', 'seex_series_key', 'seex_aggregates_run_key'
             )"
            ),
            [],
            |row| row.get(0),
        )?;
        assert_eq!(index_count, 6);
        Ok(())
    }

    #[test]
    fn existing_connection_rejects_missing_catalog_without_creating_store() {
        let root_path = std::env::temp_dir().join(format!("seex-missing-{}", uuid::Uuid::new_v4()));
        let config = NativeStorageConfig::new(&root_path, None, None);

        let error = open_existing_native_connection_with_config(config)
            .expect_err("missing catalog should fail");

        assert!(
            matches!(error, StorageError::CatalogNotFound { .. }),
            "expected missing catalog error, got {error:?}",
        );
        assert_eq!(error.to_string(), "catalog not found: catalog.sqlite");
        assert!(!root_path.exists());
    }

    #[test]
    fn existing_connection_rejects_catalog_without_storage_format_marker()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let config = NativeStorageConfig::new(root.path(), None, None);
        let connection = open_native_connection_with_config(config.clone())?;
        connection.execute_batch("DROP TABLE seex_catalog.seex_storage_metadata;")?;
        drop(connection);

        let error = open_existing_native_connection_with_config(config).unwrap_err();
        assert!(error.to_string().contains("native storage format marker"));

        let writer_error =
            open_native_connection_with_config(NativeStorageConfig::new(root.path(), None, None))
                .expect_err("writers must reject stores without a format marker");
        assert!(
            writer_error
                .to_string()
                .contains("native storage format marker")
        );
        Ok(())
    }

    #[test]
    fn older_stores_are_rejected_by_readers_and_writers() -> Result<(), Box<dyn std::error::Error>>
    {
        for version in [1, 2, 3, 4] {
            let root = tempfile::tempdir()?;
            let config = NativeStorageConfig::new(root.path(), None, None);
            let connection = open_native_connection_with_config(config.clone())?;
            connection.execute(
                "UPDATE seex_storage_metadata SET value = ? WHERE key = 'format_version'",
                [version],
            )?;
            drop(connection);

            for error in [
                open_existing_native_connection_with_config(config.clone()).unwrap_err(),
                open_native_connection_with_config(config).unwrap_err(),
            ] {
                assert!(
                    matches!(
                        error,
                        StorageError::StorageFormatMismatch {
                            expected: 5,
                            found
                        } if found == version
                    ),
                    "unexpected format error: {error:?}",
                );
            }
        }
        Ok(())
    }

    #[test]
    fn writer_open_skips_flush_without_pending_marker() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let config = NativeStorageConfig::new(root.path(), None, None);
        drop(open_native_connection_with_config(config.clone())?);
        let metric_points_path = config.data_path.join("main").join("metric_points");
        std::fs::create_dir_all(metric_points_path.parent().expect("metric_points parent"))?;
        std::fs::write(&metric_points_path, b"flush must not run")?;

        drop(open_native_connection_with_config(config)?);
        Ok(())
    }

    #[test]
    fn concurrent_readers_do_not_share_temporary_tables() -> Result<(), StorageError> {
        let root = tempfile::tempdir()?;
        let config = NativeStorageConfig::new(root.path(), None, None);
        drop(open_native_connection_with_config(config.clone())?);
        let first = open_existing_native_connection_with_config(config.clone())?;
        let second = open_existing_native_connection_with_config(config)?;
        first.execute_batch("CREATE TABLE memory.session_data(value INTEGER);")?;
        second.execute_batch("CREATE TABLE memory.session_data(value INTEGER);")?;
        Ok(())
    }

    #[test]
    fn attach_ducklake_sanitizes_storage_error_paths() -> Result<(), Box<dyn std::error::Error>> {
        let root_path =
            std::env::temp_dir().join(format!("seex-bootstrap-{}", uuid::Uuid::new_v4()));
        let catalog_path = root_path.join("private").join("catalog.sqlite");
        let data_path = root_path.join("secret-data");
        std::fs::create_dir_all(&catalog_path)?;
        std::fs::create_dir_all(&data_path)?;
        let connection = open_duckdb_connection()?;

        let error = attach_ducklake(
            &connection,
            &catalog_path,
            &data_path,
            NativeConnectionMode::Write,
        )
        .unwrap_err();
        let message = error.to_string();

        assert!(
            matches!(error, StorageError::StorageDuckDb { .. }),
            "expected sanitized storage error, got {error:?}",
        );
        assert!(
            message.contains("attaching DuckLake catalog"),
            "expected operation in error message, got {message}",
        );
        assert!(
            message.contains("catalog.sqlite") && message.contains("secret-data"),
            "expected storage basenames in error message, got {message}",
        );
        assert!(
            !message.contains(root_path.to_string_lossy().as_ref()),
            "expected sanitized message without full path, got {message}",
        );
        std::fs::remove_dir_all(root_path)?;
        Ok(())
    }

    #[test]
    fn sqlite_attach_options_separate_writer_and_reader_capabilities() {
        let writer = attach_ducklake_statement(
            Path::new("catalog.sqlite"),
            Path::new("data"),
            NativeConnectionMode::Write,
        );
        let reader = attach_ducklake_statement(
            Path::new("catalog.sqlite"),
            Path::new("data"),
            NativeConnectionMode::ReadOnly,
        );

        assert!(writer.contains("ATTACH 'ducklake:sqlite:catalog.sqlite' AS dl"));
        assert!(writer.contains("DATA_PATH 'data'"));
        assert!(writer.contains("OVERRIDE_DATA_PATH true"));
        assert!(writer.contains("METADATA_CATALOG 'seex_catalog'"));
        assert!(writer.contains("'busy_timeout': '30000'"));
        assert!(writer.contains("'journal_mode': 'WAL'"));
        assert!(!writer.contains("READ_ONLY"));
        assert!(reader.contains("READ_ONLY"));
        assert!(reader.contains("'busy_timeout': '30000'"));
        assert!(!reader.contains("journal_mode"));
    }

    fn sqlite_journal_mode(catalog_path: &Path) -> Result<String, Box<dyn std::error::Error>> {
        let header = std::fs::read(catalog_path)?;
        match header.get(18..20) {
            Some([2, 2]) => Ok("wal".to_owned()),
            Some([1, 1]) => Ok("delete".to_owned()),
            value => Err(format!("unexpected SQLite journal header: {value:?}").into()),
        }
    }

    fn create_legacy_sqlite_catalog(root_path: &Path) -> Result<(), Box<dyn std::error::Error>> {
        let seex_path = root_path.join(".seex");
        let catalog_path = seex_path.join("catalog.sqlite");
        let data_path = seex_path.join("data");
        std::fs::create_dir_all(&data_path)?;
        let connection = open_duckdb_connection()?;
        let catalog_uri = format!("ducklake:sqlite:{}", catalog_path.to_string_lossy());
        connection.execute_batch(&format!(
            "INSTALL ducklake; LOAD ducklake;
             ATTACH {} AS dl (
                 DATA_PATH {},
                 OVERRIDE_DATA_PATH true,
                 METADATA_CATALOG 'seex_catalog'
             );",
            sql_string_literal(&catalog_uri),
            sql_string_literal(data_path.to_string_lossy().as_ref()),
        ))?;
        connection.execute_batch("USE seex_catalog;")?;
        initialize_storage_tables(&connection)?;
        Ok(())
    }

    #[test]
    fn sqlite_writer_migrates_wal_and_existing_connection_is_read_only()
    -> Result<(), Box<dyn std::error::Error>> {
        let new_root = tempfile::tempdir()?;
        let new_catalog_path = new_root.path().join(".seex/catalog.sqlite");
        let new_config = || NativeStorageConfig::new(new_root.path(), None, None);

        drop(open_native_connection_with_config(new_config())?);
        assert_eq!(sqlite_journal_mode(&new_catalog_path)?, "wal");

        let reader = open_existing_native_connection_with_config(new_config())?;
        let read_only: bool = reader.query_row(
            "SELECT readonly FROM duckdb_databases() WHERE database_name = 'dl'",
            [],
            |row| row.get(0),
        )?;
        let write_error = reader
            .execute_batch("CREATE TABLE dl.reader_must_not_write(value INTEGER)")
            .expect_err("native Reader connection should reject writes");

        assert!(read_only);
        assert!(write_error.to_string().contains("read-only"));

        let legacy_root = tempfile::tempdir()?;
        let legacy_catalog_path = legacy_root.path().join(".seex/catalog.sqlite");
        create_legacy_sqlite_catalog(legacy_root.path())?;
        assert_eq!(sqlite_journal_mode(&legacy_catalog_path)?, "delete");
        let legacy_config = || NativeStorageConfig::new(legacy_root.path(), None, None);
        let legacy_reader = open_existing_native_connection_with_config(legacy_config())?;
        let project_count: i64 = legacy_reader.query_row(
            "SELECT count(*) FROM seex_catalog.seex_projects",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(project_count, 0);
        drop(legacy_reader);
        assert_eq!(sqlite_journal_mode(&legacy_catalog_path)?, "delete");

        drop(open_native_connection_with_config(legacy_config())?);
        assert_eq!(sqlite_journal_mode(&legacy_catalog_path)?, "wal");
        Ok(())
    }

    #[test]
    fn absolute_root_reopens_catalog_created_from_relative_root()
    -> Result<(), Box<dyn std::error::Error>> {
        struct RemoveTestDir(PathBuf);

        impl Drop for RemoveTestDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let relative_root =
            PathBuf::from("target").join(format!("seex-relative-root-{}", uuid::Uuid::new_v4()));
        let _cleanup = RemoveTestDir(relative_root.clone());
        let connection = open_native_connection(&relative_root)?;
        drop(connection);
        let absolute_root = std::fs::canonicalize(&relative_root)?;

        let connection = open_existing_native_connection_with_config(NativeStorageConfig::new(
            &absolute_root,
            None,
            None,
        ))?;
        let project_count: i64 = connection.query_row(
            "SELECT count(*) FROM seex_catalog.seex_projects",
            [],
            |row| row.get(0),
        )?;

        assert_eq!(project_count, 0);
        Ok(())
    }

    #[test]
    fn initialize_storage_tables_partitions_metric_points_by_run_and_encoded_key()
    -> Result<(), Box<dyn std::error::Error>> {
        let root_path =
            std::env::temp_dir().join(format!("seex-bootstrap-{}", uuid::Uuid::new_v4()));
        let connection = open_native_connection(&root_path)?;

        let partition_columns: Vec<String> = connection
            .prepare(
                "SELECT columns.column_name
                 FROM seex_catalog.ducklake_partition_column AS partitions
                 JOIN seex_catalog.ducklake_column AS columns
                   ON columns.column_id = partitions.column_id
                 JOIN seex_catalog.ducklake_table AS tables
                   ON tables.table_id = columns.table_id
                 WHERE tables.table_name = 'metric_points'
                 ORDER BY partitions.partition_key_index",
            )?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;

        assert_eq!(partition_columns, ["run_id", "metric_key_encoded"]);
        std::fs::remove_dir_all(root_path)?;
        Ok(())
    }

    #[test]
    fn initialize_storage_tables_sets_metric_points_inlining_row_limit()
    -> Result<(), Box<dyn std::error::Error>> {
        let root_path =
            std::env::temp_dir().join(format!("seex-bootstrap-{}", uuid::Uuid::new_v4()));
        let connection = open_native_connection(&root_path)?;

        let inlining_row_limit: i64 = connection.query_row(
            "SELECT CAST(value AS BIGINT)
             FROM seex_catalog.ducklake_metadata AS metadata
             JOIN seex_catalog.ducklake_table AS tables
               ON tables.table_id = metadata.scope_id
             WHERE tables.table_name = 'metric_points'
               AND metadata.scope = 'table'
               AND metadata.key = 'data_inlining_row_limit'",
            [],
            |row| row.get(0),
        )?;

        assert_eq!(inlining_row_limit, 8192);
        std::fs::remove_dir_all(root_path)?;
        Ok(())
    }
}
