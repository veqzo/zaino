//! Pure Agent config Files mode view model (`DESIGN.md` §4.8, §12, §7).

pub(crate) mod cache;
pub(crate) mod frontmatter;
pub(crate) mod markdown;

pub use cache::ParsedFile;
pub use frontmatter::{FrontmatterError, FrontmatterRow, FrontmatterView};
pub use markdown::{InlineSpan, ListMarker, MarkdownBlock, MarkdownDoc};

use std::sync::Arc;

use zaino_protocol::{
    ConfigAdoptParams, ConfigCategoryKind, ConfigListResult, ConfigRegenerateParams,
    StoreEntrySummary,
};

use cache::ParseCache;

/// One row in the Files mode file list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRow {
    /// Store-relative POSIX path.
    pub path: String,
    /// Display name or stem.
    pub name: String,
    /// Store category.
    pub category: ConfigCategoryKind,
    /// `≈` token estimate when the entry is text-backed.
    pub approx_tokens: Option<usize>,
    /// Whether the generated native target has Drift.
    pub drifted: bool,
    /// Absolute native target path while the entry has Drift.
    pub native_path: Option<String>,
    /// Whether the native target maps 1:1 to this Store file and can be adopted.
    pub one_to_one: bool,
    /// Whether this Drift can be adopted into the recorded Store source.
    pub adopt_into_source: bool,
}

impl FileRow {
    /// Formats the `≈` token count for the list row, if known.
    #[must_use]
    pub fn token_label(&self) -> Option<String> {
        self.approx_tokens.map(|tokens| format!("≈{tokens}"))
    }
}

/// Detail payload shown for the selected Store file.
#[derive(Debug, Clone)]
pub struct FileDetail {
    /// Selected row metadata.
    pub row: FileRow,
    /// Parsed frontmatter and Markdown.
    pub parsed: Arc<ParsedFile>,
}

/// Load state for the file list or the detail pane.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum LoadStatus {
    /// Nothing requested yet.
    #[default]
    Idle,
    /// Request in flight.
    Loading,
    /// Request failed with a user-facing reason.
    Error(String),
}

/// Drift action in progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilesAction {
    /// Overwrite the drifted native file from the Store.
    Regenerate,
    /// Adopt the native file into the Store.
    Adopt,
}

/// Result message shown after a drift action.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ActionState {
    /// Action currently running.
    pub running: Option<FilesAction>,
    /// Success message.
    pub message: Option<String>,
    /// Failure message.
    pub error: Option<String>,
}

/// Pure Files mode model: file rows, selection, parsed detail, and drift actions.
#[derive(Debug, Default)]
pub struct FilesModel {
    entries: Vec<FileRow>,
    selected: Option<String>,
    detail: Option<Arc<ParsedFile>>,
    list_status: LoadStatus,
    detail_status: LoadStatus,
    action: ActionState,
    cache: ParseCache,
}

impl FilesModel {
    /// Creates an empty model.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the file list from a `config.list` result, keeping a still-valid selection.
    pub fn set_entries(&mut self, result: ConfigListResult) {
        let selected = self.selected.clone();
        self.entries = result.entries.into_iter().map(FileRow::from).collect();
        self.entries
            .sort_by(|left, right| left.path.cmp(&right.path));
        self.entries.dedup_by(|left, right| left.path == right.path);
        self.selected =
            selected.filter(|path| self.entries.iter().any(|entry| &entry.path == path));
        if self.selected.is_none() {
            self.detail = None;
        }
    }

    /// Replaces the list and selects the first row when nothing valid is selected.
    ///
    /// Returns the path that the detail pane should load, if any.
    pub fn set_entries_and_pick(&mut self, result: ConfigListResult) -> Option<String> {
        self.set_entries_preferring(result, None)
    }

    /// Replaces the list and selects `preferred` before falling back to the first row.
    ///
    /// Returns the path that the detail pane should load, if any.
    pub fn set_entries_preferring(
        &mut self,
        result: ConfigListResult,
        preferred: Option<&str>,
    ) -> Option<String> {
        self.set_entries(result);
        if let Some(path) = preferred.filter(|path| self.select(path)) {
            return Some(path.to_owned());
        }
        if self.selected.is_none() {
            let first = self.entries.first()?.path.clone();
            if !self.select(&first) {
                return None;
            }
        }
        self.selected.clone()
    }

    /// All file rows sorted by Store path.
    #[must_use]
    pub fn entries(&self) -> &[FileRow] {
        &self.entries
    }

    /// Currently selected Store path.
    #[must_use]
    pub fn selected_path(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// Currently selected row, if the selection still exists.
    #[must_use]
    pub fn selected_row(&self) -> Option<&FileRow> {
        let selected = self.selected.as_deref()?;
        self.entries.iter().find(|entry| entry.path == selected)
    }

    /// Selects a Store path. Returns `false` when the path is not in the list.
    pub fn select(&mut self, path: &str) -> bool {
        if !self.entries.iter().any(|entry| entry.path == path) {
            return false;
        }
        let changed = self.selected.as_deref() != Some(path);
        self.selected = Some(path.to_owned());
        if changed {
            self.detail = None;
            self.detail_status = LoadStatus::Loading;
            self.action = ActionState::default();
        }
        true
    }

    /// Parses and caches detail content, returning the parsed file to render.
    pub fn apply_content(&mut self, content: &str) -> Arc<ParsedFile> {
        let parsed = self.cache.get_or_parse(content);
        self.detail = Some(Arc::clone(&parsed));
        self.detail_status = LoadStatus::Idle;
        parsed
    }

    /// Returns a parsed file already stored under `hash`, so callers can skip parsing.
    #[must_use]
    pub fn cached(&self, hash: &str) -> Option<Arc<ParsedFile>> {
        self.cache.get(hash)
    }

    /// Stores an off-thread parse under `hash` and shows it in the detail pane.
    pub fn apply_parsed(&mut self, hash: String, parsed: Arc<ParsedFile>) -> Arc<ParsedFile> {
        let parsed = self.cache.insert(hash, parsed);
        self.detail = Some(Arc::clone(&parsed));
        self.detail_status = LoadStatus::Idle;
        parsed
    }

    /// Detail parsed from the last [`Self::apply_content`] call.
    #[must_use]
    pub fn detail(&self) -> Option<FileDetail> {
        Some(FileDetail {
            row: self.selected_row()?.clone(),
            parsed: Arc::clone(self.detail.as_ref()?),
        })
    }

    /// Sets the file list load state.
    pub fn set_list_status(&mut self, status: LoadStatus) {
        self.list_status = status;
    }

    /// Sets the detail load state.
    pub fn set_detail_status(&mut self, status: LoadStatus) {
        self.detail_status = status;
    }

    /// File list load state.
    #[must_use]
    pub const fn list_status(&self) -> &LoadStatus {
        &self.list_status
    }

    /// Detail load state.
    #[must_use]
    pub const fn detail_status(&self) -> &LoadStatus {
        &self.detail_status
    }

    /// Error message when the file list failed to load.
    #[must_use]
    pub fn list_status_error(&self) -> Option<&str> {
        match &self.list_status {
            LoadStatus::Error(reason) => Some(reason),
            LoadStatus::Idle | LoadStatus::Loading => None,
        }
    }

    /// Error message when the detail pane failed to load.
    #[must_use]
    pub fn detail_status_error(&self) -> Option<&str> {
        match &self.detail_status {
            LoadStatus::Error(reason) => Some(reason),
            LoadStatus::Idle | LoadStatus::Loading => None,
        }
    }

    /// Number of drifted entries shown in the sidebar hint slot.
    #[must_use]
    pub fn drift_count(&self) -> usize {
        self.entries.iter().filter(|entry| entry.drifted).count()
    }

    /// Current drift action state.
    #[must_use]
    pub const fn action(&self) -> &ActionState {
        &self.action
    }

    /// Marks an action as running.
    pub fn begin_action(&mut self, action: FilesAction) {
        self.action = ActionState {
            running: Some(action),
            message: None,
            error: None,
        };
    }

    /// Records a successful action message.
    pub fn finish_action(&mut self, message: impl Into<String>) {
        self.action = ActionState {
            running: None,
            message: Some(message.into()),
            error: None,
        };
    }

    /// Records a failure message without clearing an in-flight action.
    pub fn set_error(&mut self, error: impl Into<String>) {
        self.action.error = Some(error.into());
        self.action.message = None;
    }

    /// Records a success message without clearing an in-flight action.
    pub fn set_message(&mut self, message: impl Into<String>) {
        self.action.message = Some(message.into());
        self.action.error = None;
    }

    /// Records an action failure.
    pub fn fail_action(&mut self, error: impl Into<String>) {
        self.action = ActionState {
            running: None,
            message: None,
            error: Some(error.into()),
        };
    }

    /// Returns `config.regenerate` parameters that overwrite the selected drifted native file.
    #[must_use]
    pub fn regenerate_params(&self) -> Option<ConfigRegenerateParams> {
        let row = self.selected_row()?;
        if !row.drifted {
            return None;
        }
        Some(ConfigRegenerateParams {
            overwrite: row.native_path.iter().cloned().collect(),
        })
    }

    /// Returns `config.adopt` parameters that pull the selected native file into the Store.
    #[must_use]
    pub fn adopt_params(&self) -> Option<ConfigAdoptParams> {
        self.adopt_params_for(false)
    }

    /// Returns parameters for writing back into the selected file's recorded Store source.
    #[must_use]
    pub fn adopt_into_source_params(&self) -> Option<ConfigAdoptParams> {
        self.adopt_params_for(true)
    }

    fn adopt_params_for(&self, into_source: bool) -> Option<ConfigAdoptParams> {
        let row = self.selected_row()?;
        let source_path = row.native_path.clone()?;
        let available = if into_source {
            row.adopt_into_source
        } else {
            row.one_to_one
        };
        if !row.drifted || !available {
            return None;
        }
        Some(ConfigAdoptParams {
            source_path,
            store_path: row.path.clone(),
        })
    }

    /// Short reason shown when Adopt is disabled for a drifted row.
    #[must_use]
    pub fn adopt_blocked_reason(&self) -> Option<&'static str> {
        let row = self.selected_row()?;
        (row.drifted && !row.one_to_one).then_some("Adopt is only available for 1:1 Store files.")
    }

    /// Returns the selected path that must reload after a `config.changed` notification.
    ///
    /// An empty path list means a full refresh, so the selected file reloads too. Native-only
    /// paths do not match the Store path and leave the current detail alone until a list refresh
    /// marks it clean.
    #[must_use]
    pub fn on_config_changed(&self, changed_paths: &[String]) -> Option<String> {
        let selected = self.selected.as_deref()?;
        if changed_paths.is_empty() || changed_paths.iter().any(|path| path == selected) {
            Some(selected.to_owned())
        } else {
            None
        }
    }
}

impl From<StoreEntrySummary> for FileRow {
    fn from(entry: StoreEntrySummary) -> Self {
        Self {
            path: entry.path,
            name: entry.name,
            category: entry.category,
            approx_tokens: entry.approx_tokens,
            drifted: entry.drifted,
            native_path: entry.native_path,
            one_to_one: entry.one_to_one,
            adopt_into_source: entry.adopt_into_source,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use zaino_protocol::{
        ConfigAdoptParams, ConfigCategoryKind, ConfigListResult, ConfigRegenerateParams,
        StoreEntrySummary,
    };

    use super::{FilesAction, FilesModel, LoadStatus};

    fn entry(
        path: &str,
        category: ConfigCategoryKind,
        tokens: Option<usize>,
        drifted: bool,
    ) -> StoreEntrySummary {
        StoreEntrySummary {
            path: path.to_owned(),
            category,
            name: path.rsplit('/').next().unwrap_or(path).to_owned(),
            approx_tokens: tokens,
            drifted,
            native_path: drifted.then(|| format!("/home/user/.claude/{path}")),
            one_to_one: drifted,
            adopt_into_source: drifted,
        }
    }

    fn list(entries: Vec<StoreEntrySummary>) -> ConfigListResult {
        ConfigListResult { entries }
    }

    #[test]
    fn file_list_sorts_rows_and_exposes_drift_and_token_labels() {
        let mut model = FilesModel::new();
        model.set_entries(list(vec![
            entry("skills/tdd.md", ConfigCategoryKind::Skills, Some(120), true),
            entry("rules/style.md", ConfigCategoryKind::Rules, Some(42), false),
        ]));

        let paths: Vec<_> = model
            .entries()
            .iter()
            .map(|row| row.path.as_str())
            .collect();
        assert_eq!(paths, ["rules/style.md", "skills/tdd.md"]);
        assert_eq!(model.drift_count(), 1);
        assert_eq!(model.entries()[0].token_label().as_deref(), Some("≈42"));
        assert!(model.entries()[1].drifted);
        assert_eq!(
            model.entries()[1].native_path.as_deref(),
            Some("/home/user/.claude/skills/tdd.md")
        );
    }

    #[test]
    fn refresh_keeps_a_valid_selection_and_drops_a_missing_one() {
        let mut model = FilesModel::new();
        model.set_entries_and_pick(list(vec![
            entry("rules/a.md", ConfigCategoryKind::Rules, None, false),
            entry("rules/b.md", ConfigCategoryKind::Rules, None, false),
        ]));
        assert_eq!(model.selected_path(), Some("rules/a.md"));
        assert!(model.select("rules/b.md"));

        model.set_entries_and_pick(list(vec![
            entry("rules/b.md", ConfigCategoryKind::Rules, None, false),
            entry("rules/c.md", ConfigCategoryKind::Rules, None, false),
        ]));
        assert_eq!(model.selected_path(), Some("rules/b.md"));

        model.set_entries_and_pick(list(vec![entry(
            "rules/c.md",
            ConfigCategoryKind::Rules,
            None,
            false,
        )]));
        assert_eq!(model.selected_path(), Some("rules/c.md"));
        assert!(!model.select("rules/missing.md"));
    }

    #[test]
    fn drift_actions_build_rpc_params_only_for_drifted_rows() {
        let mut model = FilesModel::new();
        model.set_entries_and_pick(list(vec![
            entry("rules/clean.md", ConfigCategoryKind::Rules, None, false),
            entry("rules/drifted.md", ConfigCategoryKind::Rules, None, true),
        ]));
        assert!(model.regenerate_params().is_none());
        assert!(model.adopt_params().is_none());

        assert!(model.select("rules/drifted.md"));
        assert_eq!(
            model.regenerate_params(),
            Some(ConfigRegenerateParams {
                overwrite: vec!["/home/user/.claude/rules/drifted.md".to_owned()],
            })
        );
        assert_eq!(
            model.adopt_params(),
            Some(ConfigAdoptParams {
                source_path: "/home/user/.claude/rules/drifted.md".to_owned(),
                store_path: "rules/drifted.md".to_owned(),
            })
        );
    }

    #[test]
    fn adopt_is_disabled_for_non_one_to_one_drift() {
        let mut model = FilesModel::new();
        let mut partial = entry("mcp/github.toml", ConfigCategoryKind::Mcp, None, true);
        partial.native_path = Some("/home/user/.claude.json".to_owned());
        partial.one_to_one = false;
        partial.adopt_into_source = false;
        model.set_entries_and_pick(list(vec![partial]));

        assert_eq!(
            model.regenerate_params(),
            Some(ConfigRegenerateParams {
                overwrite: vec!["/home/user/.claude.json".to_owned()],
            })
        );
        assert!(model.adopt_params().is_none());
        assert!(model.adopt_into_source_params().is_none());
        assert_eq!(
            model.adopt_blocked_reason(),
            Some("Adopt is only available for 1:1 Store files.")
        );
    }

    #[test]
    fn reselecting_the_same_path_keeps_the_busy_and_message_lifecycle() {
        let mut model = FilesModel::new();
        model.set_entries_and_pick(list(vec![
            entry("rules/a.md", ConfigCategoryKind::Rules, None, true),
            entry("rules/b.md", ConfigCategoryKind::Rules, None, true),
        ]));
        model.begin_action(FilesAction::Regenerate);
        assert!(model.select("rules/a.md"));
        assert_eq!(model.action().running, Some(FilesAction::Regenerate));

        model.finish_action("Regenerated 1 file");
        assert!(model.select("rules/a.md"));
        assert_eq!(
            model.action().message.as_deref(),
            Some("Regenerated 1 file")
        );

        assert!(model.select("rules/b.md"));
        assert!(model.action().running.is_none());
        assert!(model.action().message.is_none());
    }

    #[test]
    fn cached_parse_is_reused_without_parsing_again() {
        let mut model = FilesModel::new();
        model.set_entries_and_pick(list(vec![entry(
            "rules/style.md",
            ConfigCategoryKind::Rules,
            None,
            false,
        )]));
        let content = "---\nname: style\n---\n# Style\n";
        let first = model.apply_content(content);
        let hash = super::cache::content_hash(content);
        let second = model.cached(&hash).expect("cached parse");

        assert!(Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn editor_notice_does_not_clear_an_in_flight_action() {
        let mut model = FilesModel::new();
        model.set_entries_and_pick(list(vec![entry(
            "rules/style.md",
            ConfigCategoryKind::Rules,
            None,
            false,
        )]));
        model.begin_action(FilesAction::Adopt);
        model.set_message("Opened in external editor");
        assert_eq!(model.action().running, Some(FilesAction::Adopt));
        assert_eq!(
            model.action().message.as_deref(),
            Some("Opened in external editor")
        );

        model.set_error("editor failed");
        assert_eq!(model.action().running, Some(FilesAction::Adopt));
        assert_eq!(model.action().error.as_deref(), Some("editor failed"));
    }

    #[test]
    fn config_changed_reloads_the_selected_store_path() {
        let mut model = FilesModel::new();
        model.set_entries_and_pick(list(vec![entry(
            "rules/style.md",
            ConfigCategoryKind::Rules,
            None,
            false,
        )]));

        assert_eq!(
            model.on_config_changed(&["rules/style.md".to_owned()]),
            Some("rules/style.md".to_owned())
        );
        assert_eq!(
            model.on_config_changed(&[]),
            Some("rules/style.md".to_owned())
        );
        assert_eq!(
            model.on_config_changed(&["rules/other.md".to_owned()]),
            None
        );
    }

    #[test]
    fn apply_content_sets_detail_and_action_state_transitions() {
        let mut model = FilesModel::new();
        model.set_entries_and_pick(list(vec![entry(
            "rules/style.md",
            ConfigCategoryKind::Rules,
            None,
            false,
        )]));
        model.apply_content("---\nname: style\n---\n# Style\n");

        let detail = model.detail().expect("detail expected");
        assert_eq!(detail.row.path, "rules/style.md");
        assert_eq!(detail.parsed.frontmatter.rows[0].key, "name");
        assert_eq!(model.detail_status(), &LoadStatus::Idle);

        model.begin_action(FilesAction::Regenerate);
        assert_eq!(model.action().running, Some(FilesAction::Regenerate));
        model.finish_action("Regenerated 1 file");
        assert_eq!(
            model.action().message.as_deref(),
            Some("Regenerated 1 file")
        );
        model.fail_action("boom");
        assert_eq!(model.action().error.as_deref(), Some("boom"));
    }
}
