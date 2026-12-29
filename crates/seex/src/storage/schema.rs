//! Check the Parquet contract against files produced by the public writer.
use std::collections::HashMap;
use std::path::Path;

const REQUIRED: [(&str, &str); 7] = [
    ("run_id", "VARCHAR"),
    ("metric_key", "VARCHAR"),
    ("metric_key_encoded", "VARCHAR"),
    ("step", "BIGINT"),
    ("timestamp", "TIMESTAMP"),
    ("value_f64", "DOUBLE"),
    ("ingested_at", "TIMESTAMP"),
];

type Columns = HashMap<String, (String, bool)>;

fn describe(connection: &duckdb::Connection, path: &Path) -> duckdb::Result<Columns> {
    let mut statement =
        connection.prepare("DESCRIBE SELECT * FROM read_parquet(?, hive_partitioning = true)")?;
    statement
        .query_map([path.to_string_lossy().as_ref()], |row| {
            let nullable: String = row.get(2)?;
            Ok((row.get(0)?, (row.get(1)?, nullable == "YES")))
        })?
        .collect()
}

fn check_columns(mut columns: Columns) -> Result<(), String> {
    for (name, expected) in REQUIRED {
        let (actual, _) = columns
            .remove(name)
            .ok_or_else(|| format!("missing column {name}"))?;
        if actual != expected && !(expected == "TIMESTAMP" && actual.starts_with("TIMESTAMP")) {
            return Err(format!(
                "column {name}: expected {expected}, found {actual}"
            ));
        }
    }
    for (name, (_, nullable)) in columns {
        if !nullable {
            return Err(format!("additional column {name} must be nullable"));
        }
    }
    Ok(())
}

#[test]
fn finished_run_writes_compatible_parquet() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let client = crate::Client::builder(root.path()).open()?;
    let run = client.start_run(crate::RunOptions::new("training").id("baseline"))?;
    run.log([("train/loss", 0.25)])?;
    run.finish()?;
    client.shutdown()?;

    let connection = duckdb::Connection::open_in_memory()?;
    let files = root
        .path()
        .join(".seex/data/main/metric_points/**/*.parquet");
    let mut columns = describe(&connection, &files)?;
    check_columns(columns.clone())?;
    columns.insert("worker_name".into(), ("VARCHAR".into(), true));
    check_columns(columns.clone())?;
    columns.insert("worker_name".into(), ("VARCHAR".into(), false));
    assert!(
        check_columns(columns.clone())
            .unwrap_err()
            .contains("worker_name")
    );
    columns.remove("worker_name");
    columns.insert("step".into(), ("INTEGER".into(), false));
    assert!(check_columns(columns).unwrap_err().contains("step"));

    let missing = root.path().join("missing-step.parquet");
    let path = super::sql::string_literal(missing.to_string_lossy().as_ref());
    connection.execute(
        &format!("COPY (SELECT * EXCLUDE(step) FROM read_parquet(?)) TO {path} (FORMAT PARQUET)"),
        [files.to_string_lossy().as_ref()],
    )?;
    assert_eq!(
        check_columns(describe(&connection, &missing)?).unwrap_err(),
        "missing column step"
    );
    Ok(())
}
