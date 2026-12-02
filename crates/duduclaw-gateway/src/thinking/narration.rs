//! Dashboard-only outbound boundary for complete between-tool explanations.
//! No vault restore, no answer assembly, and no thinking redaction latch:
//! Prospective per-turn transcripts are checked before each callback.

use std::collections::HashMap;
use std::path::{Component, Path};
use std::sync::Arc;

use super::{SinkLevel, ThinkingSink, now_ms, policy, sanitize};
use crate::channel_reply::{NarrationEvent, OutboundRules, ProgressEvent};

const SEGMENT_CHARS: usize = 1_000;
const TURN_CHARS: usize = 6_000;

pub(super) struct DisplayRules {
    ceiling: SinkLevel,
    pub(super) outbound: Arc<OutboundRules>,
}

#[derive(Default)]
pub(super) struct NarrationState {
    next_id: usize,
    shown_chars: usize,
    // Both are bounded by TURN_CHARS. Retain source whitespace for split
    // detectors, and the exact emitted text for checks after trim/truncation.
    security_text: String,
    displayed_text: String,
    failed: bool,
    rules: HashMap<String, Result<DisplayRules, ()>>,
}

/// Unlike thinking's status fallback, an invalid display setting cannot
/// authorize narration text. Missing keys retain their documented defaults;
/// missing config/agent files, unreadable files and invalid section types deny.
/// An absent optional CONTRACT.toml has the runtime's empty-contract meaning.
fn display_level(table: &toml::Table, section: &str, key: &str) -> Result<SinkLevel, ()> {
    let Some(section) = table.get(section) else { return Ok(SinkLevel::Summary); };
    let section = section.as_table().ok_or(())?;
    let Some(value) = section.get(key) else { return Ok(SinkLevel::Summary); };
    let show = value.as_str().ok_or(())?.parse().map_err(|_| ())?;
    Ok(policy::level_for(show))
}

fn read_table(path: &Path) -> Result<toml::Table, ()> {
    std::fs::read_to_string(path).map_err(|_| ())?.parse().map_err(|_| ())
}

/// Use the owner's plain placeholder for vault tokens, without any lookup.
/// The shared sanitizer still applies rule-engine and secret masking next.
fn mask_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for part in text.split_inclusive('>') {
        if let Some((before, tail)) = part.rsplit_once(duduclaw_redaction::token::TOKEN_PREFIX) {
            let candidate = format!("{}{tail}", duduclaw_redaction::token::TOKEN_PREFIX);
            if duduclaw_redaction::token::Token::parse(&candidate).is_some() {
                out.push_str(before);
                out.push_str("〔已遮蔽〕");
                continue;
            }
        }
        out.push_str(part);
    }
    out
}

pub(super) fn load_rules(home: &Path, agent_id: &str) -> Result<DisplayRules, ()> {
    // Do not let a missing or malformed identity select another directory.
    let mut components = Path::new(agent_id).components();
    if !matches!(components.next(), Some(Component::Normal(_))) || components.next().is_some() {
        return Err(());
    }
    let global = read_table(&home.join("config.toml"))?;
    let dir = home.join("agents").join(agent_id);
    let agent = read_table(&dir.join("agent.toml"))?;
    let contract = match std::fs::read_to_string(dir.join("CONTRACT.toml")) {
        Ok(text) => toml::from_str(&text).map_err(|_| ())?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Default::default(),
        Err(_) => return Err(()),
    };
    let ceiling = display_level(&global, "thinking", "display")?
        .min(display_level(&agent, "model", "show_thinking")?);
    Ok(DisplayRules {
        ceiling,
        outbound: Arc::new(OutboundRules::for_display(&agent, contract)?),
    })
}

/// Keep the installed identity fallback, but never recover a poisoned
/// answerer slot as if no routing decision had been made.
pub(super) fn answering_agent(sink: &ThinkingSink) -> Result<String, ()> {
    if let Ok(agent) = crate::claude_runner::CHANNEL_REPLY_AGENT_ID.try_with(Clone::clone) {
        return if agent.is_empty() { Err(()) } else { Ok(agent) };
    }
    match crate::trigger_route::ANSWERED_BY.try_with(|slot| {
        slot.lock().map(|who| who.as_ref().map(|who| who.id.clone())).map_err(|_| ())
    }) {
        Ok(Ok(Some(agent))) if !agent.is_empty() => Ok(agent),
        Ok(Err(())) | Ok(Ok(Some(_))) => Err(()),
        _ if !sink.ctx.agent_id.is_empty() => Ok(sink.ctx.agent_id.clone()),
        _ => Err(()),
    }
}

/// Check the entire prospective transcript, not a fixed-size suffix whose
/// length could be shorter than a configured CONTRACT rule. Never retain a
/// refused segment: later independent safe explanations can still be shown.
fn check_prospective(history: &str, current: &str, ctx: &sanitize::SanitizeCtx<'_>)
    -> Result<(), Vec<String>>
{
    let joined = format!("{history}{current}");
    // The detector otherwise scans only a byte prefix. Refuse oversized input
    // instead of treating an unchecked suffix as safe.
    if joined.len() > duduclaw_security::credential_detect::MAX_SCAN_BYTES {
        return Err(vec!["gate_error".to_string()]);
    }
    // Detector failures are errors, not a successful replacement string.
    duduclaw_security::credential_detect::detect(&joined)
        .map_err(|_| vec!["gate_error".to_string()])?;
    if !history.is_empty() {
        let together = sanitize::mask_sensitive_text(&joined, ctx.engine);
        let apart = format!("{}{}", sanitize::mask_sensitive_text(history, ctx.engine),
            sanitize::mask_sensitive_text(current, ctx.engine));
        if together != apart {
            return Err(vec!["cross_segment_secret".to_string()]);
        }
    }
    match crate::channel_reply::check_outbound_with(
        &sanitize::mask_text(&mask_tokens(&joined), ctx.engine), &ctx.rules,
    ) {
        crate::channel_reply::OutboundVerdict::Blocked(block) => Err(block.audit_rules()),
        crate::channel_reply::OutboundVerdict::Redacted(_) if !history.is_empty() =>
            Err(vec!["cross_segment_guardrail".to_string()]),
        _ => Ok(()),
    }
}

impl ThinkingSink {
    /// Check the full segment before truncation; only this production path
    /// constructs ProgressEvent::Narration. A gate failure never forwards text.
    pub fn accept_narration(&self, text: &str, source: &'static str) {
        if !self.policy.shows_narration() || text.trim().is_empty() { return; }
        let Ok(agent_id) = answering_agent(self) else { return; };
        let Ok(mut state) = self.narration.lock() else { return; };
        if state.failed { return; }
        let id = state.next_id;
        let Some(next_id) = id.checked_add(1) else { state.failed = true; return; };
        state.next_id = next_id;
        let mut event = NarrationEvent {
            id: format!("n{id}"), text: None, withheld: true, truncated: false,
            source, ts_ms: now_ms(),
        };
        let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let rules = state.rules.entry(agent_id.clone())
                .or_insert_with(|| load_rules(&self.ctx.home, &agent_id))
                .as_ref().map_err(|_| vec!["gate_error".to_string()])?;
            // Honor a stricter cap already observed by the thinking path.
            // A poisoned ceiling cache is an error, never a permissive fallback.
            let prior_cap = self.ceilings.lock().map_err(|_| vec!["gate_error".to_string()])?
                .get(&agent_id).copied().unwrap_or(SinkLevel::Summary);
            if !matches!(self.policy.level.min(rules.ceiling).min(prior_cap), SinkLevel::Status | SinkLevel::Summary) {
                return Ok(None);
            }
            if !matches!(source, "claude_cli" | "codex" | "tool_loop") { return Err(vec!["gate_error".to_string()]); }
            let ctx = sanitize::SanitizeCtx {
                rules: Arc::clone(&rules.outbound),
                engine: self.ctx.redaction.as_ref().map(|manager| manager.engine().as_ref()),
            };
            // Do not insert a separator: Text parts and producer events may be
            // arbitrary fragments of one credential or CONTRACT phrase.
            check_prospective(&state.security_text, text, &ctx)?;
            let result = sanitize::sanitize_for_display(&mask_tokens(text), &ctx, SEGMENT_CHARS);
            if let sanitize::Sanitized::Text { text: shown, .. } = &result {
                check_prospective(&state.displayed_text, shown, &ctx)?;
            }
            Ok(Some(result))
        }));
        let source_text = text;
        let audit_rules = match checked {
            Ok(Ok(None)) => return,
            Ok(Ok(Some(sanitize::Sanitized::Text { text, truncated, .. }))) => {
                let chars = text.chars().count();
                event.withheld = false;
                let source_chars = source_text.chars().count();
                let fits = chars <= TURN_CHARS.saturating_sub(state.shown_chars)
                    && source_chars <= TURN_CHARS.saturating_sub(state.security_text.chars().count());
                event.truncated = truncated || !fits;
                if fits {
                    state.shown_chars += chars;
                    state.security_text.push_str(source_text);
                    state.displayed_text.push_str(&text);
                    event.text = (!text.is_empty()).then_some(text);
                }
                Vec::new()
            }
            Ok(Ok(Some(sanitize::Sanitized::Blocked(block)))) => block.audit_rules()
                .into_iter().map(|rule| format!("narration: {rule}")).collect(),
            Ok(Err(rules)) => rules.into_iter().map(|rule| format!("narration: {rule}")).collect(),
            Err(_) => {
                state.failed = true;
                vec!["narration: gate_error".to_string()]
            }
        };
        // Audit I/O and callbacks run outside the state mutex.
        drop(state);
        if !audit_rules.is_empty() {
            duduclaw_security::audit::log_contract_violation(&self.ctx.home, &agent_id, &audit_rules);
        }
        if let Some(forward) = &self.forward {
            forward(ProgressEvent::Narration(event));
        }
    }
}

#[cfg(test)]
#[path = "narration_tests.rs"]
mod tests;
