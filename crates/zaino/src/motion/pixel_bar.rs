//! Pure pixel-bar math for the Regenerate drift action (`DESIGN.md` §5.4 C).

use super::dither::{BAYER_4X4, DitherTone};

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
/// same 4x4 Bayer thresholds as the Pixel Wave, so the leading edge stays dithered.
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

    let mut cells = Vec::new();
    for row in 0..rows {
        for col in 0..cols {
            let index = (col % 4) + 4 * (row % 4);
            let threshold = (f32::from(BAYER_4X4[index]) + 0.5) / 16.0;
            let position = (col as f32 + threshold) / cols as f32;
            if position <= progress {
                let tone = if position > progress - 0.08 {
                    DitherTone::Accent
                } else {
                    DitherTone::Success
                };
                cells.push(PixelCell { col, row, tone });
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
        let empty = bar_cells(0.0, 40, 5, false);
        let half = bar_cells(0.5, 40, 5, false);
        let full = bar_cells(1.0, 40, 5, false);

        assert_eq!(empty, Vec::new());
        assert!(half.len() < full.len());
        assert_eq!(full.len(), 40 * 5);
        assert!(half.iter().any(|cell| cell.tone == DitherTone::Accent));
        assert!(half.iter().any(|cell| cell.tone == DitherTone::Success));
    }

    #[test]
    fn reduce_motion_jumps_to_the_end_state() {
        assert_eq!(bar_cells(0.0, 40, 5, true).len(), 40 * 5);
    }

    #[test]
    fn zero_sized_bar_produces_no_cells() {
        assert_eq!(bar_cells(0.5, 0, 5, false), Vec::new());
        assert_eq!(bar_cells(0.5, 40, 0, false), Vec::new());
    }
}
