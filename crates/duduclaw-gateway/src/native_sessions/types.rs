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
