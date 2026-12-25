//! Thin overlay scrollbars without a track (`DESIGN.md` §3).

use crate::theme::{colors, unit};
use gpui::{
    AnyElement, App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId,
    InteractiveElement as _, IntoElement, LayoutId, ListState, Pixels, RenderOnce, ScrollHandle,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, Window, div, point, px,
    size,
};

const WIDTH: f32 = 4.;
const INSET: f32 = 2.;
const MIN_LENGTH: f32 = 24.;

/// Where the scroll position of an area lives.
pub(crate) enum ScrollSource {
    Handle(ScrollHandle),
    List(ListState),
    /// Vertical position in `list`; the view shifts its lines sideways by `x` itself.
    Shifted {
        list: ListState,
        content_width: Pixels,
        x: Pixels,
    },
}

impl ScrollSource {
    /// Viewport, hidden content length and offset.
    fn state(&self) -> (Bounds<Pixels>, gpui::Point<Pixels>, gpui::Point<Pixels>) {
        match self {
            Self::Handle(handle) => (handle.bounds(), handle.max_offset(), handle.offset()),
            Self::List(list) => (
                list.viewport_bounds(),
                list.max_offset_for_scrollbar(),
                list.scroll_px_offset_for_scrollbar(),
            ),
            Self::Shifted {
                list,
                content_width,
                x,
            } => {
                let view = list.viewport_bounds();
                (
                    view,
                    point(
                        (*content_width - view.size.width).max(Pixels::ZERO),
                        list.max_offset_for_scrollbar().y,
                    ),
                    point(-*x, list.scroll_px_offset_for_scrollbar().y),
                )
            }
        }
    }
}

/// An element with overlay thumbs. It takes the place of its child in the layout.
#[derive(IntoElement)]
pub(crate) struct Scrollbars {
    name: SharedString,
    content: Content,
    right_gutter: bool,
}

enum Content {
    Own(Stateful<gpui::Div>),
    Tracked(ScrollSource, AnyElement),
}

/// Adds scrollbars to a scrolling `div`. `name` keeps its position and marks its thumbs.
pub(crate) fn scrolled(name: impl Into<SharedString>, area: Stateful<gpui::Div>) -> Scrollbars {
    Scrollbars {
        name: name.into(),
        content: Content::Own(area),
        right_gutter: false,
    }
}

/// Adds scrollbars to a scrolling `div` whose position lives in `handle`.
pub(crate) fn scrolled_with(
    name: impl Into<SharedString>,
    handle: ScrollHandle,
    area: Stateful<gpui::Div>,
) -> Scrollbars {
    let child = area.track_scroll(&handle).into_any_element();
    Scrollbars {
        name: name.into(),
        content: Content::Tracked(ScrollSource::Handle(handle), child),
        right_gutter: false,
    }
}

/// Adds scrollbars to an element that already tracks `source`.
pub(crate) fn scrollbars_for(
    name: impl Into<SharedString>,
    source: ScrollSource,
    area: impl IntoElement,
) -> Scrollbars {
    Scrollbars {
        name: name.into(),
        content: Content::Tracked(source, area.into_any_element()),
        right_gutter: false,
    }
}

impl Scrollbars {
    /// Draws the vertical thumb just outside the right edge, clear of the content.
    ///
    /// Use it on a centred column whose cards reach both edges of the scroll viewport.
    pub(crate) fn in_right_gutter(mut self) -> Self {
        self.right_gutter = true;
        self
    }
}

impl RenderOnce for Scrollbars {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (source, child) = match self.content {
            Content::Own(area) => {
                let key = ElementId::Name(format!("scrollbar-{}", self.name).into());
                let handle = window
                    .use_keyed_state(key, cx, |_, _| ScrollHandle::new())
                    .read(cx)
                    .clone();
                let child = area.track_scroll(&handle).into_any_element();
                (ScrollSource::Handle(handle), child)
            }
            Content::Tracked(source, child) => (source, child),
        };
        Overlay {
            name: self.name,
            source,
            child,
            right_gutter: self.right_gutter,
        }
    }
}

struct Overlay {
    name: SharedString,
    source: ScrollSource,
    child: AnyElement,
    right_gutter: bool,
}

impl Overlay {
    fn thumbs(&self, window: &mut Window, cx: &mut App) -> Vec<AnyElement> {
        let (view, max, offset) = self.source.state();
        let rem = window.rem_size();
        let scaled = |value: f32| f32::from(unit(value).to_pixels(rem));
        let (width, inset, min) = (scaled(WIDTH), scaled(INSET), scaled(MIN_LENGTH));
        let mut thumbs = Vec::new();
        for horizontal in [false, true] {
            let (length, hidden, at) = if horizontal {
                (view.size.width, max.x, offset.x)
            } else {
                (view.size.height, max.y, offset.y)
            };
            let length = f32::from(length);
            let Some((start, long)) = thumb(
                length,
                f32::from(hidden),
                f32::from(at),
                length - 2. * inset,
                min,
            ) else {
                continue;
            };
            let along = px(inset + start);
            let across = px(width + inset);
            let (origin, extent) = if horizontal {
                (
                    point(view.left() + along, view.bottom() - across),
                    size(px(long), px(width)),
                )
            } else if self.right_gutter {
                (
                    point(view.right() + px(inset), view.top() + along),
                    size(px(width), px(long)),
                )
            } else {
                (
                    point(view.right() - across, view.top() + along),
                    size(px(width), px(long)),
                )
            };
            let selector = if horizontal {
                format!("scrollbar-x-{}", self.name)
            } else {
                format!("scrollbar-{}", self.name)
            };
            let mut element = div()
                .debug_selector(move || selector)
                .w(extent.width)
                .h(extent.height)
                .rounded_full()
                .bg(colors::SCROLL_THUMB.to_hsla())
                .into_any_element();
            element.layout_as_root(extent.map(gpui::AvailableSpace::Definite), window, cx);
            element.prepaint_at(origin, window, cx);
            thumbs.push(element);
        }
        thumbs
    }
}

impl Overlay {
    fn scroll_to_focused(&self, window: &Window) -> bool {
        let ScrollSource::Handle(handle) = &self.source else {
            return false;
        };
        let Some(bounds) = super::focus_scroll::focused_bounds(&self.name) else {
            return false;
        };
        scroll_into_view(handle, bounds, window.rem_size())
    }
}

impl Element for Overlay {
    type RequestLayoutState = ();
    type PrepaintState = Vec<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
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
    ) -> Vec<AnyElement> {
        super::focus_scroll::push_scroll(self.name.clone());
        // The child measures its content first, so the thumbs match this frame.
        self.child.prepaint(window, cx);
        super::focus_scroll::pop_scroll();
        // A focused keyboard control moves the scroll offset for the next frame so its
        // hitboxes and painted bounds keep using the same offset.
        if self.scroll_to_focused(window) {
            super::focus_scroll::request_scroll();
            let view = window.current_view();
            window.defer(cx, move |_, cx| cx.notify(view));
        }
        self.thumbs(window, cx)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        thumbs: &mut Vec<AnyElement>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
        for thumb in thumbs {
            thumb.paint(window, cx);
        }
    }
}

fn scroll_into_view(handle: &ScrollHandle, requested: Bounds<Pixels>, rem: Pixels) -> bool {
    let view = handle.bounds();
    let offset = handle.offset();
    let max = handle.max_offset();
    let margin = unit(8.0).to_pixels(rem);
    let mut target = offset;
    // A control that is nearly as large as the view gets a smaller margin, so all of it shows.
    let room = |free: Pixels| margin.min((free / 2.0).max(px(0.0)));
    let margin_y = room(view.size.height - requested.size.height);
    if requested.top() < view.top() + margin_y {
        target.y += view.top() + margin_y - requested.top();
    } else if requested.size.height <= view.size.height
        && requested.bottom() > view.bottom() - margin_y
    {
        target.y -= requested.bottom() - (view.bottom() - margin_y);
    }
    let margin_x = room(view.size.width - requested.size.width);
    if requested.left() < view.left() + margin_x {
        target.x += view.left() + margin_x - requested.left();
    } else if requested.size.width <= view.size.width && requested.right() > view.right() - margin_x
    {
        target.x -= requested.right() - (view.right() - margin_x);
    }
    target.x = target.x.clamp(-max.x, px(0.0));
    target.y = target.y.clamp(-max.y, px(0.0));
    if target == offset {
        return false;
    }
    handle.set_offset(target);
    true
}

/// The vertical thumb of a view that scrolls itself and paints it by hand.
pub(crate) fn thumb_bounds(
    view: Bounds<Pixels>,
    content_height: Pixels,
    scrolled: Pixels,
    rem: Pixels,
) -> Option<Bounds<Pixels>> {
    let scaled = |value: f32| f32::from(unit(value).to_pixels(rem));
    let (width, inset) = (scaled(WIDTH), scaled(INSET));
    let height = f32::from(view.size.height);
    let (start, long) = thumb(
        height,
        f32::from(content_height) - height,
        -f32::from(scrolled),
        height - 2. * inset,
        scaled(MIN_LENGTH),
    )?;
    Some(Bounds::new(
        point(
            view.right() - px(width + inset),
            view.top() + px(inset + start),
        ),
        size(px(width), px(long)),
    ))
}

/// Start and length of the thumb on a track, or `None` when the content fits.
///
/// `max_offset` is the hidden content length; `offset` is GPUI's scroll offset, which is
/// zero at the start and negative when scrolled.
pub(crate) fn thumb(
    viewport: f32,
    max_offset: f32,
    offset: f32,
    track: f32,
    min: f32,
) -> Option<(f32, f32)> {
    if max_offset < 0.5 || track <= 0. {
        return None;
    }
    let length = (track * viewport / (viewport + max_offset))
        .max(min)
        .min(track);
    let progress = (-offset / max_offset).clamp(0., 1.);
    Some(((track - length) * progress, length))
}

#[cfg(test)]
mod tests {
    use super::{thumb, thumb_bounds};
    use gpui::{Bounds, point, px, size};

    #[test]
    fn vertical_thumb_leaves_two_pixels_at_the_right_edge() {
        let view = Bounds::new(point(px(10.), px(20.)), size(px(100.), px(100.)));
        let bounds = thumb_bounds(view, px(200.), px(0.), px(16.)).unwrap();
        assert_eq!(view.right() - bounds.right(), px(2.));
    }

    #[test]
    fn thumb_shows_only_for_overflow_and_follows_the_offset() {
        assert_eq!(thumb(100., 0., 0., 100., 24.), None);
        assert_eq!(thumb(100., 100., 0., 100., 24.), Some((0., 50.)));
        assert_eq!(thumb(100., 100., -100., 100., 24.), Some((50., 50.)));
        // A very long list keeps a thumb that can be seen; overscroll stays on the track.
        assert_eq!(thumb(100., 9900., -20000., 100., 24.), Some((76., 24.)));
    }
}
