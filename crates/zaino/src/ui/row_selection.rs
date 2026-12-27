/// Tracks a row by identity, keeping its last position for removal.
pub(super) struct Selection<Id> {
    id: Option<Id>,
    index: usize,
}

impl<Id> Default for Selection<Id> {
    fn default() -> Self {
        Self { id: None, index: 0 }
    }
}

impl<Id: PartialEq + Clone> Selection<Id> {
    pub(super) fn select(&mut self, index: usize, id: Option<&Id>) {
        self.index = index;
        self.id = id.cloned();
    }

    pub(super) fn resolve<Row>(&mut self, rows: &[Row], id: fn(&Row) -> &Id) -> usize {
        if let Some(current) = &self.id
            && let Some(index) = rows.iter().position(|row| id(row) == current)
        {
            self.index = index;
        } else {
            let index = self.index.min(rows.len().saturating_sub(1));
            self.select(index, rows.get(index).map(id));
        }
        self.index
    }
}

#[cfg(test)]
mod tests {
    use super::Selection;

    #[test]
    fn insertion_above_selection_keeps_the_same_action() {
        let mut actions = vec!["Open", "Archive"];
        let mut selection = Selection::default();
        selection.select(1, actions.get(1));
        actions.insert(0, "Copy");
        assert_eq!(
            actions[selection.resolve(&actions, |action| action)],
            "Archive"
        );
    }
}
