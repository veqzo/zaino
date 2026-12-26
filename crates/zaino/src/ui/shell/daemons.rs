//! A shell per Daemon keeps every asynchronous reply in its original view.
use super::*;
use crate::model::{settings::RemoteDaemon, workspaces::DaemonId};
use crate::{
    theme::{layout, unit},
    ui::components::{Button, button},
};
use gpui::{Context, Entity, Render, WeakEntity, Window};
use std::sync::Arc;

pub(crate) struct Connections {
    rows: Vec<(String, WeakEntity<ZainoShell>)>,
    sources: Vec<Option<Entity<Arc<ConnectionState>>>>,
    selected: usize,
}

pub(crate) struct OfflineBar {
    connections: Option<Entity<Connections>>,
}

pub(super) fn connections_of(shell: &ZainoShell, cx: &gpui::App) -> Option<Entity<Connections>> {
    shell.settings_page.read(cx).connections.clone()
}

impl OfflineBar {
    pub(super) fn new() -> Self {
        Self { connections: None }
    }

    fn set_connections(&mut self, connections: Entity<Connections>, cx: &mut Context<Self>) {
        self.connections = Some(connections);
        cx.notify();
    }
}

impl Render for OfflineBar {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl gpui::IntoElement {
        crate::ui::count_render!(crate::ui::redraw_budget::View::OfflineBar);
        let Some(connections) = self.connections.clone() else {
            return div();
        };
        div()
            .debug_selector(|| "offline-bar".into())
            .size_full()
            .p(unit(6.0))
            .border_b_1()
            .border_color(colors::BORDER_FAINT.to_hsla())
            .child(connections)
    }
}

impl ZainoShell {
    fn reconnect(&mut self, cx: &mut Context<Self>) {
        if self.connection.is_offline() {
            self.retry_daemon(cx);
        } else if self.connection.is_connected() && !self.quitting {
            *self.connection = ConnectionState::Retrying;
            self.workspace_shell.watch = None;
            self.reset_session_streams();
            self.set_client(None, cx);
            self.start_daemon_connection(super::Launch::Fresh, cx);
            cx.notify();
        }
    }

    /// The Daemon list above an offline page, inset so it follows the rounded main panel.
    pub(super) fn offline_bar(&mut self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        // The draw of the shell reads each connection, so a change also draws the new height.
        let connections = connections_of(self, cx)?;
        let height = connections.read(cx).bar_height_design(cx);
        if connections.read(cx).rows.len() <= 1 {
            return None;
        }
        Some(
            div().w_full().flex_none().h(unit(height)).child(
                self.offline_bar_view
                    .clone()
                    .cached(gpui::StyleRefinement::default().size_full()),
            ),
        )
    }

    pub(super) fn start_remotes(&mut self, entries: &[RemoteDaemon], cx: &mut Context<Self>) {
        let mut seen = std::collections::BTreeSet::new();
        let mut remotes = Vec::new();
        for entry in entries {
            if !seen.insert(&entry.destination) {
                continue;
            }
            let daemon = DaemonId(Some(entry.destination.clone()));
            let rt = self.tokio_rt.clone();
            let fonts = self.fonts.clone();
            let peer = cx.new(|cx| {
                let settings = crate::model::client_settings_path().ok();
                let tabs = settings
                    .as_ref()
                    .map(|path| path.with_file_name(daemon.tabs_file()));
                let page =
                    cx.new(|cx| SettingsPage::for_remote(&self.settings_page, daemon.clone(), cx));
                let mut peer = Self::build(rt, fonts, page, cx);
                peer.daemon = daemon;
                peer.workspace_shell.path = tabs;
                peer.state.navigate(NavRoute::Workspace);
                peer.start_daemon_connection(super::Launch::Fresh, cx);
                peer
            });
            remotes.push((entry.label.clone(), peer));
        }
        self.set_remotes(remotes, cx);
    }

    pub(super) fn set_remotes(
        &mut self,
        remotes: Vec<(String, Entity<Self>)>,
        cx: &mut Context<Self>,
    ) {
        let mut rows = vec![("Local".into(), cx.weak_entity())];
        let mut pages = vec![self.settings_page.clone()];
        let mut sources = vec![self.connection.entity.clone()];
        let daemon_count = remotes.len() + 1;
        self.daemon_count = daemon_count;
        for (label, peer) in remotes {
            peer.update(cx, |peer, cx| {
                peer.daemon_count = daemon_count;
                peer.daemon_label = Some(label.clone());
                peer.publish_models(cx);
            });
            rows.push((label, peer.downgrade()));
            pages.push(peer.read(cx).settings_page.clone());
            sources.push(peer.read(cx).connection.entity.clone());
            self.remotes.push(peer);
        }
        let connections = cx.new(|cx| {
            for source in sources.iter().flatten() {
                cx.observe(source, |_, _, cx| cx.notify()).detach();
            }
            Connections {
                rows,
                sources,
                selected: 0,
            }
        });
        for page in &pages {
            page.update(cx, |page, cx| {
                page.set_connections(connections.clone(), &pages, cx);
            });
        }
        let mut bars = vec![self.offline_bar_view.clone()];
        bars.extend(
            self.remotes
                .iter()
                .map(|peer| peer.read(cx).offline_bar_view.clone()),
        );
        for bar in bars {
            bar.update(cx, |bar, cx| bar.set_connections(connections.clone(), cx));
        }
        self.sync_palette_models(cx);
        let peers = self.remotes.clone();
        cx.defer(move |cx| {
            for peer in peers {
                peer.update(cx, ZainoShell::sync_palette_models);
            }
        });
        cx.notify();
    }
}

impl Connections {
    fn bar_height_design(&self, cx: &gpui::App) -> f32 {
        let mut height = 13.0;
        for (index, source) in self.sources.iter().enumerate() {
            let has_button = index != self.selected
                && source
                    .as_ref()
                    .is_some_and(|source| source.read(cx).is_offline());
            height += if has_button { 42.0 } else { 31.5 };
        }
        let count = self.rows.len();
        if count > 1 {
            let gaps = u16::try_from(count.saturating_sub(1)).unwrap_or(u16::MAX);
            height += 4.0 * f32::from(gaps);
        }
        height
    }

    pub(crate) fn connected_settings(&self, cx: &gpui::App) -> Vec<(String, Entity<SettingsPage>)> {
        self.rows
            .iter()
            .filter_map(|(name, weak)| {
                let shell = weak.upgrade()?;
                let shell = shell.read(cx);
                shell
                    .connection
                    .is_connected()
                    .then(|| (name.clone(), shell.settings_page.clone()))
            })
            .collect()
    }
    #[cfg(test)]
    pub(super) fn selected(&self) -> usize {
        self.selected
    }

    pub(super) fn palette_models(
        &self,
        current: &Entity<ZainoShell>,
        own: Option<Entity<Arc<crate::model::workspaces::Workspaces>>>,
        cx: &gpui::App,
    ) -> Vec<Entity<Arc<crate::model::workspaces::Workspaces>>> {
        let mut models = Vec::new();
        let mut included_own = false;
        for (_, weak) in &self.rows {
            if weak.entity_id() == current.entity_id() {
                included_own = true;
                if let Some(own) = &own {
                    models.push(own.clone());
                }
            } else if let Some(shell) = weak.upgrade()
                && let Some(model) = shell.read(cx).workspace_shell.model.entity.clone()
            {
                models.push(model);
            }
        }
        if !included_own && let Some(own) = own {
            models.push(own);
        }
        models
    }

    fn activate(&mut self, index: usize, cx: &mut Context<Self>) -> Option<Entity<ZainoShell>> {
        let target = self.rows.get(index)?.1.upgrade()?;
        if let Some(old) = self.rows.get(self.selected).and_then(|row| row.1.upgrade()) {
            old.update(cx, |shell, cx| {
                shell.focus_lost = None;
                shell.clock.update(cx, |clock, _| clock.hide());
            });
        }
        if let Some(local) = self.rows.first().and_then(|row| row.1.upgrade()) {
            let remote = (index != 0).then(|| target.clone());
            local.update(cx, |shell, cx| {
                shell.selected_remote = remote;
                cx.notify();
            });
        }
        self.selected = index;
        cx.notify();
        Some(target)
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(target) = self.activate(index, cx) {
            target.update(cx, |shell, cx| {
                shell.state.navigate(NavRoute::Settings);
                cx.notify();
            });
        }
    }

    pub(super) fn open_session(
        &mut self,
        daemon: Option<&str>,
        session_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ZainoShell>> {
        let index = self.rows.iter().position(|(_, weak)| {
            weak.upgrade()
                .is_some_and(|shell| shell.read(cx).daemon.0.as_deref() == daemon)
        })?;
        let target = self.activate(index, cx)?;
        let session_id = session_id.to_owned();
        target.update(cx, |shell, cx| {
            shell.change_workspace_tabs(cx, |model| model.open_session(&session_id, false));
        });
        Some(target)
    }
}

impl Render for Connections {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = div().flex().flex_col().gap(unit(4.0)).text_size(unit(13.0));
        for (index, (label, peer)) in self.rows.iter().enumerate() {
            let Some(peer) = peer.upgrade() else { continue };
            let Some(source) = &self.sources[index] else {
                continue;
            };
            let state = &**source.read(cx);
            let selected = index == self.selected;
            let status = match state {
                ConnectionState::Connected { .. } => "Connected".to_owned(),
                ConnectionState::Offline { .. } if selected => "Offline".to_owned(),
                ConnectionState::Offline { reason } => format!("Offline · {reason}"),
                _ => "Connecting…".to_owned(),
            };
            let color = if state.is_connected() {
                colors::SUCCESS
            } else {
                colors::IDLE
            };
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap(unit(8.0))
                    .px(unit(8.0))
                    .py(unit(6.0))
                    .when(index == self.selected, |row| {
                        row.rounded(unit(layout::ROW_RADIUS))
                            .bg(colors::BG_SELECTED.to_hsla())
                    })
                    .child(div().size(unit(6.0)).rounded_full().bg(color.to_hsla()))
                    .child(
                        div()
                            .id(gpui::SharedString::from(format!("daemon-select-{index}")))
                            .debug_selector(|| format!("daemon-select-{index}"))
                            .keyboard_control()
                            .flex_1()
                            .min_w(unit(0.))
                            .truncate()
                            .tooltip(crate::ui::sync_row::sync_tooltip(status.clone().into()))
                            .cursor_pointer()
                            .text_color(colors::TEXT.to_hsla())
                            .on_click(cx.listener(move |this, _, _, cx| this.select(index, cx)))
                            .child(format!("{label} · {status}")),
                    )
                    .when(state.is_offline() && !selected, |row| {
                        row.child(
                            button(
                                format!("daemon-reconnect-{index}"),
                                Button::Quiet,
                                true,
                                window,
                                cx,
                            )
                            .debug_selector(|| format!("daemon-reconnect-{index}"))
                            .on_click(move |_, _, cx| {
                                peer.update(cx, ZainoShell::reconnect);
                            })
                            .child("Reconnect"),
                        )
                    }),
            );
        }
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon_client::MockDaemonClient;
    use crate::ui::test_frames::DrawnBounds as _;
    use gpui::TestBackgroundExecutorExt as _;
    use gpui::{Modifiers, TestAppContext};
    use std::time::Duration;
    use zaino_protocol::{ConfigCategoryKind, ConfigListResult, StoreEntrySummary};

    #[gpui::test]
    async fn daemon_scope_reconnect_targets_only_selected_row(app: &mut TestAppContext) {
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
            let mut shell = ZainoShell::new_with_client(rt.clone(), fonts, client, init, cx);
            shell.start_remotes(
                &[RemoteDaemon {
                    destination: "-invalid".into(),
                    label: "Offline".into(),
                }],
                cx,
            );
            shell.state.navigate(NavRoute::Settings);
            shell
        });
        let view = &mut view;
        rt.block_on(tokio::task::yield_now());
        view.run_until_parked_with_frame();
        assert!(view.drawn_bounds("settings-github-tickets-1").is_none());
        let button = view.drawn_bounds("daemon-reconnect-1").unwrap();
        assert_eq!(button.size.height, px(30.));
        assert!(button.right() < view.drawn_bounds("Daemon").unwrap().right());
        view.simulate_click(button.center(), Modifiers::default());
        view.update(|_, cx| {
            let local = root.read(cx);
            assert!(local.connection.is_connected());
            assert_eq!(
                *local.remotes[0].read(cx).connection,
                ConnectionState::Retrying
            );
        });
    }

    async fn settings_window(
        app: &mut TestAppContext,
    ) -> (Arc<Runtime>, Entity<ZainoShell>, gpui::VisualTestContext) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap(),
        );
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        let local = Arc::new(MockDaemonClient::new());
        let remote = Arc::new(MockDaemonClient::new());
        let init = local.initialize().await.unwrap();
        let other = remote.initialize().await.unwrap();
        let (root, mut view) = app.add_window_view(|_, cx| {
            // An asynchronous device settings load could reset the test's motion preference.
            let build = |client: Arc<MockDaemonClient>, init, cx: &mut Context<ZainoShell>| {
                let page = cx.new(|cx| SettingsPage::new(rt.clone(), None, cx));
                let mut shell = ZainoShell::build(rt.clone(), fonts.clone(), page, cx);
                shell.attach_daemon(client, init, None, cx);
                shell
            };
            let mut shell = build(local, init, cx);
            let peer = cx.new(|cx| build(remote, other, cx));
            shell.set_remotes(vec![("Build".into(), peer)], cx);
            shell.state.navigate(NavRoute::Settings);
            shell
        });
        let view = &mut view;
        (rt, root, view.clone())
    }

    #[gpui::test]
    async fn settings_column_scales(app: &mut TestAppContext) {
        let (_rt, _root, mut view) = settings_window(app).await;
        let view = &mut view;
        for (width, height, base, expected) in [
            (1024., 700., 16., 600.),
            (1280., 800., 16., 600.),
            (1920., 1080., 20., 750.),
            // Below the design width at 150 %, Settings keeps its 580-unit
            // scrollable minimum (798 = 580 * 1.5 - 2 * 24 * 1.5 padding).
            (1024., 700., 24., 798.),
            (1280., 800., 24., 828.),
        ] {
            view.simulate_resize(gpui::size(px(width), px(height)));
            view.update(|window, _| {
                window.set_rem_size(px(base));
                crate::ui::full_redraw(window);
            });
            view.run_until_parked_with_frame();
            let column = view.drawn_bounds("settings-panel").unwrap();
            let card = view.drawn_bounds("Daemon").unwrap();
            assert_eq!(card.size.width, px(expected));
            assert_eq!(card.center().x, column.center().x);
            assert_eq!(
                view.drawn_bounds("Editor").unwrap().size.width,
                card.size.width
            );
            assert_eq!(
                view.drawn_bounds("settings-machine").unwrap().left() - card.left(),
                px(1. + base)
            );
        }
    }

    #[gpui::test]
    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    async fn remote_switch_reverses_during_slide(app: &mut TestAppContext) {
        let (rt, root, mut view) = settings_window(app).await;
        let view = &mut view;
        view.simulate_resize(gpui::size(px(1200.), px(3000.)));
        rt.block_on(tokio::task::yield_now());
        view.run_until_parked_with_frame();
        let position = |view: &mut gpui::VisualTestContext| {
            view.drawn_bounds("settings-github-tickets-1-knob")
                .unwrap()
                .left()
        };
        let start = position(view);
        let change = |view: &mut gpui::VisualTestContext, expected| {
            let switch = view.drawn_bounds("settings-github-tickets-1").unwrap();
            view.simulate_click(switch.center(), Modifiers::default());
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                rt.block_on(tokio::task::yield_now());
                view.run_until_parked_with_frame();
                if view.update(|_, cx| root.read(cx).remotes[0].read(cx).show_github_tickets(cx))
                    == expected
                {
                    break;
                }
                assert!(Instant::now() < deadline);
            }
        };
        let advance = |view: &mut gpui::VisualTestContext, ms| {
            view.background_executor()
                .advance_clock(Duration::from_millis(ms));
            view.update(|window, _| crate::ui::full_redraw(window));
            view.run_until_parked_with_frame();
            position(view)
        };
        change(view, false);
        let middle = advance(view, 20);
        assert!(
            middle > start - px(12.) && middle < start,
            "{start:?} to {middle:?}"
        );
        change(view, true);
        assert_eq!(position(view), middle);
        let returning = advance(view, 20);
        assert!(returning > middle && returning < start);
        assert_eq!(advance(view, 120), start);
        change(view, false);
        assert_eq!(advance(view, 140), start - px(12.));
    }

    #[gpui::test]
    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    async fn github_switch_tracks_remote_settings_and_connection(app: &mut TestAppContext) {
        let (rt, root, mut view) = settings_window(app).await;
        let view = &mut view;
        assert!(
            view.drawn_bounds("settings-session-progress-sidebar")
                .is_none(),
            "the removed sidebar progress switch must not render"
        );
        assert!(view.drawn_bounds("settings-github-tickets-0").is_some());
        assert!(view.drawn_bounds("settings-github-tickets-1").is_some());
        view.simulate_resize(gpui::size(px(1200.), px(3000.)));
        rt.block_on(tokio::task::yield_now());
        view.run_until_parked_with_frame();
        view.update(|_, cx| cx.set_reduce_motion(true));
        let knob = "settings-github-tickets-1-knob";
        let before = view.drawn_bounds(knob).unwrap().origin.x;
        let switch = view.drawn_bounds("settings-github-tickets-1").unwrap();
        view.simulate_click(switch.center(), Modifiers::default());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            rt.block_on(tokio::task::yield_now());
            view.run_until_parked_with_frame();
            if view.update(|_, cx| {
                let local = root.read(cx);
                assert!(local.show_github_tickets(cx));
                !local.remotes[0].read(cx).show_github_tickets(cx)
            }) {
                break;
            }
            assert!(Instant::now() < deadline, "remote switch did not change");
        }
        assert_eq!(view.drawn_bounds(knob).unwrap().origin.x, before - px(12.));
        let peer = view.update(|_, cx| root.read(cx).remotes[0].clone());
        let connected = peer.update(view, |shell, cx| {
            cx.notify();
            std::mem::replace(&mut *shell.connection, ConnectionState::Retrying)
        });
        view.run_until_parked_with_frame();
        assert!(view.drawn_bounds("settings-github-tickets-1").is_none());
        peer.update(view, |shell, cx| {
            *shell.connection = connected;
            cx.notify();
        });
        view.run_until_parked_with_frame();
        assert_eq!(view.drawn_bounds(knob).unwrap().origin.x, before - px(12.));
    }

    #[gpui::test]
    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    async fn daemon_scope_settings_selects_remote_store(app: &mut TestAppContext) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap(),
        );
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        let local = Arc::new(MockDaemonClient::new());
        let remote = Arc::new(MockDaemonClient::new());
        remote.set_config_entries(ConfigListResult {
            entries: vec![StoreEntrySummary {
                path: "rules/remote.md".into(),
                category: ConfigCategoryKind::Rules,
                name: "remote".into(),
                approx_tokens: None,
                drifted: false,
                native_path: None,
                one_to_one: false,
                adopt_into_source: false,
            }],
        });
        let init = local.initialize().await.unwrap();
        let other = remote.initialize().await.unwrap();
        let (root, mut view) = app.add_window_view(|_, cx| {
            let mut shell = ZainoShell::new_with_client(rt.clone(), fonts.clone(), local, init, cx);
            let peer =
                cx.new(|cx| ZainoShell::new_with_client(rt.clone(), fonts, remote, other, cx));
            shell.set_remotes(vec![("Build".into(), peer)], cx);
            shell.state.navigate(NavRoute::Settings);
            shell
        });
        let view = &mut view;
        let button = view.drawn_bounds("daemon-select-1").unwrap();
        view.simulate_click(button.center(), Modifiers::default());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            rt.block_on(tokio::task::yield_now());
            view.run_until_parked_with_frame();
            if view.update(|_, cx| {
                let selected = root.read(cx).selected_remote.as_ref().unwrap().read(cx);
                selected.files_view.read(cx).selected_path() == Some("rules/remote.md")
            }) {
                break;
            }
            assert!(Instant::now() < deadline);
        }
    }
}
