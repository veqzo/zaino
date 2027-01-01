//! Customizable keyboard shortcuts (#471).
use super::*;
use crate::model::settings::CLIENT_SETTINGS_FILE;
use crate::ui::test_frames::DrawnBounds as _;
use crate::ui::views::SettingsPage;
use gpui::{Bounds, Pixels, VisualTestContext};
use std::time::{Duration, Instant};
use zaino_protocol::{HarnessKind, SessionCreateParams, WorkspaceAddParams};

struct Fixture {
    runtime: Arc<tokio::runtime::Runtime>,
    shell: gpui::Entity<ZainoShell>,
    view: VisualTestContext,
    session_id: String,
    _config: tempfile::TempDir,
}

impl Fixture {
    async fn with_config(app: &mut TestAppContext, config: Option<&str>) -> anyhow::Result<Self> {
        let runtime = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?,
        );
        let client = Arc::new(MockDaemonClient::new());
        let workspace = client
            .workspace_add(WorkspaceAddParams {
                path: "/work/project".into(),
                confirmed_common_dir: None,
            })
            .await?
            .workspace;
        let session = client
            .session_create(SessionCreateParams {
                workspace_id: workspace.id,
                title: Some("Review changes".into()),
                harness: HarnessKind::DEFAULT.as_str().into(),
                role: None,
                model: None,
            })
            .await?
            .session;
        let init = client.initialize().await?;
        let config_dir = tempfile::TempDir::new()?;
        let settings_path = config_dir.path().join(CLIENT_SETTINGS_FILE);
        if let Some(raw) = config {
            let raw = raw.to_owned();
            let write_path = settings_path.clone();
            runtime.block_on(async move {
                tokio::task::spawn_blocking(move || std::fs::write(write_path, raw)).await
            })??;
        }
        let runtime_for_view = Arc::clone(&runtime);
        let client_for_view = Arc::clone(&client);
        let (shell, mut view) = app.add_window_view(|_, cx| {
            let page = cx.new(|cx| {
                SettingsPage::new(
                    Arc::clone(&runtime_for_view),
                    Some(settings_path.clone()),
                    cx,
                )
            });
            let fonts = FontFamilies {
                ui: ".SystemUIFont".into(),
                mono: ".SystemUIFont".into(),
            };
            let mut shell = ZainoShell::build(runtime_for_view.clone(), fonts, page, cx);
            shell.attach_daemon(client_for_view.clone(), init.clone(), None, cx);
            shell
        });
        let shell_for_quit = shell.clone();
        view.update(|_, cx| ZainoShell::register_quit(&shell_for_quit, cx));
        let session_selector: &'static str = format!("session-{}", session.id).leak();
        let mut fixture = Self {
            runtime,
            shell,
            view,
            session_id: session.id,
            _config: config_dir,
        };
        fixture.wait_until("Client settings loaded", |fixture| {
            fixture.shell.read_with(&fixture.view, |shell, cx| {
                shell.settings_page.read(cx).client_settings_loaded()
            })
        });
        fixture.wait(session_selector);
        Ok(fixture)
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
    fn wait(&mut self, selector: &'static str) -> Bounds<Pixels> {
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

    fn press(&mut self, keys: &str) {
        self.view.simulate_keystrokes(keys);
        self.view.run_until_parked_with_frame();
    }

    fn click(&mut self, selector: &'static str) {
        let bounds = self.wait(selector);
        self.view
            .simulate_click(bounds.center(), Modifiers::default());
        self.view.run_until_parked_with_frame();
    }

    fn draft_text(&self) -> String {
        self.shell.read_with(&self.view, |shell, _| {
            shell
                .workspace_shell
                .sessions
                .draft_text(&self.session_id)
                .unwrap_or_default()
                .to_owned()
        })
    }
}

fn primary(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("cmd-{key}")
    } else {
        format!("ctrl-{key}")
    }
}

fn primary_label(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("⌘{}", key.to_ascii_uppercase())
    } else {
        format!("Ctrl+{}", key.to_ascii_uppercase())
    }
}

fn primary_shift_label(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("⇧⌘{}", key.to_ascii_uppercase())
    } else {
        format!("Ctrl+Shift+{}", key.to_ascii_uppercase())
    }
}

#[gpui::test]
async fn keymap_override_changes_dispatch(app: &mut TestAppContext) {
    let mut fixture = Fixture::with_config(
        app,
        Some(
            r#"{"shortcuts":{"new_session":"secondary-shift-n","quit":"secondary-shift-q","undo":"secondary-alt-z"}}"#,
        ),
    )
    .await
    .unwrap();

    let session: &'static str = format!("session-{}", fixture.session_id).leak();
    fixture.click(session);
    fixture.wait("session-composer");
    fixture.click("session-composer");
    fixture.view.simulate_input("ab");
    fixture.view.run_until_parked_with_frame();
    fixture.press("secondary-z");
    assert_eq!(
        fixture.draft_text(),
        "ab",
        "the default Undo key must stop working after an override"
    );
    fixture.press("secondary-alt-z");
    assert_eq!(
        fixture.draft_text(),
        "a",
        "the overridden Undo key must run Undo"
    );
    fixture.press("secondary-alt-z");
    assert_eq!(fixture.draft_text(), "");

    fixture.press(&primary("n"));
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture.view.drawn_bounds("new-session-column").is_none(),
        "the default New session key must stop working after an override"
    );

    fixture.press("secondary-shift-n");
    fixture.wait("new-session-column");

    fixture.press(&primary("q"));
    assert!(
        !fixture
            .shell
            .read_with(&fixture.view, |shell, _| shell.quitting),
        "the default Quit key must stop working after an override"
    );
    fixture.press("secondary-shift-q");
    assert!(
        fixture
            .shell
            .read_with(&fixture.view, |shell, _| shell.quitting),
        "the overridden Quit key must run Quit"
    );
}

#[gpui::test]
async fn keymap_override_changes_labels(app: &mut TestAppContext) {
    let mut fixture = Fixture::with_config(
        app,
        Some(
            r#"{"shortcuts":{"new_session":"secondary-shift-n","search":"secondary-shift-k","toggle_panel":"secondary-shift-b"}}"#,
        ),
    )
    .await
    .unwrap();

    let new_session = primary_shift_label("N");
    let search = primary_shift_label("K");
    let toggle_panel = primary_shift_label("B");
    let new_session_hint: &'static str = format!("nav-hint-new-session-tab-{new_session}").leak();
    let search_hint: &'static str = format!("nav-hint-nav-search-{search}").leak();
    fixture.wait(new_session_hint);
    fixture.wait(search_hint);
    let old_new_session_i: &'static str =
        format!("nav-hint-new-session-tab-{}", primary_label("N")).leak();
    let old_search: &'static str = format!("nav-hint-nav-search-{}", primary_label("K")).leak();
    assert!(fixture.view.drawn_bounds(old_new_session_i).is_none());
    assert!(fixture.view.drawn_bounds(old_search).is_none());

    fixture.press("secondary-shift-k");
    fixture.wait("palette-input");
    let new_session_shortcut: &'static str = format!("palette-shortcut-label-{new_session}").leak();
    let toggle_panel_shortcut: &'static str =
        format!("palette-shortcut-label-{toggle_panel}").leak();
    fixture.wait(new_session_shortcut);
    fixture.wait(toggle_panel_shortcut);
    let old_new_session_shortcut: &'static str =
        format!("palette-shortcut-label-{}", primary_label("N")).leak();
    let old_toggle_panel_shortcut: &'static str =
        format!("palette-shortcut-label-{}", primary_label("B")).leak();
    assert!(
        fixture
            .view
            .drawn_bounds(old_new_session_shortcut)
            .is_none()
    );
    assert!(
        fixture
            .view
            .drawn_bounds(old_toggle_panel_shortcut)
            .is_none()
    );
}

#[gpui::test]
async fn invalid_keymap_entry_keeps_default(app: &mut TestAppContext) {
    let mut fixture = Fixture::with_config(
        app,
        Some(r#"{"shortcuts":{"fly_to_moon":"secondary-shift-x","new_session":"not-a-key"}}"#),
    )
    .await
    .unwrap();

    fixture.wait_until("shortcut error report", |fixture| {
        fixture.shell.read_with(&fixture.view, |shell, cx| {
            shell.toast_view.read(cx).text().is_some_and(|text| {
                text.contains("fly_to_moon")
                    && text.contains("invalid key")
                    && text.contains("not-a-key")
            })
        })
    });

    fixture.press("secondary-shift-x");
    fixture.view.run_until_parked_with_frame();
    assert!(
        fixture.view.drawn_bounds("new-session-column").is_none(),
        "an unknown action must not run another action"
    );
    fixture.press("secondary-n");
    fixture.wait("new-session-column");
}

#[gpui::test]
async fn shortcut_collision_is_reported(app: &mut TestAppContext) {
    let mut fixture = Fixture::with_config(app, Some(r#"{"shortcuts":{"search":"secondary-n"}}"#))
        .await
        .unwrap();

    fixture.wait_until("shortcut collision report", |fixture| {
        fixture.shell.read_with(&fixture.view, |shell, cx| {
            shell.toast_view.read(cx).text().is_some_and(|text| {
                text.contains("collision")
                    && text.contains("new_session")
                    && text.contains("search")
            })
        })
    });
}

#[gpui::test]
async fn default_keymap_matches_current_shortcuts(app: &mut TestAppContext) {
    let mut fixture = Fixture::with_config(app, None).await.unwrap();

    fixture.press("secondary-n");
    fixture.wait("new-session-column");
    let session: &'static str = format!("session-{}", fixture.session_id).leak();
    fixture.click(session);
    fixture.wait("session-composer");

    fixture.press("secondary-k");
    fixture.wait("palette-input");
    fixture.press("escape");
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("palette-overlay").is_none());

    fixture.press("secondary-b");
    fixture.wait("right-panel");
    fixture.press("secondary-b");
    fixture.view.run_until_parked_with_frame();
    assert!(fixture.view.drawn_bounds("right-panel").is_none());

    fixture.click("session-composer");
    fixture.view.simulate_input("abc");
    fixture.view.run_until_parked_with_frame();
    fixture.press("secondary-z");
    assert_eq!(fixture.draft_text(), "ab");
    fixture.press("secondary-shift-z");
    assert_eq!(fixture.draft_text(), "abc");
    if !cfg!(target_os = "macos") {
        fixture.press("ctrl-z");
        assert_eq!(fixture.draft_text(), "ab");
        fixture.press("ctrl-y");
        assert_eq!(fixture.draft_text(), "abc");
    }
    fixture.press("secondary-a");
    fixture.press("backspace");
    assert_eq!(fixture.draft_text(), "");

    let scale = |fixture: &Fixture| {
        fixture.shell.read_with(&fixture.view, |shell, cx| {
            shell.settings_page.read(cx).ui_scale()
        })
    };
    let normal = scale(&fixture);
    fixture.press("secondary-+");
    let larger = scale(&fixture);
    assert_ne!(larger, normal, "zoom in must change the UI scale");
    fixture.press("secondary--");
    assert_eq!(scale(&fixture), normal, "zoom out must return one step");
    fixture.press("secondary-+");
    fixture.press("secondary-0");
    assert_eq!(scale(&fixture), normal, "zoom reset must return to 100%");

    fixture.press("secondary-q");
    assert!(
        fixture
            .shell
            .read_with(&fixture.view, |shell, _| shell.quitting)
    );
}
