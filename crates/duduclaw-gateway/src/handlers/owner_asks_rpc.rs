use super::*;
use crate::owner_ask::chat::{self, AnswerRequest};

impl MethodHandler {
    pub(crate) async fn handle_owner_asks(&self, method: &str, params: Value, ctx: &UserContext) -> WsFrame {
        let result = self.owner_asks_inner(method, params, ctx).await;
        match result {
            Ok(value) => WsFrame::ok_response("", value),
            Err(_) => WsFrame::error_response("", chat::REFUSED),
        }
    }

    async fn owner_asks_inner(&self, method: &str, params: Value, ctx: &UserContext) -> Result<Value, String> {
        if ctx.origin != duduclaw_auth::acl::ContextOrigin::DashboardSession || ctx.member_key_id.is_some()
            || !matches!(method, "owner_asks.get" | "owner_asks.answer" | "owner_asks.stats") { return Err(chat::REFUSED.into()); }
        if method == "owner_asks.stats" { return self.owner_asks_stats(params, ctx).await; }
        let rc = self.reply_ctx.read().await.clone().ok_or(chat::REFUSED)?;
        let db = self.user_db.read().await.clone().ok_or(chat::REFUSED)?;
        let id = params.get("id").and_then(Value::as_str).ok_or(chat::REFUSED)?;
        let stored = crate::owner_ask::store::Store::existing(&self.home_dir)?.get(id)?.ok_or(chat::REFUSED)?;
        let config = crate::owner_ask::config::Config::load(&self.home_dir, &stored.agent_id);
        let timeout_action = if config.enabled
            && config.timeout_action == crate::owner_ask::config::TimeoutAction::Default
            && stored.timeout_action == crate::owner_ask::config::TimeoutAction::Default {
            crate::owner_ask::config::TimeoutAction::Default
        } else { crate::owner_ask::config::TimeoutAction::Pause };
        if stored.kind != "chat" {
            crate::owner_ask::background::authorize(&self.home_dir, &stored, &ctx.user_id)?;
            if method == "owner_asks.get" {
                return Ok(json!({"id":stored.id,"agent_id":stored.agent_id,"kind":stored.kind,
                    "ref_id":stored.ref_id,"question":stored.question,"options":stored.options,
                    "default_index":stored.default_index,"expires_at":stored.expires_at,
                    "state":stored.state,"picked_index":stored.picked_index,"free_text":stored.free_text,
                    "timeout_action":timeout_action,"answered_surface":stored.answered_surface,"resolved_at":stored.resolved_at}));
            }
            let request: AnswerRequest = serde_json::from_value(params).map_err(|_| chat::REFUSED)?;
            crate::owner_ask::background::answer(&self.home_dir, &stored.id, &ctx.user_id,
                "dashboard", request.answer()?, None).await?;
            return Ok(json!({"id":stored.id,"accepted":true,"resume_pending":true}));
        }
        let ask = chat::webchat_question(&self.home_dir, &rc.session_manager, id, &ctx.user_id).await?;
        let generation = db.acl_generation().map_err(|_| chat::REFUSED)?;
        let policy = crate::webchat::access::authorize_resume_target(&rc, db.clone(), &ctx.user_id, &ask.agent_id)
            .await.map_err(|_| chat::REFUSED)?;
        if method == "owner_asks.get" {
            return Ok(json!({"id":ask.id,"session_id":ask.session_id,"agent_id":ask.agent_id,
                "question":ask.question,"options":ask.options,"default_index":ask.default_index,
                "expires_at":ask.expires_at,"state":ask.state,"picked_index":ask.picked_index,"free_text":ask.free_text,
                "kind":ask.kind,"ref_id":ask.ref_id,"timeout_action":timeout_action,
                "answered_surface":ask.answered_surface,"resolved_at":ask.resolved_at}));
        }
        let request: AnswerRequest = serde_json::from_value(params).map_err(|_| chat::REFUSED)?;
        request.answer()?;
        let session = ask.session_id.as_deref().ok_or(chat::REFUSED)?;
        let user = &ctx.user_id;
        // The answer goes through the ordinary employee/entry/failsafe gates.
        // No ApprovalBroker operation or ActionGrant is part of this path.
        let (result, cleanup) = crate::channel_reply::with_delivery_cleanup(
            crate::webchat::MAIN_CREDENTIAL_ORIGIN.scope(ctx.origin,
            crate::ccr_runtime::AUTHENTICATED_WEBCHAT_PRINCIPAL.scope(user.clone(),
            chat::ANSWER_REQUEST.scope(request, async {
                let reply = crate::channel_reply::build_guarded_reply_for_agent(chat::RESUME,
                    &rc, &ask.agent_id, session, user, None).await;
                // A gate can return before consuming the answer; never report
                // that as a successful continuation.
                let stored = crate::owner_ask::store::Store::existing(&self.home_dir)?
                    .get(&ask.id)?.ok_or(chat::REFUSED)?;
                if !matches!(stored.state, crate::owner_ask::state::State::AnsweredOption
                    | crate::owner_ask::state::State::AnsweredText) { return Err(chat::REFUSED.into()); }
                if !reply.still_valid().await { return Err(chat::REFUSED.into()); }
                reply.persist_webchat(&rc.session_manager, session, &reply.text).await.map_err(|_| chat::REFUSED)?;
                let cancel = tokio_util::sync::CancellationToken::new();
                reply.publish_webchat(&rc.session_manager, session, &db, generation, &policy, &cancel)
                    .await.map_err(|_| chat::REFUSED)?;
                // Return references only. History reads apply current privacy
                // and credential checks; no model bytes escape via an RPC reply.
                Ok(json!({"id":ask.id,"session_id":session,"resumed":true,
                    "message_id":reply.assistant_row().map(|(_, id)| id)}))
            })))).await;
        cleanup?;
        result
    }

    async fn owner_asks_stats(&self, params: Value, ctx: &UserContext) -> Result<Value, String> {
        let days = match params.get("range").and_then(Value::as_str) {
            Some("7d") => 7, Some("30d") => 30, _ => return Err(chat::REFUSED.into()),
        };
        let live = super::task_privacy::live_reader_context(&self.home_dir, ctx).map_err(|_| chat::REFUSED)?;
        acl::require_role(&live, UserRole::Manager)?;
        let hidden = self.personal_hidden_agents(&live).await.map_err(|_| chat::REFUSED)?;
        let agents: Vec<String> = self.registry.read().await.list().iter()
            .filter(|a| a.config.agent.status.is_listable(false))
            .map(|a| &a.config.agent.name)
            .filter(|id| !hidden.contains(*id) && live.has_agent_access(id, AccessLevel::Viewer))
            .cloned().collect();
        let home = self.home_dir.clone();
        tokio::task::spawn_blocking(move || {
            let enabled = crate::owner_ask::config::Config::load(&home, "").enabled;
            if !enabled { return Ok(json!({"enabled":false,"agents":[]})); }
            let stats = crate::owner_ask::store::Store::existing(&home)?.stats(&agents, days, Utc::now())?;
            Ok(json!({"enabled":true,"agents":stats}))
        }).await.map_err(|_| chat::REFUSED.to_string())?
    }
}

#[cfg(test)]
#[path = "owner_asks_rpc_tests.rs"]
mod tests;
