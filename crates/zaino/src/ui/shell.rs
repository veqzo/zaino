//! Root GPUI window shell (`DESIGN.md` §3, §15.1).

mod context_menu;
pub(crate) mod daemons;
#[cfg(all(test, any(target_os = "linux", target_os = "macos", debug_assertions)))]
#[path = "../../tests/fixtures/screenshot_demo.rs"]
pub(super) mod demo;
mod lineups;
pub(crate) mod packages;
mod palette;
mod quit;
#[cfg(all(test, debug_assertions))]
mod scale_layout;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod screenshots;
mod ticket_pin;
mod toast;
mod usage;
mod workspaces;
pub(crate) use packages::SkillPackagesPage;
pub(crate) use workspaces::{session_status, session_title, workspace_color};

use crate::ui::KeyboardControl as _;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Bounds, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Pixels, Render, Size,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window, div, point, px,
};
use tokio::runtime::Runtime;
use tokio::sync::oneshot;
use zaino_protocol::{InitializeResult, SessionDto, SessionGetParams, ShownSessionsParams};

use crate::assets::FontFamilies;
use crate::daemon_client::{DaemonClient, DaemonClientError, DaemonNotification};
use crate::daemon_launcher::{
    DaemonLaunchConfig, ManagedDaemonProcess, RESTART_STOP_TIMEOUT, connect_after_restart,
    connect_or_launch,
};
use crate::model::workspaces::Tab;
use crate::model::{
    AgentConfigMode, ConnectionState, NavRoute, ShellState, SidebarItem, SyncAction, SyncBadge,
    SyncViewModel,
};
use crate::theme::{colors, layout, unit};
use crate::ui::agent_config::AgentConfigFiles;
use crate::ui::animation_slot::{AnimationSlot, fill as overlay_fill};
use crate::ui::layers::Layer;
use crate::ui::pixel_wave::PixelWave;
use crate::ui::segmented::{SEGMENT_HEIGHT, SEGMENT_RADIUS, SlidingHighlight, highlight_overlay};
use crate::ui::sidebar::{Sidebar, SidebarFocus, SidebarModel};
use crate::ui::sync_row::PulseRing;
use crate::ui::title_bar::TitleBar;
use crate::ui::views::EffectiveConfigView;
use crate::ui::views::SettingsPage;
use crate::ui::views::effective_config::EffectiveEvent;
use crate::ui::views::settings::SettingsEvent;

gpui::actions!(zaino, [FocusNext, FocusPrev]);

const MODE_SWITCH_WIDTHS: [f32; 2] = [80.0, 80.0];

/// Why a connection starts.
enum Launch {
    Fresh,
    /// The Daemon accepted `daemon.restart`. Holds the old child, if this Client started it.
    AfterRestart(Option<ManagedDaemonProcess>),
}

/// Initial window bounds and minimum size fitted to a display work area.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowFit {
    /// Initial window bounds, centred in the work area.
    pub bounds: Bounds<Pixels>,
    /// Minimum window size, capped to the work area.
    pub min_size: Size<Pixels>,
}

/// Fits the first window bounds and the minimum size into a screen work area.
///
/// On a large work area the initial bounds keep `default_size` and are centred
/// in the work area. On a smaller work area both the initial size and the
/// minimum size cap at the work area, so the window fits and can still be
/// resized down to the fit. `work_area` is the display's visible bounds in
/// logical pixels (the work area without the taskbar or dock).
pub fn window_fit(
    work_area: Bounds<Pixels>,
    default_size: Size<Pixels>,
    min_size: Size<Pixels>,
) -> WindowFit {
    let work_size = work_area_size(work_area);
    let initial_size = Size::new(
        default_size.width.clamp(px(0.0), work_size.width),
        default_size.height.clamp(px(0.0), work_size.height),
    );
    WindowFit {
        bounds: Bounds::centered_at(work_area.center(), initial_size),
        min_size: min_size_within(work_size, min_size),
    }
}

/// Fits window bounds into the current work area and between the minimum size
/// and the work area.
///
/// The origin stays put unless the size changes or `clamp_origin` is true. A
/// display scale change can move the suggested frame outside the new work area
/// even when its size fits, so the caller clamps the origin there. On Windows
/// the bounds are the visible frame, matching `PlatformDisplay::visible_bounds`.
pub(crate) fn fit_window_bounds(
    bounds: Bounds<Pixels>,
    work_area: Bounds<Pixels>,
    min_size: Size<Pixels>,
    clamp_origin: bool,
) -> Bounds<Pixels> {
    let work_size = work_area_size(work_area);
    let minimum = min_size_within(work_size, min_size);
    let width = bounds.size.width.clamp(minimum.width, work_size.width);
    let height = bounds.size.height.clamp(minimum.height, work_size.height);
    let size_changed = width != bounds.size.width || height != bounds.size.height;
    let origin = if size_changed || clamp_origin {
        let max_x = work_area.origin.x + (work_size.width - width);
        let max_y = work_area.origin.y + (work_size.height - height);
        point(
            bounds.origin.x.clamp(work_area.origin.x, max_x),
            bounds.origin.y.clamp(work_area.origin.y, max_y),
        )
    } else {
        bounds.origin
    };
    Bounds::new(origin, Size::new(width, height))
}

fn work_area_size(work_area: Bounds<Pixels>) -> Size<Pixels> {
    Size::new(
        work_area.size.width.max(px(0.0)),
        work_area.size.height.max(px(0.0)),
    )
}

fn min_size_within(work_size: Size<Pixels>, min_size: Size<Pixels>) -> Size<Pixels> {
    Size::new(
        min_size.width.max(px(0.0)).min(work_size.width),
        min_size.height.max(px(0.0)).min(work_size.height),
    )
}

/// Root GPUI view owning shell state, daemon connection, and keyboard focus.
#[expect(
    clippy::struct_excessive_bools,
    reason = "the shell tracks independent quitting, retry, restart and window-fit flags"
)]
pub struct ZainoShell {
    tokio_rt: Arc<Runtime>,
    fonts: FontFamilies,
    daemon: crate::model::workspaces::DaemonId,
    daemon_count: usize,
    daemon_label: Option<String>,
    remotes: Vec<gpui::Entity<Self>>,
    selected_remote: Option<gpui::Entity<Self>>,
    state: ShellState,
    workspace_shell: workspaces::WorkspaceShell,
    sidebar_model: crate::model::shared::Shared<SidebarModel>,
    sidebar: gpui::Entity<Sidebar>,
    lineups: lineups::Lineups,
    lineups_page: gpui::Entity<lineups::LineupsPage>,
    usage: usage::UsageView,
    usage_sidebar: gpui::Entity<usage::UsageSidebar>,
    usage_pin_trigger: gpui::FocusHandle,
    usage_notice: gpui::Entity<usage::UsageNotice>,
    offline_bar_view: gpui::Entity<daemons::OfflineBar>,
    right_panel: gpui::Entity<workspaces::RightPanel>,
    view_models: ViewModels,
    connection: crate::model::shared::Shared<ConnectionState>,
    client: Option<Arc<dyn DaemonClient>>,
    managed_daemon: Option<ManagedDaemonProcess>,
    ssh: Option<crate::daemon_client::ws::SshProcess>,
    connecting: Option<gpui::Task<()>>,
    pub(crate) quitting: bool,
    files_view: gpui::Entity<AgentConfigFiles>,
    effective_view: gpui::Entity<EffectiveConfigView>,
    root_focus: FocusHandle,
    focus_lost: Option<gpui::Subscription>,
    /// Focus at the last render; a change scrolls the new control into view.
    scrolled_focus: Option<gpui::WeakFocusHandle>,
    #[cfg(test)]
    renders: usize,
    sidebar_focus: SidebarFocus,
    packages: Entity<SkillPackagesPage>,
    retry_focus: FocusHandle,
    retry_focus_pending: bool,
    mode_highlight: SlidingHighlight,
    sync: SyncViewModel,
    clock: gpui::Entity<super::relative_clock::RelativeClock>,
    sync_pulse: gpui::Entity<PulseRing>,
    applied_scale: crate::model::settings::UiScale,
    fit_window_to_work_area: bool,
    window_fit_observer: Option<gpui::Subscription>,
    window_scale_factor: Option<f32>,
    settings_page: gpui::Entity<SettingsPage>,
    settings_subscription: Option<gpui::Subscription>,
    effective_subscription: Option<gpui::Subscription>,
    restart_pending: bool,
    palette: palette::CommandPalette,
    context_menu: context_menu::SessionContextMenu,
    palette_view: gpui::Entity<palette::PaletteView>,
    context_menu_view: gpui::Entity<context_menu::ContextMenuView>,
    toast_view: gpui::Entity<toast::ToastView>,
    island_view: gpui::Entity<workspaces::IslandView>,
    ticket_details_view: gpui::Entity<TicketDetailsView>,
    sync_popover_view: gpui::Entity<SyncPopoverView>,
    pin_view: gpui::Entity<ticket_pin::PinView>,
    package_dialog_view: gpui::Entity<packages::PackageDialogView>,
    pin_dialog: Option<ticket_pin::Dialog>,
    hold_delete_dialog: Option<gpui::Entity<crate::ui::hold_delete::HoldDeleteDialog>>,
    hold_delete_subscription: Option<gpui::Subscription>,
    ticket_details: crate::ui::views::ticket_details::TicketDetailsState,
    reported_shown: Option<Vec<String>>,
    pixel_wave: gpui::Entity<PixelWave>,
    wave_visibility: Option<gpui::Subscription>,
    shell_view: Entity<ShellView>,
    _shell_observer: Subscription,
    wake: Entity<OverlayWake>,
    thinking: Entity<workspaces::session::Thinking>,
    thinking_bounds: AnimationSlot,
    wave_bounds: AnimationSlot,
    animation_generation: Rc<Cell<u64>>,
    // A cached region that GPUI reuses does not measure its slots again. Each
    // region therefore ages its own slots, only when it renders.
    messages_generation: Rc<Cell<u64>>,
}

/// The content that the shell publishes for the views that only show it.
#[derive(Default)]
struct ViewModels {
    usage_sidebar: crate::model::shared::Shared<Option<usage::UsageSidebarSnapshot>>,
    usage_table: crate::model::shared::Shared<Option<usage::UsageTableSnapshot>>,
    notice: crate::model::shared::Shared<Option<usage::UsageNoticeSnapshot>>,
    lineups: crate::model::shared::Shared<Option<lineups::LineupsSnapshot>>,
    right_panel: crate::model::shared::Shared<Option<workspaces::RightPanelModel>>,
}

struct TicketDetailsView {
    owner: WeakEntity<ZainoShell>,
}

struct SyncPopoverView {
    owner: WeakEntity<ZainoShell>,
}

impl Render for TicketDetailsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let overlay = self
            .owner
            .update(cx, |shell, cx| {
                shell.render_ticket_details_overlay(window, cx)
            })
            .ok()
            .flatten();
        div().relative().size_full().children(overlay)
    }
}

impl Render for SyncPopoverView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let popover = self
            .owner
            .update(cx, ZainoShell::render_sync_popover)
            .ok()
            .flatten();
        div().relative().size_full().children(popover)
    }
}

impl ZainoShell {
    /// Creates the shell and starts connecting / auto-launching `zaino-daemon` in the background.
    pub fn new(tokio_rt: Arc<Runtime>, fonts: FontFamilies, cx: &mut Context<Self>) -> Self {
        let settings_path = crate::model::client_settings_path().ok();
        let tabs_path = settings_path.as_ref().map(|path| {
            path.with_file_name(crate::model::workspaces::DaemonId::default().tabs_file())
        });
        let settings_page =
            cx.new(|cx| SettingsPage::new(Arc::clone(&tokio_rt), settings_path, cx));
        let mut shell = Self::build(tokio_rt, fonts, settings_page, cx);
        shell.state.navigate(NavRoute::Workspace);
        shell.workspace_shell.path = tabs_path;
        shell.fit_window_to_work_area = true;
        shell.set_remotes(Vec::new(), cx);
        shell.start_daemon_connection(Launch::Fresh, cx);
        shell
    }

    /// Creates the Phase 1 shell around an already connected [`DaemonClient`].
    ///
    /// Test-only seam: it skips auto-launching `zaino-daemon` so the shell can render
    /// against a deterministic mock client.
    #[cfg(any(test, feature = "test-support"))]
    pub fn new_with_client(
        tokio_rt: Arc<Runtime>,
        fonts: FontFamilies,
        client: Arc<dyn DaemonClient>,
        init: InitializeResult,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings_page = cx.new(|cx| SettingsPage::in_memory(Arc::clone(&tokio_rt), cx));
        let mut shell = Self::build(tokio_rt, fonts, settings_page, cx);
        shell.attach_daemon(client, init, None, cx);
        shell
    }

    fn build(
        tokio_rt: Arc<Runtime>,
        fonts: FontFamilies,
        settings_page: gpui::Entity<SettingsPage>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.bind_keys([
            gpui::KeyBinding::new("tab", FocusNext, None),
            gpui::KeyBinding::new("shift-tab", FocusPrev, None),
        ]);
        let reduce_motion = settings_page.read(cx).reduce_motion();
        cx.set_reduce_motion(reduce_motion);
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
                Arc::clone(&tokio_rt),
                fonts.clone(),
                reduce_motion,
                pixel_bar_bounds,
                cx,
            )
        });
        let effective_view = cx.new(|cx| {
            EffectiveConfigView::new(Arc::clone(&tokio_rt), fonts.clone(), reduce_motion, cx)
        });
        let pixel_wave = cx.new(|_| PixelWave::new());
        let clock = cx.new(super::relative_clock::RelativeClock::new);
        cx.observe(&clock, |shell, _, cx| {
            shell.refresh_sync_state(cx);
            shell.notify_ticket_details(cx);
            cx.notify();
        })
        .detach();
        let shell_view = {
            let weak = cx.weak_entity();
            cx.new(|_| ShellView { shell: weak })
        };
        let shell_observer = cx.observe_self(|shell, cx| {
            shell.shell_view.update(cx, |_, cx| cx.notify());
            shell.notify_open_overlays(cx);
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
        let usage_sidebar =
            cx.new(|_| usage::UsageSidebar::new(&shell_entity, usage_pin_trigger.clone()));
        let usage_notice = cx.new(|_| usage::UsageNotice::new(&shell_entity));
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
        let palette_view = cx.new(|_| palette::PaletteView::new(shell_weak.clone()));
        let context_menu_view = cx.new(|_| context_menu::ContextMenuView::new(shell_weak.clone()));
        let toast_view = cx.new(|_| toast::ToastView::new(shell_weak.clone()));
        let island_view = cx.new(|_| workspaces::IslandView::new(shell_weak.clone()));
        let ticket_details_view = cx.new(|_| TicketDetailsView {
            owner: shell_weak.clone(),
        });
        let sync_popover_view = cx.new(|_| SyncPopoverView {
            owner: shell_weak.clone(),
        });
        let pin_view = cx.new(|_| ticket_pin::PinView::new(shell_weak));
        let packages = cx.new(|cx| {
            SkillPackagesPage::new(
                Arc::clone(&tokio_rt),
                fonts.clone(),
                settings_page.clone(),
                cx,
            )
        });
        let package_dialog_view =
            cx.new(|_| packages::PackageDialogView::new(packages.downgrade()));
        packages.update(cx, |page, _| {
            page.set_dialog_view(package_dialog_view.entity_id());
        });
        let mut palette = palette::CommandPalette::new(reduce_motion, cx);
        palette.set_view(palette_view.entity_id());
        let mut context_menu = context_menu::SessionContextMenu::default();
        context_menu.set_view(context_menu_view.entity_id());
        let mut shell = Self {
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
            sidebar,
            lineups,
            lineups_page,
            usage: usage::UsageView::default(),
            usage_sidebar,
            usage_pin_trigger,
            usage_notice,
            offline_bar_view,
            right_panel,
            view_models: ViewModels::default(),
            connection: crate::model::shared::Shared::default(),
            client: None,
            managed_daemon: None,
            ssh: None,
            connecting: None,
            quitting: false,
            files_view,
            effective_view,
            root_focus: cx.focus_handle(),
            focus_lost: None,
            scrolled_focus: None,
            #[cfg(test)]
            renders: 0,
            sidebar_focus,
            packages,
            retry_focus: cx.focus_handle().tab_stop(true),
            retry_focus_pending: false,
            mode_highlight: SlidingHighlight::new_at(
                &MODE_SWITCH_WIDTHS,
                0,
                reduce_motion,
                cx.background_executor().now(),
            ),
            sync: SyncViewModel::new(),
            clock,
            sync_pulse,
            applied_scale: crate::model::settings::UiScale::default(),
            fit_window_to_work_area: false,
            window_fit_observer: None,
            window_scale_factor: None,
            settings_page,
            settings_subscription: None,
            effective_subscription: None,
            restart_pending: false,
            palette,
            context_menu,
            palette_view,
            context_menu_view,
            toast_view,
            island_view,
            ticket_details_view,
            sync_popover_view,
            pin_view,
            package_dialog_view,
            pin_dialog: None,
            hold_delete_dialog: None,
            hold_delete_subscription: None,
            ticket_details: crate::ui::views::ticket_details::TicketDetailsState::default(),
            reported_shown: None,
            pixel_wave,
            wave_visibility: None,
            shell_view,
            _shell_observer: shell_observer,
            wake,
            thinking,
            thinking_bounds,
            wave_bounds,
            animation_generation,
            messages_generation,
        };
        shell.publish_models(cx);
        cx.observe_self(Self::publish_models).detach();
        shell.attach_view_models(&usage_table, cx);
        cx.subscribe(&shell.packages, |shell, page, event, cx| {
            shell.handle_packages_event(&page, event, cx);
        })
        .detach();
        if let (Some(sidebar_model), Some(workspaces), Some(usage_observed)) = (
            shell.sidebar_model.entity.clone(),
            shell.workspace_shell.model.entity.clone(),
            shell.usage.observed.entity.clone(),
        ) {
            shell.sidebar.update(cx, |sidebar, cx| {
                sidebar.attach_models(&sidebar_model, &workspaces, &usage_observed, cx);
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
        cx.observe(&settings_page, |shell, _, cx| {
            shell.publish_models(cx);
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
                    if !shell.show_github_tickets(cx) {
                        shell.pin_dialog = None;
                        shell.ticket_details.close();
                        shell.notify_pin(cx);
                        shell.notify_ticket_details(cx);
                    }
                    shell.palette.notify_if_open(cx);
                    shell.context_menu.notify_if_open(cx);
                    cx.notify();
                }
                SettingsEvent::HoldDelete(request) => {
                    shell.show_hold_delete(request.clone(), cx);
                }
                SettingsEvent::CloseHoldDelete => {
                    shell.hold_delete_dialog = None;
                    cx.notify();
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
        shell
    }

    /// The page views that talk to the Daemon follow the shell connection.
    fn set_client(&mut self, client: Option<Arc<dyn DaemonClient>>, cx: &mut Context<Self>) {
        self.packages
            .update(cx, |page, _| page.client.clone_from(&client));
        self.client = client;
    }

    fn handle_packages_event(
        &mut self,
        page: &Entity<SkillPackagesPage>,
        event: &packages::PackagesEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            packages::PackagesEvent::Changed => {
                page.read(cx).model.apply_sidebar_hint(&mut self.state);
            }
            packages::PackagesEvent::Toast { text, is_error } => {
                self.show_toast(text.clone(), *is_error, cx);
            }
            packages::PackagesEvent::OpenSkill(path) => self.state.open_store_file(path),
        }
        cx.notify();
    }

    fn start_daemon_connection(&mut self, launch: Launch, cx: &mut Context<Self>) {
        let rt = Arc::clone(&self.tokio_rt);
        let previous = self.ssh.take();
        let destination = self.daemon.0.clone();
        let (tx, rx) = oneshot::channel();
        rt.spawn(async move {
            if let Some(previous) = previous {
                previous.stop().await;
            }
            let outcome = if let Some(destination) = destination {
                crate::daemon_client::WsDaemonClient::connect_ssh(
                    tokio::process::Command::new("ssh"),
                    &destination,
                )
                .await
                .map(|(client, init)| crate::daemon_launcher::LaunchedDaemon {
                    client,
                    init,
                    process: None,
                })
                .map_err(|err| err.to_string())
            } else {
                match DaemonLaunchConfig::from_env() {
                    Ok(config) => match launch {
                        Launch::Fresh => connect_or_launch(&config).await,
                        Launch::AfterRestart(previous) => {
                            connect_after_restart(&config, previous, RESTART_STOP_TIMEOUT).await
                        }
                    }
                    .map_err(|err| err.to_string()),
                    Err(err) => Err(err.to_string()),
                }
            };
            drop(tx.send(outcome));
        });

        self.connecting = Some(cx.spawn(async move |this, cx| {
            let outcome = rx
                .await
                .unwrap_or_else(|_| Err("daemon connection task stopped unexpectedly".to_owned()));
            drop(this.update(cx, |shell, cx| {
                match outcome {
                    Ok(mut launched) => {
                        shell.ssh = launched.client.ssh.take();
                        let client: Arc<dyn DaemonClient> = Arc::new(launched.client);
                        shell.attach_daemon(client, launched.init, launched.process, cx);
                    }
                    Err(reason) => {
                        tracing::warn!(%reason, "zaino-daemon unavailable; entering offline state");
                        shell.connection.mark_offline(reason);
                        shell.retry_focus_pending = true;
                    }
                }
                cx.notify();
            }));
        }));
    }

    /// Wires a connected client into the shell and every child view.
    fn attach_daemon(
        &mut self,
        client: Arc<dyn DaemonClient>,
        mut init: InitializeResult,
        process: Option<ManagedDaemonProcess>,
        cx: &mut Context<Self>,
    ) {
        let sessions_supported = init.capabilities.sessions;
        self.usage.set_supported(init.capabilities.usage);
        let lineup_daemons = if init.capabilities.lineups {
            vec![(
                init.machine
                    .clone()
                    .unwrap_or_else(|| "Local Daemon".into()),
                client.clone(),
            )]
        } else {
            Vec::new()
        };
        self.lineups.set_daemons(lineup_daemons);
        // An empty map in Docker disables all files. None means a native Daemon.
        let paths = init
            .container
            .then(|| Arc::new(std::mem::take(&mut init.host_paths)));
        self.settings_page.update(cx, |page, cx| {
            page.host_paths = paths;
            cx.notify();
        });
        self.connection.mark_connected(init);
        self.set_client(Some(Arc::clone(&client)), cx);
        self.reported_shown = None;
        self.ticket_details.close();
        self.notify_ticket_details(cx);
        if process.is_some() {
            self.managed_daemon = process;
        }
        self.files_view
            .update(cx, |view, cx| view.attach_client(&client, cx));
        self.effective_view
            .update(cx, |view, cx| view.attach_client(&client, cx));
        self.load_sync_status(cx);
        self.listen_for_daemon_notifications(cx);
        self.load_usage(None, cx);
        if sessions_supported && !self.quitting {
            self.watch_workspaces(Arc::clone(&client), cx);
        } else if self.state.route == NavRoute::Workspace {
            self.state.navigate(NavRoute::default());
        }
        if self.state.route == NavRoute::SkillPackages {
            self.reload_skill_packages(cx);
        }
        if self.state.route == NavRoute::Lineups || self.usage.observed.is_some() {
            self.update_lineups(None, cx);
        }
        // `connect` takes ownership, so this consumes the last reference.
        self.settings_page
            .update(cx, |page, cx| page.connect(client, cx));
        self.publish_models(cx);
    }

    fn listen_for_daemon_notifications(&self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let mut notifications = client.subscribe_notifications();
        let client = Arc::downgrade(&client);
        let executor = cx.background_executor().clone();

        cx.spawn(async move |this, cx| {
            loop {
                match notifications.recv().await {
                    Ok(DaemonNotification::SessionEvent(event)) => {
                        let event = Self::prepare_session_event(event, &executor).await;
                        let updated = this.update(cx, |shell, cx| {
                            if shell
                                .client
                                .as_ref()
                                .is_some_and(|current| client.ptr_eq(&Arc::downgrade(current)))
                            {
                                shell.queue_session_event(event, cx);
                            }
                        });
                        if updated.is_err() {
                            break;
                        }
                    }
                    // `ListFeed` reads these. They change nothing on screen by themselves.
                    Ok(DaemonNotification::ListsChanged) => {}
                    Ok(notification) => {
                        let updated = this.update(cx, |shell, cx| {
                            if !shell
                                .client
                                .as_ref()
                                .is_some_and(|current| client.ptr_eq(&Arc::downgrade(current)))
                            {
                                return;
                            }
                            let was_connected = shell.connection.is_connected();
                            if matches!(&notification, DaemonNotification::ConnectionClosed { .. })
                            {
                                shell.connection.apply_notification(&notification);
                            }
                            if was_connected
                                && shell.packages.update(cx, |page, _| {
                                    page.model.apply_notification(&notification)
                                })
                            {
                                shell.reload_skill_packages(cx);
                            }
                            shell.sync.apply_notification(&notification);
                            if let DaemonNotification::ScriptOutput(output) = &notification {
                                let output = output.clone();
                                shell.settings_page.update(cx, |page, cx| {
                                    page.apply_script_output(output, cx);
                                });
                            }
                            if let DaemonNotification::WorkspaceChanged(changed) = &notification {
                                let changed = changed.clone();
                                if changed.archived {
                                    let workspace_id = changed.workspace.as_ref().map_or_else(
                                        || changed.workspace_id.clone(),
                                        |workspace| workspace.id.clone(),
                                    );
                                    let name = changed
                                        .workspace
                                        .as_ref()
                                        .map_or_default(|workspace| workspace.name.clone());
                                    shell.workspace_archived(&workspace_id, &name, cx);
                                    shell.settings_page.update(cx, |page, cx| {
                                        page.apply_workspace_archived(&workspace_id, cx);
                                    });
                                } else {
                                    shell.settings_page.update(cx, |page, cx| {
                                        page.reload_workspaces(cx);
                                    });
                                }
                                if let Some(client) = shell.client.clone() {
                                    shell.workspace_shell.watch = None;
                                    shell.watch_workspaces(client, cx);
                                }
                            }
                            if let DaemonNotification::SyncStatusChanged(changed) = &notification {
                                let status = changed.status.clone();
                                shell
                                    .settings_page
                                    .update(cx, |page, cx| page.apply_sync_status(status, cx));
                            }
                            if let DaemonNotification::CompletePathsDegraded(degraded) =
                                &notification
                            {
                                shell.mark_completion_degraded(degraded.workspace_id.clone());
                            }
                            shell.refresh_sync_state(cx);
                            if was_connected && shell.connection.is_offline() {
                                shell.set_client(None, cx);
                                shell.reported_shown = None;
                                shell.pin_dialog = None;
                                shell.ticket_details.close();
                                shell.notify_pin(cx);
                                shell.notify_ticket_details(cx);
                                shell.lineups.set_daemons(Vec::new());
                                shell.usage.set_supported(false);
                                shell.workspace_shell.watch = None;
                                shell.reset_session_streams();
                                if shell.restart_pending {
                                    shell.restart_pending = false;
                                    shell.reconnect_after_restart(cx);
                                } else {
                                    shell.retry_focus_pending = true;
                                }
                            }
                            if shell.connection.is_connected()
                                && matches!(notification, DaemonNotification::UsageChanged)
                            {
                                shell.load_usage(None, cx);
                            }
                            if shell.connection.is_connected()
                                && (shell.state.route == NavRoute::Lineups
                                    || shell.usage.observed.is_some()
                                    || shell.creating_session())
                            {
                                match &notification {
                                    DaemonNotification::LineupChanged => {
                                        shell.update_lineups(None, cx);
                                    }
                                    DaemonNotification::ConfigChanged(changed)
                                        if changed.paths.is_empty()
                                            || changed.paths.iter().any(|path| {
                                                path == "lineups" || path.starts_with("lineups/")
                                            }) =>
                                    {
                                        shell.update_lineups(None, cx);
                                    }
                                    _ => {}
                                }
                            }
                            if !matches!(notification, DaemonNotification::UsageChanged) {
                                cx.notify();
                            }
                        });
                        if updated.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "daemon notification receiver lagged");
                        let updated = this.update(cx, |shell, cx| {
                            shell.reset_session_streams();
                            shell.watch_selected_session(cx);
                            shell.load_usage(None, cx);
                        });
                        if updated.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        })
        .detach();
    }

    fn publish_models(&mut self, cx: &mut Context<Self>) {
        // A hidden clock leaves a relative label old. Refresh it before the first publish,
        // because GPUI drops a notification from a draw.
        if matches!(*self.state.sync, SyncBadge::Clean { .. }) && !self.clock.read(cx).visible {
            self.refresh_sync_state(cx);
        }
        self.state.sync.publish(cx);
        self.connection.publish(cx);
        self.workspace_shell.model.publish(cx);
        self.lineups.daemons.publish(cx);
        self.usage.observed.publish(cx);
        self.publish_view_models(cx);
        self.publish_sidebar_model(cx);
        let focus = self.workspace_shell.session_focus.clone();
        self.sidebar
            .update(cx, |sidebar, _| sidebar.set_session_focus(focus));
    }

    /// Each view observes its model and never reads the shell.
    fn publish_view_models(&mut self, cx: &mut Context<Self>) {
        let reduce_motion = cx.reduce_motion();
        let usage_sidebar = usage::sidebar_snapshot_from(self, reduce_motion);
        let usage_table = usage::table_snapshot_from(self, reduce_motion);
        let notice = usage::notice_snapshot_from(self);
        let lineups = lineups::lineups_snapshot_from(self, reduce_motion);
        let panel_key = workspaces::right_panel_key(self);
        let panel = self.view_models.right_panel.as_ref();
        if panel.is_none_or(|model| model.key != panel_key) {
            let snapshot = workspaces::right_panel_snapshot(self, &panel_key);
            self.view_models
                .right_panel
                .replace(Some(workspaces::RightPanelModel {
                    key: panel_key,
                    snapshot,
                }));
        }
        let models = &mut self.view_models;
        models.usage_sidebar.replace(Some(usage_sidebar));
        models.usage_table.replace(Some(usage_table));
        models.notice.replace(Some(notice));
        models.lineups.replace(Some(lineups));
        models.usage_sidebar.publish(cx);
        models.usage_table.publish(cx);
        models.notice.publish(cx);
        models.lineups.publish(cx);
        models.right_panel.publish(cx);
    }

    fn attach_view_models(
        &mut self,
        usage_table: &Entity<usage::UsageTable>,
        cx: &mut Context<Self>,
    ) {
        let models = &self.view_models;
        if let Some(model) = &models.usage_sidebar.entity {
            self.usage_sidebar
                .update(cx, |view, cx| view.attach(model, cx));
        }
        if let Some(model) = &models.usage_table.entity {
            usage_table.update(cx, |view, cx| view.attach(model, cx));
        }
        if let Some(model) = &models.notice.entity {
            self.usage_notice
                .update(cx, |view, cx| view.attach(model, cx));
        }
        if let Some(model) = &models.lineups.entity {
            self.lineups_page
                .update(cx, |view, cx| view.attach(model, cx));
        }
        if let Some(model) = &models.right_panel.entity {
            self.right_panel
                .update(cx, |view, cx| view.attach(model, cx));
        }
    }

    fn publish_sidebar_model(&mut self, cx: &mut Context<Self>) {
        let show_github_tickets = self.settings_page.read(cx).show_github_tickets();
        let show_progress = self
            .settings_page
            .read(cx)
            .show_session_progress_in_sidebar();
        let new_session_active = self.state.route == NavRoute::Workspace
            && self.workspace_shell.model.active() == Some(&Tab::NewSession);
        let model = SidebarModel {
            route: self.state.route,
            drift_hint: self.state.drift_hint(),
            update_hint: self.state.update_hint(),
            connected: self.connection.is_connected(),
            daemon_count: self.daemon_count,
            daemon_label: self.daemon_label.clone(),
            new_session_active,
            collapsed: self.workspace_shell.collapsed.clone(),
            show_progress,
            show_github_tickets,
            sync: (*self.state.sync).clone(),
            context_menu_target: self.context_menu.target().map(str::to_owned),
            usage_controls: self.usage.sidebar_controls(),
        };
        self.sidebar_model.replace(model);
        self.sidebar_model.publish(cx);
    }

    fn refresh_sync_state(&mut self, cx: &mut Context<Self>) {
        self.state
            .sync
            .replace(self.sync.badge_at(cx.background_executor().now()));
        let syncing = matches!(*self.state.sync, SyncBadge::Syncing);
        self.sync_pulse.update(cx, |pulse, cx| {
            pulse.configure(syncing, colors::SUCCESS, cx);
        });
    }

    fn load_sync_status(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let rt = Arc::clone(&self.tokio_rt);
        let (tx, rx) = oneshot::channel();
        rt.spawn(async move {
            let status = client.sync_status().await;
            drop(tx.send(status));
        });
        cx.spawn(async move |this, cx| {
            let Ok(status) = rx.await else {
                drop(this.update(cx, |shell, cx| {
                    let err = DaemonClientError::Transport {
                        detail: "sync.status task stopped unexpectedly".to_owned(),
                    };
                    tracing::warn!(error = %err, "sync.status failed");
                    shell.sync.record_failure(&err);
                    shell.refresh_sync_state(cx);
                    shell.notify_sync_popover(cx);
                    shell.schedule_toast_clear(cx);
                    cx.notify();
                }));
                return;
            };
            drop(this.update(cx, |shell, cx| {
                match status {
                    Ok(status) => {
                        shell.sync.apply_status(status);
                        shell.refresh_sync_state(cx);
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "sync.status failed");
                        shell.sync.record_failure(&err);
                        shell.refresh_sync_state(cx);
                        shell.notify_sync_popover(cx);
                        shell.schedule_toast_clear(cx);
                    }
                }
                cx.notify();
            }));
        })
        .detach();
    }

    fn run_sync(&mut self, cx: &mut Context<Self>) {
        if !self.sync.begin_sync(cx.background_executor().now()) {
            return;
        }
        self.refresh_sync_state(cx);
        self.notify_sync_popover(cx);
        let Some(client) = self.client.clone() else {
            self.sync.finish_sync(
                cx.background_executor().now(),
                Err(DaemonClientError::Transport {
                    detail: "Daemon is not connected".to_owned(),
                }),
            );
            self.refresh_sync_state(cx);
            self.notify_sync_popover(cx);
            self.schedule_toast_clear(cx);
            cx.notify();
            return;
        };
        let rt = Arc::clone(&self.tokio_rt);
        let (tx, rx) = oneshot::channel();
        rt.spawn(async move {
            let result = client.sync_run().await;
            drop(tx.send(result));
        });
        cx.spawn(async move |this, cx| {
            let result = match rx.await {
                Ok(result) => result,
                Err(_) => Err(DaemonClientError::Transport {
                    detail: "sync.run task stopped unexpectedly".to_owned(),
                }),
            };
            drop(this.update(cx, |shell, cx| {
                shell
                    .sync
                    .finish_sync(cx.background_executor().now(), result);
                shell.refresh_sync_state(cx);
                shell.notify_sync_popover(cx);
                shell.schedule_toast_clear(cx);
                cx.notify();
            }));
        })
        .detach();
    }

    fn show_hold_delete(
        &mut self,
        request: crate::ui::views::settings::HoldDeleteRequest,
        cx: &mut Context<Self>,
    ) {
        let props = crate::ui::hold_delete::HoldDeleteProps {
            title: request.title.into(),
            explanation: request.explanation.into(),
            item_name: request.item_name.into(),
            branch: request.branch.into(),
        };
        let fonts = self.fonts.clone();
        let page = self.settings_page.clone();
        let dialog = cx.new(|cx| {
            crate::ui::hold_delete::HoldDeleteDialog::new(
                props,
                fonts,
                move |_window, cx| {
                    page.update(cx, SettingsPage::archive_hold_completed);
                },
                cx,
            )
        });
        let subscription = cx.subscribe(
            &dialog,
            |shell, closed, event: &crate::ui::hold_delete::HoldDeleteEvent, cx| {
                if shell.hold_delete_dialog.as_ref() != Some(&closed) {
                    return;
                }
                shell.hold_delete_dialog = None;
                if matches!(event, crate::ui::hold_delete::HoldDeleteEvent::Dismissed) {
                    shell.settings_page.update(cx, SettingsPage::cancel_archive);
                }
                cx.notify();
            },
        );
        self.hold_delete_dialog = Some(dialog);
        self.hold_delete_subscription = Some(subscription);
        cx.notify();
    }

    pub(in crate::ui::shell) fn show_toast(
        &mut self,
        text: impl Into<String>,
        is_error: bool,
        cx: &mut Context<Self>,
    ) {
        let text = text.into();
        self.toast_view
            .update(cx, |toast, cx| toast.show(&text, is_error, None, cx));
    }

    fn schedule_toast_clear(&mut self, cx: &mut Context<Self>) {
        if let Some(toast) = self.sync.toast().cloned() {
            self.sync.clear_toast();
            self.show_toast(toast.text, toast.is_error, cx);
        }
    }

    fn retry_daemon(&mut self, cx: &mut Context<Self>) {
        if self.quitting || !self.connection.begin_retry() {
            return;
        }
        self.managed_daemon = None;
        self.restart_connection(Launch::Fresh, cx);
    }

    fn reconnect_after_restart(&mut self, cx: &mut Context<Self>) {
        if self.quitting || !self.connection.begin_retry() {
            return;
        }
        // Keep the old child alive: it must finish its shutdown before a new one starts.
        let previous = self.managed_daemon.take();
        self.restart_connection(Launch::AfterRestart(previous), cx);
    }

    fn restart_connection(&mut self, launch: Launch, cx: &mut Context<Self>) {
        self.retry_focus_pending = false;
        self.set_client(None, cx);
        self.start_daemon_connection(launch, cx);
        cx.notify();
    }

    pub(crate) fn activate_sidebar(
        &mut self,
        item: SidebarItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match item {
            SidebarItem::NewSession => self.open_new_session_tab(cx),
            SidebarItem::Search => self.toggle_palette(window, cx),
            SidebarItem::SyncRow => match self.sync.action(cx.background_executor().now()) {
                SyncAction::RunSync => self.run_sync(cx),
                SyncAction::OpenSettings => self.state.navigate(NavRoute::Settings),
                SyncAction::OpenConflictPopover => {
                    self.sync.toggle_conflict_popover();
                    self.notify_sync_popover(cx);
                }
                SyncAction::Ignore => {}
            },
            _ => self.state.activate_sidebar_item(item),
        }
        if self.connection.is_connected() {
            match item {
                SidebarItem::SkillPackages => self.reload_skill_packages(cx),
                SidebarItem::Lineups => self.update_lineups(None, cx),
                _ => {}
            }
        }
        cx.notify();
    }

    fn open_store_file(&mut self, path: &str, cx: &mut Context<Self>) {
        self.state.open_store_file(path);
        self.files_view
            .update(cx, |view, cx| view.open_store_path(path, cx));
        cx.notify();
    }

    fn set_agent_config_mode(&mut self, mode: AgentConfigMode, cx: &mut Context<Self>) {
        if self.state.route == NavRoute::AgentConfig(mode) {
            return;
        }
        self.state.navigate(NavRoute::AgentConfig(mode));
        if mode == AgentConfigMode::Effective {
            self.effective_view.update(cx, EffectiveConfigView::refresh);
        }
        cx.notify();
    }

    fn render_agent_config_page(&mut self, cx: &mut Context<Self>, now: Instant) -> gpui::Div {
        let mode = match self.state.route {
            NavRoute::AgentConfig(mode) => mode,
            _ => AgentConfigMode::Files,
        };
        let content: gpui::AnyElement = match mode {
            AgentConfigMode::Files => cached_page(self.files_view.clone()).into_any_element(),
            AgentConfigMode::Effective => {
                cached_page(self.effective_view.clone()).into_any_element()
            }
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_mode_switch(cx, now))
            .child(div().flex_1().min_h(px(0.0)).child(content))
    }

    fn render_mode_switch(&mut self, cx: &mut Context<Self>, now: Instant) -> gpui::Div {
        let mode = match self.state.route {
            NavRoute::AgentConfig(mode) => mode,
            _ => AgentConfigMode::Files,
        };
        let selected = match mode {
            AgentConfigMode::Files => 0,
            AgentConfigMode::Effective => 1,
        };
        self.mode_highlight
            .retarget_at(&MODE_SWITCH_WIDTHS, selected, now);
        let highlight = self.mode_highlight.span_at(now);
        div()
            .h(unit(46.0))
            .flex_shrink_0()
            .px(unit(16.0))
            .flex()
            .items_center()
            .border_b_1()
            .border_color(colors::BORDER_FAINT.to_hsla())
            .children(self.daemon.0.as_ref().map(|destination| {
                div()
                    .mr(unit(12.0))
                    .text_size(unit(12.0))
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(destination.clone())
            }))
            .child(
                div()
                    .p(unit(2.0))
                    .rounded(unit(9.0))
                    .bg(colors::BG_RAISED.to_hsla())
                    .child(
                        div()
                            .relative()
                            .h(unit(SEGMENT_HEIGHT))
                            .flex()
                            .items_center()
                            .child(highlight_overlay(highlight))
                            .child(mode_switch_cell(
                                "agent-config-files",
                                "Files",
                                MODE_SWITCH_WIDTHS[0],
                                mode == AgentConfigMode::Files,
                                cx.listener(|shell, _, _, cx| {
                                    shell.set_agent_config_mode(AgentConfigMode::Files, cx);
                                }),
                            ))
                            .child(mode_switch_cell(
                                "agent-config-effective",
                                "Effective",
                                MODE_SWITCH_WIDTHS[1],
                                mode == AgentConfigMode::Effective,
                                cx.listener(|shell, _, _, cx| {
                                    shell.set_agent_config_mode(AgentConfigMode::Effective, cx);
                                }),
                            )),
                    ),
            )
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pin_dialog.is_some() {
            self.pin_key(&event.keystroke.key, cx);
            return;
        }
        // Focus can leave the hold button, so Escape also arrives here.
        if event.keystroke.key == "escape"
            && !self.palette.is_open()
            && let Some(dialog) = self.hold_delete_dialog.clone()
        {
            dialog.update(cx, |dialog, cx| dialog.escape(window, cx));
            cx.stop_propagation();
            return;
        }
        if self.packages.read(cx).model.add_dialog.is_some() {
            match event.keystroke.key.as_str() {
                "escape" => {
                    self.packages
                        .update(cx, SkillPackagesPage::packages_close_dialog);
                }
                "enter" if self.packages.read(cx).focus.in_field(window) => {
                    self.packages
                        .update(cx, SkillPackagesPage::packages_dialog_enter);
                }
                _ => {}
            }
            return;
        }

        let modifiers = event.keystroke.modifiers;
        let primary_modifier = if cfg!(target_os = "macos") {
            modifiers.platform
        } else {
            modifiers.control
        };
        if event.keystroke.key == "k" && primary_modifier && !modifiers.shift && !modifiers.alt {
            self.toggle_palette(window, cx);
            cx.stop_propagation();
            return;
        }
        if self.handle_palette_key(&event.keystroke, window, cx) {
            return;
        }
        if self.handle_context_menu_key(&event.keystroke.key, window, cx) {
            cx.stop_propagation();
            return;
        }
        if self.new_session_menu_key(&event.keystroke.key, window, cx) {
            cx.stop_propagation();
            return;
        }
        if self.ticket_details.is_open() && event.keystroke.key == "escape" {
            self.ticket_details.dismiss(window, cx);
            self.notify_ticket_details(cx);
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if primary_modifier
            && !modifiers.shift
            && !modifiers.alt
            && self.diff_key(&event.keystroke.key, cx)
        {
            cx.stop_propagation();
            return;
        }
        if event.keystroke.key == "n" && primary_modifier && !modifiers.shift && !modifiers.alt {
            self.open_new_session_tab(cx);
            cx.stop_propagation();
            return;
        }

        match event.keystroke.key.as_str() {
            "down" => {
                let next = self
                    .sidebar_focus
                    .focused_item(window)
                    .map_or(SidebarItem::NewSession, SidebarItem::next);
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
                if self.root_focus.is_focused(window) {
                    window.focus(self.sidebar_focus.handle(SidebarItem::NewSession), cx);
                    cx.notify();
                }
            }
            "escape" => {
                if self.dismiss_new_session_menu(window, cx) {
                    cx.notify();
                } else if self.usage.pins_open {
                    self.close_pins(window, cx);
                } else if self.sync.is_popover_open() {
                    self.dismiss_conflict(window, cx);
                } else if window.focused(cx).is_some() && !self.root_focus.is_focused(window) {
                    window.blur(cx);
                } else {
                    return;
                }
                cx.notify();
            }
            _ => {}
        }
    }

    fn shows_session(&self) -> bool {
        self.state.route == NavRoute::Workspace
            && matches!(
                self.workspace_shell.model.active(),
                Some(crate::model::workspaces::Tab::Session(_))
            )
    }

    fn render_main_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        now: Instant,
    ) -> gpui::Div {
        let usage_notice = self.render_usage_notice(window, cx);
        let content = match &*self.connection {
            ConnectionState::Connecting | ConnectionState::Retrying => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_size(unit(13.0))
                        .text_color(colors::TEXT_3.to_hsla())
                        .child("Connecting to zaino-daemon…"),
                ),
            ConnectionState::Offline { reason } => div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(unit(12.0))
                .child(
                    div()
                        .text_size(unit(18.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(colors::TEXT.to_hsla())
                        .child("Daemon offline"),
                )
                .child(
                    div()
                        .max_w(unit(440.0))
                        .text_size(unit(13.0))
                        .text_color(colors::TEXT_3.to_hsla())
                        .child(reason.clone()),
                )
                .child(
                    div()
                        .id("offline-retry-btn")
                        .track_focus(&self.retry_focus)
                        .px(unit(16.0))
                        .py(unit(8.0))
                        .rounded(unit(layout::BUTTON_RADIUS))
                        .bg(colors::PRIMARY_BG.to_hsla())
                        .text_color(colors::PRIMARY_FG.to_hsla())
                        .text_size(unit(13.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .border(unit(layout::FOCUS_RING_WIDTH))
                        .border_color(colors::TRANSPARENT.to_hsla())
                        .cursor_pointer()
                        .hover(|style| style.bg(colors::PRIMARY_HOVER.to_hsla()))
                        .keyboard_control()
                        .on_click(cx.listener(|this, _, _, cx| this.retry_daemon(cx)))
                        .child("Retry"),
                )
                .children(self.offline_draft(window, cx, now)),
            ConnectionState::Connected { .. } => match self.state.route {
                NavRoute::AgentConfig(_) => self.render_agent_config_page(cx, now),
                NavRoute::Settings => cached_page(self.settings_page.clone()),
                NavRoute::Workspace => self.render_workspace_content(window, cx, now),
                NavRoute::Lineups => self.render_lineups(window, cx, now),
                NavRoute::SkillPackages => cached_page(self.packages.clone()),
            },
        };
        let island = self.island_view.clone().cached(overlay_style());
        let toast = self.toast_view.clone().cached(overlay_style());

        div()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .pt(unit(layout::MAIN_PANEL_MARGIN))
            .pr(unit(layout::MAIN_PANEL_MARGIN))
            .pb(unit(layout::MAIN_PANEL_MARGIN))
            .child(
                div()
                    .debug_selector(|| "main-panel".into())
                    .size_full()
                    .relative()
                    .rounded(unit(layout::PANEL_RADIUS))
                    .border_1()
                    .border_color(colors::BORDER_FAINT.to_hsla())
                    .bg(colors::BG_SURFACE.to_hsla())
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .when(self.connection.is_connected(), |panel| {
                        panel.child(self.session_tabs(cx))
                    })
                    .when(!self.connection.is_connected(), |panel| {
                        panel.children(self.offline_bar(cx))
                    })
                    .children(usage_notice)
                    // Scroll scaled pages independently of the drawer and tabs.
                    .child(if window.rem_size() > px(crate::theme::BASE_REM) {
                        // A Session reflows, so it needs less width than the other pages
                        // and fits beside the sidebar without a horizontal scroll.
                        let min_width = if self.shows_session() { 590. } else { 650. };
                        crate::ui::scrollbar::scrolled(
                            "scaled-page",
                            div()
                                .id("scaled-page")
                                .flex_1()
                                .min_h(unit(0.))
                                .overflow_scroll()
                                .child(
                                    div()
                                        .debug_selector(|| "scaled-page-content".into())
                                        .size_full()
                                        .min_w(unit(min_width))
                                        .min_h(unit(540.))
                                        .child(content),
                                ),
                        )
                        .into_any_element()
                    } else {
                        div()
                            .flex_1()
                            .min_h(unit(0.))
                            .child(content)
                            .into_any_element()
                    })
                    .child(Layer::Float.raise(island))
                    .child(self.wave_bounds.measure().absolute().inset_0().size_full())
                    .child(Layer::Overlay.raise(toast)),
            )
    }
    fn dismiss_conflict(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync.close_conflict_popover();
        self.notify_sync_popover(cx);
        window.focus(&self.sidebar_focus.sync_row, cx);
        cx.notify();
    }

    pub(super) fn notify_ticket_details(&self, cx: &mut Context<Self>) {
        if self.ticket_details.is_open() {
            gpui::App::notify(cx, self.ticket_details_view.entity_id());
        }
    }

    pub(super) fn notify_sync_popover(&self, cx: &mut Context<Self>) {
        gpui::App::notify(cx, self.sync_popover_view.entity_id());
    }

    /// A shell change can change what an open overlay shows, such as a new list.
    /// Each overlay is a cached view, so the change must reach it.
    fn notify_open_overlays(&self, cx: &mut Context<Self>) {
        self.palette.notify_if_open(cx);
        self.context_menu.notify_if_open(cx);
        self.notify_ticket_details(cx);
        self.notify_island(cx);
        if self.sync.is_popover_open() {
            self.notify_sync_popover(cx);
        }
        if self.pin_dialog.is_some() {
            self.notify_pin(cx);
        }
    }

    fn render_sync_popover(&mut self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if !self.sync.is_popover_open() {
            return None;
        }
        crate::ui::count_render!(crate::ui::redraw_budget::View::SyncPopover);
        let card = self.render_conflict_popover(cx);
        Some(
            div()
                .id("sync-popover-scrim")
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .right(px(0.0))
                .bottom(px(0.0))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.dismiss_conflict(window, cx);
                }))
                .child(crate::ui::components::Popover("sync-entry", card))
                .into_any_element(),
        )
    }
    fn render_conflict_popover(&mut self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let files = self.sync.conflict_files().to_vec();
        let mut card = div()
            .id("sync-conflict-popover")
            .debug_selector(|| "sync-conflict-popover".into())
            .absolute()
            .left(unit(12.0))
            .bottom(unit(48.0))
            .w(unit(320.0))
            .p(unit(12.0))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .flex()
            .flex_col()
            .gap(unit(6.0))
            .child(
                div()
                    .text_size(unit(12.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(colors::TEXT.to_hsla())
                    .child("Sync stopped"),
            );
        let mut file_list = div()
            .id("sync-conflict-files")
            .flex()
            .flex_col()
            .gap(unit(6.0));
        for file in files {
            file_list = file_list.child(
                div()
                    .font_family(self.fonts.mono.clone())
                    .text_size(unit(11.0))
                    .text_color(colors::TEXT_2.to_hsla())
                    .child(file),
            );
        }
        card = card.child(crate::ui::scrollbar::scrolled(
            "sync-conflict-files",
            file_list.max_h(unit(200.0)).overflow_y_scroll(),
        ));
        card.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .pt(unit(4.0))
                .child(
                    div()
                        .id("sync-open-store")
                        .px(unit(10.0))
                        .py(unit(4.0))
                        .rounded(unit(7.0))
                        .border_1()
                        .border_color(colors::BORDER.to_hsla())
                        .text_size(unit(11.0))
                        .text_color(colors::TEXT_2.to_hsla())
                        .map(
                            |button| match self.settings_page.read(cx).store_editor_disabled() {
                                Some(reason) => button
                                    .opacity(0.45)
                                    .tooltip(crate::ui::sync_row::sync_tooltip(reason.into())),
                                None => button
                                    .cursor_pointer()
                                    .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                                    .keyboard_control()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.settings_page.update(cx, |page, page_cx| {
                                            page.open_store_in_editor(page_cx);
                                        });
                                        cx.notify();
                                    })),
                            },
                        )
                        .child("Open Store in editor"),
                )
                .child(
                    div()
                        .id("sync-retry")
                        .px(unit(8.0))
                        .py(unit(4.0))
                        .rounded(unit(7.0))
                        .text_size(unit(11.0))
                        .text_color(colors::TEXT_2.to_hsla())
                        .cursor_pointer()
                        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                        .keyboard_control()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sync.resolve_failure();
                            this.notify_sync_popover(cx);
                            this.run_sync(cx);
                        }))
                        .child("Retry sync"),
                )
                .child(
                    div()
                        .id("sync-close-popover")
                        .px(unit(8.0))
                        .py(unit(4.0))
                        .rounded(unit(7.0))
                        .text_size(unit(11.0))
                        .text_color(colors::TEXT_3.to_hsla())
                        .cursor_pointer()
                        .hover(|style| style.bg(colors::BG_HOVER.to_hsla()))
                        .keyboard_control()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.dismiss_conflict(window, cx);
                        }))
                        .child("Close"),
                ),
        )
    }
}

impl ZainoShell {
    fn show_github_tickets(&self, cx: &gpui::App) -> bool {
        self.settings_page.read(cx).show_github_tickets()
    }

    pub(in crate::ui::shell) fn open_ticket_details(
        &mut self,
        session_id: &str,
        anchor: crate::ui::views::ticket_details::TicketDetailsAnchor,
        position: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let has_binding = self
            .workspace_shell
            .model
            .session(session_id)
            .and_then(|session| session.progress.as_ref())
            .and_then(|progress| progress.binding.as_ref())
            .is_some();
        if !self.show_github_tickets(cx) || !has_binding {
            return;
        }
        self.clock
            .update(cx, |clock, cx| clock.resume(cx.background_executor().now()));
        self.ticket_details
            .open(session_id, anchor, position, window, cx);
        self.notify_ticket_details(cx);
        cx.notify();
    }

    pub(in crate::ui::shell) fn refresh_ticket(
        &mut self,
        session_id: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.show_github_tickets(cx) {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let id = session_id.to_owned();
        let params = SessionGetParams {
            session_id: id.clone(),
        };
        let request = self
            .tokio_rt
            .spawn(async move { client.session_progress_refresh(params).await });
        cx.spawn(async move |this, cx| {
            let result = request.await;
            drop(this.update(cx, |shell, cx| {
                match result {
                    Ok(Ok(reply)) => {
                        if let Some(progress) = reply.progress
                            && let Some(session) = shell.workspace_shell.model.session(&id)
                        {
                            let mut session = SessionDto::clone(session);
                            session.progress = Some(progress);
                            shell.workspace_shell.model.refresh_session(session);
                        }
                    }
                    Ok(Err(err)) => shell.show_toast(err.to_string(), true, cx),
                    Err(err) => shell.show_toast(err.to_string(), true, cx),
                }
                shell.notify_ticket_details(cx);
                cx.notify();
            }));
        })
        .detach();
    }

    fn shown_session_ids(&self) -> Vec<String> {
        if !self.connection.is_connected() {
            return Vec::new();
        }
        let mut ids = std::collections::BTreeSet::new();
        for workspace in self.workspace_shell.model.workspaces() {
            if self.workspace_shell.collapsed.contains(&workspace.id) {
                continue;
            }
            for session in self.workspace_shell.model.sessions_in(&workspace.id) {
                ids.insert(session.id.clone());
            }
        }
        ids.extend(self.workspace_shell.sessions.subscribed_ids());
        ids.into_iter().collect()
    }

    pub(in crate::ui::shell) fn report_shown_sessions(&mut self) {
        if !self.connection.is_connected() {
            return;
        }
        let ids = self.shown_session_ids();
        if self.reported_shown.as_ref() == Some(&ids) {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.reported_shown = Some(ids.clone());
        self.tokio_rt.spawn(async move {
            let params = ShownSessionsParams { session_ids: ids };
            if let Err(error) = client.session_progress_shown(params).await {
                tracing::debug!(%error, "failed to report shown Sessions");
            }
        });
    }

    fn render_ticket_details_overlay(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        if !self.show_github_tickets(cx) {
            self.ticket_details.close();
            return None;
        }
        let now = cx.background_executor().now();
        let now_ms = self.clock.read(cx).millis(now);
        let (first, session_id, anchor, raw) = self.ticket_details.target()?;
        crate::ui::count_render!(crate::ui::redraw_budget::View::TicketDetails);
        let session_id = session_id.to_owned();
        let session = self.workspace_shell.model.session(&session_id)?;
        let details = crate::model::progress::TicketDetailsView::from_session(
            session.progress.as_ref(),
            session.state,
            now_ms,
        )?;
        let pinned = session.progress.as_ref().is_some_and(|p| p.pinned);
        let refresh_id = session_id.clone();
        let card = crate::ui::views::ticket_details::render_ticket_details(
            &details,
            first,
            cx,
            move |shell, _, cx| shell.refresh_ticket(&refresh_id, cx),
            pinned,
            move |shell, remove, window, cx| {
                shell.ticket_details.close();
                shell.notify_ticket_details(cx);
                if remove {
                    shell.change_pin(&session_id, ticket_pin::Change::Unpin, cx);
                } else {
                    shell.open_pin(&session_id, window, cx);
                }
            },
        );
        let viewport = window.viewport_size();
        let scaled = |v| f32::from(crate::theme::unit(v).to_pixels(window.rem_size()));
        let width = scaled(crate::ui::views::ticket_details::TICKET_DETAILS_WIDTH);
        let height = scaled(crate::ui::views::ticket_details::TICKET_DETAILS_HEIGHT_ESTIMATE);
        let max_left = (f32::from(viewport.width) - width - scaled(8.0)).max(scaled(8.0));
        let max_top = (f32::from(viewport.height) - height - scaled(8.0)).max(scaled(8.0));
        let (left, top) = match anchor {
            crate::ui::views::ticket_details::TicketDetailsAnchor::Pill => {
                let left = f32::from(raw.x) - width / 2.0;
                let top = f32::from(raw.y) - height - scaled(8.0);
                (
                    left.clamp(scaled(8.0), max_left),
                    top.clamp(scaled(8.0), max_top),
                )
            }
            crate::ui::views::ticket_details::TicketDetailsAnchor::Sidebar => {
                let left = f32::from(raw.x).max(scaled(layout::SIDEBAR_WIDTH) + scaled(8.0));
                let top = f32::from(raw.y) - scaled(16.0);
                (
                    left.clamp(scaled(8.0), max_left),
                    top.clamp(scaled(8.0), max_top),
                )
            }
        };
        Some(
            div()
                .id("ticket-details-scrim")
                .debug_selector(|| "ticket-details-scrim".into())
                .absolute()
                .inset_0()
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|shell, _, window, cx| {
                        shell.ticket_details.dismiss(window, cx);
                        shell.notify_ticket_details(cx);
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .child(crate::ui::components::Popover("ticket-entry", card)),
                ),
        )
    }
}

impl Drop for ZainoShell {
    fn drop(&mut self) {
        let Some(process) = self.managed_daemon.take() else {
            return;
        };
        drop(process.stop_in_background(self.client.take(), Arc::clone(&self.tokio_rt)));
    }
}

impl ZainoShell {
    fn fit_window_to_work_area(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.is_fullscreen() || window.is_maximized() {
            return;
        }
        let Some(display) = window.display(cx) else {
            return;
        };
        let work_area = display.visible_bounds();
        let scale_factor = window.scale_factor();
        // Other bounds changes are the user's, also a window across two monitors.
        if self.window_scale_factor.replace(scale_factor) == Some(scale_factor) {
            return;
        }
        let min_size = Size::new(px(layout::WINDOW_MIN_WIDTH), px(layout::WINDOW_MIN_HEIGHT)); // fixed-px: window bounds are not UI-scaled
        let bounds = fit_window_bounds(window.bounds(), work_area, min_size, true);
        if bounds != window.bounds() {
            window.set_bounds(bounds, None);
        }
    }

    fn render_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.animation_generation
            .set(self.animation_generation.get() + 1);
        if self.fit_window_to_work_area && self.window_fit_observer.is_none() {
            self.window_scale_factor = Some(window.scale_factor());
            self.window_fit_observer =
                Some(cx.observe_window_bounds(window, |shell, window, cx| {
                    shell.fit_window_to_work_area(window, cx);
                }));
        }
        // Keep shell shortcuts reachable at startup and after the focused control disappears.
        if self.focus_lost.is_none() {
            self.focus_lost = Some(cx.on_focus_lost(window, |shell, window, cx| {
                window.focus(&shell.root_focus, cx);
            }));
            if window.focused(cx).is_none() {
                window.focus(&self.root_focus, cx);
            }
        }
        if self.connection.is_offline() && self.retry_focus_pending {
            self.retry_focus_pending = false;
            cx.on_next_frame(window, |this, window, cx| {
                window.focus(&this.retry_focus, cx);
                cx.notify();
            });
        }

        #[cfg(test)]
        {
            self.renders += 1;
        }
        self.flush_session_events(cx);
        let scale = self.settings_page.read(cx).ui_scale();
        let scale_changed = self.applied_scale != scale;
        // Only a moved focus, a new scale or a request from a text field or scroll area may
        // scroll. Other renders keep the position that the user chose.
        let focused = window.focused(cx).map(|focus| focus.downgrade());
        let focus_moved = self.scrolled_focus != focused;
        self.scrolled_focus = focused;
        let requested = super::focus_scroll::take_request();
        super::focus_scroll::begin_frame(focus_moved || scale_changed || requested);
        if scale_changed {
            window.set_rem_size(scale.rem_size());
            self.remeasure_timelines();
            self.applied_scale = scale;
            #[expect(
                clippy::disallowed_methods,
                reason = "a UI scale change moves every pixel. It is the one allowed redraw of the whole window"
            )]
            window.refresh();
        }
        let reduce_motion = self.settings_page.read(cx).reduce_motion();
        if self.state.reduce_motion != reduce_motion {
            self.state.reduce_motion = reduce_motion;
            self.mode_highlight.set_reduce_motion(reduce_motion);
            self.notify_animations(cx);
        }
        if self.wave_visibility.is_none() {
            let wave = self.pixel_wave.downgrade();
            let owner = cx.weak_entity();
            self.wave_visibility = Some(window.observe_window_visibility(
                move |visibility, _window, cx| {
                    drop(owner.update(cx, |shell, cx| {
                        if visibility.is_visible() {
                            cx.notify();
                        } else {
                            shell.clock.update(cx, |clock, _| clock.hide());
                        }
                    }));
                    drop(wave.update(cx, |wave, cx| {
                        wave.set_window_visible(visibility.is_visible(), cx);
                    }));
                },
            ));
        }
        let window_visible = window.is_visible();
        self.pixel_wave.update(cx, |wave, cx| {
            wave.set_window_visible(window_visible, cx);
            wave.set_page_visible(self.state.route == NavRoute::Workspace, cx);
        });

        let now = cx.background_executor().now();
        self.state.drift_count = self.files_view.read(cx).drift_count();
        let editor = self.settings_page.read(cx).editor();
        self.files_view.update(cx, |view, cx| {
            view.set_reduce_motion(self.state.reduce_motion, cx);
            view.set_editor(editor.clone());
        });
        self.effective_view.update(cx, |view, _| {
            view.set_reduce_motion(self.state.reduce_motion);
            view.set_editor(editor.clone());
        });

        let lineups_visible = self.state.route == NavRoute::Lineups;
        self.lineups.set_page_visible(lineups_visible, cx);
        let title_bar = TitleBar::new(window, cx);
        let new_session_active = self.state.route == NavRoute::Workspace
            && self.workspace_shell.model.active() == Some(&Tab::NewSession);
        self.set_new_session_page_visible(new_session_active);
        if self.state.route != NavRoute::Settings && self.settings_page.read(cx).has_notice() {
            self.settings_page
                .update(cx, |page, _| page.leave_settings());
        }
        let sidebar_style = gpui::StyleRefinement::default()
            .relative()
            .w(unit(layout::SIDEBAR_WIDTH))
            .h_full()
            .flex_shrink_0();
        let sidebar = self.sidebar.clone().cached(sidebar_style);
        self.refresh_island(cx);
        let main_panel = self.render_main_panel(window, cx, now);
        let right_panel = self.render_right_panel(window, cx, now);
        if !self.state.reduce_motion
            && matches!(self.state.route, NavRoute::AgentConfig(_))
            && self.mode_highlight.active_at(now)
        {
            crate::ui::next_motion_frame(window);
        }
        let updated = self
            .ticket_details
            .target()
            .and_then(|(_, id, _, _)| self.workspace_shell.model.session(id))
            .and_then(|session| session.progress.as_ref()?.github.last_updated_ms);
        self.clock.update(cx, |clock, cx| {
            if window_visible {
                clock.show(now, self.sync.next_change(now), updated, cx);
            } else {
                clock.hide();
            }
        });
        let palette = Layer::Palette.raise(self.palette_view.clone().cached(overlay_style()));
        let content = title_bar.content(main_panel, right_panel, window, cx);
        crate::theme::typography(crate::theme::TextRole::Body)
            .id("zaino-shell-root")
            .track_focus(&self.root_focus)
            .tab_group()
            .relative()
            .size_full()
            .font_family(self.fonts.ui.clone())
            .bg(colors::BG_WINDOW.to_hsla())
            .text_color(colors::TEXT.to_hsla())
            .flex()
            .flex_row()
            .on_action(cx.listener(|shell, _: &FocusNext, window, cx| {
                if shell.pin_dialog.is_some() || shell.hold_delete_dialog.is_some() {
                    return;
                }
                if shell.palette.is_open() {
                    window.focus(&shell.palette.focus, cx);
                } else if shell.packages.read(cx).focus.footer_last.is_focused(window) {
                    let repo = shell.packages.read(cx).focus.dialog_repo.clone();
                    window.focus(&repo, cx);
                } else {
                    window.focus_next(cx);
                }
            }))
            .on_action(cx.listener(|shell, _: &FocusPrev, window, cx| {
                if shell.pin_dialog.is_some() || shell.hold_delete_dialog.is_some() {
                    return;
                }
                if shell.palette.is_open() {
                    window.focus(&shell.palette.focus, cx);
                } else if shell.packages.read(cx).focus.dialog_repo.is_focused(window) {
                    let last = shell.packages.read(cx).focus.footer_last.clone();
                    window.focus(&last, cx);
                } else {
                    window.focus_prev(cx);
                }
            }))
            .child(sidebar)
            .child(content)
            .children(title_bar.resize_handles(window))
            .child(Layer::Overlay.raise(self.sync_popover_view.clone().cached(overlay_style())))
            .child(Layer::Overlay.raise(self.context_menu_view.clone().cached(overlay_style())))
            .child(Layer::Overlay.raise(self.ticket_details_view.clone().cached(overlay_style())))
            .child(Layer::Overlay.raise(self.package_dialog_view.clone().cached(overlay_style())))
            .child(Layer::Overlay.raise(self.pin_view.clone().cached(overlay_style())))
            // The palette stays above the deferred popovers of a page.
            .child(palette)
            .into_any_element()
    }
}

impl ZainoShell {
    fn notify_animations(&self, cx: &mut Context<Self>) {
        self.thinking.update(cx, |_, cx| cx.notify());
        self.lineups.refresh_orb(cx);
        self.sync_pulse.update(cx, |_, cx| cx.notify());
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.notify_pulses(cx));
        self.pixel_wave.update(cx, |_, cx| cx.notify());
        let bar = self
            .files_view
            .read_with(cx, |view, _| view.pixel_bar_entity());
        bar.update(cx, |_, cx| cx.notify());
    }

    fn render_overlays(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let syncing = matches!(*self.state.sync, SyncBadge::Syncing);
        let mut overlays = self.sidebar.read(cx).overlays(syncing, cx);
        if let Some(overlay) = self.render_lineups_overlay(cx) {
            overlays.push(overlay.into_any_element());
        }
        if self.connection.is_connected()
            && matches!(
                self.state.route,
                NavRoute::AgentConfig(AgentConfigMode::Files)
            )
        {
            let visible = self
                .files_view
                .read_with(cx, |view, _| view.pixel_bar_visible());
            if visible {
                let (bar, slot) = self
                    .files_view
                    .read_with(cx, |view, _| view.pixel_bar_overlay());
                if let Some(overlay) = overlay_entity(&slot, bar) {
                    overlays.push(overlay);
                }
            }
        }
        if let Some(overlay) = self.render_thinking_overlay(cx) {
            overlays.push(overlay.into_any_element());
        }
        if self.pixel_wave.read(cx).overlay_active()
            && let Some(overlay) = overlay_entity(&self.wave_bounds, self.pixel_wave.clone())
        {
            overlays.push(overlay);
        }
        if let Some(dialog) = &self.hold_delete_dialog {
            overlays.push(
                Layer::Overlay
                    .raise(
                        div()
                            .absolute()
                            .inset_0()
                            .child(dialog.clone().cached(overlay_fill())),
                    )
                    .into_any_element(),
            );
        }
        overlays
    }
}

fn overlay_entity<T: Render + 'static>(
    slot: &AnimationSlot,
    view: Entity<T>,
) -> Option<AnyElement> {
    let element = view.cached(overlay_fill()).into_any_element();
    crate::ui::animation_slot::overlay(slot, || element).map(IntoElement::into_any_element)
}

struct ShellView {
    shell: WeakEntity<ZainoShell>,
}

impl Render for ShellView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shell) = self.shell.upgrade() else {
            return div().into_any_element();
        };
        shell.update(cx, |shell, cx| {
            crate::ui::count_render!(crate::ui::redraw_budget::View::Shell);
            shell.render_body(window, cx)
        })
    }
}

struct OverlayWake;

impl Render for OverlayWake {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl Render for ZainoShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(remote) = &self.selected_remote {
            self.clock.update(cx, |clock, _| clock.hide());
            return div().size_full().child(remote.clone()).into_any_element();
        }
        let overlays = self.render_overlays(cx);
        // The overlays are siblings of the shell, so its keys and text style are set here.
        crate::theme::typography(crate::theme::TextRole::Body)
            .relative()
            .size_full()
            .flex()
            .font_family(self.fonts.ui.clone())
            .text_color(colors::TEXT.to_hsla())
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                let modifiers = key.modifiers;
                if !(modifiers.control || modifiers.platform) || modifiers.alt || modifiers.function
                {
                    return;
                }
                let current = this.settings_page.read(cx).ui_scale();
                let scale = match key.key_char.as_deref().unwrap_or(&key.key) {
                    "+" | "=" => current.step(true),
                    "-" => current.step(false),
                    "0" => crate::model::settings::UiScale::default(),
                    _ => return,
                };
                window.prevent_default();
                cx.stop_propagation();
                this.settings_page
                    .update(cx, |page, cx| page.set_ui_scale(scale, cx));
            }))
            .on_key_down(cx.listener(Self::handle_key_down))
            .child(self.shell_view.clone().cached(overlay_fill()))
            .child(self.wake.clone())
            .children(overlays)
            .child(crate::ui::text_input::caret_layer(window, cx))
            .into_any_element()
    }
}

/// A page view that renders again only when it changes.
fn cached_page<T: Render>(view: Entity<T>) -> gpui::Div {
    div().size_full().child(view.cached(overlay_fill()))
}

fn overlay_style() -> gpui::StyleRefinement {
    gpui::StyleRefinement::default().absolute().inset_0()
}

fn mode_switch_cell(
    id: &'static str,
    label: &'static str,
    width: f32,
    active: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let mut cell = div()
        .id(id)
        .debug_selector(|| id.into())
        .w(unit(width))
        .h(unit(SEGMENT_HEIGHT))
        .flex_shrink_0()
        .rounded(unit(SEGMENT_RADIUS))
        .flex()
        .items_center()
        .justify_center()
        .whitespace_nowrap()
        .text_size(unit(11.5))
        .text_color(if active {
            colors::TEXT.to_hsla()
        } else {
            colors::TEXT_3.to_hsla()
        })
        .cursor_pointer()
        .keyboard_control()
        .on_click(on_click)
        .child(label);
    if !active {
        cell = cell.hover(|style| style.bg(colors::BG_HOVER.to_hsla()));
    }
    cell
}

#[cfg(test)]
#[path = "../../tests/unit/window_fit.rs"]
mod window_fit_tests;
