//! Native Rich View rows, shared by replay and live updates.
mod graph;
mod graph_layout;
mod zoom;
use super::{
    ZainoShell,
    agent_markdown::{is_inside_workspace, resolve_file_link},
    marked,
};
use crate::{
    model::{agent_config::markdown::parse_file_ref, workspaces::Tab},
    theme::{colors, layout, unit},
    ui::KeyboardControl as _,
};
use gpui::{
    App, ClipboardItem, ClipboardKind, Div, FontWeight, InteractiveElement as _,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, WeakEntity, div,
    linear_color_stop, linear_gradient,
};
use zaino_protocol::rich_view::{State, View, Widget, parse_view};

pub(in crate::ui::shell::workspaces) enum ViewRow {
    Ready(View, std::collections::HashMap<usize, graph::Graph>),
    Invalid { reason: String, code: String },
}
impl ViewRow {
    pub(super) fn new(data: &serde_json::Value) -> Self {
        match parse_view(data) {
            Ok(view) => {
                let graphs = graph::prepare(&view.widgets);
                Self::Ready(view, graphs)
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

fn grid_line(cells: &[String]) -> Div {
    div()
        .flex()
        .h(unit(28.))
        .items_center()
        .border_b_1()
        .border_color(colors::BORDER_CARD.to_hsla())
        .children(cells.iter().map(|cell| {
            div()
                .flex_1()
                .min_w(unit(0.))
                .truncate()
                .child(cell.clone())
        }))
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
                .child(
                    div()
                        .truncate()
                        .text_size(unit(22.))
                        .line_height(unit(28.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(tone(*state))
                        .child(value.clone()),
                )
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

impl ZainoShell {
    #[expect(
        clippy::too_many_arguments,
        reason = "shares the view and shell context while rendering one widget"
    )]
    fn view_widget(
        &self,
        id: &str,
        view: &View,
        graphs: &std::collections::HashMap<usize, graph::Graph>,
        index: usize,
        full: bool,
        shell: &WeakEntity<Self>,
        cx: &App,
    ) -> (Div, usize, usize) {
        match &view.widgets[index] {
            Widget::Graph { nodes, .. } => {
                let (block, size) = graphs[&index].render(
                    nodes,
                    index,
                    shell,
                    |path| self.view_link(id, path, index, shell, cx),
                    full,
                );
                (block, 1, size)
            }
            Widget::Metric { .. } => {
                let (metrics, count) = metric_row(&view.widgets[index..]);
                (metrics, count, 44)
            }
            Widget::Callout { text, state } => (
                div()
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
                1,
                40,
            ),
            Widget::FileLink { path } => (self.view_link(id, path, index, shell, cx), 1, 20),
            Widget::Table { columns, rows } => {
                let limit = if full { rows.len() } else { 17 };
                let table = div()
                    .child(grid_line(columns).font_weight(FontWeight::SEMIBOLD))
                    .children(rows.iter().take(limit).map(|cells| grid_line(cells)));
                (table, 1, 28 * (rows.len() + 1))
            }
        }
    }

    pub(super) fn render_view(
        &self,
        id: &str,
        seq: u64,
        row: &ViewRow,
        shell: &WeakEntity<Self>,
        cx: &App,
    ) -> Div {
        let (view, graphs) = match row {
            ViewRow::Ready(view, graphs) => (view, graphs),
            ViewRow::Invalid { reason, code } => {
                return div().child(marked("view-error", seq).child(invalid_view(reason, code)));
            }
        };
        let text = view.text();
        let copy = marked("copy-message", seq)
            .keyboard_control()
            .cursor_pointer()
            .text_color(colors::TEXT_MUTED.to_hsla())
            .text_size(unit(12.))
            .child("Copy message")
            .on_click(move |_, _, cx| {
                cx.write_clipboard(
                    ClipboardKind::Standard,
                    ClipboardItem::new_string(text.clone()),
                );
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
            .child(copy)
            .child(open);
        let mut content = div().flex().flex_col().gap(unit(16.)).child(header);
        let mut height = 52;
        let mut index = 0;
        while index < view.widgets.len() && height < 480 {
            let (block, consumed, size) =
                self.view_widget(id, view, graphs, index, false, shell, cx);
            height += 16 + size;
            content = content.child(block.flex_shrink_0());
            index += consumed;
        }
        let mut frame = marked("view", seq)
            .relative()
            .w_full()
            .max_h(unit(480.))
            .overflow_hidden()
            .bg(colors::BG_SURFACE.to_hsla())
            .border_1()
            .border_color(colors::BORDER_CARD.to_hsla())
            .rounded(unit(14.))
            .p(unit(16.))
            .text_size(unit(13.))
            .child(content);
        if height > 480 || index < view.widgets.len() {
            frame = frame.child(fade());
        }
        div().child(frame)
    }

    pub(in crate::ui::shell::workspaces) fn render_view_full(
        &self,
        id: &str,
        seq: u64,
        row: &ViewRow,
        shell: &WeakEntity<Self>,
        cx: &App,
    ) -> Div {
        let (view, graphs) = match row {
            ViewRow::Ready(view, graphs) => (view, graphs),
            ViewRow::Invalid { reason, code } => return invalid_view(reason, code),
        };
        let header = div().child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(view.title.clone()),
        );
        let mut content = div().flex().flex_col().gap(unit(16.)).child(header);
        let mut index = 0;
        while index < view.widgets.len() {
            let (block, consumed, _) = self.view_widget(id, view, graphs, index, true, shell, cx);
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
        let label = if is_inside_workspace(&editor, root, &full) {
            path.to_owned()
        } else {
            format!("Outside the Workspace: {full}")
        };
        let shell = shell.clone();
        let session = id.to_owned();
        div().h(unit(20.)).child(
            div()
                .id(("view-file", index))
                .keyboard_control()
                .cursor_pointer()
                .underline()
                .truncate()
                .child(label)
                .on_click(move |_, _, cx| {
                    drop(shell.update(cx, |shell, cx| {
                        shell.open_agent_file_link(&session, &file, cx);
                    }));
                }),
        )
    }
}
