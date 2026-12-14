//! Skill packages shell actions and async plumbing (`DESIGN.md` §15.2).

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use gpui::{Context, KeyDownEvent, Window};
use tokio::sync::oneshot;

use crate::model::AddDialogPhase;
use crate::model::packages::SkillPackagesViewModel;
use crate::ui::text_input::{select_all, take_selection, text_from_key_down};
use crate::ui::views::skill_packages::DialogField;

use super::ZainoShell;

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
            move |view_model| view_model.fail_load(generation),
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
        if select_all(
            &event.keystroke,
            self.package_field_focus(field),
            window,
            cx,
        ) {
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if event.keystroke.key == "backspace" {
            if !self.clear_selected_package_field(field, cx) {
                match field {
                    DialogField::Repo => self.skill_packages.backspace_dialog_repo(),
                    DialogField::GitRef => self.skill_packages.backspace_dialog_ref(),
                }
            }
            cx.notify();
            return;
        }

        if (event.keystroke.modifiers.control || event.keystroke.modifiers.platform)
            && !event.keystroke.modifiers.alt
            && event.keystroke.key == "v"
        {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                self.packages_insert_text(field, &text, cx);
            }
            cx.stop_propagation();
            return;
        }
        if let Some(text) = text_from_key_down(&event.keystroke) {
            self.packages_insert_text(field, text, cx);
        }
    }

    pub(crate) fn packages_insert_text(
        &mut self,
        field: DialogField,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        let text: String = text.chars().filter(|ch| !ch.is_control()).collect();
        if text.is_empty() {
            return;
        }
        self.clear_selected_package_field(field, cx);
        match field {
            DialogField::Repo => self.skill_packages.append_dialog_repo(&text),
            DialogField::GitRef => self.skill_packages.append_dialog_ref(&text),
        }
        cx.notify();
    }

    fn package_field_focus(&self, field: DialogField) -> &gpui::FocusHandle {
        match field {
            DialogField::Repo => &self.packages_focus.dialog_repo,
            DialogField::GitRef => &self.packages_focus.dialog_ref,
        }
    }

    fn clear_selected_package_field(&mut self, field: DialogField, cx: &mut Context<Self>) -> bool {
        if !take_selection(self.package_field_focus(field), cx) {
            return false;
        }
        self.skill_packages.clear_dialog_field(match field {
            DialogField::Repo => |dialog| &mut dialog.repo,
            DialogField::GitRef => |dialog| &mut dialog.git_ref,
        });
        true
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
                Ok(status) => {
                    crate::editor::launch_store_file(
                        &template,
                        status.store_root.into(),
                        fetch_file,
                    )
                    .await
                }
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
    use super::*;
    use gpui::TestAppContext;
    use zaino_protocol::{DiscoveredSkillDto, PackagesChangedNotification, PackagesDiscoverResult};

    use crate::assets::FontFamilies;
    use crate::daemon_client::{
        DaemonClient, DaemonClientError, DaemonNotification, MockDaemonClient,
    };
    use crate::model::{ConnectionState, NavRoute, SidebarItem};

    #[gpui::test]
    async fn tab_traverses_the_shell_in_visual_order(app: &mut TestAppContext) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("runtime"),
        );
        let mock = Arc::new(MockDaemonClient::new());
        let init = mock.initialize().await.expect("mock initialization");
        let window = app.add_window(|_, cx| {
            let fonts = FontFamilies {
                ui: ".SystemUIFont".into(),
                mono: ".SystemUIFont".into(),
            };
            let mut shell = ZainoShell::new_with_client(rt, fonts, mock, init, cx);
            shell.state.route = NavRoute::SkillPackages;
            shell
        });
        let press = |app: &mut TestAppContext, key, expected| {
            app.simulate_keystrokes(window.into(), key);
            app.update(|cx| {
                window.update(cx, |shell, window, _| {
                    assert_eq!(shell.sidebar_focus.focused_item(window), expected, "{key}");
                })
            })
            .expect("inspect sidebar focus");
        };
        app.run_until_parked();
        press(app, "tab", Some(SidebarItem::AgentConfig));
        press(app, "tab", Some(SidebarItem::SkillPackages));
        press(app, "tab", Some(SidebarItem::SyncRow));
        press(app, "shift-tab", Some(SidebarItem::SkillPackages));
        press(app, "tab tab", Some(SidebarItem::Settings));
        press(app, "tab", None);
        app.simulate_keystrokes(window.into(), "enter");
        app.update(|cx| {
            gpui::AnyWindowHandle::from(window).update(cx, |_, window, cx| {
                window.dispatch_event(
                    gpui::PlatformInput::KeyUp(gpui::KeyUpEvent {
                        keystroke: gpui::Keystroke::parse("enter").expect("Enter key"),
                    }),
                    cx,
                );
            })
        })
        .expect("release Enter");
        app.update(|cx| {
            window.update(cx, |shell, window, cx| {
                assert!(shell.packages_focus.dialog_repo.is_focused(window));
                shell.packages_close_dialog(cx);
                shell.connection = ConnectionState::Offline {
                    reason: "Disconnected".into(),
                };
                shell.retry_focus_pending = true;
                cx.notify();
            })
        })
        .expect("switch to offline screen");
        app.run_until_parked();
        press(app, "tab", Some(SidebarItem::AgentConfig));
        press(app, "shift-tab", None);
        app.update(|cx| {
            window.update(cx, |shell, window, _| {
                assert!(shell.retry_focus.is_focused(window));
            })
        })
        .expect("inspect Retry focus");
        press(app, "tab", Some(SidebarItem::AgentConfig));
    }

    #[gpui::test]
    async fn package_rpc_completions_keep_the_edited_field_focused(app: &mut TestAppContext) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("runtime"),
        );
        let mock = Arc::new(MockDaemonClient::new());
        let init = mock.initialize().await.expect("mock initialization");
        let window = app.add_window(|_, cx| {
            let fonts = FontFamilies {
                ui: ".SystemUIFont".into(),
                mono: ".SystemUIFont".into(),
            };
            let mut shell = ZainoShell::new_with_client(rt.clone(), fonts, mock.clone(), init, cx);
            shell.state.route = NavRoute::SkillPackages;
            shell
        });
        let update =
            |app: &TestAppContext,
             action: fn(&mut ZainoShell, &mut gpui::Window, &mut Context<ZainoShell>)| {
                app.update(|cx| window.update(cx, action))
                    .expect("update package window");
            };
        let assert_state = |app: &TestAppContext, discovering, loading, git_ref: &str| {
            app.update(|cx| {
                window.update(cx, |shell, window, _| {
                    assert!(
                        shell.packages_focus.dialog_ref.is_focused(window),
                        "ref field lost focus"
                    );
                    assert!(!shell.packages_focus.dialog_repo.is_focused(window));
                    let model = &shell.skill_packages;
                    let dialog = model.add_dialog.as_ref().expect("dialog is open");
                    assert_eq!(dialog.repo, "https://github.com/acme/plugins.git");
                    assert_eq!(dialog.git_ref, git_ref);
                    assert_eq!(
                        matches!(dialog.phase, AddDialogPhase::Discovering),
                        discovering
                    );
                    assert_eq!(model.is_loading(), loading);
                    assert_eq!(model.is_busy(), discovering);
                    assert!(!model.checking && !model.installing && !model.editor_launching);
                    assert!(dialog.error.is_none());
                })
            })
            .expect("inspect package window");
        };
        let run_rpc_tasks = |remaining| {
            rt.block_on(async {
                for _ in 0..100 {
                    tokio::task::yield_now().await;
                    if rt.metrics().num_alive_tasks() == remaining {
                        return;
                    }
                }
                assert_eq!(
                    rt.metrics().num_alive_tasks(),
                    remaining,
                    "pending RPC tasks"
                );
            });
        };

        update(app, |shell, window, cx| {
            shell.packages_open_dialog(window, cx);
            shell.packages_insert_text(
                DialogField::Repo,
                "https://github.com/acme/plugins.git",
                cx,
            );
        });
        app.run_until_parked();
        app.simulate_keystrokes(window.into(), "shift-tab");
        app.update(|cx| {
            window.update(cx, |shell, window, _| {
                assert!(shell.packages_focus.footer_last.is_focused(window));
            })
        })
        .expect("inspect dialog wrap");
        app.simulate_keystrokes(window.into(), "tab tab");
        assert_state(app, false, false, "");

        let old = mock.hold_packages_discover();
        update(app, |shell, _, cx| shell.packages_discover(cx));
        run_rpc_tasks(1);
        assert_state(app, true, false, "");

        let load = mock.hold_packages_list();
        mock.emit_notification(DaemonNotification::PackagesChanged(
            PackagesChangedNotification {
                reason: "add".to_owned(),
            },
        ));
        app.run_until_parked();
        run_rpc_tasks(2);
        assert_state(app, true, true, "");

        update(app, |shell, _, cx| {
            shell.packages_insert_text(DialogField::GitRef, "main", cx);
        });
        assert_state(app, false, true, "main");
        let current = mock.hold_packages_discover();
        update(app, |shell, _, cx| shell.packages_discover(cx));
        run_rpc_tasks(3);
        assert_state(app, true, true, "main");

        current
            .send(Ok(PackagesDiscoverResult {
                repo: "https://github.com/acme/plugins.git".to_owned(),
                commit: "current-commit".to_owned(),
                skills: vec![DiscoveredSkillDto {
                    name: "current-skill".to_owned(),
                    rel_path: "skills/current-skill".to_owned(),
                    license: None,
                }],
            }))
            .expect("release replacement discovery");
        run_rpc_tasks(2);
        app.run_until_parked();
        assert_state(app, false, true, "main");
        update(app, |shell, _, _| {
            assert!(matches!(
                shell.skill_packages.add_dialog.as_ref().map(|dialog| &dialog.phase),
                Some(AddDialogPhase::Discovered { commit, .. }) if commit == "current-commit"
            ));
        });

        update(app, |shell, _, cx| {
            shell.packages_insert_text(DialogField::GitRef, "-", cx);
        });
        app.run_until_parked();
        app.simulate_input(window.into(), "final");
        assert_state(app, false, true, "main-final");
        load.send(Err(DaemonClientError::Transport {
            detail: "reload failed".to_owned(),
        }))
        .expect("release list");
        run_rpc_tasks(1);
        app.run_until_parked();
        assert_state(app, false, false, "main-final");

        old.send(Err(DaemonClientError::Transport {
            detail: "stale discovery failed".to_owned(),
        }))
        .expect("release stale discovery");
        run_rpc_tasks(0);
        app.run_until_parked();
        assert_state(app, false, false, "main-final");
        update(app, |shell, _, _| {
            assert!(
                shell
                    .skill_packages
                    .load_error
                    .as_deref()
                    .is_some_and(|error| error.contains("reload failed"))
            );
        });
    }
}
