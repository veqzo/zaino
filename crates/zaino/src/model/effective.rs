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
    /// Home Harness configuration discovered as a parent directory.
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
    /// Creates an empty model with the default Harness and `Default` Role.
    #[must_use]
    pub fn new() -> Self {
        Self {
            dir: String::new(),
            harness: HarnessKind::DEFAULT,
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
        category_totals(self.at_start_rows())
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

/// Visual pill for a row's provenance (`DESIGN.md` §14.2).
/// Visual pill for a row's provenance (`DESIGN.md` §14.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourcePill {
    /// Pill text.
    pub label: &'static str,
    /// Pill text colour.
    pub foreground: ColorToken,
    /// Pill background colour.
    pub background: ColorToken,
}

/// Returns the source pill shown on a row.
#[must_use]
pub fn source_pill(source: &SourceKind) -> SourcePill {
    let (label, foreground, background) = match source {
        SourceKind::Zaino {
            overridden: true, ..
        } => ("Zaino · overridden", colors::TEXT_2, colors::BG_HOVER),
        SourceKind::Zaino {
            overridden: false, ..
        } => ("Zaino", colors::TEXT_2, colors::BG_HOVER),
        SourceKind::Project => ("Project", colors::INFO, colors::PILL_PROJECT_BG),
        SourceKind::Unmanaged => ("Unmanaged", colors::WARNING, colors::PILL_UNMANAGED_BG),
        SourceKind::Leak { .. } => ("Leak", colors::DANGER, colors::PILL_LEAK_BG),
    };
    SourcePill {
        label,
        foreground,
        background,
    }
}

/// Colour of the explanation line shown under a leak row.
#[must_use]
pub const fn source_note_color(source: &SourceKind) -> Option<ColorToken> {
    match source {
        SourceKind::Leak { .. } => Some(colors::TEXT_MUTED),
        SourceKind::Zaino { .. } | SourceKind::Project | SourceKind::Unmanaged => None,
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
        TokenEstimateDto::Exact { tokens } => {
            format!("≈{}", crate::model::format_tokens(*tokens))
        }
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

pub(crate) fn category_totals<'a>(
    rows: impl Iterator<Item = &'a EffectiveConfigRowDto>,
) -> [CategoryTotal; BAR_SEGMENTS] {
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
    for row in rows {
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
#[path = "../../tests/unit/effective.rs"]
mod tests;
