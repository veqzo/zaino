//! Pure Skill packages view model (`DESIGN.md` §15.2).
//!
//! The view model owns package cards, update checks, the Add package dialog, and conflict
//! state. It talks only to [`DaemonClient`], so every state is reproducible headless against
//! [`MockDaemonClient`](crate::daemon_client::MockDaemonClient).

use std::collections::HashMap;

use zaino_protocol::{
    ConfigCategoryKind, ConfigListParams, DiscoveredSkillDto, PackageListItemDto,
    PackagesAddParams, PackagesDiscoverParams, PackagesRemoveParams, PackagesUpdateParams,
    StoreEntrySummary, UpstreamStatusDto,
};

use crate::daemon_client::{DaemonClient, DaemonClientError, DaemonNotification};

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

    /// Loads `packages.list` and the Store skill list used for `≈` token counts.
    pub async fn load(&mut self, client: &dyn DaemonClient) {
        let packages = match client.packages_list().await {
            Ok(result) => result.packages,
            Err(err) => {
                self.load_error = Some(describe_error(&err));
                return;
            }
        };

        let entries = match client
            .config_list(ConfigListParams {
                category: Some(ConfigCategoryKind::Skills),
            })
            .await
        {
            Ok(result) => result.entries,
            Err(err) => {
                tracing::debug!(error = %err, "failed to load Store skills for token counts");
                Vec::new()
            }
        };

        let previous_conflicts: HashMap<String, Option<ConflictState>> = self
            .packages
            .iter()
            .map(|card| (card.name.clone(), card.conflict.clone()))
            .collect();

        self.packages = packages
            .iter()
            .map(|item| {
                let mut card = PackageCard::from_dto(item, &entries);
                card.conflict = previous_conflicts
                    .get(&card.name)
                    .cloned()
                    .unwrap_or_default();
                card
            })
            .collect();
        self.load_error = None;
        self.recompute_update_count();
    }

    /// Runs `packages.check_updates` and updates every card and the sidebar update hint.
    pub async fn check_updates(&mut self, client: &dyn DaemonClient) {
        for card in &mut self.packages {
            card.update = UpdateState::Checking;
        }
        match client.packages_check_updates().await {
            Ok(result) => {
                for check in result.packages {
                    if let Some(card) = self
                        .packages
                        .iter_mut()
                        .find(|card| card.name == check.name)
                    {
                        card.update = UpdateState::from_upstream(&check.upstream);
                    }
                }
                for card in &mut self.packages {
                    if card.update == UpdateState::Checking {
                        card.update = UpdateState::NotChecked;
                    }
                }
                self.recompute_update_count();
                self.action_error = None;
            }
            Err(err) => {
                for card in &mut self.packages {
                    if card.update == UpdateState::Checking {
                        card.update = UpdateState::CheckFailed {
                            reason: describe_error(&err),
                        };
                    }
                }
                self.action_error = Some(describe_error(&err));
            }
        }
    }

    /// Runs `packages.update` for one package and applies the outcome or conflict state.
    pub async fn update_package(&mut self, client: &dyn DaemonClient, name: &str) {
        let params = PackagesUpdateParams {
            name: Some(name.to_owned()),
            git_ref: None,
            write_conflicts: false,
        };
        match client.packages_update(params).await {
            Ok(result) => {
                if let Some(outcome) = result.outcomes.into_iter().find(|item| item.name == name) {
                    self.apply_update_outcome(name, &outcome, false);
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

    /// Re-runs `packages.update` with `write_conflicts` after the user accepted markers.
    pub async fn write_conflict_markers(&mut self, client: &dyn DaemonClient, name: &str) {
        let params = PackagesUpdateParams {
            name: Some(name.to_owned()),
            git_ref: None,
            write_conflicts: true,
        };
        match client.packages_update(params).await {
            Ok(result) => {
                if let Some(outcome) = result.outcomes.into_iter().find(|item| item.name == name) {
                    self.apply_update_outcome(name, &outcome, true);
                }
                self.action_error = None;
            }
            Err(err) => self.action_error = Some(describe_error(&err)),
        }
        self.recompute_update_count();
    }

    /// Runs `packages.remove` and drops the card on success.
    pub async fn remove_package(&mut self, client: &dyn DaemonClient, name: &str) {
        let params = PackagesRemoveParams {
            name: name.to_owned(),
            force: false,
        };
        match client.packages_remove(params).await {
            Ok(_) => {
                self.packages.retain(|card| card.name != name);
                self.recompute_update_count();
                self.action_error = None;
            }
            Err(err) => self.action_error = Some(describe_error(&err)),
        }
    }

    /// Opens the Add package dialog in the editing phase.
    pub fn open_add_dialog(&mut self) {
        self.add_dialog = Some(AddPackageDialog::default());
    }

    /// Closes the Add package dialog.
    pub fn close_add_dialog(&mut self) {
        self.add_dialog = None;
    }

    /// Appends typed text to the dialog's repository field.
    pub fn append_dialog_repo(&mut self, text: &str) {
        if let Some(dialog) = self.add_dialog.as_mut() {
            dialog.repo.push_str(text);
            dialog.error = None;
        }
    }

    /// Removes the last character from the dialog's repository field.
    pub fn backspace_dialog_repo(&mut self) {
        if let Some(dialog) = self.add_dialog.as_mut() {
            dialog.repo.pop();
        }
    }

    /// Appends typed text to the dialog's ref field.
    pub fn append_dialog_ref(&mut self, text: &str) {
        if let Some(dialog) = self.add_dialog.as_mut() {
            dialog.git_ref.push_str(text);
            dialog.error = None;
        }
    }

    /// Removes the last character from the dialog's ref field.
    pub fn backspace_dialog_ref(&mut self) {
        if let Some(dialog) = self.add_dialog.as_mut() {
            dialog.git_ref.pop();
        }
    }

    /// Runs `packages.discover` for the dialog's repo and ref.
    pub async fn discover(&mut self, client: &dyn DaemonClient) {
        let params = {
            let Some(dialog) = self.add_dialog.as_mut() else {
                return;
            };
            let repo = dialog.repo.trim().to_owned();
            if repo.is_empty() {
                dialog.error = Some("Enter a repository URL".to_owned());
                return;
            }
            dialog.phase = AddDialogPhase::Discovering;
            dialog.error = None;
            let git_ref = dialog.git_ref.trim().to_owned();
            PackagesDiscoverParams {
                repo,
                git_ref: (!git_ref.is_empty()).then_some(git_ref),
            }
        };

        let result = client.packages_discover(params).await;
        let Some(dialog) = self.add_dialog.as_mut() else {
            return;
        };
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

    /// Runs `packages.add` with the selected skills and closes the dialog on success.
    pub async fn install_selected(&mut self, client: &dyn DaemonClient) {
        let params = {
            let Some(dialog) = self.add_dialog.as_ref() else {
                return;
            };
            let AddDialogPhase::Discovered { skills, .. } = &dialog.phase else {
                return;
            };
            let selected: Vec<String> = skills
                .iter()
                .filter(|skill| skill.selected)
                .map(|skill| skill.rel_path.clone())
                .collect();
            if selected.is_empty() {
                return;
            }
            let git_ref = dialog.git_ref.trim().to_owned();
            PackagesAddParams {
                repo: dialog.repo.trim().to_owned(),
                git_ref: (!git_ref.is_empty()).then_some(git_ref),
                skills: selected,
            }
        };

        match client.packages_add(params).await {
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

    /// Returns `true` when `notification` requires reloading `packages.list`.
    pub fn apply_notification(&mut self, notification: &DaemonNotification) -> bool {
        matches!(notification, DaemonNotification::PackagesChanged(_))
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
        if !outcome.conflicts.is_empty() {
            card.conflict = Some(ConflictState {
                files: outcome.conflicts.clone(),
                markers_written: wrote_markers,
            });
        } else if wrote_markers {
            card.conflict = None;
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
    let normalized = without_git.replace(':', "/");
    let parts: Vec<&str> = normalized
        .rsplit('/')
        .filter(|part| !part.is_empty())
        .take(2)
        .collect();
    match parts.as_slice() {
        [name, owner] => format!("{owner}/{name}"),
        [name] => (*name).to_owned(),
        _ => repo.to_owned(),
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
    let DaemonClientError::Rpc { message, .. } = err else {
        return None;
    };
    parse_merge_conflict_message(message)
}

fn parse_merge_conflict_message(message: &str) -> Option<ConflictState> {
    let marker = "update aborted for package(s) `";
    let start = message.find(marker)? + marker.len();
    let rest = &message[start..];
    let end = rest.find("` due to conflicts")?;
    let files: Vec<String> = rest[end..]
        .lines()
        .skip(1)
        .filter_map(|line| line.strip_prefix("  "))
        .map(strip_conflict_annotation)
        .filter(|line| !line.is_empty())
        .collect();
    (!files.is_empty()).then_some(ConflictState {
        files,
        markers_written: false,
    })
}

fn strip_conflict_annotation(line: &str) -> String {
    let line = line.trim();
    for suffix in [" (modify/delete:", " (delete/modify:"] {
        if let Some(index) = line.find(suffix) {
            return line[..index].to_owned();
        }
    }
    line.to_owned()
}
