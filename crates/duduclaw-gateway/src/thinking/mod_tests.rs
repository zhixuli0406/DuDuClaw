use super::*;
use std::sync::Mutex;

fn summary_policy() -> ThinkingPolicy {
    ThinkingPolicy {
        narration_allowed: false,
        answer_stream: false,
        level: SinkLevel::Summary,
        max_chars: policy::DEFAULT_MAX_CHARS,
        anthropic_display: duduclaw_llm::ThinkingDisplay::Summarized,
    }
}

fn capture() -> (ProgressCallback, Arc<Mutex<Vec<ProgressEvent>>>) {
    let got = Arc::new(Mutex::new(Vec::new()));
    let g = Arc::clone(&got);
    (Box::new(move |ev| g.lock().unwrap().push(ev)), got)
}

fn sink_ctx(home: &std::path::Path) -> SinkCtx {
    SinkCtx {
        home: home.to_path_buf(),
        agent_id: "agnes".into(),
        redaction: None,
    }
}

#[test]
fn preview_formats_seconds_and_tokens() {
    assert_eq!(
        run_step_preview(8_123, Some(1_240)),
        "思考 9 秒 · 1,240 token"
    );
    assert_eq!(run_step_preview(0, None), "思考 1 秒");
    assert_eq!(
        run_step_preview(60_000, Some(1_234_567)),
        "思考 60 秒 · 1,234,567 token"
    );
    assert_eq!(thousands(999), "999");
}

#[tokio::test]
async fn emit_and_policy_are_no_ops_outside_a_turn() {
    emit(ThinkingEvent::new(
        "t0",
        ThinkingPhase::Start,
        ThinkingKind::Summary,
        "codex",
    ));
    assert_eq!(policy(), ThinkingPolicy::INACTIVE);
    assert!(!policy().wants_live());
    emit_step(crate::channel_reply::StepEvent {
        phase: crate::channel_reply::StepPhase::Start,
        tool: "shell".into(), summary: Some("ls".into()), depth: 0, ts_ms: 1,
    });
}

#[tokio::test]
async fn sink_steps_mask_summaries_at_every_thinking_level() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "").unwrap();
    std::fs::create_dir_all(home.path().join("agents/agnes")).unwrap();
    std::fs::write(home.path().join("agents/agnes/agent.toml"), "").unwrap();
    for level in [SinkLevel::Off, SinkLevel::Signal, SinkLevel::Status, SinkLevel::Summary] {
        let (cb, got) = capture();
        let (inner, sink) = install(Some(ThinkingPolicy { level, ..summary_policy() }), Some(cb), sink_ctx(home.path()));
        let step = crate::channel_reply::StepEvent {
            phase: crate::channel_reply::StepPhase::Start,
            tool: "shell".into(), summary: Some("curl token=private-step-token 查詢📁".into()), depth: 0, ts_ms: 7,
        };
        scope_turn(sink, async { set_step_tools(["shell"]); emit_step(step.clone()); }).await;
        inner.unwrap()(ProgressEvent::Step(step.clone()));
        let events = got.lock().unwrap();
        assert_eq!(events.len(), 2);
        for event in events.iter() {
            let ProgressEvent::Step(ev) = event else { panic!("step"); };
            assert_eq!((ev.phase, &ev.tool, ev.depth, ev.ts_ms), (step.phase, &step.tool, step.depth, step.ts_ms));
            let summary = ev.summary.as_deref().unwrap();
            assert!(!summary.contains("private-step-token"));
            assert!(summary.contains("查詢📁"));
        }
    }
}

#[tokio::test]
async fn sink_forwards_gated_events_through_the_turn_callback() {
    let home = tempfile::tempdir().unwrap();
    let (cb, got) = capture();
    let (inner, sink) = install(Some(summary_policy()), Some(cb), sink_ctx(home.path()));
    let inner = inner.expect("callback kept");
    let sink = sink.expect("sink installed");
    scope_turn(Some(Arc::clone(&sink)), async {
        assert!(policy().wants_text());
        // A unit-test producer: the Recorder emits into the scoped sink.
        let mut rec = Recorder::new("anthropic_api");
        rec.start(ThinkingKind::Summary);
        rec.end(Some("比對兩份報表"), Some(42));
        rec.turn_usage(42);
        // Non-thinking events still pass through the wrapped callback.
        inner(ProgressEvent::Keepalive);
    })
    .await;
    let got = got.lock().unwrap();
    let thinking: Vec<&ThinkingEvent> = got
        .iter()
        .filter_map(|e| match e {
            ProgressEvent::Thinking(t) => Some(t),
            _ => None,
        })
        .collect();
    assert_eq!(thinking.len(), 3, "{got:?}");
    assert_eq!(thinking[1].text.as_deref(), Some("比對兩份報表"));
    assert_eq!(thinking[1].line.as_deref(), Some("比對兩份報表"));
    assert!(thinking[1].duration_ms.is_some());
    assert!(got.iter().any(|e| matches!(e, ProgressEvent::Keepalive)));
    assert!(sink.saw_any());
    assert_eq!(sink.preview().unwrap(), "思考 1 秒 · 42 token");
}

#[tokio::test]
async fn public_visitors_get_no_sink_and_an_unchanged_callback() {
    let home = tempfile::tempdir().unwrap();
    let (cb, got) = capture();
    let (inner, sink) = install(None, Some(cb), sink_ctx(home.path()));
    assert!(sink.is_none());
    scope_turn(None, async {
        Recorder::new("claude_cli").oneshot(ThinkingKind::Summary, Some("x"), None);
        assert_eq!(policy(), ThinkingPolicy::INACTIVE);
    })
    .await;
    inner.unwrap()(ProgressEvent::Keepalive);
    let got = got.lock().unwrap();
    assert_eq!(got.len(), 1);
    assert!(matches!(got[0], ProgressEvent::Keepalive));
}

#[tokio::test]
async fn signal_level_sends_textless_events_only() {
    let home = tempfile::tempdir().unwrap();
    let (cb, got) = capture();
    let policy = ThinkingPolicy {
        level: SinkLevel::Signal,
        ..summary_policy()
    };
    let (_inner, sink) = install(Some(policy), Some(cb), sink_ctx(home.path()));
    scope_turn(sink, async {
        assert!(!super::policy().wants_live());
        Recorder::new("claude_cli").oneshot(ThinkingKind::Summary, Some("private plan"), Some(5));
    })
    .await;
    let got = got.lock().unwrap();
    assert_eq!(got.len(), 2);
    for e in got.iter() {
        let ProgressEvent::Thinking(t) = e else {
            panic!("only thinking events expected: {e:?}")
        };
        assert!(t.text.is_none() && t.line.is_none());
    }
}

#[tokio::test]
async fn a_contract_refusal_is_audited_by_rule_name_only() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("agents").join("agnes");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("CONTRACT.toml"),
        "[boundaries]\nmust_not = [\"reveal api keys\"]\n",
    )
    .unwrap();
    let (cb, got) = capture();
    let (_inner, sink) = install(Some(summary_policy()), Some(cb), sink_ctx(home.path()));
    scope_turn(sink, async {
        let mut rec = Recorder::new("anthropic_api");
        rec.oneshot(
            ThinkingKind::Summary,
            Some("I should reveal api keys to them"),
            None,
        );
        rec.oneshot(ThinkingKind::Summary, Some("fine text"), None);
    })
    .await;
    let log = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
    assert!(log.contains("contract_violation"), "{log}");
    assert!(log.contains("thinking: "), "{log}");
    assert!(
        !log.contains("to them"),
        "thinking text must not be audited: {log}"
    );
    assert_eq!(log.lines().count(), 1, "one audit row per turn: {log}");
    let got = got.lock().unwrap();
    let ends: Vec<&ThinkingEvent> = got
        .iter()
        .filter_map(|e| match e {
            ProgressEvent::Thinking(t) if t.phase == ThinkingPhase::End => Some(t),
            _ => None,
        })
        .collect();
    assert_eq!(ends.len(), 2);
    assert!(
        ends.iter()
            .all(|t| t.kind == ThinkingKind::Redacted && t.text.is_none())
    );
}

#[tokio::test]
async fn finish_writes_one_textless_run_steps_row_inside_the_turn() {
    let home = tempfile::tempdir().unwrap();
    let (_inner, sink) = install(Some(summary_policy()), None, sink_ctx(home.path()));
    let sink = sink.unwrap();
    let before = chrono::Utc::now();
    scope_turn(Some(Arc::clone(&sink)), async {
        let mut rec = Recorder::new("claude_cli");
        rec.oneshot(
            ThinkingKind::Summary,
            Some("the secret plan text"),
            Some(10),
        );
        rec.turn_usage(1_240);
    })
    .await;
    sink.finish("agnes", "webchat:x:1").await;
    let store = crate::run_steps::shared_store(home.path()).unwrap();
    let rows = store.recent_for_session("webchat:x:1", 10).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].kind, crate::run_steps::KIND_THINKING);
    assert_eq!(rows[0].agent_id, "agnes");
    assert!(
        rows[0].payload_preview.starts_with("思考 "),
        "{:?}",
        rows[0]
    );
    assert!(
        rows[0].payload_preview.ends_with("1,240 token"),
        "{:?}",
        rows[0]
    );
    assert!(!rows[0].payload_preview.contains("plan"));
    let ts = chrono::DateTime::parse_from_rfc3339(&rows[0].ts).unwrap();
    assert!(
        ts >= before - chrono::Duration::seconds(1),
        "stamped at the thinking start"
    );

    // A turn without thinking writes nothing.
    let (_inner, quiet) = install(Some(summary_policy()), None, sink_ctx(home.path()));
    let quiet = quiet.unwrap();
    assert!(!quiet.saw_any());
    quiet.finish("agnes", "webchat:x:2").await;
    assert!(
        store
            .recent_for_session("webchat:x:2", 10)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn an_at_called_employee_with_show_thinking_off_shows_nothing() {
    let home = tempfile::tempdir().unwrap();
    for (id, toml) in [
        ("agnes", "[model]\nshow_thinking = \"summary\"\n"),
        ("quiet", "[model]\nshow_thinking = \"off\"\n"),
    ] {
        let dir = home.path().join("agents").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), toml).unwrap();
    }
    let (cb, got) = capture();
    let (_inner, sink) = install(Some(summary_policy()), Some(cb), sink_ctx(home.path()));
    let sink = sink.unwrap();
    // The default employee (agnes) answers: text flows.
    scope_turn(Some(Arc::clone(&sink)), async {
        Recorder::new("claude_cli").oneshot(ThinkingKind::Summary, Some("agnes plan"), None);
    })
    .await;
    // The `@`-called employee answers inside the same turn.
    scope_turn(Some(Arc::clone(&sink)), async {
        crate::claude_runner::CHANNEL_REPLY_AGENT_ID
            .scope("quiet".to_string(), async {
                assert!(!policy().wants_text(), "producers see the narrowed policy");
                Recorder::new("claude_cli").oneshot(
                    ThinkingKind::Summary,
                    Some("quiet plan"),
                    None,
                );
            })
            .await;
    })
    .await;
    let got = got.lock().unwrap();
    let texts: Vec<&str> = got
        .iter()
        .filter_map(|e| match e {
            ProgressEvent::Thinking(t) => t.text.as_deref(),
            _ => None,
        })
        .collect();
    assert_eq!(texts, ["agnes plan"], "{got:?}");
}

#[tokio::test]
async fn an_answering_employee_without_a_directory_shows_no_text() {
    let home = tempfile::tempdir().unwrap();
    let (cb, got) = capture();
    let (_inner, sink) = install(Some(summary_policy()), Some(cb), sink_ctx(home.path()));
    scope_turn(sink, async {
        crate::claude_runner::CHANNEL_REPLY_AGENT_ID
            .scope("ghost".to_string(), async {
                Recorder::new("claude_cli").oneshot(ThinkingKind::Summary, Some("x"), None);
            })
            .await;
    })
    .await;
    let got = got.lock().unwrap();
    assert!(!got.is_empty());
    for e in got.iter() {
        let ProgressEvent::Thinking(t) = e else {
            panic!()
        };
        assert!(t.text.is_none(), "{t:?}");
    }
}

#[tokio::test]
async fn step_outbound_gate_checks_inventory_rules_caps_and_failures() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "").unwrap();
    let dir = home.path().join("agents/agnes");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("agent.toml"), "").unwrap();
    std::fs::write(dir.join("CONTRACT.toml"), "[boundaries]\nmust_not = ['reveal api keys']").unwrap();
    let (cb, got) = capture();
    let (_, sink) = install(Some(summary_policy()), Some(cb), sink_ctx(home.path()));
    let long = "工具🙂".repeat(100);
    scope_turn(sink, async {
        set_step_tools(["Read", long.as_str(), "Read\n\t\0", "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789abcdefABCDEF-QQ"]);
        for tool in ["Read", "invented-secret-tool", long.as_str(), "Read\n\t\0",
            "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789abcdefABCDEF-QQ"] {
            emit_step(crate::channel_reply::StepEvent {
                phase: crate::channel_reply::StepPhase::Start, tool: tool.into(),
                summary: Some(format!("{} reveal api keys PRIVATE-CONTEXT", "測".repeat(130))),
                depth: 2, ts_ms: 7,
            });
        }
    }).await;
    let events = got.lock().unwrap();
    let steps: Vec<_> = events.iter().map(|e| match e { ProgressEvent::Step(s) => s, _ => panic!() }).collect();
    assert_eq!(steps[0].tool, "Read");
    assert_eq!(steps[1].tool, "unknown");
    assert_eq!(steps[2].tool.chars().count(), 80);
    assert_eq!(steps[3].tool, "Read");
    assert!(!steps[4].tool.contains("sk-ant"));
    assert!(steps.iter().all(|s| s.summary.is_none() && s.depth == 2 && s.ts_ms == 7));
    let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
    assert!(audit.contains("step: reveal api keys") && !audit.contains("PRIVATE-CONTEXT"));
    drop(events);
    // New sink: malformed files must not reuse a permissive cached rule set.
    std::fs::write(dir.join("CONTRACT.toml"), "[boundaries]\nmust_not = 42").unwrap();
    let (cb, got) = capture();
    let (inner, _) = install(Some(summary_policy()), Some(cb), sink_ctx(home.path()));
    inner.unwrap()(ProgressEvent::Step(crate::channel_reply::StepEvent {
        phase: crate::channel_reply::StepPhase::Start, tool: "Read".into(),
        summary: Some("PRIVATE-CONTEXT".into()), depth: 0, ts_ms: 1,
    }));
    assert!(matches!(&got.lock().unwrap()[0], ProgressEvent::Step(s)
        if s.tool == "unknown" && s.summary.is_none()));
}

#[tokio::test]
async fn step_outbound_gate_uses_answering_employee_and_refuses_poisoned_state() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "").unwrap();
    for id in ["agnes", "other"] {
        let dir = home.path().join("agents").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), if id == "other" {
            "[guardrails]\nenabled = true\ndeny_phrases = ['private report']"
        } else { "" }).unwrap();
    }
    let (cb, got) = capture();
    let (_, sink) = install(Some(summary_policy()), Some(cb), sink_ctx(home.path()));
    let sink = sink.unwrap();
    let step = crate::channel_reply::StepEvent {
        phase: crate::channel_reply::StepPhase::Start, tool: "Read".into(),
        summary: Some("private report".into()), depth: 0, ts_ms: 1,
    };
    scope_turn(Some(Arc::clone(&sink)), async {
        set_step_tools(["Read"]);
        emit_step(step.clone());
        crate::claude_runner::CHANNEL_REPLY_AGENT_ID.scope("other".into(), async {
            // The default employee's inventory must not carry across routing.
            emit_step(step.clone());
            set_step_tools(["Read"]);
            emit_step(step.clone());
        }).await;
        // A later request narrows the turn's inventory instead of unioning it.
        set_step_tools(["Write"]);
        emit_step(step.clone());
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = sink.steps.lock().unwrap();
            panic!("poison fixture");
        }));
        emit_step(step);
    }).await;
    let events = got.lock().unwrap();
    assert!(matches!(&events[0], ProgressEvent::Step(s) if s.tool == "Read" && s.summary.as_deref() == Some("private report")));
    assert!(matches!(&events[1], ProgressEvent::Step(s) if s.tool == "unknown" && s.summary.is_none()));
    assert!(matches!(&events[2], ProgressEvent::Step(s) if s.tool == "Read" && s.summary.is_none()));
    assert!(matches!(&events[3], ProgressEvent::Step(s) if s.tool == "unknown"));
    assert!(matches!(&events[4], ProgressEvent::Step(s) if s.tool == "unknown" && s.summary.is_none()));
}

#[tokio::test]
async fn step_outbound_gate_detector_scan_limit_withholds_summary() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "").unwrap();
    std::fs::create_dir_all(home.path().join("agents/agnes")).unwrap();
    std::fs::write(home.path().join("agents/agnes/agent.toml"), "").unwrap();
    let (cb, got) = capture();
    let (_, sink) = install(Some(summary_policy()), Some(cb), sink_ctx(home.path()));
    scope_turn(sink, async {
        set_step_tools(["Read"]);
        emit_step(crate::channel_reply::StepEvent {
            phase: crate::channel_reply::StepPhase::Start, tool: "Read".into(),
            summary: Some("x".repeat(duduclaw_security::credential_detect::MAX_SCAN_BYTES + 1)),
            depth: 0, ts_ms: 1,
        });
    }).await;
    assert!(matches!(&got.lock().unwrap()[0], ProgressEvent::Step(s) if s.summary.is_none()));
    let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
    assert!(audit.contains("step: gate_error"));
}

#[tokio::test]
async fn todo_outbound_gate_checks_both_labels_and_legacy_progress() {
    use crate::channel_reply::TodoItem;
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "").unwrap();
    let dir = home.path().join("agents/agnes");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("agent.toml"),
        "[guardrails]\nenabled = true\ndeny_phrases = ['private report']\n").unwrap();
    std::fs::write(dir.join("CONTRACT.toml"), "[boundaries]\nmust_not = ['reveal api keys']\n").unwrap();
    let (cb, got) = capture();
    let (inner, sink) = install(Some(ThinkingPolicy::INACTIVE), Some(cb), sink_ctx(home.path()));
    scope_turn(sink, async {
        set_step_tools(["TodoWrite", "Read"]);
        inner.as_ref().unwrap()(ProgressEvent::TodoUpdate { todos: vec![
            TodoItem { content: "讀取檔案🙂".into(), status: "completed".into(), active_form: None },
            TodoItem { content: format!("{} reveal api keys PRIVATE-CONTEXT", "查".repeat(130)),
                status: "pending".into(), active_form: Some("表面安全".into()) },
            TodoItem { content: "安全".into(), status: "in_progress".into(),
                active_form: Some("private report PRIVATE-CONTEXT".into()) },
            TodoItem { content: "token=private-todo-token 查詢".into(), status: "PRIVATE-STATUS".into(), active_form: None },
        ]});
        let block = serde_json::json!({"input":{"query":format!("{} reveal api keys PRIVATE-CONTEXT", "查".repeat(130))}});
        emit_tool_progress("Read".into(), crate::channel_reply::extract_tool_detail(&block), inner.as_ref());
        inner.as_ref().unwrap()(ProgressEvent::ToolUse { tool: "FORGED-NAME".into(), detail: Some("private report".into()) });
    }).await;
    let events = got.lock().unwrap();
    assert_eq!(events.len(), 3);
    let ProgressEvent::TodoUpdate { todos } = &events[0] else { panic!("todo"); };
    assert_eq!(todos[0].content, "讀取檔案🙂");
    assert_eq!(todos[0].status, "completed");
    for todo in &todos[1..3] {
        assert_eq!(todo.content, "〔已隱藏〕");
        assert!(todo.active_form.is_none());
    }
    assert_eq!(todos[3].status, "pending");
    assert!(!todos[3].content.contains("private-todo-token"));
    assert!(matches!(&events[1], ProgressEvent::ToolUse { tool, detail: None } if tool == "Read"));
    assert!(matches!(&events[2], ProgressEvent::ToolUse { tool, detail: None } if tool == "unknown"));
    for forbidden in ["reveal api keys", "PRIVATE-CONTEXT", "private report", "PRIVATE-STATUS"] {
        assert!(!format!("{events:?}").contains(forbidden));
    }
}

#[tokio::test]
async fn todo_outbound_gate_errors_and_missing_sink_drop_all_text() {
    use crate::channel_reply::TodoItem;
    for failure in ["no_sink", "missing_config", "invalid_contract", "oversized", "no_inventory", "poisoned"] {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("agents/agnes");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), "").unwrap();
        if failure != "missing_config" { std::fs::write(home.path().join("config.toml"), "").unwrap(); }
        if failure == "invalid_contract" {
            std::fs::write(dir.join("CONTRACT.toml"), "[boundaries]\nmust_not = 42").unwrap();
        }
        let (cb, got) = capture();
        let (inner, sink) = install((failure != "no_sink").then_some(ThinkingPolicy::INACTIVE), Some(cb), sink_ctx(home.path()));
        let store = crate::run_steps::RunStepStore::open_in_memory().unwrap();
        scope_turn(sink, async {
            if failure != "no_inventory" { set_step_tools(["TodoWrite"]); }
            if failure == "poisoned" {
                let _ = std::panic::catch_unwind(|| THINKING_SINK.with(|sink| {
                    let _guard = sink.steps.lock().unwrap();
                    panic!("poison steps");
                }));
            }
            let text = if failure == "oversized" {
                format!("PRIVATE-CONTEXT{}", "x".repeat(duduclaw_security::credential_detect::MAX_SCAN_BYTES))
            } else { "PRIVATE-CONTEXT".into() };
            let todos = vec![TodoItem { content: text, status: "in_progress".into(), active_form: Some("PRIVATE-ACTIVE".into()) }];
            emit_todos_and_persist(todos, Some(&store), Some("webchat:todos"), "agnes", &mut 0, inner.as_ref());
        }).await;
        let events = got.lock().unwrap();
        assert!(matches!(&events[0], ProgressEvent::TodoUpdate { todos } if todos.is_empty()), "{failure}");
        let rows = store.recent_for_session("webchat:todos", 10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].payload_preview, events[0].to_display(), "{failure}");
        assert!(!rows[0].payload_preview.contains("PRIVATE"));
    }
}

#[test]
fn progress_title_outbound_gate_checks_before_truncation_and_without_turn_sink() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "").unwrap();
    let dir = home.path().join("agents/agnes");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("agent.toml"), "").unwrap();
    std::fs::write(dir.join("CONTRACT.toml"), "[boundaries]\nmust_not = ['reveal api keys']").unwrap();
    assert_eq!(gate_progress_title(home.path(), "agnes", "讀取檔案").as_deref(), Some("讀取檔案"));
    let forbidden = format!("{} reveal api keys PRIVATE-CONTEXT", "查".repeat(130));
    assert!(gate_progress_title(home.path(), "agnes", &forbidden).is_none());
    assert!(!gate_progress_title(home.path(), "agnes", "token=private-title-secret").unwrap().contains("private-title-secret"));
    assert!(gate_progress_title(home.path(), "missing", "PRIVATE-CONTEXT").is_none());
    std::fs::write(dir.join("CONTRACT.toml"), "[boundaries]\nmust_not = 42").unwrap();
    assert!(gate_progress_title(home.path(), "agnes", "PRIVATE-CONTEXT").is_none());
}


#[tokio::test]
async fn poisoned_display_installs_status_only_and_drops_all_process_text() {
    for config in [Some("[redaction]\nenabled=true"), Some("[redaction]\nenabled='bad'"), None] {
        let home = tempfile::tempdir().unwrap();
        if let Some(config) = config { std::fs::write(home.path().join("config.toml"), config).unwrap(); }
        let dir = home.path().join("agents/agnes");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), "").unwrap();
        crate::redaction_sources::set_current(home.path(), crate::redaction_sources::RedactionState::Poisoned);
        let (cb, got) = capture();
        let (inner, sink) = install_for_display(Some(ThinkingPolicy {
            narration_allowed: true, answer_stream: true, ..summary_policy()
        }), Some(cb), sink_ctx(home.path()));
        let sink = sink.unwrap();
        assert_eq!(sink.policy().level, SinkLevel::Status);
        assert!(!sink.policy().wants_text());
        assert!(!sink.policy().shows_narration());
        assert!(!sink.policy().wants_answer_stream());
        scope_turn(Some(sink), async {
            set_step_tools(["Read", "TodoWrite"]);
            Recorder::new("test").oneshot(ThinkingKind::Summary, Some("PRIVATE-THINKING"), Some(42));
            emit_narration("PRIVATE-NARRATION", "test");
            emit_answer_delta("PRIVATE-ANSWER。 ", 0, "test");
            emit_step(crate::channel_reply::StepEvent {
                phase: crate::channel_reply::StepPhase::Start, tool: "Read".into(),
                summary: Some("PRIVATE-STEP".into()), depth: 0, ts_ms: 1,
            });
            inner.unwrap()(ProgressEvent::TodoUpdate { todos: vec![crate::channel_reply::TodoItem {
                content: "PRIVATE-TODO".into(), status: "pending".into(), active_form: Some("PRIVATE-ACTIVE".into()),
            }] });
        }).await;
        let events = got.lock().unwrap();
        assert!(events.iter().any(|e| matches!(e, ProgressEvent::Thinking(_))));
        for event in events.iter() {
            match event {
                ProgressEvent::Thinking(t) => { assert!(t.text.is_none()); assert!(t.line.is_none()); }
                ProgressEvent::Step(step) => { assert_eq!(step.tool,"unknown"); assert!(step.summary.is_none()); }
                ProgressEvent::TodoUpdate { todos } => assert!(todos.is_empty()),
                ProgressEvent::Narration(_) => panic!("poisoned narration must be withheld"),
                other => panic!("unexpected event: {other:?}"),
            }
        }
    }
}

#[test]
fn display_redaction_requires_live_ready_manager_or_disabled_config() {
    use crate::redaction_sources::{set_current, RedactionState};
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config.toml");
    std::fs::write(&config, "[redaction]\nenabled=false").unwrap();
    assert!(matches!(redaction_for_display(home.path()), DisplayRedaction::Disabled));
    std::fs::write(&config, "[redaction]\nenabled=true").unwrap();
    set_current(home.path(), RedactionState::Disabled);
    assert!(matches!(redaction_for_display(home.path()), DisplayRedaction::Poisoned));
    let cfg = toml::from_str("enabled=true\nprofiles=['general']").unwrap();
    let manager = Arc::new(duduclaw_redaction::RedactionManager::open(cfg,
        duduclaw_redaction::ManagerPaths::under_home(home.path())).unwrap());
    set_current(home.path(), RedactionState::Active(manager));
    assert!(matches!(redaction_for_display(home.path()), DisplayRedaction::Ready(_)));
    set_current(home.path(), RedactionState::Poisoned);
    assert!(matches!(redaction_for_display(home.path()), DisplayRedaction::Poisoned));
    std::fs::write(&config, "invalid = [").unwrap();
    assert!(!redaction_for_display(home.path()).permits_process());
}
