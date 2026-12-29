//! Select real observations with Largest Triangle Three Buckets (LTTB).
use super::StorageError;
use duckdb::{Params, Statement};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Observation {
    pub step: i64,
    pub timestamp_millis: i64,
    pub value_f64: f64,
    pub ingested_at_millis: i64,
}

pub(super) struct Selection {
    pub points: Vec<Observation>,
    pub source_count: u64,
}

fn invalid(message: &'static str) -> StorageError {
    StorageError::Storage {
        operation: "sampling metric observations",
        name: "query result".into(),
        source: std::io::Error::new(std::io::ErrorKind::InvalidData, message),
    }
}

pub(super) fn select(
    statement: &mut Statement<'_>,
    values: impl Params,
    budget: usize,
) -> Result<Selection, StorageError> {
    let rows = statement.query(values)?;
    let result = rows
        .as_ref()
        .ok_or_else(|| invalid("missing query result"))?;
    if result.column_count() != 4 {
        return Err(invalid("expected four point columns"));
    }
    // Use this result's count for buckets. A second query could see newer reports.
    let count = result.row_count();
    let input = rows.mapped(|row| {
        Ok(Observation {
            step: row.get(0)?,
            timestamp_millis: row.get(1)?,
            value_f64: row.get(2)?,
            ingested_at_millis: row.get(3)?,
        })
    });
    let points = sample(input, count, budget)?;
    Ok(Selection {
        points,
        source_count: count as u64,
    })
}

fn sample(
    mut input: impl Iterator<Item = duckdb::Result<Observation>>,
    count: usize,
    budget: usize,
) -> Result<Vec<Observation>, StorageError> {
    if budget < 2 {
        return Err(invalid("a chart needs space for both endpoints"));
    }
    let mut previous_step = None;
    let mut read = || {
        let point = input
            .next()
            .ok_or_else(|| invalid("missing observation"))??;
        if !point.value_f64.is_finite() {
            return Err(invalid("non-finite observation"));
        }
        if previous_step.is_some_and(|step| step > point.step) {
            return Err(invalid("observations must be ordered by Step"));
        }
        previous_step = Some(point.step);
        Ok(point)
    };
    let mut points = Vec::with_capacity(count.min(budget));
    if count <= budget {
        for _ in 0..count {
            points.push(read()?);
        }
    } else if budget == 2 {
        points.push(read()?);
        for _ in 1..count - 1 {
            read()?;
        }
        points.push(read()?);
    } else {
        let first = read()?;
        points.push(first);
        // Split only the interior. Integer boundaries keep the last candidate
        // in its bucket even when (count - 2) / buckets rounds down in f64.
        let buckets = budget - 2;
        let boundary = |i: usize| (i as u128 * (count - 2) as u128 / buckets as u128) as usize;
        let mut current = Vec::new();
        let mut next = Vec::new();
        for i in 0..=buckets {
            let size = if i == buckets {
                1
            } else {
                boundary(i + 1) - boundary(i)
            };
            next.clear();
            for _ in 0..size {
                next.push(read()?);
            }
            if i > 0 {
                points.push(largest_triangle(
                    first.step,
                    points[i - 1],
                    &current,
                    &next,
                )?);
            }
            std::mem::swap(&mut current, &mut next);
        }
        points.push(current[0]); // The final singleton bucket is the endpoint.
    }
    if input.next().is_some() {
        return Err(invalid("unexpected extra observation"));
    }
    Ok(points)
}

fn largest_triangle(
    origin: i64,
    previous: Observation,
    candidates: &[Observation],
    next: &[Observation],
) -> Result<Observation, StorageError> {
    // Translate before converting to f64 so neighboring large Steps stay distinct.
    let x = |p: &Observation| (i128::from(p.step) - i128::from(origin)) as f64;
    let mean_x = next.iter().map(x).sum::<f64>() / next.len() as f64;
    let mean_y = next.iter().map(|p| p.value_f64).sum::<f64>() / next.len() as f64;
    let ax = x(&previous);
    let ay = previous.value_f64;
    let mut best = candidates[0];
    let mut largest = f64::NEG_INFINITY;
    for point in candidates {
        let area = ((ax - mean_x) * (point.value_f64 - ay) - (ax - x(point)) * (mean_y - ay)).abs();
        if !area.is_finite() {
            return Err(invalid("triangle area overflow"));
        }
        if area > largest {
            largest = area;
            best = *point;
        }
    }
    Ok(best)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_interior_observation_can_be_the_peak() -> Result<(), StorageError> {
        let connection = duckdb::Connection::open_in_memory()?;
        let mut statement = connection
            .prepare("SELECT i, i, IF(i = 15, 100, 0)::DOUBLE, i FROM range(17) t(i) ORDER BY i")?;
        let selected = select(&mut statement, [], 13)?;
        assert_eq!(selected.points.len(), 13);
        assert_eq!(selected.points[11].step, 15);
        assert_eq!(selected.points[12].step, 16);
        Ok(())
    }

    #[test]
    fn selection_preserves_real_payloads_across_result_batches() -> Result<(), StorageError> {
        let connection = duckdb::Connection::open_in_memory()?;
        let sql = "SELECT n//2, 10000-n, (n%97)::DOUBLE, 20000+n
                   FROM range(10000) t(n) WHERE n NOT IN (3,5) ORDER BY n";
        let selected = select(&mut connection.prepare(sql)?, [], 64)?;
        assert_eq!(selected.source_count, 9998);
        assert_eq!(selected.points.len(), 64);
        assert_eq!(selected.points[0].timestamp_millis, 10000);
        assert_eq!(selected.points[63].timestamp_millis, 1);
        for point in selected.points {
            let n = 10000 - point.timestamp_millis;
            assert_ne!(n, 3);
            assert_ne!(n, 5);
            assert_eq!(point.step, n / 2);
            assert_eq!(point.ingested_at_millis, 20000 + n);
            assert_eq!(point.value_f64.to_bits(), ((n % 97) as f64).to_bits());
        }
        Ok(())
    }

    fn point(step: i64, value: f64) -> Observation {
        Observation {
            step,
            value_f64: value,
            timestamp_millis: step,
            ingested_at_millis: step,
        }
    }

    #[test]
    fn selection_preserves_endpoints_order_and_small_series() {
        for count in 0..80 {
            let input = (0..count)
                .map(|i| point(i as i64 / 3, (i as f64).sin()))
                .collect::<Vec<_>>();
            for budget in 2..85 {
                let selected = sample(input.iter().copied().map(Ok), count, budget).unwrap();
                assert_eq!(selected.len(), count.min(budget));
                assert_eq!(selected.first(), input.first());
                assert_eq!(selected.last(), input.last());
                let mut available = input.iter();
                for point in &selected {
                    assert!(available.any(|item| item == point));
                }
                if count <= budget {
                    assert_eq!(selected, input);
                }
            }
        }
    }

    #[test]
    fn sampling_keeps_a_peak_among_repeated_large_steps() {
        let start = 9_007_199_254_740_993_i64;
        let input = [
            point(start, 0.),
            point(start + 1, -3.),
            point(start + 1, 2.),
            point(start + 1, 8.),
            point(start + 2, 0.),
            point(start + 3, 0.),
        ];
        let selected = sample(input.into_iter().map(Ok), input.len(), 4).unwrap();
        assert_eq!(selected, [input[0], input[1], input[3], input[5]]);
    }

    #[test]
    fn rejects_inconsistent_counts_unordered_input_and_overflow() {
        let input = [point(1, 0.), point(2, 1.)];
        assert!(sample(input.into_iter().map(Ok), 1, 2).is_err());
        assert!(sample(input.into_iter().map(Ok), 3, 2).is_err());
        assert!(sample(input.into_iter().rev().map(Ok), 2, 2).is_err());
        let large = [point(0, 0.), point(1, f64::MAX), point(2, 0.), point(3, 0.)];
        assert!(sample(large.into_iter().map(Ok), 4, 3).is_err());
    }

    #[test]
    fn non_finite_values_are_rejected_when_the_sql_filter_is_missing()
    -> Result<(), Box<dyn std::error::Error>> {
        let connection = duckdb::Connection::open_in_memory()?;
        let sql = "SELECT 1::BIGINT, 1::BIGINT, 'NaN'::DOUBLE, 1::BIGINT";
        let result = select(&mut connection.prepare(sql)?, [], 4);
        let Err(error) = result else {
            return Err("non-finite input must not be silently reduced".into());
        };
        assert!(format!("{error:?}").contains("non-finite observation"));
        Ok(())
    }

    #[test]
    fn rejects_malformed_results_and_accepts_empty_results() -> Result<(), StorageError> {
        let connection = duckdb::Connection::open_in_memory()?;
        for sql in [
            "SELECT 1",
            "SELECT 'bad',1::BIGINT,1.0::DOUBLE,1::BIGINT",
            "SELECT 1::BIGINT,1::BIGINT,NULL::DOUBLE,1::BIGINT",
            "SELECT NULL::BIGINT,NULL::BIGINT,1.0::DOUBLE,1::BIGINT",
            "SELECT 1::BIGINT,1::BIGINT,1.0::DOUBLE,1::BIGINT,2::UBIGINT,2::UBIGINT",
        ] {
            assert!(select(&mut connection.prepare(sql)?, [], 4).is_err());
        }
        let empty = select(
            &mut connection
                .prepare("SELECT 1::BIGINT,1::BIGINT,1.0::DOUBLE,1::BIGINT WHERE false")?,
            [],
            4,
        )?;
        assert_eq!(empty.source_count, 0);
        assert!(empty.points.is_empty());
        Ok(())
    }
}
