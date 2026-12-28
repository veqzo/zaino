use super::ZainoShell;
use crate::model::workspaces::Tab;
use crate::theme::{colors, unit};
use gpui::{
    Context, Div, ElementId, InteractiveElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};

impl ZainoShell {
    pub(super) fn render_view_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let Some(Tab::View {
            session,
            seq,
            title,
        }) = self.workspace_shell.model.active().cloned()
        else {
            return div();
        };
        let shell = cx.weak_entity();
        let body = if self
            .workspace_shell
            .model
            .session_record(&session)
            .is_none()
        {
            view_tab_notice(title, "view-tab-missing")
        } else if let Some(timeline) = self.workspace_shell.sessions.timelines.get(&session) {
            match timeline.view_row(seq) {
                Some(row) => self.render_view_full(&session, seq, row, &shell, window, cx),
                None if timeline.is_replaying() => {
                    view_tab_notice("Loading…".into(), "view-tab-loading")
                }
                None => view_tab_notice("This view is not available.".into(), "view-tab-missing"),
            }
        } else {
            view_tab_notice("Loading…".into(), "view-tab-loading")
        };
        div().size_full().flex().justify_center().child(
            div()
                .id(ElementId::Name(
                    format!("view-tab-page-{session}-{seq}").into(),
                ))
                .w_full()
                .max_w(unit(660.))
                .h_full()
                .px(unit(20.))
                .py(unit(14.))
                .overflow_y_scroll()
                .child(body),
        )
    }
}

fn view_tab_notice(text: String, selector: &'static str) -> Div {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .text_size(unit(13.))
        .text_color(colors::TEXT_3.to_hsla())
        .child(div().debug_selector(move || selector.into()).child(text))
}
