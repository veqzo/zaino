//! Interactive Rich View table: sorting and filtering without changing the stored rows.

use std::rc::Rc;

use super::metrics;
use super::state::{ViewState, notify, path_key};
use crate::theme::{colors, unit};
use crate::ui::KeyboardControl as _;
use crate::ui::shell::ZainoShell;
use crate::ui::text_input::text_field;
use gpui::{
    App, Div, InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _,
    Styled as _, WeakEntity, div,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SortDirection {
    Ascending,
    Descending,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SortState {
    pub(super) column: usize,
    pub(super) direction: SortDirection,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct TableState {
    pub(super) sort: Option<SortState>,
    pub(super) filter: String,
}

impl TableState {
    pub(super) fn toggle_sort(&mut self, column: usize) {
        self.sort = Some(match self.sort {
            Some(current) if current.column == column => SortState {
                column,
                direction: match current.direction {
                    SortDirection::Ascending => SortDirection::Descending,
                    SortDirection::Descending => SortDirection::Ascending,
                },
            },
            _ => SortState {
                column,
                direction: SortDirection::Ascending,
            },
        });
    }

    /// Indices into the stored rows in display order.
    pub(super) fn visible_rows(&self, columns: usize, rows: &[Vec<String>]) -> Vec<usize> {
        let indices = filter_rows(rows, &self.filter);
        match self.sort {
            Some(sort) if sort.column < columns => {
                sort_indices(rows, indices, sort.column, sort.direction)
            }
            _ => indices,
        }
    }
}

fn parse_number(cell: &str) -> Option<f64> {
    cell.trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
}

fn column_is_numeric(rows: &[Vec<String>], column: usize) -> bool {
    let mut any = false;
    for cell in rows.iter().filter_map(|row| row.get(column)) {
        let trimmed = cell.trim();
        if trimmed.is_empty() {
            continue;
        }
        any = true;
        if parse_number(trimmed).is_none() {
            return false;
        }
    }
    any
}

fn cell_text<'a>(rows: &'a [Vec<String>], row: usize, column: usize) -> &'a str {
    rows.get(row)
        .and_then(|cells| cells.get(column))
        .map_or("", String::as_str)
}

fn sort_indices(
    rows: &[Vec<String>],
    mut indices: Vec<usize>,
    column: usize,
    direction: SortDirection,
) -> Vec<usize> {
    let numeric = column_is_numeric(rows, column);
    indices.sort_by(|&left, &right| {
        let left_cell = cell_text(rows, left, column);
        let right_cell = cell_text(rows, right, column);
        let order = if numeric {
            parse_number(left_cell)
                .unwrap_or_default()
                .total_cmp(&parse_number(right_cell).unwrap_or_default())
        } else {
            left_cell.to_lowercase().cmp(&right_cell.to_lowercase())
        };
        match direction {
            SortDirection::Ascending => order,
            SortDirection::Descending => order.reverse(),
        }
    });
    indices
}

pub(super) fn filter_rows(rows: &[Vec<String>], query: &str) -> Vec<usize> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return (0..rows.len()).collect();
    }
    rows.iter()
        .enumerate()
        .filter(|(_, cells)| {
            cells
                .iter()
                .any(|cell| cell.to_lowercase().contains(&needle))
        })
        .map(|(index, _)| index)
        .collect()
}

#[expect(
    clippy::too_many_arguments,
    reason = "Table drawing needs sequence, path, data, shared state and shell handles"
)]
pub(super) fn render_table(
    seq: u64,
    path: &[usize],
    columns: &[String],
    rows: &[Vec<String>],
    state: &Rc<ViewState>,
    shell: &WeakEntity<ZainoShell>,
    cx: &App,
) -> Div {
    let key = path_key(path);
    let table = state.table(path);
    let visible = table.visible_rows(columns.len(), rows);
    let mut block = div().flex().flex_col();

    if rows.len() > metrics::TABLE_FILTER_THRESHOLD {
        let focus = state.focus(format!("table-filter-{key}"), cx);
        let selector = format!("session-view-table-filter-{seq}-{key}");
        let input_id = format!("view-table-filter-{seq}-{key}");
        let state_click = Rc::clone(state);
        let shell_click = shell.clone();
        let path_click = path.to_vec();
        let field = text_field(
            div()
                .id(gpui::SharedString::from(input_id))
                .debug_selector(move || selector.clone())
                .track_focus(&focus)
                .w_full()
                .h(unit(metrics::TABLE_FILTER_HEIGHT))
                .px(unit(8.0))
                .flex()
                .items_center()
                .rounded(unit(7.0))
                .border_1()
                .border_color(colors::BORDER.to_hsla())
                .bg(colors::BG_INPUT.to_hsla())
                .text_size(unit(12.0)),
            &table.filter,
            "Filter",
            &focus,
            move |text, _, cx| {
                state_click.mutate_table(&path_click, |table| {
                    text.clone_into(&mut table.filter);
                });
                notify(&shell_click, cx);
            },
        );
        block = block.child(field.mb(unit(metrics::TABLE_FILTER_GAP)));
    }

    let mut header = div()
        .flex()
        .items_center()
        .h(unit(metrics::TABLE_ROW_HEIGHT))
        .border_b_1()
        .border_color(colors::BORDER_FAINT.to_hsla())
        .text_size(unit(12.0))
        .text_color(colors::TEXT_MUTED.to_hsla());
    for (column_index, column) in columns.iter().enumerate() {
        let focus = state.focus(format!("table-head-{key}-{column_index}"), cx);
        let selector = format!("session-view-table-head-{seq}-{key}-{column_index}");
        let cell_id = format!("view-table-head-{seq}-{key}-{column_index}");
        let state_click = Rc::clone(state);
        let shell_click = shell.clone();
        let path_click = path.to_vec();
        let mut cell = div()
            .id(gpui::SharedString::from(cell_id))
            .debug_selector(move || selector.clone())
            .flex_1()
            .min_w(unit(0.0))
            .h_full()
            .flex()
            .items_center()
            .gap(unit(4.0))
            .truncate()
            .cursor_pointer()
            .keyboard_control()
            .track_focus(&focus)
            .hover(|style| style.text_color(colors::TEXT_2.to_hsla()))
            .on_click(move |_, _, cx| {
                state_click.mutate_table(&path_click, |table| table.toggle_sort(column_index));
                notify(&shell_click, cx);
            })
            .child(column.clone());
        if let Some(sort) = table.sort
            && sort.column == column_index
        {
            cell = cell.child(div().text_color(colors::TEXT_2.to_hsla()).child(
                match sort.direction {
                    SortDirection::Ascending => "↑",
                    SortDirection::Descending => "↓",
                },
            ));
        }
        header = header.child(cell);
    }
    block = block.child(header);

    for &original in visible.iter().take(metrics::TABLE_ROW_LIMIT) {
        let selector = format!("session-view-table-row-{seq}-{key}-{original}");
        let mut row = div()
            .debug_selector(move || selector.clone())
            .flex()
            .items_center()
            .h(unit(metrics::TABLE_ROW_HEIGHT))
            .border_b_1()
            .border_color(colors::BORDER_FAINT.to_hsla());
        for cell in &rows[original] {
            row = row.child(
                div()
                    .flex_1()
                    .min_w(unit(0.0))
                    .truncate()
                    .child(cell.clone()),
            );
        }
        block = block.child(row);
    }
    block
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(data: &[&[&str]]) -> Vec<Vec<String>> {
        data.iter()
            .map(|row| row.iter().map(|cell| (*cell).to_owned()).collect())
            .collect()
    }

    #[test]
    fn numeric_columns_sort_as_numbers() {
        let data = rows(&[&["small", "2"], &["large", "10"], &["middle", "3.5"]]);
        let mut state = TableState::default();
        state.toggle_sort(1);
        assert_eq!(
            state
                .visible_rows(2, &data)
                .iter()
                .map(|&index| index)
                .collect::<Vec<_>>(),
            vec![0, 2, 1]
        );
        state.toggle_sort(1);
        assert_eq!(state.visible_rows(2, &data), vec![1, 2, 0]);
    }

    #[test]
    fn text_columns_sort_without_changing_either_direction() {
        let data = rows(&[&["beta", "b"], &["Alpha", "a"], &["gamma", "c"]]);
        let mut state = TableState::default();
        state.toggle_sort(0);
        assert_eq!(state.visible_rows(2, &data), vec![1, 0, 2]);
        state.toggle_sort(0);
        assert_eq!(state.visible_rows(2, &data), vec![2, 0, 1]);
    }

    #[test]
    fn filter_matches_any_cell_case_insensitively_and_keeps_sort_order() {
        let data = rows(&[
            &["Crate", "Time"],
            &["zaino", "94"],
            &["zaino-daemon", "46"],
            &["zaino-config", "10"],
        ]);
        let mut state = TableState {
            filter: " ZAINO ".into(),
            ..TableState::default()
        };
        assert_eq!(state.visible_rows(2, &data), vec![1, 2, 3]);
        state.toggle_sort(1);
        assert_eq!(state.visible_rows(2, &data), vec![3, 2, 1]);
        state.toggle_sort(1);
        assert_eq!(state.visible_rows(2, &data), vec![1, 2, 3]);
        state.filter = "missing".into();
        assert!(state.visible_rows(2, &data).is_empty());
    }

    #[test]
    fn sorting_and_filtering_never_change_the_stored_rows() {
        let data = rows(&[&["b", "10"], &["a", "2"], &["c", "30"]]);
        let original = data.clone();
        let mut state = TableState {
            filter: "a".into(),
            ..TableState::default()
        };
        state.toggle_sort(1);
        let _ = state.visible_rows(2, &data);
        state.filter.clear();
        let _ = state.visible_rows(2, &data);
        assert_eq!(data, original);
    }
}
