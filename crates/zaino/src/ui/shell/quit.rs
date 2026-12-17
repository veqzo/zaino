use gpui::{App, Entity, QuitMode, actions};

use super::ZainoShell;

actions!(zaino, [Quit]);

impl ZainoShell {
    /// Routes application Quit and last-window close through owned Daemon cleanup.
    pub fn register_quit(shell: &Entity<Self>, cx: &mut App) {
        cx.set_quit_mode(QuitMode::Explicit);
        #[cfg(target_os = "macos")]
        {
            cx.bind_keys([gpui::KeyBinding::new("cmd-q", Quit, None)]);
            cx.set_menus([
                gpui::Menu::new("Zaino").items([gpui::MenuItem::action("Quit Zaino", Quit)])
            ]);
        }
        #[cfg(not(target_os = "macos"))]
        cx.bind_keys([gpui::KeyBinding::new("ctrl-q", Quit, None)]);
        let owner = shell.clone();
        cx.on_action(move |_: &Quit, cx| Self::quit(&owner, cx));
        let owner = shell.clone();
        cx.on_window_closed(move |cx, _| {
            if cx.windows().is_empty() {
                Self::quit(&owner, cx);
            }
        })
        .detach();
    }

    fn quit(owner: &Entity<Self>, cx: &mut App) {
        owner.update(cx, |shell, cx| {
            if shell.quitting {
                return;
            }
            shell.quitting = true;
            shell
                .settings_page
                .update(cx, |page, _| page.cancel_rtk_status());
            // A quit during startup must also collect the child the launcher is still starting.
            let connecting = shell.connecting.take();
            shell.workspace_shell.watch = None;
            let workspace_save = shell.workspace_shell.save.take();
            cx.spawn(async move |this, cx| {
                if let Some(connecting) = connecting {
                    connecting.await;
                }
                let completion = this.update(cx, |shell, _| {
                    shell.managed_daemon.take().map(|process| {
                        process.stop_in_background(shell.client.take(), shell.tokio_rt.clone())
                    })
                });
                if let Ok(Some(mut completion)) = completion {
                    use tokio::sync::oneshot::error::TryRecvError;
                    // Keep the GPUI wake on its scheduler during teardown. The
                    // native shutdown thread can outlive the local executor.
                    loop {
                        match completion.try_recv() {
                            Ok(()) => break,
                            Err(TryRecvError::Closed) => {
                                tracing::warn!("Daemon shutdown worker stopped unexpectedly");
                                break;
                            }
                            Err(TryRecvError::Empty) => {
                                cx.background_executor()
                                    .timer(std::time::Duration::from_millis(10))
                                    .await;
                            }
                        }
                    }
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
        app.run_until_parked();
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
            app.run_until_parked();
            app.update(|cx| assert_eq!(shell.read(cx).quitting, quitting));
        }
    }

    #[gpui::test]
    async fn quit_leaves_reused_daemon_running(app: &mut TestAppContext) {
        let (shell, mock) = shell(app).await;
        app.update(|cx| cx.dispatch_action(&Quit));
        app.run_until_parked();
        app.update(|cx| assert!(shell.read(cx).quitting));
        assert_eq!(mock.shutdown_count(), 0);
    }
}
