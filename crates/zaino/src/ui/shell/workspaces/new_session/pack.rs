use super::*;
use crate::model::effective::{bar_category, category_color, category_totals, token_label};
use crate::ui::{segmented::segment_fractions, views::effective_config::EffectiveConfigView};
use zaino_protocol::{
    ConfigCategoryKind as Category, ConfigListParams, EffectiveComputeParams,
    EffectiveComputeResult, LoadTimingKind,
};

#[derive(Default)]
pub(super) struct Preview {
    params: Option<EffectiveComputeParams>,
    result: Option<Result<(EffectiveComputeResult, usize), String>>,
    expanded: bool,
    task: Option<gpui::Task<()>>,
}

impl ZainoShell {
    pub(super) fn refresh_pack(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let model = &self.workspace_shell.model;
        let draft = &self.workspace_shell.new_session;
        let Some(workspace) = model.current().and_then(|id| model.workspace(id)) else {
            return;
        };
        let Some(assignment) = self.active_lineup().and_then(|l| l.roles.get(&draft.role)) else {
            return;
        };
        let Some(harness) = HarnessKind::ALL
            .into_iter()
            .find(|h| h.as_str() == assignment.harness)
        else {
            return;
        };
        let params = EffectiveComputeParams {
            dir: workspace.path.clone(),
            harness,
            role: Some(draft.role.clone()),
            probe_project_mcp: false,
        };
        if !self.creating_session() || draft.pack.params.as_ref() == Some(&params) {
            return;
        }
        let pack = &mut self.workspace_shell.new_session.pack;
        pack.params = Some(params.clone());
        pack.result = None;
        let request = self.tokio_rt.spawn(async move {
            let result = client.effective_compute(params).await?;
            let skills = client
                .config_list(ConfigListParams {
                    category: Some(Category::Skills),
                })
                .await?;
            Ok::<_, crate::daemon_client::DaemonClientError>((result, skills.entries.len()))
        });
        // Replacing the GPUI task drops the previous receiver before it can publish stale rows.
        pack.task = Some(cx.spawn(async move |this, cx| {
            let result = request
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r.map_err(|e| e.to_string()));
            drop(this.update(cx, |shell, cx| {
                shell.workspace_shell.new_session.pack.result = Some(result);
                cx.notify();
            }));
        }));
    }

    pub(super) fn render_pack(&self, cx: &mut Context<Self>) -> Div {
        let pack = &self.workspace_shell.new_session.pack;
        let panel = div()
            .flex()
            .flex_col()
            .gap(px(7.))
            .text_size(px(12.))
            .text_color(colors::TEXT_2.to_hsla());
        let (config, total) = match &pack.result {
            None if pack.params.is_none() => return panel,
            None => return panel.child("Computing Effective config…"),
            Some(Err(message)) => return panel.child(message.clone()),
            Some(Ok(value)) => value,
        };
        let start = || {
            config
                .rows
                .iter()
                .filter(|r| r.timing == LoadTimingKind::AtStart)
        };
        let count = |kind| start().filter(|r| r.category == kind).count();
        let summary = format!(
            "Loads {} of {total} skills, {} rules, {} MCP · ≈{} tok",
            count(Category::Skills),
            count(Category::Rules),
            count(Category::Mcp),
            config.total_at_start_tokens
        );
        let panel = panel.child(
            button(summary.clone())
                .child(summary)
                .child(if pack.expanded { "▾" } else { "▸" })
                .on_click(cx.listener(|shell, _, _, cx| {
                    let pack = &mut shell.workspace_shell.new_session.pack;
                    pack.expanded = !pack.expanded;
                    cx.notify();
                })),
        );
        if !pack.expanded {
            return panel;
        }
        let totals = category_totals(start());
        let values = segment_fractions(totals.map(|t| t.tokens));
        let mut rows = div().id("new-pack").max_h(px(180.)).overflow_y_scroll();
        for row in &config.rows {
            let color = category_color(bar_category(row.category)).to_hsla();
            rows = rows.child(
                div()
                    .debug_selector(|| format!("pack-item-{}", row.name))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(26.))
                    .child(div().rounded_full().size(px(7.)).bg(color))
                    .child(div().flex_1().truncate().child(row.name.clone()))
                    .child(format!("{:?}", row.category))
                    .when(row.timing != LoadTimingKind::AtStart, |d| {
                        d.child("On demand")
                    })
                    .child(token_label(row)),
            );
        }
        panel.child(
            div()
                .p(px(12.))
                .rounded(px(12.))
                .bg(colors::BG_CARD.to_hsla())
                .child(EffectiveConfigView::render_category_bar(&totals, &values))
                .child(rows),
        )
    }
}
