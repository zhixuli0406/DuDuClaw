use serde::{Deserialize, Serialize};

/// Stable reason labels for logs, counters, persistence and the dashboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MismatchReason {
    Disabled,
    UnsupportedRuntime,
    ProtectedMode,
    ExploreLane,
    TeamRole,
    NoThread,
    EpochChanged,
    SealInvalid,
    Failover,
    HistoryDiverged,
    RetryAfterFailure,
    NoticeInserted,
    ThreadForeignTurns,
    Compressed,
    InstructionsChanged,
    PermissionsChanged,
    WorkdirChanged,
    ModelChanged,
    CliChanged,
    Unguarded,
}

impl MismatchReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::UnsupportedRuntime => "unsupported_runtime",
            Self::ProtectedMode => "protected_mode",
            Self::ExploreLane => "explore_lane",
            Self::TeamRole => "team_role",
            Self::NoThread => "no_thread",
            Self::EpochChanged => "epoch_changed",
            Self::SealInvalid => "seal_invalid",
            Self::Failover => "failover",
            Self::HistoryDiverged => "history_diverged",
            Self::RetryAfterFailure => "retry_after_failure",
            Self::NoticeInserted => "notice_inserted",
            Self::ThreadForeignTurns => "thread_foreign_turns",
            Self::Compressed => "compressed",
            Self::InstructionsChanged => "instructions_changed",
            Self::PermissionsChanged => "permissions_changed",
            Self::WorkdirChanged => "workdir_changed",
            Self::ModelChanged => "model_changed",
            Self::CliChanged => "cli_changed",
            Self::Unguarded => "unguarded",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ResumeDecision {
    Resumed,
    Restarted { reason: MismatchReason },
}

/// Content-free daily counter record; session ids and prompts never belong here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeResumeDaily {
    pub agent_id: String,
    pub day: String,
    pub resumed: u64,
    pub restarted: u64,
    pub reason: Option<MismatchReason>,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasonCount {
    pub reason: MismatchReason,
    pub count: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeResumeStats {
    pub turns: u64,
    pub resumed: u64,
    pub top_reasons: Vec<ReasonCount>,
}

impl ResumeDecision {
    pub(crate) fn labels(self) -> (&'static str, &'static str) {
        match self {
            Self::Resumed => ("resumed", ""),
            Self::Restarted { reason } => ("restarted", reason.as_str()),
        }
    }
}
