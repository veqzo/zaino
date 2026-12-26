use super::*;
impl SettingsPage {
    fn pages(&self, cx: &Context<Self>) -> Vec<gpui::Entity<Self>> {
        if self.peers.is_empty() {
            vec![cx.entity()]
        } else {
            self.peers
                .iter()
                .filter_map(gpui::WeakEntity::upgrade)
                .collect()
        }
    }
    pub(super) fn each_page<T>(
        &self,
        cx: &Context<Self>,
        mut f: impl FnMut(usize, &str, &Self) -> T,
    ) -> Vec<T> {
        self.pages(cx)
            .into_iter()
            .enumerate()
            .map(|(i, page)| {
                let name = self
                    .connections
                    .as_ref()
                    .map_or("Local", |group| group.read(cx).name(i));
                f(
                    i,
                    name,
                    if page == cx.entity() {
                        self
                    } else {
                        page.read(cx)
                    },
                )
            })
            .collect()
    }
    pub(super) fn offline(&self, i: usize, cx: &gpui::App) -> Option<String> {
        self.connections.as_ref()?.read(cx).offline(i, cx)
    }
    pub(crate) fn saving(&self, cx: &Context<Self>) -> bool {
        self.saving_general.is_some()
            || self
                .each_page(cx, |_, _, page| {
                    page.busy && page.model.daemon_fields_dirty()
                })
                .contains(&true)
    }
    pub(crate) fn dirty(&self, cx: &Context<Self>) -> bool {
        self.general_dirty()
            || self.model.daemon_fields_dirty()
            || self
                .pages(cx)
                .into_iter()
                .any(|page| page != cx.entity() && page.read(cx).model.daemon_fields_dirty())
    }
    pub(super) fn page_at(&self, index: usize, cx: &Context<Self>) -> gpui::Entity<Self> {
        self.pages(cx)
            .get(index)
            .cloned()
            .unwrap_or_else(|| cx.entity())
    }
    pub(crate) fn save_all(&mut self, cx: &mut Context<Self>) {
        self.save_general(cx);
        for (i, target) in self.pages(cx).into_iter().enumerate() {
            let offline = self.offline(i, cx);
            let save = |page: &mut Self, cx: &mut Context<Self>| {
                if page.model.daemon_fields_dirty() {
                    if let Some(reason) = offline {
                        page.model.set_error(reason);
                    } else {
                        page.save_daemon(cx);
                    }
                }
            };
            if target == cx.entity() {
                save(self, cx);
            } else {
                target.update(cx, save);
            }
        }
        cx.notify();
    }
    pub(crate) fn discard_all(&mut self, cx: &mut Context<Self>) {
        self.discard_general(cx);
        for target in self.pages(cx) {
            let discard = |page: &mut Self, cx: &mut Context<Self>| {
                page.model.discard_daemon();
                cx.emit(SettingsEvent::ClientSettingsChanged);
                cx.notify();
            };
            if target == cx.entity() {
                discard(self, cx);
            } else {
                target.update(cx, discard);
            }
        }
    }
}
