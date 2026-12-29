//! One AI turn in one live chat session: greet, hand off, route, answer.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use duduclaw_odoo::livechat::rpc::{self, ChatMessage, Session};
use duduclaw_odoo::livechat::{
    html_to_text, is_handoff_request, reply_to_html, route, LivechatConfig, VisitorProfile,
};
use duduclaw_odoo::OdooConnector;
use rusqlite::OptionalExtension;
use tracing::warn;

use super::{classify, commit_state, read_state, Author, SessionState};
#[cfg(test)]
use super::with_state;
use crate::channel_reply::{build_guarded_reply_for_agent, ReplyContext};

pub(super) struct TurnInput {
    /// [`super::instance_tag`] of the Odoo the session lives in.
    pub instance: String,
    pub session: Session,
    /// Unanswered visitor messages, oldest first. May be empty when the turn
    /// only greets.
    pub visitor: Vec<ChatMessage>,
    /// Chatbot-script transcript before `visitor` (first sight only).
    pub earlier: Vec<(Author, ChatMessage)>,
    pub greet: bool,
    pub bot_partner_id: i64,
    pub dialect: rpc::Dialect,
    pub transport_revision: String,
    pub chatbot_partners: HashSet<i64>,
}

pub(super) async fn run(
    home: &Path,
    ctx: &Arc<ReplyContext>,
    conn: &OdooConnector,
    lc: &LivechatConfig,
    input: TurnInput,
    internal: &HashSet<i64>,
) {
    let sid = input.session.id;
    let Some(first) = input.visitor.first() else {
        return;
    };
    let text = input
        .visitor
        .iter()
        .map(|m| html_to_text(&m.body_html))
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if text.is_empty() {
        return;
    }
    let Some(visitor) = visitor_identity(first) else { return; };
    if first.session_id != sid || input.visitor.iter().any(|message| {
        message.session_id != sid || visitor_identity(message) != Some(visitor)
            || classify(message, input.bot_partner_id, internal, &input.chatbot_partners) != Author::Visitor
    }) { return; }
    let principal = visitor.principal(&input.instance);
    let revision = route_revision(lc, &principal);
    if !route_is_current(home, &input, &principal, &revision) { return; }
    let (agent, first_turn) = ensure_routed(home, ctx, conn, lc, &input, &text, &revision, internal).await;
    let Some(agent) = agent else {
        super::update_status(|s| {
            s.message = "此訪客對話的 AI 路由未設定、已失效或已變更。".to_string();
            s.last_error_at = Some(chrono::Utc::now().to_rfc3339());
        });
        if read_state(home, |state| {
            state.instance == input.instance
                && state
                    .sessions
                    .get(&sid)
                    .is_some_and(|row| row.agent.is_empty() && !row.human)
        }) && route_is_current(home, &input, &principal, &revision)
            && !operator_joined_since(conn, sid, input.bot_partner_id, internal, home).await
            && route_is_current(home, &input, &principal, &revision)
        {
            let msg = super::VISITOR_FALLBACK_MESSAGE;
            let _ = rpc::post_reply(conn, sid, &reply_to_html(msg), msg).await;
        }
        return;
    };
    let session_key = super::session_key(&input.instance, sid);
    if !live_route(home, ctx, &input, &session_key, &agent, &principal, &revision).await
        || operator_joined_since(conn, sid, input.bot_partner_id, internal, home).await
        || !live_route(home, ctx, &input, &session_key, &agent, &principal, &revision).await
    { return; }

    if is_handoff_request(&text, &lc.handoff_keywords) && !lc.handoff_user_ids.is_empty() {
        let Some(before) = current_row(home, &input, &agent, &revision).filter(|row| !row.human)
        else {
            return;
        };
        let Ok(generation) = ctx.session_manager.turn_generation(&session_key).await else {
            return;
        };
        if !live_route(
            home,
            ctx,
            &input,
            &session_key,
            &agent,
            &principal,
            &revision,
        )
        .await
            || !handoff_policy_current(home, lc)
        {
            return;
        }
        let mut pending = before.clone();
        pending.human = true;
        pending.human_reason = Some("invite_pending".into());
        if !replace_row(home, &input.instance, sid, &before, &pending) {
            return;
        }
        if !live_identity(home, ctx, &input, &session_key, &agent, &principal, &revision).await
            || ctx.session_manager.turn_generation(&session_key).await.ok() != Some(generation.clone())
            || !route_is_current(home, &input, &principal, &revision)
            || !handoff_policy_current(home, lc)
            || current_row(home, &input, &agent, &revision).as_ref() != Some(&pending)
        {
            let _ = replace_row(home, &input.instance, sid, &pending, &before);
            return;
        }
        // An interrupted or ambiguous invite stays pending for operator reconciliation.
        let invite = rpc::invite_users(conn, sid, &lc.handoff_user_ids).await;
        if !provider_session_current(conn, &input, visitor, pending.last_id, internal).await
            || !live_identity(
                home,
                ctx,
                &input,
                &session_key,
                &agent,
                &principal,
                &revision,
            )
            .await
            || ctx.session_manager.turn_generation(&session_key).await.ok()
                != Some(generation.clone())
            || !route_is_current(home, &input, &principal, &revision)
            || !handoff_policy_current(home, lc)
        {
            return;
        }
        match invite {
            Ok(n) if n > 0 => {
                let mut handed_off = pending.clone();
                handed_off.human_reason = Some("visitor_requested".into());
                if !replace_row(home, &input.instance, sid, &pending, &handed_off) {
                    return;
                }
                let message = lc.handoff_message.trim();
                if !message.is_empty()
                    && live_identity(
                        home,
                        ctx,
                        &input,
                        &session_key,
                        &agent,
                        &principal,
                        &revision,
                    )
                    .await
                    && ctx.session_manager.turn_generation(&session_key).await.ok()
                        == Some(generation.clone())
                    && provider_session_current(conn, &input, visitor, handed_off.last_id, internal).await
                    && local_generation_current(home, &session_key, &agent, generation.as_deref())
                    && route_is_current(home, &input, &principal, &revision)
                    && handoff_policy_current(home, lc)
                    && current_row(home, &input, &agent, &revision).as_ref() == Some(&handed_off)
                {
                    let _ = rpc::post_reply(conn, sid, &reply_to_html(message), message).await;
                }
                return;
            }
            Ok(0) if replace_row(home, &input.instance, sid, &pending, &before) => {}
            _ => return,
        }
    }
    if input.greet && !lc.greeting.trim().is_empty()
        && live_route(home, ctx, &input, &session_key, &agent, &principal, &revision).await
        && let Some(before) = current_row(home, &input, &agent, &revision).filter(|row| !row.human)
        && let Ok(generation) = ctx.session_manager.turn_generation(&session_key).await
        && claim_greeting(home, &input.instance, sid, &agent, &revision)
    {
        let mut claimed = before.clone();
        claimed.greeted = true;
        if !provider_session_current(conn, &input, visitor, claimed.last_id, internal).await
            || !local_generation_current(home, &session_key, &agent, generation.as_deref())
            || !route_is_current(home, &input, &principal, &revision)
            || super::worker::load_config(home).1.greeting != lc.greeting
            || current_row(home, &input, &agent, &revision).as_ref() != Some(&claimed)
        {
            let _ = replace_row(home, &input.instance, sid, &claimed, &before);
            return;
        }
        let greeting = lc.greeting.trim();
        if rpc::post_reply(conn, sid, &reply_to_html(greeting), greeting).await.is_err() {
            warn!(session = sid, "odoo livechat: greeting delivery was not confirmed");
        }
    }
    if !live_route(home, ctx, &input, &session_key, &agent, &principal, &revision).await { return; }
    let prompt = if first_turn {
        let mut p = context_line(home, sid);
        let transcript = chatbot_transcript(&input.earlier);
        if !transcript.is_empty() {
            p.push_str("\n[訪客先前與聊天機器人的對話]\n");
            p.push_str(&transcript);
            p.push_str("\n[訪客的新訊息]");
        }
        format!("{p}\n{text}")
    } else {
        text
    };
    // Exclude anonymous public guests from human interactive throttling (spec B.1.3).
    let guarded = crate::interactive_activity::human_turn_scope_if(
        home,
        matches!(visitor, VisitorIdentity::Partner(_)),
        build_guarded_reply_for_agent(&prompt, ctx, &agent, &session_key, &principal, None),
    )
    .await;
    if !guarded.still_valid().await || guarded.text.trim().is_empty() {
        warn!(session = sid, "odoo livechat: reply withdrawn or empty — nothing posted");
        return;
    }

    // The provider cursor is the last awaited check before starting the send.
    let Some(current) = current_row(home, &input, &agent, &revision).filter(|row| !row.human) else {
        guarded.refuse_delivery();
        return;
    };
    let Ok(generation) = ctx.session_manager.turn_generation(&session_key).await else {
        guarded.refuse_delivery();
        return;
    };
    if !live_route(home, ctx, &input, &session_key, &agent, &principal, &revision).await
        || !guarded.still_valid().await
        || !provider_session_current(conn, &input, visitor, current.last_id, internal).await
        || !local_generation_current(home, &session_key, &agent, generation.as_deref())
        || !route_is_current(home, &input, &principal, &revision)
        || current_row(home, &input, &agent, &revision).as_ref() != Some(&current)
    {
        guarded.refuse_delivery();
        return;
    }
    let reply = guarded.text.trim();
    match rpc::post_reply(conn, sid, &reply_to_html(reply), reply).await {
        Ok(_) => {
            let mut delivered = current.clone();
            delivered.replies = delivered.replies.saturating_add(1);
            delivered.context_sent = true;
            delivered.last_activity = chrono::Utc::now().to_rfc3339();
            let _ = replace_row(home, &input.instance, sid, &current, &delivered);
        }
        Err(_) => warn!(session = sid, "odoo livechat: posting the reply failed"),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum VisitorIdentity { Partner(i64), Guest(i64) }

impl VisitorIdentity {
    fn principal(self, instance: &str) -> String {
        match self {
            Self::Partner(id) => format!("odoo-{instance}-partner-{id}"),
            Self::Guest(id) => format!("odoo-{instance}-guest-{id}"),
        }
    }
}

fn visitor_identity(message: &ChatMessage) -> Option<VisitorIdentity> {
    match (message.author_partner_id, message.author_guest_id) {
        (Some(id), _) if id > 0 => Some(VisitorIdentity::Partner(id)),
        (None, Some(id)) if id > 0 => Some(VisitorIdentity::Guest(id)),
        _ => None,
    }
}

fn legacy_visitor_history(
    messages: &[ChatMessage], input: &TurnInput, current: VisitorIdentity, internal: &HashSet<i64>,
) -> Option<String> {
    let first_new = input.visitor.first()?.id;
    let mut previous_id = 0;
    let mut latest_visitor_id = 0;
    let mut latest_answer_id = 0;
    let mut current_seen = false;
    let mut authorized_text = Vec::new();
    for message in messages {
        if message.session_id != input.session.id || message.id <= previous_id {
            return None;
        }
        previous_id = message.id;
        let author = classify(
            message,
            input.bot_partner_id,
            internal,
            &input.chatbot_partners,
        );
        if author == Author::Operator
            || (author == Author::Visitor && visitor_identity(message) != Some(current))
        {
            return None;
        }
        if message.id == first_new {
            current_seen = author == Author::Visitor && visitor_identity(message) == Some(current);
        }
        if message.id >= first_new {
            continue;
        }
        match author {
            Author::Visitor => {
                latest_visitor_id = message.id;
                authorized_text.push(html_to_text(&message.body_html));
            }
            Author::Bot if latest_visitor_id > 0 => latest_answer_id = message.id,
            _ => {}
        }
    }
    (current_seen && latest_answer_id > latest_visitor_id).then(|| authorized_text.join("\n"))
}

#[allow(clippy::too_many_arguments)]
async fn ensure_routed(
    home: &Path, ctx: &ReplyContext, conn: &OdooConnector, config: &LivechatConfig,
    input: &TurnInput, visitor_text: &str, revision: &str, internal: &HashSet<i64>,
) -> (Option<String>, bool) {
    let sid = input.session.id;
    let Some(stored) = read_state(home, |state| {
        (state.instance == input.instance).then(|| state.sessions.get(&sid).cloned()).flatten()
    }).filter(|state| !state.human) else { return (None, false); };
    let first = &input.visitor[0];
    let session_key = super::session_key(&input.instance, sid);
    let mut audience_text = visitor_text.to_string();
    let mut policy = config.clone();
    let mut legacy_generation = None;
    if !stored.agent.is_empty() {
        if stored.route_revision.is_empty() {
            let Ok(messages) = rpc::messages_since(conn, &[(sid, 0)]).await else { return (None, false); };
            let partners: Vec<_> = messages.iter().filter_map(|message| message.author_partner_id).collect();
            let Ok(verified_internal) = rpc::internal_partner_ids(conn, &partners).await else { return (None, false); };
            let Some(prior) = visitor_identity(first).and_then(|visitor| legacy_visitor_history(
                &messages, input, visitor, &verified_internal.into_iter().collect(),
            )) else { return (None, false); };
            if ctx.session_manager.existing_session_agent(&session_key).await.ok().flatten().as_deref() != Some(stored.agent.as_str()) {
                return (None, false);
            }
            if !ctx.session_manager.session_origin(&session_key).await.ok().flatten()
                .is_some_and(|origin| origin.kind() == crate::session_origin::OriginKind::PublicVisitor)
            { return (None, false); }
            let Ok(Some(generation)) = ctx.session_manager.turn_generation(&session_key).await else { return (None, false); };
            legacy_generation = Some(generation);
            audience_text = format!("{prior}\n{visitor_text}");
        } else if stored.route_revision != revision {
            return (None, false);
        } else if let Some(rule) = policy.audience_rules.iter_mut().find(|rule| {
            stored.rule.as_deref() == Some(rule.name.trim()) && stored.agent == rule.agent.trim()
        }) {
            // Keyword admission was proven when this visitor entered this same policy.
            // Current partner, channel and audience predicates are still evaluated below.
            rule.keywords.clear();
        }
    }
    let facts = rpc::visitor_facts(
        conn, &input.session, first.author_partner_id, first.author_guest_id, &mut HashMap::new(),
    ).await;
    let profile = VisitorProfile {
        livechat_channel_id: input.session.livechat_channel_id,
        chatbot_script_id: facts.chatbot_script_id, country_code: facts.country_code.clone(),
        lang: facts.lang.clone(), logged_in: facts.logged_in, partner_tags: facts.partner_tags.clone(),
        visitor_text: audience_text,
    };
    let decision = route(&policy, &profile);
    if !stored.agent.is_empty() && (stored.agent != decision.agent || stored.rule != decision.rule) { return (None, false); }
    let Some(agent) = resolve_agent(ctx, &decision.agent).await else { return (None, false); };
    if !ctx.session_manager.session_matches_agent(&session_key, &agent).await.unwrap_or(false)
        || !visitor_identity(first).is_some_and(|visitor| route_is_current(home, input, &visitor.principal(&input.instance), revision))
    { return (None, false); }
    if let Some(generation) = legacy_generation
        && ctx.session_manager.turn_generation(&session_key).await.ok().flatten().as_deref() != Some(generation.as_str())
    { return (None, false); }
    if stored.route_revision.is_empty() && !commit_state(home, |state| {
        if state.instance != input.instance { return false; }
        let Some(row) = state.sessions.get_mut(&sid).filter(|row| &**row == &stored) else { return false; };
        row.agent = agent.clone();
        row.route_revision = revision.into();
        if !stored.agent.is_empty() { row.greeted = true; }
        row.rule = decision.rule.clone();
        row.country = facts.country_code;
        row.lang = facts.lang;
        row.logged_in = facts.logged_in;
        true
    }) { return (None, false); }
    (Some(agent), !stored.context_sent)
}

fn claim_greeting(home: &Path, instance: &str, sid: i64, agent: &str, revision: &str) -> bool {
    commit_state(home, |state| {
        if state.instance != instance { return false; }
        let Some(row) = state.sessions.get_mut(&sid).filter(|row| !row.greeted && !row.human
            && row.replies == 0 && row.agent == agent && row.route_revision == revision) else { return false; };
        row.greeted = true;
        true
    })
}

fn replace_row(
    home: &Path,
    instance: &str,
    sid: i64,
    expected: &SessionState,
    next: &SessionState,
) -> bool {
    commit_state(home, |state| {
        if state.instance != instance {
            return false;
        }
        let Some(row) = state
            .sessions
            .get_mut(&sid)
            .filter(|row| &**row == expected)
        else {
            return false;
        };
        *row = next.clone();
        true
    })
}

fn current_row(
    home: &Path,
    input: &TurnInput,
    agent: &str,
    revision: &str,
) -> Option<SessionState> {
    read_state(home, |state| {
        if state.instance != input.instance {
            return None;
        }
        state
            .sessions
            .get(&input.session.id)
            .filter(|row| row.agent == agent && row.route_revision == revision)
            .cloned()
    })
}

async fn live_identity(home: &Path, ctx: &ReplyContext, input: &TurnInput, session: &str, agent: &str, principal: &str, revision: &str) -> bool {
    ctx.session_manager.session_matches_agent(session, agent).await.unwrap_or(false)
        && resolve_agent(ctx, agent).await.is_some()
        && route_is_current(home, input, principal, revision)
}

async fn live_route(
    home: &Path,
    ctx: &ReplyContext,
    input: &TurnInput,
    session: &str,
    agent: &str,
    principal: &str,
    revision: &str,
) -> bool {
    live_identity(home, ctx, input, session, agent, principal, revision).await
        && current_row(home, input, agent, revision).is_some_and(|row| !row.human)
}

fn route_revision(config: &LivechatConfig, principal: &str) -> String {
    let policy = serde_json::to_string(&(
        config.enabled, &config.bot_username, &config.livechat_channel_ids,
        &config.default_agent, &config.audience_rules,
    )).expect("Odoo audience policy serializes");
    crate::channel_ingress::digest(&["odoo-livechat", principal, &policy])
}

fn route_is_current(home: &Path, input: &TurnInput, principal: &str, revision: &str) -> bool {
    let (_, config, table) = super::worker::load_config(home);
    config.enabled && super::legacy_connection(&table).is_ok()
        && super::worker::fingerprint(&table) == input.transport_revision
        && route_revision(&config, principal) == revision
}

fn handoff_policy_current(home: &Path, expected: &LivechatConfig) -> bool {
    let (_, config, _) = super::worker::load_config(home);
    config.enabled
        && config.handoff_user_ids == expected.handoff_user_ids
        && config.handoff_keywords == expected.handoff_keywords
        && config.handoff_message == expected.handoff_message
}

/// Only a currently available employee explicitly selected by the audience policy.
async fn resolve_agent(ctx: &ReplyContext, configured: &str) -> Option<String> {
    let reg = ctx.registry.read().await;
    if configured.is_empty() || crate::channel_routes::active_profile(&ctx.home_dir, configured) != Ok(true) {
        return None;
    }
    if reg
        .get(configured)
        .is_some_and(|agent| agent.config.agent.status.is_operational() && !crate::machine_employee::requires_admin(agent))
    {
        return Some(configured.to_string());
    }
    warn!(agent = %configured, "odoo livechat: configured AI employee is not loaded");
    None
}

#[cfg(test)]
mod routing_tests {
    use super::*;

    fn message(id: i64, partner: Option<i64>, guest: Option<i64>) -> ChatMessage {
        ChatMessage { id, session_id: 9, author_partner_id: partner, author_guest_id: guest,
            body_html: "<p>Synthetic</p>".into(), create_date: String::new() }
    }

    #[test]
    fn rm246_odoo_legacy_visitor_and_greeting_receipts_are_bound_to_one_session() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let input = TurnInput {
            instance: "fixture".into(), session: Session { id: 9, livechat_channel_id: Some(1), country_id: None,
                anonymous_name: String::new(), chatbot_step_id: None, member_partner_ids: vec![101] },
            visitor: vec![message(5, None, Some(72))], earlier: vec![], greet: true, bot_partner_id: 101,
            dialect: rpc::Dialect { has_livechat_active: true, has_anonymous_name: true },
            transport_revision: String::new(), chatbot_partners: HashSet::new(),
        };
        let legacy = vec![message(1, None, Some(72)), message(2, Some(101), None), message(5, None, Some(72))];
        assert!(legacy_visitor_history(&legacy, &input, VisitorIdentity::Guest(72), &HashSet::new()).is_some());
        assert!(legacy_visitor_history(&legacy, &input, VisitorIdentity::Guest(73), &HashSet::new()).is_none());
        assert!(legacy_visitor_history(&legacy[..1], &input, VisitorIdentity::Guest(72), &HashSet::new()).is_none());
        let mut unanswered = legacy.clone();
        unanswered.insert(2, message(3, None, Some(72)));
        assert!(
            legacy_visitor_history(
                &unanswered,
                &input,
                VisitorIdentity::Guest(72),
                &HashSet::new()
            )
            .is_none()
        );
        let mut operator = legacy.clone();
        operator.insert(2, message(3, Some(111), None));
        assert!(
            legacy_visitor_history(
                &operator,
                &input,
                VisitorIdentity::Guest(72),
                &HashSet::from([111])
            )
            .is_none()
        );
        let mut unordered = legacy.clone();
        unordered.reverse();
        assert!(
            legacy_visitor_history(
                &unordered,
                &input,
                VisitorIdentity::Guest(72),
                &HashSet::new()
            )
            .is_none()
        );
        let mut mixed = legacy;
        mixed.insert(2, message(3, None, Some(73)));
        assert!(legacy_visitor_history(&mixed, &input, VisitorIdentity::Guest(72), &HashSet::new()).is_none());
        with_state(home, |state| {
            state.instance = input.instance.clone();
            state.sessions.insert(9, crate::odoo_livechat::SessionState { agent: "worker".into(), ..Default::default() });
        });
        assert!(!claim_greeting(home, "fixture", 9, "worker", "current"));
        with_state(home, |state| {
            let row = state.sessions.get_mut(&9).unwrap();
            row.route_revision = "current".into();
            row.human = true;
        });
        assert!(!claim_greeting(home, "fixture", 9, "worker", "current"));
        assert!(crate::odoo_livechat::resume_session(home, 9));
        assert!(!claim_greeting(
            home,
            "another-instance",
            9,
            "worker",
            "current"
        ));
        assert!(!claim_greeting(home, "fixture", 9, "worker", "revoked"));
        assert!(claim_greeting(home, "fixture", 9, "worker", "current"));
        assert!(crate::odoo_livechat::BridgeState::load(home).sessions[&9].greeted);
        assert!(!claim_greeting(
            home,
            "fixture",
            9,
            "another-agent",
            "current"
        ));
        let before = current_row(home, &input, "worker", "current").unwrap();
        let mut pending = before.clone();
        pending.human = true;
        pending.human_reason = Some("invite_pending".into());
        assert!(replace_row(home, "fixture", 9, &before, &pending));
        assert!(crate::odoo_livechat::resume_session(home, 9));
        let mut handed_off = pending.clone();
        handed_off.human_reason = Some("visitor_requested".into());
        assert!(!replace_row(home, "fixture", 9, &pending, &handed_off));
        assert!(!replace_row(
            home,
            "another-instance",
            9,
            &before,
            &handed_off
        ));
        assert!(!claim_greeting(home, "fixture", 9, "worker", "current"));
    }

    #[tokio::test]
    async fn rm246_odoo_last_send_check_rejects_a_reset_session_generation() {
        let (home, ctx, _runtime, _calls) =
            crate::channel_reply::entry_gate_test_helpers::owned_channel(duduclaw_core::types::RuntimeType::Codex).await;
        let sid = super::super::session_key("fixture", 9);
        assert!(local_generation_current(home.path(), &sid, "worker", None));
        let first = ctx.session_manager.get_or_create(&sid, "worker").await.unwrap();
        assert!(local_generation_current(home.path(), &sid, "worker", Some(&first.created_at)));
        ctx.session_manager.delete_session(&sid).await.unwrap();
        let replacement = ctx.session_manager.get_or_create(&sid, "worker").await.unwrap();
        assert!(!local_generation_current(home.path(), &sid, "worker", Some(&first.created_at)));
        assert!(local_generation_current(home.path(), &sid, "worker", Some(&replacement.created_at)));
    }

    #[tokio::test]
    async fn rm246_odoo_visitors_require_explicit_current_audience() {
        let (_home, ctx, _runtime, _calls) = crate::channel_reply::entry_gate_test_helpers::owned_channel(duduclaw_core::types::RuntimeType::Codex).await;
        let ctx = Arc::new(ctx);
        assert_eq!(resolve_agent(&ctx, "").await, None);
        assert_eq!(resolve_agent(&ctx, "worker").await.as_deref(), Some("worker"));
        let mut policy = LivechatConfig { enabled: true, default_agent: "worker".into(), ..Default::default() };
        let before = route_revision(&policy, "synthetic-guest-1");
        assert_ne!(route_revision(&policy, "synthetic-guest-2"), before);
        policy.default_agent = "main".into();
        assert_ne!(route_revision(&policy, "synthetic-guest-1"), before);
    }
}

/// One line of context for the first turn, so the employee knows it is on
/// the company website's live chat and who it is talking to. Built only
/// from Odoo facts, never from visitor text.
fn context_line(home: &Path, sid: i64) -> String {
    read_state(home, |st| {
        let Some(s) = st.sessions.get(&sid) else {
            return "[Odoo 網站線上客服]".to_string();
        };
        let mut parts = vec!["Odoo 網站線上客服".to_string()];
        if !s.visitor_name.is_empty() {
            parts.push(format!("訪客：{}", s.visitor_name));
        }
        parts.push(if s.logged_in { "已登入會員" } else { "未登入訪客" }.to_string());
        if let Some(c) = &s.country {
            parts.push(format!("國家：{c}"));
        }
        if let Some(l) = &s.lang {
            parts.push(format!("語言：{l}"));
        }
        if let Some(r) = &s.rule {
            parts.push(format!("分眾：{r}"));
        }
        format!("[{}]", parts.join("｜"))
    })
}

/// `聊天機器人：…` / `訪客：…` lines, oldest first, capped so a long
/// script cannot crowd out the actual question.
fn chatbot_transcript(earlier: &[(Author, ChatMessage)]) -> String {
    const MAX_LINES: usize = 20;
    let lines: Vec<String> = earlier
        .iter()
        .filter_map(|(who, m)| {
            let text = html_to_text(&m.body_html);
            if text.is_empty() {
                return None;
            }
            let label = if *who == Author::Visitor { "訪客" } else { "聊天機器人" };
            Some(format!("{label}：{}", duduclaw_core::truncate_chars(&text, 300)))
        })
        .collect();
    let skip = lines.len().saturating_sub(MAX_LINES);
    lines[skip..].join("\n")
}

fn local_generation_current(home: &Path, session: &str, agent: &str, generation: Option<&str>) -> bool {
    let Ok(db) = crate::session_origin::store::open_existing_sessions(home, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else { return false; };
    let found = db.query_row(
        "SELECT agent_id,created_at FROM sessions WHERE id=?1",
        [session], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    ).optional();
    match (found, generation) {
        (Ok(None), None) => true,
        (Ok(Some((id, stamp))), Some(expected)) => id == agent && stamp == expected,
        _ => false,
    }
}

async fn provider_session_current(
    conn: &OdooConnector,
    input: &TurnInput,
    visitor: VisitorIdentity,
    cursor: i64,
    internal: &HashSet<i64>,
) -> bool {
    let sid = input.session.id;
    let Ok(sessions) = rpc::active_sessions(conn, input.dialect, input.bot_partner_id).await else {
        return false;
    };
    if !sessions.iter().any(|session| {
        session.id == sid
            && session.livechat_channel_id == input.session.livechat_channel_id
            && session.member_partner_ids.contains(&input.bot_partner_id)
    }) {
        return false;
    }
    let Ok(messages) = rpc::messages_since(conn, &[(sid, cursor)]).await else {
        return false;
    };
    let partners: Vec<_> = messages
        .iter()
        .filter_map(|message| message.author_partner_id)
        .filter(|id| *id != input.bot_partner_id && !internal.contains(id))
        .collect();
    let mut internal = internal.clone();
    let refreshed_partners = !partners.is_empty();
    if refreshed_partners {
        let Ok(verified) = rpc::internal_partner_ids(conn, &partners).await else {
            return false;
        };
        internal.extend(verified);
    }
    let mut last = cursor;
    let authorized = messages.iter().all(|message| {
        if message.session_id != sid || message.id <= last {
            return false;
        }
        last = message.id;
        match classify(
            message,
            input.bot_partner_id,
            &internal,
            &input.chatbot_partners,
        ) {
            Author::Operator => false,
            Author::Visitor => visitor_identity(message) == Some(visitor),
            _ => true,
        }
    });
    authorized && (!refreshed_partners || rpc::messages_since(conn, &[(sid, last)]).await.is_ok_and(|recent| recent.is_empty()))
}

/// Whether an internal user other than the bot posted after the cursor.
/// An unavailable operator check withholds the outbound reply.
async fn operator_joined_since(
    conn: &OdooConnector,
    sid: i64,
    bot_partner_id: i64,
    internal: &HashSet<i64>,
    home: &Path,
) -> bool {
    let cursor = read_state(home, |st| st.sessions.get(&sid).map(|s| s.last_id).unwrap_or(0));
    let Ok(msgs) = rpc::messages_since(conn, &[(sid, cursor)]).await else {
        return true;
    };
    let unknown: Vec<i64> = msgs
        .iter()
        .filter_map(|m| m.author_partner_id)
        .filter(|p| *p != bot_partner_id && !internal.contains(p))
        .collect();
    let mut internal = internal.clone();
    if !unknown.is_empty() {
        let Ok(more) = rpc::internal_partner_ids(conn, &unknown).await else { return true; };
        internal.extend(more);
    }
    let empty = HashSet::new();
    msgs.iter()
        .any(|m| classify(m, bot_partner_id, &internal, &empty) == Author::Operator)
}
