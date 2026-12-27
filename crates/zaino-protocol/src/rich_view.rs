//! Versioned native views.
use serde_json::Value;

use serde::Deserialize;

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
            }
        }
        lines.join("\n")
    }
}

fn check(field: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() || crate::progress_text(value) != value {
        return Err(format!("{field} must have 1–256 visible characters"));
    }
    Ok(())
}

/// Validate a fixed-depth view before recording or rendering it.
pub fn parse_view(data: &Value) -> Result<View, String> {
    if serde_json::to_vec(data).map_err(|e| e.to_string())?.len() > 256 * 1024 {
        return Err("view exceeds 256 KiB".into());
    }
    if data["version"] != 1 {
        return Err("version must be 1".into());
    }
    let title = data["title"].as_str().unwrap_or_default();
    check("title", title)?;
    let items = data["widgets"]
        .as_array()
        .filter(|v| (1..=64).contains(&v.len()))
        .ok_or("widgets must contain 1–64 items")?;
    for key in data.as_object().into_iter().flatten().map(|(key, _)| key) {
        if !matches!(key.as_str(), "version" | "title" | "widgets") {
            return Err(format!("unknown field {key}"));
        }
    }
    let mut widgets = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let widget = Widget::deserialize(item).map_err(|e| format!("widgets[{index}]: {e}"))?;
        match &widget {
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
        }
        widgets.push(widget);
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
