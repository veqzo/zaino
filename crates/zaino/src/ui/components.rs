//! Shared Client controls. Measurements use the window's rem size.
use crate::assets::IconName;
use crate::theme::{ColorToken, colors, unit};
use crate::{motion::Tween, ui::KeyboardControl as _};
use gpui::{App, BoxShadow, Pixels, Stateful, StatefulInteractiveElement as _, Window};
use gpui::{Div, InteractiveElement as _, ParentElement as _, Styled as _, div};
use std::time::Duration;

pub(crate) fn model_choices(
    id: &'static str,
    models: &[String],
    choose: impl Fn(&str, &mut Window, &mut App) + Clone + 'static,
) -> Option<impl gpui::IntoElement> {
    if models.is_empty() {
        return None;
    }
    let rows = models.iter().map(|model| {
        let choose = choose.clone();
        let model = model.clone();
        let selector = format!("model-choice-{model}");
        div()
            .id(format!("{id}-{model}"))
            .debug_selector(move || selector.clone())
            .keyboard_control()
            .cursor_pointer()
            .flex_none()
            .px(unit(8.))
            .py(unit(5.))
            .rounded(unit(7.))
            .text_size(unit(12.))
            .text_color(colors::TEXT_2.to_hsla())
            .truncate()
            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
            .child(model.clone())
            .on_click(move |_, window, cx| choose(&model, window, cx))
    });
    Some(crate::ui::scrollbar::scrolled(
        id,
        div()
            .id(id)
            .flex()
            .flex_col()
            .max_h(unit(140.))
            .overflow_y_scroll()
            .children(rows),
    ))
}

/// Paints a registered icon asset with an explicit colour token.
/// GPUI paints an SVG only when the element has its own colour.
#[expect(
    clippy::disallowed_methods,
    reason = "Set the registered path and colour together."
)]
pub(crate) fn icon(name: IconName, color: ColorToken) -> gpui::Svg {
    gpui::svg()
        .path(name.asset_path())
        .text_color(color.to_hsla())
}

/// Shared shadow of the floating surfaces: composer, island, and popovers (`DESIGN.md` §2).
pub(crate) fn floating_shadow(
    offset_y: f32,
    blur_radius: f32,
    alpha: f32,
    window: &Window,
) -> Vec<BoxShadow> {
    let pixels = |value: f32| unit(value).to_pixels(window.rem_size());
    vec![BoxShadow {
        color: gpui::black().opacity(alpha),
        offset: gpui::point(Pixels::ZERO, pixels(offset_y)),
        blur_radius: pixels(blur_radius),
        spread_radius: Pixels::ZERO,
        inset: false,
    }]
}

/// Shared 30px composer context chip (`DESIGN.md` §4.5, §16.3).
pub(crate) fn context_chip(id: impl Into<gpui::ElementId>) -> Stateful<Div> {
    div()
        .id(id)
        .h(unit(30.0))
        .px(unit(8.0))
        .flex()
        .items_center()
        .gap(unit(6.0))
        .rounded(unit(crate::theme::layout::ROW_RADIUS))
        .bg(colors::BG_INPUT.to_hsla())
        .border_1()
        .border_color(colors::BORDER.to_hsla())
        .text_size(unit(12.0))
        .text_color(colors::TEXT_2.to_hsla())
}

// The window drops this state when the overlay leaves the element tree.
// Content changes during entry keep the same clock. Closing is instant (§11).
fn entrance(key: &'static str, millis: u64, window: &mut Window, cx: &mut App) -> f32 {
    presence(key, true, millis, window, cx)
}

/// Progress from hidden (0) to shown (1) that continues from its value when `shown` flips.
pub(crate) fn presence(
    key: &'static str,
    shown: bool,
    millis: u64,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    let now = cx.background_executor().now();
    let duration = Duration::from_millis(millis);
    let state = window.use_keyed_state(key, cx, |_, _| Tween::settled(0., duration, false));
    state.update(cx, |tween, cx| {
        let (progress, active) = transition(tween, shown, now, cx.reduce_motion(), duration);
        if active {
            crate::ui::next_motion_frame(window);
        }
        progress
    })
}

#[derive(gpui::IntoElement)]
pub(crate) struct Popover(pub(crate) &'static str, pub(crate) Stateful<Div>);

impl gpui::RenderOnce for Popover {
    fn render(self, window: &mut Window, cx: &mut App) -> impl gpui::IntoElement {
        let progress = entrance(self.0, 130, window, cx);
        let rise = unit(8. * (1. - progress));
        self.1
            .occlude()
            .opacity(progress)
            .mt(rise)
            .mb(unit(-8. * (1. - progress)))
            .rounded(unit(12.))
            .border_1()
            .border_color(colors::BORDER_POPOVER.to_hsla())
            .bg(colors::BG_POPOVER.to_hsla())
            .shadow(floating_shadow(18., 40., 0.55, window))
    }
}
macro_rules! dialogs {
    ($($kind:ident => $id:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
        pub(crate) enum DialogKind { $($kind),+ }
        impl DialogKind {
            #[cfg(all(test, debug_assertions))]
            pub(crate) const ALL: &[Self] = &[$(Self::$kind),+];
            fn id(self) -> &'static str {
                match self { $(Self::$kind => $id),+ }
            }
        }
    };
}

// Back to front. The shell orders its overlays by the same list.
dialogs! {
    Package => "add-package",
    Pin => "ticket-pin",
    Archive => "archive-dialog",
    Restart => "restart-dialog",
    Hold => "hold-delete",
    AddDaemon => "add-daemon-dialog",
    RemoveDaemon => "remove-daemon-dialog",
    Leave => "settings-leave-dialog",
    Quit => "settings-leave-dialog",
}

type DialogAction = Box<dyn Fn(&(), &mut Window, &mut App)>;

pub(crate) enum Activation {
    Buttons,
    Fields(Vec<(gpui::FocusHandle, DialogAction)>),
    Hold {
        press: DialogAction,
        release: DialogAction,
    },
}

impl Activation {
    fn field_focused(&self, window: &Window) -> bool {
        matches!(self, Self::Fields(fields) if fields.iter().any(|(focus, _)| focus.is_focused(window)))
    }
}

#[derive(gpui::IntoElement)]
pub(crate) struct Dialog {
    pub(crate) kind: DialogKind,
    pub(crate) cancel: DialogAction,
    pub(crate) activation: Activation,
    pub(crate) width: f32,
    pub(crate) body: Div,
    /// Runs on a press on the scrim. The body must stop its own presses.
    pub(crate) on_scrim: Option<ScrimAction>,
}

const DIALOG_MARGIN: f32 = 12.0;
pub(crate) type ScrimAction = Box<dyn Fn(&gpui::MouseDownEvent, &mut Window, &mut App)>;

impl gpui::RenderOnce for Dialog {
    fn render(self, window: &mut Window, cx: &mut App) -> impl gpui::IntoElement {
        use gpui::prelude::FluentBuilder as _;
        let id = self.kind.id();
        let progress = entrance(id, 200, window, cx);
        let scrim = entrance("dialog-scrim", 140, window, cx);
        let rem = window.rem_size();
        let scale = f32::from(unit(1.0).to_pixels(rem));
        let max_height =
            (f32::from(window.viewport_size().height) / scale - DIALOG_MARGIN * 2.0).max(200.0);
        let scroll_name = format!("{id}-body");
        let body = self
            .body
            .id(gpui::ElementId::Name(scroll_name.clone().into()))
            .w(unit(self.width))
            .relative()
            .top(unit(8. * (1. - progress)))
            .max_h(unit(max_height))
            .overflow_y_scroll()
            .rounded(unit(22.))
            .p(unit(26.))
            .bg(colors::BG_POPOVER.to_hsla())
            .border_1()
            .border_color(colors::BORDER_POPOVER.to_hsla());
        let scope = dialog_scope(self.kind, window, cx);
        let previous = scope.clone();
        let single = matches!(self.kind, DialogKind::Hold | DialogKind::Pin);
        let activation = std::rc::Rc::new(self.activation);
        let up = activation.clone();
        div()
            .id(id)
            .track_focus(&scope)
            .on_action(move |_: &crate::ui::shell::FocusPrev, window, cx| {
                if !single || previous.is_focused(window) {
                    cycle_focus(&previous, Window::focus_prev, window, cx);
                }
            })
            .on_action(move |_: &crate::ui::shell::FocusNext, window, cx| {
                if !single || scope.is_focused(window) {
                    cycle_focus(&scope, Window::focus_next, window, cx);
                }
            })
            .on_key_down(move |event, window, cx| {
                let key = event.keystroke.key.as_str();
                match key {
                    "escape" => (self.cancel)(&(), window, cx),
                    // Windows types into a field only if its key press stays unhandled.
                    "space" if activation.field_focused(window) => return,
                    "enter" | "space" => match activation.as_ref() {
                        Activation::Hold { press, .. } => {
                            window.prevent_default();
                            if !event.is_held {
                                press(&(), window, cx);
                            }
                        }
                        Activation::Fields(fields) if key == "enter" => {
                            if let Some((_, submit)) =
                                fields.iter().find(|(focus, _)| focus.is_focused(window))
                            {
                                submit(&(), window, cx);
                            }
                        }
                        // GPUI sends the focused button its click on key release.
                        _ => {}
                    },
                    _ => return,
                }
                cx.stop_propagation();
            })
            .on_key_up(move |event, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space")
                    && let Activation::Hold { release, .. } = up.as_ref()
                {
                    release(&(), window, cx);
                    cx.stop_propagation();
                }
            })
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .occlude()
            .when_some(self.on_scrim, |scrim, action| {
                scrim.on_mouse_down(gpui::MouseButton::Left, action)
            })
            .bg(gpui::black().opacity(0.74 * scrim))
            .child(crate::ui::scrollbar::scrolled(scroll_name, body))
    }
}

#[derive(Default)]
struct DialogScopes {
    dialogs: Vec<(DialogKind, gpui::WeakFocusHandle)>,
    palettes: Vec<gpui::WeakFocusHandle>,
}
impl gpui::Global for DialogScopes {}

pub(crate) fn register_palette(focus: &gpui::FocusHandle, cx: &mut App) {
    let palettes = &mut cx.default_global::<DialogScopes>().palettes;
    palettes.retain(|handle| handle.upgrade().is_some());
    palettes.push(focus.downgrade());
}

fn dialog_scope(kind: DialogKind, window: &mut Window, cx: &mut App) -> gpui::FocusHandle {
    let id = kind.id();
    let state = window.use_keyed_state(
        gpui::ElementId::Name(format!("{id}-scope").into()),
        cx,
        |window, cx| {
            let scope = cx.focus_handle();
            let dialogs = &mut cx.default_global::<DialogScopes>().dialogs;
            dialogs.retain(|(_, handle)| handle.upgrade().is_some());
            dialogs.push((kind, scope.downgrade()));
            let subscription = window.on_focus_out(&scope, cx, move |_, window, cx| {
                restore_dialog_focus(window, cx);
            });
            // A second blur can occur before GPUI records the restored focus path.
            let lost = cx.on_focus_lost(window, move |_, window, cx| {
                restore_dialog_focus(window, cx);
            });
            (scope, subscription, lost)
        },
    );
    state.read(cx).0.clone()
}

fn restore_dialog_focus(window: &mut Window, cx: &mut App) {
    if !window.is_window_active() {
        return;
    }
    let scopes = cx.global::<DialogScopes>();
    // Cached views can keep their handles alive after the overlay closes.
    if scopes
        .palettes
        .iter()
        .filter_map(gpui::WeakFocusHandle::upgrade)
        .any(|focus| focus.is_rendered(window))
    {
        return;
    }
    let top = scopes
        .dialogs
        .iter()
        .filter_map(|(kind, handle)| Some((*kind, handle.upgrade()?)))
        .filter(|(_, scope)| scope.is_rendered(window))
        .max_by_key(|(kind, _)| *kind);
    if let Some((_, scope)) = top
        && window
            .focused(cx)
            .is_none_or(|focus| focus.is_rendered(window) && !scope.contains(&focus, window))
    {
        window.focus(&scope, cx);
    }
}

/// Stops the search when no control inside the dialog takes focus.
const MAX_TAB_STOPS: usize = 1000;

fn cycle_focus(
    scope: &gpui::FocusHandle,
    step: fn(&mut Window, &mut App),
    window: &mut Window,
    cx: &mut App,
) {
    let start = window.focused(cx);
    for _ in 0..MAX_TAB_STOPS {
        step(window, cx);
        if scope.contains_focused(window, cx) {
            return;
        }
    }
    if let Some(start) = start {
        window.focus(&start, cx);
    }
}

/// Shared toast surface (`DESIGN.md` §4.14): 16px inset from the bottom right of its
/// parent, rising from 6px in 200 ms. A replacing toast keeps the clock.
#[derive(gpui::IntoElement)]
pub(crate) struct Toast(pub(crate) Div);

impl gpui::RenderOnce for Toast {
    fn render(self, window: &mut Window, cx: &mut App) -> impl gpui::IntoElement {
        let progress = entrance("toast", 200, window, cx);
        self.0
            .debug_selector(|| "ui-toast".into())
            .absolute()
            .right(unit(16.))
            .bottom(unit(6. + 10. * progress))
            .opacity(progress)
            .max_w(unit(420.))
            .px(unit(14.))
            .py(unit(9.))
            .rounded(unit(11.))
            .border_1()
            .border_color(colors::TOAST_BORDER.to_hsla())
            .bg(colors::BG_HOVER.to_hsla())
            .shadow(floating_shadow(14., 34., 0.5, window))
            .text_size(unit(12.))
    }
}

pub(crate) fn section_label(title: &str) -> Div {
    div()
        .text_size(unit(10.5))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(colors::TEXT_MUTED.to_hsla())
        .child(title.to_uppercase())
}

/// Shared card surface without padding or content.
pub(crate) fn surface() -> Div {
    div()
        .w_full()
        .flex_none()
        .rounded(unit(16.))
        .border_1()
        .border_color(colors::BORDER_CARD.to_hsla())
        .bg(colors::BG_CARD.to_hsla())
}

pub(crate) fn card(title: impl Into<String>) -> Div {
    let title = title.into();
    let label = section_label(&title);
    let selector = title.clone();
    surface()
        .debug_selector(move || title.clone())
        .px(unit(16.))
        .py(unit(14.))
        .flex()
        .flex_col()
        .gap(unit(8.))
        .child(label.debug_selector(move || format!("card-title-{selector}")))
}

pub(crate) fn switch(id: String, on: bool, window: &mut Window, cx: &mut App) -> Stateful<Div> {
    let target = f32::from(on);
    let duration = Duration::from_millis(140);
    let key = gpui::SharedString::from(id.clone());
    let slide = window.use_keyed_state(key.clone(), cx, |_, _| {
        Tween::settled(target, duration, false)
    });
    let now = cx.background_executor().now();
    let progress = slide.update(cx, |slide, cx| {
        let (value, active) = transition(slide, on, now, cx.reduce_motion(), duration);
        if active {
            crate::ui::next_motion_frame(window);
        }
        value
    });
    let track = colors::BG_SEGMENT
        .to_rgba()
        .blend(colors::ACCENT.to_rgba().alpha(progress));
    let knob = format!("{id}-knob");
    div()
        .id(key)
        .debug_selector(move || id)
        .w(unit(28.))
        .h(unit(16.))
        .rounded_full()
        .bg(track)
        .cursor_pointer()
        .keyboard_control()
        .hover(|style| style.opacity(0.85))
        .child(
            div()
                .debug_selector(move || knob)
                .size(unit(12.))
                .rounded_full()
                .bg(colors::TEXT.to_hsla())
                .mt(unit(2.))
                .ml(unit(2. + 12. * progress)),
        )
}

fn transition(
    tween: &mut Tween,
    on: bool,
    now: std::time::Instant,
    reduce: bool,
    duration: Duration,
) -> (f32, bool) {
    let target = f32::from(on);
    if reduce {
        *tween = Tween::settled(target, duration, false);
    }
    tween.retarget_at(target, now);
    // A freshly settled tween can be newer than the window clock.
    let value = tween.value_at(now);
    (
        value,
        tween.active_at(now) && (value - target).abs() > f32::EPSILON,
    )
}

#[derive(Clone, Copy)]
pub(crate) enum Button {
    Primary,
    Bordered,
    Quiet,
}

pub(crate) fn button(
    id: impl Into<gpui::ElementId>,
    kind: Button,
    enabled: bool,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let id = id.into();
    let mut button = div()
        .id(id.clone())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(unit(crate::theme::layout::BUTTON_RADIUS))
        .px(unit(12.))
        .h(unit(30.))
        .text_size(unit(12.))
        .text_color(colors::TEXT_2.to_hsla());
    button = match kind {
        Button::Primary => button
            .bg(colors::PRIMARY_BG.to_hsla())
            .text_color(colors::PRIMARY_FG.to_hsla())
            .font_weight(gpui::FontWeight::MEDIUM),
        Button::Bordered => button.border_1().border_color(colors::BORDER.to_hsla()),
        Button::Quiet => button,
    };
    if !enabled {
        return button.opacity(0.5);
    }
    let duration = Duration::from_millis(100);
    let hover = window.use_keyed_state(id, cx, |_, _| (false, Tween::settled(0., duration, false)));
    let (progress, active) = hover.update(cx, |(on, tween), cx| {
        transition(
            tween,
            *on,
            cx.background_executor().now(),
            cx.reduce_motion(),
            duration,
        )
    });
    if active {
        crate::ui::next_motion_frame(window);
    }
    let bg = match kind {
        Button::Primary => colors::PRIMARY_BG
            .to_rgba()
            .blend(colors::PRIMARY_HOVER.to_rgba().alpha(progress)),
        _ => colors::BG_HOVER.to_rgba().alpha(progress),
    };
    button
        .bg(bg)
        .cursor_pointer()
        .keyboard_control()
        .on_hover(move |on, _, cx| {
            hover.update(cx, |(inside, _), cx| {
                *inside = *on;
                cx.notify();
            });
        })
}

pub(crate) fn chip(
    id: impl Into<gpui::ElementId>,
    active: bool,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let chip = button(id, Button::Bordered, true, window, cx)
        .px(unit(10.))
        .text_size(unit(11.));
    if active {
        chip.border_color(colors::ACCENT_BORDER.to_hsla())
            .bg(colors::ACCENT_PILL_BG.to_hsla())
            .text_color(colors::TEXT.to_hsla())
    } else {
        chip
    }
}

#[test]
#[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
fn hover_reversal_and_reduced_motion_settle_without_a_restart() {
    let now = std::time::Instant::now();
    let mut hover = Tween::settled(0., Duration::from_millis(100), false);
    let sample = |hover: &mut Tween, target, ms, reduce| {
        transition(
            hover,
            target,
            now + Duration::from_millis(ms),
            reduce,
            Duration::from_millis(100),
        )
    };
    assert_eq!(sample(&mut hover, true, 0, false), (0., true));
    let middle = sample(&mut hover, true, 20, false);
    assert!(middle.0 > 0. && middle.0 < 1.);
    assert_eq!(sample(&mut hover, false, 20, false), middle);
    assert_eq!(sample(&mut hover, false, 21, true), (0., false));
    assert_eq!(sample(&mut hover, false, 22, false), (0., false));
}

#[test]
#[expect(clippy::disallowed_methods, reason = "Test timestamp origin")]
fn settled_controls_never_request_frames_on_the_window_clock() {
    let now = std::time::Instant::now();
    let duration = Duration::from_millis(140);
    let mut slide = Tween::settled(1., duration, false);
    assert_eq!(
        transition(&mut slide, true, now, false, duration),
        (1., false)
    );
    assert_eq!(
        transition(&mut slide, false, now, true, duration),
        (0., false)
    );
}
