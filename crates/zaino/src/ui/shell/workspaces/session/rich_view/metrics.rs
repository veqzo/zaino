//! Fixed block sizes used for the Rich View frame height and fade (§17.3).

/// Inner height of the frame before the first widget: padding, border and header.
pub(super) fn base_height() -> f32 {
    52.0
}

/// Vertical gap between top-level widgets.
pub(super) const BLOCK_GAP: f32 = 16.0;
/// Vertical gap between widgets inside a tab.
pub(super) const TABS_GAP: f32 = 12.0;
/// Maximum visible height of a Rich View in a message.
pub(super) const MAX_FRAME_HEIGHT: f32 = 480.0;
/// Outer height of the segmented tab bar.
pub(super) const TAB_BAR_HEIGHT: f32 = 32.0;
/// Height of one bar chart row.
pub(super) const CHART_ROW_HEIGHT: f32 = 24.0;
/// Height of one table row or its header.
pub(super) const TABLE_ROW_HEIGHT: f32 = 28.0;
/// Height of the table filter field.
pub(super) const TABLE_FILTER_HEIGHT: f32 = 28.0;
/// Gap under the table filter field.
pub(super) const TABLE_FILTER_GAP: f32 = 8.0;
/// Tables with more rows than this show a filter field.
pub(super) const TABLE_FILTER_THRESHOLD: usize = 10;
/// Maximum table rows drawn in a message before the fade.
pub(super) const TABLE_ROW_LIMIT: usize = 17;

/// Stack heights with `gap` between adjacent items.
pub(super) fn stack_height(heights: impl IntoIterator<Item = f32>, gap: f32) -> f32 {
    let mut total = 0.0;
    let mut first = true;
    for height in heights {
        if !first {
            total += gap;
        }
        total += height;
        first = false;
    }
    total
}

/// Block height of a bar chart.
#[expect(
    clippy::cast_precision_loss,
    reason = "bar and row counts are small enough for layout pixels"
)]
pub(super) fn chart_height(rows: usize) -> f32 {
    rows as f32 * CHART_ROW_HEIGHT
}

/// Block height of a table, including its filter field when shown.
#[expect(
    clippy::cast_precision_loss,
    reason = "bar and row counts are small enough for layout pixels"
)]
pub(super) fn table_height(total_rows: usize, visible_rows: usize) -> f32 {
    let rows_shown = visible_rows.min(TABLE_ROW_LIMIT);
    let table = TABLE_ROW_HEIGHT * (rows_shown + 1) as f32;
    if total_rows > TABLE_FILTER_THRESHOLD {
        table + TABLE_FILTER_HEIGHT + TABLE_FILTER_GAP
    } else {
        table
    }
}

/// Block height of a tabs widget with the active tab's content height.
pub(super) fn tabs_height(children_height: f32) -> f32 {
    TAB_BAR_HEIGHT + TABS_GAP + children_height
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_block_heights_match_the_rendered_blocks() {
        assert_eq!(base_height(), 52.0);
        assert_eq!(stack_height([44.0, 40.0], BLOCK_GAP), 100.0);
        assert_eq!(chart_height(4), 96.0);
        assert_eq!(table_height(3, 3), 112.0);
        assert_eq!(table_height(11, 11), 372.0);
        assert_eq!(table_height(24, 24), 540.0);
        assert_eq!(
            table_height(12, 0),
            28.0 + TABLE_FILTER_HEIGHT + TABLE_FILTER_GAP
        );
        assert_eq!(tabs_height(44.0), 88.0);
    }
}
