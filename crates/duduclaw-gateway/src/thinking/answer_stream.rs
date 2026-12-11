//! Ephemeral answer gate. Producers send deltas and block/tool boundaries;
//! transport consumes only the resulting AnswerDelta/AnswerReset events.
//! No vault restore, persistence, runtime parsing, timer, or websocket work.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{ThinkingSink, narration, now_ms, policy, sanitize};
use crate::channel_reply::{AnswerDeltaEvent, ProgressEvent};

const TURN_CHARS: usize = 24_000;
const LOOKAHEAD_BYTES: usize = 256;
const INTERVAL: Duration = Duration::from_millis(400);

type GateResult<T> = Result<T, Vec<String>>;

enum Flush {
    Pending,
    Cap,
    Ready { raw: String, shown: String, consumed: usize },
}

pub(super) struct AnswerStreamState {
    pending: String,
    sent_security: String,
    sent_display: String,
    block: usize,
    epoch: u64,
    stopped: bool,
    sent_any: bool,
    reset_sent: bool,
    received_chars: usize,
    last_sent: Instant,
    rules: Option<narration::DisplayRules>,
    language: Option<String>,
    session_digest: Option<String>,
}

impl Default for AnswerStreamState {
    fn default() -> Self {
        Self {
            pending: String::new(), sent_security: String::new(), sent_display: String::new(),
            block: 0, epoch: 0, stopped: false, sent_any: false, reset_sent: false, received_chars: 0,
            last_sent: Instant::now(), rules: None, language: None, session_digest: None,
        }
    }
}

/// Alias at the module boundary for failover callers.
pub fn attempt_started(layer: &'static str) { super::attempt_started(layer); }

/// Bind a producer to its originating sink and attempt. Check the epoch under
/// the same lock as the gate mutation, so a late delta/flush cannot affect a
/// replacement attempt, even when the previous attempt never sent a chunk.
pub(crate) struct AnswerProducer {
    binding: Option<(Arc<ThinkingSink>, u64)>,
}

impl Default for AnswerProducer {
    fn default() -> Self {
        let binding = super::THINKING_SINK.try_with(|sink| {
            if !super::policy().wants_answer_stream() { return None; }
            let state = sink.answer_stream.lock().ok()?;
            Some((Arc::clone(sink), state.epoch))
        }).ok().flatten();
        Self { binding }
    }
}

impl AnswerProducer {
    pub(crate) fn is_stale(&self) -> bool {
        if self.binding.is_none() { return false; }
        self.binding().is_none_or(|(sink, epoch)| {
            sink.answer_stream.lock().map(|state| state.epoch != epoch).unwrap_or(true)
        })
    }

    fn binding(&self) -> Option<(&ThinkingSink, u64)> {
        let (sink, epoch) = self.binding.as_ref()?;
        super::THINKING_SINK.try_with(|current| Arc::ptr_eq(current, sink))
            .unwrap_or(false).then_some((sink.as_ref(), *epoch))
    }

    pub(crate) fn emit(&self, text: &str, block: usize, source: &'static str) {
        if text.is_empty() { return; }
        if let Some((sink, epoch)) = self.binding() {
            sink.accept_answer_delta_at_epoch(text, block, source, Some(epoch));
        }
    }

    pub(crate) fn flush(&self) {
        if let Some((sink, epoch)) = self.binding() {
            sink.flush_answer_block_at_epoch(Some(epoch));
        }
    }

    /// A producer cannot retract or reinterpret a prefix already offered to
    /// the gate. Malformed cumulative updates therefore stop this stream.
    pub(crate) fn withhold(&self, rule: &'static str) {
        if let Some((sink, epoch)) = self.binding() {
            if let Ok(mut state) = sink.answer_stream.lock() {
                if state.epoch == epoch {
                    sink.withhold_answer(&mut state, vec![rule.into()]);
                }
            }
        }
    }
}

/// The route may change without the replacement producer streaming anything.
/// Clear the previous prefix at selection time, not at its next delta.
pub(crate) fn answerer_selected(previous: Option<&str>, current: &str) {
    let _ = super::THINKING_SINK.try_with(|sink| {
        if previous.unwrap_or(&sink.ctx.agent_id) != current {
            sink.answer_attempt_started("answerer");
        }
    });
}

fn gate_error() -> Vec<String> { vec!["gate_error".into()] }

/// Extract only complete structural units. An ambiguous suffix stays pending;
/// a producer boundary never makes an incomplete internal marker safe.
fn complete_prefix(text: &str) -> GateResult<(String, usize)> {
    let mut clean = String::new();
    let mut offset = 0;
    while offset < text.len() {
        let rest = text.get(offset..).ok_or_else(gate_error)?;
        let mut consumed = None;
        for (open, close) in [
            ("<system_operator_pending>", "</system_operator_pending>"),
            ("<think>", "</think>"), ("<thinking>", "</thinking>"),
            ("<reasoning>", "</reasoning>"),
        ] {
            if open.strip_prefix(rest).is_some() && rest != open {
                return held_prefix(text, clean, offset);
            }
            if let Some(body) = rest.strip_prefix(open) {
                let Some(end) = body.find(close) else { return held_prefix(text, clean, offset); };
                let len = open.len() + end + close.len();
                let wrapped = rest.get(..len).ok_or_else(gate_error)?;
                if open == "<system_operator_pending>" {
                    // The final-answer helper deliberately fails open on bad JSON;
                    // streaming cannot do that, so reject an unchanged marker.
                    let (stripped, _) = crate::channel_reply::strip_operator_pending_marker(wrapped);
                    if stripped == wrapped { return Err(gate_error()); }
                    clean.push_str(&stripped);
                }
                consumed = Some(len);
                break;
            }
        }
        if let Some(len) = consumed { offset += len; continue; }
        for close in ["</think>", "</thinking>", "</reasoning>"] {
            if close.strip_prefix(rest).is_some() && rest != close {
                return held_prefix(text, clean, offset);
            }
            if rest.strip_prefix(close).is_some() { consumed = Some(close.len()); break; }
        }
        if let Some(len) = consumed { offset += len; continue; }
        // Recognized internal tag names with malformed syntax must not be
        // treated as ordinary answer prose by the final-answer helper.
        if ["<system_operator_pending", "<think", "<reasoning"].iter()
            .any(|name| rest.strip_prefix(*name).is_some()) {
            return Err(gate_error());
        }
        let token = duduclaw_core::redaction_text::TOKEN_PREFIX;
        if token.strip_prefix(rest).is_some() && rest != token {
            return held_prefix(text, clean, offset);
        }
        if rest.strip_prefix(token).is_some() {
            let Some(end) = rest.find('>') else { return held_prefix(text, clean, offset); };
            let candidate = rest.get(..end + 1).ok_or_else(gate_error)?;
            if duduclaw_core::redaction_text::token_parts(candidate).is_none() {
                return Err(gate_error());
            }
            clean.push_str(candidate);
            offset += candidate.len();
            continue;
        }
        // Hold an unfinished Markdown fence header (including split backticks).
        let line_start = text.get(..offset).ok_or_else(gate_error)?
            .rsplit('\n').next().unwrap_or("").trim().is_empty();
        if line_start && matches!(rest.chars().next(), Some('`' | '~')) && !rest.contains('\n') {
            return held_prefix(text, clean, offset);
        }
        let c = rest.chars().next().ok_or_else(gate_error)?;
        clean.push(c);
        offset += c.len_utf8();
    }
    Ok((clean, offset))
}

fn held_prefix(text: &str, clean: String, offset: usize) -> GateResult<(String, usize)> {
    let held = text.get(offset..).ok_or_else(gate_error)?;
    // Never release an unchecked overflow or split a Unicode code point.
    if duduclaw_core::truncate_bytes(held, LOOKAHEAD_BYTES).len() != held.len() {
        return Err(vec!["lookahead_limit".into()]);
    }
    Ok((clean, offset))
}

fn sentence_or_paragraph(text: &str) -> bool {
    text.contains("\n\n") || text.chars().zip(text.chars().skip(1)).any(|(a, b)|
        matches!(a, '。' | '！' | '？' | '.' | '!' | '?') && b.is_whitespace())
}

/// The common sanitizer trims; a delta must retain its boundary whitespace or
/// concatenating separately-safe chunks can change both prose and guard rules.
fn mask_delta(text: &str, ctx: &sanitize::SanitizeCtx<'_>) -> String {
    let masked = sanitize::mask_text(&narration::mask_tokens(text), ctx.engine);
    let leading: String = text.chars().take_while(|c| c.is_whitespace())
        .filter(|c| !c.is_control() || matches!(*c, '\n' | '\t')).collect();
    if text.trim().is_empty() { return leading; }
    let trailing: String = text.chars().rev().take_while(|c| c.is_whitespace())
        .filter(|c| !c.is_control() || matches!(*c, '\n' | '\t')).collect::<String>()
        .chars().rev().collect();
    format!("{leading}{masked}{trailing}")
}

impl ThinkingSink {
    /// Bind host context once, before runtime work. Store only a digest of the
    /// session; audit records must not contain conversation text or identifiers.
    pub(crate) fn set_answer_stream_context(&self, session: &str, language: Option<String>) {
        use sha2::{Digest, Sha256};
        if let Ok(mut state) = self.answer_stream.lock() {
            state.session_digest = Some(format!("{:x}", Sha256::digest(session.as_bytes())));
            state.language = language;
        }
    }

    fn answer_identity_matches(&self) -> bool {
        if narration::answering_agent(self).as_deref() != Ok(self.ctx.agent_id.as_str()) { return false; }
        // A routing decision also wins when the old runtime task-local is still
        // installed. Never mix another employee's answer into this prefix.
        crate::trigger_route::ANSWERED_BY.try_with(|slot| {
            slot.lock().is_ok_and(|who| who.as_ref().is_none_or(|who| who.id == self.ctx.agent_id))
        }).unwrap_or(true)
    }

    pub(super) fn answer_stream_available(&self) -> bool {
        self.policy.answer_stream && self.process_text_allowed && self.answer_identity_matches()
            && self.answer_stream.lock().is_ok_and(|state| !state.stopped)
    }

    /// Source is producer metadata, never an authorization claim. Identity and
    /// audience come exclusively from the installed host policy and task-locals.
    pub fn accept_answer_delta(&self, text: &str, block: usize, _source: &'static str) {
        self.accept_answer_delta_at_epoch(text, block, _source, None);
    }

    fn accept_answer_delta_at_epoch(&self, text: &str, block: usize, _source: &'static str, epoch: Option<u64>) {
        if !self.policy.answer_stream || !self.process_text_allowed { return; }
        let Ok(mut state) = self.answer_stream.lock() else { return; };
        if state.stopped || epoch.is_some_and(|epoch| epoch != state.epoch) { return; }
        if !self.answer_identity_matches() {
            self.withhold_answer(&mut state, vec!["answered_by_other".into()]);
            return;
        }
        if block != state.block {
            self.flush_answer_locked(&mut state, true);
            if state.stopped { return; }
            if block < state.block {
                self.withhold_answer(&mut state, vec!["block_order".into()]);
                return;
            }
            state.block = block;
        }
        let chars = text.chars().count();
        if state.received_chars.saturating_add(chars) > TURN_CHARS
            || state.sent_security.len().saturating_add(state.pending.len()).saturating_add(text.len())
                > duduclaw_security::credential_detect::MAX_SCAN_BYTES {
            state.stopped = true;
            state.pending.clear();
            return;
        }
        state.received_chars += chars;
        state.pending.push_str(text);
        self.flush_answer_locked(&mut state, false);
    }

    /// Call at block end and before tool start. An unfinished structural suffix
    /// is withheld, never force-flushed into the answer.
    pub fn flush_answer_block(&self) {
        self.flush_answer_block_at_epoch(None);
    }

    fn flush_answer_block_at_epoch(&self, epoch: Option<u64>) {
        if !self.policy.answer_stream || !self.process_text_allowed { return; }
        let Ok(mut state) = self.answer_stream.lock() else { return; };
        if state.stopped || epoch.is_some_and(|epoch| epoch != state.epoch) { return; }
        if !self.answer_identity_matches() {
            self.withhold_answer(&mut state, vec!["answered_by_other".into()]);
            return;
        }
        self.flush_answer_locked(&mut state, true);
    }

    fn flush_answer_locked(&self, state: &mut AnswerStreamState, boundary: bool) {
        if state.stopped || state.pending.is_empty() { return; }
        let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> GateResult<_> {
            if state.rules.is_none() {
                let dir = self.ctx.home.join("agents").join(&self.ctx.agent_id);
                if !policy::answer_stream_settings(&self.ctx.home, Some(&dir)) { return Err(gate_error()); }
                state.rules = Some(narration::load_rules(&self.ctx.home, &self.ctx.agent_id).map_err(|_| gate_error())?);
            }
            let rules = state.rules.as_ref().ok_or_else(gate_error)?;
            let (raw, consumed) = complete_prefix(&state.pending)?;
            if boundary && consumed != state.pending.len() { return Err(vec!["incomplete_marker".into()]); }
            if consumed == 0 || (!boundary && !sentence_or_paragraph(&state.pending)
                && state.last_sent.elapsed() < INTERVAL) { return Ok(Flush::Pending); }
            let ctx = sanitize::SanitizeCtx {
                rules: Arc::clone(&rules.outbound),
                engine: self.ctx.redaction.as_ref().map(|manager| manager.engine().as_ref()),
            };
            narration::check_prospective(&state.sent_security, &raw, &ctx)?;
            // Also surface rule-engine failures instead of accepting a fallback
            // placeholder as evidence that all configured checks succeeded.
            if let Some(engine) = ctx.engine {
                engine.apply(&format!("{}{raw}", state.sent_security),
                    &duduclaw_redaction::Source::ToolResult { tool_name: "thinking".into() })
                    .map_err(|_| gate_error())?;
            }
            let noise = crate::cli_noise::strip_cli_noise(&raw);
            let masked = mask_delta(&noise.text, &ctx);
            let shown = crate::prompt_identity::normalize_channel_reply(&masked, state.language.as_deref());
            if state.sent_display.chars().count().saturating_add(shown.chars().count()) > TURN_CHARS
                || state.sent_display.len().saturating_add(shown.len())
                    > duduclaw_security::credential_detect::MAX_SCAN_BYTES { return Ok(Flush::Cap); }
            narration::check_prospective(&state.sent_display, &shown, &ctx)?;
            let shown = match crate::channel_reply::check_outbound_with(&shown, &ctx.rules) {
                crate::channel_reply::OutboundVerdict::Blocked(block) => return Err(block.audit_rules()),
                crate::channel_reply::OutboundVerdict::Redacted(text) => text,
                crate::channel_reply::OutboundVerdict::Allow => shown,
            };
            if state.sent_display.chars().count().saturating_add(shown.chars().count()) > TURN_CHARS
                || state.sent_display.len().saturating_add(shown.len())
                    > duduclaw_security::credential_detect::MAX_SCAN_BYTES { return Ok(Flush::Cap); }
            // Check the exact artifact after all transformations, too.
            narration::check_prospective(&state.sent_display, &shown, &ctx)?;
            Ok(Flush::Ready { raw, shown, consumed })
        }));
        match checked {
            Ok(Ok(Flush::Pending)) => {},
            Ok(Ok(Flush::Cap)) => { state.stopped = true; state.pending.clear(); },
            Ok(Ok(Flush::Ready { raw, shown, consumed })) => {
                state.pending = state.pending.get(consumed..).unwrap_or_default().to_owned();
                state.sent_security.push_str(&raw);
                state.sent_display.push_str(&shown);
                if !shown.is_empty() {
                    state.last_sent = Instant::now();
                    if let Some(forward) = &self.forward {
                        state.sent_any = true;
                        // Serialize callback submission with state transitions so
                        // fallback/reset cannot overtake a checked delta. The
                        // progress callback queues events; it must not reenter.
                        forward(ProgressEvent::AnswerDelta(AnswerDeltaEvent {
                            block: state.block, epoch: state.epoch, text: shown, ts_ms: now_ms(),
                        }));
                    }
                }
            }
            Ok(Err(rules)) => self.withhold_answer(state, rules),
            Err(_) => self.withhold_answer(state, gate_error()),
        }
    }

    fn withhold_answer(&self, state: &mut AnswerStreamState, rules: Vec<String>) {
        if state.stopped { return; }
        state.stopped = true;
        state.reset_sent = true;
        state.pending.clear();
        let rules: Vec<_> = rules.into_iter().map(|rule| format!("answer_stream: {rule}")).collect();
        use duduclaw_security::audit::{AuditEvent, Severity, append_audit_event};
        append_audit_event(&self.ctx.home, &AuditEvent::new(
            "answer_stream_withheld", &self.ctx.agent_id, Severity::Warning,
            serde_json::json!({"rules": rules, "sent_chars": state.sent_display.chars().count(),
                "session_digest": state.session_digest}),
        ));
        if let Some(forward) = &self.forward { forward(ProgressEvent::AnswerReset { reason: "withheld" }); }
    }

    /// Before a fallback/retry: discard unsent text and advance the epoch.
    /// Once any chunk escaped, reset once and latch off for the whole turn.
    pub fn answer_attempt_started(&self, _layer: &'static str) {
        if !self.policy.answer_stream || !self.process_text_allowed { return; }
        let Ok(mut state) = self.answer_stream.lock() else { return; };
        state.pending.clear();
        let Some(epoch) = state.epoch.checked_add(1) else {
            state.stopped = true;
            return;
        };
        state.epoch = epoch;
        if state.reset_sent { return; }
        if state.sent_any {
            state.stopped = true;
            state.reset_sent = true;
            use duduclaw_security::audit::{AuditEvent, Severity, append_audit_event};
            append_audit_event(&self.ctx.home, &AuditEvent::new(
                "answer_stream_reset", &self.ctx.agent_id, Severity::Info,
                serde_json::json!({"reason": "fallback", "epoch": state.epoch}),
            ));
            if let Some(forward) = &self.forward { forward(ProgressEvent::AnswerReset { reason: "fallback" }); }
        } else if state.stopped {
            return;
        } else {
            state.block = 0;
            state.received_chars = 0;
            state.sent_security.clear();
            state.sent_display.clear();
            state.last_sent = Instant::now();
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::thinking::{SinkCtx, ThinkingPolicy, SinkLevel};
    use std::path::Path;
    use std::sync::Mutex;

    pub(crate) type Captured = Arc<Mutex<Vec<ProgressEvent>>>;

    pub(crate) fn home() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("agents/a")).unwrap();
        std::fs::write(home.path().join("config.toml"), "[thinking]\ndisplay = 'off'\n").unwrap();
        std::fs::write(home.path().join("agents/a/agent.toml"), "[model]\nshow_thinking = 'off'\n").unwrap();
        std::fs::write(home.path().join("agents/a/CONTRACT.toml"), "[boundaries]\nmust_not = ['private report', 'reveal api keys']\n").unwrap();
        home
    }

    pub(crate) fn rig(home: &Path) -> (ThinkingSink, Captured) {
        let got = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&got);
        let cb: crate::channel_reply::ProgressCallback = Box::new(move |event| {
            captured.lock().unwrap().push(event);
        });
        (ThinkingSink::new(ThinkingPolicy {
            answer_stream: true, level: SinkLevel::Off, ..ThinkingPolicy::INACTIVE
        }, Some(Arc::new(cb)), SinkCtx {
            home: home.to_path_buf(), agent_id: "a".into(), redaction: None,
        }), got)
    }

    fn text(got: &Captured) -> String {
        got.lock().unwrap().iter().filter_map(|event| match event {
            ProgressEvent::AnswerDelta(delta) => Some(delta.text.as_str()), _ => None,
        }).collect()
    }

    fn reset_count(got: &Captured, reason: &str) -> usize {
        got.lock().unwrap().iter().filter(|event|
            matches!(event, ProgressEvent::AnswerReset { reason: actual } if *actual == reason)).count()
    }

    #[test]
    fn masks_tokens_without_restore() {
        let home = home();
        let (mut sink, got) = rig(home.path());
        let config = toml::from_str("enabled = true\nprofiles = ['general']\n[rules.order_no]\ntype = 'regex'\npattern = 'ORD-[0-9]{6}'\ncategory = 'ORDER'\npriority = 60\n").unwrap();
        let manager = Arc::new(duduclaw_redaction::RedactionManager::open(
            config, duduclaw_redaction::ManagerPaths::under_home(home.path()),
        ).unwrap());
        let tokenized = crate::redaction_sources::redact_text(
            Some(&manager), "a", Some("webchat:a:1"), "聯絡 alice@example.com 確認",
            &duduclaw_redaction::Source::ToolResult { tool_name: "crm".into() },
        ).unwrap();
        assert!(tokenized.contains("<REDACT:"));
        assert!(crate::redaction_sources::restore_for_user(
            Some(&manager), "a", Some("webchat:a:1"), tokenized.clone(),
        ).contains("alice@example.com"));
        sink.ctx.redaction = Some(manager);
        sink.accept_answer_delta(&format!("{tokenized} ORD-123456。 "), 0, "codex");
        let shown = text(&got);
        assert!(shown.contains("〔已遮蔽〕"));
        assert!(!shown.contains("alice@example.com") && !shown.contains("<REDACT:"));
        assert!(!shown.contains("ORD-123456"));
    }

    #[test]
    fn holds_back_partial_marker() {
        for (first, second, expected) in [
            ("先說明。 <RED", "ACT:EMAIL:0123456789abcdef0123456789abcdef> 好。 ", "先說明。 〔已遮蔽〕 好。 "),
            ("先說明。 <thi", "nking>PRIVATE-CONTENT</thinking>好。 ", "先說明。 好。 "),
            ("先說明。 <system_operator_pen", "ding>{}</system_operator_pending>好。 ", "先說明。 好。 "),
        ] {
            let home = home();
            let (sink, got) = rig(home.path());
            sink.accept_answer_delta(first, 0, "codex");
            assert_eq!(text(&got), "先說明。 ");
            sink.accept_answer_delta(second, 0, "codex");
            assert_eq!(text(&got), expected);
        }
        let home = home();
        let (sink, got) = rig(home.path());
        sink.accept_answer_delta("前段。 \n``", 0, "codex");
        assert!(!text(&got).contains('`'));
        sink.accept_answer_delta("`rust\nlet x = 1;\n```\n", 0, "codex");
        sink.flush_answer_block();
        assert!(text(&got).contains("```rust\nlet x = 1;\n```"));
    }

    #[test]
    fn flushes_on_sentence_and_interval() {
        let home = home();
        let (sink, got) = rig(home.path());
        sink.accept_answer_delta("Hello", 0, "codex");
        assert!(text(&got).is_empty());
        sink.accept_answer_delta(" world. ", 0, "codex");
        assert_eq!(text(&got), "Hello world. ");
        sink.accept_answer_delta("接著", 0, "codex");
        sink.answer_stream.lock().unwrap().last_sent = Instant::now() - INTERVAL;
        sink.accept_answer_delta("核對", 0, "codex");
        assert_eq!(text(&got), "Hello world. 接著核對");
        sink.accept_answer_delta("\n\n段落", 0, "codex");
        assert!(text(&got).ends_with("\n\n段落"));
        sink.accept_answer_delta("block tail", 0, "codex");
        sink.accept_answer_delta("next", 1, "codex");
        sink.flush_answer_block();
        let events = got.lock().unwrap();
        assert!(matches!(events.last(), Some(ProgressEvent::AnswerDelta(d)) if d.block == 1 && d.text == "next"));
        assert!(events.iter().all(|event| !event.is_channel_text() && event.to_display().is_empty()));
    }

    #[test]
    fn withheld_stops_turn_and_resets() {
        let home = home();
        let (sink, got) = rig(home.path());
        sink.accept_answer_delta("安全內容。 ", 0, "codex");
        sink.accept_answer_delta("private report. ", 0, "codex");
        sink.accept_answer_delta("不再送出。 ", 1, "codex");
        sink.flush_answer_block();
        sink.answer_attempt_started("fallback");
        assert_eq!(text(&got), "安全內容。 ");
        assert_eq!(reset_count(&got, "withheld"), 1);
        let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
        assert!(audit.contains("answer_stream_withheld") && audit.contains("answer_stream:"));
        assert!(!audit.contains("安全內容") && !audit.contains("不再送出"));
    }

    #[test]
    fn cross_chunk_secret_refused() {
        for (first, second) in crate::thinking::split_narration_fixtures() {
            let home = home();
            let (sink, got) = rig(home.path());
            sink.accept_answer_delta(first, 0, "codex");
            sink.flush_answer_block();
            sink.accept_answer_delta(second, 1, "codex");
            sink.flush_answer_block();
            assert_eq!(reset_count(&got, "withheld"), 1, "{first:?}");
            assert!(!text(&got).contains(second));
        }
        let home = home();
        let (sink, got) = rig(home.path());
        sink.accept_answer_delta("private ", 0, "codex");
        sink.flush_answer_block();
        sink.accept_answer_delta("report", 1, "codex");
        sink.flush_answer_block();
        assert_eq!(reset_count(&got, "withheld"), 1);
    }

    #[test]
    fn cap_stops_without_reset() {
        for oversized in ["測🙂".repeat(TURN_CHARS), "x".repeat(duduclaw_security::credential_detect::MAX_SCAN_BYTES + 1)] {
            let home = home();
            let (sink, got) = rig(home.path());
            sink.accept_answer_delta("合法前綴。 ", 0, "codex");
            sink.accept_answer_delta(&oversized, 0, "codex");
            sink.accept_answer_delta("不再送出。 ", 0, "codex");
            assert_eq!(text(&got), "合法前綴。 ");
            assert!(got.lock().unwrap().iter().all(|event| !matches!(event, ProgressEvent::AnswerReset { .. })));
        }
    }

    #[test]
    fn unreadable_contract_denies() {
        for malformed in [false, true] {
            let home = home();
            let path = home.path().join("agents/a/CONTRACT.toml");
            std::fs::remove_file(&path).unwrap();
            if malformed { std::fs::write(path, "[boundaries]\nmust_not = 42").unwrap(); }
            else { std::fs::create_dir(path).unwrap(); }
            let (sink, got) = rig(home.path());
            sink.accept_answer_delta("PRIVATE-CONTENT。 ", 0, "codex");
            assert!(text(&got).is_empty());
            assert_eq!(reset_count(&got, "withheld"), 1);
        }
    }

    #[test]
    fn fallback_discards_pending_and_resets_only_once_after_sending() {
        let home = home();
        let (sink, got) = rig(home.path());
        sink.accept_answer_delta("<thi", 0, "codex");
        sink.answer_attempt_started("runtime");
        sink.accept_answer_delta("備援答案。 ", 0, "codex");
        assert_eq!(text(&got), "備援答案。 ");
        assert!(matches!(&got.lock().unwrap()[0], ProgressEvent::AnswerDelta(d) if d.epoch == 1));
        // Even after a cap stops streaming, fallback must clear the old prefix.
        sink.accept_answer_delta(&"x".repeat(TURN_CHARS), 0, "codex");
        sink.answer_attempt_started("empty_reply");
        sink.answer_attempt_started("direct_api");
        sink.accept_answer_delta("不再送出。 ", 0, "codex");
        assert_eq!(reset_count(&got, "fallback"), 1);
        assert_eq!(text(&got), "備援答案。 ");
        assert_eq!(sink.answer_stream.lock().unwrap().epoch, 3);
        assert!(!sink.policy().wants_answer_stream());
    }

    #[tokio::test]
    async fn answerer_change_discards_pending_and_resets_without_another_delta() {
        use crate::trigger_route::{AnsweredBy, ANSWERED_BY, record_answered_by};
        for sent in [false, true] {
            let home = home();
            let (sink, got) = rig(home.path());
            let sink = Arc::new(sink);
            let slot = Arc::new(Mutex::new(None));
            crate::thinking::scope_turn(Some(sink.clone()), ANSWERED_BY.scope(slot, async {
                let who = |id: &str| AnsweredBy {
                    id: id.into(), display_name: id.into(), via_trigger: false,
                    session_id: "webchat:owner".into(),
                };
                record_answered_by(who("a"));
                sink.accept_answer_delta(if sent { "先前答案。 " } else { "<thi" }, 0, "fixture");
                record_answered_by(who("b"));
                record_answered_by(who("b"));
                let state = sink.answer_stream.lock().unwrap();
                assert_eq!(state.epoch, 1);
                assert!(state.pending.is_empty());
                drop(state);
                assert_eq!(reset_count(&got, "fallback"), usize::from(sent));
                record_answered_by(who("a"));
                assert_eq!(sink.answer_stream.lock().unwrap().epoch, 2);
                if sent {
                    sink.accept_answer_delta("不可恢復。 ", 0, "fixture");
                    assert_eq!(text(&got), "先前答案。 ");
                    assert_eq!(reset_count(&got, "fallback"), 1);
                }
            })).await;
        }
    }

    #[tokio::test]
    async fn task_local_api_stops_on_answerer_change_and_flushes_before_tools() {
        use crate::thinking::{emit_answer_delta, emit_step, flush_answer_block, scope_turn};
        emit_answer_delta("no scope", 0, "codex");
        let home = home();
        let (sink, got) = rig(home.path());
        scope_turn(Some(Arc::new(sink)), async {
            emit_answer_delta("工具前文字", 0, "codex");
            emit_step(crate::channel_reply::StepEvent {
                phase: crate::channel_reply::StepPhase::Start, tool: "Read".into(),
                summary: None, depth: 0, ts_ms: 1,
            });
            assert!(matches!(&got.lock().unwrap()[0], ProgressEvent::AnswerDelta(_)));
            crate::claude_runner::CHANNEL_REPLY_AGENT_ID.scope("other".into(), async {
                emit_answer_delta("別人的內容。 ", 1, "codex");
            }).await;
            emit_answer_delta("不能恢復。 ", 2, "codex");
            flush_answer_block();
        }).await;
        assert_eq!(text(&got), "工具前文字");
        assert_eq!(reset_count(&got, "withheld"), 1);
    }

    #[test]
    fn context_normalizes_prose_and_audits_only_session_digest() {
        let home = home();
        let (sink, got) = rig(home.path());
        sink.set_answer_stream_context("webchat:PRIVATE-SESSION", Some("zh-TW".into()));
        sink.accept_answer_delta("用户 `用户`。 ", 0, "codex");
        assert_eq!(text(&got), "用戶 `用户`。 ");
        sink.accept_answer_delta("private report。 ", 0, "codex");
        let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
        assert!(audit.contains("session_digest"));
        assert!(!audit.contains("PRIVATE-SESSION") && !audit.contains("用户"));
    }

    #[test]
    fn malformed_markers_and_oversized_lookahead_fail_closed() {
        for marker in ["<system_operator_pending>bad JSON</system_operator_pending>".into(),
            "<system_operator_pending malformed>".into(), format!("<think>{}", "測".repeat(100))] {
            let home = home();
            let (sink, got) = rig(home.path());
            sink.accept_answer_delta(&marker, 0, "codex");
            sink.flush_answer_block();
            assert!(text(&got).is_empty());
            assert_eq!(reset_count(&got, "withheld"), 1);
        }
    }
}
