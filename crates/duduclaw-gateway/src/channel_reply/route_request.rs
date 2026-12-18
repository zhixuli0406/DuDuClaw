//! Host responses to explicit employee selection on an admitted route.

use duduclaw_agent::trigger_match::{MentionScan, has_leading_named_mention, scan_leading_mention};
use duduclaw_llm::CcrDeliveryGuards;

use super::{GuardedReply, ReplyContext, SELECTED_AGENT_UNAVAILABLE};
use crate::channel_routes::{self, InboundRoute};
use crate::trigger_route::{self, turn::ReplyKind};

pub(crate) enum Direct {
    Mismatch,
    Forbidden,
    List,
}

/// The adapter-provided selection is an exact employee id. Text routing is
/// limited to the Discord path, whose native user mentions use a different
/// syntax. Other adapters have their own mention/quote normalization.
pub(crate) async fn decide(
    ctx: &ReplyContext,
    route: &InboundRoute,
    session: &str,
    authored_text: &str,
    selected: Option<&str>,
) -> Option<Direct> {
    if !super::is_messaging_session(session)
        || crate::channel_routes::control(authored_text)
        || crate::chat_commands::is_command(authored_text)
        || crate::chat_commands::parse_safety_word_with_config(
            authored_text,
            &ctx.killswitch.safety_words,
        )
        .is_some()
    {
        return None;
    }
    if selected.is_some_and(|id| id != route.agent()) {
        return Some(Direct::Mismatch);
    }
    if session.split_once(':')?.0 != "discord"
        || !authored_text.trim_start().starts_with(['@', '＠'])
    {
        return None;
    }
    let registry = ctx.registry.read().await;
    let targets = trigger_route::mention_targets(&registry);
    match scan_leading_mention(authored_text, &targets, &|id| id == route.agent()) {
        MentionScan::Forbidden(_) => Some(Direct::Forbidden),
        MentionScan::Partial { .. } => Some(Direct::List),
        // Discord sends native person mentions as markup. A leading plain
        // employee token gets the same refusal whether or not it names a
        // known employee, so the reply cannot confirm directory membership.
        MentionScan::None if has_leading_named_mention(authored_text) => Some(Direct::Forbidden),
        MentionScan::Hit(_) | MentionScan::None => None,
    }
}

/// Returns no answer when the exact authority or session witness has changed.
pub(crate) async fn render(
    ctx: &ReplyContext,
    route: &InboundRoute,
    session: &str,
    sender: &str,
    direct: Direct,
) -> Option<(String, CcrDeliveryGuards)> {
    if !route.matches_turn(session, sender) || !route.current(ctx).await {
        return None;
    }
    let guards = channel_routes::route_notice_lease(ctx, route, session).await?;
    let channel = session.split_once(':')?.0;
    let kind = match direct {
        Direct::List => ReplyKind::List,
        _ => ReplyKind::Refusal,
    };
    let throttle_scope = format!("{}\0{session}", route.account());
    if !trigger_route::allow_direct_reply(channel, &throttle_scope, sender, kind) {
        return None;
    }
    let lang = trigger_route::texts::lang_for(&ctx.home_dir);
    let text = match direct {
        Direct::Mismatch => SELECTED_AGENT_UNAVAILABLE.into(),
        Direct::Forbidden => trigger_route::texts::forbidden(lang).into(),
        Direct::List => {
            let registry = ctx.registry.read().await;
            let agents = trigger_route::list::callable_agents(&registry, &[route.agent().into()]);
            trigger_route::list::text_list(&agents, lang)
        }
    };
    Some((text, guards))
}

/// Adapter callers have already checked channel access using the verified
/// provider event and passed the same admission's account.
pub(crate) async fn reply(
    ctx: &ReplyContext,
    route: &InboundRoute,
    session: &str,
    sender: &str,
    direct: Direct,
) -> GuardedReply {
    let Some((text, guards)) = render(ctx, route, session, sender, direct).await else {
        return GuardedReply::route_refused();
    };
    GuardedReply::new(text, None, vec![guards], None).await
}
