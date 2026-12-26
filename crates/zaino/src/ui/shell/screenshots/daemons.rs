use std::sync::Arc;

use super::{Setup, SidebarItem};
use crate::daemon_client::{DaemonClient, MockDaemonClient};
use crate::ui::views::settings::Section;

pub(super) fn capture(
    shot: &mut impl FnMut(&str, &Setup<'_>) -> anyhow::Result<()>,
    runtime: &Arc<tokio::runtime::Runtime>,
    sync_client: &Arc<MockDaemonClient>,
) -> anyhow::Result<()> {
    shot("445-daemons-list", &|s, w, cx| {
        if let Ok(init) = runtime.block_on(sync_client.initialize()) {
            s.connection.mark_connected(init);
        }
        s.activate_sidebar(SidebarItem::Settings, w, cx);
        s.settings_page.update(cx, |page, cx| {
            page.section = Section::Daemons;
            cx.notify();
        });
    })?;
    shot("445-add-daemon-success", &|s, w, cx| {
        s.settings_page.update(cx, |page, cx| {
            page.set_add_daemon_screenshot_state(
                "me@build-server",
                "build-server",
                Some("Daemon found · v0.1.0 · Linux"),
                None,
                w,
                cx,
            );
        });
    })?;
    shot("445-add-daemon-error", &|s, w, cx| {
        s.settings_page.update(cx, |page, cx| {
            page.set_add_daemon_screenshot_state(
                "me@missing-box",
                "missing-box",
                None,
                Some("Zaino is not installed on this Machine. Install it there, then try again."),
                w,
                cx,
            );
        });
    })?;
    shot("445-daemon-page-remove", &|s, w, cx| {
        s.settings_page.update(cx, |page, cx| {
            page.close_add_daemon_dialog(w, cx);
            page.section = Section::Daemon(1);
            cx.notify();
        });
    })?;
    shot("445-remove-daemon", &|s, _w, cx| {
        s.settings_page.update(cx, |page, cx| {
            page.request_remove_daemon("vps".into(), "vps".into(), cx);
        });
    })?;
    shot("445-leave-prompt", &|s, _w, cx| {
        s.settings_page.update(cx, |page, cx| {
            page.clear_daemon_dialogs_for("vps", cx);
            page.section = Section::General;
            page.toggle_reduce_motion(cx);
        });
        s.ask_leave(|_| {}, cx);
    })?;
    Ok(())
}
