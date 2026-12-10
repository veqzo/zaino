//! Pure motion primitives for the Zaino Client (`DESIGN.md` §5–§6).

pub mod dither;
pub mod pulse;
pub mod tween;

pub use dither::{BAYER_4X4, DitherCell, lit_cells};
pub use pulse::{DOT_DIAMETER, PULSE_PERIOD, PulseFrame, pulse_frame};
pub use tween::Tween;
