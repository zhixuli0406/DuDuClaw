//! stdio ⇄ Streamable HTTP bridge (`duduclaw mcp-remote-bridge`).
//!
//! The bridge prefers 2026-07-28 upstream and caches its negotiated era for
//! this process. Modern calls carry per-request metadata and routing headers;
//! legacy servers retain initialize, sessions and GET resumption. A legacy
//! HTTP+SSE endpoint event is accepted only on the authenticated origin.
//!
//! Both downstream generations keep the same tool listing and dispatch gates.
//! Modern MRTR is refused until continuation data can be gated and bound to
//! the original approval generation. No modern interactive capability is declared.
//! Legacy-to-legacy connections preserve the downstream capabilities. Every
//! internal retry gets a new wire ID and retains the original gate generation.
//!
//! The optional server_stream setting opens subscriptions/listen on modern
//! servers or the existing GET stream on legacy Streamable HTTP. A broken
//! modern request fails explicitly; it never resumes via Last-Event-ID.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Mutex, mpsc};
use url::Url;

use super::connect::{AuthError, UpstreamAuth, upstream_auth_for_bridge};
use super::url_policy::{OutboundPolicy, pinned_client};

/// Protocol version announced by the connection probe.
pub const DEFAULT_PROTOCOL_VERSION: &str = duduclaw_llm::mcp_protocol::MODERN;

mod modern;
mod legacy_sse;
pub(crate) use legacy_sse::probe_static_sse;
use duduclaw_llm::mcp_protocol as protocol;
/// Largest single JSON-RPC message accepted in either direction.
pub const MAX_MESSAGE_BYTES: usize = protocol::MAX_STDIO_FRAME_BYTES;
/// A pinned HTTP client is rebuilt (DNS re-resolved and re-screened) this often.
const CLIENT_TTL: Duration = Duration::from_secs(300);
/// Upper bound for one upstream exchange (a tool call can take a while).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(600);
/// JSON-RPC error code for bridge failures.
const BRIDGE_ERROR: i64 = -32000;

struct Session {
    session_id: Option<String>,
    protocol_version: Option<String>,
    discovery: Option<Value>,
    requires_restart: bool,
    downstream_capabilities: Value,
    legacy_endpoint: Option<Url>,
    legacy_source: Option<Url>,
}

struct ClientCache {
    client: Option<(reqwest::Client, Instant, String)>,
}

struct Bridge {
    home: PathBuf,
    agent_id: String,
    agent_token: String,
    run_credential: Option<super::member_credential::BridgeCredential>,
    server: String,
    session: Mutex<Session>,
    clients: Mutex<ClientCache>,
    negotiation: Mutex<()>,
    schemas: Mutex<std::collections::HashMap<String, Value>>,
    effect_annotations: Mutex<std::collections::HashMap<String, Value>>,
    legacy_stream: Mutex<Option<legacy_sse::LegacyStream>>,
    out: mpsc::UnboundedSender<String>,
    /// Effect classes / `action_rules` / explore lane for this server's
    /// tools (2026-10-08, [`crate::third_party_tools`]).
    gate: crate::third_party_tools::ThirdPartyGate,
    /// The record's `server_stream` opt-in.
    server_stream: bool,
}

fn error_frame(id: &Value, message: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": BRIDGE_ERROR, "message": message }
    })
    .to_string()
}

enum Kind {
    Request(Value),
    Notification,
    Response,
}

fn classify(frame: &Value) -> Kind {
    match (frame.get("method").is_some(), frame.get("id")) {
        (true, Some(id)) if !id.is_null() => Kind::Request(id.clone()),
        (true, _) => Kind::Notification,
        _ => Kind::Response,
    }
}

pub(super) fn verify_identity(home: &Path, agent_id: &str, token: &str) -> Result<(), String> {
    if duduclaw_core::verify_identity_claim(home, agent_id, token, true)
        != duduclaw_core::IdentityVerdict::Verified
    {
        return Err("MCP remote bridge identity rejected".into());
    }
    Ok(())
}

fn strip_modern_metadata(frame: &mut Value) {
    if let Some(meta) = frame.get_mut("params").and_then(|p| p.get_mut("_meta")).and_then(Value::as_object_mut) {
        for key in ["io.modelcontextprotocol/protocolVersion", "io.modelcontextprotocol/clientCapabilities", "io.modelcontextprotocol/clientInfo"] {
            meta.remove(key);
        }
    }
}

impl Bridge {
    fn verify_identity(&self) -> Result<(), String> {
        verify_identity(&self.home, &self.agent_id, &self.agent_token)
    }

    fn emit(&self, line: String) {
        let _ = self.out.send(line);
    }

    async fn auth(&self) -> Result<UpstreamAuth, AuthError> {
        self.verify_identity().map_err(AuthError::Transient)?;
        upstream_auth_for_bridge(&self.home, &self.agent_id, &self.server, &self.agent_token,
            self.run_credential.as_ref(), false, None).await
    }

    async fn refresh_auth(&self, rejected: &UpstreamAuth) -> Result<UpstreamAuth, AuthError> {
        self.verify_identity().map_err(AuthError::Transient)?;
        // Correlate a 401 with this request's rejected token, never whichever
        // concurrent request happened to fetch a token most recently.
        upstream_auth_for_bridge(&self.home, &self.agent_id, &self.server,
            &self.agent_token, self.run_credential.as_ref(), true, rejected.authorization.as_deref()).await
    }

    async fn post_with_refresh(&self, body: &str, permit: Option<&crate::third_party_tools::DispatchPermit>)
        -> Result<reqwest::Response, String>
    {
        let _lease = self.gate.transport_lease()?;
        let auth = self.auth().await.map_err(|e| e.to_string())?;
        let response = self.post(&auth, body, permit).await?;
        if response.status().as_u16() != 401 { return Ok(response); }
        drop(response);
        let auth = self.refresh_auth(&auth).await.map_err(|e| e.to_string())?;
        self.post(&auth, body, permit).await
    }

    async fn client_for(&self, url: &Url) -> Result<reqwest::Client, String> {
        let key = url.origin().ascii_serialization();
        let mut cache = self.clients.lock().await;
        if let Some((c, at, k)) = &cache.client
            && *k == key
            && at.elapsed() < CLIENT_TTL
        {
            self.verify_identity()?;
            return Ok(c.clone());
        }
        let c = pinned_client(url, OutboundPolicy::for_mcp_url(url), REQUEST_TIMEOUT).await?;
        // Legacy HTTP+SSE opens its GET directly after obtaining this client.
        // Recheck after lock/DNS waits as well as on the cached-client path.
        self.verify_identity()?;
        cache.client = Some((c.clone(), Instant::now(), key));
        Ok(c)
    }

    async fn post(&self, auth: &UpstreamAuth, body: &str, permit: Option<&crate::third_party_tools::DispatchPermit>) -> Result<reqwest::Response, String> {
        let _registry_lease = self.gate.transport_lease()?;
        let target = {
            let session = self.session.lock().await;
            match (&session.legacy_endpoint, &session.legacy_source) {
                (Some(endpoint), Some(source)) => legacy_sse::checked_endpoint(endpoint, source, &auth.url)?,
                (Some(_), None) => return Err("legacy MCP source binding is missing; restart the conversation".into()),
                (None, _) => auth.url.clone(),
            }
        };
        let client = self.client_for(&target).await?;
        let mut req = client
            .post(target)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .body(body.to_string());
        req = super::connect::apply_upstream_headers(req, auth);
        {
            let s = self.session.lock().await;
            if s.requires_restart { return Err("MCP protocol changed; restart the conversation to reconnect".into()); }
            let frame: Value = serde_json::from_str(body).map_err(|_| "invalid MCP request")?;
            if s.discovery.is_none() && !matches!(frame["method"].as_str(), Some("initialize" | "server/discover" | "notifications/initialized")) {
                return Err("MCP negotiation is in progress; retry the request".into());
            }
            if s.protocol_version.as_deref() == Some(protocol::MODERN) {
                let schemas = self.schemas.lock().await;
                let schema = frame["params"]["name"].as_str().and_then(|name| schemas.get(name));
                for (name, value) in protocol::request_headers(&frame, protocol::MODERN, schema)? {
                    req = req.header(name, value);
                }
            } else {
                let mut frame: Value = serde_json::from_str(body).map_err(|_| "invalid MCP request")?;
                strip_modern_metadata(&mut frame);
                req = req.body(frame.to_string());
                if let Some(id) = &s.session_id { req = req.header("Mcp-Session-Id", id); }
                if let Some(v) = &s.protocol_version { req = req.header("MCP-Protocol-Version", v); }
            }
        }
        self.verify_identity()?;
        if let Some(permit) = permit {
            if !permit.is_live() { return Err("Tool call expired before dispatch".into()); }
            // No await between the phase change and the potentially partial send.
            permit.dispatched();
        }
        req.send()
            .await
            .map_err(|_| format!("cannot reach {}", super::http::host_label(&auth.url)))
    }

    /// Forward one input line. Errors become JSON-RPC error responses for
    /// requests and are logged for everything else.
    async fn forward(&self, line: String) {
        let mut frame: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(_) => {
                self.emit(json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"parse error"}}).to_string());
                return;
            }
        };
        // Run proofs are local IPC capabilities, never remote MCP data.
        duduclaw_core::run_credential::redact_value(&mut frame);
        if !frame.is_object() {
            self.emit(crate::third_party_tools::refusal_frame(&Value::Null,
                "Batch or malformed requests cannot pass the egress gate."));
            return;
        }
        let kind = classify(&frame);
        if let Err(message) = self.verify_identity() {
            if let Kind::Request(id) = &kind { self.emit(error_frame(id, &message)); }
            return;
        }
        if let Kind::Request(id) = &kind {
            if crate::third_party_tools::bridge_reserved_id(id) {
                self.emit(crate::third_party_tools::refusal_frame(id,
                    "Request ID uses the bridge's reserved namespace; choose a different ID."));
                return;
            }
        }
        let method = frame.get("method").and_then(|m| m.as_str());
        if frame["params"].get("requestState").is_some() || frame["params"].get("inputResponses").is_some() {
            if let Kind::Request(id) = &kind {
                self.emit(error_frame(id, "MCP bridge multi-round inputs are not supported"));
            }
            return;
        }
        let is_initialize = method == Some("initialize");
        if matches!(method, Some("initialize" | "server/discover")) {
            if let Kind::Request(id) = &kind {
                {
                    let mut session = self.session.lock().await;
                    session.downstream_capabilities = if is_initialize {
                        frame["params"]["capabilities"].as_object().map(|v| Value::Object(v.clone())).unwrap_or_else(|| json!({}))
                    } else { json!({}) };
                }
                match self.negotiate().await {
                    Ok(discovery) => {
                        let result = if is_initialize {
                            let requested = frame["params"]["protocolVersion"].as_str().unwrap_or("2025-11-25");
                            let version = if ["2025-11-25", "2025-06-18"].contains(&requested) { requested } else { "2025-11-25" };
                            json!({"protocolVersion":version,"capabilities":discovery["capabilities"],
                                "serverInfo":{"name":"DuDuClaw remote bridge","version":env!("CARGO_PKG_VERSION")}})
                        } else { discovery };
                        self.emit(json!({"jsonrpc":"2.0","id":id,"result":result}).to_string());
                    }
                    Err(msg) => self.emit(error_frame(id, &msg)),
                }
            }
            return;
        }
        if method == Some("notifications/initialized") { return; }
        if let Err(msg) = self.negotiate().await {
            if let Kind::Request(id) = &kind { self.emit(error_frame(id, &msg)); }
            return;
        }
        if method == Some("tools/call") && !matches!(&kind, Kind::Request(_)) {
            self.emit(crate::third_party_tools::refusal_frame(&Value::Null,
                "Malformed tools/call cannot pass the egress gate."));
            return;
        }

        if method == Some("tools/call") && self.session.lock().await.protocol_version.as_deref() == Some(protocol::MODERN) {
            let name = frame["params"]["name"].as_str().unwrap_or("");
            if let Err(message) = self.ensure_schema(name).await {
                if let Kind::Request(id) = &kind { self.emit(error_frame(id, &message)); }
                return;
            }
        }

        // Claim once per caller request. Hold this same pending entry and lease
        // through POST retries and all GET/Last-Event-ID resumes in exchange;
        // only a new caller request may allocate a new generation.
        let call = if let (Kind::Request(id), Some("tools/call")) = (&kind, method) {
            let tool = frame["params"]["name"].as_str().unwrap_or("");
            match self.gate.begin_call(id, tool, &frame["params"]["arguments"]).await {
                Ok(call) => Some(call),
                Err(msg) => {
                    self.emit(crate::third_party_tools::refusal_frame(id, &msg));
                    return;
                }
            }
        } else { None };
        let list_id = match (&kind, method) {
            (Kind::Request(id), Some("tools/list")) => Some(id.clone()),
            _ => None,
        };
        if method == Some("notifications/cancelled") {
            if let Some(wire_id) = frame.get("params").and_then(|p| p.get("requestId"))
                .and_then(|id| self.gate.bridge_cancel_id(id)) {
                frame["params"]["requestId"] = wire_id;
            }
        }
        if let Some(call) = &call { frame["id"] = call.bridge_wire_id(); }
        let wire_kind = classify(&frame);
        let wire_line = frame.to_string();
        let permit = call.as_ref().map(crate::third_party_tools::PendingCall::dispatch_permit);
        let modern = self.session.lock().await.protocol_version.as_deref() == Some(protocol::MODERN);
        let result = if modern {
            self.modern_exchange(frame, list_id.as_ref(), permit.as_ref()).await
        } else if self.session.lock().await.legacy_endpoint.is_some() {
            self.legacy_sse_exchange(frame, list_id.as_ref(), permit.as_ref()).await
        } else {
            self.exchange(&wire_line, &wire_kind, is_initialize, list_id.as_ref(), permit.as_ref()).await
        };
        if let Err(msg) = result {
            match &kind {
                Kind::Request(id) => self.emit(error_frame(id, &msg)),
                _ => tracing::warn!(server = %self.server, error = %msg, "remote MCP message not delivered"),
            }
            return;
        }
        // A successful POST may only acknowledge acceptance (202/204).
        // The event stream completes the call; keep its sink lease until that
        // response; an uncertain deadline retains the fence until the lease TTL.
        if let Some(call) = call { call.wait().await; }
    }

    async fn exchange(
        &self,
        body: &str,
        kind: &Kind,
        is_initialize: bool,
        list_id: Option<&Value>,
        permit: Option<&crate::third_party_tools::DispatchPermit>,
    ) -> Result<(), String> {
        let registry_lease = self.gate.transport_lease()?;
        let resp = self.post_with_refresh(body, permit).await?;
        drop(registry_lease);
        let status = resp.status();
        if status.as_u16() == 404 {
            let had_session = self.session.lock().await.session_id.take().is_some();
            if had_session {
                return Err("the remote MCP session expired; restart the conversation to reconnect".into());
            }
        }
        if is_initialize && status.is_success() {
            if let Some(sid) = resp
                .headers()
                .get("mcp-session-id")
                .and_then(|v| v.to_str().ok())
                .filter(|s| !s.is_empty() && s.len() <= 1024 && s.chars().all(|c| c.is_ascii_graphic()))
            {
                self.session.lock().await.session_id = Some(sid.to_string());
            }
        }
        if status.as_u16() == 202 || status.as_u16() == 204 {
            return Ok(());
        }
        if !status.is_success() {
            return Err(format!("remote MCP server answered HTTP {}", status.as_u16()));
        }
        let expect_id = match kind {
            Kind::Request(id) => Some(id.clone()),
            _ => None,
        };
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if content_type.starts_with("text/event-stream") {
            self.relay_sse(resp, expect_id.as_ref(), is_initialize, list_id).await
        } else {
            let bytes = super::http::read_capped(resp, MAX_MESSAGE_BYTES).await?;
            if bytes.iter().all(|b| b.is_ascii_whitespace()) {
                return if expect_id.is_some() {
                    Err("remote MCP server sent an empty answer".into())
                } else {
                    Ok(())
                };
            }
            let v: Value = serde_json::from_slice(&bytes)
                .map_err(|_| "remote MCP server sent an answer that is not JSON".to_string())?;
            match v {
                Value::Array(items) => {
                    for item in items {
                        self.deliver(item, is_initialize, list_id).await;
                    }
                }
                other => self.deliver(other, is_initialize, list_id).await,
            }
            Ok(())
        }
    }

    async fn deliver(&self, mut msg: Value, is_initialize: bool, list_id: Option<&Value>) {
        if msg["result"]["resultType"] == "input_required" {
            msg = json!({"jsonrpc":"2.0","id":msg["id"],"error":{
                "code":BRIDGE_ERROR,"message":"MCP bridge multi-round inputs are not supported"}});
        }
        if self.session.lock().await.protocol_version.as_deref() == Some(protocol::MODERN)
            && msg.get("method").is_some() && msg.get("id").is_some() {
            tracing::warn!(server = %self.server, "modern MCP server sent an unsolicited request");
            return;
        }
        if !self.gate.observe_bridge_response(&mut msg).await { return; }
        // The answer to a `tools/list`: hide the tools this employee may not
        // call here and remember every tool's annotations.
        if let Some(id) = list_id
            && msg.get("id") == Some(id)
            && msg.get("method").is_none()
            && let Some(result) = msg.get_mut("result")
        {
            if self.session.lock().await.protocol_version.as_deref() == Some(protocol::MODERN) {
                self.remember_schemas(result).await;
            }
            self.gate.filter_list_result(result);
        }
        if is_initialize
            && let Some(v) = msg
                .get("result")
                .and_then(|r| r.get("protocolVersion"))
                .and_then(|v| v.as_str())
            && !v.is_empty()
            && v.len() <= 64
            && v.chars().all(|c| c.is_ascii_graphic())
        {
            self.session.lock().await.protocol_version = Some(v.to_string());
        }
        self.emit(msg.to_string());
    }

    /// Relay SSE events until the response to `expect_id` arrives (or the
    /// stream ends).
    ///
    /// Resumption (2026-10-08 close-out, Streamable HTTP "Resumability and
    /// Redelivery"): when the stream breaks or ends before the answer and
    /// the server has given its events an `id:`, the bridge reconnects with
    /// `GET` + `Last-Event-ID` (the server replays what followed on the same
    /// stream). `expect_id` remains the original POST's generation wire ID;
    /// the caller retains its PendingCall and lease throughout this loop.
    /// Reconnect after the server's `retry:` hint (capped at
    /// [`RESUME_DELAY_MAX`]) or a 1 s doubling backoff, at most
    /// [`MAX_RESUME_ATTEMPTS`] times in a row without a new event and
    /// [`MAX_RESUMES_TOTAL`] times per request. No event id seen ⇒ nothing to
    /// resume from, the request fails as before. A `405`/`404`/`401`/`403` or a
    /// non-SSE answer to the resume ends it with an error.
    async fn relay_sse(
        &self,
        resp: reqwest::Response,
        expect_id: Option<&Value>,
        is_initialize: bool,
        list_id: Option<&Value>,
    ) -> Result<(), String> {
        let mut resp: Option<reqwest::Response> = Some(resp);
        let mut answered = expect_id.is_none();
        let mut last_event_id: Option<String> = None;
        let mut retry_hint: Option<Duration> = None;
        let mut failed_resumes = 0u32;
        let mut total_resumes = 0u32;
        let mut backoff = RESUME_BACKOFF_START;
        loop {
            let mut buf: Vec<u8> = Vec::new();
            let broke: Option<String> = loop {
                let Some(r) = resp.as_mut() else {
                    break Some("the resume request could not connect".to_string());
                };
                let chunk = match r.chunk().await {
                    Ok(Some(c)) => c,
                    Ok(None) => break None,
                    Err(_) => break Some("the remote event stream broke".to_string()),
                };
                buf.extend_from_slice(&chunk);
                if buf.len() > MAX_MESSAGE_BYTES {
                    return Err("a remote event is larger than the bridge accepts".into());
                }
                while let Some((event, rest)) = split_event(&buf) {
                    buf = rest;
                    if let Some(id) = event_id(&event) {
                        last_event_id = Some(id);
                        failed_resumes = 0;
                        backoff = RESUME_BACKOFF_START;
                    }
                    if let Some(ms) = event_retry_ms(&event) {
                        retry_hint = Some(Duration::from_millis(ms).min(RESUME_DELAY_MAX));
                    }
                    if let Some(data) = event_data(&event)
                        && let Ok(v) = serde_json::from_str::<Value>(&data)
                    {
                        let is_answer = expect_id.is_some_and(|id| {
                            v.get("id") == Some(id) && v.get("method").is_none()
                        });
                        self.deliver(v, is_initialize, list_id).await;
                        if is_answer {
                            answered = true;
                        }
                    }
                    if answered && expect_id.is_some() {
                        return Ok(());
                    }
                }
            };
            if answered {
                return Ok(());
            }
            let Some(resume_from) = last_event_id.clone() else {
                return Err(broke.unwrap_or_else(|| "the remote event stream ended without an answer".into()));
            };
            if failed_resumes >= MAX_RESUME_ATTEMPTS || total_resumes >= MAX_RESUMES_TOTAL {
                return Err(format!(
                    "the remote event stream ended without an answer after {total_resumes} resume attempts"
                ));
            }
            failed_resumes += 1;
            total_resumes += 1;
            let delay = retry_hint.unwrap_or(backoff);
            backoff = (backoff * 2).min(RESUME_DELAY_MAX);
            tokio::time::sleep(delay).await;
            tracing::debug!(server = %self.server, attempt = total_resumes, "resuming a broken answer stream");
            resp = match self.open_get_stream(Some(&resume_from)).await {
                Ok(r) => Some(r),
                Err(GetStreamError::Fatal(why)) => {
                    return Err(format!("the remote event stream broke and cannot be resumed ({why})"));
                }
                // Counted as a failed attempt; retried within the bounds.
                Err(GetStreamError::Transient) => None,
            };
        }
    }

    /// Open `GET <url>` with `Accept: text/event-stream`, the session
    /// headers and (optionally) `Last-Event-ID`; one forced refresh on 401.
    async fn open_get_stream(&self, last_event_id: Option<&str>) -> Result<reqwest::Response, GetStreamError> {
        let mut rejected: Option<UpstreamAuth> = None;
        let resp = loop {
            let _registry_lease = self.gate.transport_lease()
                .map_err(|_| GetStreamError::Fatal("company registry refused transport"))?;
            let auth = match &rejected {
                Some(auth) => self.refresh_auth(auth).await,
                None => self.auth().await,
            }.map_err(|_| GetStreamError::Fatal("credential unavailable"))?;
            let client = self
                .client_for(&auth.url)
                .await
                .map_err(|_| GetStreamError::Transient)?;
            // Long-lived: no overall timeout, only connect/idle limits of the
            // pinned client.
            let mut req = client.get(auth.url.clone()).header("Accept", "text/event-stream");
            req = super::connect::apply_upstream_headers(req, &auth);
            {
                let s = self.session.lock().await;
                if let Some(id) = &s.session_id {
                    req = req.header("Mcp-Session-Id", id);
                }
                if let Some(v) = &s.protocol_version {
                    req = req.header("MCP-Protocol-Version", v);
                }
            }
            if let Some(id) = last_event_id {
                req = req.header("Last-Event-ID", id);
            }
            self.verify_identity().map_err(|_| GetStreamError::Fatal("identity rejected"))?;
            let resp = req.send().await.map_err(|_| GetStreamError::Transient)?;
            if resp.status().as_u16() == 401 && rejected.is_none() {
                rejected = Some(auth);
                continue;
            }
            break resp;
        };
        match resp.status().as_u16() {
            405 => return Err(GetStreamError::Fatal("server offers no GET stream")),
            404 => return Err(GetStreamError::Fatal("session gone")),
            401 | 403 => return Err(GetStreamError::Fatal("credential refused")),
            s if !(200..300).contains(&s) => return Err(GetStreamError::Transient),
            _ => {}
        }
        let is_sse = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|c| c.to_ascii_lowercase().starts_with("text/event-stream"));
        if !is_sse {
            return Err(GetStreamError::Fatal("not an event stream"));
        }
        Ok(resp)
    }

    async fn close_session(&self) {
        let Ok(_registry_lease) = self.gate.transport_lease() else { return };
        let sid = self.session.lock().await.session_id.clone();
        let Some(sid) = sid else { return };
        let Ok(auth) = self.auth().await else { return };
        let Ok(client) = self.client_for(&auth.url).await else { return };
        let req = super::connect::apply_upstream_headers(
            client.delete(auth.url.clone()).header("Mcp-Session-Id", sid),
            &auth,
        );
        if self.verify_identity().is_err() { return; }
        let _ = tokio::time::timeout(Duration::from_secs(5), req.send()).await;
    }

    /// The optional server-initiated stream (see the module docs). Runs
    /// until the server says it has none (405), the session is gone (404),
    /// the credential cannot be renewed, or the task is aborted.
    async fn server_stream_loop(self: Arc<Self>) {
        let mut last_event_id: Option<String> = None;
        let mut backoff = STREAM_BACKOFF_START;
        loop {
            match self.server_stream_once(&mut last_event_id).await {
                StreamEnd::Stop(why) => {
                    tracing::debug!(server = %self.server, why, "server-initiated stream stopped");
                    return;
                }
                StreamEnd::Progress => backoff = STREAM_BACKOFF_START,
                StreamEnd::Retry => {}
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(STREAM_BACKOFF_MAX);
        }
    }

    async fn server_stream_once(&self, last_event_id: &mut Option<String>) -> StreamEnd {
        if self.session.lock().await.protocol_version.as_deref() == Some(protocol::MODERN) {
            return self.modern_subscription_once().await;
        }
        let resp = match self.open_get_stream(last_event_id.as_deref()).await {
            Ok(r) => r,
            Err(GetStreamError::Fatal(why)) => return StreamEnd::Stop(why),
            Err(GetStreamError::Transient) => return StreamEnd::Retry,
        };
        let mut resp = resp;
        let mut buf: Vec<u8> = Vec::new();
        let mut progressed = false;
        loop {
            let chunk = match resp.chunk().await {
                Ok(Some(c)) => c,
                Ok(None) | Err(_) => break,
            };
            buf.extend_from_slice(&chunk);
            if buf.len() > MAX_MESSAGE_BYTES {
                return StreamEnd::Retry;
            }
            while let Some((event, rest)) = split_event(&buf) {
                buf = rest;
                if let Some(id) = event_id(&event) {
                    *last_event_id = Some(id);
                }
                if let Some(data) = event_data(&event)
                    && let Ok(v) = serde_json::from_str::<Value>(&data)
                {
                    self.deliver(v, false, None).await;
                    progressed = true;
                }
            }
        }
        if progressed { StreamEnd::Progress } else { StreamEnd::Retry }
    }
}

/// How one `GET` stream attempt ended.
enum StreamEnd {
    /// Do not reconnect.
    Stop(&'static str),
    /// At least one message arrived; reconnect from the start of the backoff.
    Progress,
    /// Reconnect after the current backoff.
    Retry,
}

/// Why opening a `GET` stream failed.
enum GetStreamError {
    /// Do not try again (the reason is a fixed phrase).
    Fatal(&'static str),
    /// Network trouble or a 5xx: may be tried again.
    Transient,
}

/// Resume attempts in a row without a new event id before a request fails.
pub(crate) const MAX_RESUME_ATTEMPTS: u32 = 5;
/// Resume attempts for one request in total.
pub(crate) const MAX_RESUMES_TOTAL: u32 = 20;
const RESUME_BACKOFF_START: Duration = Duration::from_secs(1);
/// Cap on the server's `retry:` hint and on the backoff.
const RESUME_DELAY_MAX: Duration = Duration::from_secs(30);

/// The `retry:` field of one SSE event in milliseconds (digits only).
pub(crate) fn event_retry_ms(event: &[u8]) -> Option<u64> {
    let text = String::from_utf8_lossy(event);
    let mut out = None;
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(rest) = line.strip_prefix("retry:") {
            let v = rest.strip_prefix(' ').unwrap_or(rest);
            if !v.is_empty() && v.len() <= 10 && v.bytes().all(|b| b.is_ascii_digit()) {
                out = v.parse().ok();
            }
        }
    }
    out
}

const STREAM_BACKOFF_START: Duration = Duration::from_secs(1);
const STREAM_BACKOFF_MAX: Duration = Duration::from_secs(30);

/// The `id:` of one SSE event (no NUL, at most 256 bytes, as sent back in
/// `Last-Event-ID`).
pub(crate) fn event_id(event: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(event);
    let mut out = None;
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(rest) = line.strip_prefix("id:") {
            let v = rest.strip_prefix(' ').unwrap_or(rest);
            if !v.contains('\0') && v.len() <= 256 && v.chars().all(|c| c.is_ascii_graphic()) {
                out = Some(v.to_string());
            }
        }
    }
    out
}

/// Split the first complete SSE event (terminated by a blank line) off `buf`.
pub(crate) fn split_event(buf: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut i = 0;
    while i < buf.len() {
        if buf[i] == b'\n' {
            // "\n\n" or "\n\r\n"
            if buf.get(i + 1) == Some(&b'\n') {
                return Some((buf[..i].to_vec(), buf[i + 2..].to_vec()));
            }
            if buf.get(i + 1) == Some(&b'\r') && buf.get(i + 2) == Some(&b'\n') {
                return Some((buf[..i].to_vec(), buf[i + 3..].to_vec()));
            }
        }
        i += 1;
    }
    None
}

/// The joined `data:` lines of one SSE event.
pub(crate) fn event_data(event: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(event);
    let mut lines: Vec<&str> = Vec::new();
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(rest) = line.strip_prefix("data:") {
            lines.push(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    if lines.is_empty() { None } else { Some(lines.join("\n")) }
}

/// Run the bridge until `input` ends. Returns the process exit code.
/// `agent_token` must be the host-signed token for `agent_id`; the CLI obtains
/// it only after checking the ambient identity against --agent. Library callers
/// must supply the same credential. Every use rechecks the current signing key.
pub async fn run_bridge<R, W>(home: &Path, agent_id: &str, server: &str, agent_token: &str, mut input: R, mut output: W) -> i32
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    // This check precedes even the first remote store read (including flags).
    if let Err(e) = verify_identity(home, agent_id, agent_token) {
        tracing::error!(error = %e, "mcp-remote-bridge: identity rejected");
        return 2;
    }
    if let Err(e) = super::store::validate_ids(agent_id, server) {
        tracing::error!(error = %e, "mcp-remote-bridge: invalid arguments");
        return 2;
    }
    let company_gate = crate::third_party_tools::ThirdPartyGate::new(home, agent_id, server, "bridge");
    let bridge_exe = duduclaw_core::resolve_duduclaw_bin();
    let bridge_args = vec!["mcp-remote-bridge".into(), "--agent".into(), agent_id.into(), "--server".into(), server.into()];
    if !company_gate.registered_for_spawn()
        || !company_gate.matches_upstream(&bridge_exe.to_string_lossy(), &bridge_args, &json!({}))
    {
        tracing::warn!(agent = agent_id, server, "mcp-remote-bridge: company registry refused startup");
        return 2;
    }
    let run_credential = if std::env::var(crate::run_identity::bridge::BOOTSTRAP_ENV).as_deref() == Ok("1") {
        // This header is consumed before any MCP input. Only the gateway has
        // the write end of this child's stdin when the capability is delivered.
        let Some(cap) = super::member_credential::BridgeCredential::from_bootstrap(&mut input).await else { return 2; };
        Some(cap)
    } else {
        use duduclaw_core::company_tools::{CompanyTools, AuthMode};
        let source = CompanyTools::load(home).and_then(|registry| registry.source(server));
        match source {
            Ok(Some(source)) if source.auth_mode == AuthMode::Member => {
                return super::bridge_relay::relay(agent_id, server, input, output).await;
            },
            Ok(Some(_)) => None,
            _ => return 2,
        }
    };
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        while let Some(line) = rx.recv().await {
            if output.write_all(line.as_bytes()).await.is_err()
                || output.write_all(b"\n").await.is_err()
                || output.flush().await.is_err()
            {
                break;
            }
        }
    });
    let bridge = Arc::new(Bridge {
        home: home.to_path_buf(),
        agent_id: agent_id.to_string(),
        agent_token: agent_token.to_string(),
        run_credential,
        server: server.to_string(),
        session: Mutex::new(Session { session_id: None, protocol_version: None, discovery: None, requires_restart: false, downstream_capabilities: json!({}), legacy_endpoint: None, legacy_source: None }),
        clients: Mutex::new(ClientCache { client: None }),
        negotiation: Mutex::new(()),
        schemas: Mutex::new(std::collections::HashMap::new()),
        effect_annotations: Mutex::new(std::collections::HashMap::new()),
        legacy_stream: Mutex::new(None),
        out: tx,
        gate: company_gate,
        server_stream: super::connect::server_stream(home, agent_id, server).unwrap_or(false),
    });
    let mut stream_task: Option<tokio::task::JoinHandle<()>> = None;

    let mut input = input;
    let mut input_failed = false;
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        let line = match protocol::read_stdio_frame(&mut input).await {
            Ok(Some(l)) => l,
            Ok(None) => break,
            Err(_) => {
                bridge.emit(json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"invalid or oversized MCP stdio frame"}}).to_string());
                tracing::warn!("mcp-remote-bridge: invalid or oversized stdin frame");
                input_failed = true;
                break;
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        let parsed = serde_json::from_str::<Value>(&line).ok();
        let ordered = match &parsed {
            Some(v) => {
                !matches!(classify(v), Kind::Request(_))
                    || matches!(v.get("method").and_then(|m| m.as_str()), Some("initialize" | "server/discover"))
            }
            None => true,
        };
        let is_initialized = parsed
            .as_ref()
            .and_then(|v| v.get("method"))
            .and_then(|m| m.as_str())
            == Some("notifications/initialized");
        if ordered {
            bridge.forward(line).await;
            let modern_ready = parsed.as_ref().and_then(|v| v["method"].as_str()) == Some("server/discover")
                && bridge.session.lock().await.protocol_version.as_deref() == Some(protocol::MODERN);
            if (is_initialized || modern_ready) && bridge.server_stream && stream_task.is_none()
                && bridge.session.lock().await.legacy_endpoint.is_none() {
                stream_task = Some(tokio::spawn(bridge.clone().server_stream_loop()));
            }
        } else {
            let b = bridge.clone();
            tasks.spawn(async move { b.forward(line).await });
        }
        while tasks.try_join_next().is_some() {}
    }
    drop(input);
    if input_failed { tasks.abort_all(); }
    while tasks.join_next().await.is_some() {}
    if let Some(t) = stream_task.take() {
        t.abort();
        let _ = t.await;
    }
    bridge.close_session().await;
    drop(bridge);
    let _ = writer.await;
    if input_failed { 2 } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed_token(home: &Path) -> String {
        let key = duduclaw_core::ensure_identity_key(home).unwrap();
        duduclaw_core::mint_identity_token(&key, "a1")
    }

    #[tokio::test]
    async fn bridge_refuses_missing_wrong_and_forged_tokens_before_reading_input_or_store() {
        let dir = tempfile::tempdir().unwrap();
        let token = signed_token(dir.path());
        for (agent, token) in [("a1", ""), ("other", token.as_str()), ("a1", "forged")] {
            // A pending reader would hang if the bridge passed its startup gate.
            let (input, _peer) = tokio::io::duplex(64);
            let code = tokio::time::timeout(Duration::from_secs(1), run_bridge(
                dir.path(), agent, "remote", token, tokio::io::BufReader::new(input), tokio::io::sink(),
            )).await.expect("invalid identities must be refused before reading input");
            assert_eq!(code, 2);
            assert!(!super::super::store::store_path(dir.path()).exists());
        }
    }

    #[tokio::test]
    async fn bridge_rechecks_identity_for_frames_after_key_loss() {
        let dir = tempfile::tempdir().unwrap();
        let token = signed_token(dir.path());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let bridge = Bridge {
            home: dir.path().to_path_buf(), agent_id: "a1".into(), agent_token: token, run_credential: None,
            server: "remote".into(),
            session: Mutex::new(Session { session_id: None, protocol_version: None, discovery: None, requires_restart: false, downstream_capabilities: json!({}), legacy_endpoint: None, legacy_source: None }),
            clients: Mutex::new(ClientCache { client: None }),
            negotiation: Mutex::new(()),
            schemas: Mutex::new(std::collections::HashMap::new()),
            effect_annotations: Mutex::new(std::collections::HashMap::new()),
            legacy_stream: Mutex::new(None),
            out: tx,
            gate: crate::third_party_tools::ThirdPartyGate::new(dir.path(), "a1", "remote", "bridge"),
            server_stream: false,
        };
        assert!(bridge.verify_identity().is_ok());
        std::fs::remove_file(duduclaw_core::identity_key_path(dir.path())).unwrap();
        bridge.forward(json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}).to_string()).await;
        let response: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(response["id"], 1);
        assert_eq!(response["error"]["message"], "MCP remote bridge identity rejected");
        assert!(bridge.clients.lock().await.client.is_none());
        assert!(bridge.auth().await.is_err());
        assert!(!super::super::store::store_path(dir.path()).exists());
    }

    fn registered_disconnected(home: &Path) {
        let agent = home.join("agents/a1");
        std::fs::create_dir_all(&agent).unwrap();
        let def = crate::remote_mcp::bridge_def::installed_def(home, "a1", "remote").unwrap();
        let config = json!({"mcpServers":{"remote":def}});
        std::fs::write(agent.join(".mcp.json"), config.to_string()).unwrap();
        crate::company_tools_gate::fixtures::register_config(home, "a1", &config, &duduclaw_core::resolve_duduclaw_bin());
        crate::remote_mcp::store::update(home, "a1", "remote", |record| {
            record.status = crate::remote_mcp::store::ConnStatus::NotConnected;
            Ok(true)
        }).unwrap();
    }

    #[tokio::test]
    async fn oversized_stdio_without_newline_returns_error_and_stops() {
        use tokio::io::AsyncReadExt;
        let dir = tempfile::tempdir().unwrap();
        registered_disconnected(dir.path());
        // Infinite source: neither a delimiter nor EOF can end the read.
        let input = tokio::io::BufReader::new(tokio::io::repeat(b'x'));
        let (mut reader, writer) = tokio::io::duplex(1024);
        let code = tokio::time::timeout(Duration::from_secs(5),
            run_bridge(dir.path(), "a1", "remote", &signed_token(dir.path()), input, writer),
        ).await.expect("oversized frame must not wait for LF or EOF");
        assert_eq!(code, 2);
        let mut out = String::new();
        reader.read_to_string(&mut out).await.unwrap();
        let frame: Value = serde_json::from_str(out.trim()).unwrap();
        assert_eq!(frame, json!({"jsonrpc":"2.0","id":null,"error":{
            "code":-32600,"message":"invalid or oversized MCP stdio frame"
        }}));
    }

    #[test]
    fn sse_events_are_split_and_data_joined() {
        let buf = b"event: message\ndata: {\"a\":1}\n\ndata: {\"b\":\r\ndata: 2}\r\n\r\npartial";
        let (e1, rest) = split_event(buf).unwrap();
        assert_eq!(event_data(&e1).unwrap(), "{\"a\":1}");
        let (e2, rest) = split_event(&rest).unwrap();
        assert_eq!(event_data(&e2).unwrap(), "{\"b\":\n2}");
        assert!(split_event(&rest).is_none());
        assert!(event_data(b": comment only").is_none());
        assert_eq!(event_id(b"id: 42\ndata: {}").as_deref(), Some("42"));
        assert_eq!(event_id(b"data: {}"), None);
        assert_eq!(event_retry_ms(b"id: 1\nretry: 250\ndata:"), Some(250));
        assert_eq!(event_retry_ms(b"retry: -5"), None);
        assert_eq!(event_retry_ms(b"data: {}"), None);
    }

    #[test]
    fn frames_are_classified() {
        assert!(matches!(classify(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})), Kind::Request(_)));
        assert!(matches!(classify(&json!({"jsonrpc":"2.0","method":"notifications/initialized"})), Kind::Notification));
        assert!(matches!(classify(&json!({"jsonrpc":"2.0","id":7,"result":{}})), Kind::Response));
    }

    #[tokio::test]
    async fn third_party_bridge_reserved_request_ids_receive_explicit_errors() {
        let dir = tempfile::tempdir().unwrap();
        registered_disconnected(dir.path());
        let mut input = String::new();
        for method in ["initialize", "tools/list", "ping", "tools/call"] {
            input.push_str(&json!({"jsonrpc":"2.0","id":format!("duduclaw-egress:{method}"),"method":method,"params":{}}).to_string());
            input.push('\n');
        }
        let (client, server) = tokio::io::duplex(64 * 1024);
        assert_eq!(run_bridge(dir.path(), "a1", "remote", &signed_token(dir.path()), input.as_bytes(), server).await, 0);
        let mut out = String::new();
        let mut reader = tokio::io::BufReader::new(client);
        use tokio::io::AsyncReadExt;
        reader.read_to_string(&mut out).await.unwrap();
        let lines: Vec<Value> = out.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(lines.len(), 4, "{out}");
        for method in ["initialize", "tools/list", "ping", "tools/call"] {
            let id = format!("duduclaw-egress:{method}");
            let reply = lines.iter().find(|reply| reply["id"] == id).unwrap();
            assert_eq!(reply["error"]["code"], crate::third_party_tools::REFUSED_CODE);
            assert_eq!(reply["error"]["message"], "Request ID uses the bridge's reserved namespace; choose a different ID.");
        }
    }

    #[tokio::test]
    async fn a_server_that_is_not_connected_answers_every_request_with_an_error() {
        let dir = tempfile::tempdir().unwrap();
        registered_disconnected(dir.path());
        let input = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n";
        let (client, server) = tokio::io::duplex(64 * 1024);
        let code = run_bridge(dir.path(), "a1", "remote", &signed_token(dir.path()), &input[..], server).await;
        assert_eq!(code, 0);
        let mut out = String::new();
        let mut r = tokio::io::BufReader::new(client);
        use tokio::io::AsyncReadExt;
        r.read_to_string(&mut out).await.unwrap();
        let lines: Vec<Value> = out.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines.len(), 2, "{out}");
        assert_eq!(lines[0]["id"], 1);
        assert!(lines[0]["error"]["message"].as_str().unwrap().contains("dashboard"));
        assert_eq!(lines[1]["id"], 2);
    }
}
