//! Overlay slots for animated views.
//!
//! An animated view is rendered at the window root, outside the cached Shell
//! content. A placeholder in the normal layout records the window bounds of the
//! area it replaces, so a frame of the animation re-renders only that view.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AnyElement, Bounds, Canvas, Div, EntityId, ParentElement as _, Pixels, Rems, StyleRefinement,
    Styled as _, canvas, div, px,
};

/// The element bounds and the visible clip region of a layout placeholder.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SlotBounds {
    pub(crate) element: Bounds<Pixels>,
    pub(crate) clip: Bounds<Pixels>,
}

#[derive(Default)]
struct SlotState {
    bounds: Option<SlotBounds>,
    seen: u64,
}

/// Shared bounds of one animated placeholder.
#[derive(Clone)]
pub(crate) struct AnimationSlot {
    wake: EntityId,
    generation: Rc<Cell<u64>>,
    state: Rc<Cell<SlotState>>,
}

impl AnimationSlot {
    /// Creates an empty slot. A bounds change wakes `wake` for another root frame.
    pub(crate) fn new(wake: EntityId) -> Self {
        Self {
            wake,
            generation: Rc::new(Cell::new(1)),
            state: Rc::new(Cell::new(SlotState {
                bounds: None,
                seen: 0,
            })),
        }
    }

    /// Shares the layout generation of another slot.
    pub(crate) fn with_generation(mut self, generation: Rc<Cell<u64>>) -> Self {
        self.generation = generation;
        self
    }

    /// Starts a new layout pass of the view that holds the placeholder. Only that
    /// view calls this, so a reused cached view keeps its measured bounds.
    pub(crate) fn age(&self) {
        self.generation.set(self.generation.get() + 1);
    }

    pub(crate) fn bounds(&self) -> Option<SlotBounds> {
        let state = self.state.take();
        let current = if state.seen == self.generation.get() {
            state.bounds
        } else {
            None
        };
        self.state.set(state);
        current
    }

    /// Returns a transparent element that records its window bounds during layout.
    pub(crate) fn measure(&self) -> Canvas<()> {
        self.measure_overflowing(Rems::default())
    }

    /// Like [`Self::measure`], for a view that paints up to `outset` outside the
    /// placeholder.
    pub(crate) fn measure_overflowing(&self, outset: Rems) -> Canvas<()> {
        let slot = self.clone();
        canvas(
            move |bounds, window, _cx| {
                let mask = window.content_mask().bounds;
                let clip = intersect(bounds.dilate(outset.to_pixels(window.rem_size())), mask);
                // A placeholder that is scrolled out of view draws nothing.
                let next = (!intersect(bounds, mask).is_empty()).then_some(SlotBounds {
                    element: bounds,
                    clip,
                });
                let mut state = slot.state.take();
                let changed = state.bounds != next;
                state.bounds = next;
                state.seen = slot.generation.get();
                slot.state.set(state);
                if changed {
                    let wake = slot.wake;
                    window.on_next_frame(move |_, cx| cx.notify(wake));
                }
            },
            |_, (), _, _| {},
        )
    }
}

fn intersect(a: Bounds<Pixels>, b: Bounds<Pixels>) -> Bounds<Pixels> {
    let left = a.left().max(b.left());
    let top = a.top().max(b.top());
    let right = a.right().min(b.right());
    let bottom = a.bottom().min(b.bottom());
    if right <= left || bottom <= top {
        Bounds::new(a.origin, gpui::size(px(0.0), px(0.0)))
    } else {
        Bounds::new(
            gpui::point(left, top),
            gpui::size(right - left, bottom - top),
        )
    }
}

/// Places an animated view at its placeholder bounds, clipped to the visible area.
pub(crate) fn overlay(slot: &AnimationSlot, view: impl FnOnce() -> AnyElement) -> Option<Div> {
    let bounds = slot.bounds()?;
    let offset_x = bounds.element.origin.x - bounds.clip.origin.x;
    let offset_y = bounds.element.origin.y - bounds.clip.origin.y;
    let size = bounds.element.size;
    Some(
        div()
            .absolute()
            .left(bounds.clip.origin.x)
            .top(bounds.clip.origin.y)
            .w(bounds.clip.size.width)
            .h(bounds.clip.size.height)
            .overflow_hidden()
            .child(
                div()
                    .absolute()
                    .left(offset_x)
                    .top(offset_y)
                    .w(size.width)
                    .h(size.height)
                    .child(view()),
            ),
    )
}

/// Cached view style filling an overlay slot.
pub(crate) fn fill() -> StyleRefinement {
    StyleRefinement::default().size_full()
}
