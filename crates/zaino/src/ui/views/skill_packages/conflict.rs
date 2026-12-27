//! Update conflict card for one Skill package (DESIGN.md §15.2).

use super::*;
use crate::model::packages::ConflictState;

pub(super) fn render_conflict_card(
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
                .font_features(crate::theme::mono_no_ligatures())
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
