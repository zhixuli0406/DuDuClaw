//! Shared outbound boundary for every producer's step metadata.
use std::collections::{HashMap, HashSet};

use super::{ThinkingSink, narration, sanitize};
use crate::channel_reply::{ProgressEvent, StepEvent};

const TOOL_CHARS: usize = 80;
const SUMMARY_CHARS: usize = 120;

#[derive(Default)]
pub(super) struct StepState {
    advertised: HashMap<String, HashSet<String>>,
    rules: HashMap<String, Result<narration::DisplayRules, ()>>,
}

impl ThinkingSink {
    pub(super) fn set_step_tools<'a>(&self, tools: impl IntoIterator<Item = &'a str>) {
        let Ok(agent) = narration::answering_agent(self) else { return; };
        let Ok(mut state) = self.steps.lock() else { return; };
        // Replace, never union: retries and later requests can narrow the set.
        state.advertised.insert(agent, tools.into_iter().map(str::to_owned).collect());
    }

    /// Preserve the boundary even when identity, inventory or rules are absent.
    /// The callback receives only gated metadata, including at Off/Signal.
    pub fn emit_step(&self, mut event: StepEvent) {
        let agent = narration::answering_agent(self);
        let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<(String, Option<String>, Vec<String>), ()> {
            let agent = agent.as_ref().map_err(|_| ())?;
            let mut state = self.steps.lock().map_err(|_| ())?;
            let engine = self.ctx.redaction.as_ref().map(|manager| manager.engine().as_ref());
            let tool = if state.advertised.get(agent).is_some_and(|names| names.contains(&event.tool)) {
                if event.tool.len() > duduclaw_security::credential_detect::MAX_SCAN_BYTES { return Err(()); }
                duduclaw_security::credential_detect::detect(&event.tool).map_err(|_| ())?;
                let masked = sanitize::mask_text(&crate::run_steps::mask_secretish(&event.tool), engine);
                let clean: String = masked.chars().filter(|c| !c.is_control()).collect();
                let clean = duduclaw_core::truncate_chars(&clean, TOOL_CHARS);
                if clean.is_empty() { "unknown".to_string() } else { clean }
            } else { "unknown".to_string() };
            let Some(summary) = &event.summary else { return Ok((tool, None, Vec::new())); };
            let rules = state.rules.entry(agent.clone())
                .or_insert_with(|| narration::load_rules(&self.ctx.home, agent))
                .as_ref().map_err(|_| ())?;
            if summary.len() > duduclaw_security::credential_detect::MAX_SCAN_BYTES { return Err(()); }
            duduclaw_security::credential_detect::detect(summary).map_err(|_| ())?;
            let ctx = sanitize::SanitizeCtx { rules: rules.outbound.clone(), engine };
            // Check the full selected argument before the display cap. Never
            // allow a producer's early truncation to split a credential.
            match sanitize::sanitize_for_display(
                &crate::run_steps::mask_secretish(summary), &ctx, SUMMARY_CHARS,
            ) {
                sanitize::Sanitized::Text { text, .. } => Ok((tool, Some(text), Vec::new())),
                sanitize::Sanitized::Blocked(block) => Ok((tool, None, block.audit_rules())),
            }
        }));
        let rules = match checked {
            Ok(Ok((tool, summary, rules))) => {
                event.tool = tool;
                event.summary = summary;
                rules
            }
            _ => {
                event.tool = "unknown".to_string();
                event.summary = None;
                vec!["gate_error".to_string()]
            }
        };
        if !rules.is_empty() {
            if let Ok(agent) = agent {
                let rules: Vec<_> = rules.into_iter().map(|rule| format!("step: {rule}")).collect();
                duduclaw_security::audit::log_contract_violation(&self.ctx.home, &agent, &rules);
            }
        }
        if let Some(forward) = &self.forward { forward(ProgressEvent::Step(event)); }
    }
}
