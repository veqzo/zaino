//! Automatic reconnect for dropped Daemon connections.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use gpui::Context;
use tokio::sync::oneshot;
use zaino_protocol::InitializeResult;

use super::{Launch, ZainoShell};
use crate::daemon_client::ws::{RemoteCleanup, WsDaemonClient};
use crate::daemon_client::{DaemonClient, DaemonClientError};
use crate::daemon_launcher::{
    DaemonLaunchConfig, DaemonLaunchError, LaunchedDaemon, ManagedDaemonProcess,
    RESTART_STOP_TIMEOUT, connect_after_restart, connect_or_launch,
};
use crate::model::settings::RemoteTransport;

pub(super) type ConnectFuture =
    Pin<Box<dyn Future<Output = Result<ConnectedDaemon, DaemonLaunchError>> + Send + 'static>>;

pub(super) struct ConnectedDaemon {
    client: Arc<dyn DaemonClient>,
    init: InitializeResult,
    process: Option<ManagedDaemonProcess>,
    cleanup: Option<RemoteCleanup>,
}

/// Opens one Daemon connection and completes the `initialize` handshake.
pub(super) trait Connector: Send + Sync {
    fn connect(
        &self,
        target: Option<RemoteTransport>,
        launch: Launch,
        previous_cleanup: Option<RemoteCleanup>,
    ) -> ConnectFuture;
}

struct LiveConnector;

impl Connector for LiveConnector {
    fn connect(
        &self,
        target: Option<RemoteTransport>,
        launch: Launch,
        previous_cleanup: Option<RemoteCleanup>,
    ) -> ConnectFuture {
        Box::pin(async move {
            if let Some(previous) = previous_cleanup {
                previous.stop().await;
            }
            let launched = connect_live(target, launch).await?;
            let mut client = launched.client;
            let cleanup = client.cleanup.take();
            Ok(ConnectedDaemon {
                client: Arc::new(client),
                init: launched.init,
                process: launched.process,
                cleanup,
            })
        })
    }
}

async fn connect_live(
    target: Option<RemoteTransport>,
    launch: Launch,
) -> Result<LaunchedDaemon, DaemonLaunchError> {
    if let Some(target) = target {
        return match target {
            RemoteTransport::Relay { target, .. } => {
                WsDaemonClient::connect_relay(target, None).await
            }
            RemoteTransport::SshBridge { destination } => {
                WsDaemonClient::connect_ssh(tokio::process::Command::new("ssh"), &destination).await
            }
        }
        .map(|(client, init)| LaunchedDaemon {
            client,
            init,
            process: None,
        })
        .map_err(DaemonLaunchError::Client);
    }
    let config = DaemonLaunchConfig::from_env()?;
    match launch {
        Launch::Fresh => connect_or_launch(&config).await,
        Launch::AfterRestart(previous) => {
            connect_after_restart(&config, previous, RESTART_STOP_TIMEOUT).await
        }
    }
}

pub(super) fn live_connector() -> Arc<dyn Connector> {
    Arc::new(LiveConnector)
}

#[cfg(any(test, feature = "test-support"))]
struct MockConnector(Arc<dyn DaemonClient>);

#[cfg(any(test, feature = "test-support"))]
impl Connector for MockConnector {
    fn connect(
        &self,
        _target: Option<RemoteTransport>,
        _launch: Launch,
        previous_cleanup: Option<RemoteCleanup>,
    ) -> ConnectFuture {
        let client = Arc::clone(&self.0);
        Box::pin(async move {
            if let Some(previous) = previous_cleanup {
                previous.stop().await;
            }
            let init = client.initialize().await?;
            Ok(ConnectedDaemon {
                client,
                init,
                process: None,
                cleanup: None,
            })
        })
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(super) fn mock_connector(client: Arc<dyn DaemonClient>) -> Arc<dyn Connector> {
    Arc::new(MockConnector(client))
}

impl ZainoShell {
    pub(super) fn start_daemon_connection(&mut self, launch: Launch, cx: &mut Context<Self>) {
        self.reconnect_timer = None;
        let rt = Arc::clone(&self.tokio_rt);
        let previous = self.cleanup.take();
        let target = self.remote.clone();
        let connect = self.connector.connect(target, launch, previous);
        let (tx, rx) = oneshot::channel();
        rt.spawn(async move {
            let outcome = connect.await;
            drop(tx.send(outcome));
        });

        self.connecting = Some(cx.spawn(async move |this, cx| {
            let outcome = rx.await.unwrap_or_else(|_| {
                Err(DaemonClientError::Transport {
                    detail: "daemon connection task stopped unexpectedly".to_owned(),
                }
                .into())
            });
            drop(this.update(cx, |shell, cx| {
                shell.finish_connect_attempt(outcome, cx);
            }));
        }));
    }

    fn finish_connect_attempt(
        &mut self,
        outcome: Result<ConnectedDaemon, DaemonLaunchError>,
        cx: &mut Context<Self>,
    ) {
        match outcome {
            Ok(connected) => {
                self.cleanup = connected.cleanup;
                self.attach_daemon(connected.client, connected.init, connected.process, cx);
                cx.notify();
            }
            Err(reason) => {
                tracing::warn!("zaino-daemon unavailable; entering offline state");
                let previous = (*self.connection).clone();
                if matches!(
                    reason,
                    DaemonLaunchError::Client(
                        DaemonClientError::RelayRefused(_)
                            | DaemonClientError::IncompatibleProtocolVersion { .. }
                            | DaemonClientError::Rpc {
                                code: zaino_protocol::INCOMPATIBLE_VERSION,
                                ..
                            }
                    )
                ) {
                    self.auto_reconnect = false;
                }
                self.connection.mark_offline(reason.to_string());
                if self.auto_reconnect && !self.quitting {
                    self.schedule_reconnect(cx);
                } else {
                    self.connection.publish(cx);
                }
                if *self.connection != previous {
                    self.retry_focus_pending = true;
                    cx.notify();
                }
            }
        }
    }

    pub(super) fn schedule_reconnect(&mut self, cx: &mut Context<Self>) {
        if self.quitting || !self.auto_reconnect || self.reconnect_timer.is_some() {
            return;
        }
        let delay = self.reconnect_backoff.next_delay();
        let delay = if matches!(self.remote, Some(RemoteTransport::Relay { .. })) {
            zaino_relay::retry_delay(delay)
        } else {
            delay
        };
        self.connection.set_retry_pending(true);
        self.connection.publish(cx);
        let timer = cx.background_executor().timer(delay);
        self.reconnect_timer = Some(cx.spawn(async move |this, cx| {
            timer.await;
            drop(this.update(cx, |shell, cx| {
                shell.reconnect_timer = None;
                if shell.quitting || !shell.auto_reconnect || !shell.connection.is_offline() {
                    return;
                }
                shell.start_daemon_connection(Launch::Fresh, cx);
            }));
        }));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use gpui::{
        AppContext as _, Entity, Modifiers, TestAppContext, TestBackgroundExecutorExt as _,
        VisualTestContext,
    };
    use tokio::runtime::{Builder, Runtime};

    use super::super::ZainoShell;
    use crate::assets::FontFamilies;
    use crate::daemon_client::{DaemonClient as _, DaemonNotification, MockDaemonClient};
    use crate::model::workspaces::DaemonId;
    use crate::ui::test_frames::DrawnBounds as _;
    use zaino_protocol::{HarnessKind, SessionCreateParams, WorkspaceAddParams};

    struct Fixture {
        rt: Arc<Runtime>,
        client: Arc<MockDaemonClient>,
        shell: Entity<ZainoShell>,
        view: VisualTestContext,
    }

    impl Fixture {
        async fn new(app: &mut TestAppContext) -> Self {
            Self::with_client(app, Arc::new(MockDaemonClient::new())).await
        }

        async fn with_client(app: &mut TestAppContext, client: Arc<MockDaemonClient>) -> Self {
            let rt = Arc::new(Builder::new_current_thread().enable_all().build().unwrap());
            let init = client.initialize().await.unwrap();
            let fonts = FontFamilies {
                ui: ".SystemUIFont".into(),
                mono: ".SystemUIFont".into(),
            };
            let (shell, view) = app.add_window_view(|_, cx| {
                ZainoShell::new_with_client(rt.clone(), fonts, client.clone(), init, cx)
            });
            let mut fixture = Self {
                rt,
                client,
                shell,
                view,
            };
            fixture.pump();
            fixture
        }

        fn pump(&mut self) {
            self.view.run_until_parked_with_frame();
            for _ in 0..3 {
                self.rt.block_on(async { tokio::task::yield_now().await });
                self.view.run_until_parked_with_frame();
            }
        }

        fn advance(&mut self, ms: u64) {
            self.view
                .background_executor()
                .advance_clock(Duration::from_millis(ms));
            self.pump();
        }

        #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
        fn wait_until(&mut self, what: &str, mut check: impl FnMut(&mut Self) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                self.pump();
                if check(self) {
                    return;
                }
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                self.rt
                    .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
            }
        }

        fn connected(&self) -> bool {
            self.shell
                .read_with(&self.view, |shell, _| shell.connection.is_connected())
        }

        fn offline(&self) -> bool {
            self.shell
                .read_with(&self.view, |shell, _| shell.connection.is_offline())
        }

        fn retry_pending(&self) -> bool {
            self.shell
                .read_with(&self.view, |shell, _| shell.connection.retry_pending())
        }

        #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
        fn wait_selector(&mut self, selector: &'static str) -> gpui::Bounds<gpui::Pixels> {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                self.view.run_until_parked_with_frame();
                if let Some(bounds) = self.view.drawn_bounds(selector) {
                    return bounds;
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for {selector}"
                );
                self.rt
                    .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
            }
        }

        fn add_remote(&mut self, destination: &str) -> (Entity<ZainoShell>, Arc<MockDaemonClient>) {
            let client = Arc::new(MockDaemonClient::new());
            let init = self
                .rt
                .block_on(async { client.initialize().await.unwrap() });
            let rt = Arc::clone(&self.rt);
            let fonts = FontFamilies {
                ui: ".SystemUIFont".into(),
                mono: ".SystemUIFont".into(),
            };
            let daemon = DaemonId(Some(destination.to_owned()));
            let remote = Arc::clone(&client);
            let peer = self.shell.update(&mut self.view, |shell, cx| {
                let peer = cx.new(|cx| {
                    let mut peer = ZainoShell::new_with_client(rt, fonts, remote, init.clone(), cx);
                    peer.daemon = daemon;
                    peer
                });
                let mut entries: Vec<_> = shell
                    .remotes
                    .iter()
                    .map(|peer| {
                        let read = peer.read(cx);
                        let label = read
                            .daemon_label
                            .clone()
                            .or_else(|| read.daemon.0.clone())
                            .unwrap_or_else(|| "Remote".into());
                        (label, peer.clone())
                    })
                    .collect();
                entries.push(("Remote".into(), peer.clone()));
                shell.remotes.clear();
                shell.set_remotes(entries, cx);
                peer
            });
            self.pump();
            (peer, client)
        }

        fn attach_ssh_child(&mut self, shell: &Entity<ZainoShell>) -> u32 {
            use crate::daemon_client::ssh::SshProcess;

            let mut command = sleeper_command();
            let (ssh, pid) = self.rt.block_on(async {
                let mut child = command.spawn().expect("spawn sleeper");
                let pid = child.id().expect("sleeper pid");
                let (stop, cancel) = tokio::sync::oneshot::channel::<()>();
                let worker = tokio::spawn(async move {
                    drop(cancel.await);
                    if let Err(err) = child.kill().await {
                        tracing::warn!(%err, "failed to stop test ssh child");
                    }
                    if let Err(err) = child.wait().await {
                        tracing::warn!(%err, "failed to collect test ssh child");
                    }
                });
                (
                    SshProcess {
                        stop,
                        worker,
                        pid: Some(pid),
                    },
                    pid,
                )
            });
            shell.update(&mut self.view, |shell, _| {
                shell.cleanup = Some(crate::daemon_client::ws::RemoteCleanup::SshBridge(ssh));
            });
            pid
        }

        #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
        fn wait_process_gone(&mut self, pid: u32, what: &str) {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                self.pump();
                if !process_exists(pid) {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "{what}: process {pid} still alive"
                );
                self.rt
                    .block_on(async { tokio::time::sleep(Duration::from_millis(5)).await });
            }
        }
    }

    fn sleeper_command() -> tokio::process::Command {
        #[cfg(unix)]
        {
            let mut command = tokio::process::Command::new("sleep");
            command.arg("30");
            command.kill_on_drop(true);
            command
        }
        #[cfg(windows)]
        {
            let mut command = tokio::process::Command::new("ping");
            command.args(["-n", "30", "127.0.0.1"]);
            command.kill_on_drop(true);
            command
        }
    }

    #[cfg(unix)]
    fn process_exists(pid: u32) -> bool {
        use nix::sys::signal::kill;
        use nix::unistd::Pid;

        let Ok(pid) = i32::try_from(pid) else {
            return false;
        };
        kill(Pid::from_raw(pid), None).is_ok()
    }

    #[cfg(windows)]
    fn process_exists(pid: u32) -> bool {
        let Ok(output) = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
        else {
            return false;
        };
        let pid = pid.to_string();
        String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .any(|word| word == pid)
    }

    #[gpui::test]
    async fn permanent_refusals_require_manual_retry(app: &mut TestAppContext) {
        use crate::daemon_client::DaemonClientError;
        use crate::model::connection::ConnectionState;

        let mut fixture = Fixture::new(app).await;
        for error in [
            DaemonClientError::IncompatibleProtocolVersion {
                expected: 1,
                received: 2,
            },
            DaemonClientError::Rpc {
                code: zaino_protocol::INCOMPATIBLE_VERSION,
                message: "incompatible version".into(),
                data: None,
            },
            DaemonClientError::RelayRefused("Daemon key changed"),
            DaemonClientError::RelayRefused("Daemon refused this Client. Pair again."),
        ] {
            let reason = error.to_string();
            fixture.shell.update(&mut fixture.view, |shell, cx| {
                shell.auto_reconnect = true;
                shell.finish_connect_attempt(Err(error.into()), cx);
                assert_eq!(
                    *shell.connection,
                    ConnectionState::Offline {
                        reason,
                        retry_pending: false,
                    }
                );
                assert!(shell.reconnect_timer.is_none());
            });
        }
        let button = fixture.wait_selector("offline-reconnect-btn");
        fixture
            .view
            .simulate_click(button.center(), Modifiers::default());
        fixture.wait_until("manual retry", |fixture| fixture.connected());
    }

    #[gpui::test]
    async fn reconnect_backoff_is_capped_at_30_seconds(app: &mut TestAppContext) {
        let mut fixture = Fixture::new(app).await;
        fixture.wait_until("connected", |fixture| fixture.connected());

        fixture.client.set_offline(Some("down".into()));
        fixture
            .client
            .emit_notification(DaemonNotification::ConnectionClosed {
                reason: "down".into(),
            });
        fixture.wait_until("offline", |fixture| fixture.offline());

        let attempts = fixture.client.initialize_calls();
        for (offset, delay) in [1_000u64, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000]
            .into_iter()
            .enumerate()
        {
            fixture.advance(delay - 1);
            assert_eq!(
                fixture.client.initialize_calls(),
                attempts + offset,
                "reconnect attempted before {delay} ms"
            );
            fixture.advance(1);
            fixture.wait_until("reconnect attempt", |fixture| {
                fixture.client.initialize_calls() == attempts + offset + 1
            });
        }
    }

    #[gpui::test]
    async fn manual_retry_skips_the_backoff_delay(app: &mut TestAppContext) {
        let mut fixture = Fixture::new(app).await;
        let _ = fixture.add_remote("me@remote");
        fixture.wait_until("connected", |fixture| fixture.connected());

        fixture.client.set_offline(Some("down".into()));
        fixture
            .client
            .emit_notification(DaemonNotification::ConnectionClosed {
                reason: "down".into(),
            });
        fixture.wait_until("offline retry pending", |fixture| {
            fixture.offline() && fixture.retry_pending()
        });
        fixture.wait_selector("offline-bar");
        fixture.wait_selector("daemon-retry-pending-0");
        fixture.wait_selector("offline-retry-pending");

        let attempts = fixture.client.initialize_calls();
        fixture.advance(1_000);
        fixture.advance(2_000);
        fixture.wait_until("two failed retries", |fixture| {
            fixture.client.initialize_calls() == attempts + 2
        });
        assert!(fixture.retry_pending());
        let attempts = fixture.client.initialize_calls();

        fixture.client.set_offline(None);
        let button = fixture.wait_selector("offline-reconnect-btn");
        fixture
            .view
            .simulate_click(button.center(), Modifiers::default());
        fixture.pump();
        fixture.wait_until("manual reconnect", |fixture| fixture.connected());
        assert_eq!(fixture.client.initialize_calls(), attempts + 1);
    }

    #[gpui::test]
    async fn reconnect_restores_lists_and_resets_backoff(app: &mut TestAppContext) {
        let client = Arc::new(MockDaemonClient::new());
        let workspace = client
            .workspace_add(WorkspaceAddParams {
                path: "/work/project".into(),
                confirmed_common_dir: None,
            })
            .await
            .unwrap()
            .workspace;
        let first = client
            .session_create(SessionCreateParams {
                workspace_id: workspace.id.clone(),
                title: Some("First".into()),
                harness: HarnessKind::DEFAULT.as_str().to_owned(),
                role: None,
                model: None,
            })
            .await
            .unwrap()
            .session;
        let mut fixture = Fixture::with_client(app, client.clone()).await;
        let first_selector: &'static str = format!("session-{}", first.id).leak();
        fixture.wait_selector(first_selector);
        fixture.wait_until("connected", |fixture| fixture.connected());

        fixture.client.set_offline(Some("down".into()));
        fixture
            .client
            .emit_notification(DaemonNotification::ConnectionClosed {
                reason: "down".into(),
            });
        fixture.wait_until("offline retry pending", |fixture| {
            fixture.offline() && fixture.retry_pending()
        });
        let attempts = fixture.client.initialize_calls();
        fixture.advance(1_000);
        fixture.wait_until("first failed retry", |fixture| {
            fixture.client.initialize_calls() == attempts + 1
        });
        fixture.advance(2_000);
        fixture.wait_until("second failed retry", |fixture| {
            fixture.client.initialize_calls() == attempts + 2
        });

        let second = client
            .session_create(SessionCreateParams {
                workspace_id: workspace.id.clone(),
                title: Some("Second".into()),
                harness: HarnessKind::DEFAULT.as_str().to_owned(),
                role: None,
                model: None,
            })
            .await
            .unwrap()
            .session;
        let second_selector: &'static str = format!("session-{}", second.id).leak();
        assert!(
            fixture.view.drawn_bounds(second_selector).is_none(),
            "the new Session must not show while the Daemon is offline"
        );

        fixture.client.set_offline(None);
        let attempts = fixture.client.initialize_calls();
        fixture.advance(4_000);
        fixture.wait_until("reconnected", |fixture| fixture.connected());
        fixture.wait_until("restored Daemon lists", |fixture| {
            fixture.view.drawn_bounds(second_selector).is_some()
        });
        assert_eq!(fixture.client.initialize_calls(), attempts + 1);

        fixture
            .client
            .emit_notification(DaemonNotification::ConnectionClosed {
                reason: "dropped again".into(),
            });
        fixture.wait_until("offline retry pending again", |fixture| {
            fixture.offline() && fixture.retry_pending()
        });
        let attempts = fixture.client.initialize_calls();
        fixture.advance(999);
        assert_eq!(
            fixture.client.initialize_calls(),
            attempts,
            "a successful reconnect must reset the backoff to the 1 s delay"
        );
        fixture.advance(1);
        fixture.wait_until("reconnected at the initial delay", |fixture| {
            fixture.connected()
        });
        assert_eq!(fixture.client.initialize_calls(), attempts + 1);
    }

    #[gpui::test]
    async fn removed_daemon_stops_reconnecting(app: &mut TestAppContext) {
        let mut fixture = Fixture::new(app).await;
        fixture.wait_until("connected", |fixture| fixture.connected());

        let (first, first_client) = fixture.add_remote("me@first");
        let first_pid = fixture.attach_ssh_child(&first);
        first_client.set_offline(Some("down".into()));
        first_client.emit_notification(DaemonNotification::ConnectionClosed {
            reason: "down".into(),
        });
        fixture.wait_until("first remote retry pending", |fixture| {
            first.read_with(&fixture.view, |shell, _| shell.connection.retry_pending())
        });
        let first_attempts = first_client.initialize_calls();
        fixture.shell.update(&mut fixture.view, |shell, cx| {
            shell.remove_remote("me@first", cx);
        });
        fixture.pump();
        fixture.advance(60_000);
        assert_eq!(
            first_client.initialize_calls(),
            first_attempts,
            "a removed Daemon must not retry"
        );
        fixture.wait_process_gone(first_pid, "removed Daemon SSH child");

        let (second, second_client) = fixture.add_remote("me@second");
        let second_pid = fixture.attach_ssh_child(&second);
        let owner_shell = fixture.shell.clone();
        let owner_pid = fixture.attach_ssh_child(&owner_shell);
        second_client.set_offline(Some("down".into()));
        second_client.emit_notification(DaemonNotification::ConnectionClosed {
            reason: "down".into(),
        });
        fixture.client.set_offline(Some("down".into()));
        fixture
            .client
            .emit_notification(DaemonNotification::ConnectionClosed {
                reason: "down".into(),
            });
        fixture.wait_until("pending retries before quit", |fixture| {
            second.read_with(&fixture.view, |shell, _| shell.connection.retry_pending())
                && fixture.offline()
                && fixture.retry_pending()
        });
        let second_attempts = second_client.initialize_calls();
        let owner_attempts = fixture.client.initialize_calls();

        app.update(|cx| ZainoShell::quit(&fixture.shell, cx));
        fixture.wait_process_gone(owner_pid, "owner Daemon SSH child");
        fixture.wait_process_gone(second_pid, "remote Daemon SSH child");
        fixture.advance(60_000);
        assert_eq!(
            fixture.client.initialize_calls(),
            owner_attempts,
            "quitting must stop owner retries"
        );
        assert_eq!(
            second_client.initialize_calls(),
            second_attempts,
            "quitting must stop remote retries"
        );
    }
}
