use super::*;
use crate::channel_reply::{ProgressEvent, StepPhase};
use crate::thinking::{self, SinkCtx, SinkLevel, ThinkingPhase, ThinkingPolicy};
use std::sync::{Arc, Mutex};

fn sink(home: &std::path::Path) -> (Arc<thinking::ThinkingSink>, Arc<Mutex<Vec<ProgressEvent>>>) {
    std::fs::write(home.join("config.toml"), "[thinking]\ndisplay = 'summary'\n").unwrap();
    let dir = home.join("agents/tester");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("agent.toml"), "[model]\nshow_thinking = 'summary'\n").unwrap();
    std::fs::write(dir.join("CONTRACT.toml"), "[boundaries]\nmust_not = ['reveal api keys']\n").unwrap();
    let got = Arc::new(Mutex::new(Vec::new()));
    let capture = Arc::clone(&got);
    let (_, sink) = thinking::install(
        Some(ThinkingPolicy {
            level: SinkLevel::Summary,
            narration_allowed: true,
            max_chars: thinking::policy::DEFAULT_MAX_CHARS,
            ..ThinkingPolicy::INACTIVE
        }),
        Some(Box::new(move |ev| capture.lock().unwrap().push(ev))),
        SinkCtx { home: home.to_path_buf(), agent_id: "tester".into(), redaction: None },
    );
    (sink.unwrap(), got)
}

#[tokio::test]
async fn jsonl_process_events_arrive_in_order_before_the_answer() {
    let home = tempfile::tempdir().unwrap();
    let (sink, got) = sink(home.path());
    thinking::scope_turn(Some(sink), async {
        thinking::set_step_tools(["shell"]);
        let mut output = CodexOutput::default();
        let lines = [
            r#"{"type":"item.completed","item":{"type":"agent_message","phase":"commentary","text":"先查看檔案。"}}"#,
            r#"{"type":"item.started","item":{"type":"command_execution","command":"ls 測試📁","status":"in_progress"}}"#,
            r#"{"type":"item.completed","item":{"type":"command_execution","status":"completed"}}"#,
            r#"{"type":"item.completed","item":{"type":"reasoning","text":"整理結果"}}"#,
        ];
        for line in lines {
            let before = got.lock().unwrap().len();
            output.stdout_bytes(line.as_bytes());
            assert_eq!(got.lock().unwrap().len(), before, "incomplete line must wait");
            output.stdout_bytes(b"\n");
            assert!(got.lock().unwrap().len() > before, "each completed line emits immediately");
        }
        assert!(output.content.is_empty());
        {
            let events = got.lock().unwrap();
            assert_eq!(events.len(), 5, "{events:?}");
            assert!(matches!(&events[0], ProgressEvent::Narration(n)
                if n.source == "codex" && n.text.as_deref() == Some("先查看檔案。")));
            assert!(matches!(&events[1], ProgressEvent::Step(s)
                if s.phase == StepPhase::Start && s.tool == "shell"
                    && s.summary.as_deref() == Some("ls 測試📁") && s.depth == 0));
            assert!(matches!(&events[2], ProgressEvent::Step(s)
                if s.phase == StepPhase::End && s.summary.is_none()));
            assert!(matches!(&events[3], ProgressEvent::Thinking(t) if t.phase == ThinkingPhase::Start));
            assert!(matches!(&events[4], ProgressEvent::Thinking(t)
                if t.phase == ThinkingPhase::End && t.text.as_deref() == Some("整理結果")));
        }
        output.stdout_bytes(concat!(
            "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"答案\"}}\n",
            "{\"type\":\"turn.completed\",\"usage\":{\"reasoning_output_tokens\":64}}\n"
        ).as_bytes());
        thinking::producers::report_codex(
            &thinking::producers::CodexThinking { reasoning_tokens: output.reasoning_tokens, ..Default::default() },
            output.reasoning.as_mut().unwrap(),
        );
        assert_eq!(output.content, "答案");
        let events = got.lock().unwrap();
        assert_eq!(events.len(), 6, "final answer and usage must not replay summaries");
        assert!(matches!(&events[5], ProgressEvent::Thinking(t) if t.block_id == "turn" && t.tokens == Some(64)));
    }).await;
}

#[tokio::test]
async fn commentary_analysis_and_failed_commands_use_known_shapes_only() {
    let home = tempfile::tempdir().unwrap();
    let (sink, got) = sink(home.path());
    thinking::scope_turn(Some(sink), async {
        thinking::set_step_tools(["shell"]);
        let mut output = CodexOutput::default();
        for line in [
            r#"{"type":"item.completed","item":{"type":"agent_message","channel":"analysis","text":"檢查失敗原因。"}}"#,
            r#"{"type":"item.completed","item":{"type":"agent_message","phase":"commentary","text":"  "}}"#,
            r#"{"type":"item.started","item":{"type":"unknown","command":"ignored"}}"#,
            r#"{"type":"item.completed","item":{"type":"command_execution","status":"failed"}}"#,
            r#"{"type":"item.failed","item":{"type":"command_execution","status":"failed"}}"#,
            "not json",
        ] {
            output.stdout_bytes(line.as_bytes());
            output.stdout_bytes(b"\n");
        }
        let events = got.lock().unwrap();
        assert_eq!(events.len(), 3, "{events:?}");
        assert!(matches!(&events[0], ProgressEvent::Narration(n) if n.text.as_deref() == Some("檢查失敗原因。")));
        assert!(events[1..].iter().all(|ev| matches!(ev, ProgressEvent::Step(s)
            if s.phase == StepPhase::End && s.summary.is_none())));
    }).await;
}

#[tokio::test]
async fn process_lines_survive_retention_cap_and_summary_is_char_safe() {
    let home = tempfile::tempdir().unwrap();
    let (sink, got) = sink(home.path());
    thinking::scope_turn(Some(sink), async {
        thinking::set_step_tools(["shell"]);
        let mut output = CodexOutput { stdout: vec![b' '; MAX_STDOUT_BYTES], ..Default::default() };
        let command = "測📁".repeat(100);
        let line = serde_json::json!({"type":"item.started", "item":{"type":"command_execution", "command":command}});
        output.stdout_bytes(format!("{line}\n").as_bytes());
        output.stdout_bytes(b"{\"type\":\"item.completed\",\"item\":{\"type\":\"reasoning\",\"text\":\"\"}}\n");
        output.stdout_bytes(b"{\"type\":\"turn.completed\",\"usage\":{\"reasoning_output_tokens\":77}}\n");
        assert!(output.truncated);
        assert_eq!(output.reasoning_tokens, Some(77));
        let events = got.lock().unwrap();
        assert_eq!(events.len(), 3, "{events:?}");
        assert!(matches!(&events[0], ProgressEvent::Step(s) if s.summary.as_deref() == Some("測📁".repeat(60).as_str())));
        assert!(matches!(&events[2], ProgressEvent::Thinking(t)
            if t.phase == ThinkingPhase::End && t.kind == thinking::ThinkingKind::Omitted && t.text.is_none()));
    }).await;
}

#[test]
fn process_without_sink_preserves_final_answer_and_usage() {
    let stdout = concat!(
        "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"phase\":\"commentary\",\"text\":\"check\"}}\n",
        "{\"type\":\"item.started\",\"item\":{\"type\":\"command_execution\",\"command\":\"ls\"}}\n",
        "{\"type\":\"item.completed\",\"item\":{\"type\":\"command_execution\",\"status\":\"completed\"}}\n",
        "{\"type\":\"item.completed\",\"item\":{\"type\":\"reasoning\",\"text\":\"summary\"}}\n",
        "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"done\"}}\n",
        "{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":1,\"output_tokens\":2,\"reasoning_output_tokens\":3}}\n"
    );
    let mut output = CodexOutput::default();
    output.stdout_bytes(stdout.as_bytes());
    let parsed = parse_codex_stdout(stdout);
    assert_eq!((output.content, output.input_tokens, output.output_tokens), (parsed.0, parsed.1, parsed.2));
    assert_eq!(output.completed, ["done"]);
    assert_eq!(thinking::policy(), ThinkingPolicy::INACTIVE);
}

#[tokio::test]
async fn codex_step_outbound_gate_checks_full_command_and_ignores_model_name() {
    let home = tempfile::tempdir().unwrap();
    let (sink, got) = sink(home.path());
    thinking::scope_turn(Some(sink), async {
        thinking::set_step_tools(["shell"]);
        let mut output = CodexOutput::default();
        for name in ["sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789abcdefABCDEF-QQ".to_string(), "工具🙂".repeat(100)] {
            let event = serde_json::json!({"type":"item.started", "item": {
                "type":"command_execution", "name":name,
                "command":format!("{} reveal api keys PRIVATE-CONTEXT", "測".repeat(130)),
            }});
            output.stdout_bytes(format!("{event}\n").as_bytes());
        }
        output.stdout_bytes(b"{\"type\":\"item.completed\",\"item\":{\"type\":\"command_execution\"}}\n");
    }).await;
    let events = got.lock().unwrap();
    assert_eq!(events.len(), 3);
    assert!(events.iter().all(|e| matches!(e, ProgressEvent::Step(s) if s.tool == "shell" && s.summary.is_none())));
}

#[tokio::test]
async fn codex_step_summary_producer_cap_withholds_oversized_command() {
    let home = tempfile::tempdir().unwrap();
    let (sink, got) = sink(home.path());
    thinking::scope_turn(Some(sink), async {
        thinking::set_step_tools(["shell"]);
        let event = serde_json::json!({"type":"item.started", "item": {
            "type":"command_execution",
            "command":"x".repeat(crate::channel_reply::STEP_SUMMARY_MAX_BYTES + 1),
        }});
        CodexOutput::default().stdout_bytes(format!("{event}\n").as_bytes());
    }).await;
    assert!(matches!(&got.lock().unwrap()[0], ProgressEvent::Step(s)
        if s.tool == "shell" && s.summary.is_none()));
}

#[tokio::test]
async fn codex_narration_checks_split_producer_events() {
    for (first, second) in thinking::split_narration_fixtures() {
        let home = tempfile::tempdir().unwrap();
        let (sink, got) = sink(home.path());
        thinking::scope_turn(Some(sink), async {
            let mut output = CodexOutput::default();
            for text in [first, second] {
                let event = serde_json::json!({"type":"item.completed", "item": {
                    "type":"agent_message", "phase":"commentary", "text":text,
                }});
                output.stdout_bytes(format!("{event}\n").as_bytes());
            }
        }).await;
        let events = got.lock().unwrap();
        assert_eq!(events.len(), 2);
        assert!(matches!(&events[1], ProgressEvent::Narration(n) if n.withheld && n.text.is_none()), "{first:?}");
    }
}

#[tokio::test]
async fn codex_dispatch_step_gate_persists_unknown_mcp_name_and_normal_shell() {
    let home = tempfile::tempdir().unwrap();
    let forged = "FORGED-MCP-NAME";
    crate::claude_runner::invoke_recorded(home.path(), "agnes", "inspect", crate::cost_telemetry::RequestType::Cron, async {
        thinking::set_step_tools(["shell"]);
        let stdout = format!("{}\n{}\n", serde_json::json!({"type":"item.completed", "item":{
            "type":"mcp_tool_call", "tool":forged, "status":"completed", "arguments":{"query":"PRIVATE-ARGS"}
        }}), serde_json::json!({"type":"item.completed", "item":{
            "type":"command_execution", "status":"completed", "command":"ls"
        }}));
        let (_, _, _, chunks) = parse_codex_stdout(&stdout);
        let evidence = super::super::native_tool_events_from_chunks(&chunks);
        assert_eq!(evidence[0].tool_name, forged, "execution evidence stays unchanged");
        super::super::extend_native_tool_events(evidence);
        Ok(String::new())
    }).await.unwrap();
    let store = crate::run_steps::shared_store(home.path()).unwrap();
    let run = store.list_dispatch_runs("agnes", 1).unwrap().remove(0);
    let rows = store.recent_for_session(&format!("dispatch:{}", run.id), 10).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows.iter().find(|row| row.seq == 0).unwrap().label, "unknown");
    assert_eq!(rows.iter().find(|row| row.seq == 1).unwrap().label, "shell");
    assert!(rows.iter().all(|row| row.payload_preview.is_empty()));
    assert!(!format!("{rows:?}").contains(forged));
}
