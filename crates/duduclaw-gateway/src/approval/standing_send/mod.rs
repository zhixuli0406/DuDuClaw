//! Conditional standing-mail evidence. Persistence alone never authorizes a send.
//! Creation requires a caller-verified sample approval; policy, identity, source
//! matching and per-send notification are enforced by the consuming service.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

pub(crate) mod store;
pub(crate) mod mime;
pub(crate) mod lease;
pub(crate) mod lifecycle;
pub(crate) mod matcher;
pub(crate) mod issuance;
pub(crate) mod ui;
pub(crate) use matcher::accepts;

#[cfg(test)]
mod tests;

macro_rules! stored_enum {
    ($name:ident { $($variant:ident => $value:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
        pub(crate) enum $name { $(#[serde(rename = $value)] $variant),+ }

        impl $name {
            pub(crate) fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $value),+ }
            }

            pub(crate) fn parse(value: &str) -> Result<Self, String> {
                match value {
                    $($value => Ok(Self::$variant),)+
                    _ => Err(concat!("invalid standing-send ", stringify!($name)).into()),
                }
            }
        }
    };
}

stored_enum!(Tool { MailSend => "mail_send", GmailSendDraft => "gmail_send_draft" });
stored_enum!(SourceKind {
    Cron => "cron", AssignSchedule => "assign_schedule", AutopilotRule => "autopilot_rule",
});
stored_enum!(SubjectMode { Exact => "exact", Prefix => "prefix" });
stored_enum!(State {
    Active => "active", Suspended => "suspended", Revoked => "revoked", Expired => "expired",
});
stored_enum!(Outcome { Authorized => "authorized", Refused => "refused" });

/// The three recipient roles stay distinct. Callers supply mailbox addresses,
/// never display names; canonicalization does not move addresses between roles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Recipients {
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
}

impl Recipients {
    pub(crate) fn canonicalize(mut self) -> Self {
        for group in [&mut self.to, &mut self.cc, &mut self.bcc] {
            for address in group.iter_mut() { *address = address.to_lowercase(); }
            group.sort();
            group.dedup();
        }
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Grant {
    pub grant_id: String,
    pub owner_user_id: String,
    pub agent_id: String,
    pub tool: Tool,
    pub sender_account: String,
    pub mail_binding: Option<mime::MailBinding>,
    pub employee_incarnation: Option<String>,
    pub source_kind: SourceKind,
    pub source_id: String,
    pub source_revision_hash: String,
    pub skill_name: Option<String>,
    pub skill_hash: Option<String>,
    pub recipients: Recipients,
    pub subject_mode: SubjectMode,
    pub subject_value: String,
    pub attachments_allowed: bool,
    pub daily_cap: u32,
    pub created_from_approval_id: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub state: State,
    pub epoch: i64,
    pub suspend_reason: Option<String>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub revoked_by: Option<String>,
    pub revoke_reason: Option<String>,
    pub policy_revision: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Use {
    pub use_id: String,
    pub grant_id: String,
    pub epoch: i64,
    pub approval_id: String,
    pub run_id: String,
    pub payload_digest: String,
    /// Computed by the caller in the company timezone, never the host timezone.
    pub day_bucket: NaiveDate,
    pub outcome: Outcome,
    pub refusal: Option<String>,
    pub message_id: Option<String>,
    pub used_at: DateTime<Utc>,
}
