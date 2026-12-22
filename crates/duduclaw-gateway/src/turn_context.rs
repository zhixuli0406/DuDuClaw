//! Gateway-owned live turn context shared by recipient and computer-use gates.
//!
//! Every spawn of an agent CLI that carries a reply channel and a turn id
//! (`DUDUCLAW_REPLY_CHANNEL` / `DUDUCLAW_TURN_ID`) registers
//! `(agent id, turn id) → reply channel` here for as long as that CLI runs;
//! the [`TurnGuard`] removes it when the turn ends, however it ends. The MCP
//! client sends only the opaque turn id it finds in its environment; the
//! route looks it up under the *verified* employee id. No match ⇒ no
//! confirmer ⇒ high-risk actions are refused. An employee can therefore only
//! ever reach a chat that has a live turn of that same employee.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Longest accepted turn id.
pub const MAX_TURN_ID_LEN: usize = 128;
/// Longest accepted reply channel (`<channel>:<chat>`).
const MAX_REPLY_CHANNEL_LEN: usize = 512;

type Key = (String, String);

/// One registration: `(registration id, reply channel, decision context,
/// trusted reply target, attended-input proof, host session id, reply
/// sender, WebChat origin session, execution source, owner-ask context)`. Every value is captured from gateway
/// task-locals at [`register`]; none comes from an MCP process.
type Entry = (
    u64,
    String,
    Option<crate::approval::DecisionContext>,
    Option<crate::approval::TrustedReplyTarget>,
    Option<crate::computer_use_sessions::attended::AttendedInputProof>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<crate::execution_source::ExecutionSource>,
    OwnerAskRegistration,
);

struct OwnerAskRegistration {
    requester: duduclaw_knowledge::requester::RequesterIdentity,
    goal: Option<crate::owner_ask::GoalSource>,
    route: Option<crate::channel_routes::InboundRoute>,
    ledger_generation: Option<String>,
    ledger_app: Option<Arc<crate::googlechat::GoogleChatCreds>>,
    // Shared by overlapping spawns of the same turn, until its last guard ends.
    claimed: Arc<AtomicBool>,
}

/// One coherent snapshot; separate lookups could mix overlapping registrations.
pub(crate) struct OwnerAskTurn {
    registration_id: u64,
    pub session_id: Option<String>,
    pub decision: Option<crate::approval::DecisionContext>,
    pub requester: duduclaw_knowledge::requester::RequesterIdentity,
    pub execution: Option<crate::execution_source::ExecutionSource>,
    pub goal: Option<crate::owner_ask::GoalSource>,
    pub paused: bool,
}

/// `(agent, turn) → [registration]`, newest last. Leaf lock, never held
/// across an `.await`.
fn registry() -> &'static Mutex<HashMap<Key, Vec<Entry>>> {
    static TURNS: OnceLock<Mutex<HashMap<Key, Vec<Entry>>>> = OnceLock::new();
    TURNS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Whether `turn_id` has an acceptable shape (non-empty, bounded, no control
/// characters). Anything else never matches a registration.
pub fn valid_turn_id(turn_id: &str) -> bool {
    !turn_id.is_empty()
        && turn_id.len() <= MAX_TURN_ID_LEN
        && !turn_id.chars().any(char::is_control)
}

/// Removes its registration when dropped.
#[derive(Debug)]
pub struct TurnGuard {
    key: Key,
    id: u64,
    _watch_socket: Option<crate::computer_watch_links::delivery::SocketGuard>,
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        let mut turns = registry().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(list) = turns.get_mut(&self.key) {
            list.retain(|(id, ..)| *id != self.id);
            if list.is_empty() {
                turns.remove(&self.key);
                record_finished_dispatch_turn(self.key.0.clone(), self.key.1.clone(), std::time::SystemTime::now());
            }
        }
    }
}

// The last guard supplies positive completion evidence for barrier retention.
// Maintenance snapshots this queue and acknowledges only persisted receipts.
fn finished_dispatch_turns() -> &'static Mutex<HashMap<Key, std::time::SystemTime>> {
    static FINISHED: OnceLock<Mutex<HashMap<Key, std::time::SystemTime>>> = OnceLock::new();
    FINISHED.get_or_init(|| Mutex::new(HashMap::new()))
}
pub(crate) fn record_finished_dispatch_turn(agent: String, turn: String, at: std::time::SystemTime) {
    finished_dispatch_turns().lock().unwrap_or_else(|p| p.into_inner()).insert((agent, turn), at);
}
pub(crate) fn pending_finished_dispatch_turns() -> Vec<(String, String, std::time::SystemTime)> {
    finished_dispatch_turns().lock().unwrap_or_else(|p| p.into_inner()).iter()
        .map(|((agent, turn), at)| (agent.clone(), turn.clone(), *at)).collect()
}
/// Serialize the absence check with registration while a completion receipt
/// or cleanup is committed. The callback is synchronous and must not re-enter
/// the turn registry (or acquire the completion-queue lock).
pub(crate) fn with_inactive_dispatch_turn<T>(agent: &str, turn: &str, commit: impl FnOnce() -> T) -> Option<T> {
    let turns = registry().lock().unwrap_or_else(|p| p.into_inner());
    if turns.contains_key(&(agent.to_owned(), turn.to_owned())) { return None; }
    Some(commit())
}

pub(crate) fn acknowledge_finished_dispatch_turn(agent: &str, turn: &str, at: std::time::SystemTime) {
    let mut pending = finished_dispatch_turns().lock().unwrap_or_else(|p| p.into_inner());
    let key = (agent.to_owned(), turn.to_owned());
    if pending.get(&key) == Some(&at) { pending.remove(&key); }
}

/// Record that `agent_id`'s turn `turn_id` answers in `reply_channel` until
/// the returned guard is dropped. `None` (nothing recorded) when any part is
/// empty or malformed.
pub fn register(agent_id: &str, turn_id: &str, reply_channel: &str) -> Option<TurnGuard> {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    if !duduclaw_core::is_valid_agent_id(agent_id)
        || !valid_turn_id(turn_id)
        || reply_channel.is_empty()
        || reply_channel.len() > MAX_REPLY_CHANNEL_LEN
        || reply_channel.chars().any(char::is_control)
    {
        return None;
    }
    let key = (agent_id.to_string(), turn_id.to_string());
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let attended = crate::computer_use_sessions::attended::capture(agent_id, turn_id);
    let mut turns = registry().lock().ok()?;
    let entries = turns.entry(key.clone()).or_default();
    let claimed = entries.last().map(|entry| entry.9.claimed.clone())
        .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
    entries.push((
            id,
            reply_channel.to_string(),
            crate::approval::CURRENT_DECISION_CONTEXT
                .try_with(Clone::clone)
                .ok()
                .flatten()
                .or_else(authenticated_webchat_context),
            crate::approval::CURRENT_TRUSTED_REPLY_TARGET
                .try_with(Clone::clone)
                .ok()
                .flatten(),
            attended,
            duduclaw_memory::feedback::CURRENT_SESSION_ID.try_with(Clone::clone).ok().flatten(),
            crate::claude_runner::REPLY_SENDER.try_with(Clone::clone).ok()
                .filter(|sender| duduclaw_core::is_valid_agent_id(sender)),
            // H1: the signed-in WebChat conversation this turn answers, as
            // scoped by the reply pipeline (`scheduled_webchat::turn_origin`).
            // Replaces the `DUDUCLAW_ORIGIN_SESSION` value an MCP process
            // could forge: schedule tools obtain it only from here.
            crate::scheduled_webchat::current_origin(),
            crate::execution_source::current_for(agent_id),
            OwnerAskRegistration {
                requester: crate::knowledge::turn_requesters::current_requester(),
                goal: crate::owner_ask::current_goal_for(agent_id),
                route: crate::channel_routes::scoped_route().flatten(),
                ledger_generation: crate::channel_reply::OUTBOUND_TURN_GENERATION
                    .try_with(|generation| generation.get().cloned()).ok().flatten(),
                ledger_app: crate::googlechat::ledger_turn_app(),
                claimed,
            },
        ));
    drop(turns);
    Some(TurnGuard { key, id,
        _watch_socket: crate::computer_watch_links::delivery::register_socket(agent_id, turn_id),
    })
}

/// Both values are scoped by the authenticated dashboard reply pipeline.
/// Widget identities, arbitrary session names and client claims grant nothing.
fn authenticated_webchat_context() -> Option<crate::approval::DecisionContext> {
    use duduclaw_knowledge::requester::RequesterIdentity;
    let RequesterIdentity::DashboardUser { user_id } =
        crate::knowledge::turn_requesters::CURRENT_REQUESTER.try_with(Clone::clone).ok()? else { return None; };
    let principal = crate::ccr_runtime::AUTHENTICATED_WEBCHAT_PRINCIPAL
        .try_with(Clone::clone).ok()?;
    if principal != user_id || principal.starts_with("widget-visitor:") { return None; }
    let session = duduclaw_memory::feedback::CURRENT_SESSION_ID.try_with(Clone::clone).ok().flatten()?;
    let context = crate::approval::DecisionContext {
        channel: "webchat".into(), account_id: "gateway".into(),
        conversation_id: session, principal_id: user_id,
    };
    context.validate().ok()?;
    Some(context)
}

/// The reply channel of `agent_id`'s live turn `turn_id` (the newest
/// registration when several spawns of one turn overlap). Exact match on
/// both parts.
pub fn reply_channel_for(agent_id: &str, turn_id: &str) -> Option<String> {
    if !valid_turn_id(turn_id) {
        return None;
    }
    registry()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&(agent_id.to_string(), turn_id.to_string()))
        .and_then(|list| list.last())
        .map(|(_, channel, ..)| channel.clone())
}

/// App identity captured at gateway registration, never from an MCP process env.
pub fn reply_sender_for(agent: &str, turn: &str) -> Option<String> {
    if !valid_turn_id(turn) { return None; }
    registry().lock().unwrap_or_else(|p| p.into_inner())
        .get(&(agent.into(), turn.into())).and_then(|entries| entries.last())
        .and_then(|(_, _, _, _, _, _, sender, ..)| sender.clone())
}

/// The signed-in WebChat session `agent`'s live turn `turn` answers, as
/// captured at gateway registration. `None` for every other turn, for an
/// unknown turn and for another employee's turn (exact match on both parts).
pub fn webchat_origin_for(agent: &str, turn: &str) -> Option<String> {
    if !valid_turn_id(turn) { return None; }
    registry().lock().unwrap_or_else(|p| p.into_inner())
        .get(&(agent.into(), turn.into())).and_then(|entries| entries.last())
        .and_then(|(_, _, _, _, _, _, _, origin, ..)| origin.clone())
        .filter(|origin| !origin.is_empty())
}

/// Register the turn the current task is answering, for a CLI spawn of
/// `agent_id`: the reply channel is the `REPLY_CHANNEL` task-local (else the
/// session id, which the MCP client used to fall back to) and the turn id is
/// the `CURRENT_TURN_ID` task-local — the same values the spawn puts into
/// `DUDUCLAW_REPLY_CHANNEL` / `DUDUCLAW_TURN_ID`. `None` when either is
/// missing.
pub fn register_current_turn(agent_id: &str) -> Option<TurnGuard> {
    let turn_id = duduclaw_memory::feedback::CURRENT_TURN_ID
        .try_with(|t| t.clone())
        .ok()
        .flatten()?;
    let channel = crate::claude_runner::REPLY_CHANNEL
        .try_with(|c| c.clone())
        .ok()
        .filter(|c| !c.is_empty())
        .or_else(|| {
            duduclaw_memory::feedback::CURRENT_SESSION_ID
                .try_with(|s| s.clone())
                .ok()
                .flatten()
        })?;
    register(agent_id, &turn_id, &channel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registrations_are_keyed_by_agent_and_turn_and_end_with_the_guard() {
        let guard = register("turns-alice", "turn-1", "telegram:42").unwrap();
        assert_eq!(
            reply_channel_for("turns-alice", "turn-1").as_deref(),
            Some("telegram:42")
        );
        // Another employee with the same turn id, or another turn, sees nothing.
        assert_eq!(reply_channel_for("turns-bob", "turn-1"), None);
        assert_eq!(reply_channel_for("turns-alice", "turn-2"), None);
        assert_eq!(reply_channel_for("turns-alice", "turn-"), None);
        // Overlapping spawns of one turn: the newest wins, each guard removes
        // only its own registration.
        let second = register("turns-alice", "turn-1", "discord:7").unwrap();
        assert_eq!(
            reply_channel_for("turns-alice", "turn-1").as_deref(),
            Some("discord:7")
        );
        drop(second);
        assert_eq!(
            reply_channel_for("turns-alice", "turn-1").as_deref(),
            Some("telegram:42")
        );
        drop(guard);
        assert_eq!(reply_channel_for("turns-alice", "turn-1"), None);
    }

    #[test]
    fn malformed_parts_are_never_registered() {
        assert!(register("../x", "t", "telegram:1").is_none());
        assert!(register("turns-carol", "", "telegram:1").is_none());
        assert!(register("turns-carol", "t\n", "telegram:1").is_none());
        assert!(
            register(
                "turns-carol",
                &"t".repeat(MAX_TURN_ID_LEN + 1),
                "telegram:1"
            )
            .is_none()
        );
        assert!(register("turns-carol", "t", "").is_none());
        assert!(register("turns-carol", "t", "telegram:1\r\n").is_none());
        assert_eq!(reply_channel_for("turns-carol", "t"), None);
    }

    #[tokio::test]
    async fn mail_approval_webchat_context_requires_authenticated_dashboard_identity() {
        use duduclaw_knowledge::requester::RequesterIdentity;
        for (principal, requester, expected) in [
            ("human", RequesterIdentity::DashboardUser { user_id:"human".into() }, true),
            ("other", RequesterIdentity::DashboardUser { user_id:"human".into() }, false),
            ("widget-visitor:public", RequesterIdentity::DashboardUser { user_id:"widget-visitor:public".into() }, false),
            ("human", RequesterIdentity::Unknown, false),
        ] {
            crate::ccr_runtime::AUTHENTICATED_WEBCHAT_PRINCIPAL.scope(principal.into(),
                crate::knowledge::turn_requesters::CURRENT_REQUESTER.scope(requester,
                    duduclaw_memory::feedback::CURRENT_SESSION_ID.scope(Some("webchat-session".into()), async {
                        let _turn = register("webchat-audience", "turn", "webchat:webchat-session").unwrap();
                        assert_eq!(decision_context_for("webchat-audience", "turn").is_some(), expected);
                    }),
                ),
            ).await;
        }
    }

    #[tokio::test]
    async fn the_current_turn_comes_from_the_task_locals() {
        let fut = async { register_current_turn("turns-dave") };
        let guard = crate::claude_runner::REPLY_CHANNEL
            .scope(
                "line:abc".to_string(),
                duduclaw_memory::feedback::CURRENT_TURN_ID.scope(Some("turn-9".to_string()), fut),
            )
            .await
            .unwrap();
        assert_eq!(
            reply_channel_for("turns-dave", "turn-9").as_deref(),
            Some("line:abc")
        );
        drop(guard);
        // Outside any turn scope nothing is registered.
        assert!(register_current_turn("turns-dave").is_none());
    }
}

/// Principal/account/thread data comes from the verified adapter's registration.
pub fn decision_context_for(
    agent_id: &str,
    turn_id: &str,
) -> Option<crate::approval::DecisionContext> {
    if !valid_turn_id(turn_id) {
        return None;
    }
    registry()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&(agent_id.into(), turn_id.into()))
        .and_then(|v| v.last())
        .and_then(|(_, _, c, ..)| c.clone())
}

/// Never reconstruct a transport from a chat id or an employee-supplied token.
pub(crate) fn target_for(
    agent_id: &str,
    turn_id: &str,
) -> Option<crate::approval::TrustedReplyTarget> {
    if !valid_turn_id(turn_id) {
        return None;
    }
    registry()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&(agent_id.into(), turn_id.into()))
        .and_then(|v| v.last())
        .and_then(|(_, _, _, t, ..)| t.clone())
}

/// A verified inbound human message is still live for this exact employee and
/// turn. Principal/transport context alone never establishes this proof.
pub(crate) fn attended_live_for(agent_id:&str,turn_id:&str)->bool {
    if !valid_turn_id(turn_id) {return false;}
    let proof = registry().lock().unwrap_or_else(|p|p.into_inner())
        .get(&(agent_id.into(),turn_id.into())).and_then(|list|list.last())
        .and_then(|(_,_,_,_,proof,..)|proof.clone());
    proof.is_some_and(|proof|proof.valid_for(agent_id,turn_id))
}

/// Only a server-registered, bound human turn grants a source recipient.
/// Background executions may carry a reply destination but have no source.
pub fn source_conversation_for(agent_id: &str, turn_id: &str) -> Option<String> {
    use duduclaw_knowledge::requester::RequesterIdentity;
    match crate::knowledge::turn_requesters::lookup(agent_id, turn_id)? {
        RequesterIdentity::ChannelUser { user_id: Some(_), .. } | RequesterIdentity::DashboardUser { .. } => {
            reply_channel_for(agent_id, turn_id)
                .and_then(|value| duduclaw_core::recipient_policy::normalize_recipient(&value))
        }
        RequesterIdentity::ChannelUser { user_id: None, .. }
        | RequesterIdentity::System { .. } | RequesterIdentity::Unknown => None,
    }
}

#[cfg(test)]
mod recipient_tests {
    use super::*;
    use duduclaw_knowledge::requester::RequesterIdentity;

    #[test]
    fn sources_are_exact_live_server_turns_and_backgrounds_have_none() {
        let _turn = register("source-bot", "source-turn", "telegram:42:topic#agent:source-bot").unwrap();
        assert_eq!(source_conversation_for("source-bot", "source-turn"), None);
        let _requester = crate::knowledge::turn_requesters::register("source-bot", "source-turn",
            RequesterIdentity::ChannelUser {channel: "telegram".into(), chat: "42".into(), sender: "person".into(), user_id: Some("verified-user".into()), attested_private: false}).unwrap();
        assert_eq!(source_conversation_for("source-bot", "source-turn").as_deref(), Some("telegram:42"));
        assert_eq!(source_conversation_for("other-bot", "source-turn"), None);
        assert_eq!(source_conversation_for("source-bot", "unknown"), None);
        let _background = crate::knowledge::turn_requesters::register("source-bot", "source-turn",
            RequesterIdentity::System {kind: "cron".into(), on_behalf_of: None}).unwrap();
        assert_eq!(source_conversation_for("source-bot", "source-turn"), None);
    }

    // Not run: builds and tests are prohibited on the memory-constrained host.
    #[test]
    fn unbound_visitors_have_no_source_recipient_but_keep_normal_replies() {
        for channel in ["line", "telegram", "web"] {
            let agent = format!("public-{channel}");
            let reply = format!("{channel}:visitor");
            let _turn = register(&agent, "visitor-turn", &reply).unwrap();
            let _requester = crate::knowledge::turn_requesters::register(&agent, "visitor-turn",
                RequesterIdentity::ChannelUser {channel: channel.into(), chat: "visitor".into(), sender: "visitor".into(), user_id: None, attested_private: false}).unwrap();
            assert_eq!(source_conversation_for(&agent, "visitor-turn"), None);
            assert_eq!(reply_channel_for(&agent, "visitor-turn").as_deref(), Some(reply.as_str()));
            assert_eq!(duduclaw_core::recipient_policy::evaluate(
                duduclaw_core::recipient_policy::Mode::Ask, &[reply],
                source_conversation_for(&agent, "visitor-turn").as_deref(), &[], &[]),
                duduclaw_core::recipient_policy::Decision::Ask);
        }
    }

    #[test]
    fn forged_reply_environment_cannot_supply_recipient_source() {
        const CHILD: &str = "DUDUCLAW_RECIPIENT_FORGED_ENV_TEST";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "turn_context::recipient_tests::forged_reply_environment_cannot_supply_recipient_source", "--nocapture"])
                .env(CHILD, "1").env(duduclaw_core::ENV_REPLY_CHANNEL, "line:forged").status().unwrap();
            assert!(status.success());
            return;
        }
        assert_eq!(source_conversation_for("forged-bot", "unknown"), None);
        let _turn = register("forged-bot", "real-turn", "line:real").unwrap();
        let _requester = crate::knowledge::turn_requesters::register("forged-bot", "real-turn",
            RequesterIdentity::ChannelUser {channel: "line".into(), chat: "real".into(), sender: "person".into(), user_id: Some("verified-user".into()), attested_private: false}).unwrap();
        assert_eq!(source_conversation_for("forged-bot", "real-turn").as_deref(), Some("line:real"));
    }
}

/// One verified Google Chat turn provides the destination and its original
/// generation. Never discover a destination from an MCP address.
pub(crate) fn googlechat_ledger_turn(
    agent: &str,
    turn: &str,
    space: &str,
) -> Option<(crate::channel_routes::InboundRoute, String, Arc<crate::googlechat::GoogleChatCreds>)> {
    let turns = registry().lock().ok()?;
    let entry = turns.get(&(agent.into(), turn.into()))?.last()?;
    let route = entry.9.route.as_ref()?;
    let (channel, account, conversation, sender) = route.transport_subject();
    let thread = crate::googlechat_conversation::thread_from_session(conversation)?;
    let target = entry.3.as_ref()?;
    let app = entry.9.ledger_app.as_ref()?;
    let duduclaw_knowledge::requester::RequesterIdentity::ChannelUser {
        user_id: Some(user), attested_private: true, ..
    } = &entry.9.requester else {
        return None;
    };
    if channel != "googlechat" || route.agent() != agent
        || user != route.scoped_takeover_person()
        || entry.5.as_deref() != Some(route.session_id().as_str())
        || crate::googlechat_conversation::space_from_session(conversation) != Some(space)
        || target.conversation_audience != crate::approval::ConversationAudience::Private
        || app.client_email() != account
        || target.context.channel != channel || target.context.account_id != account
        || target.context.principal_id != sender
        || target.context.conversation_id != format!("{space}:{thread}")
    {
        return None;
    }
    Some((route.clone(), entry.9.ledger_generation.clone()?, app.clone()))
}

/// One registry entry supplies the requester, storage session and route.
pub(crate) fn scheduled_channel_turn(
    agent: &str, turn: &str,
) -> Option<(duduclaw_knowledge::requester::RequesterIdentity, String, Option<crate::channel_routes::InboundRoute>)> {
    if !valid_turn_id(turn) {
        return None;
    }
    let registry = registry().lock().ok()?;
    let entry = registry.get(&(agent.into(), turn.into()))?.last()?;
    Some((entry.9.requester.clone(), entry.5.clone()?, entry.9.route.clone()))
}

/// The host session captured while this exact employee's turn was running.
/// Model-provided session IDs never reach this table.
pub(crate) fn session_for(agent_id: &str, turn_id: &str) -> Option<String> {
    if !valid_turn_id(turn_id) { return None; }
    registry().lock().unwrap_or_else(|p| p.into_inner())
        .get(&(agent_id.into(), turn_id.into()))
        .and_then(|list| list.last())
        .and_then(|(_, _, _, _, _, session, ..)| session.clone())
}

#[cfg(test)]
mod schedule_sender_tests {
    use super::*;
    #[tokio::test]
    async fn sender_is_captured_from_gateway_scope_and_expires_with_turn() {
        let guard = crate::claude_runner::REPLY_SENDER.scope("sales".into(), async {
            register("sender-bot", "sender-turn", "googlechat:spaces/ORIGIN").unwrap()
        }).await;
        assert_eq!(reply_sender_for("sender-bot", "sender-turn").as_deref(), Some("sales"));
        assert!(reply_sender_for("other-bot", "sender-turn").is_none());
        drop(guard);
        assert!(reply_sender_for("sender-bot", "sender-turn").is_none());
    }

    /// H1: the WebChat origin is captured from the gateway task-local at
    /// registration, exact on employee and turn, and ends with the turn.
    #[tokio::test]
    async fn webchat_origin_is_captured_from_gateway_scope_only() {
        let session = "webchat:webchat:0123456789ab:c1#agent:origin-bot".to_string();
        let guard = crate::scheduled_webchat::ORIGIN_SESSION.scope(session.clone(), async {
            register("origin-bot", "origin-turn", "webchat:origin").unwrap()
        }).await;
        assert_eq!(webchat_origin_for("origin-bot", "origin-turn").as_deref(), Some(session.as_str()));
        assert!(webchat_origin_for("other-bot", "origin-turn").is_none());
        assert!(webchat_origin_for("origin-bot", "other-turn").is_none());
        drop(guard);
        assert!(webchat_origin_for("origin-bot", "origin-turn").is_none());
        // Outside the scope (e.g. a non-WebChat turn) nothing is captured.
        let _plain = register("origin-bot", "plain-turn", "line:abc").unwrap();
        assert!(webchat_origin_for("origin-bot", "plain-turn").is_none());
    }
}

/// Execution provenance belongs to the exact live gateway registration only.
/// Unknown, ended, malformed and other-employee turns carry no authority.
pub fn execution_source_for(agent: &str, turn: &str) -> Option<crate::execution_source::ExecutionSource> {
    if !duduclaw_core::is_valid_agent_id(agent) || !valid_turn_id(turn) { return None; }
    registry().lock().ok()?.get(&(agent.into(), turn.into()))?.last()?.8.clone()
}

pub(crate) fn owner_ask_turn(agent: &str, turn: &str) -> Option<OwnerAskTurn> {
    if !duduclaw_core::is_valid_agent_id(agent) || !valid_turn_id(turn) { return None; }
    let turns = registry().lock().ok()?;
    let entry = turns.get(&(agent.into(), turn.into()))?.last()?;
    Some(OwnerAskTurn {
        registration_id: entry.0, session_id: entry.5.clone(), decision: entry.2.clone(),
        requester: entry.9.requester.clone(), execution: entry.8.clone(), goal: entry.9.goal.clone(),
        paused: entry.9.claimed.load(Ordering::Acquire),
    })
}

/// Recheck the exact registration after async admission, then reserve once.
/// Keep the pause even on uncertain persistence failure; retrying could create
/// a second question. The next integration layer must reconcile durable state.
pub(crate) fn claim_owner_ask(agent: &str, turn: &str, snapshot: &OwnerAskTurn) -> bool {
    let Ok(turns) = registry().lock() else { return false; };
    let Some(entry) = turns.get(&(agent.into(), turn.into())).and_then(|v| v.last()) else { return false; };
    entry.0 == snapshot.registration_id
        && entry.9.claimed.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok()
}
