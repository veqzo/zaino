//! Pure motion primitives for the Zaino Client (`DESIGN.md` §5–§6).

pub mod dither;
pub(crate) mod pulse;
pub mod tween;

pub use dither::{BAYER_4X4, DitherCell, lit_cells};
pub use tween::Tween;
