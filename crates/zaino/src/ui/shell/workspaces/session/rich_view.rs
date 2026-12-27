//! Native Rich View rows, shared by replay and live updates.
use std::rc::Rc;

use super::{
    ZainoShell,
    agent_markdown::{is_inside_workspace, resolve_file_link},
    marked,
};
use crate::{
    model::agent_config::markdown::parse_file_ref,
    model::workspaces::Tab,
    theme::{colors, layout, unit},
    ui::KeyboardControl as _,
};
use gpui::{
    App, ClipboardItem, ClipboardKind, Div, FontWeight, InteractiveElement as _,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, WeakEntity, Window, div,
    linear_color_stop, linear_gradient,
};
use zaino_protocol::rich_view::{State, View, Widget, parse_view};

mod chart;
mod graph;
mod graph_layout;
mod metrics;
mod state;
mod table;
mod tabs;
mod zoom;

use self::state::ViewState;

pub(in crate::ui::shell::workspaces) enum ViewRow {
    Ready(View, Rc<ViewState>),
    Invalid { reason: String, code: String },
}
impl ViewRow {
    pub(super) fn new(data: &serde_json::Value) -> Self {
        match parse_view(data) {
            Ok(view) => {
                let mut state = ViewState::default();
                state.graphs = graph::prepare(&view.widgets);
                Self::Ready(view, Rc::new(state))
            }
            Err(reason) => Self::Invalid {
                reason: zaino_protocol::progress_text(&reason),
                code: zaino_protocol::escape_terminal_text(&data.to_string()),
            },
        }
    }
}

fn tone(state: Option<State>) -> gpui::Hsla {
    match state {
        Some(State::Success) => colors::SUCCESS,
        Some(State::Warning) => colors::WARNING,
        Some(State::Danger) => colors::DANGER,
        None => colors::TEXT,
    }
    .to_hsla()
}

fn metric_value(value: String, state: Option<State>) -> Div {
    div()
        .truncate()
        .text_size(unit(22.))
        .line_height(unit(28.))
        .font_weight(FontWeight::MEDIUM)
        .font_features(crate::theme::tabular_figures())
        .text_color(tone(state))
        .child(value)
}

#[test]
fn metric_values_use_tabular_figures() {
    let mut value = metric_value("1,284".into(), None);
    assert_eq!(
        value.text_style().font_features,
        Some(crate::theme::tabular_figures())
    );
}

fn metric_row(widgets: &[Widget]) -> (Div, usize) {
    let mut count = 0;
    let mut metrics = div().flex().h(unit(44.));
    for item in widgets.iter().take(4) {
        let Widget::Metric {
            value,
            label,
            state,
        } = item
        else {
            break;
        };
        metrics = metrics.child(
            div()
                .flex_1()
                .min_w(unit(0.))
                .child(metric_value(value.clone(), *state))
                .child(
                    div()
                        .truncate()
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .text_size(unit(12.))
                        .line_height(unit(16.))
                        .child(label.clone()),
                ),
        );
        count += 1;
    }
    (metrics, count)
}

fn metric_group_len(widgets: &[Widget], start: usize) -> usize {
    if !matches!(widgets[start], Widget::Metric { .. }) {
        return 1;
    }
    widgets[start..]
        .iter()
        .take(4)
        .take_while(|widget| matches!(widget, Widget::Metric { .. }))
        .count()
}

fn widget_path(prefix: &[usize], index: usize) -> Vec<usize> {
    let mut path = prefix.to_vec();
    path.push(index);
    path
}

fn widget_size(widget: &Widget, path: &[usize], ui: &ViewState) -> f32 {
    match widget {
        Widget::Metric { .. } => 44.0,
        Widget::Callout { .. } => 40.0,
        Widget::FileLink { .. } => 20.0,
        Widget::Graph { nodes, .. } => ui
            .graphs
            .get(path)
            .map_or(0.0, |graph| graph.block_height(nodes.len())),
        Widget::Table { columns, rows } => {
            let visible = ui.table(path).visible_rows(columns.len(), rows).len();
            metrics::table_height(rows.len(), visible)
        }
        Widget::Chart { bars, .. } => metrics::chart_height(bars.len()),
        Widget::Tabs { tabs } => {
            let selected = ui.selected_tab(path, tabs.len());
            let child_prefix = widget_path(path, selected);
            let children = stack_height(&tabs[selected].widgets, &child_prefix, ui);
            metrics::tabs_height(children)
        }
    }
}

fn stack_height(widgets: &[Widget], prefix: &[usize], ui: &ViewState) -> f32 {
    let mut sizes = Vec::new();
    let mut index = 0;
    while index < widgets.len() {
        let consumed = metric_group_len(widgets, index);
        let size = if consumed > 1 || matches!(widgets[index], Widget::Metric { .. }) {
            44.0
        } else {
            let path = widget_path(prefix, index);
            widget_size(&widgets[index], &path, ui)
        };
        sizes.push(size);
        index += consumed;
    }
    metrics::stack_height(
        sizes,
        if prefix.is_empty() {
            metrics::BLOCK_GAP
        } else {
            metrics::TABS_GAP
        },
    )
}

fn total_height(view: &View, ui: &ViewState) -> f32 {
    metrics::base_height() + metrics::BLOCK_GAP + stack_height(&view.widgets, &[], ui)
}

fn fade() -> Div {
    div()
        .absolute()
        .bottom(unit(0.))
        .left(unit(0.))
        .w_full()
        .h(unit(45.))
        .bg(linear_gradient(
            180.,
            linear_color_stop(colors::TRANSPARENT.to_hsla(), 0.),
            linear_color_stop(colors::BG_SURFACE.to_hsla(), 1.),
        ))
}

fn view_fade(seq: u64) -> gpui::Stateful<Div> {
    marked("view-fade", seq)
        .absolute()
        .bottom(unit(0.))
        .left(unit(0.))
        .w_full()
        .h(unit(45.))
        .bg(linear_gradient(
            180.,
            linear_color_stop(colors::TRANSPARENT.to_hsla(), 0.),
            linear_color_stop(colors::BG_SURFACE.to_hsla(), 1.),
        ))
}

fn invalid_view(reason: &str, code: &str) -> Div {
    div().child(
        div()
            .text_color(colors::TEXT_MUTED.to_hsla())
            .child(reason.to_owned())
            .child(
                div()
                    .bg(colors::BG_CARD.to_hsla())
                    .p(unit(12.))
                    .font_family(layout::FONT_MONO)
                    .child(code.to_owned()),
            ),
    )
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
impl ZainoShell {
    pub(crate) fn screenshot_rich_view_table(
        &mut self,
        session_id: &str,
        seq: u64,
        path: &[usize],
        sort: Option<(usize, bool)>,
        filter: &str,
        cx: &mut gpui::Context<Self>,
    ) {
        let Some(timeline) = self.workspace_shell.sessions.timelines.get_mut(session_id) else {
            return;
        };
        for row in &timeline.rows {
            if row.seq != seq {
                continue;
            }
            if let super::timeline::Content::View(ViewRow::Ready(_, ui)) = &row.content {
                ui.mutate_table(path, |table| {
                    table.sort = sort.map(|(column, descending)| table::SortState {
                        column,
                        direction: if descending {
                            table::SortDirection::Descending
                        } else {
                            table::SortDirection::Ascending
                        },
                    });
                    table.filter.clear();
                    table.filter.push_str(filter);
                });
                cx.notify();
                return;
            }
        }
    }
}

impl ZainoShell {
    pub(super) fn render_view(
        &self,
        id: &str,
        seq: u64,
        row: &ViewRow,
        shell: &WeakEntity<Self>,
        window: &Window,
        cx: &App,
    ) -> Div {
        let (view, ui) = match row {
            ViewRow::Ready(view, ui) => (view, ui),
            ViewRow::Invalid { reason, code } => {
                return div().child(marked("view-error", seq).child(invalid_view(reason, code)));
            }
        };
        let copy_shell = shell.clone();
        let copy_session = id.to_owned();
        let group = gpui::SharedString::from(format!("view-{seq}"));
        let copy = marked("copy-message", seq)
            .absolute()
            .bottom(unit(2.))
            .right(unit(8.))
            .bg(colors::BG_SURFACE.to_hsla())
            .opacity(0.)
            .group_hover(group.clone(), |style| style.opacity(1.))
            .focus(|style| style.opacity(1.))
            .keyboard_control()
            .cursor_pointer()
            .text_color(colors::TEXT_MUTED.to_hsla())
            .text_size(unit(12.))
            .child("Copy message")
            .on_click(move |_, _, cx| {
                drop(copy_shell.update(cx, |shell, cx| {
                    if let Some(text) = shell
                        .workspace_shell
                        .sessions
                        .timelines
                        .get(&copy_session)
                        .and_then(|timeline| timeline.message_text(seq))
                    {
                        cx.write_clipboard(
                            ClipboardKind::Standard,
                            ClipboardItem::new_string(text),
                        );
                    }
                }));
            });
        let open = marked("open-tab", seq)
            .keyboard_control()
            .cursor_pointer()
            .text_color(colors::TEXT_MUTED.to_hsla())
            .text_size(unit(12.))
            .child("Open in tab")
            .on_click({
                let shell = shell.clone();
                let id = id.to_owned();
                let title = view.title.clone();
                move |_, _, cx| {
                    drop(shell.update(cx, |shell, cx| {
                        shell.change_workspace_tabs(cx, |model| {
                            model.open(Tab::View {
                                session: id.clone(),
                                seq,
                                title: title.clone(),
                            })
                        });
                    }));
                }
            });
        let header = div()
            .flex()
            .h(unit(18.))
            .items_center()
            .gap(unit(10.))
            .child(
                div()
                    .flex_1()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(view.title.clone()),
            )
            .child(open);
        let mut content = div().flex().flex_col().gap(unit(16.)).child(header);
        let mut height = metrics::base_height();
        let mut index = 0;
        while index < view.widgets.len() && height + metrics::BLOCK_GAP < metrics::MAX_FRAME_HEIGHT
        {
            let (block, size, consumed) = self.render_block_group(
                id,
                seq,
                &view.widgets,
                index,
                &[],
                ui,
                shell,
                window,
                cx,
                Some(metrics::MAX_FRAME_HEIGHT - height - metrics::BLOCK_GAP),
            );
            height += metrics::BLOCK_GAP + size;
            content = content.child(block.flex_shrink_0());
            index += consumed;
        }
        let mut frame = marked("view", seq)
            .relative()
            .w_full()
            .max_h(unit(metrics::MAX_FRAME_HEIGHT))
            .overflow_hidden()
            .bg(colors::BG_SURFACE.to_hsla())
            .border_1()
            .border_color(colors::BORDER_CARD.to_hsla())
            .rounded(unit(14.))
            .p(unit(16.))
            .text_size(unit(13.))
            .child(content);
        if total_height(view, ui) > metrics::MAX_FRAME_HEIGHT || index < view.widgets.len() {
            frame = frame.child(view_fade(seq));
        }
        div().relative().group(group).child(frame).child(copy)
    }

    pub(in crate::ui::shell::workspaces) fn render_view_full(
        &self,
        id: &str,
        seq: u64,
        row: &ViewRow,
        shell: &WeakEntity<Self>,
        window: &Window,
        cx: &App,
    ) -> Div {
        let (view, ui) = match row {
            ViewRow::Ready(view, ui) => (view, ui),
            ViewRow::Invalid { reason, code } => return invalid_view(reason, code),
        };
        let header = div().child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(view.title.clone()),
        );
        let mut content = div()
            .flex()
            .flex_col()
            .gap(unit(metrics::BLOCK_GAP))
            .child(header);
        let mut index = 0;
        while index < view.widgets.len() {
            let (block, _, consumed) = self.render_block_group(
                id,
                seq,
                &view.widgets,
                index,
                &[],
                ui,
                shell,
                window,
                cx,
                None,
            );
            content = content.child(block.flex_shrink_0());
            index += consumed;
        }
        div().child(
            div()
                .id(("view-tab-frame", seq))
                .debug_selector(|| "view-tab-frame".into())
                .w_full()
                .bg(colors::BG_SURFACE.to_hsla())
                .border_1()
                .border_color(colors::BORDER_CARD.to_hsla())
                .rounded(unit(14.))
                .p(unit(16.))
                .text_size(unit(13.))
                .child(content),
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "A block needs the Session, widget slice, path, shared state and views"
    )]
    fn render_block_group(
        &self,
        id: &str,
        seq: u64,
        widgets: &[Widget],
        index: usize,
        prefix: &[usize],
        ui: &Rc<ViewState>,
        shell: &WeakEntity<Self>,
        window: &Window,
        cx: &App,
        remaining: Option<f32>,
    ) -> (Div, f32, usize) {
        if matches!(widgets[index], Widget::Metric { .. }) {
            let (block, count) = metric_row(&widgets[index..]);
            return (block, 44.0, count);
        }
        let path = widget_path(prefix, index);
        let size = widget_size(&widgets[index], &path, ui);
        let block = match &widgets[index] {
            Widget::Metric { .. } => unreachable!("metrics are grouped before block rendering"),
            Widget::Graph { nodes, .. } => {
                let graph = &ui.graphs[&path];
                graph
                    .render(
                        nodes,
                        index,
                        shell,
                        |path| self.view_link(id, path, index, shell, cx),
                        remaining.is_none(),
                    )
                    .0
            }
            Widget::Callout { text, state } => div()
                .flex()
                .items_center()
                .gap(unit(8.))
                .h(unit(40.))
                .px(unit(12.))
                .bg(colors::BG_CARD.to_hsla())
                .rounded(unit(10.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(unit(14.))
                        .rounded(unit(7.))
                        .border_1()
                        .border_color(tone(*state))
                        .text_color(tone(*state))
                        .text_size(unit(11.))
                        .child("i"),
                )
                .child(div().truncate().child(text.clone())),
            Widget::FileLink { path } => self.view_link(id, path, index, shell, cx),
            Widget::Table { columns, rows } => table::render_table(
                seq,
                &path,
                columns,
                rows,
                ui,
                shell,
                cx,
                remaining.is_none(),
            ),
            Widget::Chart {
                bars,
                unit: unit_name,
            } => chart::render_chart(seq, &path, bars, unit_name.as_deref(), ui, window, cx),
            Widget::Tabs { tabs } => {
                self.render_tabs_block(id, seq, &path, tabs, ui, shell, window, cx, remaining)
            }
        };
        let block = if matches!(
            widgets[index],
            Widget::Graph { .. } | Widget::FileLink { .. }
        ) {
            let scope = format!("view-widget-{seq}-{}", state::path_key(&path));
            div().child(
                div()
                    .id(gpui::SharedString::from(scope.clone()))
                    .debug_selector(move || scope.clone())
                    .child(block),
            )
        } else {
            block
        };
        (block, size, 1)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Nested lists reuse the Session, path, shared state and window"
    )]
    fn render_widget_list(
        &self,
        id: &str,
        seq: u64,
        widgets: &[Widget],
        prefix: &[usize],
        ui: &Rc<ViewState>,
        shell: &WeakEntity<Self>,
        window: &Window,
        cx: &App,
        remaining: Option<f32>,
    ) -> Div {
        let mut list = div().flex().flex_col().gap(unit(metrics::TABS_GAP));
        let mut index = 0;
        let mut remaining = remaining;
        while index < widgets.len() && remaining.is_none_or(|height| height > 0.) {
            let (block, size, consumed) = self.render_block_group(
                id, seq, widgets, index, prefix, ui, shell, window, cx, remaining,
            );
            remaining = remaining.map(|height| height - size - metrics::TABS_GAP);
            list = list.child(block.flex_shrink_0());
            index += consumed;
        }
        list
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Tabs need the widget path, labels, state and window"
    )]
    fn render_tabs_block(
        &self,
        id: &str,
        seq: u64,
        path: &[usize],
        tabs: &[zaino_protocol::rich_view::Tab],
        ui: &Rc<ViewState>,
        shell: &WeakEntity<Self>,
        window: &Window,
        cx: &App,
        remaining: Option<f32>,
    ) -> Div {
        let selected = ui.selected_tab(path, tabs.len());
        let labels: Vec<String> = tabs.iter().map(|tab| tab.label.clone()).collect();
        let bar = tabs::render_tab_bar(seq, path, &labels, selected, ui, shell, cx);
        let child_prefix = widget_path(path, selected);
        let children = self.render_widget_list(
            id,
            seq,
            &tabs[selected].widgets,
            &child_prefix,
            ui,
            shell,
            window,
            cx,
            remaining.map(|height| height - metrics::tabs_height(0.)),
        );
        div()
            .flex()
            .flex_col()
            .gap(unit(metrics::TABS_GAP))
            .child(bar)
            .child(children)
    }

    fn view_link(
        &self,
        id: &str,
        path: &str,
        index: usize,
        shell: &WeakEntity<Self>,
        cx: &App,
    ) -> Div {
        let Some(file) = parse_file_ref(path) else {
            return div().child(path.to_owned());
        };
        let editor = self.settings_page.read(cx).editor();
        let model = &self.workspace_shell.model;
        let root = model
            .session(id)
            .and_then(|session| model.workspace(&session.workspace_id))
            .map(|ws| ws.path.as_str());
        let Ok((full, _)) = resolve_file_link(&editor, root, &file) else {
            return div().child(path.to_owned());
        };
        let outside = !is_inside_workspace(&editor, root, &full);
        let mut link = div()
            .id(("view-file", index))
            .debug_selector(|| "view-file-link".into());
        if outside {
            link = link.tooltip(crate::ui::sync_row::sync_tooltip(
                format!("Outside the Workspace: {full}").into(),
            ));
        }
        let shell = shell.clone();
        let session = id.to_owned();
        div().h(unit(20.)).child(
            link.keyboard_control()
                .cursor_pointer()
                .font_family(self.fonts.mono.clone())
                .text_color(colors::ACCENT_TEXT.to_hsla())
                .truncate()
                .child(path.to_owned())
                .on_click(move |_, _, cx| {
                    drop(shell.update(cx, |shell, cx| {
                        shell.open_agent_file_link(&session, &file, cx);
                    }));
                }),
        )
    }
}
