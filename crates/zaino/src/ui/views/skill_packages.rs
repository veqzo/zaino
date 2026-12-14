//! Skill packages page and Add package dialog (`DESIGN.md` §15.2).

use crate::ui::KeyboardControl as _;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Div, FocusHandle, InteractiveElement as _, KeyDownEvent, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, rgba,
};

use crate::assets::FontFamilies;
use crate::model::packages::{
    AddDialogPhase, ConflictState, PackageBusy, PackageCard, PackageSkillRow,
    SkillPackagesViewModel, UpdateState, short_commit,
};
use crate::theme::{colors, layout};
use crate::ui::shell::ZainoShell;
use crate::ui::text_input::{field_content, focus_field};

const COLUMN_MAX_WIDTH: f32 = 900.0;
const DIALOG_WIDTH: f32 = 460.0;

/// Dialog text field that currently receives typed characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DialogField {
    /// Repository URL or local path.
    Repo,
    /// Optional branch, tag, or commit.
    GitRef,
}

/// Focus handles for the Add package dialog text fields.
pub(crate) struct SkillPackagesFocus {
    /// Repository field.
    pub dialog_repo: FocusHandle,
    /// Last enabled footer action. Tab wraps from here to the repository field.
    pub footer_last: FocusHandle,
    /// Ref field.
    pub dialog_ref: FocusHandle,
}

impl SkillPackagesFocus {
    /// Allocates focus handles for the Add package dialog.
    pub(crate) fn new(cx: &mut Context<ZainoShell>) -> Self {
        Self {
            dialog_repo: cx.focus_handle().tab_stop(true),
            footer_last: cx.focus_handle().tab_stop(true),
            dialog_ref: cx.focus_handle().tab_stop(true),
        }
    }
}

/// Renders the Skill packages page inside the main panel.
pub(crate) fn render_skill_packages_page(
    view_model: &SkillPackagesViewModel,
    fonts: &FontFamilies,
    focus: &SkillPackagesFocus,
    window: &Window,
    cx: &mut Context<ZainoShell>,
) -> Div {
    let add_button = render_button(
        ("packages-add", 0),
        "Add package",
        true,
        true,
        cx.listener(|this, _, window, cx| this.packages_open_dialog(window, cx)),
    );

    let header = div()
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .text_size(px(22.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(colors::TEXT.to_hsla())
                .child("Skill packages"),
        )
        .child(add_button);

    let mut column = div()
        .w_full()
        .max_w(px(COLUMN_MAX_WIDTH))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(header);

    if let Some(error) = &view_model.load_error {
        column = column.child(
            div()
                .text_size(px(12.0))
                .text_color(colors::DANGER.to_hsla())
                .child(format!("Could not load Skill packages: {error}")),
        );
    } else if view_model.is_empty() {
        column = column.child(render_empty_state(cx));
    } else {
        for (index, card) in view_model.packages.iter().enumerate() {
            column = column.child(render_package_card(card, index, fonts, cx));
        }
    }

    if let Some(error) = &view_model.action_error {
        column = column.child(
            div()
                .text_size(px(12.0))
                .text_color(colors::DANGER.to_hsla())
                .child(error.clone()),
        );
    }

    let mut page = div().relative().size_full().child(
        div()
            .id("packages-page-scroll")
            .size_full()
            .overflow_y_scroll()
            .py(px(20.0))
            .px(px(24.0))
            .flex()
            .flex_col()
            .items_center()
            .child(column),
    );

    if view_model.add_dialog.is_some() {
        page = page.child(render_add_dialog(view_model, fonts, focus, window, cx));
    }

    if let Some(toast) = &view_model.toast {
        let color = if toast.is_error {
            colors::DANGER
        } else {
            colors::SUCCESS
        };
        page = page.child(
            div()
                .absolute()
                .bottom_0()
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .p(px(16.0))
                .child(
                    div()
                        .px(px(14.0))
                        .py(px(8.0))
                        .rounded(px(layout::BUTTON_RADIUS))
                        .border_1()
                        .border_color(colors::BORDER_POPOVER.to_hsla())
                        .bg(colors::BG_POPOVER.to_hsla())
                        .text_size(px(12.0))
                        .text_color(color.to_hsla())
                        .child(toast.text.clone()),
                ),
        );
    }

    page
}

fn render_empty_state(cx: &mut Context<ZainoShell>) -> Div {
    div()
        .h(px(280.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(12.0))
        .child(
            div()
                .text_size(px(14.0))
                .text_color(colors::TEXT_3.to_hsla())
                .child("No Skill packages yet."),
        )
        .child(render_button(
            ("packages-empty-add", 0),
            "Add package",
            true,
            true,
            cx.listener(|this, _, window, cx| this.packages_open_dialog(window, cx)),
        ))
}

fn render_package_card(
    card: &PackageCard,
    index: usize,
    fonts: &FontFamilies,
    cx: &mut Context<ZainoShell>,
) -> Div {
    let mut container = div()
        .bg(colors::BG_CARD.to_hsla())
        .border_1()
        .border_color(colors::BORDER_CARD.to_hsla())
        .rounded(px(layout::CARD_RADIUS))
        .px(px(16.0))
        .py(px(14.0))
        .flex()
        .flex_col()
        .gap(px(8.0));

    container = container.child(render_package_head(card, index, fonts, cx));

    for (skill_index, skill) in card.skills.iter().enumerate() {
        container = container.child(render_skill_row(skill, index, skill_index, fonts, cx));
    }

    if let Some(conflict) = &card.conflict {
        container = container.child(render_conflict_card(card, conflict, index, fonts, cx));
    }

    container
}

fn render_package_head(
    card: &PackageCard,
    index: usize,
    fonts: &FontFamilies,
    cx: &mut Context<ZainoShell>,
) -> Div {
    let update_name = card.name.clone();
    let remove_name = card.name.clone();
    let mut head = div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(colors::TEXT.to_hsla())
                .child(card.repo_display.clone()),
        )
        .child(
            div()
                .font_family(fonts.mono.clone())
                .text_size(px(11.0))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(card.short_commit.clone()),
        );

    if let Some(license) = &card.license {
        head = head.child(
            div()
                .text_size(px(11.0))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(license.clone()),
        );
    }

    head = head.child(div().flex_1());

    if card.busy == PackageBusy::Updating {
        head = head.child(muted_label("Updating…"));
    } else if card.busy == PackageBusy::Removing {
        head = head.child(muted_label("Removing…"));
    } else {
        match &card.update {
            UpdateState::UpdateAvailable { commit } => {
                head = head.child(render_button(
                    ("packages-update", index),
                    format!("Update to {}", short_commit(commit)),
                    true,
                    true,
                    cx.listener(move |this, _, _, cx| this.packages_update(&update_name, cx)),
                ));
            }
            UpdateState::Checking => {
                head = head.child(muted_label("Checking…"));
            }
            UpdateState::CheckFailed { reason } => {
                head = head.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(colors::DANGER.to_hsla())
                        .child(reason.clone()),
                );
                head = head.child(render_button(
                    ("packages-recheck", index),
                    "Check for updates",
                    false,
                    true,
                    cx.listener(|this, _, _, cx| this.packages_check_updates(cx)),
                ));
            }
            UpdateState::UpToDate | UpdateState::Pinned => {
                head = head.child(muted_label("Up to date"));
            }
            UpdateState::NotChecked => {
                head = head.child(render_button(
                    ("packages-check", index),
                    "Check for updates",
                    false,
                    true,
                    cx.listener(|this, _, _, cx| this.packages_check_updates(cx)),
                ));
            }
        }

        head = head.child(render_button(
            ("packages-remove", index),
            "Remove",
            false,
            true,
            cx.listener(move |this, _, _, cx| this.packages_remove(&remove_name, cx)),
        ));
    }

    head
}

fn render_skill_row(
    skill: &PackageSkillRow,
    card_index: usize,
    skill_index: usize,
    fonts: &FontFamilies,
    cx: &mut Context<ZainoShell>,
) -> impl gpui::IntoElement {
    let store_path = skill.store_path.clone();
    let token_label = skill
        .approx_tokens
        .map_or_else(|| "≈?".to_owned(), |tokens| format!("≈ {tokens}"));

    let mut rights = div().flex().items_center().gap(px(8.0));
    if let Some(patch) = &skill.patch {
        rights = rights.child(
            div()
                .px(px(8.0))
                .py(px(1.0))
                .rounded(px(6.0))
                .bg(colors::ACCENT_PILL_BG.to_hsla())
                .border_1()
                .border_color(colors::ACCENT_BORDER.to_hsla())
                .font_family(fonts.mono.clone())
                .text_size(px(11.0))
                .text_color(colors::ACCENT_TEXT.to_hsla())
                .child(format!("patched  +{} −{}", patch.added, patch.removed)),
        );
    }
    rights = rights.child(
        div()
            .font_family(fonts.mono.clone())
            .text_size(px(11.0))
            .text_color(colors::TEXT_3.to_hsla())
            .child(token_label),
    );

    div()
        .id(("packages-skill", card_index * 4096 + skill_index))
        .h(px(40.0))
        .px(px(8.0))
        .rounded(px(layout::ROW_RADIUS))
        .flex()
        .items_center()
        .gap(px(8.0))
        .cursor_pointer()
        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
        .keyboard_control()
        .on_click(cx.listener(move |this, _, _, cx| {
            this.packages_open_skill(&store_path, cx);
        }))
        .child(
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .font_family(fonts.mono.clone())
                        .text_size(px(11.5))
                        .text_color(colors::TEXT_BODY.to_hsla())
                        .child(skill.name.clone()),
                )
                .child(
                    div()
                        .font_family(fonts.mono.clone())
                        .text_size(px(10.0))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child(skill.store_path.clone()),
                ),
        )
        .child(div().flex_1())
        .child(rights)
}

fn render_conflict_card(
    card: &PackageCard,
    conflict: &ConflictState,
    index: usize,
    fonts: &FontFamilies,
    cx: &mut Context<ZainoShell>,
) -> Div {
    let file_count = conflict.files.len();
    let noun = if file_count == 1 { "file" } else { "files" };
    let first_file = conflict.files.first().cloned();
    let name = card.name.clone();
    let dismiss_name = card.name.clone();

    let mut files = div().flex().flex_col().gap(px(2.0));
    for file in &conflict.files {
        files = files.child(
            div()
                .font_family(fonts.mono.clone())
                .text_size(px(11.0))
                .text_color(colors::DANGER.to_hsla())
                .child(file.clone()),
        );
    }

    let mut actions = div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(render_button(
            ("packages-conflict-editor", index),
            "Open in editor",
            false,
            true,
            cx.listener(move |this, _, _, cx| {
                this.packages_open_conflict_in_editor(first_file.clone(), cx);
            }),
        ));

    if !conflict.markers_written {
        actions = actions.child(render_button(
            ("packages-conflict-markers", index),
            "Write conflict markers",
            true,
            true,
            cx.listener(move |this, _, _, cx| {
                this.packages_write_conflict_markers(&name, cx);
            }),
        ));
    }

    actions = actions.child(render_button(
        ("packages-conflict-dismiss", index),
        "Dismiss",
        false,
        true,
        cx.listener(move |this, _, _, cx| {
            this.packages_dismiss_conflict(&dismiss_name, cx);
        }),
    ));

    let mut card_body = div()
        .bg(colors::DANGER_BG.to_hsla())
        .border_1()
        .border_color(colors::DANGER_BORDER.to_hsla())
        .rounded(px(12.0))
        .px(px(12.0))
        .py(px(10.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(12.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(colors::DANGER.to_hsla())
                .child(format!("Update stopped · {file_count} {noun} conflict")),
        )
        .child(files);

    if conflict.markers_written {
        card_body = card_body.child(muted_label("Conflict markers written"));
    }

    card_body.child(actions)
}

fn render_add_dialog(
    view_model: &SkillPackagesViewModel,
    fonts: &FontFamilies,
    focus: &SkillPackagesFocus,
    window: &Window,
    cx: &mut Context<ZainoShell>,
) -> Div {
    let Some(dialog) = view_model.add_dialog.as_ref() else {
        return div();
    };

    let mut body = div()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(
            div()
                .text_size(px(18.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(colors::TEXT.to_hsla())
                .child("Add package"),
        )
        .child(render_text_field(
            "Repository",
            "https://github.com/owner/repo",
            &dialog.repo,
            DialogField::Repo,
            &focus.dialog_repo,
            window,
            fonts,
            cx,
        ))
        .child(render_text_field(
            "Ref",
            "default branch",
            &dialog.git_ref,
            DialogField::GitRef,
            &focus.dialog_ref,
            window,
            fonts,
            cx,
        ));

    if let Some(error) = &dialog.error {
        body = body.child(
            div()
                .text_size(px(12.0))
                .text_color(colors::DANGER.to_hsla())
                .child(error.clone()),
        );
    }

    body = match &dialog.phase {
        AddDialogPhase::Editing => body.child(div().flex().justify_end().child(render_button(
            ("packages-find", 0),
            "Find skills",
            false,
            true,
            cx.listener(|this, _, _, cx| this.packages_discover(cx)),
        ))),
        AddDialogPhase::Discovering => body.child(muted_label("Finding skills…")),
        AddDialogPhase::Discovered { commit, skills } => {
            let mut list = div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(muted_label(format!(
                    "Commit {} · {} skills",
                    short_commit(commit),
                    skills.len()
                )));
            for (index, skill) in skills.iter().enumerate() {
                let name = skill.name.clone();
                let checkbox = if skill.selected {
                    div()
                        .size(px(16.0))
                        .rounded(px(4.0))
                        .bg(colors::ACCENT.to_hsla())
                        .text_color(colors::PRIMARY_FG.to_hsla())
                        .text_size(px(12.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child("✓")
                } else {
                    div()
                        .size(px(16.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(colors::BORDER_STRONG.to_hsla())
                };
                list = list.child(
                    div()
                        .id(("packages-discovered", index))
                        .h(px(40.0))
                        .px(px(8.0))
                        .rounded(px(layout::ROW_RADIUS))
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .cursor_pointer()
                        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                        .keyboard_control()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.packages_toggle_skill(&name, cx);
                        }))
                        .child(checkbox)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .font_family(fonts.mono.clone())
                                        .text_size(px(11.5))
                                        .text_color(colors::TEXT_BODY.to_hsla())
                                        .child(skill.name.clone()),
                                )
                                .child(
                                    div()
                                        .font_family(fonts.mono.clone())
                                        .text_size(px(10.0))
                                        .text_color(colors::TEXT_MUTED.to_hsla())
                                        .child(skill.rel_path.clone()),
                                ),
                        )
                        .child(div().flex_1())
                        .child(muted_label(skill.license.clone().unwrap_or_default())),
                );
            }
            body.child(list)
        }
    };

    let add_enabled = view_model.can_install() && !view_model.is_busy();
    let mut footer = div()
        .flex()
        .items_center()
        .justify_end()
        .gap(px(8.0))
        .child(
            render_button(
                ("packages-dialog-cancel", 0),
                "Cancel",
                false,
                true,
                cx.listener(|this, _, _, cx| this.packages_close_dialog(cx)),
            )
            .when(!add_enabled, |el| el.track_focus(&focus.footer_last)),
        );

    if view_model.installing {
        footer = footer.child(muted_label("Adding…"));
    } else if add_enabled {
        footer = footer.child(
            render_button(
                ("packages-dialog-add", 0),
                "Add",
                true,
                true,
                cx.listener(|this, _, _, cx| this.packages_install(cx)),
            )
            .track_focus(&focus.footer_last),
        );
    } else {
        footer = footer.child(div().opacity(0.45).child(render_button(
            ("packages-dialog-add-disabled", 0),
            "Add",
            true,
            false,
            |_, _, _| {},
        )));
    }
    body = body.child(footer);

    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgba(0x00_00_00_99))
        .child(
            div()
                .w(px(DIALOG_WIDTH))
                .bg(colors::BG_POPOVER.to_hsla())
                .border_1()
                .border_color(colors::BORDER_POPOVER.to_hsla())
                .rounded(px(layout::CARD_RADIUS))
                .p(px(20.0))
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(body),
        )
}

#[expect(
    clippy::too_many_arguments,
    reason = "text field helper groups label, placeholder, value, field, focus, state, font, and context"
)]
fn render_text_field(
    label: &'static str,
    placeholder: &'static str,
    value: &str,
    field: DialogField,
    focus_handle: &FocusHandle,
    window: &Window,
    fonts: &FontFamilies,
    cx: &mut Context<ZainoShell>,
) -> Div {
    let display = field_content(
        value,
        placeholder,
        focus_handle,
        window,
        cx,
        cx.listener(move |this, text: &str, _, cx| this.packages_insert_text(field, text, cx)),
    );

    let focus_for_click = focus_handle.clone();
    div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .text_size(px(11.0))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(label),
        )
        .child(
            div()
                .id(match field {
                    DialogField::Repo => "packages-dialog-repo",
                    DialogField::GitRef => "packages-dialog-ref",
                })
                .track_focus(focus_handle)
                .h(px(32.0))
                .px(px(10.0))
                .rounded(px(layout::ROW_RADIUS))
                .bg(colors::BG_INPUT.to_hsla())
                .border(px(layout::FOCUS_RING_WIDTH))
                .border_color(colors::BORDER.to_hsla())
                .flex()
                .items_center()
                .font_family(fonts.mono.clone())
                .text_size(px(12.0))
                .cursor_text()
                .keyboard_control()
                .on_click(cx.listener(move |_this, event, window, cx| {
                    focus_field(event, &focus_for_click, window, cx);
                    cx.notify();
                }))
                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                    this.packages_dialog_key(field, event, window, cx);
                }))
                .child(display),
        )
}

fn render_button(
    id: (&'static str, usize),
    label: impl Into<String>,
    primary: bool,
    enabled: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<Div> {
    let mut button = div()
        .id(id)
        .h(px(28.0))
        .px(px(10.0))
        .rounded(px(layout::BUTTON_RADIUS))
        .flex()
        .items_center()
        .cursor_pointer()
        .text_size(px(12.0))
        .font_weight(gpui::FontWeight::MEDIUM)
        .border(px(layout::FOCUS_RING_WIDTH));

    if primary {
        button = button
            .bg(colors::PRIMARY_BG.to_hsla())
            .text_color(colors::PRIMARY_FG.to_hsla())
            .border_color(colors::TRANSPARENT.to_hsla())
            .hover(|style| style.bg(colors::PRIMARY_HOVER.to_hsla()));
    } else {
        button = button
            .bg(colors::TRANSPARENT.to_hsla())
            .text_color(colors::TEXT_2.to_hsla())
            .border_1()
            .border_color(colors::BORDER.to_hsla())
            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()));
    }

    if enabled {
        button = button.keyboard_control().on_click(on_click);
    }
    button.child(label.into())
}

fn muted_label(label: impl Into<String>) -> Div {
    div()
        .text_size(px(11.0))
        .text_color(colors::TEXT_MUTED.to_hsla())
        .child(label.into())
}
