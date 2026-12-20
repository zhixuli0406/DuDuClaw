//! Owner-only delivery candidates. A presence row is a hint, never authority.
use std::path::Path;
use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use super::{chat::REFUSED, store::{Ask, Store}};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Target {
    pub channel: String,
    pub chat: String,
    #[serde(default)]
    pub thread: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
    pub session: Option<String>,
    pub generation: Option<String>,
    pub principal: Option<String>,
    pub proof: Option<String>,
    // Only a host-verified live private turn may set this. Persisted along
    // with the exact session generation and verified principal at ask time.
    pub private_turn: bool,
}
impl Target {
    pub(crate) fn key(&self) -> String {
        format!("{}:{}{}", self.channel, self.chat, self.thread.as_ref().map(|t| format!(":thread:{t}")).unwrap_or_default())
    }
}

pub(super) fn migrate(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
    tx.execute_batch("CREATE TABLE IF NOT EXISTS owner_ask_surfaces (
        ask_id TEXT PRIMARY KEY, source_json TEXT, delivered_json TEXT);
        CREATE TRIGGER IF NOT EXISTS owner_ask_surfaces_delete AFTER DELETE ON owner_asks
            BEGIN DELETE FROM owner_ask_surfaces WHERE ask_id=OLD.id; END;")
        .map_err(|e| e.to_string())?;
    super::routed::migrate(tx)
}

pub(super) fn bind_chat(home: &Path, ask: &Ask) -> Result<(), String> {
    use duduclaw_knowledge::requester::RequesterIdentity;
    let snapshot = crate::turn_context::owner_ask_turn(&ask.agent_id, &ask.turn_id).ok_or(REFUSED)?;
    let session = ask.session_id.as_deref().ok_or(REFUSED)?;
    let target = match snapshot.requester {
        RequesterIdentity::DashboardUser { .. } => web(home, ask, session)?,
        RequesterIdentity::ChannelUser { channel, chat, sender, user_id: Some(user), attested_private }
            if Some(user.as_str()) == ask.owner_user_id.as_deref()
                && (attested_private || duduclaw_core::is_private_session(session, &sender)) => {
            let actual = snapshot.decision.ok_or(REFUSED)?;
            if actual.channel != channel || actual.principal_id != sender { return Err(REFUSED.into()); }
            let (destination, thread) = if channel == "slack" {
                actual.conversation_id.split_once(':').map_or((actual.conversation_id.clone(), None),
                    |(chat, thread)| (chat.to_owned(), Some(thread.to_owned())))
            } else if channel == "googlechat" {
                (chat.clone(), crate::googlechat_conversation::thread_from_session(session).map(str::to_owned))
            } else { (actual.conversation_id, None) };
            let target = Target { channel, chat: destination, thread, account_id: Some(actual.account_id), session: Some(session.into()),
                generation: Store::existing(home)?.chat_generation(&ask.id)?, principal: Some(sender),
                proof: None, private_turn: true };
            if !super::route::conversation_matches(session, &target.channel, &chat) { return Err(REFUSED.into()); }
            target
        }
        _ => return Err(REFUSED.into()),
    };
    Store::existing(home)?.connection()?.execute("INSERT INTO owner_ask_surfaces(ask_id,source_json) VALUES (?1,?2)",
        params![ask.id, serde_json::to_string(&target).map_err(|e| e.to_string())?]).map_err(|e| e.to_string())?;
    Ok(())
}

pub(crate) fn delivered(home: &Path, id: &str) -> Result<Option<Target>, String> {
    let raw: Option<String> = Store::existing(home)?.connection()?.query_row(
        "SELECT delivered_json FROM owner_ask_surfaces WHERE ask_id=?1", [id], |r| r.get(0))
        .optional().map_err(|e| e.to_string())?.flatten();
    raw.map(|s| serde_json::from_str(&s).map_err(|e| e.to_string())).transpose()
}

pub(crate) fn record(home: &Path, ask: &Ask, target: &Target) -> Result<(), String> {
    Store::existing(home)?.connection()?.execute("INSERT INTO owner_ask_surfaces(ask_id,delivered_json) VALUES (?1,?2)
        ON CONFLICT(ask_id) DO UPDATE SET delivered_json=excluded.delivered_json",
        params![ask.id, serde_json::to_string(target).map_err(|e| e.to_string())?]).map_err(|e| e.to_string())?;
    Ok(())
}

fn web(home: &Path, ask: &Ask, session: &str) -> Result<Target, String> {
    let target = crate::scheduled_webchat::bind_origin(home, Some(session), &ask.agent_id).ok_or(REFUSED)?;
    let owner = crate::scheduled_webchat::verify_delivery(home, &ask.agent_id, &target)?;
    if Some(owner.as_str()) != ask.owner_user_id.as_deref() { return Err(REFUSED.into()); }
    let generation = crate::scheduled_webchat::target_parts(&target).1.map(str::to_owned);
    Ok(Target { channel: "webchat".into(), chat: target, thread: None, account_id: None, session: Some(session.into()), generation,
        principal: Some(owner), proof: None, private_turn: false })
}

/// A task without an execution owner may inherit only a proven source owner.
/// The employee control destination is never evidence of task ownership.
pub(crate) fn goal_owner(home: &Path, task: &crate::task_store::TaskRow) -> Result<String, String> {
    if let Some(principal) = &task.on_behalf_of {
        return principal.strip_prefix("user:").filter(|id| !id.is_empty())
            .map(str::to_owned).ok_or_else(|| REFUSED.into());
    }
    let ch = task.source_channel.as_deref().ok_or(REFUSED)?;
    let chat = task.source_chat_id.as_deref().ok_or(REFUSED)?;
    crate::goal_notify::source_admission(home, task, ch, chat).map_err(|_| REFUSED)?;
    if ch == "webchat" {
        return crate::scheduled_webchat::verify_delivery(home, &task.assigned_to, chat);
    }
    let users = crate::decision_notify::open_user_db_read_only(home)?.ok_or(REFUSED)?;
    let mut owners = Vec::new();
    for user in users.list_users()? {
        if users.verified_dm_destinations_for_user(&user.id)?.iter()
            .any(|d| d.channel == ch && d.channel_user_id == chat) {
            owners.push(user.id);
        }
    }
    if owners.len() != 1 { return Err(REFUSED.into()); }
    let owner = owners.remove(0);
    if ch != "googlechat" {
        if !matches!(ch, "discord") && !duduclaw_core::is_private_session(&format!("{ch}:{chat}"), chat) {
            return Err(REFUSED.into());
        }
        if ch == "telegram" && !chat.parse::<i64>().is_ok_and(|id| id > 0) { return Err(REFUSED.into()); }
        if ch == "line" && !chat.strip_prefix('U').is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric())) {
            return Err(REFUSED.into());
        }
        if crate::googlechat_identity::verified_user_id(home, &users, ch, chat)?.as_deref() != Some(owner.as_str()) {
            return Err(REFUSED.into());
        }
    }
    Ok(owner)
}

fn channel(home: &Path, ask: &Ask, channel: &str, chat: &str) -> Result<Target, String> {
    let owner = ask.owner_user_id.as_deref().ok_or(REFUSED)?;
    let users = crate::decision_notify::open_user_db_read_only(home)?.ok_or(REFUSED)?;
    // Verified DM destinations include Google Chat's attested 1:1 roster.
    // A group accidentally entered as an identity must still fail privacy.
    let destinations = users.verified_dm_destinations_for_user(owner)?;
    if !destinations.iter().any(|d| d.channel == channel && d.channel_user_id == chat) { return Err(REFUSED.into()); }
    let principal = if channel == "googlechat" {
        users.verified_channels_for_user(owner)?.into_iter().find(|d| d.channel == channel)
            .map(|d| d.channel_user_id).ok_or(REFUSED)?
    } else { chat.into() };
    if !matches!(channel, "googlechat" | "discord")
        && !duduclaw_core::is_private_session(&format!("{channel}:{chat}"), &principal) { return Err(REFUSED.into()); }
    if channel == "telegram" && !chat.parse::<i64>().is_ok_and(|id| id > 0) { return Err(REFUSED.into()); }
    if channel == "line" && !chat.strip_prefix('U').is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric())) {
        return Err(REFUSED.into());
    }
    if crate::googlechat_identity::verified_user_id(home, &users, channel, &principal)?.as_deref() != Some(owner) {
        return Err(REFUSED.into());
    }
    Ok(Target { channel: channel.into(), chat: chat.into(), thread: None, account_id: None, session: None, generation: None,
        principal: Some(principal), proof: None, private_turn: false })
}

pub(crate) fn validate(home: &Path, ask: &Ask, target: &Target) -> Result<(), String> {
    let result = validate_inner(home, ask, target);
    if result.is_err() && crate::session::routed_takeover::is_routed_channel(&target.channel) {
        super::routed::review(home, ask, target);
    }
    result
}

fn validate_inner(home: &Path, ask: &Ask, target: &Target) -> Result<(), String> {
    let owner = ask.owner_user_id.as_deref().ok_or(REFUSED)?;
    let live = crate::review_evidence::audience::trusted_dashboard_principal(home, owner)?;
    if !live.has_agent_access(&ask.agent_id, duduclaw_auth::AccessLevel::Operator) { return Err(REFUSED.into()); }
    if ask.kind != "chat" { super::background::authorize(home, ask, owner)?; }
    if target.channel == "webchat" {
        if ask.kind == "chat" {
            if target.session != ask.session_id { return Err(REFUSED.into()); }
            // Scheduled delivery can restore retention archives. A live chat
            // question must still belong to the original, uncleared session.
            let conn = crate::fs_safe::sqlite::open_existing(home, "sessions.db", crate::fs_safe::sqlite::Access::ReadOnly)?;
            let generation: String = conn.query_row("SELECT created_at FROM sessions WHERE id=?1 AND agent_id=?2
                AND origin_kind='webchat_user' AND owner_user_id=?3 AND archived_at IS NULL
                AND user_cleared_at IS NULL AND archive_reason IS NOT 'user'",
                params![ask.session_id, ask.agent_id, owner], |r| r.get(0)).map_err(|_| REFUSED)?;
            if target.generation.as_deref() != Some(generation.as_str())
                || Store::existing(home)?.chat_generation(&ask.id)?.as_deref() != Some(generation.as_str()) {
                return Err(REFUSED.into());
            }
        }
        if crate::scheduled_webchat::verify_delivery(home, &ask.agent_id, &target.chat)? != owner {
            return Err(REFUSED.into());
        }
        return Ok(());
    }
    if ask.kind == "goal" && !crate::goal_notify_private::channel_may_carry(home, &ask.ref_id, &target.channel) {
        return Err(REFUSED.into());
    }
    if crate::session::routed_takeover::is_routed_channel(&target.channel) {
        let (proof, _) = super::routed::verify(home, ask, target)?;
        return crate::recipient_guard::admit_owner_question(
            home, &ask.agent_id, &proof.recipient, Some(&proof.recipient),
        );
    }
    let users = crate::decision_notify::open_user_db_read_only(home)?.ok_or(REFUSED)?;
    if crate::googlechat_identity::verified_user_id(home, &users, &target.channel,
        target.principal.as_deref().ok_or(REFUSED)?)?.as_deref() != Some(owner) { return Err(REFUSED.into()); }
    if ask.kind == "chat" && !target.private_turn { return Err(REFUSED.into()); }
    if target.private_turn {
        let source: Option<String> = Store::existing(home)?.connection()?.query_row(
            "SELECT source_json FROM owner_ask_surfaces WHERE ask_id=?1", [&ask.id], |r| r.get(0))
            .optional().map_err(|e| e.to_string())?.flatten();
        let source: Target = serde_json::from_str(&source.ok_or(REFUSED)?).map_err(|_| REFUSED)?;
        if ask.kind != "chat" || source != *target { return Err(REFUSED.into()); }
    } else { channel(home, ask, &target.channel, &target.chat)?; }
    if let Some(session) = &target.session {
        let conn = crate::fs_safe::sqlite::open_existing(home, "sessions.db", crate::fs_safe::sqlite::Access::ReadOnly)?;
        let generation: String = conn.query_row("SELECT created_at FROM sessions WHERE id=?1 AND agent_id=?2
            AND archived_at IS NULL AND user_cleared_at IS NULL AND archive_reason IS NOT 'user'",
            params![session, ask.agent_id], |r| r.get(0)).map_err(|_| REFUSED)?;
        if target.generation.as_deref() != Some(generation.as_str()) { return Err(REFUSED.into()); }
    }
    if crate::takeover::is_target_paused(home, &target.channel, &target.chat) {
        return Err(REFUSED.into());
    }
    let recipient = duduclaw_core::recipient_policy::channel_recipient(&target.channel, &target.chat).ok_or(REFUSED)?;
    let source = if let Some(proof) = &target.proof {
        crate::recipient_guard::origin::verify(home, &ask.agent_id, &recipient, Some(proof)).map_err(|_| REFUSED)?;
        Some(recipient.as_str())
    } else if target.private_turn { Some(recipient.as_str()) } else { None };
    crate::recipient_guard::admit_owner_question(home, &ask.agent_id, &recipient, source)
}

fn recent(at: &str, now: DateTime<Utc>, window: u64) -> bool {
    DateTime::parse_from_rfc3339(at).is_ok_and(|at| {
        let age = now.signed_duration_since(at).num_seconds();
        age >= 0 && u64::try_from(age).is_ok_and(|age| age <= window.saturating_mul(60))
    })
}

pub(crate) async fn candidates(home: &Path, ask: &Ask, now: DateTime<Utc>) -> Result<Vec<Target>, String> {
    if ask.kind == "chat" {
        let raw: Option<String> = Store::existing(home)?.connection()?.query_row(
            "SELECT source_json FROM owner_ask_surfaces WHERE ask_id=?1", [&ask.id], |r| r.get(0))
            .optional().map_err(|e| e.to_string())?.flatten();
        let target = if let Some(raw) = raw { serde_json::from_str(&raw).map_err(|_| REFUSED)? }
            else { web(home, ask, ask.session_id.as_deref().ok_or(REFUSED)?)? };
        validate(home, ask, &target)?;
        return Ok(vec![target]);
    }
    let owner = ask.owner_user_id.as_deref().ok_or(REFUSED)?;
    super::background::authorize(home, ask, owner)?;
    let user = crate::review_evidence::audience::trusted_dashboard_principal(home, owner)?;
    let sessions = crate::session::SessionManager::new(&home.join("sessions.db")).map_err(|e| e.to_string())?;
    let mut targets = Vec::new();
    if let Ok(presence) = crate::member_thread::presence(home, &sessions, &user, &ask.agent_id).await {
        let window = super::config::Config::load(home, &ask.agent_id).presence_window_mins;
        for entry in presence {
            if !recent(&entry.last_inbound_at, now, window) { continue; }
            let target = if entry.surface == "webchat" { web(home, ask, &entry.session_id) } else {
                let base = duduclaw_core::session_conversation(&entry.session_id);
                let chat = if entry.surface == "googlechat" { crate::googlechat_conversation::space_from_session(&entry.session_id) }
                    else { base.split_once(':').map(|(_, chat)| chat) };
                chat.ok_or_else(|| REFUSED.to_string()).and_then(|chat| channel(home, ask, &entry.surface, chat))
            };
            if let Ok(mut target) = target {
                if target.channel != "webchat" {
                    target.generation = sessions.turn_generation(&entry.session_id).await.map_err(|e| e.to_string())?;
                    target.session = Some(entry.session_id.clone());
                    if target.channel == "googlechat" {
                        target.thread = crate::googlechat_conversation::thread_from_session(&entry.session_id).map(str::to_owned);
                    }
                }
                targets.push(target);
            }
        }
    }
    let window = super::config::Config::load(home, &ask.agent_id).presence_window_mins;
    targets.extend(super::routed::recent_targets(home, ask, now, window)?);
    match ask.kind.as_str() {
        "goal" => {
            if let Some(task) = crate::task_store::TaskStore::open(home)?.get_task(&ask.ref_id).await? {
                match crate::goal_notify::goal_target(home, &task) {
                    crate::goal_notify::GoalTarget::WebChat { session, .. } => {
                        let session = crate::scheduled_webchat::target_parts(&session).0;
                        if let Ok(target) = web(home, ask, session) { targets.push(target); }
                    }
                    crate::goal_notify::GoalTarget::Send { channel: ch, chat_id, proof } => {
                        if let Ok(mut target) = channel(home, ask, &ch, &chat_id) { target.proof = proof; targets.push(target); }
                    }
                    _ => {}
                }
            }
        }
        "schedule" => {
            if let Some(row) = crate::cron_store::CronStore::open(home)?.get(&ask.ref_id).await? {
                if let (Some(ch), Some(chat)) = (row.notify_channel.as_deref(), row.notify_chat_id.as_deref()) {
                    if ch == "webchat" {
                        let session = crate::scheduled_webchat::target_parts(chat).0;
                        // Preserve the schedule's original incarnation and source admission.
                        if crate::recipient_guard::admit_scheduled_session(home, &ask.agent_id,
                            crate::recipient_guard::StoredOrigin { recipient: row.notify_origin.as_deref().or(Some(chat)),
                                proof: row.notify_origin_proof.as_deref() }, chat).await.is_ok() {
                            if let Ok(target) = web(home, ask, session) { targets.push(target); }
                        }
                    } else if row.notify_thread_id.as_deref().is_none_or(str::is_empty) {
                        if let Ok(mut target) = channel(home, ask, ch, chat) {
                            target.proof = row.notify_origin_proof; targets.push(target);
                        }
                    }
                }
            }
        }
        _ => return Err(REFUSED.into()),
    }
    if let Some((ch, chat)) = crate::goal_notify::agent_notify_target(home, &ask.agent_id) {
        if ch == "webchat" {
            if let Ok(target) = web(home, ask, crate::scheduled_webchat::target_parts(&chat).0) { targets.push(target); }
        } else if let Ok(target) = channel(home, ask, &ch, &chat) { targets.push(target); }
    }
    let mut accepted = Vec::new();
    for target in targets {
        if crate::session::routed_takeover::is_routed_channel(&target.channel)
            && target.session.is_none()
            && accepted.iter().any(|exact: &Target|
                exact.channel == target.channel && exact.chat == target.chat && exact.thread == target.thread)
        { continue; }
        if !accepted.contains(&target) && validate(home, ask, &target).is_ok() { accepted.push(target); }
    }
    Ok(accepted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owner_ask::{test_support::Fixture, route::Kind};

    #[tokio::test]
    async fn surface_prefers_recent_thread_session() {
        let f = Fixture::new(Kind::Schedule).await;
        f.presence(1).await;
        let targets = candidates(f.home.path(), &f.ask, Utc::now()).await.unwrap();
        assert_eq!(targets[0].channel, "webchat");
        assert_eq!(targets[0].session.as_deref(), Some(f.session.as_str()));
        assert_eq!(targets.len(), 1, "a legacy channel hint is not a verified route");
    }

    #[tokio::test]
    async fn proofless_source_and_control_are_not_delivery_candidates() {
        let f = Fixture::new(Kind::Schedule).await;
        f.users.bind_channel_identity(&f.user, "telegram", "789", true).unwrap();
        f.control("789");
        let targets = candidates(f.home.path(), &f.ask, Utc::now()).await.unwrap();
        assert!(targets.is_empty());
        let cron = crate::cron_store::CronStore::open(f.home.path()).unwrap();
        cron.delete(&f.ask.ref_id).await.unwrap();
        assert!(candidates(f.home.path(), &f.ask, Utc::now()).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn refused_surface_skipped() {
        let f = Fixture::new(Kind::Schedule).await;
        f.presence(1).await;
        f.control("456"); // Another Admin is never an alternative owner.
        f.sessions.acquire().await.execute("UPDATE sessions SET owner_user_id=?2 WHERE id=?1",
            params![f.session, f.other]).unwrap();
        let targets = candidates(f.home.path(), &f.ask, Utc::now()).await.unwrap();
        assert!(targets.is_empty(), "a foreign web session cannot fall back to an unproven route");
        f.users.unbind_channel_identity("telegram", "123").unwrap();
        assert!(candidates(f.home.path(), &f.ask, Utc::now()).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn presence_outside_window_ignored() {
        let f = Fixture::new(Kind::Schedule).await;
        f.presence(31).await;
        assert!(candidates(f.home.path(), &f.ask, Utc::now()).await.unwrap().is_empty());
        assert!(!recent(&(Utc::now() + chrono::Duration::minutes(1)).to_rfc3339(), Utc::now(), 30));
    }

    #[tokio::test]
    async fn goal_without_execution_owner_requires_verified_source() {
        let f = Fixture::new(Kind::Chat).await;
        let mut task = crate::task_store::TaskRow::new("goal".into(), "Report".into(), "Prepare".into(),
            "medium".into(), "worker".into(), "owner".into());
        f.control("456");
        assert!(goal_owner(f.home.path(), &task).is_err(), "control channel is not ownership evidence");
        task.source_channel = Some("telegram".into()); task.source_chat_id = Some("123".into());
        assert_eq!(goal_owner(f.home.path(), &task).unwrap(), f.user);
        task.source_chat_id = Some("-123".into());
        f.users.bind_channel_identity(&f.user, "telegram", "-123", true).unwrap();
        assert!(goal_owner(f.home.path(), &task).is_err(), "group binding cannot identify the owner");
        task.source_chat_id = Some("123".into());
        f.users.unbind_channel_identity("telegram", "123").unwrap();
        assert!(goal_owner(f.home.path(), &task).is_err());
        task.on_behalf_of = Some(format!("user:{}", f.other));
        assert_eq!(goal_owner(f.home.path(), &task).unwrap(), f.other, "explicit owner remains authoritative");
    }

    #[tokio::test]
    async fn chat_never_relocates_to_presence_or_control() {
        let f = Fixture::new(Kind::Chat).await;
        f.control("123");
        f.presence(0).await;
        let targets = candidates(f.home.path(), &f.ask, Utc::now()).await.unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].session.as_deref(), Some(f.session.as_str()));
        f.sessions.acquire().await.execute("UPDATE sessions SET archived_at='cleared' WHERE id=?1", [&f.session]).unwrap();
        assert!(candidates(f.home.path(), &f.ask, Utc::now()).await.is_err());
    }

    #[tokio::test]
    async fn chat_rejects_cleared_or_replaced_webchat_incarnation() {
        for mutation in ["user_cleared_at='cleared'", "archive_reason='user'", "created_at='replacement'"] {
            let f = Fixture::new(Kind::Chat).await;
            f.control("123");
            f.presence(0).await;
            let target = candidates(f.home.path(), &f.ask, Utc::now()).await.unwrap().remove(0);
            f.sessions.acquire().await.execute(&format!("UPDATE sessions SET {mutation} WHERE id=?1"),
                [&f.session]).unwrap();
            assert!(validate(f.home.path(), &f.ask, &target).is_err(), "{mutation}");
            assert!(candidates(f.home.path(), &f.ask, Utc::now()).await.is_err(), "{mutation}");
        }
    }
}
