//! A shell per Daemon keeps every asynchronous reply in its original view.
use super::*;
use crate::model::connection::OtherDaemonWaiting;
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
    observed_models: Vec<gpui::EntityId>,
    workspace_observations: Vec<Subscription>,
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
            self.reconnect_timer = None;
            self.auto_reconnect = true;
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

    fn spawn_remote_shell(&self, entry: &RemoteDaemon, cx: &mut Context<Self>) -> Entity<Self> {
        let daemon = DaemonId(Some(entry.transport.id().to_owned()));
        let rt = self.tokio_rt.clone();
        let fonts = self.fonts.clone();
        let local_settings = self.settings_page.clone();
        cx.new(|cx| {
            let settings = crate::model::client_settings_path().ok();
            let tabs = settings
                .as_ref()
                .map(|path| path.with_file_name(daemon.tabs_file()));
            let page = cx.new(|cx| SettingsPage::for_remote(&local_settings, daemon.clone(), cx));
            let mut peer = Self::build(rt, fonts, page, cx);
            peer.daemon = daemon;
            peer.remote = Some(entry.transport.clone());
            peer.workspace_shell.path = tabs;
            peer.state.navigate(NavRoute::Workspace);
            peer.start_daemon_connection(super::Launch::Fresh, cx);
            peer
        })
    }

    pub(super) fn start_remotes(&mut self, entries: &[RemoteDaemon], cx: &mut Context<Self>) {
        let mut seen = std::collections::BTreeSet::new();
        let mut remotes = Vec::new();
        for entry in entries {
            if !seen.insert(entry.transport.id()) {
                continue;
            }
            let peer = self.spawn_remote_shell(entry, cx);
            remotes.push((entry.label.clone(), peer));
        }
        self.set_remotes(remotes, cx);
    }

    pub(super) fn add_remote(&mut self, entry: &RemoteDaemon, cx: &mut Context<Self>) {
        if self.quitting || self.daemon.0.is_some() {
            return;
        }
        let exists = self
            .remotes
            .iter()
            .any(|peer| peer.read(cx).daemon.0.as_deref() == Some(entry.transport.id()));
        if exists {
            return;
        }
        let peer = self.spawn_remote_shell(entry, cx);
        let label = entry.label.clone();
        peer.update(cx, |peer, _| {
            peer.daemon_label = Some(label);
        });
        self.remotes.push(peer);
        self.rebuild_connections(cx);
    }

    pub(super) fn remove_remote(&mut self, destination: &str, cx: &mut Context<Self>) {
        if self.daemon.0.is_some() {
            return;
        }
        let Some(pos) = self
            .remotes
            .iter()
            .position(|peer| peer.read(cx).daemon.0.as_deref() == Some(destination))
        else {
            return;
        };
        let removed = self.remotes.remove(pos);
        let was_selected = self
            .selected_remote
            .as_ref()
            .is_some_and(|selected| selected.entity_id() == removed.entity_id());
        self.settings_page.update(cx, |page, cx| {
            page.clear_daemon_dialogs_for(destination, cx);
        });
        removed.update(cx, |peer, cx| {
            peer.quitting = true;
            peer.auto_reconnect = false;
            peer.reconnect_timer = None;
            peer.notification_listener = None;
            peer.connecting = None;
            peer.workspace_shell.watch = None;
            peer.reset_session_streams();
            if let Some(cleanup) = peer.cleanup.take() {
                peer.tokio_rt.spawn(async move {
                    cleanup.stop().await;
                });
            }
            peer.set_client(None, cx);
        });
        if was_selected {
            self.retry_focus_pending = true;
        }
        self.rebuild_connections(cx);
    }

    pub(super) fn set_remotes(
        &mut self,
        remotes: Vec<(String, Entity<Self>)>,
        cx: &mut Context<Self>,
    ) {
        for (label, peer) in remotes {
            peer.update(cx, |peer, _| {
                peer.daemon_label = Some(label);
            });
            self.remotes.push(peer);
        }
        self.rebuild_connections(cx);
    }

    fn rebuild_connections(&mut self, cx: &mut Context<Self>) {
        let old_connections = connections_of(self, cx);
        let self_id = cx.entity_id();
        let self_daemon = &self.daemon;
        let read_daemon = |weak: &WeakEntity<Self>, cx: &gpui::App| {
            if weak.entity_id() == self_id {
                Some(self_daemon.clone())
            } else {
                weak.upgrade().map(|shell| shell.read(cx).daemon.clone())
            }
        };
        let selected_daemon = old_connections.as_ref().and_then(|conn| {
            let conn = conn.read(cx);
            let old_idx = conn.selected();
            conn.rows
                .get(old_idx)
                .and_then(|(_, weak)| read_daemon(weak, cx))
        });
        let old_daemon_by_index: Vec<DaemonId> =
            old_connections.as_ref().map_or_else(Vec::new, |conn| {
                conn.read(cx)
                    .rows
                    .iter()
                    .filter_map(|(_, weak)| read_daemon(weak, cx))
                    .collect()
            });

        let mut rows = vec![("Local".into(), cx.weak_entity())];
        let mut pages = vec![self.settings_page.clone()];
        let mut sources = vec![self.connection.entity.clone()];
        let mut new_daemons = vec![self.daemon.clone()];
        let daemon_count = self.remotes.len() + 1;
        self.daemon_count = daemon_count;
        for peer in &self.remotes {
            let (label, page, source, daemon) = {
                let p = peer.read(cx);
                let label = p
                    .daemon_label
                    .clone()
                    .or_else(|| p.daemon.0.clone())
                    .unwrap_or_else(|| "Remote".into());
                (
                    label,
                    p.settings_page.clone(),
                    p.connection.entity.clone(),
                    p.daemon.clone(),
                )
            };
            rows.push((label, peer.downgrade()));
            pages.push(page);
            sources.push(source);
            new_daemons.push(daemon);
        }

        let selected = selected_daemon
            .as_ref()
            .and_then(|id| new_daemons.iter().position(|d| d == id))
            .unwrap_or(0);
        self.selected_remote = (selected > 0)
            .then(|| self.remotes.get(selected - 1).cloned())
            .flatten();

        let connections = cx.new(|cx| {
            for source in sources.iter().flatten() {
                cx.observe(source, |_, _, cx| cx.notify()).detach();
            }
            Connections {
                rows,
                sources,
                selected,
                observed_models: Vec::new(),
                workspace_observations: Vec::new(),
            }
        });
        for page in &pages {
            page.update(cx, |page, cx| {
                if let crate::ui::views::settings::Section::Daemon(old_idx) = page.section {
                    let mapped = old_daemon_by_index
                        .get(old_idx)
                        .and_then(|id| new_daemons.iter().position(|d| d == id));
                    page.section = match mapped {
                        Some(new_idx) => crate::ui::views::settings::Section::Daemon(new_idx),
                        None => crate::ui::views::settings::Section::Daemons,
                    };
                }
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
                peer.update(cx, |peer, cx| {
                    peer.daemon_count = daemon_count;
                    peer.publish_models(cx);
                    peer.sync_palette_models(cx);
                });
            }
        });
        cx.notify();
    }
}

impl Connections {
    pub(crate) fn last_sync(&self, daemon: &DaemonId, cx: &gpui::App) -> String {
        self.rows
            .iter()
            .filter_map(|(_, weak)| weak.upgrade())
            .find(|shell| &shell.read(cx).daemon == daemon)
            .map_or_else(
                || "Unknown".into(),
                |shell| {
                    shell
                        .read(cx)
                        .sync
                        .last_sync_label(cx.background_executor().now())
                },
            )
    }
    pub(crate) fn name(&self, index: usize) -> &str {
        &self.rows[index].0
    }
    pub(crate) fn offline(&self, index: usize, cx: &gpui::App) -> Option<String> {
        let source = self.sources[index].as_ref()?;
        match &**source.read(cx) {
            ConnectionState::Connected { .. } => None,
            ConnectionState::Offline { reason, .. } => Some(reason.clone()),
            _ => Some("Connecting…".into()),
        }
    }
    pub(crate) fn reconnect_at(&self, index: usize, cx: &mut gpui::App) {
        if let Some(shell) = self.rows[index].1.upgrade() {
            shell.update(cx, ZainoShell::reconnect);
        }
    }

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
    pub(super) fn selected_shell(&self) -> WeakEntity<ZainoShell> {
        self.rows[self.selected].1.clone()
    }
    pub(crate) fn selected(&self) -> usize {
        self.selected
    }

    /// Redraws the Sidebar of every Daemon when one Daemon's list changes.
    pub(super) fn sync_workspace_models(
        &mut self,
        current: &Entity<ZainoShell>,
        own: Option<Entity<Arc<crate::model::workspaces::Workspaces>>>,
        cx: &mut Context<Self>,
    ) {
        let models = self.palette_models(current, own, cx);
        let ids: Vec<_> = models.iter().map(Entity::entity_id).collect();
        if ids == self.observed_models {
            return;
        }
        self.observed_models = ids;
        self.workspace_observations = models
            .iter()
            .map(|model| cx.observe(model, |_, _, cx| cx.notify()))
            .collect();
    }

    /// Waiting Sessions on the Daemons other than `current`.
    pub(super) fn waiting_on_other_daemons(
        &self,
        current: gpui::EntityId,
        cx: &gpui::App,
    ) -> OtherDaemonWaiting {
        use crate::model::connection::WaitingSession;
        use zaino_protocol::SessionStateKind;

        let mut sessions = Vec::new();
        for (_, weak) in &self.rows {
            if weak.entity_id() == current {
                continue;
            }
            let Some(shell) = weak.upgrade() else {
                continue;
            };
            let shell = shell.read(cx);
            if !shell.connection.is_connected() {
                continue;
            }
            let Some(model) = shell.workspace_shell.model.entity.as_ref() else {
                continue;
            };
            let model = model.read(cx);
            for workspace in model.workspaces() {
                for session in model.sessions_in(&workspace.id) {
                    if session.state == SessionStateKind::NeedsYou {
                        sessions.push(WaitingSession {
                            daemon: session.daemon.clone(),
                            session_id: session.id.clone(),
                            waiting_since_ms: session.updated_at_ms,
                        });
                    }
                }
            }
        }
        OtherDaemonWaiting::from_sessions(sessions)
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

    fn activate(
        &mut self,
        index: usize,
        session: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ZainoShell>> {
        let target = self.rows.get(index)?.1.upgrade()?;
        if index != self.selected
            && let Some(old) = self.rows[self.selected].1.upgrade()
        {
            let group = cx.weak_entity();
            let destination = session.map(|id| (target.read(cx).daemon.0.clone(), id.to_owned()));
            let resume = move |cx: &mut gpui::App| {
                let Some(group) = group.upgrade() else {
                    return;
                };
                group.update(cx, |group, cx| match destination {
                    Some((daemon, id)) => {
                        group.open_session(daemon.as_deref(), &id, cx);
                    }
                    None => group.select(index, cx),
                });
            };
            if old.update(cx, |shell, cx| shell.ask_leave(resume, cx)) {
                return None;
            }
        }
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

    pub(crate) fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(target) = self.activate(index, None, cx) {
            target.update(cx, |shell, cx| {
                shell.state.navigate(NavRoute::Settings);
                shell.settings_page.update(cx, |page, cx| {
                    page.section = crate::ui::views::settings::Section::Daemons;
                    cx.notify();
                });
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
        let target = self.activate(index, Some(session_id), cx)?;
        let session_id = session_id.to_owned();
        target.update(cx, |shell, cx| {
            shell.change_workspace_tabs(cx, |model| model.open_session(&session_id, false));
        });
        Some(target)
    }
}

impl ZainoShell {
    pub(crate) fn open_waiting_session(
        &mut self,
        daemon: Option<String>,
        session_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(connections) = connections_of(self, cx) else {
            self.change_workspace_tabs(cx, |model| model.open_session(&session_id, false));
            return;
        };
        cx.defer(move |cx| {
            connections.update(cx, |connections, cx| {
                drop(connections.open_session(daemon.as_deref(), &session_id, cx));
            });
        });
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
                ConnectionState::Offline { reason, .. } => format!("Offline · {reason}"),
                _ => "Connecting…".to_owned(),
            };
            let retry_pending = state.retry_pending();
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
                    .when(retry_pending, |row| {
                        row.child(
                            div()
                                .debug_selector(move || format!("daemon-retry-pending-{index}"))
                                .flex_none()
                                .whitespace_nowrap()
                                .text_size(unit(11.0))
                                .text_color(colors::TEXT_3.to_hsla())
                                .child(super::offline::RETRY_PENDING_LABEL),
                        )
                    })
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
                    transport: crate::model::settings::RemoteTransport::SshBridge {
                        destination: "-invalid".into(),
                    },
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
        for id in ["Daemons", "settings-daemon-1"] {
            let bounds = view.drawn_bounds(id).unwrap();
            view.simulate_click(bounds.center(), Modifiers::default());
            view.run_until_parked_with_frame();
        }
        let button = view.drawn_bounds("settings-reconnect").unwrap();
        assert_eq!(button.size.height, px(30.));
        assert!(button.right() < view.drawn_bounds("Offline").unwrap().right());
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
    async fn remote_settings_detail_and_partial_save(app: &mut TestAppContext) {
        let (rt, root, mut view) = settings_window(app).await;
        rt.block_on(tokio::task::yield_now());
        view.run_until_parked_with_frame();
        let click = |view: &mut gpui::VisualTestContext, id: &'static str| {
            let bounds = view.drawn_bounds(id).unwrap();
            view.simulate_click(bounds.center(), Modifiers::default());
            view.run_until_parked_with_frame();
        };
        click(&mut view, "Daemons");
        click(&mut view, "settings-daemon-1");
        assert!(view.drawn_bounds("settings-machine").is_some());
        assert!(view.drawn_bounds("settings-last-sync").is_some());
        click(&mut view, "settings-machine");
        view.simulate_input("build");
        view.run_until_parked_with_frame();
        assert!(view.drawn_bounds("settings-save").is_some());
        click(&mut view, "settings-discard");
        assert!(view.drawn_bounds("settings-save").is_none());
        click(&mut view, "Workspaces");
        click(&mut view, "settings-github-tickets-0");
        click(&mut view, "settings-github-tickets-1");
        let peer = view.update(|_, cx| root.read(cx).remotes[0].clone());
        peer.update(&mut view, |shell, cx| {
            *shell.connection = ConnectionState::Offline {
                reason: "Lost connection".into(),
                retry_pending: false,
            };
            shell.set_client(None, cx);
            cx.notify();
        });
        view.run_until_parked_with_frame();
        click(&mut view, "settings-save");
        rt.block_on(tokio::task::yield_now());
        view.run_until_parked_with_frame();
        assert!(view.drawn_bounds("settings-failed-Build").is_some());
        click(&mut view, "settings-discard");
        view.update(|_, cx| {
            assert!(!root.read(cx).show_github_tickets(cx));
            assert!(peer.read(cx).show_github_tickets(cx));
        });
    }

    #[gpui::test]
    async fn settings_leave_asks_before_navigation_and_close(app: &mut TestAppContext) {
        let (rt, root, mut view) = settings_window(app).await;
        rt.block_on(tokio::task::yield_now());
        view.run_until_parked_with_frame();
        let click = |view: &mut gpui::VisualTestContext, id: &'static str| {
            let bounds = view.drawn_bounds(id).expect(id);
            view.simulate_click(bounds.center(), Modifiers::default());
            view.run_until_parked_with_frame();
        };
        click(&mut view, "ui-scale-125");
        view.update(|window, cx| {
            root.update(cx, |shell, cx| {
                shell.activate_sidebar(SidebarItem::SkillPackages, window, cx);
            });
        });
        view.run_until_parked_with_frame();
        click(&mut view, "settings-stay");
        assert_eq!(
            view.update(|_, cx| root.read(cx).state.route),
            NavRoute::Settings
        );
        view.update(|_, cx| ZainoShell::register_quit(&root, cx));
        view.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-q"
        } else {
            "ctrl-q"
        });
        view.run_until_parked_with_frame();
        assert!(!view.update(|_, cx| root.read(cx).quitting));
        click(&mut view, "settings-stay");
        let connections = view.update(|_, cx| connections_of(root.read(cx), cx).unwrap());
        connections.update(&mut view, |group, cx| group.select(1, cx));
        view.run_until_parked_with_frame();
        assert_eq!(view.update(|_, cx| connections.read(cx).selected()), 0);
        click(&mut view, "settings-stay");
        let remote = view.update(|_, cx| root.read(cx).remotes[0].clone());
        remote.update(&mut view, |shell, _| {
            shell.daemon = DaemonId(Some("build".into()));
            shell.state.navigate(NavRoute::Workspace);
        });
        connections.update(&mut view, |group, cx| {
            group.open_session(Some("build"), "removed-session", cx);
        });
        view.run_until_parked_with_frame();
        click(&mut view, "settings-leave-discard");
        assert_eq!(
            view.update(|_, cx| remote.read(cx).state.route),
            NavRoute::Workspace
        );
        assert_eq!(view.update(|_, cx| connections.read(cx).selected()), 1);
    }
    #[gpui::test]
    async fn settings_column_scales(app: &mut TestAppContext) {
        let (_rt, _root, mut view) = settings_window(app).await;
        let view = &mut view;
        for (width, height, base) in [
            (1024., 700., 16.),
            (1280., 800., 16.),
            (1920., 1080., 20.),
            (1024., 700., 24.),
            (1280., 800., 24.),
        ] {
            view.simulate_resize(gpui::size(px(width), px(height)));
            view.update(|window, _| {
                window.set_rem_size(px(base));
                crate::ui::full_redraw(window);
            });
            view.run_until_parked_with_frame();
            let column = view.drawn_bounds("settings-panel").unwrap();
            let card = view.drawn_bounds("Appearance").unwrap();
            let nav = view.drawn_bounds("General").unwrap();
            let scale = base / 16.;
            assert_eq!(nav.size.width, px(150. * scale));
            assert_eq!(card.left() - nav.right(), px(36. * scale));
            assert_eq!(
                card.size.width,
                (column.size.width - px(234. * scale)).min(px(624. * scale))
            );
            assert!(((card.right() + nav.left()) / 2. - column.center().x).abs() <= px(1.));
            assert_eq!(
                view.drawn_bounds("Editor").unwrap().size.width,
                card.size.width
            );
        }
    }

    #[gpui::test]
    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    async fn remote_switch_reverses_during_slide(app: &mut TestAppContext) {
        let (rt, root, mut view) = settings_window(app).await;
        let view = &mut view;
        let bounds = view.drawn_bounds("Workspaces").unwrap();
        view.simulate_click(bounds.center(), Modifiers::default());
        view.run_until_parked_with_frame();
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
        let bounds = view.drawn_bounds("Workspaces").unwrap();
        view.simulate_click(bounds.center(), Modifiers::default());
        view.run_until_parked_with_frame();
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
        let list = view.drawn_bounds("Daemons").unwrap();
        view.simulate_click(list.center(), gpui::Modifiers::default());
        view.run_until_parked_with_frame();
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

    #[gpui::test]
    async fn remove_remote_daemon_keeps_remaining_indices_aligned(app: &mut TestAppContext) {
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
        let first_client = Arc::new(MockDaemonClient::new());
        let second_client = Arc::new(MockDaemonClient::new());
        let init = local.initialize().await.unwrap();
        let init1 = first_client.initialize().await.unwrap();
        let init2 = second_client.initialize().await.unwrap();
        let (root, mut view) = app.add_window_view(|_, cx| {
            let mut shell = ZainoShell::new_with_client(rt.clone(), fonts.clone(), local, init, cx);
            let p1 = cx.new(|cx| {
                let mut p =
                    ZainoShell::new_with_client(rt.clone(), fonts.clone(), first_client, init1, cx);
                p.daemon = DaemonId(Some("me@first".into()));
                p
            });
            let p2 = cx.new(|cx| {
                let mut p =
                    ZainoShell::new_with_client(rt.clone(), fonts, second_client, init2, cx);
                p.daemon = DaemonId(Some("me@second".into()));
                p
            });
            shell.set_remotes(vec![("First".into(), p1), ("Second".into(), p2)], cx);
            shell.state.navigate(NavRoute::Settings);
            shell
        });
        let view = &mut view;
        let click = |view: &mut gpui::VisualTestContext, id: &'static str| {
            let bounds = view.drawn_bounds(id).unwrap();
            view.simulate_click(bounds.center(), Modifiers::default());
            view.run_until_parked_with_frame();
        };
        click(view, "Daemons");
        // Local is selected (index 0): no Use button on 0, Use buttons on 1 and 2.
        assert!(view.drawn_bounds("daemon-select-0").is_none());
        assert!(view.drawn_bounds("daemon-select-1").is_some());
        assert!(view.drawn_bounds("daemon-select-2").is_some());

        // Select Second (index 2) and open its Daemon page.
        let conn = root.read_with(view, |shell, cx| connections_of(shell, cx).unwrap());
        conn.update(view, |conn, cx| conn.select(2, cx));
        root.update(view, |shell, cx| {
            shell.settings_page.update(cx, |page, cx| {
                page.section = crate::ui::views::settings::Section::Daemon(2);
                cx.notify();
            });
        });
        view.run_until_parked_with_frame();

        // Remove First (index 1). Second must shift from 2 to 1 and stay selected & open.
        root.update(view, |shell, cx| shell.remove_remote("me@first", cx));
        view.run_until_parked_with_frame();
        root.read_with(view, |shell, cx| {
            let conn = connections_of(shell, cx).unwrap();
            assert_eq!(conn.read(cx).selected(), 1);
            assert_eq!(conn.read(cx).name(1), "Second");
            assert_eq!(
                shell.settings_page.read(cx).section,
                crate::ui::views::settings::Section::Daemon(1)
            );
            assert_eq!(
                shell
                    .selected_remote
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .daemon
                    .0
                    .as_deref(),
                Some("me@second")
            );
        });

        // Remove Second (now selected at index 1). Selection falls back to Local and section to Daemons.
        root.update(view, |shell, cx| shell.remove_remote("me@second", cx));
        view.run_until_parked_with_frame();
        root.read_with(view, |shell, cx| {
            let conn = connections_of(shell, cx).unwrap();
            assert_eq!(conn.read(cx).selected(), 0);
            assert!(shell.selected_remote.is_none());
            assert_eq!(
                shell.settings_page.read(cx).section,
                crate::ui::views::settings::Section::Daemons
            );
        });
    }

    #[gpui::test]
    async fn settings_target_titles(app: &mut TestAppContext) {
        let (_rt, root, mut view) = settings_window(app).await;
        for (workspaces, approvals) in [
            (
                "card-title-Workspaces · Local",
                "card-title-Machine approvals · Local",
            ),
            ("card-title-Workspaces", "card-title-Machine approvals"),
        ] {
            for (section, title) in [("Workspaces", workspaces), ("Approvals", approvals)] {
                view.run_until_parked_with_frame();
                let bounds = view.drawn_bounds(section).unwrap();
                view.simulate_click(bounds.center(), Modifiers::default());
                view.run_until_parked_with_frame();
                assert!(view.drawn_bounds(title).is_some());
            }
            if workspaces != "card-title-Workspaces" {
                root.update(&mut view, |shell, cx| {
                    shell.remotes.clear();
                    shell.rebuild_connections(cx);
                });
            }
        }
    }

    #[gpui::test]
    async fn settings_keyboard_navigation(app: &mut TestAppContext) {
        let (_rt, root, mut view) = settings_window(app).await;
        view.update(|window, cx| window.focus(&root.read(cx).root_focus.clone(), cx));
        view.run_until_parked_with_frame();
        for (id, result) in [
            ("General", "ui-scale-100"),
            ("Daemons", "settings-daemon-1"),
            ("Workspaces", "settings-add-workspace"),
            ("Approvals", "settings-approvals"),
            ("Daemons", "settings-daemon-1"),
            ("daemon-select-1", "daemon-select-0"),
            ("settings-daemon-1", "settings-back"),
        ] {
            for step in 0..=80 {
                assert!(step < 80, "Tab missed {id}");
                view.simulate_keystrokes("tab");
                view.run_until_parked_with_frame();
                if let Some(bounds) = crate::ui::focus_scroll::any_bounds()
                    && view
                        .drawn_bounds(id)
                        .is_some_and(|target| target.center() == bounds.center())
                {
                    break;
                }
            }
            view.simulate_keystrokes("enter");
            view.run_until_parked_with_frame();
            assert!(view.drawn_bounds(result).is_some(), "{result}");
        }
        root.read_with(&view, |shell, cx| {
            assert_eq!(connections_of(shell, cx).unwrap().read(cx).selected(), 1);
        });
    }

    #[gpui::test]
    async fn daemon_page_shows_remove_only_for_remote(app: &mut TestAppContext) {
        let (_rt, _root, mut view) = settings_window(app).await;
        let view = &mut view;
        let click = |view: &mut gpui::VisualTestContext, id: &'static str| {
            let bounds = view.drawn_bounds(id).unwrap();
            view.simulate_click(bounds.center(), Modifiers::default());
            view.run_until_parked_with_frame();
        };
        click(view, "Daemons");
        click(view, "settings-daemon-0");
        assert!(view.drawn_bounds("settings-remove-daemon").is_none());
        click(view, "settings-back");
        click(view, "settings-daemon-1");
        assert!(view.drawn_bounds("settings-remove-daemon").is_some());
    }

    #[gpui::test]
    async fn leave_dialog_uses_escape_to_stay(app: &mut TestAppContext) {
        let (_rt, root, mut view) = settings_window(app).await;
        let view = &mut view;
        root.update(view, |shell, cx| {
            shell.settings_page.update(cx, |page, cx| {
                page.toggle_reduce_motion(cx);
            });
            shell.ask_leave(|_| {}, cx);
        });
        view.run_until_parked_with_frame();
        assert!(view.drawn_bounds("settings-leave-dialog").is_some());
        view.simulate_keystrokes("escape");
        view.run_until_parked_with_frame();
        assert!(view.drawn_bounds("settings-leave-dialog").is_none());
        root.read_with(view, |shell, _| {
            assert_eq!(shell.state.route, NavRoute::Settings);
        });
    }

    #[gpui::test]
    async fn selected_remote_shows_add_daemon_and_remove_dialogs(app: &mut TestAppContext) {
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
        let remote_init = remote.initialize().await.unwrap();
        let (root, mut view) = app.add_window_view(|_, cx| {
            let mut shell = ZainoShell::new_with_client(rt.clone(), fonts.clone(), local, init, cx);
            let local_settings = shell.settings_page.clone();
            let peer = cx.new(|cx| {
                let page = cx.new(|cx| {
                    SettingsPage::for_remote(&local_settings, DaemonId(Some("me@build".into())), cx)
                });
                let mut p = ZainoShell::build(rt.clone(), fonts, page, cx);
                p.daemon = DaemonId(Some("me@build".into()));
                p.state.navigate(NavRoute::Workspace);
                p.attach_daemon(remote, remote_init, None, cx);
                p
            });
            shell.set_remotes(vec![("Build".into(), peer)], cx);
            shell.state.navigate(NavRoute::Settings);
            shell
        });
        let view = &mut view;
        let click = |view: &mut gpui::VisualTestContext, id: &'static str| {
            let bounds = view.drawn_bounds(id).unwrap();
            view.simulate_click(bounds.center(), Modifiers::default());
            view.run_until_parked_with_frame();
        };

        // Select the remote Daemon ("Use").
        click(view, "Daemons");
        click(view, "daemon-select-1");
        root.read_with(view, |shell, cx| {
            assert_eq!(connections_of(shell, cx).unwrap().read(cx).selected(), 1);
        });

        // 1. "Add Daemon" button on the selected remote's Daemon list shows the dialog.
        click(view, "settings-add-daemon");
        assert!(
            view.drawn_bounds("add-daemon-destination").is_some(),
            "Add Daemon dialog must render when a remote Daemon is selected"
        );
        view.simulate_keystrokes("escape");
        view.run_until_parked_with_frame();
        assert!(view.drawn_bounds("add-daemon-destination").is_none());

        // 2. Search action "Add Daemon" shows the dialog while the remote is selected.
        click(view, "nav-search");
        view.simulate_keystrokes("up");
        view.simulate_keystrokes("enter");
        view.run_until_parked_with_frame();
        assert!(
            view.drawn_bounds("add-daemon-destination").is_some(),
            "Search Add Daemon must render when a remote Daemon is selected"
        );
        view.simulate_keystrokes("escape");
        view.run_until_parked_with_frame();
        assert!(view.drawn_bounds("add-daemon-destination").is_none());

        // 3. "Remove" on the selected remote's Daemon page asks, then removes and returns to Local.
        root.update(view, |shell, cx| {
            shell.settings_page.update(cx, |page, cx| {
                let mut settings = page.model_client_settings_for_test();
                settings.daemons.push(RemoteDaemon {
                    transport: crate::model::settings::RemoteTransport::SshBridge {
                        destination: "me@build".into(),
                    },
                    label: "Build".into(),
                });
                page.set_client_settings_for_test(settings, cx);
            });
        });
        click(view, "settings-daemon-1");
        click(view, "settings-remove-daemon");
        assert!(
            view.drawn_bounds("remove-daemon-confirm").is_some(),
            "Remove dialog must render when a remote Daemon is selected"
        );
        click(view, "remove-daemon-confirm");
        root.read_with(view, |shell, cx| {
            assert!(shell.selected_remote.is_none());
            assert_eq!(connections_of(shell, cx).unwrap().read(cx).selected(), 0);
            assert_eq!(shell.remotes.len(), 0);
        });
        assert!(view.drawn_bounds("remove-daemon-confirm").is_none());
        assert!(view.drawn_bounds("add-daemon-destination").is_none());
    }
}
