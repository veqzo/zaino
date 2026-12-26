use super::{Arc, Context, SettingsEvent, SettingsPage};

#[derive(Default)]
pub(super) struct ApprovalRefresh {
    pub(super) timer: Option<gpui::Task<()>>,
    #[cfg(test)]
    pub(super) renders: usize,
    #[cfg(test)]
    pub(super) requests: usize,
    pub(super) busy: bool,
}

impl SettingsPage {
    pub(super) fn review_scripts(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if self.approval_refresh.busy {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.model.clear_status();
        let target = client.clone();
        self.approval_refresh.busy = true;
        #[cfg(test)]
        {
            self.approval_refresh.requests += 1;
        }
        let task = self.rt.spawn(async move {
            let response = target.approve(id.iter().cloned().collect()).await;
            if id.is_some() && response.is_err() {
                // A stale ID must never be retried with its replacement.
                (target.approve(Vec::new()).await, true)
            } else {
                (response, false)
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            drop(this.update(cx, |page, cx| {
                if !page
                    .client
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &client))
                {
                    return;
                }
                page.approval_refresh.busy = false;
                let (pending, failed) = if let Ok((Ok(response), rejected)) = result {
                    (Some(response.pending_approvals), rejected)
                } else {
                    (None, true)
                };
                if page.scripts != pending {
                    page.scripts = pending;
                    cx.notify();
                }
                if failed {
                    cx.emit(SettingsEvent::Toast {
                        text: "Cannot confirm approvals. Review the pending entries again.".into(),
                        is_error: true,
                    });
                }
            }));
        })
        .detach();
    }
}
