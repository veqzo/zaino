//! The Skill packages page view, its dialog view and their actions (`DESIGN.md` §15.2).

use std::future::Future;
use std::sync::Arc;

use gpui::{
    Context, Entity, EntityId, EventEmitter, IntoElement, ParentElement as _, Render, Styled as _,
    WeakEntity, Window, div,
};
use tokio::runtime::Runtime;
use tokio::sync::oneshot;

use crate::assets::FontFamilies;
use crate::daemon_client::DaemonClient;
use crate::model::AddDialogPhase;
use crate::model::packages::SkillPackagesViewModel;
use crate::ui::views::SettingsPage;
use crate::ui::views::skill_packages::{DialogField, SkillPackagesFocus};

use super::ZainoShell;

/// What the shell must do for the page.
pub(crate) enum PackagesEvent {
    /// The package list or the update count changed.
    Changed,
    Toast {
        text: String,
        is_error: bool,
    },
    OpenSkill(String),
}

/// The Skill packages page. It owns the package model and the dialog focus.
pub(crate) struct SkillPackagesPage {
    pub(super) model: SkillPackagesViewModel,
    pub(super) focus: SkillPackagesFocus,
    pub(super) client: Option<Arc<dyn DaemonClient>>,
    fonts: FontFamilies,
    runtime: Arc<Runtime>,
    settings: Entity<SettingsPage>,
    dialog_view: Option<EntityId>,
}

impl EventEmitter<PackagesEvent> for SkillPackagesPage {}

impl SkillPackagesPage {
    pub(super) fn new(
        runtime: Arc<Runtime>,
        fonts: FontFamilies,
        settings: Entity<SettingsPage>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            model: SkillPackagesViewModel::new(),
            focus: SkillPackagesFocus::new(cx),
            client: None,
            fonts,
            runtime,
            settings,
            dialog_view: None,
        }
    }

    pub(super) fn set_dialog_view(&mut self, view: EntityId) {
        self.dialog_view = Some(view);
    }
}

impl Render for SkillPackagesPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::ui::count_render!(crate::ui::redraw_budget::View::SkillPackages);
        crate::ui::views::skill_packages::render_skill_packages_page(
            &self.model,
            &self.fonts,
            window,
            cx,
        )
    }
}

pub(super) struct PackageDialogView {
    page: WeakEntity<SkillPackagesPage>,
}

impl PackageDialogView {
    pub(super) fn new(page: WeakEntity<SkillPackagesPage>) -> Self {
        Self { page }
    }
}

impl Render for PackageDialogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dialog = self
            .page
            .update(cx, |page, cx| page.render_dialog(window, cx))
            .ok()
            .flatten();
        div().relative().size_full().children(dialog)
    }
}

impl ZainoShell {
    pub(super) fn reload_skill_packages(&mut self, cx: &mut Context<Self>) {
        self.packages.update(cx, SkillPackagesPage::reload);
    }

    pub(super) fn handle_packages_event(
        &mut self,
        page: &Entity<SkillPackagesPage>,
        event: &PackagesEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            PackagesEvent::Changed => {
                page.read(cx).model.apply_sidebar_hint(&mut self.state);
            }
            PackagesEvent::Toast { text, is_error } => {
                self.show_toast(text.clone(), *is_error, cx);
            }
            PackagesEvent::OpenSkill(path) => self.state.open_store_file(path),
        }
        cx.notify();
    }
}

impl SkillPackagesPage {
    fn notify_dialog(&self, cx: &mut Context<Self>) {
        if let Some(view) = self.dialog_view {
            gpui::App::notify(cx, view);
        }
    }

    fn render_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let view_id = self.dialog_view?;
        let dialog = crate::ui::views::skill_packages::render_add_dialog(
            &self.model,
            &self.fonts,
            &self.focus,
            view_id,
            window,
            cx,
        )?;
        crate::ui::count_render!(crate::ui::redraw_budget::View::PackageDialog);
        Some(dialog.into_any_element())
    }

    pub(super) fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let generation = self.model.begin_load();
        cx.notify();
        let future = async move { SkillPackagesViewModel::fetch_packages(&*client).await };
        self.spawn_packages_op(
            cx,
            future,
            move |view_model, result, _cx| {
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
        Apply: FnOnce(&mut SkillPackagesViewModel, T, &mut Context<Self>) + 'static,
        Lost: FnOnce(&mut SkillPackagesViewModel) + 'static,
    {
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel();
        runtime.spawn(async move {
            drop(tx.send(future.await));
        });

        cx.spawn(async move |this, cx| {
            let outcome = rx.await;
            drop(this.update(cx, |page, cx| {
                let toast_id = page.model.toast_id();
                match outcome {
                    Ok(result) => apply(&mut page.model, result, cx),
                    Err(_) => on_lost(&mut page.model),
                }
                if page.model.toast_id() != toast_id
                    && let Some(toast) = page.model.toast().cloned()
                {
                    page.model.clear_toast();
                    cx.emit(PackagesEvent::Toast {
                        text: toast.text,
                        is_error: toast.is_error,
                    });
                }
                cx.emit(PackagesEvent::Changed);
                page.notify_dialog(cx);
                cx.notify();
            }));
        })
        .detach();
    }

    pub(crate) fn packages_open_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.open_add_dialog();
        window.focus(&self.focus.dialog_repo, cx);
        self.notify_dialog(cx);
    }

    pub(crate) fn packages_close_dialog(&mut self, cx: &mut Context<Self>) {
        self.model.close_add_dialog();
        self.notify_dialog(cx);
    }

    pub(crate) fn packages_dialog_enter(&mut self, cx: &mut Context<Self>) {
        let phase = self
            .model
            .add_dialog
            .as_ref()
            .map(|dialog| dialog.phase.clone());
        match phase {
            Some(AddDialogPhase::Editing) => self.packages_discover(cx),
            Some(AddDialogPhase::Discovered { .. }) if self.model.can_install() => {
                self.packages_install(cx);
            }
            _ => {}
        }
        self.notify_dialog(cx);
    }

    pub(crate) fn packages_set_text(
        &mut self,
        field: DialogField,
        text: String,
        cx: &mut Context<Self>,
    ) {
        self.model.set_dialog_field(
            match field {
                DialogField::Repo => |dialog| &mut dialog.repo,
                DialogField::GitRef => |dialog| &mut dialog.git_ref,
            },
            text,
        );
        self.notify_dialog(cx);
    }

    pub(crate) fn packages_discover(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(request) = self.model.begin_discover() else {
            self.notify_dialog(cx);
            return;
        };
        self.notify_dialog(cx);
        let generation = request.generation;
        let future =
            async move { SkillPackagesViewModel::fetch_discover(&*client, &request).await };
        self.spawn_packages_op(
            cx,
            future,
            move |view_model, result, _cx| {
                view_model.apply_discover_result(generation, result);
            },
            move |view_model| view_model.fail_discover(generation),
        );
    }

    pub(crate) fn packages_toggle_skill(&mut self, name: &str, cx: &mut Context<Self>) {
        self.model.toggle_discovered_skill(name);
        self.notify_dialog(cx);
    }

    pub(crate) fn packages_install(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(params) = self.model.begin_install() else {
            self.notify_dialog(cx);
            return;
        };
        self.notify_dialog(cx);
        let future = async move { SkillPackagesViewModel::fetch_add(&*client, params).await };
        self.spawn_packages_op(
            cx,
            future,
            |view_model, result, _cx| {
                view_model.apply_install_result(result);
            },
            SkillPackagesViewModel::fail_install,
        );
    }

    pub(crate) fn packages_check_updates(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if !self.model.begin_check_updates() {
            return;
        }
        cx.notify();
        let future = async move { SkillPackagesViewModel::fetch_check_updates(&*client).await };
        self.spawn_packages_op(
            cx,
            future,
            |view_model, result, _cx| {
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
        if !self.model.begin_update(&name) {
            return;
        }
        cx.notify();
        let fetch_name = name.clone();
        let apply_name = name.clone();
        let lost_name = name;
        let future =
            async move { SkillPackagesViewModel::fetch_update(&*client, &fetch_name, false).await };
        self.spawn_packages_op(
            cx,
            future,
            move |view_model, result, _cx| {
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
        if !self.model.begin_update(&name) {
            return;
        }
        cx.notify();
        let fetch_name = name.clone();
        let apply_name = name.clone();
        let lost_name = name;
        let future =
            async move { SkillPackagesViewModel::fetch_update(&*client, &fetch_name, true).await };
        self.spawn_packages_op(
            cx,
            future,
            move |view_model, result, _cx| {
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
        if !self.model.begin_remove(&name) {
            return;
        }
        cx.notify();
        let fetch_name = name.clone();
        let apply_name = name.clone();
        let lost_name = name;
        let future =
            async move { SkillPackagesViewModel::fetch_remove(&*client, &fetch_name).await };
        self.spawn_packages_op(
            cx,
            future,
            move |view_model, result, _cx| {
                view_model.apply_remove_result(&apply_name, result);
            },
            move |view_model| view_model.fail_remove(&lost_name),
        );
    }

    pub(crate) fn packages_dismiss_conflict(&mut self, name: &str, cx: &mut Context<Self>) {
        self.model.dismiss_conflict(name);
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
        if !self.model.begin_editor_launch() {
            return;
        }
        let editor = self.settings.read(cx).editor();
        let fetch_file = file.clone();
        let future = async move {
            match client.daemon_status().await {
                Ok(status) => {
                    editor
                        .open_store_file(status.store_root.into(), fetch_file)
                        .await
                }
                Err(err) => Err(err.to_string()),
            }
        };
        self.spawn_packages_op(
            cx,
            future,
            move |view_model, result, cx| {
                let result = match result {
                    Ok(crate::editor::EditorLaunch::Url(url)) => {
                        cx.open_url(&url);
                        Ok(())
                    }
                    Ok(crate::editor::EditorLaunch::Opened) => Ok(()),
                    Err(err) => Err(err),
                };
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
    use crate::ui::test_frames::DrawnBounds as _;
    use std::time::Duration;
    use std::time::Instant;

    use gpui::TestBackgroundExecutorExt as _;
    use gpui::{AppContext, FocusHandle, Modifiers, TestAppContext, VisualTestContext, px};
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
        app.run_until_parked_with_frame();
        press(app, "tab", Some(SidebarItem::NewSession));
        press(app, "tab", Some(SidebarItem::Search));
        press(app, "tab", Some(SidebarItem::AgentConfig));
        press(app, "tab", Some(SidebarItem::SkillPackages));
        press(app, "tab", Some(SidebarItem::Lineups));
        press(app, "tab", Some(SidebarItem::Triggers));
        press(app, "tab", Some(SidebarItem::SyncRow));
        press(app, "shift-tab", Some(SidebarItem::Triggers));
        press(app, "tab tab", Some(SidebarItem::Settings));
        press(app, "tab", None);
        app.simulate_keystrokes(window.into(), "enter");
        app.update(|cx| {
            window.update(cx, |shell, window, cx| {
                assert!(shell.packages.read(cx).focus.dialog_repo.is_focused(window));
                shell
                    .packages
                    .update(cx, super::SkillPackagesPage::packages_close_dialog);
                *shell.connection = ConnectionState::Offline {
                    reason: "Disconnected".into(),
                    retry_pending: false,
                };
                shell.retry_focus_pending = true;
                cx.notify();
            })
        })
        .expect("switch to offline screen");
        app.run_until_parked_with_frame();
        // The title bar draws these buttons only where the platform needs them.
        // Read them from the rendered title bar so the test and the title bar
        // cannot disagree about whether they are tab stops.
        let window_buttons: Vec<(&'static str, FocusHandle)> = {
            let mut view = VisualTestContext::from_window(window.into(), app);
            let mut buttons = Vec::new();
            for id in ["window-minimize", "window-maximize", "window-close"] {
                let Some(bounds) = view.drawn_bounds(id) else {
                    continue;
                };
                view.simulate_click(bounds.center(), Modifiers::default());
                let handle = view
                    .update(|window, cx| window.focused(cx))
                    .expect("window button gets focus on click");
                buttons.push((id, handle));
            }
            buttons
        };
        if !window_buttons.is_empty() {
            app.update(|cx| {
                window.update(cx, |shell, window, cx| {
                    window.focus(&shell.root_focus, cx);
                })
            })
            .expect("restore root focus");
        }
        let assert_focused = |app: &mut TestAppContext, label: &str, expected: &FocusHandle| {
            app.update(|cx| {
                window.update(cx, |_, window, cx| {
                    assert_eq!(
                        window.focused(cx).as_ref(),
                        Some(expected),
                        "{label} must have focus"
                    );
                })
            })
            .expect("inspect focus");
        };
        press(app, "tab", Some(SidebarItem::NewSession));
        for (id, handle) in window_buttons.iter().rev() {
            app.simulate_keystrokes(window.into(), "shift-tab");
            assert_focused(app, id, handle);
        }
        press(app, "shift-tab", None);
        app.update(|cx| {
            window.update(cx, |shell, window, _| {
                assert!(shell.retry_focus.is_focused(window));
            })
        })
        .expect("inspect Retry focus");
        for (id, handle) in &window_buttons {
            app.simulate_keystrokes(window.into(), "tab");
            assert_focused(app, id, handle);
        }
        press(app, "tab", Some(SidebarItem::NewSession));
    }

    #[gpui::test]
    #[expect(
        clippy::too_many_lines,
        reason = "This integration test follows one focused field across overlapping RPC completions"
    )]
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
            // Only package RPCs should run on the runtime counted below.
            let settings = cx.new(|cx| crate::ui::views::SettingsPage::new(rt.clone(), None, cx));
            let mut shell = ZainoShell::build(rt.clone(), fonts, settings, cx);
            shell.connection.mark_connected(init);
            shell.set_client(Some(mock.clone()), cx);
            shell.listen_for_daemon_notifications(cx);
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
                window.update(cx, |shell, window, cx| {
                    assert!(
                        shell.packages.read(cx).focus.dialog_ref.is_focused(window),
                        "ref field lost focus"
                    );
                    assert!(!shell.packages.read(cx).focus.dialog_repo.is_focused(window));
                    let model = &shell.packages.read(cx).model;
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
            shell
                .packages
                .update(cx, |page, cx| page.packages_open_dialog(window, cx));
            shell.packages.update(cx, |page, cx| {
                page.packages_set_text(
                    DialogField::Repo,
                    "https://github.com/acme/plugins.git".to_owned(),
                    cx,
                );
            });
        });
        app.run_until_parked_with_frame();
        app.simulate_keystrokes(window.into(), "shift-tab");
        app.update(|cx| {
            window.update(cx, |shell, window, cx| {
                assert!(shell.packages.read(cx).focus.footer_last.is_focused(window));
            })
        })
        .expect("inspect dialog wrap");
        app.simulate_keystrokes(window.into(), "tab tab");
        assert_state(app, false, false, "");

        let old = mock.hold_packages_discover();
        update(app, |shell, _, cx| {
            shell
                .packages
                .update(cx, super::SkillPackagesPage::packages_discover);
        });
        run_rpc_tasks(1);
        assert_state(app, true, false, "");

        let load = mock.hold_packages_list();
        mock.emit_notification(DaemonNotification::PackagesChanged(
            PackagesChangedNotification {
                reason: "add".to_owned(),
            },
        ));
        app.run_until_parked_with_frame();
        run_rpc_tasks(2);
        assert_state(app, true, true, "");

        update(app, |shell, _, cx| {
            shell.packages.update(cx, |page, cx| {
                page.packages_set_text(DialogField::GitRef, "main".to_owned(), cx);
            });
        });
        assert_state(app, false, true, "main");
        let current = mock.hold_packages_discover();
        update(app, |shell, _, cx| {
            shell
                .packages
                .update(cx, super::SkillPackagesPage::packages_discover);
        });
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
        app.run_until_parked_with_frame();
        assert_state(app, false, true, "main");
        update(app, |shell, _, cx| {
            assert!(matches!(
                shell.packages.read(cx).model.add_dialog.as_ref().map(|dialog| &dialog.phase),
                Some(AddDialogPhase::Discovered { commit, .. }) if commit == "current-commit"
            ));
        });

        app.simulate_input(window.into(), "-final");
        assert_state(app, false, true, "main-final");
        load.send(Err(DaemonClientError::Transport {
            detail: "reload failed".to_owned(),
        }))
        .expect("release list");
        run_rpc_tasks(1);
        app.run_until_parked_with_frame();
        assert_state(app, false, false, "main-final");

        old.send(Err(DaemonClientError::Transport {
            detail: "stale discovery failed".to_owned(),
        }))
        .expect("release stale discovery");
        run_rpc_tasks(0);
        app.run_until_parked_with_frame();
        assert_state(app, false, false, "main-final");
        update(app, |shell, _, cx| {
            assert!(
                shell
                    .packages
                    .read(cx)
                    .model
                    .load_error
                    .as_deref()
                    .is_some_and(|error| error.contains("reload failed"))
            );
        });
    }

    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    async fn open_skill_packages(
        app: &mut TestAppContext,
    ) -> (
        Arc<tokio::runtime::Runtime>,
        Arc<MockDaemonClient>,
        gpui::Entity<ZainoShell>,
        gpui::VisualTestContext,
    ) {
        use zaino_protocol::{
            ConfigCategoryKind, PackageListItemDto, PackageSkillPatchDto, PackagesListResult,
            StoreEntrySummary, UpstreamStatusDto,
        };

        let runtime = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("test runtime"),
        );
        let client = Arc::new(MockDaemonClient::new());
        client.set_packages(PackagesListResult {
            packages: vec![PackageListItemDto {
                name: "developer-tools".into(),
                repo: "https://github.com/acme/developer-tools.git".into(),
                git_ref: None,
                commit: "abcdef1234567890abcdef1234567890abcdef12".into(),
                license: Some("MIT".into()),
                skills: vec!["alpha".into()],
                patches: vec![PackageSkillPatchDto {
                    skill: "alpha".into(),
                    added: 2,
                    removed: 1,
                    patch_path: Some("packages/developer-tools/patches/alpha.patch".into()),
                }],
                upstream: UpstreamStatusDto::UpdateAvailable {
                    commit: "cafebabe1234567890abcdef1234567890abcdef".into(),
                },
            }],
        });
        client.set_skill_entries(vec![StoreEntrySummary {
            path: "skills/alpha/SKILL.md".into(),
            category: ConfigCategoryKind::Skills,
            name: "alpha".into(),
            approx_tokens: Some(340),
            drifted: false,
            native_path: None,
            one_to_one: false,
            adopt_into_source: false,
        }]);
        client.set_discover_result(Ok(PackagesDiscoverResult {
            repo: "https://github.com/acme/plugins.git".into(),
            commit: "abcdef1234567890".into(),
            skills: vec![
                DiscoveredSkillDto {
                    name: "alpha".into(),
                    rel_path: "skills/alpha".into(),
                    license: Some("MIT".into()),
                },
                DiscoveredSkillDto {
                    name: "beta".into(),
                    rel_path: "skills/beta".into(),
                    license: None,
                },
            ],
        }));
        let init = client.initialize().await.expect("mock initialization");
        let (shell, mut view) = app.add_window_view(|_, cx| {
            let fonts = FontFamilies {
                ui: ".SystemUIFont".into(),
                mono: ".SystemUIFont".into(),
            };
            ZainoShell::new_with_client(runtime.clone(), fonts, client.clone(), init, cx)
        });
        let view = &mut view;
        let nav = wait_for_bounds(&runtime, view, "nav-skill-packages");
        view.simulate_click(nav.center(), gpui::Modifiers::default());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            view.run_until_parked_with_frame();
            if shell.read_with(view, |shell, cx| {
                let model = &shell.packages.read(cx).model;
                !model.is_loading() && !model.packages.is_empty()
            }) {
                break;
            }
            assert!(Instant::now() < deadline, "Skill packages did not load");
            runtime.block_on(async { tokio::task::yield_now().await });
        }
        (runtime, client, shell, view.clone())
    }

    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn wait_for_bounds(
        runtime: &Arc<tokio::runtime::Runtime>,
        view: &mut gpui::VisualTestContext,
        selector: &'static str,
    ) -> gpui::Bounds<gpui::Pixels> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            view.run_until_parked_with_frame();
            if let Some(bounds) = view.drawn_bounds(selector) {
                return bounds;
            }
            assert!(Instant::now() < deadline, "Missing {selector}");
            runtime.block_on(tokio::task::yield_now());
        }
    }

    fn drain_frame(view: &mut gpui::VisualTestContext) -> usize {
        let count = view.update(gpui::Window::run_next_frame_callbacks);
        view.run_until_parked_with_frame();
        count
    }

    fn has_primary_fill(
        view: &mut gpui::VisualTestContext,
        bounds: gpui::Bounds<gpui::Pixels>,
    ) -> bool {
        let scale = view.update(|window, _| window.scale_factor());
        let center = bounds.center().scale(scale);
        let primary = gpui::Background::from(crate::theme::colors::PRIMARY_BG.to_hsla());
        view.update(|window, _| {
            window
                .painted_quads()
                .iter()
                .any(|quad| quad.background == primary && quad.bounds.contains(&center))
        })
    }

    #[gpui::test]
    async fn skill_packages_fits_window_sizes_and_scales_with_rem(app: &mut TestAppContext) {
        let (runtime, _client, shell, mut view) = open_skill_packages(app).await;
        let view = &mut view;
        view.update(|window, _| window.activate_window());
        view.run_until_parked_with_frame();
        let _ = wait_for_bounds(&runtime, view, "packages-card-0");

        for (width, height, base, wide_fixed) in [
            (1024.0, 700.0, 16.0, false),
            (1280.0, 800.0, 16.0, false),
            (1920.0, 1080.0, 16.0, true),
            (1920.0, 1080.0, 24.0, false),
        ] {
            view.simulate_resize(gpui::size(px(width), px(height)));
            view.update(|window, _| {
                window.set_rem_size(px(base));
                crate::ui::full_redraw(window);
            });
            shell.update(view, |_, cx| cx.notify());
            view.run_until_parked_with_frame();
            let page = wait_for_bounds(&runtime, view, "packages-page");
            let column = wait_for_bounds(&runtime, view, "packages-column");
            let card = wait_for_bounds(&runtime, view, "packages-card-0");
            let add = wait_for_bounds(&runtime, view, "packages-add");
            let skill = wait_for_bounds(&runtime, view, "packages-skill-0-0");
            assert!(
                column.left() >= page.left() && column.right() <= page.right(),
                "column fits {width}x{height} at {base}px rem"
            );
            assert!(card.left() >= page.left() && card.right() <= page.right());
            assert_eq!(card.size.width, column.size.width);
            assert!(add.right() <= page.right());
            assert_eq!(skill.size.height, px(40.0 * base / 16.0));
            let max = 900.0 * base / 16.0;
            assert!(column.size.width <= px(max + 0.5));
            if wide_fixed {
                assert_eq!(column.size.width, px(900.0));
            }
            if base > 16.0 {
                assert!(
                    column.size.width > px(900.0),
                    "measurements scale with the rem size"
                );
            }
            view.simulate_click(add.center(), gpui::Modifiers::default());
            let repo = wait_for_bounds(&runtime, view, "add-package-repo");
            assert_eq!(repo.size.height, px(32.0 * base / 16.0));
            view.simulate_keystrokes("escape");
            view.run_until_parked_with_frame();
            assert!(view.drawn_bounds("add-package-repo").is_none());
        }
    }

    #[gpui::test]
    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    async fn package_card_conflict_actions_and_empty_state(app: &mut TestAppContext) {
        let (runtime, _client, shell, mut view) = open_skill_packages(app).await;
        let view = &mut view;
        shell.update(view, |shell, cx| {
            shell.packages.update(cx, |page, cx| {
                if let Some(card) = page.model.packages.first_mut() {
                    card.conflict = Some(crate::model::packages::ConflictState {
                        files: vec!["skills/alpha/SKILL.md".into()],
                        markers_written: false,
                    });
                }
                cx.notify();
            });
        });
        view.run_until_parked_with_frame();
        let card = wait_for_bounds(&runtime, view, "packages-card-0");
        let conflict = wait_for_bounds(&runtime, view, "packages-conflict-0");
        assert!(conflict.left() >= card.left() && conflict.right() <= card.right());
        let _ = wait_for_bounds(&runtime, view, "packages-conflict-editor-0");
        let _ = wait_for_bounds(&runtime, view, "packages-conflict-markers-0");
        let dismiss = wait_for_bounds(&runtime, view, "packages-conflict-dismiss-0");
        view.simulate_click(dismiss.center(), gpui::Modifiers::default());
        view.run_until_parked_with_frame();
        assert!(view.drawn_bounds("packages-conflict-0").is_none());

        let remove = wait_for_bounds(&runtime, view, "packages-remove-0");
        view.simulate_click(remove.center(), gpui::Modifiers::default());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            view.run_until_parked_with_frame();
            if shell.read_with(view, |shell, cx| shell.packages.read(cx).model.is_empty()) {
                break;
            }
            assert!(Instant::now() < deadline, "Remove did not drop the card");
            runtime.block_on(async { tokio::task::yield_now().await });
        }
        let _ = wait_for_bounds(&runtime, view, "packages-empty");
        let _ = wait_for_bounds(&runtime, view, "packages-empty-add");
    }

    #[gpui::test]
    async fn package_conflict_hides_update_and_has_the_only_primary_button(
        app: &mut TestAppContext,
    ) {
        let (runtime, _client, shell, mut view) = open_skill_packages(app).await;
        let view = &mut view;
        shell.update(view, |shell, cx| {
            shell.packages.update(cx, |page, cx| {
                if let Some(card) = page.model.packages.first_mut() {
                    card.conflict = Some(crate::model::packages::ConflictState {
                        files: vec!["skills/alpha/SKILL.md".into()],
                        markers_written: false,
                    });
                }
                cx.notify();
            });
        });
        view.run_until_parked_with_frame();
        let add = wait_for_bounds(&runtime, view, "packages-add");
        assert!(
            !has_primary_fill(view, add),
            "Add package stays primary while a conflict is open"
        );
        assert!(
            view.drawn_bounds("packages-update-0").is_none(),
            "Update shows while a conflict is open"
        );
        let markers = wait_for_bounds(&runtime, view, "packages-conflict-markers-0");
        assert!(
            has_primary_fill(view, markers),
            "Write conflict markers is not the conflict primary button"
        );
    }

    #[gpui::test]
    async fn package_skill_token_uses_a_thousands_separator(app: &mut TestAppContext) {
        let (runtime, _client, shell, mut view) = open_skill_packages(app).await;
        let view = &mut view;
        shell.update(view, |shell, cx| {
            shell.packages.update(cx, |page, cx| {
                if let Some(card) = page.model.packages.first_mut()
                    && let Some(skill) = card.skills.first_mut()
                {
                    skill.approx_tokens = Some(1234);
                }
                cx.notify();
            });
        });
        view.run_until_parked_with_frame();
        let _ = wait_for_bounds(&runtime, view, "packages-skill-0-0");
        assert!(
            view.drawn_bounds("packages-skill-token-0-0-≈ 1,234")
                .is_some(),
            "Skill package token lacks a thousands separator"
        );
    }

    #[gpui::test]
    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    async fn add_package_dialog_honors_reduce_motion_and_keyboard(app: &mut TestAppContext) {
        let (runtime, client, shell, mut view) = open_skill_packages(app).await;
        let view = &mut view;
        view.run_until_parked_with_frame();
        let add = wait_for_bounds(&runtime, view, "packages-add");
        view.simulate_click(add.center(), gpui::Modifiers::default());
        let first = wait_for_bounds(&runtime, view, "add-package-repo");
        view.background_executor()
            .advance_clock(Duration::from_millis(220));
        view.update(|window, _| crate::ui::full_redraw(window));
        view.run_until_parked_with_frame();
        let settled = wait_for_bounds(&runtime, view, "add-package-repo");
        assert_eq!(first.origin.y - settled.origin.y, px(8.0));
        for _ in 0..4 {
            let _ = drain_frame(view);
        }
        assert_eq!(drain_frame(view), 0, "a settled dialog requests no frames");

        view.simulate_keystrokes("escape");
        view.run_until_parked_with_frame();
        assert!(view.drawn_bounds("add-package-repo").is_none());

        view.update(|_, cx| cx.set_reduce_motion(true));
        view.run_until_parked_with_frame();
        let add = wait_for_bounds(&runtime, view, "packages-add");
        view.simulate_click(add.center(), gpui::Modifiers::default());
        let reduced = wait_for_bounds(&runtime, view, "add-package-repo");
        assert_eq!(reduced.origin.y, settled.origin.y);
        assert_eq!(
            drain_frame(view),
            0,
            "Reduce motion jumps the dialog to its end without frames"
        );

        view.simulate_keystrokes("shift-tab");
        view.update(|window, cx| {
            assert!(
                shell
                    .read(cx)
                    .packages
                    .read(cx)
                    .focus
                    .footer_last
                    .is_focused(window),
                "Shift+Tab must focus the dialog footer"
            );
        });
        view.simulate_keystrokes("enter");
        view.run_until_parked_with_frame();
        assert!(
            view.drawn_bounds("add-package-repo").is_none(),
            "Enter on Cancel must close the dialog"
        );

        let add = wait_for_bounds(&runtime, view, "packages-add");
        view.simulate_click(add.center(), gpui::Modifiers::default());
        let _ = wait_for_bounds(&runtime, view, "add-package-repo");
        view.simulate_input("https://github.com/acme/plugins.git");
        view.simulate_keystrokes("enter");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            view.run_until_parked_with_frame();
            if shell.read_with(view, |shell, cx| {
                matches!(
                    shell
                        .packages
                        .read(cx)
                        .model
                        .add_dialog
                        .as_ref()
                        .map(|dialog| &dialog.phase),
                    Some(AddDialogPhase::Discovered { .. })
                )
            }) {
                break;
            }
            assert!(Instant::now() < deadline, "discovery did not finish");
            runtime.block_on(async { tokio::task::yield_now().await });
        }
        let _ = wait_for_bounds(&runtime, view, "add-package-skill-0");
        assert!(view.drawn_bounds("add-package-add-disabled").is_some());
        view.simulate_keystrokes("tab tab");
        view.simulate_keystrokes("space");
        view.run_until_parked_with_frame();
        assert!(shell.read_with(view, |shell, cx| {
            shell.packages.read(cx).model.can_install()
        }));
        let _ = wait_for_bounds(&runtime, view, "add-package-add");
        assert!(view.drawn_bounds("add-package-add-disabled").is_none());

        view.simulate_keystrokes("escape");
        view.run_until_parked_with_frame();
        client.set_discover_result(Err("repository not reachable".into()));
        let add = wait_for_bounds(&runtime, view, "packages-add");
        view.simulate_click(add.center(), gpui::Modifiers::default());
        let _ = wait_for_bounds(&runtime, view, "add-package-repo");
        view.simulate_input("https://example.invalid/repo.git");
        view.simulate_keystrokes("enter");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            view.run_until_parked_with_frame();
            if view.drawn_bounds("add-package-error").is_some() {
                break;
            }
            assert!(Instant::now() < deadline, "error line did not appear");
            runtime.block_on(async { tokio::task::yield_now().await });
        }
        let repo = wait_for_bounds(&runtime, view, "add-package-repo");
        let error = wait_for_bounds(&runtime, view, "add-package-error");
        assert!(error.top() >= repo.bottom(), "error sits under the fields");
    }
}
