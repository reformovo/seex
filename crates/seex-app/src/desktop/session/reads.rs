use gpui::{Context, px};
use seex::AlignmentViewport;

use crate::config::ConfiguredSource;
use crate::data::DiscoveryRequest;
use crate::data::worker::{ReadKind, ReadRequest};
use crate::domain::{DataSourceId, RunRef};
use crate::workbench::panel_reads::{
    MetricPanelId, PanelReadRequest, PanelReadTag, PlannedReadCancellation,
};
use crate::workbench::toml_document::TomlWorkbenchDocument;

use super::super::ViewerApp;
use super::WorkbenchSession;
use super::persistence::RestoredWorkbench;

impl WorkbenchSession {
    pub(crate) fn retain_active_panel_curves(
        &mut self,
        details: &[MetricPanelId],
        overviews: &[MetricPanelId],
        cx: &mut Context<Self>,
    ) {
        let view_id = self.views.active().view_id.clone();
        let detail_cancellations =
            self.panel_reads
                .cancel_except(&view_id, ReadKind::Detail, details);
        let overview_cancellations =
            self.panel_reads
                .cancel_except(&view_id, ReadKind::Overview, overviews);
        self.cancel_planned_reads(detail_cancellations);
        self.cancel_planned_reads(overview_cancellations);
        let changed = self.views.evict_hidden_panel_details(details)
            | self.views.evict_unretained_panel_overviews(overviews);
        if changed {
            self.publish_snapshot();
            cx.notify();
        }
    }

    pub(crate) fn reconcile_active_detail_viewport(
        &mut self,
        viewport: AlignmentViewport,
        cx: &mut Context<Self>,
    ) {
        let view_id = self.views.active().view_id.clone();
        let cancellations = self
            .panel_reads
            .cancel_except(&view_id, ReadKind::Detail, &[]);
        self.cancel_planned_reads(cancellations);
        if self.views.retain_active_detail_coverage(viewport) {
            self.publish_snapshot();
            cx.notify();
        }
    }

    pub(crate) fn cancel_unselected_inspectors(&mut self) {
        let view = self.views.active();
        let view_id = view.view_id.clone();
        let retained = view.selected_panel_id.iter().cloned().collect::<Vec<_>>();
        let cancellations =
            self.panel_reads
                .cancel_except(&view_id, ReadKind::Inspector, &retained);
        self.cancel_planned_reads(cancellations);
    }

    pub(crate) fn cancel_removed_panel_reads(&mut self) {
        let view = self.views.active();
        let view_id = view.view_id.clone();
        let retained = view
            .panels
            .iter()
            .map(|panel| panel.panel_id.clone())
            .collect::<Vec<_>>();
        let cancellations = self.panel_reads.cancel_missing_panels(&view_id, &retained);
        self.cancel_planned_reads(cancellations);
    }

    pub(crate) fn cancel_planned_reads(&mut self, cancellations: Vec<PlannedReadCancellation>) {
        for cancellation in cancellations {
            self.sources.cancel(
                &cancellation.source_id,
                cancellation.generation,
                cancellation.kind,
                &cancellation.metric_key,
            );
        }
    }

    pub(crate) fn replace_sources(
        &mut self,
        sources: Vec<ConfiguredSource>,
        visible_runs: &[RunRef],
        cx: &mut Context<Self>,
    ) {
        // An alias may now refer to a different store with identical Run IDs.
        self.views.release_active_query_state();
        self.event_tasks.clear();
        self.sources = crate::data::registry::SourceRegistry::default();
        self.panel_reads = crate::workbench::panel_reads::PanelReadCoordinator::default();
        self.configure_sources(sources, visible_runs, cx);
        self.publish_snapshot();
        cx.notify();
    }

    pub(crate) fn configure_sources(
        &mut self,
        sources: Vec<ConfiguredSource>,
        visible_runs: &[RunRef],
        cx: &mut Context<Self>,
    ) {
        for source in sources {
            let source_id = self.sources.configure(source);
            self.request_discovery(source_id, visible_runs, cx);
        }
    }

    pub(crate) fn refresh_sources(
        &mut self,
        source_ids: impl IntoIterator<Item = DataSourceId>,
        visible_runs: &[RunRef],
        cx: &mut Context<Self>,
    ) {
        for source_id in source_ids {
            self.request_discovery(source_id, visible_runs, cx);
        }
    }

    fn request_discovery(
        &mut self,
        source_id: DataSourceId,
        visible_runs: &[RunRef],
        cx: &mut Context<Self>,
    ) {
        let request = DiscoveryRequest {
            metric_runs: visible_runs
                .iter()
                .filter(|run| run.source_id == source_id)
                .map(|run| (run.project_id.clone(), run.run_id.clone()))
                .collect(),
            ..DiscoveryRequest::default()
        };
        let generation = self.allocate_generation();
        self.submit(source_id, generation, ReadRequest::Discover(request), cx);
    }

    fn begin_panel_read(
        &mut self,
        panel_id: &MetricPanelId,
        request: PanelReadRequest,
        cx: &mut Context<Self>,
    ) {
        let kind = request.kind();
        let detail = match &request {
            PanelReadRequest::Detail { viewport, runs, .. } => Some((*viewport, runs.clone())),
            _ => None,
        };
        let generation = self.allocate_generation();
        let tag = PanelReadTag {
            view_id: self.views.active().view_id.clone(),
            panel_id: panel_id.clone(),
            generation,
        };
        let planned = match self.panel_reads.begin(tag, request) {
            Ok(planned) => planned,
            Err(error) => {
                self.transient_error = Some(error.to_string());
                self.publish_snapshot();
                cx.notify();
                return;
            }
        };
        if let Some((viewport, runs)) = detail {
            self.views
                .begin_active_panel_detail(panel_id, generation, viewport, runs);
        } else {
            self.views
                .begin_active_panel_read(panel_id, kind, generation);
        }
        for read in planned {
            self.submit(read.source_id, read.generation, read.request, cx);
        }
    }
}

impl ViewerApp {
    pub(in crate::desktop::app) fn retain_active_panel_curves(
        &mut self,
        details: &[MetricPanelId],
        overviews: &[MetricPanelId],
        cx: &mut Context<Self>,
    ) {
        self.session.update(cx, |session, cx| {
            session.retain_active_panel_curves(details, overviews, cx);
        });
    }

    pub(in crate::desktop::app) fn cancel_unselected_inspectors(&mut self, cx: &mut Context<Self>) {
        self.session.update(cx, |session, _| {
            session.cancel_unselected_inspectors();
        });
    }

    pub(in crate::desktop::app) fn cancel_removed_panel_reads(&mut self, cx: &mut Context<Self>) {
        self.session.update(cx, |session, _| {
            session.cancel_removed_panel_reads();
        });
    }

    pub(in crate::desktop::app) fn reconcile_active_detail_viewport(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        let Some(viewport) = self
            .session_snapshot(cx)
            .views
            .active()
            .navigation
            .selected_viewport()
        else {
            return;
        };
        self.session.update(cx, |session, cx| {
            session.reconcile_active_detail_viewport(viewport, cx);
        });
    }

    pub(in crate::desktop::app) fn open_configured_sources(
        &mut self,
        sources: Vec<ConfiguredSource>,
        cx: &mut Context<Self>,
    ) {
        let visible_runs = self.active_visible_runs(cx);
        self.session.update(cx, |session, cx| {
            session.configure_sources(sources, &visible_runs, cx);
        });
    }

    pub(in crate::desktop::app) fn restore_toml_workbench(
        &mut self,
        document: TomlWorkbenchDocument,
        cx: &mut Context<Self>,
    ) {
        let restored = self.session.update(cx, |session, cx| {
            session.restore_toml_document(document, cx)
        });
        self.apply_restored_workbench(restored, cx);
    }

    fn apply_restored_workbench(&mut self, restored: RestoredWorkbench, cx: &mut Context<Self>) {
        let layout = restored.layout;
        self.project_sidebar.update(cx, |sidebar, _| {
            sidebar.visible = layout.project_sidebar_visible;
            sidebar.width = px(layout.project_sidebar_width);
        });
        self.workspace.update(cx, |workspace, _| {
            workspace.metric_sidebar_compact = layout.metric_sidebar_compact;
        });
        self.bottom_inspector.update(cx, |inspector, _| {
            inspector.height = px(layout.bottom_inspector_height);
        });
        self.sync_active_view_workspace(cx);
        let inspector_visible = layout.bottom_inspector_visible
            && self
                .session_snapshot(cx)
                .views
                .active()
                .selected_panel_id
                .is_some();
        self.bottom_inspector.update(cx, |inspector, _| {
            inspector.visible = inspector_visible;
        });
        let visible_runs = self.active_visible_runs(cx);
        self.session.update(cx, |session, cx| {
            session.refresh_sources(restored.available_source_ids, &visible_runs, cx);
        });
    }

    pub(in crate::desktop::app) fn refresh_catalog(&mut self, cx: &mut Context<Self>) {
        let visible_runs = self.active_visible_runs(cx);
        let snapshot = self.session_snapshot(cx);
        let source_ids = snapshot
            .sources
            .iter()
            .filter(|source| {
                visible_runs
                    .iter()
                    .any(|run| run.source_id == source.source_id)
            })
            .map(|source| source.source_id.clone());
        self.session.update(cx, |session, cx| {
            session.refresh_sources(source_ids, &visible_runs, cx);
        });
    }

    pub(in crate::desktop::app) fn refresh_all_sources(&mut self, cx: &mut Context<Self>) {
        let visible_runs = self.active_visible_runs(cx);
        let source_ids = self
            .session_snapshot(cx)
            .sources
            .iter()
            .map(|source| source.source_id.clone())
            .collect::<Vec<_>>();
        self.session.update(cx, |session, cx| {
            session.refresh_sources(source_ids, &visible_runs, cx);
        });
    }

    pub(in crate::desktop::app) fn request_panel_curves(&mut self, cx: &mut Context<Self>) {
        let snapshot = self.session_snapshot(cx);
        let requests = self.workspace.read(cx).scheduled_panel_reads(&snapshot);
        if !requests.is_empty() {
            self.session.update(cx, |session, cx| {
                for (panel_id, request) in requests {
                    session.begin_panel_read(&panel_id, request, cx);
                }
            });
        }
    }

    pub(in crate::desktop::app) fn request_inspector(&mut self, cx: &mut Context<Self>) {
        let snapshot = self.session_snapshot(cx);
        let Some(panel_id) = &snapshot.views.active().selected_panel_id else {
            return;
        };
        let Some(panel) = snapshot.views.active_panel(panel_id) else {
            return;
        };
        let runs = snapshot.requestable_runs();
        if !runs.is_empty() {
            let request = PanelReadRequest::Inspector {
                runs,
                metric_key: panel.metric_key.clone(),
            };
            self.session.update(cx, |session, cx| {
                session.begin_panel_read(panel_id, request, cx);
            });
        }
    }
}
