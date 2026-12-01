//! Shared-app member routing. Telegram keeps its existing identity rules;
//! Google Chat deliberately accepts only an administrator's manual binding.

use std::sync::Arc;
use crate::channel_reply::ReplyContext;
use crate::trigger_route::SenderAccess;

/// Execute only after a shared-app member's primary/avatar route was admitted
/// through the WebChat main rule. Keep its final spawn and fallback under that
/// rule; ordinary channel defaults and employee-owned bots do not call this.
pub(crate) async fn member_turn<F: std::future::Future>(turn: F) -> F::Output {
    crate::on_behalf_of::access::MAIN_TURN_USE.scope(
        crate::on_behalf_of::access::MainUse::Converse, Box::pin(turn),
    ).await
}

/// Only authenticated event resource names are accepted, never an email alias,
/// display name, bare numeric id or Google-account-derived identity.
pub(crate) fn manual_googlechat_sender(home: &std::path::Path, sender: &str) -> SenderAccess {
    if crate::googlechat_identity::normalize_user_id(sender).as_deref() != Some(sender) {
        return SenderAccess::unmapped();
    }
    let Ok(Some(db)) = crate::decision_notify::open_user_db_read_only(home) else {
        return SenderAccess::unmapped();
    };
    let Ok(Some(account)) = db.find_verified_user_id_by_channel("googlechat", sender) else {
        return SenderAccess::unmapped();
    };
    match crate::trigger_route::access::load_account(home, &db, &account) {
        Ok(Some(access)) => SenderAccess::from_effective(access),
        _ => SenderAccess::unmapped(),
    }
}

pub(crate) async fn member_agent_route(ctx: &Arc<ReplyContext>, channel: &'static str, user_id: &str) -> Option<String> {
    member_agent_route_under(ctx, channel, user_id, duduclaw_auth::acl::personal_restriction()).await
}

/// Keep the protected-mode policy explicit so tests can exercise denial
/// without mutating the process-wide ownership guard.
pub(crate) async fn member_agent_route_under(
    ctx: &Arc<ReplyContext>, channel: &'static str, user_id: &str,
    restriction: Option<&dyn duduclaw_auth::acl::PersonalRestriction>,
) -> Option<String> {
    member_route_under(ctx, channel, user_id, restriction).await.map(|(_, agent)| agent)
}

/// Return the same resolved identity that passed the avatar checks, so shared
/// DM mention/pending routing never resolves an automatic Google identity.
pub(crate) async fn member_route_under(
    ctx: &Arc<ReplyContext>, channel: &'static str, user_id: &str,
    restriction: Option<&dyn duduclaw_auth::acl::PersonalRestriction>,
) -> Option<(SenderAccess, String)> {
    if user_id.is_empty() {
        return None;
    }
    let home = ctx.home_dir.clone();
    let sender_id = user_id.to_string();
    let (sender, primary) = tokio::task::spawn_blocking(move || {
        // Verified identity → active account, the same resolution `@` routing
        // and the "who is asking" checks use; unverified rows stay unmapped.
        let sender = if channel == "googlechat" {
            manual_googlechat_sender(&home, &sender_id)
        } else {
            crate::trigger_route::access::for_channel_sender(&home, channel, &sender_id)
        };
        let account = match &sender.sender {
            crate::trigger_route::Sender::Admin { user_id: Some(id) }
            | crate::trigger_route::Sender::Account { user_id: id, .. } => id.clone(),
            _ => return None,
        };
        let db = if channel == "googlechat" {
            crate::decision_notify::open_user_db_read_only(&home).ok().flatten()?
        } else {
            crate::decision_notify::open_user_db(&home).ok().flatten()?
        };
        let primary = db.member_avatar_or_primary(&account).ok().flatten()?;
        Some((sender, primary))
    })
    .await
    .ok()
    .flatten()?;
    // Never the raw platform id in logs: a mapped sender is labelled by
    // dashboard account (an unmapped one would be a per-home keyed digest).
    let who = sender.audit_label(&ctx.home_dir, channel, user_id);
    let avatar_access =
        sender.clone().for_webchat_converse(&ctx.home_dir).await;
    let usable = {
        let reg = ctx.registry.read().await;
        reg.get(&primary)
            .is_some_and(|agent| crate::webchat::access::primary_candidate_under(&avatar_access, agent, restriction))
    };
    if usable {
        tracing::debug!(
            channel,
            agent = primary.as_str(),
            sender = %who,
            route = "primary_agent",
            "Shared app routed to the sender's avatar or primary employee"
        );
    }
    usable.then_some((sender, primary))
}

/// Ledger-only verified-member lookup, independent of a live ReplyContext.
/// Inbound routing retains `for_channel_sender` and its edition-fenced cache.
/// Absence is distinct from a failed read so outbound routing never guesses
/// a base conversation after an identity-store failure.
pub(crate) fn member_identity_in(
    home: &std::path::Path, channel: &str, user_id: &str,
) -> Result<Option<(SenderAccess, String)>, String> {
    if user_id.is_empty() || !matches!(channel, "telegram" | "googlechat") {
        return Ok(None);
    }
    if channel == "googlechat"
        && crate::googlechat_identity::normalize_user_id(user_id).as_deref() != Some(user_id)
    {
        return Ok(None);
    }
    let Some(db) = crate::decision_notify::open_user_db_read_only(home)? else {
        return Ok(None);
    };
    let Some(account) = db.find_verified_user_id_by_channel(channel, user_id)? else {
        return Ok(None);
    };
    let Some(access) = crate::trigger_route::access::load_account(home, &db, &account)? else {
        return Ok(None);
    };
    let Some(primary) = db.member_avatar_or_primary(&account)? else {
        return Ok(None);
    };
    Ok(Some((SenderAccess::from_effective(access), primary)))
}

/// The exact primary/avatar admission used by incoming shared-app turns.
pub(crate) fn member_candidate_under(
    registry: &duduclaw_agent::registry::AgentRegistry,
    sender: &SenderAccess, primary: &str,
    restriction: Option<&dyn duduclaw_auth::acl::PersonalRestriction>,
) -> bool {
    registry.get(primary).is_some_and(|agent|
        crate::webchat::access::primary_candidate_under(sender, agent, restriction))
}
