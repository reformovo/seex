use seex::AlignmentAxis;
use seex::{EvidenceCompleteness, Run, RunStatus};
use seex_plot::{AxisRange, DataPoint, Series, SeriesId};

use crate::data::query::CurveSeriesSnapshot;
use crate::domain::SourceAlias;
use crate::workbench::panel_reads::PanelReadTag;
use crate::workbench::toml_document::{
    SavedAnalysisView, SavedLayout, SavedProjectRef, SavedRunRef, TomlWorkbenchDocument,
};

use super::*;

fn populated_curve_snapshot(run_ref: RunRef, viewport: seex::AlignmentViewport) -> CurveSnapshot {
    let timestamp = "2026-01-01T00:00:00Z"
        .parse()
        .expect("timestamp should parse");
    let series = Series::new(
        SeriesId::new(run_ref.cache_key()).expect("series id should be valid"),
        vec![DataPoint::new(1., 1.), DataPoint::new(2., 2.)],
    )
    .expect("series should be valid");
    CurveSnapshot {
        viewport,
        real_range: Some(viewport),
        series: vec![CurveSeriesSnapshot {
            run: Run {
                run_id: run_ref.run_id.clone(),
                project_id: run_ref.project_id.clone(),
                name: "run".to_owned(),
                status: RunStatus::Finished,
                created_at: timestamp,
                started_at: timestamp,
                finished_at: Some(timestamp),
            },
            run_ref,
            completeness: EvidenceCompleteness::Complete,
            reasons: Vec::new(),
            source_row_count: 2,
            returned_point_count: 2,
            chart_series: Some(series),
        }],
    }
}

fn panel_completion(
    panel_id: &MetricPanelId,
    generation: Generation,
    requested_runs: Vec<RunRef>,
    curves: Option<CurveSnapshot>,
    source_errors: Vec<SourceReadFailure>,
) -> PanelReadSnapshot {
    PanelReadSnapshot {
        tag: PanelReadTag {
            view_id: AnalysisViewId::from_string("view-1"),
            panel_id: panel_id.clone(),
            generation,
        },
        requested_runs,
        curves,
        inspector: None,
        source_errors,
    }
}

#[test]
fn closing_the_last_view_creates_a_new_empty_view() {
    let mut views = AnalysisViews::default();
    let original = views.active().view_id.clone();

    assert!(views.close(&original));
    assert_eq!(views.views().len(), 1);
    assert_ne!(views.active().view_id, original);
    assert!(views.active().runs.is_empty());
}

#[test]
fn reselecting_a_metric_focuses_its_existing_panel_without_reordering() {
    let mut views = AnalysisViews::default();
    let loss = views.select_active_metric(MetricKey::from_string("loss"));
    views.select_active_metric(MetricKey::from_string("accuracy"));
    assert_eq!(
        views.select_active_metric(MetricKey::from_string("loss")),
        loss
    );
    assert_eq!(views.active().panels.len(), 2);
    assert_eq!(views.active().selected_panel_id, Some(loss));
    assert_eq!(views.active().panels[0].metric_key.as_str(), "loss");
    assert_eq!(views.active().panels[1].metric_key.as_str(), "accuracy");
}

#[test]
fn run_limit_allows_removal_and_is_independent_per_view() {
    let mut views = AnalysisViews::default();
    let run = |index: usize| {
        RunRef::new(
            DataSourceId::new("source").expect("test alias should be valid"),
            ProjectId::from_string("project"),
            RunId::from_string(format!("run-{index}")),
        )
    };
    for index in 0..crate::domain::MAX_SELECTED_RUNS {
        assert!(
            views
                .toggle_active_run(run(index), true)
                .expect("selecting up to the visible Run limit should succeed")
        );
    }
    assert_eq!(
        views.toggle_active_run(run(crate::domain::MAX_SELECTED_RUNS), false),
        Err(SelectionError::RunLimit)
    );
    assert!(
        !views
            .toggle_active_run(run(0), false)
            .expect("removing a Run must remain possible while full")
    );

    views.create_empty();
    assert!(views.active().runs.is_empty());
    assert!(
        views
            .toggle_active_run(run(crate::domain::MAX_SELECTED_RUNS), true)
            .expect("a new View should have independent capacity")
    );
}

#[test]
fn archived_runs_do_not_consume_selection_capacity() {
    let mut views = AnalysisViews::default();
    let run = |index: usize| {
        RunRef::new(
            DataSourceId::new("source").expect("test alias should be valid"),
            ProjectId::from_string("project"),
            RunId::from_string(format!("run-{index}")),
        )
    };
    for index in 0..crate::domain::MAX_SELECTED_RUNS {
        assert!(
            views
                .toggle_active_run(run(index), true)
                .expect("the first Runs should be selectable")
        );
    }

    views.archive_run(run(0));
    assert!(
        views
            .toggle_active_run(run(crate::domain::MAX_SELECTED_RUNS), true)
            .expect("an archived Run must not consume selection capacity")
    );
}

#[test]
fn run_visibility_changes_preserve_loaded_panel_state() {
    let mut views = AnalysisViews::default();
    let panel_id = views.select_active_metric(MetricKey::from_string("loss"));
    views.begin_active_panel_read(&panel_id, ReadKind::Detail, Generation(7));
    let run = RunRef::new(
        DataSourceId::new("source").expect("test alias should be valid"),
        ProjectId::from_string("project"),
        RunId::from_string("run"),
    );

    assert!(
        views
            .toggle_active_run(run.clone(), true)
            .expect("show should fit")
    );
    assert!(
        views
            .active_panel(&panel_id)
            .expect("panel should remain")
            .is_pending(ReadKind::Detail)
    );
    assert!(
        !views
            .toggle_active_run(run, true)
            .expect("hide should succeed")
    );
    assert!(
        views
            .active_panel(&panel_id)
            .expect("panel should remain")
            .is_pending(ReadKind::Detail)
    );
}

#[test]
fn run_organization_changes_preserve_loaded_panel_state() {
    let mut views = AnalysisViews::default();
    let panel_id = views.select_active_metric(MetricKey::from_string("loss"));
    views.begin_active_panel_read(&panel_id, ReadKind::Detail, Generation(9));
    let run = RunRef::new(
        DataSourceId::new("source").expect("test alias should be valid"),
        ProjectId::from_string("project"),
        RunId::from_string("run"),
    );

    views
        .set_active_baseline(Some(run.clone()), true)
        .expect("baseline should fit");
    views
        .toggle_active_pinned_run(run.clone(), true)
        .expect("pin should succeed");
    views.archive_run(run);

    assert!(
        views
            .active_panel(&panel_id)
            .expect("panel should remain")
            .is_pending(ReadKind::Detail)
    );
}

#[test]
fn duplicated_views_copy_selection_without_sharing_mutation() {
    let mut views = AnalysisViews::default();
    let run = RunRef::new(
        DataSourceId::new("source").expect("test alias should be valid"),
        seex::ProjectId::from_string("project"),
        seex::RunId::from_string("run"),
    );
    views
        .toggle_active_run(run, true)
        .expect("first Run should be selected");
    let baseline = RunRef::new(
        DataSourceId::new("source").expect("test alias should be valid"),
        ProjectId::from_string("project"),
        RunId::from_string("baseline"),
    );
    views
        .set_active_baseline(Some(baseline.clone()), true)
        .expect("baseline should fit the visible Run limit");
    let pinned = RunRef::new(
        DataSourceId::new("source").expect("test alias should be valid"),
        ProjectId::from_string("project"),
        RunId::from_string("pinned"),
    );
    assert!(
        views
            .toggle_active_pinned_run(pinned, true)
            .expect("pinned Run should fit the visible Run limit")
    );
    views.select_active_metric(MetricKey::from_string("loss"));
    views
        .active_mut()
        .navigation
        .select_axis(seex::AlignmentAxis::ElapsedTime);

    let duplicate = views.duplicate_active();
    views.active_mut().runs.clear();
    views.active_mut().baseline = None;
    views.active_mut().pinned_runs.clear();
    views.active_mut().panels.clear();
    views
        .active_mut()
        .navigation
        .select_axis(seex::AlignmentAxis::Step);
    assert!(views.activate(&AnalysisViewId::from_string("view-1")));

    assert_eq!(views.active().runs.len(), 3);
    assert!(views.active().baseline.is_some());
    assert_eq!(views.active().pinned_runs.len(), 1);
    assert_eq!(
        views
            .active()
            .panels
            .iter()
            .map(|panel| panel.metric_key.clone())
            .collect::<Vec<_>>(),
        [MetricKey::from_string("loss")]
    );
    assert_eq!(
        views.active().navigation.axis(),
        seex::AlignmentAxis::ElapsedTime
    );
    assert!(views.activate(&duplicate));
    assert!(views.active().runs.is_empty());
    assert!(views.active().baseline.is_none());
    assert!(views.active().pinned_runs.is_empty());
    assert!(views.active().panels.is_empty());
    assert_eq!(views.active().navigation.axis(), seex::AlignmentAxis::Step);
}

#[test]
fn metric_selection_is_isolated_per_view() {
    let mut views = AnalysisViews::default();
    let first_view = views.active().view_id.clone();
    let loss = views.select_active_metric(MetricKey::from_string("loss"));

    let second_view = views.create_empty();
    let accuracy = views.select_active_metric(MetricKey::from_string("accuracy"));
    assert!(views.select_active_panel(&accuracy));
    assert!(views.activate(&first_view));

    assert_eq!(views.active().selected_panel_id.as_ref(), Some(&loss));
    assert!(views.activate(&second_view));
    assert_eq!(views.active().selected_panel_id.as_ref(), Some(&accuracy));
}

#[test]
fn metric_panel_heights_use_the_compact_bounded_range() {
    let mut views = AnalysisViews::default();
    let panel_id = views.select_active_metric(MetricKey::from_string("loss"));

    assert_eq!(views.active().panels[0].row_height, 52.);
    assert!(views.set_active_panel_height(&panel_id, 1.));
    assert_eq!(views.active().panels[0].row_height, 52.);
    assert!(views.set_active_panel_height(&panel_id, 1_000.));
    assert_eq!(views.active().panels[0].row_height, 180.);
}

#[test]
fn restore_reports_duplicate_identities_and_unknown_selection() {
    let source_alias = SourceAlias::new("source").expect("test alias should be valid");
    let saved_run = SavedRunRef {
        source_alias: source_alias.clone(),
        project_id: ProjectId::from_string("project"),
        run_id: RunId::from_string("run"),
    };
    let document = TomlWorkbenchDocument {
        active_view: 0,
        layout: SavedLayout::default(),
        expanded_projects: Vec::new(),
        pinned_projects: vec![SavedProjectRef {
            source_alias,
            project_id: ProjectId::from_string("project"),
        }],
        archived_projects: Vec::new(),
        archived_runs: Vec::new(),
        views: vec![SavedAnalysisView {
            name: "Duplicates".to_owned(),
            runs: vec![saved_run.clone(), saved_run],
            baseline: None,
            pinned_runs: Vec::new(),
            metrics: vec!["loss".to_owned(), "loss".to_owned()],
            metric_heights: Vec::new(),
            selected_metric: Some("unknown".to_owned()),
            axis: AlignmentAxis::Step,
            viewport: Some(AxisRange::new(0., 1.).expect("viewport should be valid")),
        }],
    };

    let (views, issues) = AnalysisViews::restore(&document);

    assert_eq!(views.active().runs.len(), 1);
    assert_eq!(views.active().panels.len(), 1);
    assert_eq!(views.pinned_projects().len(), 1);
    assert!(views.active().selected_panel_id.is_none());
    assert_eq!(issues.len(), 3);
}

#[test]
fn workbench_round_trip_retains_runs_beyond_the_live_limit() {
    let source_alias = SourceAlias::new("offline-source").expect("test alias should be valid");
    let project_id = ProjectId::from_string("project");
    let runs = (0..25)
        .map(|index| SavedRunRef {
            source_alias: source_alias.clone(),
            project_id: project_id.clone(),
            run_id: RunId::from_string(format!("run-{index}")),
        })
        .collect::<Vec<_>>();
    let document = TomlWorkbenchDocument {
        active_view: 0,
        layout: SavedLayout::default(),
        expanded_projects: Vec::new(),
        pinned_projects: Vec::new(),
        archived_projects: Vec::new(),
        archived_runs: Vec::new(),
        views: vec![SavedAnalysisView {
            name: "Over limit".to_owned(),
            runs,
            baseline: None,
            pinned_runs: Vec::new(),
            metrics: Vec::new(),
            metric_heights: Vec::new(),
            selected_metric: None,
            axis: AlignmentAxis::Step,
            viewport: None,
        }],
    };

    let decoded = TomlWorkbenchDocument::decode(&document.encode())
        .expect("current workbench document should round-trip");
    let (views, issues) = AnalysisViews::restore(&decoded);

    assert_eq!(issues.len(), 1);
    assert_eq!(
        issues[0],
        RestoreIssue::RunLimit {
            view_name: "Over limit".to_owned(),
            count: 25,
        }
    );
    assert_eq!(decoded.views[0].runs.len(), 25);
    assert_eq!(views.active().runs.len(), 25);
}

#[test]
fn restored_organization_uses_composite_source_identities() {
    let project_id = ProjectId::from_string("shared-project");
    let saved_project = |source: &str| SavedProjectRef {
        source_alias: SourceAlias::new(source).expect("test alias should be valid"),
        project_id: project_id.clone(),
    };
    let document = TomlWorkbenchDocument {
        active_view: 0,
        layout: SavedLayout::default(),
        expanded_projects: Vec::new(),
        pinned_projects: vec![saved_project("source-a")],
        archived_projects: vec![saved_project("source-b")],
        archived_runs: Vec::new(),
        views: Vec::new(),
    };

    let (views, issues) = AnalysisViews::restore(&document);

    assert!(issues.is_empty());
    assert_ne!(views.pinned_projects()[0], views.archived_projects()[0]);
    assert_eq!(views.pinned_projects()[0].project_id, project_id);
}

#[test]
fn view_organization_is_local_while_archived_runs_are_shared() {
    let mut views = AnalysisViews::default();
    let run = |name: &str| {
        RunRef::new(
            DataSourceId::new("source").expect("test alias should be valid"),
            ProjectId::from_string("project"),
            RunId::from_string(name),
        )
    };
    views
        .set_active_baseline(Some(run("baseline")), true)
        .expect("baseline should fit the visible Run limit");
    assert!(
        views
            .toggle_active_pinned_run(run("pinned"), true)
            .expect("pinned Run should fit the visible Run limit")
    );
    let first = views.active().view_id.clone();
    let second = views.create_empty();

    assert!(views.active().baseline.is_none());
    assert!(views.active().pinned_runs.is_empty());
    let archived = run("archived");
    views
        .toggle_active_run(archived.clone(), true)
        .expect("archived candidate should fit the visible Run limit");
    views.archive_run(archived.clone());
    assert!(views.active().runs.contains(&archived));
    assert!(views.activate(&first));
    assert_eq!(views.active().baseline.as_ref(), Some(&run("baseline")));
    assert_eq!(views.active().pinned_runs, [run("pinned")]);
    assert_eq!(views.archived_runs(), std::slice::from_ref(&archived));
    assert!(views.activate(&second));
    assert_eq!(views.archived_runs(), std::slice::from_ref(&archived));
    views.restore_run(&archived);
    assert!(views.active().runs.contains(&archived));
}

#[test]
fn unimported_projects_clear_every_view_without_touching_other_projects() {
    let mut views = AnalysisViews::default();
    let project = ProjectRef::new(
        DataSourceId::new("source").expect("test alias should be valid"),
        ProjectId::from_string("removed"),
    );
    let run = |name: &str| {
        RunRef::new(
            project.source_id.clone(),
            project.project_id.clone(),
            RunId::from_string(name),
        )
    };
    views
        .set_active_baseline(Some(run("baseline")), true)
        .expect("baseline should fit the visible Run limit");
    views
        .toggle_active_pinned_run(run("pinned"), true)
        .expect("pinned Run should fit the visible Run limit");
    views.archive_run(run("archived"));
    views.pin_project(project.clone());
    views.create_empty();
    views
        .toggle_active_run(run("second-view"), true)
        .expect("second View Run should fit");
    let retained = RunRef::new(
        project.source_id.clone(),
        ProjectId::from_string("retained"),
        RunId::from_string("retained"),
    );
    views
        .toggle_active_run(retained.clone(), true)
        .expect("other Project Run should fit");

    views.remove_project(project.clone());

    assert!(views.pinned_projects().is_empty());
    assert!(views.archived_projects().is_empty());
    assert!(views.archived_runs().is_empty());
    assert!(views.views().iter().all(|view| {
        view.baseline.is_none()
            && view.pinned_runs.is_empty()
            && view.runs.iter().all(|run| !project.contains_run(run))
    }));
    assert!(views.active().runs.contains(&retained));
}

#[test]
fn timeline_follows_the_selected_overview_and_clears_after_removing_the_last_panel() {
    let mut views = AnalysisViews::default();
    let mut select = |name, generation, start, end| {
        let id = views.select_active_metric(MetricKey::from_string(name));
        let viewport = AlignmentViewport::new(start, end).unwrap();
        views.begin_active_panel_read(&id, ReadKind::Overview, generation);
        assert!(views.complete_active_panel_read(
            ReadKind::Overview,
            panel_completion(
                &id,
                generation,
                Vec::new(),
                Some(CurveSnapshot {
                    viewport,
                    real_range: Some(viewport),
                    series: Vec::new(),
                }),
                Vec::new()
            )
        ));
        let home = views.active().navigation.brush().unwrap().home();
        assert_eq!((home.start(), home.end()), (start as f64, end as f64));
        id
    };
    let first = select("loss", Generation(1), 10, 20);
    let second = select("accuracy", Generation(2), 5, 15);
    let empty = views.select_active_metric(MetricKey::from_string("missing"));
    views.begin_active_panel_read(&empty, ReadKind::Overview, Generation(3));
    assert!(views.complete_active_panel_read(
        ReadKind::Overview,
        panel_completion(
            &empty,
            Generation(3),
            Vec::new(),
            Some(CurveSnapshot {
                viewport: AlignmentViewport::new(0, i64::MAX).unwrap(),
                real_range: None,
                series: Vec::new(),
            }),
            Vec::new(),
        )
    ));
    // Empty panels must not remove the shared axis from the other curves.
    assert_eq!(views.active().navigation.brush().unwrap().home().end(), 15.);
    assert!(views.remove_active_panel(&empty));
    assert!(views.remove_active_panel(&second));
    assert_eq!(views.active().navigation.brush().unwrap().home().end(), 20.);
    assert!(views.remove_active_panel(&first));
    assert!(views.active().navigation.brush().is_none());
}

#[test]
fn an_empty_selected_metric_keeps_other_tracks_navigable_on_open() {
    for empty_first in [false, true] {
        let mut views = AnalysisViews::default();
        let loss = views.select_active_metric(MetricKey::from_string("loss"));
        let empty = views.select_active_metric(MetricKey::from_string("missing"));
        let extent = AlignmentViewport::new(10, 20).unwrap();
        for id in if empty_first {
            [&empty, &loss]
        } else {
            [&loss, &empty]
        } {
            let generation = if id == &loss {
                Generation(1)
            } else {
                Generation(2)
            };
            views.begin_active_panel_read(id, ReadKind::Overview, generation);
            let snapshot = CurveSnapshot {
                viewport: AlignmentViewport::new(0, i64::MAX).unwrap(),
                real_range: (id == &loss).then_some(extent),
                series: Vec::new(),
            };
            assert!(views.complete_active_panel_read(
                ReadKind::Overview,
                panel_completion(id, generation, vec![], Some(snapshot), vec![])
            ));
        }
        assert_eq!(views.active().navigation.selected_viewport(), Some(extent));
    }
}

#[test]
fn selecting_a_cached_metric_reuses_its_overview_and_extent() {
    let mut views = AnalysisViews::default();
    let loss = views.select_active_metric(MetricKey::from_string("loss"));
    let extent = AlignmentViewport::new(10, 20).expect("test extent should be valid");
    views.begin_active_panel_read(&loss, ReadKind::Overview, Generation(1));

    let accuracy = views.select_active_metric(MetricKey::from_string("accuracy"));

    assert!(views.complete_active_panel_read(
        ReadKind::Overview,
        panel_completion(
            &loss,
            Generation(1),
            Vec::new(),
            Some(CurveSnapshot {
                viewport: AlignmentViewport::new(0, i64::MAX).expect("overview viewport"),
                real_range: Some(extent),
                series: Vec::new(),
            }),
            Vec::new(),
        ),
    ));
    assert_eq!(views.active().selected_panel_id.as_ref(), Some(&accuracy));
    assert!(
        views
            .active_panel(&loss)
            .expect("loss panel should remain")
            .overview
            .is_some()
    );

    assert!(views.select_active_panel(&loss));
    let brush = views
        .active()
        .navigation
        .brush()
        .expect("cached extent should initialize the brush");
    assert_eq!((brush.home().start(), brush.home().end()), (10., 20.));
}

#[test]
fn adding_runs_merges_overview_ranges_and_remembers_completed_reads() {
    let mut views = AnalysisViews::default();
    let run = |id| {
        RunRef::new(
            DataSourceId::new("source").expect("test alias should be valid"),
            ProjectId::from_string("project"),
            RunId::from_string(id),
        )
    };
    let first = run("first");
    let second = run("second");
    views.active_mut().runs = vec![first.clone(), second.clone()];
    let panel_id = views.select_active_metric(MetricKey::from_string("loss"));
    let snapshot = |run: &RunRef, start, end| {
        let viewport = AlignmentViewport::new(start, end).expect("valid test viewport");
        populated_curve_snapshot(run.clone(), viewport)
    };

    views.begin_active_panel_read(&panel_id, ReadKind::Overview, Generation(1));
    assert!(views.complete_active_panel_read(
        ReadKind::Overview,
        panel_completion(
            &panel_id,
            Generation(1),
            vec![first.clone()],
            Some(snapshot(&first, 0, 10)),
            Vec::new(),
        ),
    ));
    assert_eq!(
        views
            .active_panel(&panel_id)
            .expect("panel should remain")
            .overview_revision,
        1,
    );
    let detail = snapshot(&first, 1, 2);
    views.begin_active_panel_detail(
        &panel_id,
        Generation(2),
        detail.viewport,
        vec![first.clone()],
    );
    assert!(views.complete_active_panel_read(
        ReadKind::Detail,
        panel_completion(
            &panel_id,
            Generation(2),
            vec![first.clone()],
            Some(detail),
            Vec::new()
        ),
    ));
    views.begin_active_panel_read(&panel_id, ReadKind::Overview, Generation(3));
    assert!(views.complete_active_panel_read(
        ReadKind::Overview,
        panel_completion(
            &panel_id,
            Generation(3),
            vec![second.clone()],
            Some(snapshot(&second, 20, 30)),
            Vec::new(),
        ),
    ));

    let panel = views.active_panel(&panel_id).expect("panel should remain");
    assert_eq!(panel.overview_revision, 3);
    assert!(panel.detail.is_none());
    assert!(panel.detail_request.is_none());
    let overview = panel.overview.as_ref().expect("overview should merge");
    assert_eq!(
        (overview.viewport.start(), overview.viewport.end()),
        (0, 30)
    );
    assert_eq!(overview.real_range, Some(overview.viewport));
    assert_eq!(overview.series.len(), 2);
    assert_eq!(overview.series[0].run_ref, first);
    assert_eq!(overview.series[1].run_ref, second);
    assert!(panel.overview_coverage.contains(&first));
    assert!(panel.overview_coverage.contains(&second));
}

#[test]
fn metric_panels_keep_independent_generations_and_source_errors() {
    let mut views = AnalysisViews::default();
    let first = views.select_active_metric(MetricKey::from_string("loss"));
    let second = views.select_active_metric(MetricKey::from_string("accuracy"));
    views.begin_active_panel_read(&first, ReadKind::Detail, Generation(1));
    views.begin_active_panel_read(&second, ReadKind::Detail, Generation(2));

    assert!(!views.complete_active_panel_read(
        ReadKind::Detail,
        panel_completion(&first, Generation(2), Vec::new(), None, Vec::new(),),
    ));
    assert!(views.complete_active_panel_read(
        ReadKind::Detail,
        panel_completion(
            &second,
            Generation(2),
            Vec::new(),
            None,
            vec![SourceReadFailure {
                source_id: DataSourceId::new("source-b").expect("test alias should be valid"),
                message: "unavailable".to_owned(),
            }],
        ),
    ));

    assert!(
        views
            .active_panel(&first)
            .expect("first panel should exist")
            .is_pending(ReadKind::Detail)
    );
    assert_eq!(
        views
            .active_panel(&second)
            .expect("second panel should exist")
            .source_errors
            .len(),
        1
    );
    views.begin_active_panel_read(&first, ReadKind::Inspector, Generation(3));
    assert!(!views.complete_active_inspector_read(&first, Generation(2), None, Vec::new(),));
    assert!(views.complete_active_inspector_read(&first, Generation(3), None, Vec::new(),));
}

#[test]
fn deactivating_a_view_cancels_every_panel_generation() {
    let mut views = AnalysisViews::default();
    let panel = views.select_active_metric(MetricKey::from_string("loss"));
    let viewport = AlignmentViewport::new(10, 20).expect("viewport should be valid");
    let snapshot = CurveSnapshot {
        viewport,
        real_range: Some(viewport),
        series: Vec::new(),
    };
    views.begin_active_panel_read(&panel, ReadKind::Overview, Generation(1));
    views.begin_active_panel_detail(&panel, Generation(2), viewport, vec![]);
    views.begin_active_panel_read(&panel, ReadKind::Inspector, Generation(3));
    {
        let panel = views.active_panel_mut(&panel).expect("panel should exist");
        panel.overview = Some(Arc::new(snapshot.clone()));
        panel.detail = Some(Arc::new(snapshot));
        panel.inspector = Some(Arc::new(InspectorSnapshot { runs: Vec::new() }));
        panel.source_errors.push(SourceReadFailure {
            source_id: DataSourceId::new("source").expect("test alias should be valid"),
            message: "detail failed".to_owned(),
        });
        panel.inspector_errors.push(SourceReadFailure {
            source_id: DataSourceId::new("source").expect("test alias should be valid"),
            message: "inspector failed".to_owned(),
        });
    }

    views.release_active_query_state();

    let panel = views.active_panel(&panel).expect("panel should remain");
    assert!(panel.overview.is_none());
    assert!(panel.detail.is_none());
    assert!(panel.inspector.is_none());
    assert!(!panel.is_pending(ReadKind::Overview));
    assert!(!panel.is_pending(ReadKind::Detail));
    assert!(!panel.is_pending(ReadKind::Inspector));
    assert!(panel.detail_request.is_none());
    assert!(panel.source_errors.is_empty());
    assert!(panel.inspector_errors.is_empty());
    assert!(panel.overview_coverage.is_empty());
}

#[test]
fn nonempty_detail_payloads_are_evicted_and_stale_results_do_not_repopulate() {
    let mut views = AnalysisViews::default();
    let first = views.select_active_metric(MetricKey::from_string("first"));
    let second = views.select_active_metric(MetricKey::from_string("second"));
    let run = RunRef::new(
        DataSourceId::new("source").expect("source should be valid"),
        ProjectId::from_string("project"),
        RunId::from_string("run"),
    );
    let viewport = AlignmentViewport::new(0, 10).expect("viewport should be valid");
    for (panel, generation) in [(&first, 1), (&second, 2)] {
        views.begin_active_panel_detail(panel, Generation(generation), viewport, vec![run.clone()]);
        assert!(views.complete_active_panel_read(
            ReadKind::Detail,
            panel_completion(
                panel,
                Generation(generation),
                vec![run.clone()],
                Some(populated_curve_snapshot(run.clone(), viewport)),
                Vec::new(),
            ),
        ));
    }
    let points = |views: &AnalysisViews, panel| {
        views
            .active_panel(panel)
            .unwrap()
            .detail
            .as_ref()
            .unwrap()
            .series
            .iter()
            .filter_map(|curve| curve.chart_series.as_ref())
            .map(|series| series.points().len())
            .sum::<usize>()
    };
    assert_eq!(points(&views, &first), 2);
    let released = Arc::downgrade(views.active_panel(&first).unwrap().detail.as_ref().unwrap());
    assert!(views.evict_hidden_panel_details(std::slice::from_ref(&second)));
    assert!(released.upgrade().is_none());
    assert!(views.active_panel(&first).unwrap().detail.is_none());
    assert_eq!(points(&views, &second), 2);
    assert!(!views.complete_active_panel_read(
        ReadKind::Detail,
        panel_completion(
            &first,
            Generation(1),
            vec![run.clone()],
            Some(populated_curve_snapshot(run, viewport)),
            Vec::new(),
        ),
    ));
    assert!(views.active_panel(&first).unwrap().detail.is_none());
}

#[test]
fn scrolling_keeps_payloads_only_in_the_retained_window() {
    let mut views = AnalysisViews::default();
    let panel_ids = (0..12)
        .map(|index| views.select_active_metric(MetricKey::from_string(format!("metric-{index}"))))
        .collect::<Vec<_>>();
    let viewport = AlignmentViewport::new(0, 100).expect("viewport should be valid");
    let snapshot = || CurveSnapshot {
        viewport,
        real_range: Some(viewport),
        series: Vec::new(),
    };
    for (generation, panel_id) in panel_ids.iter().take(8).enumerate() {
        views.begin_active_panel_detail(
            panel_id,
            Generation(generation as u64 + 1),
            viewport,
            vec![],
        );
        assert!(views.complete_active_panel_read(
            ReadKind::Detail,
            panel_completion(
                panel_id,
                Generation(generation as u64 + 1),
                Vec::new(),
                Some(snapshot()),
                Vec::new(),
            ),
        ));
        views.begin_active_panel_read(
            panel_id,
            ReadKind::Overview,
            Generation(generation as u64 + 11),
        );
        assert!(views.complete_active_panel_read(
            ReadKind::Overview,
            panel_completion(
                panel_id,
                Generation(generation as u64 + 11),
                Vec::new(),
                Some(snapshot()),
                Vec::new(),
            ),
        ));
    }
    let retained = panel_ids[..6].to_vec();
    assert!(views.evict_hidden_panel_details(&retained));
    assert_eq!(
        views
            .active()
            .panels
            .iter()
            .filter(|panel| panel.detail.is_some())
            .count(),
        6
    );
    assert!(views.evict_unretained_panel_overviews(&retained));
    assert_eq!(
        views
            .active()
            .panels
            .iter()
            .filter(|panel| panel.overview.is_some())
            .count(),
        6
    );
    let evicted = &panel_ids[7];
    views.begin_active_panel_detail(evicted, Generation(20), viewport, vec![]);
    assert!(!views.complete_active_panel_read(
        ReadKind::Detail,
        panel_completion(
            evicted,
            Generation(8),
            Vec::new(),
            Some(snapshot()),
            Vec::new(),
        ),
    ));
    assert!(
        views
            .active_panel(evicted)
            .expect("evicted panel remains")
            .detail
            .is_none()
    );
}

#[test]
fn hidden_panel_details_are_evicted() {
    let mut views = AnalysisViews::default();
    let first_panel = views.select_active_metric(MetricKey::from_string("loss"));
    let second_panel = views.select_active_metric(MetricKey::from_string("accuracy"));
    let viewport = AlignmentViewport::new(0, 100).expect("viewport should be valid");
    let snapshot = |viewport| CurveSnapshot {
        viewport,
        real_range: Some(viewport),
        series: Vec::new(),
    };

    views.begin_active_panel_detail(&first_panel, Generation(1), viewport, vec![]);
    assert!(views.complete_active_panel_read(
        ReadKind::Detail,
        panel_completion(
            &first_panel,
            Generation(1),
            Vec::new(),
            Some(snapshot(viewport)),
            Vec::new(),
        ),
    ));
    views.begin_active_panel_detail(&second_panel, Generation(2), viewport, vec![]);
    assert!(views.complete_active_panel_read(
        ReadKind::Detail,
        panel_completion(
            &second_panel,
            Generation(2),
            Vec::new(),
            Some(snapshot(viewport)),
            Vec::new(),
        ),
    ));

    assert!(views.evict_hidden_panel_details(std::slice::from_ref(&second_panel)));
    assert!(
        views
            .active_panel(&first_panel)
            .expect("first panel should remain")
            .detail
            .is_none()
    );
    assert!(
        views
            .active_panel(&second_panel)
            .expect("second panel should remain")
            .detail
            .is_some()
    );
}
