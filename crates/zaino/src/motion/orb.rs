//! Pure dot-orb math for the Lineups page (`DESIGN.md` §5.4 D).

use std::time::Duration;

/// Number of points on the Fibonacci sphere.
pub const POINT_COUNT: usize = 380;
/// Sphere radius in pixels at 100% scale.
pub const RADIUS: f32 = 108.0;
/// Orb box width in pixels at 100% scale.
pub const BOX_WIDTH: f32 = 310.0;
/// Orb box height in pixels at 100% scale.
pub const BOX_HEIGHT: f32 = 274.0;
/// Orb centre x in pixels at 100% scale.
pub const CENTER_X: f32 = 155.0;
/// Orb centre y in pixels at 100% scale.
pub const CENTER_Y: f32 = 128.0;
/// Orb rotation speed: one radian in 5.2 seconds.
pub const RADIANS_PER_SECOND: f32 = 1.0 / 5.2;
/// Duration of the Lineup colour sweep.
pub const SWEEP_DURATION: Duration = Duration::from_millis(700);
/// Alpha of the front dots.
pub const FRONT_ALPHA: f32 = 1.0;
/// Alpha of the back dots.
pub const BACK_ALPHA: f32 = 0.4;
/// Alpha multiplier for Roles other than the highlighted Role.
pub const HIGHLIGHT_DIM: f32 = 0.14;

/// One visible point on the orb.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OrbPoint {
    /// Fibonacci point index in `0..POINT_COUNT`.
    pub index: usize,
    /// Screen x in the 310 px wide orb box at 100% scale.
    pub x: f32,
    /// Screen y in the 274 px high orb box at 100% scale.
    pub y: f32,
    /// Dot radius in pixels at 100% scale.
    pub radius: f32,
    /// Combined depth and highlight alpha.
    pub alpha: f32,
    /// Equal-slice Role index in `0..role_count`.
    pub role: usize,
    /// Sphere y in `-1.0..=1.0`, where `1.0` is the top.
    pub normalized_y: f32,
}

#[expect(
    clippy::cast_precision_loss,
    reason = "the point index is a small fixed count of 380"
)]
fn golden_base(index: usize) -> f32 {
    (index as f32 * 2.399_96).rem_euclid(std::f32::consts::TAU)
}

/// Returns the equal angular Role slice for Fibonacci point `index`.
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the Role count and point index are small fixed UI counts"
)]
pub fn orb_role(index: usize, role_count: usize) -> usize {
    if role_count == 0 {
        return 0;
    }
    let role = (golden_base(index) / std::f32::consts::TAU * role_count as f32).floor() as usize;
    role.min(role_count - 1)
}

/// Computes the visible orb points for `angle`, Role count and optional highlighted Role.
#[expect(
    clippy::cast_precision_loss,
    reason = "the point index and point count are small fixed UI counts"
)]
pub fn orb_points(angle: f32, role_count: usize, selected_role: Option<usize>) -> Vec<OrbPoint> {
    if role_count == 0 {
        return Vec::new();
    }
    let mut points = Vec::with_capacity(POINT_COUNT);
    for index in 0..POINT_COUNT {
        let i = index as f32;
        let normalized_y = 1.0 - 2.0 * (i + 0.5) / POINT_COUNT as f32;
        let ring = (1.0 - normalized_y * normalized_y).sqrt();
        let base = golden_base(index);
        let theta = base + angle;
        let depth = theta.sin() * ring;
        if depth < -0.25 {
            continue;
        }
        let role = orb_role(index, role_count);
        let alpha = if depth > 0.45 {
            FRONT_ALPHA
        } else {
            BACK_ALPHA
        } * if selected_role.is_some_and(|selected| selected != role) {
            HIGHLIGHT_DIM
        } else {
            1.0
        };
        let x = CENTER_X + theta.cos() * ring * RADIUS;
        let y = CENTER_Y - normalized_y * RADIUS;
        let radius = 0.9 + depth.max(0.0) * 1.9;
        points.push(OrbPoint {
            index,
            x,
            y,
            radius,
            alpha,
            role,
            normalized_y,
        });
    }
    points
}

/// Returns whether a point at `normalized_y` uses the new Lineup colour during a sweep.
pub fn sweep_uses_new(normalized_y: f32, sweep: f32) -> bool {
    (1.0 - normalized_y) / 2.0 < sweep
}

#[cfg(test)]
mod tests {
    use super::{
        BACK_ALPHA, BOX_HEIGHT, BOX_WIDTH, FRONT_ALPHA, HIGHLIGHT_DIM, POINT_COUNT,
        RADIANS_PER_SECOND, SWEEP_DURATION, orb_points, orb_role, sweep_uses_new,
    };

    #[test]
    fn one_radian_takes_five_point_two_seconds() {
        assert!((RADIANS_PER_SECOND * 5.2 - 1.0).abs() < 1e-5);
        assert_eq!(SWEEP_DURATION.as_millis(), 700);
    }

    #[test]
    fn role_slices_are_equal_for_one_three_four_and_seven_roles() {
        for n in [1, 3, 4, 7] {
            let mut counts = vec![0_usize; n];
            for index in 0..POINT_COUNT {
                let role = orb_role(index, n);
                assert!(role < n);
                counts[role] += 1;
            }
            assert!(counts.iter().all(|&count| count > 0), "n={n}: {counts:?}");
            let max = counts.iter().copied().max().unwrap_or_default();
            let min = counts.iter().copied().min().unwrap_or_default();
            assert!(max - min <= 2, "n={n}: {counts:?}");
        }
    }

    #[test]
    fn orb_points_match_the_design_formula_and_skip_the_back_side() {
        let points = orb_points(0.0, 4, None);
        // At angle 0 exactly 235 of the 380 Fibonacci points are on the visible side.
        assert_eq!(points.len(), 235);
        assert!(points.iter().all(|point| point.index != 10));
        assert!(points.iter().all(|point| point.role < 4));
        assert!(
            points
                .iter()
                .all(|point| point.radius >= 0.9 && point.radius <= 2.8)
        );
        assert!(
            points
                .iter()
                .all(|point| (0.0..=BOX_WIDTH).contains(&point.x)
                    && (0.0..=BOX_HEIGHT).contains(&point.y))
        );
        // First point: y = 1 - 1/380, z = 0, role 0.
        let first = points[0];
        assert_eq!(first.index, 0);
        assert_eq!(first.role, 0);
        assert!((first.normalized_y - (1.0 - 1.0 / 380.0)).abs() < 1e-5);
        assert!((first.x - 162.83).abs() < 0.02);
        assert!((first.y - 20.284).abs() < 0.02);
        assert!((first.radius - 0.9).abs() < 1e-5);
        assert!((first.alpha - 0.4).abs() < 1e-5);
    }

    #[test]
    fn one_role_uses_only_role_zero_and_front_points_are_opaque() {
        let points = orb_points(0.0, 1, None);
        assert!(points.iter().all(|point| point.role == 0));
        assert!(points.iter().any(|point| (point.alpha - 1.0).abs() < 1e-5));
        assert!(points.iter().any(|point| (point.alpha - 0.4).abs() < 1e-5));
    }

    #[test]
    fn selected_role_dims_other_roles_to_fourteen_percent() {
        let points = orb_points(0.0, 4, Some(1));
        let mut dimmed = points.iter().filter(|point| point.role != 1);
        let selected = points.iter().filter(|point| point.role == 1);
        assert!(dimmed.clone().count() > 0);
        assert!(selected.clone().count() > 0);
        assert!(
            dimmed
                .clone()
                .all(|point| point.alpha <= HIGHLIGHT_DIM + 1e-5)
        );
        assert!(selected.clone().all(|point| point.alpha >= 0.4 - 1e-5));
        assert!(
            selected
                .clone()
                .any(|point| (point.alpha - 1.0).abs() < 1e-5)
        );
        assert!(dimmed.any(|point| (point.alpha - BACK_ALPHA * HIGHLIGHT_DIM).abs() < 1e-5));
        assert!(dimmed.any(|point| (point.alpha - FRONT_ALPHA * HIGHLIGHT_DIM).abs() < 1e-5));
    }

    #[test]
    fn sweep_colour_rule_moves_from_top_to_bottom() {
        // Top point (normalized_y = 1) switches first; bottom point switches last.
        assert!(sweep_uses_new(1.0, 0.01));
        assert!(!sweep_uses_new(-1.0, 0.5));
        assert!(!sweep_uses_new(0.0, 0.5));
        assert!(sweep_uses_new(-0.99, 0.999));
        assert!(!sweep_uses_new(1.0, 0.0));
    }
}
