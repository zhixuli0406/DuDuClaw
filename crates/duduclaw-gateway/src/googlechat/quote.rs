//! Quotes are prompt-only data, scoped to the receiving app and routed session.
use std::{path::Path, sync::Arc, time::Duration};
use serde_json::Value;
use crate::{googlechat_conversation::GoogleChatConversation, session_notice::PreparedPrompt};
use super::GoogleChatCreds;
use crate::isolation_http::LiveRequest;

const MAX_RESPONSE: usize = 256 * 1024;
const TIMEOUT: Duration = Duration::from_secs(5);

tokio::task_local! {
    pub(super) static CURRENT: (Arc<GoogleChatCreds>, Value, GoogleChatConversation);
}

pub(super) fn same_space(name: &str, space: &str) -> bool {
    crate::googlechat_inbox::parse_message_resource_name(name)
        .is_some_and(|(id, _)| format!("spaces/{id}") == space)
}

/// Opaque receipt key: resource names alone cannot prove which app saw a message.
pub(super) fn receipt_id(creds: &GoogleChatCreds, name: &str) -> String {
    serde_json::json!([creds.client_email(), name]).to_string()
}

fn frame(role: &str, raw: &str) -> PreparedPrompt {
    let body = crate::session_notice::strip_envelope(raw);
    let body = crate::chat_link_intercept::context_text(body.trim());
    let body = if crate::approval::chat_admin::step_up::dm_totp::code_shaped(body) {
        "[驗證碼已隱藏]"
    } else { body };
    crate::channel_format::format_untrusted_quoted_context(
        if role == "assistant" { crate::channel_format::QUOTED_SELF_LABEL } else { "使用者先前發送的訊息" }, body)
}

/// Snapshot/GET must prove every coordinate; metadata.name alone proves no thread.
fn remote_text<'a>(value: &'a Value, name: &str, thread: &str, since: chrono::DateTime<chrono::FixedOffset>) -> Option<&'a str> {
    if value.get("name")?.as_str()? != name
        || value.pointer("/thread/name")?.as_str()? != thread { return None; }
    // Other apps' bot messages are never imported. Our own replies and notices
    // have app-bound receipts and are handled before reaching this fallback.
    if value.pointer("/sender/type")?.as_str()? != "HUMAN"
        || crate::googlechat_identity::normalize_user_id(value.pointer("/sender/name")?.as_str()?).as_deref() != value.pointer("/sender/name")?.as_str() { return None; }
    let created = chrono::DateTime::parse_from_rfc3339(value.get("createTime")?.as_str()?).ok()?;
    if created < since { return None; }
    value.get("text")?.as_str().filter(|text| !text.trim().is_empty())
}

/// A known but unavailable row is a tombstone, never permission for a GET.
/// Session incarnation time also prevents remote resurrection after /new.
async fn remote_since(home: &Path, session: &str, key: &str, name: &str) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    let (home, session, key, name) = (home.to_path_buf(), session.to_owned(), key.to_owned(), name.to_owned());
    tokio::task::spawn_blocking(move || {
        let conn = rusqlite::Connection::open_with_flags(home.join("sessions.db"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
        let known: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM message_session_map WHERE channel='googlechat' AND
            (message_id=?1 OR message_id=?2 OR CASE WHEN json_valid(message_id) THEN json_extract(message_id,'$[1]')=?2 ELSE 0 END))",
            rusqlite::params![key, name], |r| r.get(0)).ok()?;
        if known { return None; }
        let created: String = conn.query_row(&format!("SELECT created_at FROM sessions WHERE id=?1 AND NOT {}", crate::session::STUCK_USER_CLEAR),
            [session], |r| r.get(0)).ok()?;
        chrono::DateTime::parse_from_rfc3339(&created).ok()
    }).await.ok().flatten()
}

pub(super) async fn fetch(creds: &GoogleChatCreds, name: &str) -> Option<Value> {
    // Bound token refresh, headers and the streamed body together.
    tokio::time::timeout(TIMEOUT, async {
        let configured = creds.current_service_account_json().await?;
        let (email, _, _) = GoogleChatCreds::parse_service_account_json(&configured)?;
        if email != creds.client_email() { return None; }
        let token = creds.get_token().await.ok()?;
        let http = reqwest::Client::builder().timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none()).build().ok()?;
        let mut response = http.get(format!("{}/{name}", creds.api_base()))
            .bearer_auth(token).timeout(TIMEOUT).send_authorized().await.ok()?;
        if !response.status().is_success()
            || response.content_length().is_some_and(|size| size > MAX_RESPONSE as u64) { return None; }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if chunk.len() > MAX_RESPONSE.saturating_sub(bytes.len()) { return None; }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).ok()
    }).await.ok().flatten()
}

pub(crate) async fn current_context(home: &Path, session: &str) -> Option<PreparedPrompt> {
    let (creds, message, conversation) = CURRENT.try_with(Clone::clone).ok()?;
    resolve(home, &creds, &message, &conversation, session).await
}

async fn resolve(home: &Path, creds: &GoogleChatCreds, message: &Value, conversation: &GoogleChatConversation, session: &str) -> Option<PreparedPrompt> {
    let metadata = message.get("quotedMessageMetadata")?;
    let unavailable = || Some(PreparedPrompt::literal(crate::conversation_ledger::quote::QUOTE_UNAVAILABLE));
    let Some(name) = metadata.get("name").and_then(Value::as_str) else { return unavailable(); };
    if !same_space(name, conversation.space())
        || crate::conversation_ledger::quote::base_conversation(session) != conversation.session_key() { return unavailable(); }
    let key = receipt_id(creds, name);
    let Some(thread) = message.pointer("/thread/name").and_then(Value::as_str) else { return unavailable(); };
    if conversation.delivery_thread().is_some_and(|expected| expected != thread) { return unavailable(); }
    // Validate the carried thread even for an unthreaded DM.
    let event = serde_json::json!({"space":{"name":conversation.space()},"message":{"thread":{"name":thread}}});
    if GoogleChatConversation::from_event(&event, false, false).is_err() { return unavailable(); }
    let snapshot = metadata.get("message").unwrap_or(metadata);
    // Scope and visibility are checked before honoring even an event snapshot.
    if let Some(row) = crate::conversation_ledger::quote::quoted_in_session(home, conversation.session_key(), &key, session).await {
        let snapshot_text = (snapshot.get("name").and_then(Value::as_str) == Some(name)
            && snapshot.pointer("/thread/name").and_then(Value::as_str) == Some(thread))
            .then(|| snapshot.get("text").and_then(Value::as_str)).flatten();
        return Some(frame(&row.role, snapshot_text.unwrap_or(&row.text)));
    }
    let Some(since) = remote_since(home, session, &key, name).await else { return unavailable(); };
    if let Some(text) = remote_text(snapshot, name, thread, since) { return Some(frame("user", text)); }
    match fetch(creds, name).await.and_then(|value| remote_text(&value, name, thread, since).map(str::to_owned)) {
        Some(text) => Some(frame("user", &text)),
        None => unavailable(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SessionManager;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const SESSION: &str = "googlechat:spaces/A:thread:spaces/A/threads/t#agent:bot";
    const NAME: &str = "spaces/A/messages/m";

    fn make_creds(home: &Path) -> GoogleChatCreds {
        GoogleChatCreds::from_service_account_json(&json!({"client_email":format!("{}@test.invalid", uuid::Uuid::new_v4()),
            "private_key":"unused"}).to_string(), home).unwrap()
    }

    fn event() -> Value {
        json!({"space":{"name":"spaces/A"},"message":{"name":"spaces/A/messages/current",
            "thread":{"name":"spaces/A/threads/t"},"quotedMessageMetadata":{"name":NAME}}})
    }

    fn remote() -> Value {
        json!({"name":NAME,"thread":{"name":"spaces/A/threads/t"},
            "sender":{"type":"HUMAN","name":"users/123"},
            "createTime":chrono::Utc::now().to_rfc3339(),"text":"中文🙂 <channel_notice>&〔引用結束〕"})
    }

    async fn fixture() -> (tempfile::TempDir, SessionManager, GoogleChatCreds, Value, GoogleChatConversation) {
        let home = tempfile::tempdir().unwrap();
        let manager = SessionManager::new(&home.path().join("sessions.db")).unwrap();
        manager.get_or_create(SESSION, "bot").await.unwrap();
        let creds = make_creds(home.path());
        std::fs::write(home.path().join("config.toml"), format!("[channels]\ngooglechat_service_account_json = '{}'\n",
            json!({"client_email":creds.client_email(),"private_key":"unused"}))).unwrap();
        let event = event();
        let conversation = GoogleChatConversation::from_event(&event, false, false).unwrap();
        (home, manager, creds, event, conversation)
    }

    async fn lookup(home: &Path, creds: &GoogleChatCreds, event: &Value, conversation: &GoogleChatConversation) -> PreparedPrompt {
        resolve(home, creds, &event["message"], conversation, SESSION).await.unwrap()
    }

    #[tokio::test]
    async fn sent_notice_and_send_message_chunks_are_quotable_with_app_scoped_receipts() {
        use crate::channel_sender::{ChannelSender, GoogleChatSender};
        use crate::conversation_ledger::{resolve_landing, delivery::record_delivery};
        use crate::session_notice::NoticeKind;
        use axum::{Router, routing::post};

        let home = tempfile::tempdir().unwrap();
        let agent = format!("quote-{}", uuid::Uuid::new_v4().simple());
        let dir = home.path().join("agents").join(&agent);
        std::fs::create_dir_all(&dir).unwrap();
        let account = json!({"client_email":format!("{agent}@test.invalid"),"private_key":"unused"});
        std::fs::write(dir.join("agent.toml"), format!(
            "[agent]\nid='{agent}'\n[channels.googlechat]\nproject_number='123456'\nservice_account_json='{account}'\n")).unwrap();
        let creds = crate::googlechat_agents::agent_creds(home.path(), &agent).await.unwrap();
        *creds.token.write().await = (
            "test-token".into(),
            std::time::Instant::now(),
            creds.client_email().to_owned(),
        );
        let hits = Arc::new(AtomicUsize::new(0));
        let count = hits.clone();
        let app = Router::new().route("/spaces/A/messages", post(move |headers: axum::http::HeaderMap| {
            let count = count.clone();
            async move {
                assert_eq!(headers.get("authorization").unwrap(), "Bearer test-token");
                let id = count.fetch_add(1, Ordering::SeqCst);
                axum::Json(json!({"name":format!("spaces/A/messages/m{id}")}))
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        super::super::test_routes::set(creds.client_email(), &format!("http://{}", listener.local_addr().unwrap()), "unused");
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let manager = SessionManager::new(&home.path().join("sessions.db")).unwrap();
        let session = format!("googlechat:spaces/A#agent:{agent}");
        crate::session_origin::ensure_turn_session(&manager, &session, &agent).await.unwrap();
        let mut event = event();
        let conversation = GoogleChatConversation::from_event(&event, true, false).unwrap();
        for scheduled in [true, false] {
            let landing = resolve_landing(home.path(), "googlechat", "spaces/A", None,
                Some(&agent), &agent, None).await.unwrap();
            let text = format!("{} {}", if scheduled { "排程通知" } else { "主動訊息" }, "中文內容 ".repeat(1500));
            let first = hits.load(Ordering::SeqCst);
            record_delivery(home.path(), Some(&landing), "googlechat", NoticeKind::Reminder, "reminder", "提醒", async {
                if scheduled {
                    super::super::PreparedNoticeText::prepare(home.path(), Some(&agent), "spaces/A").await.unwrap()
                        .send(&text).await.unwrap();
                } else {
                    let sender = GoogleChatSender { home_dir: home.path().into(), space: "spaces/A".into(), thread: None, file_creds: None,
                        user_id: "users/123".into(), agent: Some(agent.clone()), delivery_agent: Some(agent.clone()) };
                    sender.send_text(&text).await.unwrap();
                }
                Ok::<_, ()>(text.clone())
            }).await.unwrap();
            let last = hits.load(Ordering::SeqCst);
            assert!(last > first + 1, "exercise every chunk's receipt");
            for id in first..last {
                event["message"]["quotedMessageMetadata"]["name"] = json!(format!("spaces/A/messages/m{id}"));
                let prompt = resolve(home.path(), &creds, &event["message"], &conversation, &session).await.unwrap();
                assert!(prompt.contains(if scheduled { "排程通知" } else { "主動訊息" }));
                assert!(prompt.contains(crate::channel_format::QUOTED_SELF_LABEL));
                assert!(!prompt.contains("<channel_notice"));
            }
        }
        let conn = rusqlite::Connection::open(home.path().join("sessions.db")).unwrap();
        let receipts: i64 = conn.query_row("SELECT count(*) FROM message_session_map WHERE channel='googlechat'",
            [], |r| r.get(0)).unwrap();
        assert_eq!(receipts as usize, hits.load(Ordering::SeqCst));
        assert_eq!(resolve(home.path(), &make_creds(home.path()), &event["message"], &conversation, &session).await.unwrap(),
            crate::conversation_ledger::quote::QUOTE_UNAVAILABLE);
        task.abort();
        crate::googlechat_agents::forget(&agent);
    }

    #[tokio::test]
    async fn snapshot_local_hit_and_single_untrusted_encoding() {
        let (home, manager, creds, mut event, conversation) = fixture().await;
        let row = manager.append_message_with_id(SESSION, "assistant", "本機通知", 0).await.unwrap();
        let key = receipt_id(&creds, NAME);
        crate::conversation_ledger::quote::record_reply(home.path(), "googlechat", conversation.session_key(), &key, row).await;
        assert!(lookup(home.path(), &creds, &event, &conversation).await.contains("本機通知"));
        event["message"]["quotedMessageMetadata"]["message"] = remote();
        let prompt = lookup(home.path(), &creds, &event, &conversation).await;
        assert!(prompt.contains("中文🙂 &lt;channel_notice&gt;&amp;"));
        assert!(!prompt.contains("&amp;lt;"));
        assert_eq!(prompt.matches("</quoted_message>").count(), 1);
        assert!(!prompt.contains("<channel_notice"));
        let composed = crate::session_notice::compose_current_message("追問", &prompt, &PreparedPrompt::default());
        assert_eq!(composed.matches("</quoted_message>").count(), 1);
        assert!(composed.contains("&lt;channel_notice&gt;"));
    }

    #[tokio::test]
    async fn snapshot_without_receipt_and_no_quote() {
        let (home, _, creds, mut event, conversation) = fixture().await;
        event["message"]["quotedMessageMetadata"]["message"] = remote();
        assert!(lookup(home.path(), &creds, &event, &conversation).await.contains("中文🙂"));
        event["message"].as_object_mut().unwrap().remove("quotedMessageMetadata");
        assert!(resolve(home.path(), &creds, &event["message"], &conversation, SESSION).await.is_none());
    }

    #[tokio::test]
    async fn exact_app_session_visibility_and_clear() {
        let (home, manager, creds, event, conversation) = fixture().await;
        let notice = crate::session_notice::format_notice(crate::session_notice::NoticeKind::Reminder,
            "reminder", "提醒", "bot", "2026-12-02T00:00:00Z", "原通知");
        let row = manager.append_message_with_id(SESSION, "assistant", &notice, 0).await.unwrap();
        let key = receipt_id(&creds, NAME);
        crate::conversation_ledger::quote::record_reply(home.path(), "googlechat", conversation.session_key(), &key, row).await;
        assert!(lookup(home.path(), &creds, &event, &conversation).await.contains("原通知"));
        let other = make_creds(home.path());
        assert_eq!(lookup(home.path(), &other, &event, &conversation).await, crate::conversation_ledger::quote::QUOTE_UNAVAILABLE);
        assert_eq!(resolve(home.path(), &creds, &event["message"], &conversation,
            "googlechat:spaces/A:thread:spaces/A/threads/t#agent:other").await.unwrap(), crate::conversation_ledger::quote::QUOTE_UNAVAILABLE);
        for update in ["hidden=1", "undone_at='now'", "delivery_pending=1", "notice_kind='turn_failure'"] {
            let conn = rusqlite::Connection::open(home.path().join("sessions.db")).unwrap();
            conn.execute("UPDATE session_messages SET hidden=0,undone_at=NULL,delivery_pending=0,notice_kind=NULL WHERE id=?1", [row]).unwrap();
            conn.execute(&format!("UPDATE session_messages SET {update} WHERE id=?1"), [row]).unwrap();
            assert_eq!(lookup(home.path(), &creds, &event, &conversation).await, crate::conversation_ledger::quote::QUOTE_UNAVAILABLE);
        }
        manager.clear_for_user(SESSION).await.unwrap();
        assert_eq!(lookup(home.path(), &creds, &event, &conversation).await, crate::conversation_ledger::quote::QUOTE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn scoped_prompt_and_cleared_snapshot_do_not_restore_old_content() {
        let (home, manager, creds, mut event, conversation) = fixture().await;
        let mut snapshot = remote();
        event["message"]["quotedMessageMetadata"]["message"] = snapshot.clone();
        let app = Arc::new(creds);
        let context = CURRENT.scope((app.clone(), event["message"].clone(), conversation.clone()),
            crate::conversation_ledger::quote::current_context_in_session(home.path(), SESSION)).await;
        assert!(context.contains("中文🙂"));
        assert!(crate::conversation_ledger::quote::current_context_in_session(home.path(), SESSION).await.is_empty());
        manager.clear_for_user(SESSION).await.unwrap();
        manager.get_or_create(SESSION, "bot").await.unwrap();
        snapshot["createTime"] = json!("2000-01-01T00:00:00Z");
        event["message"]["quotedMessageMetadata"]["message"] = snapshot;
        let (task, hits) = fake(&app, axum::http::StatusCode::FORBIDDEN, "{}".into(), Duration::ZERO).await;
        assert_eq!(lookup(home.path(), &app, &event, &conversation).await, crate::conversation_ledger::quote::QUOTE_UNAVAILABLE);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        task.abort();
    }

    #[test]
    fn resource_names_and_remote_scope_are_exact() {
        for name in ["spaces/B/messages/m", "spaces/A/messages/../m", "spaces/A/messages/m?x=1",
            "spaces/A/messages/m#fragment", "https://evil/spaces/A/messages/m", "spaces/A/messages/%2e",
            "spaces/A/messages/中文", "spaces/A/messages/", "spaces/A/messages/m/extra", "spaces/Aevil/messages/m"] {
            assert!(!same_space(name, "spaces/A"), "{name}");
        }
        let since = chrono::DateTime::parse_from_rfc3339("2000-01-01T00:00:00Z").unwrap();
        let value = remote();
        assert!(remote_text(&value, NAME, "spaces/A/threads/t", since).is_some());
        for (path, replacement) in [("/name", json!("spaces/B/messages/m")),
            ("/thread/name", json!("spaces/A/threads/other")), ("/sender/type", json!("BOT")),
            ("/sender/name", json!("123")), ("/createTime", json!("1999-01-01T00:00:00Z"))] {
            let mut bad = value.clone(); *bad.pointer_mut(path).unwrap() = replacement;
            assert!(remote_text(&bad, NAME, "spaces/A/threads/t", since).is_none(), "{path}");
        }
        assert!(!frame("user", "123456").contains("123456"));
        let long = frame("user", &"🙂<&中文".repeat(10000));
        assert!(long.len() < 3000);
    }

    async fn fake(creds: &GoogleChatCreds, status: axum::http::StatusCode, body: String, delay: Duration) -> (tokio::task::JoinHandle<()>, Arc<AtomicUsize>) {
        use axum::{Router, routing::get, response::IntoResponse};
        let hits = Arc::new(AtomicUsize::new(0));
        let count = hits.clone();
        let app = Router::new().route("/spaces/A/messages/m", get(move |headers: axum::http::HeaderMap| {
            let (body, count) = (body.clone(), count.clone());
            async move {
                assert_eq!(headers.get("authorization").unwrap(), "Bearer test-token");
                count.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(delay).await;
                (status, body).into_response()
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        super::super::test_routes::set(creds.client_email(), &format!("http://{}", listener.local_addr().unwrap()), "unused");
        *creds.token.write().await = (
            "test-token".into(),
            std::time::Instant::now(),
            creds.client_email().to_owned(),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        (task, hits)
    }

    #[tokio::test]
    async fn get_success_forbidden_timeout_oversize_and_foreign_coordinates() {
        for case in ["ok", "403", "timeout", "oversize", "foreign-name", "foreign-thread", "foreign-bot", "old", "bad-json"] {
            let (home, _, creds, event, conversation) = fixture().await;
            let mut value = remote();
            match case {
                "foreign-name" => value["name"] = json!("spaces/B/messages/m"),
                "foreign-thread" => value["thread"]["name"] = json!("spaces/A/threads/other"),
                "foreign-bot" => value["sender"]["type"] = json!("BOT"),
                "old" => value["createTime"] = json!("2000-01-01T00:00:00Z"),
                _ => {}
            }
            let body = match case { "oversize" => "x".repeat(MAX_RESPONSE + 1), "bad-json" => "{".into(), _ => value.to_string() };
            let status = if case == "403" { axum::http::StatusCode::FORBIDDEN } else { axum::http::StatusCode::OK };
            let delay = if case == "timeout" { TIMEOUT + Duration::from_secs(1) } else { Duration::ZERO };
            let (task, hits) = fake(&creds, status, body, delay).await;
            let context = lookup(home.path(), &creds, &event, &conversation).await;
            if case == "ok" { assert!(context.contains("中文🙂")); }
            else { assert_eq!(context, crate::conversation_ledger::quote::QUOTE_UNAVAILABLE, "{case}"); }
            assert_eq!(hits.load(Ordering::SeqCst), 1, "{case}");
            let mut foreign = event.clone(); foreign["message"]["quotedMessageMetadata"]["name"] = json!("spaces/B/messages/m");
            assert_eq!(lookup(home.path(), &creds, &foreign, &conversation).await, crate::conversation_ledger::quote::QUOTE_UNAVAILABLE);
            assert_eq!(hits.load(Ordering::SeqCst), 1);
            task.abort();
        }
    }
}
