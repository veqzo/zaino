//! Layout reads for tests.
//!
//! A simulated window draws only when a test runs a frame. A read of the last
//! frame can be stale, and then an "element is gone" assertion proves nothing.

use gpui::{Bounds, Pixels, VisualTestContext};

pub(crate) trait DrawnBounds {
    /// Runs ready tasks and a pending frame, then returns the element's bounds.
    fn drawn_bounds(&mut self, selector: &'static str) -> Option<Bounds<Pixels>>;
}

impl DrawnBounds for VisualTestContext {
    fn drawn_bounds(&mut self, selector: &'static str) -> Option<Bounds<Pixels>> {
        self.run_until_parked_with_frame();
        self.debug_bounds(selector)
    }
}
