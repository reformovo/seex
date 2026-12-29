use gpui::{Modifiers, ScrollDelta, TestAppContext, TouchPhase, point, px, size};

use super::super::test_support::*;
use super::*;
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::data::query::{CurveSeriesSnapshot, CurveSnapshot};
use crate::data::worker::Generation;
use crate::desktop::{ClearLockedCursor, ZoomIn};
use crate::workbench::AnalysisViews;
use crate::workbench::panel_reads::{
    PanelReadRequest, PanelReadSnapshot, PanelReadTag, SourceReadFailure,
};
use seex::{AlignmentViewport, EvidenceCompleteness, ProjectId, Run, RunId, RunStatus};
use seex_plot::{DataPoint, Series, SeriesId};

#[test]
fn detail_coverage_survives_contained_viewports() {
    let mut views = AnalysisViews::default();
    let panel_id = views.select_active_metric(MetricKey::from_string("loss"));
    let detail = Arc::new(CurveSnapshot {
        viewport: AlignmentViewport::new(10, 90).expect("viewport should be valid"),
        real_range: None,
        series: Vec::new(),
    });
    views
        .active_panel_mut(&panel_id)
        .expect("panel should exist")
        .detail = Some(Arc::clone(&detail));

    views.begin_active_panel_detail(
        &panel_id,
        Generation(1),
        AlignmentViewport::new(20, 80).expect("viewport should be valid"),
        Vec::new(),
    );
    let retained = views
        .active_panel(&panel_id)
        .and_then(|panel| panel.detail.as_ref())
        .expect("contained detail should remain");
    assert!(Arc::ptr_eq(retained, &detail));

    assert!(views.retain_active_detail_coverage(
        AlignmentViewport::new(30, 70).expect("viewport should be valid"),
    ));
    assert!(
        views
            .active_panel(&panel_id)
            .is_some_and(|panel| panel.detail.is_some() && panel.detail_generation.is_none())
    );
    assert!(views.retain_active_detail_coverage(
        AlignmentViewport::new(0, 70).expect("viewport should be valid"),
    ));
    assert!(
        views
            .active_panel(&panel_id)
            .is_some_and(|panel| panel.detail.is_none())
    );
}

#[test]
fn metric_metadata_reports_run_and_drawable_counts() {
    let mut views = AnalysisViews::default();
    let id = views.select_active_metric(MetricKey::from_string("loss"));
    let panel = views.active_panel_mut(&id).unwrap();
    let curve = sampled_curve("first");
    let mut missing = sampled_curve("missing");
    missing.chart_series =
        Some(Series::new(SeriesId::new(missing.run_ref.cache_key()).unwrap(), vec![]).unwrap());
    missing.returned_point_count = 0;
    missing.source_row_count = 0;
    let runs = [curve.run_ref.clone(), missing.run_ref.clone()];
    assert_eq!(metric_metadata(panel, &runs, None), "0/2 runs · loading");
    panel.overview_coverage.extend(runs.clone());
    let mut snapshot = CurveSnapshot {
        viewport: AlignmentViewport::new(0, 10_230).unwrap(),
        real_range: Some(AlignmentViewport::new(0, 10_230).unwrap()),
        series: vec![curve, missing],
    };
    assert_eq!(
        metric_metadata(panel, &runs, Some(&snapshot)),
        "2/2 runs · sampled"
    );
    panel.detail_generation = Some(Generation(1));
    assert_eq!(
        metric_metadata(panel, &runs, Some(&snapshot)),
        "2/2 runs · refining"
    );
    panel.detail_generation = None;
    snapshot.series[0].source_row_count = snapshot.series[0].returned_point_count;
    assert_eq!(
        metric_metadata(panel, &runs, Some(&snapshot)),
        "2/2 runs · 1 drawable"
    );
}

#[test]
fn overview_reads_batch_only_missing_runs_and_skip_pending_panels() {
    let mut views = AnalysisViews::default();
    let panel_id = views.select_active_metric(MetricKey::from_string("loss"));
    let runs = ["first", "second", "third"].map(|id| {
        RunRef::new(
            DataSourceId::new("source").expect("valid alias"),
            ProjectId::from_string("project"),
            RunId::from_string(id),
        )
    });
    let tracks = TrackViewport {
        visible: 0..1,
        overview: 0..1,
    };
    let requests = tracks.panel_reads(views.active(), &runs, None, false);
    assert!(
        matches!(requests.as_slice(), [(id, PanelReadRequest::Overview { runs: requested, .. })]
        if id == &panel_id && requested == &runs)
    );

    views
        .active_panel_mut(&panel_id)
        .unwrap()
        .overview_coverage
        .insert(runs[1].clone());
    let requests = tracks.panel_reads(views.active(), &runs, None, false);
    assert!(
        matches!(requests.as_slice(), [(_, PanelReadRequest::Overview { runs: requested, .. })]
        if requested == &[runs[0].clone(), runs[2].clone()])
    );

    views.begin_active_panel_read(&panel_id, ReadKind::Overview, Generation(1));
    assert!(
        tracks
            .panel_reads(views.active(), &runs, None, false)
            .is_empty()
    );
}

#[test]
fn a_failed_overview_waits_for_refresh_and_stale_results_cannot_replace_the_retry() {
    let mut views = AnalysisViews::default();
    let panel_id = views.select_active_metric(MetricKey::from_string("loss"));
    let runs = [RunRef::new(
        test_source_id(),
        ProjectId::from_string("project"),
        RunId::from_string("run"),
    )];
    let tracks = TrackViewport {
        visible: 0..1,
        overview: 0..1,
    };
    // Another track can already have established a shared viewport.
    views
        .active_mut()
        .navigation
        .set_timeline_home(AlignmentViewport::new(0, 100).unwrap());
    let failed = PanelReadSnapshot {
        tag: PanelReadTag {
            view_id: views.active().view_id.clone(),
            panel_id: panel_id.clone(),
            generation: Generation(1),
        },
        requested_runs: runs.to_vec(),
        curves: None,
        inspector: None,
        source_errors: vec![SourceReadFailure {
            source_id: test_source_id(),
            message: "unavailable".to_owned(),
        }],
    };
    views.begin_active_panel_read(&panel_id, ReadKind::Overview, Generation(1));
    assert!(views.complete_active_panel_read(ReadKind::Overview, failed.clone()));
    assert!(
        tracks
            .panel_reads(views.active(), &runs, None, false)
            .is_empty()
    );
    assert_eq!(
        views.active_panel(&panel_id).unwrap().source_errors,
        failed.source_errors
    );

    views.release_active_query_state();
    assert!(matches!(
        tracks
            .panel_reads(views.active(), &runs, None, false)
            .as_slice(),
        [(_, PanelReadRequest::Overview { .. })]
    ));
    views.begin_active_panel_read(&panel_id, ReadKind::Overview, Generation(2));
    assert!(!views.complete_active_panel_read(ReadKind::Overview, failed));
    let panel = views.active_panel(&panel_id).unwrap();
    assert!(panel.source_errors.is_empty());
    assert_eq!(panel.overview_generation, Some(Generation(2)));
}

fn sampled_curve(id: &str) -> CurveSeriesSnapshot {
    let run_ref = RunRef::new(
        test_source_id(),
        ProjectId::from_string("project"),
        RunId::from_string(id),
    );
    let timestamp = "2026-01-01T00:00:00Z".parse().unwrap();
    let points = (0..seex::MAX_CHART_POINTS)
        .map(|index| DataPoint::new((index * 10) as f64, index as f64))
        .collect::<Vec<_>>();
    CurveSeriesSnapshot {
        run: Run {
            run_id: run_ref.run_id.clone(),
            project_id: run_ref.project_id.clone(),
            name: id.to_owned(),
            status: RunStatus::Finished,
            created_at: timestamp,
            started_at: timestamp,
            finished_at: Some(timestamp),
        },
        completeness: EvidenceCompleteness::Complete,
        reasons: Vec::new(),
        source_row_count: 10_231,
        returned_point_count: points.len() as u64,
        chart_series: Some(
            Series::new(SeriesId::new(run_ref.cache_key()).unwrap(), points).unwrap(),
        ),
        run_ref,
    }
}

#[test]
fn baseline_delta_uses_the_cursor_not_the_other_runs_nearest_step() {
    let curve = sampled_curve("baseline");
    let baseline = curve.run_ref.clone();
    let snapshot = CurveSnapshot {
        viewport: AlignmentViewport::new(0, 10_230).unwrap(),
        real_range: Some(AlignmentViewport::new(0, 10_230).unwrap()),
        series: vec![curve],
    };
    let hover = HoverPoint {
        run_ref: RunRef::new(
            test_source_id(),
            baseline.project_id.clone(),
            RunId::from_string("sparse"),
        ),
        axis_value: 0,
        value: 20.,
        canvas_position: point(px(0.), px(0.)),
        align_left: false,
    };
    // At 75 the baseline's nearest Step is 70 (value 7). The other Run only has Step 0.
    assert_eq!(baseline_delta(&snapshot, &baseline, &hover, 75.), Some(13.));
}

#[test]
fn a_partial_overview_only_refines_runs_that_loaded() {
    let mut views = AnalysisViews::default();
    let id = views.select_active_metric(MetricKey::from_string("loss"));
    let viewport = AlignmentViewport::new(4_900, 5_100).unwrap();
    views.active_mut().navigation.set_timeline_home(viewport);
    let panel = views.active_panel_mut(&id).unwrap();
    let curve = sampled_curve("loaded");
    let runs = [
        curve.run_ref.clone(),
        RunRef::new(
            DataSourceId::new("other-source").unwrap(),
            curve.run.project_id.clone(),
            RunId::from_string("failed"),
        ),
    ];
    panel.overview_coverage.extend(runs.clone());
    panel.overview = Some(Arc::new(CurveSnapshot {
        viewport: AlignmentViewport::new(0, 10_230).unwrap(),
        real_range: Some(AlignmentViewport::new(0, 10_230).unwrap()),
        series: vec![curve],
    }));
    let tracks = TrackViewport {
        visible: 0..1,
        overview: 0..1,
    };
    let requests = tracks.panel_reads(views.active(), &runs, None, false);
    assert!(
        matches!(requests.as_slice(), [(_, PanelReadRequest::Detail {runs: requested, ..})]
        if requested == &runs[..1])
    );
}

#[test]
fn covered_detail_with_sparse_window_still_needs_refinement() {
    let curve = sampled_curve("first");
    let run_ref = curve.run_ref.clone();
    let detail = CurveSnapshot {
        viewport: AlignmentViewport::new(0, 10_230).unwrap(),
        real_range: Some(AlignmentViewport::new(0, 10_230).unwrap()),
        series: vec![curve],
    };
    let mut views = AnalysisViews::default();
    views.active_mut().runs = vec![run_ref.clone()];
    let panel_id = views.select_active_metric(MetricKey::from_string("loss"));
    views
        .active_panel_mut(&panel_id)
        .expect("metric panel should exist")
        .detail = Some(Arc::new(detail));
    let viewport = AlignmentViewport::new(4_900, 5_100).expect("viewport should be valid");

    assert!(panel_detail_needs_query(
        views
            .active_panel(&panel_id)
            .expect("metric panel should exist"),
        viewport,
        std::slice::from_ref(&run_ref),
    ));

    let panel = views
        .active_panel_mut(&panel_id)
        .expect("metric panel should exist");
    panel.detail_request = Some((viewport, vec![run_ref.clone()]));
    assert!(!panel_detail_needs_query(
        panel,
        viewport,
        std::slice::from_ref(&run_ref),
    ));
}

#[test]
fn showing_a_cached_run_after_zoom_does_not_hide_it_behind_a_one_run_detail() {
    let mut views = AnalysisViews::default();
    let panel_id = views.select_active_metric(MetricKey::from_string("loss"));
    let panel = views.active_panel_mut(&panel_id).unwrap();
    let first = sampled_curve("first");
    let second = sampled_curve("second");
    let runs = [first.run_ref.clone(), second.run_ref.clone()];
    let home = AlignmentViewport::new(0, 10_230).unwrap();
    let viewport = AlignmentViewport::new(4_900, 5_100).unwrap();
    panel.overview_coverage.extend(runs.clone());
    panel.overview = Some(Arc::new(CurveSnapshot {
        viewport: home,
        real_range: Some(home),
        series: vec![first.clone(), second],
    }));
    panel.detail_request = Some((viewport, runs[..1].to_vec()));
    panel.detail = Some(Arc::new(CurveSnapshot {
        viewport,
        real_range: Some(viewport),
        series: vec![first],
    }));
    let selected = Some(seex_plot::AxisRange::new(4_900., 5_100.).unwrap());
    assert!(!panel_detail_needs_query(panel, viewport, &runs[..1]));
    let frame = track_chart_frame(panel, selected, &runs).unwrap();
    assert_eq!(frame.snapshot.series.len(), 2);
    assert!(panel_detail_needs_query(panel, viewport, &runs));
    // Even a partially failed second read counts as tried: do not spin.
    panel.detail_request = Some((viewport, runs.to_vec()));
    assert!(!panel_detail_needs_query(panel, viewport, &runs));
}

#[gpui::test]
fn metric_rows_ignore_unavailable_and_excess_restored_selections(cx: &mut TestAppContext) {
    let (root, _, _) = fixture_with_complete_runs(1, 17);
    cx.executor().allow_parking();
    let (window, mut cx) = open_viewer_with_configured_source(cx, root.path().to_path_buf());
    wait_for_viewer(window, &cx, source_catalog_loaded);

    let source_id = test_source_id();
    let ghost = RunRef::new(
        DataSourceId::new("missing-source").expect("test alias should be valid"),
        ProjectId::from_string("missing-project"),
        RunId::from_string("missing-run"),
    );
    window
        .update(&mut cx, |viewer, _, cx| {
            let mut selected_runs = viewer
                .session_snapshot(cx)
                .sources
                .iter()
                .find(|source| source.source_id == source_id)
                .expect("fixture source should remain available")
                .catalog
                .runs
                .iter()
                .map(|run| {
                    RunRef::new(
                        source_id.clone(),
                        run.project_id.clone(),
                        run.run_id.clone(),
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(selected_runs.len(), 17);
            selected_runs.insert(0, ghost.clone());
            viewer.session.update(cx, |session, session_cx| {
                session.views.active_mut().runs = selected_runs;
                session.publish_snapshot();
                session_cx.notify();
            });
            viewer.select_metric(MetricKey::from_string("metric-0"), cx);
        })
        .expect("viewer should remain open");
    wait_for_viewer(window, &cx, first_panel_detail_is_settled);

    let panel_id = MetricPanelId::from_string("metric-0");
    window
        .read_with(&cx, |viewer, cx| {
            assert_eq!(viewer.session_snapshot(cx).views.active().runs.len(), 18);
            assert_eq!(
                viewer.workspace.read(cx).metric_row_counts(&panel_id),
                Some((16, 16)),
            );
        })
        .expect("viewer should remain open");
}

#[gpui::test]
fn metric_without_drawable_evidence_renders_an_empty_chart(cx: &mut TestAppContext) {
    let (root, project_id, first_run_id) = fixture_with_runs(1, 2);
    cx.executor().allow_parking();
    let (window, mut cx) = open_viewer_with_configured_source(cx, root.path().to_path_buf());
    wait_for_viewer(window, &cx, source_catalog_loaded);
    select_fixture_run(window, &mut cx, project_id.clone(), first_run_id.clone(), 1);
    window
        .update(&mut cx, |viewer, _, cx| {
            viewer.select_metric(MetricKey::from_string("metric-0"), cx);
        })
        .expect("viewer should remain open");
    wait_for_viewer(window, &cx, first_panel_detail_is_settled);

    let second = RunRef::new(
        test_source_id(),
        project_id,
        RunId::from_string("run-1-with-a-very-long-identifier-that-requires-horizontal-scrolling"),
    );
    window
        .update(&mut cx, |viewer, _, cx| {
            viewer.toggle_run(second.clone(), cx);
            viewer.toggle_run(
                RunRef::new(test_source_id(), second.project_id.clone(), first_run_id),
                cx,
            );
        })
        .expect("viewer should remain open");
    wait_for_viewer(window, &cx, |viewer, cx| {
        viewer.active_visible_runs(cx) == [second.clone()]
    });
    cx.run_until_parked();

    let panel_id = MetricPanelId::from_string("metric-0");
    assert_eq!(
        window
            .read_with(&cx, |viewer, cx| viewer
                .workspace
                .read(cx)
                .metric_row_counts(&panel_id))
            .expect("viewer should remain open"),
        Some((1, 0)),
    );
}

#[gpui::test]
fn replacing_a_source_reads_identically_named_curves_from_the_new_store(cx: &mut TestAppContext) {
    let (first, project, run) = fixture_with_extent(10);
    let (second, _, _) = fixture_with_extent(20);
    cx.executor().allow_parking();
    let (window, mut cx) = open_viewer_with_configured_source(cx, first.path().to_owned());
    let document = saved_workbench(test_source_id().alias().clone(), project, vec![run], "loss");
    window
        .update(&mut cx, |viewer, _, cx| {
            viewer.restore_toml_workbench(document, cx)
        })
        .unwrap();
    let shows = |end: i64| {
        move |viewer: &ViewerApp, cx: &App| {
            let session = viewer.session_snapshot(cx);
            let panel = &session.views.active().panels[0];
            panel
                .overview
                .as_ref()
                .and_then(|s| s.real_range)
                .map(|r| r.end())
                == Some(end)
                && panel
                    .inspector
                    .as_ref()
                    .and_then(|s| s.runs.first())
                    .and_then(|r| r.summary.as_ref())
                    .map(|s| s.last_step.value())
                    == Some(end)
        }
    };
    wait_for_viewer(window, &cx, shows(10));
    let replacement = configured_source("test-source", second.path());
    window
        .update(&mut cx, |viewer, _, cx| {
            let runs = viewer.active_visible_runs(cx);
            viewer.session.update(cx, |session, cx| {
                session.replace_sources(vec![replacement], &runs, cx);
                let panel = &session.views.active().panels[0];
                assert!(panel.overview.is_none() && panel.inspector.is_none());
                assert!(panel.overview_coverage.is_empty());
            });
        })
        .unwrap();
    wait_for_viewer(window, &cx, shows(20));
}

#[gpui::test]
fn shared_timeline_unions_extents_from_multiple_sources(cx: &mut TestAppContext) {
    let (first, first_project, first_run) = fixture_with_extent(10);
    let (second, second_project, second_run) = fixture_with_extent(20);
    cx.executor().allow_parking();
    let (window, mut cx) = open_viewer_with_configured_source(cx, first.path().to_path_buf());
    wait_for_viewer(window, &cx, source_catalog_loaded);
    window
        .update(&mut cx, |viewer, _, cx| {
            viewer.open_configured_sources(
                vec![configured_source("second-source", second.path())],
                cx,
            );
        })
        .expect("viewer should remain open");
    wait_for_viewer(window, &cx, |viewer, cx| {
        viewer.session_snapshot(cx).sources.iter().len() == 2
            && viewer.session_snapshot(cx).sources.iter().all(|source| {
                source.status == SourceStatus::Ready && !source.catalog.projects.is_empty()
            })
    });

    for (source_id, project_id, run_id) in [
        (test_source_id(), first_project, first_run),
        (source_id("second-source"), second_project, second_run),
    ] {
        window
            .update(&mut cx, |viewer, _, cx| {
                viewer.activate_tree_project(source_id.clone(), project_id.clone(), cx);
            })
            .expect("viewer should remain open");
        wait_for_viewer(window, &cx, |viewer, cx| {
            viewer
                .session_snapshot(cx)
                .sources
                .iter()
                .find(|source| source.source_id == source_id)
                .is_some_and(|source| source.catalog.runs.iter().any(|run| run.run_id == run_id))
        });
        window
            .update(&mut cx, |viewer, _, cx| {
                viewer.toggle_tree_run(
                    RunRef::new(source_id.clone(), project_id.clone(), run_id.clone()),
                    cx,
                );
            })
            .expect("viewer should remain open");
    }
    wait_for_viewer(window, &cx, |viewer, cx| {
        viewer.available_metric_keys(cx).len() == 1
    });
    window
        .update(&mut cx, |viewer, _, cx| {
            viewer.select_metric(MetricKey::from_string("loss"), cx);
        })
        .expect("viewer should remain open");
    wait_for_viewer(window, &cx, |viewer, cx| {
        viewer
            .session_snapshot(cx)
            .views
            .active()
            .panels
            .first()
            .and_then(|panel| panel.overview.as_deref())
            .is_some_and(|snapshot| snapshot.series.len() == 2)
    });

    assert_eq!(
        window
            .read_with(&cx, |viewer, cx| {
                viewer
                    .active_navigation(cx)
                    .brush()
                    .map(|brush| brush.home().end())
            })
            .expect("viewer should remain open"),
        Some(20.)
    );
}

#[gpui::test]
fn metrics_appended_after_initial_layout_all_receive_preview(cx: &mut TestAppContext) {
    let (root, project_id, run_id) = fixture_with_complete_runs(2, 1);
    cx.executor().allow_parking();
    let (window, mut cx) = open_viewer_with_configured_source(cx, root.path().to_path_buf());
    wait_for_viewer(window, &cx, source_catalog_loaded);
    select_fixture_run(window, &mut cx, project_id, run_id, 2);

    window
        .update(&mut cx, |viewer, _, cx| {
            viewer.select_metric(MetricKey::from_string("metric-0"), cx);
        })
        .expect("viewer should remain open");
    wait_for_viewer(window, &cx, first_panel_detail_is_settled);

    window
        .update(&mut cx, |viewer, _, cx| {
            viewer.select_metric(MetricKey::from_string("metric-1"), cx);
        })
        .expect("viewer should remain open");
    cx.run_until_parked();
    window
        .read_with(&cx, |viewer, cx| {
            assert!(
                viewer
                    .workspace
                    .read(cx)
                    .track_viewport
                    .visible
                    .contains(&1)
            );
        })
        .expect("viewer should remain open");
    wait_for_viewer(window, &cx, |viewer, cx| {
        viewer.session_snapshot(cx).views.active().panels.len() == 2
            && viewer
                .session_snapshot(cx)
                .views
                .active()
                .panels
                .iter()
                .all(|panel| {
                    panel
                        .overview
                        .as_ref()
                        .is_some_and(|snapshot| snapshot.series.len() == 1)
                        && !panel.is_pending(ReadKind::Overview)
                })
            && viewer.workspace.read(cx).track_charts.len() == 2
    });
}

#[gpui::test]
fn metric_picker_lists_only_metrics_not_already_in_the_view(cx: &mut TestAppContext) {
    let (root, project_id, run_id) = fixture(20);
    cx.executor().allow_parking();
    let (window, mut cx) = open_viewer_with_configured_source(cx, root.path().to_path_buf());
    wait_for_viewer(window, &cx, source_catalog_loaded);
    select_fixture_run(window, &mut cx, project_id, run_id, 20);
    window
        .update(&mut cx, |viewer, _, cx| {
            viewer.select_metric(MetricKey::from_string("metric-0"), cx);
        })
        .expect("viewer should remain open");
    let add = cx
        .debug_bounds("add-metric")
        .expect("Add Metric control should render beside the brush");
    cx.simulate_click(add.center(), Modifiers::default());
    let metric_picker = cx
        .debug_bounds("metric-picker")
        .expect("Metric picker should open below the Brush row");
    let candidates = cx
        .debug_bounds("metric-candidates")
        .expect("Metric candidates should use their own scroll region");
    let late_before = cx
        .debug_bounds("metric-candidate:metric-19")
        .expect("late Metric candidate should be laid out");
    assert_eq!(late_before.size.height, px(24.));
    assert!(late_before.origin.y >= candidates.bottom());
    cx.simulate_event(ScrollWheelEvent {
        position: candidates.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-1_000.))),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
    });
    let late_after = cx
        .debug_bounds("metric-candidate:metric-19")
        .expect("late Metric candidate should remain laid out");
    assert!(late_after.origin.y < candidates.bottom());
    let axis = cx
        .debug_bounds("axis-picker")
        .expect("Axis picker should render beside Add Metric");
    let controls = cx
        .debug_bounds("brush-controls")
        .expect("Brush controls should own the fixed Metric label cell");
    let brush_row = cx
        .debug_bounds("brush-row")
        .expect("Brush row should render");
    assert_eq!(metric_picker.size.width, px(180.));
    assert_eq!(metric_picker.top(), brush_row.bottom() + px(4.));
    assert_eq!(metric_picker.left(), add.left());
    assert_eq!(axis.origin.x, controls.origin.x + px(4.));
    assert_eq!(add.right(), controls.right() - px(5.));
    cx.simulate_click(axis.center(), Modifiers::default());
    let axis_menu = cx
        .debug_bounds("axis-menu")
        .expect("Axis menu should open below the Brush row");
    assert_eq!(axis_menu.size.width, px(160.));
    assert_eq!(axis_menu.top(), brush_row.bottom() + px(4.));
    assert_eq!(axis_menu.left(), axis.left());
    window
        .read_with(&cx, |viewer, cx| {
            let workspace = viewer.workspace.read(cx);
            assert!(workspace.axis_picker_open);
            assert!(!workspace.metric_picker_open);
        })
        .expect("viewer should remain open");
    cx.simulate_click(add.center(), Modifiers::default());
    window
        .read_with(&cx, |viewer, cx| {
            let workspace = viewer.workspace.read(cx);
            assert!(!workspace.axis_picker_open);
            assert!(workspace.metric_picker_open);
        })
        .expect("viewer should remain open");
    assert!(cx.debug_bounds("metric-candidate:metric-0").is_none());
    let filter = cx
        .debug_bounds("metric-filter")
        .expect("Metric picker should expose search");
    cx.simulate_click(filter.center(), Modifiers::default());
    cx.simulate_keystrokes("2");
    assert_eq!(
        window
            .read_with(&cx, |viewer, cx| {
                viewer
                    .workspace
                    .read(cx)
                    .metric_filter
                    .read(cx)
                    .text()
                    .to_owned()
            })
            .expect("viewer should remain open"),
        "2"
    );
    let candidate = cx
        .debug_bounds("metric-candidate:metric-2")
        .expect("matching unadded Metric should be offered");

    cx.simulate_click(candidate.center(), Modifiers::default());
    cx.run_until_parked();

    assert!(
        window
            .read_with(&cx, |viewer, cx| {
                !viewer.workspace.read(cx).metric_picker_open
                    && viewer
                        .session_snapshot(cx)
                        .views
                        .active()
                        .panels
                        .iter()
                        .any(|panel| panel.metric_key.as_str() == "metric-2")
            })
            .expect("viewer should remain open")
    );
}

#[gpui::test]
fn hover_and_locked_cursors_coexist_on_the_shared_ruler(cx: &mut TestAppContext) {
    let (root, project_id, run_id) = fixture_with_extent(100);
    cx.executor().allow_parking();
    let (window, mut cx) = open_viewer_with_configured_source(cx, root.path().to_path_buf());
    wait_for_viewer(window, &cx, source_catalog_loaded);
    select_fixture_run(window, &mut cx, project_id, run_id, 1);
    window
        .update(&mut cx, |viewer, _, cx| {
            viewer.select_metric(MetricKey::from_string("loss"), cx);
        })
        .expect("viewer should remain open");
    wait_for_viewer(window, &cx, first_panel_detail_is_settled);
    let ruler = cx
        .debug_bounds("ruler-hit-area")
        .expect("shared ruler hit area should render");
    let first = point(ruler.origin.x + ruler.size.width * 0.25, ruler.center().y);
    cx.simulate_mouse_move(first, None, Modifiers::default());
    cx.simulate_mouse_down(first, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(first, MouseButton::Left, Modifiers::default());
    let locked = window
        .read_with(&cx, |viewer, cx| {
            viewer.interaction_snapshot(cx).locked_cursor
        })
        .expect("viewer should remain open")
        .expect("ruler click should lock a cursor");
    let second = point(ruler.origin.x + ruler.size.width * 0.75, ruler.center().y);
    cx.simulate_mouse_move(second, None, Modifiers::default());

    let capsule = cx
        .debug_bounds("ruler-hover-tooltip")
        .expect("hover coordinate capsule should render");
    assert!(f32::from(capsule.center().x - second.x).abs() < 40.);
    assert_eq!(capsule.size.height, px(18.));
    assert!(cx.debug_bounds("track-hover-callout").is_some());
    let track_scroll = cx
        .debug_bounds("metric-track-scroll")
        .expect("Metric track viewport should render");
    let track = cx
        .debug_bounds("metric-track:loss")
        .expect("Metric track should render");
    let cursor_overlay = cx
        .debug_bounds("metric-cursor-overlay")
        .expect("Shared Metric cursor overlay should render");
    assert_eq!(cursor_overlay.origin.x, track.origin.x);
    assert_eq!(cursor_overlay.origin.y, track_scroll.origin.y);
    assert_eq!(cursor_overlay.bottom(), track_scroll.bottom());
    window
        .read_with(&cx, |viewer, cx| {
            let interaction = viewer.interaction_snapshot(cx);
            assert_eq!(interaction.locked_cursor, Some(locked));
            assert!(interaction.ruler_hover.is_some_and(|hover| hover != locked));
        })
        .expect("viewer should remain open");

    cx.dispatch_action(ClearLockedCursor);

    window
        .read_with(&cx, |viewer, cx| {
            let interaction = viewer.interaction_snapshot(cx);
            assert!(interaction.locked_cursor.is_none());
            assert!(interaction.ruler_hover.is_some());
        })
        .expect("viewer should remain open");

    window
        .update(&mut cx, |viewer, _, cx| {
            let emphasized_run = viewer.active_visible_runs(cx).into_iter().next();
            viewer.interaction.update(cx, |interaction, _| {
                interaction.set_locked_cursor(Some(locked));
                interaction.set_ruler_hover(None);
                interaction.set_emphasized_run(emphasized_run)
            });
            viewer.workspace.update(cx, |workspace, _| {
                workspace.track_hovers.clear();
            });
            cx.notify();
        })
        .expect("viewer should remain open");
    cx.run_until_parked();
    let callout = cx
        .debug_bounds("track-hover-callout")
        .expect("Sidebar hover should show one locked-cursor tooltip");
    let track = cx
        .debug_bounds("metric-track:loss")
        .expect("Metric track should render");
    assert!(callout.size.height < track.size.height);
    assert!(callout.size.width < px(160.));
    assert!(cx.debug_bounds("track-tooltip-color").is_some());
    assert!(cx.debug_bounds("track-tooltip-label").is_some());
}

#[gpui::test]
fn switching_axis_clears_transient_cursor_coordinates(cx: &mut TestAppContext) {
    let (root, project_id, run_id) = fixture_with_extent(100);
    cx.executor().allow_parking();
    let (window, mut cx) = open_viewer_with_configured_source(cx, root.path().to_path_buf());
    wait_for_viewer(window, &cx, source_catalog_loaded);
    select_fixture_run(window, &mut cx, project_id, run_id, 1);
    window
        .update(&mut cx, |viewer, _, cx| {
            viewer.select_metric(MetricKey::from_string("loss"), cx);
        })
        .expect("viewer should remain open");
    wait_for_viewer(window, &cx, first_panel_detail_is_settled);
    window
        .update(&mut cx, |viewer, _, cx| {
            let panel_id = MetricPanelId::from_string("loss");
            let hover = viewer
                .workspace
                .read(cx)
                .track_charts
                .get(&panel_id)
                .and_then(|chart| chart.read(cx).points_at_axis(25.).into_iter().next())
                .expect("detail chart should provide a stored hover point");
            viewer.workspace.update(cx, |workspace, _| {
                workspace.track_hovers.insert(panel_id.clone(), hover);
            });
            viewer
                .interaction
                .update(cx, |interaction, interaction_cx| {
                    interaction.set_ruler_hover(Some(25.));
                    interaction.set_track_pointer_hover(Some((panel_id, 25.)));
                    interaction.set_locked_cursor(Some(25.));
                    interaction_cx.notify();
                });
            viewer.dispatch_workbench_command(
                WorkbenchCommand::SelectAxis(AlignmentAxis::ElapsedTime),
                cx,
            );
        })
        .expect("viewer should remain open");

    wait_for_viewer(window, &cx, |viewer, cx| {
        let interaction = viewer.interaction_snapshot(cx);
        viewer.active_navigation(cx).axis() == AlignmentAxis::ElapsedTime
            && interaction.ruler_hover.is_none()
            && interaction.track_pointer_hover.is_none()
            && interaction.locked_cursor.is_none()
            && viewer.workspace.read(cx).track_hovers.is_empty()
    });
}

#[gpui::test]
fn hover_frames_reuse_static_metric_chart_preparation(cx: &mut TestAppContext) {
    let (root, project_id, first_run_id) = fixture_with_complete_runs(3, 2);
    cx.executor().allow_parking();
    let (window, mut cx) = open_viewer_with_configured_source(cx, root.path().to_path_buf());
    wait_for_viewer(window, &cx, source_catalog_loaded);
    select_fixture_run(window, &mut cx, project_id.clone(), first_run_id, 3);
    window
        .update(&mut cx, |viewer, _, cx| {
            let source_id = first_source_id(viewer, cx);
            viewer.toggle_run(
                RunRef::new(
                    source_id,
                    project_id,
                    RunId::from_string(
                        "run-1-with-a-very-long-identifier-that-requires-horizontal-scrolling",
                    ),
                ),
                cx,
            );
            for index in 0..3 {
                viewer.select_metric(MetricKey::from_string(format!("metric-{index}")), cx);
            }
        })
        .expect("viewer should remain open");
    wait_for_viewer(window, &cx, |viewer, cx| {
        viewer.workspace.read(cx).track_charts.len() == 3
            && viewer
                .session_snapshot(cx)
                .views
                .active()
                .panels
                .iter()
                .all(|panel| {
                    panel.overview.as_ref().is_some_and(|snapshot| {
                        snapshot.series.len() == 2 && !panel.is_pending(ReadKind::Overview)
                    })
                })
    });
    window
        .update(&mut cx, |viewer, _, cx| {
            viewer.show_metric_inspector(&MetricPanelId::from_string("metric-0"), cx);
        })
        .expect("viewer should remain open");
    wait_for_viewer(window, &cx, |viewer, cx| {
        viewer.session_snapshot(cx).views.active().panels[0]
            .inspector
            .is_some()
    });
    cx.run_until_parked();
    let preparation_counts = |viewer: &ViewerApp, cx: &App| {
        viewer
            .workspace
            .read(cx)
            .track_charts
            .iter()
            .map(|(panel_id, chart)| (panel_id.as_str().to_owned(), chart.read(cx).prepare_count()))
            .collect::<BTreeMap<_, _>>()
    };
    let query_state = window
        .read_with(&cx, |viewer, cx| {
            (
                viewer.session.read(cx).next_generation,
                viewer.active_navigation(cx).selected_viewport(),
            )
        })
        .expect("viewer should remain open");
    let project = cx
        .debug_bounds("project-tree-row-0-0")
        .expect("Project row should render");
    cx.simulate_mouse_move(project.center(), None, Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("project-information-project").is_some());
    cx.simulate_click(project.center(), Modifiers::default());
    let run = cx
        .debug_bounds("project-tree-run-0-0-0")
        .expect("expanded Project should render Runs");
    cx.simulate_mouse_move(run.center(), None, Modifiers::default());
    cx.run_until_parked();
    assert!(
        window
            .read_with(&cx, |viewer, cx| {
                viewer.interaction_snapshot(cx).emphasized_run.is_some()
            })
            .expect("viewer should remain open")
    );
    let ruler = cx
        .debug_bounds("ruler-hit-area")
        .expect("shared ruler should render");
    cx.simulate_mouse_move(ruler.center(), None, Modifiers::default());
    cx.run_until_parked();
    let before_ruler_hover = window
        .read_with(&cx, |viewer, cx| preparation_counts(viewer, cx))
        .expect("viewer should remain open");
    for index in 1..10 {
        let position = point(
            ruler.origin.x + ruler.size.width * (index as f32 / 10.),
            ruler.center().y,
        );
        cx.simulate_mouse_move(position, None, Modifiers::default());
    }
    let tooltip = cx
        .debug_bounds("track-hover-callout")
        .expect("Ruler hover should render one value per Metric");
    assert_eq!(tooltip.size.height, px(22.));
    let after = window
        .read_with(&cx, |viewer, cx| preparation_counts(viewer, cx))
        .expect("viewer should remain open");

    let refreshed = after
        .iter()
        .filter(|(panel_id, count)| {
            let before = before_ruler_hover
                .get(*panel_id)
                .expect("prepared panel should remain present");
            assert!(**count == *before || **count == before + 1);
            **count > *before
        })
        .count();
    assert!(refreshed <= 1);
    window
        .read_with(&cx, |viewer, cx| {
            assert!(viewer.project_sidebar.read(cx).hovered_project.is_none());
            assert!(viewer.interaction_snapshot(cx).emphasized_run.is_none());
            assert_eq!(viewer.session.read(cx).next_generation, query_state.0);
            assert_eq!(
                viewer.active_navigation(cx).selected_viewport(),
                query_state.1
            );
        })
        .expect("viewer should remain open");
}

#[gpui::test]
fn chart_pointer_drives_the_shared_hover_cursor_without_a_curve_hit(cx: &mut TestAppContext) {
    let (root, project_id, run_id) = fixture_with_extent(100);
    cx.executor().allow_parking();
    let (window, mut cx) = open_viewer_with_configured_source(cx, root.path().to_path_buf());
    wait_for_viewer(window, &cx, source_catalog_loaded);
    select_fixture_run(window, &mut cx, project_id, run_id, 1);
    window
        .update(&mut cx, |viewer, _, cx| {
            viewer.select_metric(MetricKey::from_string("loss"), cx);
        })
        .expect("viewer should remain open");
    cx.run_until_parked();
    window
        .update(&mut cx, |viewer, _, cx| {
            viewer.session.update(cx, |session, session_cx| {
                session.views.active_mut().panels[0].row_height = 180.;
                session.publish_snapshot();
                session_cx.notify();
            });
            cx.notify();
        })
        .expect("viewer should remain open");
    wait_for_viewer(window, &cx, first_panel_detail_is_settled);
    let canvas = cx
        .debug_bounds("metric-canvas:loss")
        .expect("Metric chart should render");
    let pointer = point(
        canvas.origin.x + canvas.size.width * 0.25,
        canvas.bottom() - px(2.),
    );

    cx.simulate_mouse_move(pointer, None, Modifiers::default());

    assert!(cx.debug_bounds("ruler-hover-tooltip").is_some());
    window
        .read_with(&cx, |viewer, cx| {
            let interaction = viewer.interaction_snapshot(cx);
            assert!(interaction.ruler_hover.is_none());
            assert!(
                !viewer
                    .workspace
                    .read(cx)
                    .track_hovers
                    .contains_key(&MetricPanelId::from_string("loss"))
            );
            assert!(
                interaction.track_pointer_hover.as_ref().is_some_and(
                    |(panel_id, axis)| panel_id.as_str() == "loss" && axis.is_finite()
                )
            );
        })
        .expect("viewer should remain open");
}

#[gpui::test]
fn zooming_keeps_overview_frames_when_detail_is_unnecessary(cx: &mut TestAppContext) {
    let (root, project_id, run_id) = fixture_with_complete_runs(3, 1);
    cx.executor().allow_parking();
    let (window, mut cx) = open_viewer_with_configured_source(cx, root.path().to_path_buf());
    wait_for_viewer(window, &cx, source_catalog_loaded);
    select_fixture_run(window, &mut cx, project_id, run_id, 3);
    window
        .update(&mut cx, |viewer, _, cx| {
            viewer.select_metric(MetricKey::from_string("metric-0"), cx);
            viewer.select_metric(MetricKey::from_string("metric-1"), cx);
            viewer.select_metric(MetricKey::from_string("metric-2"), cx);
        })
        .expect("viewer should remain open");
    wait_for_viewer(window, &cx, |viewer, cx| {
        viewer.session_snapshot(cx).views.active().panels.len() == 3
            && viewer
                .session_snapshot(cx)
                .views
                .active()
                .panels
                .iter()
                .all(|panel| panel.overview.is_some() && !panel.is_pending(ReadKind::Overview))
            && viewer.workspace.read(cx).track_charts.len() == 3
    });
    window
        .update(&mut cx, |viewer, _, cx| {
            zoom_session_navigation(viewer, 2., cx);
            viewer.request_panel_curves(cx);
            cx.notify();
        })
        .expect("viewer should remain open");
    wait_for_viewer(window, &cx, |viewer, cx| {
        viewer
            .session_snapshot(cx)
            .views
            .active()
            .panels
            .iter()
            .all(|panel| panel.overview.is_some() && !panel.is_pending(ReadKind::Overview))
    });
    let narrow = window
        .read_with(&cx, |viewer, cx| {
            viewer
                .active_navigation(cx)
                .brush()
                .expect("brush should exist")
                .selected()
        })
        .expect("viewer should remain open");
    let zoom_metric = window
        .read_with(&cx, |viewer, cx| {
            let panel_id = viewer
                .workspace
                .read(cx)
                .track_charts
                .keys()
                .next()
                .cloned()
                .expect("one visible Metric should be drawable");
            viewer
                .session_snapshot(cx)
                .views
                .active_panel(&panel_id)
                .expect("drawable panel should exist")
                .metric_key
                .as_str()
                .to_owned()
        })
        .expect("viewer should remain open");
    let canvas_selector = match zoom_metric.as_str() {
        "metric-0" => "metric-canvas:metric-0",
        "metric-1" => "metric-canvas:metric-1",
        "metric-2" => "metric-canvas:metric-2",
        metric => panic!("unexpected zoom Metric {metric}"),
    };
    let canvas = cx
        .debug_bounds(canvas_selector)
        .expect("Metric chart should render");
    cx.simulate_event(ScrollWheelEvent {
        position: canvas.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(1_000.))),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
    });
    cx.run_until_parked();

    let selected = window
        .read_with(&cx, |viewer, cx| {
            viewer
                .active_navigation(cx)
                .brush()
                .expect("brush should exist")
                .selected()
        })
        .expect("viewer should remain open");
    assert_ne!(selected, narrow);
    let (retained_details, preview_viewports) = window
        .read_with(&cx, |viewer, cx| {
            (
                viewer
                    .session_snapshot(cx)
                    .views
                    .active()
                    .panels
                    .iter()
                    .filter(|panel| panel.detail.is_some())
                    .count(),
                viewer
                    .workspace
                    .read(cx)
                    .track_charts
                    .values()
                    .map(|chart| chart.read(cx).viewport())
                    .collect::<Vec<_>>(),
            )
        })
        .expect("viewer should remain open");
    assert_eq!(retained_details, 0);
    assert!(
        preview_viewports
            .iter()
            .all(|viewport| viewport.x == selected)
    );

    window
        .update(&mut cx, |viewer, _, cx| {
            viewer.zoom_from_keyboard(1.25, cx);
        })
        .expect("viewer should remain open");
    cx.run_until_parked();

    let contracted = window
        .read_with(&cx, |viewer, cx| {
            viewer
                .active_navigation(cx)
                .brush()
                .expect("brush should exist")
                .selected()
        })
        .expect("viewer should remain open");
    assert!(contracted.span() < selected.span());
    let (retained_details, preview_viewports) = window
        .read_with(&cx, |viewer, cx| {
            (
                viewer
                    .session_snapshot(cx)
                    .views
                    .active()
                    .panels
                    .iter()
                    .filter(|panel| panel.detail.is_some())
                    .count(),
                viewer
                    .workspace
                    .read(cx)
                    .track_charts
                    .values()
                    .map(|chart| chart.read(cx).viewport())
                    .collect::<Vec<_>>(),
            )
        })
        .expect("viewer should remain open");
    assert_eq!(retained_details, 0);
    assert!(
        preview_viewports
            .iter()
            .all(|viewport| viewport.x == contracted)
    );

    cx.executor().advance_clock(Duration::from_millis(101));
    cx.run_until_parked();
    wait_for_viewer(window, &cx, |viewer, cx| {
        !viewer.workspace.read(cx).metric_repaint_pending
            && viewer
                .session_snapshot(cx)
                .views
                .active()
                .panels
                .iter()
                .all(|panel| {
                    panel.overview.is_some()
                        && panel.detail.is_none()
                        && !panel.is_pending(ReadKind::Detail)
                })
    });
}

#[gpui::test]
fn ruler_drag_pans_the_shared_viewport_within_home(cx: &mut TestAppContext) {
    let (root, project_id, run_id) = fixture_with_extent(100);
    cx.executor().allow_parking();
    let (window, mut cx) = open_viewer_with_configured_source(cx, root.path().to_path_buf());
    wait_for_viewer(window, &cx, source_catalog_loaded);
    select_fixture_run(window, &mut cx, project_id, run_id, 1);
    window
        .update(&mut cx, |viewer, _, cx| {
            viewer.select_metric(MetricKey::from_string("loss"), cx);
        })
        .expect("viewer should remain open");
    wait_for_viewer(window, &cx, |viewer, cx| {
        viewer.active_navigation(cx).brush().is_some()
    });
    window
        .update(&mut cx, |viewer, _, cx| {
            zoom_session_navigation(viewer, 2., cx);
        })
        .expect("viewer should remain open");
    wait_for_viewer(window, &cx, first_panel_detail_is_settled);
    let before = window
        .read_with(&cx, |viewer, cx| {
            viewer
                .active_navigation(cx)
                .brush()
                .map(|brush| brush.selected())
        })
        .expect("viewer should remain open")
        .expect("selected viewport should exist");
    let ruler = cx
        .debug_bounds("ruler-hit-area")
        .expect("shared ruler hit area should render");
    let start = ruler.center();
    let end = point(ruler.origin.x + ruler.size.width * 0.75, ruler.center().y);

    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());

    window
        .read_with(&cx, |viewer, cx| {
            let brush = viewer
                .active_navigation(cx)
                .brush()
                .expect("brush should remain available");
            assert_ne!(brush.selected(), before);
            assert!(
                (brush.selected().span() - before.span()).abs()
                    <= f64::EPSILON * before.span().abs().max(1.)
            );
            assert!(brush.selected().start() >= brush.home().start());
            assert!(brush.selected().end() <= brush.home().end());
            assert!(viewer.workspace.read(cx).drag.is_none());
        })
        .expect("viewer should remain open");
}

#[gpui::test]
fn ruler_scroll_pans_the_viewport_and_clamps_to_home(cx: &mut TestAppContext) {
    let (root, project_id, run_id) = fixture_with_extent(100);
    cx.executor().allow_parking();
    let (window, mut cx) = open_viewer_with_configured_source(cx, root.path().to_path_buf());
    wait_for_viewer(window, &cx, source_catalog_loaded);
    select_fixture_run(window, &mut cx, project_id, run_id, 1);
    window
        .update(&mut cx, |viewer, _, cx| {
            viewer.select_metric(MetricKey::from_string("loss"), cx);
        })
        .expect("viewer should remain open");
    wait_for_viewer(window, &cx, |viewer, cx| {
        viewer.active_navigation(cx).brush().is_some()
    });
    window
        .update(&mut cx, |viewer, _, cx| {
            zoom_session_navigation(viewer, 2., cx);
        })
        .expect("viewer should remain open");
    let before = window
        .read_with(&cx, |viewer, cx| {
            viewer
                .active_navigation(cx)
                .brush()
                .expect("brush")
                .selected()
        })
        .expect("viewer should remain open");
    let ruler = cx
        .debug_bounds("ruler-hit-area")
        .expect("shared ruler hit area should render");
    let track = cx
        .debug_bounds("metric-track:loss")
        .expect("Metric track should render");
    let position = point(ruler.origin.x + px(10.), ruler.center().y);
    assert!(position.x < track.origin.x);

    for delta in [-80., -10_000.] {
        cx.simulate_event(ScrollWheelEvent {
            position,
            delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
        });
    }

    window
        .read_with(&cx, |viewer, cx| {
            let brush = viewer
                .active_navigation(cx)
                .brush()
                .expect("brush should remain available");
            assert!(
                (brush.selected().span() - before.span()).abs()
                    <= f64::EPSILON * before.span().abs().max(1.)
            );
            assert!(brush.selected().start() > before.start());
            assert_eq!(brush.selected().end(), brush.home().end());
            assert!(viewer.workspace.read(cx).detail_refresh_pending);
        })
        .expect("viewer should remain open");
}

#[gpui::test]
fn modified_ruler_scroll_zooms_around_the_pointer(cx: &mut TestAppContext) {
    let (root, project_id, run_id) = fixture_with_extent(100);
    cx.executor().allow_parking();
    let (window, mut cx) = open_viewer_with_configured_source(cx, root.path().to_path_buf());
    wait_for_viewer(window, &cx, source_catalog_loaded);
    select_fixture_run(window, &mut cx, project_id, run_id, 1);
    window
        .update(&mut cx, |viewer, _, cx| {
            viewer.select_metric(MetricKey::from_string("loss"), cx);
        })
        .expect("viewer should remain open");
    wait_for_viewer(window, &cx, |viewer, cx| {
        viewer.active_navigation(cx).brush().is_some()
    });
    window
        .update(&mut cx, |viewer, _, cx| {
            zoom_session_navigation(viewer, 2., cx);
        })
        .expect("viewer should remain open");
    let before = window
        .read_with(&cx, |viewer, cx| {
            viewer
                .active_navigation(cx)
                .brush()
                .expect("brush")
                .selected()
        })
        .expect("viewer should remain open");
    let plot = cx
        .debug_bounds("overview-chart")
        .expect("Overview plot should render");
    let ruler = cx
        .debug_bounds("ruler-hit-area")
        .expect("Shared ruler hit area should render");
    let anchor_ratio = 0.25;
    let position = point(
        plot.origin.x + plot.size.width * anchor_ratio,
        ruler.center().y,
    );
    let anchor = before.start() + before.span() * f64::from(anchor_ratio);
    let modifiers = Modifiers {
        platform: true,
        ..Modifiers::default()
    };

    cx.simulate_event(ScrollWheelEvent {
        position,
        delta: ScrollDelta::Pixels(point(px(0.), px(-80.))),
        modifiers,
        touch_phase: TouchPhase::Moved,
    });

    window
        .read_with(&cx, |viewer, cx| {
            let selected = viewer
                .active_navigation(cx)
                .brush()
                .expect("brush")
                .selected();
            let anchored = selected.start() + selected.span() * f64::from(anchor_ratio);
            assert!(selected.span() < before.span());
            assert!((anchored - anchor).abs() < 1e-9);
            assert!(viewer.workspace.read(cx).detail_refresh_pending);
        })
        .expect("viewer should remain open");
}

#[gpui::test]
fn track_scheduler_queries_and_prepares_only_visible_metrics(cx: &mut TestAppContext) {
    let (root, project_id, run_id) = fixture(10);
    cx.executor().allow_parking();
    let (window, mut cx) = open_viewer_with_configured_source(cx, root.path().to_path_buf());
    cx.simulate_resize(size(px(600.), px(420.)));
    wait_for_viewer(window, &cx, source_catalog_loaded);
    select_fixture_run(window, &mut cx, project_id, run_id, 10);
    window
        .update(&mut cx, |viewer, _, cx| {
            for index in 0..10 {
                viewer.select_metric(MetricKey::from_string(format!("metric-{index}")), cx);
            }
        })
        .expect("viewer should remain open");
    wait_for_viewer(window, &cx, |viewer, cx| {
        let workspace = viewer.workspace.read(cx);
        let schedule = &workspace.track_viewport;
        !schedule.visible.is_empty()
    });
    wait_for_viewer(window, &cx, |viewer, cx| {
        let session = viewer.session_snapshot(cx);
        let view = session.views.active();
        view.panels.len() == 10
            && view
                .selected_panel_id
                .as_ref()
                .and_then(|panel_id| session.views.active_panel(panel_id))
                .is_some_and(|panel| panel.overview.is_some())
            && view.panels.iter().any(|panel| panel.overview.is_some())
    });
    wait_for_viewer(window, &cx, |viewer, cx| {
        let workspace = viewer.workspace.read(cx);
        let schedule = &workspace.track_viewport;
        let view = viewer.session_snapshot(cx);
        let view = view.views.active();
        let retained = view
            .panels
            .iter()
            .filter(|panel| panel.overview.is_some())
            .count();
        let selected_outside_prefetch = view
            .selected_panel_id
            .as_ref()
            .and_then(|selected| {
                view.panels
                    .iter()
                    .position(|panel| &panel.panel_id == selected)
            })
            .is_some_and(|index| !schedule.overview.contains(&index));
        view.panels[schedule.overview.clone()]
            .iter()
            .all(|panel| panel.overview.is_some())
            && retained == schedule.overview.len() + usize::from(selected_outside_prefetch)
            && workspace.track_charts.len() == schedule.visible.len()
    });

    let (visible, detail_count, chart_count) = window
        .read_with(&cx, |viewer, cx| {
            let workspace = viewer.workspace.read(cx);
            let schedule = workspace.track_viewport.clone();
            (
                schedule.visible,
                viewer
                    .session_snapshot(cx)
                    .views
                    .active()
                    .panels
                    .iter()
                    .filter(|panel| panel.detail.is_some())
                    .count(),
                workspace.track_charts.len(),
            )
        })
        .expect("viewer should remain open");
    assert!(detail_count <= visible.len());
    assert_eq!(chart_count, visible.len());

    window
        .update(&mut cx, |viewer, _, cx| {
            viewer
                .workspace
                .read(cx)
                .metric_scroll
                .scroll_to_reveal_item(9);
            cx.notify();
        })
        .expect("viewer should remain open");
    wait_for_viewer(window, &cx, |viewer, cx| {
        let workspace = viewer.workspace.read(cx);
        let schedule = &workspace.track_viewport;
        let view = viewer.session_snapshot(cx);
        let view = view.views.active();
        schedule.visible.contains(&9)
            && view
                .panels
                .last()
                .is_some_and(|panel| panel.overview.is_some())
            && view
                .panels
                .iter()
                .filter(|panel| panel.overview.is_some())
                .count()
                <= schedule.overview.len() + 1
            && workspace.track_charts.len() == schedule.visible.len()
    });
    assert!(cx.debug_bounds("metric-track:metric-9").is_some());

    window
        .update(&mut cx, |viewer, _, cx| {
            zoom_session_navigation(viewer, 1.25, cx);
            viewer.workspace.update(cx, |workspace, cx| {
                workspace.schedule_detail_refresh(cx);
            });
        })
        .expect("viewer should remain open");
    cx.executor().advance_clock(Duration::from_millis(101));
    cx.run_until_parked();
    wait_for_viewer(window, &cx, |viewer, cx| {
        let workspace = viewer.workspace.read(cx);
        let schedule = &workspace.track_viewport;
        viewer.session_snapshot(cx).views.active().panels[schedule.visible.clone()]
            .iter()
            .all(|panel| panel.overview.is_some())
            && workspace.track_charts.len() == schedule.visible.len()
    });
}

#[gpui::test]
fn zoom_debounce_skips_detail_when_overview_density_is_sufficient(cx: &mut TestAppContext) {
    let (root, project_id, run_id) = fixture_with_extent(100);
    cx.executor().allow_parking();
    let (window, mut cx) = open_viewer_with_configured_source(cx, root.path().to_path_buf());
    wait_for_viewer(window, &cx, source_catalog_loaded);
    select_fixture_run(window, &mut cx, project_id, run_id, 1);
    window
        .update(&mut cx, |viewer, _, cx| {
            viewer.select_metric(MetricKey::from_string("loss"), cx);
        })
        .expect("viewer should remain open");
    wait_for_viewer(window, &cx, first_panel_detail_is_settled);
    let (before_generation, before_revision, before_viewport) = window
        .read_with(&cx, |viewer, cx| {
            let panel = viewer
                .session_snapshot(cx)
                .views
                .active()
                .panels
                .first()
                .cloned()
                .expect("metric panel should exist");
            (
                viewer.session.read(cx).next_generation,
                panel.overview_revision,
                viewer.active_navigation(cx).selected_viewport(),
            )
        })
        .expect("viewer should remain open");
    window
        .update(&mut cx, |viewer, _, cx| {
            zoom_session_navigation(viewer, 1.25, cx);
            viewer.workspace.update(cx, |workspace, cx| {
                workspace.schedule_detail_refresh(cx);
            });
            zoom_session_navigation(viewer, 1.25, cx);
            viewer.workspace.update(cx, |workspace, cx| {
                workspace.schedule_detail_refresh(cx);
            });
            assert!(
                viewer
                    .session_snapshot(cx)
                    .views
                    .active()
                    .panels
                    .first()
                    .is_some_and(|panel| !panel.is_pending(ReadKind::Detail))
            );
        })
        .expect("viewer should remain open");
    let final_viewport = window
        .read_with(&cx, |viewer, cx| {
            viewer.active_navigation(cx).selected_viewport()
        })
        .expect("viewer should remain open");
    let final_selected = window
        .read_with(&cx, |viewer, cx| {
            viewer
                .active_navigation(cx)
                .brush()
                .expect("timeline brush should exist")
                .selected()
        })
        .expect("viewer should remain open");
    assert_ne!(final_viewport, before_viewport);

    cx.executor().advance_clock(Duration::from_millis(101));
    cx.run_until_parked();
    let after = window
        .read_with(&cx, |viewer, cx| {
            let panel = viewer
                .session_snapshot(cx)
                .views
                .active()
                .panels
                .first()
                .cloned()
                .expect("metric panel should exist");
            (
                viewer.session.read(cx).next_generation,
                panel.overview_revision,
                panel.detail.is_none(),
                viewer
                    .workspace
                    .read(cx)
                    .track_charts
                    .values()
                    .all(|chart| chart.read(cx).viewport().x == final_selected),
            )
        })
        .expect("viewer should remain open");
    assert_eq!(after, (before_generation, before_revision, true, true));
}

#[gpui::test]
fn keyboard_zoom_reprojects_overview_without_unnecessary_detail(cx: &mut TestAppContext) {
    let (root, project_id, run_id) = fixture_with_extent(100);
    cx.executor().allow_parking();
    let (window, mut cx) = open_viewer_with_configured_source(cx, root.path().to_path_buf());
    wait_for_viewer(window, &cx, source_catalog_loaded);
    select_fixture_run(window, &mut cx, project_id, run_id, 1);
    window
        .update(&mut cx, |viewer, _, cx| {
            viewer.select_metric(MetricKey::from_string("loss"), cx);
        })
        .expect("viewer should remain open");
    wait_for_viewer(window, &cx, first_panel_detail_is_settled);
    let (before_generation, before_revision, before_viewport, before_span) = window
        .read_with(&cx, |viewer, cx| {
            let panel = viewer
                .session_snapshot(cx)
                .views
                .active()
                .panels
                .first()
                .cloned()
                .expect("metric panel should exist");
            (
                viewer.session.read(cx).next_generation,
                panel.overview_revision,
                viewer.active_navigation(cx).selected_viewport(),
                viewer
                    .active_navigation(cx)
                    .brush()
                    .expect("timeline brush should exist")
                    .selected()
                    .span(),
            )
        })
        .expect("viewer should remain open");

    cx.dispatch_action(ZoomIn);
    cx.dispatch_action(ZoomIn);
    let immediate = window
        .read_with(&cx, |viewer, cx| {
            let panel = viewer
                .session_snapshot(cx)
                .views
                .active()
                .panels
                .first()
                .cloned()
                .expect("metric panel should exist");
            (
                viewer.session.read(cx).next_generation,
                panel.detail.is_some(),
                panel.detail_generation,
                panel.detail_revision,
                panel.detail_request,
                viewer
                    .active_navigation(cx)
                    .brush()
                    .expect("timeline brush should exist")
                    .selected()
                    .span(),
            )
        })
        .expect("viewer should remain open");
    assert_eq!(immediate.0, before_generation);
    assert!(!immediate.1);
    assert!(immediate.2.is_none(), "immediate state: {immediate:?}");
    assert_eq!(immediate.3, 0);
    assert!(immediate.4.is_none());
    assert!(immediate.5 < before_span);
    let final_viewport = window
        .read_with(&cx, |viewer, cx| {
            viewer.active_navigation(cx).selected_viewport()
        })
        .expect("viewer should remain open");
    let final_selected = window
        .read_with(&cx, |viewer, cx| {
            viewer
                .active_navigation(cx)
                .brush()
                .expect("timeline brush should exist")
                .selected()
        })
        .expect("viewer should remain open");
    assert_ne!(final_viewport, before_viewport);

    cx.executor().advance_clock(Duration::from_millis(101));
    cx.run_until_parked();
    let after = window
        .read_with(&cx, |viewer, cx| {
            let panel = viewer
                .session_snapshot(cx)
                .views
                .active()
                .panels
                .first()
                .cloned()
                .expect("metric panel should exist");
            (
                viewer.session.read(cx).next_generation,
                panel.overview_revision,
                panel.detail.is_none(),
                viewer
                    .workspace
                    .read(cx)
                    .track_charts
                    .values()
                    .all(|chart| chart.read(cx).viewport().x == final_selected),
            )
        })
        .expect("viewer should remain open");
    assert_eq!(after, (before_generation, before_revision, true, true));
}
