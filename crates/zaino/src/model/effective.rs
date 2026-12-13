//! Pure Effective mode view model (`DESIGN.md` §14, §7).
//!
//! The model groups `effective.compute` rows, keeps only the newest request result, and
//! exposes the row actions that the GPUI view and its tests share.

use zaino_protocol::{
    ConfigCategoryKind, ConfigImportFileParams, ConfigListResult, DirectoryOrigin,
    EffectiveComputeParams, EffectiveComputeResult, EffectiveConfigRowDto, HarnessKind,
    ItemSourceDto, LoadTimingKind, SuggestedDirectory, TokenEstimateDto,
};

use crate::theme::{ColorToken, colors};

use super::agent_config::LoadStatus;

/// Maximum number of directory suggestions shown in the autocomplete popover.
pub const SUGGESTION_LIMIT: usize = 7;

/// Number of category buckets in the Effective stacked bar.
pub const BAR_SEGMENTS: usize = 4;

/// One selectable Role in the Role dropdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleChoice {
    /// Role identifier used by `effective.compute`.
    pub id: String,
    /// Human-readable Role name.
    pub name: String,
}

impl RoleChoice {
    /// Role label shown in the dropdown.
    #[must_use]
    pub fn label(&self) -> &str {
        &self.name
    }
}

/// Row provenance with the data the view needs to render its pill and action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceKind {
    /// Generated from the Zaino Store.
    Zaino {
        /// Store-relative source path.
        store_path: String,
        /// Whether the native target has Drift.
        drifted: bool,
        /// Whether a same-name Project item overrides this row.
        overridden: bool,
    },
    /// Discovered in the directory or an allowed parent directory.
    Project,
    /// Native file that Zaino does not manage.
    Unmanaged,
    /// `~/.claude/` discovered as a parent directory.
    Leak {
        /// Why the item loads.
        reason: String,
        /// How to avoid the leak.
        hint: String,
    },
}

/// Action exposed by one Effective config row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowAction {
    /// Open a Store item in Agent config Files mode.
    OpenInFiles {
        /// Store-relative path.
        store_path: String,
    },
    /// Open a Project file in the external editor.
    OpenInEditor {
        /// Absolute native path.
        path: String,
    },
    /// Import an Unmanaged native file into the Store.
    Import {
        /// Absolute native path.
        source_path: String,
    },
}

/// Category bucket of the stacked `At start` bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarCategory {
    /// Skill names and descriptions.
    Skills,
    /// MCP tool schemas.
    Mcp,
    /// Rules files.
    Rules,
    /// Active policy and hooks.
    Policy,
}

/// One `At start` token sum shown in the category bar and legend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CategoryTotal {
    /// Category bucket.
    pub category: BarCategory,
    /// Sum of known `≈` token estimates.
    pub tokens: usize,
}

/// High-level state of the Effective content area.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectiveState {
    /// No directory has been picked yet.
    Empty,
    /// A directory is typed but no request is in flight.
    Idle,
    /// A request is in flight.
    Loading,
    /// The request failed.
    Error(String),
    /// The directory is missing or unreadable.
    DirectoryIssue(String),
    /// Rows are ready.
    Ready,
}

/// Reason an import asks the user to confirm Store changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportConfirmationKind {
    /// The Store destination already exists with different content.
    DestinationExists,
    /// The overwrite confirmation did not cover every changed Store path.
    UnconfirmedChanges,
}

/// Confirmation shown when an import would overwrite an existing Store file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportConfirmation {
    /// Model generation when the import request started.
    pub generation: u64,
    /// Native source path to import again with `overwrite: true`.
    pub source_path: String,
    /// Store-relative paths that would change.
    pub store_paths: Vec<String>,
    /// Why the confirmation is shown.
    pub kind: ImportConfirmationKind,
    /// Identifier from the Daemon for the proposed changes.
    pub preview: String,
}

/// Busy and result feedback for editor and import actions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EffectiveActionState {
    /// Whether an editor or import action is running.
    pub busy: bool,
    /// Success message.
    pub message: Option<String>,
    /// Failure message.
    pub error: Option<String>,
    /// Pending overwrite confirmation for an import.
    pub pending_import: Option<ImportConfirmation>,
}

/// Pure Effective mode view model.
#[derive(Debug)]
pub struct EffectiveModel {
    dir: String,
    harness: HarnessKind,
    roles: Vec<RoleChoice>,
    role: Option<RoleChoice>,
    explicit_default: bool,
    suggestions: Vec<SuggestedDirectory>,
    suggestion_index: Option<usize>,
    suggest_open: bool,
    suggest_status: LoadStatus,
    result: Option<EffectiveComputeResult>,
    status: LoadStatus,
    generation: u64,
    action: EffectiveActionState,
}

impl Default for EffectiveModel {
    fn default() -> Self {
        Self::new()
    }
}

impl EffectiveModel {
    /// Creates an empty model with the `Claude Code` Harness and `Default` Role.
    #[must_use]
    pub fn new() -> Self {
        Self {
            dir: String::new(),
            harness: HarnessKind::Claude,
            roles: Vec::new(),
            role: None,
            explicit_default: false,
            suggestions: Vec::new(),
            suggestion_index: None,
            suggest_open: false,
            suggest_status: LoadStatus::Idle,
            result: None,
            status: LoadStatus::Idle,
            generation: 0,
            action: EffectiveActionState::default(),
        }
    }

    /// Current directory input.
    #[must_use]
    pub fn dir(&self) -> &str {
        &self.dir
    }

    /// Replaces the directory input and invalidates the previous result.
    pub fn set_dir(&mut self, dir: impl Into<String>) {
        let dir = dir.into();
        if dir == self.dir {
            return;
        }
        self.dir = dir;
        self.invalidate();
        self.suggestion_index = None;
    }

    /// Current Harness selection.
    #[must_use]
    pub const fn harness(&self) -> HarnessKind {
        self.harness
    }

    /// Changes the Harness and invalidates the previous result.
    ///
    /// Returns `true` when the selection changed.
    pub fn set_harness(&mut self, harness: HarnessKind) -> bool {
        if harness == self.harness {
            return false;
        }
        self.harness = harness;
        self.invalidate();
        true
    }

    /// Changes the selection (`None` = explicit `Default`, not the Machine Role) and invalidates
    /// the previous result.
    ///
    /// Returns `true` when the selection changed.
    pub fn set_role(&mut self, role: Option<RoleChoice>) -> bool {
        let explicit_default = role.is_none();
        if role == self.role && explicit_default == self.explicit_default {
            return false;
        }
        self.role = role;
        self.explicit_default = explicit_default;
        self.invalidate();
        true
    }

    /// Current explicitly previewed Role (`None` when no Role is selected or `Default` is selected).
    #[cfg(test)]
    #[must_use]
    pub fn role(&self) -> Option<&RoleChoice> {
        self.role.as_ref()
    }

    /// Whether the user explicitly selected the shared `Default` config.
    #[cfg(test)]
    #[must_use]
    pub const fn explicit_default(&self) -> bool {
        self.explicit_default
    }

    /// Label shown on the Role picker.
    ///
    /// With no explicit selection the label names the Machine Role that the Daemon resolved.
    #[must_use]
    pub fn role_label(&self) -> String {
        if let Some(role) = &self.role {
            return role.label().to_owned();
        }
        if !self.explicit_default
            && let Some(role_id) = self
                .result
                .as_ref()
                .and_then(|result| result.role_id.as_deref())
        {
            return format!("Machine Role: {role_id}");
        }
        "Default".to_owned()
    }

    /// Whether the `Default` picker row is active.
    #[must_use]
    pub fn is_default_active(&self) -> bool {
        if self.explicit_default {
            return true;
        }
        self.role.is_none()
            && self
                .result
                .as_ref()
                .and_then(|result| result.role_id.as_deref())
                .is_none()
    }

    /// Whether `role` is the active picker row.
    ///
    /// Without an explicit selection the Machine Role row is active.
    #[must_use]
    pub fn is_role_active(&self, role: &RoleChoice) -> bool {
        if let Some(selected) = &self.role {
            return selected.id == role.id;
        }
        !self.explicit_default
            && self
                .result
                .as_ref()
                .and_then(|result| result.role_id.as_deref())
                == Some(role.id.as_str())
    }

    /// Roles available in the dropdown, sorted by display name.
    #[must_use]
    pub fn roles(&self) -> &[RoleChoice] {
        &self.roles
    }

    /// Replaces the Role list from `config.list` and drops a selection that no longer exists.
    pub fn set_roles_from_config_list(&mut self, result: &ConfigListResult) {
        let mut roles: Vec<RoleChoice> = result
            .entries
            .iter()
            .filter(|entry| entry.category == ConfigCategoryKind::Roles)
            .filter_map(|entry| {
                let file_name = entry.path.rsplit('/').next()?;
                let id = file_name.strip_suffix(".toml")?.to_owned();
                Some(RoleChoice {
                    id,
                    name: entry.name.clone(),
                })
            })
            .collect();
        roles.sort_by(|left, right| left.name.cmp(&right.name));
        roles.dedup_by(|left, right| left.id == right.id);

        if let Some(selected) = &self.role {
            self.role = roles.iter().find(|role| role.id == selected.id).cloned();
        }
        self.roles = roles;
    }

    /// Invalidates any in-flight request and clears the current result.
    fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.result = None;
        self.status = LoadStatus::Idle;
        if !self.action.busy {
            self.action.message = None;
            self.action.error = None;
            self.action.pending_import = None;
        }
    }

    /// Starts a fresh `effective.compute` request.
    ///
    /// Returns `None` and keeps the first-open state when the directory is empty.
    pub fn begin_compute(&mut self) -> Option<EffectiveComputeParams> {
        let dir = self.dir.trim();
        if dir.is_empty() {
            self.invalidate();
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        self.status = LoadStatus::Loading;
        Some(EffectiveComputeParams {
            dir: dir.to_owned(),
            harness: self.harness,
            role: if self.explicit_default {
                Some("Default".to_owned())
            } else {
                self.role.as_ref().map(|role| role.id.clone())
            },
            probe_project_mcp: false,
        })
    }

    /// Applies an `effective.compute` result when it belongs to the newest request.
    pub fn apply_compute(&mut self, generation: u64, result: EffectiveComputeResult) -> bool {
        if generation != self.generation {
            return false;
        }
        self.result = Some(result);
        self.status = LoadStatus::Idle;
        true
    }

    /// Records a failed `effective.compute` request when it belongs to the newest request.
    pub fn fail_compute(&mut self, generation: u64, reason: impl Into<String>) -> bool {
        if generation != self.generation {
            return false;
        }
        self.result = None;
        self.status = LoadStatus::Error(reason.into());
        true
    }

    /// Current generation counter. Used to label requests before applying their result.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Last successful result.
    #[cfg(test)]
    #[must_use]
    pub const fn result(&self) -> Option<&EffectiveComputeResult> {
        self.result.as_ref()
    }

    /// High-level state of the content area.
    #[must_use]
    pub fn state(&self) -> EffectiveState {
        if self.dir.trim().is_empty() {
            return EffectiveState::Empty;
        }
        if let LoadStatus::Error(reason) = &self.status {
            return EffectiveState::Error(reason.clone());
        }
        if let Some(result) = &self.result {
            if let Some(issue) = &result.directory_issue {
                return EffectiveState::DirectoryIssue(issue.clone());
            }
            return EffectiveState::Ready;
        }
        if matches!(self.status, LoadStatus::Loading) {
            EffectiveState::Loading
        } else {
            EffectiveState::Idle
        }
    }

    /// Server notices shown above the summary.
    ///
    /// The Daemon owns the notice text (the Harness-not-installed notice and the Role preview
    /// notice), so the Client never invents one.
    pub fn notices(&self) -> impl Iterator<Item = &str> {
        self.result
            .iter()
            .flat_map(|result| result.warnings.iter().map(String::as_str))
    }

    /// `At start` rows.
    pub fn at_start_rows(&self) -> impl Iterator<Item = &EffectiveConfigRowDto> {
        self.rows_with_timing(LoadTimingKind::AtStart)
    }

    /// `On demand` rows.
    pub fn on_demand_rows(&self) -> impl Iterator<Item = &EffectiveConfigRowDto> {
        self.rows_with_timing(LoadTimingKind::OnDemand)
    }

    fn rows_with_timing(
        &self,
        timing: LoadTimingKind,
    ) -> impl Iterator<Item = &EffectiveConfigRowDto> {
        self.result
            .iter()
            .flat_map(|result| result.rows.iter())
            .filter(move |row| row.timing == timing)
    }

    /// Big `At start` token number.
    #[must_use]
    pub fn at_start_tokens(&self) -> usize {
        self.result
            .as_ref()
            .map_or(0, |result| result.total_at_start_tokens)
    }

    /// `At start` token sums for the stacked bar and legend.
    #[must_use]
    pub fn category_totals(&self) -> [CategoryTotal; BAR_SEGMENTS] {
        let mut totals = [
            CategoryTotal {
                category: BarCategory::Skills,
                tokens: 0,
            },
            CategoryTotal {
                category: BarCategory::Mcp,
                tokens: 0,
            },
            CategoryTotal {
                category: BarCategory::Rules,
                tokens: 0,
            },
            CategoryTotal {
                category: BarCategory::Policy,
                tokens: 0,
            },
        ];
        for row in self.at_start_rows() {
            let Some(total) = totals
                .iter_mut()
                .find(|total| total.category == bar_category(row.category))
            else {
                continue;
            };
            total.tokens = total.tokens.saturating_add(row_tokens(row));
        }
        totals
    }

    /// Replaces the directory suggestions from `directories.suggest`.
    pub fn set_suggestions(&mut self, suggestions: Vec<SuggestedDirectory>) {
        self.suggestions = suggestions;
        self.suggest_status = LoadStatus::Idle;
        if self
            .suggestion_index
            .is_some_and(|index| index >= self.suggestions.len())
        {
            self.suggestion_index = None;
        }
    }

    /// Marks directory suggestions as loading.
    pub fn begin_suggestions(&mut self) {
        self.suggest_status = LoadStatus::Loading;
    }

    /// Records a failed `directories.suggest` request.
    pub fn fail_suggestions(&mut self, reason: impl Into<String>) {
        self.suggest_status = LoadStatus::Error(reason.into());
    }

    /// Suggestion load state.
    #[must_use]
    pub const fn suggest_status(&self) -> &LoadStatus {
        &self.suggest_status
    }

    /// Suggestions matching the current input, capped at [`SUGGESTION_LIMIT`].
    #[must_use]
    pub fn visible_suggestions(&self) -> Vec<&SuggestedDirectory> {
        let query = self.dir.trim().to_ascii_lowercase();
        let mut visible: Vec<&SuggestedDirectory> = self
            .suggestions
            .iter()
            .filter(|entry| {
                query.is_empty()
                    || entry.path.to_ascii_lowercase().contains(&query)
                    || entry.name.to_ascii_lowercase().contains(&query)
            })
            .collect();
        visible.truncate(SUGGESTION_LIMIT);
        visible
    }

    /// Whether the autocomplete popover is open.
    #[must_use]
    pub const fn suggestions_open(&self) -> bool {
        self.suggest_open
    }

    /// Opens the autocomplete popover when there is at least one match.
    ///
    /// Opening does not highlight a row; only ↑/↓ sets the highlight.
    pub fn open_suggestions(&mut self) {
        if self.visible_suggestions().is_empty() {
            self.suggest_open = false;
            self.suggestion_index = None;
            return;
        }
        self.suggest_open = true;
        self.suggestion_index = None;
    }

    /// Closes the autocomplete popover.
    pub fn close_suggestions(&mut self) {
        self.suggest_open = false;
        self.suggestion_index = None;
    }

    /// Moves the highlighted suggestion, wrapping at both ends.
    ///
    /// The first ↓ highlights the first row and the first ↑ highlights the last row.
    pub fn move_suggestion(&mut self, delta: isize) {
        let len = self.visible_suggestions().len();
        if len == 0 {
            self.suggest_open = false;
            self.suggestion_index = None;
            return;
        }
        self.suggestion_index = Some(match self.suggestion_index {
            None if delta >= 0 => 0,
            None => len - 1,
            Some(current) => wrap_suggestion(current, delta, len),
        });
        self.suggest_open = true;
    }

    /// Index of the highlighted suggestion.
    #[must_use]
    pub const fn suggestion_index(&self) -> Option<usize> {
        self.suggestion_index
    }

    /// Accepts the highlighted suggestion and returns its path.
    pub fn accept_suggestion(&mut self) -> Option<String> {
        let index = self.suggestion_index?;
        let path = self.visible_suggestions().get(index)?.path.clone();
        self.set_dir(path.clone());
        self.close_suggestions();
        Some(path)
    }

    /// Current action feedback.
    #[must_use]
    pub const fn action(&self) -> &EffectiveActionState {
        &self.action
    }

    /// Marks an editor or import action as running.
    pub fn begin_action(&mut self) {
        self.action = EffectiveActionState {
            busy: true,
            message: None,
            error: None,
            pending_import: None,
        };
    }

    /// Records a successful action.
    pub fn finish_action(&mut self, message: impl Into<String>) {
        self.action = EffectiveActionState {
            busy: false,
            message: Some(message.into()),
            error: None,
            pending_import: None,
        };
    }

    /// Records a failed action.
    pub fn fail_action(&mut self, error: impl Into<String>) {
        self.action = EffectiveActionState {
            busy: false,
            message: None,
            error: Some(error.into()),
            pending_import: None,
        };
    }

    /// Records an import that needs overwrite confirmation.
    ///
    /// A reply for an older generation is ignored.
    pub fn fail_import_confirmation(
        &mut self,
        generation: u64,
        source_path: impl Into<String>,
        store_paths: Vec<String>,
        kind: ImportConfirmationKind,
        preview: String,
    ) -> bool {
        if generation != self.generation {
            return false;
        }
        let error = match kind {
            ImportConfirmationKind::DestinationExists => "Store destination already exists",
            ImportConfirmationKind::UnconfirmedChanges => "Import changes need confirmation",
        };
        self.action = EffectiveActionState {
            busy: false,
            message: None,
            error: Some(error.to_owned()),
            pending_import: Some(ImportConfirmation {
                generation,
                source_path: source_path.into(),
                store_paths,
                kind,
                preview,
            }),
        };
        true
    }

    /// Returns the pending overwrite confirmation.
    #[must_use]
    pub fn pending_import(&self) -> Option<&ImportConfirmation> {
        self.action.pending_import.as_ref()
    }

    /// Clears a pending overwrite confirmation.
    pub fn cancel_pending_import(&mut self) {
        self.action.pending_import = None;
        self.action.error = None;
    }

    /// Takes the pending import and returns overwrite parameters for a resend.
    pub fn request_overwrite_import(&mut self) -> Option<ConfigImportFileParams> {
        let pending = self.action.pending_import.take()?;
        if pending.generation != self.generation {
            return None;
        }
        self.action.error = None;
        self.action.message = None;
        Some(ConfigImportFileParams {
            source_path: pending.source_path,
            store_path: None,
            overwrite: true,
            confirmed_paths: pending.store_paths,
            confirmed_preview: Some(pending.preview),
        })
    }
}

/// Returns the display label for a Harness.
#[must_use]
pub const fn harness_label(harness: HarnessKind) -> &'static str {
    match harness {
        HarnessKind::Claude => "Claude Code",
        HarnessKind::Agy => "agy",
    }
}

/// Returns the identity colour for a stacked-bar category.
#[must_use]
pub const fn category_color(category: BarCategory) -> ColorToken {
    match category {
        BarCategory::Skills => colors::CATEGORY_SKILL,
        BarCategory::Mcp => colors::CATEGORY_MCP,
        BarCategory::Rules => colors::CATEGORY_RULES,
        BarCategory::Policy => colors::CATEGORY_POLICY,
    }
}

/// Returns the provenance data for one row.
#[must_use]
pub fn source_kind(row: &EffectiveConfigRowDto) -> SourceKind {
    match &row.source {
        ItemSourceDto::Zaino {
            store_path,
            drifted,
            overridden_by_project,
        } => SourceKind::Zaino {
            store_path: store_path.clone(),
            drifted: *drifted,
            overridden: *overridden_by_project,
        },
        ItemSourceDto::Project => SourceKind::Project,
        ItemSourceDto::Unmanaged => SourceKind::Unmanaged,
        ItemSourceDto::Leak { reason, hint } => SourceKind::Leak {
            reason: reason.clone(),
            hint: hint.clone(),
        },
    }
}

/// Returns the row action, if the source has one.
#[must_use]
pub fn row_action(row: &EffectiveConfigRowDto) -> Option<RowAction> {
    match &row.source {
        ItemSourceDto::Zaino { store_path, .. } => Some(RowAction::OpenInFiles {
            store_path: store_path.clone(),
        }),
        ItemSourceDto::Project => Some(RowAction::OpenInEditor {
            path: row.path.clone(),
        }),
        ItemSourceDto::Unmanaged => import_params(row).map(|params| RowAction::Import {
            source_path: params.source_path,
        }),
        ItemSourceDto::Leak { .. } => None,
    }
}

/// Whether the Daemon can classify an Unmanaged native file by its extension.
#[must_use]
pub fn can_import(row: &EffectiveConfigRowDto) -> bool {
    let Some(extension) = row
        .path
        .rsplit(['/', '\\'])
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, extension)| extension.to_ascii_lowercase())
    else {
        return false;
    };
    match row.category {
        ConfigCategoryKind::Rules | ConfigCategoryKind::Skills => extension == "md",
        ConfigCategoryKind::Mcp | ConfigCategoryKind::Policy => extension == "json",
        ConfigCategoryKind::Commands
        | ConfigCategoryKind::Agents
        | ConfigCategoryKind::Roles
        | ConfigCategoryKind::Lineups
        | ConfigCategoryKind::Settings => false,
    }
}

/// Builds `config.import_file` parameters for an Unmanaged row.
///
/// The Daemon chooses the Store destination from the source classification; the Client
/// never guesses a Store path.
#[must_use]
pub fn import_params(row: &EffectiveConfigRowDto) -> Option<ConfigImportFileParams> {
    if !matches!(row.source, ItemSourceDto::Unmanaged) || !can_import(row) {
        return None;
    }
    Some(ConfigImportFileParams {
        source_path: row.path.clone(),
        store_path: None,
        overwrite: false,
        confirmed_paths: Vec::new(),
        confirmed_preview: None,
    })
}

/// Token label shown on the row (`≈123`, `≈?`, or `0` for unknown MCP schemas).
#[must_use]
pub fn token_label(row: &EffectiveConfigRowDto) -> String {
    match &row.tokens {
        TokenEstimateDto::Exact { tokens } => format!("≈{tokens}"),
        TokenEstimateDto::Unknown { .. } => "≈?".to_owned(),
    }
}

/// Hint shown for an unknown token estimate.
#[must_use]
pub fn token_hint(row: &EffectiveConfigRowDto) -> Option<&str> {
    match &row.tokens {
        TokenEstimateDto::Exact { .. } => None,
        TokenEstimateDto::Unknown { hint } => Some(hint),
    }
}

/// Short origin label for a directory suggestion.
#[must_use]
pub const fn suggestion_origin_label(origin: DirectoryOrigin) -> &'static str {
    match origin {
        DirectoryOrigin::Recent => "recent",
        DirectoryOrigin::GitRepo => "repo",
    }
}

fn row_tokens(row: &EffectiveConfigRowDto) -> usize {
    match &row.tokens {
        TokenEstimateDto::Exact { tokens } => *tokens,
        TokenEstimateDto::Unknown { .. } => 0,
    }
}

pub(crate) const fn bar_category(category: ConfigCategoryKind) -> BarCategory {
    match category {
        ConfigCategoryKind::Skills => BarCategory::Skills,
        ConfigCategoryKind::Mcp => BarCategory::Mcp,
        ConfigCategoryKind::Rules => BarCategory::Rules,
        ConfigCategoryKind::Policy
        | ConfigCategoryKind::Commands
        | ConfigCategoryKind::Agents
        | ConfigCategoryKind::Roles
        | ConfigCategoryKind::Lineups
        | ConfigCategoryKind::Settings => BarCategory::Policy,
    }
}

fn wrap_suggestion(current: usize, delta: isize, len: usize) -> usize {
    if delta >= 0 {
        (current + delta.unsigned_abs()) % len
    } else {
        (current + len - (delta.unsigned_abs() % len)) % len
    }
}

#[cfg(test)]
mod tests {
    use zaino_protocol::{
        ConfigCategoryKind, ConfigListResult, DirectoriesSuggestResult, DirectoryOrigin,
        EffectiveComputeResult, EffectiveConfigRowDto, HarnessKind, ItemSourceDto, LoadTimingKind,
        StoreEntrySummary, SuggestedDirectory, TokenEstimateDto,
    };

    use super::{
        BarCategory, EffectiveModel, EffectiveState, ImportConfirmationKind, RoleChoice, RowAction,
        SourceKind, import_params, row_action, source_kind, token_hint, token_label,
    };
    use crate::daemon_client::{DaemonClient, MockDaemonClient};

    fn zaino_row(
        name: &str,
        path: &str,
        category: ConfigCategoryKind,
        timing: LoadTimingKind,
        tokens: usize,
        overridden: bool,
        drifted: bool,
    ) -> EffectiveConfigRowDto {
        EffectiveConfigRowDto {
            name: name.to_owned(),
            path: path.to_owned(),
            category,
            timing,
            source: ItemSourceDto::Zaino {
                store_path: path.to_owned(),
                drifted,
                overridden_by_project: overridden,
            },
            tokens: TokenEstimateDto::Exact { tokens },
        }
    }

    fn project_row(
        name: &str,
        path: &str,
        category: ConfigCategoryKind,
        timing: LoadTimingKind,
        tokens: usize,
    ) -> EffectiveConfigRowDto {
        EffectiveConfigRowDto {
            name: name.to_owned(),
            path: path.to_owned(),
            category,
            timing,
            source: ItemSourceDto::Project,
            tokens: TokenEstimateDto::Exact { tokens },
        }
    }

    fn unmanaged_row(
        name: &str,
        path: &str,
        category: ConfigCategoryKind,
        timing: LoadTimingKind,
        tokens: usize,
    ) -> EffectiveConfigRowDto {
        EffectiveConfigRowDto {
            name: name.to_owned(),
            path: path.to_owned(),
            category,
            timing,
            source: ItemSourceDto::Unmanaged,
            tokens: TokenEstimateDto::Exact { tokens },
        }
    }

    fn leak_row(name: &str, hint: &str) -> EffectiveConfigRowDto {
        EffectiveConfigRowDto {
            name: name.to_owned(),
            path: "/home/user/.claude/CLAUDE.md".to_owned(),
            category: ConfigCategoryKind::Rules,
            timing: LoadTimingKind::AtStart,
            source: ItemSourceDto::Leak {
                reason: "~/.claude is a parent directory".to_owned(),
                hint: hint.to_owned(),
            },
            tokens: TokenEstimateDto::Exact { tokens: 0 },
        }
    }

    fn result(dir: &str, rows: Vec<EffectiveConfigRowDto>) -> EffectiveComputeResult {
        EffectiveComputeResult {
            dir: dir.to_owned(),
            harness: HarnessKind::Claude,
            machine: "laptop".to_owned(),
            role_id: None,
            role_name: None,
            harness_installed: true,
            directory_issue: None,
            total_at_start_tokens: 0,
            rows,
            warnings: Vec::new(),
        }
    }

    fn suggestion(path: &str, name: &str, origin: DirectoryOrigin) -> SuggestedDirectory {
        SuggestedDirectory {
            path: path.to_owned(),
            name: name.to_owned(),
            origin,
        }
    }

    #[test]
    fn empty_directory_keeps_the_first_open_state_and_recent_suggestions() {
        let mut model = EffectiveModel::new();
        model.set_suggestions(vec![
            suggestion("/home/me/work", "work", DirectoryOrigin::Recent),
            suggestion("/home/me/site", "site", DirectoryOrigin::GitRepo),
        ]);

        assert_eq!(model.state(), EffectiveState::Empty);
        assert!(model.begin_compute().is_none());
        assert_eq!(model.visible_suggestions().len(), 2);
        assert_eq!(
            super::suggestion_origin_label(model.visible_suggestions()[1].origin),
            "repo"
        );
    }

    #[test]
    fn suggestions_filter_by_path_and_name_and_keyboard_navigation_wraps() {
        let mut model = EffectiveModel::new();
        model.set_suggestions(vec![
            suggestion("/home/me/work", "work", DirectoryOrigin::Recent),
            suggestion("/home/me/site", "site", DirectoryOrigin::GitRepo),
            suggestion("/home/me/blog", "blog", DirectoryOrigin::GitRepo),
        ]);

        model.set_dir("work");
        assert_eq!(model.visible_suggestions().len(), 1);

        model.set_dir("home");
        assert_eq!(model.visible_suggestions().len(), 3);
        model.open_suggestions();
        assert_eq!(model.suggestion_index(), None);
        assert!(model.accept_suggestion().is_none());
        model.move_suggestion(1);
        assert_eq!(model.suggestion_index(), Some(0));
        model.move_suggestion(-1);
        assert_eq!(model.suggestion_index(), Some(2));
        model.move_suggestion(1);
        assert_eq!(model.suggestion_index(), Some(0));
    }

    #[test]
    fn accepting_a_suggestion_sets_the_directory_and_closes_the_popover() {
        let mut model = EffectiveModel::new();
        model.set_suggestions(vec![
            suggestion("/home/me/work", "work", DirectoryOrigin::Recent),
            suggestion("/home/me/site", "site", DirectoryOrigin::GitRepo),
        ]);
        model.open_suggestions();
        model.move_suggestion(1);
        model.move_suggestion(1);

        assert_eq!(model.accept_suggestion().as_deref(), Some("/home/me/site"));
        assert_eq!(model.dir(), "/home/me/site");
        assert!(!model.suggestions_open());
    }

    #[test]
    fn compute_params_follow_the_selected_harness_and_role() {
        let mut model = EffectiveModel::new();
        model.set_dir("/home/me/site");
        model.set_harness(HarnessKind::Agy);
        let role = RoleChoice {
            id: "reviewer".to_owned(),
            name: "Reviewer".to_owned(),
        };
        assert!(model.set_role(Some(role)));

        let params = model.begin_compute().expect("params");
        assert_eq!(params.dir, "/home/me/site");
        assert_eq!(params.harness, HarnessKind::Agy);
        assert_eq!(params.role.as_deref(), Some("reviewer"));
        assert!(!params.probe_project_mcp);
    }

    #[test]
    fn rows_are_grouped_by_timing_and_only_at_start_tokens_fill_the_bar() {
        let mut model = EffectiveModel::new();
        model.set_dir("/home/me/site");
        let generation = model.generation();
        let mut computed = result(
            "/home/me/site",
            vec![
                zaino_row(
                    "style",
                    "rules/style.md",
                    ConfigCategoryKind::Rules,
                    LoadTimingKind::AtStart,
                    120,
                    false,
                    false,
                ),
                zaino_row(
                    "tdd",
                    "skills/tdd.md",
                    ConfigCategoryKind::Skills,
                    LoadTimingKind::AtStart,
                    300,
                    false,
                    false,
                ),
                project_row(
                    "project-rule",
                    "/home/me/site/CLAUDE.md",
                    ConfigCategoryKind::Rules,
                    LoadTimingKind::AtStart,
                    40,
                ),
                zaino_row(
                    "deep",
                    "skills/deep.md",
                    ConfigCategoryKind::Skills,
                    LoadTimingKind::OnDemand,
                    900,
                    false,
                    false,
                ),
            ],
        );
        computed.total_at_start_tokens = 460;
        assert!(model.apply_compute(generation, computed));

        assert_eq!(model.at_start_rows().count(), 3);
        assert_eq!(model.on_demand_rows().count(), 1);
        assert_eq!(model.at_start_tokens(), 460);
        let totals = model.category_totals();
        assert_eq!(
            totals[0],
            super::CategoryTotal {
                category: BarCategory::Skills,
                tokens: 300
            }
        );
        assert_eq!(
            totals[2],
            super::CategoryTotal {
                category: BarCategory::Rules,
                tokens: 160
            }
        );
        assert_eq!(totals[1].tokens, 0);
    }

    #[test]
    fn unknown_tokens_show_a_hint_and_count_as_zero() {
        let mut row = zaino_row(
            "github",
            "mcp/github.toml",
            ConfigCategoryKind::Mcp,
            LoadTimingKind::AtStart,
            0,
            false,
            false,
        );
        row.tokens = TokenEstimateDto::Unknown {
            hint: "server did not respond".to_owned(),
        };
        assert_eq!(token_label(&row), "≈?");
        assert_eq!(token_hint(&row), Some("server did not respond"));

        let mut model = EffectiveModel::new();
        model.set_dir("/home/me/site");
        let mut computed = result("/home/me/site", vec![row]);
        computed.total_at_start_tokens = 0;
        assert!(model.apply_compute(model.generation(), computed));
        assert_eq!(model.category_totals()[1].tokens, 0);
    }

    #[test]
    fn overridden_store_rows_expose_the_project_indicator_and_open_in_files() {
        let row = zaino_row(
            "style",
            "rules/style.md",
            ConfigCategoryKind::Rules,
            LoadTimingKind::AtStart,
            20,
            true,
            true,
        );
        assert_eq!(
            source_kind(&row),
            SourceKind::Zaino {
                store_path: "rules/style.md".to_owned(),
                drifted: true,
                overridden: true,
            }
        );
        assert_eq!(
            row_action(&row),
            Some(RowAction::OpenInFiles {
                store_path: "rules/style.md".to_owned(),
            })
        );
    }

    #[test]
    fn project_rows_open_in_editor_and_unmanaged_rows_let_the_daemon_pick_import_paths() {
        let project = project_row(
            "CLAUDE.md",
            "/home/me/site/CLAUDE.md",
            ConfigCategoryKind::Rules,
            LoadTimingKind::AtStart,
            10,
        );
        assert_eq!(
            row_action(&project),
            Some(RowAction::OpenInEditor {
                path: "/home/me/site/CLAUDE.md".to_owned(),
            })
        );

        let skill = unmanaged_row(
            "tdd",
            "/home/me/site/.claude/skills/tdd/SKILL.md",
            ConfigCategoryKind::Skills,
            LoadTimingKind::OnDemand,
            10,
        );
        assert_eq!(
            import_params(&skill),
            Some(zaino_protocol::ConfigImportFileParams {
                source_path: "/home/me/site/.claude/skills/tdd/SKILL.md".to_owned(),
                store_path: None,
                overwrite: false,
                confirmed_paths: Vec::new(),
                confirmed_preview: None,
            })
        );
        assert_eq!(
            row_action(&skill),
            Some(RowAction::Import {
                source_path: "/home/me/site/.claude/skills/tdd/SKILL.md".to_owned(),
            })
        );

        let policy = unmanaged_row(
            "settings",
            "/home/me/site/.claude/settings.json",
            ConfigCategoryKind::Policy,
            LoadTimingKind::AtStart,
            10,
        );
        assert_eq!(
            import_params(&policy).map(|params| params.store_path),
            Some(None)
        );

        let random = unmanaged_row(
            "notes",
            "/home/me/site/notes.txt",
            ConfigCategoryKind::Rules,
            LoadTimingKind::AtStart,
            10,
        );
        assert!(import_params(&random).is_none());
        assert!(row_action(&random).is_none());
    }

    #[test]
    fn leak_rows_have_no_action_and_expose_the_explanation() {
        let row = leak_row("claude-root", "Move the file into the project.");
        assert!(row_action(&row).is_none());
        assert_eq!(
            source_kind(&row),
            SourceKind::Leak {
                reason: "~/.claude is a parent directory".to_owned(),
                hint: "Move the file into the project.".to_owned(),
            }
        );
    }

    #[test]
    fn stale_results_are_dropped_by_the_generation_counter() {
        let mut model = EffectiveModel::new();
        model.set_dir("/home/me/site");
        let first = model.generation();
        model.set_harness(HarnessKind::Agy);
        let second = model.begin_compute().expect("params");

        assert!(!model.apply_compute(first, result("/home/me/site", Vec::new())));
        let mut fresh = result("/home/me/site", Vec::new());
        fresh.harness = HarnessKind::Agy;
        assert!(model.apply_compute(model.generation(), fresh));
        assert_eq!(model.result().map(|r| r.harness), Some(HarnessKind::Agy));
        assert_eq!(second.harness, HarnessKind::Agy);
    }

    #[test]
    fn invalidate_clears_finished_feedback_but_keeps_a_busy_action() {
        let mut model = EffectiveModel::new();
        model.set_dir("/home/me/site");
        model.finish_action("Imported");
        model.set_dir("/home/me/other");
        assert!(model.action().message.is_none());
        assert!(model.action().error.is_none());

        model.begin_action();
        model.set_dir("/home/me/third");
        assert!(model.action().busy);
    }

    #[test]
    fn destination_exists_import_requests_overwrite_and_can_be_cancelled() {
        let mut model = EffectiveModel::new();
        model.set_dir("/home/me/site");
        let generation = model.generation();
        assert!(model.fail_import_confirmation(
            generation,
            "/home/me/site/.claude/settings.json",
            vec![
                "settings.toml".to_owned(),
                "policies/imported.toml".to_owned(),
            ],
            ImportConfirmationKind::DestinationExists,
            "preview-id".to_owned(),
        ));

        let pending = model.pending_import().expect("pending import");
        assert_eq!(pending.generation, generation);
        assert_eq!(pending.source_path, "/home/me/site/.claude/settings.json");
        assert_eq!(pending.store_paths.len(), 2);
        assert_eq!(pending.kind, ImportConfirmationKind::DestinationExists);
        assert!(!model.action().busy);

        let params = model.request_overwrite_import().expect("overwrite params");
        assert_eq!(params.source_path, "/home/me/site/.claude/settings.json");
        assert_eq!(params.store_path, None);
        assert!(params.overwrite);
        assert_eq!(params.confirmed_preview.as_deref(), Some("preview-id"));
        assert_eq!(
            params.confirmed_paths,
            vec![
                "settings.toml".to_owned(),
                "policies/imported.toml".to_owned()
            ]
        );
        assert!(model.pending_import().is_none());
    }

    #[test]
    fn cancelling_an_overwrite_import_clears_the_prompt() {
        let mut model = EffectiveModel::new();
        model.set_dir("/home/me/site");
        let generation = model.generation();
        assert!(model.fail_import_confirmation(
            generation,
            "/home/me/site/.claude/settings.json",
            vec!["settings.toml".to_owned()],
            ImportConfirmationKind::DestinationExists,
            "preview-id".to_owned(),
        ));
        model.cancel_pending_import();
        assert!(model.pending_import().is_none());
        assert!(model.action().error.is_none());
    }

    #[test]
    fn stale_destination_exists_replies_are_dropped() {
        let mut model = EffectiveModel::new();
        model.set_dir("/home/me/site");
        let generation = model.generation();
        model.set_harness(HarnessKind::Agy);

        assert!(!model.fail_import_confirmation(
            generation,
            "/home/me/site/.claude/settings.json",
            vec!["settings.toml".to_owned()],
            ImportConfirmationKind::UnconfirmedChanges,
            "preview-id".to_owned(),
        ));
        assert!(model.pending_import().is_none());
    }

    #[test]
    fn stale_failures_are_dropped_by_the_generation_counter() {
        let mut model = EffectiveModel::new();
        model.set_dir("/home/me/site");
        let first = model.generation();
        model.set_harness(HarnessKind::Agy);

        assert!(!model.fail_compute(first, "old request failed"));
        assert_eq!(model.state(), EffectiveState::Idle);
    }

    #[test]
    fn fresh_failure_sets_the_error_state_for_retry() {
        let mut model = EffectiveModel::new();
        model.set_dir("/home/me/site");
        let generation = model.generation();

        assert!(model.fail_compute(generation, "Daemon offline"));
        assert_eq!(
            model.state(),
            EffectiveState::Error("Daemon offline".to_owned())
        );
    }

    #[test]
    fn begin_compute_keeps_the_old_result_while_reloading() {
        let mut model = EffectiveModel::new();
        model.set_dir("/home/me/site");
        let generation = model.generation();
        assert!(model.apply_compute(generation, result("/home/me/site", Vec::new())));

        assert!(model.begin_compute().is_some());
        assert!(model.result().is_some());
        assert_eq!(model.state(), EffectiveState::Ready);
        assert_eq!(model.generation(), generation.wrapping_add(1));
    }

    #[test]
    fn harness_and_role_changes_clear_the_previous_result() {
        let mut model = EffectiveModel::new();
        model.set_dir("/home/me/site");
        let generation = model.generation();
        assert!(model.apply_compute(generation, result("/home/me/site", Vec::new())));
        assert!(model.result().is_some());

        assert!(model.set_harness(HarnessKind::Agy));
        assert!(model.result().is_none());
        assert_eq!(model.state(), EffectiveState::Idle);

        assert!(model.apply_compute(model.generation(), result("/home/me/site", Vec::new())));
        assert!(model.set_role(Some(RoleChoice {
            id: "reviewer".to_owned(),
            name: "Reviewer".to_owned(),
        })));
        assert!(model.result().is_none());
    }

    #[test]
    fn directory_issue_and_harness_notice_are_exposed() {
        let mut model = EffectiveModel::new();
        model.set_dir("/home/me/missing");
        let generation = model.generation();
        let mut computed = result("/home/me/missing", Vec::new());
        computed.directory_issue = Some("directory does not exist".to_owned());
        computed.harness_installed = false;
        computed.warnings = vec![
            "Claude Code is not installed on this Machine. This is what it would load.".to_owned(),
        ];
        assert!(model.apply_compute(generation, computed));

        assert_eq!(
            model.state(),
            EffectiveState::DirectoryIssue("directory does not exist".to_owned())
        );
        assert_eq!(
            model.notices().collect::<Vec<_>>(),
            vec!["Claude Code is not installed on this Machine. This is what it would load."]
        );
    }

    #[test]
    fn notices_come_from_the_server_result() {
        let mut model = EffectiveModel::new();
        model.set_dir("/home/me/site");
        let generation = model.generation();
        let mut computed = result("/home/me/site", Vec::new());
        computed.warnings = vec![
            "Preview. Today the Machine Role `planner` loads. From Phase 2, Sessions with this Role load this."
                .to_owned(),
        ];
        assert!(model.apply_compute(generation, computed));

        assert!(
            model
                .notices()
                .any(|notice| notice.contains("Machine Role `planner`"))
        );
        assert!(
            !model
                .notices()
                .any(|notice| notice.contains("Today the Default loads")),
            "the Client must not invent a preview notice"
        );
    }

    #[test]
    fn machine_role_is_labelled_from_the_result() {
        let mut model = EffectiveModel::new();
        model.set_dir("/home/me/site");
        assert_eq!(model.role_label(), "Default");
        assert!(model.is_default_active());

        let generation = model.generation();
        let mut computed = result("/home/me/site", Vec::new());
        computed.role_id = Some("planner".to_owned());
        computed.role_name = Some("Planner".to_owned());
        assert!(model.apply_compute(generation, computed));

        assert!(!model.explicit_default());
        assert_eq!(model.role_label(), "Machine Role: planner");
        assert!(!model.is_default_active());
    }

    #[test]
    fn previewing_default_under_a_machine_role_sends_the_explicit_default() {
        let mut model = EffectiveModel::new();
        model.set_dir("/home/me/site");
        let generation = model.generation();
        let mut computed = result("/home/me/site", Vec::new());
        computed.role_id = Some("planner".to_owned());
        computed.role_name = Some("Planner".to_owned());
        assert!(model.apply_compute(generation, computed));
        assert_eq!(model.role_label(), "Machine Role: planner");

        assert!(model.set_role(None));
        assert!(model.explicit_default());
        assert_eq!(model.role_label(), "Default");
        let params = model.begin_compute().expect("params");
        assert_eq!(params.role.as_deref(), Some("Default"));
    }

    #[test]
    fn the_machine_role_row_is_active_without_an_explicit_selection() {
        let mut model = EffectiveModel::new();
        model.set_dir("/home/me/site");
        let planner = RoleChoice {
            id: "planner".to_owned(),
            name: "Planner".to_owned(),
        };
        let reviewer = RoleChoice {
            id: "reviewer".to_owned(),
            name: "Reviewer".to_owned(),
        };

        let generation = model.generation();
        let mut computed = result("/home/me/site", Vec::new());
        computed.role_id = Some("planner".to_owned());
        computed.role_name = Some("Planner".to_owned());
        assert!(model.apply_compute(generation, computed));

        assert!(model.is_role_active(&planner));
        assert!(!model.is_role_active(&reviewer));

        assert!(model.set_role(Some(reviewer.clone())));
        assert!(!model.is_role_active(&planner));
        assert!(model.is_role_active(&reviewer));
    }

    #[test]
    fn roles_from_config_list_drop_a_selection_that_disappeared() {
        let mut model = EffectiveModel::new();
        model.set_role(Some(RoleChoice {
            id: "reviewer".to_owned(),
            name: "Reviewer".to_owned(),
        }));
        model.set_roles_from_config_list(&ConfigListResult {
            entries: vec![
                StoreEntrySummary {
                    path: "roles/reviewer.toml".to_owned(),
                    category: ConfigCategoryKind::Roles,
                    name: "Reviewer".to_owned(),
                    approx_tokens: None,
                    drifted: false,
                    native_path: None,
                    one_to_one: false,
                    adopt_into_source: false,
                },
                StoreEntrySummary {
                    path: "roles/planner.toml".to_owned(),
                    category: ConfigCategoryKind::Roles,
                    name: "Planner".to_owned(),
                    approx_tokens: None,
                    drifted: false,
                    native_path: None,
                    one_to_one: false,
                    adopt_into_source: false,
                },
            ],
        });
        assert_eq!(model.roles().len(), 2);
        assert_eq!(model.role().map(|role| role.id.as_str()), Some("reviewer"));

        model.set_roles_from_config_list(&ConfigListResult {
            entries: vec![StoreEntrySummary {
                path: "roles/planner.toml".to_owned(),
                category: ConfigCategoryKind::Roles,
                name: "Planner".to_owned(),
                approx_tokens: None,
                drifted: false,
                native_path: None,
                one_to_one: false,
                adopt_into_source: false,
            }],
        });
        assert!(model.role().is_none());
    }

    #[tokio::test]
    async fn model_applies_effective_compute_from_the_mock_daemon() {
        let mock = MockDaemonClient::new();
        let mut computed = result(
            "/home/me/site",
            vec![zaino_row(
                "style",
                "rules/style.md",
                ConfigCategoryKind::Rules,
                LoadTimingKind::AtStart,
                120,
                false,
                false,
            )],
        );
        computed.total_at_start_tokens = 120;
        mock.set_effective_result(computed);

        let mut model = EffectiveModel::new();
        model.set_dir("/home/me/site");
        let params = model.begin_compute().expect("params");
        let generation = model.generation();
        let computed = mock.effective_compute(params).await.expect("result");
        assert!(model.apply_compute(generation, computed));

        assert_eq!(model.state(), EffectiveState::Ready);
        assert_eq!(model.at_start_tokens(), 120);
        assert_eq!(model.at_start_rows().count(), 1);
        assert_eq!(mock.effective_calls().len(), 1);
        assert_eq!(mock.effective_calls()[0].dir, "/home/me/site");
    }

    #[tokio::test]
    async fn suggestions_load_from_the_mock_daemon() {
        let mock = MockDaemonClient::new();
        mock.set_suggestions(DirectoriesSuggestResult {
            directories: vec![
                suggestion("/home/me/work", "work", DirectoryOrigin::Recent),
                suggestion("/home/me/site", "site", DirectoryOrigin::GitRepo),
            ],
        });

        let mut model = EffectiveModel::new();
        let result = mock
            .directories_suggest(zaino_protocol::DirectoriesSuggestParams::default())
            .await
            .expect("suggestions");
        model.set_suggestions(result.directories);

        assert_eq!(mock.suggest_count(), 1);
        assert_eq!(model.visible_suggestions().len(), 2);
        assert_eq!(
            model.visible_suggestions()[0].origin,
            DirectoryOrigin::Recent
        );
    }

    #[tokio::test]
    async fn import_action_sends_config_import_file_to_the_mock_daemon() {
        let mock = MockDaemonClient::new();
        mock.set_import_result(zaino_protocol::ConfigImportFileResult {
            store_path: "rules/notes.md".to_owned(),
            bytes_written: 12,
            skipped_secret_count: 0,
        });
        let row = unmanaged_row(
            "notes",
            "/home/me/site/.claude/rules/notes.md",
            ConfigCategoryKind::Rules,
            LoadTimingKind::AtStart,
            20,
        );
        let params = import_params(&row).expect("import params");
        let result = mock
            .config_import_file(params)
            .await
            .expect("import result");

        assert_eq!(result.store_path, "rules/notes.md");
        assert_eq!(mock.import_calls().len(), 1);
        assert_eq!(
            mock.import_calls()[0].source_path,
            "/home/me/site/.claude/rules/notes.md"
        );
        assert_eq!(mock.import_calls()[0].store_path, None);
    }
}
