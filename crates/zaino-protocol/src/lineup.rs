//! Wire types for Lineup selection.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Lists Store Lineups and the Daemon's active selection.
pub const METHOD_LINEUP_LIST: &str = "lineup.list";
/// Checks login prerequisites and changes the Daemon's active Lineup.
pub const METHOD_LINEUP_ACTIVATE: &str = "lineup.activate";
/// Updates one Role assignment in a Store Lineup.
pub const METHOD_LINEUP_UPDATE: &str = "lineup.update";
/// A Daemon committed an active Lineup change.
pub const NOTIFY_LINEUP_CHANGED: &str = "lineup.changed";

/// One assignment for a Role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineupAssignmentDto {
    /// Harness identifier.
    pub harness: String,
    /// Optional model identifier.
    pub model: Option<String>,
}

/// A Lineup from the Store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineupDto {
    /// Stable identifier derived from the Store filename.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Description from the Store.
    pub description: String,
    /// Optional fallback Lineup ID used in Usage limit suggestions.
    #[serde(default)]
    pub fallback: Option<String>,
    /// Usage warning thresholds by Harness and window ID.
    #[serde(default)]
    pub thresholds: BTreeMap<String, BTreeMap<String, u8>>,
    /// Assignments keyed by Role identifier.
    pub roles: BTreeMap<String, LineupAssignmentDto>,
}

/// Daemon-local view returned by both Lineup methods.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineupListResult {
    /// Machine name, when configured.
    pub machine: Option<String>,
    /// Configured Lineup ID, even if its Store definition was removed.
    pub active_id: Option<String>,
    /// Lineups available in this Daemon's Store.
    pub lineups: Vec<LineupDto>,
}

/// Request to activate a Store Lineup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineupActivateParams {
    /// Lineup identifier.
    pub id: String,
}

/// Request to update one Role assignment in a Store Lineup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineupUpdateParams {
    /// Lineup identifier.
    pub id: String,
    /// Role identifier.
    pub role: String,
    /// Harness identifier.
    pub harness: String,
    /// Optional model identifier. Absent or empty clears the Lineup default.
    #[serde(default)]
    pub model: Option<String>,
}
