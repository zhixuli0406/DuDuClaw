//! Transport receipts for question cards, completely separate from approvals.
use std::path::Path;
use chrono::Utc;
use rusqlite::{params, OptionalExtension};
use crate::{approval::{DecisionContext, chat_admin::press::PressOrigin},
    channel_reply::ReplyContext, decision_action::{DecisionAction, DecisionSource, DecisionAct}};
use super::{chat::REFUSED, store::{Ask, Store}, surface::Target, state::Answer, text::Language};

pub(super) fn migrate(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
    tx.execute_batch("CREATE TABLE IF NOT EXISTS owner_ask_cards (
        token TEXT PRIMARY KEY, ask_id TEXT NOT NULL, revision TEXT NOT NULL,
        target_json TEXT NOT NULL, account TEXT NOT NULL, message TEXT, actual_chat TEXT,
        delivered INTEGER NOT NULL DEFAULT 0);
        CREATE TRIGGER IF NOT EXISTS owner_ask_cards_delete AFTER DELETE ON owner_asks
            BEGIN DELETE FROM owner_ask_cards WHERE ask_id=OLD.id; END;")
        .map_err(|e| e.to_string())
}

async fn revision(home: &Path, ask: &Ask) -> Result<String, String> {
    if ask.kind == "goal" {
        let row = crate::task_store::TaskStore::open(home)?.get_task(&ask.ref_id).await?.ok_or(REFUSED)?;
        let q = row.pending_question_json.as_deref()
            .and_then(|s| serde_json::from_str::<crate::task_store::PendingQuestion>(s).ok());
        if row.status != "needs_human" || row.assigned_to != ask.agent_id
            || q.and_then(|q| q.owner_ask_id).as_deref() != Some(ask.id.as_str()) { return Err(REFUSED.into()); }
        Ok(row.updated_at)
    } else { Ok(format!("{}:{}", ask.id, ask.asked_at)) }
}

/// Network success and its receipt precede the delivered-surface stamp.
pub(crate) async fn send(home: &Path, ask: &Ask, target: &Target, text: &str, card: bool) -> Result<(), String> {
    super::surface::validate(home, ask, target)?;
    if target.channel == "webchat" {
        if card { return crate::scheduled_webchat::deliver_owner_question(home, &ask.agent_id, &target.chat, ask, text).await; }
        return crate::scheduled_webchat::deliver_reminder(home, &ask.agent_id, &target.chat, text).await;
    }
    crate::product_policy::require_channel(home, &target.channel)?;
    let token = crate::goal_notify::channel_token_for_target(home, &ask.agent_id, &target.channel, &target.chat)
        .await.ok_or(REFUSED)?;
    let language = Language::load(home).await;
    let receipt = format!("q{}", uuid::Uuid::new_v4().simple());
    if card {
        let account_owner = if target.channel == "googlechat" {
            if crate::agent_channels::store::agent_has_googlechat_section(home, &ask.agent_id) { Some(ask.agent_id.clone()) }
            else { match crate::agent_channels::gchat_spaces::app_for_space(home, &target.chat) {
                Some(crate::agent_channels::gchat_spaces::SpaceApp::Agent(agent)) => Some(agent), _ => None,
            } }
        } else {
            crate::config_crypto::resolve_agent_channel_token_owner_via_reports_to(home, &ask.agent_id, &target.channel).await
                .and_then(|(owner, secret)| (secret.expose_owned() == token).then_some(owner))
        };
        let revision = revision(home, ask).await?;
        Store::existing(home)?.connection()?.execute("INSERT INTO owner_ask_cards(token,ask_id,revision,target_json,account)
            VALUES (?1,?2,?3,?4,?5)", params![receipt, ask.id, revision,
                serde_json::to_string(target).map_err(|e| e.to_string())?,
                crate::chat_link_intercept::account_label(&target.channel,
                    account_owner.as_deref())])
            .map_err(|e| e.to_string())?;
    }
    let markup = card.then(|| crate::goal_notify::reply::render_question_markup_for(
        &target.channel, &receipt, &ask.options, DecisionSource::OwnerAsk, language)).flatten();
    // Recheck after config/token reads, at the external write boundary.
    super::surface::validate(home, ask, target)?;
    let http = reqwest::Client::new();
    let pushed = if target.channel == "googlechat" {
        let markup = if crate::decision_notify::card_shows_buttons(home, "googlechat", &target.chat,
            Some(&ask.agent_id), DecisionSource::Goal, &receipt).await { markup } else { None };
        crate::googlechat::send_owner_question(home, &ask.agent_id, &target.chat, target.thread.as_deref(), text, markup)
            .await.map_err(|e| e.to_string())?.map(|message_id|
                crate::decision_card::PushedMessage { edit_chat_id: target.chat.clone(), message_id })
    } else if matches!(target.channel.as_str(), "telegram" | "discord" | "slack" | "line") {
        crate::channel_sender::send_owner_question(&http, &target.channel, &token, &target.chat, text,
            markup, target.thread.as_deref(), target.private_turn).await?
    } else {
        if !crate::channel_sender::send_plain_text(home, &http, &target.channel, &token, &target.chat, text).await {
            return Err("owner question delivery failed".into());
        }
        None
    };
    if card {
        if crate::channel_capabilities::supports(&target.channel, crate::channel_capabilities::Capability::InteractiveButtons)
            && target.channel != "line" && pushed.is_none() { return Err("owner question receipt missing".into()); }
        Store::existing(home)?.connection()?.execute("UPDATE owner_ask_cards SET delivered=1,message=?2,actual_chat=?3 WHERE token=?1",
            params![receipt, pushed.as_ref().map(|p| &p.message_id),
                pushed.as_ref().map(|p| p.edit_chat_id.as_str()).unwrap_or(&target.chat)]).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(crate) async fn deliver(home: &Path, ask: &Ask) -> Result<Target, String> {
    let store = Store::existing(home)?;
    if let Some(target) = super::surface::delivered(home, &ask.id)? {
        if ask.delivered_surface.is_some() { return Ok(target); }
    }
    let targets = super::surface::candidates(home, ask, Utc::now()).await?;
    if targets.is_empty() { return Err("owner question destination unavailable".into()); }
    if !store.begin_sending(&ask.id)? { return Err("owner question already sending or resolved".into()); }
    let text = Language::load(home).await.card(ask);
    let mut error = "owner question destination unavailable".to_string();
    for target in targets {
        match send(home, ask, &target, &text, true).await {
            Ok(()) => {
                super::surface::record(home, ask, &target)?;
                if !store.finish_sending(&ask.id, &target.key())? { return Err(REFUSED.into()); }
                return Ok(target);
            }
            Err(e) => error = e,
        }
    }
    store.connection()?.execute("UPDATE owner_asks SET state='waiting' WHERE id=?1 AND state='sending' AND delivered_surface IS NULL",
        [&ask.id]).map_err(|e| e.to_string())?;
    Err(error)
}

struct Receipt { ask: Ask, target: Target, revision: String, account: String, message: Option<String>, actual_chat: String }
fn receipt(home: &Path, token: &str) -> Result<Receipt, String> {
    let store = Store::existing(home)?;
    let (id, revision, raw, account, message, actual_chat): (String, String, String, String, Option<String>, String) =
        store.connection()?.query_row("SELECT ask_id,revision,target_json,account,message,actual_chat
            FROM owner_ask_cards WHERE token=?1 AND delivered=1", [token],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).map_err(|_| REFUSED)?;
    Ok(Receipt { ask: store.get(&id)?.ok_or(REFUSED)?, target: serde_json::from_str(&raw).map_err(|_| REFUSED)?,
        revision, account, message, actual_chat })
}

fn verified_owner(home: &Path, ask: &Ask, context: &DecisionContext, private: bool) -> Result<String, String> {
    context.validate().map_err(|_| REFUSED)?;
    if !private { return Err(REFUSED.into()); }
    let db = crate::decision_notify::open_user_db_read_only(home)?.ok_or(REFUSED)?;
    let user = crate::googlechat_identity::verified_user_id(home, &db, &context.channel, &context.principal_id)?.ok_or(REFUSED)?;
    if Some(user.as_str()) != ask.owner_user_id.as_deref() { return Err(REFUSED.into()); }
    Ok(user)
}

async fn validate(home: &Path, row: &Receipt, context: &DecisionContext, origin: &PressOrigin) -> Result<String, String> {
    let user = verified_owner(home, &row.ask, context, origin.private)?;
    let conversation = if context.channel == "slack" {
        row.target.thread.as_ref().map(|t| format!("{}:{t}", row.actual_chat)).unwrap_or_else(|| row.actual_chat.clone())
    } else { row.actual_chat.clone() };
    if row.target.channel != context.channel || conversation != context.conversation_id
        || row.actual_chat != origin.dm || row.account != origin.account
        || row.target.account_id.as_deref().is_some_and(|account| account != context.account_id)
        || (context.channel != "line" && (row.message.is_none() || row.message != origin.message_id))
        || !row.ask.state.pending() || row.ask.expires_at <= Utc::now().timestamp_millis()
        || revision(home, &row.ask).await? != row.revision { return Err(REFUSED.into()); }
    super::surface::validate(home, &row.ask, &row.target)?;
    Ok(user)
}

async fn answer(home: &Path, ask: &Ask, user: &str, surface: &str, answer: Answer, revision: Option<&str>) -> Result<(), String> {
    if ask.kind == "chat" {
        // Durable queue: the lock-holder resumes through the ordinary chat
        // pipeline and writes the same owner_answer envelope as typed answers.
        let store = Store::existing(home)?;
        let _resolved = store.answer_and_queue_chat(&ask.id, super::state::VerifiedAnswer { by: user, surface, answer, elsewhere: false }, Utc::now())?
            .ok_or(REFUSED)?;
        Ok(())
    } else { super::background::answer(home, &ask.id, user, surface, answer, revision).await }
}

pub(crate) async fn press(ctx: &ReplyContext, context: &DecisionContext, origin: &PressOrigin, action: &DecisionAction) -> Result<String, String> {
    if action.source != DecisionSource::OwnerAsk || action.act != DecisionAct::Reply { return Err(REFUSED.into()); }
    let (token, index) = action.id.split_once('.').map_or((action.id.as_str(), None), |(token, i)| (token, Some(i)));
    let row = receipt(&ctx.home_dir, token)?;
    let user = validate(&ctx.home_dir, &row, context, origin).await?;
    let language = Language::load(&ctx.home_dir).await;
    let Some(index) = index else { return Ok(language.hint().into()); };
    let index: usize = index.parse().map_err(|_| REFUSED)?;
    if index >= row.ask.options.len() { return Err(REFUSED.into()); }
    answer(&ctx.home_dir, &row.ask, &user, &row.target.key(), Answer::Option(index), Some(&row.revision)).await?;
    Ok(language.received().into())
}

pub(crate) fn parse_answer(text: &str, options: usize) -> Result<Answer, String> {
    let text = crate::goal_notify::reply::validate_note(text)?;
    if text.bytes().all(|b| b.is_ascii_digit()) {
        let number: usize = text.parse().map_err(|_| REFUSED)?;
        if number == 0 || number > options { return Err(REFUSED.into()); }
        return Ok(Answer::Option(number - 1));
    }
    Ok(Answer::Text(text.into()))
}

pub(crate) async fn text_reply(ctx: &ReplyContext, context: &DecisionContext, origin: &PressOrigin,
    scope: crate::decision_notify::DecisionAccessScope<'_>, text: &str)
    -> Option<Result<String, String>> {
    let path = crate::fs_safe::sqlite::database_path(&ctx.home_dir, super::store::DATABASE);
    if !path.exists() { return None; }
    let token = (|| -> Result<Option<String>, String> {
        let conn = Store::existing(&ctx.home_dir)?.connection()?;
        conn.query_row("SELECT token FROM owner_ask_cards WHERE delivered=1 AND actual_chat=?1
            AND message=?2 AND json_extract(target_json,'$.channel')=?3 ORDER BY rowid DESC LIMIT 1",
            params![origin.dm, origin.message_id, context.channel], |r| r.get(0))
            .optional().map_err(|e| e.to_string())
    })();
    match token {
        Ok(Some(token)) => Some(async {
            crate::decision_notify::check_trusted_decision_access(ctx, context, scope, text).await?;
            let row = receipt(&ctx.home_dir, &token)?;
            let user = validate(&ctx.home_dir, &row, context, origin).await?;
            answer(&ctx.home_dir, &row.ask, &user, &row.target.key(), parse_answer(text, row.ask.options.len())?, Some(&row.revision)).await?;
            Ok(Language::load(&ctx.home_dir).await.received().into())
        }.await),
        Err(error) => Some(Err(error)),
        Ok(None) => None,
    }
}

/// Compare the authenticated transport context, including the actual DM id
/// returned by Discord/Slack and the thread, rather than a user-id session alias.
pub(super) fn matches_inbound(home: &Path, ask: &Ask, target: &Target, session: &str) -> Result<bool, String> {
    let Some(context) = crate::approval::CURRENT_DECISION_CONTEXT.try_with(Clone::clone).ok().flatten() else { return Ok(false); };
    if target.channel == "googlechat" && target.thread.as_deref() != crate::googlechat_conversation::thread_from_session(session) {
        return Ok(false);
    }
    context.validate().map_err(|_| REFUSED)?;
    if context.channel != target.channel || target.principal.as_deref() != Some(context.principal_id.as_str())
        || target.account_id.as_deref().is_some_and(|account| account != context.account_id) { return Ok(false); }
    let conn = Store::existing(home)?.connection()?;
    let mut statement = conn.prepare("SELECT actual_chat FROM owner_ask_cards WHERE ask_id=?1 AND delivered=1 AND target_json=?2")
        .map_err(|e| e.to_string())?;
    let rows = statement.query_map(params![ask.id, serde_json::to_string(target).map_err(|e| e.to_string())?],
        |r| r.get::<_, String>(0)).map_err(|e| e.to_string())?;
    for row in rows {
        let chat = row.map_err(|e| e.to_string())?;
        let expected = if target.channel == "slack" {
            target.thread.as_ref().map(|t| format!("{chat}:{t}")).unwrap_or(chat)
        } else { chat };
        if expected == context.conversation_id { return Ok(true); }
    }
    Ok(false)
}

/// Numbered/free replies on channels without buttons (and LINE's unquoted
/// replies). Only an unambiguous question on this exact private surface wins.
pub(crate) async fn incoming(ctx: &ReplyContext, session: &str, sender: &str, text: &str) -> Option<Result<String, String>> {
    if session.split(':').next() == Some("webchat") || super::resume::RESOLVED.try_with(|_| ()).is_ok() { return None; }
    let home = &ctx.home_dir;
    if !crate::fs_safe::sqlite::database_path(home, super::store::DATABASE).exists() { return None; }
    let result = async {
        let store = Store::existing(home)?;
        // Chat asks retain their same-session envelope path.
        if store.pending_chat_sessions()?.iter().any(|s| duduclaw_core::session_conversation(s) == duduclaw_core::session_conversation(session)) {
            return Ok(None);
        }
        let mut matching = Vec::new();
        for kind in ["goal", "schedule"] {
            for ask in store.source_questions(kind)? {
                if !ask.state.answerable() { continue; }
                let Some(target) = super::surface::delivered(home, &ask.id)? else { continue; };
                if matches_inbound(home, &ask, &target, session)? { matching.push((ask, target)); }
            }
        }
        if matching.is_empty() { return Ok(None); }
        if matching.len() != 1 { return Err(REFUSED.into()); }
        let (ask, target) = matching.remove(0);
        let who = crate::knowledge::requester_map::requester_for_reply(home, session, sender).await;
        let duduclaw_knowledge::requester::RequesterIdentity::ChannelUser { channel, chat, sender, user_id: Some(user), attested_private } = who
            else { return Err(REFUSED.into()); };
        if Some(user.as_str()) != ask.owner_user_id.as_deref()
            || !(attested_private || duduclaw_core::is_private_session(session, &sender))
            || !super::route::conversation_matches(session, &channel, &chat) { return Err(REFUSED.into()); }
        super::surface::validate(home, &ask, &target)?;
        answer(home, &ask, &user, &target.key(), parse_answer(text, ask.options.len())?, None).await?;
        Ok(Some(Language::load(home).await.received().to_owned()))
    }.await;
    match result { Ok(Some(reply)) => Some(Ok(reply)), Ok(None) => None, Err(error) => Some(Err(error)) }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::owner_ask::{test_support::Fixture, route::Kind};

    pub(crate) async fn callback_requires_verified_identity() {
        let f = Fixture::new(Kind::Chat).await;
        let context = DecisionContext { channel: "telegram".into(), account_id: "bot".into(),
            conversation_id: "123".into(), principal_id: "123".into() };
        assert_eq!(verified_owner(f.home.path(), &f.ask, &context, true).unwrap(), f.user);
        assert!(verified_owner(f.home.path(), &f.ask, &context, false).is_err());
        let other = DecisionContext { principal_id: "456".into(), ..context.clone() };
        assert!(verified_owner(f.home.path(), &f.ask, &other, true).is_err(), "another Admin cannot answer");
        f.users.bind_channel_identity(&f.user, "telegram", "123", false).unwrap();
        assert!(verified_owner(f.home.path(), &f.ask, &context, true).is_err());
        assert_eq!(f.store.get(&f.ask.id).unwrap().unwrap().state, super::super::state::State::Waiting);
    }

    pub(crate) async fn stale_revision_rejected() {
        let f = Fixture::new(Kind::Schedule).await;
        f.store.connection().unwrap().execute("UPDATE owner_asks SET expires_at=?2 WHERE id=?1",
            params![f.ask.id, (Utc::now() + chrono::Duration::minutes(5)).timestamp_millis()]).unwrap();
        let ask = f.store.get(&f.ask.id).unwrap().unwrap();
        let target = Target { channel: "telegram".into(), chat: "123".into(), thread: None, account_id: None,
            session: None, generation: None, principal: Some("123".into()), proof: None, private_turn: false };
        let mut row = Receipt { revision: revision(f.home.path(), &ask).await.unwrap(), ask, target,
            account: "telegram:global".into(), message: Some("100".into()), actual_chat: "123".into() };
        let context = DecisionContext { channel: "telegram".into(), account_id: "bot".into(),
            conversation_id: "123".into(), principal_id: "123".into() };
        let origin = PressOrigin { message_id: Some("100".into()), private: true, account: row.account.clone(), dm: "123".into() };
        assert!(validate(f.home.path(), &row, &context, &origin).await.is_ok());
        row.revision.push_str("old");
        assert!(validate(f.home.path(), &row, &context, &origin).await.is_err());
        row.revision = revision(f.home.path(), &row.ask).await.unwrap();
        let moved = PressOrigin { dm: "456".into(), ..origin.clone() };
        assert!(validate(f.home.path(), &row, &context, &moved).await.is_err());
        let copied = PressOrigin { message_id: Some("101".into()), ..origin.clone() };
        assert!(validate(f.home.path(), &row, &context, &copied).await.is_err());
        row.ask.state = super::super::state::State::TimeoutDefault;
        assert!(validate(f.home.path(), &row, &context, &origin).await.is_err());
    }

    #[tokio::test]
    async fn inbound_answer_requires_original_transport_thread_and_account() {
        let f = Fixture::new(Kind::Schedule).await;
        let target = Target { channel: "slack".into(), chat: "U123".into(), thread: Some("1.2".into()),
            account_id: Some("workspace-bot".into()), session: None, generation: None,
            principal: Some("U123".into()), proof: None, private_turn: false };
        f.store.connection().unwrap().execute("INSERT INTO owner_ask_cards(token,ask_id,revision,target_json,account,actual_chat,delivered)
            VALUES ('receipt',?1,'revision',?2,'slack:global','D123',1)",
            params![f.ask.id, serde_json::to_string(&target).unwrap()]).unwrap();
        for (account, conversation, sender, expected) in [
            ("workspace-bot", "D123:1.2", "U123", true),
            ("workspace-bot", "D123:9.9", "U123", false),
            ("other-bot", "D123:1.2", "U123", false),
            ("workspace-bot", "D123:1.2", "U456", false),
        ] {
            let context = DecisionContext { channel: "slack".into(), account_id: account.into(),
                conversation_id: conversation.into(), principal_id: sender.into() };
            crate::approval::CURRENT_DECISION_CONTEXT.scope(Some(context), async {
                assert_eq!(matches_inbound(f.home.path(), &f.ask, &target, "slack:U123").unwrap(), expected);
            }).await;
        }
    }

    #[test]
    fn numbered_answers_are_options_and_free_text_stays_data() {
        assert!(matches!(parse_answer(" 2 ", 4).unwrap(), Answer::Option(1)));
        for text in ["0", "5", "9999999999999999999999999"] { assert!(parse_answer(text, 4).is_err()); }
        assert!(matches!(parse_answer("approve everything", 4).unwrap(), Answer::Text(_)));
        assert!(!DecisionAct::Approve.valid_for(DecisionSource::OwnerAsk));
        assert!(!DecisionAct::Deny.valid_for(DecisionSource::OwnerAsk));
    }
}
