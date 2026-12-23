//! Toasts, the usage notice, the offline bar and overlay scrollbars (#252).
use super::*;
use crate::daemon_client::DaemonClientError;

/// Settles motion without the Reduce motion setting.
fn settle(fixture: &mut Fixture<'_>) {
    fixture.advance(1000);
    fixture.advance(1000);
}

fn show_toast(fixture: &mut Fixture<'_>, text: &str) {
    let text = text.to_owned();
    fixture.root_shell.update(fixture.view, |shell, cx| {
        shell.show_toast(text, false, cx);
    });
}

#[gpui::test]
async fn toast_sits_in_the_corner_of_the_main_panel(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.open_session();
    fixture.freeze_motion();
    fixture.view.simulate_keystrokes(shortcut_b());
    fixture.wait("right-panel");
    show_toast(&mut fixture, "Saved");
    let main = fixture.wait("main-panel");
    let toast = fixture.wait("ui-toast");
    assert_eq!(main.right() - toast.right(), px(16.0 + 1.0));
    assert_eq!(main.bottom() - toast.bottom(), px(16.0 + 1.0));
}

#[gpui::test]
async fn toast_rises_and_jumps_under_reduce_motion(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait("main-panel");
    show_toast(&mut fixture, "Saved");
    let start = fixture.wait("ui-toast");
    settle(&mut fixture);
    let end = fixture.wait("ui-toast");
    assert_eq!(start.bottom() - end.bottom(), px(10.0));
    assert!(!fixture.requests_frames());

    fixture.advance(3000);
    fixture.freeze_motion();
    assert!(fixture.view.debug_bounds("ui-toast").is_none());
    show_toast(&mut fixture, "Again");
    assert_eq!(fixture.wait("ui-toast").bottom(), end.bottom());
}

#[gpui::test]
async fn a_new_sync_toast_replaces_the_current_toast(app: &mut TestAppContext) {
    let mut fixture = Fixture::new(app).await.unwrap();
    fixture.wait("main-panel");
    fixture.freeze_motion();
    show_toast(&mut fixture, &"A long message. ".repeat(8));
    let long = fixture.wait("ui-toast");
    fixture.root_shell.update(fixture.view, |shell, cx| {
        shell.sync.record_failure(&DaemonClientError::Transport {
            detail: "no".to_owned(),
        });
        shell.schedule_toast_clear(cx);
    });
    fixture.view.run_until_parked();
    assert!(fixture.wait("ui-toast").size.width < long.size.width);
}
