//! Skill packages page and Add package dialog (`DESIGN.md` §15.2).

use gpui::EntityId;
use gpui::{
    Context, Div, FocusHandle, InteractiveElement as _, KeyDownEvent, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};

use crate::assets::FontFamilies;
use crate::model::packages::{
    AddDialogPhase, ConflictState, PackageBusy, PackageCard, PackageSkillRow,
    SkillPackagesViewModel, UpdateState, short_commit,
};
use crate::theme::{colors, layout, tabular_figures, unit};
use crate::ui::KeyboardControl as _;
use crate::ui::components::{Button, Dialog, button, surface};
use crate::ui::shell::SkillPackagesPage;
use crate::ui::shell::packages::PackagesEvent;
use crate::ui::text_input::text_field;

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
    pub(crate) fn new(cx: &mut Context<SkillPackagesPage>) -> Self {
        Self {
            dialog_repo: cx.focus_handle().tab_stop(true),
            footer_last: cx.focus_handle().tab_stop(true),
            dialog_ref: cx.focus_handle().tab_stop(true),
        }
    }

    /// One of the text fields has the focus.
    pub(crate) fn in_field(&self, window: &Window) -> bool {
        self.dialog_repo.is_focused(window) || self.dialog_ref.is_focused(window)
    }
}

/// Renders the Skill packages page inside the main panel.
pub(crate) fn render_skill_packages_page(
    view_model: &SkillPackagesViewModel,
    fonts: &FontFamilies,
    window: &mut Window,
    cx: &mut Context<SkillPackagesPage>,
) -> Div {
    let conflict_open = view_model
        .packages
        .iter()
        .any(|card| card.conflict.is_some());
    let add_kind = if conflict_open {
        Button::Bordered
    } else {
        Button::Primary
    };
    let add_button = button(("packages-add", 0usize), add_kind, true, window, cx)
        .debug_selector(|| "packages-add".into())
        .on_click(cx.listener(|this, _, window, cx| this.packages_open_dialog(window, cx)))
        .child("Add package");

    let header = div()
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .debug_selector(|| "packages-title".into())
                .text_size(unit(22.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(colors::TEXT.to_hsla())
                .child("Skill packages"),
        )
        .child(add_button);

    let mut column = div()
        .debug_selector(|| "packages-column".into())
        .w_full()
        .max_w(unit(COLUMN_MAX_WIDTH))
        .flex()
        .flex_col()
        .gap(unit(12.0))
        .child(header);

    if let Some(error) = &view_model.load_error {
        column = column.child(
            div()
                .text_size(unit(12.0))
                .text_color(colors::DANGER.to_hsla())
                .child(format!("Could not load Skill packages: {error}")),
        );
    } else if view_model.is_empty() {
        column = column.child(render_empty_state(window, cx));
    } else {
        for (index, card) in view_model.packages.iter().enumerate() {
            column = column.child(render_package_card(
                card,
                index,
                conflict_open,
                fonts,
                window,
                cx,
            ));
        }
    }

    if let Some(error) = &view_model.action_error {
        column = column.child(
            div()
                .text_size(unit(12.0))
                .text_color(colors::DANGER.to_hsla())
                .child(error.clone()),
        );
    }

    div()
        .relative()
        .size_full()
        .child(crate::ui::scrollbar::scrolled(
            "packages-page-scroll",
            div()
                .id("packages-page-scroll")
                .debug_selector(|| "packages-page".into())
                .size_full()
                .overflow_y_scroll()
                .py(unit(20.0))
                .px(unit(24.0))
                .flex()
                .flex_col()
                .items_center()
                .child(column),
        ))
}

fn render_empty_state(window: &mut Window, cx: &mut Context<SkillPackagesPage>) -> Div {
    div()
        .debug_selector(|| "packages-empty".into())
        .h(unit(280.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(unit(12.0))
        .child(
            div()
                .text_size(unit(13.0))
                .text_color(colors::TEXT_3.to_hsla())
                .child("No Skill packages yet."),
        )
        .child(
            button(
                ("packages-empty-add", 0usize),
                Button::Primary,
                true,
                window,
                cx,
            )
            .debug_selector(|| "packages-empty-add".into())
            .on_click(cx.listener(|this, _, window, cx| this.packages_open_dialog(window, cx)))
            .child("Add package"),
        )
}

fn render_package_card(
    card: &PackageCard,
    index: usize,
    conflict_open: bool,
    fonts: &FontFamilies,
    window: &mut Window,
    cx: &mut Context<SkillPackagesPage>,
) -> Div {
    let selector = format!("packages-card-{index}");
    let mut container = surface()
        .debug_selector(move || selector.clone())
        .px(unit(16.0))
        .py(unit(14.0))
        .flex()
        .flex_col()
        .gap(unit(8.0));

    container = container.child(render_package_head(
        card,
        index,
        conflict_open,
        fonts,
        window,
        cx,
    ));

    for (skill_index, skill) in card.skills.iter().enumerate() {
        container = container.child(render_skill_row(skill, index, skill_index, fonts, cx));
    }

    if let Some(conflict) = &card.conflict {
        container = container.child(render_conflict_card(
            card, conflict, index, fonts, window, cx,
        ));
    }

    container
}

fn render_package_head(
    card: &PackageCard,
    index: usize,
    conflict_open: bool,
    fonts: &FontFamilies,
    window: &mut Window,
    cx: &mut Context<SkillPackagesPage>,
) -> Div {
    let update_name = card.name.clone();
    let remove_name = card.name.clone();
    let mut head = div()
        .flex()
        .items_center()
        .gap(unit(8.0))
        .child(
            div()
                .text_size(unit(13.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(colors::TEXT.to_hsla())
                .child(card.repo_display.clone()),
        )
        .child(
            div()
                .font_family(fonts.mono.clone())
                .text_size(unit(11.0))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(card.short_commit.clone()),
        );

    if let Some(license) = &card.license {
        head = head.child(
            div()
                .text_size(unit(11.0))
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
        if card.conflict.is_none() {
            match &card.update {
                UpdateState::UpdateAvailable { commit } => {
                    let selector = format!("packages-update-{index}");
                    let kind = if conflict_open {
                        Button::Bordered
                    } else {
                        Button::Primary
                    };
                    head = head.child(
                        button(("packages-update", index), kind, true, window, cx)
                            .debug_selector(move || selector.clone())
                            .h(unit(28.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.packages_update(&update_name, cx);
                            }))
                            .child(format!("Update to {}", short_commit(commit))),
                    );
                }
                UpdateState::Checking => {
                    head = head.child(muted_label("Checking…"));
                }
                UpdateState::CheckFailed { reason } => {
                    head = head.child(
                        div()
                            .text_size(unit(11.0))
                            .text_color(colors::DANGER.to_hsla())
                            .child(reason.clone()),
                    );
                    let selector = format!("packages-recheck-{index}");
                    head = head.child(
                        button(
                            ("packages-recheck", index),
                            Button::Bordered,
                            true,
                            window,
                            cx,
                        )
                        .debug_selector(move || selector.clone())
                        .h(unit(28.0))
                        .on_click(cx.listener(|this, _, _, cx| this.packages_check_updates(cx)))
                        .child("Check for updates"),
                    );
                }
                UpdateState::UpToDate | UpdateState::Pinned => {
                    head = head.child(muted_label("Up to date"));
                }
                UpdateState::NotChecked => {
                    let selector = format!("packages-check-{index}");
                    head = head.child(
                        button(
                            ("packages-check", index),
                            Button::Bordered,
                            true,
                            window,
                            cx,
                        )
                        .debug_selector(move || selector.clone())
                        .h(unit(28.0))
                        .on_click(cx.listener(|this, _, _, cx| this.packages_check_updates(cx)))
                        .child("Check for updates"),
                    );
                }
            }
        }

        let selector = format!("packages-remove-{index}");
        head = head.child(
            button(("packages-remove", index), Button::Quiet, true, window, cx)
                .debug_selector(move || selector.clone())
                .h(unit(28.0))
                .on_click(cx.listener(move |this, _, _, cx| this.packages_remove(&remove_name, cx)))
                .child("Remove"),
        );
    }

    head
}

fn render_skill_row(
    skill: &PackageSkillRow,
    card_index: usize,
    skill_index: usize,
    fonts: &FontFamilies,
    cx: &mut Context<SkillPackagesPage>,
) -> impl gpui::IntoElement {
    let store_path = skill.store_path.clone();
    let token_label = skill.approx_tokens.map_or_else(
        || "≈?".to_owned(),
        |tokens| format!("≈ {}", crate::model::format_tokens(tokens)),
    );
    let token_selector = format!("packages-skill-token-{card_index}-{skill_index}-{token_label}");
    let selector = format!("packages-skill-{card_index}-{skill_index}");

    let mut rights = div().flex().items_center().gap(unit(8.0));
    if let Some(patch) = &skill.patch {
        rights = rights.child(
            div()
                .px(unit(8.0))
                .py(unit(1.0))
                .rounded(unit(6.0))
                .bg(colors::ACCENT_PILL_BG.to_hsla())
                .border_1()
                .border_color(colors::ACCENT_BORDER.to_hsla())
                .font_family(fonts.mono.clone())
                .text_size(unit(11.0))
                .text_color(colors::ACCENT_TEXT.to_hsla())
                .child(format!("patched  +{} −{}", patch.added, patch.removed)),
        );
    }
    rights = rights.child(
        div()
            .debug_selector(move || token_selector.clone())
            .font_family(fonts.mono.clone())
            .text_size(unit(11.0))
            .text_color(colors::TEXT_3.to_hsla())
            .font_features(tabular_figures())
            .child(token_label),
    );

    div()
        .id(("packages-skill", card_index * 4096 + skill_index))
        .debug_selector(move || selector.clone())
        .h(unit(40.0))
        .px(unit(8.0))
        .rounded(unit(layout::ROW_RADIUS))
        .flex()
        .items_center()
        .gap(unit(8.0))
        .cursor_pointer()
        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
        .keyboard_control()
        .on_click(cx.listener(move |_, _, _, cx| {
            cx.emit(PackagesEvent::OpenSkill(store_path.clone()));
        }))
        .child(
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .font_family(fonts.mono.clone())
                        .text_size(unit(11.5))
                        .text_color(colors::TEXT_BODY.to_hsla())
                        .child(skill.name.clone()),
                )
                .child(
                    div()
                        .font_family(fonts.mono.clone())
                        .text_size(unit(10.0))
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
    window: &mut Window,
    cx: &mut Context<SkillPackagesPage>,
) -> Div {
    let file_count = conflict.files.len();
    let noun = if file_count == 1 { "file" } else { "files" };
    let first_file = conflict.files.first().cloned();
    let name = card.name.clone();
    let dismiss_name = card.name.clone();
    let selector = format!("packages-conflict-{index}");

    let mut files = div().flex().flex_col().gap(unit(2.0));
    for file in &conflict.files {
        files = files.child(
            div()
                .font_family(fonts.mono.clone())
                .text_size(unit(11.0))
                .text_color(colors::DANGER.to_hsla())
                .child(file.clone()),
        );
    }

    let editor_selector = format!("packages-conflict-editor-{index}");
    let mut actions = div().flex().items_center().gap(unit(8.0)).child(
        button(
            ("packages-conflict-editor", index),
            Button::Bordered,
            true,
            window,
            cx,
        )
        .debug_selector(move || editor_selector.clone())
        .on_click(cx.listener(move |this, _, _, cx| {
            this.packages_open_conflict_in_editor(first_file.clone(), cx);
        }))
        .child("Open in editor"),
    );

    if !conflict.markers_written {
        let markers_selector = format!("packages-conflict-markers-{index}");
        actions = actions.child(
            button(
                ("packages-conflict-markers", index),
                Button::Primary,
                true,
                window,
                cx,
            )
            .debug_selector(move || markers_selector.clone())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.packages_write_conflict_markers(&name, cx);
            }))
            .child("Write conflict markers"),
        );
    }

    let dismiss_selector = format!("packages-conflict-dismiss-{index}");
    actions = actions.child(
        button(
            ("packages-conflict-dismiss", index),
            Button::Quiet,
            true,
            window,
            cx,
        )
        .debug_selector(move || dismiss_selector.clone())
        .on_click(cx.listener(move |this, _, _, cx| {
            this.packages_dismiss_conflict(&dismiss_name, cx);
        }))
        .child("Dismiss"),
    );

    let mut card_body = div()
        .debug_selector(move || selector.clone())
        .bg(colors::DANGER_BG.to_hsla())
        .border_1()
        .border_color(colors::DANGER_BORDER.to_hsla())
        .rounded(unit(12.0))
        .px(unit(12.0))
        .py(unit(10.0))
        .flex()
        .flex_col()
        .gap(unit(8.0))
        .child(
            div()
                .text_size(unit(12.0))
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

pub(crate) fn render_add_dialog(
    view_model: &SkillPackagesViewModel,
    fonts: &FontFamilies,
    focus: &SkillPackagesFocus,
    view_id: EntityId,
    window: &mut Window,
    cx: &mut Context<SkillPackagesPage>,
) -> Option<Dialog> {
    let dialog = view_model.add_dialog.as_ref()?;

    let mut body = div()
        .flex()
        .flex_col()
        .gap(unit(12.0))
        .child(
            div()
                .debug_selector(|| "add-package-title".into())
                .text_size(unit(18.0))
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
            view_id,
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
            view_id,
            window,
            fonts,
            cx,
        ));

    if let Some(error) = &dialog.error {
        body = body.child(
            div()
                .debug_selector(|| "add-package-error".into())
                .text_size(unit(12.0))
                .text_color(colors::DANGER.to_hsla())
                .child(error.clone()),
        );
    }

    body = match &dialog.phase {
        AddDialogPhase::Editing => body.child(
            div().flex().justify_end().child(
                button(
                    ("packages-find", 0usize),
                    Button::Bordered,
                    true,
                    window,
                    cx,
                )
                .debug_selector(|| "add-package-find".into())
                .on_click(cx.listener(|this, _, _, cx| this.packages_discover(cx)))
                .child("Find skills"),
            ),
        ),
        AddDialogPhase::Discovering => body.child(
            muted_label("Finding skills…").debug_selector(|| "add-package-discovering".into()),
        ),
        AddDialogPhase::Discovered { commit, skills } => {
            let mut list = div()
                .flex()
                .flex_col()
                .gap(unit(4.0))
                .child(muted_label(format!(
                    "Commit {} · {} skills",
                    short_commit(commit),
                    skills.len()
                )));
            for (index, skill) in skills.iter().enumerate() {
                let selector = format!("add-package-skill-{index}");
                let name = skill.name.clone();
                let checkbox = if skill.selected {
                    div()
                        .size(unit(16.0))
                        .rounded(unit(4.0))
                        .bg(colors::ACCENT.to_hsla())
                        .text_color(colors::PRIMARY_FG.to_hsla())
                        .text_size(unit(12.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child("✓")
                } else {
                    div()
                        .size(unit(16.0))
                        .rounded(unit(4.0))
                        .border_1()
                        .border_color(colors::BORDER_STRONG.to_hsla())
                };
                list = list.child(
                    div()
                        .id(("packages-discovered", index))
                        .debug_selector(move || selector.clone())
                        .h(unit(40.0))
                        .px(unit(8.0))
                        .rounded(unit(layout::ROW_RADIUS))
                        .flex()
                        .items_center()
                        .gap(unit(10.0))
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
                                        .text_size(unit(11.5))
                                        .text_color(colors::TEXT_BODY.to_hsla())
                                        .child(skill.name.clone()),
                                )
                                .child(
                                    div()
                                        .font_family(fonts.mono.clone())
                                        .text_size(unit(10.0))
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

    let footer = add_footer(view_model, focus, window, cx);
    Some(Dialog {
        id: "add-package",
        width: DIALOG_WIDTH,
        body: body.child(footer),
        on_scrim: None,
    })
}

fn add_footer(
    view_model: &SkillPackagesViewModel,
    focus: &SkillPackagesFocus,
    window: &mut Window,
    cx: &mut Context<SkillPackagesPage>,
) -> gpui::Div {
    let add_enabled = view_model.can_install() && !view_model.is_busy();
    let mut cancel = button(
        ("packages-dialog-cancel", 0usize),
        Button::Bordered,
        true,
        window,
        cx,
    )
    .debug_selector(|| "add-package-cancel".into())
    .on_click(cx.listener(|this, _, _, cx| this.packages_close_dialog(cx)))
    .child("Cancel");
    if !add_enabled {
        cancel = cancel.track_focus(&focus.footer_last);
    }
    let mut footer = div()
        .flex()
        .items_center()
        .justify_end()
        .gap(unit(8.0))
        .child(cancel);

    if view_model.installing {
        footer =
            footer.child(muted_label("Adding…").debug_selector(|| "add-package-adding".into()));
    } else if add_enabled {
        footer = footer.child(
            button(
                ("packages-dialog-add", 0usize),
                Button::Primary,
                true,
                window,
                cx,
            )
            .debug_selector(|| "add-package-add".into())
            .track_focus(&focus.footer_last)
            .on_click(cx.listener(|this, _, _, cx| this.packages_install(cx)))
            .child("Add"),
        );
    } else {
        footer = footer.child(
            button(
                ("packages-dialog-add", 0usize),
                Button::Primary,
                false,
                window,
                cx,
            )
            .debug_selector(|| "add-package-add-disabled".into())
            .child("Add"),
        );
    }
    footer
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
    view_id: EntityId,
    window: &Window,
    fonts: &FontFamilies,
    cx: &mut Context<SkillPackagesPage>,
) -> Div {
    let focused = focus_handle.is_focused(window);
    let (id, selector) = match field {
        DialogField::Repo => ("packages-dialog-repo", "add-package-repo"),
        DialogField::GitRef => ("packages-dialog-ref", "add-package-ref"),
    };
    let input = div()
        .id(id)
        .debug_selector(move || selector.into())
        .track_focus(focus_handle)
        .h(unit(32.0))
        .px(unit(10.0))
        .rounded(unit(layout::ROW_RADIUS))
        .bg(colors::BG_INPUT.to_hsla())
        .border_1()
        .border_color(if focused {
            colors::ACCENT.to_hsla()
        } else {
            colors::BORDER.to_hsla()
        })
        .flex()
        .items_center()
        .font_family(fonts.mono.clone())
        .text_size(unit(12.0))
        .cursor_text()
        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
            this.packages_dialog_key(field, event, window, cx);
        }));
    let shell_entity = cx.entity();
    let input = text_field(
        input,
        value,
        placeholder,
        focus_handle,
        move |text, _, cx| {
            let text = text.to_owned();
            shell_entity.update(cx, |shell, cx| {
                shell.packages_set_text(field, text, cx);
            });
            gpui::App::notify(cx, view_id);
        },
    );
    div()
        .flex()
        .flex_col()
        .gap(unit(4.0))
        .child(
            div()
                .text_size(unit(11.0))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child(label),
        )
        .child(input)
}

fn muted_label(label: impl Into<String>) -> Div {
    div()
        .text_size(unit(11.0))
        .text_color(colors::TEXT_MUTED.to_hsla())
        .child(label.into())
}
