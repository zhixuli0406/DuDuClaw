//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

#[allow(unused_imports)]
use super::*;
use crate::history_privacy::{self as privacy, Class, Mode, handles, read};

/// Presentation metadata only: Full-mode authority remains in the shared
/// read gate. Never use an OwnChannel cutoff to restrict an existing Full read.
struct FullChannel {
    channel: Option<String>,
    own_channel: bool,
}

impl FullChannel {
    fn apply(&self, row: &mut Value) {
        row["channel"] = json!(self.channel);
        row["read_only"] = json!(true);
        row["own_channel"] = json!(self.own_channel);
        row["continue_available"] = json!(self.own_channel);
    }
}

async fn full_channel_metadata(
    home: std::path::PathBuf,
    user: UserContext,
    ids: Vec<String>,
) -> Result<std::collections::BTreeMap<String, FullChannel>, String> {
    let permit = read::permit()?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let conn = read::open(&home)?;
        // An unavailable binding proof removes only the ownership annotation;
        // it never grants access or hides a row from an existing Full reader.
        let own = privacy::own_channel::OwnChannels::load(&home, &user).ok();
        let mut channels = std::collections::BTreeMap::new();
        for id in ids {
            let origin = crate::session_origin::store::read_origin(&conn, &id)
                .map_err(|_| "history unavailable")?;
            if origin.as_ref().map(crate::session_origin::SessionOrigin::kind)
                != Some(crate::session_origin::OriginKind::Channel)
            { continue; }
            let channel = match privacy::classify(&id, origin.as_ref(), &user.user_id) {
                Class::External { channel } => Some(channel),
                _ => None,
            };
            let own_channel = own.as_ref().is_some_and(|proof| {
                matches!(proof.classify(&id, origin.as_ref()), Class::OwnChannel { .. })
            });
            // Even an inconsistent channel id must never become writable.
            channels.insert(id, FullChannel { channel, own_channel });
        }
        if own.as_ref().is_some_and(|proof| proof.recheck(&home, &user).is_err()) {
            for metadata in channels.values_mut() { metadata.own_channel = false; }
        }
        Ok(channels)
    }).await.map_err(|_| "history unavailable".to_string())?
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContinueCarry { Summary, Transcript }

impl ContinueCarry {
    fn parse(params: &Value) -> Result<Self, String> {
        match params.get("carry") {
            None => Ok(Self::Transcript),
            Some(Value::String(value)) => match value.as_str() {
                "summary" => Ok(Self::Summary),
                "verbatim" | "transcript" => Ok(Self::Transcript),
                _ => Err("invalid carry; expected summary or verbatim".into()),
            },
            _ => Err("invalid carry; expected summary or verbatim".into()),
        }
    }
}

/// A bounded copy of exactly the reader-visible source rows. Equality is the
/// final write fence against a clear, hide, edit or source incarnation change.
#[derive(PartialEq, Eq)]
struct ContinuedSource {
    channel: String,
    since: String,
    generation: String,
    rows: Vec<(i64, String, String, String, Option<String>)>,
}

fn continued_source(
    conn: &rusqlite::Connection, user: &str, id: &str, agent: &str,
    channels: &privacy::own_channel::OwnChannels,
) -> Result<ContinuedSource, String> {
    let mut metadata = read::metadata(conn, user, id)?.ok_or("session not found")?;
    read::upgrade_own_channel(conn, &mut metadata, channels)?;
    if metadata.agent != agent { return Err("session not found".into()); }
    let Class::OwnChannel { channel, since } = metadata.class else {
        return Err("session not found".into());
    };
    let generation = conn.query_row("SELECT created_at FROM sessions WHERE id=?1", [id], |r| r.get(0))
        .map_err(|_| "session not found")?;
    let rows = read::conversation_rows_since(conn, id, &since)?;
    let start = rows.len().saturating_sub(20);
    let rows = rows.into_iter().skip(start).map(|row| (
        row.id, row.message.role, row.message.content, row.message.timestamp, row.notice_kind,
    )).collect();
    Ok(ContinuedSource { channel, since, generation, rows })
}

#[derive(serde::Deserialize)]
struct StoredProcess {
    version: u64,
    #[serde(default)]
    agent: Option<String>,
    items: Vec<crate::webchat::timeline::TimelineItem>,
    #[serde(default)]
    truncated: bool,
}

fn parse_history_process(raw: Option<&str>) -> Option<StoredProcess> {
    let raw = raw.filter(|s| s.len() <= 32 * 1024)?;
    let process: StoredProcess = serde_json::from_str(raw).ok()?;
    (process.version == 1 && process.items.len() <= 200).then_some(process)
}

/// Stored output is display-only and reprojected using today's ceiling.
/// The RPC must authorize the parsed answerer before calling this projection.
fn history_process(home: &std::path::Path, sid: &str, owner: &str, raw: Option<&str>, dashboard: bool) -> Option<Value> {
    use crate::thinking::{policy, SinkLevel};
    use crate::webchat::timeline::filter_for;
    if !dashboard || !policy::is_webchat_session(sid) || !policy::ThinkingConfig::from_home(home).persist
        || !crate::thinking::redaction_for_display(home).permits_process() { return None; }
    let process = parse_history_process(raw)?;
    let agent = process.agent.as_deref().unwrap_or(owner);
    if !duduclaw_core::is_valid_agent_id(agent) { return None; }
    let agent_dir = home.join("agents").join(agent);
    let level = policy::resolve(home, Some(&agent_dir), sid, false).map_or(SinkLevel::Off, |p| p.level);
    let items = filter_for(level, &process.items);
    if items.is_empty() { return None; }
    Some(json!({"version":1,"agent":process.agent,"items":items,"truncated":process.truncated}))
}

struct ProcessAuthority {
    mode: Mode,
    personal_owner: Option<String>,
}

/// Full history access is not proof of being the person in the conversation.
/// Pin the stored origin, incarnation and (for DMs) verified binding cutoff.
#[derive(PartialEq, Eq)]
struct HistoryRestoreProof {
    class: Class,
    generation: String,
    channels: Option<privacy::own_channel::OwnChannels>,
}

impl HistoryRestoreProof {
    fn load(home: &std::path::Path, ctx: &UserContext, id: &str, agent: &str) -> Option<Self> {
        // Credential provenance is checked on the original request by the
        // caller; refreshed accounts intentionally carry ContextOrigin::Other.
        if ctx.member_key_id.is_some() || ctx.user_id.is_empty() { return None; }
        let conn = read::open(home).ok()?;
        conn.execute_batch("BEGIN DEFERRED").ok()?;
        let mut metadata = read::metadata(&conn, &ctx.user_id, id).ok()??;
        if metadata.agent != agent { return None; }
        let channels = if matches!(metadata.class, Class::External { .. }) {
            let channels = privacy::own_channel::OwnChannels::load(home, ctx).ok()?;
            read::upgrade_own_channel(&conn, &mut metadata, &channels).ok()?;
            Some(channels)
        } else { None };
        if !matches!(metadata.class, Class::Own | Class::OwnChannel { .. }) { return None; }
        let generation = conn.query_row("SELECT created_at FROM sessions WHERE id=?1", [id], |r| r.get(0)).ok()?;
        Some(Self { class: metadata.class, generation, channels })
    }

    fn permits_row(&self, row: &Value) -> bool {
        match &self.class {
            Class::Own => true,
            Class::OwnChannel { since, .. } => {
                let parse = |raw: &str| chrono::DateTime::parse_from_rfc3339(raw)
                    .map(|t| t.with_timezone(&chrono::Utc))
                    .or_else(|_| chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S")
                        .map(|t| t.and_utc()));
                row.get("timestamp").and_then(Value::as_str).and_then(|raw| parse(raw).ok())
                    .zip(parse(since).ok()).is_some_and(|(stamp, cutoff)| stamp >= cutoff)
            }
            _ => false,
        }
    }
}

struct HistoryRestoration {
    proof: HistoryRestoreProof,
    authority: ProcessAuthority,
    manager: Arc<duduclaw_redaction::RedactionManager>,
    contents: Vec<(usize, String)>,
}

/// Display-only owner restoration. Use the vault's scoped, ambiguity-refusing
/// lookup and require a durable history audit before releasing each original.
/// Never call restore_for_user here: it fixes the target to user_channel and
/// treats audit writes as best effort. No error detail may reach logs or UI.
fn restore_history_content(manager: &duduclaw_redaction::RedactionManager, agent: &str, id: &str, text: &str) -> String {
    use duduclaw_redaction::{AuditEvent, Caller, Token, token};
    let masked = || token::mask_tokens_for_display(text);
    // History reads must not generate replacement keys when a key is missing.
    if duduclaw_redaction::vault::key::load(agent, &manager.paths().key_dir).is_err() { return masked(); }
    let caller = Caller::owner(agent);
    let mut rest = text;
    let mut output = String::new();
    for raw in duduclaw_redaction::scan_tokens(text) {
        let Some((prefix, suffix)) = rest.split_once(raw.as_str()) else { return masked(); };
        output.push_str(prefix);
        let Some(token) = Token::parse(&raw) else { return masked(); };
        let entry = match manager.vault().lookup_mapping(&raw, agent, Some(id)) {
            Ok(entry) => entry,
            Err(_) => return masked(),
        };
        let original = entry.as_ref().filter(|e| e.restore_scope.allows(&caller))
            .and_then(|e| e.original.as_deref());
        if let (Some(original), Some(entry)) = (original, entry.as_ref()) {
            if manager.vault().record_reveal(&raw, &entry.agent_id, entry.session_id.as_deref()).is_err()
                || manager.audit_sink().emit_required(AuditEvent::RestoreOk {
                    agent_id: agent.to_owned(), caller: format!("owner:{agent}"),
                    target: "history".into(), token: raw,
                }).is_err() { return masked(); }
            output.push_str(original);
        } else {
            output.push_str(&token::display_placeholder(token.category()));
        }
        rest = suffix;
    }
    output.push_str(rest);
    output
}

impl MethodHandler {
    /// Keep the response masked throughout asynchronous projection. Only the
    /// synchronous return fence below may publish this pending display copy.
    async fn prepare_history_restore(
        &self, ctx: &UserContext, id: &str, agent: &str, messages: &mut [Value], step_up: Option<[u8; 32]>,
    ) -> Option<HistoryRestoration> {
        let mut contents = Vec::new();
        for (index, row) in messages.iter_mut().enumerate() {
            if let Some(content) = row.get("content").and_then(Value::as_str) {
                let original = content.to_owned();
                row["content"] = json!(duduclaw_redaction::token::mask_tokens_for_display(&original));
                if !duduclaw_redaction::scan_tokens(&original).is_empty() { contents.push((index, original)); }
            }
        }
        if contents.is_empty() { return None; }
        // The live account refresh supplies authority, not credential provenance.
        if ctx.origin != duduclaw_auth::acl::ContextOrigin::DashboardSession
            || ctx.member_key_id.is_some() { return None; }
        let live = self.bound_history_live(ctx).ok()?;
        let proof = HistoryRestoreProof::load(&self.home_dir, &live, id, agent)?;
        contents.retain(|(index, _)| proof.permits_row(&messages[*index]));
        if contents.is_empty() { return None; }
        let authority = self.history_process_access(&live, agent, step_up,
            crate::runtime_readiness::isolation_active()).await?;
        let crate::thinking::DisplayRedaction::Ready(manager) = crate::thinking::redaction_for_display(&self.home_dir)
            else { return None; };
        let worker_manager = manager.clone();
        let (id, agent) = (id.to_owned(), agent.to_owned());
        let permit = read::permit().ok()?;
        let contents = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            contents.into_iter().map(|(index, content)|
                (index, restore_history_content(&worker_manager, &agent, &id, &content))).collect()
        }).await.ok()?;
        Some(HistoryRestoration { proof, authority, manager, contents })
    }

    /// No await from this fence to the response. Revoked identity, ownership,
    /// binding, Personal access or redaction state leaves the masked copy intact.
    fn finish_history_restore(
        &self, ctx: &UserContext, id: &str, agent: &str, messages: &mut [Value], pending: Option<HistoryRestoration>,
    ) {
        let Some(pending) = pending else { return; };
        if ctx.origin != duduclaw_auth::acl::ContextOrigin::DashboardSession
            || ctx.member_key_id.is_some() { return; }
        let Ok(live) = self.bound_history_live(ctx) else { return; };
        if HistoryRestoreProof::load(&self.home_dir, &live, id, agent).as_ref() != Some(&pending.proof)
            || self.bound_history_recheck(&live, agent, pending.authority.mode).is_err()
            || self.process_owner_now(agent, crate::runtime_readiness::isolation_active())
                != Some(pending.authority.personal_owner) { return; }
        let readable = std::fs::read_to_string(self.home_dir.join("agents").join(agent).join("agent.toml"))
            .ok().and_then(|raw| raw.parse::<toml::Table>().ok()).is_some();
        let crate::thinking::DisplayRedaction::Ready(current) = crate::thinking::redaction_for_display(&self.home_dir)
            else { return; };
        if !readable || !Arc::ptr_eq(&current, &pending.manager)
            || duduclaw_redaction::vault::key::load(agent, &current.paths().key_dir).is_err() { return; }
        for (index, content) in pending.contents { messages[index]["content"] = json!(content); }
    }

    /// Read outside any request-local ownership snapshot at the return fence.
    fn process_owner_now(&self, agent: &str, protected: bool) -> Option<Option<String>> {
        if !protected { return Some(None); }
        crate::personal_visibility::invalidate_owner_cache(&self.home_dir);
        crate::personal_visibility::personal_owner(&self.home_dir, agent).ok()
    }

    /// A process belongs to its answerer, even when stored in another employee's
    /// session. Use the same live identity, Personal step-up and Viewer gates.
    async fn history_process_access(
        &self, ctx: &UserContext, agent: &str, step_up: Option<[u8; 32]>, protected: bool,
    ) -> Option<ProcessAuthority> {
        if !duduclaw_core::is_valid_agent_id(agent) { return None; }
        // Unknown, removed or unreadable employees must not inherit an Admin
        // shortcut or the session owner's permission.
        let path = self.home_dir.join("agents").join(agent).join("agent.toml");
        std::fs::read_to_string(path).ok()?.parse::<toml::Table>().ok()?;
        let personal_owner = self.process_owner_now(agent, protected)?;
        let live = self.bound_history_live(ctx).ok()?;
        self.personal_data_gate_under(&live, super::personal_data_gate::Target {
            method: "chat.sessions.history",
            category: crate::personal_visibility::DataCategory::Sessions,
            agent,
        }, step_up, protected).await.ok()?;
        let mode = privacy::mode(&self.home_dir, &self.bound_history_live(&live).ok()?, agent).ok()?;
        self.bound_history_recheck(&live, agent, mode).ok()?;
        if self.process_owner_now(agent, protected)? != personal_owner { return None; }
        Some(ProcessAuthority { mode, personal_owner })
    }

    async fn authorized_history_process(
        &self, ctx: &UserContext, sid: &str, owner: &str, raw: Option<&str>,
        step_up: Option<[u8; 32]>, protected: bool,
    ) -> Option<(Value, String, ProcessAuthority)> {
        if ctx.origin != duduclaw_auth::acl::ContextOrigin::DashboardSession || ctx.member_key_id.is_some() {
            return None;
        }
        let parsed = parse_history_process(raw)?;
        let agent = parsed.agent.as_deref().unwrap_or(owner);
        let mode = self.history_process_access(ctx, agent, step_up, protected).await?;
        let projected = history_process(&self.home_dir, sid, owner, raw, true)?;
        Some((projected, agent.to_owned(), mode))
    }

    /// Recheck after every other asynchronous history projection. Refusal only
    /// removes process metadata; the independently authorized message survives.
    async fn recheck_history_processes(
        &self, ctx: &UserContext, messages: &mut [Value],
        processes: &[(usize, String, ProcessAuthority)], step_up: Option<[u8; 32]>, protected: bool,
    ) {
        let mut refreshed = Vec::new();
        for (index, agent, initial) in processes {
            match self.history_process_access(ctx, agent, step_up, protected).await {
                Some(current) if initial.mode != Mode::Full || current.mode == Mode::Full => {
                    refreshed.push((*index, agent, current));
                }
                _ => { messages[*index].as_object_mut().unwrap().remove("process"); }
            }
        }
        // No await between these fences and returning. In particular, a later
        // answerer's asynchronous gate cannot leave an earlier owner's snapshot stale.
        let redaction_ok = crate::thinking::redaction_for_display(&self.home_dir).permits_process();
        let persist = crate::thinking::policy::ThinkingConfig::from_home(&self.home_dir).persist;
        for (index, agent, authority) in refreshed {
            let owner_unchanged = self.process_owner_now(agent, protected)
                .is_some_and(|owner| owner == authority.personal_owner);
            let employee_readable = std::fs::read_to_string(self.home_dir.join("agents").join(agent).join("agent.toml"))
                .ok().and_then(|raw| raw.parse::<toml::Table>().ok()).is_some();
            if !redaction_ok || !persist || !owner_unchanged || !employee_readable
                || self.bound_history_recheck(ctx, agent, authority.mode).is_err() {
                messages[index].as_object_mut().unwrap().remove("process");
            }
        }
    }

    // ── WebChat session history + resume handlers (WP3) ─────────
    //
    // These back the dashboard's "past conversations" picker and resume flow.
    // Sessions are keyed by agent in `sessions.db`; listing/history are
    // read-only and agent-scoped (same fail-closed intent as `runs.*`). The
    // resume write path itself lives in `webchat.rs` (the `/ws/chat` socket);
    // these RPCs only surface what exists so the client can pick a session id
    // to resume.

    pub(crate) async fn handle_chat_sessions_list(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let agent_filter = params
            .get("agent_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(a) = agent_filter {
            if !is_valid_agent_id(a) {
                return WsFrame::error_response("", "Invalid agent_id format");
            }
        }
        let limit = params
            .get("limit")
            .and_then(|v| v.as_u64())
            .unwrap_or(CHAT_SESSIONS_LIST_DEFAULT_LIMIT as u64)
            .min(CHAT_SESSIONS_LIST_MAX_LIMIT as u64) as usize;
        // RM-173: `archived: true` lists only archived (「已收起」) conversations,
        // with exactly the same authority and privacy filters as the live list.
        let archived = match params.get("archived") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return WsFrame::error_response("", "archived must be a boolean"),
        };

        let live = match self.bound_history_live(ctx) { Ok(c) => c, Err(e) => return WsFrame::error_response("", &e) };
        let initial = if let Some(agent) = agent_filter {
            match privacy::mode(&self.home_dir, &live, agent) { Ok(m) => m, Err(_) => return WsFrame::error_response("", "session not found") }
        } else if live.is_admin() && live.member_key_id.is_none() { Mode::Full } else { return WsFrame::error_response("", "agent_id required"); };
        if initial == Mode::Filtered {
            return match self.bound_history_list(&live, agent_filter.unwrap(), limit, archived).await {
                Ok(sessions) => WsFrame::ok_response("",json!({"sessions":sessions})),
                Err(e) => WsFrame::error_response("",&e),
            };
        }

        let rc = match self.reply_ctx.read().await.clone() {
            Some(c) => c,
            // Reply context not yet wired (very early startup) — no sessions to
            // show. Empty is the honest answer, not an error.
            None => return WsFrame::ok_response("", json!({ "sessions": [] })),
        };

        // v1.81 P1: an unscoped (Admin) listing hides Personal employees the
        // caller does not own; a scoped one was gated at dispatch. Applies to
        // the archived (RM-173) listing exactly as to the live one.
        let hidden = if agent_filter.is_none() {
            match self.personal_hidden_agents(&live).await {
                Ok(hidden) => hidden,
                Err(e) => return WsFrame::error_response("", e),
            }
        } else { Default::default() };
        match rc.session_manager.list_sessions_in(agent_filter, limit, archived).await {
            Ok(list) => {
                let channels = match full_channel_metadata(
                    self.home_dir.clone(), live.clone(),
                    list.iter().filter(|s| !hidden.contains(&s.agent_id)).map(|s| s.id.clone()).collect(),
                ).await {
                    Ok(channels) => channels,
                    Err(e) => return WsFrame::error_response("", &e),
                };
                let valid = if let Some(agent) = agent_filter {
                    self.bound_history_recheck(&live, agent, initial).is_ok()
                } else { self.bound_history_live(&live).is_ok_and(|c|c.is_admin()) };
                if !valid { return WsFrame::error_response("", "history authority changed; refresh"); }
                let sessions: Vec<Value> = list
                    .iter()
                    .filter(|s| !hidden.contains(&s.agent_id))
                    .map(|s| {
                        let mut row = json!({
                            "session_id": s.id,
                            "agent_id": s.agent_id,
                            "title": duduclaw_redaction::token::mask_tokens_for_display(&s.title),
                            "last_active": s.last_active,
                            "turns": s.turn_count,
                            "tokens": s.total_tokens,
                            "lineage": s.lineage,
                            "archived": archived,
                        });
                        if let Some(channel) = channels.get(&s.id) { channel.apply(&mut row); }
                        if archived {
                            // RM-173: `user` (cleared by its user: `/new`, a
                            // channel reset) or `retention` (inactivity).
                            row["archive_reason"] = json!(s
                                .archive_reason
                                .as_deref()
                                .unwrap_or(crate::session::ARCHIVE_REASON_RETENTION));
                        }
                        row
                    })
                    .collect();
                WsFrame::ok_response("", json!({ "sessions": sessions }))
            }
            Err(e) => WsFrame::error_response("", &format!("list sessions: {e}")),
        }
    }

    /// Shared conversation read gate for history JSON and attachment bytes.
    /// `step_up` is the Admin break-glass CSRF token for a Personal employee
    /// (v1.81 P1); attachment downloads carry none, so an Admin who is not
    /// the owner cannot fetch a Personal employee's attachments.
    async fn history_session_access(&self, ctx: &UserContext, requested: &str, step_up: Option<[u8; 32]>) -> Result<(UserContext, String, String, Mode, Class), String> {
        self.history_session_access_in(ctx, requested, false, "chat.sessions.history", step_up).await
    }

    /// [`Self::history_session_access`] for a live (`archived = false`) or an
    /// archived (`archived = true`, RM-173) conversation. In Filtered mode the
    /// other archive state reads as "session not found". `method` names the
    /// calling RPC in the P1 personal-data gate's audit row.
    async fn history_session_access_in(&self, ctx: &UserContext, requested: &str, archived: bool, method: &str, step_up: Option<[u8; 32]>) -> Result<(UserContext, String, String, Mode, Class), String> {
        let live = self.bound_history_live(ctx)?;
        let id = handles::resolve(&self.home_dir, &live.user_id, requested).await?;
        let rc = self.reply_ctx.read().await.clone().ok_or("session store unavailable")?;
        let owner = rc.session_manager.session_agent(&id).await
            .map_err(|_| "session not found")?.ok_or("session not found")?;
        // v1.81 P1d: a non-Admin cannot tell another person's Personal
        // employee's session from an unknown one.
        let admin = live.is_admin();
        self.personal_data_gate(&live, super::personal_data_gate::Target {
            method,
            category: crate::personal_visibility::DataCategory::Sessions,
            agent: &owner,
        }, step_up).await.map_err(|e| if admin { e.to_string() } else { "session not found".to_string() })?;
        let mode = privacy::mode(&self.home_dir, &live, &owner)?;
        let class = if mode == Mode::Filtered {
            let home = self.home_dir.clone();
            let reader = live.clone();
            let raw = id.clone();
            let permit = read::permit()?;
            let metadata = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let c = read::open(&home)?;
                let mut metadata = read::metadata_in(&c, &reader.user_id, &raw, archived)?;
                if let (Some(metadata), Ok(channels)) = (&mut metadata,
                    privacy::own_channel::OwnChannels::load(&home, &reader)) {
                    read::upgrade_own_channel(&c, metadata, &channels)?;
                }
                Ok::<_, String>(metadata)
            }).await.map_err(|_| "session not found")??.ok_or("session not found")?;
            if metadata.agent != owner || metadata.class == Class::Hidden
                || !privacy::key_class_allowed(&live, &metadata.class)
            { return Err("session not found".into()); }
            metadata.class
        } else { Class::Own };
        self.bound_history_recheck(&live, &owner, mode)?;
        Ok((live, id, owner, mode, class))
    }

    /// Q3 B: copy only the verified owner's visible context into a NEW WebChat.
    pub(crate) async fn handle_chat_sessions_continue(&self, params: Value, ctx: &UserContext) -> WsFrame {
        match self.continue_channel_session(&params, ctx).await {
            Ok(response) => WsFrame::ok_response("", response),
            Err(error) => WsFrame::error_response("", match error.as_str() {
                "history authority changed; refresh" | "history rate limited"
                | "summary unavailable; retry with carry=verbatim"
                | "invalid carry; expected summary or verbatim" => &error,
                _ => "session not found",
            }),
        }
    }

    async fn continue_channel_session(&self, params: &Value, ctx: &UserContext) -> Result<Value, String> {
        let requested = params.get("session_id").and_then(Value::as_str).ok_or("session not found")?;
        if requested.is_empty() || requested.len() > 1024 || ctx.member_key_id.is_some() {
            return Err("session not found".into());
        }
        let (live, source_id, agent, mode, _) = self.history_session_access_in(
            ctx, requested, false, "chat.sessions.continue", None,
        ).await.map_err(|_| "session not found")?;
        let rc = self.reply_ctx.read().await.clone().ok_or("session not found")?;
        let db = self.user_db.read().await.clone().ok_or("session not found")?;
        // Capture before resolving WebChat access; any identity/ACL writer
        // since that read prevents the final users.db generation lease.
        let generation = db.acl_generation().map_err(|_| "session not found")?;
        let policy = crate::webchat::access::authorize_resume_target(&rc, db.clone(), &live.user_id, &agent)
            .await.map_err(|_| "session not found")?;
        crate::team_history::limits::take(&self.home_dir, &format!("bound:{}", live.user_id), true)
            .map_err(|_| "history rate limited")?;
        let (home, reader, raw, employee) = (self.home_dir.clone(), live.clone(), source_id.clone(), agent.clone());
        let permit = read::permit()?;
        let (source, channels) = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let channels = privacy::own_channel::OwnChannels::load(&home, &reader)?;
            let conn = read::open(&home)?;
            let source = continued_source(&conn, &reader.user_id, &raw, &employee, &channels)?;
            Ok::<_, String>((source, channels))
        }).await.map_err(|_| "session not found")?.map_err(|_| "session not found")?;
        let carry = ContinueCarry::parse(params)?;
        let target = crate::webchat::continued_session_id(&live.user_id, &agent);
        let handle = handles::issue(&self.home_dir, &live.user_id, &source_id)?;
        let state = crate::redaction_sources::current(&self.home_dir);
        let turns: Vec<_> = source.rows.iter().map(|(_, role, content, _, _)| crate::runtime::ConversationTurn {
            trusted_notice: false, role: role.clone(),
            content: crate::redaction_sources::redact_outbound_notice(&state, &agent, &target, &agent, content),
        }).collect();
        // Envelope attributes are time bounds, never raw platform/session ids.
        let from = source.rows.first().map(|row| row.3.as_str()).unwrap_or(&source.since);
        let to = source.rows.last().map(|row| row.3.as_str()).unwrap_or(&source.since);
        let content = match carry {
            ContinueCarry::Transcript => crate::session_notice::format_continued_context(&source.channel, from, to, &turns),
            ContinueCarry::Summary => {
                let agent_dir = rc.registry.read().await.get(&agent)
                    .map(|loaded| loaded.dir.clone()).ok_or("session not found")?;
                let summary = crate::session_summarizer::summarize_for_continue(
                    &self.home_dir, &agent_dir, &agent, &turns,
                ).await?;
                // Model output is untrusted too; redact again before persisting.
                let summary = crate::redaction_sources::redact_outbound_notice(
                    crate::redaction_sources::current(&self.home_dir), &agent, &target, &agent, &summary,
                );
                crate::session_notice::format_continued_summary(&source.channel, from, to, &summary)
            }
        };
        let response = json!({"session_id":target,"agent_id":agent,
            "continued_from":{"session_id":handle,"channel":source.channel}});
        let source_digest = crate::team_history::audit::session_digest(&self.home_dir, &source_id)?;
        let target_digest = crate::team_history::audit::session_digest(&self.home_dir, &target)?;
        self.bound_history_recheck(&live, &agent, mode)?;
        channels.recheck(&self.home_dir, &self.bound_history_live(&live)?)?;
        // Personal ownership is mandatory even for Admins. The ACL generation
        // lease below fences changes after this final fresh ownership read.
        if crate::personal_visibility::acl_denies(&self.home_dir,
            crate::runtime_readiness::isolation_active(), &live.user_id, &agent) {
            return Err("session not found".into());
        }
        rc.session_manager.create_continued_session(&target, &agent, &live.user_id, &source_id, &content, &db, generation, |tx| {
            if continued_source(&tx, &live.user_id, &source_id, &agent, &channels)? != source {
                return Err("history authority changed; refresh".into());
            }
            policy.with_current(|| {
                if !privacy::own_channel_configured(&self.home_dir) {
                    return Err("history authority changed; refresh".into());
                }
                crate::team_history::audit::write(&self.home_dir, "own_channel_continued", &live.user_id, &agent,
                    json!({"viewer":live.user_id,"agent":agent,"source_session":source_digest,"session":target_digest}), None)?;
                if !privacy::own_channel_configured(&self.home_dir) {
                    return Err("history authority changed; refresh".into());
                }
                tx.commit().map_err(|_| "session not found".to_owned())
            }).map_err(|_| "history authority changed; refresh")?
        }).await?;
        self.bound_history_recheck(&live, &agent, mode)?;
        channels.recheck(&self.home_dir, &self.bound_history_live(&live)?)?;
        Ok(response)
    }

    /// Reissue the source handle only for its still-verified owner. A lost
    /// binding hides the link without expanding the copied WebChat's authority.
    async fn continued_history_link(&self, live: &UserContext, id: &str, agent: &str) -> Result<Option<Value>, String> {
        if live.member_key_id.is_some() { return Ok(None); }
        let (home, reader, id, agent) = (self.home_dir.clone(), live.clone(), id.to_owned(), agent.to_owned());
        let permit = read::permit()?;
        tokio::task::spawn_blocking(move || {
            use rusqlite::OptionalExtension;
            let _permit = permit;
            let conn = read::open(&home)?;
            let source: Option<String> = conn.query_row(
                "SELECT continued_from FROM sessions WHERE id=?1 AND agent_id=?2 AND origin_kind='webchat_user' AND owner_user_id=?3",
                rusqlite::params![id, agent, reader.user_id], |r| r.get::<_, Option<String>>(0))
                .optional().map_err(|_| "history unavailable")?.flatten();
            let Some(source) = source else { return Ok(None); };
            let channels = privacy::own_channel::OwnChannels::load(&home, &reader)?;
            let Some(mut metadata) = read::metadata(&conn, &reader.user_id, &source)? else { return Ok(None); };
            read::upgrade_own_channel(&conn, &mut metadata, &channels)?;
            let Class::OwnChannel { channel, .. } = metadata.class else { return Ok(None); };
            if metadata.agent != agent { return Ok(None); }
            let handle = handles::issue(&home, &reader.user_id, &source)?;
            channels.recheck(&home, &super::bound_history_rpc::live_bound_reader(&home, &reader)?)?;
            Ok(Some(json!({"session_id":handle,"channel":channel})))
        }).await.map_err(|_| "history unavailable")?
    }

    pub(crate) async fn handle_chat_sessions_history(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let session_id = params
            .get("session_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if session_id.is_empty() {
            return WsFrame::error_response("", "session_id is required");
        }
        let limit = params
            .get("limit")
            .and_then(|v| v.as_u64())
            .unwrap_or(CHAT_HISTORY_DEFAULT_LIMIT as u64)
            .min(CHAT_HISTORY_MAX_LIMIT as u64) as usize;

        if self.reply_ctx.read().await.is_none() { return WsFrame::error_response("", "session store unavailable"); }

        let step_up = params.get(super::personal_data_gate::STEP_UP_FIELD)
            .and_then(|raw| serde_json::from_value::<[u8; 32]>(raw.clone()).ok());
        let (live, session_id, owner, initial, class) = match self.history_session_access(ctx, &session_id, step_up).await {
            Ok(access) => access, Err(e) => return WsFrame::error_response("", &e),
        };
        if let Class::External { channel } = &class {
            return match self.bound_external_history(&live, &session_id, &owner, channel, limit).await {
                Ok(value) => WsFrame::ok_response("", value), Err(e) => WsFrame::error_response("", &e),
            };
        }
        if let Class::OwnChannel { channel, since } = &class {
            let binding = match privacy::own_channel::OwnChannels::load(&self.home_dir, &live) {
                Ok(binding) => binding, Err(e) => return WsFrame::error_response("", &e),
            };
            return match self.bound_own_channel_history(&live, &session_id, &owner, channel, since, limit).await {
                Ok(mut value) => {
                    let messages = value["messages"].as_array_mut().unwrap();
                    let pending = self.prepare_history_restore(ctx, &session_id, &owner, messages, step_up).await;
                    if let Err(e) = self.bound_history_recheck(&live, &owner, initial) {
                        return WsFrame::error_response("", &e);
                    }
                    self.finish_history_restore(ctx, &session_id, &owner, messages, pending);
                    // The added restore worker is another await after the
                    // channel reader's fence: recheck its binding again too.
                    if let Err(e) = self.bound_history_live(&live)
                        .and_then(|current| binding.recheck(&self.home_dir, &current)) {
                        return WsFrame::error_response("", &e);
                    }
                    if let Err(e) = crate::chat_attachments::bound_history_response(&mut value) {
                        return WsFrame::error_response("", &e);
                    }
                    WsFrame::ok_response("", value)
                }
                Err(e) => WsFrame::error_response("", &e),
            };
        }
        // External and cutoff-aware OwnChannel readers return above.
        // Only the caller's own webchat may use the full history reader.
        if class != Class::Own { return WsFrame::error_response("", "session not found"); }

        let admission = match crate::chat_attachments::limits::history(&self.home_dir, &live.user_id) {
            Ok(p) => std::sync::Arc::new(p), Err(e) => return WsFrame::error_response("", &e),
        };
        let home = self.home_dir.clone();
        let user = live.user_id.clone();
        let session = session_id.clone();
        let agent = owner.clone();
        let worker_admission = admission.clone();
        let projected = tokio::task::spawn_blocking(move || {
            let _admission = worker_admission;
            let index = crate::artifacts::HistoryIndex::load(&home, Some(&agent));
            let rows = crate::chat_attachments::history_rows(&home, &session, limit)?;
            let mut references_left = crate::chat_attachments::limits::MAX_REFERENCES;
            let mut attachments_left = crate::chat_attachments::limits::MAX_ATTACHMENTS;
            let projected: Vec<_> = rows.into_iter().map(|entry| {
                let (body, attachments) = crate::chat_attachments::project_indexed(
                    &home, &user, &session, &agent, entry.id, &entry.message.content,
                    &index, &mut references_left, &mut attachments_left,
                );
                (entry, body, attachments)
            }).collect();
            Ok::<_, String>((index, projected))
        }).await.map_err(|_| "history unavailable".to_owned()).and_then(|r| r);
        match projected {
            Ok((index, projected)) => {
                let store = match self.workflow_store().await {
                    Ok(s) => s, Err(e) => return WsFrame::error_response("", &e),
                };
                let entries: Vec<_> = projected.iter().map(|(entry, _, _)| entry).collect();
                let mut cards = self.chat_history_cards(&live, &session_id, &entries).await;
                let mut messages = Vec::new();
                let mut processes = Vec::new();
                let protected = crate::runtime_readiness::isolation_active();
                for (entry, body, candidates) in projected {
                    if !self.chat_history_task_notice_visible(&live, &session_id, &entry).await {
                        continue;
                    }
                    let m = &entry.message;
                    let mut attachments = Vec::new();
                    for attachment in candidates {
                        if crate::review_evidence::download::authorize_artifact_access_indexed(
                            &self.home_dir, &store, &live, Some(&owner), &attachment.filename, &index,
                        ).await.is_ok() {
                            attachments.push(attachment);
                        }
                    }
                    let (content, artifact) = chat_history_row_content_and_artifact(&m.role, &body);
                    let mut row = json!({
                        "role": m.role, "content": content, "timestamp": m.timestamp,
                        "tokens": m.tokens, "attachments": attachments, "id": entry.id,
                    });
                    if m.role == "assistant" {
                        if let Some((process, agent, mode)) = self.authorized_history_process(
                            ctx, &session_id, &owner, entry.process_json.as_deref(), step_up, protected,
                        ).await {
                            processes.push((messages.len(), agent, mode));
                            row["process"] = process;
                        }
                    }
                    if let Some(a) = artifact { row["artifact"] = a; }
                    if let Some(cards) = cards.remove(&entry.id) { row["cards"] = json!(cards); }
                    if let Some(id) = &entry.client_msg_id { row["client_msg_id"] = json!(id); }
                    if let Some(kind) = &entry.notice_kind { row["notice_kind"] = json!(kind); }
                    messages.push(row);
                }
                let channels = if initial == Mode::Full {
                    match full_channel_metadata(self.home_dir.clone(), live.clone(), vec![session_id.clone()]).await {
                        Ok(channels) => channels,
                        Err(e) => return WsFrame::error_response("", &e),
                    }
                } else { Default::default() };
                let continued_from = match self.continued_history_link(&live, &session_id, &owner).await {
                    Ok(link) => link, Err(e) => return WsFrame::error_response("", &e),
                };
                let restoration = self.prepare_history_restore(ctx, &session_id, &owner, &mut messages, step_up).await;
                self.recheck_history_processes(&live, &mut messages, &processes, step_up, protected).await;
                if let Err(e) = self.bound_history_recheck(&live, &owner, initial) {
                    return WsFrame::error_response("", &e);
                }
                self.finish_history_restore(ctx, &session_id, &owner, &mut messages, restoration);
                let mut response=json!({"session_id":session_id,"agent_id":owner,"messages":messages});
                if let Some(link) = continued_from { response["continued_from"] = link; }
                if initial==Mode::Filtered {response["privacy_mode"]=json!("own");response["channel"]=json!("webchat");}
                if let Some(channel) = channels.get(&session_id) {
                    channel.apply(&mut response);
                    response["privacy_mode"] = json!("full_channel");
                }
                if let Err(e) = crate::chat_attachments::bound_history_response(&mut response) {
                    return WsFrame::error_response("", &e);
                }
                WsFrame::ok_response("",response)
            }
            Err(e) => WsFrame::error_response("", &format!("session history: {e}")),
        }
    }
    /// RM-173 `chat.sessions.restore {session_id}` — bring back one of the
    /// caller's own archived (「已收起」) conversations.
    ///
    /// Authority is exactly the read gate used to open a conversation
    /// ([`Self::history_session_access_in`]: live account, handle resolution,
    /// agent binding, privacy mode, stored-origin classification), restricted
    /// further to conversations the caller may write to: in the privacy-
    /// filtered mode only their own WebChat (`Class::Own`) — a masked,
    /// read-only external conversation cannot be restored. A conversation a
    /// user cleared (`archive_reason = 'user'` or the sticky
    /// `user_cleared_at`) is restorable only by a live Admin or its own
    /// WebChat owner, whatever the privacy mode. Audited
    /// (`chat_session_restored`, fail closed) before the write.
    pub(crate) async fn handle_chat_sessions_restore(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let requested = params
            .get("session_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if requested.is_empty() || requested.len() > 1024 {
            return WsFrame::error_response("", "session_id is required");
        }
        let Some(rc) = self.reply_ctx.read().await.clone() else {
            return WsFrame::error_response("", "session store unavailable");
        };
        // v1.81 P1: the same personal-data gate as opening the conversation
        // (another person's Personal employee: refused, or an audited Admin
        // break-glass step-up).
        let step_up = params.get(super::personal_data_gate::STEP_UP_FIELD)
            .and_then(|raw| serde_json::from_value::<[u8; 32]>(raw.clone()).ok());
        let (live, id, owner, mode, class) = match self.history_session_access_in(ctx, &requested, true, "chat.sessions.restore", step_up).await {
            Ok(access) => access,
            Err(e) => return WsFrame::error_response("", &e),
        };
        if matches!(class, Class::OwnChannel { .. }) {
            return WsFrame::error_response("", "session not found");
        }
        if class != Class::Own {
            return WsFrame::error_response("", "permission denied");
        }
        let state = match rc.session_manager.archive_state(&id).await {
            Ok(a) => a,
            Err(_) => return WsFrame::error_response("", "session not found"),
        };
        let Some((archived_at, archive_reason)) = state else {
            // Already live (e.g. a new message restored it): nothing to do.
            return WsFrame::ok_response("", json!({"session_id": requested, "restored": false}));
        };
        // RM-173: a conversation a USER cleared is theirs. Full mode grants
        // `Class::Own` to every Full-mode viewer (Admin, the agent's Owner, a
        // Viewer when bound_history_privacy is off), so that is not enough
        // here: only a live Admin or the conversation's own WebChat owner may
        // restore it. The sticky `user_cleared_at` keeps this true after an
        // earlier restore and re-archive. Refused like a missing session.
        let user_cleared = match rc.session_manager.user_cleared_at(&id).await {
            Ok(mark) => mark.is_some() || archive_reason == crate::session::ARCHIVE_REASON_USER,
            Err(_) => return WsFrame::error_response("", "session not found"),
        };
        if user_cleared && !live.is_admin() {
            let own_webchat = matches!(
                rc.session_manager.session_origin(&id).await,
                Ok(Some(origin)) if origin.kind() == crate::session_origin::OriginKind::WebchatUser
                    && origin.owner_user_id() == Some(live.user_id.as_str())
            );
            if !own_webchat {
                return WsFrame::error_response("", "session not found");
            }
        }
        if let Err(e) = self.bound_history_recheck(&live, &owner, mode) {
            return WsFrame::error_response("", &e);
        }
        let digest = match crate::team_history::audit::session_digest(&self.home_dir, &id) {
            Ok(d) => d,
            Err(_) => return WsFrame::error_response("", "audit unavailable"),
        };
        if crate::team_history::audit::write(
            &self.home_dir,
            "chat_session_restored",
            &live.user_id,
            &owner,
            json!({"actor_user_id": live.user_id, "agent": owner, "session": digest,
                   "archived_at": archived_at, "archive_reason": archive_reason, "user_cleared": user_cleared, "privacy_mode": if mode == Mode::Full { "full" } else { "own" }}),
            None,
        )
        .is_err()
        {
            return WsFrame::error_response("", "audit unavailable");
        }
        match rc.session_manager.restore_archived(&id).await {
            Ok(_) => WsFrame::ok_response("", json!({"session_id": requested, "restored": true})),
            Err(_) => WsFrame::error_response("", "restore failed"),
        }
    }

    /// Membership is checked independently of cached routing data. No handles
    /// are issued here and no per-reference ledger scans are performed.
    async fn history_contains_attachment(&self, ctx: &UserContext, reference: &crate::chat_attachments::Reference, index: std::sync::Arc<crate::artifacts::HistoryIndex>) -> Result<(), String> {
        let (live, session, agent, mode, class) = self.history_session_access(ctx, &reference.session, None).await?;
        if class != Class::Own || agent != reference.agent { return Err("attachment unavailable".into()); }
        let home = self.home_dir.clone();
        let message = reference.message;
        let path = reference.path.clone();
        let worker_agent = agent.clone();
        let permit = read::permit()?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let conn = read::open(&home)?;
            let raw: String = conn.query_row(
                "SELECT content FROM session_messages WHERE id=?1 AND session_id=?2 AND hidden=0 AND undone_at IS NULL AND role IN ('user','assistant') AND length(CAST(content AS BLOB))<=1048576",
                rusqlite::params![message, session], |r| r.get(0),
            ).map_err(|_| "attachment unavailable")?;
            let (_, refs) = crate::chat_attachments::parse(&raw);
            if !refs.into_iter().any(|(_, raw)| crate::chat_attachments::archived_path_indexed(&home, &worker_agent, &raw, &index).as_deref() == Some(path.as_str())) {
                return Err("attachment unavailable".to_owned());
            }
            Ok(())
        }).await.map_err(|_| "attachment unavailable")??;
        self.bound_history_recheck(&live, &agent, mode)
    }

    pub(crate) async fn history_attachment_bytes(&self, ctx: &UserContext, id: &str, max: u64) -> Result<(Vec<u8>, String, std::sync::Arc<crate::chat_attachments::limits::Permit>), String> {
        let live = self.bound_history_live(ctx)?;
        let admission = std::sync::Arc::new(crate::chat_attachments::limits::download(&self.home_dir, &live.user_id, max)?);
        let raw = handles::resolve_attachment(&self.home_dir, &live.user_id, id).await?;
        let reference: crate::chat_attachments::Reference = serde_json::from_str(&raw).map_err(|_| "attachment unavailable")?;
        // Check conversation authority before any attachment disk I/O.
        let (_, _, agent, _, class) = self.history_session_access(&live, &reference.session, None).await?;
        if agent != reference.agent || class != Class::Own { return Err("attachment unavailable".into()); }
        let home = self.home_dir.clone();
        let path = reference.path.clone();
        let worker_admission = admission.clone();
        let (index, bytes, hash, filename) = tokio::task::spawn_blocking(move || {
            let _admission = worker_admission;
            let index = std::sync::Arc::new(crate::artifacts::HistoryIndex::load(&home, Some(&agent)));
            let (file, filename) = crate::chat_attachments::open(&home, &agent, &path)?;
            let (bytes, hash) = crate::chat_attachments::snapshot(file, max)?;
            Ok::<_, String>((index, bytes, hash, filename))
        }).await.map_err(|_| "attachment unavailable")??;
        self.history_contains_attachment(&live, &reference, index.clone()).await?;
        let store = self.workflow_store().await?;
        crate::review_evidence::download::authorize_artifact_access_snapshot(
            &self.home_dir, &store, &live, Some(&reference.agent), &filename, &hash, bytes.len() as u64, &index,
        ).await?;
        self.history_contains_attachment(&live, &reference, index).await?;
        Ok((bytes, filename, admission))
    }

    #[cfg(test)]
    pub(crate) async fn open_history_attachment(&self, ctx: &UserContext, id: &str) -> Result<(std::io::Cursor<Vec<u8>>, String), String> {
        let (bytes, name, _permit) = self.history_attachment_bytes(ctx, id, crate::chat_attachments::limits::MAX_DOWNLOAD).await?;
        Ok((std::io::Cursor::new(bytes), name))
    }
}

#[cfg(test)]
#[path = "chat_sessions_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "chat_sessions_continue_tests.rs"]
mod continue_tests;
