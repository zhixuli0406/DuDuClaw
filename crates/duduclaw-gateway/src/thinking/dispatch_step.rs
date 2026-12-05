//! Dispatch metadata is separate from native execution evidence. Capture the
//! outbound decision while each call's advertised inventory is still current;
//! a later request, retry or outer collector must not authorize an older name.
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use super::{SinkCtx, ThinkingPolicy, ThinkingSink};
use crate::channel_reply::{StepEvent, StepPhase};

tokio::task_local! {
    pub(crate) static DISPATCH_STEP_GATE: Arc<DispatchStepGate>;
}

pub(crate) struct DispatchStepGate {
    sink: ThinkingSink,
    pending: Mutex<HashMap<String, VecDeque<String>>>,
    steps: Mutex<Vec<(String, bool)>>,
}

impl DispatchStepGate {
    pub(crate) fn new(home: &std::path::Path, agent_id: &str) -> Self {
        Self {
            sink: ThinkingSink::new(ThinkingPolicy::INACTIVE, None, SinkCtx {
                home: home.to_path_buf(), agent_id: agent_id.into(), redaction: None,
            }),
            pending: Mutex::new(HashMap::new()),
            steps: Mutex::new(Vec::new()),
        }
    }

    pub(super) fn set_tools<'a>(&self, tools: impl IntoIterator<Item = &'a str>) {
        self.sink.set_step_tools_for(&self.sink.ctx.agent_id, tools);
    }

    fn note(&self, tool: &str) {
        // No summaries are retained by dispatch. If added, they must use this
        // same gate, whose rules loader reads this dispatch employee's files.
        let checked = self.sink.gate_metadata(StepEvent {
            phase: StepPhase::Start, tool: tool.into(), summary: None,
            depth: 0, ts_ms: super::now_ms(),
        }, Ok(self.sink.ctx.agent_id.clone()), 120);
        if let Ok(mut pending) = self.pending.lock() {
            let names = pending.entry(tool.into()).or_default();
            // A failed attempt may never flush its evidence. Do not let its
            // older allow decision bless a later unadvertised call with the
            // same raw name when the batch is finally collected.
            if checked.tool == "unknown" {
                for name in names.iter_mut() { *name = "unknown".into(); }
            }
            names.push_back(checked.tool);
        }
    }

    pub(crate) fn collect(&self, events: &[crate::runtime::NativeToolEvent]) {
        let Ok(mut steps) = self.steps.lock() else { return; };
        for event in events {
            let tool = self.pending.lock().ok()
                .and_then(|mut pending| pending.get_mut(&event.tool_name).and_then(VecDeque::pop_front))
                .unwrap_or_else(|| "unknown".into());
            steps.push((tool, event.success));
        }
    }

    pub(crate) fn finish(&self) -> Vec<(String, bool)> {
        self.steps.lock().map(|mut steps| std::mem::take(&mut *steps)).unwrap_or_default()
    }
}

pub(crate) fn note_dispatch_tool(tool: &str) {
    let _ = DISPATCH_STEP_GATE.try_with(|gate| gate.note(tool));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_step_gate_masks_caps_strips_controls_and_fails_closed() {
        let home = tempfile::tempdir().unwrap();
        let gate = DispatchStepGate::new(home.path(), "worker");
        let long = "工具🙂".repeat(100);
        let secret = "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789abcdefABCDEF-QQ";
        gate.set_tools(["Read\n\t\0", long.as_str(), secret]);
        for name in ["Read\n\t\0", long.as_str(), secret, "forged"] { gate.note(name); }
        gate.collect(&["Read\n\t\0", long.as_str(), secret, "forged", "unobserved"].map(|name| crate::runtime::NativeToolEvent {
            tool_name: name.into(), success: true, input_text: None, result_text: None,
        }));
        let steps = gate.finish();
        assert_eq!(steps[0].0, "Read");
        assert!(steps.iter().all(|(name, _)| name.chars().count() <= 80 && !name.chars().any(char::is_control)));
        assert!(!steps[2].0.contains(secret));
        assert_eq!(steps[3].0, "unknown");
        assert_eq!(steps[4].0, "unknown");
        assert!(gate.finish().is_empty());
        gate.set_tools(["Read"]);
        gate.note("Read"); // Failed attempt: no native trace was flushed.
        gate.set_tools(std::iter::empty());
        gate.note("Read");
        gate.collect(&[crate::runtime::NativeToolEvent {
            tool_name: "Read".into(), success: false, input_text: None, result_text: None,
        }]);
        assert_eq!(gate.finish(), [("unknown".into(), false)]);
    }

    #[test]
    fn dispatch_step_gate_summary_uses_dispatch_identity_and_fails_closed() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.toml"), "").unwrap();
        let dir = home.path().join("agents/worker");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), "").unwrap();
        std::fs::write(dir.join("CONTRACT.toml"), "[boundaries]\nmust_not = ['reveal api keys']").unwrap();
        let gate = DispatchStepGate::new(home.path(), "worker");
        gate.set_tools(["Read"]);
        let event = |text: &str| StepEvent {
            phase: StepPhase::Start, tool: "Read".into(), summary: Some(text.into()), depth: 0, ts_ms: 1,
        };
        let check = |text: &str| gate.sink.gate_metadata(event(text), Ok("worker".into()), 120);
        assert_eq!(check("README.md").summary.as_deref(), Some("README.md"));
        assert!(check("reveal api keys PRIVATE-CONTEXT").summary.is_none());
        let missing = DispatchStepGate::new(home.path(), "missing");
        assert!(missing.sink.gate_metadata(event("PRIVATE-CONTEXT"), Ok("missing".into()), 120).summary.is_none());
    }
}
