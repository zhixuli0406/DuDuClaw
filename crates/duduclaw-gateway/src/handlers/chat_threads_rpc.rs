//! Personal member threads. Neither Admin nor a session-shaped ID grants access.
use super::*;
use crate::member_thread::{self, ThreadSnapshot, rpc::Selection};
use crate::team_history::audit;
use rusqlite::{Connection, OptionalExtension, params};

const METHODS: &[&str] = &["chat.threads.list", "chat.threads.open", "chat.threads.history"];

fn timestamp(raw: &str) -> Option<String> {
    chrono::DateTime::parse_from_rfc3339(raw).map(|t| t.with_timezone(&chrono::Utc))
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S").map(|t| t.and_utc()))
        .ok().map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true))
}

fn install_time(conn: &Connection) -> Result<(), String> {
    use rusqlite::functions::FunctionFlags;
    // Canonical UTC with fixed fractional precision sorts exactly, including
    // binding cutoffs finer than SQLite julianday's millisecond precision.
    conn.create_scalar_function("member_thread_time", 1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| Ok(timestamp(&ctx.get::<String>(0)?))).map_err(|e| e.to_string())
}

fn sources(snapshot: &ThreadSnapshot) -> Vec<(&str, &str, &str)> {
    let mut sources = vec![(snapshot.thread.anchor_session.as_str(), "webchat", snapshot.thread.created_at.as_str())];
    sources.extend(snapshot.links.iter().map(|l| (l.session_id.as_str(), l.channel.as_str(), l.since.as_str())));
    sources
}

fn surfaces(snapshot: &ThreadSnapshot) -> Result<Value, String> {
    let mut channels = std::collections::BTreeMap::<&str, String>::new();
    for (_, channel, since) in sources(snapshot) {
        let since = timestamp(since).ok_or("thread unavailable")?;
        channels.entry(channel).and_modify(|old| { if since < *old { *old = since.clone(); } }).or_insert(since);
    }
    Ok(json!(channels.into_iter().map(|(channel, since)|
        json!({"channel":channel,"history_from":since})).collect::<Vec<_>>()))
}

fn personal_allowed(home: &Path, user: &UserContext, thread: &ThreadSnapshot) -> bool {
    !crate::personal_visibility::acl_denies(home, crate::runtime_readiness::isolation_active(),
        &user.user_id, &thread.thread.agent_id)
}

fn record(home: &Path, user: &UserContext, thread: &ThreadSnapshot, event: &str) -> Result<(), String> {
    let digest = audit::session_digest(home, &thread.thread.anchor_session)?;
    audit::write(home, event, &user.user_id, &thread.thread.agent_id,
        json!({"viewer":user.user_id,"agent":thread.thread.agent_id,"session":digest}), None)
}

fn list(conn: &Connection, home: &Path, user: &UserContext, threads: Vec<ThreadSnapshot>) -> Result<Value, String> {
    install_time(conn)?;
    let mut result = Vec::new();
    for snapshot in threads {
        if !personal_allowed(home, user, &snapshot) { continue; }
        let mut last_active = timestamp(&snapshot.thread.created_at).ok_or("thread unavailable")?;
        for (session, _, since) in sources(&snapshot) {
            let cutoff = timestamp(since).ok_or("thread unavailable")?;
            let at: Option<String> = conn.query_row("SELECT MAX(member_thread_time(timestamp)) FROM session_messages
                WHERE session_id=?1 AND hidden=0 AND undone_at IS NULL AND role IN ('user','assistant')
                AND member_thread_time(timestamp)>=?2", params![session, cutoff], |r| r.get(0))
                .map_err(|e| e.to_string())?;
            if let Some(at) = at { last_active = last_active.max(at); }
        }
        let surfaces = surfaces(&snapshot)?;
        record(home, user, &snapshot, "member_thread_viewed")?;
        result.push(json!({"thread_id":snapshot.thread.id,"agent_id":snapshot.thread.agent_id,
            "surfaces":surfaces,"last_active":last_active}));
    }
    result.sort_by(|a, b| b["last_active"].as_str().cmp(&a["last_active"].as_str())
        .then_with(|| a["thread_id"].as_str().cmp(&b["thread_id"].as_str())));
    Ok(json!(result))
}

fn history(conn: &Connection, home: &Path, user: &UserContext, snapshot: &ThreadSnapshot,
    before: Option<i64>, limit: usize,
) -> Result<Value, String> {
    if !personal_allowed(home, user, snapshot) { return Err("thread not found".into()); }
    install_time(conn)?;
    let mut cursor = None;
    if let Some(id) = before {
        // A cursor must itself belong to a currently readable source. It is
        // never a route to another session, even when message IDs are guessed.
        for (session, _, since) in sources(snapshot) {
            let cutoff = timestamp(since).ok_or("thread unavailable")?;
            let at: Option<String> = conn.query_row("SELECT member_thread_time(timestamp) FROM session_messages
                WHERE id=?1 AND session_id=?2 AND hidden=0 AND undone_at IS NULL
                AND role IN ('user','assistant') AND member_thread_time(timestamp)>=?3",
                params![id, session, cutoff], |r| r.get(0)).optional().map_err(|e| e.to_string())?;
            if let Some(at) = at { cursor = Some((at, id)); break; }
        }
        if cursor.is_none() { return Err("invalid thread cursor".into()); }
    }
    let mut rows = Vec::<(String, i64, Value)>::new();
    let mut bytes = 0usize;
    for (session, surface, since) in sources(snapshot) {
        let cutoff = timestamp(since).ok_or("thread unavailable")?;
        let mut stmt = conn.prepare("SELECT id,role,CASE WHEN length(CAST(content AS BLOB))<=?6 THEN content ELSE NULL END,
            tokens,timestamp,notice_kind,member_thread_time(timestamp) FROM session_messages
            WHERE session_id=?1 AND hidden=0 AND undone_at IS NULL AND role IN ('user','assistant')
            AND member_thread_time(timestamp)>=?2 AND (?3 IS NULL OR (member_thread_time(timestamp),id)<(?3,?4))
            ORDER BY member_thread_time(timestamp) DESC,id DESC LIMIT ?5").map_err(|e| e.to_string())?;
        let entries = stmt.query_map(params![session, cutoff, cursor.as_ref().map(|c| &c.0),
            cursor.as_ref().map(|c| c.1), (limit + 1) as i64, crate::history_privacy::read::MAX_BYTES as i64], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?,
                r.get::<_, u32>(3)?, r.get::<_, String>(4)?, r.get::<_, Option<String>>(5)?, r.get::<_, String>(6)?))
        }).map_err(|e| e.to_string())?;
        for entry in entries {
            let (id, role, content, tokens, at, notice_kind, order) = entry.map_err(|e| e.to_string())?;
            let content = content.ok_or("thread history too large")?;
            bytes = bytes.saturating_add(content.len());
            if bytes > crate::history_privacy::read::MAX_BYTES { return Err("thread history too large".into()); }
            let content = crate::session_notice::display_text(&content, notice_kind.as_deref());
            let (content, _) = super::chat_history_util::chat_history_row_content_and_artifact(&role, &content);
            let content = duduclaw_redaction::token::mask_tokens_for_display(&content);
            rows.push((order, id, json!({"id":id,"role":role,"content":content,"tokens":tokens,
                "timestamp":at,"surface":surface,"history_from":cutoff,"read_only":surface != "webchat",
                "notice_kind":notice_kind})));
        }
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let more = rows.len() > limit;
    rows.truncate(limit);
    let next_before = more.then(|| rows.last().map(|r| r.1.to_string())).flatten();
    rows.reverse();
    let surfaces = surfaces(snapshot)?;
    record(home, user, snapshot, "member_thread_viewed")?;
    Ok(json!({"thread_id":snapshot.thread.id,"agent_id":snapshot.thread.agent_id,
        "session_id":snapshot.thread.anchor_session,"surfaces":surfaces,
        "messages":rows.into_iter().map(|r| r.2).collect::<Vec<_>>(),"next_before":next_before}))
}

impl MethodHandler {
    pub(crate) async fn thread_update_visible(&self, user: &UserContext, update: &member_thread::live::Update) -> bool {
        if user.member_key_id.is_some() || user.origin == duduclaw_auth::acl::ContextOrigin::MemberKey { return false; }
        let Some(db) = self.user_db.read().await.clone() else { return false; };
        let Ok(Some(live)) = db.live_user_context(&user.user_id) else { return false; };
        let Some(rc) = self.reply_ctx.read().await.clone() else { return false; };
        member_thread::live::visible(&self.home_dir, &rc.session_manager, &live, update).await
            && crate::webchat::access::authorize_resume_target(&rc, db, &live.user_id, &update.agent_id).await.is_ok()
    }

    pub(crate) async fn handle_chat_threads(&self, method: &str, params: Value, ctx: &UserContext) -> WsFrame {
        match self.chat_threads(method, &params, ctx).await {
            Ok(value) => WsFrame::ok_response("", value),
            Err(error) => WsFrame::error_response("", match error.as_str() {
                "member threads disabled" | "member keys cannot use member threads" | "invalid thread parameters"
                | "invalid thread cursor" | "history rate limited" | "audit_unavailable" => &error,
                _ => "thread not found",
            }),
        }
    }

    async fn chat_threads(&self, method: &str, params: &Value, ctx: &UserContext) -> Result<Value, String> {
        if ctx.member_key_id.is_some() || ctx.origin == duduclaw_auth::acl::ContextOrigin::MemberKey {
            return Err("member keys cannot use member threads".into());
        }
        if !METHODS.contains(&method) || ctx.user_id.is_empty() || crate::webchat::is_widget_visitor(&ctx.user_id) {
            return Err("thread not found".into());
        }
        if !member_thread::configured(&self.home_dir) { return Err("member threads disabled".into()); }
        let db = self.user_db.read().await.clone().ok_or("thread not found")?;
        let live = db.live_user_context(&ctx.user_id)?.ok_or("thread not found")?;
        if live.requires_password_change()
            || !duduclaw_auth::mfa::credential_epoch_matches(ctx.credential_epoch, live.credential_epoch) {
            return Err("thread not found".into());
        }
        let fields: &[&str] = match method {
            "chat.threads.open" => &["agent_id"],
            "chat.threads.history" => &["thread_id", "before", "limit"],
            _ => &[],
        };
        if !params.as_object().is_some_and(|p| p.keys().all(|key| fields.contains(&key.as_str()))) {
            return Err("invalid thread parameters".into());
        }
        let required = |key: &str| params.get(key).and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.len() <= 256).ok_or("invalid thread parameters".to_owned());
        let selection = match method {
            "chat.threads.open" => {
                let agent = required("agent_id")?;
                if !duduclaw_core::is_valid_agent_id(agent) { return Err("invalid thread parameters".into()); }
                Selection::Open(agent)
            }
            "chat.threads.history" => Selection::History(required("thread_id")?),
            _ => Selection::List,
        };
        let limit = match params.get("limit") {
            None => 50,
            Some(value) => value.as_u64().filter(|n| (1..=50).contains(n))
                .ok_or("invalid thread parameters")? as usize,
        };
        let before = match params.get("before") {
            None | Some(Value::Null) => None,
            Some(value) => Some(value.as_str().filter(|s| s.len() <= 20).and_then(|s| s.parse::<i64>().ok())
                .filter(|id| *id > 0).ok_or("invalid thread cursor")?),
        };
        crate::team_history::limits::take(&self.home_dir, &format!("threads:{}", live.user_id), method != "chat.threads.list")
            .map_err(|_| "history rate limited")?;
        let _permit = crate::history_privacy::read::permit()?;
        let rc = self.reply_ctx.read().await.clone().ok_or("thread not found")?;
        let policy = if let Selection::Open(agent) = &selection {
            if rc.registry.read().await.get(agent).is_none() { return Err("thread not found".into()); }
            Some(crate::webchat::access::authorize_resume_target(&rc, db.clone(), &live.user_id, agent)
                .await.map_err(|_| "thread not found")?)
        } else { None };
        member_thread::rpc::with_snapshot(&self.home_dir, &rc.session_manager, &live, &db, selection, |conn, threads| {
            match method {
                "chat.threads.list" => list(conn, &self.home_dir, &live, threads),
                "chat.threads.history" => history(conn, &self.home_dir, &live,
                    threads.first().ok_or("thread not found")?, before, limit),
                "chat.threads.open" => {
                    let thread = threads.first().ok_or("thread not found")?;
                    if !personal_allowed(&self.home_dir, &live, thread) { return Err("thread not found".into()); }
                    policy.as_ref().ok_or("thread not found")?.with_current(|| {
                        let surfaces = surfaces(thread)?;
                        record(&self.home_dir, &live, thread, "member_thread_opened")?;
                        Ok(json!({"thread_id":thread.thread.id,"agent_id":thread.thread.agent_id,
                            "session_id":thread.thread.anchor_session,"surfaces":surfaces}))
                    })?
                }
                _ => Err("thread not found".into()),
            }
        }).await
    }
}

#[cfg(test)]
#[path = "chat_threads_tests.rs"]
mod tests;
