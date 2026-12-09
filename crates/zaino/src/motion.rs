//! Pure motion primitives for the Zaino Client (`DESIGN.md` §5–§6).

pub mod dither;
pub mod tween;

pub use dither::{BAYER_4X4, DitherCell, hold_delete_cells, lit_cells, regenerate_bar_cells};
pub use tween::Tween;
