use super::SessionDto;
use serde::{Deserialize, Serialize};
/// Client-generated identifier that makes `session.prompt` idempotent for one Session.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PromptId(String);

impl PromptId {
    /// Creates a [`PromptId`] when `raw` is non-empty.
    #[must_use]
    pub fn new(raw: impl Into<String>) -> Option<Self> {
        let raw = raw.into();
        if raw.trim().is_empty() {
            None
        } else {
            Some(Self(raw))
        }
    }

    /// Returns the identifier string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for PromptId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// How to submit a follow-up during a turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptMode {
    /// Refuse a busy Session.
    #[default]
    Immediate,
    /// Wait for preceding turns.
    Queue,
    /// Inject text into the running turn.
    Steer,
    /// Cancel the active turn and run this prompt next.
    Interrupt,
}
impl PromptMode {
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "Serde passes a reference to skip_serializing_if"
    )]
    fn immediate(&self) -> bool {
        *self == Self::Immediate
    }
}

/// Parameters for `session.prompt`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPromptParams {
    /// Action when the Session is busy.
    #[serde(default, skip_serializing_if = "PromptMode::immediate")]
    pub mode: PromptMode,
    /// Target Session identifier.
    pub session_id: String,
    /// Prompt text to send to the agent.
    pub text: String,
    /// Completed uploads for this Session. The composer accepts one file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<crate::upload::PromptAttachment>,
    /// Selected Workspace references. Plain prompts omit this field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<crate::PromptPath>,
    /// Optional Client-generated ID so a repeat submits only once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<PromptId>,
}

/// Result returned by `session.prompt`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPromptResult {
    /// Updated Session metadata.
    pub session: SessionDto,
}
