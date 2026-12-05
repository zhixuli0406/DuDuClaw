//! Request-local proof of the viewer's verified one-to-one channel bindings.
//! Transcript readers must enforce `since` in their query, audit the read and
//! recheck before returning. Conversation RPCs opt in; other readers stay masked.
use super::{Class, classify, own_channel_configured};
use crate::session_origin::{OriginKind, SessionOrigin};
use duduclaw_auth::{UserContext, UserDb, otp::VerifiedHistoryChannel};
use std::path::Path;

#[derive(Debug, PartialEq, Eq)]
pub struct OwnChannels {
    user_id: String,
    bindings: Vec<VerifiedHistoryChannel>,
}

impl OwnChannels {
    /// Load afresh for each request; never cache this across requests. Account
    /// status and password-change requirements are also checked in users.db.
    /// Disabled settings/credentials have no bindings; DB/schema/time errors
    /// propagate so a caller can retain the original External classification.
    pub fn load(home: &Path, user: &UserContext) -> Result<Self, String> {
        let bindings = if user.user_id.is_empty() || user.member_key_id.is_some()
            || user.requires_password_change() || !own_channel_configured(home)
        {
            Vec::new()
        } else {
            UserDb::open_read_only(&home.join("users.db"))?
                .verified_history_channels_with_since(&user.user_id)?
        };
        Ok(Self { user_id: user.user_id.clone(), bindings })
    }

    /// Only upgrade an already-external channel row. No manager/team policy
    /// changes, and no inference of ownership from a session's shape alone.
    pub fn classify(&self, id: &str, origin: Option<&SessionOrigin>) -> Class {
        let original = classify(id, origin, &self.user_id);
        let Class::External { channel } = &original else { return original; };
        if origin.map(SessionOrigin::kind) != Some(OriginKind::Channel) {
            return original;
        }
        let since = self.bindings.iter().filter(|binding| {
            binding.channel == *channel && match channel.as_str() {
                "telegram" | "line" | "slack" => {
                    valid_sender(channel, &binding.destination)
                        && valid_bucket(id)
                        && duduclaw_core::sensitivity::is_private_session(id, &binding.destination)
                }
                "googlechat" => crate::googlechat_conversation::space_from_session(id)
                    == Some(binding.destination.as_str()),
                _ => false,
            }
        }).map(|binding| binding.since).max();
        match since {
            Some(since) => Class::OwnChannel { channel: channel.clone(), since: since.to_rfc3339() },
            None => original,
        }
    }

    /// SQL candidate roots, never authority by themselves. Readers must still
    /// classify every row and enforce its verification cutoff.
    pub(crate) fn session_roots(&self) -> Vec<String> {
        self.bindings.iter().filter_map(|binding| {
            let root = format!("{}:{}", binding.channel, binding.destination);
            let valid = match binding.channel.as_str() {
                "telegram" | "line" | "slack" => valid_sender(&binding.channel, &binding.destination),
                "googlechat" => crate::googlechat_conversation::space_from_session(&root)
                    == Some(binding.destination.as_str()),
                _ => false,
            };
            valid.then_some(root)
        }).collect::<std::collections::BTreeSet<_>>().into_iter().collect()
    }

    /// Fence a response against removal, reassignment, later verification,
    /// account suspension or a setting change during the request.
    pub fn recheck(&self, home: &Path, user: &UserContext) -> Result<(), String> {
        let current = Self::load(home, user).map_err(|_| "history authority changed; refresh")?;
        if current != *self {
            return Err("history authority changed; refresh".into());
        }
        Ok(())
    }
}

fn valid_bucket(id: &str) -> bool {
    match id.split_once("#agent:") {
        Some((_, agent)) => duduclaw_core::is_valid_agent_id(agent),
        None => true,
    }
}

// Bindings may be admin-prefilled. A group/room id stored as a sender is not
// proof of a DM, even if it equals the conversation id exactly.
fn valid_sender(channel: &str, sender: &str) -> bool {
    match channel {
        "telegram" => !sender.is_empty() && sender.bytes().all(|c| c.is_ascii_digit())
            && sender.parse::<i64>().is_ok_and(|id| id > 0),
        "line" | "slack" => {
            let mut chars = sender.chars();
            let prefix = chars.next();
            let valid_prefix = if channel == "line" { prefix == Some('U') }
                else { matches!(prefix, Some('U' | 'W')) };
            valid_prefix && !chars.as_str().is_empty() && chars.all(|c| c.is_ascii_alphanumeric())
        }
        _ => false,
    }
}

#[cfg(test)]
#[path = "own_channel_tests.rs"]
mod tests;
