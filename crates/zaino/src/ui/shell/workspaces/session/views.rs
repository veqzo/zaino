//! Cached regions of the workspace. The shell still owns actions and drafts.
use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, StyleRefinement,
    Styled as _, WeakEntity, Window, div,
};

use super::{ZainoShell, unit};

#[derive(Default)]
pub(super) struct Views {
    tabs: Option<Entity<Region>>,
    pub(super) messages: Option<Entity<Region>>,
    composer: Option<Entity<Region>>,
}

#[derive(Clone, Copy)]
enum Area {
    Tabs,
    Messages,
    Composer,
}

pub(super) struct Region {
    owner: WeakEntity<ZainoShell>,
    area: Area,
    height: Rc<Cell<Option<gpui::Pixels>>>,
}

impl Region {
    fn get(
        slot: &mut Option<Entity<Self>>,
        area: Area,
        cx: &mut Context<ZainoShell>,
    ) -> Entity<Self> {
        slot.get_or_insert_with(|| {
            let owner = cx.entity();
            cx.new(|cx| {
                cx.observe(&owner, |region: &mut Self, _, cx| {
                    region.height.set(None);
                    cx.notify();
                })
                .detach();
                Self {
                    owner: owner.downgrade(),
                    area,
                    height: Rc::default(),
                }
            })
        })
        .clone()
    }
}

impl Render for Region {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.owner
            .update(cx, |shell, cx| {
                if matches!(self.area, Area::Messages) {
                    let generation = &shell.messages_generation;
                    generation.set(generation.get() + 1);
                }
                match self.area {
                    Area::Tabs => shell.render_tabs(window, cx).size_full(),
                    Area::Messages | Area::Composer => {
                        let Some(session) = shell
                            .visible_session_id()
                            .and_then(|id| shell.workspace_shell.model.session_record(id))
                            .cloned()
                        else {
                            return div();
                        };
                        if matches!(self.area, Area::Messages) {
                            div()
                                .size_full()
                                .flex()
                                .flex_col()
                                .child(shell.render_session_timeline(&session, window, cx))
                        } else {
                            let now = cx.background_executor().now();
                            shell.render_composer(&session, window, cx, now)
                        }
                    }
                }
            })
            .unwrap_or_else(|_| div())
    }
}

impl ZainoShell {
    pub(in crate::ui::shell) fn session_tabs(
        &mut self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        Region::get(
            &mut self.workspace_shell.sessions.views.tabs,
            Area::Tabs,
            cx,
        )
        .cached(
            StyleRefinement::default()
                .w_full()
                .h(unit(46.))
                .flex_shrink_0(),
        )
    }

    pub(in crate::ui::shell::workspaces) fn message_view(
        &mut self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        Region::get(
            &mut self.workspace_shell.sessions.views.messages,
            Area::Messages,
            cx,
        )
        .cached(
            StyleRefinement::default()
                .w_full()
                .max_w(unit(660.))
                .flex_1()
                .min_h(unit(0.)),
        )
    }

    /// Redraws the timeline only.
    pub(super) fn notify_messages(&self, cx: &mut Context<Self>) {
        // An offline page draws the timeline itself, without the cached view.
        let cached = self.workspace_shell.sessions.views.messages.as_ref();
        match cached.filter(|_| self.connection.is_connected()) {
            Some(view) => gpui::App::notify(cx, view.entity_id()),
            None => cx.notify(),
        }
    }

    pub(super) fn notify_composer(&self, resize: bool, cx: &mut Context<Self>) {
        // An offline page draws the composer itself, without the cached view.
        let cached = self.workspace_shell.sessions.views.composer.as_ref();
        if let Some(view) = cached.filter(|_| self.connection.is_connected()) {
            if resize {
                view.read(cx).height.set(None);
            }
            gpui::App::notify(cx, view.entity_id());
        } else {
            cx.notify();
        }
    }

    pub(in crate::ui::shell::workspaces) fn composer_view(
        &mut self,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let view = Region::get(
            &mut self.workspace_shell.sessions.views.composer,
            Area::Composer,
            cx,
        );
        // GPUI needs a definite height for a cached view. Measure again after
        // edits, including completion menu changes, before reusing the dock.
        let height = view.read(cx).height.clone();
        let composer_height = self.workspace_shell.sessions.composer_height.clone();
        let dock = div().w_full().max_w(unit(660.));
        if let Some(h) = height.get() {
            composer_height.set(Some(h));
            dock.child(view.cached(StyleRefinement::default().w_full().h(h)))
        } else {
            dock.child(view)
                .on_children_prepainted(move |children, _, _| {
                    let measured = children.first().map(|bounds| bounds.size.height);
                    height.set(measured);
                    composer_height.set(measured);
                })
        }
    }
}
