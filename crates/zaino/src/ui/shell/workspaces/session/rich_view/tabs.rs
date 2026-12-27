//! Segmented tab bar for Rich Views (§17.3).

use std::rc::Rc;

use gpui::{
    App, Div, InteractiveElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, WeakEntity, div,
};

use super::state::{ViewState, notify, path_key};
use crate::theme::{colors, unit};
use crate::ui::KeyboardControl as _;
use crate::ui::shell::ZainoShell;

pub(super) fn render_tab_bar(
    seq: u64,
    path: &[usize],
    labels: &[String],
    selected: usize,
    state: &Rc<ViewState>,
    shell: &WeakEntity<ZainoShell>,
    cx: &App,
) -> Div {
    let key = path_key(path);
    let mut cells = div().relative().h(unit(28.0)).flex().items_center();
    for (index, label) in labels.iter().enumerate() {
        let active = index == selected;
        let selector = format!("session-view-tab-{seq}-{key}-{index}");
        let id = format!("view-tab-{seq}-{key}-{index}");
        let focus = state.focus(format!("tab-{key}-{index}"), cx);
        let state_click = Rc::clone(state);
        let shell_click = shell.clone();
        let path_click = path.to_vec();
        let mut cell = div()
            .id(SharedString::from(id))
            .debug_selector(move || selector.clone())
            .h(unit(28.0))
            .flex_shrink_0()
            .px(unit(10.0))
            .rounded(unit(7.0))
            .flex()
            .items_center()
            .justify_center()
            .whitespace_nowrap()
            .text_size(unit(12.0))
            .text_color(if active {
                colors::TEXT.to_hsla()
            } else {
                colors::TEXT_3.to_hsla()
            })
            .cursor_pointer()
            .keyboard_control()
            .track_focus(&focus)
            .on_click(move |_, _, cx| {
                state_click.select_tab(&path_click, index);
                notify(&shell_click, cx);
            })
            .child(label.clone());
        if active {
            cell = cell.bg(colors::BG_SEGMENT.to_hsla());
        } else {
            cell = cell.hover(|style| style.bg(colors::BG_HOVER.to_hsla()));
        }
        cells = cells.child(cell);
    }
    div()
        .self_start()
        .flex()
        .items_center()
        .h(unit(32.0))
        .p(unit(2.0))
        .rounded(unit(9.0))
        .bg(colors::BG_RAISED.to_hsla())
        .child(cells)
}
