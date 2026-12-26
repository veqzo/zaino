//! Shell bounds and keyboard focus checks for the Client UI scale.

use super::demo;
use crate::ui::test_frames::DrawnBounds as _;
use gpui::TestBackgroundExecutorExt as _;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Bounds, Entity, TestAppContext, VisualTestContext, point, px, size};
use zaino_protocol::HarnessKind;

use super::ZainoShell;
use crate::assets::FontFamilies;
use crate::daemon_client::{DaemonClient as _, MockDaemonClient};
use crate::model::AgentConfigMode;
use crate::model::NavRoute;
use crate::model::settings::UiScale;
use crate::model::workspaces::Tab;
use crate::ui::title_bar::TitleBarOs;

const WINDOW_WIDTH: f32 = 1280.0;
const WINDOW_HEIGHT: f32 = 800.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Session,
    NewSession,
    Lineups,
    AgentConfig,
    Effective,
    Settings,
    Packages,
    Diff,
}

impl Page {
    const ALL: [Self; 8] = [
        Self::Session,
        Self::NewSession,
        Self::Lineups,
        Self::AgentConfig,
        Self::Effective,
        Self::Settings,
        Self::Packages,
        Self::Diff,
    ];

    const fn controls(self) -> &'static [&'static str] {
        match self {
            Self::Session => &[
                "session-archive",
                "composer-branch-chip",
                "session-progress-pill",
                "session-select-Model",
                "session-select-Mode",
                "session-role",
                "session-composer-box",
                "session-cancel",
            ],
            Self::NewSession => &[
                "new-session-title",
                "new-workspace",
                "new-lineup",
                "new-prompt",
                "start-session",
            ],
            Self::Lineups => &["lineup-title", "lineup-switch", "lineup-card"],
            Self::AgentConfig => &[
                "file-row-skills/auth-oauth-pkce/SKILL.md",
                "open-in-editor",
                "drift-card",
                "drift-regenerate",
                "drift-adopt",
                "drift-adopt-into-source",
            ],
            Self::Effective => &[
                "effective-controls",
                "effective-directory",
                "effective-role",
                "effective-summary",
            ],
            Self::Settings => &[
                "settings-machine",
                "ui-scale-100",
                "ui-scale-125",
                "ui-scale-150",
            ],
            Self::Packages => &[
                "packages-title",
                "packages-add",
                "packages-card-0",
                "packages-skill-0-0",
                "packages-remove-0",
            ],
            Self::Diff => &["diff-header", "diff-badge", "diff-basename", "diff-editor"],
        }
    }

    /// Maps each page to its focus-cycle test so a new variant fails to compile
    /// until a test covers it.
    fn focus_cycle_test(self) -> fn() {
        match self {
            Self::Session => keyboard_focus_scrolls_session_controls_into_view_at_150_percent,
            Self::NewSession => {
                keyboard_focus_scrolls_new_session_controls_into_view_at_150_percent
            }
            Self::Lineups => keyboard_focus_scrolls_lineups_controls_into_view_at_150_percent,
            Self::AgentConfig => {
                keyboard_focus_scrolls_agent_config_controls_into_view_at_150_percent
            }
            Self::Effective => keyboard_focus_scrolls_effective_controls_into_view_at_150_percent,
            Self::Settings => keyboard_focus_scrolls_settings_controls_into_view_at_150_percent,
            Self::Packages => keyboard_focus_scrolls_packages_controls_into_view_at_150_percent,
            Self::Diff => keyboard_focus_scrolls_diff_controls_into_view_at_150_percent,
        }
    }
}

struct Fixture {
    runtime: Arc<tokio::runtime::Runtime>,
    client: Arc<MockDaemonClient>,
    shell: Entity<ZainoShell>,
    view: VisualTestContext,
    session: String,
}

impl Fixture {
    fn new(app: &mut TestAppContext) -> anyhow::Result<Self> {
        Self::with(app, |_| {})
    }

    fn with(
        app: &mut TestAppContext,
        configure: impl FnOnce(&Arc<MockDaemonClient>),
    ) -> anyhow::Result<Self> {
        let runtime = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?,
        );
        let client = Arc::new(MockDaemonClient::new());
        let (session, _) = runtime.block_on(demo::populate(&client))?;
        configure(&client);
        client.set_suggestions(zaino_protocol::DirectoriesSuggestResult {
            directories: vec![zaino_protocol::SuggestedDirectory {
                path: "/demo/zaino".into(),
                name: "zaino".into(),
                origin: zaino_protocol::DirectoryOrigin::Recent,
            }],
        });
        let mut init = runtime.block_on(client.initialize())?;
        init.capabilities.usage = true;
        init.capabilities.supported_harnesses = HarnessKind::ALL.into();
        init.machine = Some("local".into());
        app.update(|cx| cx.set_global(TitleBarOs::Windows));
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        let runtime_for_view = Arc::clone(&runtime);
        let client_for_view = Arc::clone(&client);
        let (shell, view) = app.add_window_view(|_, cx| {
            ZainoShell::new_with_client(runtime_for_view, fonts, client_for_view, init, cx)
        });
        view.simulate_resize(size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT))); // fixed-px: test window size
        let mut fixture = Self {
            runtime,
            client,
            shell,
            view,
            session,
        };
        fixture.wait_until("demo session", |fixture| {
            fixture.shell.read_with(&fixture.view, |shell, _| {
                shell.connection.is_connected()
                    && shell
                        .workspace_shell
                        .model
                        .session(&fixture.session)
                        .is_some()
            })
        });
        fixture.set_scale(UiScale::Largest);
        Ok(fixture)
    }

    fn settle(&mut self) {
        self.view.run_until_parked_with_frame();
        self.runtime
            .block_on(async { tokio::time::sleep(Duration::from_millis(12)).await });
        self.view.run_until_parked_with_frame();
        self.view
            .background_executor()
            .advance_clock(Duration::from_millis(320));
        self.view.run_until_parked_with_frame();
    }

    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn wait_until(&mut self, label: &str, mut ready: impl FnMut(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            self.view.run_until_parked_with_frame();
            if ready(self) {
                return;
            }
            assert!(Instant::now() < deadline, "Timed out waiting for {label}");
            self.runtime
                .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
        }
    }

    #[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
    fn wait(&mut self, selector: &'static str) -> Bounds<gpui::Pixels> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            self.view.run_until_parked_with_frame();
            if let Some(bounds) = self.view.drawn_bounds(selector) {
                return bounds;
            }
            assert!(Instant::now() < deadline, "Missing {selector}");
            self.runtime
                .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
        }
    }

    fn set_scale(&mut self, scale: UiScale) {
        self.shell.update(&mut self.view, |shell, cx| {
            shell
                .settings_page
                .update(cx, |page, cx| page.set_ui_scale(scale, cx));
            cx.notify();
        });
        self.settle();
    }

    fn scroll(&mut self, position: gpui::Point<gpui::Pixels>, delta: gpui::Point<gpui::Pixels>) {
        self.view.simulate_event(gpui::ScrollEvent {
            position,
            delta: gpui::ScrollDelta::Pixels(delta),
            ..Default::default()
        });
        self.settle();
    }

    fn open_right_panel(&mut self) {
        self.shell.update(&mut self.view, |shell, cx| {
            shell.open_effective_panel(cx);
            cx.notify();
        });
        self.settle();
    }

    fn enter_long_workspace_path(&mut self, path: &str) {
        let main = self.wait("main-panel");
        let field = self.wait("settings-new-workspace");
        let delta = main.center().y - field.top();
        self.scroll(main.center(), point(px(0.0), delta));
        let field = self.wait("settings-new-workspace");
        self.view
            .simulate_click(field.center(), gpui::Modifiers::default());
        self.view.simulate_input(path);
        self.settle();
        self.view.simulate_keystrokes("enter");
        self.wait("workspace-confirm-card");
        self.settle();
    }

    fn show(&mut self, page: Page) {
        match page {
            Page::Session => {
                let session = self.session.clone();
                self.shell.update(&mut self.view, |shell, cx| {
                    shell.state.navigate(NavRoute::Workspace);
                    shell.change_workspace_tabs(cx, |model| model.open_session(&session, false));
                    cx.notify();
                });
                self.wait("session-composer-box");
            }
            Page::NewSession => {
                self.shell.update(&mut self.view, |shell, cx| {
                    shell.state.navigate(NavRoute::Workspace);
                    shell.change_workspace_tabs(cx, |model| model.open(Tab::NewSession));
                    shell.sync_new_session(cx);
                    cx.notify();
                });
                self.wait("new-session-column");
            }
            Page::Lineups => {
                self.shell.update(&mut self.view, |shell, cx| {
                    shell.state.navigate(NavRoute::Lineups);
                    shell.update_lineups(None, cx);
                    cx.notify();
                });
                self.wait("lineup-card");
            }
            Page::AgentConfig => {
                self.shell.update(&mut self.view, |shell, cx| {
                    shell
                        .state
                        .navigate(NavRoute::AgentConfig(AgentConfigMode::Files));
                    shell.open_store_file("skills/auth-oauth-pkce/SKILL.md", cx);
                    cx.notify();
                });
                self.wait("drift-card");
                self.wait("open-in-editor");
            }
            Page::Effective => {
                self.shell.update(&mut self.view, |shell, cx| {
                    shell
                        .state
                        .navigate(NavRoute::AgentConfig(AgentConfigMode::Effective));
                    shell
                        .effective_view
                        .update(cx, crate::ui::views::EffectiveConfigView::refresh);
                    cx.notify();
                });
                self.wait("effective-summary");
            }
            Page::Settings => {
                self.shell.update(&mut self.view, |shell, cx| {
                    shell.state.navigate(NavRoute::Settings);
                    cx.notify();
                });
                self.wait("settings-panel");
            }
            Page::Packages => {
                self.shell.update(&mut self.view, |shell, cx| {
                    shell.state.navigate(NavRoute::SkillPackages);
                    shell.reload_skill_packages(cx);
                    cx.notify();
                });
                self.wait("packages-card-0");
            }
            Page::Diff => {
                let session = self.session.clone();
                let path = demo::FILE.to_owned();
                self.shell.update(&mut self.view, |shell, cx| {
                    shell.state.navigate(NavRoute::Workspace);
                    shell.change_workspace_tabs(cx, |model| {
                        model.open_session(&session, false);
                        model.open(Tab::Diff { session, path })
                    });
                    cx.notify();
                });
                self.wait("diff-header");
            }
        }
        self.settle();
    }

    fn focus_root(&mut self) {
        self.view.update(|window, cx| {
            self.shell.update(cx, |shell, cx| {
                window.focus(&shell.root_focus, cx);
            });
        });
        self.view.run_until_parked_with_frame();
    }

    fn check_focus_cycle(&mut self, page: Page) {
        self.show(page);
        self.focus_root();
        let mut first_focus = None;
        let mut focused_controls = 0;
        for _ in 0..300 {
            self.view.simulate_keystrokes("tab");
            self.view.run_until_parked_with_frame();
            let focused = self.view.update(|window, cx| window.focused(cx));
            if focused.as_ref().is_some_and(|focused| {
                first_focus
                    .as_ref()
                    .is_some_and(|first: &gpui::FocusHandle| first == focused)
            }) {
                break;
            }
            if first_focus.is_none() {
                first_focus = focused;
            }
            if let Some(bounds) = crate::ui::focus_scroll::any_bounds() {
                let clip = crate::ui::focus_scroll::clip();
                assert!(
                    clip.is_some_and(|clip| inside(bounds, clip))
                        && inside(bounds, window_bounds()),
                    "{page:?} focused control is cut off: {bounds:?} in {clip:?}"
                );
                focused_controls += 1;
            }
        }
        assert!(
            focused_controls > 3,
            "{page:?} did not cycle through its controls"
        );
    }
}

fn footer_selectors() -> [&'static str; 2] {
    ["nav-sync-row", "nav-settings"]
}

#[gpui::test]
fn sidebar_sections_fit_and_scroll_at_minimum_window_size(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).unwrap();
    fixture.view.simulate_resize(size(px(640.0), px(480.0))); // fixed-px: minimum window size
    fixture.wait("usage-sidebar");
    fixture.wait("workspaces-daemon-count-1 DAEMON");
    let workspaces: Vec<String> = fixture.shell.read_with(&fixture.view, |shell, _| {
        shell
            .workspace_shell
            .model
            .workspaces()
            .iter()
            .map(|workspace| workspace.id.clone())
            .collect()
    });
    assert!(workspaces.len() > 1, "the fixture has several Workspaces");
    let last: &'static str = format!("workspace-{}", workspaces[workspaces.len() - 1]).leak();
    let window = Bounds::new(
        point(px(0.0), px(0.0)),
        size(px(640.0), px(480.0)), // fixed-px: minimum window size
    );
    let sections = [
        "sidebar-brand",
        "new-session-tab",
        "nav-search",
        "nav-agent-config",
        "nav-skill-packages",
        "nav-lineups",
        "workspaces-header",
        "usage-sidebar",
        "nav-sync-row",
        "nav-settings",
    ];
    for scale in [
        UiScale::Normal,
        UiScale::Medium,
        UiScale::Large,
        UiScale::Largest,
    ] {
        fixture.set_scale(scale);
        fixture.settle();
        fixture.wait("usage-sidebar");
        let bounds: Vec<_> = sections
            .iter()
            .filter(|selector| !footer_selectors().contains(selector))
            .map(|selector| (*selector, fixture.wait(selector)))
            .collect();
        for (index, (name, a)) in bounds.iter().enumerate() {
            for (other, b) in &bounds[index + 1..] {
                assert!(
                    !overlaps(*a, *b),
                    "{name} overlaps {other} at {}%: {a:?} / {b:?}",
                    scale as u8
                );
            }
        }
        let sync = fixture.wait("nav-sync-row");
        let settings = fixture.wait("nav-settings");
        assert!(
            !overlaps(sync, settings),
            "the footer rows overlap at {}%: {sync:?} / {settings:?}",
            scale as u8
        );
        for selector in footer_selectors() {
            let footer = fixture.wait(selector);
            assert!(
                inside(footer, window),
                "{selector} is cut off at {}%: {footer:?}",
                scale as u8
            );
        }
        let footer_top = fixture.wait("nav-sync-row").top();
        let mut visible = false;
        for _ in 0..100 {
            if let Some(row) = fixture.view.debug_bounds(last)
                && row.top() >= px(0.0)
                && row.bottom() <= footer_top - px(1.0)
            {
                visible = true;
                break;
            }
            fixture.scroll(
                point(px(120.0), px(200.0)), // fixed-px: sidebar centre at minimum size
                point(px(0.0), px(-80.0)),   // fixed-px: wheel step
            );
        }
        assert!(
            visible,
            "the last Workspace is not reachable by scroll at {}%: {:?}",
            scale as u8,
            fixture.view.debug_bounds(last)
        );
    }
}

fn overlaps(a: Bounds<gpui::Pixels>, b: Bounds<gpui::Pixels>) -> bool {
    let tolerance = px(1.0);
    a.left() < b.right() - tolerance
        && b.left() < a.right() - tolerance
        && a.top() < b.bottom() - tolerance
        && b.top() < a.bottom() - tolerance
}

fn inside(inner: Bounds<gpui::Pixels>, outer: Bounds<gpui::Pixels>) -> bool {
    let tolerance = px(1.0);
    inner.left() >= outer.left() - tolerance
        && inner.right() <= outer.right() + tolerance
        && inner.top() >= outer.top() - tolerance
        && inner.bottom() <= outer.bottom() + tolerance
}

fn inside_horizontally(inner: Bounds<gpui::Pixels>, outer: Bounds<gpui::Pixels>) -> bool {
    let tolerance = px(1.0);
    inner.left() >= outer.left() - tolerance && inner.right() <= outer.right() + tolerance
}

fn window_bounds() -> Bounds<gpui::Pixels> {
    Bounds::new(
        point(px(0.0), px(0.0)),
        size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT)), // fixed-px: test window size
    )
}

#[gpui::test]
fn scaled_main_controls_fit_page_content(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).unwrap();
    for scale in [UiScale::Large, UiScale::Largest] {
        fixture.set_scale(scale);
        for selector in [
            "new-session-tab",
            "nav-search",
            "nav-agent-config",
            "nav-skill-packages",
            "nav-lineups",
            "nav-sync-row",
            "nav-settings",
        ] {
            let bounds = fixture.wait(selector);
            assert!(
                inside(bounds, window_bounds()),
                "{} at {}%: {bounds:?}",
                selector,
                scale as u8
            );
        }
        for page in Page::ALL {
            fixture.show(page);
            let content = if page == Page::Settings {
                fixture.wait("settings-content")
            } else {
                fixture.wait("scaled-page-content")
            };
            for selector in page.controls() {
                let bounds = fixture.wait(selector);
                assert!(
                    inside(bounds, content),
                    "{page:?} control {selector} at {}% is outside the scaled page: {bounds:?} not in {content:?}",
                    scale as u8
                );
            }
        }
    }
}

#[gpui::test]
fn lineup_rows_keep_the_harness_name_readable_at_150_percent(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).unwrap();
    fixture.show(Page::Lineups);
    let harness = fixture.wait("lineup-role-harness-planner");
    let name = fixture.wait("lineup-role-name-planner");
    assert!(
        harness.size.width >= name.size.width * 0.5,
        "Harness name is cut to {:?}",
        harness.size.width
    );
}

fn check_page_focus_cycle(app: &mut TestAppContext, page: Page) -> anyhow::Result<()> {
    let mut fixture = Fixture::new(app)?;
    fixture.set_scale(UiScale::Largest);
    fixture.check_focus_cycle(page);
    Ok(())
}

#[test]
fn every_page_has_a_focus_cycle_test() {
    for page in Page::ALL {
        let _test: fn() = page.focus_cycle_test();
    }
}

#[gpui::test]
fn keyboard_focus_scrolls_session_controls_into_view_at_150_percent(app: &mut TestAppContext) {
    check_page_focus_cycle(app, Page::Session).unwrap();
}

#[gpui::test]
fn keyboard_focus_scrolls_new_session_controls_into_view_at_150_percent(app: &mut TestAppContext) {
    check_page_focus_cycle(app, Page::NewSession).unwrap();
}

#[gpui::test]
fn keyboard_focus_scrolls_lineups_controls_into_view_at_150_percent(app: &mut TestAppContext) {
    check_page_focus_cycle(app, Page::Lineups).unwrap();
}

#[gpui::test]
fn keyboard_focus_scrolls_agent_config_controls_into_view_at_150_percent(app: &mut TestAppContext) {
    check_page_focus_cycle(app, Page::AgentConfig).unwrap();
}

#[gpui::test]
fn keyboard_focus_scrolls_effective_controls_into_view_at_150_percent(app: &mut TestAppContext) {
    check_page_focus_cycle(app, Page::Effective).unwrap();
}

#[gpui::test]
fn keyboard_focus_scrolls_settings_controls_into_view_at_150_percent(app: &mut TestAppContext) {
    check_page_focus_cycle(app, Page::Settings).unwrap();
}

#[gpui::test]
fn keyboard_focus_scrolls_packages_controls_into_view_at_150_percent(app: &mut TestAppContext) {
    check_page_focus_cycle(app, Page::Packages).unwrap();
}

#[gpui::test]
fn keyboard_focus_scrolls_diff_controls_into_view_at_150_percent(app: &mut TestAppContext) {
    check_page_focus_cycle(app, Page::Diff).unwrap();
}

#[gpui::test]
fn keyboard_focus_scrolls_settings_controls_into_view_at_125_percent_and_with_panel(
    app: &mut TestAppContext,
) {
    let mut fixture = Fixture::new(app).unwrap();
    fixture.set_scale(UiScale::Large);
    fixture.check_focus_cycle(Page::Settings);
    fixture.show(Page::Session);
    fixture.open_right_panel();
    fixture.check_focus_cycle(Page::Settings);
}

#[gpui::test]
fn dialogs_and_popovers_stay_inside_window_at_150_percent(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).unwrap();
    fixture.set_scale(UiScale::Largest);

    let sidebar = fixture.wait("usage-sidebar");
    if sidebar.bottom() > window_bounds().bottom() {
        let delta = window_bounds().bottom() - sidebar.bottom() - px(48.0); // fixed-px: test scroll offset
        fixture.scroll(
            point(sidebar.center().x, px(WINDOW_HEIGHT * 0.5)), // fixed-px: test scroll origin
            point(px(0.0), delta),
        );
    }
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.usage.pins_open = true;
        cx.notify();
    });
    fixture.settle();
    for harness in HarnessKind::ALL {
        let selector = harness.as_str();
        assert!(inside(fixture.wait(selector), window_bounds()));
    }
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.usage.pins_open = false;
        cx.notify();
    });

    let session = fixture.session.clone();
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.state.navigate(NavRoute::Workspace);
        shell.change_workspace_tabs(cx, |model| model.open_session(&session, false));
        if let Some(current) = shell.workspace_shell.model.session(&session) {
            let mut dto = (**current).clone();
            dto.progress = Some(zaino_protocol::SessionProgress {
                binding: Some(zaino_protocol::TicketBinding {
                    repo: "octo/zaino".into(),
                    number: 42,
                    source: zaino_protocol::BindingSource::Branch,
                }),
                pinned: true,
                ..Default::default()
            });
            shell.workspace_shell.model.refresh_session(dto);
        }
        cx.notify();
    });
    fixture.settle();

    fixture.view.update(|window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            shell.open_context_menu(&session, Some(point(px(160.), px(190.))), window, cx); // fixed-px: pointer position
        });
    });
    fixture.settle();
    for selector in [
        "session-context-menu",
        "context-menu-open",
        "context-menu-refresh",
        "context-menu-archive",
    ] {
        assert!(
            inside(fixture.wait(selector), window_bounds()),
            "{selector}"
        );
    }
    fixture.view.update(|window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            shell.close_context_menu(window, cx);
            shell.open_ticket_details(
                &session,
                crate::ui::views::ticket_details::TicketDetailsAnchor::Pill,
                point(px(720.), px(640.)), // fixed-px: pointer position
                window,
                cx,
            );
        });
    });
    fixture.settle();
    for selector in ["ticket-details", "ticket-details-open-github"] {
        assert!(
            inside(fixture.wait(selector), window_bounds()),
            "{selector}"
        );
    }
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.ticket_details.close();
        cx.notify();
    });

    fixture.view.update(|window, cx| {
        fixture
            .shell
            .update(cx, |shell, cx| shell.toggle_palette(window, cx));
    });
    fixture.settle();
    for selector in ["palette-item-0", "palette-item-6"] {
        assert!(
            inside(fixture.wait(selector), window_bounds()),
            "{selector}"
        );
    }
    fixture.view.update(|window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            shell.close_palette(window, cx);
        });
    });

    fixture.view.update(|window, cx| {
        fixture
            .shell
            .update(cx, |shell, cx| shell.open_pin(&session, window, cx));
    });
    fixture.settle();
    assert!(inside(fixture.wait("ticket-pin-input"), window_bounds()));
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.pin_view.update(cx, super::ticket_pin::PinView::close);
        cx.notify();
    });

    let fonts = fixture
        .shell
        .read_with(&fixture.view, |shell, _| shell.fonts.clone());
    let dialog = fixture.view.update(|_, cx| {
        cx.new(|cx| {
            crate::ui::hold_delete::HoldDeleteDialog::new(
                crate::ui::hold_delete::HoldDeleteProps {
                    title: "Delete worktree".into(),
                    explanation:
                        "This removes zaino-wt-login and its 2 sessions. It can’t be undone."
                            .into(),
                    item_name: "zaino-wt-login".into(),
                    branch: "feat/pkce-login".into(),
                },
                fonts,
                |_, _| {},
                cx,
            )
        })
    });
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.hold_delete_dialog = Some(dialog);
        cx.notify();
    });
    fixture.settle();
    for selector in [
        "hold-delete-dialog",
        "hold-delete-button",
        "hold-delete-hint",
    ] {
        assert!(
            inside(fixture.wait(selector), window_bounds()),
            "{selector}"
        );
    }
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.hold_delete_dialog = None;
        cx.notify();
    });

    fixture
        .client
        .set_discover_result(Ok(zaino_protocol::PackagesDiscoverResult {
            repo: "https://github.com/acme/plugins.git".into(),
            commit: "abcdef1234567890".into(),
            skills: (0..12)
                .map(|index| zaino_protocol::DiscoveredSkillDto {
                    name: format!("skill-{index:02}"),
                    rel_path: format!("skills/skill-{index:02}"),
                    license: Some("MIT".into()),
                })
                .collect(),
        }));
    fixture.show(Page::Packages);
    fixture.view.update(|window, cx| {
        fixture.shell.update(cx, |shell, cx| {
            shell
                .packages
                .update(cx, |page, cx| page.packages_open_dialog(window, cx));
        });
    });
    fixture.settle();
    for selector in [
        "add-package-repo",
        "add-package-ref",
        "add-package-find",
        "add-package-cancel",
    ] {
        assert!(
            inside(fixture.wait(selector), window_bounds()),
            "{selector}"
        );
    }
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.packages.update(cx, |page, cx| {
            page.packages_set_text(
                crate::ui::views::skill_packages::DialogField::Repo,
                "https://github.com/acme/plugins.git".to_owned(),
                cx,
            );
        });
        shell
            .packages
            .update(cx, super::packages::SkillPackagesPage::packages_discover);
    });
    fixture.wait_until("add package discovery", |fixture| {
        matches!(
            fixture.shell.read_with(&fixture.view, |shell, cx| shell
                .packages
                .read(cx)
                .model
                .add_dialog
                .as_ref()
                .map(|dialog| dialog.phase.clone())),
            Some(crate::model::AddDialogPhase::Discovered { .. })
        )
    });
    fixture.settle();
    assert!(inside(fixture.wait("add-package-repo"), window_bounds()));
    assert!(inside(fixture.wait("add-package-skill-0"), window_bounds()));
    assert!(fixture.view.drawn_bounds("add-package-skill-11").is_some());
    let inside_dialog = fixture.wait("add-package-skill-0");
    fixture.view.update(|window, cx| {
        window.dispatch_event(
            gpui::PlatformInput::Scroll(gpui::ScrollEvent {
                position: inside_dialog.center(),
                delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-2000.))), // fixed-px: wheel delta
                ..Default::default()
            }),
            cx,
        );
    });
    fixture.settle();
    for selector in ["add-package-cancel", "add-package-add-disabled"] {
        assert!(
            inside(fixture.wait(selector), window_bounds()),
            "{selector}"
        );
    }
    fixture.shell.update(&mut fixture.view, |shell, cx| {
        shell.packages.update(
            cx,
            super::packages::SkillPackagesPage::packages_close_dialog,
        );
        cx.notify();
    });

    fixture.show(Page::NewSession);
    let content = fixture.wait("scaled-page-content");
    let workspace_trigger = fixture.wait("new-workspace");
    fixture
        .view
        .simulate_click(workspace_trigger.center(), gpui::Modifiers::default());
    fixture.settle();
    assert!(inside(fixture.wait("new-workspace-popover"), content));
    let id = fixture.shell.read_with(&fixture.view, |shell, _| {
        shell.workspace_shell.model.workspaces()[0].id.clone()
    });
    let option: &'static str = format!("choose-{id}").leak();
    assert!(inside(fixture.wait(option), content), "{option}");
    fixture.view.simulate_keystrokes("escape");
    fixture.settle();
    assert!(fixture.view.drawn_bounds("new-workspace-popover").is_none());

    let lineup_trigger = fixture.wait("new-lineup");
    fixture
        .view
        .simulate_click(lineup_trigger.center(), gpui::Modifiers::default());
    fixture.settle();
    assert!(inside(fixture.wait("new-lineup-popover"), content));
    let lineup_option: &'static str = format!("activate-{}", demo::FIRST_LINEUP).leak();
    assert!(inside(fixture.wait(lineup_option), content));
    fixture.view.simulate_keystrokes("escape");
    fixture.settle();

    let model_selector: &'static str =
        format!("new-model-{}-Opus 4.1", HarnessKind::DEFAULT.as_str()).leak();
    let model_trigger = fixture.wait(model_selector);
    fixture
        .view
        .simulate_click(model_trigger.center(), gpui::Modifiers::default());
    fixture.settle();
    assert!(inside(fixture.wait("model-override"), content));
    fixture.view.simulate_keystrokes("escape");
    fixture.settle();

    fixture.show(Page::Effective);
    let content = fixture.wait("scaled-page-content");
    let role_trigger = fixture.wait("effective-role");
    fixture
        .view
        .simulate_click(role_trigger.center(), gpui::Modifiers::default());
    fixture.settle();
    assert!(inside(
        fixture.wait("effective-role-option-Default"),
        content
    ));
    fixture.view.simulate_keystrokes("escape");
    fixture.settle();
    let directory = fixture.wait("effective-directory");
    fixture
        .view
        .simulate_click(directory.center(), gpui::Modifiers::default());
    fixture.settle();
    assert!(inside(fixture.wait("effective-suggestions"), content));
}

struct LongSettings {
    fixture: Fixture,
    managed_id: String,
    workspace_path: String,
    search_root: String,
}

fn fixture_with_long_settings(app: &mut TestAppContext) -> anyhow::Result<LongSettings> {
    let workspace_path = format!(
        "/work/{}checkout",
        "long-workspace-directory-segment/".repeat(8)
    );
    let common_dir = format!(
        "/work/{}.git",
        "long-repository-directory-segment/".repeat(8)
    );
    let search_root = format!(
        "/data/{}projects",
        "long-search-root-directory-segment/".repeat(8)
    );
    let managed = Rc::new(RefCell::new(String::new()));
    let managed_setup = Rc::clone(&managed);
    let workspace_setup = workspace_path.clone();
    let common_setup = common_dir.clone();
    let git_dir = format!("{common_dir}/worktrees/wt-demo");
    let search_root_setup = search_root.clone();
    let fixture = Fixture::with(app, move |client| {
        let workspace = client.add_managed_worktree("/work/root/wt-demo", "wt-demo", "feat/demo");
        *managed_setup.borrow_mut() = workspace.id;
        client.require_workspace_confirmation(workspace_setup, common_setup, git_dir);
        if let Some(mut settings) = client.settings() {
            settings.search_roots = vec![search_root_setup];
            client.set_settings(settings);
        }
    })?;
    Ok(LongSettings {
        fixture,
        managed_id: managed.borrow().clone(),
        workspace_path,
        search_root,
    })
}

#[gpui::test]
fn settings_fits_without_horizontal_scroll_at_150_percent(app: &mut TestAppContext) {
    let mut setup = fixture_with_long_settings(app).unwrap();
    let fixture = &mut setup.fixture;
    fixture.show(Page::Settings);
    fixture.enter_long_workspace_path(&setup.workspace_path);

    let main = fixture.wait("main-panel");
    let confirm = fixture.wait("workspace-confirm-card");
    let path = fixture.wait("workspace-confirm-path");
    assert!(
        path.left() >= confirm.left() - px(1.0) && path.right() <= confirm.right() + px(1.0),
        "long Workspace path leaves the confirm card: path {path:?}, card {confirm:?}"
    );
    let directories = fixture.wait("Directories");
    let root = fixture.wait("settings-root-path-0");
    assert!(
        root.left() >= directories.left() - px(1.0)
            && root.right() <= directories.right() + px(1.0),
        "long search root {:?} leaves its card: {root:?}, card {directories:?}",
        setup.search_root
    );
    let content = fixture.wait("scaled-page-content");
    assert!(
        content.left() >= main.left() - px(1.0) && content.right() <= main.right() + px(1.0),
        "Settings needs horizontal scroll at 150 %: content {content:?}, main {main:?}"
    );
    let archive: &'static str = format!("settings-archive-{}", setup.managed_id).leak();
    for selector in [
        "settings-save",
        "settings-restart",
        "settings-add-workspace",
        archive,
        "settings-reduce-motion",
        "settings-session-progress-sidebar",
        "settings-github-tickets-0",
        "workspace-confirm-path",
        "workspace-confirm-common-dir",
        "workspace-confirm-add",
        "workspace-confirm-cancel",
        "settings-root-path-0",
    ] {
        let bounds = fixture.wait(selector);
        assert!(
            inside_horizontally(bounds, main),
            "{selector} is cut off at 150 %: {bounds:?} in {main:?}"
        );
    }
}

#[gpui::test]
fn settings_scrolls_to_complete_right_edge_with_panel_open_at_150_percent(
    app: &mut TestAppContext,
) {
    let mut setup = fixture_with_long_settings(app).unwrap();
    let fixture = &mut setup.fixture;
    fixture.show(Page::Session);
    fixture.open_right_panel();
    fixture.show(Page::Settings);
    fixture.enter_long_workspace_path(&setup.workspace_path);

    let main = fixture.wait("main-panel");
    let content = fixture.wait("scaled-page-content");
    assert!(
        content.left() >= main.left() - px(1.0) && content.right() > main.right() + px(1.0),
        "Settings should start at the left and scroll with the panel open: content {content:?}, main {main:?}"
    );
    for selector in ["workspace-confirm-add", "workspace-confirm-cancel"] {
        let bounds = fixture.wait(selector);
        assert!(
            inside_horizontally(bounds, main),
            "{selector} is cut off at the start: {bounds:?} in {main:?}"
        );
    }
    fixture.scroll(
        main.center(),
        point(px(-4000.0), px(0.0)), // fixed-px: scroll distance
    );
    let content = fixture.wait("scaled-page-content");
    assert!(
        content.left() < main.left() - px(1.0),
        "Settings did not scroll right: content {content:?}, main {main:?}"
    );
    assert!(
        content.right() <= main.right() + px(1.0) && content.right() >= main.right() - px(1.0),
        "scroll end does not show the complete right edge: content {content:?}, main {main:?}"
    );
    let archive: &'static str = format!("settings-archive-{}", setup.managed_id).leak();
    for selector in [
        "settings-save",
        "settings-restart",
        "settings-add-workspace",
        archive,
        "settings-reduce-motion",
        "settings-session-progress-sidebar",
        "settings-github-tickets-0",
    ] {
        let bounds = fixture.wait(selector);
        assert!(
            inside_horizontally(bounds, main),
            "{selector} is not reachable at the scroll end: {bounds:?} in {main:?}"
        );
    }
    let confirm = fixture.wait("workspace-confirm-card");
    let path = fixture.wait("workspace-confirm-path");
    assert!(
        path.right() <= confirm.right() + px(1.0),
        "long Workspace path leaves the confirm card: path {path:?}, card {confirm:?}"
    );
    assert!(
        path.right() <= main.right() + px(1.0),
        "long Workspace path is cut off at the scroll end: {path:?} in {main:?}"
    );
    let directories = fixture.wait("Directories");
    let root = fixture.wait("settings-root-path-0");
    assert!(
        root.right() <= directories.right() + px(1.0),
        "long search root leaves its card: {root:?}, card {directories:?}"
    );
    assert!(
        root.right() <= main.right() + px(1.0),
        "long search root is cut off at the scroll end: {root:?} in {main:?}"
    );
}

#[gpui::test]
fn a_page_change_after_a_scroll_starts_at_the_left_edge_at_150_percent(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).unwrap();
    fixture.show(Page::Session);
    fixture.open_right_panel();
    fixture.show(Page::Settings);
    let main = fixture.wait("main-panel");
    fixture.scroll(
        main.center(),
        point(px(-4000.0), px(0.0)), // fixed-px: scroll distance
    );
    let content = fixture.wait("scaled-page-content");
    assert!(
        content.left() < main.left() - px(1.0),
        "Settings did not scroll right: content {content:?}, main {main:?}"
    );

    fixture.show(Page::NewSession);
    let main = fixture.wait("main-panel");
    let content = fixture.wait("scaled-page-content");
    assert!(
        content.left() >= main.left() - px(1.0),
        "New session opened with its left part cut off: content {content:?}, main {main:?}"
    );
    assert!(
        content.right() > main.right() + px(1.0),
        "New session should still scroll at this width: content {content:?}, main {main:?}"
    );
    let title = fixture.wait("new-session-title");
    assert!(
        title.left() >= main.left() - px(1.0),
        "New session title starts cut off: {title:?} in {main:?}"
    );

    fixture.show(Page::Settings);
    let content = fixture.wait("scaled-page-content");
    assert!(
        content.left() < main.left() - px(1.0),
        "Settings forgot its own scroll position: content {content:?}, main {main:?}"
    );
}

impl Fixture {
    /// Shell renders caused by `key`.
    fn renders_after(&mut self, key: &str) -> usize {
        let renders = |fixture: &Self| {
            fixture
                .shell
                .read_with(&fixture.view, |shell, _| shell.renders)
        };
        let before = renders(self);
        self.view.simulate_keystrokes(key);
        self.view.run_until_parked();
        renders(self) - before
    }
}

#[gpui::test]
fn a_key_that_changes_nothing_renders_nothing(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).unwrap();
    // At 100 % the composer is inside the window, so the pointer can reach it.
    fixture.set_scale(UiScale::default());
    fixture.show(Page::Session);
    fixture.focus_root();
    // The first key after the pointer switches GPUI to keyboard input, which redraws.
    fixture.view.simulate_keystrokes("f5");
    fixture.settle();
    assert_eq!(fixture.renders_after("f5"), 0, "on the shell");
    assert_eq!(fixture.renders_after("escape"), 0, "escape on the shell");

    fixture.view.simulate_keystrokes("tab");
    fixture.settle();
    assert_eq!(fixture.renders_after("f5"), 0, "on a button");

    let composer = fixture.wait("session-composer");
    fixture
        .view
        .simulate_click(composer.center(), gpui::Modifiers::default());
    fixture.view.simulate_input("text");
    fixture.view.simulate_keystrokes("end");
    fixture.settle();
    for key in ["f5", "right", "end", "delete"] {
        assert_eq!(fixture.renders_after(key), 0, "{key} in the composer");
    }
    assert!(fixture.renders_after("left") > 0, "the caret moved");
}

#[gpui::test]
fn only_typing_or_a_moved_focus_scrolls_back(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).unwrap();
    fixture.show(Page::Settings);
    let below = fixture.wait("settings-new-workspace");
    let wheel = |fixture: &mut Fixture, delta: gpui::Pixels| {
        fixture.view.simulate_event(gpui::ScrollEvent {
            position: point(px(800.0), px(400.0)), // fixed-px: pointer position
            delta: gpui::ScrollDelta::Pixels(point(gpui::Pixels::ZERO, delta)),
            ..Default::default()
        });
        fixture.settle();
    };
    // fixed-px: move the field to the middle of the test window
    wheel(&mut fixture, px(400.0) - below.top()); // fixed-px: pointer position
    let field = fixture.wait("settings-new-workspace");
    fixture
        .view
        .simulate_click(field.center(), gpui::Modifiers::default());
    fixture.view.simulate_input("/work");
    fixture.settle();
    let shown = fixture.wait("settings-new-workspace");
    wheel(&mut fixture, px(2000.0)); // fixed-px: back to the top of the page
    let away = fixture.wait("settings-new-workspace");
    assert_ne!(away, shown, "the wheel did not scroll the field away");

    fixture.view.simulate_keystrokes("f5");
    fixture.settle();
    assert_eq!(fixture.wait("settings-new-workspace"), away);

    fixture.view.simulate_input("x");
    fixture.settle();
    let back = fixture.wait("settings-new-workspace");
    assert!(
        inside(back, window_bounds()),
        "typing did not show the field: {back:?}"
    );
}
