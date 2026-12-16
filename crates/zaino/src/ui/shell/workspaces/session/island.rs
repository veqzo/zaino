use std::time::{Duration, Instant};

use gpui::{
    Context, Div, InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _,
    Styled as _, Window, div, px,
};
use zaino_protocol::{PermissionDecision, SessionPermissionParams};

use super::{Tab, ZainoShell, motion_enabled, timeline::Content};
use crate::model::NavRoute;
use crate::motion::Tween;
use crate::theme::{colors, layout};
use crate::ui::KeyboardControl as _;

type Request = (String, String);

#[derive(Default)]
pub(super) struct Island {
    location: Option<(NavRoute, Option<String>, Option<Tab>)>,
    expanded: Option<Request>,
    size: Option<Tween>,
}

impl ZainoShell {
    pub(in crate::ui::shell) fn render_session_island(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        now: Instant,
    ) -> Option<Div> {
        let workspace = &mut self.workspace_shell;
        let tab = workspace.model.active();
        let location = (
            self.state.route,
            workspace.model.current().map(str::to_owned),
            tab.cloned(),
        );
        let viewed = match (self.state.route, tab) {
            (NavRoute::Workspace, Some(Tab::Session(id))) => Some(id.as_str()),
            _ => None,
        };
        let sessions = &mut workspace.sessions;
        let island = &mut sessions.island;
        if island.location.as_ref() != Some(&location) {
            island.location = Some(location);
            island.expanded = None;
        }
        let pending = self
            .connection
            .is_connected()
            .then(|| {
                sessions
                    .timelines
                    .iter()
                    .filter_map(|(id, timeline)| {
                        if viewed == Some(id.as_str()) {
                            return None;
                        }
                        let session = workspace.model.session(id)?;
                        if session.read_only || session.archived {
                            return None;
                        }
                        let permission = timeline.pending()?;
                        Some((id, session, permission))
                    })
                    .min_by(|(left, _, _), (right, _, _)| left.cmp(right))
            })
            .flatten();
        let Some((id, session, permission)) = pending else {
            island.expanded = None;
            island.size = None;
            return None;
        };
        let request = (id.clone(), permission.request_id.clone());
        let expanded = island.expanded.as_ref() == Some(&request);
        let busy = sessions.answering.contains(&request);
        let size = island
            .size
            .get_or_insert_with(|| Tween::settled(0.0, Duration::from_millis(280), false));
        size.set_reduce_motion(!motion_enabled(window, cx));
        size.retarget_at(f32::from(expanded), now);
        let phase = size.value_at(now);
        if size.active_at(now) {
            window.request_animation_frame();
        }
        let title = session.title.as_deref().unwrap_or(id);
        let button = div()
            .id("session-island")
            .debug_selector(|| "session-island".into())
            .keyboard_control()
            .cursor_pointer()
            .flex_shrink_0()
            .h(px(38.0))
            .px(px(14.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .size(px(6.0))
                    .rounded_full()
                    .bg(colors::ACCENT.to_hsla()),
            )
            .child(
                div()
                    .min_w(px(0.0))
                    .truncate()
                    .child(format!("{title} needs you")),
            )
            .on_click(cx.listener(move |shell, _, _, cx| {
                shell.workspace_shell.sessions.island.expanded =
                    (!expanded).then(|| request.clone());
                cx.notify();
            }));
        let details = expanded.then(|| {
            div()
                .id("session-island-expanded")
                .debug_selector(|| "session-island-expanded".into())
                .px(px(14.0))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(7.0))
                        .bg(colors::BG_INPUT.to_hsla())
                        .text_size(px(12.0))
                        .font_family(self.fonts.mono.clone())
                        .truncate()
                        .child(permission.title.clone()),
                )
                .child(
                    div().flex().gap(px(8.0)).children(
                        [
                            (
                                "allow_once",
                                "Allow once",
                                "session-island-allow",
                                PermissionDecision::Allow,
                            ),
                            (
                                "reject_once",
                                "Deny",
                                "session-island-deny",
                                PermissionDecision::Deny,
                            ),
                        ]
                        .into_iter()
                        .filter_map(|(kind, label, selector, decision)| {
                            let option = permission
                                .options
                                .iter()
                                .find(|option| option.kind == kind)?;
                            let params = SessionPermissionParams {
                                session_id: id.clone(),
                                request_id: permission.request_id.clone(),
                                option_id: Some(option.option_id.clone()),
                                decision,
                            };
                            Some(
                                div()
                                    .id(selector)
                                    .debug_selector(move || selector.into())
                                    .keyboard_control()
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(layout::BUTTON_RADIUS))
                                    .bg(if decision == PermissionDecision::Allow {
                                        colors::PRIMARY_BG
                                    } else {
                                        colors::BG_HOVER
                                    }
                                    .to_hsla())
                                    .text_color(
                                        if decision == PermissionDecision::Allow {
                                            colors::PRIMARY_FG
                                        } else {
                                            colors::TEXT
                                        }
                                        .to_hsla(),
                                    )
                                    .child(label)
                                    .on_click(cx.listener(move |shell, _, _, cx| {
                                        if !busy {
                                            shell.answer_permission(params.clone(), cx);
                                        }
                                    })),
                            )
                        }),
                    ),
                )
        });
        Some(
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(px(56.0))
                .flex()
                .justify_center()
                .child(
                    div()
                        .w(px(264.0 + phase * 130.0))
                        .max_w_full()
                        .h(px(40.0 + phase * 96.0))
                        .overflow_hidden()
                        .rounded(px(20.0))
                        .border_1()
                        .border_color(colors::ISLAND_BORDER.to_hsla())
                        .bg(colors::BG_WINDOW.to_hsla())
                        .text_size(px(13.0))
                        .child(button)
                        .children(details),
                ),
        )
    }
}

impl super::timeline::Timeline {
    fn pending(&self) -> Option<&super::timeline::Permission> {
        self.pending_permissions()
            .find_map(|row| match &row.content {
                Content::Permission(permission) => Some(permission),
                _ => None,
            })
    }
}
