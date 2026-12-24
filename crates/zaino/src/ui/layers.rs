//! The paint order of the layers above the page.
//!
//! The page and the animation layers at the window root draw first. Each layer
//! above them is deferred, so it covers them. A layer records itself while it
//! paints, so the caret of a text field draws just above the layer of that field
//! and below every higher layer.

use gpui::{
    AnyElement, App, Bounds, Deferred, Element, ElementId, Global, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, Pixels, Window, deferred,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Layer {
    /// The page itself, which is not deferred.
    #[default]
    Page,
    /// Floats over the page, below its popovers, such as the island.
    Float,
    /// A popover or a menu of a page.
    Popover,
    /// A toast, a dialog, or another overlay of the window.
    Overlay,
    Palette,
}

impl Layer {
    pub(crate) const ALL: [Self; 5] = [
        Self::Page,
        Self::Float,
        Self::Popover,
        Self::Overlay,
        Self::Palette,
    ];

    const fn priority(self) -> usize {
        match self {
            Self::Page => 0,
            Self::Float => 2,
            Self::Popover => 4,
            Self::Overlay => 6,
            Self::Palette => 8,
        }
    }

    /// The priority of the caret of a field in this layer.
    pub(crate) const fn caret_priority(self) -> usize {
        self.priority() + 1
    }

    /// The layer that paints now.
    pub(crate) fn current(cx: &App) -> Self {
        cx.try_global::<Current>()
            .map_or_else(Self::default, |current| current.0)
    }

    /// Draws `child` in this layer. The layout of the child does not change.
    pub(crate) fn raise(self, child: impl IntoElement) -> Deferred {
        deferred(Raised {
            layer: self,
            child: child.into_any_element(),
        })
        .with_priority(self.priority())
    }
}

/// The window frame: above every layer and caret, so that it stays usable.
pub(crate) const FRAME_PRIORITY: usize = 10;

struct Current(Layer);

impl Global for Current {}

struct Raised {
    layer: Layer,
    child: AnyElement,
}

impl Element for Raised {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let below = Layer::current(cx);
        cx.set_global(Current(self.layer));
        self.child.paint(window, cx);
        cx.set_global(Current(below));
    }
}
