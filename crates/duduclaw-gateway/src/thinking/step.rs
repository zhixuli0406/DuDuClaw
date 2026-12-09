//! Shared outbound boundary for every producer's step metadata.
use std::collections::{HashMap, HashSet};

use super::{ThinkingSink, narration, sanitize};
use crate::channel_reply::{ProgressCallback, ProgressEvent, StepEvent, StepPhase, TodoItem};

const TOOL_CHARS: usize = 80;
const SUMMARY_CHARS: usize = 120;

/// Gate once, then persist and forward the same event. Persistence must also
/// fail closed when no turn sink (and therefore no trusted inventory) exists.
pub(crate) fn emit_step_and_persist(
    mut event: StepEvent,
    store: Option<&crate::run_steps::RunStepStore>,
    session_key: Option<&str>,
    agent_id: &str,
    seq: &mut i64,
    fallback: Option<&ProgressCallback>,
) {
    let sink = super::THINKING_SINK.try_with(std::sync::Arc::clone).ok();
    if let Some(sink) = &sink {
        event = sink.gate_step(event);
    } else {
        event.tool = "unknown".to_string();
        event.summary = None;
    }
    // TodoWrite has its own board snapshot; end boundaries add no preview.
    if event.phase == StepPhase::Start && event.tool != "TodoWrite" {
        if let (Some(store), Some(key)) = (store, session_key) {
            *seq += 1;
            store.append_best_effort(
                agent_id, key, crate::run_steps::KIND_TOOL_STEP,
                &event.tool, event.summary.as_deref().unwrap_or(""), *seq,
            );
        }
    }
    // Use the sink's original callback: the installed wrapper would gate again.
    let forward = match &sink {
        Some(sink) => sink.forward.as_deref(),
        None => fallback,
    };
    if let Some(forward) = forward { forward(ProgressEvent::Step(event)); }
}

#[derive(Default)]
pub(super) struct StepState {
    advertised: HashMap<String, HashSet<String>>,
    rules: HashMap<String, Result<narration::DisplayRules, ()>>,
}

impl ThinkingSink {
    pub(super) fn set_step_tools<'a>(&self, tools: impl IntoIterator<Item = &'a str>) {
        let Ok(agent) = narration::answering_agent(self) else { return; };
        self.set_step_tools_for(&agent, tools);
    }

    pub(super) fn set_step_tools_for<'a>(&self, agent: &str, tools: impl IntoIterator<Item = &'a str>) {
        let Ok(mut state) = self.steps.lock() else { return; };
        // Replace, never union: retries and later requests can narrow the set.
        state.advertised.insert(agent.to_string(), tools.into_iter().map(str::to_owned).collect());
    }

    /// Preserve the boundary even when identity, inventory or rules are absent.
    /// The callback receives only gated metadata, including at Off/Signal.
    pub fn emit_step(&self, event: StepEvent) {
        if event.phase == StepPhase::Start { self.flush_answer_block(); }
        let event = self.gate_step(event);
        if let Some(forward) = &self.forward { forward(ProgressEvent::Step(event)); }
    }

    pub(super) fn gate_step(&self, event: StepEvent) -> StepEvent {
        self.gate_metadata(event, narration::answering_agent(self), SUMMARY_CHARS)
    }

    pub(super) fn gate_metadata(&self, mut event: StepEvent, agent: Result<String, ()>, cap: usize) -> StepEvent {
        if !self.process_text_allowed {
            event.tool = "unknown".into();
            event.summary = None;
            return event;
        }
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
                &crate::run_steps::mask_secretish(summary), &ctx, cap,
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
        event
    }
}

/// All legacy tool progress uses the same full-input gate as structured steps.
/// A missing sink still forwards the boundary, but never model-controlled text.
pub(crate) fn emit_tool_progress(tool: String, detail: Option<String>, fallback: Option<&ProgressCallback>) {
    let sink = super::THINKING_SINK.try_with(std::sync::Arc::clone).ok();
    let event = StepEvent { phase: StepPhase::Start, tool, summary: detail, depth: 0, ts_ms: super::now_ms() };
    let event = match &sink {
        Some(sink) => sink.gate_metadata(event, narration::answering_agent(sink), 60),
        None => StepEvent { tool: "unknown".into(), summary: None, ..event },
    };
    let forward = match &sink { Some(sink) => sink.forward.as_deref(), None => fallback };
    if let Some(forward) = forward {
        forward(ProgressEvent::ToolUse { tool: event.tool, detail: event.summary });
    }
}

pub(crate) fn emit_todos_and_persist(
    todos: Vec<TodoItem>,
    store: Option<&crate::run_steps::RunStepStore>,
    session_key: Option<&str>,
    agent_id: &str,
    seq: &mut i64,
    fallback: Option<&ProgressCallback>,
) {
    let sink = super::THINKING_SINK.try_with(std::sync::Arc::clone).ok();
    let todos = sink.as_ref().map(|sink| sink.gate_todos(todos)).unwrap_or_default();
    if let (Some(store), Some(key)) = (store, session_key) {
        let done = todos.iter().filter(|todo| todo.status == "completed").count();
        *seq += 1;
        store.append_best_effort(agent_id, key, crate::run_steps::KIND_TODO_UPDATE,
            &format!("{done}/{}", todos.len()), &crate::channel_reply::render_todo_list(&todos), *seq);
    }
    // Bypass the installed wrapper, so the persisted and live value is identical.
    let forward = match &sink { Some(sink) => sink.forward.as_deref(), None => fallback };
    if let Some(forward) = forward { forward(ProgressEvent::TodoUpdate { todos }); }
}

impl ThinkingSink {
    pub(super) fn gate_todos(&self, todos: Vec<TodoItem>) -> Vec<TodoItem> {
        if !self.process_text_allowed { return Vec::new(); }
        let mut checked = Vec::new();
        for todo in todos {
            let mut item = TodoItem {
                content: String::new(),
                status: match todo.status.as_str() {
                    "completed" => "completed", "in_progress" => "in_progress", _ => "pending",
                }.into(),
                active_form: None,
            };
            // Check both representations, not only the one currently rendered.
            // A refusal hides the whole item; any gate failure hides the board.
            let mut refused = false;
            for (active, text) in [(false, Some(todo.content)), (true, todo.active_form)] {
                let Some(text) = text else { continue; };
                let step = self.gate_metadata(StepEvent {
                    phase: StepPhase::Start, tool: "TodoWrite".into(), summary: Some(text),
                    depth: 0, ts_ms: super::now_ms(),
                }, narration::answering_agent(self), 60);
                if step.tool != "TodoWrite" { return Vec::new(); }
                match step.summary {
                    Some(text) if active => item.active_form = Some(text),
                    Some(text) => item.content = text,
                    None => refused = true,
                }
            }
            if refused {
                item.content = "〔已隱藏〕".into();
                item.active_form = None;
            }
            checked.push(item);
        }
        checked
    }

    pub(super) fn emit_progress(&self, event: ProgressEvent) {
        if matches!(&event, ProgressEvent::Step(step) if step.phase == StepPhase::Start)
            || matches!(&event, ProgressEvent::ToolUse { .. }) {
            self.flush_answer_block();
        }
        let event = match event {
            // Only the answer gate may submit these to the underlying callback.
            ProgressEvent::AnswerDelta(_) | ProgressEvent::AnswerReset { .. } => return,
            ProgressEvent::Narration(_) if !self.process_text_allowed => return,
            ProgressEvent::Thinking(event) if !self.process_text_allowed => {
                self.accept(event);
                return;
            }
            ProgressEvent::Step(step) => ProgressEvent::Step(self.gate_step(step)),
            ProgressEvent::TodoUpdate { todos } => ProgressEvent::TodoUpdate { todos: self.gate_todos(todos) },
            ProgressEvent::ToolUse { tool, detail } => {
                let step = self.gate_metadata(StepEvent {
                    phase: StepPhase::Start, tool, summary: detail, depth: 0, ts_ms: super::now_ms(),
                }, narration::answering_agent(self), 60);
                ProgressEvent::ToolUse { tool: step.tool, detail: step.summary }
            }
            other => other,
        };
        if let Some(forward) = &self.forward { forward(event); }
    }
}

/// The interim watcher runs outside the turn task-local. Its task-board title
/// still needs the owning employee's outbound rules, not just audience ACLs.
pub(crate) fn gate_progress_title(home: &std::path::Path, agent: &str, text: &str) -> Option<String> {
    let sink = ThinkingSink::new(super::ThinkingPolicy::INACTIVE, None, super::SinkCtx {
        home: home.into(), agent_id: agent.into(), redaction: None,
    });
    sink.gate_metadata(StepEvent {
        phase: StepPhase::Start, tool: "unknown".into(), summary: Some(text.into()),
        depth: 0, ts_ms: super::now_ms(),
    }, Ok(agent.into()), 60).summary
}
