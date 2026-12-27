use super::*;
impl SettingsPage {
    pub(super) fn render_editor_card(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut card = card("Editor").child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(unit(6.0))
                .children(
                    EditorPreset::ALL
                        .into_iter()
                        .enumerate()
                        .map(|(index, preset)| {
                            let active = self.model.editor_preset() == preset;
                            chip(
                                gpui::ElementId::named_usize("editor-preset", index),
                                active,
                                window,
                                cx,
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.choose_preset(preset, window, cx);
                            }))
                            .child(preset.label())
                        }),
                ),
        );
        if self.model.editor_preset() == EditorPreset::Custom {
            card = card
                .child(self.edit_row(
                    "settings-custom-template",
                    "Local template",
                    self.model.custom_template(),
                    "{path}:{line}",
                    SettingsField::CustomTemplate,
                    cx,
                ))
                .child(self.edit_row(
                    "settings-remote-template",
                    "Remote template",
                    &self.model.client_settings().custom_remote_template,
                    "editor {host} {path}:{line}",
                    SettingsField::RemoteTemplate,
                    cx,
                ));
        }
        card
    }

    pub(super) fn render_appearance_card(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        card("Appearance").child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(unit(8.))
                .child(
                    div()
                        .text_size(unit(13.))
                        .text_color(colors::TEXT_2.to_hsla())
                        .child("UI scale"),
                )
                .children(
                    [
                        UiScale::Normal,
                        UiScale::Medium,
                        UiScale::Large,
                        UiScale::Largest,
                    ]
                    .into_iter()
                    .map(|scale| {
                        let percent = scale as u8;
                        chip(
                            gpui::ElementId::named_usize("ui-scale", usize::from(percent)),
                            self.ui_scale() == scale,
                            window,
                            cx,
                        )
                        .debug_selector(move || format!("ui-scale-{percent}"))
                        .on_click(cx.listener(move |this, _, _, cx| this.preview_scale(scale, cx)))
                        .child(format!("{percent}%"))
                    }),
                ),
        )
    }

    pub(super) fn render_motion_card(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let on = self.model.reduce_motion();
        card("Motion").child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(unit(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(unit(0.0))
                        .text_size(unit(13.0))
                        .text_color(colors::TEXT_2.to_hsla())
                        .child("Reduce motion"),
                )
                .child(
                    crate::ui::components::switch("settings-reduce-motion".into(), on, window, cx)
                        .role(gpui::Role::Switch)
                        .aria_label("Reduce motion")
                        .aria_toggled(on.into())
                        .flex_none()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_reduce_motion(cx);
                        })),
                ),
        )
    }
}
