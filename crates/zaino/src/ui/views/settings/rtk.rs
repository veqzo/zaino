use super::*;

pub(super) enum RtkView {
    Pending(&'static str),
    Ready(zaino_protocol::RtkStatus),
    Confirm,
    Failed(String),
}

impl SettingsPage {
    pub(crate) fn cancel_rtk_status(&mut self) {
        if let Some(task) = self.rtk_status.take() {
            task.abort();
        }
    }

    pub(super) fn request_rtk_install(&mut self, cx: &mut Context<Self>) {
        self.model.clear_status();
        self.rtk = RtkView::Confirm;
        cx.notify();
    }

    pub(super) fn confirm_rtk_install(&mut self, cx: &mut Context<Self>) {
        if matches!(self.rtk, RtkView::Confirm) {
            self.model.clear_status();
            self.run_rtk(RtkAction::InstallConfirmed, cx);
        }
    }

    pub(super) fn run_rtk(&mut self, action: RtkAction, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.model.clear_status();
        self.rtk = RtkView::Pending(match action {
            RtkAction::Status => "Checking RTK…",
            RtkAction::InstallConfirmed => "Installing RTK…",
            RtkAction::Wire => "Adding Store hooks…",
        });
        cx.notify();
        let target = client.clone();
        self.cancel_rtk_status();
        let task = self.rt.spawn(async move { target.rtk(action).await });
        let request = task.id();
        if action == RtkAction::Status {
            self.rtk_status = Some(task.abort_handle());
        }
        cx.spawn(async move |this, cx| {
            let result = task.await;
            if result
                .as_ref()
                .is_err_and(tokio::task::JoinError::is_cancelled)
            {
                return;
            }
            drop(this.update(cx, |page, cx| {
                if !page
                    .client
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &client))
                {
                    return;
                }
                // A finished task can still have a queued GPUI callback after abort.
                if action == RtkAction::Status
                    && page
                        .rtk_status
                        .as_ref()
                        .is_none_or(|active| active.id() != request)
                {
                    return;
                }
                page.rtk = match result {
                    Ok(Ok(status)) => RtkView::Ready(status),
                    Ok(Err(err)) => RtkView::Failed(err.to_string()),
                    Err(err) => RtkView::Failed(err.to_string()),
                };
                cx.notify();
            }));
        })
        .detach();
    }
}
