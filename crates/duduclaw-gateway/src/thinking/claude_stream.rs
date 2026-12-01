//! Claude CLI `--output-format stream-json` thinking producer, shared by the
//! channel reply parser (`channel_reply/cli_env.rs`) and the dispatch parser
//! (`claude_runner.rs::call_claude_streaming`).
//!
//! What the CLI gives us:
//!
//! - With `--include-partial-messages` (added only when the turn's viewer
//!   reads thinking text live, see [`extra_args`]): `stream_event` lines
//!   carrying the raw Messages API stream — `content_block_start{thinking}`,
//!   `thinking_delta`s, a `signature_delta`, `content_block_stop`. These
//!   lines are consumed here and never reach the caller's other collectors
//!   (foresight, step tracker, operator capture), and their `text_delta`s are
//!   never added to the answer (the full `assistant` message still carries
//!   the text, exactly as without the flag).
//! - `system` / `thinking_tokens` progress frames with `estimated_tokens`
//!   (newer CLIs) — a running estimate, available even when no text is.
//! - The complete `assistant` message: a `thinking` block (its text is often
//!   empty on new models ⇒ `Omitted`) or a `redacted_thinking` block
//!   (⇒ `Redacted`; its ciphertext is never read).
//! - `result.usage.output_tokens_details.thinking_tokens`: the turn's total.
//!
//! Signatures and redacted data are never copied out of the event.

use std::borrow::Cow;

use serde_json::Value;

use super::event::ThinkingKind;
use super::policy::ThinkingPolicy;
use super::recorder::Recorder;

/// The CLI flag that turns on `stream_event` lines.
pub const PARTIAL_MESSAGES_FLAG: &str = "--include-partial-messages";

/// Provisional minimum; adjust after the coordinator's live CLI measurement.
pub const THINKING_DISPLAY_MIN_CLI: (u64, u64, u64) = (2, 1, 317);
pub const THINKING_DISPLAY_FLAG: &str = "--thinking-display";

fn unsupported_paths() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    static PATHS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::OnceLock::new();
    PATHS.get_or_init(Default::default)
}

pub(crate) fn mark_thinking_display_unsupported(path: &str) {
    if let Ok(mut paths) = unsupported_paths().lock() {
        paths.insert(path.to_owned());
    }
}

/// Only match an option-rejection diagnostic naming this exact option.
/// Keep this matcher small so live stderr samples can refine it independently.
pub(crate) fn unknown_thinking_display_option(stderr: &str) -> bool {
    stderr.lines().any(|line| {
        let lower = line.trim().to_ascii_lowercase();
        let diagnostic = lower.strip_prefix("error:").unwrap_or(&lower).trim_start();
        let Some(option) = diagnostic.strip_prefix("unknown option") else { return false; };
        let option = option.trim_start_matches(':').trim();
        option == THINKING_DISPLAY_FLAG
            || ["'", "\"", "`"].iter().any(|quote| {
                option == format!("{quote}{THINKING_DISPLAY_FLAG}{quote}")
            })
    })
}

/// Extra argv for one spawn. No sink, channel signal and status-only viewers
/// keep their original argv. Unknown versions optimistically try summaries;
/// the channel spawn retries locally if the CLI rejects the option.
pub fn extra_args(policy: &ThinkingPolicy, claude_path: &str) -> Vec<&'static str> {
    if !policy.wants_live() && !policy.wants_text() {
        return Vec::new();
    }
    let unsupported = unsupported_paths().lock()
        .map(|paths| paths.contains(claude_path)).unwrap_or(true);
    let version = if unsupported || duduclaw_core::execution_gate::isolation_required() {
        None
    } else {
        duduclaw_core::cached_claude_cli_version(claude_path)
    };
    extra_args_for_version(policy, version, unsupported)
}

/// Warm the path/mtime cache before synchronous argv assembly. A cold probe
/// can poll for two seconds, so it must stay off the async worker.
pub(crate) async fn warm_version_cache(policy: &ThinkingPolicy, claude_path: &str) {
    if !policy.wants_text() || duduclaw_core::execution_gate::isolation_required() {
        return;
    }
    if unsupported_paths().lock().map(|paths| paths.contains(claude_path)).unwrap_or(true) {
        return;
    }
    let path = claude_path.to_owned();
    let _ = tokio::task::spawn_blocking(move || duduclaw_core::claude_cli_version(&path)).await;
}

fn extra_args_for_version(
    policy: &ThinkingPolicy,
    version: Option<(u64, u64, u64)>,
    unsupported: bool,
) -> Vec<&'static str> {
    let mut args = Vec::new();
    if policy.wants_live() {
        args.push(PARTIAL_MESSAGES_FLAG);
    }
    if policy.wants_text() && !unsupported && version.is_none_or(|v| v >= THINKING_DISPLAY_MIN_CLI) {
        args.extend([THINKING_DISPLAY_FLAG, "summarized"]);
    }
    args
}

/// What the caller does with the line after [`ClaudeStreamThinking::observe`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    /// A `stream_event` line: skip every other handler (`continue`).
    Consumed,
    /// Handle the line as before.
    Continue,
}

/// Is this parsed line a partial-message `stream_event`?
pub fn is_stream_event(event: &Value) -> bool {
    event.get("type").and_then(Value::as_str) == Some("stream_event")
}

/// The line to write to `claude_stream.log` (`DUDUCLAW_STREAM_DEBUG=1`).
/// Partial blocks are elided because credential context may span deltas;
/// complete messages go through the same masking as failure diagnostics.
pub fn debug_log_line<'a>(line: &'a str, parsed: Option<&Value>) -> Cow<'a, str> {
    let is_thinking_delta = parsed.is_some_and(|e| {
        is_stream_event(e)
            && e.pointer("/event/delta/type").and_then(Value::as_str) == Some("thinking_delta")
    });
    if is_thinking_delta {
        Cow::Borrowed(r#"{"type":"stream_event","elided":"thinking_delta"}"#)
    } else if parsed.is_some_and(is_stream_event) {
        Cow::Borrowed(r#"{"type":"stream_event","elided":"partial_message"}"#)
    } else {
        Cow::Owned(diagnostic_line(line, parsed).unwrap_or_default())
    }
}

/// Failure diagnostics never retain partial message deltas or thinking blocks.
/// Mask complete structured values before serializing or truncating them.
pub fn diagnostic_line(line: &str, parsed: Option<&Value>) -> Option<String> {
    let Some(event) = parsed else {
        return Some(duduclaw_security::credential_detect::mask(line));
    };
    if is_stream_event(event) {
        return None;
    }
    let mut cleaned = event.clone();
    if let Some(content) = cleaned
        .pointer_mut("/message/content")
        .and_then(Value::as_array_mut)
    {
        for block in content.iter_mut().filter(|b| is_thinking_block(b)) {
            let kind = block.get("type").cloned().unwrap_or(Value::Null);
            *block = serde_json::json!({"type": kind, "elided": true});
        }
    }
    duduclaw_security::credential_detect::mask_json(&mut cleaned);
    Some(if cleaned == *event { line.to_string() } else { cleaned.to_string() })
}

fn is_thinking_block(block: &Value) -> bool {
    matches!(
        block.get("type").and_then(Value::as_str),
        Some("thinking" | "redacted_thinking")
    )
}

/// Per-spawn state.
pub struct ClaudeStreamThinking {
    rec: Recorder,
    /// Content-block index of the thinking block being streamed.
    open_index: Option<u64>,
    open_has_text: bool,
    /// Thinking blocks of the current streamed message already reported from
    /// `stream_event`s — used for an `assistant` repeat that carries no
    /// message id; reset at every new message.
    streamed_blocks: usize,
    /// Message ids whose thinking was streamed (their `assistant` repeat is
    /// skipped by id, so an aborted stream never suppresses a later block).
    streamed_messages: std::collections::HashSet<String>,
    /// Id of the message being streamed (`message_start`).
    current_message: Option<String>,
    /// Any `stream_event` seen (partial messages are on).
    streaming: bool,
}

impl Drop for ClaudeStreamThinking {
    /// An early return (stream error, timeout, a dropped future) still closes
    /// an open block with the right kind.
    fn drop(&mut self) {
        self.finish();
    }
}

impl Default for ClaudeStreamThinking {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeStreamThinking {
    /// Emit into the current turn's sink (a no-op outside a reply turn).
    pub fn new() -> Self {
        Self::with_recorder(Recorder::new("claude_cli"))
    }

    pub fn with_recorder(rec: Recorder) -> Self {
        Self {
            rec,
            open_index: None,
            open_has_text: false,
            streamed_blocks: 0,
            streamed_messages: std::collections::HashSet::new(),
            current_message: None,
            streaming: false,
        }
    }

    /// Look at one parsed stream-json line.
    pub fn observe(&mut self, event: &Value) -> Flow {
        // A subagent's lines (Task tool, `parent_tool_use_id` set) belong to
        // another conversation thread: never mix them into the main blocks.
        let subagent = event
            .get("parent_tool_use_id")
            .is_some_and(|v| !v.is_null());
        match event.get("type").and_then(Value::as_str) {
            Some("stream_event") => {
                if !subagent {
                    self.streaming = true;
                    if let Some(inner) = event.get("event") {
                        self.on_stream_event(inner);
                    }
                }
                Flow::Consumed
            }
            Some("assistant") if subagent => Flow::Continue,
            Some("system")
                if event.get("subtype").and_then(Value::as_str) == Some("thinking_tokens") =>
            {
                if let Some(n) = event.get("estimated_tokens").and_then(Value::as_u64) {
                    // With partial messages on, an estimate only belongs to a
                    // block that is being streamed right now.
                    if !self.streaming || self.rec.is_open() {
                        self.rec.tokens_estimate(n);
                    }
                }
                Flow::Continue
            }
            Some("assistant") => {
                let id = event.pointer("/message/id").and_then(Value::as_str);
                // Streamed live already (matched by message id): skip.
                if id.is_some_and(|id| self.streamed_messages.contains(id)) {
                    return Flow::Continue;
                }
                let by_counter = id.is_none();
                if let Some(content) = event.pointer("/message/content").and_then(Value::as_array)
                {
                    for block in content {
                        self.on_assistant_block(block, by_counter);
                    }
                }
                Flow::Continue
            }
            Some("result") => {
                if let Some(n) = event
                    .pointer("/usage/output_tokens_details/thinking_tokens")
                    .and_then(Value::as_u64)
                    .filter(|n| *n > 0)
                {
                    self.rec.turn_usage(n);
                }
                Flow::Continue
            }
            _ => Flow::Continue,
        }
    }

    /// End of the stream: close a block that never got its stop event.
    pub fn finish(&mut self) {
        if self.rec.is_open() {
            let kind = if self.open_has_text {
                ThinkingKind::Summary
            } else {
                ThinkingKind::Omitted
            };
            self.rec.end_as(kind, None, None);
        }
        self.open_index = None;
    }

    fn on_stream_event(&mut self, ev: &Value) {
        let index = ev.get("index").and_then(Value::as_u64);
        match ev.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                // A new message: leftovers of an aborted one must not
                // suppress blocks that were never streamed.
                self.finish();
                self.streamed_blocks = 0;
                self.current_message = ev
                    .pointer("/message/id")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
            Some("content_block_start") => {
                match ev.pointer("/content_block/type").and_then(Value::as_str) {
                    Some("thinking") => {
                        self.rec.start(ThinkingKind::Summary);
                        self.open_index = index;
                        self.open_has_text = false;
                        self.note_streamed();
                        if let Some(t) = ev
                            .pointer("/content_block/thinking")
                            .and_then(Value::as_str)
                            .filter(|t| !t.is_empty())
                        {
                            self.open_has_text = true;
                            self.rec.delta(t);
                        }
                    }
                    Some("redacted_thinking") => {
                        self.rec.oneshot(ThinkingKind::Redacted, None, None);
                        self.note_streamed();
                    }
                    _ => {}
                }
            }
            Some("content_block_delta") if index.is_some() && index == self.open_index => {
                // `signature_delta` and `text_delta` are ignored on purpose.
                if ev.pointer("/delta/type").and_then(Value::as_str) == Some("thinking_delta") {
                    if let Some(t) = ev
                        .pointer("/delta/thinking")
                        .and_then(Value::as_str)
                        .filter(|t| !t.is_empty())
                    {
                        self.open_has_text = true;
                        self.rec.delta(t);
                    }
                }
            }
            Some("content_block_stop") if index.is_some() && index == self.open_index => {
                self.finish();
            }
            _ => {}
        }
    }

    fn note_streamed(&mut self) {
        if let Some(id) = &self.current_message {
            self.streamed_messages.insert(id.clone());
        }
        self.streamed_blocks += 1;
    }

    fn on_assistant_block(&mut self, block: &Value, by_counter: bool) {
        let kind = match block.get("type").and_then(Value::as_str) {
            Some("thinking") => {
                let text = block
                    .get("thinking")
                    .and_then(Value::as_str)
                    .filter(|t| !t.trim().is_empty());
                Some((
                    if text.is_some() {
                        ThinkingKind::Summary
                    } else {
                        ThinkingKind::Omitted
                    },
                    text,
                ))
            }
            Some("redacted_thinking") => Some((ThinkingKind::Redacted, None)),
            _ => None,
        };
        let Some((kind, text)) = kind else {
            return;
        };
        if by_counter && self.streamed_blocks > 0 {
            // Already reported live from the partial stream (no message ids).
            self.streamed_blocks -= 1;
            return;
        }
        if self.rec.is_open() {
            // A block opened by a `thinking_tokens` estimate: this is it.
            self.rec.end_as(kind, text, None);
        } else {
            self.rec.oneshot(kind, text, None);
        }
    }
}

#[cfg(test)]
#[path = "claude_stream_tests.rs"]
pub(crate) mod tests;
