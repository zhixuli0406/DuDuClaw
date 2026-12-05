//! Direct bindings are independent of manager oversight. Restricted history
//! never changes the WebChat send/call lane or grants task content access.
use super::*;
use crate::history_privacy::{self as privacy, Class, Mode, handles, read};
use crate::history_privacy::own_channel::OwnChannels;
use crate::team_history::{audit, limits, mask};

/// Fresh dashboard identity for a history read. Missing, unreadable or
/// password-change accounts are the same refusal as a missing session.
/// The live reader retains the authenticated member-key restriction.
pub(crate) fn live_bound_reader(home: &Path, ctx: &UserContext) -> Result<UserContext, String> {
    let live = task_privacy::live_reader_context(home, ctx).map_err(|_| "session not found")?;
    if live.requires_password_change() {
        return Err("session not found".into());
    }
    Ok(live)
}

impl MethodHandler {
    pub(super) fn bound_history_live(&self, ctx: &UserContext) -> Result<UserContext, String> {
        live_bound_reader(&self.home_dir, ctx)
    }

    pub(super) fn bound_history_recheck(
        &self,
        ctx: &UserContext,
        agent: &str,
        initial: Mode,
    ) -> Result<(), String> {
        let live = self.bound_history_live(ctx)?;
        let current =
            privacy::mode(&self.home_dir, &live, agent).map_err(|_| "session not found")?;
        if initial == Mode::Full && live.member_key_id.is_some() {
            return Err("session not found".into());
        }
        if initial == Mode::Full && current != Mode::Full {
            return Err("history authority changed; refresh".into());
        }
        Ok(())
    }

    pub(super) async fn bound_history_list(
        &self,
        ctx: &UserContext,
        agent: &str,
        limit: usize,
        archived: bool,
    ) -> Result<Vec<Value>, String> {
        limits::take(&self.home_dir, &format!("bound:{}", ctx.user_id), false)
            .map_err(|_| "history rate limited")?;
        let home = self.home_dir.clone();
        let user = ctx.user_id.clone();
        let reader = ctx.clone();
        let agent_owned = agent.to_owned();
        let permit = read::permit()?;
        let (list, channels) = tokio::task::spawn_blocking(move || {
            let _permit=permit;
            let c = read::open(&home)?;
            let entries = read::list_in_for_reader(&c, &reader, &agent_owned, limit.max(1), archived)?;
            let channels = OwnChannels::load(&home, &reader).ok();
            let mut out = Vec::new();
            for mut m in entries {
                if let Some(channels) = &channels {
                    read::upgrade_own_channel(&c, &mut m, channels)?;
                }
                if !privacy::key_class_allowed(&reader, &m.class) { continue; }
                let external = matches!(m.class, Class::External {..});
                let own_channel = matches!(m.class, Class::OwnChannel { .. });
                let (channel, since) = match &m.class {
                    Class::External { channel } => (channel.as_str(), None),
                    Class::OwnChannel { channel, since } => (channel.as_str(), Some(since.as_str())),
                    _ => ("webchat", None),
                };
                // Stored channel titles may contain message content, even after
                // binding. Only the audited history endpoint discloses content.
                let generic_title = own_channel;
                let title = if external { Some("External conversation".to_owned()) }
                    else if generic_title { Some(format!("{channel} conversation")) } else { m.title.map(|title| duduclaw_redaction::token::mask_tokens_for_display(&title)) };
                let id = if external || own_channel { handles::issue(&home, &user, &m.id)? } else { m.id.clone() };
                let turns = read::conversation_turns(&c, &m.id, since)?;
                let mut row = json!({"session_id":id,"agent_id":m.agent,"title":title,"last_active":m.last_active,"turns":turns,"tokens":0,"lineage":null,"channel":channel,"read_only":external || own_channel,"title_masked":external || generic_title,"archived":archived,"own_channel":own_channel,"continue_available":own_channel});
                if let Some(since) = since { row["history_from"] = json!(since); }
                if archived {
                    // RM-173: label why (`user` = they cleared it, `retention`).
                    let reason: String = c.query_row("SELECT COALESCE(archive_reason,'retention') FROM sessions WHERE id=?1",[&m.id],|r|r.get(0)).map_err(|_|"history unavailable")?;
                    row["archive_reason"] = json!(reason);
                }
                out.push(row);
            }
            Ok::<_,String>((out, channels))
        }).await.map_err(|_|"history unavailable")??;
        self.bound_history_recheck(ctx, agent, Mode::Filtered)?;
        if let Some(channels) = channels {
            channels.recheck(&self.home_dir, &self.bound_history_live(ctx)?)?;
        }
        if limit == 0 { Ok(vec![]) } else { Ok(list) }
    }

    pub(super) async fn bound_own_channel_history(
        &self,
        ctx: &UserContext,
        id: &str,
        agent: &str,
        channel: &str,
        since: &str,
        limit: usize,
    ) -> Result<Value, String> {
        let live = self.bound_history_live(ctx)?;
        let expected = Class::OwnChannel { channel: channel.into(), since: since.into() };
        if !privacy::key_class_allowed(&live, &expected) { return Err("session not found".into()); }
        self.bound_history_recheck(&live, agent, Mode::Filtered)?;
        limits::take(&self.home_dir, &format!("bound:{}", live.user_id), true)
            .map_err(|_| "history rate limited")?;
        let home = self.home_dir.clone();
        let reader = live.clone();
        let raw = id.to_owned();
        let owner = agent.to_owned();
        let cutoff = since.to_owned();
        let permit = read::permit()?;
        let (rows, channels) = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let channels = OwnChannels::load(&home, &reader)
                .map_err(|_| "history authority changed; refresh")?;
            let c = read::open(&home)?;
            let mut meta = read::metadata(&c, &reader.user_id, &raw)?.ok_or("session not found")?;
            read::upgrade_own_channel(&c, &mut meta, &channels)?;
            if meta.agent != owner || meta.class != expected {
                return Err("history authority changed; refresh".to_owned());
            }
            Ok((read::conversation_rows_since(&c, &raw, &cutoff)?, channels))
        }).await.map_err(|_| "history unavailable")??;
        let start = rows.len().saturating_sub(limit);
        let messages: Vec<Value> = rows.into_iter().skip(start).map(|row| {
            let message = row.message;
            json!({"role":message.role,"content":message.content,"timestamp":message.timestamp,
                "tokens":message.tokens,"notice_kind":row.notice_kind})
        }).collect();
        let handle = handles::issue(&self.home_dir, &live.user_id, id)?;
        self.bound_history_recheck(&live, agent, Mode::Filtered)?;
        channels.recheck(&self.home_dir, &self.bound_history_live(&live)?)?;
        let digest = audit::session_digest(&self.home_dir, id)?;
        audit::write(&self.home_dir, "own_channel_history_viewed", &live.user_id, agent,
            json!({"viewer":live.user_id,"agent":agent,"session":digest,"channel":channel}), None)?;
        self.bound_history_recheck(&live, agent, Mode::Filtered)?;
        channels.recheck(&self.home_dir, &self.bound_history_live(&live)?)?;
        Ok(json!({"session_id":handle,"agent_id":agent,"messages":messages,
            "privacy_mode":"own_channel","read_only":true,"channel":channel,
            "history_from":since,"continue_available":true}))
    }

    pub(super) async fn bound_external_history(
        &self,
        ctx: &UserContext,
        id: &str,
        agent: &str,
        channel: &str,
        limit: usize,
    ) -> Result<Value, String> {
        let live = self.bound_history_live(ctx)?;
        if !privacy::key_class_allowed(&live, &Class::External { channel: channel.into() }) {
            return Err("session not found".into());
        }
        limits::take(&self.home_dir, &format!("bound:{}", ctx.user_id), true)
            .map_err(|_| "history rate limited")?;
        let home = self.home_dir.clone();
        let raw = id.to_owned();
        let permit = read::permit()?;
        let rows = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let c = read::open(&home)?;
            read::conversation_rows(&c, &raw)
        })
        .await
        .map_err(|_| "history unavailable")??;
        let notices: Vec<_> = rows.iter().map(|r| r.notice_kind.clone()).collect();
        let messages = rows.into_iter().map(|mut r| {
            // Preserve the display category without consulting the vault.
            // Other people's external conversations never enter owner restore.
            r.message.content = duduclaw_redaction::token::mask_tokens_for_display(&r.message.content);
            if r.notice_kind.as_deref() == Some("turn_failure") {
                r.message.role = "turn_failure".into();
            }
            r.message
        }).collect();
        let mut transcript =
            privacy::projection::project(self.home_dir.clone(), messages, true, agent.into())
                .await?;
        // Projection preserves one output per user/assistant input row.
        // Refuse rather than associate a notice with the wrong masked message.
        if transcript.messages.len() != notices.len() { return Err("history unavailable".into()); }
        let start = transcript.messages.len().saturating_sub(limit);
        transcript.messages.drain(..start);
        mask::recount(&mut transcript);
        let messages: Vec<Value> = transcript.messages.iter().zip(notices.iter().skip(start)).map(|(m, notice)| {
            let content = privacy::plain_parts(&m.parts);
            json!({"role":m.role,"content":content,"sender_label":m.sender_label,"parts":m.parts,"timestamp":m.timestamp,"tokens":0,"notice_kind":notice})
        }).collect();
        let handle = handles::issue(&self.home_dir, &ctx.user_id, id)?;
        self.bound_history_recheck(ctx, agent, Mode::Filtered)?;
        let digest = audit::session_digest(&self.home_dir, id)?;
        audit::write(
            &self.home_dir,
            "bound_history_viewed",
            &ctx.user_id,
            agent,
            json!({"viewer":ctx.user_id,"session":digest,"view_mode":"masked","ner":transcript.ner}),
            None,
        )?;
        self.bound_history_recheck(ctx, agent, Mode::Filtered)?;
        Ok(
            json!({"session_id":handle,"agent_id":agent,"messages":messages,"read_only":true,"privacy_mode":"masked","channel":channel,"ner":transcript.ner}),
        )
    }
}

#[cfg(test)]
#[path = "bound_history_rpc_tests.rs"]
mod tests;
