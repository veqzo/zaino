use std::time::Instant;

use gpui::{
    Context, Div, InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _,
    Styled as _, Window, div,
};
use zaino_protocol::{EffectiveConfigRowDto, LoadTimingKind};

use super::ZainoShell;
use crate::model::effective::{
    bar_category, category_color, category_totals, source_kind, token_label,
};
use crate::theme::{colors, unit};
use crate::ui::segmented::segment_fractions;
use crate::ui::views::effective_config::{EffectiveConfigView, render_source_pill};

impl ZainoShell {
    pub(in crate::ui::shell::workspaces) fn render_session_config_panel(
        &mut self,
        session_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
        now: Instant,
    ) -> Div {
        let panel = div()
            .debug_selector(|| "effective-panel".into())
            .flex()
            .flex_col()
            .flex_1()
            .min_h(unit(0.0))
            .text_size(unit(12.0));
        let Some(session_id) = session_id else {
            return panel.child("Open a Session to see its config.");
        };
        let Some(timeline) = self
            .workspace_shell
            .sessions
            .timelines
            .get(session_id)
            .filter(|t| t.subscribed)
        else {
            return panel.child("Loading…");
        };
        let usage = timeline.usage.map(|usage| (usage.used, usage.size));
        let config = timeline.config.clone();
        let mut panel = panel;
        if let Some((used, size)) = usage {
            panel = panel.child(
                div()
                    .debug_selector(|| format!("session-context-{used}-{size}"))
                    .mb(unit(6.0))
                    .font_family(self.fonts.mono.clone())
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(format!("Context {used} / {size} tok")),
            );
        }
        let Some(config) = config else {
            return panel.child("No config recorded for this Session.");
        };
        let estimate = config.total_at_start_tokens;
        let totals = category_totals(
            config
                .rows
                .iter()
                .filter(|row| row.timing == LoadTimingKind::AtStart),
        );
        let targets = segment_fractions(totals.map(|total| total.tokens));
        let (values, active) =
            self.workspace_shell
                .drawer
                .prepare_category_bar(targets, now, cx.reduce_motion());
        if active {
            window.request_animation_frame();
        }
        let bar = EffectiveConfigView::render_category_bar(&totals, &values);
        let mut list = div()
            .id(gpui::SharedString::from(format!(
                "session-config-{session_id}"
            )))
            .flex_1()
            .min_h(unit(0.0))
            .overflow_y_scroll()
            .flex()
            .flex_col();
        let mut timing = None;
        for row in &config.rows {
            if timing != Some(row.timing) {
                timing = Some(row.timing);
                list = list.child(
                    div()
                        .py(unit(4.0))
                        .text_size(unit(10.5))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child(match row.timing {
                            LoadTimingKind::AtStart => "AT START",
                            LoadTimingKind::OnDemand => "ON DEMAND",
                        }),
                );
            }
            list = list.child(self.session_config_row(row));
        }
        panel
            .child(
                crate::theme::typography(crate::theme::TextRole::BigNumber)
                    .debug_selector(|| format!("session-estimate-{estimate}"))
                    .mt(unit(8.0))
                    .text_size(unit(34.0))
                    .text_color(colors::TEXT.to_hsla())
                    .child(format!("≈{}", format_tokens(estimate))),
            )
            .child(
                div()
                    .text_size(unit(12.0))
                    .text_color(colors::TEXT_3.to_hsla())
                    .child("tokens packed"),
            )
            .child(div().mt(unit(10.0)).mb(unit(14.0)).child(bar))
            .child(crate::ui::scrollbar::scrolled(
                format!("session-config-{session_id}"),
                list,
            ))
    }

    fn session_config_row(&self, row: &EffectiveConfigRowDto) -> Div {
        let color = category_color(bar_category(row.category)).to_hsla();
        div()
            .debug_selector(|| format!("session-config-{}", row.name))
            .flex()
            .items_center()
            .h(unit(40.0))
            .px(unit(6.0))
            .gap(unit(9.0))
            .child(
                div()
                    .w(unit(3.0))
                    .h(unit(20.0))
                    .flex_shrink_0()
                    .rounded(unit(3.0))
                    .bg(color),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(unit(0.0))
                    .font_family(self.fonts.mono.clone())
                    .text_size(unit(11.5))
                    .truncate()
                    .text_color(colors::TEXT_BODY.to_hsla())
                    .child(row.name.clone()),
            )
            .child(render_source_pill(&source_kind(row)))
            .child(
                div()
                    .debug_selector(|| format!("session-config-token-{}", row.name))
                    .flex_shrink_0()
                    .font_family(self.fonts.mono.clone())
                    .text_size(unit(11.0))
                    .text_color(colors::TEXT_3.to_hsla())
                    .child(token_label(row)),
            )
    }
}

fn format_tokens(tokens: usize) -> String {
    let digits = tokens.to_string();
    let mut formatted = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, character) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            formatted.push(',');
        }
        formatted.push(character);
    }
    formatted
}
