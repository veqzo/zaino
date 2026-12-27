use super::*;
use crate::model::effective::{bar_category, category_color, category_totals, token_label};
use crate::model::format_tokens;
use crate::motion::Tween;
use crate::theme::{ColorToken, colors};
use crate::ui::segmented::{StackedBar, segment_fractions};
use std::time::Duration;
use zaino_protocol::{
    ConfigCategoryKind as Category, EffectiveComputeParams, EffectiveComputeResult, LoadTimingKind,
};

const PACK_OPEN_DURATION: Duration = Duration::from_millis(220);
const PACK_CARD_CHROME: f32 = 39.0;
const PACK_TOP_GAP: f32 = 8.0;
const PACK_ROW_HEIGHT: f32 = 28.0;
const PACK_SUMMARY_TEXT: ColorToken = colors::TEXT_MUTED;

pub(super) struct Preview {
    params: Option<EffectiveComputeParams>,
    result: Option<Result<EffectiveComputeResult, String>>,
    expanded: bool,
    task: Option<gpui::Task<()>>,
    open: Tween,
    bar: StackedBar<4>,
}

impl Preview {
    /// Policy identifier reported by the Daemon for the current preview.
    pub(super) fn policy_id(&self) -> Option<&str> {
        self.result
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .and_then(|result| result.policy_id.as_deref())
    }

    /// True while the Daemon has not answered the current preview request.
    pub(super) fn is_loading(&self) -> bool {
        self.params.is_some() && self.result.is_none()
    }

    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    pub(super) fn set_expanded(&mut self, expanded: bool) {
        self.expanded = expanded;
    }
}

impl Default for Preview {
    fn default() -> Self {
        Self {
            params: None,
            result: None,
            expanded: false,
            task: None,
            open: Tween::settled(0.0, PACK_OPEN_DURATION, false),
            bar: StackedBar::new(false),
        }
    }
}

/// Height of the animated pack list when it shows `rows` item rows.
fn pack_content_height(rows: usize) -> f32 {
    let rows = u16::try_from(rows).unwrap_or(u16::MAX);
    PACK_TOP_GAP + PACK_CARD_CHROME + PACK_ROW_HEIGHT * f32::from(rows)
}

/// Human-readable kind label for one Effective config row.
fn pack_kind(category: Category) -> &'static str {
    match category {
        Category::Skills => "skill",
        Category::Rules => "rules",
        Category::Mcp => "MCP",
        Category::Policy => "policy",
        Category::Commands => "command",
        Category::Agents => "agent",
        Category::Roles => "role",
        Category::Lineups => "lineup",
        Category::Settings => "setting",
    }
}

/// Summary line of the New session pack button (`DESIGN.md` §4.6).
fn pack_summary(config: &EffectiveComputeResult) -> String {
    let at_start = |category| {
        config
            .rows
            .iter()
            .filter(|row| row.timing == LoadTimingKind::AtStart && row.category == category)
            .count()
    };
    let mut parts = Vec::new();
    for (amount, singular, plural) in [
        (at_start(Category::Skills), "skill", "skills"),
        (at_start(Category::Rules), "rule", "rules"),
        (at_start(Category::Mcp), "MCP server", "MCP servers"),
    ] {
        if let Some(part) = count_part(amount, singular, plural) {
            parts.push(part);
        }
    }
    if let Some(tokens) = count_part(config.total_at_start_tokens, "token", "tokens") {
        parts.push(format!("≈{tokens}"));
    }
    if parts.is_empty() {
        return "Nothing loads at start".into();
    }
    parts.join(" · ")
}

fn count_part(count: usize, singular: &str, plural: &str) -> Option<String> {
    if count == 0 {
        return None;
    }
    let unit = if count == 1 { singular } else { plural };
    Some(format!("{} {unit}", format_tokens(count)))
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
        let request = self
            .tokio_rt
            .spawn(async move { client.effective_compute(params).await });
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

    pub(super) fn render_pack(&mut self, window: &Window, cx: &mut Context<Self>) -> Div {
        let reduce_motion = cx.reduce_motion();
        let now = cx.background_executor().now();
        let pack = &mut self.workspace_shell.new_session.pack;
        let panel = div().flex().flex_col().text_color(colors::TEXT_2.to_hsla());
        let config = match &pack.result {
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
        let summary = pack_summary(config);
        let summary_id = summary.clone();
        let summary_selector = summary.clone();
        let expanded = pack.expanded;
        let target = if expanded {
            pack_content_height(config.rows.len())
        } else {
            0.0
        };
        pack.open.set_reduce_motion(reduce_motion);
        pack.open.retarget_at(target, now);
        if pack.open.active_at(now) && window.is_visible() {
            crate::ui::next_motion_frame(window);
        }
        let height = pack.open.value_at(now);
        let marker = if expanded { "▾" } else { "▸" };

        let panel = panel.child(
            div()
                .id(summary_id)
                .debug_selector(move || summary_selector.clone())
                .keyboard_control()
                .cursor_pointer()
                .h(unit(34.))
                .px(unit(13.))
                .rounded(unit(10.))
                .border_1()
                .border_color(colors::BORDER.to_hsla())
                .bg(colors::TRANSPARENT.to_hsla())
                .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                .flex_none()
                .flex()
                .items_center()
                .gap(unit(10.))
                .self_start()
                .text_size(unit(13.))
                .text_color(PACK_SUMMARY_TEXT.to_hsla())
                .on_click(cx.listener(|shell, _, _, cx| {
                    let pack = &mut shell.workspace_shell.new_session.pack;
                    pack.expanded = !pack.expanded;
                    cx.notify();
                }))
                .child(summary)
                .child(marker),
        );

        if !expanded && height <= f32::EPSILON {
            return panel;
        }

        let totals = category_totals(start());
        let values = segment_fractions(totals.map(|t| t.tokens));
        pack.bar.set_reduce_motion(reduce_motion);
        pack.bar.retarget_at(values, now);
        if pack.bar.active_at(now) && window.is_visible() {
            crate::ui::next_motion_frame(window);
        }
        let displayed = pack.bar.values_at(now);
        let mut bar = div()
            .h(unit(7.0))
            .mb(unit(6.0))
            .flex()
            .gap(unit(3.0))
            .overflow_hidden();
        for (index, total) in totals.iter().enumerate() {
            bar = bar.child(
                div()
                    .debug_selector(move || format!("new-pack-bar-segment-{index}"))
                    .h_full()
                    .flex_basis(gpui::relative(0.0))
                    .flex_grow(displayed[index])
                    .rounded(unit(3.0))
                    .bg(category_color(total.category).to_hsla()),
            );
        }

        let rows = pack_rows(config, &self.fonts);

        panel.child(
            div()
                .debug_selector(|| "new-pack-list".into())
                .h(unit(height))
                .overflow_hidden()
                .child(
                    div()
                        .debug_selector(|| "new-pack-card".into())
                        .mt(unit(PACK_TOP_GAP))
                        .rounded(unit(14.))
                        .border_1()
                        .border_color(colors::BORDER_CARD.to_hsla())
                        .bg(colors::BG_CARD.to_hsla())
                        .pt(unit(12.))
                        .pb(unit(12.))
                        .px(unit(14.))
                        .child(bar)
                        .child(rows),
                ),
        )
    }
}

fn pack_rows(config: &EffectiveComputeResult, fonts: &crate::assets::FontFamilies) -> Div {
    let mut rows = div().flex().flex_col();
    for row in &config.rows {
        let color = category_color(bar_category(row.category)).to_hsla();
        let kind = pack_kind(row.category);
        let kind_selector = format!("pack-kind-{}-{kind}", row.name);
        rows = rows.child(
            div()
                .debug_selector(|| format!("pack-item-{}", row.name))
                .flex()
                .items_center()
                .gap(unit(10.))
                .h(unit(PACK_ROW_HEIGHT))
                .child(div().flex_none().rounded_full().size(unit(6.)).bg(color))
                .child(
                    div()
                        .flex_1()
                        .min_w(unit(0.))
                        .truncate()
                        .font_family(fonts.mono.clone())
                        .font_features(crate::theme::mono_no_ligatures())
                        .text_size(unit(12.))
                        .text_color(colors::TEXT_BODY.to_hsla())
                        .child(row.name.clone()),
                )
                .child(
                    div()
                        .debug_selector(move || kind_selector.clone())
                        .flex_none()
                        .text_size(unit(11.5))
                        .text_color(colors::TEXT_MUTED.to_hsla())
                        .child(kind),
                )
                .child(
                    div()
                        .flex_none()
                        .w(unit(44.))
                        .text_right()
                        .font_family(fonts.mono.clone())
                        .font_features(crate::theme::mono_tabular_features())
                        .text_size(unit(11.5))
                        .text_color(colors::TEXT_3.to_hsla())
                        .child(token_label(row)),
                ),
        );
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::{PACK_SUMMARY_TEXT, pack_content_height, pack_kind, pack_summary};
    use crate::theme::colors;
    use zaino_protocol::{
        ConfigCategoryKind, EffectiveComputeResult, EffectiveConfigRowDto, HarnessKind,
        ItemSourceDto, LoadTimingKind, TokenEstimateDto,
    };

    fn config(
        rows: Vec<(ConfigCategoryKind, LoadTimingKind)>,
        tokens: usize,
    ) -> EffectiveComputeResult {
        EffectiveComputeResult {
            dir: "/work/project".into(),
            harness: HarnessKind::DEFAULT,
            machine: "test".into(),
            role_id: None,
            role_name: None,
            policy_id: None,
            harness_installed: true,
            directory_issue: None,
            rows: rows
                .into_iter()
                .enumerate()
                .map(|(index, (category, timing))| EffectiveConfigRowDto {
                    name: format!("item-{index}"),
                    path: format!("items/item-{index}.md"),
                    category,
                    timing,
                    source: ItemSourceDto::Project,
                    tokens: TokenEstimateDto::Exact { tokens: 1 },
                })
                .collect(),
            total_at_start_tokens: tokens,
            warnings: Vec::new(),
        }
    }

    fn repeated(
        count: usize,
        category: ConfigCategoryKind,
        timing: LoadTimingKind,
    ) -> Vec<(ConfigCategoryKind, LoadTimingKind)> {
        std::iter::repeat_n((category, timing), count).collect()
    }

    #[test]
    fn pack_kind_labels_are_readable() {
        assert_eq!(pack_kind(ConfigCategoryKind::Skills), "skill");
        assert_eq!(pack_kind(ConfigCategoryKind::Rules), "rules");
        assert_eq!(pack_kind(ConfigCategoryKind::Mcp), "MCP");
        assert_eq!(pack_kind(ConfigCategoryKind::Policy), "policy");
        assert_eq!(pack_kind(ConfigCategoryKind::Commands), "command");
        assert_eq!(pack_kind(ConfigCategoryKind::Agents), "agent");
        assert_eq!(pack_kind(ConfigCategoryKind::Roles), "role");
        assert_eq!(pack_kind(ConfigCategoryKind::Lineups), "lineup");
        assert_eq!(pack_kind(ConfigCategoryKind::Settings), "setting");
    }

    #[test]
    fn pack_height_matches_the_design_formula() {
        assert_eq!(pack_content_height(0), 47.0);
        assert_eq!(pack_content_height(1), 75.0);
        assert_eq!(pack_content_height(2), 103.0);
    }

    #[test]
    fn pack_summary_uses_singular_and_plural_labels() {
        let singular = config(
            vec![
                (ConfigCategoryKind::Skills, LoadTimingKind::AtStart),
                (ConfigCategoryKind::Rules, LoadTimingKind::AtStart),
                (ConfigCategoryKind::Mcp, LoadTimingKind::AtStart),
            ],
            1,
        );
        assert_eq!(
            pack_summary(&singular),
            "1 skill · 1 rule · 1 MCP server · ≈1 token"
        );

        let plural = config(
            vec![
                (ConfigCategoryKind::Skills, LoadTimingKind::AtStart),
                (ConfigCategoryKind::Skills, LoadTimingKind::AtStart),
                (ConfigCategoryKind::Rules, LoadTimingKind::AtStart),
                (ConfigCategoryKind::Rules, LoadTimingKind::AtStart),
                (ConfigCategoryKind::Rules, LoadTimingKind::AtStart),
                (ConfigCategoryKind::Mcp, LoadTimingKind::AtStart),
                (ConfigCategoryKind::Mcp, LoadTimingKind::AtStart),
                (ConfigCategoryKind::Mcp, LoadTimingKind::AtStart),
                (ConfigCategoryKind::Mcp, LoadTimingKind::AtStart),
            ],
            5,
        );
        assert_eq!(
            pack_summary(&plural),
            "2 skills · 3 rules · 4 MCP servers · ≈5 tokens"
        );
    }

    #[test]
    fn pack_summary_omits_zero_parts_and_groups_thousands() {
        let omitted = config(
            vec![
                (ConfigCategoryKind::Skills, LoadTimingKind::AtStart),
                (ConfigCategoryKind::Mcp, LoadTimingKind::AtStart),
                (ConfigCategoryKind::Mcp, LoadTimingKind::AtStart),
                (ConfigCategoryKind::Rules, LoadTimingKind::OnDemand),
                (ConfigCategoryKind::Policy, LoadTimingKind::AtStart),
            ],
            3_500,
        );
        assert_eq!(
            pack_summary(&omitted),
            "1 skill · 2 MCP servers · ≈3,500 tokens"
        );

        let many = config(
            repeated(1_000, ConfigCategoryKind::Skills, LoadTimingKind::AtStart),
            12_345,
        );
        assert_eq!(pack_summary(&many), "1,000 skills · ≈12,345 tokens");
    }

    #[test]
    fn pack_summary_says_so_when_nothing_loads_at_start() {
        assert_eq!(
            pack_summary(&config(Vec::new(), 0)),
            "Nothing loads at start"
        );
        let on_demand = config(
            vec![(ConfigCategoryKind::Skills, LoadTimingKind::OnDemand)],
            0,
        );
        assert_eq!(pack_summary(&on_demand), "Nothing loads at start");
    }

    #[test]
    fn pack_summary_text_is_muted_not_accent() {
        assert_eq!(PACK_SUMMARY_TEXT, colors::TEXT_MUTED);
        assert_ne!(PACK_SUMMARY_TEXT, colors::ACCENT_TEXT);
    }
}
