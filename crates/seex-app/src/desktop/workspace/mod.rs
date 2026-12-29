use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::data::query::CurveAxis;
use crate::domain::RunRef;
use crate::workbench::panel_reads::MetricPanelId;
use gpui::{
    App, Context, EventEmitter, FocusHandle, IntoElement, ListAlignment, ListState, Render, Task,
    Window, div, list, prelude::*, px,
};
use seex::MetricKey;

use super::chart::HoverPoint;
use super::components::TextInput;
use super::interaction::InteractionSnapshot;
use super::session::SessionSnapshot;
use super::{ViewerApp, chart};

pub(crate) struct AnalysisWorkspace {
    pub metric_filter_focus: FocusHandle,
    pub metric_filter: gpui::Entity<TextInput>,
    pub metric_picker_open: bool,
    pub axis_picker_open: bool,
    pub metric_sidebar_compact: bool,
    pub overview_chart: gpui::Entity<chart::OverviewChart>,
    pub track_charts: HashMap<MetricPanelId, gpui::Entity<chart::DetailChart>>,
    pub track_hovers: HashMap<MetricPanelId, HoverPoint>,
    pub metric_scroll: ListState,
    pub metric_resize: Option<MetricResize>,
    pub track_viewport: TrackViewport,
    pub drag: Option<DragGesture>,
    pub zoom_task: Option<Task<()>>,
    pub metric_repaint_pending: bool,
    pub detail_refresh_token: u64,
    pub detail_refresh_pending: bool,
    snapshot: Option<Arc<SessionSnapshot>>,
    interaction: InteractionSnapshot,
    visible_runs: Vec<RunRef>,
    available_metrics: Vec<MetricKey>,
    sidebar_visible: bool,
    sidebar_width: gpui::Pixels,
}

#[derive(Clone, Debug)]
pub(crate) enum AnalysisWorkspaceEvent {
    Command(super::command::WorkbenchCommand),
    DismissOtherPopovers,
    ShowInspector(MetricPanelId),
    RequestDetail,
    VisibleCurvesChanged {
        details: Vec<MetricPanelId>,
        overviews: Vec<MetricPanelId>,
    },
    Interaction(WorkspaceInteractionEvent),
}

#[derive(Clone, Debug)]
pub(crate) enum WorkspaceInteractionEvent {
    RulerHover(Option<f64>),
    TrackPointerHover(Option<(MetricPanelId, f64)>),
    LockedCursor(Option<f64>),
}

impl EventEmitter<AnalysisWorkspaceEvent> for AnalysisWorkspace {}

impl AnalysisWorkspace {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let overview_chart = cx.new(|_| chart::OverviewChart::default());
        let metric_scroll = ListState::new(0, ListAlignment::Top, px(480.));
        let workspace = cx.entity().downgrade();
        metric_scroll.set_scroll_handler(move |event, _, cx| {
            let start = event.visible_range.start;
            let visible_len = event.visible_range.len();
            let workspace = workspace.clone();
            cx.defer(move |cx| {
                let _ = workspace.update(cx, |workspace, cx| {
                    workspace.update_track_viewport(start, visible_len, cx);
                });
            });
        });
        Self {
            metric_filter_focus: cx.focus_handle().tab_stop(true),
            metric_filter: cx.new(|_| TextInput::default()),
            metric_picker_open: false,
            axis_picker_open: false,
            metric_sidebar_compact: false,
            overview_chart,
            track_charts: HashMap::new(),
            track_hovers: HashMap::new(),
            metric_scroll,
            metric_resize: None,
            track_viewport: TrackViewport::default(),
            drag: None,
            zoom_task: None,
            metric_repaint_pending: false,
            detail_refresh_token: 0,
            detail_refresh_pending: false,
            snapshot: None,
            interaction: InteractionSnapshot::default(),
            visible_runs: Vec::new(),
            available_metrics: Vec::new(),
            sidebar_visible: true,
            sidebar_width: px(190.),
        }
    }

    pub(crate) fn sync(
        &mut self,
        snapshot: Arc<SessionSnapshot>,
        interaction: InteractionSnapshot,
        available_metrics: Vec<MetricKey>,
        sidebar_visible: bool,
        sidebar_width: gpui::Pixels,
    ) {
        let panel_count = snapshot.views.active().panels.len();
        self.visible_runs = snapshot.chart_runs().cloned().collect();
        self.snapshot = Some(snapshot);
        self.interaction = interaction;
        self.available_metrics = available_metrics;
        self.sidebar_visible = sidebar_visible;
        self.sidebar_width = sidebar_width;
        if self.metric_scroll.item_count() != panel_count {
            self.metric_scroll.reset(panel_count);
        }
    }

    fn active_navigation(&self) -> Option<&crate::domain::ViewNavigation> {
        self.snapshot
            .as_ref()
            .map(|snapshot| &snapshot.views.active().navigation)
    }

    fn curve_axis(&self) -> CurveAxis {
        self.active_navigation()
            .map_or(CurveAxis::Step, crate::domain::ViewNavigation::axis)
    }

    fn hover_cursor_axis(&self) -> Option<f64> {
        self.interaction.ruler_hover.or_else(|| {
            self.interaction
                .track_pointer_hover
                .as_ref()
                .map(|(_, axis)| *axis)
        })
    }
}

mod interaction;
mod overview;
mod ruler;
mod tracks;

pub(super) use ruler::*;
pub(super) use tracks::*;

impl ViewerApp {
    #[cfg(all(test, feature = "test-support"))]
    pub(crate) fn active_navigation(&self, cx: &App) -> crate::domain::ViewNavigation {
        self.session_snapshot(cx).views.active().navigation.clone()
    }

    pub(super) fn interaction_snapshot(&self, cx: &App) -> InteractionSnapshot {
        self.interaction.read(cx).snapshot()
    }
    pub(super) fn handle_workspace_event(
        &mut self,
        event: &AnalysisWorkspaceEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            AnalysisWorkspaceEvent::Command(command) => {
                self.dispatch_workbench_command(command.clone(), cx);
            }
            AnalysisWorkspaceEvent::DismissOtherPopovers => {
                self.project_sidebar.update(cx, |sidebar, cx| {
                    if sidebar.menu.take().is_some() {
                        cx.notify();
                    }
                });
                self.analysis_view_bar.update(cx, |bar, cx| {
                    if bar.menu.take().is_some() {
                        cx.notify();
                    }
                });
            }
            AnalysisWorkspaceEvent::ShowInspector(panel_id) => {
                self.show_metric_inspector(panel_id, cx);
            }
            AnalysisWorkspaceEvent::RequestDetail => self.request_panel_curves(cx),
            AnalysisWorkspaceEvent::VisibleCurvesChanged { details, overviews } => {
                self.retain_active_panel_curves(details, overviews, cx);
                self.sync_child_snapshots(cx);
            }
            AnalysisWorkspaceEvent::Interaction(interaction_event) => {
                let (changed, hovered_panel_changed) =
                    self.interaction.update(cx, |interaction, interaction_cx| {
                        let hovered_panel_changed = match interaction_event {
                            WorkspaceInteractionEvent::TrackPointerHover(hover) => {
                                interaction.track_pointer_panel()
                                    != hover.as_ref().map(|(panel_id, _)| panel_id)
                            }
                            WorkspaceInteractionEvent::RulerHover(_)
                            | WorkspaceInteractionEvent::LockedCursor(_) => false,
                        };
                        let changed = match interaction_event {
                            WorkspaceInteractionEvent::RulerHover(axis) => {
                                interaction.set_ruler_hover(*axis)
                            }
                            WorkspaceInteractionEvent::TrackPointerHover(hover) => {
                                interaction.set_track_pointer_hover(hover.clone())
                            }
                            WorkspaceInteractionEvent::LockedCursor(axis) => {
                                interaction.set_locked_cursor(*axis)
                            }
                        };
                        if changed {
                            interaction_cx.notify();
                        }
                        (changed, hovered_panel_changed)
                    });
                if hovered_panel_changed
                    && matches!(
                        interaction_event,
                        WorkspaceInteractionEvent::TrackPointerHover(Some(_))
                    )
                {
                    self.request_panel_curves(cx);
                }
                if changed {
                    cx.notify();
                }
            }
        }
    }
}

impl AnalysisWorkspace {
    fn render_metric_workspace(&mut self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let theme = super::theme::ViewerTheme::for_appearance(window.appearance());
        let Some(session) = self.snapshot.clone() else {
            return div();
        };
        let selected = session
            .views
            .active()
            .panels
            .iter()
            .map(|panel| panel.metric_key.clone())
            .collect::<HashSet<_>>();
        let available = self.available_metrics.clone();
        let metric_picker = self.render_metric_picker(available, &selected, theme, cx);
        let axis_picker = self.render_axis_picker(theme, cx);
        let metric_sidebar_width = self.metric_sidebar_width(theme);
        let timeline = self.render_overview(theme, cx);
        let ruler = self.render_ruler(window, cx);
        let interaction = self.interaction.clone();
        let cursor_layer = self
            .active_navigation()
            .and_then(|navigation| navigation.brush())
            .map(|brush| {
                div()
                    .id("metric-cursor-overlay")
                    .debug_selector(|| "metric-cursor-overlay".to_owned())
                    .absolute()
                    .left(metric_sidebar_width)
                    .right_0()
                    .top_0()
                    .bottom_0()
                    .child(
                        chart::cursor_canvas(
                            None,
                            brush.selected(),
                            self.hover_cursor_axis(),
                            interaction.locked_cursor,
                            false,
                        )
                        .absolute()
                        .size_full(),
                    )
            });
        let scroll = self.metric_scroll.clone();
        let workspace = cx.entity().downgrade();
        let viewport_sync_pending = Cell::new(false);
        div()
            .flex_1()
            .h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                div()
                    .id("brush-row")
                    .debug_selector(|| "brush-row".to_owned())
                    .h(px(BRUSH_ROW_HEIGHT))
                    .flex()
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(theme.colors.border)
                    .child(
                        div()
                            .id("brush-controls")
                            .debug_selector(|| "brush-controls".to_owned())
                            .w(metric_sidebar_width)
                            .h_full()
                            .flex_shrink_0()
                            .px_1()
                            .pt(px(BRUSH_CONTENT_TOP_PADDING))
                            .bg(theme.colors.panel)
                            .border_r_1()
                            .border_color(theme.colors.border)
                            .relative()
                            .flex()
                            .items_start()
                            .justify_between()
                            .child(axis_picker)
                            .child(metric_picker),
                    )
                    .child(div().h_full().flex_1().child(timeline)),
            )
            .child(
                div()
                    .h(px(28.))
                    .flex_shrink_0()
                    .flex()
                    .border_b_1()
                    .border_color(theme.colors.border)
                    .child(ruler),
            )
            .child(
                div()
                    .id("metric-track-scroll")
                    .debug_selector(|| "metric-track-scroll".to_owned())
                    .relative()
                    .flex_1()
                    .overflow_hidden()
                    .child(
                        list(scroll, move |index, _, cx| {
                            if !viewport_sync_pending.replace(true) {
                                let workspace = workspace.clone();
                                cx.defer(move |cx| {
                                    let _ = workspace.update(cx, |workspace, cx| {
                                        workspace.sync_track_viewport_from_layout(cx);
                                    });
                                });
                            }
                            workspace
                                .upgrade()
                                .map_or_else(div, |entity| {
                                    entity.read(cx).render_metric_row(
                                        index,
                                        workspace.clone(),
                                        theme,
                                        cx,
                                    )
                                })
                                .into_any_element()
                        })
                        .size_full(),
                    )
                    .children(cursor_layer),
            )
    }
}

impl Render for AnalysisWorkspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_metric_workspace(window, cx)
    }
}
