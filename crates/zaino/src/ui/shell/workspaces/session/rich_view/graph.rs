use super::{ZainoShell, graph_layout, marked};
use crate::{
    theme::{colors, unit},
    ui::KeyboardControl as _,
};
use gpui::{
    Div, InteractiveElement as _, ParentElement as _, PathBuilder, StatefulInteractiveElement as _,
    Styled as _, WeakEntity, div, point, relative,
};
use std::{cell::Cell, collections::HashMap, rc::Rc};
use zaino_protocol::rich_view::{Node, Widget};

pub(in super::super) struct Graph {
    cells: Vec<(usize, usize)>,
    segments: Rc<Vec<graph_layout::Segment>>,
    height: usize,
    selected: Rc<Cell<Option<usize>>>,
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
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "The protocol caps the grid at 100 nodes, well within f32 precision"
)]
fn grid_units(value: usize) -> f32 {
    value as f32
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

    fn arrows(&self) -> impl gpui::IntoElement {
        let segments = self.segments.clone();
        gpui::canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let scale = f32::from(unit(1.).to_pixels(window.rem_size()));
                let width = f32::from(bounds.size.width) / scale;
                let at = |(x, y): graph_layout::Point| {
                    bounds.origin
                        + point(
                            gpui::px(graph_layout::project_x(x, width) * scale),
                            gpui::px(y * scale),
                        )
                };
                let mut path = PathBuilder::stroke(unit(1.).to_pixels(window.rem_size()));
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

    pub(super) fn render(
        &self,
        nodes: &[Node],
        index: usize,
        shell: &WeakEntity<ZainoShell>,
        link: impl Fn(&str) -> Div,
    ) -> (Div, usize) {
        let rows = nodes.len().div_ceil(3);
        let height = self.height.min(5 * 72 - 8);
        let selected = self.selected.get();
        let mut diagram = div()
            .id(("graph", index))
            .relative()
            .h(unit(grid_units(height)))
            .overflow_hidden()
            .child(self.arrows());
        for (i, node) in nodes.iter().enumerate() {
            let (col, row) = self.cells[i];
            if row >= 5 {
                continue;
            }
            let selection = self.selected.clone();
            let shell = shell.clone();
            let slot = div()
                .absolute()
                .flex()
                .top(unit(grid_units(row) * 72.))
                .left(relative(grid_units(col) / 3.))
                .w(relative(1. / 3.));
            let slot = match col {
                0 => slot,
                1 => slot.justify_center(),
                _ => slot.justify_end(),
            };
            let border = if selected == Some(i) {
                colors::TEXT
            } else {
                colors::BORDER
            };
            diagram = diagram.child(
                slot.child(
                    marked("graph-node", i as u64)
                        .keyboard_control()
                        .cursor_pointer()
                        .w(relative(0.9))
                        .max_w(unit(132.))
                        .h(unit(50.))
                        .flex()
                        .flex_col()
                        .justify_center()
                        .text_center()
                        .bg(colors::BG_CARD.to_hsla())
                        .rounded(unit(10.))
                        .border_1()
                        .border_color(border.to_hsla())
                        .child(
                            div()
                                .truncate()
                                .line_height(unit(18.))
                                .child(node.title.clone()),
                        )
                        .children(node.detail.iter().map(|detail| {
                            div()
                                .truncate()
                                .line_height(unit(16.))
                                .text_size(unit(11.))
                                .text_color(colors::TEXT_MUTED.to_hsla())
                                .child(detail.clone())
                        }))
                        .on_click(move |_, _, cx| {
                            selection.set(Some(i));
                            drop(shell.update(cx, |_, cx| cx.notify()));
                        }),
                ),
            );
        }
        if rows > 5 {
            diagram = diagram.child(super::fade());
        }
        let mut block = div().child(diagram);
        if let Some(i) = selected {
            let node = &nodes[i];
            block = block.child(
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
            );
            return (block, height + 45);
        }
        (block, height)
    }
}
