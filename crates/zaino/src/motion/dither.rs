//! Ordered 4x4 Bayer dither math for Zaino pixel effects (`DESIGN.md` §5.4).

/// Standard 4x4 Bayer threshold matrix (`DESIGN.md` §5.4 A).
pub const BAYER_4X4: [u8; 16] = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];

/// Colour role for a lit dither cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DitherTone {
    /// Leading edge accent (`#8b7cff`).
    Accent,
    /// Trailing edge success (`#5fe0a8`).
    Success,
    /// Hold-to-delete active red (`#d9434b`).
    DangerHold,
}

/// Single lit square produced by Bayer dither math.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DitherCell {
    /// Left coordinate in pixels relative to the effect bounds.
    pub x: f32,
    /// Top coordinate in pixels relative to the effect bounds.
    pub y: f32,
    /// Square side length in pixels.
    pub size: f32,
    /// Semantic colour tone for this cell.
    pub tone: DitherTone,
}

fn bayer_threshold(cx: usize, cy: usize) -> f32 {
    let idx = (cx % 4) + 4 * (cy % 4);
    (f32::from(BAYER_4X4[idx]) + 0.5) / 16.0
}

/// Computes lit cells for the Pixel Wave overlay (`DESIGN.md` §5.4 A).
///
/// Uses a 10px grid of 6px squares. Returns an empty list when `reduce_motion` is `true`
/// or `panel_width <= 0.0` / `panel_height <= 0.0`.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "grid cell counts are bounded by UI panel pixel dimensions"
)]
pub fn lit_cells(
    t: f32,
    panel_width: f32,
    panel_height: f32,
    reduce_motion: bool,
) -> Vec<DitherCell> {
    if reduce_motion || panel_width <= 0.0 || panel_height <= 0.0 {
        return Vec::new();
    }

    let t = t.clamp(0.0, 1.0);
    let cols = (panel_width / 10.0).ceil() as usize;
    let rows = (panel_height / 10.0).ceil() as usize;
    let front = -160.0 + t * (panel_width + 320.0);

    let mut cells = Vec::new();
    for cy in 0..rows {
        let y = (cy as f32) * 10.0;
        let wave_offset = (y / 60.0 + t * 6.0).sin() * 40.0;
        for cx in 0..cols {
            let x = (cx as f32) * 10.0;
            let k = 1.0 - (x - front - wave_offset).abs() / 110.0;
            if k > bayer_threshold(cx, cy) {
                let tone = if x > front {
                    DitherTone::Accent
                } else {
                    DitherTone::Success
                };
                cells.push(DitherCell {
                    x,
                    y,
                    size: 6.0,
                    tone,
                });
            }
        }
    }
    cells
}

/// Computes lit cells for the Regenerate pixel bar (`DESIGN.md` §5.4 C).
///
/// 80x4 grid of 4px squares on a 5px grid, `front = p * 480.0`, soft edge 80px.
#[expect(
    clippy::cast_precision_loss,
    reason = "fixed 80x4 grid indices fit losslessly in f32"
)]
pub fn regenerate_bar_cells(progress: f32, reduce_motion: bool) -> Vec<DitherCell> {
    let p = if reduce_motion {
        1.0
    } else {
        progress.clamp(0.0, 1.0)
    };
    let front = p * 480.0;
    let mut cells = Vec::new();
    for cy in 0..4_usize {
        let y = (cy as f32) * 5.0;
        for cx in 0..80_usize {
            let px = (cx as f32) * 5.0;
            let k = (front - px) / 80.0;
            if k > bayer_threshold(cx, cy) {
                cells.push(DitherCell {
                    x: px,
                    y,
                    size: 4.0,
                    tone: DitherTone::Accent,
                });
            }
        }
    }
    cells
}

/// Computes lit cells for the Hold-to-delete pixel bar (`DESIGN.md` §5.4 B).
///
/// 81 columns x 12 rows on a 5px grid (4px squares), skipping every 5th column as a gap.
#[expect(
    clippy::cast_precision_loss,
    reason = "fixed 81x12 grid indices fit losslessly in f32"
)]
pub fn hold_delete_cells(progress: f32, reduce_motion: bool) -> Vec<DitherCell> {
    let p = if reduce_motion && progress > 0.0 {
        1.0
    } else {
        progress.clamp(0.0, 1.0)
    };
    let front = p * (406.0 + 120.0);
    let mut cells = Vec::new();
    for cy in 0..12_usize {
        let y = (cy as f32) * 5.0;
        for cx in 0..81_usize {
            if cx % 5 == 4 {
                continue;
            }
            let px = (cx as f32) * 5.0;
            let k = (front - px) / 120.0;
            if k > bayer_threshold(cx, cy) {
                cells.push(DitherCell {
                    x: px,
                    y,
                    size: 4.0,
                    tone: DitherTone::DangerHold,
                });
            }
        }
    }
    cells
}

#[cfg(test)]
mod tests {
    use super::{DitherTone, hold_delete_cells, lit_cells, regenerate_bar_cells};

    #[test]
    fn lit_cells_moves_wavefront_across_panel_and_splits_tones() {
        let mid = lit_cells(0.5, 1020.0, 780.0, false);
        assert_ne!(mid.len(), 0);
        assert!(mid.iter().all(|c| (c.size - 6.0).abs() < f32::EPSILON));
        assert!(mid.iter().any(|c| c.tone == DitherTone::Accent));
        assert!(mid.iter().any(|c| c.tone == DitherTone::Success));

        // At t = 0.0 the front is at -160, so only the leading accent edge can appear.
        let start = lit_cells(0.0, 1020.0, 780.0, false);
        assert!(start.iter().all(|c| c.tone == DitherTone::Accent));
    }

    #[test]
    fn lit_cells_disables_wave_under_reduce_motion() {
        assert_eq!(lit_cells(0.5, 1020.0, 780.0, true).len(), 0);
    }

    #[test]
    fn regenerate_and_hold_delete_cells_respect_grid_and_completion() {
        let regen_full = regenerate_bar_cells(1.0, false);
        assert_eq!(regen_full.len(), 80 * 4);

        let regen_reduced = regenerate_bar_cells(0.2, true);
        assert_eq!(regen_reduced.len(), 80 * 4);

        let hold_empty = hold_delete_cells(0.0, false);
        assert_eq!(hold_empty.len(), 0);

        let hold_full = hold_delete_cells(1.0, false);
        // 81 columns skipping every 5th (cx % 5 == 4 -> 16 skipped) = 65 columns * 12 rows = 780.
        assert_eq!(hold_full.len(), 65 * 12);
    }
}
