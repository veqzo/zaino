use super::{Arc, Context, SettingsPage, daemon_error_message};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ScriptFinished {
    pub(super) exit_code: Option<i32>,
    pub(super) error: Option<String>,
}

/// Finished script runs kept on the page. Running ones are always kept.
const FINISHED_SCRIPT_RUNS: usize = 5;

#[derive(Debug, Clone)]
pub(super) struct ScriptRunView {
    pub(super) operation_id: String,
    pub(super) workspace_id: String,
    pub(super) script: zaino_protocol::WorkspaceScript,
    pub(super) output: String,
    pub(super) finished: Option<ScriptFinished>,
    pub(super) cancel_requested: bool,
    pub(super) cancel_error: Option<String>,
    /// Scroll position of the output box.
    pub(super) scroll: gpui::ScrollHandle,
}

impl SettingsPage {
    /// Returns the exit code of the latest finished Workspace script.
    #[cfg(test)]
    pub(crate) fn script_finished_exit_code(&self) -> Option<i32> {
        self.script_runs
            .iter()
            .rev()
            .find_map(|run| run.finished.as_ref()?.exit_code)
    }

    /// Applies one `script.output` notification to the card of its operation.
    pub(crate) fn apply_script_output(
        &mut self,
        notification: zaino_protocol::ScriptOutputNotification,
        cx: &mut Context<Self>,
    ) {
        let index = self
            .script_runs
            .iter()
            .position(|run| run.operation_id == notification.operation_id)
            .unwrap_or_else(|| {
                self.script_runs.push(ScriptRunView {
                    operation_id: notification.operation_id.clone(),
                    workspace_id: notification.workspace_id.clone(),
                    script: notification.script,
                    output: String::new(),
                    finished: None,
                    cancel_requested: false,
                    cancel_error: None,
                    scroll: gpui::ScrollHandle::new(),
                });
                self.script_runs.len() - 1
            });
        let Some(view) = self.script_runs.get_mut(index) else {
            return;
        };
        view.workspace_id.clone_from(&notification.workspace_id);
        view.script = notification.script;
        match notification.event {
            zaino_protocol::ScriptOutputEvent::Started => {}
            zaino_protocol::ScriptOutputEvent::Stdout { text }
            | zaino_protocol::ScriptOutputEvent::Stderr { text } => {
                // Follow the end unless the developer scrolled up.
                let at_end = view.scroll.offset().y <= gpui::px(1.0) - view.scroll.max_offset().y;
                append_script_output(&mut view.output, &text);
                if at_end {
                    view.scroll.scroll_to_bottom();
                }
            }
            zaino_protocol::ScriptOutputEvent::Finished { exit_code, error } => {
                view.finished = Some(ScriptFinished { exit_code, error });
                view.cancel_requested = false;
                self.drop_old_script_runs();
            }
        }
        cx.notify();
    }

    fn drop_old_script_runs(&mut self) {
        let finished = self
            .script_runs
            .iter()
            .filter(|run| run.finished.is_some())
            .count();
        let mut excess = finished.saturating_sub(FINISHED_SCRIPT_RUNS);
        self.script_runs.retain(|run| {
            let drop_run = excess > 0 && run.finished.is_some();
            if drop_run {
                excess -= 1;
            }
            !drop_run
        });
    }

    fn script_run_mut(&mut self, operation_id: &str) -> Option<&mut ScriptRunView> {
        self.script_runs
            .iter_mut()
            .find(|run| run.operation_id == operation_id)
    }

    /// Requests cancellation of one Workspace script operation.
    pub(crate) fn cancel_script(&mut self, operation_id: &str, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(run) = self.script_run_mut(operation_id) else {
            return;
        };
        if run.finished.is_some() || run.cancel_requested {
            return;
        }
        run.cancel_requested = true;
        run.cancel_error = None;
        let operation_id = run.operation_id.clone();
        let target = client.clone();
        let params = zaino_protocol::WorkspaceOperation {
            operation_id: operation_id.clone(),
        };
        let task = self
            .rt
            .spawn(async move { target.workspace_cancel_operation(params).await });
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
                if let Some(run) = page.script_run_mut(&operation_id) {
                    match result {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            run.cancel_requested = false;
                            run.cancel_error = Some(daemon_error_message(&error));
                        }
                        Err(error) => {
                            run.cancel_requested = false;
                            run.cancel_error =
                                Some(format!("Workspace cancel task stopped: {error}"));
                        }
                    }
                    cx.notify();
                }
            }));
        })
        .detach();
    }
}

fn append_script_output(output: &mut String, text: &str) {
    const LIMIT: usize = 64 * 1024;
    if text.len() >= LIMIT {
        let start = text.len() - LIMIT;
        let start = text.floor_char_boundary(start);
        output.clear();
        output.push_str(&text[start..]);
        return;
    }
    output.push_str(text);
    if output.len() > LIMIT {
        let mut start = output.len() - LIMIT;
        while !output.is_char_boundary(start) {
            start += 1;
        }
        output.drain(..start);
    }
}
