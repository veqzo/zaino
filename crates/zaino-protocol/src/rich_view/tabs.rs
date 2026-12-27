use super::Widget;
use serde::Deserialize;

/// One tab and the widgets in it.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tab {
    /// Tab label.
    pub label: String,
    /// Widgets shown when this tab is active.
    pub widgets: Vec<Widget>,
}
