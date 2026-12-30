//! Private adapters for the read-only CLI.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};
use seex::{MetricAxis, MetricKey, MetricRange, ProjectId, Reader, Run, RunId, RunStatus, Step};

use crate::sdk::run::sdk_error;

#[pyfunction(name = "_read")]
pub(super) fn snapshot<'py>(
    py: Python<'py>,
    root: PathBuf,
    project: Option<String>,
    keys: HashSet<String>,
) -> PyResult<Bound<'py, PyDict>> {
    let reader = Reader::open_source(root).map_err(sdk_error)?;
    let result = PyDict::new(py);
    let Some(project) = project.map(ProjectId::from_string) else {
        let projects = PyList::empty(py);
        for project in reader.projects().map_err(sdk_error)? {
            let row = PyDict::new(py);
            row.set_item("id", project.project_id.as_str())?;
            row.set_item("name", project.name)?;
            projects.append(row)?;
        }
        result.set_item("projects", projects)?;
        return Ok(result);
    };
    if reader.project(&project).map_err(sdk_error)?.is_none() {
        return Err(PyValueError::new_err(format!(
            "Unknown Seex project: {:?}",
            project.as_str()
        )));
    }

    const PAGE_SIZE: usize = 100;
    let runs = PyList::empty(py);
    let mut cursor = None;
    loop {
        let mut page = reader
            .runs_page(&project, cursor.as_ref(), PAGE_SIZE)
            .map_err(sdk_error)?;
        for run in &page {
            runs.append(run_row(py, &reader, run, &keys)?)?;
        }
        if page.len() < PAGE_SIZE {
            break;
        }
        cursor = page.pop();
    }
    result.set_item("project", project.as_str())?;
    result.set_item("runs", runs)?;
    Ok(result)
}

fn run_row<'py>(
    py: Python<'py>,
    reader: &Reader,
    run: &Run,
    keys: &HashSet<String>,
) -> PyResult<Bound<'py, PyDict>> {
    let metrics = PyDict::new(py);
    for metric in reader.metrics(run).map_err(sdk_error)? {
        let key = metric.metric_key.as_str();
        if !keys.is_empty() && !keys.contains(key) {
            continue;
        }
        let summary = PyDict::new(py);
        summary.set_item("count", metric.effective_count)?;
        summary.set_item("endStep", metric.last_step.value().to_string())?;
        let finite = |v: f64| v.is_finite().then_some(v);
        summary.set_item("min", finite(metric.min_value_f64))?;
        summary.set_item("max", finite(metric.max_value_f64))?;
        metrics.set_item(key, summary)?;
    }
    let row = run_header(py, run)?;
    row.set_item("metrics", metrics)?;
    Ok(row)
}

fn run_header<'py>(py: Python<'py>, run: &Run) -> PyResult<Bound<'py, PyDict>> {
    let status = match run.status {
        RunStatus::Running => "running",
        RunStatus::Finished => "finished",
        RunStatus::Failed => "failed",
    };
    let row = PyDict::new(py);
    row.set_item("id", run.run_id.as_str())?;
    row.set_item("name", &run.name)?;
    row.set_item("status", status)?;
    Ok(row)
}

#[pyfunction(name = "_points")]
pub(super) fn points<'py>(
    py: Python<'py>,
    root: PathBuf,
    project: String,
    run_id: String,
    keys: Vec<String>,
    start: Option<i64>,
    end: Option<i64>,
) -> PyResult<Bound<'py, PyDict>> {
    let range = match (start.map(Step::new), end.map(Step::new)) {
        (None, None) => MetricRange::All(MetricAxis::Step),
        (Some(start), None) => MetricRange::StepsFrom { start },
        (None, Some(end)) => MetricRange::StepsUntil { end },
        (Some(start), Some(end)) => MetricRange::Steps { start, end },
    };
    let project = ProjectId::from_string(project);
    let run_id = RunId::from_string(run_id);
    let keys: Vec<_> = keys.into_iter().map(MetricKey::from_string).collect();
    let (run, observations) = py
        .detach(|| Reader::open_source(root)?.observations(&project, &run_id, &keys, &range))
        .map_err(sdk_error)?;

    let series: BTreeMap<_, _> = keys
        .iter()
        .map(|k| (k.as_str(), PyList::empty(py)))
        .collect();
    for point in observations {
        let row = PyDict::new(py);
        row.set_item("step", point.step.value().to_string())?;
        row.set_item("timestampMs", point.timestamp.timestamp_millis())?;
        row.set_item("ingestedAtMs", point.ingested_at.timestamp_millis())?;
        let value = point.value_f64;
        row.set_item("value", value.is_finite().then_some(value))?;
        if !value.is_finite() {
            let kind = if value.is_nan() {
                "NaN"
            } else if value.is_sign_negative() {
                "-Infinity"
            } else {
                "Infinity"
            };
            row.set_item("nonFinite", kind)?;
        }
        series[point.metric_key.as_str()].append(row)?;
    }
    let result = PyDict::new(py);
    result.set_item("project", project.as_str())?;
    result.set_item("run", run_header(py, &run)?)?;
    result.set_item("series", series)?;
    Ok(result)
}
