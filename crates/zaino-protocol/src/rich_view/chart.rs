use serde::Deserialize;

/// One labelled value of a bar chart.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChartBar {
    /// Row label.
    pub label: String,
    /// Numeric value; its magnitude sets the bar length.
    pub value: f64,
}

impl ChartBar {
    /// Exact value text shown in the row and on hover or focus.
    #[must_use]
    pub fn display_value(&self, unit: Option<&str>) -> String {
        let mut text = format_number(self.value);
        if let Some(unit) = unit {
            text.push_str(unit);
        }
        text
    }
}

fn format_number(value: f64) -> String {
    if value == 0.0 {
        "0".to_owned()
    } else {
        value.to_string()
    }
}
