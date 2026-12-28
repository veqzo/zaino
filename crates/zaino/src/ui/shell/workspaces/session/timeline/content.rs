use super::{AgentBlockRow, Permission, WorkGroupRow};
use crate::ui::selection::Part;
use gpui::SharedString;
use std::collections::HashSet;

pub(in super::super) enum Content {
    User(SharedString),
    QueuedFailure(SharedString),
    ChildResult(SharedString),
    AgentBlock(AgentBlockRow),
    View(super::super::rich_view::ViewRow),
    AgentImage(super::super::agent_images::AgentImageRow),
    Permission(Permission),
    WorkGroup(WorkGroupRow),
}
impl Content {
    /// The selectable texts, in the order and form that the row shows.
    pub(in super::super) fn parts(&self, opened_work: &HashSet<String>) -> Vec<Part> {
        match self {
            Self::User(text) | Self::QueuedFailure(text) | Self::ChildResult(text) => {
                vec![Part::new(text.clone())]
            }
            Self::AgentBlock(block_row) => {
                super::super::agent_markdown::block_parts(&block_row.block)
            }
            Self::View(_) => Vec::new(),
            Self::AgentImage(image) => vec![Part::new(image.label())],
            Self::Permission(permission) => permission.parts(),
            Self::WorkGroup(group) => group.parts(opened_work),
        }
    }
}
