use super::*;
impl SettingsPage {
    pub(in crate::ui::views::settings) fn render_remove_daemon_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Dialog> {
        let (name, focus, focus_pending) = {
            let confirm = self.remove_confirm.as_mut()?;
            let pending = confirm.focus_pending;
            confirm.focus_pending = false;
            (confirm.name.clone(), confirm.focus.clone(), pending)
        };
        if focus_pending {
            window.focus(&focus, cx);
        }
        let page_scrim = cx.weak_entity();
        let body = div()
            .flex()
            .flex_col()
            .gap(unit(16.))
            .track_focus(&focus)
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(unit(6.))
                    .child(
                        div()
                            .text_size(unit(18.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(colors::TEXT.to_hsla())
                            .child(format!("Remove {name}?")),
                    )
                    .child(
                        div()
                            .text_size(unit(13.))
                            .text_color(colors::TEXT_3.to_hsla())
                            .child("This disconnects this Client and removes the Daemon from your Client settings. Nothing is changed on the other Machine."),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(unit(8.))
                    .child(
                        button("remove-daemon-cancel", Button::Quiet, true, window, cx)
                            .debug_selector(|| "remove-daemon-cancel".into())
                            .on_click(cx.listener(|page, _, _, cx| {
                                page.cancel_remove_daemon(cx);
                            }))
                            .child("Cancel"),
                    )
                    .child(
                        button("remove-daemon-confirm", Button::Primary, true, window, cx)
                            .debug_selector(|| "remove-daemon-confirm".into())
                            .on_click(cx.listener(|page, _, _, cx| {
                                page.confirm_remove_daemon(cx);
                            }))
                            .child("Remove"),
                    ),
            );
        Some(Dialog {
            kind: DialogKind::RemoveDaemon,
            cancel: Box::new(cx.listener(|page, (), _, cx| page.cancel_remove_daemon(cx))),
            activation: Activation::Buttons,
            width: REMOVE_DIALOG_WIDTH,
            body,
            on_scrim: Some(Box::new(move |_, _, cx| {
                drop(page_scrim.update(cx, SettingsPage::cancel_remove_daemon));
            })),
        })
    }
}
