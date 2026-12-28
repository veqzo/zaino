use gpui::{App, Entity, QuitMode, actions};

use super::{ZainoShell, window_actions};
use crate::ui::title_bar::TitleBarOs;

actions!(zaino, [Quit]);

impl ZainoShell {
    /// Routes application Quit and last-window close through owned Daemon cleanup.
    /// Registers window shortcuts on all platforms and installs menus on macOS.
    pub fn register_quit(shell: &Entity<Self>, cx: &mut App) {
        cx.set_quit_mode(QuitMode::Explicit);
        let macos = TitleBarOs::current(cx) == TitleBarOs::Macos;
        window_actions::register_handlers(cx, macos);
        if macos {
            Self::install_menus(cx);
        }
        shell.update(cx, |shell, _| shell.menus_installed = macos);
        let owner = shell.clone();
        cx.on_action(move |_: &Quit, cx| Self::request_quit(&owner, cx));
        let owner = shell.clone();
        cx.on_window_closed(move |cx, _| {
            if cx.windows().is_empty() {
                Self::quit(&owner, cx);
            }
        })
        .detach();
    }

    pub(super) fn install_menus(cx: &App) {
        cx.set_menus([
            gpui::Menu::new("Zaino").items([gpui::MenuItem::action("Quit Zaino", Quit)]),
            window_actions::menu(),
        ]);
    }

    /// Registers the system close request before the first frame.
    pub fn guard_window(shell: &Entity<Self>, window: &gpui::Window, cx: &App) {
        let owner = shell.clone();
        window.on_window_should_close(cx, move |_, cx| !Self::confirm_quit(&owner, cx));
    }
    pub(crate) fn confirm_quit(owner: &Entity<Self>, cx: &mut App) -> bool {
        let active = owner
            .read(cx)
            .selected_remote
            .clone()
            .unwrap_or_else(|| owner.clone());
        let drafts = std::iter::once(owner)
            .chain(&owner.read(cx).remotes)
            .map(|daemon| {
                let shell = daemon.read(cx);
                shell.unsent_session_count() + usize::from(shell.has_unsent_new_session())
            })
            .sum();
        let owner = owner.clone();
        active.update(cx, |shell, cx| {
            shell.ask_quit(drafts, move |cx| Self::quit(&owner, cx), cx)
        })
    }
    fn request_quit(owner: &Entity<Self>, cx: &mut App) {
        if !Self::confirm_quit(owner, cx) {
            Self::quit(owner, cx);
        }
    }

    pub(super) fn quit(owner: &Entity<Self>, cx: &mut App) {
        owner.update(cx, |shell, cx| {
            if shell.quitting {
                return;
            }
            shell.quitting = true;
            let mut peers = Vec::new();
            for peer in &shell.remotes {
                let (connecting, save) = peer.update(cx, |peer, cx| {
                    peer.settings_page
                        .update(cx, |page, _| page.cancel_rtk_status());
                    peer.quitting = true;
                    peer.auto_reconnect = false;
                    peer.reconnect_timer = None;
                    peer.notification_listener = None;
                    peer.workspace_shell.watch = None;
                    (peer.connecting.take(), peer.workspace_shell.save.take())
                });
                peers.push((peer.clone(), connecting, save));
            }
            shell
                .settings_page
                .update(cx, |page, _| page.cancel_rtk_status());
            shell.auto_reconnect = false;
            shell.reconnect_timer = None;
            shell.notification_listener = None;
            // A quit during startup must also collect the child the launcher is still starting.
            let connecting = shell.connecting.take();
            let owner_cleanup = shell.cleanup.take();
            shell.workspace_shell.watch = None;
            let workspace_save = shell.workspace_shell.save.take();
            cx.spawn(async move |this, cx| {
                for (peer, connecting, save) in peers {
                    if let Some(connecting) = connecting {
                        connecting.await;
                    }
                    if let Some(cleanup) = peer.update(cx, |peer, _| peer.cleanup.take()) {
                        cleanup.stop().await;
                    }
                    if let Some(save) = save
                        && let Err(err) = save.await
                    {
                        tracing::warn!(%err,"Remote tab writer stopped during quit");
                    }
                }
                if let Some(cleanup) = owner_cleanup {
                    cleanup.stop().await;
                }
                if let Some(connecting) = connecting {
                    connecting.await;
                }
                if let Ok(Some(cleanup)) = this.update(cx, |shell, _| shell.cleanup.take()) {
                    cleanup.stop().await;
                }
                let owned_daemon = this.update(cx, |shell, _| {
                    shell
                        .managed_daemon
                        .take()
                        .map(|process| (process, shell.client.take()))
                });
                if let Ok(Some((process, client))) = owned_daemon {
                    // The shell keeps the Client runtime alive. The GPUI scheduler delivers
                    // completion without letting a detached worker tear down pending UI tasks.
                    cx.background_executor()
                        .spawn(async move { process.stop_gracefully(client) })
                        .await;
                }
                if let Some(save) = workspace_save
                    && let Err(err) = save.await
                {
                    tracing::warn!(%err, "Workspace tab writer stopped during quit");
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    }
}

#[cfg(test)]
mod tests {
    use crate::ui::test_frames::DrawnBounds as _;
    use std::process::Command;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use gpui::{AppContext as _, TestAppContext};

    use super::*;
    use crate::assets::FontFamilies;
    use crate::daemon_client::{DaemonClient as _, MockDaemonClient};
    use crate::daemon_launcher::ManagedDaemonProcess;

    async fn shell(app: &mut TestAppContext) -> (Entity<ZainoShell>, Arc<MockDaemonClient>) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("runtime"),
        );
        let mock = Arc::new(MockDaemonClient::new());
        let init = mock.initialize().await.expect("initialize");
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        let shell = app.new(|cx| ZainoShell::new_with_client(rt, fonts, mock.clone(), init, cx));
        app.update(|cx| ZainoShell::register_quit(&shell, cx));
        (shell, mock)
    }

    #[gpui::test]
    async fn quit_shortcut_reaches_owner_with_remote_selected(app: &mut TestAppContext) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap(),
        );
        let client = Arc::new(MockDaemonClient::new());
        let init = client.initialize().await.unwrap();
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        let (root, mut view) = app.add_window_view(|_, cx| {
            let mut shell = ZainoShell::new_with_client(
                rt.clone(),
                fonts.clone(),
                client.clone(),
                init.clone(),
                cx,
            );
            let peer =
                cx.new(|cx| ZainoShell::new_with_client(rt.clone(), fonts, client, init, cx));
            shell.set_remotes(vec![("Build".into(), peer)], cx);
            shell.state.navigate(crate::model::NavRoute::Settings);
            shell
        });
        let view = &mut view;
        view.update(|_, cx| ZainoShell::register_quit(&root, cx));
        let list = view.drawn_bounds("Daemons").unwrap();
        view.simulate_click(list.center(), gpui::Modifiers::default());
        view.run_until_parked_with_frame();
        let button = view.drawn_bounds("daemon-select-1").unwrap();
        view.simulate_click(button.center(), gpui::Modifiers::default());
        view.update(|_, cx| assert!(root.read(cx).selected_remote.is_some()));
        view.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-q"
        } else {
            "ctrl-q"
        });
        view.cx.update(|cx| {
            let shell = root.read(cx);
            assert!(shell.quitting);
            assert!(shell.remotes[0].read(cx).quitting);
        });
    }

    #[gpui::test]
    async fn daemon_scope_quit_stops_remote_watch_without_shutting_down_peer(
        app: &mut TestAppContext,
    ) {
        let (root, _) = shell(app).await;
        let (remote, mock) = shell(app).await;
        app.update(|cx| {
            root.update(cx, |root, cx| {
                root.set_remotes(vec![("Build".into(), remote.clone())], cx);
            });
            ZainoShell::quit(&root, cx);
            assert!(remote.read(cx).quitting);
            assert!(remote.read(cx).workspace_shell.watch.is_none());
            assert_eq!(mock.shutdown_count(), 0);
        });
    }

    #[gpui::test]
    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    async fn quit_requests_shutdown_once_for_owned_daemon(app: &mut TestAppContext) {
        let (shell, mock) = shell(app).await;
        let child = Command::new(std::env::current_exe().expect("test binary"))
            .args(["--list", "--exact", "unused"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("spawn child");
        app.update(|cx| {
            shell.update(cx, |shell, _| {
                shell.managed_daemon = Some(ManagedDaemonProcess::new(child));
            });
            cx.dispatch_action(&Quit);
            cx.dispatch_action(&Quit);
        });
        app.run_until_parked_with_frame();
        let deadline = Instant::now() + Duration::from_secs(5);
        while mock.shutdown_count() == 0 {
            assert!(Instant::now() < deadline, "missing shutdown request");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(mock.shutdown_count(), 1);
    }

    #[gpui::test]
    async fn closing_only_the_last_window_starts_quit(app: &mut TestAppContext) {
        let (shell, _) = shell(app).await;
        let first = app.add_window(|_, _| gpui::Empty);
        let last = app.add_window(|_, _| gpui::Empty);
        for (window, quitting) in [(first, false), (last, true)] {
            app.update(|cx| window.update(cx, |_, window, _| window.remove_window()))
                .expect("close window");
            app.run_until_parked_with_frame();
            app.update(|cx| assert_eq!(shell.read(cx).quitting, quitting));
        }
    }

    #[gpui::test]
    async fn quit_leaves_reused_daemon_running(app: &mut TestAppContext) {
        let (shell, mock) = shell(app).await;
        app.update(|cx| cx.dispatch_action(&Quit));
        app.run_until_parked_with_frame();
        app.update(|cx| assert!(shell.read(cx).quitting));
        assert_eq!(mock.shutdown_count(), 0);
    }
}
