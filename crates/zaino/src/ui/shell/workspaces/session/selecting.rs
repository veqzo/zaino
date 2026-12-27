//! Mouse and clipboard handling of the timeline selection.

use std::time::Duration;

use gpui::{
    App, ClickEvent, ClipboardItem, ClipboardKind, Context, DispatchPhase, HitboxBehavior,
    IntoElement, ListState, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Point, Styled as _, Task, WeakEntity, canvas, px,
};

use super::ZainoShell;
use crate::theme::unit;
use crate::ui::selection::{Painted, Pos, Selection, line_at, word_at};

/// A shaky click is not a drag.
const DRAG_THRESHOLD: Pixels = px(3.); // fixed-px: pointer jitter
const SCROLL_TICK: Duration = Duration::from_millis(16);

/// The selection of the visible Session. A Session or tab change drops it.
#[derive(Default)]
pub(super) struct State {
    selection: Option<(String, Selection)>,
    drag: Option<Drag>,
    pub(super) painted: Painted,
    /// The last press selected text, so its release opens nothing.
    pub(super) pressed_text: bool,
}

struct Drag {
    session: String,
    anchor: Pos,
    origin: Point<Pixels>,
    pointer: Point<Pixels>,
    moved: bool,
    scroll: Option<Task<()>>,
}

impl State {
    pub(super) fn selection(&self, session: &str) -> Option<Selection> {
        self.selection
            .as_ref()
            .filter(|(id, _)| id == session)
            .map(|(_, selection)| *selection)
    }

    /// Ends the selection unless it belongs to `session`.
    pub(super) fn keep_only(&mut self, session: Option<&str>) {
        if self
            .selection
            .as_ref()
            .is_some_and(|(id, _)| Some(id.as_str()) != session)
        {
            self.selection = None;
        }
        if self
            .drag
            .as_ref()
            .is_some_and(|drag| Some(drag.session.as_str()) != session)
        {
            self.drag = None;
        }
    }

    /// Returns whether the highlight changed.
    fn press(&mut self, session: &str, event: &MouseDownEvent, inside: bool) -> bool {
        let had = self.selection.take().is_some();
        self.drag = None;
        self.pressed_text = false;
        if !inside {
            return had;
        }
        let Some(hit) = self.painted.hit(event.position) else {
            return had;
        };
        if event.click_count < 2 {
            self.drag = Some(Drag {
                session: session.to_owned(),
                anchor: hit.pos,
                origin: event.position,
                pointer: event.position,
                moved: false,
                scroll: None,
            });
            return had;
        }
        if !hit.inside {
            return had;
        }
        let range = if event.click_count == 2 {
            word_at(&hit.text, hit.pos.offset)
        } else {
            line_at(&hit.text, hit.pos.offset)
        };
        let at = |offset| Pos { offset, ..hit.pos };
        self.selection = Some((
            session.to_owned(),
            Selection {
                anchor: at(range.start),
                head: at(range.end),
            },
        ));
        self.pressed_text = true;
        true
    }

    /// Moves the head to the pointer. Returns whether the highlight changed.
    fn extend(&mut self) -> bool {
        let Some(drag) = self.drag.as_ref().filter(|drag| drag.moved) else {
            return false;
        };
        let Some(hit) = self.painted.hit(drag.pointer) else {
            return false;
        };
        let next = Some((
            drag.session.clone(),
            Selection {
                anchor: drag.anchor,
                head: hit.pos,
            },
        ));
        let changed = self.selection != next;
        self.selection = next;
        changed
    }
}

/// How far the list scrolls in one tick for a pointer at or past an edge.
fn edge_scroll(list: &ListState, pointer: Point<Pixels>, rem: Pixels) -> Pixels {
    let view = list.viewport_bounds();
    let zone = unit(24.).to_pixels(rem);
    let speed = |depth: Pixels| (depth / 2.).clamp(Pixels::ZERO, unit(40.).to_pixels(rem));
    speed(pointer.y - (view.bottom() - zone)) - speed(view.top() + zone - pointer.y)
}

/// Listens for mouse selection inside the open permission card.
pub(super) fn card_listener(session: String, shell: WeakEntity<ZainoShell>) -> impl IntoElement {
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            let down = shell.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                    return;
                }
                if !hitbox.is_hovered(window) {
                    return;
                }
                update(&down, cx, |shell, cx| {
                    let state = &mut shell.workspace_shell.sessions.selecting;
                    if state.press(&session, event, true) {
                        cx.notify();
                    }
                });
            });
            let moved = shell.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                update(&moved, cx, |shell, cx| {
                    let state = &mut shell.workspace_shell.sessions.selecting;
                    let Some(drag) = &mut state.drag else {
                        return;
                    };
                    if event.pressed_button != Some(MouseButton::Left) {
                        state.drag = None;
                        return;
                    }
                    drag.pointer = event.position;
                    let distance = event.position - drag.origin;
                    drag.moved |=
                        distance.x.abs() > DRAG_THRESHOLD || distance.y.abs() > DRAG_THRESHOLD;
                    if drag.moved {
                        state.pressed_text = true;
                        if state.extend() {
                            cx.notify();
                        }
                    }
                });
            });
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}

/// Listens for the mouse while the timeline is drawn. Paint it after the list.
pub(super) fn listener(
    session: String,
    list: ListState,
    shell: WeakEntity<ZainoShell>,
) -> impl IntoElement {
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            let down = shell.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                    return;
                }
                let inside = hitbox.is_hovered(window);
                update(&down, cx, |shell, cx| {
                    let state = &mut shell.workspace_shell.sessions.selecting;
                    if state.press(&session, event, inside) {
                        shell.notify_messages(cx);
                    }
                });
            });
            let moved = shell.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                let rem = window.rem_size();
                update(&moved, cx, |shell, cx| {
                    shell.drag_selection(event, &list, rem, cx);
                });
            });
            let up = shell.clone();
            window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture {
                    update(&up, cx, |shell, _| {
                        shell.workspace_shell.sessions.selecting.drag = None;
                    });
                }
            });
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}

fn update(
    shell: &WeakEntity<ZainoShell>,
    cx: &mut App,
    change: impl FnOnce(&mut ZainoShell, &mut Context<ZainoShell>),
) {
    // The shell can be gone while the window closes.
    drop(shell.update(cx, change));
}

impl ZainoShell {
    fn drag_selection(
        &mut self,
        event: &MouseMoveEvent,
        list: &ListState,
        rem: Pixels,
        cx: &mut Context<Self>,
    ) {
        let state = &mut self.workspace_shell.sessions.selecting;
        let Some(drag) = &mut state.drag else {
            return;
        };
        // The button was released outside the window.
        if event.pressed_button != Some(MouseButton::Left) {
            state.drag = None;
            return;
        }
        drag.pointer = event.position;
        let distance = event.position - drag.origin;
        drag.moved |= distance.x.abs() > DRAG_THRESHOLD || distance.y.abs() > DRAG_THRESHOLD;
        if !drag.moved {
            return;
        }
        state.pressed_text = true;
        if edge_scroll(list, drag.pointer, rem) == Pixels::ZERO {
            drag.scroll = None;
        } else if drag.scroll.is_none() {
            drag.scroll = Some(Self::scroll_while_dragging(list.clone(), rem, cx));
        }
        if state.extend() {
            self.notify_messages(cx);
        }
    }

    /// Scrolls on a timer, so a held pointer needs no mouse events and an idle
    /// selection requests no frames.
    fn scroll_while_dragging(list: ListState, rem: Pixels, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(SCROLL_TICK).await;
                let dragging = this.update(cx, |shell, cx| {
                    let state = &mut shell.workspace_shell.sessions.selecting;
                    let Some(drag) = &state.drag else {
                        return false;
                    };
                    let before = list.logical_scroll_top();
                    list.scroll_by(edge_scroll(&list, drag.pointer, rem));
                    let after = list.logical_scroll_top();
                    let scrolled = before.item_ix != after.item_ix
                        || before.offset_in_item != after.offset_in_item;
                    // The head follows the rows that the last tick brought into view.
                    if state.extend() || scrolled {
                        shell.notify_messages(cx);
                    }
                    true
                });
                if !matches!(dragging, Ok(true)) {
                    break;
                }
            }
        })
    }

    /// Whether a mouse click ended a press that selected text.
    pub(super) fn click_selected_text(&self, event: &ClickEvent) -> bool {
        matches!(event, ClickEvent::Mouse(_))
            && self.workspace_shell.sessions.selecting.pressed_text
    }

    /// Copies the selected timeline text. Returns `false` when there is none.
    pub(in crate::ui::shell) fn copy_session_selection(&self, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.visible_session_id() else {
            return false;
        };
        let sessions = &self.workspace_shell.sessions;
        let (Some(selection), Some(timeline)) = (
            sessions
                .selecting
                .selection(id)
                .filter(|selection| !selection.is_empty()),
            sessions.timelines.get(id),
        ) else {
            return false;
        };
        let text = selection.text(
            timeline
                .rows
                .iter()
                .filter(|row| selection.covers_row(row.id))
                .map(|row| (row.id, row.content.parts(&timeline.opened_work))),
        );
        cx.write_clipboard(ClipboardKind::Standard, ClipboardItem::new_string(text));
        true
    }
}
