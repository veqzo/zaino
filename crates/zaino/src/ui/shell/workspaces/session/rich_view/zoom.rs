pub(crate) const MIN_SCALE: f32 = 0.5;
pub(crate) const MAX_SCALE: f32 = 3.0;

/// Graph transform: screen = base * scale + offset, in view units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Zoom {
    scale: f32,
    offset: (f32, f32),
}

impl Default for Zoom {
    fn default() -> Self {
        Self {
            scale: 1.,
            offset: (0., 0.),
        }
    }
}

impl Zoom {
    pub(crate) fn scale(self) -> f32 {
        self.scale
    }

    pub(crate) fn offset(self) -> (f32, f32) {
        self.offset
    }

    #[cfg(test)]
    pub(crate) fn project(self, point: (f32, f32)) -> (f32, f32) {
        (
            point.0 * self.scale + self.offset.0,
            point.1 * self.scale + self.offset.1,
        )
    }

    #[cfg(test)]
    pub(crate) fn unproject(self, point: (f32, f32)) -> (f32, f32) {
        (
            (point.0 - self.offset.0) / self.scale,
            (point.1 - self.offset.1) / self.scale,
        )
    }

    /// Zooms by `factor` while the base point under `pointer` stays there.
    pub(crate) fn zoom_at(&mut self, pointer: (f32, f32), factor: f32) {
        let scale = (self.scale * factor).clamp(MIN_SCALE, MAX_SCALE);
        let ratio = scale / self.scale;
        self.offset = (
            pointer.0 - (pointer.0 - self.offset.0) * ratio,
            pointer.1 - (pointer.1 - self.offset.1) * ratio,
        );
        self.scale = scale;
    }

    pub(crate) fn pan_by(&mut self, delta: (f32, f32)) {
        self.offset.0 += delta.0;
        self.offset.1 += delta.1;
    }

    pub(crate) fn fit(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_keeps_the_point_under_the_pointer_fixed() {
        let mut zoom = Zoom::default();
        zoom.zoom_at((100., 50.), 2.);
        assert_eq!(zoom.scale(), 2.);

        // The base point under the pointer stays under the pointer after zoom.
        let before = zoom.unproject((100., 50.));
        assert!((before.0 - 100.).abs() < 0.001);
        assert!((before.1 - 50.).abs() < 0.001);
        let screen = zoom.project(before);
        assert!((screen.0 - 100.).abs() < 0.001);
        assert!((screen.1 - 50.).abs() < 0.001);

        zoom.zoom_at((100., 50.), 0.5);
        assert!((zoom.scale() - 1.).abs() < 0.001);
        assert!(zoom.offset().0.abs() < 0.001);
        assert!(zoom.offset().1.abs() < 0.001);
    }

    #[test]
    fn zoom_clamps_scale_pans_and_fits_back() {
        let mut zoom = Zoom::default();
        for _ in 0..20 {
            zoom.zoom_at((40., 20.), 1.5);
        }
        assert_eq!(zoom.scale(), MAX_SCALE);
        for _ in 0..20 {
            zoom.zoom_at((40., 20.), 0.5);
        }
        assert_eq!(zoom.scale(), MIN_SCALE);
        zoom.fit();
        zoom.pan_by((12., -8.));
        assert_eq!(zoom.offset().0, 12.);
        assert_eq!(zoom.offset().1, -8.);
        zoom.fit();
        assert_eq!(zoom, Zoom::default());
        assert_eq!(zoom.scale(), 1.);
        assert_eq!(zoom.offset(), (0., 0.));
    }
}
