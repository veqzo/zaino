//! Root Phase 1 GPUI window shell (`DESIGN.md` §3, §15.1).

mod packages;

use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Context, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _,
    Render, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use tokio::runtime::Runtime;
use tokio::sync::oneshot;

use crate::assets::FontFamilies;
use crate::daemon_client::DaemonClient;
use crate::daemon_launcher::{DaemonLaunchConfig, ManagedDaemonProcess, connect_or_launch};
use crate::model::packages::SkillPackagesViewModel;
use crate::model::{AgentConfigMode, ConnectionState, NavRoute, ShellState, SidebarItem};
use crate::motion::Tween;
use crate::theme::{colors, layout};
use crate::ui::sidebar::{SidebarFocus, render_sidebar};
use crate::ui::views::skill_packages::{self, SkillPackagesFocus};

/// Root Phase 1 GPUI view owning shell state, daemon connection, and keyboard focus.
pub struct ZainoShell {
    tokio_rt: Arc<Runtime>,
    fonts: FontFamilies,
    state: ShellState,
    connection: ConnectionState,
    client: Option<Arc<dyn DaemonClient>>,
    managed_daemon: Option<ManagedDaemonProcess>,
    sidebar_focus: SidebarFocus,
    packages_focus: SkillPackagesFocus,
    skill_packages: SkillPackagesViewModel,
    retry_focus: FocusHandle,
    retry_focus_pending: bool,
    view_rise: Tween,
}

impl ZainoShell {
    /// Creates the Phase 1 shell and starts connecting / auto-launching `zaino-daemon` in the background.
    pub fn new(tokio_rt: Arc<Runtime>, fonts: FontFamilies, cx: &mut Context<Self>) -> Self {
        let mut shell = Self {
            tokio_rt,
            fonts,
            state: ShellState::default(),
            connection: ConnectionState::Connecting,
            client: None,
            managed_daemon: None,
            sidebar_focus: SidebarFocus::new(cx),
            packages_focus: SkillPackagesFocus::new(cx),
            skill_packages: SkillPackagesViewModel::new(),
            retry_focus: cx.focus_handle(),
            retry_focus_pending: false,
            view_rise: Tween::settled(0.0, Duration::from_millis(180), false),
        };
        shell.start_daemon_connection(cx);
        shell
    }

    fn start_daemon_connection(&mut self, cx: &mut Context<Self>) {
        let rt = Arc::clone(&self.tokio_rt);
        let (tx, rx) = oneshot::channel();
        rt.spawn(async move {
            let outcome = match DaemonLaunchConfig::from_env() {
                Ok(config) => connect_or_launch(&config)
                    .await
                    .map_err(|err| err.to_string()),
                Err(err) => Err(err.to_string()),
            };
            drop(tx.send(outcome));
        });

        cx.spawn(async move |this, cx| {
            let outcome = rx
                .await
                .unwrap_or_else(|_| Err("daemon connection task stopped unexpectedly".to_owned()));
            drop(this.update(cx, |shell, cx| {
                match outcome {
                    Ok(launched) => {
                        shell.connection.mark_connected(launched.init);
                        shell.client = Some(Arc::new(launched.client));
                        shell.managed_daemon = launched.process;
                        shell.listen_for_daemon_notifications(cx);
                        if shell.state.route == NavRoute::SkillPackages {
                            shell.reload_skill_packages(cx);
                        }
                    }
                    Err(reason) => {
                        tracing::warn!(%reason, "zaino-daemon unavailable; entering offline state");
                        shell.connection.mark_offline(reason);
                        shell.retry_focus_pending = true;
                    }
                }
                cx.notify();
            }));
        })
        .detach();
    }

    fn listen_for_daemon_notifications(&self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let mut notifications = client.subscribe_notifications();

        cx.spawn(async move |this, cx| {
            loop {
                match notifications.recv().await {
                    Ok(notification) => {
                        let updated = this.update(cx, |shell, cx| {
                            let was_connected = shell.connection.is_connected();
                            shell.connection.apply_notification(&notification);
                            if was_connected
                                && shell.skill_packages.apply_notification(&notification)
                            {
                                shell.reload_skill_packages(cx);
                            }
                            if was_connected && shell.connection.is_offline() {
                                shell.client = None;
                                shell.retry_focus_pending = true;
                                cx.notify();
                            }
                        });
                        if updated.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "daemon notification receiver lagged");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        })
        .detach();
    }

    fn retry_daemon(&mut self, cx: &mut Context<Self>) {
        if !self.connection.begin_retry() {
            return;
        }
        self.retry_focus_pending = false;
        self.client = None;
        self.managed_daemon = None;
        self.start_daemon_connection(cx);
        cx.notify();
    }

    fn activate_sidebar(
        &mut self,
        item: SidebarItem,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prev_route = self.state.route;
        let should_sync = self.state.activate_sidebar_item(item);
        if self.state.route != prev_route {
            self.view_rise =
                Tween::settled(8.0, Duration::from_millis(180), self.state.reduce_motion);
            self.view_rise.retarget(0.0);
        }
        if item == SidebarItem::SkillPackages && self.connection.is_connected() {
            self.reload_skill_packages(cx);
        }
        if should_sync && let Some(client) = self.client.clone() {
            let rt = Arc::clone(&self.tokio_rt);
            rt.spawn(async move {
                if let Err(err) = client.sync_run().await {
                    tracing::warn!(error = %err, "sync.run failed");
                }
            });
        }
        cx.notify();
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.skill_packages.add_dialog.is_some() {
            match event.keystroke.key.as_str() {
                "escape" => {
                    self.skill_packages.close_add_dialog();
                    cx.notify();
                }
                "enter" => self.packages_dialog_enter(cx),
                _ => {}
            }
            return;
        }

        match event.keystroke.key.as_str() {
            "down" => {
                let next = self
                    .sidebar_focus
                    .focused_item(window)
                    .map_or(SidebarItem::AgentConfig, SidebarItem::next);
                window.focus(self.sidebar_focus.handle(next), cx);
                cx.notify();
            }
            "up" => {
                let prev = self
                    .sidebar_focus
                    .focused_item(window)
                    .map_or(SidebarItem::Settings, SidebarItem::prev);
                window.focus(self.sidebar_focus.handle(prev), cx);
                cx.notify();
            }
            "enter" => {
                // Focused buttons and rows activate natively on Enter. Only seed focus when
                // nothing is focused yet, so one Enter does not activate a row twice.
                if self.retry_focus.is_focused(window) {
                    return;
                }
                if self.sidebar_focus.focused_item(window).is_none() {
                    window.focus(self.sidebar_focus.handle(SidebarItem::AgentConfig), cx);
                    cx.notify();
                }
            }
            "escape" => {
                window.blur(cx);
                cx.notify();
            }
            _ => {}
        }
    }

    fn render_main_panel(&mut self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let rise_offset = if self.state.reduce_motion {
            0.0
        } else {
            self.view_rise.value()
        };

        let content = match &self.connection {
            ConnectionState::Connecting | ConnectionState::Retrying => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(colors::TEXT_3.to_hsla())
                        .child("Connecting to zaino-daemon…"),
                ),
            ConnectionState::Offline { reason } => {
                let retry_focused = self.retry_focus.is_focused(window);
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .text_size(px(18.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(colors::TEXT.to_hsla())
                            .child("Daemon offline"),
                    )
                    .child(
                        div()
                            .max_w(px(440.0))
                            .text_size(px(13.0))
                            .text_color(colors::TEXT_3.to_hsla())
                            .child(reason.clone()),
                    )
                    .child(
                        div()
                            .id("offline-retry-btn")
                            .track_focus(&self.retry_focus)
                            .px(px(16.0))
                            .py(px(8.0))
                            .rounded(px(layout::BUTTON_RADIUS))
                            .bg(colors::PRIMARY_BG.to_hsla())
                            .text_color(colors::PRIMARY_FG.to_hsla())
                            .text_size(px(13.0))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .border(px(layout::FOCUS_RING_WIDTH))
                            .border_color(if retry_focused {
                                colors::ACCENT.to_hsla()
                            } else {
                                colors::TRANSPARENT.to_hsla()
                            })
                            .cursor_pointer()
                            .hover(|style| style.bg(colors::PRIMARY_HOVER.to_hsla()))
                            .on_click(cx.listener(|this, _, _, cx| this.retry_daemon(cx)))
                            .child("Retry"),
                    )
            }
            ConnectionState::Connected { .. } if self.state.route == NavRoute::SkillPackages => {
                skill_packages::render_skill_packages_page(
                    &self.skill_packages,
                    &self.fonts,
                    &self.packages_focus,
                    window,
                    cx,
                )
            }
            ConnectionState::Connected {
                daemon_version,
                machine,
                ..
            } => {
                let (title, subtitle, subtitle_mono) = match self.state.route {
                    NavRoute::AgentConfig(AgentConfigMode::Files) => {
                        match &self.state.selected_store_file {
                            Some(path) => ("Agent config", path.clone(), true),
                            None => (
                                "Agent config",
                                format!("Connected to zaino-daemon {daemon_version}"),
                                false,
                            ),
                        }
                    }
                    NavRoute::AgentConfig(AgentConfigMode::Effective) => (
                        "Agent config · Effective",
                        format!("Machine: {}", machine.as_deref().unwrap_or("unconfigured")),
                        false,
                    ),
                    NavRoute::SkillPackages => ("Skill packages", String::new(), false),
                    NavRoute::Settings => (
                        "Settings",
                        format!(
                            "Daemon {daemon_version} · Machine {}",
                            machine.as_deref().unwrap_or("unconfigured")
                        ),
                        false,
                    ),
                };

                div()
                    .size_full()
                    .p(px(24.0))
                    .pt(px(24.0 + rise_offset))
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .child(
                        div()
                            .text_size(px(22.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(colors::TEXT.to_hsla())
                            .child(title),
                    )
                    .child(
                        div()
                            .font_family(if subtitle_mono {
                                self.fonts.mono.clone()
                            } else {
                                self.fonts.ui.clone()
                            })
                            .text_size(px(13.0))
                            .text_color(colors::TEXT_3.to_hsla())
                            .child(subtitle),
                    )
            }
        };

        div()
            .flex_1()
            .h_full()
            .pt(px(layout::MAIN_PANEL_MARGIN))
            .pr(px(layout::MAIN_PANEL_MARGIN))
            .pb(px(layout::MAIN_PANEL_MARGIN))
            .child(
                div()
                    .size_full()
                    .rounded(px(layout::PANEL_RADIUS))
                    .border_1()
                    .border_color(colors::BORDER_FAINT.to_hsla())
                    .bg(colors::BG_SURFACE.to_hsla())
                    .overflow_hidden()
                    .child(content),
            )
    }
}

impl Drop for ZainoShell {
    fn drop(&mut self) {
        let Some(process) = self.managed_daemon.take() else {
            return;
        };
        process.stop_in_background(self.client.take(), Arc::clone(&self.tokio_rt));
    }
}

impl Render for ZainoShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.connection.is_offline() && self.retry_focus_pending {
            self.retry_focus_pending = false;
            cx.on_next_frame(window, |this, window, cx| {
                window.focus(&this.retry_focus, cx);
                cx.notify();
            });
        }

        if !self.state.reduce_motion && self.view_rise.active() {
            window.request_animation_frame();
        }

        let sidebar = render_sidebar(
            &self.state,
            &self.sidebar_focus,
            self.connection.is_connected(),
            window,
            cx,
            Self::activate_sidebar,
        );
        let main_panel = self.render_main_panel(window, cx);

        div()
            .id("zaino-shell-root")
            .size_full()
            .font_family(self.fonts.ui.clone())
            .bg(colors::BG_WINDOW.to_hsla())
            .text_color(colors::TEXT.to_hsla())
            .flex()
            .flex_row()
            .on_key_down(cx.listener(Self::handle_key_down))
            .child(sidebar)
            .child(main_panel)
    }
}
