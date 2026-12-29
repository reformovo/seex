use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;

use crate::data::query::CurveSnapshot;
use crate::data::worker::ReadKind;
use crate::domain::RunRef;
use crate::workbench::MetricPanel;
use crate::workbench::panel_reads::{MetricPanelId, PanelReadRequest};
use gpui::{
    App, Context, Corner, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ScrollWheelEvent, SharedString, WeakEntity, Window, anchored, deferred, div, point, prelude::*,
    px,
};
use seex::{AlignmentViewport, MetricKey};

use super::super::chart;
use super::super::command::WorkbenchCommand;
use super::super::components::{self, IconName, ResizeEdge, TextInput, resize_handle};
use super::{baseline_delta, hover_value_label, track_chart_frame, track_tooltip_width};

pub(crate) const METRIC_TRACK_VERTICAL_PADDING: f32 = 4.;
pub(crate) const BRUSH_ROW_HEIGHT: f32 = 40.;
pub(crate) const BRUSH_CONTENT_TOP_PADDING: f32 = 6.;
const MAX_PENDING_OVERVIEWS: usize = 4;

#[derive(Clone, Debug)]
pub(crate) enum DragGesture {
    BrushStart,
    BrushEnd,
    BrushWindow {
        last_axis: f64,
    },
    Ruler {
        origin_x: f64,
        last_x: f64,
        moved: bool,
    },
    Detail {
        panel_id: MetricPanelId,
        origin_x: f64,
        last_x: f64,
        moved: bool,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct MetricResize {
    pub panel_id: MetricPanelId,
    pub start_y: gpui::Pixels,
    pub start_height: f32,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct TrackViewport {
    pub visible: Range<usize>,
    pub overview: Range<usize>,
}

impl TrackViewport {
    pub(crate) fn panel_reads(
        &self,
        view: &crate::workbench::AnalysisView,
        runs: &[RunRef],
        hovered: Option<&MetricPanelId>,
        defer_detail: bool,
    ) -> Vec<(MetricPanelId, PanelReadRequest)> {
        if self.visible.is_empty() || runs.is_empty() {
            return Vec::new();
        }
        let selected = view.selected_panel_id.as_ref();
        let mut panels = view
            .panels
            .iter()
            .enumerate()
            .filter(|(index, panel)| {
                self.overview.contains(index) || selected == Some(&panel.panel_id)
            })
            .collect::<Vec<_>>();
        panels.sort_by_key(|(index, panel)| {
            (
                hovered != Some(&panel.panel_id),
                selected != Some(&panel.panel_id),
                !self.visible.contains(index),
            )
        });
        let mut pending = panels
            .iter()
            .filter(|(_, panel)| panel.is_pending(ReadKind::Overview))
            .count();
        let axis = view.navigation.axis();
        let mut requests = Vec::new();
        for (_, panel) in &panels {
            if pending >= MAX_PENDING_OVERVIEWS {
                break;
            }
            if panel.is_pending(ReadKind::Overview) {
                continue;
            }
            // One panel request, split by source by the coordinator. Already loaded
            // Runs survive changes to selection, visibility and ordering.
            let missing = runs
                .iter()
                .filter(|run| !panel.overview_coverage.contains(*run))
                .cloned()
                .collect::<Vec<_>>();
            if !missing.is_empty() {
                requests.push((
                    panel.panel_id.clone(),
                    PanelReadRequest::Overview {
                        metric_key: panel.metric_key.clone(),
                        runs: missing,
                        axis,
                    },
                ));
                pending += 1;
            }
        }
        if pending > 0 || defer_detail {
            return requests;
        }
        if let Some(viewport) = view.navigation.selected_viewport() {
            for (index, panel) in panels {
                if !self.visible.contains(&index) {
                    continue;
                }
                let Some(overview) = &panel.overview else {
                    continue;
                };
                // Coverage also records failed attempts. Only refine actual results.
                let loaded = runs
                    .iter()
                    .filter(|run| overview.curve(run).is_some())
                    .cloned()
                    .collect::<Vec<_>>();
                if !loaded.is_empty() && panel_detail_needs_query(panel, viewport, &loaded) {
                    requests.push((
                        panel.panel_id.clone(),
                        PanelReadRequest::Detail {
                            metric_key: panel.metric_key.clone(),
                            runs: loaded,
                            axis,
                            viewport,
                        },
                    ));
                }
            }
        }
        requests
    }
}

struct MetricTrackTooltip {
    x: gpui::Pixels,
    y: gpui::Pixels,
    align_left: bool,
    color_index: usize,
    label: String,
}

fn snapshot_has_density(
    snapshot: &CurveSnapshot,
    viewport: AlignmentViewport,
    visible_runs: &[RunRef],
) -> bool {
    visible_runs.iter().all(|run| {
        let Some(curve) = snapshot.curve(run) else {
            return false;
        };
        !curve.downsampled()
            || curve.chart_series.as_ref().is_none_or(|series| {
                series
                    .points()
                    .iter()
                    .filter(|point| {
                        point.x >= viewport.start() as f64 && point.x <= viewport.end() as f64
                    })
                    .count()
                    >= seex::MAX_CHART_POINTS
            })
    })
}

pub(crate) fn panel_detail_needs_query(
    panel: &MetricPanel,
    viewport: AlignmentViewport,
    visible_runs: &[RunRef],
) -> bool {
    if panel.is_pending(ReadKind::Detail)
        || panel
            .detail_request
            .as_ref()
            .is_some_and(|(requested, runs)| {
                *requested == viewport && visible_runs.iter().all(|run| runs.contains(run))
            })
    {
        return false;
    }
    let covers = |snapshot: &std::sync::Arc<CurveSnapshot>| {
        snapshot_has_density(snapshot, viewport, visible_runs)
    };
    !(panel.detail_covers(viewport) && panel.detail.as_ref().is_some_and(covers)
        || panel.overview.as_ref().is_some_and(covers))
}

impl super::AnalysisWorkspace {
    #[cfg(all(test, feature = "test-support"))]
    pub(crate) fn metric_row_counts(&self, panel_id: &MetricPanelId) -> Option<(usize, usize)> {
        let panel = self.snapshot.as_ref()?.views.active_panel(panel_id)?;
        let frame = self.track_frame(panel);
        Some((
            self.visible_runs.len(),
            drawable_run_count(
                frame.as_ref().map(|frame| frame.snapshot.as_ref()),
                &self.visible_runs,
            ),
        ))
    }

    pub(crate) fn reset_metric_track_schedule(&mut self, cx: &mut Context<Self>) {
        let panel_count = self
            .snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.views.active().panels.len());
        self.metric_scroll.reset(panel_count);
        self.track_viewport = TrackViewport::default();
        cx.notify();
    }

    pub(crate) fn update_track_viewport(
        &mut self,
        start: usize,
        visible_len: usize,
        cx: &mut Context<Self>,
    ) {
        let panel_count = self
            .snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.views.active().panels.len());
        let start = start.min(panel_count);
        let visible = start..start.saturating_add(visible_len).min(panel_count);
        let current = &self.track_viewport;
        let scrolls_down = current.visible.is_empty()
            || visible.start > current.visible.start
            || (visible.start == current.visible.start
                && current.overview.start >= current.visible.start);
        let overview = if visible.is_empty() {
            Range::default()
        } else if scrolls_down {
            visible.start..visible.end.saturating_add(2).min(panel_count)
        } else {
            visible.start.saturating_sub(2)..visible.end
        };
        let next = TrackViewport { visible, overview };
        if self.track_viewport == next {
            return;
        }
        let (visible_panel_ids, mut overview_panel_ids) = self
            .snapshot
            .as_ref()
            .map(|snapshot| {
                let view = snapshot.views.active();
                let visible = view.panels[next.visible.clone()]
                    .iter()
                    .map(|panel| panel.panel_id.clone())
                    .collect::<Vec<_>>();
                let overview = view.panels[next.overview.clone()]
                    .iter()
                    .map(|panel| panel.panel_id.clone())
                    .collect::<Vec<_>>();
                (visible, overview)
            })
            .unwrap_or_default();
        if let Some(selected) = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.views.active().selected_panel_id.clone())
            && !overview_panel_ids.contains(&selected)
        {
            overview_panel_ids.push(selected);
        }
        self.track_viewport = next;
        cx.emit(super::AnalysisWorkspaceEvent::VisibleCurvesChanged {
            details: visible_panel_ids,
            overviews: overview_panel_ids,
        });
        cx.notify();
    }

    pub(crate) fn sync_track_viewport_from_layout(&mut self, cx: &mut Context<Self>) {
        let panel_count = self
            .snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.views.active().panels.len());
        let viewport = self.metric_scroll.viewport_bounds();
        if panel_count == 0 || viewport.size.height <= gpui::Pixels::ZERO {
            return;
        }
        let mut visible: Option<Range<usize>> = None;
        for index in self.metric_scroll.logical_scroll_top().item_ix..panel_count {
            let Some(bounds) = self.metric_scroll.bounds_for_item(index) else {
                break;
            };
            if bounds.top() >= viewport.bottom() {
                break;
            }
            if bounds.bottom() > viewport.top() {
                visible = Some(match visible {
                    Some(range) => range.start..index + 1,
                    None => index..index + 1,
                });
            }
        }
        let visible = visible.unwrap_or_default();
        self.update_track_viewport(visible.start, visible.len(), cx);
    }

    pub(crate) fn metric_sidebar_width(
        &self,
        theme: super::super::theme::ViewerTheme,
    ) -> gpui::Pixels {
        if self.metric_sidebar_compact {
            px(48.)
        } else {
            theme.spacing.sidebar_width
        }
    }

    fn select_metric(&mut self, metric_key: MetricKey, cx: &mut Context<Self>) {
        self.metric_picker_open = false;
        self.metric_filter.update(cx, |input, _| input.clear());
        cx.emit(super::AnalysisWorkspaceEvent::Command(
            WorkbenchCommand::SelectMetric(metric_key),
        ));
        cx.notify();
    }

    fn set_metric_picker_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.metric_picker_open = open;
        self.axis_picker_open = false;
        self.metric_filter.update(cx, |input, _| input.clear());
        cx.emit(super::AnalysisWorkspaceEvent::DismissOtherPopovers);
        if open {
            self.metric_filter_focus.focus(window);
        }
        cx.notify();
    }

    pub(super) fn dismiss_popovers(&mut self, cx: &mut Context<Self>) -> bool {
        let dismissed = self.metric_picker_open || self.axis_picker_open;
        self.metric_picker_open = false;
        self.axis_picker_open = false;
        dismissed.then(|| cx.notify()).is_some()
    }

    pub(crate) fn begin_metric_resize(
        &mut self,
        panel_id: MetricPanelId,
        event: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) {
        let Some(start_height) = self.snapshot.as_ref().and_then(|snapshot| {
            snapshot
                .views
                .active_panel(&panel_id)
                .map(|panel| panel.row_height)
        }) else {
            return;
        };
        self.metric_resize = Some(MetricResize {
            panel_id,
            start_y: event.position.y,
            start_height,
        });
        cx.stop_propagation();
        cx.notify();
    }
    pub(crate) fn move_metric_resize(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(resize) = self.metric_resize.clone() else {
            return;
        };
        let height = resize.start_height + f32::from(event.position.y - resize.start_y);
        cx.emit(super::AnalysisWorkspaceEvent::Command(
            WorkbenchCommand::ResizeMetric {
                panel_id: resize.panel_id,
                height,
            },
        ));
        cx.notify();
    }
    pub(crate) fn finish_metric_resize(&mut self, cx: &mut Context<Self>) {
        if self.metric_resize.take().is_some() {
            cx.notify();
        }
    }
    pub(crate) fn remove_metric_panel(&mut self, panel_id: &MetricPanelId, cx: &mut Context<Self>) {
        cx.emit(super::AnalysisWorkspaceEvent::Command(
            WorkbenchCommand::RemoveMetric(panel_id.clone()),
        ));
        cx.notify();
    }
    pub(crate) fn on_metric_filter_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let metric_filter = self.metric_filter.clone();
        let filter_empty = metric_filter.read(cx).text().is_empty();
        match event.keystroke.key.as_str() {
            "escape" if filter_empty => {
                self.metric_picker_open = false;
                self.metric_filter_focus.focus(window);
            }
            "escape" => {
                metric_filter.update(cx, |input, _| {
                    input.clear();
                });
            }
            _ if metric_filter.update(cx, |input, cx| {
                let handled = input.edit(event).handled;
                if handled {
                    cx.notify();
                }
                handled
            }) => {}
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }
    pub(crate) fn render_metric_picker(
        &mut self,
        available: Vec<MetricKey>,
        selected: &HashSet<MetricKey>,
        theme: super::super::theme::ViewerTheme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let available = available
            .into_iter()
            .filter(|metric| !selected.contains(metric))
            .collect::<Vec<_>>();
        let metric_filter_entity = self.metric_filter.clone();
        let filter_focus = self.metric_filter_focus.clone();
        let picker_open = self.metric_picker_open;
        let metric_filter = metric_filter_entity.read(cx).text().to_owned();
        let query = metric_filter.trim().to_lowercase();
        let candidates = available
            .iter()
            .filter(|metric| query.is_empty() || metric.as_str().to_lowercase().contains(&query))
            .cloned()
            .collect::<Vec<_>>();
        let mut picker = div().relative().flex().items_center().child(
            components::top_bar_icon_button("add-metric", theme, picker_open, false)
                .size(theme.spacing.control_height)
                .debug_selector(|| "add-metric".to_owned())
                .tooltip(components::label_tooltip("Add Metric", theme))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.set_metric_picker_open(!picker_open, window, cx);
                        cx.stop_propagation();
                    }),
                )
                .on_click(cx.listener(move |this, event, window, cx| {
                    if matches!(event, gpui::ClickEvent::Keyboard(_)) {
                        this.set_metric_picker_open(!picker_open, window, cx);
                    }
                }))
                .child(components::icon(IconName::Plus, theme)),
        );
        if picker_open {
            picker = picker.child(
                div().absolute().top_0().left_0().child(deferred(
                    anchored()
                        .anchor(Corner::TopLeft)
                        .snap_to_window_with_margin(px(8.))
                        .offset(point(
                            px(0.),
                            px(BRUSH_ROW_HEIGHT - BRUSH_CONTENT_TOP_PADDING + 4.),
                        ))
                        .child(
                            components::popover(theme)
                                .id("metric-picker")
                                .debug_selector(|| "metric-picker".to_owned())
                                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                    if this.dismiss_popovers(cx) {
                                        cx.notify();
                                    }
                                }))
                                .w(px(180.))
                                .max_h(px(280.))
                                .p_1()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .text_xs()
                                .child(
                                    div()
                                        .id("metric-filter")
                                        .debug_selector(|| "metric-filter".to_owned())
                                        .track_focus(&filter_focus)
                                        .relative()
                                        .h(theme.spacing.control_height)
                                        .px_2()
                                        .border_1()
                                        .border_color(theme.colors.border)
                                        .rounded(theme.spacing.corner_radius)
                                        .flex()
                                        .items_center()
                                        .cursor_text()
                                        .on_key_down(cx.listener(Self::on_metric_filter_key))
                                        .text_color(if metric_filter.is_empty() {
                                            theme.colors.text_muted
                                        } else {
                                            theme.colors.text
                                        })
                                        .child(if metric_filter.is_empty() {
                                            "Filter available metrics".to_owned()
                                        } else {
                                            metric_filter.clone()
                                        })
                                        .child(TextInput::cursor_target(
                                            metric_filter_entity.clone(),
                                            filter_focus.clone(),
                                            px(8.),
                                        )),
                                )
                                .child(
                                    div()
                                        .id("metric-candidates")
                                        .debug_selector(|| "metric-candidates".to_owned())
                                        .max_h(px(220.))
                                        .overflow_y_scroll()
                                        .flex()
                                        .flex_col()
                                        .children(candidates.iter().map(|metric| {
                                            let action_metric = metric.clone();
                                            div()
                                                .id(SharedString::from(format!(
                                                    "metric-candidate:{}",
                                                    metric.as_str()
                                                )))
                                                .debug_selector({
                                                    let metric = metric.clone();
                                                    move || {
                                                        format!(
                                                            "metric-candidate:{}",
                                                            metric.as_str()
                                                        )
                                                    }
                                                })
                                                .h(px(24.))
                                                .flex_none()
                                                .px_2()
                                                .rounded(theme.spacing.corner_radius)
                                                .flex()
                                                .items_center()
                                                .cursor_pointer()
                                                .hover(|style| style.bg(theme.colors.element_hover))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.select_metric(action_metric.clone(), cx);
                                                }))
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .child(metric.as_str().to_owned())
                                        }))
                                        .children(candidates.is_empty().then(|| {
                                            div()
                                                .h(px(24.))
                                                .px_2()
                                                .flex()
                                                .items_center()
                                                .text_color(theme.colors.text_muted)
                                                .child("No matching metrics")
                                        })),
                                ),
                        ),
                )),
            );
        }
        picker
    }
}

impl super::AnalysisWorkspace {
    pub(crate) fn sync_interaction(
        &mut self,
        interaction: super::InteractionSnapshot,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.interaction == interaction {
            return false;
        }
        let emphasized_changed = self.interaction.emphasized_run != interaction.emphasized_run;
        self.interaction = interaction;
        if emphasized_changed {
            self.sync_track_charts(cx);
        }
        cx.notify();
        emphasized_changed
    }

    pub(crate) fn scheduled_panel_reads(
        &self,
        session: &super::SessionSnapshot,
    ) -> Vec<(MetricPanelId, PanelReadRequest)> {
        self.track_viewport.panel_reads(
            session.views.active(),
            &session.requestable_runs(),
            self.interaction
                .track_pointer_hover
                .as_ref()
                .map(|(panel_id, _)| panel_id),
            self.detail_refresh_pending,
        )
    }

    fn track_frame(&self, panel: &MetricPanel) -> Option<super::TrackChartFrame> {
        let selected = self
            .active_navigation()?
            .brush()
            .map(|brush| brush.selected());
        track_chart_frame(panel, selected, &self.visible_runs)
    }

    fn track_tooltip(
        &self,
        panel_id: &MetricPanelId,
        snapshot: &CurveSnapshot,
        chart: &gpui::Entity<chart::DetailChart>,
        cx: &App,
    ) -> Option<MetricTrackTooltip> {
        let session = self.snapshot.as_ref()?;
        let view = session.views.active();
        let baseline = view
            .baseline
            .as_ref()
            .filter(|run| self.visible_runs.contains(run));
        let (hover, axis) = if let Some(run) = self
            .interaction
            .emphasized_run
            .as_ref()
            .filter(|run| self.visible_runs.contains(run))
        {
            let axis = self.interaction.locked_cursor?;
            let point = chart
                .read(cx)
                .points_at_axis(axis)
                .into_iter()
                .find(|hover| &hover.run_ref == run)?;
            (point, axis)
        } else if let Some(hover) = self.track_hovers.get(panel_id) {
            (
                hover.clone(),
                self.hover_cursor_axis().unwrap_or(hover.axis_value as f64),
            )
        } else {
            let axis = self.interaction.ruler_hover?;
            let point = chart
                .read(cx)
                .points_at_axis(axis)
                .into_iter()
                .min_by_key(|hover| {
                    (
                        baseline != Some(&hover.run_ref),
                        !view.pinned_runs.contains(&hover.run_ref),
                    )
                })?;
            (point, axis)
        };
        let delta = baseline.and_then(|baseline| baseline_delta(snapshot, baseline, &hover, axis));
        let run_name = snapshot.curve(&hover.run_ref)?.run.name.as_str();
        Some(MetricTrackTooltip {
            x: hover.canvas_position.x,
            y: px(METRIC_TRACK_VERTICAL_PADDING) + hover.canvas_position.y,
            align_left: hover.align_left,
            color_index: chart::series_color_index(&hover.run_ref),
            label: hover_value_label(self.curve_axis(), &hover, delta, run_name),
        })
    }
}

pub(crate) fn drawable_run_count(
    snapshot: Option<&CurveSnapshot>,
    visible_runs: &[RunRef],
) -> usize {
    snapshot.map_or(0, |snapshot| {
        snapshot
            .series
            .iter()
            .filter(|series| {
                visible_runs.contains(&series.run_ref)
                    && series
                        .chart_series
                        .as_ref()
                        .is_some_and(|chart| !chart.points().is_empty())
            })
            .count()
    })
}

pub(crate) fn metric_metadata(
    panel: &MetricPanel,
    runs: &[RunRef],
    snapshot: Option<&CurveSnapshot>,
) -> String {
    let resolved = runs
        .iter()
        .filter(|run| panel.overview_coverage.contains(*run))
        .count();
    let counts = format!("{resolved}/{} runs", runs.len());
    if resolved < runs.len() || panel.is_pending(ReadKind::Overview) {
        return format!("{counts} · loading");
    }
    if panel.is_pending(ReadKind::Detail) {
        return format!("{counts} · refining");
    }
    let Some(snapshot) = snapshot else {
        return counts;
    };
    if snapshot
        .series
        .iter()
        .any(|curve| runs.contains(&curve.run_ref) && curve.downsampled())
    {
        return format!("{counts} · sampled");
    }
    let drawable = drawable_run_count(Some(snapshot), runs);
    format!("{counts} · {drawable} drawable")
}

fn empty_metric_chart(panel_id: &MetricPanelId) -> gpui::Div {
    let panel_id = panel_id.clone();
    div()
        .debug_selector(move || format!("empty-metric-chart:{}", panel_id.as_str()))
        .size_full()
}

impl super::AnalysisWorkspace {
    pub(super) fn render_metric_row(
        &self,
        index: usize,
        workspace: WeakEntity<Self>,
        theme: super::super::theme::ViewerTheme,
        cx: &App,
    ) -> gpui::Div {
        let Some(view) = self.snapshot.as_ref().map(|session| session.views.active()) else {
            return div();
        };
        let Some(panel) = view.panels.get(index) else {
            return div();
        };
        let row_height = px(panel.row_height);
        let panel_id = panel.panel_id.clone();
        let remove_id = panel_id.clone();
        let select_id = panel_id.clone();
        let drag_id = panel_id.clone();
        let finish_id = panel_id.clone();
        let resize_id = panel_id.clone();
        let resizing = self
            .metric_resize
            .as_ref()
            .is_some_and(|resize| resize.panel_id == panel_id);
        let selected = view.selected_panel_id.as_ref() == Some(&panel_id);
        let frame = self.track_frame(panel);
        let metadata = metric_metadata(
            panel,
            &self.visible_runs,
            frame.as_ref().map(|frame| frame.snapshot.as_ref()),
        );
        let chart = self.track_charts.get(&panel_id);
        let tooltip = chart
            .zip(frame.as_ref())
            .and_then(|(chart, frame)| self.track_tooltip(&panel_id, &frame.snapshot, chart, cx));
        let track = Self::render_metric_track(panel, chart, tooltip, workspace.clone(), theme);
        let metric_sidebar_width = self.metric_sidebar_width(theme);
        let select_workspace = workspace.clone();
        let remove_workspace = workspace.clone();
        let drag_workspace = workspace.clone();
        let move_workspace = workspace.clone();
        let click_workspace = workspace.clone();
        let up_workspace = workspace.clone();
        let up_out_workspace = workspace.clone();
        let resize_workspace = workspace;
        div()
            .relative()
            .flex()
            .w_full()
            .h(row_height)
            .min_h(row_height)
            .border_b_1()
            .border_color(theme.colors.transparent)
            .child(
                div()
                    .id(SharedString::from(format!(
                        "metric-sidebar-row:{}",
                        panel_id.as_str()
                    )))
                    .debug_selector({
                        let panel_id = panel_id.clone();
                        move || format!("metric-sidebar-row:{}", panel_id.as_str())
                    })
                    .w(metric_sidebar_width)
                    .h_full()
                    .flex_shrink_0()
                    .flex()
                    .items_start()
                    .justify_between()
                    .px_2()
                    .py_1()
                    .bg(if selected {
                        theme.colors.element_active
                    } else {
                        theme.colors.panel
                    })
                    .border_r_1()
                    .border_color(theme.colors.border)
                    .cursor_pointer()
                    .on_click(move |_, _, cx| {
                        let _ = select_workspace.update(cx, |_, cx| {
                            cx.emit(super::AnalysisWorkspaceEvent::ShowInspector(
                                select_id.clone(),
                            ));
                        });
                    })
                    .child(
                        div()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .gap_0()
                            .text_sm()
                            .child(panel.metric_key.as_str().to_owned())
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "metric-metadata:{}",
                                        panel_id.as_str()
                                    )))
                                    .debug_selector({
                                        let panel_id = panel_id.clone();
                                        move || format!("metric-metadata:{}", panel_id.as_str())
                                    })
                                    .text_xs()
                                    .text_color(theme.colors.text_muted)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(metadata),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "remove-metric:{}",
                                panel_id.as_str()
                            )))
                            .size(px(20.))
                            .flex_none()
                            .border_1()
                            .border_color(theme.colors.transparent)
                            .rounded(theme.spacing.corner_radius)
                            .flex()
                            .items_center()
                            .justify_center()
                            .opacity(0.62)
                            .hover(|style| style.opacity(1.))
                            .tab_index(0)
                            .focus(|style| style.opacity(1.))
                            .tooltip(components::label_tooltip("Remove Metric", theme))
                            .cursor_pointer()
                            .on_click(move |_, _, cx| {
                                let _ = remove_workspace.update(cx, |workspace, cx| {
                                    workspace.remove_metric_panel(&remove_id, cx);
                                    cx.stop_propagation();
                                });
                            })
                            .child(components::icon(IconName::Close, theme)),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!(
                        "metric-track:{}",
                        panel_id.as_str()
                    )))
                    .debug_selector(move || format!("metric-track:{}", panel_id.as_str()))
                    .flex_1()
                    .h_full()
                    .overflow_hidden()
                    .bg(theme.colors.window)
                    .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, _, cx| {
                        let _ = drag_workspace.update(cx, |workspace, cx| {
                            workspace.begin_track_drag(drag_id.clone(), event, cx);
                        });
                    })
                    .on_mouse_move(move |event: &MouseMoveEvent, _, cx| {
                        if event.dragging() {
                            let _ = move_workspace.update(cx, |workspace, cx| {
                                workspace.move_detail_drag(event, cx);
                            });
                        }
                    })
                    .on_click(move |event, _, cx| {
                        let _ = click_workspace.update(cx, |workspace, cx| {
                            workspace.finish_track_click(&finish_id, event, cx);
                        });
                    })
                    .on_mouse_up(MouseButton::Left, move |_: &MouseUpEvent, _, cx| {
                        let _ = up_workspace.update(cx, |workspace, cx| {
                            workspace.finish_moved_track_drag(cx);
                        });
                    })
                    .on_mouse_up_out(MouseButton::Left, move |_: &MouseUpEvent, _, cx| {
                        let _ = up_out_workspace.update(cx, |workspace, cx| {
                            workspace.finish_moved_track_drag(cx);
                        });
                    })
                    .child(track),
            )
            .child(
                resize_handle(
                    SharedString::from(format!("metric-resize:{}", resize_id.as_str())),
                    theme,
                    resizing,
                    ResizeEdge::Bottom,
                )
                .debug_selector({
                    let resize_id = resize_id.clone();
                    move || format!("metric-resize:{}", resize_id.as_str())
                })
                .on_mouse_down(
                    MouseButton::Left,
                    move |event: &MouseDownEvent, _, cx| {
                        let _ = resize_workspace.update(cx, |workspace, cx| {
                            workspace.begin_metric_resize(resize_id.clone(), event, cx);
                        });
                    },
                ),
            )
    }
    fn render_metric_track(
        panel: &MetricPanel,
        chart: Option<&gpui::Entity<chart::DetailChart>>,
        tooltip: Option<MetricTrackTooltip>,
        workspace: WeakEntity<Self>,
        theme: super::super::theme::ViewerTheme,
    ) -> gpui::Div {
        let panel_id = panel.panel_id.clone();
        let Some(chart) = chart.cloned() else {
            let message = if panel.is_pending(ReadKind::Detail) {
                Some("Loading viewport…")
            } else if panel.is_pending(ReadKind::Overview) {
                Some("Loading metric extent…")
            } else {
                None
            };
            let Some(message) = message else {
                return empty_metric_chart(&panel_id);
            };
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(theme.colors.text_muted)
                .child(message);
        };
        let hit_panel = panel_id.clone();
        let zoom_panel = panel_id.clone();
        let leave_panel = panel_id.clone();
        let hover_workspace = workspace.clone();
        let zoom_workspace = workspace.clone();
        let leave_workspace = workspace;
        let callout_panel = panel_id.clone();
        let tooltip = tooltip.map(move |tooltip| {
            let x = tooltip.x;
            let y = tooltip.y;
            let align_left = tooltip.align_left;
            let height = px(22.);
            let width = px(track_tooltip_width([tooltip.label.as_str()]));
            let arrow_width = px(9.);
            let total_width = width + arrow_width;
            let top = (y - height / 2.)
                .max(px(0.))
                .min((px(panel.row_height) - height).max(px(0.)));
            let left = if align_left {
                (x - total_width).max(px(0.))
            } else {
                x
            };
            div()
                .id(SharedString::from(format!(
                    "track-hover-callout:{}",
                    callout_panel.as_str()
                )))
                .debug_selector(|| "track-hover-callout".to_owned())
                .absolute()
                .left(left)
                .top(top)
                .w(total_width)
                .h(height)
                .text_color(theme.colors.text)
                .child(
                    chart::callout_shell(
                        align_left,
                        y - top,
                        theme.colors.surface,
                        theme.colors.text_muted,
                    )
                    .absolute()
                    .inset_0(),
                )
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .when(align_left, |content| content.left_0().right(arrow_width))
                        .when(!align_left, |content| content.left(arrow_width).right_0())
                        .px_2()
                        .child(
                            div()
                                .h_full()
                                .min_w(px(0.))
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_xs()
                                .child(
                                    div()
                                        .debug_selector(|| "track-tooltip-color".to_owned())
                                        .size(px(7.))
                                        .flex_none()
                                        .rounded(px(3.5))
                                        .bg(theme.colors.series_color(tooltip.color_index)),
                                )
                                .child(
                                    div()
                                        .debug_selector(|| "track-tooltip-label".to_owned())
                                        .flex_1()
                                        .min_w(px(0.))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .child(tooltip.label),
                                ),
                        ),
                )
        });
        div()
            .relative()
            .size_full()
            .py(px(METRIC_TRACK_VERTICAL_PADDING))
            .child(
                div()
                    .id(SharedString::from(format!(
                        "metric-canvas:{}",
                        panel_id.as_str()
                    )))
                    .debug_selector({
                        let panel_id = panel_id.clone();
                        move || format!("metric-canvas:{}", panel_id.as_str())
                    })
                    .size_full()
                    .cursor_crosshair()
                    .child(chart::cached_detail_chart(chart))
                    .on_mouse_move(move |event: &MouseMoveEvent, _, cx| {
                        if !event.dragging() {
                            let _ = hover_workspace.update(cx, |workspace, cx| {
                                workspace.update_track_hover(&hit_panel, event, cx);
                            });
                        }
                    })
                    .on_scroll_wheel(move |event: &ScrollWheelEvent, _, cx| {
                        let _ = zoom_workspace.update(cx, |workspace, cx| {
                            workspace.zoom_track(&zoom_panel, event, cx);
                        });
                    })
                    .on_hover(move |hovered, _, cx| {
                        if !hovered {
                            let _ = leave_workspace.update(cx, |workspace, cx| {
                                workspace.track_hovers.remove(&leave_panel);
                                if workspace
                                    .interaction
                                    .track_pointer_hover
                                    .as_ref()
                                    .is_some_and(|(panel_id, _)| panel_id == &leave_panel)
                                {
                                    cx.emit(super::AnalysisWorkspaceEvent::Interaction(
                                        super::WorkspaceInteractionEvent::TrackPointerHover(None),
                                    ));
                                }
                                cx.notify();
                            });
                        }
                    }),
            )
            .children(tooltip)
    }
    pub(crate) fn sync_track_charts(&mut self, cx: &mut Context<Self>) {
        let visible_runs: Rc<[RunRef]> = self.visible_runs.clone().into();
        let Some(session) = self.snapshot.clone() else {
            return;
        };
        let baseline = session.views.active().baseline.clone();
        let emphasized_run = self
            .interaction
            .emphasized_run
            .clone()
            .filter(|run| visible_runs.contains(run));
        if let Some(brush) = self
            .active_navigation()
            .and_then(|navigation| navigation.brush())
        {
            let (snapshot, revision) = session
                .views
                .active()
                .selected_panel_id
                .as_ref()
                .and_then(|panel_id| session.views.active_panel(panel_id))
                .map_or((None, 0), |panel| {
                    (panel.overview.clone(), panel.overview_revision)
                });
            self.overview_chart.update(cx, |chart, cx| {
                if chart.update(
                    brush,
                    snapshot,
                    revision,
                    emphasized_run.clone(),
                    Rc::clone(&visible_runs),
                ) {
                    cx.notify();
                }
            });
        }
        let visible = self.track_viewport.visible.clone();
        let panels = &session.views.active().panels;
        let visible = &panels[visible.start.min(panels.len())..visible.end.min(panels.len())];
        let is_visible = |id: &MetricPanelId| visible.iter().any(|panel| &panel.panel_id == id);
        self.track_charts.retain(|id, _| is_visible(id));
        self.track_hovers.retain(|id, _| is_visible(id));
        for panel in visible {
            let Some(frame) = self.track_frame(panel) else {
                self.track_charts.remove(&panel.panel_id);
                self.track_hovers.remove(&panel.panel_id);
                continue;
            };
            if let Some(chart) = self.track_charts.get(&panel.panel_id) {
                chart.update(cx, |chart, cx| {
                    if chart.update(
                        frame.snapshot,
                        frame.revision,
                        frame.viewport,
                        baseline.clone(),
                        emphasized_run.clone(),
                        Rc::clone(&visible_runs),
                    ) {
                        cx.notify();
                    }
                });
            } else {
                let chart = cx.new(|_| {
                    chart::DetailChart::new(
                        frame.snapshot,
                        frame.revision,
                        frame.viewport,
                        baseline.clone(),
                        emphasized_run.clone(),
                        Rc::clone(&visible_runs),
                    )
                });
                self.track_charts.insert(panel.panel_id.clone(), chart);
            }
        }
    }
}
