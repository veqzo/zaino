//! Pure motion primitives for the Zaino Client (`DESIGN.md` §5–§6).

pub mod dither;
pub mod hold_delete;
pub mod orb;
pub mod pixel_bar;
pub(crate) mod pulse;
pub mod tween;

pub use dither::{BAYER_4X4, DitherCell, lit_cells, lit_cells_scaled};
pub use pixel_bar::{PixelCell, bar_cells};
pub use tween::Tween;
