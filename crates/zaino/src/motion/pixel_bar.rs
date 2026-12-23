//! Pure pixel-bar math for the Regenerate drift action (`DESIGN.md` §5.4 C).

use super::dither::{BAYER_4X4, DitherTone};

/// Regenerate pixel bar column count (`DESIGN.md` §5.4 C).
pub(crate) const BAR_COLS: usize = 80;
/// Regenerate pixel bar row count (`DESIGN.md` §5.4 C).
pub(crate) const BAR_ROWS: usize = 4;
/// Regenerate pixel bar animation duration (`DESIGN.md` §5.4 C).
pub(crate) const BAR_DURATION: std::time::Duration = std::time::Duration::from_millis(1200);

/// One lit cell in the pixel bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelCell {
    /// Column index.
    pub col: usize,
    /// Row index.
    pub row: usize,
    /// Accent leading edge or success trail.
    pub tone: DitherTone,
}

/// Computes lit pixel-bar cells for `progress` in `0.0..=1.0`.
///
/// Under Reduce motion the bar jumps to its end state instead of animating. The bar uses the
/// same 4x4 Bayer thresholds as the Pixel Wave, a `p * 480` front, a soft edge of 80, and a
/// single accent tone over the bar track (`DESIGN.md` §5.4 C).
#[expect(
    clippy::cast_precision_loss,
    reason = "bar dimensions are small fixed UI cell counts"
)]
#[must_use]
pub fn bar_cells(progress: f32, cols: usize, rows: usize, reduce_motion: bool) -> Vec<PixelCell> {
    if cols == 0 || rows == 0 {
        return Vec::new();
    }
    let progress = if reduce_motion {
        1.0
    } else {
        progress.clamp(0.0, 1.0)
    };
    let front = progress * 480.0;

    let mut cells = Vec::new();
    for row in 0..rows {
        for col in 0..cols {
            let index = (col % 4) + 4 * (row % 4);
            let threshold = (f32::from(BAYER_4X4[index]) + 0.5) / 16.0;
            let x = col as f32 * 5.0;
            if (front - x) / 80.0 > threshold {
                cells.push(PixelCell {
                    col,
                    row,
                    tone: DitherTone::Accent,
                });
            }
        }
    }
    cells
}

#[cfg(test)]
mod tests {
    use super::bar_cells;
    use crate::motion::dither::DitherTone;

    #[test]
    fn bar_grows_with_progress() {
        let empty = bar_cells(0.0, 80, 4, false);
        let half = bar_cells(0.5, 80, 4, false);
        let full = bar_cells(1.0, 80, 4, false);

        assert_eq!(empty, Vec::new());
        assert!(half.len() < full.len());
        assert_eq!(full.len(), 80 * 4);
        assert!(half.iter().all(|cell| cell.tone == DitherTone::Accent));
    }

    #[test]
    fn bar_uses_the_design_soft_edge_and_bayer_thresholds() {
        let half = bar_cells(0.5, 80, 4, false);
        // Worked example for front = 0.5 * 480 = 240 and soft edge 80:
        // row 0 columns 0..=44, row 1 0..=41, row 2 0..=46, row 3 0..=39.
        assert_eq!(half.len(), 160);
        let lit =
            |col: usize, row: usize| half.iter().any(|cell| cell.col == col && cell.row == row);
        for row in 0..4 {
            let columns = half
                .iter()
                .filter(|cell| cell.row == row)
                .map(|cell| cell.col)
                .collect::<Vec<_>>();
            let expected = [42, 38, 42, 38][row];
            assert_eq!(columns.len(), expected, "row {row}");
        }
        assert!(lit(44, 0));
        assert!(!lit(47, 0));
        assert!(!lit(40, 1));
        assert!(lit(41, 1));
        assert!(lit(46, 2));
        assert!(!lit(45, 2));
        assert!(!lit(43, 3));
        assert_eq!(bar_cells(0.0, 80, 4, false), Vec::new());
    }

    #[test]
    fn reduce_motion_jumps_to_the_end_state() {
        assert_eq!(bar_cells(0.0, 80, 4, true).len(), 80 * 4);
    }

    #[test]
    fn zero_sized_bar_produces_no_cells() {
        assert_eq!(bar_cells(0.5, 0, 4, false), Vec::new());
        assert_eq!(bar_cells(0.5, 80, 0, false), Vec::new());
    }
}
