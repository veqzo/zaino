//! The popover with the files that stopped a Sync.
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window, div, px,
};

use super::ZainoShell;
use crate::assets::FontFamilies;
use crate::theme::{colors, unit};
use crate::ui::KeyboardControl as _;

/// What the open popover shows.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct SyncPopoverModel {
    files: Vec<String>,
    editor_disabled: Option<&'static str>,
}

pub(super) struct SyncPopoverView {
    shell: WeakEntity<ZainoShell>,
    fonts: FontFamilies,
    model: Option<Arc<Option<SyncPopoverModel>>>,
    observation: Option<Subscription>,
}

impl SyncPopoverView {
    pub(super) fn new(shell: WeakEntity<ZainoShell>, fonts: FontFamilies) -> Self {
        Self {
            shell,
            fonts,
            model: None,
            observation: None,
        }
    }

    pub(super) fn attach(
        &mut self,
        model: &Entity<Arc<Option<SyncPopoverModel>>>,
        cx: &mut Context<Self>,
    ) {
        self.model = Some(model.read(cx).clone());
        self.observation = Some(cx.observe(model, |view, model, cx| {
            view.model = Some(model.read(cx).clone());
            cx.notify();
        }));
    }

    /// Runs `action` on the shell. A listener of this view would hold the view while
    /// the shell changes what it shows.
    fn action(
        &self,
        action: impl Fn(&mut ZainoShell, &mut Window, &mut Context<ZainoShell>) + 'static,
    ) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static {
        let shell = self.shell.clone();
        move |_, window, cx| {
            drop(shell.update(cx, |shell, cx| action(shell, window, cx)));
        }
    }

    fn card(&self, model: &SyncPopoverModel) -> gpui::Stateful<gpui::Div> {
        let mut card = div()
            .id("sync-conflict-popover")
            .debug_selector(|| "sync-conflict-popover".into())
            .absolute()
            .left(unit(12.0))
            .bottom(unit(48.0))
            .w(unit(320.0))
            .p(unit(12.0))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .flex()
            .flex_col()
            .gap(unit(6.0))
            .child(
                div()
                    .text_size(unit(12.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(colors::TEXT.to_hsla())
                    .child("Sync stopped"),
            );
        let mut file_list = div()
            .id("sync-conflict-files")
            .flex()
            .flex_col()
            .gap(unit(6.0));
        for file in &model.files {
            file_list = file_list.child(
                div()
                    .font_family(self.fonts.mono.clone())
                    .font_features(crate::theme::mono_no_ligatures())
                    .text_size(unit(11.0))
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(file.clone()),
            );
        }
        card = card.child(crate::ui::scrollbar::scrolled(
            "sync-conflict-files",
            file_list.max_h(unit(200.0)).overflow_y_scroll(),
        ));
        card.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .pt(unit(4.0))
                .child(
                    div()
                        .id("sync-open-store")
                        .px(unit(10.0))
                        .py(unit(4.0))
                        .rounded(unit(7.0))
                        .border_1()
                        .border_color(colors::BORDER.to_hsla())
                        .text_size(unit(11.0))
                        .text_color(colors::TEXT_2.to_hsla())
                        .map(|button| match model.editor_disabled {
                            Some(reason) => button
                                .opacity(0.45)
                                .tooltip(crate::ui::sync_row::sync_tooltip(reason.into())),
                            None => button
                                .cursor_pointer()
                                .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                                .keyboard_control()
                                .on_click(self.action(|shell, _, cx| {
                                    shell.settings_page.update(cx, |page, page_cx| {
                                        page.open_store_in_editor(page_cx);
                                    });
                                    cx.notify();
                                })),
                        })
                        .child("Open Store in editor"),
                )
                .child(
                    div()
                        .id("sync-retry")
                        .px(unit(8.0))
                        .py(unit(4.0))
                        .rounded(unit(7.0))
                        .text_size(unit(11.0))
                        .text_color(colors::TEXT_2.to_hsla())
                        .cursor_pointer()
                        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                        .keyboard_control()
                        .on_click(self.action(|shell, _, cx| {
                            shell.sync.resolve_failure();
                            shell.publish_sync_popover(cx);
                            shell.run_sync(cx);
                        }))
                        .child("Retry sync"),
                )
                .child(
                    div()
                        .id("sync-close-popover")
                        .px(unit(8.0))
                        .py(unit(4.0))
                        .rounded(unit(7.0))
                        .text_size(unit(11.0))
                        .text_color(colors::TEXT_3.to_hsla())
                        .cursor_pointer()
                        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                        .keyboard_control()
                        .on_click(self.action(ZainoShell::dismiss_conflict))
                        .child("Close"),
                ),
        )
    }
}

impl Render for SyncPopoverView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let popover = self
            .model
            .as_ref()
            .and_then(|model| model.as_ref().as_ref())
            .map(|model| {
                crate::ui::count_render!(crate::ui::redraw_budget::View::SyncPopover);
                div()
                    .id("sync-popover-scrim")
                    .absolute()
                    .top(px(0.0))
                    .left(px(0.0))
                    .right(px(0.0))
                    .bottom(px(0.0))
                    .on_click(self.action(ZainoShell::dismiss_conflict))
                    .child(crate::ui::components::Popover(
                        "sync-entry",
                        self.card(model),
                    ))
            });
        div().relative().size_full().children(popover)
    }
}

impl ZainoShell {
    pub(super) fn publish_sync_popover(&mut self, cx: &mut Context<Self>) {
        let model = self.sync.is_popover_open().then(|| SyncPopoverModel {
            files: self.sync.conflict_files().to_vec(),
            editor_disabled: self.settings_page.read(cx).store_editor_disabled(),
        });
        self.view_models.sync_popover.replace(model);
        self.view_models.sync_popover.publish(cx);
    }
}
