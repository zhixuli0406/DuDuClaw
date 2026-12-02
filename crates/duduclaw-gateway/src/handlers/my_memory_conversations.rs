//! 158-P6: verified own-channel facts, never manager/team or member-key reads.
use super::*;
use crate::history_privacy::{self as privacy, Class, Mode, handles, own_channel::OwnChannels, read};
use crate::session_origin::{OriginKind, SessionOrigin};
use crate::team_history::{audit, limits};
use duduclaw_memory::lineage::conversations::{self, ConversationCursor, ConversationSource};

const METHOD: &str = "me.memory.from_conversations";
const CHANGED: &str = "history authority changed; refresh";

#[derive(Debug, PartialEq, Eq)]
struct Authority {
    channels: OwnChannels,
    sources: Vec<ConversationSource>,
    modes: std::collections::BTreeMap<String, Mode>,
}

/// Scan only stamped channel rows. Even Full readers must prove personal DM
/// ownership. The cap is checked before classification, never partial success.
fn authority(home: &Path, ctx: &UserContext) -> Result<Authority, String> {
    if ctx.member_key_id.is_some() || !privacy::own_channel_configured(home) {
        return Err("session not found".into());
    }
    let channels = OwnChannels::load(home, ctx)?;
    let conn = read::open(home)?;
    let mut stmt = conn.prepare("SELECT id,agent_id,archive_reason,user_cleared_at FROM sessions
        WHERE origin_kind='channel' ORDER BY id LIMIT ?1").map_err(|_| "history unavailable")?;
    let rows = stmt.query_map([(conversations::MAX_CONVERSATION_SOURCES + 1) as i64], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?))
    }).map_err(|_| "history unavailable")?;
    let mut sources = Vec::new();
    let mut modes = std::collections::BTreeMap::new();
    let origin = SessionOrigin::of_kind(OriginKind::Channel);
    for (index, row) in rows.enumerate() {
        if index == conversations::MAX_CONVERSATION_SOURCES {
            return Err("history unavailable".into());
        }
        let (session, agent_id, archive_reason, user_cleared_at) = row.map_err(|_| "history unavailable")?;
        if archive_reason.as_deref() == Some("user") || user_cleared_at.is_some() { continue; }
        let Class::OwnChannel { channel, since } = channels.classify(&session, Some(&origin)) else { continue; };
        let Ok(mode) = privacy::mode(home, ctx, &agent_id) else { continue; };
        // Cross-agent listings never use Admin break-glass or manager oversight.
        if crate::personal_visibility::acl_denies(home,
            crate::runtime_readiness::isolation_active(), &ctx.user_id, &agent_id) { continue; }
        modes.insert(agent_id.clone(), mode);
        sources.push(ConversationSource { agent_id, session, channel, since });
    }
    Ok(Authority { channels, sources, modes })
}

fn recheck(home: &Path, ctx: &UserContext, initial: &Authority) -> Result<(), String> {
    let live = super::bound_history_rpc::live_bound_reader(home, ctx).map_err(|_| CHANGED)?;
    initial.channels.recheck(home, &live)?;
    // Re-read session stamps as well as bindings/ACLs: a clear, purge or
    // reassignment during the memory query must not disclose the old result.
    if authority(home, &live).map_err(|_| CHANGED)? != *initial {
        return Err(CHANGED.into());
    }
    Ok(())
}

impl MethodHandler {
    pub(super) async fn my_memory_from_conversations(&self, params: &Value, ctx: &UserContext) -> WsFrame {
        match self.conversation_memory_page(params, ctx).await {
            Ok(page) => WsFrame::ok_response("", page),
            Err(error) => WsFrame::error_response("", &error),
        }
    }

    async fn conversation_memory_page(&self, params: &Value, ctx: &UserContext) -> Result<Value, String> {
        if ctx.member_key_id.is_some() || ctx.user_id.trim().is_empty()
            || crate::profile_distill::is_anonymous(&ctx.user_id) {
            return Err("session not found".into());
        }
        let live = self.bound_history_live(ctx)?;
        let limit = match params.get("limit") {
            None | Some(Value::Null) => 20,
            Some(value) => value.as_u64().filter(|n| *n > 0)
                .ok_or("invalid limit")?.min(50) as usize,
        };
        let cursor = match params.get("cursor") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.is_empty() => None,
            Some(Value::String(s)) => {
                // The shared resolver also accepts raw routing ids. Reject
                // those explicitly, then require this RPC's domain tag.
                if !s.strip_prefix("view:v1:c:").is_some_and(|v|
                    v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit())) {
                    return Err("memory_invalid_cursor".into());
                }
                let raw = handles::resolve_cursor(&self.home_dir, &live.user_id, s)
                    .await.map_err(|_| "memory_invalid_cursor")?;
                let (method, cursor): (String, ConversationCursor) = serde_json::from_str(&raw)
                    .map_err(|_| "memory_invalid_cursor")?;
                if method != METHOD { return Err("memory_invalid_cursor".into()); }
                Some(cursor)
            }
            Some(_) => return Err("memory_invalid_cursor".into()),
        };
        limits::take(&self.home_dir, &format!("bound:{}", live.user_id), true)
            .map_err(|_| "history rate limited")?;
        let home = self.home_dir.clone();
        let reader = live.clone();
        let permit = read::permit()?;
        let (mut rows, initial) = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let initial = authority(&home, &reader)?;
            let path = home.join("memory.db");
            let rows = match std::fs::symlink_metadata(&path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() =>
                    conversations::list_current(&path, &initial.sources, cursor.as_ref(), limit + 1)
                        .map_err(|_| "memory_read_failed")?,
                _ => return Err("memory_read_failed".to_owned()),
            };
            recheck(&home, &reader, &initial)?;
            Ok::<_, String>((rows, initial))
        }).await.map_err(|_| "memory_read_failed")??;
        let more = rows.len() > limit;
        rows.truncate(limit);
        let next_cursor = if more {
            let raw = serde_json::to_string(&(METHOD, &rows.last().ok_or("memory_read_failed")?.cursor))
                .map_err(|_| "memory_read_failed")?;
            Some(handles::issue_cursor(&self.home_dir, &live.user_id, &raw)?)
        } else { None };
        let mut facts = Vec::new();
        for row in rows {
            let raw = serde_json::to_string(&(METHOD, &row.cursor.store, &row.agent_id, &row.cursor.id))
                .map_err(|_| "memory_read_failed")?;
            let id = handles::reference(&self.home_dir, &live.user_id, &raw)?;
            facts.push(json!({"id":id,"content":row.content,"agent_id":row.agent_id,
                "channel":row.channel,"observed_at":row.observed_at}));
        }
        for (agent, mode) in &initial.modes { self.bound_history_recheck(&live, agent, *mode)?; }
        recheck(&self.home_dir, &live, &initial)?;
        audit::write(&self.home_dir, "own_channel_memory_listed", &live.user_id, "",
            json!({"viewer":live.user_id,"count":facts.len()}), None)?;
        for (agent, mode) in &initial.modes { self.bound_history_recheck(&live, agent, *mode)?; }
        recheck(&self.home_dir, &live, &initial)?;
        Ok(json!({"facts":facts,"next_cursor":next_cursor}))
    }
}

#[cfg(test)]
#[path = "my_memory_conversations_tests.rs"]
mod tests;
