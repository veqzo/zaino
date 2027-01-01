use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PendingWorkspaceConfirm {
    daemon: DaemonId,
    pub(super) path: String,
    pub(super) common_dir: String,
    git_dir: String,
    reason: String,
    matches_workspace: Option<zaino_protocol::MatchingWorkspaceRef>,
}

pub(super) struct WorkspaceConfirmDisplayLines {
    pub(super) matches_workspace: Option<String>,
    pub(super) path: String,
    pub(super) common_dir: String,
}

pub(super) fn workspace_confirm_display_lines(
    pending: &PendingWorkspaceConfirm,
) -> WorkspaceConfirmDisplayLines {
    let matches_workspace = pending.matches_workspace.as_ref().map(|mw| {
        let name = std::path::Path::new(&mw.path)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .unwrap_or(&mw.id);
        format!(
            "Belongs to Workspace {} ({})",
            zaino_protocol::escape_terminal_text(name),
            zaino_protocol::escape_terminal_text(&mw.path)
        )
    });
    WorkspaceConfirmDisplayLines {
        matches_workspace,
        path: format!(
            "Path: {}",
            zaino_protocol::escape_terminal_text(&pending.path)
        ),
        common_dir: format!(
            "Common dir: {}",
            zaino_protocol::escape_terminal_text(&pending.common_dir)
        ),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ArchiveFlow {
    pub(super) workspace_id: String,
    path: String,
    name: String,
    branch: String,
    pub(super) force: bool,
    confirmation: Option<String>,
}

/// What the Settings page shows after a refused, cancelled or failed archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ArchiveFeedback {
    pub(super) workspace_id: String,
    pub(super) text: String,
}

impl SettingsPage {
    pub(super) fn add_workspace(&mut self, cx: &mut Context<Self>) {
        self.model.clear_status();
        let path = self.model.workspace_path().trim().to_owned();
        if path.is_empty() {
            cx.notify();
            return;
        }
        self.send_workspace_add(path, None, cx);
    }

    pub(super) fn confirm_workspace_add(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.workspace_confirm.clone() else {
            return;
        };
        if pending.daemon != self.daemon {
            self.workspace_confirm = None;
            cx.notify();
            return;
        }
        self.send_workspace_add(pending.path, Some(pending.common_dir), cx);
    }

    pub(super) fn cancel_workspace_confirm(&mut self, cx: &mut Context<Self>) {
        self.model.clear_status();
        self.workspace_confirm = None;
        self.workspace_add_busy = false;
        self.workspace_add_seq = self.workspace_add_seq.wrapping_add(1);
        cx.notify();
    }

    /// Opens the hold-to-delete dialog for a managed worktree Workspace.
    pub(crate) fn request_archive(&mut self, workspace_id: &str, cx: &mut Context<Self>) {
        if self.archive_busy {
            return;
        }
        let Some(workspace) = self
            .model
            .workspaces()
            .iter()
            .find(|workspace| workspace.id == workspace_id && workspace.managed_worktree)
            .cloned()
        else {
            return;
        };
        let branch = workspace
            .branch
            .clone()
            .unwrap_or_else(|| "detached HEAD".to_owned());
        let flow = ArchiveFlow {
            workspace_id: workspace.id.clone(),
            path: workspace.path.clone(),
            name: workspace.name.clone(),
            branch: branch.clone(),
            force: false,
            confirmation: None,
        };
        let request = HoldDeleteRequest {
            title: "Delete worktree".to_owned(),
            explanation: delete_explanation(&flow.name, &flow.branch),
            item_name: escape_terminal_text(&flow.name),
            branch: escape_terminal_text(&branch),
        };
        self.archive = Some(flow);
        self.archive_feedback = None;
        cx.emit(SettingsEvent::HoldDelete(request));
        cx.notify();
    }

    /// Forgets the pending archive after the developer closed the dialog.
    pub(crate) fn cancel_archive(&mut self, cx: &mut Context<Self>) {
        if !self.archive_busy && self.archive.take().is_some() {
            cx.notify();
        }
    }

    /// Starts the Daemon archive after a completed hold-to-delete action.
    pub(crate) fn archive_hold_completed(&mut self, cx: &mut Context<Self>) {
        if self.archive_busy {
            return;
        }
        let Some(flow) = self.archive.clone() else {
            return;
        };
        let Some(client) = self.client.clone() else {
            self.archive = None;
            self.archive_feedback = Some(ArchiveFeedback {
                workspace_id: flow.workspace_id.clone(),
                text: format!(
                    "Daemon is not connected. The worktree {} and its sessions stay on disk. The branch {} stays.",
                    escape_terminal_text(&flow.path),
                    escape_terminal_text(&flow.branch)
                ),
            });
            cx.emit(SettingsEvent::CloseHoldDelete);
            cx.emit(SettingsEvent::Toast {
                text: "Daemon is not connected".to_owned(),
                is_error: true,
            });
            cx.notify();
            return;
        };
        self.archive_busy = true;
        self.archive_seq = self.archive_seq.wrapping_add(1);
        let seq = self.archive_seq;
        let daemon = self.daemon.clone();
        let params = zaino_protocol::WorkspaceArchiveParams {
            workspace_id: flow.workspace_id.clone(),
            force: flow.force,
            confirmation: flow.confirmation.clone(),
        };
        let target = client.clone();
        let task = self
            .rt
            .spawn(async move { target.workspace_archive(params).await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            drop(this.update(cx, |page, cx| {
                if page.archive_seq != seq
                    || page.daemon != daemon
                    || !page
                        .client
                        .as_ref()
                        .is_some_and(|active| Arc::ptr_eq(active, &client))
                {
                    tracing::debug!(seq, "ignored stale workspace.archive response");
                    return;
                }
                page.archive_busy = false;
                match result {
                    Ok(Ok(())) => {
                        page.archive = None;
                        page.archive_feedback = None;
                        page.model.remove_workspace(&flow.workspace_id);
                        cx.emit(SettingsEvent::WorkspaceArchived {
                            workspace_id: flow.workspace_id,
                            name: flow.name,
                        });
                    }
                    Ok(Err(error)) => {
                        let message = daemon_error_message(&error);
                        if message.contains("confirmation required") {
                            if let Some(active) = page.archive.as_mut() {
                                active.force = true;
                                active.confirmation = match &error {
                                    DaemonClientError::Rpc {
                                        data: Some(data), ..
                                    } => data["confirmation"].as_str().map(str::to_owned),
                                    _ => None,
                                };
                            }
                            let request = HoldDeleteRequest {
                                title: "Delete worktree".to_owned(),
                                explanation: confirmation_explanation(&message, &flow.branch),
                                item_name: escape_terminal_text(&flow.name),
                                branch: escape_terminal_text(&flow.branch),
                            };
                            page.archive_feedback = Some(ArchiveFeedback {
                                workspace_id: flow.workspace_id,
                                text: archive_failure_text(&message, &flow.path, &flow.branch),
                            });
                            cx.emit(SettingsEvent::HoldDelete(request));
                        } else {
                            page.archive = None;
                            page.archive_feedback = Some(ArchiveFeedback {
                                workspace_id: flow.workspace_id,
                                text: archive_failure_text(&message, &flow.path, &flow.branch),
                            });
                            cx.emit(SettingsEvent::CloseHoldDelete);
                            cx.emit(SettingsEvent::Toast {
                                text: "Worktree archive failed".to_owned(),
                                is_error: true,
                            });
                        }
                    }
                    Err(error) => {
                        let message =
                            format!("Workspace archive task stopped unexpectedly: {error}");
                        page.archive = None;
                        page.archive_feedback = Some(ArchiveFeedback {
                            workspace_id: flow.workspace_id,
                            text: archive_failure_text(&message, &flow.path, &flow.branch),
                        });
                        cx.emit(SettingsEvent::CloseHoldDelete);
                        cx.emit(SettingsEvent::Toast {
                            text: "Worktree archive failed".to_owned(),
                            is_error: true,
                        });
                    }
                }
                cx.notify();
            }));
        })
        .detach();
    }

    /// Removes an archived Workspace after a `workspace.changed` notification.
    pub(crate) fn apply_workspace_archived(&mut self, workspace_id: &str, cx: &mut Context<Self>) {
        let removed = self.model.remove_workspace(workspace_id);
        if !self.archive_busy
            && self
                .archive
                .as_ref()
                .is_some_and(|flow| flow.workspace_id == workspace_id)
        {
            self.archive = None;
        }
        if removed {
            cx.notify();
        }
    }

    /// Refreshes the Workspace list after a `workspace.changed` notification.
    pub(crate) fn reload_workspaces(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let target = client.clone();
        let task = self.rt.spawn(async move { target.workspace_list().await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            drop(this.update(cx, |page, cx| {
                if !page
                    .client
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &client))
                {
                    return;
                }
                if let Ok(Ok(list)) = result
                    && page.model.workspaces() != list.workspaces.as_slice()
                {
                    page.model.set_workspaces(list.workspaces);
                    cx.notify();
                }
            }));
        })
        .detach();
    }

    pub(crate) fn archive_feedback(&self, workspace_id: &str) -> Option<&str> {
        self.archive_feedback
            .as_ref()
            .filter(|feedback| feedback.workspace_id == workspace_id)
            .map(|feedback| feedback.text.as_str())
    }

    /// Returns whether the Settings page awaits the confirmation hold.
    #[cfg(test)]
    pub(crate) fn archive_confirmation_pending(&self) -> bool {
        !self.archive_busy && self.archive.as_ref().is_some_and(|flow| flow.force)
    }

    fn send_workspace_add(
        &mut self,
        path: String,
        confirmed_common_dir: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            self.model.set_error("Daemon is not connected");
            cx.notify();
            return;
        };
        if self.workspace_add_busy {
            return;
        }
        self.workspace_add_busy = true;
        if confirmed_common_dir.is_none() {
            self.workspace_confirm = None;
        }
        self.workspace_add_seq = self.workspace_add_seq.wrapping_add(1);
        let seq = self.workspace_add_seq;
        let daemon = self.daemon.clone();
        self.model.clear_status();
        cx.notify();

        let target = client.clone();
        let params = zaino_protocol::WorkspaceAddParams {
            path,
            confirmed_common_dir,
        };
        let (tx, rx) = oneshot::channel();
        self.rt.spawn(async move {
            let outcome = target.workspace_add(params).await;
            drop(tx.send(outcome));
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                drop(this.update(cx, |page, cx| {
                    if page.workspace_add_seq == seq && page.daemon == daemon {
                        page.workspace_add_busy = false;
                        page.model
                            .set_error("Workspace add task stopped unexpectedly");
                        cx.notify();
                    }
                }));
                return;
            };
            drop(this.update(cx, |page, cx| {
                if !page
                    .client
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &client))
                    || page.daemon != daemon
                    || page.workspace_add_seq != seq
                {
                    tracing::debug!(seq, "ignored stale workspace.add response");
                    return;
                }
                page.workspace_add_busy = false;
                match result {
                    Ok(added) => {
                        page.workspace_confirm = None;
                        page.model.clear_workspace_path();
                        let name = added.workspace.name.clone();
                        page.model.upsert_workspace(added.workspace);
                        page.model.set_notice(format!("Added workspace {name}"));
                        Self::emit_toast(format!("Added workspace {name}"), false, cx);
                    }
                    Err(err) => {
                        if let Some(pending) = workspace_add_confirmation(&daemon, &err) {
                            page.workspace_confirm = Some(pending);
                        } else {
                            page.workspace_confirm = None;
                            page.model.set_error(err.to_string());
                            Self::emit_toast(err.to_string(), true, cx);
                        }
                    }
                }
                cx.notify();
            }));
        })
        .detach();
    }
}

pub(super) fn delete_explanation(name: &str, branch: &str) -> String {
    let (name, branch) = (escape_terminal_text(name), escape_terminal_text(branch));
    format!(
        "This removes {name} and archives its sessions. Ignored files in the worktree are deleted too. It can’t be undone. The branch {branch} stays."
    )
}

pub(super) fn confirmation_explanation(message: &str, branch: &str) -> String {
    let branch = escape_terminal_text(branch);
    if message.contains("changed since confirmation") {
        return format!(
            "The worktree changed since confirmation. Holding deletes all files, including the new changes and ignored files. It can’t be undone. The branch {branch} stays."
        );
    }
    let submodules = message.contains("submodule");
    let uncommitted = message.contains("uncommitted changes");
    // This message also names uncommitted changes, so test for it first.
    if message.contains("Git data is missing") {
        return format!(
            "The Git data of this worktree is missing. Zaino cannot check for uncommitted changes. Holding deletes all files in the folder. It can’t be undone. The branch {branch} stays."
        );
    }
    let reason = match (submodules, uncommitted) {
        (true, true) => "This worktree contains submodules and has uncommitted changes. Holding discards those changes and deletes it and its submodules.".to_owned(),
        (true, false) => "This worktree contains submodules. Holding deletes it and its submodules, with any uncommitted changes inside them.".to_owned(),
        (false, true) => "This worktree has uncommitted changes. Holding discards those changes.".to_owned(),
        (false, false) => format!(
            "The Daemon asked for confirmation: {}.",
            escape_terminal_text(message)
        ),
    };
    format!(
        "{reason} Ignored files are deleted too. It can’t be undone. The branch {branch} stays."
    )
}

fn archive_failure_text(message: &str, path: &str, branch: &str) -> String {
    let (path, branch) = (escape_terminal_text(path), escape_terminal_text(branch));
    let shown = escape_terminal_text(message);
    if message.starts_with("Sessions archived, worktree archive incomplete") {
        format!(
            "Sessions are archived and keep their history. The worktree archive is incomplete for {path}: {shown}. The branch {branch} stays. Use Delete… again to retry cleanup."
        )
    } else if message.contains("archive cancelled") {
        format!(
            "Archive cancelled. The worktree {path} and its sessions stay on disk. The branch {branch} stays."
        )
    } else if message.contains("confirmation required") {
        format!(
            "Archive refused: {shown}. The worktree {path} and its sessions stay on disk. The branch {branch} stays."
        )
    } else {
        format!(
            "Archive failed: {shown}. The Client removed no files. Check {path}; the branch {branch} stays."
        )
    }
}

fn workspace_add_confirmation(
    daemon: &DaemonId,
    err: &DaemonClientError,
) -> Option<PendingWorkspaceConfirm> {
    let DaemonClientError::Rpc {
        data: Some(data), ..
    } = err
    else {
        return None;
    };
    let parsed =
        serde_json::from_value::<zaino_protocol::WorkspaceAddErrorData>(data.clone()).ok()?;
    match parsed {
        zaino_protocol::WorkspaceAddErrorData::ConfirmCommonDir {
            common_dir,
            git_dir,
            path,
            reason,
            matches_workspace,
        } => Some(PendingWorkspaceConfirm {
            daemon: daemon.clone(),
            path,
            common_dir,
            git_dir,
            reason,
            matches_workspace,
        }),
    }
}
