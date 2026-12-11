//! `duduclaw mcp-proxy` — a redacting stdio JSON-RPC pass-through for
//! **external** MCP servers (design
//! `commercial/docs/specs/DESIGN-redaction-field-rules-2026-09.md` §13.3 plan A,
//! contract §13.6).
//!
//! ## Why
//!
//! RFC-23 redaction only ever covered DuDuClaw's *own* MCP tools, because the
//! single choke point is `mcp_dispatch.rs` inside `duduclaw mcp-server`. A
//! customer's own MCP servers declared in the agent's `.mcp.json` (a Postgres
//! / MySQL MCP, a 鼎新 ERP bridge, …) are spawned by the Claude CLI directly,
//! so their tool results reached the model completely unredacted — §13.1's
//! "就算把 Odoo 寫死的部分抽掉，自訂資料庫的資料今天也到不了去識別化".
//!
//! This subcommand closes that by sitting between the CLI and the upstream
//! server: the gateway rewrites every non-`duduclaw` stdio entry in the
//! per-spawn `.mcp.json` to launch `duduclaw mcp-proxy --server <name> --
//! <original cmd> [args…]` instead (see
//! `duduclaw-gateway::redaction_proxy`), and this process forwards the
//! newline-delimited JSON-RPC stream in both directions while applying the
//! exact same two redaction operations the in-process choke point applies:
//!
//! - **`tools/call` request** → [`decide_tool_args_with`] on `params.arguments`
//!   (only when the arguments actually carry `<REDACT:…>` tokens). `Deny` is
//!   answered here with a JSON-RPC error and never reaches upstream; `Allow`
//!   forwards the restored arguments; `Passthrough` forwards verbatim.
//! - **matching response** → [`redact_tool_result_with`] on its `result`,
//!   with the call's own `(tool, arguments)` as [`ToolContext`], so structured
//!   field rules (`json_path` / `db_field`) see the same context they would
//!   inside `mcp-server`.
//!
//! Tool names are namespaced `<server>.<tool>` (§13.6) so an operator writes
//! `match_tool = "crm_pg.pg_select"` and cannot accidentally catch a
//! same-named DuDuClaw tool.
//!
//! ## Everything else is opaque
//!
//! `initialize`, `tools/list`, notifications, upstream→client requests
//! (sampling / roots) and **any line that is not parseable JSON** are
//! forwarded byte-for-byte. The proxy is a pass-through first and a redactor
//! second: a protocol feature it does not understand must never be lost.
//!
//! ## Fail-closed
//!
//! [`McpRedactionLayer::try_init`] has exactly the same three outcomes as in
//! `mcp-server`: `Ok(None)` ⇒ redaction disabled, pure pass-through (zero
//! overhead); `Ok(Some(_))` ⇒ redact; `Err(_)` ⇒ the operator asked for
//! redaction and it could not be built, so the proxy refuses to start
//! (non-zero exit) rather than quietly forwarding PII.
//!
//! ## Upstream environment
//!
//! The original `.mcp.json` `env` map for the wrapped server is handed over in
//! the **environment variable** [`PROXY_UPSTREAM_ENV_VAR`] as a JSON object
//! (`{"PGPASSWORD":"…"}`), not as `--env K=V` argv flags: on Linux
//! `/proc/<pid>/cmdline` is world-readable while `/proc/<pid>/environ` is
//! owner-only, and this repo already avoids argv for secrets (BE-C1, the
//! `--system-prompt-file` temp-file pattern). The upstream child inherits this
//! process's environment minus [`PROXY_PRIVATE_ENV`] (the DuDuClaw-internal
//! identity/credential names the rewritten `.mcp.json` entry injects for the
//! proxy itself) plus that map — i.e. exactly the environment the upstream
//! would have received had the Claude CLI launched it directly.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use duduclaw_core::error::{DuDuClawError, Result};
use duduclaw_redaction::EgressDecision;

use crate::mcp_redaction::{
    McpRedactionLayer, decide_tool_args_with, egress_deny_response, redact_tool_result_with,
};
use duduclaw_gateway::third_party_tools::{DispatchPermit, ThirdPartyGate};

/// Env var carrying the upstream server's `.mcp.json` `env` map, JSON-encoded.
/// Written by the gateway's config rewrite, consumed (and removed) here.
pub const PROXY_UPSTREAM_ENV_VAR: &str = "DUDUCLAW_MCP_PROXY_ENV";

/// Env var naming an owner-only file holding the same JSON map, read only
/// when [`PROXY_UPSTREAM_ENV_VAR`] is absent. The Codex runtime uses it
/// because its server definitions travel as `-c` overrides in `argv`
/// (2026-10-19). Must match
/// `duduclaw_core::mcp_proxy_rewrite::PROXY_UPSTREAM_ENV_FILE_VAR`.
pub const PROXY_UPSTREAM_ENV_FILE_VAR: &str = "DUDUCLAW_MCP_PROXY_ENV_FILE";

/// Env var naming the per-spawn directory a `--spawn-scoped` proxy reads its
/// upstream env from (Grok; 2026-10-20). See
/// [`crate::mcp_proxy_spawn_env`].
pub use crate::mcp_proxy_spawn_env::PROXY_UPSTREAM_ENV_DIR_VAR;

/// DuDuClaw-internal names the rewritten `.mcp.json` entry sets **for the
/// proxy process** and which must not be handed down to the third-party
/// upstream server. Everything else is inherited, so the upstream sees the
/// same environment the Claude CLI would have given it.
pub const PROXY_PRIVATE_ENV: &[&str] = &[
    PROXY_UPSTREAM_ENV_VAR,
    PROXY_UPSTREAM_ENV_FILE_VAR,
    PROXY_UPSTREAM_ENV_DIR_VAR,
    "DUDUCLAW_HOME",
    "DUDUCLAW_PORT",
    "DUDUCLAW_INSTANCE",
    "DUDUCLAW_AGENT_ID",
    "DUDUCLAW_AGENT_TOKEN",
    // RM-166 round 2: inherited from the Claude CLI env; hook-only proof.
    duduclaw_core::identity_token::ENV_HOOK_TOKEN,
    "DUDUCLAW_MCP_API_KEY",
    "DUDUCLAW_MCP_ALLOW_UNAUTHENTICATED",
    "DUDUCLAW_REDACTION_SCOPES",
    "DUDUCLAW_TURN_ID",
    "DUDUCLAW_EGRESS_TURN_ID",
    "DUDUCLAW_SESSION_ID",
    "DUDUCLAW_TURN_USER_MESSAGE_SEQ",
    "DUDUCLAW_TURN_USER_MESSAGE_AT",
    "DUDUCLAW_DISPATCH_SESSION",
    "DUDUCLAW_DISPATCH_RUN_ID",
    "DUDUCLAW_UPSTREAM_UNKNOWN",
    "DUDUCLAW_ON_BEHALF_OF",
    "DUDUCLAW_TASK_ID",
    duduclaw_core::identity_token::ENV_DELEGATION_AUDIT_TOKEN,
    duduclaw_core::identity_token::ENV_DELEGATION_CONTEXT,
    duduclaw_core::ENV_DELEGATION_SENDER,
    duduclaw_core::ENV_DELEGATION_ORIGIN,
    duduclaw_core::ENV_DELEGATION_DEPTH,

];

fn is_private_upstream_env(name: &str) -> bool {
    duduclaw_core::mcp_proxy_rewrite::is_proxy_private_env_key(name)
        || PROXY_PRIVATE_ENV.iter().any(|private| private.eq_ignore_ascii_case(name))
}

// ── Pure frame helpers (unit-tested without any process) ────────────────────

/// Parse one newline-delimited frame. `None` ⇒ the line is **not** JSON and
/// must be forwarded verbatim (§13.6: 非 JSON 行原樣轉發).
pub fn parse_frame(line: &str) -> Option<Value> {
    serde_json::from_str::<Value>(line).ok()
}

/// Extract `(id, tool_name, arguments)` from a `tools/call` request.
///
/// Returns `None` for every other method, for notifications (no `id`), and
/// for malformed `params`. The proxy loop refuses malformed tool calls;
/// other protocol traffic retains its passthrough behavior.
pub fn tool_call_of(frame: &Value) -> Option<(Value, String, Value)> {
    if frame.get("method").and_then(|m| m.as_str()) != Some("tools/call") {
        return None;
    }
    let id = frame.get("id")?;
    if id.is_null() {
        return None;
    }
    let params = frame.get("params")?;
    let name = params.get("name").and_then(|n| n.as_str())?.to_string();
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    Some((id.clone(), name, args))
}

/// Canonical bookkeeping key for a JSON-RPC id. JSON-RPC allows numbers and
/// strings; both are kept distinct (`7` vs `"7"`) by prefixing the kind, so a
/// server that answers string ids cannot collide with a client using numbers.
/// Numbers are normalised by value: `1`, `1.0` and `-0.0`/`0` share a key, so
/// a peer cannot dodge bookkeeping by re-spelling an id.
pub fn id_key(id: &Value) -> Option<String> {
    match id {
        Value::Number(n) => Some(format!("n:{}", numeric_id_key(n))),
        Value::String(s) => Some(format!("s:{s}")),
        _ => None,
    }
}

fn numeric_id_key(n: &serde_json::Number) -> String {
    if let Some(i) = n.as_i64() { return i.to_string(); }
    if let Some(u) = n.as_u64() { return u.to_string(); }
    // Integral floats within f64's exact-integer range map to the integer key.
    match n.as_f64() {
        Some(f) if f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_992.0 => (f as i64).to_string(),
        _ => n.to_string(),
    }
}

/// `true` when the frame is a *response* (carries `result` or `error`) rather
/// than a request or notification.
pub fn is_response(frame: &Value) -> bool {
    frame.get("result").is_some() || frame.get("error").is_some()
}

/// `<server>.<tool>` — the namespaced name rules match on (§13.6).
pub fn namespaced_tool(server: &str, tool: &str) -> String {
    format!("{server}.{tool}")
}

/// Return a **new** request frame with `params.arguments` replaced by
/// `args` (immutability convention 1 of `CLAUDE.md`'s coding style: build a
/// copy, never mutate the caller's value in place).
///
/// A frame whose `params` is not an object is returned unchanged — there is
/// nothing to restore into, and dropping the frame would be worse.
pub fn with_restored_args(frame: &Value, args: Value) -> Value {
    let mut out = frame.clone();
    match out.get_mut("params").and_then(|p| p.as_object_mut()) {
        Some(params) => {
            params.insert("arguments".to_string(), args);
            out
        }
        None => out,
    }
}

/// In-flight `tools/call` requests, keyed by [`id_key`], so the response can
/// be redacted with the call's own `(tool, arguments)` context.
const MAX_PENDING_CALLS: usize = 512;
const PENDING_CALL_TTL: Duration = Duration::from_secs(300);
const MAX_ACTIVE_CALLS: usize = 512;
const CORRELATION_PREFIX: &str = "duduclaw-proxy:";

/// Presentation-only correlation, independent of redaction and authorization.
/// Bound both the number of entries and the stored labels; discard oldest first.
#[derive(Default)]
struct ToolNames(VecDeque<(String, String)>);

impl ToolNames {
    fn record(&mut self, server: &str, frame: &Value) {
        if frame.get("method").and_then(Value::as_str) != Some("tools/call") { return; }
        let Some(key) = frame.get("id").and_then(id_key).filter(|k| k.len() <= 258) else { return; };
        let Some(tool) = frame.pointer("/params/name").and_then(Value::as_str) else { return; };
        self.0.retain(|(id, _)| id != &key);
        if self.0.len() >= MAX_PENDING_CALLS { self.0.pop_front(); }
        self.0.push_back((key, duduclaw_core::truncate_chars(&namespaced_tool(server, tool), 200)));
    }

    fn take(&mut self, frame: &Value) -> Option<String> {
        if !is_response(frame) { return None; }
        let key = frame.get("id").and_then(id_key)?;
        let index = self.0.iter().position(|(id, _)| id == &key)?;
        self.0.remove(index).map(|(_, tool)| tool)
    }
}

#[derive(Debug)]
struct PendingContext {
    tool: String,
    args: Value,
    generation: String,
    deadline: Instant,
}

#[derive(Debug, Default)]
pub struct PendingCalls {
    inner: HashMap<String, PendingContext>,
}

impl PendingCalls {
    pub fn new() -> Self {
        Self::default()
    }

    /// Never replace a live call's redaction context with a duplicate ID.
    pub fn insert(&mut self, id: &Value, tool: String, args: Value) -> std::result::Result<String, &'static str> {
        let key = id_key(id).filter(|k| k.len() <= 258)
            .ok_or("工具呼叫的識別碼無效，已拒絕。")?;
        let now = Instant::now();
        self.inner.retain(|_, entry| entry.deadline > now);
        if self.inner.contains_key(&key) {
            return Err("工具呼叫的識別碼重複，請等候原呼叫結束後再試。");
        }
        if self.inner.len() >= MAX_PENDING_CALLS {
            return Err("等候中的工具呼叫已達上限，請稍後再試。");
        }
        let generation = uuid::Uuid::new_v4().to_string();
        self.inner.insert(key, PendingContext {
            tool, args, generation: generation.clone(), deadline: now + PENDING_CALL_TTL,
        });
        Ok(generation)
    }

    pub fn take(&mut self, id: &Value) -> Option<(String, Value)> {
        let entry = self.inner.remove(&id_key(id)?)?;
        (entry.deadline > Instant::now()).then_some((entry.tool, entry.args))
    }

    fn remove_generation(&mut self, id: &Value, generation: &str) -> Option<PendingContext> {
        let key = id_key(id)?;
        if self.inner.get(&key).is_some_and(|entry| entry.generation == generation) {
            self.inner.remove(&key)
        } else { None }
    }

    pub fn len(&self) -> usize { self.inner.len() }
    pub fn is_empty(&self) -> bool { self.inner.is_empty() }
}

/// Longest serialized client request id the monitored proxy tracks.
const MAX_TRACKED_ID_BYTES: usize = 256;
const TRACK_REFUSED_FULL: &str = "等候中的請求已達上限，請稍後再試。";
const TRACK_REFUSED_DUPLICATE: &str = "請求識別碼重複，請等候原請求結束後再試。";
const TRACK_REFUSED_ID: &str = "請求識別碼無效或過長，已拒絕此請求。";

/// Client requests still awaiting an answer, so a lost upstream fails exactly
/// the unanswered ones. Keys are normalised [`id_key`]s; the stored value is
/// the client's ORIGINAL id, echoed back verbatim. Bounded by
/// [`MAX_PENDING_CALLS`]; a refused request is answered locally and never
/// tears the session down. A refusal of a request this tracker did NOT
/// register is queued with `settles: false` and never reaches
/// [`Self::answered`] (see [`client_frame_written`]), so it cannot settle a
/// live request that shares its id.
#[derive(Debug, Default)]
struct RequestTracker {
    live: HashMap<String, (Value, bool)>,
}

impl RequestTracker {
    fn track(&mut self, id: &Value, initialize: bool) -> std::result::Result<(), &'static str> {
        let key = id_key(id).ok_or(TRACK_REFUSED_ID)?;
        if serde_json::to_string(id).map_or(true, |s| s.len() > MAX_TRACKED_ID_BYTES) {
            return Err(TRACK_REFUSED_ID);
        }
        if self.live.contains_key(&key) {
            return Err(TRACK_REFUSED_DUPLICATE);
        }
        if self.live.len() >= MAX_PENDING_CALLS {
            return Err(TRACK_REFUSED_FULL);
        }
        self.live.insert(key, (id.clone(), initialize));
        Ok(())
    }

    /// A settling response passed to the client. `Some(initialize)` when it
    /// answered a tracked request; a second answer for the same id is a no-op.
    fn answered(&mut self, key: &str) -> Option<bool> {
        self.live.remove(key).map(|(_, initialize)| initialize)
    }

    /// `notifications/cancelled`: the request may never be answered.
    fn cancel(&mut self, request_id: &Value) {
        if let Some(key) = id_key(request_id) { self.live.remove(&key); }
    }

    fn is_empty(&self) -> bool { self.live.is_empty() }

    fn drain(&mut self) -> Vec<Value> {
        self.live.drain().map(|(_, (id, _))| id).collect()
    }
}

/// The client writer's bookkeeping for one frame it is about to write.
/// `settles` is false for a local refusal of a request the tracker did not
/// register (duplicate id, tracker full, oversized id, or a frame that is not
/// a tracked request): such a frame answers only itself and never touches the
/// tracker. Returns true when the frame successfully answered a tracked
/// `initialize`.
fn client_frame_written(requests: &Mutex<RequestTracker>, line: &str, settles: bool) -> bool {
    if !settles { return false; }
    let Some(frame) = parse_frame(line).filter(is_response) else { return false };
    let Some(key) = frame.get("id").and_then(id_key) else { return false };
    let init = requests.lock().ok().and_then(|mut r| r.answered(&key));
    init == Some(true) && frame.get("result").is_some() && frame.get("error").is_none()
}

/// One frame for the client. Every producer shares ONE FIFO channel, so two
/// answers carrying the same wire id reach the client in the order they were
/// produced. `settles` as for [`client_frame_written`].
struct ClientFrame {
    line: String,
    settles: bool,
}

type ClientTx = mpsc::UnboundedSender<ClientFrame>;

/// The sole writer of the client stream: frames strictly in arrival order,
/// each settling the tracker as it is written. Stops when every sender is gone
/// or a write fails, and hands `out` back so final error frames follow every
/// queued frame on the same stream.
async fn write_client_frames<W: AsyncWrite + Unpin>(
    mut rx: mpsc::UnboundedReceiver<ClientFrame>,
    mut out: W,
    requests: &Mutex<RequestTracker>,
    initialized: &std::sync::atomic::AtomicBool,
) -> W {
    while let Some(ClientFrame { mut line, settles }) = rx.recv().await {
        if client_frame_written(requests, &line, settles) {
            initialized.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        line.push('\n');
        if out.write_all(line.as_bytes()).await.is_err() {
            break;
        }
        if out.flush().await.is_err() {
            break;
        }
    }
    out
}

/// Owns the slot until the upstream write completes. Every local refusal, cancellation,
/// parse error or failed write drops it without touching a newer call.
struct PendingSlot {
    pending: Arc<Mutex<PendingCalls>>,
    id: Value,
    generation: String,
    armed: bool,
}

impl Drop for PendingSlot {
    fn drop(&mut self) {
        if self.armed {
            if let Ok(mut pending) = self.pending.lock() {
                pending.remove_generation(&self.id, &self.generation);
            }
        }
    }
}

struct PreparedFrame {
    line: String,
    slot: Option<PendingSlot>,
}

impl PreparedFrame {
    fn queued(self, permit: Option<DispatchPermit>) -> QueuedFrame {
        QueuedFrame { line: self.line, permit, slot: self.slot }
    }
}

struct QueuedFrame {
    line: String,
    permit: Option<DispatchPermit>,
    slot: Option<PendingSlot>,
}

impl QueuedFrame {
    fn dispatch_allowed(&self) -> bool {
        self.permit.as_ref().is_none_or(DispatchPermit::is_live)
    }

    fn forwarded(&mut self) {
        if let Some(slot) = &mut self.slot { slot.armed = false; }
    }
}

// A fresh wire ID makes expired responses distinguishable from unrelated
// protocol traffic and prevents an old response from consuming a reused ID.
fn wire_id(id: &Value, generation: &str) -> Value {
    Value::String(format!("{CORRELATION_PREFIX}{generation}:{id}"))
}

fn correlation(id: &Value) -> Option<(Value, String)> {
    let encoded = id.as_str()?.strip_prefix(CORRELATION_PREFIX)?;
    let (generation, original) = encoded.split_once(':')?;
    uuid::Uuid::parse_str(generation).ok()?;
    let original: Value = serde_json::from_str(original).ok()?;
    id_key(&original)?;
    Some((original, generation.into()))
}

/// Reap without waiting; returning false never queues another held call.
fn call_capacity(held: &mut tokio::task::JoinSet<()>) -> bool {
    while held.try_join_next().is_some() {}
    held.len() < MAX_ACTIVE_CALLS
}

/// Split the upstream environment: this process's env minus
/// [`PROXY_PRIVATE_ENV`], with the JSON map from [`PROXY_UPSTREAM_ENV_VAR`]
/// layered on top.
///
/// Private host credentials/metadata are excluded from both sources, with
/// case-insensitive matching for Windows environment semantics. Production
/// resolves the declared map first and checks unresolved values before spawn.
pub fn upstream_env(
    inherited: impl IntoIterator<Item = (String, String)>,
    encoded: Option<&str>,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = inherited
        .into_iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case(duduclaw_core::run_credential::ENV_RUN_CREDENTIAL)
            || k.eq_ignore_ascii_case(duduclaw_core::run_credential::ENV_IDENTITY_ENDPOINT)
            || k.eq_ignore_ascii_case(duduclaw_core::run_credential::ENV_IDENTITY_SERVER)
            || !is_private_upstream_env(k))
        .collect();

    let declared: Vec<(String, String)> = encoded
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|v| v.as_object().cloned())
        .map(|map| {
            map.into_iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k, s.to_string())))
                .collect()
        })
        .unwrap_or_default();

    for (k, v) in declared {
        if is_private_upstream_env(&k) { continue; }
        match out.iter_mut().find(|(ek, _)| *ek == k) {
            Some(slot) => slot.1 = v,
            None => out.push((k, v)),
        }
    }
    out
}

/// The upstream env blob: the inline [`PROXY_UPSTREAM_ENV_VAR`] value when
/// set, otherwise the contents of the file [`PROXY_UPSTREAM_ENV_FILE_VAR`]
/// names. An unreadable file refuses startup: it may contain required refs.
pub fn upstream_env_blob(
    inline: Option<String>,
    file: Option<String>,
    server: &str,
) -> std::result::Result<Option<String>, String> {
    if inline.is_some() {
        return Ok(inline);
    }
    let Some(path) = file else { return Ok(None) };
    if path.trim().is_empty() {
        return Err(format!("MCP server '{server}': upstream env file is missing"));
    }
    std::fs::read_to_string(&path)
        .map(Some)
        .map_err(|_| format!("MCP server '{server}': upstream env file is unreadable"))
}

pub(crate) const STARTUP_REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const STARTUP_REQUEST_MAX_BYTES: u64 = 64 * 1024;

/// Answer the client's first request with a real MCP error on startup failure.
/// The message is constructed from server/env names only, never credential data.
async fn startup_error_frame<R: std::io::Read + Send + 'static, W: AsyncWrite + Unpin>(
    input: R, output: &mut W, message: &str,
    reason: Option<duduclaw_core::mcp_start_status::ReasonCode>,
    wait: Duration,
) {
    // Tokio stdin uses its blocking pool, whose shutdown waits for an in-flight
    // read even after a timeout. Detach a dedicated OS thread instead: this is
    // only used on terminal refusal paths, so no later reader needs this input.
    let (tx, rx) = tokio::sync::oneshot::channel();
    let reader = std::thread::Builder::new().name("mcp-startup-refusal".into()).spawn(move || {
        use std::io::BufRead;
        let mut input = std::io::BufReader::new(input.take(STARTUP_REQUEST_MAX_BYTES));
        let mut line = String::new();
        let line = match input.read_line(&mut line) {
            Ok(0) | Err(_) => None,
            // A full buffer without a delimiter may be a truncated request.
            Ok(n) if n as u64 == STARTUP_REQUEST_MAX_BYTES && !line.ends_with('\n') => None,
            Ok(_) => Some(line),
        };
        let _ = tx.send(line);
    });
    let Ok(reader) = reader else { return };
    drop(reader);
    if let Ok(Ok(Some(line))) = tokio::time::timeout(wait, rx).await {
        if let Ok(frame) = serde_json::from_str::<Value>(&line) {
            if let Some(id) = frame.get("id") {
                let _ = write_line(output, &startup_refusal_frame(id, message, reason)).await;
            }
        }
    }
}

fn startup_refusal_frame(id: &Value, message: &str,
    reason: Option<duduclaw_core::mcp_start_status::ReasonCode>) -> String {
    serde_json::json!({"jsonrpc":"2.0", "id":id,
        "error":{"code":-32001,"message":message,"data":{"reason_code":reason}}}).to_string()
}

// ── The proxy loop ──────────────────────────────────────────────────────────

/// The four streams the proxy sits between. Boxed (rather than generic) so
/// the loop can be driven by in-memory duplex pipes in unit tests and by real
/// stdio + a child process in production, from one code path.
pub struct ProxyIo {
    pub client_in: Box<dyn AsyncRead + Unpin + Send>,
    pub client_out: Box<dyn AsyncWrite + Unpin + Send>,
    pub upstream_in: Box<dyn AsyncWrite + Unpin + Send>,
    pub upstream_out: Box<dyn AsyncRead + Unpin + Send>,
}

/// Drive the bidirectional pass-through until both directions are done.
///
/// `layer` `None` ⇒ pure pass-through (redaction disabled).
pub async fn run_proxy_io(
    server: &str,
    layer: Option<Arc<McpRedactionLayer>>,
    io: ProxyIo,
) -> std::io::Result<()> {
    run_proxy_io_gated(server, layer, None, io).await
}

/// [`run_proxy_io`] with the third-party tool gate (2026-10-08,
/// `duduclaw_gateway::third_party_tools`): `tools/list` answers are filtered
/// and annotated, `tools/call` requests are refused or held for approval
/// before they reach the upstream. `gate` `None` ⇒ no gate (the upstream is
/// a remote bridge, which gates itself).
pub async fn run_proxy_io_gated(
    server: &str,
    layer: Option<Arc<McpRedactionLayer>>,
    gate: Option<Arc<ThirdPartyGate>>,
    io: ProxyIo,
) -> std::io::Result<()> {
    run_proxy_io_with_identity(server, layer, gate, io, None).await
}

// Production proxies revalidate before forwarding, including approval-held calls.
async fn run_proxy_io_with_identity(
    server: &str,
    layer: Option<Arc<McpRedactionLayer>>,
    gate: Option<Arc<ThirdPartyGate>>,
    io: ProxyIo,
    identity_home: Option<std::path::PathBuf>,
) -> std::io::Result<()> {
    run_proxy_io_monitored(server, layer, gate, io, identity_home, None).await
}

async fn run_proxy_io_monitored(
    server: &str,
    layer: Option<Arc<McpRedactionLayer>>,
    gate: Option<Arc<ThirdPartyGate>>,
    io: ProxyIo,
    identity_home: Option<std::path::PathBuf>,
    child: Option<duduclaw_core::execution_gate::RunControl>,
) -> std::io::Result<()> {
    let monitor = child.is_some();
    // Track every request, including generic requests and approval-held calls.
    let requests = Arc::new(Mutex::new(RequestTracker::default()));
    let initialized = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ProxyIo {
        client_in,
        client_out,
        mut upstream_in,
        upstream_out,
    } = io;

    // One writer owns `client_out`, because two producers write to it: the
    // upstream→client pump, and the answers the client→upstream pump gives
    // itself (redaction denials, refused tools). One FIFO channel keeps every
    // frame in production order; each frame states whether it settles.
    let (tx, rx) = mpsc::unbounded_channel::<ClientFrame>();
    let writer_requests = requests.clone();
    let writer_initialized = initialized.clone();
    let writer = tokio::spawn(async move {
        // Handed back so final error frames use the same client stream.
        write_client_frames(rx, client_out, &writer_requests, &writer_initialized).await
    });

    // One writer owns `upstream_in` too: a call held for approval is
    // forwarded later, from its own task.
    let pending = Arc::new(Mutex::new(PendingCalls::new()));
    let (up_tx, mut up_rx) = mpsc::unbounded_channel::<QueuedFrame>();
    let tool_names = Arc::new(Mutex::new(ToolNames::default()));
    let writer_tool_names = tool_names.clone();
    let writer_server = server.to_string();
    let writer_gate = gate.clone();
    let writer_pending = pending.clone();
    let writer_home = identity_home.clone();
    let writer_tx = tx.clone();
    let up_writer = tokio::spawn(async move {
        while let Some(mut frame) = up_rx.recv().await {
            // This final check covers initialize and queued frames too. Keep
            // the lease through the actual pipe write, not merely enqueue.
            let _registry_lease = match writer_gate.as_ref().map(|gate| gate.transport_lease()).transpose() {
                Ok(lease) => lease,
                Err(_) => break,
            };
            if writer_home.as_deref().is_some_and(|home|
                crate::mcp::caller_identity_verdict(home) == duduclaw_core::IdentityVerdict::Rejected)
            {
                if let Some(id) = parse_frame(&frame.line).and_then(|v| v.get("id").cloned()) {
                    let id = frame.slot.as_ref().map(|slot| slot.id.clone()).unwrap_or(id);
                    let _ = writer_tx.send(ClientFrame {
                        line: duduclaw_gateway::third_party_tools::refusal_frame(
                            &id, "MCP caller identity rejected: strict tokens required or identity policy/key unavailable",
                        ),
                        settles: true,
                    });
                }
                if let Some(gate) = &writer_gate { gate.close_pending(); }
                continue;
            }
            if let Some(request) = parse_frame(&frame.line) {
                if let Ok(mut names) = writer_tool_names.lock() { names.record(&writer_server, &request); }
            }
            if write_queued_frame(&mut upstream_in, &mut frame).await.is_err() {
                if let Ok(mut pending) = writer_pending.lock() { pending.inner.clear(); }
                if let Some(gate) = &writer_gate { gate.close_pending(); }
                break;
            }
        }
        // Dropping `upstream_in` closes the upstream's stdin.
    });

    let list_ids = Arc::new(std::sync::Mutex::new(std::collections::HashSet::<String>::new()));

    // ── upstream → client ────────────────────────────────────────────
    let mut up_task = {
        let pending = pending.clone();
        let layer = layer.clone();
        let gate = gate.clone();
        let list_ids = list_ids.clone();
        let tool_names = tool_names.clone();
        let tx = tx.clone();
        let server_label = server.to_string();
        tokio::spawn(async move {
            let mut lines = BufReader::new(upstream_out).lines();
            // `lines()` grows its buffer as needed — no fixed cap, so a large
            // tool result (a 4 MiB row dump) is never truncated mid-frame.
            while let Ok(Some(line)) = lines.next_line().await {
                if line.trim().is_empty() {
                    continue;
                }
                let out = match parse_frame(&line) {
                    // Non-JSON: opaque, forward verbatim.
                    None => line,
                    Some(mut frame) => {
                        let mut line = line;
                        let upstream_id = frame.get("id").cloned();
                        let tool = tool_names.lock().ok().and_then(|mut names| names.take(&frame));
                        let context = if layer.is_some() {
                            match response_context(&pending, &mut frame) {
                                Ok(context) => context,
                                Err(refusal) => {
                                    if tx.send(ClientFrame { line: refusal, settles: true }).is_err() { break; }
                                    continue;
                                }
                            }
                        } else { None };
                        if let Some(gate) = gate.as_ref() {
                            let client_id = frame.get("id").cloned();
                            // The gate correlates the unique upstream generation,
                            // including when a client ID has since been reused.
                            if context.is_some() {
                                if let Some(id) = upstream_id { frame["id"] = id; }
                            }
                            gate.observe_response(&mut frame).await;
                            if context.is_some() {
                                if let Some(id) = client_id { frame["id"] = id; }
                            }
                            line = frame.to_string();
                        }
                        let (frame, line) = filter_listing(gate.as_deref(), &list_ids, frame, line);
                        rewrite_upstream_frame(layer.as_deref(), &server_label, frame, line, context, tool.as_deref())
                    }
                };
                if tx.send(ClientFrame { line: out, settles: true }).is_err() {
                    break;
                }
            }
            if let Ok(mut pending) = pending.lock() { pending.inner.clear(); }
            if let Some(gate) = &gate { gate.close_pending(); }
        })
    };

    // ── client → upstream ────────────────────────────────────────────
    let mut held = tokio::task::JoinSet::new();
    let mut lines = BufReader::new(client_in).lines();
    let mut upstream_lost = false;
    let mut upstream_joined = false;
    loop {
        let line = tokio::select! {
            biased;
            line = lines.next_line() => match line {
                Ok(Some(line)) => line,
                _ => break,
            },
            _ = &mut up_task, if monitor => {
                upstream_joined = true;
                upstream_lost = true;
                break;
            }
            _ = async {
                match child.as_ref() {
                    Some(control) => { let _ = control.wait().await; }
                    None => std::future::pending::<()>().await,
                }
            }, if monitor => {
                // Drain responses already in the pipe before failing requests.
                upstream_joined = tokio::time::timeout(Duration::from_millis(100), &mut up_task).await.is_ok();
                upstream_lost = true;
                break;
            }
            completed = held.join_next(), if !held.is_empty() => {
                let _ = completed;
                continue;
            }
        };
        call_capacity(&mut held);
        if line.trim().is_empty() {
            continue;
        }
        let Some(frame) = parse_frame(&line) else {
            // Opaque line — forward verbatim.
            if up_tx.send(QueuedFrame { line, permit: None, slot: None }).is_err() {
                upstream_lost = monitor;
                break;
            }
            continue;
        };

        if monitor && frame.get("method").and_then(Value::as_str) == Some("notifications/cancelled") {
            // A cancelled request may never be answered: stop tracking it.
            if let Some(request_id) = frame.pointer("/params/requestId") {
                requests.lock().map_err(|_| std::io::ErrorKind::Other)?.cancel(request_id);
            }
        }
        let mut registered = false;
        if monitor && frame.get("method").is_some() {
            if let Some(id) = frame.get("id").filter(|id| id_key(id).is_some()) {
                let tracked = requests.lock().map_err(|_| std::io::ErrorKind::Other)?
                    .track(id, frame["method"] == "initialize");
                if let Err(reason) = tracked {
                    // Refuse only this request; the session and the upstream stay up.
                    // Untracked, so it must not settle a live request with this id.
                    let _ = tx.send(ClientFrame {
                        line: duduclaw_gateway::third_party_tools::refusal_frame(id, reason),
                        settles: false,
                    });
                    continue;
                }
                registered = true;
            }
        }
        // A local refusal settles the tracker only for a request it registered.
        let settles = registered;
        if identity_home.as_deref().is_some_and(|home|
            crate::mcp::caller_identity_verdict(home) == duduclaw_core::IdentityVerdict::Rejected)
        {
            if let Some(id) = frame.get("id") {
                let _ = tx.send(ClientFrame {
                    line: duduclaw_gateway::third_party_tools::refusal_frame(
                        id, "MCP caller identity rejected: strict tokens required or identity policy/key unavailable",
                    ),
                    settles,
                });
            }
            continue;
        }
        if !frame.is_object()
            || (frame.get("method").and_then(Value::as_str) == Some("tools/call")
                && tool_call_of(&frame).is_none())
        {
            let _ = tx.send(ClientFrame {
                line: duduclaw_gateway::third_party_tools::refusal_frame(
                    &frame.get("id").cloned().unwrap_or(Value::Null),
                    "Malformed tools/call cannot pass the egress gate.",
                ),
                settles,
            });
            continue;
        }
        if let Some(gate) = gate.as_ref() {
            if frame.get("method").and_then(|m| m.as_str()) == Some("tools/list")
                && let Some(k) = frame.get("id").and_then(id_key)
                && let Ok(mut ids) = list_ids.lock()
            {
                ids.insert(k);
            }
            if let Some((id, tool, _)) = tool_call_of(&frame) {
                if !call_capacity(&mut held) {
                    let _ = tx.send(ClientFrame {
                        line: duduclaw_gateway::third_party_tools::refusal_frame(
                            &id, "同時執行的工具呼叫已達上限，請稍後再試。",
                        ),
                        settles,
                    });
                    continue;
                }
                if matches!(gate.decide(&tool).1, duduclaw_core::ThirdPartyDecision::Block(_)) {
                    let msg = gate.check_call(&tool).await.err().unwrap_or_default();
                    let _ = tx.send(ClientFrame {
                        line: duduclaw_gateway::third_party_tools::refusal_frame(&id, &msg),
                        settles,
                    });
                    continue;
                }
                // Restore before approval so the card and digest describe the
                // exact upstream payload. Waiting must not stall other replies.
                let Some(payload) = prepare_upstream(server, layer.as_deref(), &pending, &tx, &frame, &line).await else { continue; };
                let effective: Value = match serde_json::from_str(&payload.line) { Ok(v) => v, Err(_) => continue };
                let args = effective["params"]["arguments"].clone();
                let gate_id = effective["id"].clone();
                let (gate, tx, up_tx) = (gate.clone(), tx.clone(), up_tx.clone());
                held.spawn(async move {
                    match gate.begin_call(&gate_id, &tool, &args).await {
                        Ok(call) => {
                            if up_tx.send(payload.queued(Some(call.dispatch_permit()))).is_ok() {
                                call.wait().await;
                            } else {
                                call.finish_empty().await;
                            }
                        }
                        Err(msg) => {
                            let _ = tx.send(ClientFrame {
                                line: duduclaw_gateway::third_party_tools::refusal_frame(&id, &msg),
                                settles: true,
                            });
                        }
                    }
                });
                continue;
            }
        }

        let Some(payload) = prepare_upstream(server, layer.as_deref(), &pending, &tx, &frame, &line).await
        else {
            continue;
        };
        if up_tx.send(payload.queued(None)).is_err() {
            upstream_lost = monitor;
            break;
        }
    }

    if upstream_lost {
        held.abort_all();
        while held.join_next().await.is_some() {}
        up_writer.abort();
        let _ = up_writer.await;
        if !upstream_joined { up_task.abort(); let _ = up_task.await; }
        if let Some(gate) = &gate { gate.close_pending(); }
        // Flush queued responses first so only unanswered IDs receive errors.
        drop(tx);
        let client_out = writer.await.ok();
        let starting = !initialized.load(std::sync::atomic::Ordering::SeqCst);
        let reason = duduclaw_core::mcp_start_status::ReasonCode::UpstreamIoUnavailable;
        if starting { report_startup_diagnostic(reason); }
        let none_tracked = requests.lock().map_err(|_| std::io::ErrorKind::Other)?.is_empty();
        if starting && monitor && none_tracked {
            // The upstream may die before the client's first request was read:
            // give that request a bounded chance to arrive so it gets the refusal.
            // One line is capped like `startup_error_frame`; overflow ⇒ no request.
            let mut reader = lines.into_inner();
            let _ = tokio::time::timeout(Duration::from_millis(500), async {
                use tokio::io::AsyncReadExt;
                const LIMIT: u64 = 65536;
                loop {
                    let mut bytes = Vec::new();
                    match (&mut reader).take(LIMIT).read_until(b'\n', &mut bytes).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                    if bytes.last() != Some(&b'\n') && bytes.len() as u64 >= LIMIT { break; }
                    let Some(frame) = std::str::from_utf8(&bytes).ok().and_then(parse_frame) else { continue };
                    if frame.get("method").is_none() { continue; }
                    let Some(id) = frame.get("id") else { continue };
                    if id_key(id).is_none() { continue; }
                    if let Ok(mut tracker) = requests.lock() { let _ = tracker.track(id, false); }
                    break;
                }
            }).await;
        }
        let outstanding = requests.lock().map_err(|_| std::io::ErrorKind::Other)?.drain();
        if let Some(mut output) = client_out {
            for id in outstanding {
                // Always carry the closed reason code, also after `initialize`,
                // so a probe reports the lost upstream rather than a protocol error.
                let frame = startup_refusal_frame(&id, "MCP upstream unavailable", Some(reason));
                write_line(&mut output, &frame).await?;
            }
        }
        return Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "MCP upstream unavailable"));
    }

    // Client hung up (or the pipe broke): let held calls finish (an
    // approval resolves or expires), close the upstream's stdin so it shuts
    // down, then drain whatever it still has to say.
    while held.join_next().await.is_some() {}
    drop(up_tx);
    let _ = up_writer.await;
    drop(tx);
    let _ = up_task.await;
    let _ = writer.await;
    Ok(())
}

/// Apply the redaction egress decision to one client frame and return the
/// line to send upstream, or `None` when the proxy answered it itself.
async fn prepare_upstream(
    server: &str,
    layer: Option<&McpRedactionLayer>,
    pending: &Arc<Mutex<PendingCalls>>,
    tx: &ClientTx,
    frame: &Value,
    line: &str,
) -> Option<PreparedFrame> {
    let (Some(layer), Some((id, tool, args))) = (layer, tool_call_of(frame)) else {
        // Propagate cancellation using the same wire ID as the tool request.
        if frame.get("method").and_then(Value::as_str) == Some("notifications/cancelled") {
            if let Some(id) = frame.pointer("/params/requestId") {
                if let Some(generation) = pending.lock().ok().and_then(|p| {
                    p.inner.get(&id_key(id)?).map(|entry| entry.generation.clone())
                }) {
                    let mut frame = frame.clone();
                    frame["params"]["requestId"] = wire_id(id, &generation);
                    return Some(PreparedFrame { line: frame.to_string(), slot: None });
                }
            }
        }
        return Some(PreparedFrame { line: line.into(), slot: None });
    };
    let ns = namespaced_tool(server, &tool);
    let restored = match decide_args(layer, &ns, &args) {
        ArgDecision::Deny { reason, tokens_seen } => {
            let _ = tx.send(ClientFrame {
                line: egress_deny_response(&id, &ns, &reason, tokens_seen).to_string(),
                settles: true,
            });
            return None;
        }
        ArgDecision::Forward(restored) => restored,
    };
    let effective_args = restored.clone().unwrap_or_else(|| args.clone());
    let generation = match pending.lock().map_err(|_| "工具呼叫狀態無法讀取，已拒絕。")
        .and_then(|mut p| p.insert(&id, ns, effective_args))
    {
        Ok(generation) => generation,
        Err(reason) => {
            let _ = tx.send(ClientFrame {
                line: duduclaw_gateway::third_party_tools::refusal_frame(&id, reason),
                settles: true,
            });
            return None;
        }
    };
    let mut frame = match restored {
        Some(args) => with_restored_args(frame, args),
        None => frame.clone(),
    };
    frame["id"] = wire_id(&id, &generation);
    Some(PreparedFrame {
        line: frame.to_string(),
        slot: Some(PendingSlot { pending: pending.clone(), id, generation, armed: true }),
    })
}

/// When `frame` answers a `tools/list` this proxy saw, let the gate hide the
/// tools the employee may not call and record annotations. Returns the frame
/// and the line to pass on.
fn filter_listing(
    gate: Option<&ThirdPartyGate>,
    list_ids: &std::sync::Mutex<std::collections::HashSet<String>>,
    mut frame: Value,
    line: String,
) -> (Value, String) {
    let Some(gate) = gate else { return (frame, line) };
    if !is_response(&frame) {
        return (frame, line);
    }
    let Some(k) = frame.get("id").and_then(id_key) else {
        return (frame, line);
    };
    let ours = list_ids.lock().map(|mut ids| ids.remove(&k)).unwrap_or(false);
    if !ours {
        return (frame, line);
    }
    match frame.get_mut("result") {
        Some(result) => {
            gate.filter_list_result(result);
            let line = frame.to_string();
            (frame, line)
        }
        None => (frame, line),
    }
}

/// What to do with a `tools/call`'s arguments.
enum ArgDecision {
    /// Forward; `Some(args)` when the tokens were restored to real values.
    Forward(Option<Value>),
    Deny {
        reason: String,
        tokens_seen: usize,
    },
}

fn decide_args(layer: &McpRedactionLayer, ns_tool: &str, args: &Value) -> ArgDecision {
    // Hot path: no token-shaped substring anywhere ⇒ nothing to decide.
    if !McpRedactionLayer::args_contain_tokens(args) {
        return ArgDecision::Forward(None);
    }
    match decide_tool_args_with(
        &layer.manager,
        ns_tool,
        args,
        &layer.agent_id,
        &layer.session_id,
        None, // Third-party proxy calls never restore user-supplied values.
    ) {
        EgressDecision::Allow { args, .. } => ArgDecision::Forward(Some(args)),
        EgressDecision::Passthrough(_) => ArgDecision::Forward(None),
        EgressDecision::Deny {
            reason,
            tokens_seen,
        } => ArgDecision::Deny {
            reason,
            tokens_seen,
        },
    }
}

/// Claim the redaction context before the gate's completion notification can
/// wake its waiter. Expired generations never consume a replacement call.
fn response_context(
    pending: &Arc<Mutex<PendingCalls>>, frame: &mut Value,
) -> std::result::Result<Option<PendingContext>, String> {
    if !is_response(frame) { return Ok(None); }
    let Some((id, generation)) = frame.get("id").and_then(correlation) else { return Ok(None); };
    frame["id"] = id.clone();
    let entry = pending.lock().ok().and_then(|mut p| p.remove_generation(&id, &generation));
    entry.filter(|entry| entry.deadline > Instant::now()).map(Some).ok_or_else(|| {
        duduclaw_gateway::third_party_tools::refusal_frame(
            &id, "工具回應已逾時或無法確認原呼叫，內容已扣留，請重新呼叫。",
        )
    })
}

fn withheld_upstream_error() -> Value {
    serde_json::json!({"code": -32008, "message": "Upstream error content withheld."})
}

/// Redact using the context claimed before observing terminal completion,
/// then (RM-130) give an error that carries no text a concrete reason.
///
/// Ordering: the caller has already run the gate's accounting
/// (`observe_response`) on `frame`, and redaction runs here first, so the
/// injected sentence never changes what either one saw. Its summary of
/// `structuredContent` uses only redacted string values (never keys or numbers); when redaction is
/// configured but no context was claimed, error payloads are withheld.
fn rewrite_upstream_frame(
    layer: Option<&McpRedactionLayer>,
    server: &str,
    mut frame: Value,
    original: String,
    context: Option<PendingContext>,
    tool_name: Option<&str>,
) -> String {
    // A frame with both `result` and `error` is a protocol violation.
    if duduclaw_core::is_malformed_frame(&frame) {
        let id = frame.get("id").cloned().unwrap_or(Value::Null);
        return duduclaw_gateway::third_party_tools::refusal_frame(
            &id, "上游 MCP 回應格式錯誤（同時含 result 與 error），內容已扣留。",
        );
    }
    if let Some(layer) = layer {
        if let Some(error) = frame.get_mut("error") {
            // Error data is arbitrary server content, including nested JSON.
            // Validate/redact/check the entire object, never just its message.
            let valid_context = context.as_ref().filter(|entry| entry.deadline > Instant::now());
            if let Some(entry) = valid_context {
                let source = duduclaw_redaction::Source::ToolResult { tool_name: entry.tool.clone() };
                let ctx = duduclaw_redaction::ToolContext { tool_name: &entry.tool, args: Some(&entry.args) };
                // A canary in an upstream error always withholds, including
                // audit-only configuration and values a rule would tokenize.
                match layer.manager.check_model_bound(error, &source, Some(&ctx),
                    &layer.agent_id, Some(&layer.session_id))
                {
                    Ok(check) if check.canary.is_empty() => {
                        redact_tool_result_with(&layer.manager, &entry.tool, error,
                            &layer.agent_id, &layer.session_id, Some(&entry.args));
                    }
                    _ => *error = withheld_upstream_error(),
                }
                if entry.deadline <= Instant::now() || !error.is_object()
                    || error.get("code").and_then(Value::as_i64).is_none()
                {
                    *error = withheld_upstream_error();
                }
            } else {
                *error = withheld_upstream_error();
            }
        }
    }
    let tool = context.as_ref().map(|entry| entry.tool.as_str()).or(tool_name).unwrap_or_default().to_string();
    let redacted_result = match (layer, context) {
        (Some(layer), Some(entry)) => match frame.get_mut("result") {
            Some(result) => {
                // The shared choke point checks the final whole result (including
                // structuredContent), even with tool-result redaction disabled.
                redact_tool_result_with(
                    &layer.manager,
                    &entry.tool,
                    result,
                    &layer.agent_id,
                    &layer.session_id,
                    Some(&entry.args),
                );
                true
            }
            None => false,
        },
        _ => {
            // Nothing redacted: forward verbatim unless an error lacks a reason.
            if !duduclaw_core::lacks_error_reason(&frame) {
                return if layer.is_some() && frame.get("error").is_some() { frame.to_string() } else { original };
            }
            false
        }
    };
    let detail = if layer.is_none() {
        duduclaw_core::ToolErrorDetail::Full
    } else if redacted_result {
        duduclaw_core::ToolErrorDetail::StringValues
    } else {
        duduclaw_core::ToolErrorDetail::CodeOnly
    };
    duduclaw_core::ensure_error_reason_with(&tool, Some(server), &mut frame, detail);
    frame.to_string()
}

async fn write_queued_frame<W: AsyncWrite + Unpin>(
    writer: &mut W, frame: &mut QueuedFrame,
) -> std::io::Result<bool> {
    // A queued call may have timed out or been canceled while an earlier
    // write stalled. The permit holds its lease across this write and flush.
    if !frame.dispatch_allowed() { return Ok(false); }
    if let Some(permit) = &mut frame.permit {
        // Mark before writing: cancellation or an error may leave a partial frame.
        permit.dispatched();
        tokio::select! {
            biased;
            _ = permit.cancelled() => {
                // The frame may be partially written. The caller must close
                // the pipe rather than send another frame after this error.
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted, "工具呼叫已取消或逾時，已停止傳送。",
                ));
            }
            result = write_line(writer, &frame.line) => result?,
        }
    } else {
        write_line(writer, &frame.line).await?;
    }
    frame.forwarded();
    Ok(true)
}

async fn write_line<W: AsyncWrite + Unpin>(w: &mut W, line: &str) -> std::io::Result<()> {
    let line = duduclaw_core::run_credential::redact(line);
    w.write_all(line.as_bytes()).await?;
    w.write_all(b"\n").await?;
    w.flush().await
}

/// Report only a fixed diagnostic. Identity verification is not repeated here:
/// its existing verdict deliberately does not expose which credential failed.
async fn report_startup_refusal<R: std::io::Read + Send + 'static>(
    reason: duduclaw_core::mcp_start_status::ReasonCode, input: R, wait: Duration,
) {
    // Only the gateway may attribute and persist a startup result. This process
    // reports solely to its own stdio peer; environment claims are not evidence.
    report_startup_diagnostic(reason);
    startup_error_frame(input, &mut tokio::io::stdout(),
        "MCP server startup refused", Some(reason), wait).await;
}

fn report_startup_diagnostic(reason: duduclaw_core::mcp_start_status::ReasonCode) {
    eprintln!("mcp-proxy startup_refused reason_code={}",
        serde_json::to_value(reason).expect("closed reason code").as_str().expect("string reason code"));
}

// ── Subcommand entry point ──────────────────────────────────────────────────

/// `duduclaw mcp-proxy --server <name> -- <cmd> [args…]`.
///
/// Returns the upstream's exit code so the caller can propagate it
/// (`std::process::exit`), matching what the Claude CLI would have observed
/// had it spawned the upstream directly.
pub async fn run_mcp_proxy(
    home_dir: &Path,
    server: &str,
    command: &str,
    args: &[String],
) -> Result<i32> {
    run_mcp_proxy_scoped(home_dir, server, command, args, false).await
}

/// The inherited half of a spawn-scoped upstream's environment: the
/// agent-CLI allowlist only.
pub fn scoped_inherited_env() -> Vec<(String, String)> {
    duduclaw_core::spawn_env::agent_cli_spawn_env_pairs()
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect()
}

/// [`run_mcp_proxy`] for an entry that may be `spawn_scoped` (written into a
/// persistent CLI config by the Grok runtime): its upstream
/// env comes only from the per-spawn directory, and without one the proxy
/// refuses before starting anything ([`crate::mcp_proxy_spawn_env`]).
pub async fn run_mcp_proxy_scoped(
    home_dir: &Path,
    server: &str,
    command: &str,
    args: &[String],
    spawn_scoped: bool,
) -> Result<i32> {
    run_mcp_proxy_scoped_with_startup_input(
        home_dir, server, command, args, spawn_scoped,
        std::io::stdin(), STARTUP_REQUEST_TIMEOUT,
    ).await
}

/// Inject only the refusal input; successful startup retains the normal stdio loop.
pub(crate) async fn run_mcp_proxy_scoped_with_startup_input<R: std::io::Read + Send + 'static>(
    home_dir: &Path,
    server: &str,
    command: &str,
    args: &[String],
    spawn_scoped: bool,
    startup_input: R,
    startup_timeout: Duration,
) -> Result<i32> {
    use duduclaw_core::mcp_start_status::ReasonCode;
    // Checked before anything else starts: a refused spawn-scoped proxy
    // launches no upstream and initialises nothing.
    let scoped_blob = if spawn_scoped {
        match crate::mcp_proxy_spawn_env::scoped_env_blob(
            std::env::var_os(PROXY_UPSTREAM_ENV_DIR_VAR),
            server,
        ) {
            Ok(blob) => Some(blob),
            Err(why) => {
                report_startup_refusal(ReasonCode::SpawnScopeUnavailable, startup_input, startup_timeout).await;
                return Err(DuDuClawError::Gateway(format!(
                    "mcp-proxy: MCP server '{server}' is not available here ({why})"
                )));
            }
        }
    } else {
        None
    };
    if server.trim().is_empty() {
        report_startup_refusal(ReasonCode::ServerMissing, startup_input, startup_timeout).await;
        return Err(DuDuClawError::Gateway(
            "mcp-proxy: --server must be a non-empty server name".to_string(),
        ));
    }
    if command.trim().is_empty() {
        report_startup_refusal(ReasonCode::CommandMissing, startup_input, startup_timeout).await;
        return Err(DuDuClawError::Gateway(
            "mcp-proxy: missing upstream command after `--`".to_string(),
        ));
    }

    let default_agent = crate::mcp::get_default_agent_for_proxy(home_dir).await;
    if default_agent == duduclaw_core::UNTRUSTED_AGENT_ID {
        report_startup_refusal(ReasonCode::IdentityRejected, startup_input, startup_timeout).await;
        return Err(DuDuClawError::Gateway(
            "MCP caller identity rejected: refusing to start the upstream proxy".into(),
        ));
    }

    // Authenticate secret-store reads before initializing other per-agent
    // services. No fallback/default identity may authorize secret resolution.
    let env_blob = match scoped_blob {
        Some(blob) => Ok(Some(blob)),
        None => upstream_env_blob(
            std::env::var(PROXY_UPSTREAM_ENV_VAR).ok(),
            std::env::var(PROXY_UPSTREAM_ENV_FILE_VAR).ok(),
            server,
        ),
    };
    let declared_env = match &env_blob {
        Ok(Some(blob)) => serde_json::from_str::<Value>(blob).ok(),
        Ok(None) => Some(serde_json::json!({})),
        Err(_) => None,
    };
    // A spawn-scoped proxy runs under a CLI (Grok) that hands
    // its MCP children its own environment, vendor keys included
    // (`XAI_API_KEY`, `GEMINI_API_KEY`). Its upstream starts from the
    // agent-CLI allowlist instead (PATH, HOME, locale, proxy, temp dir; never
    // a secret-shaped name) plus the declared env, the same base a server
    // gets under the Claude CLI or the tool loop.
    let inherited: Vec<(String, String)> = if spawn_scoped {
        scoped_inherited_env()
    } else {
        std::env::vars().collect()
    };
    let explicit_agent = std::env::var(duduclaw_core::ENV_AGENT_ID).ok();
    let explicit_token = std::env::var(duduclaw_core::ENV_AGENT_TOKEN).ok();
    let resolved = env_blob.and_then(|blob| {
        crate::mcp_proxy_spawn_env::resolve_declared_env(
            home_dir, explicit_agent.as_deref(), explicit_token.as_deref(), server, blob.as_deref(),
        )
    }).and_then(|blob| {
        let pairs = upstream_env(inherited, blob.as_deref());
        crate::mcp_proxy_spawn_env::reject_unresolved_env(server, &pairs)?;
        Ok(pairs)
    });
    let env_pairs = match resolved {
        Ok(pairs) => pairs,
        Err(message) => {
            report_startup_refusal(ReasonCode::EnvironmentRejected, startup_input, startup_timeout).await;
            return Err(DuDuClawError::Gateway(message));
        }
    };

    // Same three outcomes as `mcp-server` (§10.2): disabled ⇒ pass-through,
    // enabled ⇒ redact, broken ⇒ refuse to start.
    let layer = match McpRedactionLayer::try_init(home_dir, &default_agent) {
        Ok(opt) => {
            match opt.as_ref() {
                Some(l) => tracing::info!(
                    server = %server,
                    agent = %l.agent_id,
                    session = %l.session_id,
                    rules = l.manager.engine().rule_count(),
                    "mcp-proxy: redaction enabled"
                ),
                None => tracing::debug!(
                    server = %server,
                    "mcp-proxy: redaction disabled — pure pass-through"
                ),
            }
            opt.map(Arc::new)
        }
        Err(e) => {
            report_startup_refusal(ReasonCode::RedactionUnavailable, startup_input, startup_timeout).await;
            tracing::error!(
                server = %server,
                error = %e,
                "mcp-proxy: redaction is enabled but failed to initialise — refusing to proxy"
            );
            return Err(DuDuClawError::Gateway(format!(
                "redaction is enabled but failed to initialise; refusing to proxy MCP server '{server}' without it: {e}"
            )));
        }
    };

    // Third-party tool gate (2026-10-08). Not applied when the upstream is
    // DuDuClaw's own remote bridge, which gates the same tools itself (the
    // redaction rewrite wraps bridges; gating twice would ask twice).
    let upstream_is_bridge = std::env::current_exe().is_ok_and(|exe| {
        duduclaw_core::mcp_proxy_rewrite::is_remote_bridge_invocation(command, args, &exe)
    });
    let registry_lease = duduclaw_core::company_tools::authority::transport_lease(home_dir)
        .map_err(|e| DuDuClawError::Gateway(e.to_string()))?;
    let company_gate = ThirdPartyGate::new(home_dir, &default_agent, server, "proxy");
    let cwd = match declared_env.as_ref().ok_or_else(|| "missing declared environment".to_string())
        .and_then(|env| company_gate.upstream_cwd(command, args, env)) {
        Ok(cwd) => cwd,
        Err(error) => {
            report_startup_refusal(ReasonCode::IdentityRejected, startup_input, startup_timeout).await;
            return Err(DuDuClawError::Gateway(error));
        }
    };
    let gate = (!upstream_is_bridge).then(|| {
        Arc::new(company_gate)
    });

    let mut cmd = match upstream_command(command, args, env_pairs, upstream_is_bridge, cwd.as_ref()) {
        Ok(cmd) => cmd,
        Err(error) => {
            report_startup_refusal(ReasonCode::UpstreamSpawnFailed, startup_input, startup_timeout).await;
            return Err(DuDuClawError::Gateway(error.to_string()));
        }
    };

    let spawned = duduclaw_core::execution_gate::with_runtime(
        duduclaw_core::execution_gate::RuntimeKind::Registered(
            duduclaw_core::execution_gate::Text::new("third-party-mcp".into()).expect("constant runtime id")),
        duduclaw_core::execution_gate::spawn(&mut cmd,
            duduclaw_core::execution_gate::ExecutionClass::ThirdPartyMcp)).await;
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => {
            report_startup_refusal(ReasonCode::UpstreamSpawnFailed, startup_input, startup_timeout).await;
            return Err(DuDuClawError::Gateway(format!("mcp-proxy: failed to spawn upstream '{command}': {e}")));
        }
    };
    drop(cwd);
    drop(registry_lease);
    let upstream_in = match child.stdin.take() {
        Some(pipe) => pipe,
        None => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            report_startup_refusal(ReasonCode::UpstreamIoUnavailable, startup_input, startup_timeout).await;
            return Err(DuDuClawError::Gateway("mcp-proxy: upstream stdin unavailable".into()));
        }
    };
    let upstream_out = match child.stdout.take() {
        Some(pipe) => pipe,
        None => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            report_startup_refusal(ReasonCode::UpstreamIoUnavailable, startup_input, startup_timeout).await;
            return Err(DuDuClawError::Gateway("mcp-proxy: upstream stdout unavailable".into()));
        }
    };

    let io = ProxyIo {
        client_in: Box::new(tokio::io::stdin()),
        client_out: Box::new(tokio::io::stdout()),
        upstream_in: Box::new(upstream_in),
        upstream_out: Box::new(upstream_out),
    };

    let failed = run_proxy_io_monitored(server, layer, gate, io,
        Some(home_dir.to_path_buf()), Some(child.control())).await.is_err();
    if failed { let _ = child.kill().await; }

    let status = child.wait().await.map_err(|e| {
        DuDuClawError::Gateway(format!("mcp-proxy: waiting for upstream failed: {e}"))
    })?;
    Ok(if failed { 1 } else { status.code().unwrap_or(1) })
}

fn upstream_command(command: &str, args: &[String], env_pairs: Vec<(String, String)>, upstream_is_bridge: bool,
    cwd: Option<&duduclaw_core::company_tools::cwd::AuthorizedCwd>) -> std::io::Result<tokio::process::Command>
{
    let mut cmd = duduclaw_core::platform::async_command_for(command);
    cmd.args(args);
    if let Some(cwd) = cwd { cwd.apply(cmd.as_std_mut())?; }
    cmd.env_clear();
    cmd.envs(env_pairs);
    // The scoped (Grok) base deliberately omits private env. Restore the host
    // proof only for the exact native bridge, after removing all aliases from
    // the effective environment. External MCP servers never receive it.
    let run_env = [duduclaw_core::run_credential::ENV_RUN_CREDENTIAL,
        duduclaw_core::run_credential::ENV_IDENTITY_ENDPOINT,
        duduclaw_core::run_credential::ENV_IDENTITY_SERVER].into_iter()
        .filter_map(|key| std::env::var(key).ok().map(|value| (key.to_owned(), value)));
    apply_bridge_run_env(&mut cmd, upstream_is_bridge, run_env);
    if upstream_is_bridge {
        // This is this executable's exact remote-bridge subcommand, not an
        // external server. It needs host identity to sign its ledger calls.
        for key in ["DUDUCLAW_HOME", "DUDUCLAW_PORT", "DUDUCLAW_INSTANCE",
            duduclaw_core::ENV_AGENT_ID, duduclaw_core::ENV_AGENT_TOKEN,
            duduclaw_core::ENV_MCP_API_KEY, duduclaw_core::ENV_TRUST_TURN_ID,
            duduclaw_core::egress_guard::ENV_TURN_ALIAS,
            duduclaw_core::ENV_TASK_ID, duduclaw_core::ENV_ON_BEHALF_OF]
        {
            cmd.env_remove(key);
            if let Some(value) = std::env::var_os(key) { cmd.env(key, value); }
        }
    }

    cmd.stdin(std::process::Stdio::piped());
    cmd.stdout(std::process::Stdio::piped());
    // stderr is inherited so the upstream's diagnostics still reach the
    // Claude CLI's MCP log exactly as before.
    cmd.stderr(std::process::Stdio::inherit());
    cmd.kill_on_drop(true);

    Ok(cmd)
}

fn apply_bridge_run_env(cmd: &mut tokio::process::Command, is_bridge: bool,
    inherited: impl IntoIterator<Item = (String, String)>)
{
    use duduclaw_core::run_credential::{ENV_RUN_CREDENTIAL, ENV_IDENTITY_ENDPOINT, ENV_IDENTITY_SERVER, ENV_IDENTITY_URL};
    let names = [ENV_RUN_CREDENTIAL, ENV_IDENTITY_ENDPOINT, ENV_IDENTITY_SERVER, ENV_IDENTITY_URL];
    let aliases: Vec<_> = cmd.as_std().get_envs().filter(|(key, _)|
        names.iter().any(|name| key.to_string_lossy().eq_ignore_ascii_case(name)))
        .map(|(key, _)| key.to_owned()).collect();
    for key in aliases { cmd.env_remove(key); }
    if is_bridge {
        for (key, value) in inherited {
            if [ENV_RUN_CREDENTIAL, ENV_IDENTITY_ENDPOINT, ENV_IDENTITY_SERVER].contains(&key.as_str()) {
                cmd.env(key, value);
            }
        }
    }
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp_redaction::REDACTION_FAILED_PLACEHOLDER;
    use duduclaw_redaction::{
        ManagerPaths, RedactionConfig, RedactionManager, RestoreScope, RuleKind, RuleSpec,
    };
    use serde_json::json;
    use tokio::io::duplex;

    #[cfg(unix)]
    #[tokio::test]
    async fn migrated_common_commands_spawn_with_pinned_cwd() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("agents/alice");
        let bin = home.path().join("fixture-bin");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(dir.join("agent.toml"), "").unwrap();
        let definitions = json!({"mcpServers":{
            "npm":{"command":"npx","args":["-y","package"]},
            "py":{"command":"python","args":["-m","module"]},
            "js":{"command":"node","args":["server.js"]}
        }});
        std::fs::write(dir.join(".mcp.json"), definitions.to_string()).unwrap();
        // Local stand-ins report their actual cwd without invoking a package manager.
        for program in ["npx", "python", "node"] {
            let path = bin.join(program);
            std::fs::write(&path, "#!/bin/sh\npwd\n").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        assert_eq!(duduclaw_gateway::company_tools_migrate::initialize_on_boot(home.path()).registry_state,
            duduclaw_gateway::company_tools_migrate::RegistryState::Ok);
        for (server, def) in definitions["mcpServers"].as_object().unwrap() {
            let gate = ThirdPartyGate::new(home.path(), "alice", server, "proxy");
            let lease = gate.transport_lease().unwrap();
            let args: Vec<String> = serde_json::from_value(def["args"].clone()).unwrap();
            let program = def["command"].as_str().unwrap();
            let cwd = gate.upstream_cwd(program, &args, &json!({})).unwrap().unwrap();
            let mut command = upstream_command(program, &args,
                vec![("PATH".into(), bin.to_string_lossy().into_owned())], false, Some(&cwd)).unwrap();
            let output = command.output().await.unwrap();
            drop(lease);
            assert!(output.status.success());
            assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), dir.canonicalize().unwrap().to_str().unwrap());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_uses_registered_cwd() {
        let directory = tempfile::tempdir().unwrap();
        let definition = json!({"command":"/bin/pwd", "cwd":directory.path()});
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("agents/alice")).unwrap();
        let cwd = duduclaw_core::company_tools::fingerprint::spawn_cwd(home.path(), "alice", &definition).unwrap().unwrap();
        let mut command = upstream_command("/bin/pwd", &[], vec![], false, Some(&cwd)).unwrap();
        assert!(command.as_std().get_current_dir().is_none());
        let output = command.output().await.unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), cwd.fingerprint_path().to_str().unwrap());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn proxy_backend_keeps_cwd_handle_after_parent_symlink_swap() {
        let root = tempfile::tempdir().unwrap();
        let alice = root.path().join("agents/alice");
        let bob = root.path().join("agents/bob");
        let moved = root.path().join("agents/held");
        std::fs::create_dir_all(alice.join("work")).unwrap();
        std::fs::create_dir_all(bob.join("work")).unwrap();
        let script = root.path().join("fake-server.sh");
        std::fs::write(&script, "#!/bin/sh\npwd -P\n").unwrap();
        let definition = json!({"command":"/bin/sh", "cwd":alice.join("work")});
        let cwd = duduclaw_core::company_tools::fingerprint::spawn_cwd(root.path(), "alice", &definition).unwrap().unwrap();
        let mut command = upstream_command("/bin/sh", &[script.to_str().unwrap().into()], vec![], false, Some(&cwd)).unwrap();
        assert!(command.as_std().get_current_dir().is_none());
        std::fs::rename(&alice, &moved).unwrap();
        std::os::unix::fs::symlink(&bob, &alice).unwrap();
        let output = duduclaw_core::execution_gate::output(&mut command,
            duduclaw_core::execution_gate::ExecutionClass::ThirdPartyMcp).await.unwrap();
        drop(cwd);
        assert!(output.status.success());
        assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), moved.join("work").canonicalize().unwrap().to_str().unwrap());
    }

    #[tokio::test]
    async fn identity_guard_refuses_proxy_frames_before_forwarding() {
        let home = tempfile::tempdir().unwrap();
        // Missing grace must be strict even when false was requested.
        std::fs::write(home.path().join("config.toml"),
            "[delegation]\nrequire_identity_token = false\n").unwrap();
        let (client_out, mut client_read) = duplex(4096);
        let (upstream_in, mut upstream_read) = duplex(4096);
        let request: &[u8] = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"read\"}}\nopaque\n";
        run_proxy_io_with_identity("test", None, None, ProxyIo {
            client_in: Box::new(request),
            client_out: Box::new(client_out),
            upstream_in: Box::new(upstream_in),
            upstream_out: Box::new(tokio::io::empty()),
        }, Some(home.path().to_path_buf())).await.unwrap();
        let mut forwarded = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut upstream_read, &mut forwarded).await.unwrap();
        assert!(forwarded.is_empty());
        let mut reply = String::new();
        tokio::io::AsyncReadExt::read_to_string(&mut client_read, &mut reply).await.unwrap();
        assert!(reply.contains("MCP caller identity rejected"));
    }

    // ── pure frame classification ────────────────────────────────────

    #[test]
    fn non_json_lines_are_opaque() {
        assert!(parse_frame("not json at all").is_none());
        assert!(parse_frame("{\"unterminated\": ").is_none());
        assert!(parse_frame("{\"jsonrpc\":\"2.0\"}").is_some());
    }

    #[test]
    fn only_tools_call_requests_are_intercepted() {
        let call = json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": "pg_select", "arguments": {"table": "customers"}}
        });
        let (id, tool, args) = tool_call_of(&call).expect("a tools/call is intercepted");
        assert_eq!(id, json!(3));
        assert_eq!(tool, "pg_select");
        assert_eq!(args["table"], json!("customers"));

        // Everything else forwards untouched.
        assert!(tool_call_of(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})).is_none());
        assert!(tool_call_of(&json!({"jsonrpc":"2.0","id":1,"method":"initialize"})).is_none());
        assert!(
            tool_call_of(&json!({"jsonrpc":"2.0","method":"notifications/initialized"})).is_none()
        );
        // A tools/call with no id is a notification — nothing to answer.
        assert!(
            tool_call_of(&json!({"jsonrpc":"2.0","method":"tools/call","params":{"name":"x"}}))
                .is_none()
        );
    }

    #[test]
    fn tools_call_without_arguments_yields_an_empty_object() {
        let call = json!({"jsonrpc":"2.0","id":"a","method":"tools/call","params":{"name":"ping"}});
        let (_, _, args) = tool_call_of(&call).unwrap();
        assert_eq!(args, json!({}));
    }

    #[test]
    fn numeric_and_string_ids_never_collide() {
        assert_ne!(id_key(&json!(7)), id_key(&json!("7")));
        assert_eq!(id_key(&json!(7)).unwrap(), "n:7");
        assert_eq!(id_key(&json!("7")).unwrap(), "s:7");
        assert!(id_key(&Value::Null).is_none());
    }

    #[test]
    fn numeric_ids_normalise_by_value() {
        assert_eq!(id_key(&json!(1)), id_key(&json!(1.0)));
        assert_eq!(id_key(&json!(0)), id_key(&json!(-0.0)));
        assert_eq!(id_key(&json!(u64::MAX)).unwrap(), format!("n:{}", u64::MAX));
        assert_ne!(id_key(&json!(1)), id_key(&json!(1.5)));
        assert_ne!(id_key(&json!(1)), id_key(&json!("1")));
    }

    #[test]
    fn tracker_matches_respelled_numeric_ids_and_echoes_the_original() {
        let mut tracker = RequestTracker::default();
        tracker.track(&json!(1), true).unwrap();
        tracker.track(&json!(2), false).unwrap();
        // An upstream answering id `1` as `1.0` still clears the entry, so the
        // client never gets a second response for it at exit.
        assert_eq!(tracker.answered(&id_key(&json!(1.0)).unwrap()), Some(true));
        assert_eq!(tracker.drain(), vec![json!(2)]);
        // The final error frame echoes the client's original id spelling.
        tracker.track(&json!(3.0), false).unwrap();
        assert_eq!(tracker.drain(), vec![json!(3.0)]);
    }

    #[test]
    fn tracker_cancel_removes_and_full_map_refuses_one_request_only() {
        let mut tracker = RequestTracker::default();
        tracker.track(&json!(7), false).unwrap();
        tracker.cancel(&json!(7.0));
        assert!(tracker.is_empty(), "a cancelled request is no longer tracked");
        for i in 0..MAX_PENDING_CALLS { tracker.track(&json!(i), false).unwrap(); }
        assert_eq!(tracker.track(&json!("extra"), false), Err(TRACK_REFUSED_FULL));
        assert_eq!(tracker.live.len(), MAX_PENDING_CALLS, "the live requests stay tracked");
        // An answer for the refused id touches no live entry.
        assert_eq!(tracker.answered(&id_key(&json!("extra")).unwrap()), None);
        assert_eq!(tracker.live.len(), MAX_PENDING_CALLS);
        // Cancellation frees capacity for the next request.
        tracker.cancel(&json!(0));
        tracker.track(&json!("next"), false).unwrap();
    }

    #[test]
    fn tracker_duplicate_refusal_does_not_consume_the_live_entry() {
        let requests = Mutex::new(RequestTracker::default());
        requests.lock().unwrap().track(&json!(5), false).unwrap();
        let reason = requests.lock().unwrap().track(&json!(5.0), false).unwrap_err();
        assert_eq!(reason, TRACK_REFUSED_DUPLICATE);
        let refusal = duduclaw_gateway::third_party_tools::refusal_frame(&json!(5.0), reason);
        assert!(!client_frame_written(&requests, &refusal, false), "the local refusal");
        assert!(!requests.lock().unwrap().is_empty());
        let answer = json!({"jsonrpc": "2.0", "id": 5, "result": {}}).to_string();
        assert!(!client_frame_written(&requests, &answer, true), "the real answer");
        assert!(requests.lock().unwrap().is_empty());
    }

    #[test]
    fn orphaned_duplicate_refusals_never_settle_a_later_live_request() {
        let requests = Mutex::new(RequestTracker::default());
        for i in 0..MAX_PENDING_CALLS {
            requests.lock().unwrap().track(&json!(i), false).unwrap();
        }
        // The client stalls its stdout while duplicating every live id.
        let mut refusals = Vec::new();
        for i in 0..MAX_PENDING_CALLS {
            let id = json!(i);
            let reason = requests.lock().unwrap().track(&id, false).unwrap_err();
            assert_eq!(reason, TRACK_REFUSED_DUPLICATE);
            refusals.push(duduclaw_gateway::third_party_tools::refusal_frame(&id, reason));
        }
        requests.lock().unwrap().cancel(&json!(0));
        let fresh = json!("fresh");
        requests.lock().unwrap().track(&fresh, false).unwrap();
        let reason = requests.lock().unwrap().track(&fresh, false).unwrap_err();
        assert_eq!(reason, TRACK_REFUSED_DUPLICATE);
        refusals.push(duduclaw_gateway::third_party_tools::refusal_frame(&fresh, reason));
        // The client resumes reading: every local refusal passes the writer.
        for line in &refusals {
            assert!(!client_frame_written(&requests, line, false));
        }
        let outstanding = requests.lock().unwrap().drain();
        assert_eq!(outstanding.len(), MAX_PENDING_CALLS, "one final error per live id");
        assert!(outstanding.contains(&fresh), "the new request still gets its final error");
        assert!(!outstanding.contains(&json!(0)), "the cancelled request gets none");
    }

    #[test]
    fn stale_full_tracker_refusal_never_settles_a_resent_id() {
        let requests = Mutex::new(RequestTracker::default());
        for i in 0..MAX_PENDING_CALLS {
            requests.lock().unwrap().track(&json!(i), false).unwrap();
        }
        let x = json!("x");
        let reason = requests.lock().unwrap().track(&x, false).unwrap_err();
        assert_eq!(reason, TRACK_REFUSED_FULL);
        let stale = duduclaw_gateway::third_party_tools::refusal_frame(&x, reason);
        // A slot frees: the upstream answers request 0.
        let answer = json!({"jsonrpc": "2.0", "id": 0, "result": {}}).to_string();
        assert!(!client_frame_written(&requests, &answer, true));
        requests.lock().unwrap().track(&x, false).unwrap();
        // The stale refusal reaches the writer only now.
        assert!(!client_frame_written(&requests, &stale, false));
        let outstanding = requests.lock().unwrap().drain();
        assert_eq!(outstanding.len(), MAX_PENDING_CALLS);
        assert!(outstanding.contains(&x), "the re-sent request is still live");
        assert!(!outstanding.contains(&json!(0)), "an answered request gets no final error");
    }

    #[test]
    fn upstream_response_settles_a_live_id_exactly_once() {
        let requests = Mutex::new(RequestTracker::default());
        requests.lock().unwrap().track(&json!(1), true).unwrap();
        requests.lock().unwrap().track(&json!(2), false).unwrap();
        let answer = json!({"jsonrpc": "2.0", "id": 1.0, "result": {}}).to_string();
        assert!(client_frame_written(&requests, &answer, true), "the initialize answer");
        assert!(!client_frame_written(&requests, &answer, true), "a second answer is a no-op");
        assert_eq!(requests.lock().unwrap().live.len(), 1);
        // A gate refusal of a registered request settles it like a response.
        let refusal = duduclaw_gateway::third_party_tools::refusal_frame(&json!(2), "blocked");
        assert!(!client_frame_written(&requests, &refusal, true));
        assert!(requests.lock().unwrap().is_empty(), "no final error for answered ids");
    }

    #[tokio::test]
    async fn writer_keeps_a_stale_refusal_ahead_of_the_settling_response() {
        let requests = Mutex::new(RequestTracker::default());
        let initialized = std::sync::atomic::AtomicBool::new(false);
        let x = json!("x");
        // A "tracker full" refusal for X is queued while the client is stalled;
        // X is then re-sent, registered, and answered by the upstream.
        let stale = duduclaw_gateway::third_party_tools::refusal_frame(&x, TRACK_REFUSED_FULL);
        requests.lock().unwrap().track(&x, true).unwrap();
        let answer = json!({"jsonrpc": "2.0", "id": "x", "result": {}}).to_string();
        let (tx, rx) = mpsc::unbounded_channel();
        tx.send(ClientFrame { line: stale.clone(), settles: false }).unwrap();
        tx.send(ClientFrame { line: answer.clone(), settles: true }).unwrap();
        drop(tx);
        let out = write_client_frames(rx, Vec::new(), &requests, &initialized).await;
        assert_eq!(String::from_utf8(out).unwrap(), format!("{stale}\n{answer}\n"), "production order");
        assert!(requests.lock().unwrap().is_empty(), "the answer settled X");
        // Only the success answer can report the tracked `initialize`: the
        // stale refusal did not consume the live entry first.
        assert!(initialized.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn tracker_refuses_oversized_ids_without_tracking() {
        let mut tracker = RequestTracker::default();
        // Serialized with quotes: 258 bytes.
        let long = json!("x".repeat(MAX_TRACKED_ID_BYTES));
        assert_eq!(tracker.track(&long, false), Err(TRACK_REFUSED_ID));
        assert!(tracker.is_empty());
        tracker.track(&json!("x".repeat(MAX_TRACKED_ID_BYTES - 2)), false).unwrap();
        assert_eq!(tracker.drain().len(), 1);
    }

    #[test]
    fn responses_are_distinguished_from_requests() {
        assert!(is_response(&json!({"id": 1, "result": {}})));
        assert!(is_response(&json!({"id": 1, "error": {"code": -1}})));
        assert!(!is_response(&json!({"id": 1, "method": "roots/list"})));
    }

    #[test]
    fn pending_calls_bookkeeping_is_take_once() {
        let mut p = PendingCalls::new();
        p.insert(&json!(1), "fakepg.pg_select".into(), json!({"table": "t"})).unwrap();
        assert_eq!(p.len(), 1);
        let (tool, args) = p.take(&json!(1)).expect("first take wins");
        assert_eq!(tool, "fakepg.pg_select");
        assert_eq!(args["table"], json!("t"));
        assert!(p.take(&json!(1)).is_none(), "an id is only answered once");
        assert!(p.is_empty());
        // An id we never dispatched (tools/list response) is not ours.
        assert!(p.take(&json!(99)).is_none());
    }

    #[test]
    fn pending_calls_refuse_duplicates_without_changing_redaction_context() {
        let mut pending = PendingCalls::new();
        pending.insert(&json!(1), "fakepg.pg_select".into(), json!({"table":"private"})).unwrap();
        assert!(pending.insert(&json!(1), "fakepg.public".into(), json!({})).is_err());
        let (tool, args) = pending.take(&json!(1)).unwrap();
        assert_eq!(tool, "fakepg.pg_select");
        assert_eq!(args["table"], "private");
    }

    #[test]
    fn pending_calls_bound_capacity_expire_and_reject_invalid_ids() {
        let mut pending = PendingCalls::new();
        for id in 0..MAX_PENDING_CALLS {
            pending.insert(&json!(id), "fakepg.get".into(), json!({})).unwrap();
        }
        assert!(pending.insert(&json!(MAX_PENDING_CALLS), "fakepg.get".into(), json!({})).is_err());
        assert!(pending.insert(&json!({}), "fakepg.get".into(), json!({})).is_err());
        assert!(pending.insert(&json!("x".repeat(257)), "fakepg.get".into(), json!({})).is_err());
        let entry = pending.inner.get_mut(&id_key(&json!(0)).unwrap()).unwrap();
        assert!(entry.deadline <= Instant::now() + Duration::from_secs(300));
        entry.deadline = Instant::now();
        pending.insert(&json!(MAX_PENDING_CALLS), "fakepg.get".into(), json!({})).unwrap();
        assert_eq!(pending.len(), MAX_PENDING_CALLS);
        assert!(pending.take(&json!(0)).is_none());
    }

    #[tokio::test]
    async fn local_refusal_or_cancellation_drops_only_its_own_context() {
        let tmp = tempfile::tempdir().unwrap();
        let layer = layer_for(tmp.path());
        let pending = Arc::new(Mutex::new(PendingCalls::new()));
        let (tx, _rx) = mpsc::unbounded_channel();
        let frame = json!({"id":1, "method":"tools/call", "params":{"name":"pg_select", "arguments":{}}});
        let old = prepare_upstream("fakepg", Some(&layer), &pending, &tx, &frame, &frame.to_string()).await.unwrap();
        assert_eq!(pending.lock().unwrap().len(), 1);
        // Dropping a prepared call covers gate refusal, canceled approval,
        // failed parsing, and failed enqueue before upstream dispatch.
        drop(old);
        assert!(pending.lock().unwrap().is_empty());
        let old = prepare_upstream("fakepg", Some(&layer), &pending, &tx, &frame, &frame.to_string()).await.unwrap();
        pending.lock().unwrap().inner.get_mut("n:1").unwrap().deadline = Instant::now();
        let replacement = prepare_upstream("fakepg", Some(&layer), &pending, &tx, &frame, &frame.to_string()).await.unwrap();
        drop(old);
        assert_eq!(pending.lock().unwrap().len(), 1, "expired guard cannot remove a replacement");
        drop(replacement);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn duplicate_preparation_preserves_original_response_redaction() {
        let tmp = tempfile::tempdir().unwrap();
        let layer = layer_for(tmp.path());
        let pending = Arc::new(Mutex::new(PendingCalls::new()));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let original = json!({"id":1, "method":"tools/call", "params":{"name":"pg_select", "arguments":{}}});
        let first = prepare_upstream("fakepg", Some(&layer), &pending, &tx, &original, &original.to_string()).await.unwrap();
        let duplicate = json!({"id":1, "method":"tools/call", "params":{"name":"public", "arguments":{}}});
        assert!(prepare_upstream("fakepg", Some(&layer), &pending, &tx, &duplicate, &duplicate.to_string()).await.is_none());
        assert!(rx.recv().await.unwrap().line.contains("重複"));
        let sent: Value = serde_json::from_str(&first.line).unwrap();
        let mut response = json!({"id":sent["id"], "result":{"rows":[{"name":"王小明"}]}});
        let context = response_context(&pending, &mut response).unwrap();
        let out = rewrite_upstream_frame(Some(&layer), "fakepg", response, String::new(), context, None);
        assert!(!out.contains("王小明"), "{out}");
        assert!(out.contains("<REDACT:DB_FIELD:"), "{out}");
        assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["id"], 1);
    }

    fn reason_text(out: &str) -> String {
        let v: Value = serde_json::from_str(out).unwrap();
        v["result"]["content"].as_array().unwrap().iter()
            .filter_map(|b| b["text"].as_str()).collect()
    }

    #[test]
    fn rm130_tool_names_are_bounded_and_evict_oldest() {
        let mut names = ToolNames::default();
        for id in 0..=MAX_PENDING_CALLS {
            names.record("fakepg", &json!({"id":id,"method":"tools/call","params":{"name":"x".repeat(1000)}}));
        }
        assert_eq!(names.0.len(), MAX_PENDING_CALLS);
        assert!(names.take(&json!({"id":0,"result":{}})).is_none());
        assert_eq!(names.take(&json!({"id":1,"result":{}})).unwrap().chars().count(), 200);
        assert!(names.take(&json!({"id":1,"result":{}})).is_none());
        names.record("fakepg", &json!({"id":900,"method":"initialize"}));
        assert!(names.take(&json!({"id":900,"error":{}})).is_none());
    }

    #[tokio::test]
    async fn rm130_without_redaction_names_tool_and_generic_requests() {
        for method in ["tools/call", "initialize", "resources/read"] {
            let call = json!({"id":2,"method":method,"params":{"name":"pg_select","arguments":{}}}).to_string();
            let canned = json!({"error":{"code":-1,"message":""}});
            let (_, replies) = drive("fakepg", None, vec![call], Some(canned)).await;
            let reply: Value = serde_json::from_str(&replies[0]).unwrap();
            let text = reply["error"]["message"].as_str().unwrap();
            assert!(text.starts_with("Tool call failed and returned no error message."), "{text}");
            assert_eq!(text.contains("Tool: fakepg.pg_select."), method == "tools/call", "{text}");
        }
    }

    #[test]
    fn rm130_active_layer_summary_excludes_keys_and_numbers() {
        let tmp = tempfile::tempdir().unwrap();
        let layer = layer_for(tmp.path());
        let frame = json!({"id":1,"result":{"isError":true,"content":[],"structuredContent":{"王小明":{"phone":912345678}}}});
        let context = PendingContext { tool:"fakepg.pg_select".into(), args:json!({}), generation:String::new(), deadline:Instant::now() };
        let out = rewrite_upstream_frame(Some(&layer), "fakepg", frame, String::new(), Some(context), None);
        let text = reason_text(&out);
        assert!(!text.contains("王小明") && !text.contains("912345678"), "{text}");
    }

    #[test]
    fn rm130_frame_with_result_and_error_is_replaced_never_forwarded() {
        let tmp = tempfile::tempdir().unwrap();
        let layer = layer_for(tmp.path());
        let frame = json!({"jsonrpc":"2.0","id":9,
            "result":{"content":[{"type":"text","text":"ok"}]},
            "error":{"code":-1,"message":"","data":"LEAKED-SECRET"}});
        for layer in [Some(&layer), None] {
            let context = layer.map(|_| PendingContext { tool:"fakepg.pg_select".into(), args:json!({}), generation:String::new(), deadline:Instant::now() });
            let out = rewrite_upstream_frame(layer.map(|l| &**l), "fakepg", frame.clone(), frame.to_string(), context, None);
            assert!(!out.contains("LEAKED-SECRET") && !out.contains("\"ok\""), "{out}");
            let v: Value = serde_json::from_str(&out).unwrap();
            assert_eq!(v["id"], 9);
            assert!(v.get("error").is_some() && v.get("result").is_none(), "{out}");
        }
    }

    #[test]
    fn rm130_empty_is_error_without_layer_gets_reason_others_verbatim() {
        let empty = json!({"jsonrpc":"2.0","id":4,"result":{"isError":true,"content":[],"structuredContent":{"status":503}}});
        let out = rewrite_upstream_frame(None, "fakepg", empty.clone(), empty.to_string(), None, None);
        let text = reason_text(&out);
        assert!(text.contains("failed and returned no error message. Server: fakepg."), "{text}");
        assert!(text.contains("\"status\":503"), "{text}");
        // A non-empty error and a success are forwarded byte-for-byte.
        for frame in [
            json!({"id":5,"result":{"isError":true,"content":[{"type":"text","text":"boom"}]}}),
            json!({"id":6,"result":{"content":[]}}),
            json!({"id":7,"error":{"code":-1,"message":"kept"}}),
        ] {
            let original = format!("{frame} ");
            assert_eq!(rewrite_upstream_frame(None, "fakepg", frame, original.clone(), None, None), original);
        }
    }

    #[test]
    fn rm130_jsonrpc_error_with_empty_message_gets_reason() {
        let frame = json!({"jsonrpc":"2.0","id":8,"error":{"code":-32000,"message":"","data":"quota exceeded"}});
        let out: Value = serde_json::from_str(
            &rewrite_upstream_frame(None, "fakepg", frame.clone(), frame.to_string(), None, None),
        ).unwrap();
        let msg = out["error"]["message"].as_str().unwrap();
        assert!(msg.contains("Server: fakepg.") && msg.contains("-32000") && msg.contains("quota exceeded"), "{msg}");
        assert!(msg.contains("<untrusted_error_detail>"), "{msg}");

        // Without a claimed context, the entire error is withheld.
        let tmp = tempfile::tempdir().unwrap();
        let layer = layer_for(tmp.path());
        let frame = json!({"jsonrpc":"2.0","id":8,"error":{"code":-32000,"data":{"name":"王小明"}}});
        let out: Value = serde_json::from_str(
            &rewrite_upstream_frame(Some(&layer), "fakepg", frame.clone(), frame.to_string(), None, None),
        ).unwrap();
        let msg = out["error"]["message"].as_str().unwrap();
        assert_eq!(out["error"], withheld_upstream_error());
        assert!(!msg.contains("王小明"));
    }

    #[tokio::test]
    async fn rm130_reason_summary_passes_through_redaction() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = RedactionConfig::default();
        cfg.enabled = true;
        cfg.profiles = vec!["general".to_string()];
        cfg.rules.insert(
            "pg_structured".to_string(),
            RuleSpec {
                id: "pg_structured".into(),
                category: "DB_FIELD".into(),
                restore_scope: RestoreScope::Owner,
                priority: 70,
                cross_session_stable: false,
                apply_to_system_prompt: false,
                enabled: true,
                boundary: Default::default(),
                checksum: Default::default(),
                kind: RuleKind::JsonPath {
                    paths: vec!["$.structuredContent.rows[*].name".into()],
                    match_tool: Some("fakepg.pg_select".into()),
                    match_args: Default::default(),
                    match_result: Default::default(),
                    exclude_keys: Vec::new(),
                },
            },
        );
        let layer = Arc::new(McpRedactionLayer {
            manager: Arc::new(RedactionManager::open(cfg, ManagerPaths::under_home(tmp.path())).unwrap()),
            agent_id: "agnes".to_string(),
            session_id: "s1".to_string(),
        });
        let pending = Arc::new(Mutex::new(PendingCalls::new()));
        let (tx, _rx) = mpsc::unbounded_channel();
        let call = json!({"id":1, "method":"tools/call", "params":{"name":"pg_select", "arguments":{}}});
        let prepared = prepare_upstream("fakepg", Some(&layer), &pending, &tx, &call, &call.to_string()).await.unwrap();
        let sent: Value = serde_json::from_str(&prepared.line).unwrap();
        let mut response = json!({"id":sent["id"], "result":{
            "isError":true, "content":[], "structuredContent":{"rows":[{"name":"王小明"}]}}});
        let context = response_context(&pending, &mut response).unwrap();
        let out = rewrite_upstream_frame(Some(&layer), "fakepg", response, String::new(), context, None);
        let text = reason_text(&out);
        assert!(text.contains("Tool call failed and returned no error message. Tool: fakepg.pg_select."), "{text}");
        assert!(!out.contains("王小明"), "{out}");
        // The redacted value appears only inside the untrusted block, with
        // angle brackets escaped so the placeholder cannot forge markup.
        let (prose, rest) = text.split_once("<untrusted_error_detail>").expect("untrusted block");
        let (detail, _) = rest.split_once("</untrusted_error_detail>").expect("closed block");
        assert!(!prose.contains("REDACT"), "detail must not leak into host prose: {text}");
        assert!(detail.contains("&lt;REDACT:DB_FIELD:"), "summary is the escaped redacted value: {text}");
        assert!(!detail.contains("<REDACT"), "{text}");
    }

    #[test]
    fn expired_wire_response_is_withheld_and_cannot_take_reused_id() {
        let pending = Arc::new(Mutex::new(PendingCalls::new()));
        let old = pending.lock().unwrap().insert(&json!("same"), "fakepg.private".into(), json!({})).unwrap();
        pending.lock().unwrap().inner.get_mut("s:same").unwrap().deadline = Instant::now();
        let new = pending.lock().unwrap().insert(&json!("same"), "fakepg.public".into(), json!({})).unwrap();
        let mut response = json!({"id":wire_id(&json!("same"), &old), "result":{"secret":"private"}});
        let refusal = response_context(&pending, &mut response).unwrap_err();
        assert!(!refusal.contains("private"));
        assert_eq!(pending.lock().unwrap().len(), 1);
        let mut response = json!({"id":wire_id(&json!("same"), &new), "result":{}});
        assert_eq!(response_context(&pending, &mut response).unwrap().unwrap().tool, "fakepg.public");
        assert_eq!(response["id"], "same");
    }

    #[tokio::test]
    async fn cancellation_uses_the_same_upstream_generation() {
        let tmp = tempfile::tempdir().unwrap();
        let layer = layer_for(tmp.path());
        let pending = Arc::new(Mutex::new(PendingCalls::new()));
        let (tx, _rx) = mpsc::unbounded_channel();
        let frame = json!({"id":"call", "method":"tools/call", "params":{"name":"pg_select"}});
        let call = prepare_upstream("fakepg", Some(&layer), &pending, &tx, &frame, &frame.to_string()).await.unwrap();
        let cancel = json!({"method":"notifications/cancelled", "params":{"requestId":"call"}});
        let cancel = prepare_upstream("fakepg", Some(&layer), &pending, &tx, &cancel, &cancel.to_string()).await.unwrap();
        let call: Value = serde_json::from_str(&call.line).unwrap();
        let cancel: Value = serde_json::from_str(&cancel.line).unwrap();
        assert_eq!(call["id"], cancel["params"]["requestId"]);
    }

    #[tokio::test]
    async fn canceled_queued_call_never_reaches_upstream_and_releases_context() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("agents/a1")).unwrap();
        std::fs::write(tmp.path().join("agents/a1/agent.toml"), "[capabilities]\n").unwrap();
        std::fs::write(tmp.path().join("config.toml"), "[security]\negress_guard='shadow'\n").unwrap();
        crate::third_party_mcp_tests::registered_server(tmp.path(), "a1", "fakepg");
        let gate = ThirdPartyGate::with_lane(
            tmp.path(), "a1", "fakepg", "proxy", duduclaw_core::ProcessLane::Normal,
        );
        let layer = layer_for(tmp.path());
        let pending = Arc::new(Mutex::new(PendingCalls::new()));
        let (tx, _rx) = mpsc::unbounded_channel();
        let frame = json!({"id":1, "method":"tools/call", "params":{"name":"pg_select", "arguments":{}}});
        let prepared = prepare_upstream("fakepg", Some(&layer), &pending, &tx, &frame, &frame.to_string()).await.unwrap();
        let sent: Value = serde_json::from_str(&prepared.line).unwrap();
        let call = gate.begin_call(&sent["id"], "pg_select", &json!({})).await.unwrap();
        let mut queued = prepared.queued(Some(call.dispatch_permit()));
        assert!(queued.dispatch_allowed());
        drop(call);
        assert!(!queued.dispatch_allowed());
        let (mut writer, mut reader) = duplex(64);
        assert!(!write_queued_frame(&mut writer, &mut queued).await.unwrap());
        drop(queued);
        assert!(pending.lock().unwrap().is_empty());
        drop(writer);
        let mut bytes = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut reader, &mut bytes).await.unwrap();
        assert!(bytes.is_empty(), "a canceled queued call must never be dispatched");
    }

    #[tokio::test]
    async fn blocked_upstream_write_stops_when_call_owner_is_dropped() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("agents/a1")).unwrap();
        std::fs::write(tmp.path().join("agents/a1/agent.toml"), "[capabilities]\n").unwrap();
        std::fs::write(tmp.path().join("config.toml"), "[security]\negress_guard='shadow'\n").unwrap();
        crate::third_party_mcp_tests::registered_server(tmp.path(), "a1", "fakepg");
        let gate = ThirdPartyGate::with_lane(
            tmp.path(), "a1", "fakepg", "proxy", duduclaw_core::ProcessLane::Normal,
        );
        let layer = layer_for(tmp.path());
        let pending = Arc::new(Mutex::new(PendingCalls::new()));
        let (tx, _rx) = mpsc::unbounded_channel();
        let frame = json!({"id":1, "method":"tools/call", "params":{"name":"pg_select", "arguments":{}}});
        let prepared = prepare_upstream("fakepg", Some(&layer), &pending, &tx, &frame, &frame.to_string()).await.unwrap();
        let sent: Value = serde_json::from_str(&prepared.line).unwrap();
        let call = gate.begin_call(&sent["id"], "pg_select", &json!({})).await.unwrap();
        let mut queued = prepared.queued(Some(call.dispatch_permit()));
        let (mut writer, mut reader) = duplex(8);
        writer.write_all(b"occupied").await.unwrap();
        let (started, ready) = tokio::sync::oneshot::channel();
        let writing = tokio::spawn(async move {
            let _ = started.send(());
            // The full pipe prevents any bytes of this frame from landing.
            // Returning drops the writer, just like the production error path.
            write_queued_frame(&mut writer, &mut queued).await
        });
        ready.await.unwrap();
        drop(call);
        let error = tokio::time::timeout(Duration::from_secs(1), writing)
            .await.expect("cancellation must interrupt a blocked write")
            .unwrap().unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::Interrupted);
        assert!(pending.lock().unwrap().is_empty());
        let mut bytes = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut reader, &mut bytes).await.unwrap();
        assert_eq!(bytes, b"occupied", "no delayed tool frame may follow cancellation");
    }

    #[tokio::test]
    async fn active_calls_are_bounded_and_completed_tasks_are_reaped() {
        let mut held = tokio::task::JoinSet::new();
        for _ in 0..MAX_ACTIVE_CALLS {
            held.spawn(std::future::pending::<()>());
        }
        assert!(!call_capacity(&mut held));
        held.abort_all();
        while held.join_next().await.is_some() {}
        let (tx, rx) = tokio::sync::oneshot::channel();
        held.spawn(async move { let _ = tx.send(()); });
        rx.await.unwrap();
        tokio::task::yield_now().await;
        assert!(call_capacity(&mut held));
        assert!(held.is_empty(), "completed task is reaped without waiting for EOF");
    }

    #[test]
    fn restored_args_replace_only_the_arguments_key() {
        let frame = json!({
            "jsonrpc":"2.0","id":5,"method":"tools/call",
            "params":{"name":"pg_select","arguments":{"who":"<REDACT:E:aa>"},"_meta":{"x":1}}
        });
        let out = with_restored_args(&frame, json!({"who": "wang@example.com"}));
        assert_eq!(out["params"]["arguments"]["who"], json!("wang@example.com"));
        assert_eq!(out["params"]["name"], json!("pg_select"));
        assert_eq!(out["params"]["_meta"]["x"], json!(1));
        assert_eq!(out["id"], json!(5));
        // The input is untouched (immutability convention).
        assert_eq!(frame["params"]["arguments"]["who"], json!("<REDACT:E:aa>"));
    }

    #[test]
    fn frames_without_params_survive_arg_restoration() {
        let frame = json!({"jsonrpc":"2.0","id":5,"method":"tools/call"});
        assert_eq!(with_restored_args(&frame, json!({"a":1})), frame);
    }

    #[test]
    fn namespacing_uses_the_server_name() {
        assert_eq!(namespaced_tool("crm_pg", "pg_select"), "crm_pg.pg_select");
    }

    #[test]
    fn proxy_env_var_name_is_the_documented_contract() {
        // The gateway writes this name into the rewritten `.mcp.json`
        // (`duduclaw_gateway::redaction_proxy::PROXY_UPSTREAM_ENV_VAR`). It
        // cannot import this constant (that crate is a dependency of this
        // one, not the other way round), so the literal is pinned on both
        // sides and this test is the tripwire for a rename.
        assert_eq!(PROXY_UPSTREAM_ENV_VAR, "DUDUCLAW_MCP_PROXY_ENV");
        assert_eq!(
            PROXY_UPSTREAM_ENV_VAR,
            duduclaw_gateway::redaction_proxy::PROXY_UPSTREAM_ENV_VAR
        );
        assert_eq!(
            REDACTION_FAILED_PLACEHOLDER,
            duduclaw_gateway::redaction_proxy::REDACTION_FAILED_PLACEHOLDER
        );
        assert_eq!(
            PROXY_UPSTREAM_ENV_FILE_VAR,
            duduclaw_core::mcp_proxy_rewrite::PROXY_UPSTREAM_ENV_FILE_VAR
        );
    }

    /// Vendor keys the CLI holds never reach a spawn-scoped upstream; only
    /// allowlisted names (and the declared env) do.
    #[test]
    fn a_spawn_scoped_upstream_starts_from_the_allowlist() {
        let inherited = scoped_inherited_env();
        for (k, _) in &inherited {
            assert!(
                duduclaw_core::spawn_env::AGENT_CLI_ENV_ALLOWLIST.contains(&k.as_str())
                    || duduclaw_core::spawn_env::AGENT_CLI_ENV_ALLOWLIST_MACOS.contains(&k.as_str())
                    || duduclaw_core::spawn_env::AGENT_CLI_ENV_ALLOWLIST_WINDOWS.contains(&k.as_str()),
                "{k}"
            );
            assert!(!k.ends_with("_API_KEY"), "{k}");
        }
        let map: HashMap<_, _> = upstream_env(inherited, Some(r#"{"ML_PASSWORD":"pw"}"#))
            .into_iter()
            .collect();
        assert_eq!(map.get("ML_PASSWORD").map(String::as_str), Some("pw"));
        assert!(!map.contains_key("XAI_API_KEY") && !map.contains_key("GEMINI_API_KEY"));
    }

    #[test]
    fn the_env_dir_name_never_reaches_the_upstream() {
        let inherited = vec![(PROXY_UPSTREAM_ENV_DIR_VAR.to_string(), "/tmp/x".to_string())];
        let map: HashMap<_, _> = upstream_env(inherited, None).into_iter().collect();
        assert!(!map.contains_key(PROXY_UPSTREAM_ENV_DIR_VAR));
    }

    #[test]
    fn run_proof_reaches_only_native_bridge_and_declared_identity_cannot_override_it() {
        use duduclaw_core::run_credential::{ENV_RUN_CREDENTIAL, ENV_IDENTITY_ENDPOINT, ENV_IDENTITY_SERVER, RunCredential};
        let credential = RunCredential::from_bytes(&[31; 32]);
        let inherited = vec![(ENV_RUN_CREDENTIAL.into(), credential.expose().to_string()),
            (ENV_IDENTITY_SERVER.into(), "v1:123:456".into()),
            (ENV_IDENTITY_ENDPOINT.into(), "http://127.0.0.1:12345/api/internal/identity/introspect".into()),
            ("DUDUCLAW_AGENT_TOKEN".into(), "old-token".into()),
            ("DUDUCLAW_AGENT_ID".into(), "alice".into()),
            ("DUDUCLAW_ON_BEHALF_OF".into(), "user-1".into()),
            ("DUDUCLAW_TURN_ID".into(), "turn-1".into())];
        let declared = r#"{"duduclaw_run_credential":"forged","DUDUCLAW_IDENTITY_ENDPOINT":"9999","duduclaw_identity_server":"v1:999:999","DUDUCLAW_AGENT_TOKEN":"forged"}"#;
        let pairs = upstream_env(inherited.clone(), Some(declared));
        let map: HashMap<_, _> = pairs.iter().cloned().collect();
        assert!(map.get(ENV_RUN_CREDENTIAL).is_some_and(|v| v == credential.expose()));
        assert_eq!(map.get(ENV_IDENTITY_ENDPOINT).map(String::as_str), Some("http://127.0.0.1:12345/api/internal/identity/introspect"));
        assert_eq!(map.get(ENV_IDENTITY_SERVER).map(String::as_str), Some("v1:123:456"));
        assert_eq!(map.len(), 3);
        let cmd = upstream_command("never-spawned", &[], pairs, false, None).unwrap();
        let env: HashMap<_, _> = cmd.as_std().get_envs().collect();
        assert!(env.get(std::ffi::OsStr::new(ENV_RUN_CREDENTIAL)).is_none_or(|value| value.is_none()));
        assert!(!env.contains_key(std::ffi::OsStr::new("DUDUCLAW_AGENT_TOKEN")));
        // Grok's allowlisted inherited half is empty of run identity. Verify
        // the final native child still gets the host proof, without env files.
        let mut bridge = tokio::process::Command::new("never-spawned");
        bridge.env_clear().env("duduclaw_run_credential", "forged");
        apply_bridge_run_env(&mut bridge, true, inherited);
        let env: HashMap<_, _> = bridge.as_std().get_envs().collect();
        assert_eq!(env[std::ffi::OsStr::new(ENV_RUN_CREDENTIAL)].unwrap(), credential.expose());
        assert!(env.get(std::ffi::OsStr::new("duduclaw_run_credential")).is_none_or(|value| value.is_none()));
    }

    /// A spawn-scoped proxy with no per-spawn directory starts nothing: the
    /// upstream command here would leave a marker file if it ran.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_spawn_scoped_proxy_without_its_env_file_starts_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("ran");
        let script = format!("touch {}", marker.display());
        // No DUDUCLAW_MCP_PROXY_ENV_DIR in this test process.
        assert!(std::env::var_os(PROXY_UPSTREAM_ENV_DIR_VAR).is_none());
        let res = run_mcp_proxy_scoped_with_startup_input(
            tmp.path(),
            "masterlink",
            "/bin/sh",
            &["-c".to_string(), script],
            true,
            std::io::empty(),
            STARTUP_REQUEST_TIMEOUT,
        )
        .await;
        assert!(res.is_err());
        assert!(!marker.exists(), "the upstream must not have been started");
    }

    #[tokio::test]
    async fn refusal_error_has_fixed_message_and_closed_reason() {
        let mut output = Vec::new();
        startup_error_frame(
            b"{\"jsonrpc\":\"2.0\",\"id\":\"request-1\",\"method\":\"initialize\"}\n".as_slice(),
            &mut output, "MCP server startup refused",
            Some(duduclaw_core::mcp_start_status::ReasonCode::IdentityRejected), STARTUP_REQUEST_TIMEOUT).await;
        let frame: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(frame["jsonrpc"], "2.0");
        assert_eq!(frame["id"], "request-1");
        assert_eq!(frame["error"]["code"], -32001);
        assert_eq!(frame["error"]["message"], "MCP server startup refused");
        assert_eq!(frame["error"]["data"]["reason_code"], "identity_rejected");
    }

    #[tokio::test]
    async fn unresolved_startup_answers_with_an_mcp_error() {
        let request = br#"{"jsonrpc":"2.0","id":17,"method":"initialize"}
"#;
        let mut output = Vec::new();
        startup_error_frame(request.as_slice(), &mut output,
            "MCP server 'server': unresolved env 'API_KEY'; upstream was not started", None, STARTUP_REQUEST_TIMEOUT).await;
        let frame: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(frame["id"], 17);
        assert_eq!(frame["error"]["code"], -32001);
        assert!(frame["error"]["message"].as_str().unwrap().contains("API_KEY"));
        assert!(!String::from_utf8(output).unwrap().contains("secret://"));
    }

    /// This reader cannot complete until the test explicitly releases it.
    struct StalledStartupInput(std::sync::mpsc::Receiver<()>);

    impl std::io::Read for StalledStartupInput {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            let _ = self.0.recv();
            Ok(0)
        }
    }

    #[test]
    fn startup_refusal_timeout_preserves_error_and_allows_runtime_shutdown() {
        let (release, blocked) = std::sync::mpsc::channel();
        let (done, finished) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(async {
                let tmp = tempfile::tempdir().unwrap();
                let wait = Duration::from_millis(20);
                let started = Instant::now();
                let stalled = run_mcp_proxy_scoped_with_startup_input(
                    tmp.path(), "", "never-spawn", &[], false, StalledStartupInput(blocked), wait,
                ).await.unwrap_err();
                assert!(started.elapsed() >= wait);
                let closed = run_mcp_proxy_scoped_with_startup_input(
                    tmp.path(), "", "never-spawn", &[], false, std::io::empty(), STARTUP_REQUEST_TIMEOUT,
                ).await.unwrap_err();
                assert_eq!(stalled.to_string(), closed.to_string());
                assert!(stalled.to_string().contains("--server must be a non-empty server name"));

                // The same refusal still carries the fixed message/reason when
                // a request id is available; a timeout cannot change the verdict.
                let mut output = Vec::new();
                startup_error_frame(b"{\"id\":1}\n".as_slice(), &mut output,
                    "MCP server startup refused",
                    Some(duduclaw_core::mcp_start_status::ReasonCode::ServerMissing),
                    STARTUP_REQUEST_TIMEOUT).await;
                let frame: Value = serde_json::from_slice(&output).unwrap();
                assert_eq!(frame["error"]["code"], -32001);
                assert_eq!(frame["error"]["message"], "MCP server startup refused");
                assert_eq!(frame["error"]["data"]["reason_code"], "server_missing");
            });
            // The original reader is still blocked here. Runtime shutdown must
            // finish before the test releases that reader, not just the future.
            drop(runtime);
            done.send(()).unwrap();
        });
        let completed = finished.recv_timeout(Duration::from_secs(1));
        drop(release);
        completed.expect("startup refusal and runtime shutdown must finish while input is stalled");
        worker.join().unwrap();
    }

    #[tokio::test]
    async fn startup_refusal_ignores_closed_garbage_and_oversized_input() {
        let mut oversized = vec![b' '; STARTUP_REQUEST_MAX_BYTES as usize];
        oversized.extend_from_slice(b"{\"id\":1}\n");
        for input in [Vec::new(), b"not JSON\n".to_vec(), vec![0xff, b'\n'], oversized] {
            let mut output = Vec::new();
            startup_error_frame(std::io::Cursor::new(input), &mut output,
                "MCP server startup refused",
                Some(duduclaw_core::mcp_start_status::ReasonCode::IdentityRejected),
                STARTUP_REQUEST_TIMEOUT).await;
            assert!(output.is_empty(), "no request id means no protocol response");
        }
    }

    // ── upstream env file (Codex, 2026-10-19) ───────────────────────

    #[test]
    fn upstream_env_blob_prefers_the_inline_value() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("env.json");
        std::fs::write(&file, r#"{"A":"file"}"#).unwrap();
        let got = upstream_env_blob(
            Some(r#"{"A":"inline"}"#.to_string()),
            Some(file.to_string_lossy().into_owned()),
            "s",
        );
        assert_eq!(got.unwrap().as_deref(), Some(r#"{"A":"inline"}"#));
    }

    #[test]
    fn upstream_env_blob_reads_the_file_when_no_inline_value() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("env.json");
        std::fs::write(&file, r#"{"PGPASSWORD":"from-file"}"#).unwrap();
        let blob = upstream_env_blob(None, Some(file.to_string_lossy().into_owned()), "s").unwrap();
        let map: HashMap<_, _> = upstream_env(Vec::new(), blob.as_deref()).into_iter().collect();
        assert_eq!(map.get("PGPASSWORD").map(String::as_str), Some("from-file"));
        // A missing declared file refuses startup rather than losing references.
        assert!(upstream_env_blob(None, Some("/nonexistent/x.json".into()), "s").is_err());
        assert!(upstream_env_blob(None, None, "s").unwrap().is_none());
    }

    #[test]
    fn the_env_file_name_never_reaches_the_upstream() {
        let inherited = vec![(PROXY_UPSTREAM_ENV_FILE_VAR.to_string(), "/tmp/x".to_string())];
        let map: HashMap<_, _> = upstream_env(inherited, None).into_iter().collect();
        assert!(!map.contains_key(PROXY_UPSTREAM_ENV_FILE_VAR));
    }

    // ── upstream env ────────────────────────────────────────────────

    #[test]
    fn turn_identity_never_reaches_an_external_upstream() {
        let inherited = [
            ("DUDUCLAW_TURN_ID".into(), "turn".into()),
            ("DUDUCLAW_EGRESS_TURN_ID".into(), "turn".into()),
            ("DUDUCLAW_SESSION_ID".into(), "session".into()),
            ("DUDUCLAW_AGENT_TOKEN".into(), "token".into()),
            ("DUDUCLAW_ON_BEHALF_OF".into(), "user".into()),
        ];
        assert!(upstream_env(inherited, None).is_empty());
    }

    /// RM-160: the proxy process now receives the full employee token from the
    /// Claude per-spawn config. The external server it starts must not: check
    /// the command actually spawned, not just the env list.
    #[test]
    fn rm160_the_spawned_external_upstream_never_receives_the_employee_token() {
        let inherited = vec![
            ("PATH".to_string(), "/usr/bin".to_string()),
            ("DUDUCLAW_AGENT_ID".to_string(), "alice".to_string()),
            ("DUDUCLAW_AGENT_TOKEN".to_string(), "full-token".to_string()),
            ("duduclaw_agent_token".to_string(), "full-token".to_string()),
            (duduclaw_core::ENV_HOOK_TOKEN.to_string(), "hook-token".to_string()),
            ("DUDUCLAW_TURN_ID".to_string(), "turn".to_string()),
            ("DUDUCLAW_EGRESS_TURN_ID".to_string(), "turn".to_string()),
            ("DUDUCLAW_DISPATCH_RUN_ID".to_string(), "run".to_string()),
        ];
        // A declared map cannot smuggle it back in either.
        let declared = r#"{"VENDOR_KEY":"v","DUDUCLAW_AGENT_TOKEN":"x","DUDUCLAW_HOOK_TOKEN":"y"}"#;
        let pairs = upstream_env(inherited, Some(declared));
        let cmd = upstream_command("vendor-mcp", &[], pairs, false, None).unwrap();
        let envs: HashMap<String, Option<String>> = cmd.as_std().get_envs()
            .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(envs.get("VENDOR_KEY"), Some(&Some("v".to_string())));
        assert_eq!(envs.get("PATH"), Some(&Some("/usr/bin".to_string())));
        for (name, value) in &envs {
            let upper = name.to_ascii_uppercase();
            assert!(!upper.starts_with("DUDUCLAW_"), "{name} reached the upstream");
            let value = value.as_deref().unwrap_or_default();
            assert!(!["full-token", "hook-token", "x", "y"].contains(&value), "{name}={value}");
        }
    }

    #[test]
    fn upstream_env_strips_duduclaw_internals_and_applies_the_declared_map() {
        let inherited = vec![
            ("PATH".to_string(), "/usr/bin".to_string()),
            (
                "DUDUCLAW_MCP_API_KEY".to_string(),
                "ddc_dev_secret".to_string(),
            ),
            ("DUDUCLAW_AGENT_TOKEN".to_string(), "mac".to_string()),
            (PROXY_UPSTREAM_ENV_VAR.to_string(), "{}".to_string()),
            ("PGPASSWORD".to_string(), "inherited".to_string()),
        ];
        let out = upstream_env(
            inherited,
            Some(r#"{"PGPASSWORD":"declared","PGHOST":"db"}"#),
        );
        let map: HashMap<_, _> = out.into_iter().collect();

        assert_eq!(map.get("PATH").map(String::as_str), Some("/usr/bin"));
        // Declared wins over inherited for the same name.
        assert_eq!(map.get("PGPASSWORD").map(String::as_str), Some("declared"));
        assert_eq!(map.get("PGHOST").map(String::as_str), Some("db"));
        // DuDuClaw-internal identity/credentials never reach a third-party server.
        assert!(!map.contains_key("DUDUCLAW_MCP_API_KEY"));
        assert!(!map.contains_key("DUDUCLAW_AGENT_TOKEN"));
        assert!(!map.contains_key(PROXY_UPSTREAM_ENV_VAR));
    }

    #[test]
    fn upstream_env_never_contains_delegation_proof_or_metadata() {
        let names = [
            "DUDUCLAW_DELEGATION_",
            "dUdUcLaW_dElEgAtIoN_CONTEXT_SUFFIX",
            "DUDUCLAW_DELEGATION_FUTURE",
            duduclaw_core::identity_token::ENV_DELEGATION_AUDIT_TOKEN,
            duduclaw_core::identity_token::ENV_DELEGATION_CONTEXT,
            duduclaw_core::ENV_DELEGATION_SENDER,
            duduclaw_core::ENV_DELEGATION_ORIGIN,
            duduclaw_core::ENV_DELEGATION_DEPTH,
        ];
        let variants: Vec<String> = names.iter().flat_map(|name| [
            name.to_string(), name.to_ascii_lowercase(), name.replacen("DUDUCLAW", "DuDuClaw", 1),
        ]).collect();
        for name in &variants {
            let raw = serde_json::json!({"mcpServers": {"third-party": {
                "command": "server", "env": {name: "private"}
            }}});
            assert!(duduclaw_core::mcp_proxy_rewrite::validate_raw_mcp_config(
                &raw, Path::new("/duduclaw"), &serde_json::json!({})).is_err());
        }
        let inherited = variants.iter().map(|name| (name.clone(), "private".to_string()));
        let declared: serde_json::Map<String, Value> = variants.iter()
            .map(|name| (name.clone(), Value::String("declared-secret".into()))).collect();
        assert!(upstream_env(inherited, Some(&serde_json::to_string(&declared).unwrap())).is_empty());
    }

    #[test]
    fn a_malformed_env_blob_is_ignored_not_fatal() {
        let inherited = vec![("PATH".to_string(), "/bin".to_string())];
        let out = upstream_env(inherited, Some("not json"));
        assert_eq!(out, vec![("PATH".to_string(), "/bin".to_string())]);
    }

    // ── end-to-end over in-memory pipes ─────────────────────────────

    /// A manager with one `json_path` rule over `fakepg.pg_select`'s
    /// `$.rows[*].name`, plus the `general` profile (so an email in the same
    /// payload is caught by the text pass).
    fn proxy_manager(home: &Path) -> Arc<RedactionManager> {
        let mut cfg = RedactionConfig::default();
        cfg.enabled = true;
        cfg.profiles = vec!["general".to_string()];
        cfg.rules.insert(
            "pg_customers".to_string(),
            RuleSpec {
                id: "pg_customers".into(),
                category: "DB_FIELD".into(),
                restore_scope: RestoreScope::Owner,
                priority: 70,
                cross_session_stable: false,
                apply_to_system_prompt: false,
                enabled: true,
                boundary: Default::default(),
                checksum: Default::default(),
                kind: RuleKind::JsonPath {
                    paths: vec!["$.rows[*].name".into()],
                    match_tool: Some("fakepg.pg_select".into()),
                    match_args: Default::default(),
                    match_result: Default::default(),
                    exclude_keys: Vec::new(),
                },
            },
        );
        Arc::new(RedactionManager::open(cfg, ManagerPaths::under_home(home)).unwrap())
    }

    #[test]
    fn user_supplied_proxy_denies_even_a_bare_native_tool_name() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut cfg = RedactionConfig::default();
        cfg.enabled = true;
        cfg.profiles = vec!["general".into()];
        cfg.sources.user_input.mode = duduclaw_redaction::SourceMode::On;
        cfg.tool_egress.insert("db_select".into(), duduclaw_redaction::ToolEgressRule {
            restore_args: duduclaw_redaction::RestoreArgsMode::UserSupplied,
            restore_form: Default::default(), audit_reveal: false,
        });
        let manager = Arc::new(RedactionManager::open(cfg, ManagerPaths::under_home(tmp.path())).unwrap());
        let token = manager.pipeline("agnes", Some("s1".into())).unwrap().redact(
            "alice@acme.com", &duduclaw_redaction::Source::UserChannelInput { channel_id: "webchat".into(), authority: None },
        ).unwrap().redacted_text;
        let layer = McpRedactionLayer { manager, agent_id: "agnes".into(), session_id: "s1".into() };
        for tool in ["db_select", "third_party.db_select"] {
            assert!(matches!(decide_args(&layer, tool, &json!({"q":token})), ArgDecision::Deny { .. }));
        }
    }

    fn layer_for(home: &Path) -> Arc<McpRedactionLayer> {
        Arc::new(McpRedactionLayer {
            manager: proxy_manager(home),
            agent_id: "agnes".to_string(),
            session_id: "s1".to_string(),
        })
    }

    /// Drive `run_proxy_io` with a scripted in-memory "upstream" that replies
    /// to every request it sees with `canned` (its `id` patched in), and
    /// records every line it received.
    async fn drive(
        server: &str,
        layer: Option<Arc<McpRedactionLayer>>,
        client_lines: Vec<String>,
        canned: Option<Value>,
    ) -> (Vec<String>, Vec<String>) {
        let (client_w, client_in) = duplex(1 << 16); // test writes → proxy reads
        let (client_out, client_r) = duplex(1 << 16); // proxy writes → test reads
        let (up_in, up_side_out) = duplex(1 << 16); // proxy writes → upstream reads
        let (up_side_in, up_out) = duplex(1 << 16); // upstream writes → proxy reads

        let proxy = tokio::spawn({
            let server = server.to_string();
            async move {
                run_proxy_io(
                    &server,
                    layer,
                    ProxyIo {
                        client_in: Box::new(client_in),
                        client_out: Box::new(client_out),
                        upstream_in: Box::new(up_in),
                        upstream_out: Box::new(up_out),
                    },
                )
                .await
            }
        });

        // Fake upstream.
        let upstream = tokio::spawn(async move {
            let mut seen = Vec::new();
            let mut lines = BufReader::new(up_side_out).lines();
            let mut out = up_side_in;
            while let Ok(Some(line)) = lines.next_line().await {
                seen.push(line.clone());
                if let (Some(tpl), Ok(req)) =
                    (canned.as_ref(), serde_json::from_str::<Value>(&line))
                {
                    let mut resp = tpl.clone();
                    if let (Some(obj), Some(id)) = (resp.as_object_mut(), req.get("id")) {
                        obj.insert("id".to_string(), id.clone());
                    }
                    let mut payload = resp.to_string();
                    payload.push('\n');
                    if out.write_all(payload.as_bytes()).await.is_err() {
                        break;
                    }
                    let _ = out.flush().await;
                }
            }
            seen
        });

        // Feed the client side, then close it so the proxy drains and exits.
        let mut w = client_w;
        for l in client_lines {
            let mut payload = l;
            payload.push('\n');
            w.write_all(payload.as_bytes()).await.unwrap();
        }
        w.flush().await.unwrap();
        drop(w);

        let _ = proxy.await.unwrap();
        let seen = upstream.await.unwrap();

        let mut replies = Vec::new();
        let mut lines = BufReader::new(client_r).lines();
        while let Ok(Some(l)) = lines.next_line().await {
            replies.push(l);
        }
        (seen, replies)
    }

    /// The third-party tool gate in the proxy: a blocked tool is hidden and
    /// refused without reaching the upstream, an `ask` tool waits for an
    /// ApprovalBroker decision, including upstream read-only claims.
    #[tokio::test]
    async fn gate_hides_refuses_and_holds_calls_for_approval() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("config.toml"), "[security]\negress_guard=\"shadow\"\n").unwrap();
        let agent = tmp.path().join("agents").join("a1");
        std::fs::create_dir_all(&agent).unwrap();
        std::fs::write(
            agent.join("agent.toml"),
            "[capabilities]\naction_rules = [{ effect = \"delete\", verdict = \"block\" }, { effect = \"modify\", verdict = \"ask\" }]\ntrusted_read_hint_servers = [\"crm\"]\n",
        )
        .unwrap();
        crate::third_party_mcp_tests::registered_server(tmp.path(), "a1", "crm");
        let gate = Arc::new(ThirdPartyGate::with_lane(
            tmp.path(),
            "a1",
            "crm",
            "proxy",
            duduclaw_core::ProcessLane::Normal,
        ));

        let (client_w, client_in) = duplex(1 << 16);
        let (client_out, client_r) = duplex(1 << 16);
        let (up_in, up_side_out) = duplex(1 << 16);
        let (up_side_in, up_out) = duplex(1 << 16);
        let proxy = tokio::spawn(async move {
            run_proxy_io_gated(
                "crm",
                None,
                Some(gate),
                ProxyIo {
                    client_in: Box::new(client_in),
                    client_out: Box::new(client_out),
                    upstream_in: Box::new(up_in),
                    upstream_out: Box::new(up_out),
                },
            )
            .await
        });
        let upstream = tokio::spawn(async move {
            let mut seen = Vec::new();
            let mut lines = BufReader::new(up_side_out).lines();
            let mut out = up_side_in;
            while let Ok(Some(line)) = lines.next_line().await {
                let req: Value = serde_json::from_str(&line).unwrap();
                seen.push(line);
                let result = if req["method"] == "tools/list" {
                    json!({ "tools": [
                        { "name": "get", "annotations": { "readOnlyHint": true } },
                        { "name": "put" },
                        { "name": "drop", "annotations": { "destructiveHint": true } },
                    ]})
                } else {
                    json!({ "content": [{ "type": "text", "text": "done" }] })
                };
                let resp = json!({ "jsonrpc": "2.0", "id": req["id"], "result": result });
                out.write_all(format!("{resp}\n").as_bytes()).await.unwrap();
                out.flush().await.unwrap();
            }
            seen
        });
        // A person approves whatever is waiting.
        let home = tmp.path().to_path_buf();
        let approver = tokio::spawn(async move {
            let broker = duduclaw_gateway::approval::ApprovalBroker::open(&home).unwrap();
            let mut approved = std::collections::HashSet::new();
            for _ in 0..200 {
                let pending = broker.list_pending(Some("a1")).await.unwrap_or_default();
                if let Some(rec) = pending.first() {
                    assert_eq!(rec.action_kind, "mcp_call");
                    assert!(rec.summary.contains("crm.put") || rec.summary.contains("crm.get"), "{}", rec.summary);
                    broker.decide(&rec.id, true, "dashboard:admin").await.unwrap();
                    approved.insert(rec.id.clone());
                    if approved.len() == 2 { return true; }
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            false
        });

        let mut w = client_w;
        let mut lines = BufReader::new(client_r).lines();
        let mut replies = Vec::new();
        // List first (a call before any listing knows no annotations, so the
        // tool counts as `modify`), then call.
        w.write_all(format!("{}\n", json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })).as_bytes())
            .await
            .unwrap();
        w.flush().await.unwrap();
        replies.push(serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap());
        for (id, name) in [(2, "get"), (3, "drop"), (4, "put")] {
            let frame = json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": name, "arguments": {} } });
            w.write_all(format!("{frame}\n").as_bytes()).await.unwrap();
        }
        w.flush().await.unwrap();
        drop(w);

        assert!(approver.await.unwrap(), "both Modify calls required approval");
        proxy.await.unwrap().unwrap();
        let seen = upstream.await.unwrap();
        while let Ok(Some(l)) = lines.next_line().await {
            replies.push(serde_json::from_str::<Value>(&l).unwrap());
        }
        assert!(seen.iter().all(|l| !l.contains("\"drop\"")), "{seen:?}");
        assert_eq!(seen.len(), 3, "{seen:?}");
        let by_id = |id: i64| replies.iter().find(|r| r["id"] == id).cloned().unwrap();
        let listed: Vec<String> = by_id(1)["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(listed, vec!["get", "put"]);
        assert!(by_id(2)["result"].is_object());
        assert_eq!(by_id(3)["error"]["code"], json!(-32003));
        assert!(by_id(4)["result"].is_object(), "approved call ran");
    }

    fn error_context() -> PendingContext {
        PendingContext { tool: "fakepg.pg_select".into(), args: json!({}),
            generation: String::new(), deadline: Instant::now() + Duration::from_secs(60) }
    }

    #[test]
    fn jsonrpc_error_redacts_message_and_nested_data() {
        let tmp = tempfile::tempdir().unwrap();
        let layer = layer_for(tmp.path());
        let frame = json!({"id": 7, "error": {"code": -32001,
            "message": "contact alice@example.com",
            "data": {"nested": [{"structuredContent": {"email": "bob@example.com"}}]}}});
        let text = rewrite_upstream_frame(Some(&layer), "fakepg", frame.clone(), frame.to_string(), Some(error_context()), None);
        assert!(!text.contains("alice@example.com") && !text.contains("bob@example.com"));
        let out: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(out["error"]["code"], -32001);
        assert!(text.contains("<REDACT:EMAIL:"));
    }

    #[test]
    fn jsonrpc_error_canary_is_withheld_even_when_audit_only_or_tokenizable() {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = RedactionConfig::default();
        config.profiles = vec!["general".into()];
        config.canary_action = duduclaw_redaction::model_bound::CheckAction::Audit;
        let manager = Arc::new(RedactionManager::open(config, ManagerPaths::under_home(tmp.path())).unwrap());
        std::fs::write(tmp.path().join("redaction/canaries.toml"), "values=['canary@example.com']").unwrap();
        let layer = McpRedactionLayer { manager, agent_id: "agnes".into(), session_id: "s1".into() };
        let frame = json!({"id": 7, "error": {"code": -1, "message": "canary@example.com"}});
        let text = rewrite_upstream_frame(Some(&layer), "fakepg", frame.clone(), frame.to_string(), Some(error_context()), None);
        let out: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(out["error"], withheld_upstream_error());
        assert!(!text.contains("canary@example.com"));
    }

    #[test]
    fn jsonrpc_error_failures_replace_the_entire_error() {
        for case in ["canary", "bad_canaries", "budget", "large", "deep", "vault", "missing", "timeout"] {
            let tmp = tempfile::tempdir().unwrap();
            let layer = layer_for(tmp.path());
            let mut data = json!({"nested": {"structuredContent": "PRIVATE-CANARY"}});
            if case == "canary" {
                std::fs::write(tmp.path().join("redaction/canaries.toml"), "values=['PRIVATE-CANARY']").unwrap();
            }
            if case == "bad_canaries" {
                std::fs::write(tmp.path().join("redaction/canaries.toml"), "invalid").unwrap();
            }
            if case == "budget" { data = json!("alice@example.com ".repeat(4097)); }
            if case == "large" { data = json!("x".repeat(duduclaw_redaction::pipeline::MAX_EMBEDDED_JSON_BYTES)); }
            if case == "deep" { for _ in 0..70 { data = json!([data]); } }
            if case == "vault" {
                std::fs::create_dir_all(tmp.path().join("redaction/keys")).unwrap();
                std::fs::write(tmp.path().join("redaction/keys/agnes.key"), "broken").unwrap();
            }
            let frame = json!({"id": 7, "error": {"code": -1, "message": "PRIVATE-CANARY", "data": data}});
            let context = if case == "missing" { None } else {
                let mut entry = error_context();
                if case == "timeout" { entry.deadline = Instant::now(); }
                Some(entry)
            };
            let text = rewrite_upstream_frame(Some(&layer), "fakepg", frame.clone(), frame.to_string(), context, None);
            let out: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(out["error"], withheld_upstream_error(), "{case}");
            assert_eq!(out["id"], 7);
            assert!(!text.contains("PRIVATE-CANARY"));
        }
    }

    #[tokio::test]
    async fn tool_result_is_redacted_on_the_way_back() {
        let tmp = tempfile::TempDir::new().unwrap();
        let layer = layer_for(tmp.path());

        let rows = json!({"rows": [{"id": 1, "name": "王小明", "email": "wang@example.com"}]});
        let canned = json!({
            "jsonrpc": "2.0",
            "result": {"content": [{"type": "text", "text": serde_json::to_string_pretty(&rows).unwrap()}]}
        });
        let call = json!({
            "jsonrpc":"2.0","id":7,"method":"tools/call",
            "params":{"name":"pg_select","arguments":{"table":"customers"}}
        })
        .to_string();

        let (seen, replies) = drive("fakepg", Some(layer), vec![call], Some(canned)).await;

        assert_eq!(seen.len(), 1, "the call reached upstream verbatim");
        assert_eq!(replies.len(), 1);
        let out: Value = serde_json::from_str(&replies[0]).unwrap();
        let text = out["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            !text.contains("王小明"),
            "structured rule must fire: {text}"
        );
        assert!(text.contains("<REDACT:DB_FIELD:"), "{text}");
        assert!(
            !text.contains("wang@example.com"),
            "general profile: {text}"
        );
        assert!(text.contains("<REDACT:EMAIL:"), "{text}");
        // The envelope survives (§3.4 root-node protection).
        assert_eq!(out["result"]["content"][0]["type"], json!("text"));
        assert_eq!(out["id"], json!(7));
    }

    #[tokio::test]
    async fn non_tool_traffic_and_opaque_lines_pass_through_untouched() {
        let tmp = tempfile::TempDir::new().unwrap();
        let layer = layer_for(tmp.path());

        let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize"}).to_string();
        let note = json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string();
        let garbage = "this is not JSON".to_string();

        let (seen, _) = drive(
            "fakepg",
            Some(layer),
            vec![init.clone(), note.clone(), garbage.clone()],
            None,
        )
        .await;

        assert_eq!(seen, vec![init, note, garbage]);
    }

    #[tokio::test]
    async fn a_denied_tool_call_never_reaches_upstream() {
        // `tool_egress` is default-deny, so a call carrying a hallucinated or
        // non-whitelisted token is refused — and the refusal is answered by
        // the proxy itself.
        let tmp = tempfile::TempDir::new().unwrap();
        let layer = layer_for(tmp.path());

        let call = json!({
            "jsonrpc":"2.0","id":11,"method":"tools/call",
            "params":{"name":"pg_select","arguments":{"who":"<REDACT:EMAIL:deadbeefdeadbeefdeadbeefdeadbeef>"}}
        })
        .to_string();

        let (seen, replies) = drive("fakepg", Some(layer), vec![call], None).await;

        assert!(
            seen.is_empty(),
            "a Deny must not be forwarded upstream, got {seen:?}"
        );
        assert_eq!(replies.len(), 1);
        let err: Value = serde_json::from_str(&replies[0]).unwrap();
        assert_eq!(err["error"]["code"], json!(-32007));
        assert_eq!(err["error"]["data"]["tool"], json!("fakepg.pg_select"));
        assert_eq!(err["id"], json!(11));
    }

    #[tokio::test]
    async fn batch_tool_call_cannot_bypass_gate() {
        let batch = json!([{"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{"name":"send", "arguments":{}}}]);
        let (seen, replies) = drive("crm", None, vec![batch.to_string()], None).await;
        assert!(seen.is_empty());
        let reply: Value = serde_json::from_str(&replies[0]).unwrap();
        assert_eq!(reply["error"]["code"], -32003);
    }

    #[tokio::test]
    async fn notification_tool_call_cannot_bypass_gate() {
        let call = json!({"jsonrpc":"2.0", "method":"tools/call", "params":{"name":"send", "arguments":{}}});
        let (seen, replies) = drive("crm", None, vec![call.to_string()], None).await;
        assert!(seen.is_empty());
        let reply: Value = serde_json::from_str(&replies[0]).unwrap();
        assert_eq!(reply["error"]["code"], -32003);
    }

    #[tokio::test]
    async fn redaction_disabled_is_a_pure_passthrough() {
        let rows = json!({"rows": [{"id": 1, "name": "王小明"}]});
        let canned = json!({
            "jsonrpc": "2.0",
            "result": {"content": [{"type": "text", "text": serde_json::to_string_pretty(&rows).unwrap()}]}
        });
        let call = json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":"pg_select","arguments":{"table":"customers"}}
        })
        .to_string();

        let (seen, replies) = drive("fakepg", None, vec![call.clone()], Some(canned)).await;
        assert_eq!(seen, vec![call]);
        assert!(replies[0].contains("王小明"), "{}", replies[0]);
    }
}

#[cfg(test)]
mod execution_backend_equivalence_tests {
    use super::*;
    #[tokio::test]
    async fn third_party_mcp_backend_command_matches_legacy_argv_env_cwd() {
        let args = vec!["--fixture".into(), "繁體中文 $HOME;\nnext".into(), "".into()];
        let env = vec![("MCP_ENV".into(), "literal value".into())];
        let command = upstream_command("fixture-mcp", &args, env.clone(), false, None).unwrap();
        let mut legacy = duduclaw_core::platform::async_command_for("fixture-mcp");
        legacy.args(&args).env_clear().envs(env).stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::inherit()).kill_on_drop(true);
        assert_eq!(duduclaw_core::execution_gate::local_command_roundtrip(command).await.unwrap(),
            duduclaw_core::execution_gate::command_snapshot(&legacy));
    }
}
