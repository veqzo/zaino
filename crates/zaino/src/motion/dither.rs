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
pub fn lit_cells(
    t: f32,
    panel_width: f32,
    panel_height: f32,
    reduce_motion: bool,
) -> Vec<DitherCell> {
    lit_cells_scaled(t, panel_width, panel_height, reduce_motion, 1.0)
}

/// Computes lit cells for the Pixel Wave in window pixels at `scale`.
///
/// The wave is defined at 100 % UI scale (`scale = 1.0`, a 16px rem). The grid, squares,
/// span, wave amplitude and width all scale together so the look is the same at every rem
/// size (`DESIGN.md` §3, §5.4 A).
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "grid cell counts are bounded by UI panel pixel dimensions"
)]
pub fn lit_cells_scaled(
    t: f32,
    panel_width: f32,
    panel_height: f32,
    reduce_motion: bool,
    scale: f32,
) -> Vec<DitherCell> {
    if reduce_motion
        || !scale.is_finite()
        || scale <= 0.0
        || panel_width <= 0.0
        || panel_height <= 0.0
    {
        return Vec::new();
    }

    let width = panel_width / scale;
    let height = panel_height / scale;
    let t = t.clamp(0.0, 1.0);
    let cols = (width / 10.0).ceil() as usize;
    let rows = (height / 10.0).ceil() as usize;
    let front = -160.0 + t * (width + 320.0);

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
                    x: x * scale,
                    y: y * scale,
                    size: 6.0 * scale,
                    tone,
                });
            }
        }
    }
    cells
}

#[cfg(test)]
mod tests {
    use super::{DitherTone, lit_cells, lit_cells_scaled};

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
    fn lit_cells_scales_grid_and_squares_with_rem() {
        let base = lit_cells_scaled(0.5, 1020.0, 780.0, false, 1.0);
        let scaled = lit_cells_scaled(0.5, 1020.0 * 1.25, 780.0 * 1.25, false, 1.25);
        assert_eq!(base.len(), scaled.len());
        for (unit, big) in base.iter().zip(scaled.iter()) {
            assert!((big.x - unit.x * 1.25).abs() < 1e-3);
            assert!((big.y - unit.y * 1.25).abs() < 1e-3);
            assert!((big.size - 7.5).abs() < 1e-3);
            assert_eq!(unit.tone, big.tone);
        }
        assert_eq!(lit_cells_scaled(0.5, 1020.0, 780.0, false, 0.0).len(), 0);
    }
}
