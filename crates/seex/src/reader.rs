//! Public read-query contracts.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::config::CatalogBackend;
use crate::error::{Error, Result as SdkResult};
use crate::model::comparison::{EvidenceCompleteness, EvidenceReason, ObjectiveEvidence};
use crate::model::metric::{MetricAggregate, MetricKey, MetricPoint, Step};
use crate::model::run::{Run, RunId, RunStatus};
use crate::model::types::{Project, ProjectId};
use crate::storage::bootstrap::{NativeStorageConfig, open_existing_native_connection_with_config};
use crate::storage::config::{resolve_source_config, resolve_storage_config};
use crate::storage::{ProjectConnection, ProjectMetricReader, StorageError};

/// Builder for opening one existing native store read-only.
pub struct ReaderBuilder {
    root_path: PathBuf,
    catalog_backend: Option<CatalogBackend>,
    catalog_path: Option<PathBuf>,
    data_path: Option<PathBuf>,
}

/// Maximum number of real points returned for one chart curve.
pub const MAX_CHART_POINTS: usize = 1_024;
/// Maximum number of Runs returned by one discovery request.
pub const MAX_RUN_PAGE_SIZE: usize = 100;

/// Cloneable cancellation capability for one Reader connection.
#[doc(hidden)]
#[derive(Clone)]
pub struct ReaderInterrupt(crate::storage::ReadInterrupt);

impl ReaderInterrupt {
    pub fn interrupt(&self) {
        self.0.interrupt();
    }
}

#[cfg(feature = "test-query-probe")]
static QUERY_PROBE: std::sync::Mutex<Option<QueryProbe>> = std::sync::Mutex::new(None);
#[cfg(feature = "test-query-probe")]
struct QueryProbe {
    run_id: RunId,
    metric_key: MetricKey,
    started: std::sync::mpsc::Sender<(ProjectConnection, ReaderInterrupt)>,
    result: std::sync::mpsc::Sender<bool>,
    cleanup: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// Opt-in integration probe; never available in a default SDK build.
#[cfg(feature = "test-query-probe")]
#[doc(hidden)]
pub struct ExecutingQueryProbe {
    started: std::sync::mpsc::Receiver<(ProjectConnection, ReaderInterrupt)>,
    result: std::sync::mpsc::Receiver<bool>,
    interrupt: Option<ReaderInterrupt>,
    cleanup: std::sync::Arc<std::sync::atomic::AtomicBool>,
}
#[cfg(feature = "test-query-probe")]
impl ExecutingQueryProbe {
    pub fn wait_until_running(
        &mut self,
        timeout: std::time::Duration,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let deadline = std::time::Instant::now() + timeout;
        let (observer, interrupt) = self.started.recv_timeout(timeout)?;
        self.interrupt = Some(interrupt);
        loop {
            let value: Option<i64> = observer.query_row(
                "SELECT last_value FROM duckdb_sequences() WHERE sequence_name = 'seex_worker_probe'",
                [], |row| row.get(0))?;
            if value.is_some_and(|v| v > 0) {
                return Ok(());
            }
            if std::time::Instant::now() >= deadline {
                return Err("SQL probe never advanced".into());
            }
            std::thread::yield_now();
        }
    }
    pub fn wait_interrupted(
        &self,
        timeout: std::time::Duration,
    ) -> Result<bool, std::sync::mpsc::RecvTimeoutError> {
        self.result.recv_timeout(timeout)
    }
}
#[cfg(feature = "test-query-probe")]
impl Drop for ExecutingQueryProbe {
    fn drop(&mut self) {
        self.cleanup
            .store(true, std::sync::atomic::Ordering::Release);
        if let Some(handle) = &self.interrupt {
            handle.interrupt();
        }
        let mut slot = QUERY_PROBE.lock().unwrap();
        if slot
            .as_ref()
            .is_some_and(|p| std::sync::Arc::ptr_eq(&p.cleanup, &self.cleanup))
        {
            slot.take();
        }
    }
}

/// One Run's summary and objective evidence for the Desktop inspector.
#[doc(hidden)]
pub struct DesktopMetricEvidence {
    pub run: Run,
    pub summary: Option<MetricAggregate>,
    pub evidence: ObjectiveEvidence,
}

impl ReaderBuilder {
    pub fn new(root_path: impl Into<PathBuf>) -> Self {
        Self {
            root_path: root_path.into(),
            catalog_backend: None,
            catalog_path: None,
            data_path: None,
        }
    }

    /// Selects the native catalog backend explicitly.
    pub fn catalog_backend(mut self, value: CatalogBackend) -> Self {
        self.catalog_backend = Some(value);
        self
    }

    /// Selects the local native catalog path explicitly.
    pub fn catalog_path(mut self, value: impl Into<PathBuf>) -> Self {
        self.catalog_path = Some(value.into());
        self
    }

    /// Selects the native Parquet data path explicitly.
    pub fn data_path(mut self, value: impl Into<PathBuf>) -> Self {
        self.data_path = Some(value.into());
        self
    }

    /// Opens the configured store without starting a writer.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Configuration`] for invalid settings, [`Error::CatalogNotFound`]
    /// for a missing catalog, [`Error::StorageFormatMismatch`] for a different native
    /// format version, or [`Error::Storage`] for other open failures.
    pub fn open(self) -> SdkResult<Reader> {
        let config = resolve_storage_config(
            &self.root_path,
            self.catalog_backend.map(CatalogBackend::as_name),
            self.catalog_path,
            self.data_path,
        )
        .map_err(|_| Error::Configuration)?;
        Reader::open_config(config)
    }

    /// All native stores are local. Retained for existing desktop clients.
    #[doc(hidden)]
    pub fn open_local(self) -> SdkResult<Reader> {
        self.open()
    }
}

/// Read-only discovery and metric-query entry point.
pub struct Reader {
    connection: ProjectConnection,
    retry_config: NativeStorageConfig,
}

impl Reader {
    /// Open an explicit CLI source. Only inherit user paths through a project config.
    #[doc(hidden)]
    pub fn open_source(root: impl AsRef<Path>) -> SdkResult<Self> {
        let config = resolve_source_config(root.as_ref()).map_err(|_| Error::Configuration)?;
        Self::open_config(config)
    }

    fn open_config(config: NativeStorageConfig) -> SdkResult<Self> {
        let connection = open_existing_native_connection_with_config(config.clone())
            .map_err(public_storage_error)?;
        Ok(Self {
            connection: ProjectConnection::new(connection),
            retry_config: config,
        })
    }

    /// Arm a one-shot probe for exactly one Run/key in serialized integration tests.
    #[cfg(feature = "test-query-probe")]
    #[doc(hidden)]
    pub fn arm_executing_query_probe(run_id: RunId, metric_key: MetricKey) -> ExecutingQueryProbe {
        let (started_tx, started) = std::sync::mpsc::channel();
        let (result_tx, result) = std::sync::mpsc::channel();
        let mut slot = QUERY_PROBE.lock().unwrap();
        assert!(slot.is_none(), "query probe already armed");
        let cleanup = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        *slot = Some(QueryProbe {
            run_id: run_id.clone(),
            metric_key: metric_key.clone(),
            started: started_tx,
            result: result_tx,
            cleanup: cleanup.clone(),
        });
        ExecutingQueryProbe {
            started,
            result,
            interrupt: None,
            cleanup,
        }
    }

    #[cfg(feature = "test-query-probe")]
    fn execute_armed_probe(&self, run_id: &RunId, metric_key: &MetricKey) -> SdkResult<()> {
        let probe = {
            let mut slot = QUERY_PROBE.lock().unwrap();
            if slot
                .as_ref()
                .is_some_and(|p| &p.run_id == run_id && &p.metric_key == metric_key)
            {
                slot.take()
            } else {
                None
            }
        };
        let Some(probe) = probe else {
            return Ok(());
        };
        let connection = &self.connection;
        connection
            .execute_batch("CREATE SEQUENCE memory.main.seex_worker_probe;")
            .map_err(|_| Error::Storage)?;
        probe
            .started
            .send((
                connection.try_clone().map_err(|_| Error::Storage)?,
                self.interrupt_handle().ok_or(Error::Storage)?,
            ))
            .map_err(|_| Error::Storage)?;
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let finished = done.clone();
        let cleanup = probe.cleanup.clone();
        let handle = self.interrupt_handle().ok_or(Error::Storage)?;
        let watchdog = std::thread::spawn(move || {
            while !finished.load(std::sync::atomic::Ordering::Acquire) {
                if cleanup.load(std::sync::atomic::Ordering::Acquire) {
                    handle.interrupt();
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        });
        let result = connection.query_row(
            "SELECT sum(sin(i::DOUBLE) + nextval('memory.main.seex_worker_probe')::DOUBLE)
             FROM range(1000000000) AS data(i)",
            [],
            |row| row.get::<_, f64>(0),
        );
        done.store(true, std::sync::atomic::Ordering::Release);
        watchdog.join().expect("probe cleanup watchdog panicked");
        let interrupted = result
            .as_ref()
            .err()
            .is_some_and(|e| e.to_string().to_uppercase().contains("INTERRUPT"));
        let _ = probe.result.send(interrupted);
        result.map(|_| ()).map_err(|_| Error::Storage)
    }
    pub fn builder(root_path: impl AsRef<Path>) -> ReaderBuilder {
        ReaderBuilder::new(root_path.as_ref().to_owned())
    }

    /// Lists Projects in stable catalog order.
    pub fn projects(&self) -> SdkResult<Vec<Project>> {
        self.connection.list_projects().map_err(|_| Error::Storage)
    }

    /// Gets one Project when it exists.
    pub fn project(&self, project_id: &ProjectId) -> SdkResult<Option<Project>> {
        self.connection
            .get_project(project_id)
            .map_err(|_| Error::Storage)
    }

    /// Lists the first bounded page of Runs for one Project, newest first.
    pub fn runs(&self, project_id: &ProjectId) -> SdkResult<Vec<Run>> {
        self.runs_page(project_id, None, MAX_RUN_PAGE_SIZE)
    }

    /// Lists Runs after the last Run of a prior page in stable descending order.
    pub fn runs_page(
        &self,
        project_id: &ProjectId,
        after: Option<&Run>,
        limit: usize,
    ) -> SdkResult<Vec<Run>> {
        if limit == 0
            || limit > MAX_RUN_PAGE_SIZE
            || after.is_some_and(|run| &run.project_id != project_id)
        {
            return Err(Error::UnsupportedQuery);
        }
        self.connection
            .list_runs_page(project_id, after, limit)
            .map_err(|_| Error::Storage)
    }

    /// Finds a metric key in the indexed global dictionary.
    pub fn metric_key_exists(&self, metric_key: &MetricKey) -> SdkResult<bool> {
        self.connection
            .metric_key_exists(metric_key)
            .map_err(|_| Error::Storage)
    }

    /// Lists an indexed prefix page from the global metric key dictionary.
    pub fn metric_keys_page(
        &self,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> SdkResult<Vec<MetricKey>> {
        if limit == 0 || limit > MAX_RUN_PAGE_SIZE {
            return Err(Error::UnsupportedQuery);
        }
        self.connection
            .metric_keys_page(prefix, after, limit)
            .map_err(|_| Error::Storage)
    }

    /// Lists an indexed page of actual metric keys for one Run.
    pub fn series_keys_page(
        &self,
        run: &Run,
        after: Option<&str>,
        limit: usize,
    ) -> SdkResult<Vec<MetricKey>> {
        if limit == 0 || limit > MAX_RUN_PAGE_SIZE {
            return Err(Error::UnsupportedQuery);
        }
        self.connection
            .series_keys_page(&run.run_id, after, limit)
            .map_err(|_| Error::Storage)
    }

    /// Gets one Run only when it belongs to the requested Project.
    pub fn run(&self, project_id: &ProjectId, run_id: &RunId) -> SdkResult<Option<Run>> {
        let run = match self.connection.get_run(run_id) {
            Ok(run) => run,
            Err(StorageError::RunNotFound { .. }) => return Ok(None),
            Err(_) => return Err(Error::Storage),
        };
        if &run.project_id != project_id {
            return Ok(None);
        }
        Ok(Some(run))
    }

    /// Loads Desktop-selected Runs in request order.
    #[doc(hidden)]
    pub fn runs_for_desktop(&self, run_ids: &[RunId]) -> SdkResult<Vec<Run>> {
        self.connection
            .get_runs(run_ids)
            .map_err(|_| Error::Storage)
    }

    /// Lists persisted Metric summaries for one Run.
    pub fn metrics(&self, run: &Run) -> SdkResult<Vec<MetricAggregate>> {
        let result =
            ProjectMetricReader::new(&self.connection).list_metrics(&run.run_id, run.status);
        match result {
            Ok(metrics) => Ok(metrics),
            Err(_) => ProjectMetricReader::new(&self.fresh_query_reader()?.connection)
                .list_metrics(&run.run_id, run.status)
                .map_err(|_| Error::Storage),
        }
    }

    /// Gets one persisted Metric summary when the Run contains that Metric.
    pub fn metric_summary(
        &self,
        run: &Run,
        metric_key: &MetricKey,
    ) -> SdkResult<Option<MetricAggregate>> {
        let query = |reader: &Reader| {
            ProjectMetricReader::new(&reader.connection)
                .query_metric_summaries(std::slice::from_ref(&run.run_id), metric_key)
                .map_err(|_| Error::Storage)
        };
        match query(self) {
            Ok(summaries) => Ok(summaries.into_iter().next()),
            Err(_) => Ok(query(&self.fresh_query_reader()?)?.into_iter().next()),
        }
    }

    /// All persisted observations for selected metrics of one Project-scoped Run.
    /// Ordered by Step only. Equal Steps and non-finite values are retained.
    /// Unlike `query_metric`, this materializes the entire requested Step range.
    ///
    /// # Errors
    /// Returns `Error::RunNotFound` outside the requested Project, `Error::UnsupportedQuery`
    /// for empty keys or an invalid range, or a storage error on read failure.
    pub fn observations(
        &self,
        project: &ProjectId,
        run_id: &RunId,
        keys: &[MetricKey],
        range: &MetricRange,
    ) -> SdkResult<(Run, Vec<MetricPoint>)> {
        if keys.is_empty() || keys.iter().any(|key| key.as_str().is_empty()) || range.is_empty() {
            return Err(Error::UnsupportedQuery);
        }
        let (start, end) = range.step_bounds()?;
        self.with_fresh_query_reader(|reader| {
            let run = reader
                .run(project, run_id)?
                .ok_or_else(|| Error::RunNotFound {
                    run_id: run_id.as_str().to_owned(),
                })?;
            let points = ProjectMetricReader::new(&reader.connection)
                .observations(run_id, keys, start, end)
                .map_err(public_storage_error)?;
            Ok(Some((run, points)))
        })?
        .ok_or(Error::Storage)
    }

    /// Queries one axis with a strict caller-selected point bound.
    pub fn query_metric(
        &self,
        run_id: &RunId,
        metric_key: &MetricKey,
        query: &MetricQuery,
    ) -> SdkResult<MetricSeries> {
        self.with_fresh_query_reader(|reader| {
            reader
                .query_metric_once(run_id, metric_key, query, &mut |_| {})
                .map(Some)
        })?
        .ok_or(Error::Storage)
    }

    /// Returns cancellation capability for this Reader's native connection.
    #[doc(hidden)]
    pub fn interrupt_handle(&self) -> Option<ReaderInterrupt> {
        Some(ReaderInterrupt(self.connection.interrupt_handle()))
    }

    /// Loads Run summaries and objective evidence for one Desktop inspector.
    #[doc(hidden)]
    pub fn inspect_metric_for_desktop(
        &self,
        run_ids: &[RunId],
        metric_key: &MetricKey,
        is_superseded: &mut dyn FnMut() -> bool,
    ) -> SdkResult<Option<Vec<DesktopMetricEvidence>>> {
        if is_superseded() {
            return Ok(None);
        }
        let connection = &self.connection;
        let runs = connection.get_runs(run_ids).map_err(public_storage_error)?;
        if is_superseded() {
            return Ok(None);
        }
        // Both queries follow request order. Summaries omit Runs without this metric.
        let mut summaries = ProjectMetricReader::new(connection)
            .query_metric_summaries(run_ids, metric_key)
            .map_err(public_storage_error)?
            .into_iter()
            .peekable();
        if is_superseded() {
            return Ok(None);
        }
        let rows = runs
            .into_iter()
            .map(|run| {
                let summary = summaries.next_if(|item| item.run_id == run.run_id);
                let evidence = objective_evidence(&run.run_id, run.status, summary.as_ref());
                DesktopMetricEvidence {
                    run,
                    summary,
                    evidence,
                }
            })
            .collect();
        Ok((!is_superseded()).then_some(rows))
    }

    /// Desktop curve query returning only observations inside the requested range.
    ///
    /// Detail and Overview share this viewport SQL: neither retains out-of-view
    /// neighbors, because discovering them scans the whole Run even for a narrow
    /// or empty viewport.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] for unsupported queries or storage failures.
    #[doc(hidden)]
    pub fn query_metric_for_desktop(
        &self,
        run_id: &RunId,
        metric_key: &MetricKey,
        query: &MetricQuery,
    ) -> SdkResult<MetricSeries> {
        self.query_metric(run_id, metric_key, query)
    }

    /// Request-scoped connection; Storage failures discard and retry the full panel once.
    #[doc(hidden)]
    pub fn query_metrics_for_desktop(
        &self,
        run_ids: &[RunId],
        metric_key: &MetricKey,
        query: &MetricQuery,
        is_superseded: &mut dyn FnMut() -> bool,
    ) -> SdkResult<Option<Vec<MetricSeries>>> {
        self.query_metrics_for_desktop_with_interrupt(
            run_ids,
            metric_key,
            query,
            is_superseded,
            &mut |_| true,
            &mut |_| {},
        )
    }

    /// Desktop-only registration of each request-scoped connection before SQL.
    /// Returning false rejects an already-cancelled attempt without executing it.
    #[doc(hidden)]
    pub fn query_metrics_for_desktop_with_interrupt(
        &self,
        run_ids: &[RunId],
        metric_key: &MetricKey,
        query: &MetricQuery,
        is_superseded: &mut dyn FnMut() -> bool,
        register: &mut dyn FnMut(ReaderInterrupt) -> bool,
        trace: &mut dyn FnMut(&'static str),
    ) -> SdkResult<Option<Vec<MetricSeries>>> {
        if run_ids.len() > 16 {
            return Err(Error::UnsupportedQuery);
        }
        if run_ids.is_empty() {
            return Ok(Some(Vec::new()));
        }
        if is_superseded() {
            return Ok(None);
        }
        self.with_fresh_query_reader_checked(
            is_superseded,
            register,
            trace,
            |reader, cancelled, trace| {
                let mut results = Vec::with_capacity(run_ids.len());
                for run_id in run_ids {
                    if cancelled() {
                        return Ok(None);
                    }
                    trace("curve_start");
                    let result = reader.query_metric_once(run_id, metric_key, query, trace);
                    trace(if result.is_ok() {
                        "curve_finish"
                    } else {
                        "curve_error"
                    });
                    // An interrupt maps to Storage too. Never retry a cancelled request.
                    if cancelled() {
                        return Ok(None);
                    }
                    results.push(result?);
                }
                Ok((!cancelled()).then_some(results))
            },
        )
    }

    fn with_fresh_query_reader<T>(
        &self,
        operation: impl FnMut(&Self) -> SdkResult<Option<T>>,
    ) -> SdkResult<Option<T>> {
        self.with_fresh_query_reader_registered(&mut |_| true, &mut |_| {}, operation)
    }

    fn with_fresh_query_reader_registered<T>(
        &self,
        register: &mut dyn FnMut(ReaderInterrupt) -> bool,
        trace: &mut dyn FnMut(&'static str),
        mut operation: impl FnMut(&Self) -> SdkResult<Option<T>>,
    ) -> SdkResult<Option<T>> {
        self.with_fresh_query_reader_checked(&mut || false, register, trace, |reader, _, _| {
            operation(reader)
        })
    }

    fn with_fresh_query_reader_checked<T>(
        &self,
        cancelled: &mut dyn FnMut() -> bool,
        register: &mut dyn FnMut(ReaderInterrupt) -> bool,
        trace: &mut dyn FnMut(&'static str),
        mut operation: impl FnMut(
            &Self,
            &mut dyn FnMut() -> bool,
            &mut dyn FnMut(&'static str),
        ) -> SdkResult<Option<T>>,
    ) -> SdkResult<Option<T>> {
        for attempt in 0..2 {
            if cancelled() {
                trace("fresh_open_skipped");
                return Ok(None);
            }
            trace("fresh_open_start");
            let reader = match self.fresh_query_reader() {
                Err(Error::Storage) if attempt == 0 => continue,
                result => result?,
            };
            trace("fresh_open_finish");
            if !register(ReaderInterrupt(reader.connection.interrupt_handle())) {
                trace("fresh_register_rejected");
                return Ok(None);
            }
            trace("query_start");
            match operation(&reader, cancelled, trace) {
                Err(Error::Storage) if attempt == 0 => continue,
                result => return result,
            }
        }
        Err(Error::Storage)
    }

    fn fresh_query_reader(&self) -> SdkResult<Self> {
        Self::open_config(self.retry_config.clone())
    }

    fn query_metric_once(
        &self,
        run_id: &RunId,
        metric_key: &MetricKey,
        query: &MetricQuery,
        trace: &mut dyn FnMut(&'static str),
    ) -> SdkResult<MetricSeries> {
        #[cfg(feature = "test-query-probe")]
        self.execute_armed_probe(run_id, metric_key)?;
        trace("metadata_start");
        let run = self
            .connection
            .get_run(run_id)
            .map_err(|_| Error::Storage)?;
        trace("metadata_finish");
        let (start, end) = query.range().step_bounds()?;
        trace("storage_start");
        let result = ProjectMetricReader::new(&self.connection)
            .query_metric(run_id, metric_key, start, end, query.max_points())
            .map_err(public_storage_error)?;
        trace("storage_finish");
        trace("points_start");
        let samples = result
            .points
            .into_iter()
            .map(|point| MetricSample {
                coordinate: MetricCoordinate::Step(point.step),
                point,
            })
            .collect::<Vec<_>>();
        let (completeness, reasons) = qualify_series(run.status);
        MetricSeries::from_samples(
            MetricAxis::Step,
            samples,
            result.source_row_count,
            completeness,
            reasons,
        )
        .map_err(|_| Error::Storage)
        .inspect(|_| trace("points_finish"))
    }
}

fn public_storage_error(error: StorageError) -> Error {
    match error {
        StorageError::CatalogNotFound { name } => Error::CatalogNotFound { name },
        StorageError::StorageFormatMismatch { expected, found } => {
            Error::StorageFormatMismatch { expected, found }
        }
        StorageError::RunNotFound { run_id } => Error::RunNotFound { run_id },
        _ => Error::Storage,
    }
}

fn objective_evidence(
    run_id: &RunId,
    run_status: RunStatus,
    summary: Option<&MetricAggregate>,
) -> ObjectiveEvidence {
    let (mut completeness, mut reasons) = qualify_series(run_status);
    match summary {
        None => {
            completeness = EvidenceCompleteness::Unavailable;
            reasons.insert(0, EvidenceReason::MissingMetric);
        }
        Some(aggregate) if !aggregate.last_value_f64.is_finite() => {
            completeness = EvidenceCompleteness::Invalid;
            reasons.insert(0, EvidenceReason::NonFiniteValue);
        }
        Some(_) => {}
    }
    ObjectiveEvidence {
        run_id: run_id.clone(),
        run_status,
        last_step: summary.map(|s| s.last_step),
        last_value_f64: summary.map(|s| s.last_value_f64),
        completeness,
        reasons,
    }
}

fn qualify_series(run_status: RunStatus) -> (EvidenceCompleteness, Vec<EvidenceReason>) {
    match run_status {
        RunStatus::Finished => (EvidenceCompleteness::Complete, Vec::new()),
        RunStatus::Running => (
            EvidenceCompleteness::Partial,
            vec![EvidenceReason::RunRunning],
        ),
        RunStatus::Failed => (
            EvidenceCompleteness::Partial,
            vec![EvidenceReason::RunFailed],
        ),
    }
}

/// Horizontal coordinate requested for a metric series.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MetricAxis {
    Step,
    RelativeTime,
    Timestamp,
}

/// Milliseconds relative to a Run's start time.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct RelativeTime(i64);

impl RelativeTime {
    pub const fn from_millis(value: i64) -> Self {
        Self(value)
    }

    pub const fn as_millis(self) -> i64 {
        self.0
    }
}

/// Milliseconds from the Unix epoch in UTC.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Timestamp(i64);

impl Timestamp {
    pub const fn from_millis(value: i64) -> Self {
        Self(value)
    }

    pub const fn as_millis(self) -> i64 {
        self.0
    }
}

/// A full axis or a typed half-open metric range.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MetricRange {
    All(MetricAxis),
    Steps {
        start: Step,
        end: Step,
    },
    StepsFrom {
        start: Step,
    },
    StepsUntil {
        end: Step,
    },
    RelativeTime {
        start: RelativeTime,
        end: RelativeTime,
    },
    RelativeTimeFrom {
        start: RelativeTime,
    },
    RelativeTimeUntil {
        end: RelativeTime,
    },
    Timestamps {
        start: Timestamp,
        end: Timestamp,
    },
    TimestampsFrom {
        start: Timestamp,
    },
    TimestampsUntil {
        end: Timestamp,
    },
}

impl MetricRange {
    fn step_bounds(&self) -> SdkResult<(Option<Step>, Option<Step>)> {
        match self {
            Self::All(MetricAxis::Step) => Ok((None, None)),
            Self::Steps { start, end } => Ok((Some(*start), Some(*end))),
            Self::StepsFrom { start } => Ok((Some(*start), None)),
            Self::StepsUntil { end } => Ok((None, Some(*end))),
            _ => Err(Error::UnsupportedQuery),
        }
    }

    pub const fn axis(&self) -> MetricAxis {
        match self {
            Self::All(axis) => *axis,
            Self::Steps { .. } | Self::StepsFrom { .. } | Self::StepsUntil { .. } => {
                MetricAxis::Step
            }
            Self::RelativeTime { .. }
            | Self::RelativeTimeFrom { .. }
            | Self::RelativeTimeUntil { .. } => MetricAxis::RelativeTime,
            Self::Timestamps { .. }
            | Self::TimestampsFrom { .. }
            | Self::TimestampsUntil { .. } => MetricAxis::Timestamp,
        }
    }

    const fn is_empty(&self) -> bool {
        match self {
            Self::All(_) => false,
            Self::Steps { start, end } => start.value() >= end.value(),
            Self::StepsUntil { end } => end.value() == i64::MIN,
            Self::RelativeTime { start, end } => start.as_millis() >= end.as_millis(),
            Self::RelativeTimeUntil { end } => end.as_millis() == i64::MIN,
            Self::Timestamps { start, end } => start.as_millis() >= end.as_millis(),
            Self::TimestampsUntil { end } => end.as_millis() == i64::MIN,
            Self::StepsFrom { .. }
            | Self::RelativeTimeFrom { .. }
            | Self::TimestampsFrom { .. } => false,
        }
    }
}

/// Validated options for one public metric-series query.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MetricQuery {
    range: MetricRange,
    max_points: usize,
}

impl MetricQuery {
    /// Creates a typed query without deriving limits from display geometry.
    ///
    /// # Errors
    ///
    /// Returns [`MetricQueryError`] for an empty range, unsupported axis, or
    /// point limit outside the chart contract.
    pub const fn new(range: MetricRange, max_points: usize) -> Result<Self, MetricQueryError> {
        if range.is_empty() {
            return Err(MetricQueryError::EmptyRange);
        }
        let axis = range.axis();
        if !matches!(axis, MetricAxis::Step) {
            return Err(MetricQueryError::UnsupportedAxis { axis });
        }
        if max_points < 2 {
            return Err(MetricQueryError::MaxPointsTooSmall { max_points });
        }
        if max_points > MAX_CHART_POINTS {
            return Err(MetricQueryError::MaxPointsTooLarge { max_points });
        }
        Ok(Self { range, max_points })
    }

    pub const fn range(&self) -> &MetricRange {
        &self.range
    }

    pub const fn axis(&self) -> MetricAxis {
        self.range.axis()
    }

    pub const fn max_points(&self) -> usize {
        self.max_points
    }
}

/// Invalid public Reader query options.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MetricQueryError {
    EmptyRange,
    UnsupportedAxis { axis: MetricAxis },
    MaxPointsTooSmall { max_points: usize },
    MaxPointsTooLarge { max_points: usize },
}

impl fmt::Display for MetricQueryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyRange => formatter.write_str("metric range must be non-empty"),
            Self::UnsupportedAxis { axis } => {
                write!(formatter, "metric axis {axis:?} is not supported; use Step")
            }
            Self::MaxPointsTooSmall { max_points } => {
                write!(formatter, "max_points must be at least 2, got {max_points}")
            }
            Self::MaxPointsTooLarge { max_points } => {
                write!(
                    formatter,
                    "max_points must be at most {MAX_CHART_POINTS}, got {max_points}"
                )
            }
        }
    }
}

impl std::error::Error for MetricQueryError {}

/// Typed horizontal coordinate retained with one real metric sample.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MetricCoordinate {
    Step(Step),
    RelativeTime(RelativeTime),
    Timestamp(Timestamp),
}

impl MetricCoordinate {
    pub const fn axis(self) -> MetricAxis {
        match self {
            Self::Step(_) => MetricAxis::Step,
            Self::RelativeTime(_) => MetricAxis::RelativeTime,
            Self::Timestamp(_) => MetricAxis::Timestamp,
        }
    }
}

/// One persisted real sample and its selected horizontal coordinate.
#[derive(Clone, Debug, PartialEq)]
pub struct MetricSample {
    pub point: MetricPoint,
    pub coordinate: MetricCoordinate,
}

/// One qualified, optionally reduced metric series returned by Reader.
#[derive(Clone, Debug, PartialEq)]
pub struct MetricSeries {
    axis: MetricAxis,
    samples: Vec<MetricSample>,
    source_count: u64,
    completeness: EvidenceCompleteness,
    reasons: Vec<EvidenceReason>,
}

impl MetricSeries {
    /// Builds a series from real samples while checking its metadata invariants.
    ///
    /// # Errors
    ///
    /// Returns [`MetricSeriesError`] when a sample uses a different axis or the
    /// source count is smaller than the returned sample count.
    pub fn from_samples(
        axis: MetricAxis,
        samples: Vec<MetricSample>,
        source_count: u64,
        completeness: EvidenceCompleteness,
        reasons: Vec<EvidenceReason>,
    ) -> Result<Self, MetricSeriesError> {
        if samples
            .iter()
            .any(|sample| sample.coordinate.axis() != axis)
        {
            return Err(MetricSeriesError::MixedAxes);
        }
        if source_count < samples.len() as u64 {
            return Err(MetricSeriesError::InvalidSourceCount);
        }
        Ok(Self {
            axis,
            samples,
            source_count,
            completeness,
            reasons,
        })
    }

    pub const fn axis(&self) -> MetricAxis {
        self.axis
    }

    pub fn samples(&self) -> &[MetricSample] {
        &self.samples
    }

    pub const fn source_count(&self) -> u64 {
        self.source_count
    }

    pub fn downsampled(&self) -> bool {
        self.source_count > self.samples.len() as u64
    }

    pub const fn completeness(&self) -> EvidenceCompleteness {
        self.completeness
    }

    pub fn reasons(&self) -> &[EvidenceReason] {
        &self.reasons
    }
}

/// Invalid metadata supplied while constructing a metric series.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MetricSeriesError {
    MixedAxes,
    InvalidSourceCount,
}

impl fmt::Display for MetricSeriesError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MixedAxes => formatter.write_str("MetricSeries samples must use one axis"),
            Self::InvalidSourceCount => {
                formatter.write_str("MetricSeries source_count is smaller than its samples")
            }
        }
    }
}

impl std::error::Error for MetricSeriesError {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[test]
    fn objective_evidence_retains_invalid_value_and_failed_reason() {
        let run_id = RunId::from_string("run-1");
        let evidence = objective_evidence(
            &run_id,
            RunStatus::Failed,
            Some(&MetricAggregate {
                run_id: run_id.clone(),
                metric_key: MetricKey::from_string("loss"),
                effective_count: 1,
                last_step: Step::new(4),
                last_value_f64: f64::NAN,
                min_value_f64: f64::NAN,
                max_value_f64: f64::NAN,
            }),
        );

        assert_eq!(
            (evidence.completeness, evidence.reasons),
            (
                EvidenceCompleteness::Invalid,
                vec![EvidenceReason::NonFiniteValue, EvidenceReason::RunFailed]
            )
        );
    }

    #[test]
    fn run_pages_reject_unbounded_limits() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let config = NativeStorageConfig::new(root.path(), None, None);
        drop(crate::storage::bootstrap::open_native_connection_with_config(config)?);
        let reader = Reader::builder(root.path())
            .catalog_backend(CatalogBackend::Sqlite)
            .open()?;
        let project = ProjectId::from_string("project");
        assert!(matches!(
            reader.runs_page(&project, None, 0),
            Err(Error::UnsupportedQuery)
        ));
        assert!(matches!(
            reader.runs_page(&project, None, MAX_RUN_PAGE_SIZE + 1),
            Err(Error::UnsupportedQuery)
        ));
        Ok(())
    }

    #[test]
    fn a_new_local_reader_revalidates_the_store_while_another_reader_is_live()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        crate::Client::builder(root.path()).open()?.shutdown()?;
        let first = Reader::builder(root.path()).open_local()?;
        let config = NativeStorageConfig::new(root.path(), None, None);
        let writer = crate::storage::bootstrap::open_native_connection_with_config(config)?;
        writer.execute(
            "UPDATE seex_storage_metadata SET value = 4 WHERE key = 'format_version'",
            [],
        )?;
        drop(writer);
        for result in [
            Reader::builder(root.path()).open_local(),
            Reader::open_source(root.path()),
        ] {
            assert!(matches!(
                result,
                Err(Error::StorageFormatMismatch {
                    expected: 5,
                    found: 4
                })
            ));
        }
        drop(first);
        Ok(())
    }

    #[test]
    fn registered_fresh_handle_interrupts_executing_sql_and_next_attempt_succeeds()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};
        let root = tempfile::tempdir()?;
        let client = crate::Client::builder(root.path()).open()?;
        let run = client.start_run(crate::RunOptions::new("project").id("run"))?;
        run.finish()?;
        client.shutdown()?;
        let reader = Reader::builder(root.path()).open()?;
        let (registered_tx, registered_rx) = mpsc::channel();
        let (observer_tx, observer_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let query = std::thread::spawn(move || {
            reader.with_fresh_query_reader_registered(&mut |handle| {
                registered_tx.send(handle).unwrap();
                true
            }, &mut |_| {}, |fresh: &Reader| {
                let connection = &fresh.connection;
                connection.execute_batch("CREATE SEQUENCE memory.main.seex_interrupt_progress;")
                    .map_err(|_| Error::Storage)?;
                observer_tx.send(connection.try_clone().unwrap()).unwrap();
                let result = connection.query_row(
                    "SELECT sum(sin(i::DOUBLE) + nextval('memory.main.seex_interrupt_progress')::DOUBLE)
                     FROM range(1000000000) AS data(i)", [], |row| row.get::<_, f64>(0));
                let reused: i32 = connection.query_row("SELECT 7", [], |row| row.get(0)).unwrap();
                result_tx.send((result, reused)).unwrap();
                Ok(Some(())) // Do not retry the deliberately interrupted probe SQL.
            })
        });
        struct InterruptOnDrop(ReaderInterrupt);
        impl Drop for InterruptOnDrop {
            fn drop(&mut self) {
                self.0.interrupt();
            }
        }
        // Ensure a failed progress assertion also cancels the long probe query.
        let cleanup = InterruptOnDrop(registered_rx.recv_timeout(Duration::from_secs(10))?);
        let handle = &cleanup.0;
        let observer = observer_rx.recv_timeout(Duration::from_secs(10))?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let progress: Option<i64> = observer.query_row(
                "SELECT last_value FROM duckdb_sequences() WHERE sequence_name = 'seex_interrupt_progress'",
                [], |row| row.get(0))?;
            if progress.is_some_and(|value| value > 0) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "query never advanced its sequence"
            );
            std::thread::yield_now();
        }
        handle.interrupt();
        let (result, reused) = result_rx.recv_timeout(Duration::from_secs(10))?;
        assert!(
            result
                .unwrap_err()
                .to_string()
                .to_uppercase()
                .contains("INTERRUPT")
        );
        assert_eq!(reused, 7);
        assert_eq!(query.join().expect("query thread panicked")?, Some(()));
        // A dropped old connection's handle must not interrupt a later fresh one.
        let next = Reader::builder(root.path()).open()?;
        let value = next.with_fresh_query_reader_registered(
            &mut |_| true,
            &mut |_| {},
            |fresh: &Reader| {
                handle.interrupt();
                let value: i32 = fresh
                    .connection
                    .query_row("SELECT 9", [], |row| row.get(0))
                    .map_err(|_| Error::Storage)?;
                Ok(Some(value))
            },
        )?;
        assert_eq!(value, Some(9));
        Ok(())
    }

    #[test]
    fn cancelled_retry_skips_open_and_already_cancelled_request_never_opens()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let client = crate::Client::builder(root.path()).open()?;
        let run = client.start_run(crate::RunOptions::new("probe").id("run"))?;
        run.finish()?;
        client.shutdown()?;
        let reader = Reader::builder(root.path()).open()?;
        let mut phases = Vec::new();
        let cancelled = Cell::new(false);
        let value = reader.with_fresh_query_reader_checked::<()>(
            &mut || cancelled.get(),
            &mut |_| true,
            &mut |p| phases.push(p),
            |_, _, _| {
                cancelled.set(true);
                Err(Error::Storage)
            },
        )?;
        assert_eq!(value, None);
        assert_eq!(
            phases,
            [
                "fresh_open_start",
                "fresh_open_finish",
                "query_start",
                "fresh_open_skipped"
            ]
        );
        phases.clear();
        let value = reader.with_fresh_query_reader_checked::<()>(
            &mut || true,
            &mut |_| panic!("must not register"),
            &mut |p| phases.push(p),
            |_, _, _| panic!("must not execute"),
        )?;
        assert_eq!(value, None);
        assert_eq!(phases, ["fresh_open_skipped"]);
        let calls = Cell::new(0);
        phases.clear();
        let query = MetricQuery::new(MetricRange::All(MetricAxis::Step), 8)?;
        let value = reader.query_metrics_for_desktop_with_interrupt(
            &[run.run_id().clone()],
            &MetricKey::from_string("loss"),
            &query,
            &mut || {
                calls.set(calls.get() + 1);
                calls.get() == 2
            },
            &mut |_| panic!("cancelled before open must not register"),
            &mut |p| phases.push(p),
        )?;
        assert!(value.is_none());
        assert_eq!(phases, ["fresh_open_skipped"]);
        Ok(())
    }

    #[test]
    fn fresh_attempt_registers_before_sql_and_replaces_handle_on_retry()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let client = crate::Client::builder(root.path()).open()?;
        let run = client.start_run(crate::RunOptions::new("project").id("run"))?;
        run.finish()?;
        client.shutdown()?;
        let reader = Reader::builder(root.path()).open()?;
        let session = reader.interrupt_handle().unwrap();
        let handles = RefCell::new(Vec::<ReaderInterrupt>::new());
        let result = reader.with_fresh_query_reader_registered(
            &mut |handle| {
                assert!(!session.0.same_connection(&handle.0));
                assert!(
                    handles
                        .borrow()
                        .iter()
                        .all(|old| !old.0.same_connection(&handle.0))
                );
                handles.borrow_mut().push(handle);
                true
            },
            &mut |_| {},
            |fresh: &Reader| {
                let handle = fresh.interrupt_handle().unwrap();
                assert!(
                    handles
                        .borrow()
                        .last()
                        .unwrap()
                        .0
                        .same_connection(&handle.0)
                );
                if handles.borrow().len() == 1 {
                    return Err(Error::Storage);
                }
                let value = fresh
                    .connection
                    .query_row("SELECT 7", [], |row| row.get::<_, i32>(0))
                    .map_err(|_| Error::Storage)?;
                Ok(Some(value))
            },
        )?;
        assert_eq!(result, Some(7));
        assert_eq!(handles.borrow().len(), 2);
        let rejected =
            reader.with_fresh_query_reader_registered::<()>(&mut |_| false, &mut |_| {}, |_| {
                panic!("cancelled registration must not execute SQL")
            })?;
        assert_eq!(rejected, None);
        let calls = Cell::new(0);
        let cancelled_retry = reader.with_fresh_query_reader_registered::<()>(
            &mut |_| {
                calls.set(calls.get() + 1);
                calls.get() == 1
            },
            &mut |_| {},
            |_| {
                assert_eq!(calls.get(), 1);
                Err(Error::Storage)
            },
        )?;
        assert_eq!(cancelled_retry, None);
        assert_eq!(calls.get(), 2);
        Ok(())
    }

    #[test]
    fn fresh_query_interrupt_handle_is_not_the_session_handle()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let client = crate::Client::builder(root.path()).open()?;
        let run = client.start_run(crate::RunOptions::new("project").id("run"))?;
        run.log_with([("loss", 1.)], crate::LogOptions::new().step(0))?;
        run.finish()?;
        client.shutdown()?;
        let reader = Reader::builder(root.path()).open()?;
        let session = reader
            .interrupt_handle()
            .expect("session connection exists");
        assert!(
            session
                .0
                .same_connection(&reader.interrupt_handle().unwrap().0)
        );
        let mut attempts = Vec::new();
        let result = reader.with_fresh_query_reader(|fresh| {
            let handle = fresh.interrupt_handle().expect("query connection exists");
            assert!(
                handle
                    .0
                    .same_connection(&fresh.interrupt_handle().unwrap().0)
            );
            // Characterize the gap: the worker's session handle is not this handle.
            assert!(!session.0.same_connection(&handle.0));
            assert!(
                attempts
                    .iter()
                    .all(|old: &ReaderInterrupt| !old.0.same_connection(&handle.0))
            );
            attempts.push(handle);
            if attempts.len() == 1 {
                Err(Error::Storage)
            } else {
                Ok(Some(()))
            }
        })?;
        assert_eq!(result, Some(()));
        assert_eq!(attempts.len(), 2);
        Ok(())
    }

    #[test]
    fn fresh_query_retries_the_whole_operation_and_publishes_only_success()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let client = crate::Client::builder(root.path()).open()?;
        for id in ["a", "b"] {
            let run = client.start_run(crate::RunOptions::new("panel").id(id))?;
            run.log_with([("loss", 1.0)], crate::LogOptions::new().step(0))?;
            run.finish()?;
        }
        let reader = Reader::builder(root.path()).open()?;
        let key = MetricKey::from_string("loss");
        let query = MetricQuery::new(MetricRange::All(MetricAxis::Step), 8)?;
        let mut calls = Vec::new();
        let mut attempts = 0;
        let result = reader
            .with_fresh_query_reader(|fresh| {
                attempts += 1;
                let mut output = Vec::new();
                for id in ["a", "b"] {
                    calls.push(id);
                    if attempts == 1 && id == "b" {
                        return Err(Error::Storage);
                    }
                    output.push(fresh.query_metric_once(
                        &RunId::from_string(id),
                        &key,
                        &query,
                        &mut |_| {},
                    )?);
                }
                Ok(Some(output))
            })?
            .unwrap();
        assert_eq!(calls, vec!["a", "b", "a", "b"]);
        assert_eq!(result.len(), 2);
        let mut calls = 0;
        let error = reader.with_fresh_query_reader::<()>(|_| {
            calls += 1;
            Err(Error::Storage)
        });
        assert_eq!(error, Err(Error::Storage));
        assert_eq!(calls, 2);
        let cancelled = reader.with_fresh_query_reader::<()>(|_| Ok(None))?;
        assert!(cancelled.is_none());
        let mut calls = 0;
        assert_eq!(
            reader.with_fresh_query_reader::<()>(|_| {
                calls += 1;
                Err(Error::UnsupportedQuery)
            }),
            Err(Error::UnsupportedQuery)
        );
        assert_eq!(calls, 1);
        Ok(())
    }

    #[test]
    fn curve_status_reflects_finish_after_discovery() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let client = crate::Client::builder(root.path()).open()?;
        let run = client.start_run(crate::RunOptions::new("training").id("run"))?;
        let reader = Reader::builder(root.path()).open()?;
        let runs = reader.runs_for_desktop(std::slice::from_ref(run.run_id()))?;
        assert_eq!(runs[0].status, RunStatus::Running);
        let query = MetricQuery::new(MetricRange::All(MetricAxis::Step), 8)?;
        let read = || reader.query_metric(run.run_id(), &MetricKey::from_string("loss"), &query);
        assert_eq!(read()?.reasons(), &[EvidenceReason::RunRunning]);
        run.log([("loss", 0.25)])?;
        run.finish()?;
        let series = read()?;
        assert_eq!(series.completeness(), EvidenceCompleteness::Complete);
        assert_eq!(series.source_count(), 1);
        client.shutdown()?;
        Ok(())
    }

    fn sample(coordinate: MetricCoordinate) -> MetricSample {
        let timestamp = "2026-01-01T00:00:00Z"
            .parse()
            .expect("test timestamp should parse");
        MetricSample {
            point: MetricPoint {
                run_id: crate::model::run::RunId::from_string("run-1"),
                metric_key: crate::model::metric::MetricKey::from_string("loss"),
                step: Step::new(7),
                timestamp,
                value_f64: 0.5,
                ingested_at: timestamp,
            },
            coordinate,
        }
    }

    #[test]
    fn typed_ranges_select_their_axis_and_reject_empty_bounds() {
        let query = MetricQuery::new(
            MetricRange::Steps {
                start: Step::new(10),
                end: Step::new(20),
            },
            500,
        )
        .expect("typed range should be valid");

        assert_eq!(query.axis(), MetricAxis::Step);
        assert_eq!(query.max_points(), 500);
        assert_eq!(
            MetricQuery::new(
                MetricRange::Steps {
                    start: Step::new(4),
                    end: Step::new(4),
                },
                2,
            ),
            Err(MetricQueryError::EmptyRange)
        );
    }

    #[test]
    fn public_point_limit_is_strictly_validated_without_pixels() {
        assert_eq!(
            MetricQuery::new(MetricRange::All(MetricAxis::Step), 1),
            Err(MetricQueryError::MaxPointsTooSmall { max_points: 1 })
        );
        assert_eq!(
            MetricQuery::new(MetricRange::All(MetricAxis::Timestamp), 2),
            Err(MetricQueryError::UnsupportedAxis {
                axis: MetricAxis::Timestamp
            })
        );
        assert_eq!(
            MetricQuery::new(MetricRange::All(MetricAxis::Step), MAX_CHART_POINTS + 1),
            Err(MetricQueryError::MaxPointsTooLarge {
                max_points: MAX_CHART_POINTS + 1
            })
        );
        assert!(MetricQuery::new(MetricRange::All(MetricAxis::Step), 2).is_ok());
    }

    #[test]
    fn metric_series_retains_real_samples_and_qualified_metadata() -> Result<(), MetricSeriesError>
    {
        let series = MetricSeries::from_samples(
            MetricAxis::Step,
            vec![sample(MetricCoordinate::Step(Step::new(7)))],
            10,
            EvidenceCompleteness::Partial,
            vec![EvidenceReason::RunRunning],
        )?;

        assert_eq!(series.samples()[0].point.step, Step::new(7));
        assert_eq!(series.source_count(), 10);
        assert!(series.downsampled());
        assert_eq!(series.completeness(), EvidenceCompleteness::Partial);
        assert_eq!(series.reasons(), [EvidenceReason::RunRunning]);
        Ok(())
    }

    #[test]
    fn metric_series_rejects_mixed_axes_and_impossible_source_counts() {
        let relative = sample(MetricCoordinate::RelativeTime(RelativeTime::from_millis(7)));
        assert_eq!(
            MetricSeries::from_samples(
                MetricAxis::Step,
                vec![relative],
                1,
                EvidenceCompleteness::Complete,
                Vec::new(),
            ),
            Err(MetricSeriesError::MixedAxes)
        );
        assert_eq!(
            MetricSeries::from_samples(
                MetricAxis::Step,
                vec![sample(MetricCoordinate::Step(Step::new(7)))],
                0,
                EvidenceCompleteness::Complete,
                Vec::new(),
            ),
            Err(MetricSeriesError::InvalidSourceCount)
        );
    }

    #[test]
    fn reader_opens_without_a_writer_and_discovers_catalog_resources()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::model::run::RunId;
        use crate::storage::MetricWrite;
        use crate::storage::bootstrap::{NativeStorageConfig, open_native_connection_with_config};

        let root = tempfile::tempdir()?;
        let connection = ProjectConnection::new(open_native_connection_with_config(
            NativeStorageConfig::new(root.path(), None, None),
        )?);
        let project_id = ProjectId::from_string("project-1");
        let created_at = crate::storage::time::current_timestamp("created_at")?;
        let project = Project {
            project_id: project_id.clone(),
            name: String::from("reader"),
            created_at,
        };
        connection.create_project(&project)?;
        let run =
            connection.create_run(&project.project_id, "baseline", RunId::from_string("run-1"))?;
        let started_at = run.started_at.timestamp_millis();
        let mut rows = (0..5)
            .map(|step| MetricWrite {
                run_id: run.run_id.as_str().to_owned(),
                metric_key: String::from("loss"),
                step,
                timestamp_millis: started_at + step,
                value_f64: step as f64,
                ingested_at_millis: started_at + step,
            })
            .collect::<Vec<_>>();
        rows.extend([
            MetricWrite {
                run_id: run.run_id.as_str().to_owned(),
                metric_key: String::from("loss"),
                step: -2,
                timestamp_millis: started_at - 100,
                value_f64: 1.0,
                ingested_at_millis: started_at - 2,
            },
            MetricWrite {
                run_id: run.run_id.as_str().to_owned(),
                metric_key: String::from("loss"),
                step: -1,
                timestamp_millis: started_at - 200,
                value_f64: f64::NAN,
                ingested_at_millis: started_at - 1,
            },
        ]);
        connection.append_metric_batch(&rows)?;
        connection.rebuild_metric_aggregates_for_run(&run.run_id)?;
        connection.mark_run_terminal(&run.run_id, RunStatus::Finished, created_at)?;
        connection.flush_metric_points()?;
        drop(connection);
        std::fs::write(
            root.path().join(".seex/config.toml"),
            "schema_version = 1\ncatalog_backend = 'sqlite'\ncatalog_path = '.seex/catalog.sqlite'\n\
             data_path = '.seex/data'\n",
        )?;

        let reader = Reader::builder(root.path()).open()?;
        let projects = reader.projects()?;
        let runs = reader.runs(&project_id)?;
        let metrics = reader.metrics(&runs[0])?;
        let series = reader.query_metric(
            &runs[0].run_id,
            &MetricKey::from_string("loss"),
            &MetricQuery::new(
                MetricRange::Steps {
                    start: Step::new(1),
                    end: Step::new(4),
                },
                2,
            )?,
        )?;
        let desktop_series = reader.query_metric_for_desktop(
            &runs[0].run_id,
            &MetricKey::from_string("loss"),
            &MetricQuery::new(
                MetricRange::Steps {
                    start: Step::new(1),
                    end: Step::new(4),
                },
                2,
            )?,
        )?;

        assert_eq!(projects, [project]);
        assert_eq!(reader.project(&project_id)?, projects.first().cloned());
        assert_eq!(runs[0].run_id.as_str(), "run-1");
        assert_eq!(metrics[0].metric_key.as_str(), "loss");
        let keys = [MetricKey::from_string("loss")];
        let range = MetricRange::StepsUntil { end: Step::new(0) };
        let (owner, raw) = reader.observations(&project_id, &run.run_id, &keys, &range)?;
        assert_eq!(owner, runs[0]);
        assert_eq!(raw.len(), 2);
        assert_eq!(raw[0].step.value(), -2);
        assert_eq!(raw[0].timestamp.timestamp_millis(), started_at - 100);
        assert_eq!(raw[0].ingested_at.timestamp_millis(), started_at - 2);
        assert_eq!(raw[1].step.value(), -1);
        assert!(raw[1].value_f64.is_nan());
        for invalid in [&[][..], &[MetricKey::from_string("")]] {
            assert!(matches!(
                reader.observations(&project_id, &run.run_id, invalid, &range),
                Err(Error::UnsupportedQuery)
            ));
        }
        assert!(matches!(
            reader.observations(
                &project_id,
                &run.run_id,
                &keys,
                &MetricRange::All(MetricAxis::Timestamp)
            ),
            Err(Error::UnsupportedQuery)
        ));
        assert_eq!(series.source_count(), 3);
        assert_eq!(series.samples().len(), 2);
        assert!(series.samples().iter().all(|sample| {
            let step = sample.point.step.value();
            (1..4).contains(&step)
        }));
        assert_eq!(series.completeness(), EvidenceCompleteness::Complete);
        assert!(series.reasons().is_empty());
        // Detail is viewport-only: no Step 0/4 neighbors, and the native
        // reduction keeps the in-range endpoints within the same budget.
        assert_eq!(desktop_series.samples().len(), 2);
        assert_eq!(desktop_series.source_count(), 3);
        assert_eq!(
            desktop_series
                .samples()
                .iter()
                .map(|sample| sample.point.step)
                .collect::<Vec<_>>(),
            [Step::new(1), Step::new(3)]
        );
        Ok(())
    }
}
