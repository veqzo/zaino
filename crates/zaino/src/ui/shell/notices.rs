use super::{NavRoute, Tab, ZainoShell, daemons};
use gpui::Context;
use std::time::{Duration, Instant};
use zaino_protocol::{AttentionKind, SessionAttention};

pub(super) struct Notices {
    pub(super) sink: Box<dyn Fn(&'static str)>,
    pub(super) active: bool,
    pub(super) activation: Option<gpui::Subscription>,
    recent: Vec<(String, AttentionKind, Instant)>,
}

impl Notices {
    pub(super) fn new(runtime: tokio::runtime::Handle) -> Self {
        Self {
            sink: Box::new(move |message| {
                drop(runtime.spawn(show(message)));
            }),
            active: false,
            activation: None,
            recent: Vec::new(),
        }
    }
}

impl ZainoShell {
    pub(super) fn notify_session(&mut self, notice: &SessionAttention, cx: &Context<Self>) {
        if self.notices.active
            && self.state.route == NavRoute::Workspace
            && self
                .workspace_shell
                .model
                .active()
                .and_then(Tab::session_id)
                == Some(notice.session_id.as_str())
            && daemons::connections_of(self, cx)
                .is_none_or(|group| group.read(cx).selected_shell() == cx.weak_entity())
        {
            return;
        }
        let now = cx.background_executor().now();
        let recent = &mut self.notices.recent;
        recent.retain(|(_, _, time)| now.duration_since(*time) < Duration::from_secs(5));
        if recent
            .iter()
            .any(|(id, kind, _)| id == &notice.session_id && *kind == notice.kind)
        {
            return;
        }
        recent.push((notice.session_id.clone(), notice.kind, now));
        (self.notices.sink)(match notice.kind {
            AttentionKind::NeedsYou => "Session needs you",
            AttentionKind::Completed => "Session completed",
            AttentionKind::Error => "Session failed",
        });
    }
}

// No click action. Windows and other platforms without a backend skip delivery.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
async fn show(_: &'static str) {}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn show(message: &'static str) {
    use std::process::Stdio;
    use tokio::process::Command;
    #[cfg(target_os = "linux")]
    let mut command = Command::new("notify-send");
    #[cfg(target_os = "linux")]
    command.args(["Zaino", message]);
    #[cfg(target_os = "macos")]
    let mut command = Command::new("/usr/bin/osascript");
    #[cfg(target_os = "macos")]
    command.args([
        "-e",
        "on run argv",
        "-e",
        "display notification (item 1 of argv) with title \"Zaino\"",
        "-e",
        "end run",
        message,
    ]);
    if let Ok(mut child) = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        && tokio::time::timeout(Duration::from_secs(3), child.wait())
            .await
            .is_err()
    {
        drop(child.kill().await);
    }
}
