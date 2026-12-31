use super::*;

/// Read the default_agent from config.toml [general] section.
pub(super) async fn get_default_agent(home_dir: &Path) -> Option<String> {
    let config_path = home_dir.join("config.toml");
    let content = tokio::fs::read_to_string(&config_path).await.ok()?;
    let table: toml::Table = content.parse().ok()?;
    let general = table.get("general")?.as_table()?;
    let name = general.get("default_agent")?.as_str()?;
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

/// WP1.3: resolve the agent directory that a channel turn's `📎DELIVER:` paths
/// must live under (the trusted sandbox root for path validation).
///
/// `explicit_agent` is the per-bot / user-bound agent when the channel knows
/// it; otherwise the configured `[general] default_agent` is used, falling back
/// to the registry's main agent. Returns `None` only when no agent can be
/// resolved at all (then delivery is skipped, fail-closed).
pub async fn resolve_agent_dir_for_delivery(
    ctx: &ReplyContext,
    explicit_agent: Option<&str>,
) -> Option<std::path::PathBuf> {
    let id = match explicit_agent {
        Some(a) if !a.is_empty() => a.to_string(),
        _ => match get_default_agent(&ctx.home_dir).await {
            Some(d) => d,
            None => {
                let reg = ctx.registry.read().await;
                reg.main_agent()?.config.agent.name.clone()
            }
        },
    };
    Some(ctx.home_dir.join("agents").join(&id))
}

/// WP1.3: resolve the base directory an inbound attachment should be saved
/// under. Prefers the (per-agent) directory from
/// [`resolve_agent_dir_for_delivery`] so files land in
/// `~/.duduclaw/agents/<id>/attachments/`; falls back to the shared home dir
/// only when no agent can be resolved. `save_attachment_in_base` appends the
/// `attachments/` segment.
pub async fn resolve_attachment_base(
    ctx: &ReplyContext,
    explicit_agent: Option<&str>,
) -> std::path::PathBuf {
    resolve_agent_dir_for_delivery(ctx, explicit_agent)
        .await
        .unwrap_or_else(|| ctx.home_dir.clone())
}

/// WP1.3: post-process a finished reply for `📎DELIVER:` markers — send any
/// referenced files through `sender` and return the user-visible text (marker
/// lines stripped). Markerless replies can send files only with a guarded opt-in.
/// When the sandbox root can't be resolved, markers are stripped without
/// sending (fail-closed — never leak the raw marker, never send unvalidated).
pub async fn deliver_documents_for_reply(
    ctx: &ReplyContext,
    explicit_agent: Option<&str>,
    reply: String,
    sender: &dyn crate::channel_sender::ChannelSender,
) -> String {
    deliver_documents_for_reply_guarded(ctx, explicit_agent, reply, sender, None).await
}

pub(crate) async fn resolve_answering_delivery_dir(
    ctx: &ReplyContext,
    delivery_agent: Option<&str>,
) -> Option<std::path::PathBuf> {
    match delivery_agent.filter(|id| duduclaw_core::is_valid_agent_id(id)) {
        Some(id) => ctx
            .registry
            .read()
            .await
            .get(id)
            .filter(|agent| agent.config.agent.status.is_operational())
            .map(|agent| agent.dir.clone()),
        None => None,
    }
}

/// Process explicit files for a text-only adapter using its existing reply
/// transport. The adapter retains its account, room, and reply-webhook scope.
pub(crate) async fn text_only_document_reply(
    ctx: &ReplyContext,
    guarded: &GuardedReply,
    channel: &'static str,
) -> String {
    use crate::channel_sender::{ChannelSendError, ChannelSender};
    struct ReplyNotes<'a> {
        home: &'a Path,
        channel: &'static str,
        notes: std::sync::Mutex<Vec<String>>,
    }
    #[async_trait::async_trait]
    impl ChannelSender for ReplyNotes<'_> {
        fn home_dir(&self) -> Option<&Path> { Some(self.home) }
        fn channel_type(&self) -> &'static str { self.channel }
        async fn send_text(&self, text: &str) -> std::result::Result<(), ChannelSendError> {
            self.notes.lock().unwrap().push(text.to_owned());
            Ok(())
        }
        async fn send_photo(&self, _: &[u8], _: &str) -> std::result::Result<(), ChannelSendError> {
            Err(ChannelSendError("Document reply does not send photos".into()))
        }
        async fn request_confirmation(&self, _: &str, _: Option<&[u8]>, _: u64) -> std::result::Result<bool, ChannelSendError> {
            Ok(false)
        }
    }

    let sender = ReplyNotes { home: &ctx.home_dir, channel, notes: Default::default() };
    let cleaned = deliver_documents_for_reply_guarded(ctx, None, guarded.text.clone(), &sender, Some(guarded)).await;
    if guard_lost(Some(guarded)).await {
        return CCR_DELIVERY_REFUSED_TEXT.to_string();
    }
    let mut parts = vec![cleaned];
    parts.extend(sender.notes.into_inner().unwrap());
    parts.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n\n")
}

/// Retain and recheck the source lease across file staging and every channel
/// document upload. A staged revocation suppresses remaining uploads and
/// prevents source-derived filenames or paths from reaching the final text.
pub async fn deliver_documents_for_reply_guarded(
    ctx: &ReplyContext,
    explicit_agent: Option<&str>,
    reply: String,
    sender: &dyn crate::channel_sender::ChannelSender,
    guarded: Option<&GuardedReply>,
) -> String {
    // `office_docs::DeliveryCheck` is a sync `dyn Fn() -> bool` shared with
    // non-async staging code, so the in-loop hook uses the blocking form; it
    // latches a lost lease and the awaited rechecks around it (and `Drop`)
    // run the rollback.
    let still_valid = || guarded.is_none_or(GuardedReply::still_valid_blocking);
    if guard_lost(guarded).await {
        return CCR_DELIVERY_REFUSED_TEXT.to_string();
    }
    let check = guarded.map(|_| &still_valid as &crate::office_docs::DeliveryCheck<'_>);
    // The adapter's default can differ from the employee that answered.
    // Markerless sweeps are an explicit opt-in for a guarded turn only.
    let declared = reply.contains(crate::office_docs::DELIVER_MARKER);
    if !declared
        && !(guarded.is_some()
            && crate::office_docs::reply_mentions_document(&reply)
            && crate::office_docs::undeclared_sweep_enabled_for_channel(&ctx.home_dir, sender.channel_type()))
    {
        return if guard_lost(guarded).await { CCR_DELIVERY_REFUSED_TEXT.to_string() } else { reply };
    }
    let delivery_agent = match guarded {
        Some(turn) => turn.answered_by.as_ref().map(|who| who.id.as_str()),
        None => explicit_agent,
    };
    let agent_dir = resolve_answering_delivery_dir(ctx, delivery_agent).await;
    let Some(agent_dir) = agent_dir else {
        if !declared {
            return if guard_lost(guarded).await { CCR_DELIVERY_REFUSED_TEXT.to_string() } else { reply };
        }
        if guard_lost(guarded).await {
            return CCR_DELIVERY_REFUSED_TEXT.to_string();
        }
        let (cleaned, _) = crate::office_docs::parse_deliverables(&reply);
        return format!("{cleaned}\n\n📎 無法確認產生檔案的 AI 員工，已停止送檔。請重新指定員工後再試一次。");
    };

    if guard_lost(guarded).await {
        return CCR_DELIVERY_REFUSED_TEXT.to_string();
    }
    if !declared {
        crate::channel_routes::transport(guarded, crate::office_docs::sweep_undeclared_deliverables_checked(
            &agent_dir,
            &ctx.home_dir,
            sender,
            check,
        )).await;
        return if guard_lost(guarded).await { CCR_DELIVERY_REFUSED_TEXT.to_string() } else { reply };
    }
    let delivered = crate::channel_routes::transport(guarded, crate::office_docs::process_deliverables_checked(
        &reply,
        &agent_dir,
        &ctx.home_dir,
        sender,
        check,
    ))
    .await;
    if guard_lost(guarded).await {
        CCR_DELIVERY_REFUSED_TEXT.to_string()
    } else {
        delivered
    }
}

#[cfg(test)]
#[tokio::test]
async fn rm246_held_provider_request_and_attachment_lose_authority_on_reassignment() {
    use crate::isolation_http::LiveRequest;
    let (home, ctx, _runtime, _calls) = super::entry_gate_test_helpers::owned_channel(duduclaw_core::types::RuntimeType::Codex).await;
    let db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
    let user = db.create_user("first@example.test", "Synthetic", "Synthetic-234567", duduclaw_auth::UserRole::Employee).unwrap();
    let other = db.create_user("other@example.test", "Synthetic", "Synthetic-234567", duduclaw_auth::UserRole::Employee).unwrap();
    for member in [&user, &other] { db.bind_agent(&member.id, "worker", duduclaw_auth::AccessLevel::Operator).unwrap(); }
    db.bind_channel_identity(&user.id, "telegram", "42", true).unwrap();
    let root = "telegram:42";
    let (plan, digest) = crate::channel_routes::fixture_plan(home.path(), "first-delivery", &[("telegram", "app-a", root, "42", &user.id, "worker")]);
    crate::channel_routes::apply(home.path(), &plan, &digest).unwrap();
    let old = crate::channel_routes::admit(&ctx, "telegram", "app-a", root, "42").await.unwrap();
    assert!(old.matches("telegram", "app-a", root, "42"));
    assert!(!old.matches("telegram", "app-b", root, "42"));
    let session = old.open_turn_session(&ctx, root).await.unwrap();
    let reply = GuardedReply::new("synthetic".into(), None, vec![crate::channel_routes::session_delivery_lease(
        home.path(), old.clone(), &session.id, &session.created_at,
    )], None).await;
    let provider = crate::test_channel_provider::TestChannelProvider::start().await;
    let api = crate::telegram::telegram_poll_api_base(&provider.token);
    let http = reqwest::Client::new();
    // Construct each request inside the reply scope so it retains the lease
    // even when the provider future is awaited outside that scope.
    let make_request = || async { http.post(format!("{api}/sendDocument")).send_authorized() };
    crate::channel_routes::transport(Some(&reply), make_request()).await.await.unwrap();
    let held = crate::channel_routes::transport(Some(&reply), make_request()).await;
    assert_eq!(provider.requests().len(), 1);
    let file = crate::media::save_routed_attachment(&ctx, Some(&old), b"synthetic", "positive.txt").await.unwrap();
    assert!(file.exists());
    db.unbind_channel_identity("telegram", "42").unwrap();
    db.bind_channel_identity(&other.id, "telegram", "42", true).unwrap();
    let (plan, digest) = crate::channel_routes::fixture_plan(home.path(), "other-delivery", &[("telegram", "app-b", root, "42", &other.id, "worker")]);
    crate::channel_routes::apply(home.path(), &plan, &digest).unwrap();
    let replacement = crate::channel_routes::admit(&ctx, "telegram", "app-b", root, "42").await.unwrap();
    assert!(!replacement.allows_session(&ctx, &session.id).await);
    assert!(held.await.is_err());
    assert_eq!(provider.requests().len(), 1);
    assert!(crate::media::save_routed_attachment(&ctx, Some(&old), b"synthetic", "denied.txt").await.is_err());
    assert_eq!(std::fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
    let replacement_session = replacement.open_turn_session(&ctx, root).await.unwrap();
    assert_ne!(session.id, replacement_session.id);
    assert_ne!(session.created_at, replacement_session.created_at);
    assert!(ctx.session_manager.get_messages(&replacement_session.id).await.unwrap().is_empty());
}

#[cfg(test)]
#[tokio::test]
async fn rm246_legacy_and_reassigned_channel_history_use_distinct_generations() {
    let (home, ctx, _runtime, _calls) =
        super::entry_gate_test_helpers::owned_channel(duduclaw_core::types::RuntimeType::Codex)
            .await;
    let db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
    let first = db
        .create_user(
            "first@example.test",
            "Synthetic",
            "Synthetic-234567",
            duduclaw_auth::UserRole::Employee,
        )
        .unwrap();
    let second = db
        .create_user(
            "second@example.test",
            "Synthetic",
            "Synthetic-234567",
            duduclaw_auth::UserRole::Employee,
        )
        .unwrap();
    for user in [&first, &second] {
        db.bind_agent(&user.id, "worker", duduclaw_auth::AccessLevel::Operator)
            .unwrap();
    }
    db.bind_channel_identity(&first.id, "whatsapp", "42", true)
        .unwrap();
    let sid = "whatsapp:42";
    let raw = ctx
        .session_manager
        .get_or_create(sid, "worker")
        .await
        .unwrap();
    ctx.session_manager
        .append_message(sid, "user", "old synthetic history", 3)
        .await
        .unwrap();
    let (plan, digest) = crate::channel_routes::fixture_plan(
        home.path(),
        "first-owner",
        &[("whatsapp", "phone-a", sid, "42", &first.id, "worker")],
    );
    crate::channel_routes::apply(home.path(), &plan, &digest).unwrap();
    let first_route = crate::channel_routes::admit(&ctx, "whatsapp", "phone-a", sid, "42")
        .await
        .unwrap();
    assert!(ctx.session_manager.turn_generation(&first_route.session_id()).await.unwrap().is_none());
    assert!(first_route.matches_turn(sid, "42"));
    for account in ["", " invalid", "phone-b"] {
        let refused = crate::channel_routes::guarded(&ctx, Some(&first_route), account, async {
            panic!("account mismatch polled the reply");
        }).await;
        assert!(refused.text.is_empty());
        assert!(!refused.still_valid().await);
    }
    let refused_attachment = crate::channel_reply::attachment_gate::check_with_route(
        &ctx, sid, sid, "43", "synthetic attachment", Some("worker"), None, Some(&first_route),
    ).await;
    assert!(!matches!(refused_attachment, crate::channel_reply::attachment_gate::AttachmentEntry::Proceed));
    assert_eq!(ctx.session_manager.turn_generation(sid).await.unwrap().as_deref(), Some(raw.created_at.as_str()));
    assert_eq!(ctx.session_manager.get_messages(sid).await.unwrap().len(), 1);

    assert!(!first_route.matches_turn(sid, "43"));
    assert!(!first_route.matches_turn("whatsapp:43", "42"));
    assert!(
        crate::channel_routes::admit(&ctx, "whatsapp", "", sid, "42")
            .await
            .is_none()
    );
    let current = first_route.open_turn_session(&ctx, sid).await.unwrap();
    assert_ne!(current.id, raw.id);
    assert_ne!(current.created_at, raw.created_at);
    assert_eq!(
        first_route
            .open_turn_session(&ctx, sid)
            .await
            .unwrap()
            .created_at,
        current.created_at
    );
    assert!(
        ctx.session_manager
            .get_messages(&current.id)
            .await
            .unwrap()
            .is_empty()
    );
    ctx.session_manager
        .append_message(&current.id, "user", "owner A synthetic history", 3)
        .await
        .unwrap();

    db.unbind_channel_identity("whatsapp", "42").unwrap();
    db.bind_channel_identity(&second.id, "whatsapp", "42", true)
        .unwrap();
    let (plan, digest) = crate::channel_routes::fixture_plan(
        home.path(),
        "second-owner",
        &[("whatsapp", "phone-b", sid, "42", &second.id, "worker")],
    );
    crate::channel_routes::apply(home.path(), &plan, &digest).unwrap();
    let next = crate::channel_routes::admit(&ctx, "whatsapp", "phone-b", sid, "42")
        .await
        .unwrap();
    assert!(
        !first_route
            .session_current(&ctx, sid, &current.created_at)
            .await
    );
    assert!(first_route.open_turn_session(&ctx, sid).await.is_none());
    let replacement = next.open_turn_session(&ctx, sid).await.unwrap();
    assert_ne!(replacement.id, current.id);
    assert_ne!(replacement.id, raw.id);
    assert_ne!(replacement.created_at, current.created_at);
    assert_ne!(replacement.created_at, raw.created_at);
    assert!(
        ctx.session_manager
            .get_messages(&replacement.id)
            .await
            .unwrap()
            .is_empty()
    );

    for (session, expected) in [
        (&raw, "old synthetic history"),
        (&current, "owner A synthetic history"),
    ] {
        let history = ctx.session_manager.get_messages(&session.id).await.unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].content, expected);
        assert_eq!(ctx.session_manager.turn_generation(&session.id).await.unwrap().as_deref(), Some(session.created_at.as_str()));
    }
}

#[cfg(test)]
#[tokio::test]
async fn rm246_document_delivery_requires_an_answerer_and_an_explicit_declaration() {
    use std::io::Write;

    let (home, ctx, _runtime, _calls) =
        super::entry_gate_test_helpers::owned_channel(duduclaw_core::types::RuntimeType::Codex)
            .await;
    let document = home.path().join("agents/main/synthetic-report.docx");
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("fixture.txt", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"synthetic report").unwrap();
    std::fs::write(&document, zip.finish().unwrap().into_inner()).unwrap();
    let provider = crate::test_channel_provider::TestChannelProvider::start().await;
    let sender = crate::channel_sender::TelegramSender {
        home_dir: home.path().into(),
        bot_token: provider.token.clone(),
        chat_id: "42".into(),
        thread: None,
        http: reqwest::Client::new(),
    };

    let text = "The report.docx is ready.".to_owned();
    let turn = GuardedReply::new(text.clone(), None, Vec::new(), None)
        .await
        .with_answered_by(Some(crate::trigger_route::AnsweredBy {
            id: "main".into(),
            display_name: "Fixture".into(),
            via_trigger: false,
            session_id: "telegram:42".into(),
        }));
    assert_eq!(
        deliver_documents_for_reply_guarded(&ctx, Some("main"), text.clone(), &sender, Some(&turn))
            .await,
        text
    );
    let declaration = format!("📎DELIVER:{}", document.display());
    let unanswered = GuardedReply::new(declaration.clone(), None, Vec::new(), None).await;
    let notice = deliver_documents_for_reply_guarded(
        &ctx,
        Some("main"),
        declaration,
        &sender,
        Some(&unanswered),
    )
    .await;
    assert!(notice.contains("已停止送檔"));
    assert!(!notice.contains("synthetic-report"));
    assert!(provider.requests().is_empty());
    assert!(!home.path().join("agents/main/attachments").exists());
}

/// Return the name of the agent that binds `global_token`, if any.
///
/// Shared by every token-exclusive channel (Telegram / Slack / Discord) to
/// decide whether the generic global poller must defer to an agent-bound one.
/// When a token is configured both globally and on a specific agent, the global
/// generic poller is skipped: running both fights over the exclusive long-poll /
/// gateway session (409 Conflict) and the global path routes via `default_agent`
/// rather than the bound agent, which surfaces as "identity mixing".
pub(crate) fn find_global_token_owner<'a, I>(global_token: &str, agent_tokens: I) -> Option<&'a str>
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    agent_tokens
        .into_iter()
        .find(|(_, token)| *token == global_token)
        .map(|(name, _)| name)
}

/// Validate at startup that `default_agent` (if set) names a real, loaded agent.
///
/// A dangling `default_agent` — left over from a renamed or removed agent — does
/// not error; at routing time it silently falls back to an arbitrary main agent,
/// which surfaces as "identity mixing" (the wrong agent answers a channel). This
/// is loud at boot so operators can fix `config.toml` before users notice.
///
/// Returns `true` when the configuration is sound (default_agent unset, or set
/// and resolvable), `false` when it points at a missing agent.
pub async fn validate_default_agent(
    home_dir: &Path,
    registry: &Arc<RwLock<AgentRegistry>>,
) -> bool {
    let Some(name) = get_default_agent(home_dir).await else {
        return true; // unset → main_agent() fallback is intentional
    };
    let reg = registry.read().await;
    if reg.get(&name).is_some() {
        info!("default_agent '{name}' resolved successfully");
        return true;
    }
    let available: Vec<&str> = reg
        .list()
        .iter()
        .map(|a| a.config.agent.name.as_str())
        .collect();
    warn!(
        "default_agent '{name}' in config.toml does not match any loaded agent \
         (available: {available:?}) — channel messages without an explicit \
         binding will fall back to the main agent and may be answered by the \
         wrong agent. Fix [general] default_agent or remove it."
    );
    false
}

/// Estimate the token count for a piece of text.
///
/// Uses a CJK-aware heuristic:
/// - CJK characters (U+3000–U+9FFF and supplementary ranges): ~1.5 chars/token
/// - ASCII words: ~4 chars/token
/// - Mixed: weighted average
///
/// This is significantly more accurate than the naive `len / 4` for Chinese,
/// Japanese, and Korean text, which is the primary language of this application.
pub(super) fn estimate_tokens(text: &str) -> u32 {
    let mut cjk_chars: u32 = 0;
    let mut other_chars: u32 = 0;

    for ch in text.chars() {
        let cp = ch as u32;
        if (0x3000..=0x9FFF).contains(&cp)
            || (0xF900..=0xFAFF).contains(&cp)
            || (0x20000..=0x2A6DF).contains(&cp)
            || (0x2A700..=0x2CEAF).contains(&cp)
        {
            cjk_chars += 1;
        } else {
            other_chars += 1;
        }
    }

    // CJK: ~1.5 chars per token; other: ~4 chars per token
    let cjk_tokens = (cjk_chars as f32 / 1.5).ceil() as u32;
    let other_tokens = (other_chars as f32 / 4.0).ceil() as u32;
    cjk_tokens + other_tokens + 1 // +1 minimum
}

/// Parse session_id "telegram:12345" or "telegram:12345:thread" into (channel, chat_id).
/// Human-facing channel label for activity summaries ("telegram" → "Telegram").
pub(super) fn channel_display_name(channel: &str) -> &'static str {
    match channel {
        "telegram" => "Telegram",
        "line" => "LINE",
        "discord" => "Discord",
        "slack" => "Slack",
        "whatsapp" => "WhatsApp",
        "feishu" => "飛書",
        "googlechat" => "Google Chat",
        "teams" => "Teams",
        "webchat" => "WebChat",
        _ => "頻道",
    }
}

pub(super) fn parse_session_id_parts(session_id: &str) -> (&str, &str) {
    // An employee bucket (`#agent:`) is not part of the chat id (B11).
    let session_id = duduclaw_core::session_conversation(session_id);
    let parts: Vec<&str> = session_id.splitn(3, ':').collect();
    match parts.len() {
        0 | 1 => ("", session_id),
        _ => (parts[0], parts[1]),
    }
}

/// The Anthropic API key the direct-API reply fallback uses:
/// `ANTHROPIC_API_KEY` when set and non-empty, else `config.toml [api]
/// anthropic_api_key(_enc)` (resolved through the same secret reader as every
/// other config credential). `None` when neither yields a value.
pub(super) async fn get_api_key(home_dir: &Path) -> Option<String> {
    // Runtime failover may continue after pool exhaustion, but this legacy
    // host/global-key lane must independently honor the credential policy.
    let rotator = crate::claude_runner::get_rotator_cached(home_dir).await.ok()?;
    if !rotator.allows_host_credentials() { return None; }
    api_key_with_env(std::env::var("ANTHROPIC_API_KEY").ok(), home_dir).await
}

/// [`get_api_key`] with the environment value passed in, so tests never
/// depend on (or read) the process environment.
pub(super) async fn api_key_with_env(env: Option<String>, home_dir: &Path) -> Option<String> {
    if let Some(key) = env.filter(|k| !k.is_empty()) {
        return Some(key);
    }
    crate::config_crypto::read_encrypted_config_field(home_dir, "api", "anthropic_api_key").await
}

// ─────────────────────────────────────────────────────────────────────
// RFC-21 §1 step 4 — sender block construction
// ─────────────────────────────────────────────────────────────────────


#[cfg(test)]
#[tokio::test]
async fn rm263_telegram_sweep_requires_opt_in_answerer_and_live_guard() {
    use std::io::Write;
    let (home, ctx, _runtime, _calls) =
        super::entry_gate_test_helpers::owned_channel(duduclaw_core::types::RuntimeType::Codex).await;
    let agent = home.path().join("agents/main");
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("xl/workbook.xml", zip::write::SimpleFileOptions::default()).unwrap();
    zip.write_all(b"<workbook/>").unwrap();
    std::fs::write(agent.join("report.xlsx"), zip.finish().unwrap().into_inner()).unwrap();

    let provider = crate::test_channel_provider::TestChannelProvider::start().await;
    let sender = crate::channel_sender::TelegramSender {
        home_dir: home.path().into(),
        bot_token: provider.token.clone(),
        chat_id: "42".into(),
        thread: None,
        http: reqwest::Client::new(),
    };
    let reply = "Synthetic \u{5831}\u{8868} is ready.";
    let answerer = crate::trigger_route::AnsweredBy {
        id: "main".into(),
        display_name: "Fixture".into(),
        via_trigger: false,
        session_id: "telegram:42".into(),
    };
    let turn = GuardedReply::new(reply.into(), None, Vec::new(), None)
        .await.with_answered_by(Some(answerer.clone()));
    assert_eq!(deliver_documents_for_reply_guarded(&ctx, None, reply.into(), &sender, Some(&turn)).await, reply);
    assert!(provider.requests().is_empty());
    assert!(!agent.join("attachments").exists());

    std::fs::write(home.path().join("config.toml"), "[office.undeclared_file_sweep]\ntelegram = true\n").unwrap();
    let unanswered = GuardedReply::new(reply.into(), None, Vec::new(), None).await;
    assert_eq!(deliver_documents_for_reply_guarded(&ctx, Some("main"), reply.into(), &sender, Some(&unanswered)).await, reply);
    assert_eq!(deliver_documents_for_reply(&ctx, Some("main"), reply.into(), &sender).await, reply);
    let revoked = GuardedReply::new(reply.into(), None, Vec::new(), None)
        .await.with_answered_by(Some(answerer));
    revoked.refuse_delivery();
    assert_eq!(deliver_documents_for_reply_guarded(&ctx, None, reply.into(), &sender, Some(&revoked)).await, CCR_DELIVERY_REFUSED_TEXT);
    assert!(provider.requests().is_empty());
    assert!(!agent.join("attachments").exists());

    assert_eq!(deliver_documents_for_reply_guarded(&ctx, None, reply.into(), &sender, Some(&turn)).await, reply);
    assert_eq!(provider.requests().len(), 1);
    assert_eq!(std::fs::read_dir(agent.join("attachments")).unwrap().count(), 1);
}
