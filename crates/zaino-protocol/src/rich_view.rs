//! Versioned native views.
use serde_json::Value;

use serde::Deserialize;

mod chart;
mod tabs;
#[cfg(test)]
mod widget_tests;

pub use chart::ChartBar;
pub use tabs::Tab;

/// Maximum widgets in a view, including widgets nested in tabs.
pub const MAX_WIDGETS: usize = 64;
/// Maximum number of tabs in one tabs widget.
pub const MAX_TABS: usize = 8;
/// Maximum number of bars in one chart widget.
pub const MAX_BARS: usize = 32;
/// Maximum nesting of tabs widgets on one path.
const MAX_TABS_DEPTH: usize = 3;
/// Maximum JSON container nesting accepted before deserializing widgets.
const MAX_JSON_DEPTH: usize = 32;

/// Semantic emphasis, mapped to theme colors by the Client.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Positive result.
    Success,
    /// Needs attention.
    Warning,
    /// Failure.
    Danger,
}

/// A named graph vertex.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    /// Unique within the graph.
    pub id: String,
    /// Primary label.
    pub title: String,
    /// Secondary label.
    pub detail: Option<String>,
    /// Optional Markdown file target.
    pub path: Option<String>,
}

/// Directed connection between node identifiers.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edge {
    /// Source identifier.
    pub from: String,
    /// Destination identifier.
    pub to: String,
}

/// One native widget.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Widget {
    /// Directed diagram.
    Graph { nodes: Vec<Node>, edges: Vec<Edge> },
    /// A labelled value.
    Metric {
        label: String,
        value: String,
        state: Option<State>,
    },
    /// A short notice.
    Callout { text: String, state: Option<State> },
    /// A Markdown file target.
    FileLink { path: String },
    /// A rectangular grid.
    Table {
        columns: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    /// A bar chart.
    Chart {
        bars: Vec<ChartBar>,
        #[serde(default)]
        unit: Option<String>,
    },
    /// A segmented switch with a widget list in each tab.
    Tabs { tabs: Vec<Tab> },
}

/// A validated version-one view.
#[derive(Clone, Debug)]
pub struct View {
    /// Frame heading.
    pub title: String,
    /// Widgets in display order.
    pub widgets: Vec<Widget>,
}

impl View {
    /// Plain text for copy and older Clients.
    #[must_use]
    pub fn text(&self) -> String {
        let mut lines = vec![self.title.clone()];
        for widget in &self.widgets {
            push_text(widget, &mut lines);
        }
        lines.join("\n")
    }
}

fn push_text(widget: &Widget, lines: &mut Vec<String>) {
    match widget {
        Widget::Graph { nodes, edges } => {
            for node in nodes {
                lines.push(
                    [
                        Some(node.id.as_str()),
                        Some(&node.title),
                        node.detail.as_deref(),
                        node.path.as_deref(),
                    ]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" "),
                );
            }
            lines.extend(
                edges
                    .iter()
                    .map(|edge| format!("{} -> {}", edge.from, edge.to)),
            );
        }
        Widget::Metric { label, value, .. } => lines.push(format!("{label}: {value}")),
        Widget::Callout { text, .. } => lines.push(text.clone()),
        Widget::FileLink { path } => lines.push(path.clone()),
        Widget::Table { columns, rows } => {
            lines.push(columns.join("\t"));
            lines.extend(rows.iter().map(|row| row.join("\t")));
        }
        Widget::Chart { bars, unit } => {
            for bar in bars {
                lines.push(format!(
                    "{}: {}",
                    bar.label,
                    bar.display_value(unit.as_deref())
                ));
            }
        }
        Widget::Tabs { tabs } => {
            for tab in tabs {
                lines.push(tab.label.clone());
                for child in &tab.widgets {
                    push_text(child, lines);
                }
            }
        }
    }
}

fn check(field: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() || crate::progress_text(value) != value {
        return Err(format!("{field} must have 1–256 visible characters"));
    }
    Ok(())
}

fn check_json_depth(value: &Value, depth: usize) -> Result<(), String> {
    if depth > MAX_JSON_DEPTH {
        return Err("view is nested too deeply".into());
    }
    match value {
        Value::Object(map) => {
            for child in map.values() {
                check_json_depth(child, depth + 1)?;
            }
        }
        Value::Array(items) => {
            for child in items {
                check_json_depth(child, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn precheck_widgets(value: &Value, tabs_depth: usize, total: &mut usize) -> Result<(), String> {
    let Some(items) = value.as_array() else {
        return Ok(());
    };
    for item in items {
        precheck_widget(item, tabs_depth, total)?;
    }
    Ok(())
}

fn precheck_widget(item: &Value, tabs_depth: usize, total: &mut usize) -> Result<(), String> {
    *total += 1;
    if *total > MAX_WIDGETS {
        return Err(format!(
            "view contains at most {MAX_WIDGETS} widgets in total"
        ));
    }
    if item.get("type").and_then(Value::as_str) != Some("tabs") {
        return Ok(());
    }
    if tabs_depth >= MAX_TABS_DEPTH {
        return Err(format!("tabs nest at most {MAX_TABS_DEPTH} levels deep"));
    }
    let Some(tabs) = item.get("tabs").and_then(Value::as_array) else {
        return Ok(());
    };
    for tab in tabs {
        let Some(children) = tab.get("widgets") else {
            continue;
        };
        precheck_widgets(children, tabs_depth + 1, total)?;
    }
    Ok(())
}

fn validate_widget(widget: &Widget, tabs_depth: usize, total: &mut usize) -> Result<(), String> {
    *total += 1;
    if *total > MAX_WIDGETS {
        return Err(format!(
            "view contains at most {MAX_WIDGETS} widgets in total"
        ));
    }
    match widget {
        Widget::Graph { nodes, edges } => {
            if !(1..=100).contains(&nodes.len()) {
                return Err("nodes must contain 1–100 entries".into());
            }
            if edges.len() > 400 {
                return Err("edges must contain at most 400 entries".into());
            }
            let mut ids = std::collections::HashSet::new();
            for node in nodes {
                check("id", &node.id)?;
                if !ids.insert(&node.id) {
                    return Err("duplicate node id".into());
                }
                check("title", &node.title)?;
                if let Some(detail) = &node.detail {
                    check("detail", detail)?;
                }
                if let Some(path) = &node.path {
                    check("path", path)?;
                    crate::parse_file_target(path).ok_or("invalid node path")?;
                }
            }
            for edge in edges {
                if !ids.contains(&edge.from) || !ids.contains(&edge.to) {
                    return Err("edge from/to must reference node ids".into());
                }
            }
        }
        Widget::Metric { label, value, .. } => {
            check("label", label)?;
            check("value", value)?;
        }
        Widget::Callout { text, .. } => check("text", text)?,
        Widget::FileLink { path } => {
            check("path", path)?;
            crate::parse_file_target(path).ok_or("invalid file_link path")?;
        }
        Widget::Table { columns, rows } => {
            if !(1..=16).contains(&columns.len()) {
                return Err("columns must contain 1–16 headings".into());
            }
            if rows.len() > 256 || rows.iter().any(|row| row.len() != columns.len()) {
                return Err("rows must match columns and have at most 256 entries".into());
            }
            for cell in columns.iter().chain(rows.iter().flatten()) {
                check("columns/rows", cell)?;
            }
        }
        Widget::Chart { bars, unit } => {
            if !(1..=MAX_BARS).contains(&bars.len()) {
                return Err(format!("bars must contain 1–{MAX_BARS} values"));
            }
            for bar in bars {
                check("bar label", &bar.label)?;
                if !bar.value.is_finite() {
                    return Err("bar values must be finite numbers".into());
                }
            }
            if let Some(unit) = unit {
                check("chart unit", unit)?;
            }
        }
        Widget::Tabs { tabs } => {
            if tabs_depth >= MAX_TABS_DEPTH {
                return Err(format!("tabs nest at most {MAX_TABS_DEPTH} levels deep"));
            }
            if !(1..=MAX_TABS).contains(&tabs.len()) {
                return Err(format!("tabs must contain 1–{MAX_TABS} entries"));
            }
            for tab in tabs {
                check("tab label", &tab.label)?;
                if !(1..=MAX_WIDGETS).contains(&tab.widgets.len()) {
                    return Err(format!("tab widgets must contain 1–{MAX_WIDGETS} entries"));
                }
                for child in &tab.widgets {
                    validate_widget(child, tabs_depth + 1, total)?;
                }
            }
        }
    }
    Ok(())
}

/// Validate a fixed-depth view before recording or rendering it.
pub fn parse_view(data: &Value) -> Result<View, String> {
    if serde_json::to_vec(data).map_err(|e| e.to_string())?.len() > 256 * 1024 {
        return Err("view exceeds 256 KiB".into());
    }
    check_json_depth(data, 0)?;
    if data["version"] != 1 {
        return Err("version must be 1".into());
    }
    let title = data["title"].as_str().unwrap_or_default();
    check("title", title)?;
    let items = data["widgets"]
        .as_array()
        .filter(|v| (1..=MAX_WIDGETS).contains(&v.len()))
        .ok_or(format!("widgets must contain 1–{MAX_WIDGETS} items"))?;
    let mut total = 0;
    precheck_widgets(&data["widgets"], 0, &mut total)?;
    for key in data.as_object().into_iter().flatten().map(|(key, _)| key) {
        if !matches!(key.as_str(), "version" | "title" | "widgets") {
            return Err(format!("unknown field {key}"));
        }
    }
    let mut widgets = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let widget = Widget::deserialize(item).map_err(|e| format!("widgets[{index}]: {e}"))?;
        widgets.push(widget);
    }
    let mut total = 0;
    for widget in &widgets {
        validate_widget(widget, 0, &mut total)?;
    }
    Ok(View {
        title: title.to_owned(),
        widgets,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn graph_contract() {
        let node = json!({"id":"a","title":"A","detail":"Entry","path":"src/main.rs"});
        let edge = json!({"from":"a","to":"a"});
        let mut data = json!({"version":1,"title":"Diagram","widgets":[{"type":"graph","nodes":[node],"edges":[edge]}]});
        assert!(parse_view(&data).is_ok_and(|v| v.text().contains("Entry")));
        for (field, bad) in [
            ("nodes", json!([])),
            ("nodes", json!([node, node])),
            ("nodes", json!([{"id":"a","title":"x".repeat(257)}])),
            ("edges", json!([{"from":"a","to":"b"}])),
            ("edges", json!(vec![edge; 401])),
        ] {
            let old = data["widgets"][0][field].take();
            data["widgets"][0][field] = bad;
            assert!(parse_view(&data).is_err(), "{field}");
            data["widgets"][0][field] = old;
        }
    }
    #[test]
    fn rich_view_bounds_and_fields() {
        let metric = json!({"type":"metric","label":"Build","value":"3s","state":"success"});
        let valid = json!({"version":1,"title":"Report","widgets":[metric]});
        assert!(parse_view(&valid).is_ok());
        for (field, value) in [
            ("version", json!(2)),
            ("title", json!("a\u{202e}b")),
            ("title", json!("a".repeat(262_145))),
            ("widgets", json!(vec![metric; 65])),
            ("widgets", json!([])),
            ("widgets", json!([{"type":"file_link","path":"a\u{200b}b"}])),
            (
                "widgets",
                json!([{"type":"file_link","path":"https://example.org"}]),
            ),
            (
                "widgets",
                json!([{"type":"table","columns":["a"],"rows":[["a","b"]]}]),
            ),
            (
                "widgets",
                json!([{"type":"callout","text":"ok","color":"red"}]),
            ),
            ("widgets", json!([{"type":"tabs","widgets":[]}])),
        ] {
            let mut view = valid.clone();
            view[field] = value;
            assert!(parse_view(&view).is_err(), "{field}");
        }
    }
}
