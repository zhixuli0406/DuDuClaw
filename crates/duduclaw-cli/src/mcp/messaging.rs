use super::*;

pub(crate) async fn handle_send_message(
    params: &Value,
    home_dir: &Path,
    http: &reqwest::Client,
    agent_id: &str,
) -> Value {
    if !duduclaw_gateway::conversation_ledger::route::valid_message_arguments(params) {
        return super::egress_gate::pre_dispatch_error("Error: only non-empty channel, chat_id, and text are accepted");
    }
    let channel = params.get("channel").and_then(|v| v.as_str()).unwrap_or("");
    let chat_id = params.get("chat_id").and_then(|v| v.as_str()).unwrap_or("");
    let text = params.get("text").and_then(|v| v.as_str()).unwrap_or("");

    let request = duduclaw_gateway::conversation_ledger::route::Request {
        op: "send_message".into(), arguments: params.clone(),
        turn_id: crate::mcp_isolation_identity::var(duduclaw_core::ENV_TRUST_TURN_ID).ok(),
        approval_id: super::approval::take_message_approval(),
    };
    let result = complete_message_send(channel, send_via_gateway(home_dir, agent_id, &request).await, || async {
        Box::pin(consume_direct_message_approval(home_dir, agent_id, &request)).await?;
        let sender = duduclaw_gateway::claude_runner::reply_sender_for(channel, chat_id);
        duduclaw_gateway::reminder_scheduler::send_channel_message_as(
            home_dir, http, channel, chat_id, text, sender.as_deref(),
        ).await.map_err(|error| error.to_string())
    }).await;
    sink_result(result.map(|()| "Message sent successfully.".to_string()))
}

/// Online delivery consumes this grant in the gateway. A connection refusal
/// proves that it did not dispatch; the direct path must consume it instead.
async fn consume_direct_message_approval(
    home: &Path, agent: &str, request: &duduclaw_gateway::conversation_ledger::route::Request,
) -> std::result::Result<(), String> {
    use duduclaw_gateway::approval::{ApprovalBroker, ApprovalId, action_grant::{ActionGrant, verify_and_consume}};
    let Some(id) = &request.approval_id else { return Ok(()); };
    let refused = || {
        duduclaw_gateway::egress_client::builtin_not_dispatched();
        "訊息核准已失效或不符合這次發送，訊息尚未送出。".to_string()
    };
    let broker = ApprovalBroker::open(home).map_err(|_| refused())?;
    let grant = ActionGrant::build(agent, "send_message", &serde_json::json!({"arguments":request.arguments}));
    Box::pin(verify_and_consume(&broker, &ApprovalId::from(id.clone()), &grant)).await.map_err(|_| refused())
}

#[derive(Debug)]
enum GatewaySendError {
    Unavailable,
    Final(String),
}

impl From<String> for GatewaySendError {
    fn from(message: String) -> Self { Self::Final(message) }
}

impl From<&str> for GatewaySendError {
    fn from(message: &str) -> Self { Self::Final(message.into()) }
}

async fn complete_message_send<F, Fut>(channel: &str, gateway: std::result::Result<(), GatewaySendError>, direct_send: F) -> std::result::Result<(), String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = std::result::Result<(), String>>,
{
    match gateway {
        Ok(()) => Ok(()),
        Err(GatewaySendError::Final(error)) => Err(error),
        Err(GatewaySendError::Unavailable) if duduclaw_gateway::conversation_ledger::route::message_requires_gateway(channel) => {
            duduclaw_gateway::egress_client::builtin_not_dispatched();
            Err("此通道需要 gateway 驗證目前的路由權限。訊息尚未送出。".into())
        }
        Err(GatewaySendError::Unavailable) => {
            tracing::warn!("Gateway unavailable; sending directly without recording. This notice will not be recorded.");
            direct_send().await
        }
    }
}

async fn send_via_gateway(home: &Path, agent: &str, request: &duduclaw_gateway::conversation_ledger::route::Request) -> std::result::Result<(), GatewaySendError> {
    let local_error = || {
        duduclaw_gateway::egress_client::builtin_not_dispatched();
        GatewaySendError::Final("無法驗證發送訊息的員工身分或請求，訊息尚未送出。".to_string())
    };
    let key = crate::mcp_isolation_identity::var(duduclaw_core::ENV_MCP_API_KEY).map_err(|_| local_error())?;
    let token = crate::mcp_isolation_identity::var(duduclaw_core::ENV_AGENT_TOKEN).map_err(|_| local_error())?;
    post_message(home, agent, &key, &token, request).await
}

async fn post_message(home: &Path, agent: &str, key: &str, token: &str, request: &duduclaw_gateway::conversation_ledger::route::Request) -> std::result::Result<(), GatewaySendError> {
    use duduclaw_gateway::conversation_ledger::route::{ROUTE, RESPONSE_HEADER, MAX_BODY_BYTES};
    let local_error = || {
        duduclaw_gateway::egress_client::builtin_not_dispatched();
        GatewaySendError::Final("無法驗證發送訊息的員工身分或請求，訊息尚未送出。".to_string())
    };
    if key.is_empty() || token.is_empty() || !duduclaw_core::is_valid_agent_id(agent) { return Err(local_error()); }
    let bytes = serde_json::to_vec(request).map_err(|_| local_error())?;
    if bytes.len() > MAX_BODY_BYTES { return Err(local_error()); }
    let timestamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.as_secs()).unwrap_or(0);
    let nonce: [u8; 16] = rand::random();
    let (port, _) = duduclaw_core::gateway_port_for_home(home);
    let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(120)).build().map_err(|_| local_error())?;
    let mut post = client.post(format!("http://127.0.0.1:{port}{ROUTE}")).header("Content-Type", "application/json");
    for (name, value) in super::computer_use_client::signed_headers(&key, agent, &token, timestamp, &nonce, &bytes) {
        post = post.header(name, value);
    }
    // A connection failure only permits the legacy sender for non-routed channels.
    // Timeouts and lost replies may follow a real send and must never retry.
    let mut response = post.body(bytes).send().await.map_err(|error| {
        if error.is_connect() && !error.is_timeout() {
            GatewaySendError::Unavailable
        } else {
            GatewaySendError::Final("無法確認 gateway 是否已送出訊息；請先查看對話，避免重複發送。".into())
        }
    })?;
    if !response.status().is_success() { return Err("gateway 拒絕訊息發送請求。".into()); }
    let signature = response.headers().get(RESPONSE_HEADER).and_then(|v| v.to_str().ok())
        .ok_or("gateway 回應缺少簽章。")?.to_owned();
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "gateway 回應未完整收到。")? {
        if bytes.len() + chunk.len() > 8192 { return Err("gateway 回應過大。".into()); }
        bytes.extend_from_slice(&chunk);
    }
    interpret_message_response(key, agent, token, &hex::encode(nonce), &bytes, &signature).map_err(Into::into)
}

fn interpret_message_response(key: &str, agent: &str, token: &str, nonce: &str, bytes: &[u8], signature: &str) -> std::result::Result<(), String> {
    use duduclaw_gateway::conversation_ledger::route::RESPONSE_DOMAIN;
    if !duduclaw_core::verify_internal_request_signature(key.as_bytes(), agent, token,
        RESPONSE_DOMAIN, nonce, bytes, signature) { return Err("gateway 回應無法驗證。".into()); }
    let value: Value = serde_json::from_slice(bytes).map_err(|_| "gateway 回應格式錯誤。")?;
    if value["ok"] == true { return Ok(()); }
    if value["not_dispatched"] == true { duduclaw_gateway::egress_client::builtin_not_dispatched(); }
    Err("訊息未能確認送達；請確認員工權限、收件人核准與通道狀態。".into())
}

pub(crate) async fn handle_web_search(params: &Value, http: &reqwest::Client) -> Value {
    let query = params.get("query").and_then(|v| v.as_str()).unwrap_or("");
    if query.is_empty() {
        return super::egress_gate::pre_dispatch_error("Error: query is required");
    }

    let url = format!(
        "https://html.duckduckgo.com/html/?q={}",
        urlencoding::encode(query)
    );

    // Enforce 10s timeout so web_search doesn't block the MCP server (CLI-H5)
    let search_future = async {
        let mut resp = http
            .get(&url)
            .header("User-Agent", "DuDuClaw/0.6")
            .send()
            .await.map_err(|error| error.to_string())?;
        if duduclaw_parse_worker::client::required() {
            let limit = duduclaw_parse_worker::policy::MAX_FILE_BYTES as usize;
            if resp.content_length().is_some_and(|length| length > limit as u64) {
                return Err("搜尋網頁超過處理上限。".to_string());
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = resp.chunk().await.map_err(|error| error.to_string())? {
                if chunk.len() > limit.saturating_sub(bytes.len()) {
                    return Err("搜尋網頁超過處理上限。".to_string());
                }
                bytes.extend_from_slice(&chunk);
            }
            return String::from_utf8(bytes).map_err(|_| "搜尋網頁文字格式無法辨識。".to_string());
        }
        resp.text().await.map_err(|error| error.to_string())
    };

    let result = match tokio::time::timeout(std::time::Duration::from_secs(10), search_future).await
    {
        Ok(Ok(body)) if duduclaw_parse_worker::client::required() => {
            tokio::task::spawn_blocking(move || duduclaw_parse_worker::media_adapters::search_html(body.as_bytes()))
                .await.map_err(|_| "搜尋網頁無法在隔離環境中完成解析。".to_string())
                .and_then(|result| result.map_err(|_| "搜尋網頁無法在隔離環境中完成解析。".to_string()))
        },
        Ok(Ok(body)) => Ok(extract_search_results(&body)),
        Ok(Err(e)) => Err(format!("Error performing search: {e}")),
        Err(_) => Err("Error: web search timed out after 10 seconds".to_string()),
    };

    sink_result(result)
}

/// Extract text results from DuckDuckGo HTML response using `scraper` (CLI-M5).
pub(crate) fn extract_search_results(html: &str) -> String {
    use scraper::{Html, Selector};

    if duduclaw_parse_worker::client::required() {
        return duduclaw_parse_worker::media_adapters::search_html(html.as_bytes())
            .unwrap_or_else(|_| "搜尋網頁無法在隔離環境中完成解析。".into());
    }

    let document = Html::parse_document(html);
    let mut results = Vec::new();

    // Try selectors in priority order
    let selectors = [".result__snippet", ".result__a", ".links_main a"];

    for sel_str in selectors {
        if let Ok(selector) = Selector::parse(sel_str) {
            for element in document.select(&selector) {
                let text: String = element.text().collect::<Vec<_>>().join(" ");
                let clean = text.trim().to_string();
                if !clean.is_empty() && clean.len() > 10 {
                    results.push(clean);
                }
                if results.len() >= 5 {
                    break;
                }
            }
        }
        if !results.is_empty() {
            break;
        }
    }

    if results.is_empty() {
        "No results found.".to_string()
    } else {
        results
            .iter()
            .enumerate()
            .map(|(i, r)| format!("{}. {}", i + 1, r))
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

/// Send a photo or sticker via a channel.
pub(crate) async fn handle_send_media(
    params: &Value,
    home_dir: &Path,
    http: &reqwest::Client,
    media_type: &str,
) -> Value {
    let channel = params.get("channel").and_then(|v| v.as_str()).unwrap_or("");
    let chat_id = params.get("chat_id").and_then(|v| v.as_str()).unwrap_or("");
    let url_or_id = params
        .get("url_or_path")
        .or_else(|| params.get("url"))
        .or_else(|| params.get("sticker_id"))
        .or_else(|| params.get("file_id"))
        .and_then(|v| v.as_str())
        .unwrap_or("");

    if chat_id.is_empty() || url_or_id.is_empty() {
        return super::egress_gate::pre_dispatch_error(&format!("Error: chat_id and url/sticker_id are required for {media_type}"));
    }

    let config = read_config(home_dir).await;
    let config_ref = config.as_ref();
    let result = match channel {
        "telegram" => {
            let token = match config_ref {
                Some(c) => decrypt_channel_token(c, "telegram_bot_token", home_dir).await,
                None => String::new(),
            };
            if token.is_empty() {
                return super::egress_gate::pre_dispatch_error("Error: telegram_bot_token not configured");
            } else {
                let (method, key) = match media_type {
                    "photo" => ("sendPhoto", "photo"),
                    _ => ("sendSticker", "sticker"),
                };
                let api_url = format!("https://api.telegram.org/bot{token}/{method}");
                match http
                    .post(&api_url)
                    .json(&serde_json::json!({ "chat_id": chat_id, key: url_or_id }))
                    .send()
                    .await
                {
                    Ok(r) => Ok(format!("{media_type} sent. Status: {}", r.status())),
                    Err(e) => Err(format!("Error: {e}")),
                }
            }
        }
        "discord" => {
            let token = match config_ref {
                Some(c) => decrypt_channel_token(c, "discord_bot_token", home_dir).await,
                None => String::new(),
            };
            if token.is_empty() {
                return super::egress_gate::pre_dispatch_error("Error: discord_bot_token not configured");
            } else {
                let api_url = format!("https://discord.com/api/v10/channels/{chat_id}/messages");
                match http
                    .post(&api_url)
                    .header("Authorization", format!("Bot {token}"))
                    .json(&serde_json::json!({ "content": url_or_id }))
                    .send()
                    .await
                {
                    Ok(r) => Ok(format!("{media_type} sent. Status: {}", r.status())),
                    Err(e) => Err(format!("Error: {e}")),
                }
            }
        }
        "googlechat" => return super::egress_gate::pre_dispatch_error("Google Chat 目前無法直接傳送圖片或附件。請將內容直接放在回覆中，或告知使用者無法在此傳送；不要承諾圖片已送達。"),
        _ => return super::egress_gate::pre_dispatch_error(&format!("Channel '{channel}' does not support {media_type} yet")),
    };

    sink_result(result)
}

// Preserve typed transport success; error text must never attest completion.
fn sink_result(result: std::result::Result<String, String>) -> Value {
    let failed = result.is_err();
    let text = result.unwrap_or_else(|error| error);
    serde_json::json!({"content":[{"type":"text","text":text}], "isError":failed})
}

#[cfg(test)]
mod delivery_tests {
    #[tokio::test]
    async fn googlechat_photo_is_a_clear_tool_error() {
        let home = tempfile::tempdir().unwrap();
        let out = super::handle_send_media(
            &serde_json::json!({"channel":"googlechat", "chat_id":"spaces/A", "url":"https://example.com/image.png"}),
            home.path(), &reqwest::Client::new(), "photo",
        ).await;
        assert_eq!(out["isError"], true);
        let text = out["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("無法直接傳送圖片"));
        assert!(text.contains("不要承諾"));
    }

    #[test]
    fn googlechat_send_error_stays_an_error_at_mcp_boundary() {
        for status in [403, 404, 429, 503] {
            let error = duduclaw_gateway::googlechat::GoogleChatSendError::Http { status };
            let out = super::sink_result(Err(error.to_string()));
            assert_eq!(out["isError"], true);
            assert!(!out["content"][0]["text"].as_str().unwrap().contains("successfully"));
        }
    }
}

#[cfg(test)]
mod outbound_tests {
    use super::*;

    #[tokio::test]
    async fn caller_notice_metadata_is_rejected_before_gateway_or_direct_send() {
        let home = tempfile::tempdir().unwrap();
        for key in ["notice_kind", "trusted_notice", "session_id", "sending_agent", "delivered", "turn_id"] {
            let mut arguments = message_request().arguments;
            arguments[key] = serde_json::json!(true);
            let result = handle_send_message(&arguments, home.path(), &reqwest::Client::new(), "bot").await;
            assert_eq!(result["isError"], true, "{key}");
            assert!(result["content"][0]["text"].as_str().unwrap().contains("only non-empty"));
        }
        assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn routed_offline_send_preserves_approval_without_direct_send() {
        use duduclaw_gateway::approval::{ApprovalBroker, ApprovalStatus, action_grant::{ActionGrant, ACTION_GRANT_KEY}};
        let home = tempfile::tempdir().unwrap();
        let broker = ApprovalBroker::open(home.path()).unwrap();
        let mut request = message_request();
        let mut payload = serde_json::json!({"name":"send_message","arguments":request.arguments});
        let grant = ActionGrant::build("bot", "send_message", &payload);
        payload[ACTION_GRANT_KEY] = grant.to_json();
        let id = broker.request("bot", "mcp_call", "send", payload, 300).await.unwrap();
        broker.decide(&id, true, "dashboard:test").await.unwrap();
        request.approval_id = Some(id.as_str().into());
        let before = broker.get(&id).await.unwrap().unwrap();
        let sends = std::cell::Cell::new(0);
        for _ in 0..2 {
            let result = complete_message_send("telegram", Err(GatewaySendError::Unavailable), || async {
                consume_direct_message_approval(home.path(), "bot", &request).await?;
                sends.set(sends.get() + 1);
                Ok(())
            }).await;
            assert!(result.is_err());
        }
        assert_eq!(sends.get(), 0);
        let after = broker.get(&id).await.unwrap().unwrap();
        assert_eq!(after.status, ApprovalStatus::Approved);
        assert_eq!(after.payload, before.payload);
        assert_eq!(after.decided_by, before.decided_by);
        assert_eq!(after.created_at, before.created_at);
        assert_eq!(after.ttl_seconds, before.ttl_seconds);
        assert!(!home.path().join("sessions.db").exists());
    }

    #[test]
    fn gateway_success_requires_response_signature_for_this_employee_and_nonce() {
        use duduclaw_gateway::conversation_ledger::route::RESPONSE_DOMAIN;
        let bytes = br#"{"ok":true}"#;
        let signature = duduclaw_core::internal_request_signature(b"key", "bot", "token", RESPONSE_DOMAIN, "nonce", bytes);
        assert!(interpret_message_response("key", "bot", "token", "nonce", bytes, &signature).is_ok());
        assert!(interpret_message_response("key", "other", "token", "nonce", bytes, &signature).is_err());
        assert!(interpret_message_response("key", "bot", "token", "other", bytes, &signature).is_err());
        assert!(interpret_message_response("key", "bot", "token", "nonce", br#"{"ok":false}"#, &signature).is_err());
    }

    fn message_request() -> duduclaw_gateway::conversation_ledger::route::Request {
        duduclaw_gateway::conversation_ledger::route::Request {
            op: "send_message".into(), arguments: serde_json::json!({"channel":"telegram","chat_id":"42","text":"hi"}),
            turn_id: None, approval_id: None,
        }
    }

    #[tokio::test]
    async fn unreachable_gateway_only_allows_non_routed_fallback() {
        let home = tempfile::tempdir().unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        std::fs::write(home.path().join("config.toml"), format!("[gateway]\nport={port}\n")).unwrap();
        let gateway = post_message(home.path(), "bot", "key", "token", &message_request()).await;
        assert!(matches!(&gateway, Err(GatewaySendError::Unavailable)));
        let called = std::cell::Cell::new(false);
        let result = complete_message_send("telegram", gateway, || async {
            called.set(true);
            Ok(())
        }).await;
        assert!(result.is_err());
        assert!(!called.get());

        let result = complete_message_send("mail", Err(GatewaySendError::Unavailable), || async {
            called.set(true);
            Ok(())
        }).await;
        assert!(result.is_ok());
        assert!(called.get());
        // The fallback has no session store or ledger write path.
        let mut files: Vec<_> = std::fs::read_dir(home.path()).unwrap()
            .map(|entry| entry.unwrap().file_name()).collect();
        files.sort();
        assert_eq!(files, vec![std::ffi::OsString::from("config.toml")]);
    }

    #[tokio::test]
    async fn gateway_refuses_without_direct_send() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        // Include authentication refusals and gateway failures: neither can fall back.
        for status in [401, 403, 500] {
            let home = tempfile::tempdir().unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            std::fs::write(home.path().join("config.toml"), format!("[gateway]\nport={port}\n")).unwrap();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut chunk = [0; 4096];
                loop {
                    let n = socket.read(&mut chunk).await.unwrap();
                    assert!(n > 0);
                    request.extend_from_slice(&chunk[..n]);
                    if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&request[..end]);
                        let length: usize = headers.lines().find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse().unwrap())
                        }).unwrap();
                        if request.len() >= end + 4 + length { break; }
                    }
                }
                socket.write_all(format!("HTTP/1.1 {status} Refused\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
            });
            let gateway = post_message(home.path(), "bot", "key", "token", &message_request()).await;
            assert!(matches!(&gateway, Err(GatewaySendError::Final(_))));
            let called = std::cell::Cell::new(false);
            let result = complete_message_send("telegram", gateway, || async {
                called.set(true);
                Ok(())
            }).await;
            assert!(result.is_err());
            assert!(!called.get());
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn message_approval_is_host_scoped_and_left_for_gateway_consumption() {
        use duduclaw_gateway::approval::{ApprovalBroker, ApprovalStatus, action_grant::{ActionGrant, ACTION_GRANT_KEY}};
        let home = tempfile::tempdir().unwrap();
        let broker = ApprovalBroker::open(home.path()).unwrap();
        let mut payload = serde_json::json!({"name":"send_message","arguments":{"channel":"telegram","chat_id":"42","text":"hi"}});
        let grant = ActionGrant::build("bot", "send_message", &payload);
        payload[ACTION_GRANT_KEY] = grant.to_json();
        let id = broker.request("bot", "mcp_call", "send", payload, 300).await.unwrap();
        broker.decide(&id, true, "dashboard:test").await.unwrap();
        super::super::approval::with_odoo_approval_call(async {
            super::super::approval::consume_bound_approval(&broker, &id, &grant).await.unwrap();
            assert_eq!(broker.get(&id).await.unwrap().unwrap().status, ApprovalStatus::Approved);
            assert_eq!(super::super::approval::take_message_approval().as_deref(), Some(id.as_str()));
            assert_eq!(super::super::approval::take_message_approval(), None);
        }).await;
        assert_eq!(super::super::approval::take_message_approval(), None);
    }
}
