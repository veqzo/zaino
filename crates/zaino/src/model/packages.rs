//! Pure Skill packages view model (`DESIGN.md` §15.2).
//!
//! The view model owns package cards, update checks, the Add package dialog, and conflict
//! state. It talks only to [`DaemonClient`], so every state is reproducible headless against
//! the mock `DaemonClient`.

use std::collections::HashMap;

use zaino_protocol::{
    ConfigCategoryKind, ConfigListParams, DiscoveredSkillDto, PACKAGE_UPDATE_MERGE_CONFLICT_KIND,
    PackageListItemDto, PackageUpdateConflictData, PackagesAddParams, PackagesAddResult,
    PackagesDiscoverParams, PackagesDiscoverResult, PackagesRemoveParams, PackagesRemoveResult,
    PackagesUpdateParams, PackagesUpdateResult, StoreEntrySummary, UpstreamStatusDto,
};

use crate::daemon_client::{DaemonClient, DaemonClientError, DaemonNotification};
use crate::model::ShellState;

/// Local patch summary shown in a skill row's `patched` pill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkillPatchSummary {
    /// Lines added locally.
    pub added: usize,
    /// Lines removed locally.
    pub removed: usize,
}

/// One skill row inside a package card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageSkillRow {
    /// Skill name.
    pub name: String,
    /// Store-relative path to the vendored `SKILL.md`.
    pub store_path: String,
    /// Approximate `≈` token count from `config.list`.
    pub approx_tokens: Option<usize>,
    /// Local patch summary, if the vendored skill differs from upstream.
    pub patch: Option<SkillPatchSummary>,
}

/// Upstream update state for a package card.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdateState {
    /// No check has run in this view yet.
    #[default]
    NotChecked,
    /// A `packages.check_updates` call is in flight.
    Checking,
    /// The pinned commit matches upstream.
    UpToDate,
    /// A newer upstream commit is available.
    UpdateAvailable {
        /// Upstream commit SHA.
        commit: String,
    },
    /// The package is pinned to a commit SHA, so there is no ref to compare.
    Pinned,
    /// Checking upstream failed.
    CheckFailed {
        /// Failure reason.
        reason: String,
    },
}

impl UpdateState {
    fn from_upstream(status: &UpstreamStatusDto) -> Self {
        match status {
            UpstreamStatusDto::UpToDate => Self::UpToDate,
            UpstreamStatusDto::UpdateAvailable { commit } => Self::UpdateAvailable {
                commit: commit.clone(),
            },
            UpstreamStatusDto::PinnedToCommit => Self::Pinned,
            UpstreamStatusDto::CheckFailed { reason } => Self::CheckFailed {
                reason: reason.clone(),
            },
        }
    }
}

/// Busy operation running against one package card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PackageBusy {
    /// No package operation is running.
    #[default]
    Idle,
    /// `packages.update` is in flight.
    Updating,
    /// `packages.remove` is in flight.
    Removing,
}

/// Inline conflict state rendered at the bottom of a package card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictState {
    /// Conflicting Store-relative paths.
    pub files: Vec<String>,
    /// Whether the user already asked the Daemon to write conflict markers.
    pub markers_written: bool,
}

/// One installed Skill package card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageCard {
    /// Package identifier.
    pub name: String,
    /// Raw repository URL or path.
    pub repo: String,
    /// `owner/name` display form of [`Self::repo`].
    pub repo_display: String,
    /// Pinned commit SHA.
    pub commit: String,
    /// Short commit pin shown in the card head.
    pub short_commit: String,
    /// Detected license label, if any.
    pub license: Option<String>,
    /// Skill rows.
    pub skills: Vec<PackageSkillRow>,
    /// Upstream update state.
    pub update: UpdateState,
    /// Inline conflict state, if the last update stopped on conflicts.
    pub conflict: Option<ConflictState>,
    /// Package-local busy operation.
    pub busy: PackageBusy,
}

impl PackageCard {
    fn from_dto(item: &PackageListItemDto, entries: &[StoreEntrySummary]) -> Self {
        let skills = item
            .skills
            .iter()
            .map(|name| {
                let entry = entries.iter().find(|entry| {
                    entry.category == ConfigCategoryKind::Skills && entry.name == *name
                });
                let patch = item
                    .patches
                    .iter()
                    .find(|patch| patch.skill == *name)
                    .filter(|patch| {
                        patch.patch_path.is_some() || patch.added > 0 || patch.removed > 0
                    })
                    .map(|patch| SkillPatchSummary {
                        added: patch.added,
                        removed: patch.removed,
                    });
                PackageSkillRow {
                    name: name.clone(),
                    store_path: entry.map_or_else(
                        || format!("skills/{name}/SKILL.md"),
                        |entry| entry.path.clone(),
                    ),
                    approx_tokens: entry.and_then(|entry| entry.approx_tokens),
                    patch,
                }
            })
            .collect();

        Self {
            name: item.name.clone(),
            repo: item.repo.clone(),
            repo_display: display_repo(&item.repo),
            commit: item.commit.clone(),
            short_commit: short_commit(&item.commit),
            license: item.license.clone(),
            skills,
            update: UpdateState::from_upstream(&item.upstream),
            conflict: None,
            busy: PackageBusy::Idle,
        }
    }
}

/// One discovered skill choice in the Add package dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddSkillChoice {
    /// Skill name.
    pub name: String,
    /// Repository-relative skill directory.
    pub rel_path: String,
    /// Detected license label, if any.
    pub license: Option<String>,
    /// Whether the checkbox is selected.
    pub selected: bool,
}

/// Progress of the Add package dialog.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AddDialogPhase {
    /// Repository and ref fields are editable.
    #[default]
    Editing,
    /// `packages.discover` is in flight.
    Discovering,
    /// Skills were discovered and can be selected.
    Discovered {
        /// Resolved commit SHA.
        commit: String,
        /// Discovered skill choices.
        skills: Vec<AddSkillChoice>,
    },
}

/// Add package dialog state (`DESIGN.md` §15.2).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AddPackageDialog {
    /// Repository URL or local path.
    pub repo: String,
    /// Optional ref; empty means the default branch.
    pub git_ref: String,
    /// Current dialog phase.
    pub phase: AddDialogPhase,
    /// Single-line error shown under the fields.
    pub error: Option<String>,
}

/// Transient page toast for editor results and other package actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageToast {
    /// Monotonic toast identifier.
    pub id: u64,
    /// Text to show.
    pub text: String,
    /// Whether the toast reports an error.
    pub is_error: bool,
}

/// Result of loading `packages.list` plus Store skill token counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackagesLoaded {
    /// Built package cards.
    pub packages: Vec<PackageCard>,
    /// Number of cards with an available update.
    pub update_count: usize,
}

/// Result of `packages.check_updates`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateChecks {
    /// Per-package update state.
    pub states: Vec<(String, UpdateState)>,
}

/// Request returned when a discovery starts, so stale results can be dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoverRequest {
    /// Discovery generation.
    pub generation: u64,
    /// Requested repository.
    pub repo: String,
    /// Requested ref, if any.
    pub git_ref: Option<String>,
}

/// Pure Skill packages page state.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SkillPackagesViewModel {
    /// Installed package cards.
    pub packages: Vec<PackageCard>,
    /// Error from the last `packages.list` call.
    pub load_error: Option<String>,
    /// Add package dialog, when open.
    pub add_dialog: Option<AddPackageDialog>,
    /// Number of packages with an available update, mirrored to the sidebar hint.
    pub update_count: usize,
    /// Error from the last package action that did not fit in a card.
    pub action_error: Option<String>,
    /// Whether a `packages.check_updates` call is in flight.
    pub checking: bool,
    /// Whether a `packages.add` call is in flight.
    pub installing: bool,
    /// Whether an external-editor launch is in flight.
    pub editor_launching: bool,
    /// Current page toast.
    pub toast: Option<PackageToast>,
    load_generation: u64,
    pending_load: Option<u64>,
    discover_generation: u64,
    toast_seq: u64,
}

impl SkillPackagesViewModel {
    /// Creates an empty view model.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` when no cards are loaded and no load error is shown.
    pub fn is_empty(&self) -> bool {
        self.packages.is_empty() && self.load_error.is_none()
    }

    /// Returns the card for `name`, if present.
    pub fn package(&self, name: &str) -> Option<&PackageCard> {
        self.packages.iter().find(|card| card.name == name)
    }

    /// Returns `true` while any package operation, check, discovery, or install is running.
    pub fn is_busy(&self) -> bool {
        self.checking
            || self.installing
            || self
                .add_dialog
                .as_ref()
                .is_some_and(|dialog| matches!(dialog.phase, AddDialogPhase::Discovering))
            || self
                .packages
                .iter()
                .any(|card| card.busy != PackageBusy::Idle)
    }

    /// Fetches `packages.list` and Store skill token counts without touching live state.
    pub async fn fetch_packages(
        client: &dyn DaemonClient,
    ) -> Result<PackagesLoaded, DaemonClientError> {
        let packages = client.packages_list().await?.packages;
        let entries = match client
            .config_list(ConfigListParams {
                category: Some(ConfigCategoryKind::Skills),
            })
            .await
        {
            Ok(result) => result.entries,
            Err(err) => {
                tracing::warn!(error = %err, "failed to load Store skills for token counts");
                Vec::new()
            }
        };
        let cards: Vec<PackageCard> = packages
            .iter()
            .map(|item| PackageCard::from_dto(item, &entries))
            .collect();
        let update_count = cards
            .iter()
            .filter(|card| matches!(card.update, UpdateState::UpdateAvailable { .. }))
            .count();
        Ok(PackagesLoaded {
            packages: cards,
            update_count,
        })
    }

    /// Fetches `packages.check_updates` without touching live state.
    pub async fn fetch_check_updates(
        client: &dyn DaemonClient,
    ) -> Result<UpdateChecks, DaemonClientError> {
        let result = client.packages_check_updates().await?;
        let states = result
            .packages
            .into_iter()
            .map(|check| (check.name, UpdateState::from_upstream(&check.upstream)))
            .collect();
        Ok(UpdateChecks { states })
    }

    /// Fetches `packages.discover` for a started discovery.
    pub async fn fetch_discover(
        client: &dyn DaemonClient,
        request: &DiscoverRequest,
    ) -> Result<PackagesDiscoverResult, DaemonClientError> {
        client
            .packages_discover(PackagesDiscoverParams {
                repo: request.repo.clone(),
                git_ref: request.git_ref.clone(),
            })
            .await
    }

    /// Fetches `packages.add` for an installed selection.
    pub async fn fetch_add(
        client: &dyn DaemonClient,
        params: PackagesAddParams,
    ) -> Result<PackagesAddResult, DaemonClientError> {
        client.packages_add(params).await
    }

    /// Fetches `packages.update` for one package.
    pub async fn fetch_update(
        client: &dyn DaemonClient,
        name: &str,
        write_conflicts: bool,
    ) -> Result<PackagesUpdateResult, DaemonClientError> {
        client
            .packages_update(PackagesUpdateParams {
                name: Some(name.to_owned()),
                git_ref: None,
                write_conflicts,
            })
            .await
    }

    /// Fetches `packages.remove` for one package.
    pub async fn fetch_remove(
        client: &dyn DaemonClient,
        name: &str,
    ) -> Result<PackagesRemoveResult, DaemonClientError> {
        client
            .packages_remove(PackagesRemoveParams {
                name: name.to_owned(),
                force: false,
            })
            .await
    }

    /// Starts a load and returns its generation; stale results are dropped by [`Self::apply_load_result`].
    pub fn begin_load(&mut self) -> u64 {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.pending_load = Some(self.load_generation);
        self.load_generation
    }

    /// Returns whether the latest package list request is still in flight.
    pub const fn is_loading(&self) -> bool {
        self.pending_load.is_some()
    }

    fn finish_load(&mut self, generation: u64) -> bool {
        if self.pending_load != Some(generation) {
            return false;
        }
        self.pending_load = None;
        true
    }

    /// Applies a load result if `generation` is still current.
    pub fn apply_load_result(
        &mut self,
        generation: u64,
        result: Result<PackagesLoaded, DaemonClientError>,
    ) {
        if !self.finish_load(generation) {
            return;
        }
        match result {
            Ok(delta) => {
                let mut previous: HashMap<String, PackageCard> = self
                    .packages
                    .drain(..)
                    .map(|card| (card.name.clone(), card))
                    .collect();
                self.packages = delta
                    .packages
                    .into_iter()
                    .map(|mut card| {
                        if let Some(existing) = previous.remove(&card.name) {
                            card.busy = existing.busy;
                            card.conflict = existing.conflict;
                        }
                        card
                    })
                    .collect();
                self.recompute_update_count();
                self.load_error = None;
            }
            Err(err) => self.load_error = Some(describe_error(&err)),
        }
    }

    /// Loads `packages.list` and the Store skill list used for `≈` token counts.
    pub async fn load(&mut self, client: &dyn DaemonClient) {
        let generation = self.begin_load();
        let result = Self::fetch_packages(client).await;
        self.apply_load_result(generation, result);
    }

    /// Marks all cards `Checking` unless another operation is running.
    pub fn begin_check_updates(&mut self) -> bool {
        if self.is_busy() {
            return false;
        }
        self.checking = true;
        for card in &mut self.packages {
            card.update = UpdateState::Checking;
        }
        true
    }

    /// Applies `packages.check_updates` and updates every card and the sidebar update hint.
    pub fn apply_check_updates_result(&mut self, result: Result<UpdateChecks, DaemonClientError>) {
        self.checking = false;
        match result {
            Ok(delta) => {
                for (name, state) in delta.states {
                    if let Some(card) = self.card_mut(&name) {
                        card.update = state;
                    }
                }
                for card in &mut self.packages {
                    if card.update == UpdateState::Checking {
                        card.update = UpdateState::NotChecked;
                    }
                }
                self.action_error = None;
            }
            Err(err) => {
                let reason = describe_error(&err);
                for card in &mut self.packages {
                    if card.update == UpdateState::Checking {
                        card.update = UpdateState::CheckFailed {
                            reason: reason.clone(),
                        };
                    }
                }
                self.action_error = Some(reason);
            }
        }
        self.recompute_update_count();
    }

    /// Runs `packages.check_updates` and updates the sidebar update hint.
    pub async fn check_updates(&mut self, client: &dyn DaemonClient) {
        if !self.begin_check_updates() {
            return;
        }
        let result = Self::fetch_check_updates(client).await;
        self.apply_check_updates_result(result);
    }

    /// Marks one package `Updating` unless another operation is running.
    pub fn begin_update(&mut self, name: &str) -> bool {
        if self.is_busy() {
            return false;
        }
        let Some(card) = self.card_mut(name) else {
            return false;
        };
        card.busy = PackageBusy::Updating;
        true
    }

    /// Applies a `packages.update` outcome or structured/plain error.
    pub fn apply_update_result(
        &mut self,
        name: &str,
        result: Result<PackagesUpdateResult, DaemonClientError>,
        wrote_markers: bool,
    ) {
        if let Some(card) = self.card_mut(name) {
            card.busy = PackageBusy::Idle;
        }
        match result {
            Ok(update) => {
                if let Some(outcome) = update.outcomes.into_iter().find(|item| item.name == name) {
                    self.apply_update_outcome(name, &outcome, wrote_markers);
                }
                self.action_error = None;
            }
            Err(err) => {
                if let Some(conflict) = conflict_from_error(&err) {
                    if let Some(card) = self.card_mut(name) {
                        card.conflict = Some(conflict);
                    }
                } else {
                    self.action_error = Some(describe_error(&err));
                }
            }
        }
        self.recompute_update_count();
    }

    /// Runs `packages.update` for one package and applies the outcome or conflict state.
    pub async fn update_package(&mut self, client: &dyn DaemonClient, name: &str) {
        if !self.begin_update(name) {
            return;
        }
        let result = Self::fetch_update(client, name, false).await;
        self.apply_update_result(name, result, false);
    }

    /// Re-runs `packages.update` with `write_conflicts` after the user accepted markers.
    pub async fn write_conflict_markers(&mut self, client: &dyn DaemonClient, name: &str) {
        if !self.begin_update(name) {
            return;
        }
        let result = Self::fetch_update(client, name, true).await;
        self.apply_update_result(name, result, true);
    }

    /// Marks one package `Removing` unless another operation is running.
    pub fn begin_remove(&mut self, name: &str) -> bool {
        if self.is_busy() {
            return false;
        }
        let Some(card) = self.card_mut(name) else {
            return false;
        };
        card.busy = PackageBusy::Removing;
        true
    }

    /// Applies a `packages.remove` result and drops the card on success.
    pub fn apply_remove_result(
        &mut self,
        name: &str,
        result: Result<PackagesRemoveResult, DaemonClientError>,
    ) {
        if let Some(card) = self.card_mut(name) {
            card.busy = PackageBusy::Idle;
        }
        match result {
            Ok(_) => {
                self.packages.retain(|card| card.name != name);
                self.action_error = None;
            }
            Err(err) => self.action_error = Some(describe_error(&err)),
        }
        self.recompute_update_count();
    }

    /// Runs `packages.remove` and drops the card on success.
    pub async fn remove_package(&mut self, client: &dyn DaemonClient, name: &str) {
        if !self.begin_remove(name) {
            return;
        }
        let result = Self::fetch_remove(client, name).await;
        self.apply_remove_result(name, result);
    }

    /// Opens the Add package dialog in the editing phase.
    pub fn open_add_dialog(&mut self) {
        self.discover_generation = self.discover_generation.wrapping_add(1);
        self.add_dialog = Some(AddPackageDialog::default());
    }

    /// Closes the Add package dialog.
    pub fn close_add_dialog(&mut self) {
        self.discover_generation = self.discover_generation.wrapping_add(1);
        self.add_dialog = None;
    }

    fn reset_discovery_on_edit(&mut self) {
        let resetting = self
            .add_dialog
            .as_ref()
            .is_some_and(|dialog| !matches!(dialog.phase, AddDialogPhase::Editing));
        if resetting {
            self.discover_generation = self.discover_generation.wrapping_add(1);
            if let Some(dialog) = self.add_dialog.as_mut() {
                dialog.phase = AddDialogPhase::Editing;
            }
        }
    }

    pub(crate) fn set_dialog_field(
        &mut self,
        field: fn(&mut AddPackageDialog) -> &mut String,
        text: String,
    ) {
        if let Some(dialog) = self.add_dialog.as_mut()
            && *field(dialog) != text
        {
            *field(dialog) = text;
            dialog.error = None;
            self.reset_discovery_on_edit();
        }
    }

    /// Appends typed text to the dialog's repository field.
    pub fn append_dialog_repo(&mut self, text: &str) {
        self.reset_discovery_on_edit();
        if let Some(dialog) = self.add_dialog.as_mut() {
            dialog.repo.push_str(text);
            dialog.error = None;
        }
    }

    /// Removes the last character from the dialog's repository field.
    pub fn backspace_dialog_repo(&mut self) {
        let removed = self
            .add_dialog
            .as_mut()
            .is_some_and(|dialog| dialog.repo.pop().is_some());
        if removed {
            self.reset_discovery_on_edit();
        }
    }

    /// Appends typed text to the dialog's ref field.
    pub fn append_dialog_ref(&mut self, text: &str) {
        self.reset_discovery_on_edit();
        if let Some(dialog) = self.add_dialog.as_mut() {
            dialog.git_ref.push_str(text);
            dialog.error = None;
        }
    }

    /// Removes the last character from the dialog's ref field.
    pub fn backspace_dialog_ref(&mut self) {
        let removed = self
            .add_dialog
            .as_mut()
            .is_some_and(|dialog| dialog.git_ref.pop().is_some());
        if removed {
            self.reset_discovery_on_edit();
        }
    }

    /// Starts `packages.discover` and returns the request to fetch.
    pub fn begin_discover(&mut self) -> Option<DiscoverRequest> {
        if self.is_busy() {
            if let Some(dialog) = self.add_dialog.as_mut() {
                dialog.error = Some("Wait for the current operation".to_owned());
            }
            return None;
        }
        let next_generation = self.discover_generation.wrapping_add(1);
        let dialog = self.add_dialog.as_mut()?;
        if !matches!(dialog.phase, AddDialogPhase::Editing) {
            return None;
        }
        let repo = dialog.repo.trim().to_owned();
        if repo.is_empty() {
            dialog.error = Some("Enter a repository URL".to_owned());
            return None;
        }
        let git_ref = dialog.git_ref.trim().to_owned();
        dialog.phase = AddDialogPhase::Discovering;
        dialog.error = None;
        self.discover_generation = next_generation;
        Some(DiscoverRequest {
            generation: next_generation,
            repo,
            git_ref: (!git_ref.is_empty()).then_some(git_ref),
        })
    }

    /// Applies a `packages.discover` result if the dialog still waits for it.
    pub fn apply_discover_result(
        &mut self,
        generation: u64,
        result: Result<PackagesDiscoverResult, DaemonClientError>,
    ) {
        if generation != self.discover_generation {
            return;
        }
        let Some(dialog) = self.add_dialog.as_mut() else {
            return;
        };
        if !matches!(dialog.phase, AddDialogPhase::Discovering) {
            return;
        }
        match result {
            Ok(report) if report.skills.is_empty() => {
                dialog.phase = AddDialogPhase::Editing;
                dialog.error = Some("No skills found in repository".to_owned());
            }
            Ok(report) => {
                dialog.phase = AddDialogPhase::Discovered {
                    commit: report.commit,
                    skills: report.skills.into_iter().map(choice_from_dto).collect(),
                };
            }
            Err(err) => {
                dialog.phase = AddDialogPhase::Editing;
                dialog.error = Some(describe_error(&err));
            }
        }
    }

    /// Runs `packages.discover` for the dialog's repo and ref.
    pub async fn discover(&mut self, client: &dyn DaemonClient) {
        let Some(request) = self.begin_discover() else {
            return;
        };
        let result = Self::fetch_discover(client, &request).await;
        self.apply_discover_result(request.generation, result);
    }

    /// Toggles one discovered skill checkbox.
    pub fn toggle_discovered_skill(&mut self, name: &str) {
        let Some(dialog) = self.add_dialog.as_mut() else {
            return;
        };
        let AddDialogPhase::Discovered { skills, .. } = &mut dialog.phase else {
            return;
        };
        if let Some(skill) = skills.iter_mut().find(|skill| skill.name == name) {
            skill.selected = !skill.selected;
        }
    }

    /// Returns the repository-relative paths of the selected discovered skills.
    pub fn selected_skills(&self) -> Vec<String> {
        let Some(dialog) = self.add_dialog.as_ref() else {
            return Vec::new();
        };
        let AddDialogPhase::Discovered { skills, .. } = &dialog.phase else {
            return Vec::new();
        };
        skills
            .iter()
            .filter(|skill| skill.selected)
            .map(|skill| skill.rel_path.clone())
            .collect()
    }

    /// Returns `true` when at least one discovered skill is selected.
    pub fn can_install(&self) -> bool {
        !self.selected_skills().is_empty()
    }

    /// Starts `packages.add` and returns the request to fetch.
    pub fn begin_install(&mut self) -> Option<PackagesAddParams> {
        if self.is_busy() {
            return None;
        }
        let dialog = self.add_dialog.as_ref()?;
        let AddDialogPhase::Discovered { skills, .. } = &dialog.phase else {
            return None;
        };
        let selected: Vec<String> = skills
            .iter()
            .filter(|skill| skill.selected)
            .map(|skill| skill.rel_path.clone())
            .collect();
        if selected.is_empty() {
            return None;
        }
        let git_ref = dialog.git_ref.trim().to_owned();
        let params = PackagesAddParams {
            repo: dialog.repo.trim().to_owned(),
            git_ref: (!git_ref.is_empty()).then_some(git_ref),
            skills: selected,
        };
        self.installing = true;
        Some(params)
    }

    /// Applies a `packages.add` result and closes the dialog on success.
    pub fn apply_install_result(&mut self, result: Result<PackagesAddResult, DaemonClientError>) {
        self.installing = false;
        match result {
            Ok(_) => {
                self.add_dialog = None;
                self.action_error = None;
            }
            Err(err) => {
                if let Some(dialog) = self.add_dialog.as_mut() {
                    dialog.error = Some(describe_error(&err));
                }
            }
        }
    }

    /// Runs `packages.add` with the selected skills and closes the dialog on success.
    pub async fn install_selected(&mut self, client: &dyn DaemonClient) {
        let Some(params) = self.begin_install() else {
            return;
        };
        let result = Self::fetch_add(client, params).await;
        self.apply_install_result(result);
    }

    /// Returns `true` when `notification` requires reloading `packages.list`.
    pub fn apply_notification(&self, notification: &DaemonNotification) -> bool {
        matches!(notification, DaemonNotification::PackagesChanged(_))
    }

    /// Removes the inline conflict card for `name`.
    pub fn dismiss_conflict(&mut self, name: &str) {
        if let Some(card) = self.card_mut(name) {
            card.conflict = None;
        }
    }

    /// Records a lost load response without touching other operations.
    pub fn fail_load(&mut self, generation: u64) {
        if self.finish_load(generation) {
            self.load_error = Some(Self::cancelled_reason());
        }
    }

    /// Clears a lost `packages.check_updates` operation.
    pub fn fail_check_updates(&mut self) {
        let reason = Self::cancelled_reason();
        self.checking = false;
        for card in &mut self.packages {
            if card.update == UpdateState::Checking {
                card.update = UpdateState::CheckFailed {
                    reason: reason.clone(),
                };
            }
        }
        self.action_error = Some(reason);
        self.recompute_update_count();
    }

    /// Clears the busy flag left by a lost `packages.update` operation.
    pub fn fail_update(&mut self, name: &str) {
        if let Some(card) = self.card_mut(name) {
            card.busy = PackageBusy::Idle;
        }
        self.action_error = Some(Self::cancelled_reason());
    }

    /// Clears the busy flag left by a lost `packages.remove` operation.
    pub fn fail_remove(&mut self, name: &str) {
        if let Some(card) = self.card_mut(name) {
            card.busy = PackageBusy::Idle;
        }
        self.action_error = Some(Self::cancelled_reason());
    }

    /// Clears the installing flag left by a lost `packages.add` operation.
    pub fn fail_install(&mut self) {
        let reason = Self::cancelled_reason();
        self.installing = false;
        if let Some(dialog) = self.add_dialog.as_mut() {
            dialog.error = Some(reason);
        }
    }

    /// Clears a lost discovery only when `generation` is still current.
    pub fn fail_discover(&mut self, generation: u64) {
        if generation != self.discover_generation {
            return;
        }
        let reason = Self::cancelled_reason();
        if let Some(dialog) = self.add_dialog.as_mut()
            && matches!(dialog.phase, AddDialogPhase::Discovering)
        {
            dialog.phase = AddDialogPhase::Editing;
            dialog.error = Some(reason);
        }
    }

    /// Clears the editor-launch single-flight slot.
    pub fn fail_editor_launch(&mut self) {
        self.editor_launching = false;
        self.action_error = Some(Self::cancelled_reason());
    }

    fn cancelled_reason() -> String {
        "Daemon operation was cancelled".to_owned()
    }

    /// Mirrors the update count into the sidebar hint slot.
    pub fn apply_sidebar_hint(&self, state: &mut ShellState) {
        state.update_count = if self.update_count > 0 {
            Some(self.update_count)
        } else {
            None
        };
    }

    /// Shows a page toast and returns its identifier.
    pub fn show_toast(&mut self, text: impl Into<String>, is_error: bool) -> u64 {
        self.toast_seq = self.toast_seq.wrapping_add(1);
        let id = self.toast_seq;
        self.toast = Some(PackageToast {
            id,
            text: text.into(),
            is_error,
        });
        id
    }

    /// Returns the current toast.
    pub fn toast(&self) -> Option<&PackageToast> {
        self.toast.as_ref()
    }

    /// Returns a sequence number that changes each time a toast is shown.
    pub const fn toast_id(&self) -> u64 {
        self.toast_seq
    }

    /// Clears the current toast.
    pub fn clear_toast(&mut self) {
        self.toast = None;
    }

    /// Shows the editor result as a toast (`DESIGN.md` §10.6).
    pub fn show_editor_result(&mut self, file: &str, result: Result<(), String>) {
        match result {
            Ok(()) => drop(self.show_toast(format!("Opened {file} in editor"), false)),
            Err(err) => drop(self.show_toast(format!("Could not open {file}: {err}"), true)),
        }
    }

    /// Claims the single in-flight editor launch slot.
    pub fn begin_editor_launch(&mut self) -> bool {
        if self.editor_launching {
            return false;
        }
        self.editor_launching = true;
        true
    }

    /// Releases the editor launch slot and shows the result toast.
    pub fn apply_editor_result(&mut self, file: &str, result: Result<(), String>) {
        self.editor_launching = false;
        self.show_editor_result(file, result);
    }

    fn apply_update_outcome(
        &mut self,
        name: &str,
        outcome: &zaino_protocol::PackageUpdateOutcomeDto,
        wrote_markers: bool,
    ) {
        let Some(card) = self.card_mut(name) else {
            return;
        };
        card.commit.clone_from(&outcome.new_commit);
        card.short_commit = short_commit(&outcome.new_commit);
        if outcome.updated {
            card.update = UpdateState::UpToDate;
        }
        if outcome.conflicts.is_empty() {
            card.conflict = None;
        } else {
            card.conflict = Some(ConflictState {
                files: outcome.conflicts.clone(),
                markers_written: wrote_markers,
            });
        }
    }

    fn card_mut(&mut self, name: &str) -> Option<&mut PackageCard> {
        self.packages.iter_mut().find(|card| card.name == name)
    }

    fn recompute_update_count(&mut self) {
        self.update_count = self
            .packages
            .iter()
            .filter(|card| matches!(card.update, UpdateState::UpdateAvailable { .. }))
            .count();
    }
}

fn choice_from_dto(skill: DiscoveredSkillDto) -> AddSkillChoice {
    AddSkillChoice {
        name: skill.name,
        rel_path: skill.rel_path,
        license: skill.license,
        selected: false,
    }
}

/// Formats a repository URL or path as `owner/name` for the card head.
pub fn display_repo(repo: &str) -> String {
    let trimmed = repo.trim().trim_end_matches('/');
    let without_git = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let normalized = without_git.replace([':', '\\'], "/");
    let is_remote = without_git.contains("://") || without_git.contains('@');
    let parts: Vec<&str> = normalized
        .rsplit('/')
        .filter(|part| !part.is_empty())
        .collect();
    if is_remote {
        match parts.as_slice() {
            [name, owner, ..] => format!("{owner}/{name}"),
            [name] => (*name).to_owned(),
            _ => repo.to_owned(),
        }
    } else {
        parts
            .first()
            .map_or_else(|| repo.to_owned(), |name| (*name).to_owned())
    }
}

/// Returns the 7-character short commit pin shown in the card head.
pub fn short_commit(commit: &str) -> String {
    commit.chars().take(7).collect()
}

fn describe_error(err: &DaemonClientError) -> String {
    match err {
        DaemonClientError::Rpc { message, .. } => message.clone(),
        other => other.to_string(),
    }
}

fn conflict_from_error(err: &DaemonClientError) -> Option<ConflictState> {
    let DaemonClientError::Rpc {
        data: Some(data), ..
    } = err
    else {
        return None;
    };
    let data: PackageUpdateConflictData = serde_json::from_value(data.clone()).ok()?;
    (data.kind == PACKAGE_UPDATE_MERGE_CONFLICT_KIND && !data.conflicts.is_empty()).then_some(
        ConflictState {
            files: data.conflicts,
            markers_written: false,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::{display_repo, short_commit};

    #[test]
    fn display_repo_handles_urls_scp_paths_and_windows_separators() {
        assert_eq!(
            display_repo("https://github.com/acme/skills.git"),
            "acme/skills"
        );
        assert_eq!(
            display_repo("git@github.com:acme/skills.git"),
            "acme/skills"
        );
        assert_eq!(display_repo(r"C:\Users\me\skills"), "skills");
        assert_eq!(display_repo("/tmp/local-repo"), "local-repo");
    }

    #[test]
    fn short_commit_keeps_seven_characters() {
        assert_eq!(short_commit("abcdef1234567890"), "abcdef1");
        assert_eq!(short_commit("abc"), "abc");
    }
}
