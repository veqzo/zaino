//! Skill packages shell actions and async plumbing (`DESIGN.md` §15.2).

use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::{Context, KeyDownEvent, Window};
use tokio::sync::oneshot;

use crate::model::AddDialogPhase;
use crate::model::packages::SkillPackagesViewModel;
use crate::ui::text_input::is_text_keystroke;
use crate::ui::views::skill_packages::DialogField;

use super::ZainoShell;

fn store_file_path(store_root: &str, fetch_file: &str) -> Option<PathBuf> {
    // Defence in depth: the joined path is absolute, but never pass a leading flag as a file.
    if fetch_file.starts_with('-') {
        return None;
    }
    let relative = Path::new(fetch_file);
    if relative.components().next().is_none()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return None;
    }
    let path = PathBuf::from(store_root).join(relative);
    path.is_absolute().then_some(path)
}

impl ZainoShell {
    pub(super) fn reload_skill_packages(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let generation = self.skill_packages.begin_load();
        let future = async move { SkillPackagesViewModel::fetch_packages(&*client).await };
        self.spawn_packages_op(
            cx,
            future,
            move |view_model, result| {
                view_model.apply_load_result(generation, result);
            },
            SkillPackagesViewModel::fail_load,
        );
    }

    fn spawn_packages_op<T, Fut, Apply, Lost>(
        &mut self,
        cx: &mut Context<Self>,
        future: Fut,
        apply: Apply,
        on_lost: Lost,
    ) where
        T: Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
        Apply: FnOnce(&mut SkillPackagesViewModel, T) + 'static,
        Lost: FnOnce(&mut SkillPackagesViewModel) + 'static,
    {
        let runtime = Arc::clone(&self.tokio_rt);
        let (tx, rx) = oneshot::channel();
        runtime.spawn(async move {
            drop(tx.send(future.await));
        });

        cx.spawn(async move |this, cx| {
            let outcome = rx.await;
            drop(this.update(cx, |shell, cx| {
                let toast_id = shell.skill_packages.toast_id();
                match outcome {
                    Ok(result) => apply(&mut shell.skill_packages, result),
                    Err(_) => on_lost(&mut shell.skill_packages),
                }
                shell.sync_update_hint();
                if shell.skill_packages.toast_id() != toast_id
                    && shell.skill_packages.toast().is_some()
                {
                    Self::schedule_packages_toast_clear(shell.skill_packages.toast_id(), cx);
                }
                cx.notify();
            }));
        })
        .detach();
    }

    fn schedule_packages_toast_clear(toast_id: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(2200))
                .await;
            drop(this.update(cx, |shell, cx| {
                if shell.skill_packages.toast_id() == toast_id {
                    shell.skill_packages.clear_toast();
                    cx.notify();
                }
            }));
        })
        .detach();
    }

    fn sync_update_hint(&mut self) {
        self.skill_packages.apply_sidebar_hint(&mut self.state);
    }

    pub(crate) fn packages_open_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.skill_packages.open_add_dialog();
        window.focus(&self.packages_focus.dialog_repo, cx);
        cx.notify();
    }

    pub(crate) fn packages_close_dialog(&mut self, cx: &mut Context<Self>) {
        self.skill_packages.close_add_dialog();
        cx.notify();
    }

    pub(super) fn packages_dialog_enter(&mut self, cx: &mut Context<Self>) {
        let phase = self
            .skill_packages
            .add_dialog
            .as_ref()
            .map(|dialog| dialog.phase.clone());
        match phase {
            Some(AddDialogPhase::Editing) => self.packages_discover(cx),
            Some(AddDialogPhase::Discovered { .. }) if self.skill_packages.can_install() => {
                self.packages_install(cx);
            }
            _ => {}
        }
    }

    pub(crate) fn packages_dialog_key(
        &mut self,
        field: DialogField,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.skill_packages.add_dialog.is_none() {
            return;
        }

        match event.keystroke.key.as_str() {
            "tab" => {
                let target = match field {
                    DialogField::Repo => self.packages_focus.dialog_ref.clone(),
                    DialogField::GitRef => self.packages_focus.dialog_repo.clone(),
                };
                window.focus(&target, cx);
                cx.notify();
                return;
            }
            "backspace" => {
                match field {
                    DialogField::Repo => self.skill_packages.backspace_dialog_repo(),
                    DialogField::GitRef => self.skill_packages.backspace_dialog_ref(),
                }
                cx.notify();
                return;
            }
            _ => {}
        }

        if (event.keystroke.modifiers.control || event.keystroke.modifiers.platform)
            && !event.keystroke.modifiers.alt
            && event.keystroke.key == "v"
        {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                let cleaned: String = text.chars().filter(|ch| !ch.is_control()).collect();
                if !cleaned.is_empty() {
                    match field {
                        DialogField::Repo => self.skill_packages.append_dialog_repo(&cleaned),
                        DialogField::GitRef => self.skill_packages.append_dialog_ref(&cleaned),
                    }
                    cx.notify();
                }
            }
            return;
        }
        if is_text_keystroke(&event.keystroke)
            && let Some(text) = event.keystroke.key_char.as_deref()
        {
            match field {
                DialogField::Repo => self.skill_packages.append_dialog_repo(text),
                DialogField::GitRef => self.skill_packages.append_dialog_ref(text),
            }
            cx.notify();
        }
    }

    pub(crate) fn packages_discover(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(request) = self.skill_packages.begin_discover() else {
            return;
        };
        let generation = request.generation;
        let future =
            async move { SkillPackagesViewModel::fetch_discover(&*client, &request).await };
        self.spawn_packages_op(
            cx,
            future,
            move |view_model, result| {
                view_model.apply_discover_result(generation, result);
            },
            move |view_model| view_model.fail_discover(generation),
        );
    }

    pub(crate) fn packages_toggle_skill(&mut self, name: &str, cx: &mut Context<Self>) {
        self.skill_packages.toggle_discovered_skill(name);
        cx.notify();
    }

    pub(crate) fn packages_install(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(params) = self.skill_packages.begin_install() else {
            return;
        };
        let future = async move { SkillPackagesViewModel::fetch_add(&*client, params).await };
        self.spawn_packages_op(
            cx,
            future,
            |view_model, result| {
                view_model.apply_install_result(result);
            },
            SkillPackagesViewModel::fail_install,
        );
    }

    pub(crate) fn packages_check_updates(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if !self.skill_packages.begin_check_updates() {
            return;
        }
        let future = async move { SkillPackagesViewModel::fetch_check_updates(&*client).await };
        self.spawn_packages_op(
            cx,
            future,
            |view_model, result| {
                view_model.apply_check_updates_result(result);
            },
            SkillPackagesViewModel::fail_check_updates,
        );
    }

    pub(crate) fn packages_update(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let name = name.to_owned();
        if !self.skill_packages.begin_update(&name) {
            return;
        }
        let fetch_name = name.clone();
        let apply_name = name.clone();
        let lost_name = name;
        let future =
            async move { SkillPackagesViewModel::fetch_update(&*client, &fetch_name, false).await };
        self.spawn_packages_op(
            cx,
            future,
            move |view_model, result| {
                view_model.apply_update_result(&apply_name, result, false);
            },
            move |view_model| view_model.fail_update(&lost_name),
        );
    }

    pub(crate) fn packages_write_conflict_markers(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let name = name.to_owned();
        if !self.skill_packages.begin_update(&name) {
            return;
        }
        let fetch_name = name.clone();
        let apply_name = name.clone();
        let lost_name = name;
        let future =
            async move { SkillPackagesViewModel::fetch_update(&*client, &fetch_name, true).await };
        self.spawn_packages_op(
            cx,
            future,
            move |view_model, result| {
                view_model.apply_update_result(&apply_name, result, true);
            },
            move |view_model| view_model.fail_update(&lost_name),
        );
    }

    pub(crate) fn packages_remove(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let name = name.to_owned();
        if !self.skill_packages.begin_remove(&name) {
            return;
        }
        let fetch_name = name.clone();
        let apply_name = name.clone();
        let lost_name = name;
        let future =
            async move { SkillPackagesViewModel::fetch_remove(&*client, &fetch_name).await };
        self.spawn_packages_op(
            cx,
            future,
            move |view_model, result| {
                view_model.apply_remove_result(&apply_name, result);
            },
            move |view_model| view_model.fail_remove(&lost_name),
        );
    }

    pub(crate) fn packages_dismiss_conflict(&mut self, name: &str, cx: &mut Context<Self>) {
        self.skill_packages.dismiss_conflict(name);
        cx.notify();
    }

    pub(crate) fn packages_open_skill(&mut self, store_path: &str, cx: &mut Context<Self>) {
        self.state.open_store_file(store_path);
        cx.notify();
    }

    pub(crate) fn packages_open_conflict_in_editor(
        &mut self,
        file: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = file else {
            return;
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        if !self.skill_packages.begin_editor_launch() {
            return;
        }
        let template = self.settings_page.read(cx).editor_template();
        let fetch_file = file.clone();
        let future = async move {
            match client.daemon_status().await {
                Ok(status) => match store_file_path(&status.store_root, &fetch_file) {
                    Some(path) => {
                        crate::editor::launch(&template, &path.to_string_lossy(), None, None)
                            .map_err(|err| err.to_string())
                    }
                    None => Err("package file is not a Store-relative path".to_owned()),
                },
                Err(err) => Err(err.to_string()),
            }
        };
        self.spawn_packages_op(
            cx,
            future,
            move |view_model, result| {
                view_model.apply_editor_result(&file, result);
            },
            SkillPackagesViewModel::fail_editor_launch,
        );
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::store_file_path;

    #[test]
    fn editor_paths_must_be_store_relative_and_normal() {
        let root = std::env::temp_dir();
        let root_text = root.to_string_lossy();
        assert_eq!(
            store_file_path(&root_text, "skills/alpha/SKILL.md"),
            Some(root.join("skills/alpha/SKILL.md"))
        );
        assert!(store_file_path(&root_text, "/etc/passwd").is_none());
        assert!(store_file_path(&root_text, "../escape.md").is_none());
        assert!(store_file_path(&root_text, "skills/../../escape.md").is_none());
        assert!(store_file_path(&root_text, "-rf").is_none());
        assert!(store_file_path(&root_text, "").is_none());
        assert!(store_file_path("relative-store", "skills/alpha/SKILL.md").is_none());
    }
}
