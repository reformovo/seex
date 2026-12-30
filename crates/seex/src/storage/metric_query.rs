use duckdb::{Connection, params, types::Value};

use crate::model::metric::{MetricAggregate, MetricKey, MetricPoint, Step};
use crate::model::run::{RunId, RunStatus};
use crate::storage::StorageError;
use crate::storage::rows::StoredMetricAggregate;
use crate::storage::time::timestamp_from_millis;

pub(crate) struct MetricQueryResult {
    pub points: Vec<MetricPoint>,
    pub source_row_count: u64,
}

/// Metric reader for the authoritative DuckLake project relation.
pub struct ProjectMetricReader<'connection> {
    connection: &'connection Connection,
}

impl<'connection> ProjectMetricReader<'connection> {
    pub const fn new(connection: &'connection Connection) -> Self {
        Self { connection }
    }

    /// Read all requested keys in one DuckLake query, including inline and non-finite rows.
    pub fn observations(
        &self,
        run_id: &RunId,
        keys: &[MetricKey],
        start: Option<Step>,
        end: Option<Step>,
    ) -> Result<Vec<MetricPoint>, StorageError> {
        let keys = Value::List(
            keys.iter()
                .map(|k| Value::Text(k.as_str().into()))
                .collect(),
        );
        let mut statement = self.connection.prepare(
            "SELECT metric_key, step, epoch_ms(timestamp), value_f64, epoch_ms(ingested_at)
             FROM dl.metric_points WHERE run_id = ? AND list_contains(?, metric_key)
               AND (? IS NULL OR step >= ?) AND (? IS NULL OR step < ?)
             ORDER BY step",
        )?;
        let start = start.map(Step::value);
        let end = end.map(Step::value);
        let mut rows = statement.query(params![run_id.as_str(), keys, start, start, end, end])?;
        let mut points = Vec::new();
        while let Some(row) = rows.next()? {
            points.push(MetricPoint {
                run_id: run_id.clone(),
                metric_key: MetricKey::from_string(row.get::<_, String>(0)?),
                step: Step::new(row.get(1)?),
                timestamp: timestamp_from_millis("timestamp", row.get(2)?)?,
                value_f64: row.get(3)?,
                ingested_at: timestamp_from_millis("ingested_at", row.get(4)?)?,
            });
        }
        Ok(points)
    }

    /// Select real observations in the half-open Step range, up to the caller's bound.
    pub fn query_metric(
        &self,
        run_id: &RunId,
        metric_key: &MetricKey,
        start_step: Option<Step>,
        end_step: Option<Step>,
        max_points: usize,
    ) -> Result<MetricQueryResult, StorageError> {
        if run_id.as_str().trim().is_empty() || metric_key.as_str().trim().is_empty() {
            return Err(StorageError::InvalidIdentity);
        }
        let mut statement = self.connection.prepare(
            "SELECT step, epoch_ms(timestamp), value_f64, epoch_ms(ingested_at)
             FROM dl.metric_points
             WHERE run_id = ? AND metric_key = ? AND metric_key_encoded = ?
               AND (? IS NULL OR step >= ?) AND (? IS NULL OR step < ?)
               AND isfinite(value_f64)
             ORDER BY step",
        )?;
        let start = start_step.map(Step::value);
        let end = end_step.map(Step::value);
        let encoded = percent_encode_metric_key(metric_key.as_str());
        let selected = super::sampling::select(
            &mut statement,
            params![
                run_id.as_str(),
                metric_key.as_str(),
                encoded,
                start,
                start,
                end,
                end
            ],
            max_points,
        )?;
        let points = selected
            .points
            .into_iter()
            .map(|p| {
                Ok(MetricPoint {
                    run_id: run_id.clone(),
                    metric_key: metric_key.clone(),
                    step: Step::new(p.step),
                    timestamp: timestamp_from_millis("timestamp", p.timestamp_millis)?,
                    value_f64: p.value_f64,
                    ingested_at: timestamp_from_millis("ingested_at", p.ingested_at_millis)?,
                })
            })
            .collect::<Result<_, StorageError>>()?;
        Ok(MetricQueryResult {
            points,
            source_row_count: selected.source_count,
        })
    }

    #[cfg(test)]
    pub fn metric_aggregate(
        &self,
        run_id: &RunId,
        metric_key: &MetricKey,
    ) -> Result<MetricAggregate, StorageError> {
        let stored = self.connection.query_row(
            "SELECT run_id, metric_key, effective_count, last_step, last_value_f64,
                    min_value_f64, max_value_f64
             FROM seex_metric_aggregates
             WHERE run_id = ? AND metric_key = ?",
            (run_id.as_str(), metric_key.as_str()),
            stored_metric_aggregate_from_row,
        )?;
        Ok(stored.into_metric_aggregate())
    }

    pub fn query_metric_summaries(
        &self,
        run_ids: &[RunId],
        metric_key: &MetricKey,
    ) -> Result<Vec<MetricAggregate>, StorageError> {
        if run_ids.is_empty() {
            return Ok(Vec::new());
        }
        // The catalog decides whether the fact-table fallback is needed. In-memory
        // Run status can lag the terminal write, and a finished Run never becomes
        // running again, so this check is conservative.
        let include_running = self.running_run_count(run_ids)? > 0;
        let sql = summaries_sql(run_ids.len(), include_running);
        let mut params: Vec<&str> = Vec::with_capacity(run_ids.len() + 1);
        params.extend(run_ids.iter().map(RunId::as_str));
        if include_running {
            params.push(metric_key.as_str());
        }
        params.push(metric_key.as_str());
        let mut statement = self.connection.prepare(&sql)?;
        let rows = statement.query_map(
            duckdb::params_from_iter(params),
            stored_metric_aggregate_from_row,
        )?;
        rows.map(|row| Ok(row?.into_metric_aggregate())).collect()
    }

    fn running_run_count(&self, run_ids: &[RunId]) -> Result<u64, StorageError> {
        let requested_rows = (0..run_ids.len())
            .map(|_| "(?)")
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "WITH requested(run_id) AS (VALUES {requested_rows})
             SELECT count(*)::UBIGINT
             FROM requested JOIN seex_runs AS run USING (run_id)
             WHERE run.status = 'running'"
        );
        let params = run_ids.iter().map(RunId::as_str);
        self.connection
            .query_row(&sql, duckdb::params_from_iter(params), |row| row.get(0))
            .map_err(StorageError::from)
    }

    pub fn list_metrics(
        &self,
        run_id: &RunId,
        run_status: RunStatus,
    ) -> Result<Vec<MetricAggregate>, StorageError> {
        let sql = match run_status {
            RunStatus::Running => {
                "SELECT run_id, metric_key, count(*) AS effective_count,
                        max(step) AS last_step,
                        arg_max(value_f64, step) AS last_value_f64,
                        min(value_f64) AS min_value_f64,
                        max(value_f64) AS max_value_f64
                 FROM dl.metric_points WHERE run_id = ?
                 GROUP BY run_id, metric_key ORDER BY metric_key"
            }
            RunStatus::Finished | RunStatus::Failed => {
                "SELECT run_id, metric_key, effective_count, last_step, last_value_f64,
                        min_value_f64, max_value_f64
                 FROM seex_metric_aggregates
                 WHERE run_id = ? ORDER BY metric_key"
            }
        };
        let mut statement = self.connection.prepare(sql)?;
        let rows = statement.query_map([run_id.as_str()], stored_metric_aggregate_from_row)?;
        rows.map(|row| Ok(row?.into_metric_aggregate())).collect()
    }
}

fn summaries_sql(run_count: usize, include_running: bool) -> String {
    let requested_rows = (0..run_count)
        .map(|ordinal| format!("(?, {ordinal})"))
        .collect::<Vec<_>>()
        .join(", ");
    let running_ctes = if include_running {
        ", running AS MATERIALIZED (
             SELECT requested.ordinal, requested.run_id
             FROM requested
             JOIN seex_runs AS run USING (run_id)
             WHERE run.status = 'running'
         ),
         running_points AS (
             SELECT running.ordinal, points.run_id, points.metric_key,
                    points.step, points.value_f64
             FROM running
             JOIN dl.metric_points AS points USING (run_id)
             WHERE points.metric_key = ?
         )"
    } else {
        ""
    };
    let running_branch = if include_running {
        "UNION ALL
             SELECT ordinal, run_id, metric_key,
                    count(*) AS effective_count, max(step) AS last_step,
                    arg_max(value_f64, step) AS last_value_f64,
                    min(value_f64) AS min_value_f64,
                    max(value_f64) AS max_value_f64
             FROM running_points
             GROUP BY ordinal, run_id, metric_key"
    } else {
        ""
    };
    format!(
        "WITH requested(run_id, ordinal) AS (VALUES {requested_rows}){running_ctes}
         SELECT run_id, metric_key, effective_count, last_step, last_value_f64,
                min_value_f64, max_value_f64
         FROM (
             SELECT requested.ordinal, summary.*
             FROM requested
             JOIN seex_runs AS run USING (run_id)
             JOIN seex_metric_aggregates AS summary USING (run_id)
             WHERE run.status <> 'running' AND summary.metric_key = ?
             {running_branch}
         )
         ORDER BY ordinal"
    )
}

fn stored_metric_aggregate_from_row(
    row: &duckdb::Row<'_>,
) -> duckdb::Result<StoredMetricAggregate> {
    Ok(StoredMetricAggregate {
        run_id: row.get(0)?,
        metric_key: row.get(1)?,
        effective_count: row.get(2)?,
        last_step: row.get(3)?,
        last_value_f64: row.get(4)?,
        min_value_f64: row.get(5)?,
        max_value_f64: row.get(6)?,
    })
}

pub fn percent_encode_metric_key(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'~' | b'-' => {
                encoded.push(char::from(byte));
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampled_query_excludes_non_finite_values_and_counts_finite_rows()
    -> Result<(), Box<dyn std::error::Error>> {
        let connection = Connection::open_in_memory()?;
        connection.execute_batch(
            "CREATE SCHEMA dl;
             CREATE TABLE dl.metric_points (
                 run_id VARCHAR, metric_key VARCHAR, metric_key_encoded VARCHAR,
                 step BIGINT, timestamp TIMESTAMPTZ, value_f64 DOUBLE,
                 ingested_at TIMESTAMPTZ
             );
             INSERT INTO dl.metric_points
             SELECT 'run-1', 'loss', 'loss', step, epoch_ms(1000 + step),
                    step::DOUBLE, epoch_ms(2000 + step)
             FROM range(0, 6) AS generated(step);
             INSERT INTO dl.metric_points VALUES
                 ('run-1', 'loss', 'loss', 2, epoch_ms(1002), 42.0, epoch_ms(2002)),
                 ('run-1', 'loss', 'loss', 6, epoch_ms(1006), 'NaN'::DOUBLE, epoch_ms(2006)),
                 ('run-1', 'loss', 'loss', 7, epoch_ms(1007), 'Infinity'::DOUBLE, epoch_ms(2007));",
        )?;
        let result = ProjectMetricReader::new(&connection).query_metric(
            &RunId::from_string("run-1"),
            &MetricKey::from_string("loss"),
            Some(Step::new(0)),
            None,
            4,
        )?;

        assert_eq!(result.source_row_count, 7);
        assert!(result.points.len() <= 4);
        assert!(
            result
                .points
                .iter()
                .all(|point| point.value_f64.is_finite())
        );
        assert!(result.points.iter().all(|point| point.step.value() <= 5));
        Ok(())
    }
}
