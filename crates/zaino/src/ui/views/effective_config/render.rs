use super::*;

impl EffectiveConfigView {
    fn render_control_row(&mut self, cx: &mut Context<Self>, now: Instant) -> AnyElement {
        let mut row = div()
            .relative()
            .flex()
            .items_start()
            .gap(unit(8.0))
            .child(self.render_directory_field(cx))
            .child(self.render_harness_control(cx, now))
            .child(self.render_role_control(cx));
        if self.model.suggestions_open() {
            row = row.child(self.render_suggestions(cx));
        }
        row.into_any_element()
    }

    fn render_directory_field(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let input = div()
            .id("effective-directory")
            .debug_selector(|| "effective-directory".into())
            .track_focus(&self.dir_focus)
            .flex_1()
            .min_w(unit(0.0))
            .h(unit(32.0))
            .px(unit(10.0))
            .flex()
            .items_center()
            .rounded(unit(9.0))
            .border_1()
            .border_color(colors::BORDER.to_hsla())
            .bg(colors::BG_INPUT.to_hsla())
            .font_family(self.fonts.mono.clone())
            .font_features(crate::theme::mono_no_ligatures())
            .text_size(unit(12.0))
            .cursor_text()
            .on_click(cx.listener(|view, _, _, cx| {
                view.model.open_suggestions();
                cx.notify();
            }))
            .on_key_down(cx.listener(Self::handle_dir_key_down));
        text_field(
            input,
            self.model.dir(),
            "Pick a directory…",
            &self.dir_focus,
            cx.listener(|view, text: &str, _, cx| view.set_directory_text(text.to_owned(), cx)),
        )
        .into_any_element()
    }

    fn render_suggestions(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let visible: Vec<_> = self
            .model
            .visible_suggestions()
            .into_iter()
            .cloned()
            .collect();
        if visible.is_empty() {
            return div().into_any_element();
        }
        let selected = self.model.suggestion_index();
        let mut list = div()
            .id("effective-suggestions-list")
            .flex()
            .flex_col()
            .gap(unit(1.0));
        for (index, entry) in visible.into_iter().enumerate() {
            let path = entry.path.clone();
            let active = selected == Some(index);
            list = list.child(
                div()
                    .id(gpui::ElementId::named_usize("effective-suggestion", index))
                    .h(unit(30.0))
                    .px(unit(8.0))
                    .rounded(unit(8.0))
                    .flex()
                    .items_center()
                    .gap(unit(8.0))
                    .bg(if active {
                        colors::BG_HOVER.to_hsla()
                    } else {
                        colors::TRANSPARENT.to_hsla()
                    })
                    .cursor_pointer()
                    .keyboard_control()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.model.set_dir(path.clone());
                        view.model.close_suggestions();
                        view.compute(cx);
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w(unit(0.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis_start()
                            .font_family(self.fonts.mono.clone())
                            .font_features(crate::theme::mono_no_ligatures())
                            .text_size(unit(11.0))
                            .text_color(colors::TEXT_2.to_hsla())
                            .child(entry.path),
                    )
                    .child(
                        div()
                            .text_size(unit(10.0))
                            .text_color(colors::TEXT_MUTED.to_hsla())
                            .child(suggestion_origin_label(entry.origin)),
                    ),
            );
        }
        let popover = div()
            .id("effective-suggestions")
            .on_mouse_down_out(cx.listener(|view, _, window, cx| view.dismiss_popover(window, cx)))
            .debug_selector(|| "effective-suggestions".into())
            .absolute()
            .top(unit(36.0))
            .left(unit(0.0))
            .w(unit(430.0))
            .p(unit(5.0))
            .flex()
            .flex_col()
            .child(crate::ui::scrollbar::scrolled(
                "effective-suggestions-list",
                list.max_h(unit(240.0)).overflow_y_scroll(),
            ));
        crate::ui::layers::Layer::Popover
            .raise(Popover("directory-entry", popover))
            .into_any_element()
    }

    fn render_harness_control(&mut self, cx: &mut Context<Self>, now: Instant) -> AnyElement {
        let selected = self.model.harness();
        let selected_index = HarnessKind::ALL
            .iter()
            .position(|&harness| harness == selected)
            .unwrap_or_default();
        self.harness_highlight
            .retarget_at(&harness_widths(), selected_index, now);
        let highlight = self.harness_highlight.span_at(now);

        let mut cells = Vec::with_capacity(HarnessKind::ALL.len());
        for harness in HarnessKind::ALL {
            let look = harness_look(harness);
            let active = selected == harness;
            let cell_selector = format!("effective-harness-{}", harness.as_str());
            let name_selector = format!("effective-harness-name-{}", harness.as_str());
            let mut cell = div()
                .id(SharedString::from(format!(
                    "effective-harness-{}",
                    harness.as_str()
                )))
                .debug_selector(move || cell_selector.clone())
                .w(unit(look.segment_width))
                .h(unit(SEGMENT_HEIGHT))
                .flex_shrink_0()
                .rounded(unit(SEGMENT_RADIUS))
                .flex()
                .items_center()
                .justify_center()
                .gap(unit(6.0))
                .whitespace_nowrap()
                .text_size(unit(11.0))
                .text_color(if active {
                    colors::TEXT.to_hsla()
                } else {
                    colors::TEXT_3.to_hsla()
                })
                .cursor_pointer()
                .keyboard_control()
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.select_harness(harness, cx);
                }))
                .child(icon(look.icon, look.icon_color).size(unit(14.0)))
                .child(
                    div()
                        .debug_selector(move || name_selector.clone())
                        .child(harness.display_name()),
                );
            if !active {
                cell = cell.hover(|style| style.bg(colors::BG_HOVER.to_hsla()));
            }
            cells.push(cell);
        }

        div()
            .h(unit(32.0))
            .flex_shrink_0()
            .p(unit(2.0))
            .rounded(unit(9.0))
            .bg(colors::BG_RAISED.to_hsla())
            .child(
                div()
                    .relative()
                    .h(unit(SEGMENT_HEIGHT))
                    .flex()
                    .items_center()
                    .child(highlight_overlay(highlight))
                    .children(cells),
            )
            .into_any_element()
    }

    fn render_role_control(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let label = self.model.role_label();
        let mut control = div().relative().flex_shrink_0().child(
            div()
                .id("effective-role")
                .track_focus(&self.role_focus)
                .debug_selector(|| "effective-role".into())
                .h(unit(32.0))
                .px(unit(10.0))
                .rounded(unit(9.0))
                .border_1()
                .border_color(if self.role_open {
                    colors::ACCENT.to_hsla()
                } else {
                    colors::BORDER.to_hsla()
                })
                .bg(colors::BG_INPUT.to_hsla())
                .flex()
                .items_center()
                .gap(unit(6.0))
                .text_size(unit(11.0))
                .text_color(colors::TEXT_2.to_hsla())
                .cursor_pointer()
                .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                .keyboard_control()
                .on_click(cx.listener(|view, _, window, cx| {
                    window.focus(&view.role_focus, cx);
                    view.role_open = !view.role_open;
                    cx.notify();
                }))
                .child(label)
                .child(
                    div()
                        .text_size(unit(9.0))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child("▾"),
                ),
        );
        if self.role_open {
            let mut list = div()
                .id("effective-role-options")
                .flex()
                .flex_col()
                .gap(unit(1.0));
            let default_active = self.model.is_default_active();
            list = list.child(role_item(
                "effective-role-default",
                "Default",
                None,
                default_active,
                cx.listener(|view, _, _, cx| view.select_role(None, cx)),
            ));
            let roles = self.model.roles().to_vec();
            for (index, role) in roles.into_iter().enumerate() {
                let active = self.model.is_role_active(&role);
                let label = role.name.clone();
                let selected = role.clone();
                list = list.child(role_item(
                    gpui::ElementId::named_usize("effective-role-item", index),
                    &label,
                    Some("preview"),
                    active,
                    cx.listener(move |view, _, _, cx| {
                        view.select_role(Some(selected.clone()), cx);
                    }),
                ));
            }
            let popover = div()
                .id("effective-role-popover")
                .on_mouse_down_out(
                    cx.listener(|view, _, window, cx| view.dismiss_popover(window, cx)),
                )
                .debug_selector(|| "effective-role-popover".into())
                .absolute()
                .top(unit(36.0))
                .right(unit(0.0))
                .w(unit(220.0))
                .p(unit(5.0))
                .flex()
                .flex_col()
                .child(crate::ui::scrollbar::scrolled(
                    "effective-role-options",
                    list.max_h(unit(220.0)).overflow_y_scroll(),
                ));
            control = control
                .child(crate::ui::layers::Layer::Popover.raise(Popover("role-entry", popover)));
        }
        control.into_any_element()
    }
}

impl Render for EffectiveConfigView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::ui::count_render!(crate::ui::redraw_budget::View::EffectiveConfig);
        let now = cx.background_executor().now();
        let ready = matches!(self.model.state(), EffectiveState::Ready);
        if ready {
            self.count_up.step();
        }
        let control_row = self.render_control_row(cx, now);
        let body = self.render_body(cx, now);
        if !self.reduce_motion
            && window.is_visible()
            && (self.harness_highlight.active_at(now)
                || (ready && (self.count_up.active() || self.category_bar.active_at(now))))
        {
            crate::ui::next_motion_frame(window);
        }
        div()
            .id("effective-view-root")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .on_key_down(cx.listener(Self::handle_view_key_down))
            .child(
                div()
                    .flex_shrink_0()
                    .w_full()
                    .px(unit(24.0))
                    .pt(unit(20.0))
                    .child(
                        div()
                            .debug_selector(|| "effective-controls".into())
                            .w_full()
                            .max_w(unit(760.0))
                            .mx_auto()
                            .child(control_row),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(unit(0.0))
                    .flex()
                    .flex_col()
                    .px(unit(24.0))
                    .pt(unit(14.0))
                    .pb(unit(20.0))
                    .child(body),
            )
    }
}

fn role_item(
    id: impl Into<gpui::ElementId>,
    label: &str,
    suffix: Option<&'static str>,
    active: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let option_selector = format!("effective-role-option-{label}");
    let mut item = div()
        .id(id)
        .debug_selector(move || option_selector)
        .h(unit(30.0))
        .px(unit(10.0))
        .rounded(unit(8.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(unit(8.0))
        .bg(if active {
            colors::BG_HOVER.to_hsla()
        } else {
            colors::TRANSPARENT.to_hsla()
        })
        .text_size(unit(11.0))
        .text_color(if active {
            colors::TEXT.to_hsla()
        } else {
            colors::TEXT_2.to_hsla()
        })
        .cursor_pointer()
        .keyboard_control()
        .on_click(on_click)
        .child(label.to_owned());
    if let Some(suffix) = suffix {
        item = item.child(
            div()
                .text_size(unit(10.0))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(suffix),
        );
    }
    item
}
