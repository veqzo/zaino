//! Expandable trigger details and run history (`DESIGN.md` §18.4).

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Div, InteractiveElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};

use crate::assets::FontFamilies;
use crate::model::triggers::{RunTone, TriggersViewModel, format_run};
use crate::theme::{colors, tabular_figures, unit};

use super::rows::RowItem;
use super::{TriggersEvent, TriggersPage, error_line};

const INITIAL_RUNS_LIMIT: usize = 10;
const PROMPT_PREVIEW_LINES: usize = 6;

impl TriggersPage {
    pub(crate) fn toggle_history(
        &mut self,
        kind: crate::daemon_client::TriggerKind,
        id: String,
        cx: &mut Context<Self>,
    ) {
        let key = crate::model::triggers::TriggerKey::new(kind, id);
        let now = cx.background_executor().now();
        if self.model.expanded.as_ref() == Some(&key) {
            self.model.expanded = None;
            self.details_opened_at = None;
            self.details_closing = Some((key, now));
            cx.notify();
            return;
        }
        self.model.expanded = Some(key.clone());
        self.details_opened_at = Some(now);
        self.details_closing = None;
        self.load_history(key, cx);
    }
}

pub(super) fn render_details(
    item: &RowItem<'_>,
    model: &TriggersViewModel,
    fonts: &FontFamilies,
    progress: f32,
    _window: &mut Window,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let key = item.key.clone();
    let selector_id = key.id.clone();
    let progress = progress.clamp(0.0, 1.0);
    let mut details = div()
        .debug_selector(move || format!("trigger-history-box-{selector_id}"))
        .ml(unit(18.0))
        .pl(unit(12.0))
        .py(unit(8.0))
        .mb(unit(6.0))
        .border_l_1()
        .border_color(colors::TREE_LINE.to_hsla())
        .opacity(progress)
        .when(progress < 1.0, |el| {
            el.max_h(unit(420.0 * progress)).overflow_hidden()
        })
        .flex()
        .flex_col()
        .gap(unit(8.0));

    // 1. Full error reason & recovery step
    if let Some(reason) = &item.state.full_reason {
        let mut err_box = div().flex().flex_col().gap(unit(2.0)).child(
            div()
                .text_size(unit(12.0))
                .text_color(colors::DANGER.to_hsla())
                .child(reason.clone()),
        );
        if let Some(recovery) = item.state.recovery {
            err_box = err_box.child(
                div()
                    .text_size(unit(11.5))
                    .text_color(colors::TEXT_3.to_hsla())
                    .child(recovery),
            );
        }
        details = details.child(err_box);
    }

    // 2. Full prompt (at most 6 lines then "Show all")
    if let Some(prompt) = item.prompt {
        let lines: Vec<&str> = prompt.lines().collect();
        let show_all = model.prompt_expanded.contains(&key);
        let truncated = !show_all && lines.len() > PROMPT_PREVIEW_LINES;
        let shown_text = if truncated {
            lines[..PROMPT_PREVIEW_LINES].join("\n")
        } else {
            prompt.to_owned()
        };
        let mut prompt_col = div().flex().flex_col().gap(unit(2.0)).child(
            div()
                .text_size(unit(12.0))
                .text_color(colors::TEXT_2.to_hsla())
                .child(shown_text),
        );
        if truncated {
            let prompt_key = key.clone();
            prompt_col = prompt_col.child(
                div()
                    .id(SharedString::from(format!("trigger-prompt-all-{}", key.id)))
                    .cursor_pointer()
                    .text_size(unit(11.5))
                    .text_color(colors::ACCENT_TEXT.to_hsla())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.model.prompt_expanded.insert(prompt_key.clone());
                        cx.notify();
                    }))
                    .child("Show all"),
            );
        }
        details = details.child(prompt_col);
    }

    // 3. One muted line: mode, runs, created by
    let mode_text = item.mode.unwrap_or("Ask mode");
    let mut meta_parts = vec![mode_text.to_owned(), item.runs_summary.clone()];
    if let Some(creator) = item.created_by {
        if let Some(title) = model.creator_title(creator) {
            meta_parts.push(format!("Created by {title}"));
        }
    }
    details = details.child(
        div()
            .text_size(unit(11.5))
            .font_features(tabular_figures())
            .text_color(colors::TEXT_MUTED.to_hsla())
            .child(meta_parts.join(" · ")),
    );

    // 4. Runs, newest first
    if model.history_loading.as_ref() == Some(&key) {
        return details.child(
            div()
                .text_size(unit(11.5))
                .text_color(colors::TEXT_MUTED.to_hsla())
                .child("Loading runs…"),
        );
    }
    if let Some((err_key, message)) = &model.history_error
        && err_key == &key
    {
        return details.child(error_line(format!("Could not load runs: {message}")));
    }
    details.child(render_runs_section(item, &key, model, fonts, cx))
}

fn render_runs_section(
    item: &RowItem<'_>,
    key: &crate::model::triggers::TriggerKey,
    model: &TriggersViewModel,
    fonts: &FontFamilies,
    cx: &mut Context<TriggersPage>,
) -> Div {
    let Some(runs) = model.histories.get(key).filter(|r| !r.is_empty()) else {
        return div()
            .text_size(unit(11.5))
            .text_color(colors::TEXT_MUTED.to_hsla())
            .child("No runs yet.");
    };
    let show_all_runs = model.history_expanded_all.contains(key);
    let total = runs.len();
    let limit = if show_all_runs {
        total
    } else {
        INITIAL_RUNS_LIMIT.min(total)
    };
    let mut runs_col = div().flex().flex_col().gap(unit(2.0));
    for (idx, run) in runs.iter().rev().take(limit).enumerate() {
        let view = format_run(
            run,
            &model.client_timezone,
            item.session_id.map(str::to_owned),
        );
        let clickable_session = view
            .session_id
            .filter(|sid| model.session_titles.contains_key(sid));
        let label_color = match view.tone {
            RunTone::Normal => colors::TEXT_2,
            RunTone::Muted => colors::TEXT_MUTED,
            RunTone::Danger => colors::DANGER,
        };
        let mut run_row = div()
            .id(SharedString::from(format!("trigger-run-{}-{idx}", key.id)))
            .h(unit(28.0))
            .px(unit(6.0))
            .rounded(unit(6.0))
            .flex()
            .items_center()
            .gap(unit(10.0))
            .child(
                div()
                    .flex_shrink_0()
                    .font_family(fonts.mono.clone())
                    .font_features(tabular_figures())
                    .text_size(unit(11.0))
                    .text_color(colors::TEXT_MUTED.to_hsla())
                    .child(view.time_text),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(unit(12.0))
                    .text_color(label_color.to_hsla())
                    .child(view.label),
            )
            .when_some(view.reason, |el, reason| {
                el.child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .text_size(unit(12.0))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child(reason),
                )
            });
        if let Some(sid) = clickable_session {
            let sid_sel = idx;
            let key_id = key.id.clone();
            run_row = run_row
                .debug_selector(move || format!("trigger-run-open-{key_id}-{sid_sel}"))
                .cursor_pointer()
                .hover(|s| s.bg(colors::BG_HOVER.to_hsla()))
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(TriggersEvent::OpenSession(sid.clone()));
                }));
        }
        runs_col = runs_col.child(run_row);
    }
    if total > limit {
        let more_key = key.clone();
        runs_col = runs_col.child(
            div()
                .id(SharedString::from(format!("trigger-runs-more-{}", key.id)))
                .cursor_pointer()
                .px(unit(6.0))
                .py(unit(4.0))
                .text_size(unit(11.5))
                .text_color(colors::ACCENT_TEXT.to_hsla())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.model.history_expanded_all.insert(more_key.clone());
                    cx.notify();
                }))
                .child(format!("Show more ({})", total - limit)),
        );
    }
    runs_col
}
