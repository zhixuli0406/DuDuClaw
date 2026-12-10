//! Durable question outcomes only; none of these states grants tool authority.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Waiting,
    Sending,
    AnsweredOption,
    AnsweredText,
    TimeoutDefault,
    TimeoutPaused,
    Cancelled,
    AnsweredElsewhere,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting", Self::Sending => "sending",
            Self::AnsweredOption => "answered_option", Self::AnsweredText => "answered_text",
            Self::TimeoutDefault => "timeout_default", Self::TimeoutPaused => "timeout_paused",
            Self::Cancelled => "cancelled", Self::AnsweredElsewhere => "answered_elsewhere",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "waiting" => Ok(Self::Waiting), "sending" => Ok(Self::Sending),
            "answered_option" => Ok(Self::AnsweredOption), "answered_text" => Ok(Self::AnsweredText),
            "timeout_default" => Ok(Self::TimeoutDefault), "timeout_paused" => Ok(Self::TimeoutPaused),
            "cancelled" => Ok(Self::Cancelled), "answered_elsewhere" => Ok(Self::AnsweredElsewhere),
            _ => Err("unknown owner ask state".into()),
        }
    }

    pub fn pending(self) -> bool { matches!(self, Self::Waiting | Self::Sending) }
    pub fn answerable(self) -> bool { self.pending() || self == Self::TimeoutPaused }
}

#[derive(Debug, Clone)]
pub(crate) enum Answer { Option(usize), Text(String) }

/// The caller has verified identity and authorization for this ask. Storage
/// records that identity; it is not an authorization API for MCP arguments.
pub(crate) struct VerifiedAnswer<'a> {
    pub by: &'a str,
    pub surface: &'a str,
    pub answer: Answer,
    /// Answered on a different surface than the original question card.
    pub elsewhere: bool,
}
