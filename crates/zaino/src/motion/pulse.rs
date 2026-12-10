//! Sync pulse ring math (`DESIGN.md` §5.3).
//!
//! One loop lasts two seconds: the ring expands from 6 to 18 px and fades from 0.7 to 0
//! over the first 70 percent, then stays hidden for the rest of the loop.

use std::time::Duration;

/// Full pulse-ring loop duration.
pub const PULSE_PERIOD: Duration = Duration::from_secs(2);
/// Fraction of the loop in which the ring is visible.
pub const PULSE_VISIBLE_FRACTION: f32 = 0.7;
/// Diameter of the status dot in pixels.
pub const DOT_DIAMETER: f32 = 6.0;
/// Maximum pulse-ring diameter in pixels.
pub const RING_MAX_DIAMETER: f32 = 18.0;
/// Peak pulse-ring opacity.
pub const RING_PEAK_OPACITY: f32 = 0.7;

/// One sampled frame of the pulse ring.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PulseFrame {
    /// Ring diameter in pixels.
    pub diameter: f32,
    /// Ring opacity from 0 to 1.
    pub opacity: f32,
}

/// Samples the pulse ring at the normalized loop phase `phase` (`0.0..1.0`).
///
/// Returns [`None`] while the ring is hidden in the last 30 percent of the loop.
pub fn pulse_frame(phase: f32) -> Option<PulseFrame> {
    let phase = phase.rem_euclid(1.0);
    if phase >= PULSE_VISIBLE_FRACTION {
        return None;
    }
    let progress = phase / PULSE_VISIBLE_FRACTION;
    Some(PulseFrame {
        diameter: DOT_DIAMETER + (RING_MAX_DIAMETER - DOT_DIAMETER) * progress,
        opacity: RING_PEAK_OPACITY * (1.0 - progress),
    })
}

/// Returns whether the pulse ring is visible at `phase`.
#[cfg(test)]
pub(crate) fn pulse_active(phase: f32) -> bool {
    pulse_frame(phase).is_some()
}

#[cfg(test)]
mod tests {
    use super::{
        DOT_DIAMETER, PULSE_PERIOD, PULSE_VISIBLE_FRACTION, RING_MAX_DIAMETER, RING_PEAK_OPACITY,
        pulse_active, pulse_frame,
    };

    #[test]
    fn pulse_starts_at_dot_size_and_peaks_at_full_ring() {
        let start = pulse_frame(0.0).expect("visible");
        assert!((start.diameter - DOT_DIAMETER).abs() < 1e-4);
        assert!((start.opacity - RING_PEAK_OPACITY).abs() < 1e-4);

        let almost = pulse_frame(PULSE_VISIBLE_FRACTION - 1e-4).expect("visible");
        assert!((almost.diameter - RING_MAX_DIAMETER).abs() < 0.01);
        assert!(almost.opacity < 0.01);
    }

    #[test]
    fn pulse_hides_for_the_last_thirty_percent_of_the_loop() {
        assert!(pulse_active(PULSE_VISIBLE_FRACTION - 0.01));
        assert!(!pulse_active(PULSE_VISIBLE_FRACTION));
        assert!(!pulse_active(0.9));
        assert!(pulse_active(1.0), "phase wraps back to the start");
        assert_eq!(PULSE_PERIOD.as_millis(), 2000);
    }
}
