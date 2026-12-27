//! Bar chart drawing and magnitude rules (§17.3).

use gpui::{
    App, AppContext as _, Div, InteractiveElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, relative,
};
use zaino_protocol::rich_view::ChartBar;

use super::metrics;
use super::state::{ViewState, path_key};
use crate::theme::{colors, layout, unit};
use crate::ui::KeyboardControl as _;

/// Largest absolute value in the chart; zero when every value is zero.
pub(super) fn max_magnitude(bars: &[ChartBar]) -> f64 {
    bars.iter()
        .map(|bar| bar.value)
        .filter(|value| value.is_finite())
        .fold(0.0, |max, value| max.max(value.abs()))
}

/// Bar length as a fraction of the largest bar; negative values use magnitude.
pub(super) fn bar_fraction(value: f64, max_magnitude: f64) -> f32 {
    if !value.is_finite() || !max_magnitude.is_finite() || max_magnitude <= 0.0 {
        return 0.0;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "bar fractions are rendered as pixels"
    )]
    {
        (value.abs() / max_magnitude).clamp(0.0, 1.0) as f32
    }
}

fn is_largest(value: f64, max_magnitude: f64) -> bool {
    max_magnitude > 0.0
        && value.is_finite()
        && value.abs().total_cmp(&max_magnitude) == std::cmp::Ordering::Equal
}

struct BarTooltip {
    text: String,
}

impl gpui::Render for BarTooltip {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        div()
            .debug_selector(|| "rich-view-bar-tooltip".into())
            .px(unit(8.0))
            .py(unit(4.0))
            .rounded(unit(6.0))
            .border_1()
            .border_color(colors::BORDER_POPOVER.to_hsla())
            .bg(colors::BG_POPOVER.to_hsla())
            .text_size(unit(11.0))
            .text_color(colors::TEXT_2.to_hsla())
            .child(self.text.clone())
    }
}

pub(super) fn render_chart(
    seq: u64,
    path: &[usize],
    bars: &[ChartBar],
    unit_name: Option<&str>,
    state: &ViewState,
    window: &Window,
    cx: &App,
) -> Div {
    let key = path_key(path);
    let max = max_magnitude(bars);
    let values: Vec<_> = bars
        .iter()
        .map(|bar| bar.display_value(unit_name))
        .collect();
    // Keep a common track width so bar lengths remain comparable.
    let value_width = values
        .iter()
        .map(|value| value.chars().fold(0.0, |width, _| width + 7.0))
        .fold(56.0, f32::max)
        .min(180.0);
    let mut chart = div().flex().flex_col().gap(unit(0.0));
    for (index, (bar, exact)) in bars.iter().zip(values).enumerate() {
        let focus = state.focus(format!("bar-{key}-{index}"), cx);
        let fraction = bar_fraction(bar.value, max);
        let row_selector = format!("session-view-bar-{seq}-{key}-{index}");
        let fill_selector = format!("session-view-bar-fill-{seq}-{key}-{index}");
        let value_selector = format!("session-view-bar-value-{seq}-{key}-{index}");
        let id = SharedString::from(format!("view-bar-{seq}-{key}-{index}"));
        let tooltip_text = exact.clone();
        let mut row = div()
            .id(id)
            .debug_selector(move || row_selector.clone())
            .relative()
            .flex()
            .items_center()
            .gap(unit(12.0))
            .h(unit(metrics::CHART_ROW_HEIGHT))
            .rounded(unit(4.0))
            .cursor_pointer()
            .keyboard_control()
            .track_focus(&focus)
            .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
            .tooltip(move |_, cx| {
                cx.new(|_| BarTooltip {
                    text: tooltip_text.clone(),
                })
                .into()
            })
            .child(
                div()
                    .w(unit(112.0))
                    .min_w(unit(0.0))
                    .truncate()
                    .font_family(layout::FONT_MONO)
                    .font_features(crate::theme::mono_no_ligatures())
                    .text_size(unit(11.0))
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(bar.label.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(unit(0.0))
                    .h(unit(8.0))
                    .rounded_full()
                    .bg(colors::TRACK.to_hsla())
                    .overflow_hidden()
                    .child({
                        let mut fill = div()
                            .debug_selector(move || fill_selector.clone())
                            .h_full()
                            .w(relative(fraction))
                            .rounded_full()
                            .bg(if is_largest(bar.value, max) {
                                colors::TEXT.to_hsla()
                            } else {
                                colors::TEXT_3.to_hsla()
                            });
                        if fraction > 0.0 {
                            fill = fill.min_w(unit(1.0));
                        }
                        fill
                    }),
            )
            .child(
                div()
                    .w(unit(value_width))
                    .flex_shrink_0()
                    .text_right()
                    .font_family(layout::FONT_MONO)
                    .font_features(crate::theme::mono_tabular_features())
                    .text_size(unit(11.0))
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(
                        div()
                            .debug_selector(move || value_selector.clone())
                            .truncate()
                            .child(exact.clone()),
                    ),
            );
        if focus.is_focused(window) {
            let focus_selector = String::from("rich-view-bar-focus-tooltip");
            row = row.child(
                div()
                    .debug_selector(move || focus_selector.clone())
                    .absolute()
                    .right(unit(0.0))
                    .top(unit(22.0))
                    .occlude()
                    .px(unit(8.0))
                    .py(unit(4.0))
                    .rounded(unit(6.0))
                    .border_1()
                    .border_color(colors::BORDER_POPOVER.to_hsla())
                    .bg(colors::BG_POPOVER.to_hsla())
                    .text_size(unit(11.0))
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(exact),
            );
        }
        chart = chart.child(row);
    }
    chart
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bars(values: &[f64]) -> Vec<ChartBar> {
        values
            .iter()
            .enumerate()
            .map(|(index, &value)| ChartBar {
                label: format!("b{index}"),
                value,
            })
            .collect()
    }

    #[test]
    fn bar_lengths_cover_zero_equal_tiny_and_negative_values() {
        assert_eq!(bar_fraction(0.0, 10.0), 0.0);
        assert_eq!(bar_fraction(0.0, 0.0), 0.0);
        let equal = bars(&[4.0, 4.0]);
        let max = max_magnitude(&equal);
        assert_eq!(bar_fraction(4.0, max), 1.0);
        assert_eq!(bar_fraction(4.0, max), bar_fraction(4.0, max));
        let tiny = bar_fraction(1e-9, 1.0);
        assert!(tiny > 0.0 && tiny < 1e-6, "{tiny}");
        assert_eq!(bar_fraction(-4.0, 10.0), bar_fraction(4.0, 10.0));
        assert_eq!(max_magnitude(&bars(&[-8.0, 3.0])), 8.0);
    }

    #[test]
    fn exact_value_text_keeps_the_unit() {
        let bar = ChartBar {
            label: "zaino".into(),
            value: 94.0,
        };
        assert_eq!(bar.display_value(Some("s")), "94s");
        assert_eq!(bar.display_value(None), "94");
        let tiny = ChartBar {
            label: "tiny".into(),
            value: 0.000_001,
        };
        assert_eq!(tiny.display_value(None), "0.000001");
        let zero = ChartBar {
            label: "zero".into(),
            value: -0.0,
        };
        assert_eq!(zero.display_value(Some("s")), "0s");
    }
}
