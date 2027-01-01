use super::*;
use crate::model::keymap::{Action, Keymap};
use crate::ui::shell::quit::Quit;
use crate::ui::shell::window_actions::{Minimize, ToggleFullScreen};
use crate::ui::text_input::{Redo, Undo};
use crate::ui::title_bar::TitleBarOs;
use gpui::{App, KeyBinding};

fn bind_action<A: gpui::Action + Clone + 'static>(
    keymap: &Keymap,
    action: Action,
    gpui_action: &A,
    cx: &mut App,
) {
    for source in keymap.sources(action) {
        if let Ok(binding) =
            KeyBinding::load(source, Box::new(gpui_action.clone()), None, false, None, cx)
        {
            cx.bind_keys([binding]);
        }
    }
}

struct ShellViews {
    reduce_motion: bool,
    sidebar: gpui::Entity<Sidebar>,
    lineups: lineups::Lineups,
    lineups_page: gpui::Entity<lineups::LineupsPage>,
    usage_sidebar: gpui::Entity<usage::UsageSidebar>,
    usage_pin_trigger: gpui::FocusHandle,
    usage_popover_focus: gpui::FocusHandle,
    offline_bar_view: gpui::Entity<daemons::OfflineBar>,
    right_panel: gpui::Entity<workspaces::RightPanel>,
    files_view: gpui::Entity<AgentConfigFiles>,
    effective_view: gpui::Entity<EffectiveConfigView>,
    sidebar_focus: SidebarFocus,
    packages: Entity<SkillPackagesPage>,
    triggers: Entity<triggers::TriggersPage>,
    clock: gpui::Entity<crate::ui::relative_clock::RelativeClock>,
    sync_pulse: gpui::Entity<PulseRing>,
    palette_view: gpui::Entity<palette::PaletteView>,
    context_menu_view: gpui::Entity<context_menu::ContextMenuView>,
    toast_view: gpui::Entity<toast::ToastView>,
    island_view: gpui::Entity<workspaces::IslandView>,
    ticket_details_view: gpui::Entity<ticket_popover::TicketPopover>,
    sync_popover_view: gpui::Entity<sync_popover::SyncPopoverView>,
    pin_view: gpui::Entity<ticket_pin::PinView>,
    package_dialog_view: gpui::Entity<packages::PackageDialogView>,
    pixel_wave: gpui::Entity<PixelWave>,
    shell_view: Entity<ShellView>,
    wake: Entity<OverlayWake>,
    thinking: Entity<workspaces::session::Thinking>,
    thinking_bounds: AnimationSlot,
    wave_bounds: AnimationSlot,
    animation_generation: Rc<Cell<u64>>,
    messages_generation: Rc<Cell<u64>>,
    shell_observer: Subscription,
    usage_table: Entity<usage::UsageTable>,
}

impl ZainoShell {
    pub(super) fn build(
        tokio_rt: Arc<Runtime>,
        fonts: FontFamilies,
        settings_page: gpui::Entity<SettingsPage>,
        cx: &mut Context<Self>,
    ) -> Self {
        let keymap = Keymap::resolve(
            settings_page.read(cx).shortcuts(),
            cx.platform_info().os,
            TitleBarOs::current(cx) == TitleBarOs::Macos,
        );
        settings_page.update(cx, |page, _| page.set_shell_hosts_dialogs(true));
        let views = Self::create_views(&tokio_rt, &fonts, &settings_page, cx);
        let reduce_motion = views.reduce_motion;
        let mut shell = Self {
            notices: notices::Notices::new(tokio_rt.handle().clone()),
            tokio_rt,
            fonts,
            daemon: crate::model::workspaces::DaemonId::default(),
            daemon_count: 1,
            daemon_label: None,
            remotes: Vec::new(),
            selected_remote: None,
            state: ShellState {
                reduce_motion,
                ..ShellState::default()
            },
            workspace_shell: workspaces::WorkspaceShell::default(),
            sidebar_model: crate::model::shared::Shared::default(),
            sidebar: views.sidebar,
            lineups: views.lineups,
            lineups_page: views.lineups_page,
            usage: usage::UsageView::default(),
            usage_sidebar: views.usage_sidebar,
            usage_pin_trigger: views.usage_pin_trigger,
            usage_popover_focus: views.usage_popover_focus,
            offline_bar_view: views.offline_bar_view,
            right_panel: views.right_panel,
            view_models: ViewModels::default(),
            connection: crate::model::shared::Shared::default(),
            client: None,
            managed_daemon: None,
            remote: None,
            cleanup: None,
            connecting: None,
            connector: reconnect::live_connector(),
            reconnect_backoff: ReconnectBackoff::default(),
            reconnect_timer: None,
            auto_reconnect: false,
            notification_listener: None,
            quitting: false,
            leave: leave::Leave::default(),
            files_view: views.files_view,
            effective_view: views.effective_view,
            root_focus: cx.focus_handle(),
            focus_lost: None,
            scrolled_focus: None,
            #[cfg(test)]
            renders: 0,
            sidebar_focus: views.sidebar_focus,
            packages: views.packages,
            triggers: views.triggers,
            trigger_pill_open: false,
            retry_focus: cx.focus_handle().tab_stop(true),
            retry_focus_pending: false,
            mode_highlight: SlidingHighlight::new_at(
                &MODE_SWITCH_WIDTHS,
                0,
                reduce_motion,
                cx.background_executor().now(),
            ),
            sync: SyncViewModel::new(),
            clock: views.clock,
            sync_pulse: views.sync_pulse,
            applied_scale: crate::model::settings::UiScale::default(),
            scaled_page_scrolls: HashMap::new(),
            fit_window_to_work_area: false,
            window_fit_observer: None,
            window_scale_factor: None,
            settings_page,
            settings_subscription: None,
            effective_subscription: None,
            restart_pending: false,
            stop_dialog: None,
            palette_view: views.palette_view,
            context_menu_view: views.context_menu_view,
            toast_view: views.toast_view,
            island_view: views.island_view,
            ticket_details_view: views.ticket_details_view,
            sync_popover_view: views.sync_popover_view,
            pin_view: views.pin_view,
            package_dialog_view: views.package_dialog_view,
            hold_delete_dialog: None,
            hold_delete_subscription: None,
            ticket_details: crate::ui::views::ticket_details::TicketDetailsState::default(),
            reported_shown: None,
            pixel_wave: views.pixel_wave,
            wave_visibility: None,
            shell_view: views.shell_view,
            _shell_observer: views.shell_observer,
            wake: views.wake,
            thinking: views.thinking,
            thinking_bounds: views.thinking_bounds,
            wave_bounds: views.wave_bounds,
            animation_generation: views.animation_generation,
            messages_generation: views.messages_generation,
            keymap,
            menus_installed: false,
        };
        Self::install_key_bindings(&shell.keymap, cx);
        let palette_keymap = shell.keymap.clone();
        shell
            .palette_view
            .update(cx, |palette, cx| palette.set_keymap(palette_keymap, cx));
        Self::subscribe_views(&mut shell, &views.usage_table, cx);
        shell.report_keymap_issues(cx);
        shell
    }

    pub(crate) fn install_key_bindings(keymap: &Keymap, cx: &mut App) {
        cx.clear_key_bindings();
        cx.bind_keys([
            KeyBinding::new("tab", FocusNext, None),
            KeyBinding::new("shift-tab", FocusPrev, None),
        ]);
        bind_action(keymap, Action::Undo, &Undo, cx);
        bind_action(keymap, Action::Redo, &Redo, cx);
        bind_action(keymap, Action::Quit, &Quit, cx);
        bind_action(keymap, Action::Minimize, &Minimize, cx);
        bind_action(keymap, Action::ToggleFullScreen, &ToggleFullScreen, cx);
    }

    pub(super) fn report_keymap_issues(&self, cx: &mut Context<Self>) {
        let issues = self.keymap.issues();
        if issues.is_empty() {
            return;
        }
        let message = format!("Shortcuts: {}", issues.join("; "));
        tracing::warn!(%message, "ignored shortcut overrides");
        self.toast_view
            .update(cx, |toast, cx| toast.show(&message, true, cx));
    }

    pub(super) fn refresh_keymap(&mut self, cx: &mut Context<Self>) {
        let overrides = self.settings_page.read(cx).shortcuts().clone();
        let keymap = Keymap::resolve(
            &overrides,
            cx.platform_info().os,
            TitleBarOs::current(cx) == TitleBarOs::Macos,
        );
        if keymap == self.keymap {
            return;
        }
        self.keymap = keymap;
        Self::install_key_bindings(&self.keymap, cx);
        if self.menus_installed {
            Self::install_menus(cx);
        }
        let palette_keymap = self.keymap.clone();
        self.palette_view
            .update(cx, |palette, cx| palette.set_keymap(palette_keymap, cx));
        self.publish_sidebar_model(cx);
        self.report_keymap_issues(cx);
        cx.notify();
    }

    fn create_views(
        tokio_rt: &Arc<Runtime>,
        fonts: &FontFamilies,
        settings_page: &Entity<SettingsPage>,
        cx: &mut Context<Self>,
    ) -> ShellViews {
        let reduce_motion = settings_page.read(cx).reduce_motion();
        let wake = cx.new(|_| OverlayWake);
        let wake_id = wake.entity_id();
        let animation_generation = Rc::new(Cell::new(1_u64));
        let slot = || AnimationSlot::new(wake_id).with_generation(Rc::clone(&animation_generation));
        let messages_generation = Rc::new(Cell::new(1_u64));
        // The Lineups page is cached, so it ages this slot itself.
        let orb_bounds = AnimationSlot::new(wake_id);
        let thinking_bounds = slot().with_generation(Rc::clone(&messages_generation));
        let wave_bounds = slot();
        // The Agent config page is cached, so it ages this slot itself.
        let pixel_bar_bounds = AnimationSlot::new(wake_id);
        let thinking = cx.new(|_| workspaces::session::Thinking::new());
        let sync_pulse = cx.new(|_| PulseRing::new("sync-pulse", colors::SUCCESS));
        let files_view = cx.new(|cx| {
            AgentConfigFiles::new(
                Arc::clone(tokio_rt),
                fonts.clone(),
                reduce_motion,
                pixel_bar_bounds,
                cx,
            )
        });
        let effective_view = cx.new(|cx| {
            EffectiveConfigView::new(Arc::clone(tokio_rt), fonts.clone(), reduce_motion, cx)
        });
        let pixel_wave = cx.new(|_| PixelWave::new());
        let clock = cx.new(crate::ui::relative_clock::RelativeClock::new);
        cx.observe(&clock, |shell, _, cx| {
            shell.refresh_sync_state(cx);
            shell.publish_ticket_details(cx);
            cx.notify();
        })
        .detach();
        let shell_view = {
            let weak = cx.weak_entity();
            cx.new(|_| ShellView { shell: weak })
        };
        let shell_observer = cx.observe_self(|shell, cx| {
            shell.shell_view.update(cx, |_, cx| cx.notify());
            shell.notify_island(cx);
        });
        let sidebar_focus = SidebarFocus::new(cx);
        let shell_weak = cx.weak_entity();
        let sidebar = cx.new(|_| {
            Sidebar::new(
                shell_weak,
                sidebar_focus.clone(),
                fonts.clone(),
                clock.clone(),
                sync_pulse.clone(),
                wake_id,
            )
        });
        let shell_entity = cx.entity();
        let lineups = lineups::Lineups::new(cx, orb_bounds);
        let usage_table = cx.new(|_| usage::UsageTable::new(&shell_entity, fonts.clone()));
        let usage_pin_trigger = cx.focus_handle().tab_stop(true);
        let usage_popover_focus = cx.focus_handle().tab_stop(true);
        let usage_sidebar = cx.new(|_| {
            usage::UsageSidebar::new(
                &shell_entity,
                usage_pin_trigger.clone(),
                usage_popover_focus.clone(),
            )
        });
        let lineups_page = cx.new(|_| {
            lineups::LineupsPage::new(
                &shell_entity,
                fonts.clone(),
                lineups.orb.clone(),
                lineups.orb_bounds.clone(),
                lineups.highlight.clone(),
                usage_table.clone(),
            )
        });
        let offline_bar_view = cx.new(|_| daemons::OfflineBar::new());
        let right_panel = cx.new(|_| workspaces::RightPanel::new(&shell_entity, fonts.clone()));
        let shell_weak = cx.weak_entity();
        let palette_view =
            cx.new(|cx| palette::PaletteView::new(shell_weak.clone(), reduce_motion, cx));
        let context_menu_view = cx.new(|_| context_menu::ContextMenuView::new(shell_weak.clone()));
        let toast_view = cx.new(|_| toast::ToastView::new());
        let island_view = cx.new(|_| workspaces::IslandView::new(shell_weak.clone()));
        let ticket_details_view =
            cx.new(|_| ticket_popover::TicketPopover::new(shell_weak.clone()));
        let sync_popover_view =
            cx.new(|_| sync_popover::SyncPopoverView::new(shell_weak.clone(), fonts.clone()));
        let pin_view = cx.new(|_| ticket_pin::PinView::default());
        let packages = cx.new(|cx| {
            SkillPackagesPage::new(
                Arc::clone(tokio_rt),
                fonts.clone(),
                settings_page.clone(),
                cx,
            )
        });
        let triggers =
            cx.new(|cx| triggers::TriggersPage::new(Arc::clone(tokio_rt), fonts.clone(), cx));
        let package_dialog_view =
            cx.new(|_| packages::PackageDialogView::new(packages.downgrade()));
        packages.update(cx, |page, _| {
            page.set_dialog_view(package_dialog_view.entity_id());
        });
        ShellViews {
            reduce_motion,
            sidebar,
            lineups,
            lineups_page,
            usage_sidebar,
            usage_pin_trigger,
            usage_popover_focus,
            offline_bar_view,
            right_panel,
            files_view,
            effective_view,
            sidebar_focus,
            packages,
            triggers,
            clock,
            sync_pulse,
            palette_view,
            context_menu_view,
            toast_view,
            island_view,
            ticket_details_view,
            sync_popover_view,
            pin_view,
            package_dialog_view,
            pixel_wave,
            shell_view,
            wake,
            thinking,
            thinking_bounds,
            wave_bounds,
            animation_generation,
            messages_generation,
            shell_observer,
            usage_table,
        }
    }

    fn subscribe_views(
        shell: &mut Self,
        usage_table: &Entity<usage::UsageTable>,
        cx: &mut Context<Self>,
    ) {
        shell.publish_models(cx);
        cx.observe_self(Self::publish_models).detach();
        shell.attach_view_models(usage_table, cx);
        cx.subscribe(
            &shell.pin_view,
            |shell, _, request: &ticket_pin::PinRequest, cx| {
                shell.change_pin(
                    &request.id,
                    ticket_pin::Change::Pin(Some(request.ticket.clone())),
                    cx,
                );
            },
        )
        .detach();
        cx.subscribe(&shell.packages, |shell, page, event, cx| {
            shell.handle_packages_event(&page, event, cx);
        })
        .detach();
        if let (Some(sidebar_model), Some(workspaces), Some(usage_observed)) = (
            shell.sidebar_model.entity.clone(),
            shell.workspace_shell.model.entity.clone(),
            shell.usage.observed.entity.clone(),
        ) {
            let usage_view = shell.usage_sidebar.clone().into();
            shell.sidebar.update(cx, |sidebar, cx| {
                sidebar.attach_models(&sidebar_model, &workspaces, &usage_observed, usage_view, cx);
            });
        }
        let files_view = shell.files_view.clone();
        cx.observe(&files_view, |shell, files, cx| {
            let drift = files.read(cx).drift_count();
            if shell.state.drift_count != drift {
                shell.state.drift_count = drift;
                shell.publish_models(cx);
            }
        })
        .detach();
        let settings_page = shell.settings_page.clone();
        let mut last_dialog = settings_page
            .read(cx)
            .dialog_owner()
            .unwrap_or_else(|| settings_page.clone())
            .read(cx)
            .has_daemon_dialog();
        cx.observe(&settings_page, move |shell, _, cx| {
            shell.finish_leave(cx);
            shell.publish_models(cx);
            let now_dialog = shell
                .settings_page
                .read(cx)
                .dialog_owner()
                .unwrap_or_else(|| shell.settings_page.clone())
                .read(cx)
                .has_daemon_dialog();
            if now_dialog || last_dialog {
                last_dialog = now_dialog;
                cx.notify();
            }
        })
        .detach();
        let subscription = cx.subscribe(
            &shell.settings_page,
            |shell, _page, event, cx| match event {
                SettingsEvent::Destinations(entries) => {
                    if shell.daemon.0.is_none() && shell.remotes.is_empty() && !shell.quitting {
                        shell.start_remotes(entries, cx);
                    }
                }
                SettingsEvent::DaemonAdded(entry) => {
                    shell.add_remote(entry, cx);
                }
                SettingsEvent::DaemonRemoved(destination) => {
                    shell.remove_remote(destination, cx);
                }
                SettingsEvent::RestartRequested => shell.request_restart(cx),
                SettingsEvent::RestartAccepted => {
                    if shell.connection.is_offline() {
                        shell.reconnect_after_restart(cx);
                    } else {
                        shell.restart_pending = true;
                    }
                    cx.notify();
                }
                SettingsEvent::Toast { text, is_error } => {
                    shell.show_toast(text.clone(), *is_error, cx);
                }
                SettingsEvent::ClientSettingsChanged => {
                    shell.refresh_keymap(cx);
                    if !shell.show_github_tickets(cx) {
                        shell.pin_view.update(cx, ticket_pin::PinView::close);
                        shell
                            .context_menu_view
                            .update(cx, context_menu::ContextMenuView::hide_ticket_actions);
                        shell.ticket_details.close();
                        shell.publish_ticket_details(cx);
                    }
                    cx.notify();
                }
                SettingsEvent::HoldDelete(request) => {
                    shell.show_hold_delete(request.clone(), cx);
                }
                SettingsEvent::CloseHoldDelete => {
                    shell.hold_delete_dialog = None;
                    cx.notify();
                }
                SettingsEvent::SaveBarChanged => {
                    shell.notify_island(cx);
                }
                SettingsEvent::WorkspaceArchived { workspace_id, name } => {
                    shell.workspace_archived(workspace_id, name, cx);
                }
            },
        );
        shell.settings_subscription = Some(subscription);
        let effective_subscription = cx.subscribe(
            &shell.effective_view,
            |shell, _view, event, cx| match event {
                EffectiveEvent::OpenStoreFile(path) => shell.open_store_file(path, cx),
            },
        );
        shell.effective_subscription = Some(effective_subscription);
        cx.subscribe(
            &shell.files_view,
            |shell, _, error: &crate::ui::EditorFailure, cx| {
                shell.show_toast(error.0.clone(), true, cx);
            },
        )
        .detach();
        cx.subscribe(
            &shell.effective_view,
            |shell, _, error: &crate::ui::EditorFailure, cx| {
                shell.show_toast(error.0.clone(), true, cx);
            },
        )
        .detach();
        subscribe_triggers(shell, cx);
    }
}

fn subscribe_triggers(shell: &ZainoShell, cx: &mut Context<ZainoShell>) {
    cx.subscribe(
        &shell.triggers,
        |shell, _, event: &triggers::TriggersEvent, cx| match event {
            triggers::TriggersEvent::Toast { text, is_error } => {
                shell.show_toast(text.clone(), *is_error, cx);
            }
            triggers::TriggersEvent::OpenSession(session_id) => {
                if shell
                    .workspace_shell
                    .model
                    .session_record(session_id)
                    .is_some()
                {
                    let id = session_id.clone();
                    shell.change_workspace_tabs(cx, |model| model.open_session(&id, false));
                } else {
                    shell.show_toast("Session not found.".to_owned(), true, cx);
                }
            }
            triggers::TriggersEvent::WaitingCountChanged => {
                shell.publish_sidebar_model(cx);
                cx.notify();
            }
            triggers::TriggersEvent::Notify(notice) => {
                (shell.notices.trigger_sink)(notice.clone());
            }
        },
    )
    .detach();
}
