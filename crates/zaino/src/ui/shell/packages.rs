//! Skill packages shell actions and async plumbing (`DESIGN.md` §15.2).

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{Context, KeyDownEvent, Window};
use tokio::sync::oneshot;

use crate::daemon_client::DaemonClient;
use crate::model::packages::SkillPackagesViewModel;
use crate::ui::views::skill_packages::{self, DialogField};

use super::ZainoShell;

impl ZainoShell {
    pub(super) fn reload_skill_packages(&mut self, cx: &mut Context<Self>) {
        self.spawn_packages_task(cx, |mut view_model, client| async move {
            view_model.load(&*client).await;
            view_model
        });
    }

    fn spawn_packages_task<F, Fut>(&mut self, cx: &mut Context<Self>, task: F)
    where
        F: FnOnce(SkillPackagesViewModel, Arc<dyn DaemonClient>) -> Fut + Send + 'static,
        Fut: Future<Output = SkillPackagesViewModel> + Send + 'static,
    {
        let Some(client) = self.client.clone() else {
            return;
        };
        let runtime = Arc::clone(&self.tokio_rt);
        let view_model = self.skill_packages.clone();
        let (tx, rx) = oneshot::channel();
        runtime.spawn(async move {
            let view_model = task(view_model, client).await;
            drop(tx.send(view_model));
        });

        cx.spawn(async move |this, cx| {
            if let Ok(view_model) = rx.await {
                drop(this.update(cx, |shell, cx| {
                    shell.skill_packages = view_model;
                    shell.sync_update_hint();
                    cx.notify();
                }));
            }
        })
        .detach();
    }

    fn sync_update_hint(&mut self) {
        self.state.update_count = if self.skill_packages.update_count > 0 {
            Some(self.skill_packages.update_count)
        } else {
            None
        };
    }

    pub(crate) fn packages_open_dialog(&mut self, cx: &mut Context<Self>) {
        self.skill_packages.open_add_dialog();
        cx.notify();
    }

    pub(crate) fn packages_close_dialog(&mut self, cx: &mut Context<Self>) {
        self.skill_packages.close_add_dialog();
        cx.notify();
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
            "escape" => {
                self.skill_packages.close_add_dialog();
                cx.notify();
                return;
            }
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

        if event.keystroke.modifiers.control || event.keystroke.modifiers.platform {
            return;
        }
        if let Some(text) = event.keystroke.key_char.as_deref()
            && !text.is_empty()
            && !text.chars().any(char::is_control)
        {
            match field {
                DialogField::Repo => self.skill_packages.append_dialog_repo(text),
                DialogField::GitRef => self.skill_packages.append_dialog_ref(text),
            }
            cx.notify();
        }
    }

    pub(crate) fn packages_discover(&mut self, cx: &mut Context<Self>) {
        self.spawn_packages_task(cx, |mut view_model, client| async move {
            view_model.discover(&*client).await;
            view_model
        });
    }

    pub(crate) fn packages_toggle_skill(&mut self, name: &str, cx: &mut Context<Self>) {
        self.skill_packages.toggle_discovered_skill(name);
        cx.notify();
    }

    pub(crate) fn packages_install(&mut self, cx: &mut Context<Self>) {
        self.spawn_packages_task(cx, |mut view_model, client| async move {
            view_model.install_selected(&*client).await;
            view_model
        });
    }

    pub(crate) fn packages_check_updates(&mut self, cx: &mut Context<Self>) {
        self.spawn_packages_task(cx, |mut view_model, client| async move {
            view_model.check_updates(&*client).await;
            view_model
        });
    }

    pub(crate) fn packages_update(&mut self, name: &str, cx: &mut Context<Self>) {
        let name = name.to_owned();
        self.spawn_packages_task(cx, move |mut view_model, client| async move {
            view_model.update_package(&*client, &name).await;
            view_model
        });
    }

    pub(crate) fn packages_write_conflict_markers(&mut self, name: &str, cx: &mut Context<Self>) {
        let name = name.to_owned();
        self.spawn_packages_task(cx, move |mut view_model, client| async move {
            view_model.write_conflict_markers(&*client, &name).await;
            view_model
        });
    }

    pub(crate) fn packages_remove(&mut self, name: &str, cx: &mut Context<Self>) {
        let name = name.to_owned();
        self.spawn_packages_task(cx, move |mut view_model, client| async move {
            view_model.remove_package(&*client, &name).await;
            view_model
        });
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
        let runtime = Arc::clone(&self.tokio_rt);
        runtime.spawn(async move {
            match client.daemon_status().await {
                Ok(status) => {
                    let path = PathBuf::from(status.store_root).join(&file);
                    let outcome =
                        tokio::task::spawn_blocking(move || skill_packages::open_in_editor(&path))
                            .await;
                    match outcome {
                        Ok(Ok(())) => {}
                        Ok(Err(err)) => {
                            tracing::warn!(
                                error = %err,
                                file,
                                "failed to open conflict file in editor"
                            );
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, file, "editor task failed");
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(error = %err, "failed to resolve Store root for editor");
                }
            }
        });
        cx.notify();
    }
}
