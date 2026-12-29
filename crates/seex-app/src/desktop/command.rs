use std::collections::{BTreeMap, HashSet};

use crate::desktop::{
    ClearLockedCursor, Refresh, ResetView, ShowMetricInspector, ToggleBottomInspector,
    ToggleMetricSidebar, ToggleProjectSidebar, UseStep, ZoomIn, ZoomOut,
};
use gpui::{App, Context, Window};
use seex::{AlignmentAxis, MetricKey};

use crate::domain::{RunRef, SelectionError};
use crate::workbench::ProjectRef;
use crate::workbench::panel_reads::{AnalysisViewId, MetricPanelId};

use super::ViewerApp;
use super::project_sidebar::ProjectPlacement;
use super::session::{SessionSnapshot, WorkbenchSession};

#[derive(Clone, Debug)]
pub(crate) enum WorkbenchCommand {
    CreateView,
    DuplicateActiveView,
    ActivateView(AnalysisViewId),
    CloseView(AnalysisViewId),
    RenameView {
        view_id: AnalysisViewId,
        name: String,
    },
    ToggleRun(RunRef),
    SetBaseline(Option<RunRef>),
    TogglePinnedRun(RunRef),
    SetRunArchived {
        run: RunRef,
        archived: bool,
    },
    SetProjectPlacement {
        project: ProjectRef,
        placement: ProjectPlacement,
    },
    ToggleProjectExpanded(ProjectRef),
    SetProjectRuns {
        runs: Vec<RunRef>,
        selected: bool,
    },
    SelectMetric(MetricKey),
    SelectPanel(MetricPanelId),
    RemoveMetric(MetricPanelId),
    ResizeMetric {
        panel_id: MetricPanelId,
        height: f32,
    },
    SelectAxis(AlignmentAxis),
    ResetViewport,
    ZoomViewport {
        anchor: f64,
        factor: f64,
    },
    PanViewport(f64),
    ResizeBrushStart(f64),
    ResizeBrushEnd(f64),
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct CommandEffect {
    pub changed: bool,
    pub active_view_changed: bool,
    pub selected_panel_changed: bool,
    pub visible_runs_changed: bool,
}

impl WorkbenchSession {
    pub(crate) fn apply_command(&mut self, command: WorkbenchCommand) -> CommandEffect {
        let before = self.snapshot();
        match self.update_views(command, &before) {
            Ok(true) => {}
            Ok(false) => return CommandEffect::default(),
            Err(error) => {
                self.transient_error = Some(error.to_string());
                return CommandEffect::default();
            }
        }
        // A pin, baseline or archive action can change the selection too. Compare
        // the actual Views rather than predicting side effects for every command.
        let previous = before.views.active();
        let current = self.views.active();
        let active_view_changed = previous.view_id != current.view_id;
        let effect = CommandEffect {
            changed: true,
            active_view_changed,
            selected_panel_changed: !active_view_changed
                && previous.selected_panel_id != current.selected_panel_id,
            visible_runs_changed: !active_view_changed
                && before
                    .views
                    .active_visible_runs()
                    .ne(self.views.active_visible_runs()),
        };
        self.persistence_dirty = true;
        self.publish_semantic_snapshot();
        effect
    }

    fn update_views(
        &mut self,
        command: WorkbenchCommand,
        selection: &SessionSnapshot,
    ) -> Result<bool, SelectionError> {
        let check_capacity = |runs: &[RunRef]| {
            selection
                .has_capacity_for_runs(runs)
                .then_some(())
                .ok_or(SelectionError::RunLimit)
        };
        Ok(match command {
            WorkbenchCommand::CreateView => {
                self.clear_active_reads();
                self.views.create_empty();
                true
            }
            WorkbenchCommand::DuplicateActiveView => {
                self.clear_active_reads();
                self.views.duplicate_active();
                true
            }
            WorkbenchCommand::ActivateView(view_id) => {
                if self.views.active().view_id == view_id
                    || !self
                        .views
                        .views()
                        .iter()
                        .any(|view| view.view_id == view_id)
                {
                    return Ok(false);
                }
                self.clear_active_reads();
                self.views.activate(&view_id)
            }
            WorkbenchCommand::CloseView(view_id) => {
                if self.views.active().view_id == view_id {
                    self.clear_active_reads();
                }
                self.views.close(&view_id)
            }
            WorkbenchCommand::RenameView { view_id, name } => self.views.rename(&view_id, &name),
            WorkbenchCommand::ToggleRun(run) => {
                let has_capacity = self.views.active().runs.contains(&run)
                    || selection.has_capacity_for_runs(std::slice::from_ref(&run));
                self.views.toggle_active_run(run, has_capacity)?;
                self.transient_error = None;
                true
            }
            WorkbenchCommand::SetBaseline(baseline) => {
                if let Some(run) = &baseline {
                    check_capacity(std::slice::from_ref(run))?;
                    self.views.restore_run(run);
                }
                self.views.set_active_baseline(baseline, true)?;
                self.transient_error = None;
                true
            }
            WorkbenchCommand::TogglePinnedRun(run) => {
                if !self.views.active().pinned_runs.contains(&run) {
                    check_capacity(std::slice::from_ref(&run))?;
                    self.views.restore_run(&run);
                }
                self.views.toggle_active_pinned_run(run, true)?;
                true
            }
            WorkbenchCommand::SetRunArchived { run, archived } => {
                if self.views.archived_runs().contains(&run) == archived {
                    return Ok(false);
                }
                if archived {
                    self.views.archive_run(run);
                } else {
                    check_capacity(std::slice::from_ref(&run))?;
                    self.views.restore_run(&run);
                }
                true
            }
            WorkbenchCommand::SetProjectPlacement { project, placement } => {
                match placement {
                    ProjectPlacement::Pinned => self.views.pin_project(project),
                    ProjectPlacement::Projects => {
                        self.views.unpin_project(&project);
                        self.views.restore_project(&project);
                    }
                    ProjectPlacement::Archived => self.views.archive_project(project),
                }
                true
            }
            WorkbenchCommand::ToggleProjectExpanded(project) => {
                self.views.toggle_project_expanded(project);
                true
            }
            WorkbenchCommand::SetProjectRuns { runs, selected } => {
                if selected {
                    check_capacity(&runs)?;
                }
                let mut changed = false;
                for run in runs {
                    if self.views.active().runs.contains(&run) != selected {
                        self.views.toggle_active_run(run, true)?;
                        changed = true;
                    }
                }
                changed
            }
            WorkbenchCommand::SelectMetric(metric_key) => {
                let id = self.views.select_active_metric(metric_key);
                selection.views.active().selected_panel_id.as_ref() != Some(&id)
            }
            WorkbenchCommand::SelectPanel(panel_id) => self.views.select_active_panel(&panel_id),
            WorkbenchCommand::RemoveMetric(panel_id) => self.views.remove_active_panel(&panel_id),
            WorkbenchCommand::ResizeMetric { panel_id, height } => {
                self.views.set_active_panel_height(&panel_id, height)
            }
            WorkbenchCommand::SelectAxis(axis) => {
                if self.views.active().navigation.axis() == axis {
                    return Ok(false);
                }
                self.clear_active_reads();
                self.views.active_mut().navigation.select_axis(axis);
                true
            }
            WorkbenchCommand::ResetViewport => self.views.active_mut().navigation.reset_view(),
            WorkbenchCommand::ZoomViewport { anchor, factor } => {
                self.views.active_mut().navigation.zoom_at(anchor, factor)
            }
            WorkbenchCommand::PanViewport(delta) => {
                self.views.active_mut().navigation.pan_by(delta)
            }
            WorkbenchCommand::ResizeBrushStart(position) => {
                self.views.active_mut().navigation.resize_start(position)
            }
            WorkbenchCommand::ResizeBrushEnd(position) => {
                self.views.active_mut().navigation.resize_end(position)
            }
        })
    }

    fn clear_active_reads(&mut self) {
        let view_id = self.views.active().view_id.clone();
        let cancellations = self.panel_reads.deactivate_view(&view_id);
        self.cancel_planned_reads(cancellations);
        self.views.release_active_query_state();
    }
}

impl ViewerApp {
    pub(crate) fn dispatch_workbench_command(
        &mut self,
        command: WorkbenchCommand,
        cx: &mut Context<Self>,
    ) {
        self.pending_commands.push(command);
        if self.command_dispatch_pending {
            return;
        }
        self.command_dispatch_pending = true;
        let this = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = this.update(cx, |this, cx| {
                this.command_dispatch_pending = false;
                let commands = std::mem::take(&mut this.pending_commands);
                for command in commands {
                    let effect = this.session.update(cx, |session, session_cx| {
                        let effect = session.apply_command(command.clone());
                        if effect.changed {
                            session_cx.notify();
                        }
                        effect
                    });
                    if effect.changed {
                        this.sync_child_snapshots(cx);
                    }
                    this.handle_command_effect(&command, effect, cx);
                }
                cx.notify();
            });
        });
    }

    fn handle_command_effect(
        &mut self,
        command: &WorkbenchCommand,
        effect: CommandEffect,
        cx: &mut Context<Self>,
    ) {
        if !effect.changed {
            return;
        }
        if effect.active_view_changed {
            self.sync_active_view_workspace(cx);
        }
        if effect.active_view_changed || effect.visible_runs_changed {
            // CatalogLoaded will also refresh the Inspector with the new Run list.
            self.refresh_catalog(cx);
        }
        if effect.selected_panel_changed {
            self.cancel_unselected_inspectors(cx);
        }
        match command {
            WorkbenchCommand::SelectMetric(_) => {
                self.workspace.update(cx, |workspace, cx| {
                    workspace.reset_metric_track_schedule(cx);
                });
            }
            WorkbenchCommand::SelectPanel(_) => {
                self.bottom_inspector.update(cx, |inspector, cx| {
                    inspector.visible = true;
                    cx.notify();
                });
            }
            WorkbenchCommand::RemoveMetric(panel_id) => {
                self.cancel_removed_panel_reads(cx);
                self.workspace.update(cx, |workspace, cx| {
                    workspace.reset_metric_track_schedule(cx);
                    workspace.track_charts.remove(panel_id);
                    workspace.track_hovers.remove(panel_id);
                    cx.notify();
                });
            }
            WorkbenchCommand::ResizeMetric { panel_id, .. } => {
                let session = self.session_snapshot(cx);
                if let Some(index) = session
                    .views
                    .active()
                    .panels
                    .iter()
                    .position(|panel| &panel.panel_id == panel_id)
                {
                    self.workspace
                        .read(cx)
                        .metric_scroll
                        .splice(index..index + 1, 1);
                }
            }
            WorkbenchCommand::SelectAxis(_) => {
                self.interaction.update(cx, |interaction, cx| {
                    if interaction.clear_cursors() {
                        cx.notify();
                    }
                });
                self.workspace.update(cx, |workspace, cx| {
                    if !workspace.track_hovers.is_empty() {
                        workspace.track_hovers.clear();
                        cx.notify();
                    }
                });
            }
            WorkbenchCommand::ResetViewport
            | WorkbenchCommand::ZoomViewport { .. }
            | WorkbenchCommand::PanViewport(_)
            | WorkbenchCommand::ResizeBrushStart(_)
            | WorkbenchCommand::ResizeBrushEnd(_) => {
                self.reconcile_active_detail_viewport(cx);
            }
            _ => {}
        }
        if self.inspector_visible(cx)
            && (effect.selected_panel_changed
                || matches!(
                    command,
                    WorkbenchCommand::SelectPanel(_) | WorkbenchCommand::SelectAxis(_)
                ))
        {
            self.request_inspector(cx);
        }
    }

    pub(super) fn on_refresh(&mut self, _: &Refresh, _: &mut Window, cx: &mut Context<Self>) {
        self.session.update(cx, |session, session_cx| {
            session.transient_error = None;
            session.clear_active_reads();
            session.publish_snapshot();
            session_cx.notify();
        });
        self.refresh_all_sources(cx);
        cx.notify();
    }
    pub(super) fn on_toggle_project_sidebar(
        &mut self,
        _: &ToggleProjectSidebar,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.project_sidebar.update(cx, |sidebar, cx| {
            sidebar.visible = !sidebar.visible;
            sidebar.menu = None;
            sidebar.hovered_project = None;
            cx.notify();
        });
        self.interaction.update(cx, |interaction, cx| {
            if interaction.set_emphasized_run(None) {
                cx.notify();
            }
        });
        self.focus.focus(window);
        cx.notify();
    }
    pub(super) fn on_toggle_metric_sidebar(
        &mut self,
        _: &ToggleMetricSidebar,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace.update(cx, |workspace, cx| {
            workspace.metric_sidebar_compact = !workspace.metric_sidebar_compact;
            cx.notify();
        });
        self.sync_child_snapshots(cx);
        self.focus.focus(window);
        cx.notify();
    }
    pub(super) fn on_toggle_bottom_inspector(
        &mut self,
        _: &ToggleBottomInspector,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_toggle_inspector(cx) {
            self.focus.focus(window);
            return;
        }
        if self.inspector_visible(cx) {
            self.bottom_inspector.update(cx, |inspector, cx| {
                inspector.visible = false;
                cx.notify();
            });
        } else if self
            .session_snapshot(cx)
            .views
            .active()
            .selected_panel_id
            .is_some()
        {
            self.bottom_inspector.update(cx, |inspector, cx| {
                inspector.visible = true;
                cx.notify();
            });
            self.request_inspector(cx);
        }
        self.focus.focus(window);
        cx.notify();
    }
    pub(super) fn on_show_metric_inspector(
        &mut self,
        _: &ShowMetricInspector,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_toggle_inspector(cx) {
            self.focus.focus(window);
            return;
        }
        if let Some(panel_id) = self
            .session_snapshot(cx)
            .views
            .active()
            .selected_panel_id
            .clone()
        {
            self.show_metric_inspector(&panel_id, cx);
        }
        self.focus.focus(window);
    }

    fn can_toggle_inspector(&self, cx: &App) -> bool {
        let session = self.session_snapshot(cx);
        !session.sources.is_empty()
            && (self.inspector_visible(cx) || session.views.active().selected_panel_id.is_some())
    }
    pub(super) fn on_reset(&mut self, _: &ResetView, _: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |workspace, cx| {
            workspace.cancel_detail_refresh(cx);
        });
        self.dispatch_workbench_command(WorkbenchCommand::ResetViewport, cx);
        cx.notify();
    }
    pub(super) fn on_zoom_in(&mut self, _: &ZoomIn, _: &mut Window, cx: &mut Context<Self>) {
        self.zoom_from_keyboard(1.25, cx);
    }
    pub(super) fn on_zoom_out(&mut self, _: &ZoomOut, _: &mut Window, cx: &mut Context<Self>) {
        self.zoom_from_keyboard(0.8, cx);
    }
    pub(super) fn on_clear_locked_cursor(
        &mut self,
        _: &ClearLockedCursor,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.interaction.update(cx, |interaction, cx| {
            let changed = interaction.set_locked_cursor(None);
            if changed {
                cx.notify();
            }
            changed
        }) {
            cx.notify();
        }
    }
    pub(super) fn zoom_from_keyboard(&mut self, factor: f64, cx: &mut Context<Self>) {
        let Some(selected) = self
            .session_snapshot(cx)
            .views
            .active()
            .navigation
            .brush()
            .map(|brush| brush.selected())
        else {
            return;
        };
        let anchor = selected.start() + selected.span() / 2.;
        let mut preview = self.session_snapshot(cx).views.active().navigation.clone();
        if !preview.zoom_at(anchor, factor) {
            return;
        }
        self.dispatch_workbench_command(WorkbenchCommand::ZoomViewport { anchor, factor }, cx);
        self.workspace.update(cx, |workspace, cx| {
            workspace.schedule_detail_refresh(cx);
        });
    }
    pub(super) fn on_step(&mut self, _: &UseStep, _: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |workspace, cx| {
            workspace.axis_picker_open = false;
            cx.notify();
        });
        self.dispatch_workbench_command(WorkbenchCommand::SelectAxis(AlignmentAxis::Step), cx);
        cx.notify();
    }
    pub(super) fn available_metric_keys(&self, cx: &gpui::App) -> Vec<MetricKey> {
        let source_ids = self
            .active_visible_runs(cx)
            .into_iter()
            .map(|run| run.source_id)
            .collect::<HashSet<_>>();
        self.session_snapshot(cx)
            .sources
            .iter()
            .filter(|source| source_ids.contains(&source.source_id))
            .flat_map(|source| source.catalog.metric_keys.iter().cloned())
            .map(|metric| (metric.as_str().to_owned(), metric))
            .collect::<BTreeMap<_, _>>()
            .into_values()
            .collect()
    }
}
