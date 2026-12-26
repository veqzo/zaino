use super::*;

impl SettingsPage {
    pub(super) fn schedule_approval_refresh(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.scripts.is_some() && self.client.is_some() && self.approval_refresh.timer.is_none()
        {
            // CLI approvals have no Daemon notification. Check the always-present
            // Machine field because the shell keeps hidden Settings pages alive.
            let page = cx.weak_entity();
            self.approval_refresh.timer = Some(window.spawn(cx, async move |cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(5)).await;
                    let active = cx.update(|window, cx| {
                        page.update(cx, |page, cx| page.refresh_visible_scripts(window, cx))
                    });
                    if !matches!(active, Ok(Ok(true))) {
                        break;
                    }
                }
            }));
        }
    }

    fn refresh_visible_scripts(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        if self.scripts.is_none() || !self.focus.machine.is_rendered(window) {
            self.approval_refresh.timer = None;
            return false;
        }
        self.review_scripts(None, cx);
        true
    }
}
