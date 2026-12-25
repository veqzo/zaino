//! Copy-on-write bridge for the shell migration. Readers share one allocation.
//! Publish at the end of the owner's update to coalesce intermediate edits.
use gpui::{App, AppContext as _, Entity};
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

#[derive(Default, Debug)]
pub(crate) struct Shared<T: 'static> {
    value: Arc<T>,
    pub(crate) entity: Option<Entity<Arc<T>>>,
}

// A cloned headless view model must never publish to the original owner’s observers.
impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self {
            value: self.value.clone(),
            entity: None,
        }
    }
}

impl<T: PartialEq> Shared<T> {
    pub(crate) fn publish(&mut self, cx: &mut App) {
        let Some(entity) = &self.entity else {
            self.entity = Some(cx.new(|_| self.value.clone()));
            return;
        };
        let old = entity.read(cx);
        if Arc::ptr_eq(old, &self.value) {
            return;
        }
        if old == &self.value {
            self.value = old.clone();
            return;
        }
        entity.update(cx, |value, cx| {
            *value = self.value.clone();
            cx.notify();
        });
    }

    pub(crate) fn replace(&mut self, value: T) {
        self.value = Arc::new(value);
    }

    pub(crate) fn arc(&self) -> Arc<T> {
        Arc::clone(&self.value)
    }
}

impl<T> Deref for Shared<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T: Clone> DerefMut for Shared<T> {
    fn deref_mut(&mut self) -> &mut T {
        Arc::make_mut(&mut self.value)
    }
}

impl<T: PartialEq> PartialEq for Shared<T> {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}
impl<T: Eq> Eq for Shared<T> {}

#[derive(Clone, PartialEq, Default)]
pub(crate) struct DaemonLineups {
    pub(crate) label: String,
    pub(crate) status: Option<zaino_protocol::LineupListResult>,
    pub(crate) load_error: Option<String>,
    pub(crate) activation_error: Option<String>,
}

#[cfg(test)]
pub(crate) fn assert_notifications<T: Default + Clone + PartialEq + 'static>(
    app: &gpui::TestAppContext,
    changed: &T,
) {
    use std::{cell::Cell, rc::Rc};
    let mut model = Shared::<T>::default();
    let count = Rc::new(Cell::new(0));
    let observer = count.clone();
    let _subscription = app.update(|cx| {
        model.publish(cx);
        cx.observe(model.entity.as_ref().expect("published"), move |_, _| {
            observer.set(observer.get() + 1);
        })
    });
    for _ in 0..2 {
        app.update(|cx| {
            model.replace(changed.clone());
            model.publish(cx);
        });
        assert_eq!(count.get(), 1);
        app.update(|cx| {
            let value = model.entity.as_ref().expect("published").read(cx);
            assert!(Arc::ptr_eq(value, &model.value));
            assert!(value.as_ref() == changed);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{DaemonLineups, assert_notifications};
    use crate::model::{ClientSettings, ConnectionState, SyncBadge};
    use gpui::TestAppContext;
    #[gpui::test]
    fn connection(app: &mut TestAppContext) {
        assert_notifications(app, &ConnectionState::Retrying);
    }
    #[gpui::test]
    fn settings(app: &mut TestAppContext) {
        let mut settings = ClientSettings::default();
        settings.reduce_motion = !settings.reduce_motion;
        assert_notifications(app, &settings);
    }
    #[gpui::test]
    fn sync(app: &mut TestAppContext) {
        assert_notifications(app, &SyncBadge::Syncing);
    }
    #[gpui::test]
    fn usage(app: &mut TestAppContext) {
        assert_notifications(app, &Some(zaino_protocol::UsageGetResult::default()));
    }
    #[gpui::test]
    fn lineups(app: &mut TestAppContext) {
        assert_notifications(
            app,
            &vec![DaemonLineups {
                label: "local".into(),
                ..DaemonLineups::default()
            }],
        );
    }
}
