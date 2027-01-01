use super::{NavRoute, Tab, ZainoShell, daemons};
use gpui::Context;
use std::time::{Duration, Instant};
use zaino_protocol::{AttentionKind, SessionAttention};

pub(super) struct Notices {
    pub(super) sink: Box<dyn Fn(String)>,
    pub(super) active: bool,
    pub(super) activation: Option<gpui::Subscription>,
    pub(super) last_input: Option<Instant>,
    pending: Vec<(String, String)>,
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
            last_input: None,
            pending: Vec::new(),
            recent: Vec::new(),
        }
    }
}

impl ZainoShell {
    pub(super) fn report_focus(&self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let focused = self.notices.active;
        self.tokio_rt.spawn(async move {
            if let Err(error) = client.report_focus(focused).await {
                tracing::debug!(%error, "failed to report window focus");
            }
        });
    }

    pub(super) fn notify_session(&mut self, notice: &SessionAttention, cx: &mut Context<Self>) {
        let session = self
            .workspace_shell
            .model
            .session_record(&notice.session_id);
        if session.is_some_and(|session| session.archived) {
            return;
        }
        let now = cx.background_executor().now();
        if self.notices.active
            && self
                .notices
                .last_input
                .is_some_and(|time| now.duration_since(time) < Duration::from_secs(180))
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
        let recent = &mut self.notices.recent;
        recent.retain(|(_, _, time)| now.duration_since(*time) < Duration::from_secs(5));
        if recent
            .iter()
            .any(|(id, kind, _)| id == &notice.session_id && *kind == notice.kind)
        {
            return;
        }
        recent.push((notice.session_id.clone(), notice.kind, now));
        let status = match notice.kind {
            AttentionKind::NeedsYou => "Session needs you",
            AttentionKind::Completed => "Session completed",
            AttentionKind::Error => "Session failed",
        };
        let title = session
            .and_then(|session| session.title.as_deref())
            .map_or_default(clean_title);
        let message = if title.is_empty() {
            status.to_owned()
        } else {
            format!("{status} — {title}")
        };
        let pending = &mut self.notices.pending;
        pending.push((notice.session_id.clone(), message));
        if pending.len() == 1 {
            let timer = cx.background_executor().timer(Duration::from_millis(500));
            cx.spawn(async move |this, cx| {
                timer.await;
                drop(this.update(cx, |shell, _| shell.notices.flush()));
            })
            .detach();
        }
    }
}

impl Notices {
    fn flush(&mut self) {
        let pending = std::mem::take(&mut self.pending);
        let count = pending
            .iter()
            .map(|(id, _)| id)
            .collect::<std::collections::HashSet<_>>()
            .len();
        if count > 1 {
            (self.sink)(format!("{count} Sessions need attention"));
        } else {
            for (_, message) in pending {
                (self.sink)(message);
            }
        }
    }
}

fn clean_title(title: &str) -> String {
    let clean: String = title.chars().filter(|c| !c.is_control()).collect();
    if zaino_config::is_secret_value_pattern(&clean) {
        return String::new();
    }
    clean.trim().chars().take(80).collect()
}

// No click action. Other platforms without a backend skip delivery.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
async fn show(_: String) {}

#[cfg(windows)]
fn toast_command(message: &str) -> Option<tokio::process::Command> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // PowerShell has a registered AppUserModelID even for unpackaged Clients.
    const SCRIPT: &str = r"
$manager = [Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType=WindowsRuntime]
$xml = $manager::GetTemplateContent([Windows.UI.Notifications.ToastTemplateType]::ToastText02)
$text = $xml.GetElementsByTagName('text')
$text.Item(0).AppendChild($xml.CreateTextNode('Zaino')) | Out-Null
$text.Item(1).AppendChild($xml.CreateTextNode($env:ZAINO_NOTICE)) | Out-Null
$toast = [Windows.UI.Notifications.ToastNotification]::new($xml)
$manager::CreateToastNotifier('{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe').Show($toast)
";
    let root = std::path::PathBuf::from(std::env::var_os("SystemRoot")?);
    let mut command =
        tokio::process::Command::new(root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"));
    command
        .creation_flags(CREATE_NO_WINDOW)
        .env("ZAINO_NOTICE", message)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            SCRIPT,
        ]);
    Some(command)
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
async fn show(message: String) {
    use std::process::Stdio;
    #[cfg(not(windows))]
    use tokio::process::Command;
    #[cfg(target_os = "linux")]
    let mut command = Command::new("notify-send");
    #[cfg(target_os = "linux")]
    command.arg("Zaino").arg(
        message
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;"),
    );
    #[cfg(windows)]
    let Some(mut command) = toast_command(&message) else {
        return;
    };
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
        &message,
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
