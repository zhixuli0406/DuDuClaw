//! Security audit event log — append-only JSONL file.
//!
//! [C-2b] All security events (drift, injection, quarantine) are persisted
//! to `~/.duduclaw/security_audit.jsonl` for forensic review.
//!
//! ## Tool-call trace completeness (R4, TraceElephant arXiv:2604.22708)
//!
//! The 2026-07 trace audit found `tool_calls.jsonl` records captured only a
//! caller-authored **outcome summary** (`params_summary`, e.g.
//! `"ok: old_hash=…, size=…"`) — the tool's *input arguments* were never
//! persisted, so post-hoc forensics could see *that* a state-changing tool
//! ran but not *what it was asked to do*. [`append_tool_call_with_input`]
//! closes that gap: call sites may pass the raw args JSON and the record
//! gains two **optional** fields (`input`, `input_truncated`) — old rows
//! and old callers stay valid, and every existing consumer (the Rust
//! `action_claim_verifier`, the Python adapters) parses records as generic
//! JSON objects, so the schema remains backward-compatible.
//!
//! ### Retention / size tradeoff
//! Inputs are captured **only for state-changing tools** (read-only tools
//! are skipped by a conservative verb-token check — unknown names count as
//! state-changing so evidence is never silently dropped), values under
//! secret-looking keys are masked *before* serialization, and the
//! serialized input is capped at [`AUDIT_INPUT_MAX_CHARS`] chars
//! (CJK-safe `truncate_chars`) with an explicit `input_truncated: true`
//! marker. B3b (below) later added a second capped field, `result_text`,
//! to every record — roughly doubling average record size versus the
//! input-only estimate this note originally made. With the rotation cap
//! raised to [`TOOL_CALLS_ROTATION_MAX_BYTES`] (16 MB, up from the original
//! 5 MB — 2026-08 M4 review) the rotation cadence lands in the same
//! ballpark as before B3b, rather than shortening under the extra
//! per-record weight. The rotation cadence still shortens under heavy tool
//! traffic in general, trading history *depth* for input/result
//! *completeness*. Operators who need longer retention should archive the
//! `.jsonl.old` file, not raise the cap further.
//!
//! ## Tool-call RESULT capture (B3b, GroundEval arXiv:2606.22737)
//!
//! `duduclaw-core::grounding::check_grounded` — the B3 zero-LLM grounding
//! pre-check wired into `dispatch_engine.rs` — compares an agent's final
//! answer against `result_text` on each evidence record, but until B3b no
//! writer ever populated that field, so the gate perpetually observed
//! `ResultTextMissing` and degraded (inert-by-default). This is the fix:
//! [`append_tool_call_with_input`] gained an additional optional
//! `result_text` parameter, masked via [`mask_sensitive_text`] (a
//! free-text-oriented sibling of [`mask_sensitive_json`] — tool *results*
//! are prose/mixed text, not a JSON key tree) and capped at
//! [`AUDIT_RESULT_TEXT_MAX_CHARS`] chars. Captured for BOTH success and
//! error outcomes (an error's text is still useful context, and
//! `check_grounded` already excludes `is_error` evidence from grounding —
//! see `duduclaw_core::grounding::ToolEvidence::is_error`). Old rows and
//! old callers stay valid: `result_text`/`result_text_truncated` are
//! additive optional fields, same backward-compatibility shape as `input`.

use std::path::Path;
use std::sync::LazyLock;

use crate::audit_chain::SECURITY_AUDIT_FILE_MODE;

use chrono::Utc;
use regex::Regex;
use serde::{Deserialize, Serialize};
use tracing::warn;

/// Severity level of a security event.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Warning,
    Critical,
}

/// A single security audit event.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    pub timestamp: String,
    pub event_type: String,
    pub agent_id: String,
    pub severity: Severity,
    pub details: serde_json::Value,
}

impl AuditEvent {
    /// Create a new audit event with the current timestamp.
    pub fn new(
        event_type: impl Into<String>,
        agent_id: impl Into<String>,
        severity: Severity,
        details: serde_json::Value,
    ) -> Self {
        Self {
            timestamp: Utc::now().to_rfc3339(),
            event_type: event_type.into(),
            agent_id: agent_id.into(),
            severity,
            details,
        }
    }
}

/// Append an audit event to the security log file.
///
/// The log is stored at `<home_dir>/security_audit.jsonl`.
/// This function is synchronous (blocking I/O) and suitable for
/// calling from both sync and async contexts via `spawn_blocking`.
///
/// B1 (OS security line P0): every line gains a `_prev_hash` SHA-256 chain
/// field via [`crate::audit_chain::append_chained_line`] — tampering with
/// any historical line is detectable via [`crate::audit_chain::verify_chain`].
/// On Unix the file is owner-only (0600); existing wider permissions are
/// tightened on the next append.
pub fn append_audit_event(home_dir: &Path, event: &AuditEvent) {
    let path = home_dir.join("security_audit.jsonl");
    let map = match serde_json::to_value(event) {
        Ok(serde_json::Value::Object(map)) => map,
        Ok(_) => {
            warn!("audit event did not serialize to a JSON object; dropped");
            return;
        }
        Err(e) => {
            warn!("Failed to serialize audit event: {e}");
            return;
        }
    };
    if let Err(e) = crate::audit_chain::append_chained_line(&path, map, Some(SECURITY_AUDIT_FILE_MODE)) {
        warn!("Failed to write audit event to {}: {e}", path.display());
    }
}

/// Record an access event before releasing protected content. Unlike the
/// best-effort writer, lock, serialization, write and sync failures are
/// returned to the caller, which must refuse access on any error.
pub fn try_append_audit_event(home_dir: &Path, event: &AuditEvent) -> Result<(), String> {
    let value = serde_json::to_value(event).map_err(|e| e.to_string())?;
    let serde_json::Value::Object(map) = value else {
        return Err("audit event must be an object".to_string());
    };
    crate::audit_chain::append_chained_line_strict(&home_dir.join("security_audit.jsonl"), map)
        .map_err(|e| e.to_string())
}

/// Current length in bytes of the security audit log (0 when it does not
/// exist yet): the `since` a caller of [`try_append_audit_event_once`]
/// stores durably before its first attempt.
pub fn audit_log_position(home_dir: &Path) -> Result<u64, String> {
    crate::audit_chain::chained_len(&home_dir.join("security_audit.jsonl")).map_err(|e| e.to_string())
}

/// [`try_append_audit_event`] at most once per logical event: when a record
/// appended at or after byte `since` already satisfies `present` (an earlier
/// delivery whose acknowledgement was lost), nothing is written and
/// `Ok(false)` is returned. The check and the append run under one lock;
/// only the records after `since` are read.
pub fn try_append_audit_event_once(
    home_dir: &Path,
    event: &AuditEvent,
    since: u64,
    present: &dyn Fn(&serde_json::Value) -> bool,
) -> Result<bool, String> {
    let value = serde_json::to_value(event).map_err(|e| e.to_string())?;
    let serde_json::Value::Object(map) = value else {
        return Err("audit event must be an object".to_string());
    };
    crate::audit_chain::append_chained_line_strict_once(&home_dir.join("security_audit.jsonl"), map, since, present)
        .map_err(|e| e.to_string())
}

/// Read recent audit events (last N entries).
///
/// Simplified: collect all lines, then slice the tail (MW-L2).
/// For very large files, consider using a reverse-line reader crate.
pub fn read_recent_events(home_dir: &Path, limit: usize) -> Vec<AuditEvent> {
    let path = home_dir.join("security_audit.jsonl");
    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };

    let lines: Vec<&str> = content.lines().collect();
    let start = lines.len().saturating_sub(limit);

    lines[start..]
        .iter()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// Count events by severity since a given timestamp.
///
/// Uses proper ISO 8601 DateTime parsing instead of string prefix
/// comparison to avoid incorrect ordering (MW-M3).
pub fn count_events_since(
    home_dir: &Path,
    since: &str,
) -> (usize, usize, usize) {
    let path = home_dir.join("security_audit.jsonl");
    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(_) => return (0, 0, 0),
    };

    let since_dt = chrono::DateTime::parse_from_rfc3339(since)
        .map(|dt| dt.with_timezone(&chrono::Utc))
        .unwrap_or_else(|_| chrono::Utc::now() - chrono::Duration::hours(24));

    let mut info = 0usize;
    let mut warning = 0usize;
    let mut critical = 0usize;

    for line in content.lines() {
        if let Ok(event) = serde_json::from_str::<AuditEvent>(line) {
            let event_time = chrono::DateTime::parse_from_rfc3339(&event.timestamp)
                .map(|dt| dt.with_timezone(&chrono::Utc))
                .ok();
            if event_time.is_some_and(|t| t >= since_dt) {
                match event.severity {
                    Severity::Info => info += 1,
                    Severity::Warning => warning += 1,
                    Severity::Critical => critical += 1,
                }
            }
        }
    }

    (info, warning, critical)
}

// ── Convenience constructors for common events ──────────────

/// Log a SOUL.md drift detection event.
pub fn log_soul_drift(home_dir: &Path, agent_id: &str, expected: &str, actual: &str) {
    let event = AuditEvent::new(
        "soul_drift",
        agent_id,
        Severity::Critical,
        serde_json::json!({
            "expected_hash": expected,
            "actual_hash": actual,
        }),
    );
    append_audit_event(home_dir, &event);
}

/// Log a prompt injection detection event.
pub fn log_injection_detected(
    home_dir: &Path,
    agent_id: &str,
    risk_score: u32,
    matched_rules: &[String],
    blocked: bool,
) {
    let severity = if blocked {
        Severity::Critical
    } else {
        Severity::Warning
    };
    let event = AuditEvent::new(
        "prompt_injection",
        agent_id,
        severity,
        serde_json::json!({
            "risk_score": risk_score,
            "matched_rules": matched_rules,
            "blocked": blocked,
        }),
    );
    append_audit_event(home_dir, &event);
}

/// Where a scanned inbound message came from (RM-191): the conversation,
/// the turn and the channel (the session id's prefix). Host-chosen ids, not
/// message text.
#[derive(Debug, Clone, Copy, Default)]
pub struct InjectionAuditContext<'a> {
    pub session_id: &'a str,
    pub turn_id: &'a str,
    pub channel: &'a str,
}

/// Longest context id kept in an injection record (chars).
const INJECTION_CONTEXT_MAX_CHARS: usize = 256;

/// [`log_injection_detected`] with the conversation it happened in: the same
/// `prompt_injection` event (same severity rule) whose `details` also carry
/// `session_id`, `turn_id`, `channel` and `relaxed_rules` — the matched rules
/// that were relaxed for a verified member and so did not block on their own.
pub fn log_injection_detected_in(
    home_dir: &Path,
    agent_id: &str,
    risk_score: u32,
    matched_rules: &[String],
    relaxed_rules: &[String],
    blocked: bool,
    context: &InjectionAuditContext<'_>,
) {
    let severity = if blocked {
        Severity::Critical
    } else {
        Severity::Warning
    };
    let id = |value: &str| duduclaw_core::truncate_chars(value, INJECTION_CONTEXT_MAX_CHARS);
    let event = AuditEvent::new(
        "prompt_injection",
        agent_id,
        severity,
        serde_json::json!({
            "risk_score": risk_score,
            "matched_rules": matched_rules,
            "blocked": blocked,
            "relaxed_rules": relaxed_rules,
            "session_id": id(context.session_id),
            "turn_id": id(context.turn_id),
            "channel": id(context.channel),
        }),
    );
    append_audit_event(home_dir, &event);
}

/// Log a CONTRACT.toml `must_not` violation that blocked an outgoing reply (P2-3).
pub fn log_contract_violation(home_dir: &Path, agent_id: &str, violated_rules: &[String]) {
    let event = AuditEvent::new(
        "contract_violation",
        agent_id,
        Severity::Critical,
        serde_json::json!({
            "violated_rules": violated_rules,
            "action": "reply_blocked",
        }),
    );
    append_audit_event(home_dir, &event);
}

/// Log that a spawn granted an agent-CLI subprocess access to one or more of
/// the operator's git/SSH/GPG identity env vars (WP-10A, 2026-08): per-agent
/// `agent.toml [capabilities] git_credentials = true` opt-in, layered on top
/// of the WP-8B env-scrub allowlist (`duduclaw_core::spawn_env`). Since this
/// hands the agent the operator's own push/signing identity, every spawn
/// that actually carries one of the four names
/// (`SSH_AUTH_SOCK`/`SSH_AGENT_PID`/`GPG_TTY`/`GNUPGHOME`) must be traceable
/// to which agent received it. `env_names` carries only the env var *names*
/// that were added — never values, matching every other audit record in
/// this module. Call sites are expected to skip this call entirely when
/// `env_names` is empty (nothing was granted, nothing to log).
pub fn log_git_credentials_granted(home_dir: &Path, agent_id: &str, env_names: &[&str]) {
    let event = AuditEvent::new(
        "git_credentials_env_granted",
        agent_id,
        Severity::Warning,
        serde_json::json!({
            "env_names": env_names,
        }),
    );
    append_audit_event(home_dir, &event);
}

/// `event_type` of [`log_hook_untrusted_caller`] (RM-166).
pub const EVENT_HOOK_UNTRUSTED_CALLER: &str = "hook_untrusted_caller_blocked";

/// How much of the end of `security_audit.jsonl` a refusal write searches for
/// an existing row of the same (claimed id, minute) (RM-166 round 2).
pub const HOOK_REFUSAL_DEDUPE_TAIL_BYTES: u64 = 256 * 1024;

/// How much of the end of `security_audit.jsonl` [`count_event_type_since`]
/// reads (RM-166 round 2, finding 4): the dashboard asks for a 24-hour
/// window on every status read, and the log is never rotated.
pub const COUNT_EVENT_TAIL_BYTES: u64 = 8 * 1024 * 1024;

/// RM-166: the `agent-file-guard` hook refused a tool call because the
/// caller's identity claim could not be verified in strict mode
/// (`GuardDecision::BlockedUntrustedCaller`). `claimed` is the *unverified*
/// id (truncated); `tool` is the Claude Code tool name. No path, command or
/// token is recorded. The dashboard counts these to warn an operator that an
/// AI employee cannot write its own folder.
///
/// Round 2 (finding 4): at most one row per (claimed id, UTC minute). A row
/// for the same pair in the last [`HOOK_REFUSAL_DEDUPE_TAIL_BYTES`] of the
/// log suppresses the write, so a looping or hostile caller cannot grow the
/// log by one row per tool call. Two hook processes racing in the same
/// minute may each write once; the bound is per process, not exact.
pub fn log_hook_untrusted_caller(home_dir: &Path, claimed: &str, tool: &str) {
    log_hook_untrusted_caller_at(home_dir, claimed, tool, Utc::now());
}

fn log_hook_untrusted_caller_at(
    home_dir: &Path,
    claimed: &str,
    tool: &str,
    now: chrono::DateTime<Utc>,
) {
    let claimed: String = claimed.chars().take(64).collect();
    let tool: String = tool.chars().take(32).collect();
    let minute = now.format("%Y-%m-%dT%H:%MZ").to_string();
    if hook_refusal_recorded(home_dir, &claimed, &minute) {
        return;
    }
    let mut event = AuditEvent::new(
        EVENT_HOOK_UNTRUSTED_CALLER,
        claimed,
        Severity::Warning,
        serde_json::json!({
            "tool": tool,
            "claim_verified": false,
            "minute": minute,
        }),
    );
    event.timestamp = now.to_rfc3339();
    append_audit_event(home_dir, &event);
}

/// A refusal row for (`claimed`, `minute`) is already in the log's tail.
fn hook_refusal_recorded(home_dir: &Path, claimed: &str, minute: &str) -> bool {
    let Some(tail) = read_audit_tail(home_dir, HOOK_REFUSAL_DEDUPE_TAIL_BYTES) else {
        return false;
    };
    tail.lines()
        .rev()
        .filter(|line| line.contains(EVENT_HOOK_UNTRUSTED_CALLER) && line.contains(minute))
        .filter_map(|line| serde_json::from_str::<AuditEvent>(line).ok())
        .any(|event| {
            event.event_type == EVENT_HOOK_UNTRUSTED_CALLER
                && event.agent_id == claimed
                && event.details.get("minute").and_then(|m| m.as_str()) == Some(minute)
        })
}

/// The last `max_bytes` of `security_audit.jsonl`, starting at a line
/// boundary (a partial first line is dropped). `None` when absent or
/// unreadable.
fn read_audit_tail(home_dir: &Path, max_bytes: u64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(home_dir.join("security_audit.jsonl")).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(max_bytes);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::with_capacity((len - start) as usize);
    file.take(max_bytes).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    Some(if start > 0 {
        text.split_once('\n').map_or(String::new(), |(_, rest)| rest.to_string())
    } else {
        text.into_owned()
    })
}

/// Number of `event_type` events at or after `since` in the last
/// [`COUNT_EVENT_TAIL_BYTES`] of `security_audit.jsonl` (older rows are not
/// read: the log is append-only, so the window's rows are at its end).
/// Absent or unreadable log ⇒ 0; unparsable lines are skipped.
pub fn count_event_type_since(
    home_dir: &Path,
    event_type: &str,
    since: chrono::DateTime<Utc>,
) -> usize {
    count_event_type_since_in_tail(home_dir, event_type, since, COUNT_EVENT_TAIL_BYTES)
}

fn count_event_type_since_in_tail(
    home_dir: &Path,
    event_type: &str,
    since: chrono::DateTime<Utc>,
    max_bytes: u64,
) -> usize {
    let Some(content) = read_audit_tail(home_dir, max_bytes) else {
        return 0;
    };
    content
        .lines()
        // Cheap pre-filter: most lines are other event types.
        .filter(|line| line.contains(event_type))
        .filter_map(|line| serde_json::from_str::<AuditEvent>(line).ok())
        .filter(|event| event.event_type == event_type)
        .filter(|event| {
            chrono::DateTime::parse_from_rfc3339(&event.timestamp)
                .is_ok_and(|t| t.with_timezone(&Utc) >= since)
        })
        .count()
}

/// Log an AI caller's refused attempt to create an employee under a name that
/// is reserved because an employee of that name was removed
/// (`duduclaw_core::agent_trash`). `requested` must already be a validated
/// agent id; `path_kind` / `reason` are fixed tokens chosen by the code, never
/// caller text.
pub fn log_agent_name_reserved(
    home_dir: &Path,
    caller: &str,
    requested: &str,
    path_kind: &str,
    reason: &str,
) {
    let event = AuditEvent::new(
        "agent_name_reserved",
        caller,
        Severity::Warning,
        serde_json::json!({
            "requested_name": requested,
            "path_kind": path_kind,
            "reason": reason,
        }),
    );
    append_audit_event(home_dir, &event);
}

/// Log an employee removal performed by an AI caller (MCP `agent_remove`).
pub fn log_agent_removed(home_dir: &Path, caller: &str, subject: &str) {
    let event = AuditEvent::new(
        "agent_removed",
        caller,
        Severity::Warning,
        serde_json::json!({
            "subject": subject,
            "moved_to_trash": true,
        }),
    );
    append_audit_event(home_dir, &event);
}

/// Log a skill quarantine event.
pub fn log_skill_quarantined(home_dir: &Path, agent_id: &str, skill_name: &str, reason: &str) {
    let event = AuditEvent::new(
        "skill_quarantined",
        agent_id,
        Severity::Warning,
        serde_json::json!({
            "skill_name": skill_name,
            "reason": reason,
        }),
    );
    append_audit_event(home_dir, &event);
}

// ── Tool call audit trail ─────────────────────────────────────

/// Log a successful MCP tool call for post-action audit verification.
///
/// Written to `tool_calls.jsonl` (separate from security_audit.jsonl)
/// so the action claim verifier can cross-reference agent outputs.
pub fn append_tool_call(
    home_dir: &Path,
    agent_id: &str,
    tool_name: &str,
    params_summary: &str,
    success: bool,
) {
    append_tool_call_with_extras(home_dir, agent_id, tool_name, params_summary, success, &[])
}

/// Variant of [`append_tool_call`] that attaches additional fields to the
/// audit record. Used by shared-wiki writes to record `claimed_authors_in_content`
/// and `matches_caller` (RFC-22 Decision 4-D, Phase 3 W2) so post-hoc audit
/// can detect when an agent wrote a wiki page that *claims* multi-agent
/// authorship but only one caller actually invoked the tool — e.g. the
/// 5/5 trace where agnes wrote a "## DuDuClaw PM 觀點" section after the
/// pm spawn failed.
///
/// Extras are attached as top-level JSON fields. They MUST NOT collide with
/// the canonical fields (`timestamp`, `agent_id`, `tool_name`, `params_summary`,
/// `success`); when collision occurs the canonical field wins.
///
/// B1 (OS security line P0): every line gains a `_prev_hash` SHA-256 chain
/// field via [`crate::audit_chain::append_chained_line`] — see that module's
/// doc comment for the concurrency and rotation-boundary contract. File
/// creation mode (0600, tightened on drift) is unchanged from before B1.
pub fn append_tool_call_with_extras(
    home_dir: &Path,
    agent_id: &str,
    tool_name: &str,
    params_summary: &str,
    success: bool,
    extras: &[(&str, serde_json::Value)],
) {
    let path = home_dir.join("tool_calls.jsonl");
    let map = tool_call_record(agent_id, tool_name, params_summary, success, extras);
    if let Err(e) = duduclaw_core::with_file_lock(&path, || {
        maybe_rotate_tool_calls(&path);
        crate::audit_chain::append_chained_line_locked(&path, map, Some(SECURITY_AUDIT_FILE_MODE))
    }) {
        warn!("Failed to write tool call record to {}: {e}", path.display());
    }
}

/// Persist the same masked, chained tool-call record before releasing protected
/// content. Lock, write and sync failures must cause the caller to refuse access.
pub fn try_append_tool_call_with_extras(
    home_dir: &Path,
    agent_id: &str,
    tool_name: &str,
    params_summary: &str,
    success: bool,
    extras: &[(&str, serde_json::Value)],
) -> Result<(), String> {
    let path = home_dir.join("tool_calls.jsonl");
    let map = tool_call_record(agent_id, tool_name, params_summary, success, extras);
    duduclaw_core::with_file_lock(&path, || {
        // Refuse non-files before rotation could move an invalid target away.
        crate::audit_chain::chained_len(&path)?;
        maybe_rotate_tool_calls(&path);
        crate::audit_chain::append_chained_line_locked(&path, map, Some(SECURITY_AUDIT_FILE_MODE))?;
        // The chained writer writes directly to File. Keep the family lock
        // until the appended bytes and (on Unix) directory entry are durable.
        std::fs::OpenOptions::new().append(true).open(&path)?.sync_all()?;
        #[cfg(unix)]
        std::fs::File::open(home_dir)?.sync_all()?;
        Ok(())
    }).map_err(|e| e.to_string())
}

fn tool_call_record(
    agent_id: &str,
    tool_name: &str,
    params_summary: &str,
    success: bool,
    extras: &[(&str, serde_json::Value)],
) -> serde_json::Map<String, serde_json::Value> {
    const RESERVED: &[&str] = &[
        "timestamp",
        "agent_id",
        "tool_name",
        "params_summary",
        "success",
    ];
    let mut map = serde_json::Map::new();
    map.insert("timestamp".into(), Utc::now().to_rfc3339().into());
    map.insert("agent_id".into(), agent_id.into());
    map.insert("tool_name".into(), tool_name.into());
    let declaration = tool_name == "credential_declare";
    let summary = if declaration { "credential declaration (arguments redacted)" } else { params_summary };
    map.insert("params_summary".into(), mask_sensitive_text(summary).into());
    map.insert("success".into(), success.into());
    if declaration { map.insert("arguments_redacted".into(), true.into()); }
    for (key, value) in extras {
        // Rejected declarations may smuggle arbitrary text into any argument
        // or error detail. Do not preserve any caller-derived declaration data.
        if declaration { continue; }
        if RESERVED.contains(key) {
            warn!(
                "tool_call extra field '{key}' collides with canonical name; ignored"
            );
            continue;
        }
        map.insert((*key).to_string(), mask_sensitive_json(value));
    }
    // F5-D: a call made inside a goal round names the round's task (the
    // gateway sets it at spawn), so readers can tell it apart from a
    // conversation by the same employee.
    if !map.contains_key("task_id") {
        if let Some(task_id) = duduclaw_core::host_task_id() {
            map.insert("task_id".into(), task_id.into());
        }
    }
    // A call made for a person names them (the gateway sets
    // `DUDUCLAW_ON_BEHALF_OF` at spawn; a malformed value is left out). The
    // host value always replaces an extra of the same name.
    if let Some(principal) = duduclaw_core::host_principal() {
        map.insert("on_behalf_of".into(), principal.to_string().into());
    }

    // Usage identity comes only from the gateway's spawn environment. A
    // dispatched run has its own identity, separate from an upstream turn.
    map.remove("session_id");
    map.remove("turn_id");
    let identity_pair = if std::env::var_os(duduclaw_core::ENV_DISPATCH_SESSION).is_some()
        || std::env::var_os(duduclaw_core::ENV_DISPATCH_RUN_ID).is_some() {
        (duduclaw_core::ENV_DISPATCH_SESSION, duduclaw_core::ENV_DISPATCH_RUN_ID)
    } else {
        (duduclaw_core::ENV_TRUST_SESSION_ID, duduclaw_core::ENV_TRUST_TURN_ID)
    };
    if let (Ok(session), Ok(turn)) = (std::env::var(identity_pair.0), std::env::var(identity_pair.1)) {
        let valid = |s: &str| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control);
        if valid(&session) && valid(&turn) {
            map.insert("session_id".into(), session.into());
            map.insert("turn_id".into(), turn.into());
        }
    }

    map
}

// ── R4: input capture (TraceElephant) ─────────────────────────

/// Cap on the serialized (masked) input stored per tool-call record.
/// Chars, not bytes — truncation is CJK-safe via `truncate_chars`.
pub const AUDIT_INPUT_MAX_CHARS: usize = 4096;

/// Maximum JSON nesting depth walked by the masker; deeper values are
/// replaced wholesale (defensive bound against pathological inputs).
const MASK_MAX_DEPTH: usize = 16;

/// Key names whose values are always masked (case-insensitive exact match
/// on the key, never substring — project convention 2).
const SENSITIVE_KEYS: &[&str] = &[
    "token",
    "access_token",
    "refresh_token",
    "id_token",
    "secret",
    "client_secret",
    "corpsecret",
    "password",
    "passwd",
    "api_key",
    "apikey",
    "authorization",
    "auth",
    "credential",
    "credentials",
    "cookie",
    "session_key",
    "private_key",
    "signing_key",
    "webhook_secret",
];

/// Value prefixes that mark a string as a credential regardless of its key
/// (well-known secret formats). Anchored `starts_with`, never substring.
const SENSITIVE_VALUE_PREFIXES: &[&str] = &[
    "sk-ant-",
    "sk-proj-",
    "xoxb-",
    "xoxp-",
    "xapp-",
    "ghp_",
    "gho_",
    "github_pat_",
    "AKIA",
    "Bearer ",
    "Basic ",
    "Token ",
    "glpat-",
];

fn is_sensitive_key(key: &str) -> bool {
    SENSITIVE_KEYS.iter().any(|k| key.eq_ignore_ascii_case(k))
}

fn is_sensitive_value(v: &str) -> bool {
    SENSITIVE_VALUE_PREFIXES.iter().any(|p| v.starts_with(p))
}

/// Build a regex alternation of [`SENSITIVE_KEYS`], tolerating `-`/`_`
/// interchange: header spellings like `x-api-key` / `Api-Key` must match the
/// `api_key` entry even though the constant list only spells it with an
/// underscore (2026-08 H2/H3 review PoC: `x-api-key: sk-live-abc123` was
/// previously unmasked).
fn sensitive_keys_pattern() -> String {
    SENSITIVE_KEYS
        .iter()
        .map(|k| regex::escape(k).replace('_', "[-_]"))
        .collect::<Vec<_>>()
        .join("|")
}

/// Recursively mask secret-looking values inside a JSON tree. Returns a new
/// value (never mutates the input). Masking happens **before** the size cap
/// so a truncated record can never end mid-secret.
pub fn mask_sensitive_json(v: &serde_json::Value) -> serde_json::Value {
    mask_at_depth(v, 0)
}

fn mask_at_depth(v: &serde_json::Value, depth: usize) -> serde_json::Value {
    if depth > MASK_MAX_DEPTH {
        return serde_json::Value::String("***depth-capped***".into());
    }
    match v {
        serde_json::Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, val) in map {
                let safe_key = crate::credential_detect::mask(k);
                if is_sensitive_key(k) {
                    out.insert(safe_key, serde_json::Value::String("***".into()));
                } else {
                    out.insert(safe_key, mask_at_depth(val, depth + 1));
                }
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(items) => serde_json::Value::Array(
            items.iter().map(|i| mask_at_depth(i, depth + 1)).collect(),
        ),
        serde_json::Value::String(s) if is_sensitive_value(s) => {
            serde_json::Value::String("***".into())
        }
        serde_json::Value::String(s) => serde_json::Value::String(mask_sensitive_text(s)),
        other => other.clone(),
    }
}

// ── B3b: tool RESULT text capture (GroundEval evidence source) ────────────
//
// `mask_sensitive_json` above walks a structured JSON *input* tree by key.
// A tool's RESULT is free text — sometimes a serialized JSON object dumped
// into the MCP `text` block (many handlers `serde_json::to_string(_pretty)`
// a struct), sometimes prose, sometimes both — so it has no key tree to
// walk. These three patterns scan the rendered text for secret-shaped
// substrings instead, most-specific-first so an already-masked span is
// never re-matched by a looser later pass.

/// Cap on the serialized (masked) tool RESULT text stored per tool-call
/// record. Chars, not bytes — CJK-safe via `truncate_chars`. Deliberately
/// smaller than [`AUDIT_INPUT_MAX_CHARS`]: this exists purely as B3
/// grounding-precheck evidence (GroundEval, arXiv:2606.22737) — a
/// contiguous-run overlap check needs the tool's key wording, not its full
/// payload.
pub const AUDIT_RESULT_TEXT_MAX_CHARS: usize = 2000;

/// Matches `"<KEY>":"<value>"` (optionally spaced) as produced when a tool
/// result embeds a JSON object as its text. Case-insensitive on the key
/// against [`SENSITIVE_KEYS`]; the value group tolerates escaped quotes.
static SENSITIVE_TEXT_JSON_KV_RE: LazyLock<Regex> = LazyLock::new(|| {
    let keys = sensitive_keys_pattern();
    Regex::new(&format!(r#"(?i)"({keys})"\s*:\s*"((?:[^"\\]|\\.)*)""#))
        .expect("static SENSITIVE_TEXT_JSON_KV_RE must compile")
});

/// Matches plain `<key>: <value>` / `<key>=<value>` text (not JSON-quoted),
/// e.g. a handler's narrated summary line, and consumes the **rest of the
/// line** as the value (H2 review PoC: `password: correct horse battery
/// staple` previously only masked the first whitespace-delimited token,
/// leaving the rest of the passphrase in the clear — over-masking the whole
/// line is the accepted tradeoff, project security convention 4).
///
/// The left boundary is deliberately NOT `\b`: Rust's `regex` crate treats
/// CJK ideographs as Unicode word characters, so `\b` never fires at a
/// CJK↔ASCII seam (H3 PoC: `密碼password: hunter2` has no boundary between
/// `碼` and `p`, so the old `\bpassword\b` never matched). Instead the left
/// side is a capturing group that matches start-of-string or any non-ASCII
/// -word-char — including CJK — and the replacement re-emits that captured
/// character so nothing is eaten from the surrounding text. The right side
/// keeps `\b` (only ASCII suffix collisions like `mypassword`/`token_count`
/// are a concern there, and Unicode `\b` still filters those correctly).
static SENSITIVE_TEXT_PLAIN_KV_RE: LazyLock<Regex> = LazyLock::new(|| {
    let keys = sensitive_keys_pattern();
    Regex::new(&format!(r#"(?i)(^|[^A-Za-z0-9_])({keys})\b\s*[:=]\s*([^\n]+)"#))
        .expect("static SENSITIVE_TEXT_PLAIN_KV_RE must compile")
});

/// Matches a bare [`SENSITIVE_VALUE_PREFIXES`] token wherever it appears in
/// free text (unlike [`is_sensitive_value`], not anchored to a whole-string
/// match) — catches a leaked credential pasted mid-sentence into a tool's
/// narrated result. Case-insensitive (H2 PoC: `bearer eyJ...` lowercase was
/// previously unmatched since the prefix list only spells `Bearer `).
static SENSITIVE_TEXT_VALUE_TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| {
    let alts: Vec<String> = SENSITIVE_VALUE_PREFIXES
        .iter()
        .map(|p| regex::escape(p))
        .collect();
    Regex::new(&format!(r#"(?i)(?:{})[^\s"')\]}}]*"#, alts.join("|")))
        .expect("static SENSITIVE_TEXT_VALUE_TOKEN_RE must compile")
});

/// Matches a `<scheme>://<user>:<password>@` connection-string credential
/// segment (postgres/mongodb/redis/amqp/mysql/…) and masks only the password
/// half, keeping `scheme://user:` and the trailing `@` intact for context
/// (H3 PoC: `postgres://admin:Sup3rS3cret@db.internal:5432/prod`).
static SENSITIVE_TEXT_CONN_STRING_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)([a-z][a-z0-9+.-]*://[^/\s:@]+:)[^@\s]+(@)"#)
        .expect("static SENSITIVE_TEXT_CONN_STRING_RE must compile")
});

/// Matches a Telegram Bot API URL path segment (`/bot<id>:<token>`), masking
/// only the token half (H3 PoC:
/// `https://api.telegram.org/bot7123456789:AAH9xQabc/sendMessage`).
static SENSITIVE_TEXT_TELEGRAM_BOT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(/bot\d+:)[A-Za-z0-9_-]+"#)
        .expect("static SENSITIVE_TEXT_TELEGRAM_BOT_RE must compile")
});

/// Matches a Slack Incoming Webhook URL, masking the secret path segment
/// after `services/` (H3: `hooks.slack.com/services/...` leaks the webhook
/// credential in the URL path itself).
static SENSITIVE_TEXT_SLACK_WEBHOOK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(hooks\.slack\.com/services/)[A-Za-z0-9/]+"#)
        .expect("static SENSITIVE_TEXT_SLACK_WEBHOOK_RE must compile")
});

/// Best-effort masking for free-text tool **result** output (as opposed to
/// [`mask_sensitive_json`], which walks a structured JSON *input* tree).
/// Six passes, in this specific order: JSON key/value, bare
/// credential-prefixed tokens, connection-string passwords, Telegram bot
/// URLs, Slack webhook URLs, then plain `key: value`.
///
/// The prefix pass deliberately runs BEFORE the plain-kv pass, not after:
/// [`SENSITIVE_VALUE_PREFIXES`] includes multi-word prefixes like
/// `"Bearer "`, so a value like `authorization: Bearer xyz123` must be
/// caught by the prefix pass's whitespace-tolerant match on `Bearer xyz123`
/// as a whole. The plain-kv pass now consumes the rest of the line as its
/// value (H2 fix — see its own doc comment), so running it first would no
/// longer strand an orphaned token either way, but the prefix/conn-string/
/// URL passes stay first on principle: they identify a credential by its
/// *shape*, independent of any recognized key name, so they should get the
/// first look at the raw text.
///
/// Bias: over-masking is acceptable, under-masking is not (project security
/// convention 4 — gates fail closed). This is a heuristic scan, not a
/// guarantee — it shares the same key/prefix allowlists as
/// [`mask_sensitive_json`] (now `-`/`_`-tolerant, see [`sensitive_keys_pattern`]).
pub fn mask_sensitive_text(text: &str) -> String {
    let run_masked = duduclaw_core::run_credential::redact(text);
    let credential_masked = crate::credential_detect::mask(&run_masked);
    let text = credential_masked.as_str();
    let masked = SENSITIVE_TEXT_JSON_KV_RE.replace_all(text, |caps: &regex::Captures| {
        format!("\"{}\":\"***\"", &caps[1])
    });
    let masked = SENSITIVE_TEXT_VALUE_TOKEN_RE.replace_all(&masked, "***");
    let masked = SENSITIVE_TEXT_CONN_STRING_RE.replace_all(&masked, "${1}***${2}");
    let masked = SENSITIVE_TEXT_TELEGRAM_BOT_RE.replace_all(&masked, "${1}***");
    let masked = SENSITIVE_TEXT_SLACK_WEBHOOK_RE.replace_all(&masked, "${1}***");
    let masked = SENSITIVE_TEXT_PLAIN_KV_RE.replace_all(&masked, |caps: &regex::Captures| {
        format!("{}{}: ***", &caps[1], &caps[2])
    });
    masked.into_owned()
}

/// Read-only verb tokens: a tool name whose `_`-split tokens include one of
/// these is treated as read-only and its input is **not** captured (it left
/// no state change to reconstruct). Token equality, never substring —
/// `tasks_list` matches via its `list` token, `enlist_agent` does not.
/// Conservative bias: unknown names count as state-changing (capture more,
/// masked — audit completeness wins).
const READONLY_VERB_TOKENS: &[&str] = &[
    "list", "get", "read", "search", "status", "stats", "ls", "info", "recent", "summary",
];

/// `true` when every heuristic agrees the tool only reads state.
pub fn is_readonly_tool_name(name: &str) -> bool {
    name.split('_')
        .any(|tok| READONLY_VERB_TOKENS.iter().any(|v| tok.eq_ignore_ascii_case(v)))
}

/// Variant of [`append_tool_call`] that additionally captures the tool's
/// **input arguments** and **result text** (R4 — record full inputs, not
/// just outcomes; B3b — record output text too, so the B3 grounding
/// pre-check in `dispatch_engine.rs` has evidence to compare a claim
/// against instead of perpetually observing `ResultTextMissing`).
///
/// Behavior:
/// - `input = None` or a read-only tool name ⇒ no `input`/`input_truncated`
///   fields (same skip rule as before B3b).
/// - Otherwise the record gains `input` (masked via [`mask_sensitive_json`],
///   serialized, capped at [`AUDIT_INPUT_MAX_CHARS`] chars) and
///   `input_truncated: bool`.
/// - `result_text = None` or an empty/all-whitespace string ⇒ no
///   `result_text`/`result_text_truncated` fields. Otherwise the record
///   gains `result_text` (masked via [`mask_sensitive_text`], capped at
///   [`AUDIT_RESULT_TEXT_MAX_CHARS`] chars) and, only when truncation
///   actually happened, `result_text_truncated: true`. Captured
///   unconditionally on both success AND error (an error tool's text is
///   still useful context — `check_grounded` already excludes
///   `is_error` evidence from grounding, so this never lets a failed call
///   masquerade as supporting evidence).
///
/// Old consumers keep working: every field here is additive and optional.
pub fn append_tool_call_with_input(
    home_dir: &Path,
    agent_id: &str,
    tool_name: &str,
    params_summary: &str,
    success: bool,
    input: Option<&serde_json::Value>,
    result_text: Option<&str>,
) {
    let mut extras: Vec<(&str, serde_json::Value)> = Vec::new();
    if let Some(raw) = input {
        if !is_readonly_tool_name(tool_name) {
            let masked = mask_sensitive_json(raw);
            let serialized = masked.to_string();
            let truncated = serialized.chars().count() > AUDIT_INPUT_MAX_CHARS;
            let rendered = if truncated {
                duduclaw_core::truncate_chars(&serialized, AUDIT_INPUT_MAX_CHARS)
            } else {
                serialized
            };
            extras.push(("input", serde_json::Value::String(rendered)));
            extras.push(("input_truncated", serde_json::Value::Bool(truncated)));
        }
    }
    if let Some(raw_result) = result_text {
        let masked = mask_sensitive_text(raw_result);
        if !masked.trim().is_empty() {
            let truncated = masked.chars().count() > AUDIT_RESULT_TEXT_MAX_CHARS;
            let rendered = if truncated {
                duduclaw_core::truncate_chars(&masked, AUDIT_RESULT_TEXT_MAX_CHARS)
            } else {
                masked
            };
            extras.push(("result_text", serde_json::Value::String(rendered)));
            if truncated {
                extras.push(("result_text_truncated", serde_json::Value::Bool(true)));
            }
        }
    }
    append_tool_call_with_extras(home_dir, agent_id, tool_name, params_summary, success, &extras)
}

/// Log an MCP dispatch-gate REJECTION (WP-H2 §1.3, Gap (c)).
///
/// Every guard in `McpDispatcher::dispatch_tool_call` (scope check, the
/// `denied_tools`/`allowed_tools` capability gate, the PORTICO task-scoped
/// grant gate, …) previously returned a JSON-RPC error straight to the
/// caller without ever writing to `tool_calls.jsonl` — "the tool ran" was
/// recorded, but "the tool was BLOCKED" left no trace at all. That is the
/// same failure-leaves-no-trace defect class this project has hit before
/// (OTP silent-fail, the WP-A10 BUG-1 attribution gap): evidence consumers
/// that read this file (`recent_actions.rs`'s self-action feed, the
/// dashboard's change tab, the goal-loop MAV judge's audit digest) could
/// never see a blocked attempt, so an agent asked "did you try X?" would
/// truthfully-but-misleadingly say "no" about a call it DID attempt and was
/// denied.
///
/// Always written (never gated by `is_state_changing` — a rejected call
/// changed nothing, but the attempt itself is exactly the kind of self-action
/// this audit trail exists to answer questions about).
///
/// `error_class` is a short, machine-stable token — e.g. `"insufficient_scope"`,
/// `"capability_grant_missing"`, `"denied_tools"`, `"allowed_tools"` — chosen
/// to read consistently with the credential-resolution line's
/// `describe().last_resolve.error_class` field (commercial/docs/
/// DESIGN-credentials-doctrine-2026-08.md §4.3's note that both lines should
/// share one field-naming convention for "failures must leave a trace").
///
/// `input`, when provided, is masked via [`mask_sensitive_json`] and capped
/// the same way [`append_tool_call_with_input`] caps a successful call's
/// input — unlike that function, this one does NOT skip capture for
/// read-only tool names: visibility into *why a call was blocked* matters
/// regardless of whether the tool itself would have mutated state.
pub fn append_tool_call_denied(
    home_dir: &Path,
    agent_id: &str,
    tool_name: &str,
    error_class: &str,
    detail: &str,
    input: Option<&serde_json::Value>,
) {
    let mut extras: Vec<(&str, serde_json::Value)> =
        vec![("error_class", serde_json::Value::String(error_class.to_string()))];
    if let Some(raw) = input {
        let masked = mask_sensitive_json(raw);
        let serialized = masked.to_string();
        let truncated = serialized.chars().count() > AUDIT_INPUT_MAX_CHARS;
        let rendered = if truncated {
            duduclaw_core::truncate_chars(&serialized, AUDIT_INPUT_MAX_CHARS)
        } else {
            serialized
        };
        extras.push(("input", serde_json::Value::String(rendered)));
        extras.push(("input_truncated", serde_json::Value::Bool(truncated)));
    }
    let params_summary = format!("denied ({error_class}): {}", duduclaw_core::truncate_chars(&mask_sensitive_text(detail), 200));
    append_tool_call_with_extras(home_dir, agent_id, tool_name, &params_summary, false, &extras);
}

/// Read tool call records for a specific agent within a time window.
///
/// Uses `flock(LOCK_SH)` to prevent reading partially-written lines
/// while `append_tool_call()` holds `LOCK_EX`.
pub fn read_tool_calls_since(
    home_dir: &Path,
    agent_id: &str,
    since: &str,
) -> Vec<serde_json::Value> {
    let path = home_dir.join("tool_calls.jsonl");
    let file = match std::fs::File::open(&path) {
        Ok(f) => f,
        Err(_) => return Vec::new(),
    };

    // Acquire shared lock to prevent reading during a concurrent write
    let _ = duduclaw_core::platform::flock_shared(&file);

    use std::io::Read;
    let mut content = String::new();
    let mut reader = std::io::BufReader::new(file);
    if reader.read_to_string(&mut content).is_err() {
        return Vec::new();
    }

    // Fallback to 0 seconds ago (empty window) if `since` is unparseable,
    // to avoid accidentally including old records.
    // Apply 2-second grace period to handle clock precision issues between
    // the dispatcher recording dispatch_start and the MCP server recording
    // tool call timestamps (review round 2).
    let since_dt = chrono::DateTime::parse_from_rfc3339(since)
        .map(|dt| dt.with_timezone(&chrono::Utc) - chrono::Duration::seconds(2))
        .unwrap_or_else(|_| chrono::Utc::now());

    content
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|record| {
            let matches_agent = record
                .get("agent_id")
                .and_then(|v| v.as_str())
                .is_some_and(|id| id == agent_id);
            let after_since = record
                .get("timestamp")
                .and_then(|v| v.as_str())
                .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
                .is_some_and(|dt| dt.with_timezone(&chrono::Utc) >= since_dt);
            matches_agent && after_since
        })
        .collect()
}

/// Most bytes [`read_session_tool_calls`] reads from the end of
/// `tool_calls.jsonl` and from the end of its one rotated backup.
pub const SESSION_TOOL_CALLS_TAIL_BYTES: u64 = 4 * 1024 * 1024;

/// Most rows [`read_session_tool_calls`] returns (the newest are kept).
const SESSION_TOOL_CALLS_MAX_ROWS: usize = 2000;

/// Tool-call rows of one employee in one session: every row of `turn_id`
/// (when given) plus every row stamped at or after `since`. Rows without a
/// `session_id`, or of another employee or session, never match (exact
/// equality on each field).
///
/// Reads under the stable family sidecar lock the writer holds across
/// rotation and append (same lock as the gateway's pending-confirmation
/// reader), so a rotation cannot happen mid-read. The lock wait is bounded
/// by `lock_wait` (`with_file_lock_timeout`): a lock not acquired in time is
/// an [`std::io::ErrorKind::TimedOut`] error, never an unbounded wait. When
/// the live file fits in the read bound, the tail of `tool_calls.jsonl.old`
/// is read too: the window may straddle a rotation. Bounded: at most
/// [`SESSION_TOOL_CALLS_TAIL_BYTES`] from each file and
/// [`SESSION_TOOL_CALLS_MAX_ROWS`] rows.
///
/// A missing file (or an empty agent / session id) is `Ok` with no rows;
/// an unavailable lock or an unreadable file is `Err` — the caller must
/// treat that as "unknown", not as "no rows". Unparsable lines are skipped.
pub fn read_session_tool_calls(
    home_dir: &Path,
    agent_id: &str,
    session_id: &str,
    turn_id: Option<&str>,
    since: chrono::DateTime<Utc>,
    lock_wait: std::time::Duration,
) -> std::io::Result<Vec<serde_json::Value>> {
    if agent_id.is_empty() || session_id.is_empty() {
        return Ok(Vec::new());
    }
    let turn_id = turn_id.filter(|t| !t.is_empty());
    let path = home_dir.join("tool_calls.jsonl");
    let backup = path.with_extension("jsonl.old");
    let (old, live) = duduclaw_core::with_file_lock_timeout(&path, lock_wait, || {
        let (live, whole) = read_file_tail(&path, SESSION_TOOL_CALLS_TAIL_BYTES)?;
        let old = if whole {
            read_file_tail(&backup, SESSION_TOOL_CALLS_TAIL_BYTES)?.0
        } else {
            String::new()
        };
        Ok((old, live))
    })?;

    let mut rows: Vec<serde_json::Value> = old
        .lines()
        .chain(live.lines())
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|row| {
            let field = |name: &str| row.get(name).and_then(|v| v.as_str());
            if field("agent_id") != Some(agent_id) || field("session_id") != Some(session_id) {
                return false;
            }
            let same_turn = turn_id.is_some_and(|t| field("turn_id") == Some(t));
            let in_window = field("timestamp")
                .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
                .is_some_and(|dt| dt.with_timezone(&Utc) >= since);
            same_turn || in_window
        })
        .collect();
    if rows.len() > SESSION_TOOL_CALLS_MAX_ROWS {
        rows.drain(..rows.len() - SESSION_TOOL_CALLS_MAX_ROWS);
    }
    Ok(rows)
}

/// The last `max_bytes` of `path`, starting at a line boundary (a partial
/// first line is dropped), and whether the whole file was read. A missing
/// file reads as empty and whole.
fn read_file_tail(path: &Path, max_bytes: u64) -> std::io::Result<(String, bool)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((String::new(), true)),
        Err(e) => return Err(e),
    };
    let len = file.metadata()?.len();
    let start = len.saturating_sub(max_bytes);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(max_bytes).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    if start == 0 {
        return Ok((text.into_owned(), true));
    }
    Ok((text.split_once('\n').map_or(String::new(), |(_, rest)| rest.to_string()), false))
}

/// Rotation threshold for `tool_calls.jsonl`, in bytes.
///
/// Raised from 5 MB to 16 MB (2026-08 M4 review): B3b's `result_text`
/// capture added a second capped free-text field to every record, pushing
/// average record size up roughly 50-100% versus the input-only design this
/// cap was originally sized for — the old 5 MB threshold was rotating (and
/// thus losing) the audit trail well ahead of the original retention
/// intent. 16 MB restores a comparable retention window; per-record size is
/// still independently bounded by [`AUDIT_INPUT_MAX_CHARS`] and
/// [`AUDIT_RESULT_TEXT_MAX_CHARS`], so this only affects *how many* records
/// accumulate before rotation, not how large any single one can get.
pub const TOOL_CALLS_ROTATION_MAX_BYTES: u64 = 16 * 1024 * 1024; // 16 MB

/// Rotate `tool_calls.jsonl` if it exceeds [`TOOL_CALLS_ROTATION_MAX_BYTES`].
///
/// Renames the current file to `.jsonl.old` (overwriting any previous backup)
/// and starts a fresh file. Only checks file size every 64 calls to avoid
/// a `metadata()` syscall on every tool call (review R3-L1).
/// The caller holds the stable family sidecar lock across rotation and append.
///
/// B1: the hash chain deliberately does NOT continue in-band across this
/// rotation (see `crate::audit_chain`'s module doc, "Rotation boundary
/// semantics") — the next append to `path` starts a fresh chain at genesis.
/// The rotation boundary itself is instead recorded as an ordinary,
/// chained `audit_chain_rotated` event carrying the rotated-away file's
/// final-line hash, so the two files stay forensically linkable without an
/// in-band assertion that a second rotation would silently invalidate.
fn maybe_rotate_tool_calls(path: &std::path::Path) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static CALL_COUNT: AtomicU32 = AtomicU32::new(0);

    // Check every 64 calls (~1 metadata syscall per 64 tool invocations)
    if !CALL_COUNT.fetch_add(1, Ordering::Relaxed).is_multiple_of(64) {
        return;
    }

    if let Ok(meta) = std::fs::metadata(path)
        && meta.len() > TOOL_CALLS_ROTATION_MAX_BYTES {
            let backup = path.with_extension("jsonl.old");
            // Capture the tail hash BEFORE renaming — best-effort: if the
            // process dies between this read and the rename, the file is
            // simply not rotated this call and a later call retries. If it
            // dies between the rename and the rotation-event write below,
            // the rotation itself still happened correctly (the new file
            // still starts at genesis on its own) — only the forensic
            // cross-link event is lost, not any audit data.
            let old_tail_hash = crate::audit_chain::last_line_hash(path).ok();
            // Missing files need no rotation; the family lock serializes writers.
            match std::fs::rename(path, &backup) {
                Ok(()) => {
                    if let Some(home_dir) = path.parent() {
                        log_audit_chain_rotated(
                            home_dir,
                            "tool_calls.jsonl",
                            old_tail_hash.as_deref(),
                        );
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => warn!("Failed to rotate tool_calls.jsonl: {e}"),
            }
        }
}

/// Log the rotation boundary of a hash-chained JSONL audit file (B1). Fired
/// by [`maybe_rotate_tool_calls`] whenever `tool_calls.jsonl` is rotated to
/// `.jsonl.old` — see `crate::audit_chain`'s module doc for why the new
/// file's chain restarts at genesis instead of continuing in-band, and why
/// THIS event is what anchors the two files together instead. `agent_id` is
/// the fixed sentinel `"system"` (rotation is a mechanical housekeeping
/// action, not attributable to any one agent's turn).
fn log_audit_chain_rotated(home_dir: &Path, file_name: &str, old_tail_hash: Option<&str>) {
    let event = AuditEvent::new(
        "audit_chain_rotated",
        "system",
        Severity::Info,
        serde_json::json!({
            "file": file_name,
            "old_tail_hash": old_tail_hash,
        }),
    );
    append_audit_event(home_dir, &event);
}

/// Log a tool hallucination detection event.
pub fn log_tool_hallucination(
    home_dir: &Path,
    agent_id: &str,
    claimed_action: &str,
    expected_tool: &str,
) {
    let event = AuditEvent::new(
        "tool_hallucination",
        agent_id,
        Severity::Critical,
        serde_json::json!({
            "claimed_action": claimed_action,
            "expected_tool": expected_tool,
            "explanation": "Agent claimed to perform an action without calling the corresponding MCP tool",
        }),
    );
    append_audit_event(home_dir, &event);
}

/// [`log_tool_hallucination`] for a rate-limited workspace claim (mail /
/// calendar / sheets / docs / tasks on the channel-reply path): the same
/// Critical `tool_hallucination` row plus `suppressed_since_last_row`, the
/// number of identical (employee, claim family) occurrences that were
/// counted but not written since the previous row, and
/// `limiter_overflow_total`, how many staff claims since start were not
/// audited because the rate limiter's table was full.
///
/// Unlike the best-effort writers, the writer-lock wait is bounded by
/// `lock_wait` ([`crate::audit_chain::append_chained_line_within`]) and
/// every failure (lock timeout, serialization, write) is returned: the
/// caller must not treat the row as written on `Err`.
pub fn log_workspace_claim_hallucination(
    home_dir: &Path,
    agent_id: &str,
    claimed_action: &str,
    expected_tool: &str,
    suppressed_since_last_row: u64,
    limiter_overflow_total: u64,
    lock_wait: std::time::Duration,
) -> std::io::Result<()> {
    let event = AuditEvent::new(
        "tool_hallucination",
        agent_id,
        Severity::Critical,
        serde_json::json!({
            "claimed_action": claimed_action,
            "expected_tool": expected_tool,
            "explanation": "Agent claimed to perform an action without calling the corresponding MCP tool",
            "suppressed_since_last_row": suppressed_since_last_row,
            "limiter_overflow_total": limiter_overflow_total,
        }),
    );
    let serde_json::Value::Object(map) = serde_json::to_value(&event)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?
    else {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "audit event must be an object"));
    };
    crate::audit_chain::append_chained_line_within(&home_dir.join("security_audit.jsonl"), map, lock_wait)
}

/// Log an OS ground-truth reconciliation discrepancy (P3-3).
///
/// `unaccounted_count` = observed OS events (writes outside the workspace roots
/// or outbound connections) with no tool call to explain them — a possible
/// sandbox escape / hidden side effect. `missing_count` = successful tool calls
/// that claimed a footprint-leaving effect yet left no observed footprint — a
/// possible false success. Always Critical: any discrepancy is worth forensic
/// attention.
pub fn log_os_discrepancy(
    home_dir: &Path,
    agent_id: &str,
    unaccounted_count: usize,
    missing_count: usize,
) {
    let event = AuditEvent::new(
        "os_reconcile_discrepancy",
        agent_id,
        Severity::Critical,
        serde_json::json!({
            "unaccounted_count": unaccounted_count,
            "missing_count": missing_count,
            "explanation": "OS ground-truth reconciliation found agent side effects \
                            with no matching tool call (unaccounted) and/or tool calls \
                            with no matching OS footprint (missing)",
        }),
    );
    append_audit_event(home_dir, &event);
}

// ── Killswitch / Safety Filter audit events ───────────────────

/// Log a safety word trigger event.
pub fn log_safety_word(
    home_dir: &Path,
    agent_id: &str,
    scope: &str,
    user_id: &str,
    action: &str,
) {
    let event = AuditEvent::new(
        "safety_word_triggered",
        agent_id,
        Severity::Critical,
        serde_json::json!({
            "scope": scope,
            "user_id": user_id,
            "action": action,
        }),
    );
    append_audit_event(home_dir, &event);
}

/// Log a circuit breaker trip event.
pub fn log_circuit_breaker_trip(
    home_dir: &Path,
    agent_id: &str,
    scope: &str,
    reason: &str,
) {
    let event = AuditEvent::new(
        "circuit_breaker_tripped",
        agent_id,
        Severity::Warning,
        serde_json::json!({
            "scope": scope,
            "reason": reason,
        }),
    );
    append_audit_event(home_dir, &event);
}

/// Record the first denial in a breaker cooldown without recording message text.
pub fn log_circuit_breaker_deny(
    home_dir: &Path,
    agent_id: &str,
    scope: &str,
    retry_after_secs: u64,
) {
    let event = AuditEvent::new(
        "circuit_breaker_denied",
        agent_id,
        Severity::Info,
        serde_json::json!({ "scope": scope, "retry_after_secs": retry_after_secs }),
    );
    append_audit_event(home_dir, &event);
}

/// Log a failsafe level change event.
pub fn log_failsafe_change(
    home_dir: &Path,
    agent_id: &str,
    scope: &str,
    from_level: &str,
    to_level: &str,
    reason: &str,
) {
    let severity = if to_level.contains("L4") || to_level.contains("L3") {
        Severity::Critical
    } else {
        Severity::Warning
    };
    let event = AuditEvent::new(
        "failsafe_level_changed",
        agent_id,
        severity,
        serde_json::json!({
            "scope": scope,
            "from": from_level,
            "to": to_level,
            "reason": reason,
        }),
    );
    append_audit_event(home_dir, &event);
}

// ── B5: OS-level events (OS security line P0 §2 支柱二) ────────────────
//
// Four new generators, following the existing `log_*` convenience-
// constructor pattern (`log_soul_drift`, `log_failsafe_change`, …). Every
// call routes through `append_audit_event`, so every OS event automatically
// gets the B1 hash chain for free — no separate wiring needed here.

/// Log a successful OS update APPLY (device target — the appliance A/B
/// image update pipeline `duduclaw_gateway::handlers::stage_and_apply_device_update`
/// drives). Fired once `sysupdate` reports success AND the installed slot
/// has been confirmed to match what was staged — NOT the same moment as
/// "the new slot booted successfully", which is [`log_os_update_blessed`]/
/// [`log_os_rollback_detected`], recorded on a LATER boot.
///
/// `actor` is the caller identity where one exists (an agent id for the
/// `os_apply_update` MCP tool path) or the fixed sentinel `"device"` for the
/// dashboard-triggered path, which has no agent context at this call site.
pub fn log_os_update_applied(home_dir: &Path, actor: &str, target: &str, version: &str) {
    let event = AuditEvent::new(
        "os_update_applied",
        actor,
        Severity::Warning,
        serde_json::json!({
            "target": target,
            "version": version,
        }),
    );
    append_audit_event(home_dir, &event);
}

/// Log that a previously-applied OS update survived its post-reboot boot
/// assessment (`systemd-bless-boot status` reporting `good`/`clean`) — the
/// update is now blessed and the bootloader will not auto-roll-back to the
/// previous slot. Fired from `update_report_reconcile.rs::reconcile_device`'s
/// `BootVerdict::Good` branch.
pub fn log_os_update_blessed(home_dir: &Path, agent_id: &str) {
    let event = AuditEvent::new("os_update_blessed", agent_id, Severity::Info, serde_json::json!({}));
    append_audit_event(home_dir, &event);
}

/// Log that the bootloader auto-rolled-back a failed OS update
/// (`systemd-bless-boot status` reporting `bad`). Always Critical: this is
/// exactly the "silent regression" scenario tamper-evident/auditable OS
/// state exists to surface — the device is now running an OLDER version
/// than whatever was most recently applied, without any explicit rollback
/// action having been taken by an operator or agent. Fired from
/// `update_report_reconcile.rs::reconcile_device`'s `BootVerdict::Bad`
/// branch.
pub fn log_os_rollback_detected(home_dir: &Path, agent_id: &str) {
    let event = AuditEvent::new(
        "os_rollback_detected",
        agent_id,
        Severity::Critical,
        serde_json::json!({}),
    );
    append_audit_event(home_dir, &event);
}

/// Log an accepted `config.toml` write via the dashboard's
/// `system.update_config` RPC — same shape/spirit as the pre-existing
/// `delegation_config_changed` event for the sibling `delegation.set` RPC.
/// `changes` is the human-readable change list the handler already builds
/// for its own success response (e.g. `"gateway.bind = \"0.0.0.0\" (restart
/// required)"`) — reused verbatim rather than re-deriving a second
/// before/after diff.
pub fn log_config_changed(home_dir: &Path, actor_email: &str, actor_role: &str, changes: &[String]) {
    let event = AuditEvent::new(
        "config_changed",
        "dashboard",
        Severity::Warning,
        serde_json::json!({
            "actor_email": actor_email,
            "actor_role": actor_role,
            "changes": changes,
        }),
    );
    append_audit_event(home_dir, &event);
}

/// Log a gateway boot (B5). Fired exactly once per `start_gateway` call,
/// early, from `duduclaw-gateway::server`. `image_version` is the
/// `IMAGE_VERSION=` field out of `/etc/os-release`
/// (`duduclaw_gateway::os_update::running_image_version`) when running on an
/// appliance image, `None` off-appliance — `duduclaw-security` cannot read
/// that itself (`duduclaw-gateway` depends on `duduclaw-security`, not the
/// other way around), so the caller resolves it and passes the value in.
pub fn log_os_boot(home_dir: &Path, image_version: Option<&str>) {
    let event = AuditEvent::new(
        "os_boot",
        "system",
        Severity::Info,
        serde_json::json!({ "image_version": image_version }),
    );
    append_audit_event(home_dir, &event);
}

#[cfg(test)]
#[path = "audit_strict_tests.rs"]
mod strict_tests;

#[cfg(test)]
mod tests {
    #[test]
    fn circuit_breaker_denial_is_chained_without_message_text() {
        let home = tempfile::tempdir().unwrap();
        super::log_circuit_breaker_trip(home.path(), "employee", "webchat:scope", "content repetition");
        super::log_circuit_breaker_deny(home.path(), "employee", "webchat:scope", 49);
        let path = home.path().join("security_audit.jsonl");
        let log = std::fs::read_to_string(&path).unwrap();
        let row: serde_json::Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
        assert_eq!(row["event_type"], "circuit_breaker_denied");
        assert_eq!(row["severity"], "info");
        assert_eq!(row["details"], serde_json::json!({"scope": "webchat:scope", "retry_after_secs": 49}));
        assert!(crate::audit_chain::verify_chain(&path).unwrap().is_intact());
    }

    #[test]
    fn tool_writer_family_lock_child() {
        use std::io::Write;
        let Some(home) = std::env::var_os("DUDUCLAW_TOOL_LOCK_TEST") else { return; };
        println!("READY");
        std::io::stdout().flush().unwrap();
        super::append_tool_call(std::path::Path::new(&home), "test", "db_select", "", true);
    }

    #[test]
    fn tool_writer_rotation_waits_for_family_snapshot_lock() {
        use std::io::BufRead;
        let home = fresh_home();
        let path = home.join("tool_calls.jsonl");
        // A valid legacy row large enough to rotate on the fresh child's first call.
        let record = serde_json::json!({"padding":"x".repeat(super::TOOL_CALLS_ROTATION_MAX_BYTES as usize)});
        let body = format!("{record}\n");
        std::fs::write(&path, &body).unwrap();
        let (mut child, _output) = duduclaw_core::with_file_lock(&path, || {
            let mut child = std::process::Command::new(std::env::current_exe()?)
                .args(["--exact", "audit::tests::tool_writer_family_lock_child", "--nocapture"])
                .env("DUDUCLAW_TOOL_LOCK_TEST", &home)
                .stdout(std::process::Stdio::piped()).spawn()?;
            let mut output = std::io::BufReader::new(child.stdout.take().unwrap());
            let mut line = String::new();
            loop {
                assert_ne!(output.read_line(&mut line)?, 0);
                if line.trim() == "READY" { break; }
                line.clear();
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert!(!path.with_extension("jsonl.old").exists());
            assert_eq!(std::fs::metadata(&path)?.len(), body.len() as u64);
            Ok((child, output))
        }).unwrap();
        assert!(child.wait().unwrap().success());
        assert_eq!(std::fs::read_to_string(path.with_extension("jsonl.old")).unwrap(), body);
        assert!(crate::audit_chain::verify_chain(&path).unwrap().is_intact());
        let value: serde_json::Value = serde_json::from_str(std::fs::read_to_string(&path).unwrap().trim()).unwrap();
        assert_eq!(value["tool_name"], "db_select");
        assert_eq!(value["_prev_hash"], crate::audit_chain::genesis_hash());
        std::fs::remove_dir_all(home).unwrap();
    }

    use super::*;

    pub(super) fn fresh_home() -> std::path::PathBuf {
        // No uuid dep in this crate — pid + monotonic counter + nanos is
        // unique enough for a test scratch dir.
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let p = std::env::temp_dir().join(format!(
            "dudu-audit-{}-{}-{nanos}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn read_last_record(home: &std::path::Path) -> serde_json::Value {
        let body = std::fs::read_to_string(home.join("tool_calls.jsonl")).unwrap();
        serde_json::from_str(body.lines().last().unwrap()).unwrap()
    }

    // ── Masking ─────────────────────────────────────────

    #[test]
    fn mask_replaces_sensitive_keys_recursively() {
        let v = serde_json::json!({
            "title": "deploy",
            "api_key": "sk-live-abcdef",
            "nested": { "PASSWORD": "hunter2", "note": "ok" },
            "list": [ { "client_secret": "s3cr3t" } ],
        });
        let m = mask_sensitive_json(&v);
        assert_eq!(m["title"], "deploy");
        assert_eq!(m["api_key"], "***");
        assert_eq!(m["nested"]["PASSWORD"], "***", "case-insensitive key match");
        assert_eq!(m["nested"]["note"], "ok");
        assert_eq!(m["list"][0]["client_secret"], "***");
    }

    #[test]
    fn mask_detects_secret_value_prefixes() {
        let v = serde_json::json!({
            "content": "sk-ant-api03-verylongsecrettoken",
            "header": "Bearer eyJhbGciOi...",
            "plain": "sk8er boy", // no match — anchored prefix only
        });
        let m = mask_sensitive_json(&v);
        let c = m["content"].as_str().unwrap();
        assert!(c.ends_with("***") && !c.contains("verylongsecrettoken"));
        assert!(m["header"].as_str().unwrap().ends_with("***"));
        assert_eq!(m["plain"], "sk8er boy");
    }

    #[test]
    fn mask_key_match_is_exact_not_substring() {
        // `token_count` must NOT be masked (only exact key `token` is).
        let v = serde_json::json!({ "token_count": 42, "token": "abc" });
        let m = mask_sensitive_json(&v);
        assert_eq!(m["token_count"], 42);
        assert_eq!(m["token"], "***");
    }

    #[test]
    fn mask_depth_cap_never_recurses_forever() {
        let mut v = serde_json::json!("leaf");
        for _ in 0..40 {
            v = serde_json::json!({ "inner": v });
        }
        let m = mask_sensitive_json(&v);
        assert!(m.to_string().contains("depth-capped"));
    }

    #[test]
    fn mask_is_cjk_safe_on_prefixed_values() {
        // Multi-byte content behind a secret prefix is fully masked.
        let v = serde_json::json!({ "content": "Bearer 憑證繁體中文金鑰內容" });
        let m = mask_sensitive_json(&v);
        assert!(m["content"].as_str().unwrap().ends_with("***"));
    }

    // ── B3b: result-text masking ─────────────────────────

    #[test]
    fn mask_text_masks_json_kv_pairs_embedded_in_free_text() {
        let text = r#"Connected. {"api_key":"sk-live-abcdef","status":"ok"}"#;
        let masked = mask_sensitive_text(text);
        assert!(masked.contains(r#""api_key":"***""#));
        assert!(!masked.contains("sk-live-abcdef"));
        assert!(masked.contains(r#""status":"ok""#), "non-secret key untouched");
    }

    #[test]
    fn mask_text_masks_plain_key_value_lines() {
        let text = "Login succeeded.\ntoken: abc.def.ghi\nuser: agnes";
        let masked = mask_sensitive_text(text);
        assert!(masked.contains("token: ***"));
        assert!(!masked.contains("abc.def.ghi"));
        assert!(masked.contains("user: agnes"), "non-secret key untouched");
    }

    #[test]
    fn mask_text_masks_bare_value_prefix_tokens_mid_sentence() {
        let text = "here is the token you asked for: sk-ant-api03-verylongsecrettoken, keep it safe";
        let masked = mask_sensitive_text(text);
        assert!(!masked.contains("verylongsecrettoken"));
        assert!(masked.contains("***"));
    }

    #[test]
    fn mask_text_key_match_is_word_boundary_not_substring() {
        // `author` must survive even though it contains the letters of `auth`.
        let text = "author: agnes, authorization: Bearer xyz123";
        let masked = mask_sensitive_text(text);
        assert!(masked.contains("author: agnes"), "author must not be masked");
        assert!(!masked.contains("xyz123"));
    }

    #[test]
    fn mask_text_is_cjk_safe() {
        let text = "查詢結果：password: 憑證繁體中文密碼內容 完成";
        let masked = mask_sensitive_text(text); // must not panic on multi-byte content
        assert!(masked.contains("password: ***"));
        assert!(!masked.contains("憑證繁體中文密碼內容"));
    }

    #[test]
    fn mask_text_leaves_plain_prose_untouched() {
        let text = "Refund policy: 30 days from purchase, receipt required.";
        assert_eq!(mask_sensitive_text(text), text);
    }

    // ── 2026-08 H2/H3 review PoCs ─────────────────────────

    #[test]
    fn mask_text_masks_basic_auth_header() {
        // H2 PoC: SENSITIVE_VALUE_PREFIXES previously had no "Basic "/"Token "
        // entries, so an Authorization: Basic header leaked the base64
        // credential in full.
        let text = "Authorization: Basic YWRtaW46c3VwZXJzZWNyZXQ=";
        let masked = mask_sensitive_text(text);
        assert!(!masked.contains("YWRtaW46c3VwZXJzZWNyZXQ="));
        assert!(masked.contains("***"));
    }

    #[test]
    fn mask_text_masks_lowercase_bearer_token() {
        // H2 PoC: SENSITIVE_TEXT_VALUE_TOKEN_RE had no `(?i)` flag, so a
        // lowercase `bearer` prefix (as some clients/log lines render it)
        // sailed through unmasked.
        let text = "authorization: bearer eyJhbGciOiJIUzI1NiJ9.xxx.yyy";
        let masked = mask_sensitive_text(text);
        assert!(!masked.contains("eyJhbGciOiJIUzI1NiJ9.xxx.yyy"));
        assert!(masked.contains("***"));
    }

    #[test]
    fn mask_text_masks_full_multiword_passphrase() {
        // H2 PoC: the plain-kv pass previously only consumed the first
        // whitespace-delimited token, leaving the rest of a multi-word
        // secret (e.g. a diceware passphrase) in the clear.
        let text = "password: correct horse battery staple";
        let masked = mask_sensitive_text(text);
        assert!(!masked.contains("correct horse battery staple"));
        assert!(!masked.contains("horse"), "must not leak any word of the passphrase");
        assert!(masked.contains("password: ***"));
    }

    #[test]
    fn mask_text_masks_connection_string_password() {
        // H3 PoC: DB/queue connection-string passwords (postgres, mongodb,
        // redis, amqp, ...) were not recognized as a secret shape at all.
        let text = "postgres://admin:Sup3rS3cret@db.internal:5432/prod";
        let masked = mask_sensitive_text(text);
        assert!(!masked.contains("Sup3rS3cret"));
        // C1 masks the complete credential-bearing connection string,
        // including its account and endpoint, before the legacy passes.
        assert_eq!(masked, "[已遮罩的連線字串]");
    }

    #[test]
    fn mask_text_masks_telegram_bot_url_token() {
        // H3 PoC: a Telegram Bot API URL embeds the bot token directly in
        // the path — no recognized key name, no recognized value prefix.
        let text = "https://api.telegram.org/bot7123456789:AAH9xQabc/sendMessage";
        let masked = mask_sensitive_text(text);
        assert!(!masked.contains("AAH9xQabc"));
        assert!(masked.contains("/bot7123456789:***/sendMessage"));
    }

    #[test]
    fn mask_text_masks_slack_webhook_path() {
        // H3: Slack incoming-webhook URLs carry the credential in the URL
        // path itself.
        let text = "posting to https://hooks.slack.com/services/T00/B00/XXXXXXXXXXXXXXXXXXXXXXXX ok";
        let masked = mask_sensitive_text(text);
        assert!(!masked.contains("T00/B00/XXXXXXXXXXXXXXXXXXXXXXXX"));
        assert!(masked.contains("hooks.slack.com/services/***"));
    }

    #[test]
    fn mask_text_masks_hyphenated_key_spelling() {
        // H3 PoC: SENSITIVE_KEYS spells this "api_key" (underscore); a
        // hyphenated header spelling like `x-api-key` previously escaped
        // both the JSON-kv and plain-kv passes entirely.
        let text = "x-api-key: sk-live-abc123";
        let masked = mask_sensitive_text(text);
        assert!(!masked.contains("sk-live-abc123"));
        assert!(masked.contains("x-api-key: ***"));
    }

    #[test]
    fn mask_text_masks_key_immediately_after_cjk_text() {
        // H3 PoC: Rust's `regex` crate treats CJK ideographs as Unicode
        // word characters, so a plain `\b`-anchored key regex never fires
        // at a CJK↔ASCII seam — `密碼password: hunter2` previously left the
        // secret fully exposed because `\bpassword\b` never matched.
        let text = "使用者密碼password: hunter2secret";
        let masked = mask_sensitive_text(text);
        assert!(!masked.contains("hunter2secret"));
        assert!(masked.contains("password: ***"));
        assert!(masked.contains("使用者密碼"), "CJK prefix text must survive untouched");
    }

    // ── B3b: result-text capture records ─────────────────

    #[test]
    fn result_text_captured_and_masked_for_success() {
        let home = fresh_home();
        append_tool_call_with_input(
            &home,
            "agnes",
            "memory_search",
            "ok",
            true,
            None,
            Some(r#"Refund policy: 30 days. {"api_key":"sk-live-xyz"}"#),
        );
        let rec = read_last_record(&home);
        let stored = rec["result_text"].as_str().unwrap();
        assert!(stored.contains("Refund policy: 30 days"));
        assert!(!stored.contains("sk-live-xyz"), "secret in result must be masked");
        assert!(rec.get("result_text_truncated").is_none(), "no marker when untruncated");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn result_text_captured_for_error_outcome_too() {
        let home = fresh_home();
        append_tool_call_with_input(
            &home,
            "agnes",
            "odoo_partner_search",
            "ok",
            false,
            None,
            Some("Odoo error: permission denied"),
        );
        let rec = read_last_record(&home);
        assert_eq!(rec["success"], false);
        assert_eq!(rec["result_text"], "Odoo error: permission denied");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn result_text_skipped_when_none_or_empty() {
        let home = fresh_home();
        append_tool_call_with_input(&home, "agnes", "tasks_create", "ok", true, None, None);
        append_tool_call_with_input(&home, "agnes", "tasks_create", "ok", true, None, Some("   "));
        let body = std::fs::read_to_string(home.join("tool_calls.jsonl")).unwrap();
        for line in body.lines() {
            let rec: serde_json::Value = serde_json::from_str(line).unwrap();
            assert!(rec.get("result_text").is_none(), "no result_text expected: {line}");
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn oversized_result_text_truncated_with_marker_cjk_safe() {
        let home = fresh_home();
        let big = "繁體中文結果".repeat(1000); // > AUDIT_RESULT_TEXT_MAX_CHARS
        append_tool_call_with_input(&home, "agnes", "memory_search", "ok", true, None, Some(&big));
        let rec = read_last_record(&home);
        assert_eq!(rec["result_text_truncated"], true);
        assert!(
            rec["result_text"].as_str().unwrap().chars().count() <= AUDIT_RESULT_TEXT_MAX_CHARS
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Gate-activation check (B3b task requirement #3): before this change,
    /// every `tool_calls.jsonl` row lacked `result_text`, so
    /// `duduclaw_core::grounding::check_grounded` could only ever observe
    /// `ResultTextMissing` for production evidence — the B3 pre-check in
    /// `dispatch_engine.rs` was permanently degraded/inert. This test drives
    /// the real writer (`append_tool_call_with_input`) then feeds the
    /// persisted row straight into the shared `duduclaw-core` grounding
    /// primitive (the same one `dispatch_engine::grounding_precheck` wraps)
    /// to prove the evidence source is now live, without needing to touch
    /// `dispatch_engine.rs` itself.
    #[test]
    fn result_text_activates_grounding_evidence_end_to_end() {
        use duduclaw_core::grounding::{check_grounded, GroundingOutcome, ToolEvidence};

        let home = fresh_home();
        append_tool_call_with_input(
            &home,
            "agnes",
            "memory_search",
            "ok",
            true,
            None,
            Some("Refund policy: 30 days from purchase, receipt required."),
        );
        let rec = read_last_record(&home);

        let evidence = vec![ToolEvidence {
            tool_name: rec["tool_name"].as_str().unwrap().to_string(),
            result_text: rec["result_text"].as_str().map(String::from),
            // Fix-2 C1b added this field to the shared struct; unset here
            // keeps this pre-existing audit.rs test's behavior unchanged
            // (mechanical fixup, no audit.rs production logic touched).
            input_text: None,
            is_error: !rec["success"].as_bool().unwrap(),
        }];

        // Claim overlaps the tool evidence → Grounded, not ResultTextMissing.
        let grounded = check_grounded(
            "Refund policy: 30 days from purchase, receipt required.",
            &evidence,
            Some("memory_search"),
            12,
        );
        assert_eq!(
            grounded,
            GroundingOutcome::Grounded {
                tool_name: "memory_search".to_string()
            }
        );

        // Claim does NOT overlap the same evidence → NotGrounded (still not
        // ResultTextMissing — the gate genuinely evaluates now).
        let not_grounded = check_grounded(
            "I handled the request successfully.",
            &evidence,
            Some("memory_search"),
            12,
        );
        assert_eq!(not_grounded, GroundingOutcome::NotGrounded);
        let _ = std::fs::remove_dir_all(&home);
    }

    // ── File permissions ──────────────────────────────────

    #[cfg(unix)]
    #[test]
    fn tool_calls_jsonl_is_created_and_kept_at_0600() {
        use std::os::unix::fs::PermissionsExt;

        let home = fresh_home();
        append_tool_call_with_input(&home, "agnes", "tasks_create", "ok", true, None, None);
        let path = home.join("tool_calls.jsonl");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "fresh file must be 0600, got {mode:#o}");

        // Upgraded installs: a pre-existing world-readable file gets
        // tightened on the next append, not left as-is.
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o644);
        std::fs::set_permissions(&path, perms).unwrap();
        append_tool_call_with_input(&home, "agnes", "tasks_create", "ok", true, None, None);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "existing file must be tightened, got {mode:#o}");
        let _ = std::fs::remove_dir_all(&home);
    }

    // ── M4: rotation cap ──────────────────────────────────

    #[test]
    fn rotation_cap_raised_to_16mb() {
        // M4 review: result_text (B3b) roughly doubled average record size
        // under the old 5 MB cap, over-shortening retention. Locks in the
        // raised cap so a future edit can't silently shrink it back down.
        assert_eq!(TOOL_CALLS_ROTATION_MAX_BYTES, 16 * 1024 * 1024);
    }

    // ── Read-only heuristic ─────────────────────────────

    #[test]
    fn readonly_tool_names_by_verb_token() {
        assert!(is_readonly_tool_name("tasks_list"));
        assert!(is_readonly_tool_name("memory_search"));
        assert!(is_readonly_tool_name("wiki_read"));
        assert!(is_readonly_tool_name("cost_summary"));
        assert!(is_readonly_tool_name("inference_status"));
        // State-changing (and unknown-verb) names capture input.
        assert!(!is_readonly_tool_name("agent_update_soul"));
        assert!(!is_readonly_tool_name("tasks_create"));
        assert!(!is_readonly_tool_name("wiki_write"));
        assert!(!is_readonly_tool_name("totally_new_tool"));
        // Token equality, not substring: `enlist` ≠ `list`.
        assert!(!is_readonly_tool_name("enlist_agent"));
    }

    // ── Input capture records ───────────────────────────

    #[test]
    fn input_captured_masked_for_state_changing_tool() {
        let home = fresh_home();
        let input = serde_json::json!({ "title": "發布", "api_key": "sk-live-xyz" });
        append_tool_call_with_input(&home, "agnes", "tasks_create", "ok", true, Some(&input), None);
        let rec = read_last_record(&home);
        assert_eq!(rec["tool_name"], "tasks_create");
        assert_eq!(rec["success"], true);
        let stored = rec["input"].as_str().unwrap();
        assert!(stored.contains("發布"));
        assert!(!stored.contains("sk-live-xyz"), "secret must be masked");
        assert_eq!(rec["input_truncated"], false);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn input_skipped_for_readonly_tool_and_none() {
        let home = fresh_home();
        let input = serde_json::json!({ "query": "q" });
        append_tool_call_with_input(&home, "agnes", "memory_search", "ok", true, Some(&input), None);
        append_tool_call_with_input(&home, "agnes", "tasks_create", "ok", true, None, None);
        let body = std::fs::read_to_string(home.join("tool_calls.jsonl")).unwrap();
        for line in body.lines() {
            let rec: serde_json::Value = serde_json::from_str(line).unwrap();
            assert!(rec.get("input").is_none(), "no input field expected: {line}");
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn oversized_input_truncated_with_marker_cjk_safe() {
        let home = fresh_home();
        // > AUDIT_INPUT_MAX_CHARS of multi-byte content.
        let big = "繁體中文稽核".repeat(1500);
        let input = serde_json::json!({ "content": big });
        append_tool_call_with_input(&home, "agnes", "wiki_write", "ok", true, Some(&input), None);
        let rec = read_last_record(&home);
        assert_eq!(rec["input_truncated"], true);
        assert!(rec["input"].as_str().unwrap().chars().count() <= AUDIT_INPUT_MAX_CHARS);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn legacy_rows_and_new_rows_coexist() {
        // Backward compatibility: a pre-R4 row (no input fields) and a new
        // row parse through the same consumer path.
        let home = fresh_home();
        append_tool_call(&home, "agnes", "agent_update_soul", "ok: hash=abc", true);
        append_tool_call_with_input(
            &home,
            "agnes",
            "agent_update_soul",
            "ok: hash=def",
            true,
            Some(&serde_json::json!({ "content": "soul text" })),
            None,
        );
        let since = "2000-01-01T00:00:00Z";
        let rows = read_tool_calls_since(&home, "agnes", since);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].get("input").is_none());
        assert!(rows[1].get("input").is_some());
        // Canonical fields present on both shapes.
        for r in &rows {
            assert!(r.get("timestamp").is_some());
            assert!(r.get("params_summary").is_some());
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    // ── WP-10A: git/SSH/GPG credential env grant audit ─────────────────

    #[test]
    fn git_credentials_granted_is_audited_with_names_only_never_values() {
        let home = fresh_home();
        log_git_credentials_granted(&home, "agnes", &["SSH_AUTH_SOCK", "GNUPGHOME"]);

        let events = read_recent_events(&home, 10);
        assert_eq!(events.len(), 1, "exactly one audit row for the grant");
        let e = &events[0];
        assert_eq!(e.event_type, "git_credentials_env_granted");
        assert_eq!(e.agent_id, "agnes");
        assert!(
            matches!(e.severity, Severity::Warning),
            "handing over the operator's push/sign identity must be at least Warning"
        );
        let names: Vec<&str> = e.details["env_names"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["SSH_AUTH_SOCK", "GNUPGHOME"]);

        // Never a value anywhere in the record — only the two known names.
        let raw = serde_json::to_string(e).unwrap();
        assert!(!raw.contains("/tmp"), "no path/value should leak into the audit record");

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn strict_tool_call_writer_preserves_record_format_and_chain() {
        let home = fresh_home();
        let extras = [("tool", serde_json::json!("odoo_read")),
            ("agent_id", serde_json::json!("forged"))];
        append_tool_call_with_extras(&home, "alice", "odoo_identity", "identity decision", true, &extras);
        try_append_tool_call_with_extras(&home, "alice", "odoo_identity", "identity decision", true, &extras).unwrap();
        let path = home.join("tool_calls.jsonl");
        let text = std::fs::read_to_string(&path).unwrap();
        let rows: Vec<serde_json::Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(rows.len(), 2);
        for row in &rows {
            assert_eq!(row["agent_id"], "alice");
            assert_eq!(row["tool_name"], "odoo_identity");
            assert_eq!(row["params_summary"], "identity decision");
            assert_eq!(row["success"], true);
            assert_eq!(row["tool"], "odoo_read");
            assert!(row["timestamp"].is_string());
        }
        assert_eq!(crate::audit_chain::verify_chain(&path).unwrap(),
            crate::audit_chain::ChainVerifyResult::Intact { lines_checked: 2 });
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn strict_tool_call_writer_returns_error_for_directory_target() {
        let home = fresh_home();
        let path = home.join("tool_calls.jsonl");
        std::fs::create_dir(&path).unwrap();
        assert!(try_append_tool_call_with_extras(&home, "alice", "odoo_identity", "identity decision", true, &[]).is_err());
        assert!(path.is_dir());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[cfg(unix)]
    fn assert_security_audit_permissions(strict: bool, existing: bool) {
        use std::os::unix::fs::PermissionsExt;
        use crate::audit_chain::{verify_chain, ChainVerifyResult};

        let home = fresh_home();
        let path = home.join("security_audit.jsonl");
        let event = AuditEvent::new("permission_test", "agnes", Severity::Info, serde_json::json!({}));
        if existing {
            append_audit_event(&home, &event);
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o644);
        }

        if strict {
            try_append_audit_event(&home, &event).unwrap();
        } else {
            append_audit_event(&home, &event);
        }

        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(verify_chain(&path).unwrap(), ChainVerifyResult::Intact {
            lines_checked: if existing { 2 } else { 1 },
        });
        std::fs::remove_dir_all(home).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn append_audit_event_creates_owner_only_file() {
        assert_security_audit_permissions(false, false);
    }

    #[cfg(unix)]
    #[test]
    fn try_append_audit_event_creates_owner_only_file() {
        assert_security_audit_permissions(true, false);
    }

    #[cfg(unix)]
    #[test]
    fn append_audit_event_tightens_existing_file_and_preserves_chain() {
        assert_security_audit_permissions(false, true);
    }

    #[cfg(unix)]
    #[test]
    fn try_append_audit_event_tightens_existing_file_and_preserves_chain() {
        assert_security_audit_permissions(true, true);
    }

    // ── B1: hash chain integration on the two production writers ─────

    #[test]
    fn security_audit_jsonl_rows_are_chained_and_verify_intact() {
        let home = fresh_home();
        log_soul_drift(&home, "agnes", "hash-a", "hash-b");
        log_skill_quarantined(&home, "agnes", "some-skill", "policy violation");
        log_tool_hallucination(&home, "agnes", "claimed X", "expected_tool");

        let path = home.join("security_audit.jsonl");
        let result = crate::audit_chain::verify_chain(&path).unwrap();
        assert_eq!(
            result,
            crate::audit_chain::ChainVerifyResult::Intact { lines_checked: 3 }
        );

        // Existing typed reader still parses every row — the new `_prev_hash`
        // field is additive and `AuditEvent` has no `deny_unknown_fields`.
        let events = read_recent_events(&home, 10);
        assert_eq!(events.len(), 3);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn tool_calls_jsonl_rows_are_chained_and_verify_intact() {
        let home = fresh_home();
        append_tool_call(&home, "agnes", "tasks_list", "ok", true);
        append_tool_call_with_input(
            &home,
            "agnes",
            "tasks_create",
            "ok",
            true,
            Some(&serde_json::json!({ "title": "x" })),
            None,
        );
        append_tool_call_denied(&home, "agnes", "runtime_install", "denied_tools", "blocked", None);

        let path = home.join("tool_calls.jsonl");
        let result = crate::audit_chain::verify_chain(&path).unwrap();
        assert_eq!(
            result,
            crate::audit_chain::ChainVerifyResult::Intact { lines_checked: 3 }
        );

        // Existing generic-JSON readers still see every row untouched.
        let since = "2000-01-01T00:00:00Z";
        let rows = read_tool_calls_since(&home, "agnes", since);
        assert_eq!(rows.len(), 3);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn tampering_a_security_audit_row_is_detected() {
        let home = fresh_home();
        log_soul_drift(&home, "agnes", "hash-a", "hash-b");
        log_skill_quarantined(&home, "agnes", "some-skill", "reason");

        let path = home.join("security_audit.jsonl");
        let body = std::fs::read_to_string(&path).unwrap();
        let mut lines: Vec<String> = body.lines().map(String::from).collect();
        assert!(lines[0].contains("hash-a"));
        lines[0] = lines[0].replace("hash-a", "hash-TAMPERED");
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();

        let result = crate::audit_chain::verify_chain(&path).unwrap();
        assert_eq!(result, crate::audit_chain::ChainVerifyResult::Broken { line_number: 2 });
        let _ = std::fs::remove_dir_all(&home);
    }

    // ── B5: OS-level event generators ─────────────────────────────

    #[test]
    fn os_update_applied_carries_target_and_version() {
        let home = fresh_home();
        log_os_update_applied(&home, "device", "device", "2026.09.01");
        let events = read_recent_events(&home, 10);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, "os_update_applied");
        assert_eq!(events[0].agent_id, "device");
        assert!(matches!(events[0].severity, Severity::Warning));
        assert_eq!(events[0].details["target"], "device");
        assert_eq!(events[0].details["version"], "2026.09.01");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn os_update_blessed_is_info_severity() {
        let home = fresh_home();
        log_os_update_blessed(&home, "agnes");
        let events = read_recent_events(&home, 10);
        assert_eq!(events[0].event_type, "os_update_blessed");
        assert!(matches!(events[0].severity, Severity::Info));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn os_rollback_detected_is_always_critical() {
        let home = fresh_home();
        log_os_rollback_detected(&home, "agnes");
        let events = read_recent_events(&home, 10);
        assert_eq!(events[0].event_type, "os_rollback_detected");
        assert!(
            matches!(events[0].severity, Severity::Critical),
            "a silent auto-rollback must always be Critical"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn config_changed_records_actor_and_change_list() {
        let home = fresh_home();
        let changes = vec![
            "logging.level = \"debug\"".to_string(),
            "gateway.bind = \"0.0.0.0\" (restart required)".to_string(),
        ];
        log_config_changed(&home, "owner@example.com", "owner", &changes);
        let events = read_recent_events(&home, 10);
        assert_eq!(events[0].event_type, "config_changed");
        assert_eq!(events[0].agent_id, "dashboard");
        assert!(matches!(events[0].severity, Severity::Warning));
        assert_eq!(events[0].details["actor_email"], "owner@example.com");
        assert_eq!(events[0].details["actor_role"], "owner");
        assert_eq!(events[0].details["changes"].as_array().unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn os_boot_records_image_version_when_present_and_null_when_absent() {
        let home = fresh_home();
        log_os_boot(&home, Some("2026.09.01"));
        log_os_boot(&home, None);
        let events = read_recent_events(&home, 10);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event_type, "os_boot");
        assert_eq!(events[0].details["image_version"], "2026.09.01");
        assert!(events[1].details["image_version"].is_null());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn audit_chain_rotated_carries_file_and_old_tail_hash() {
        let home = fresh_home();
        log_audit_chain_rotated(&home, "tool_calls.jsonl", Some("deadbeef"));
        let events = read_recent_events(&home, 10);
        assert_eq!(events[0].event_type, "audit_chain_rotated");
        assert_eq!(events[0].agent_id, "system");
        assert_eq!(events[0].details["file"], "tool_calls.jsonl");
        assert_eq!(events[0].details["old_tail_hash"], "deadbeef");
        let _ = std::fs::remove_dir_all(&home);
    }
}

#[cfg(test)]
mod credential_sink_tests {
    use super::*;

    #[test]
    fn tool_json_and_text_mask_contextual_credentials() {
        let input = serde_json::json!({"prompt":"帳號 alice@example.com 密碼：fixture-value"});
        assert!(!mask_sensitive_json(&input).to_string().contains("fixture-value"));
        assert!(!mask_sensitive_text("password: fixture-value").contains("fixture-value"));
    }

    #[test]
    fn tool_text_over_scan_limit_is_not_stored_unscanned() {
        let text = format!("{} password: fixture-value", "x".repeat(crate::credential_detect::MAX_SCAN_BYTES));
        assert!(!mask_sensitive_text(&text).contains("fixture-value"));
    }
    #[test]
    fn tool_append_boundary_masks_summary_extras_and_denied_detail() {
        let home = super::tests::fresh_home();
        append_tool_call_with_extras(&home, "tester", "tasks_create", "密碼：fixture-summary", true,
            &[("note", serde_json::json!("password: fixture-extra"))]);
        let detail = format!("{}password: fixture-denial", "字".repeat(190));
        append_tool_call_denied(&home, "tester", "tasks_create", "denied", &detail, None);
        let raw = std::fs::read_to_string(home.join("tool_calls.jsonl")).unwrap();
        for secret in ["fixture-summary", "fixture-extra", "fixture-denial", "fixture-"] {
            assert!(!raw.contains(secret));
        }
        std::fs::remove_dir_all(home).unwrap();
    }

}

#[cfg(test)]
mod rm166_untrusted_caller_audit_tests {
    use super::*;

    #[test]
    fn rm166_untrusted_caller_refusals_are_counted_by_type_and_window() {
        let home = super::tests::fresh_home();
        log_hook_untrusted_caller(&home, "alice", "Write");
        log_hook_untrusted_caller(&home, "bob", "Bash");
        log_git_credentials_granted(&home, "alice", &["SSH_AUTH_SOCK"]);
        // An old refusal outside the window is not counted.
        let mut old = AuditEvent::new(EVENT_HOOK_UNTRUSTED_CALLER, "carol", Severity::Warning, serde_json::json!({}));
        old.timestamp = (Utc::now() - chrono::Duration::hours(30)).to_rfc3339();
        append_audit_event(&home, &old);

        let since = Utc::now() - chrono::Duration::hours(24);
        assert_eq!(count_event_type_since(&home, EVENT_HOOK_UNTRUSTED_CALLER, since), 2);
        let raw = std::fs::read_to_string(home.join("security_audit.jsonl")).unwrap();
        assert!(raw.contains(EVENT_HOOK_UNTRUSTED_CALLER) && raw.contains("Write"));
        // Absent log ⇒ 0.
        let empty = super::tests::fresh_home();
        assert_eq!(count_event_type_since(&empty, EVENT_HOOK_UNTRUSTED_CALLER, since), 0);
        std::fs::remove_dir_all(home).unwrap();
        std::fs::remove_dir_all(empty).unwrap();
    }

    fn rows(home: &Path) -> Vec<AuditEvent> {
        std::fs::read_to_string(home.join("security_audit.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    /// RM-166 round 2 (finding 4): one refusal row per (claimed id, minute).
    #[test]
    fn rm166b_refusals_are_deduped_per_claimed_id_and_minute() {
        let home = super::tests::fresh_home();
        let t0 = chrono::DateTime::parse_from_rfc3339("2026-11-09T10:15:05Z").unwrap().with_timezone(&Utc);
        for i in 0..50 {
            log_hook_untrusted_caller_at(&home, "alice", "Write", t0 + chrono::Duration::seconds(i % 50));
        }
        log_hook_untrusted_caller_at(&home, "bob", "Bash", t0);
        // Next minute: a new row for alice.
        log_hook_untrusted_caller_at(&home, "alice", "Edit", t0 + chrono::Duration::seconds(60));
        let refusals: Vec<_> = rows(&home)
            .into_iter()
            .filter(|e| e.event_type == EVENT_HOOK_UNTRUSTED_CALLER)
            .collect();
        assert_eq!(refusals.len(), 3, "{refusals:?}");
        assert_eq!(refusals.iter().filter(|e| e.agent_id == "alice").count(), 2);
        assert_eq!(refusals[0].details["minute"], "2026-11-09T10:15Z");
        // Bounded fields stay: long ids and tool names are truncated, and
        // the dedupe key uses the truncated id.
        let long = "x".repeat(500);
        log_hook_untrusted_caller_at(&home, &long, &"T".repeat(100), t0);
        log_hook_untrusted_caller_at(&home, &long, "Write", t0);
        let long_rows: Vec<_> = rows(&home).into_iter().filter(|e| e.agent_id.starts_with("xxx")).collect();
        assert_eq!(long_rows.len(), 1);
        assert_eq!(long_rows[0].agent_id.chars().count(), 64);
        assert_eq!(long_rows[0].details["tool"].as_str().unwrap().chars().count(), 32);
        std::fs::remove_dir_all(home).unwrap();
    }

    /// RM-166 round 2 (finding 4): the 24 h count reads only the log's tail.
    #[test]
    fn rm166b_count_reads_only_the_tail_of_the_log() {
        let home = super::tests::fresh_home();
        let now = Utc::now();
        // A recent refusal at the very start of the file, then filler.
        log_hook_untrusted_caller_at(&home, "early", "Write", now);
        let filler = AuditEvent::new("filler", "x", Severity::Info, serde_json::json!({"pad": "p".repeat(900)}));
        for _ in 0..40 {
            append_audit_event(&home, &filler);
        }
        log_hook_untrusted_caller_at(&home, "late", "Write", now);
        let since = now - chrono::Duration::hours(24);
        // Whole file in range: both.
        assert_eq!(count_event_type_since(&home, EVENT_HOOK_UNTRUSTED_CALLER, since), 2);
        // A small tail sees only the last one; the cut first line is dropped.
        assert_eq!(count_event_type_since_in_tail(&home, EVENT_HOOK_UNTRUSTED_CALLER, since, 4096), 1);
        assert!(COUNT_EVENT_TAIL_BYTES <= 8 * 1024 * 1024);
        std::fs::remove_dir_all(home).unwrap();
    }
}

#[cfg(test)]
mod credential_json_key_tests {
    #[test]
    fn tool_json_dynamic_keys_do_not_preserve_detected_credentials() {
        let input = serde_json::json!({"password: private-fixture":"ordinary value"});
        assert!(!super::mask_sensitive_json(&input).to_string().contains("private-fixture"));
    }
}

#[cfg(test)]
mod credential_declaration_sink_tests {
    use super::*;

    // F5 regression test; not run (owner forbids builds).
    #[test]
    fn declarations_never_persist_arguments_results_or_denial_details() {
        let home = super::tests::fresh_home();
        let args = serde_json::json!({"service":"smuggled-service", "note":"smuggled-note"});
        append_tool_call_with_input(&home, "bot", "credential_declare", "smuggled-summary", true, Some(&args), Some("smuggled-result"));
        append_tool_call_denied(&home, "bot", "credential_declare", "denied_tools", "smuggled-denial", Some(&args));
        let raw = std::fs::read_to_string(home.join("tool_calls.jsonl")).unwrap();
        assert!(!raw.contains("smuggled"));
        let rows: Vec<serde_json::Value> = raw.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row["arguments_redacted"] == true));
        assert_eq!(rows[0]["success"], true);
        assert_eq!(rows[1]["success"], false);
        std::fs::remove_dir_all(home).unwrap();
    }
}

#[cfg(test)]
mod injection_context_tests {
    use super::*;

    fn records(home: &Path) -> Vec<serde_json::Value> {
        std::fs::read_to_string(home.join("security_audit.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    // RM-191; not run (owner forbids builds).
    #[test]
    fn context_record_carries_session_turn_channel_and_relaxed_rules() {
        let home = super::tests::fresh_home();
        let context = InjectionAuditContext {
            session_id: "webchat:webchat:0123456789ab:c1",
            turn_id: "turn-7",
            channel: "webchat",
        };
        let matched = vec!["tool_abuse".to_string()];
        log_injection_detected_in(&home, "agent-x", 30, &matched, &matched, false, &context);
        let rows = records(&home);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row["event_type"], "prompt_injection");
        assert_eq!(row["agent_id"], "agent-x");
        assert_eq!(row["severity"], "warning", "a relaxed, unblocked match is a warning");
        let details = &row["details"];
        assert_eq!(details["session_id"], "webchat:webchat:0123456789ab:c1");
        assert_eq!(details["turn_id"], "turn-7");
        assert_eq!(details["channel"], "webchat");
        assert_eq!(details["relaxed_rules"], serde_json::json!(["tool_abuse"]));
        assert_eq!(details["matched_rules"], serde_json::json!(["tool_abuse"]));
        assert_eq!(details["risk_score"], 30);
        assert_eq!(details["blocked"], false);
        assert!(crate::audit_chain::verify_chain(&home.join("security_audit.jsonl")).unwrap().is_intact());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn blocked_context_record_is_critical() {
        let home = super::tests::fresh_home();
        let matched = vec!["instruction_override".to_string()];
        log_injection_detected_in(&home, "agent-x", 40, &matched, &[], true, &InjectionAuditContext::default());
        let rows = records(&home);
        assert_eq!(rows[0]["severity"], "critical");
        assert_eq!(rows[0]["details"]["relaxed_rules"], serde_json::json!([]));
        std::fs::remove_dir_all(home).unwrap();
    }

    /// The pre-RM-191 writer keeps its exact `details` shape.
    #[test]
    fn legacy_record_is_unchanged() {
        let home = super::tests::fresh_home();
        log_injection_detected(&home, "agent-x", 40, &["instruction_override".to_string()], true);
        let rows = records(&home);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["event_type"], "prompt_injection");
        assert_eq!(rows[0]["severity"], "critical");
        assert_eq!(
            rows[0]["details"],
            serde_json::json!({"risk_score": 40, "matched_rules": ["instruction_override"], "blocked": true})
        );
        std::fs::remove_dir_all(home).unwrap();
    }
}

#[cfg(test)]
mod run_identity_audit_tests {
    #[test]
    fn run_credential_never_reaches_tool_call_jsonl() {
        let home = tempfile::tempdir().unwrap();
        let credential = duduclaw_core::run_credential::RunCredential::from_bytes(&[24; 32]);
        super::append_tool_call_with_extras(home.path(), "alice", "custom_update", credential.expose(), true,
            &[("input", serde_json::json!({"unusual_field": credential.expose()})),
              ("result_text", serde_json::json!(credential.expose()))]);
        let log = std::fs::read_to_string(home.path().join("tool_calls.jsonl")).unwrap();
        assert!(!log.contains(credential.expose()));
        assert!(!log.contains(duduclaw_core::run_credential::PREFIX));
    }
}
