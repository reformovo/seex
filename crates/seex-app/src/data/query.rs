use crate::data::source::ReadSession;
use crate::domain::{DataSourceId, MAX_SELECTED_RUNS, RunRef};
use seex::{
    AlignmentQueryError, AlignmentViewport, EvidenceCompleteness, EvidenceReason, MAX_CHART_POINTS,
    MetricAggregate, MetricCoordinate, MetricKey, MetricQuery, MetricQueryError, MetricRange,
    ObjectiveEvidence, Run, Step,
};
use seex_plot::{DataPoint, Series, SeriesId};

pub use seex::AlignmentAxis as CurveAxis;

/// Shared series selection for overview and detail queries.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CurveSelection {
    pub source_id: DataSourceId,
    pub runs: Vec<RunRef>,
    pub metric_key: MetricKey,
    pub axis: CurveAxis,
}

/// Full non-negative-axis overview query.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OverviewRequest {
    pub selection: CurveSelection,
}

/// Closed-viewport detail query.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DetailRequest {
    pub selection: CurveSelection,
    pub viewport: AlignmentViewport,
}

/// Whole-series product summaries and objective evidence for the inspector.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InspectorRequest {
    pub source_id: DataSourceId,
    pub runs: Vec<RunRef>,
    pub metric_key: MetricKey,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InspectorRunSnapshot {
    pub run_ref: RunRef,
    pub run: Run,
    pub summary: Option<MetricAggregate>,
    pub evidence: ObjectiveEvidence,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InspectorSnapshot {
    pub runs: Vec<InspectorRunSnapshot>,
}

/// One Run's evidence and optional drawable chart series.
#[derive(Clone, Debug, PartialEq)]
pub struct CurveSeriesSnapshot {
    pub run_ref: RunRef,
    pub run: Run,
    pub completeness: EvidenceCompleteness,
    pub reasons: Vec<EvidenceReason>,
    pub source_row_count: u64,
    pub returned_point_count: u64,
    pub chart_series: Option<Series>,
}

impl CurveSeriesSnapshot {
    pub fn downsampled(&self) -> bool {
        self.source_row_count > self.returned_point_count
    }
}

/// Immutable reduced curves returned for one requested viewport.
#[derive(Clone, Debug, PartialEq)]
pub struct CurveSnapshot {
    pub viewport: AlignmentViewport,
    /// Data-derived range, expanded to one rendered axis unit for one coordinate.
    pub real_range: Option<AlignmentViewport>,
    pub series: Vec<CurveSeriesSnapshot>,
}

#[cfg(all(feature = "desktop", target_os = "macos"))]
impl CurveSnapshot {
    pub(crate) fn curve(&self, run: &RunRef) -> Option<&CurveSeriesSnapshot> {
        self.series.iter().find(|curve| &curve.run_ref == run)
    }
}

/// Failures while planning or executing a viewer curve query.
#[derive(Debug, thiserror::Error)]
pub enum QueryError {
    #[error(transparent)]
    Alignment(#[from] AlignmentQueryError),
    #[error(transparent)]
    Chart(#[from] seex_plot::PlotError),
    #[error(transparent)]
    Sdk(#[from] seex::Error),
    #[error(transparent)]
    MetricQuery(#[from] MetricQueryError),
    #[error("a chart can contain at most {MAX_SELECTED_RUNS} curves; got {count}")]
    TooManyCurves { count: usize },
    #[error("Charts currently support only the Step axis")]
    ElapsedTimeUnsupported,
    #[error("Reader returned a coordinate on the wrong axis")]
    ReaderAxisMismatch,
}

impl ReadSession {
    /// Queries the full non-negative Step axis.
    ///
    /// # Errors
    ///
    /// Returns [`QueryError`] when the request cannot be planned or executed.
    pub fn query_overview(&self, request: &OverviewRequest) -> Result<CurveSnapshot, QueryError> {
        self.query_overview_until(request, &mut || false, &mut |_| true)
            .map(|snapshot| snapshot.expect("non-cancellable query should return a snapshot"))
    }

    pub(crate) fn query_overview_until(
        &self,
        request: &OverviewRequest,
        is_superseded: &mut dyn FnMut() -> bool,
        register: &mut dyn FnMut(seex::ReaderInterrupt) -> bool,
    ) -> Result<Option<CurveSnapshot>, QueryError> {
        query_curves(
            self,
            &request.selection,
            AlignmentViewport::new(0, i64::MAX)?,
            is_superseded,
            register,
        )
    }

    /// Queries a closed Step viewport.
    ///
    /// # Errors
    ///
    /// Returns [`QueryError`] when the request cannot be planned or executed.
    pub fn query_detail(&self, request: &DetailRequest) -> Result<CurveSnapshot, QueryError> {
        self.query_detail_until(request, &mut || false, &mut |_| true)
            .map(|snapshot| snapshot.expect("non-cancellable query should return a snapshot"))
    }

    pub(crate) fn query_detail_until(
        &self,
        request: &DetailRequest,
        is_superseded: &mut dyn FnMut() -> bool,
        register: &mut dyn FnMut(seex::ReaderInterrupt) -> bool,
    ) -> Result<Option<CurveSnapshot>, QueryError> {
        query_curves(
            self,
            &request.selection,
            request.viewport,
            is_superseded,
            register,
        )
    }

    /// Queries whole-series summaries and objective evidence for the inspector.
    ///
    /// # Errors
    ///
    /// Returns [`QueryError`] when native storage cannot execute the query.
    pub fn query_inspector(
        &self,
        request: &InspectorRequest,
    ) -> Result<InspectorSnapshot, QueryError> {
        self.query_inspector_until(request, &mut || false)
            .map(|snapshot| snapshot.expect("non-cancellable query should return a snapshot"))
    }

    pub(crate) fn query_inspector_until(
        &self,
        request: &InspectorRequest,
        is_superseded: &mut dyn FnMut() -> bool,
    ) -> Result<Option<InspectorSnapshot>, QueryError> {
        if is_superseded() {
            return Ok(None);
        }
        let run_ids = request
            .runs
            .iter()
            .map(|run| run.run_id.clone())
            .collect::<Vec<_>>();
        let Some(evidence) = self.reader().inspect_metric_for_desktop(
            &run_ids,
            &request.metric_key,
            is_superseded,
        )?
        else {
            return Ok(None);
        };
        let snapshots = evidence
            .into_iter()
            .filter_map(|item| {
                let run = item.run;
                let run_ref = request.runs.iter().find(|selected| {
                    selected.source_id == request.source_id
                        && selected.project_id == run.project_id
                        && selected.run_id == run.run_id
                })?;
                Some(InspectorRunSnapshot {
                    run_ref: run_ref.clone(),
                    run,
                    summary: item.summary,
                    evidence: item.evidence,
                })
            })
            .collect::<Vec<_>>();
        Ok(Some(InspectorSnapshot { runs: snapshots }))
    }
}

fn query_curves(
    session: &ReadSession,
    selection: &CurveSelection,
    viewport: AlignmentViewport,
    is_superseded: &mut dyn FnMut() -> bool,
    register: &mut dyn FnMut(seex::ReaderInterrupt) -> bool,
) -> Result<Option<CurveSnapshot>, QueryError> {
    if selection.runs.len() > MAX_SELECTED_RUNS {
        return Err(QueryError::TooManyCurves {
            count: selection.runs.len(),
        });
    }
    if selection.axis == CurveAxis::ElapsedTime {
        return Err(QueryError::ElapsedTimeUnsupported);
    }
    let selected = selection
        .runs
        .iter()
        .filter(|run| run.source_id == selection.source_id)
        .collect::<Vec<_>>();
    let run_ids = selected
        .iter()
        .map(|run| run.run_id.clone())
        .collect::<Vec<_>>();
    let runs = session.reader().runs_for_desktop(&run_ids)?;
    let runs = selected
        .into_iter()
        .zip(runs)
        .filter(|(selected, run)| selected.project_id == run.project_id)
        .collect::<Vec<_>>();
    let requested = runs
        .iter()
        .map(|(_, run)| run.run_id.clone())
        .collect::<Vec<_>>();
    let query = MetricQuery::new(desktop_metric_range(viewport), MAX_CHART_POINTS)?;
    let Some(evidence) = session.reader().query_metrics_for_desktop_with_interrupt(
        &requested,
        &selection.metric_key,
        &query,
        is_superseded,
        register,
        &mut |_| {},
    )?
    else {
        return Ok(None);
    };
    let mut real_bounds: Option<(i64, i64)> = None;
    let mut series = Vec::with_capacity(runs.len());
    for ((run_ref, run), evidence) in runs.into_iter().zip(evidence) {
        if is_superseded() {
            return Ok(None);
        }
        let drawable = matches!(
            evidence.completeness(),
            EvidenceCompleteness::Complete | EvidenceCompleteness::Partial
        );
        let returned_point_count = evidence.samples().len() as u64;
        let source_row_count = evidence.source_count();
        let completeness = evidence.completeness();
        let reasons = evidence.reasons().to_vec();
        let chart_points = if drawable {
            let mut points = Vec::with_capacity(evidence.samples().len());
            for sample in evidence.samples() {
                let MetricCoordinate::Step(step) = sample.coordinate else {
                    return Err(QueryError::ReaderAxisMismatch);
                };
                let axis_value = step.value();
                real_bounds = Some(match real_bounds {
                    Some((start, end)) => (start.min(axis_value), end.max(axis_value)),
                    None => (axis_value, axis_value),
                });
                points.push(DataPoint::new(axis_value as f64, sample.point.value_f64));
            }
            Some(points)
        } else {
            None
        };
        let chart_series = chart_points
            .map(|points| Series::new(SeriesId::new(run_ref.cache_key())?, points))
            .transpose()?;
        series.push(CurveSeriesSnapshot {
            run_ref: run_ref.clone(),
            run,
            completeness,
            reasons,
            source_row_count,
            returned_point_count,
            chart_series,
        });
    }
    let real_range = real_bounds.map(brushable_range).transpose()?;
    if is_superseded() {
        return Ok(None);
    }
    Ok(Some(CurveSnapshot {
        viewport,
        real_range,
        series,
    }))
}

// The Viewer includes both endpoints. The Reader uses a half-open range.
fn desktop_metric_range(viewport: AlignmentViewport) -> MetricRange {
    let start = Step::new(viewport.start());
    match viewport.end().checked_add(1) {
        Some(end) => MetricRange::Steps {
            start,
            end: Step::new(end),
        },
        None => MetricRange::StepsFrom { start },
    }
}

fn brushable_range(
    (mut start, mut end): (i64, i64),
) -> Result<AlignmentViewport, AlignmentQueryError> {
    let rendered_start = start as f64;
    if (end as f64) - rendered_start < 1.0 {
        if let Some(next) = end
            .checked_add(1)
            .filter(|next| (*next as f64) - rendered_start >= 1.0)
        {
            end = next;
        } else {
            let next = rendered_start.next_up() as i64;
            if next > end {
                end = next;
            } else {
                start = (end as f64).next_down() as i64;
            }
        }
    }
    AlignmentViewport::new(start, end)
}

#[cfg(test)]
mod tests {
    use super::{
        CurveAxis, CurveSelection, DataSourceId, InspectorRequest, MetricKey, OverviewRequest,
        ReadSession, RunRef, brushable_range, desktop_metric_range,
    };
    use seex::{AlignmentViewport, Client, LogOptions, MetricRange, ProjectId, RunOptions, Step};
    use seex_plot::{AxisRange, BrushState};

    #[test]
    fn closed_viewports_include_the_last_step_even_at_i64_max() {
        assert_eq!(
            desktop_metric_range(AlignmentViewport::new(7, 7).unwrap()),
            MetricRange::Steps {
                start: Step::new(7),
                end: Step::new(8)
            }
        );
        assert_eq!(
            desktop_metric_range(AlignmentViewport::new(i64::MAX, i64::MAX).unwrap()),
            MetricRange::StepsFrom {
                start: Step::new(i64::MAX)
            }
        );
    }

    #[test]
    fn data_ranges_have_a_brushable_rendered_span() {
        let ordinary = brushable_range((7, 7)).expect("ordinary range should be valid");
        let maximum = brushable_range((i64::MAX, i64::MAX))
            .expect("maximum coordinate range should be valid");
        let rounded_maximum = brushable_range((i64::MAX - 1, i64::MAX))
            .expect("rounded maximum range should be valid");

        assert_eq!((ordinary.start(), ordinary.end()), (7, 8));
        for range in [ordinary, maximum, rounded_maximum] {
            let axis = AxisRange::new(range.start() as f64, range.end() as f64)
                .expect("real range should initialize a chart range");
            BrushState::new(axis).expect("real range should initialize a brush");
        }
    }

    #[test]
    fn elapsed_time_chart_entry_is_rejected() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let client = Client::builder(root.path()).open()?;
        let run = client.start_run(RunOptions::new("project").id("run").name("candidate"))?;
        run.log_with([("loss", 1.)], LogOptions::new().step(0))?;
        run.log_with([("loss", 0.5)], LogOptions::new().step(1))?;
        run.finish()?;
        client.shutdown()?;
        let session = ReadSession::open_existing(root.path())?;
        let source_id = DataSourceId::new("source").expect("test alias should be valid");
        let selection = CurveSelection {
            source_id: source_id.clone(),
            runs: vec![RunRef::new(
                source_id,
                ProjectId::from_string("project"),
                run.run_id().clone(),
            )],
            metric_key: MetricKey::from_string("loss"),
            axis: CurveAxis::ElapsedTime,
        };

        let error = session.query_overview(&OverviewRequest { selection });
        assert!(matches!(
            error,
            Err(super::QueryError::ElapsedTimeUnsupported)
        ));
        Ok(())
    }

    #[test]
    fn inspector_stops_when_superseded_between_storage_queries()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let client = Client::builder(root.path()).open()?;
        let run = client.start_run(RunOptions::new("project").id("run").name("candidate"))?;
        client.shutdown()?;
        let session = ReadSession::open_existing(root.path())?;
        let source_id = DataSourceId::new("source").expect("test alias should be valid");
        let request = InspectorRequest {
            source_id: source_id.clone(),
            runs: vec![RunRef::new(
                source_id,
                ProjectId::from_string("project"),
                run.run_id().clone(),
            )],
            metric_key: MetricKey::from_string("loss"),
        };
        let mut checks = 0;

        let snapshot = session.query_inspector_until(&request, &mut || {
            checks += 1;
            checks == 2
        })?;

        assert!(snapshot.is_none());
        assert_eq!(checks, 2);
        Ok(())
    }
}
