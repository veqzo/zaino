mod keymap;
mod lists;
mod palette_and_context_menu;
mod redraw_budget;
mod session_view;
mod sidebar;
mod status_and_errors;
mod worktrees;
use crate::ui::test_frames::DrawnBounds as _;
use gpui::{AppContext as _, Modifiers, TestAppContext};
use tokio::runtime::Builder;
use zaino_protocol::{SessionCreateParams, WorkspaceAddParams};

use super::*;
use crate::assets::FontFamilies;
use crate::daemon_client::MockDaemonClient;

#[gpui::test]
#[expect(clippy::disallowed_methods, reason = "Real-time test watchdog")]
async fn session_tabs_stay_visible_on_pages_and_return_to_workspace(app: &mut TestAppContext) {
    let runtime = Arc::new(Builder::new_current_thread().enable_all().build().unwrap());
    let client = Arc::new(MockDaemonClient::new());
    let workspace = client
        .workspace_add(WorkspaceAddParams {
            path: "/work/project".into(),
            confirmed_common_dir: None,
        })
        .await
        .unwrap()
        .workspace;
    let session = client
        .session_create(SessionCreateParams {
            workspace_id: workspace.id,
            title: Some("Review changes".into()),
            harness: zaino_protocol::HarnessKind::DEFAULT.as_str().to_owned(),
            role: None,
            model: None,
        })
        .await
        .unwrap()
        .session;
    let init = client.initialize().await.unwrap();

    let (shell, mut view) = app.add_window_view(|_, cx| {
        let fonts = FontFamilies {
            ui: ".SystemUIFont".into(),
            mono: ".SystemUIFont".into(),
        };
        ZainoShell::new_with_client(runtime.clone(), fonts, client, init, cx)
    });
    let view = &mut view;
    let selector: &'static str = format!("session-{}", session.id).leak();
    let deadline = Instant::now() + Duration::from_secs(5);
    let row = loop {
        view.run_until_parked_with_frame();
        if let Some(bounds) = view.drawn_bounds(selector) {
            break bounds;
        }
        assert!(
            Instant::now() < deadline,
            "Workspace and Session lists did not render"
        );
        runtime.block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
    };
    assert!(view.drawn_bounds("tab-label-0").is_none());
    view.simulate_click(row.center(), Modifiers::default());
    view.run_until_parked_with_frame();
    let tab = view.drawn_bounds("tab-label-0").expect("Session tab");
    shell.read_with(view, |shell, _| {
        assert_eq!(shell.state.route, NavRoute::Workspace);
    });

    let lineups = view.drawn_bounds("nav-lineups").expect("Lineups row");
    view.simulate_click(lineups.center(), Modifiers::default());
    shell.read_with(view, |shell, _| {
        assert_eq!(shell.state.route, NavRoute::Lineups);
    });
    assert!(view.drawn_bounds("tab-label-0").is_some());
    assert!(view.drawn_bounds("tab-label-1").is_none());

    view.simulate_click(tab.center(), Modifiers::default());
    shell.read_with(view, |shell, _| {
        assert_eq!(shell.state.route, NavRoute::Workspace);
    });
    let close = view.drawn_bounds("close-tab-0").expect("Close button");
    view.simulate_click(close.center(), Modifiers::default());
    assert!(view.drawn_bounds("tab-label-0").is_none());
}
