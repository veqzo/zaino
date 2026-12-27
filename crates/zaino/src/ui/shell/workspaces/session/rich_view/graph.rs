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
    cells: Rc<Vec<(usize, usize)>>,
    edges: Rc<Vec<(usize, usize)>>,
    selected: Rc<Cell<Option<usize>>>,
}

pub(super) fn prepare(widgets: &[Widget]) -> HashMap<usize, Graph> {
    widgets
        .iter()
        .enumerate()
        .filter_map(|(index, w)| {
            let Widget::Graph { nodes, edges } = w else {
                return None;
            };
            let ids: HashMap<_, _> = nodes.iter().enumerate().map(|(i, n)| (&n.id, i)).collect();
            let edges: Vec<_> = edges.iter().map(|e| (ids[&e.from], ids[&e.to])).collect();
            Some((
                index,
                Graph {
                    cells: Rc::new(graph_layout::positions(nodes.len(), &edges)),
                    edges: Rc::new(edges),
                    selected: Rc::default(),
                },
            ))
        })
        .collect()
}

#[expect(
    clippy::cast_precision_loss,
    reason = "The protocol caps the grid at 100 nodes, well within f32 precision"
)]
fn grid_units(value: usize) -> f32 {
    value as f32
}

impl Graph {
    fn arrows(&self) -> impl gpui::IntoElement {
        let cells = self.cells.clone();
        let edges = self.edges.clone();
        gpui::canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let scale = f32::from(unit(1.).to_pixels(window.rem_size()));
                let width = f32::from(bounds.size.width) / scale;
                let half = 66f32.min(width * 0.15);
                let center = |i: usize| {
                    let (col, row) = cells[i];
                    (
                        half + grid_units(col) * (width / 2. - half),
                        25. + grid_units(row) * 72.,
                    )
                };
                let at = |x, y| bounds.origin + point(gpui::px(x * scale), gpui::px(y * scale));
                let mut path = PathBuilder::stroke(unit(1.).to_pixels(window.rem_size()));
                for &(from, to) in edges.iter() {
                    let (x, y) = center(from);
                    let (end_x, end_y) = center(to);
                    let dx = end_x - x;
                    let dy = end_y - y;
                    path.move_to(at(x, y));
                    let (dir_x, dir_y, tip_x, tip_y) = if from == to {
                        path.line_to(at(x + half + 7., y));
                        path.line_to(at(x + half + 7., y + 33.));
                        path.line_to(at(x, y + 33.));
                        (0., -1., x, y + 25.)
                    } else {
                        let length = dx.hypot(dy);
                        let offset = (half / dx.abs()).min(25. / dy.abs());
                        (
                            dx / length,
                            dy / length,
                            end_x - dx * offset,
                            end_y - dy * offset,
                        )
                    };
                    path.line_to(at(tip_x, tip_y));
                    for side in [-3., 3.] {
                        path.move_to(at(tip_x, tip_y));
                        path.line_to(at(
                            tip_x - 5. * dir_x + side * dir_y,
                            tip_y - 5. * dir_y - side * dir_x,
                        ));
                    }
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
        let height = rows.min(5) * 72 - 22;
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
