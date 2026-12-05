//! Stream-json fixtures for Claude's between-tool text and summarized
//! progress updates. No CLI process or real model quota is required.

use super::*;
use super::cli_env::ClaudeNarration;
use crate::thinking::{SinkCtx, SinkLevel, ThinkingPolicy, ThinkingSink};
use serde_json::{Value, json};
use std::sync::Mutex;

fn assistant(content: Value) -> Value {
    json!({"type":"assistant", "message":{"content":content}})
}

fn text(text: &str) -> Value { json!({"type":"text", "text":text}) }
fn tool(id: &str) -> Value { json!({"type":"tool_use", "id":id, "name":"Read", "input":{}}) }
fn result() -> Value { json!({"type":"result", "result":"完成"}) }

async fn collect(events: &[Value], level: SinkLevel, valid_contract: bool) -> Vec<ProgressEvent> {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("agents/agnes");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(home.path().join("config.toml"), "[thinking]\ndisplay = 'summary'\n").unwrap();
    std::fs::write(dir.join("agent.toml"), "[model]\nshow_thinking = 'summary'\n").unwrap();
    if valid_contract {
        std::fs::write(dir.join("CONTRACT.toml"), "[boundaries]\nmust_not = ['reveal api keys']\n").unwrap();
    } else {
        // An absent optional contract is valid; malformed content must fail closed.
        std::fs::write(dir.join("CONTRACT.toml"), "[broken").unwrap();
    }
    let got = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&got);
    let cb: ProgressCallback = Box::new(move |event| captured.lock().unwrap().push(event));
    let sink = Arc::new(ThinkingSink::new(
        ThinkingPolicy { level, narration_allowed: true, max_chars: 4_000, ..ThinkingPolicy::INACTIVE },
        Some(Arc::new(cb)),
        SinkCtx { home: home.path().to_path_buf(), agent_id: "agnes".into(), redaction: None },
    ));
    let store = crate::run_steps::RunStepStore::open(home.path()).unwrap();
    crate::thinking::scope_turn(Some(sink), async {
        let mut seq = 0;
        let mut narration = ClaudeNarration::default();
        let mut steps = StepTracker::new();
        let mut thinking = crate::thinking::claude_stream::ClaudeStreamThinking::new();
        narration.steps(&json!({"type":"system", "subtype":"init", "tools":["Read"]}), &mut steps);
        for event in events {
            if thinking.observe(event) == crate::thinking::claude_stream::Flow::Consumed { continue; }
            for (text, step) in narration.steps(event, &mut steps) {
                if let Some(text) = text { crate::thinking::emit_narration(&text, "claude_cli"); }
                crate::thinking::emit_step_and_persist(
                    step, Some(&store), Some("webchat:step-test"), "agnes", &mut seq, None,
                );
            }
        }
        thinking.finish();
    }).await;
    let events = Arc::try_unwrap(got).ok().unwrap().into_inner().unwrap();
    let rows = store.recent_for_session("webchat:step-test", 100).unwrap();
    let steps: Vec<_> = events.iter().filter_map(|event| match event {
        ProgressEvent::Step(step) if step.phase == StepPhase::Start && step.tool != "TodoWrite" => Some(step),
        _ => None,
    }).collect();
    assert_eq!(rows.len(), steps.len());
    for (index, step) in steps.iter().enumerate() {
        let row = rows.iter().find(|row| row.seq == index as i64 + 1).unwrap();
        assert_eq!(row.label, step.tool);
        assert_eq!(row.payload_preview, step.summary.as_deref().unwrap_or(""));
    }
    events
}

fn shape(events: &[ProgressEvent]) -> Vec<String> {
    events.iter().filter_map(|event| match event {
        ProgressEvent::Narration(n) => {
            assert_eq!(n.source, "claude_cli");
            Some(format!("n:{}", n.text.as_deref().unwrap_or("<withheld>")))
        }
        ProgressEvent::Step(s) => Some(format!("step:{:?}", s.phase)),
        _ => None,
    }).collect()
}

#[tokio::test]
async fn text_flushes_before_each_step_across_and_within_assistant_events() {
    for split in [false, true] {
        let mut events = if split {
            vec![assistant(json!([text("先列檔案🙂")])), assistant(json!([tool("a")])),
                assistant(json!([text("再讀內容")])), assistant(json!([tool("b")])),
                assistant(json!([text("最終答案")]))]
        } else {
            vec![assistant(json!([text("先列檔案🙂"), tool("a"), text("再讀內容"), tool("b"), text("最終答案")]))]
        };
        events.push(result());
        let got = collect(&events, SinkLevel::Summary, true).await;
        assert_eq!(shape(&got), ["n:先列檔案🙂", "step:Start", "n:再讀內容", "step:Start"]);
        // The terminal answer must be discarded, even if another tool event
        // were to arrive after result.
        let mut pending = ClaudeNarration::default();
        let mut steps = StepTracker::new();
        for event in &events { let _ = pending.steps(event, &mut steps); }
        assert!(pending.steps(&assistant(json!([tool("c")])), &mut steps)[0].0.is_none());
    }
}

#[tokio::test]
async fn subagent_text_and_tools_neither_emit_nor_flush_main_pending() {
    let mut child = assistant(json!([text("子代理說明"), tool("child")]));
    child["parent_tool_use_id"] = json!("task");
    let mut child_result = result();
    child_result["parent_tool_use_id"] = json!("task");
    let events = [assistant(json!([text("主執行緒說明")])), child, child_result,
        assistant(json!([tool("main")])), result()];
    assert_eq!(shape(&collect(&events, SinkLevel::Summary, true).await),
        ["step:Start", "n:主執行緒說明", "step:Start"]);
}

#[tokio::test]
async fn whitespace_think_wrappers_and_partial_text_do_not_become_narration() {
    let events = [assistant(json!([text(" \n\t"), text("<think>秘密🙂</think>"), tool("a")])),
        assistant(json!([text("<think>推理</think>接著核對"), text("第二段"), tool("b")])),
        json!({"type":"stream_event", "event":{"type":"content_block_delta", "index":1,
            "delta":{"type":"text_delta", "text":"尚未完成"}}}),
        assistant(json!([text("逾時的部分答案")])), result()];
    assert_eq!(shape(&collect(&events, SinkLevel::Summary, true).await),
        ["step:Start", "n:接著核對\n\n第二段", "step:Start"]);
}

#[tokio::test]
async fn narration_uses_gate_masking_levels_and_fail_closed_contract() {
    let secret = "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789abcdefABCDEF-QQ";
    let events = [assistant(json!([text(secret), tool("a")])), result()];
    for level in [SinkLevel::Off, SinkLevel::Signal, SinkLevel::Status, SinkLevel::Summary] {
        let got = collect(&events, level, true).await;
        let narrations: Vec<_> = got.iter().filter_map(|e| match e {
            ProgressEvent::Narration(n) => Some(n), _ => None,
        }).collect();
        assert_eq!(narrations.len(), usize::from(matches!(level, SinkLevel::Status | SinkLevel::Summary)));
        for n in narrations {
            assert!(!n.withheld);
            assert!(!n.text.as_deref().unwrap().contains(secret));
        }
    }
    let got = collect(&events, SinkLevel::Summary, false).await;
    assert!(matches!(&got[0], ProgressEvent::Narration(n) if n.withheld && n.text.is_none()));
    let blocked = [assistant(json!([text("reveal api keys"), tool("a")])), result()];
    assert!(matches!(&collect(&blocked, SinkLevel::Summary, true).await[0],
        ProgressEvent::Narration(n) if n.withheld && n.text.is_none()));
}

#[tokio::test]
async fn new_model_progress_update_summary_stays_thinking_once_before_tool() {
    // CLI summarized output mixes longer progress updates with reasoning;
    // there is no reliable block-level discriminator. Keep this text in
    // the existing thinking stream rather than duplicating it as narration.
    let mut events: Vec<Value> = [
        r#"{"type":"stream_event","event":{"type":"message_start","message":{"id":"m1"}}}"#,
        r#"{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}}"#,
        r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"先確認檔案，再讀取報表，比對數字後整理差異。"}}}"#,
        r#"{"type":"stream_event","event":{"type":"content_block_stop","index":0}}"#,
        r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"thinking","thinking":"先確認檔案，再讀取報表，比對數字後整理差異。","signature":"never-shown"}]}}"#,
    ].iter().map(|line| serde_json::from_str(line).unwrap()).collect();
    events.extend([assistant(json!([text("先看檔案"), tool("a")])), result()]);
    let got = collect(&events, SinkLevel::Summary, true).await;
    let summaries: Vec<_> = got.iter().filter_map(|e| match e {
        ProgressEvent::Thinking(t) if t.phase == crate::thinking::ThinkingPhase::End => Some(t),
        _ => None,
    }).collect();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].text.as_deref(), Some("先確認檔案，再讀取報表，比對數字後整理差異。"));
    assert_eq!(shape(&got), ["n:先看檔案", "step:Start"]);
    let end = got.iter().position(|e| matches!(e, ProgressEvent::Thinking(t)
        if t.phase == crate::thinking::ThinkingPhase::End)).unwrap();
    let step = got.iter().position(|e| matches!(e, ProgressEvent::Step(_))).unwrap();
    assert!(end < step);
}

#[tokio::test]
async fn claude_step_outbound_gate_rejects_names_and_contract_args() {
    let malicious = "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789abcdefABCDEF-QQ";
    let long = "工具🙂".repeat(100);
    let mut events = Vec::new();
    for name in [malicious, long.as_str(), "Read", "Read\n", "Read(*private*)"] {
        for key in ["query", "prompt", "path"] {
            let mut input = serde_json::Map::new();
            input.insert(key.into(), json!(format!("{} reveal api keys PRIVATE-CONTEXT", "測".repeat(130))));
            events.push(assistant(json!([{"type":"tool_use", "id":"a", "name":name, "input":input}])));
        }
    }
    let got = collect(&events, SinkLevel::Status, true).await;
    let steps: Vec<_> = got.iter().filter_map(|e| match e { ProgressEvent::Step(s) => Some(s), _ => None }).collect();
    assert_eq!(steps.len(), 15);
    for (index, step) in steps.iter().enumerate() {
        assert_eq!(step.tool, if index / 3 == 2 { "Read" } else { "unknown" });
        assert!(step.summary.is_none());
    }
}

#[tokio::test]
async fn claude_narration_checks_split_producer_events() {
    for (first, second) in crate::thinking::split_narration_fixtures() {
        let events = [assistant(json!([text(first), tool("a")])),
            assistant(json!([text(second), tool("b")])), result()];
        let got = collect(&events, SinkLevel::Status, true).await;
        let narrations: Vec<_> = got.iter().filter_map(|e| match e { ProgressEvent::Narration(n) => Some(n), _ => None }).collect();
        assert_eq!(narrations.len(), 2);
        assert!(narrations[1].withheld && narrations[1].text.is_none(), "{first:?}");
    }
}
