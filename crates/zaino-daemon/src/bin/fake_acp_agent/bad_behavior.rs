//! Bad Harness behavior cases shared by the fake ACP agent and the session tests.

/// One bad behavior that every Harness adapter must survive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadBehavior {
    IgnoresCancel,
    WaitsForPermissionAfterCancel,
    SendsUnknownRequest,
    SendsInvalidUtf8Line,
    SendsLineAboveLimit,
    ClosesStdoutAndLives,
    ExitsDuringTurn,
    ExitsDuringLoad,
    SendsUpdateAfterTurnEnd,
    IgnoresStdinEof,
}

impl BadBehavior {
    /// Every bad behavior case in the table.
    pub const ALL: [Self; 10] = [
        Self::IgnoresCancel,
        Self::WaitsForPermissionAfterCancel,
        Self::SendsUnknownRequest,
        Self::SendsInvalidUtf8Line,
        Self::SendsLineAboveLimit,
        Self::ClosesStdoutAndLives,
        Self::ExitsDuringTurn,
        Self::ExitsDuringLoad,
        Self::SendsUpdateAfterTurnEnd,
        Self::IgnoresStdinEof,
    ];

    /// Stable scenario identifier shared by the fake ACP agent and the tests.
    pub const fn id(self) -> &'static str {
        match self {
            Self::IgnoresCancel => "bad-ignores-cancel",
            Self::WaitsForPermissionAfterCancel => "bad-waits-for-permission-after-cancel",
            Self::SendsUnknownRequest => "bad-sends-unknown-request",
            Self::SendsInvalidUtf8Line => "bad-sends-invalid-utf8-line",
            Self::SendsLineAboveLimit => "bad-sends-line-above-limit",
            Self::ClosesStdoutAndLives => "bad-closes-stdout-and-lives",
            Self::ExitsDuringTurn => "bad-exits-during-turn",
            Self::ExitsDuringLoad => "bad-exits-during-load",
            Self::SendsUpdateAfterTurnEnd => "bad-sends-update-after-turn-end",
            Self::IgnoresStdinEof => "bad-ignores-stdin-eof",
        }
    }

    /// Parses the scenario identifier passed to the fake ACP agent.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|behavior| behavior.id() == id)
    }
}
