use super::{Tab, ZainoShell, colors};
use crate::model::effective::{
    bar_category, category_color, category_totals, source_kind, token_label,
};
use crate::ui::segmented::segment_fractions;
use crate::ui::views::effective_config::{EffectiveConfigView, render_source_pill};
use gpui::{
    Div, InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _, Styled as _,
    div, px,
};
use zaino_protocol::{EffectiveConfigRowDto, LoadTimingKind};

impl ZainoShell {
    pub(in crate::ui::shell::workspaces) fn session_config_panel(&self) -> Div {
        let panel = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(8.))
            .text_size(px(12.));
        let Some(Tab::Session(id)) = self.workspace_shell.model.active() else {
            return panel.child("Open a Session to see its config.");
        };
        let Some(timeline) = self
            .workspace_shell
            .sessions
            .timelines
            .get(id)
            .filter(|t| t.subscribed)
        else {
            return panel.child("Loading…");
        };
        let panel = panel.children(timeline.usage.map(|usage| {
            let super::timeline::ContextUsage { used, size } = usage;
            div()
                .debug_selector(|| format!("session-context-{used}-{size}"))
                .font_family(self.fonts.mono.clone())
                .text_color(colors::TEXT_2.to_hsla())
                .child(format!("Context {used} / {size} tok"))
        }));
        let Some(config) = &timeline.config else {
            return panel.child("No config recorded for this Session.");
        };
        let estimate = config.total_at_start_tokens;
        let totals = category_totals(
            config
                .rows
                .iter()
                .filter(|row| row.timing == LoadTimingKind::AtStart),
        );
        let values = segment_fractions(totals.map(|total| total.tokens));
        let mut list = div()
            .id(gpui::SharedString::from(format!("session-config-{id}")))
            .flex_1()
            .overflow_y_scroll();
        let mut timing = None;
        for row in &config.rows {
            if timing != Some(row.timing) {
                timing = Some(row.timing);
                list = list.child(
                    div()
                        .py(px(4.))
                        .text_size(px(10.5))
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
                    .font_family(self.fonts.mono.clone())
                    .child(format!("≈{estimate} tok")),
            )
            .child(EffectiveConfigView::render_category_bar(&totals, &values))
            .child(list)
    }

    fn session_config_row(&self, row: &EffectiveConfigRowDto) -> Div {
        let color = category_color(bar_category(row.category)).to_hsla();
        // The switch reflects the recorded selection. A running Session cannot change it.
        let selected = div()
            .flex()
            .items_center()
            .justify_end()
            .flex_shrink_0()
            .w(px(28.))
            .h(px(16.))
            .p(px(2.))
            .rounded_full()
            .bg(color)
            .child(
                div()
                    .size(px(12.))
                    .rounded_full()
                    .bg(colors::BG_SURFACE.to_hsla()),
            );
        div()
            .debug_selector(|| format!("session-config-{}", row.name))
            .flex()
            .items_center()
            .h(px(40.))
            .gap(px(6.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_family(self.fonts.mono.clone())
                    .text_size(px(11.5))
                    .truncate()
                    .child(row.name.clone()),
            )
            .child(render_source_pill(&source_kind(row)))
            .child(
                div()
                    .font_family(self.fonts.mono.clone())
                    .text_size(px(11.))
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(token_label(row)),
            )
            .child(selected)
    }
}
