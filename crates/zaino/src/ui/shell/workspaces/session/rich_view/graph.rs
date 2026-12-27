use super::{ZainoShell, graph_layout, marked, zoom::Zoom};
use crate::{
    theme::{colors, unit},
    ui::KeyboardControl as _,
};
use gpui::{
    App, Bounds, Div, InteractiveElement as _, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement as _, PathBuilder, Pixels, Point, ScrollEvent,
    Stateful, StatefulInteractiveElement as _, Styled as _, WeakEntity, Window, div, point,
    relative,
};
use std::{cell::Cell, collections::HashMap, rc::Rc};
use zaino_protocol::rich_view::{Node, Widget};

pub(in super::super) struct Graph {
    cells: Vec<(usize, usize)>,
    segments: Rc<Vec<graph_layout::Segment>>,
    height: usize,
    selected: Rc<Cell<Option<usize>>>,
    zoom: Rc<Cell<Zoom>>,
    viewport_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    drag_last: Rc<Cell<Option<Point<Pixels>>>>,
    drag_moved: Rc<Cell<bool>>,
}

pub(super) fn prepare(widgets: &[Widget]) -> HashMap<Vec<usize>, Graph> {
    let mut graphs = HashMap::new();
    prepare_widgets(widgets, &mut Vec::new(), &mut graphs);
    graphs
}

fn prepare_widgets(
    widgets: &[Widget],
    prefix: &mut Vec<usize>,
    graphs: &mut HashMap<Vec<usize>, Graph>,
) {
    for (index, widget) in widgets.iter().enumerate() {
        prefix.push(index);
        match widget {
            Widget::Graph { nodes, edges } => {
                graphs.insert(prefix.clone(), build_graph(nodes, edges));
            }
            Widget::Tabs { tabs } => {
                for (tab_index, tab) in tabs.iter().enumerate() {
                    prefix.push(tab_index);
                    prepare_widgets(&tab.widgets, prefix, graphs);
                    prefix.pop();
                }
            }
            _ => {}
        }
        prefix.pop();
    }
}

fn build_graph(nodes: &[Node], edges: &[zaino_protocol::rich_view::Edge]) -> Graph {
    let ids: HashMap<_, _> = nodes.iter().enumerate().map(|(i, n)| (&n.id, i)).collect();
    let edges: Vec<_> = edges.iter().map(|e| (ids[&e.from], ids[&e.to])).collect();
    let cells = graph_layout::positions(nodes.len(), &edges);
    let segments = graph_layout::routes(&cells, &edges);
    let mut height = nodes.len().div_ceil(3) * 72 - 22;
    if segments.iter().any(|&(_, (_, y))| y > grid_units(height)) {
        height += 14;
    }
    Graph {
        cells,
        segments: Rc::new(segments),
        height,
        selected: Rc::default(),
        zoom: Rc::default(),
        viewport_bounds: Rc::default(),
        drag_last: Rc::default(),
        drag_moved: Rc::default(),
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "The protocol caps the grid at 100 nodes, well within f32 precision"
)]
fn grid_units(value: usize) -> f32 {
    value as f32
}

fn rem_scale(window: &Window) -> f32 {
    f32::from(unit(1.).to_pixels(window.rem_size()))
}

impl Graph {
    pub(super) fn block_height(&self, _node_count: usize) -> f32 {
        let height = self.height.min(5 * 72 - 8);
        let height = if self.selected.get().is_some() {
            height + 45
        } else {
            height
        };
        grid_units(height)
    }

    fn arrows(&self, zoom: f32) -> impl gpui::IntoElement {
        let segments = self.segments.clone();
        gpui::canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let scale = rem_scale(window);
                let base_width = f32::from(bounds.size.width) / (scale * zoom);
                let at = |(x, y): graph_layout::Point| {
                    bounds.origin
                        + point(
                            gpui::px(graph_layout::project_x(x, base_width) * zoom * scale),
                            gpui::px(y * zoom * scale),
                        )
                };
                let stroke = unit(1.).to_pixels(window.rem_size()) * zoom;
                let mut path = PathBuilder::stroke(stroke);
                for &(start, end) in segments.iter() {
                    path.move_to(at(start));
                    path.line_to(at(end));
                }
                if let Ok(line) = path.build() {
                    window.paint_path(line, colors::TEXT_MUTED.to_hsla());
                }
            },
        )
        .absolute()
        .size_full()
    }

    fn node(
        &self,
        node: &Node,
        i: usize,
        zoom: f32,
        selected: Option<usize>,
        shell: &WeakEntity<ZainoShell>,
    ) -> Stateful<Div> {
        let selection = self.selected.clone();
        let drag_moved = self.drag_moved.clone();
        let shell = shell.clone();
        let border = if selected == Some(i) {
            colors::TEXT
        } else {
            colors::BORDER
        };
        marked("graph-node", i as u64)
            .keyboard_control()
            .cursor_pointer()
            .w(relative(0.9))
            .max_w(unit(132. * zoom))
            .h(unit(50. * zoom))
            .flex()
            .flex_col()
            .justify_center()
            .text_center()
            .bg(colors::BG_CARD.to_hsla())
            .rounded(unit(10. * zoom))
            .border_1()
            .border_color(border.to_hsla())
            .child(
                div()
                    .truncate()
                    .text_size(unit(13. * zoom))
                    .line_height(unit(18. * zoom))
                    .child(node.title.clone()),
            )
            .children(node.detail.iter().map(|detail| {
                div()
                    .truncate()
                    .line_height(unit(16. * zoom))
                    .text_size(unit(11. * zoom))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(detail.clone())
            }))
            .on_click(move |_, _, cx| {
                if drag_moved.replace(false) {
                    return;
                }
                selection.set(Some(i));
                drop(shell.update(cx, |_, cx| cx.notify()));
            })
    }

    fn node_slot(
        &self,
        node: &Node,
        i: usize,
        (col, row): (usize, usize),
        zoom: f32,
        selected: Option<usize>,
        shell: &WeakEntity<ZainoShell>,
    ) -> Div {
        let slot = div()
            .absolute()
            .flex()
            .top(unit(grid_units(row) * 72. * zoom))
            .left(relative(grid_units(col) / 3.))
            .w(relative(1. / 3.));
        let slot = match col {
            0 => slot,
            1 => slot.justify_center(),
            _ => slot.justify_end(),
        };
        slot.child(self.node(node, i, zoom, selected, shell))
    }

    fn detail(&self, nodes: &[Node], index: usize, link: impl Fn(&str) -> Div) -> Div {
        let Some(i) = self.selected.get() else {
            return div();
        };
        let node = &nodes[i];
        div().child(
            marked("graph-detail", i as u64)
                .mt(unit(14.))
                .pt(unit(10.))
                .border_t_1()
                .border_color(colors::BORDER_CARD.to_hsla())
                .flex()
                .gap(unit(8.))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .text_size(unit(12.))
                .child(div().truncate().child(format!(
                    "{}: {}",
                    node.title,
                    node.detail.as_deref().unwrap_or_default()
                )))
                .children(node.path.iter().map(|p| {
                    div()
                        .id(("graph-file", index))
                        .debug_selector(|| "graph-file".to_owned())
                        .min_w(unit(0.))
                        .child(link(p))
                })),
        )
    }

    fn render_preview(&self, nodes: &[Node], index: usize, shell: &WeakEntity<ZainoShell>) -> Div {
        let rows = nodes.len().div_ceil(3);
        let height = self.height.min(5 * 72 - 8);
        let selected = self.selected.get();
        let mut diagram = div()
            .id(("graph", index))
            .relative()
            .h(unit(grid_units(height)))
            .overflow_hidden()
            .child(self.arrows(1.));
        for (i, node) in nodes.iter().enumerate() {
            let cells = self.cells[i];
            if cells.1 >= 5 {
                continue;
            }
            diagram = diagram.child(self.node_slot(node, i, cells, 1., selected, shell));
        }
        if rows > 5 {
            diagram = diagram.child(super::fade());
        }
        div().child(diagram)
    }

    fn zoom_handlers(
        &self,
        viewport: Stateful<Div>,
        shell: &WeakEntity<ZainoShell>,
    ) -> Stateful<Div> {
        let scroll = {
            let zoom = self.zoom.clone();
            let bounds = self.viewport_bounds.clone();
            let shell = shell.clone();
            move |event: &ScrollEvent, window: &mut Window, cx: &mut App| {
                let Some(viewport_bounds) = bounds.get() else {
                    return;
                };
                let delta = event
                    .delta
                    .pixel_delta(window.line_height(), viewport_bounds.size);
                if delta.y == gpui::px(0.) {
                    return;
                }
                let scale = rem_scale(window);
                let steps = f32::from(delta.y) / f32::from(window.line_height());
                let factor = 1.1_f32.powf(-steps);
                let local = (
                    f32::from(event.position.x - viewport_bounds.origin.x) / scale,
                    f32::from(event.position.y - viewport_bounds.origin.y) / scale,
                );
                let mut next = zoom.get();
                next.zoom_at(local, factor);
                zoom.set(next);
                cx.stop_propagation();
                drop(shell.update(cx, |_, cx| cx.notify()));
            }
        };
        let keys = {
            let zoom = self.zoom.clone();
            let bounds = self.viewport_bounds.clone();
            let shell = shell.clone();
            move |event: &KeyDownEvent, window: &mut Window, cx: &mut App| {
                let key = event.keystroke.key.as_str();
                if !matches!(key, "+" | "=" | "-" | "0") {
                    return;
                }
                let scale = rem_scale(window);
                let center = center_of(bounds.get(), scale);
                let mut next = zoom.get();
                match key {
                    "+" | "=" => next.zoom_at(center, 1.2),
                    "-" => next.zoom_at(center, 1. / 1.2),
                    _ => next.fit(),
                }
                zoom.set(next);
                window.prevent_default();
                cx.stop_propagation();
                drop(shell.update(cx, |_, cx| cx.notify()));
            }
        };
        let down = {
            let drag_last = self.drag_last.clone();
            let drag_moved = self.drag_moved.clone();
            move |event: &MouseDownEvent, _: &mut Window, _: &mut App| {
                drag_moved.set(false);
                drag_last.set(Some(event.position));
            }
        };
        let drag = {
            let zoom = self.zoom.clone();
            let drag_last = self.drag_last.clone();
            let drag_moved = self.drag_moved.clone();
            let shell = shell.clone();
            move |event: &MouseMoveEvent, window: &mut Window, cx: &mut App| {
                if event.pressed_button != Some(MouseButton::Left) {
                    return;
                }
                let Some(last) = drag_last.get() else {
                    return;
                };
                drag_last.set(Some(event.position));
                let scale = rem_scale(window);
                let delta = (
                    f32::from(event.position.x - last.x) / scale,
                    f32::from(event.position.y - last.y) / scale,
                );
                if delta.0 == 0. && delta.1 == 0. {
                    return;
                }
                drag_moved.set(true);
                let mut next = zoom.get();
                next.pan_by(delta);
                zoom.set(next);
                drop(shell.update(cx, |_, cx| cx.notify()));
            }
        };
        let up = {
            let drag_last = self.drag_last.clone();
            move |_: &MouseUpEvent, _: &mut Window, _: &mut App| drag_last.set(None)
        };
        viewport
            .on_scroll(scroll)
            .on_key_down(keys)
            .on_mouse_down(MouseButton::Left, down)
            .on_mouse_move(drag)
            .on_mouse_up(MouseButton::Left, up)
    }

    fn render_full(&self, nodes: &[Node], index: usize, shell: &WeakEntity<ZainoShell>) -> Div {
        let height = self.height;
        let selected = self.selected.get();
        let current = self.zoom.get();
        let zoom = current.scale();
        let viewport_bounds = self.viewport_bounds.clone();
        let acquired_bounds = gpui::canvas(
            |_, _, _| (),
            move |bounds, (), _, _| viewport_bounds.set(Some(bounds)),
        )
        .absolute()
        .size_full();
        let mut layer = div()
            .absolute()
            .left(unit(current.offset().0))
            .top(unit(current.offset().1))
            .w(relative(zoom))
            .h(unit(grid_units(height) * zoom))
            .child(self.arrows(zoom));
        for (i, node) in nodes.iter().enumerate() {
            layer = layer.child(self.node_slot(node, i, self.cells[i], zoom, selected, shell));
        }
        let viewport = div()
            .id(("view-tab-graph", index))
            .debug_selector(move || format!("view-tab-graph-{index}"))
            .relative()
            .w_full()
            .h(unit(grid_units(height)))
            .overflow_hidden()
            .child(acquired_bounds)
            .child(layer)
            .keyboard_control();
        let viewport = self.zoom_handlers(viewport, shell);
        let fit = div()
            .id(("view-tab-graph-fit", index))
            .debug_selector(move || format!("view-tab-graph-fit-{index}"))
            .keyboard_control()
            .cursor_pointer()
            .text_size(unit(12.))
            .text_color(colors::TEXT_MUTED.to_hsla())
            .hover(|style| style.text_color(colors::TEXT.to_hsla()))
            .child("Fit")
            .on_click({
                let zoom = self.zoom.clone();
                let shell = shell.clone();
                move |_, _, cx| {
                    zoom.set(Zoom::default());
                    drop(shell.update(cx, |_, cx| cx.notify()));
                }
            });
        div()
            .flex()
            .flex_col()
            .gap(unit(8.))
            .child(div().flex().justify_end().child(fit))
            .child(viewport)
    }

    pub(super) fn render(
        &self,
        nodes: &[Node],
        index: usize,
        shell: &WeakEntity<ZainoShell>,
        link: impl Fn(&str) -> Div,
        full: bool,
    ) -> (Div, usize) {
        let height = if full {
            self.height
        } else {
            self.height.min(5 * 72 - 8)
        };
        let block = if full {
            self.render_full(nodes, index, shell)
        } else {
            self.render_preview(nodes, index, shell)
        };
        let mut block = div().child(block);
        if self.selected.get().is_some() {
            block = block.child(self.detail(nodes, index, link));
            return (block, height + 45);
        }
        (block, height)
    }
}

fn center_of(bounds: Option<Bounds<Pixels>>, scale: f32) -> (f32, f32) {
    bounds.map_or((160., 80.), |bounds| {
        (
            f32::from(bounds.size.width) / scale / 2.,
            f32::from(bounds.size.height) / scale / 2.,
        )
    })
}
