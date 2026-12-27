//! Per-view interaction state: tab choice, table sort/filter and focus handles.
use std::cell::RefCell;
use std::collections::HashMap;

use gpui::{App, FocusHandle, WeakEntity};

use super::graph::Graph;
use super::table::TableState;
use crate::ui::shell::ZainoShell;

#[derive(Default)]
pub(in crate::ui::shell::workspaces) struct ViewState {
    selected_tabs: RefCell<HashMap<Vec<usize>, usize>>,
    tables: RefCell<HashMap<Vec<usize>, TableState>>,
    focuses: RefCell<HashMap<String, FocusHandle>>,
    pub(super) graphs: HashMap<Vec<usize>, Graph>,
}

impl ViewState {
    pub(super) fn selected_tab(&self, path: &[usize], count: usize) -> usize {
        self.selected_tabs
            .borrow()
            .get(path)
            .copied()
            .filter(|&index| index < count)
            .unwrap_or(0)
    }

    pub(super) fn select_tab(&self, path: &[usize], index: usize) {
        self.selected_tabs.borrow_mut().insert(path.to_vec(), index);
    }

    pub(super) fn table(&self, path: &[usize]) -> TableState {
        self.tables.borrow().get(path).cloned().unwrap_or_default()
    }

    pub(super) fn mutate_table(&self, path: &[usize], change: impl FnOnce(&mut TableState)) {
        change(self.tables.borrow_mut().entry(path.to_vec()).or_default());
    }

    pub(super) fn focus(&self, key: String, cx: &App) -> FocusHandle {
        let mut focuses = self.focuses.borrow_mut();
        if let Some(handle) = focuses.get(&key) {
            return handle.clone();
        }
        let handle = cx.focus_handle().tab_stop(true);
        focuses.insert(key, handle.clone());
        handle
    }
}

pub(super) fn path_key(path: &[usize]) -> String {
    path.iter()
        .map(usize::to_string)
        .collect::<Vec<_>>()
        .join("-")
}

pub(super) fn notify(shell: &WeakEntity<ZainoShell>, cx: &mut App) {
    drop(shell.update(cx, |_, cx| cx.notify()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_tab_defaults_to_the_first_tab_and_keeps_the_choice() {
        let state = ViewState::default();
        let path = [0];
        assert_eq!(state.selected_tab(&path, 3), 0);
        state.select_tab(&path, 2);
        assert_eq!(state.selected_tab(&path, 3), 2);
        assert_eq!(state.selected_tab(&[1], 3), 0);
        assert_eq!(state.selected_tab(&path, 2), 0);
    }

    #[test]
    fn path_keys_are_distinct_for_nested_widgets() {
        assert_eq!(path_key(&[0, 1, 2]), "0-1-2");
        assert_ne!(path_key(&[0, 1, 2]), path_key(&[0, 12]));
    }
}
