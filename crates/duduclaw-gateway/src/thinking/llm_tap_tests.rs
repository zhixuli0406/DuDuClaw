use super::*;
use crate::channel_reply::{ProgressCallback, ProgressEvent};
use crate::thinking::policy::{SinkLevel, ThinkingPolicy};
use crate::thinking::{SinkCtx, ThinkingEvent, install, scope_turn};
use duduclaw_llm::{NormalizedUsage, StopReason};
use std::sync::{Arc, Mutex};

fn resp(parts: Vec<ContentPart>) -> ChatResponse {
    ChatResponse {
        parts,
        stop: StopReason::EndTurn,
        usage: NormalizedUsage::default(),
        model_used: "m".into(),
        provider: "p".into(),
    }
}

/// Answers `complete()` with `parts` and `stream()` with `events`.
struct Scripted {
    parts: Vec<ContentPart>,
    events: Vec<StreamEvent>,
    calls: Mutex<Vec<&'static str>>,
}

#[async_trait]
impl ChatProvider for Scripted {
    fn id(&self) -> &str {
        "scripted"
    }
    async fn complete(&self, _req: &ChatRequest) -> Result<ChatResponse, LlmError> {
        self.calls.lock().unwrap().push("complete");
        Ok(resp(self.parts.clone()))
    }
    async fn stream(
        &self,
        _req: &ChatRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, LlmError>>, LlmError> {
        self.calls.lock().unwrap().push("stream");
        let evs: Vec<Result<StreamEvent, LlmError>> =
            self.events.clone().into_iter().map(Ok).collect();
        Ok(Box::pin(futures_util::stream::iter(evs)))
    }
}

fn scripted(parts: Vec<ContentPart>, events: Vec<StreamEvent>) -> Scripted {
    Scripted {
        parts,
        events,
        calls: Mutex::new(Vec::new()),
    }
}

fn answers(events: &[ProgressEvent]) -> String {
    events.iter().filter_map(|event| match event {
        ProgressEvent::AnswerDelta(delta) => Some(delta.text.as_str()), _ => None,
    }).collect()
}

#[tokio::test]
async fn text_delta_emits_answer() {
    for (source, kind) in [
        ("openai_compat", ThinkingKind::Raw), ("anthropic_api", ThinkingKind::Summary),
        ("openai_responses", ThinkingKind::Summary), ("gemini", ThinkingKind::Summary),
    ] {
        let home = super::super::answer_stream::tests::home();
        let (sink, got) = super::super::answer_stream::tests::rig(home.path());
        scope_turn(Some(Arc::new(sink)), async {
            let done = resp(vec![ContentPart::Text("逐字答案🐾".into())]);
            let tap = ReasoningTap::new(scripted(vec![], vec![
                StreamEvent::ReasoningDelta("PRIVATE-REASONING".into()),
                StreamEvent::TextDelta("逐字".into()),
                StreamEvent::TextDelta("答案🐾".into()), StreamEvent::Done(done.clone()),
            ]), source, kind, true);
            let out = tap.complete(&ChatRequest::new("m")).await.unwrap();
            assert_eq!(out.parts, done.parts);
            assert_eq!(*tap.inner.calls.lock().unwrap(), ["stream"], "thinking is off; answers still stream");
        }).await;
        assert_eq!(answers(&got.lock().unwrap()), "逐字答案🐾", "{source}");
    }
}

#[tokio::test]
async fn raw_think_split_answer_only() {
    for (pieces, expected) in [
        (vec!["  <th", "ink>PRIVATE", "-REASONING</th", "ink>答案", "🐾"], "答案🐾"),
        (vec!["<think>PRIVATE", "-REASONING</thi"], ""),
        (vec!["<thi"], ""),
    ] {
        let home = super::super::answer_stream::tests::home();
        let (sink, got) = super::super::answer_stream::tests::rig(home.path());
        scope_turn(Some(Arc::new(sink)), async {
            let done = resp(vec![ContentPart::Text(pieces.concat())]);
            let mut events: Vec<_> = pieces.iter().map(|piece| StreamEvent::TextDelta((*piece).into())).collect();
            events.push(StreamEvent::Done(done.clone()));
            let tap = ReasoningTap::new(scripted(vec![], events), "openai_compat", ThinkingKind::Raw, true);
            assert_eq!(tap.complete(&ChatRequest::new("m")).await.unwrap().parts, done.parts);
        }).await;
        assert_eq!(answers(&got.lock().unwrap()), expected);
    }
}

#[tokio::test]
async fn tool_round_text_becomes_prior_block() {
    struct Rounds(Mutex<std::collections::VecDeque<Vec<StreamEvent>>>);
    #[async_trait]
    impl ChatProvider for Rounds {
        fn id(&self) -> &str { "rounds" }
        async fn complete(&self, _: &ChatRequest) -> Result<ChatResponse, LlmError> { panic!("expected streaming") }
        async fn stream(&self, _: &ChatRequest) -> Result<BoxStream<'static, Result<StreamEvent, LlmError>>, LlmError> {
            Ok(Box::pin(futures_util::stream::iter(self.0.lock().unwrap().pop_front().unwrap().into_iter().map(Ok))))
        }
    }
    let home = super::super::answer_stream::tests::home();
    let (sink, got) = super::super::answer_stream::tests::rig(home.path());
    scope_turn(Some(Arc::new(sink)), async {
        let mut tool = resp(vec![ContentPart::Text("先查詢".into()), ContentPart::ToolCall {
            id: "t".into(), name: "lookup".into(), args: serde_json::json!({}),
        }]);
        tool.stop = StopReason::ToolUse;
        let done = resp(vec![ContentPart::Text("查詢結果".into())]);
        let tap = ReasoningTap::new(Rounds(Mutex::new(std::collections::VecDeque::from([
            vec![StreamEvent::TextDelta("先查詢".into()),
                StreamEvent::ToolCallStart { index: 0, id: "t".into(), name: "lookup".into() },
                StreamEvent::Done(tool.clone())],
            vec![StreamEvent::TextDelta("查詢結果".into()), StreamEvent::Done(done.clone())],
        ]))), "anthropic_api", ThinkingKind::Summary, true);
        let req = ChatRequest::new("m");
        assert_eq!(tap.complete(&req).await.unwrap().parts, tool.parts);
        assert_eq!(answers(&got.lock().unwrap()), "先查詢");
        assert_eq!(tap.complete(&req).await.unwrap().parts, done.parts);
    }).await;
    let events = got.lock().unwrap();
    let blocks: Vec<_> = events.iter().filter_map(|event| match event {
        ProgressEvent::AnswerDelta(delta) => Some((delta.block, delta.text.as_str())), _ => None,
    }).collect();
    assert_eq!(blocks, [(0, "先查詢"), (1, "查詢結果")]);
}

#[tokio::test]
async fn stream_unsupported_falls_back() {
    let home = super::super::answer_stream::tests::home();
    let (sink, got) = super::super::answer_stream::tests::rig(home.path());
    scope_turn(Some(Arc::new(sink)), async {
        let tap = ReasoningTap::new(NoStream(scripted(vec![ContentPart::Text("最後答案".into())], vec![])),
            "openai_compat", ThinkingKind::Raw, true);
        assert_eq!(tap.complete(&ChatRequest::new("m")).await.unwrap().text(), "最後答案");
        assert_eq!(*tap.inner.0.calls.lock().unwrap(), ["stream-refused", "complete"]);
    }).await;
    assert!(answers(&got.lock().unwrap()).is_empty());
}

#[tokio::test]
async fn answer_epoch_change_stops_old_tap_and_preserves_new_pending() {
    let home = super::super::answer_stream::tests::home();
    let (sink, got) = super::super::answer_stream::tests::rig(home.path());
    scope_turn(Some(Arc::new(sink)), async {
        let tap = ReasoningTap::new(scripted(vec![], vec![]), "openai_compat", ThinkingKind::Raw, true);
        let events = futures_util::stream::iter([
            StreamEvent::TextDelta("未送前綴".into()),
            StreamEvent::TextDelta("舊答案。 ".into()),
            StreamEvent::Done(resp(vec![ContentPart::Text("未送前綴舊答案。 ".into())])),
        ]).enumerate().map(|(index, event)| {
            if index == 1 {
                crate::thinking::attempt_started("fixture");
                crate::thinking::emit_answer_delta("新答案", 0, "fixture");
            }
            Ok(event)
        });
        tap.drain(&ChatRequest::new("m"), Box::pin(events), 0).await.unwrap();
        assert!(answers(&got.lock().unwrap()).is_empty(), "old Done must not flush new pending text");
        crate::thinking::flush_answer_block();
    }).await;
    let events = got.lock().unwrap();
    assert_eq!(answers(&events), "新答案");
    assert!(events.iter().all(|event| matches!(event, ProgressEvent::AnswerDelta(d) if d.epoch == 1)));
}

#[tokio::test]
async fn answer_deltas_use_cross_chunk_contract_and_marker_gate() {
    for (pieces, expected) in [
        (vec!["private ", "report"], ""),
        (vec!["<thi", "nking>PRIVATE</thinking>", "答案"], "答案"),
    ] {
        let home = super::super::answer_stream::tests::home();
        let (sink, got) = super::super::answer_stream::tests::rig(home.path());
        scope_turn(Some(Arc::new(sink)), async {
            let mut events: Vec<_> = pieces.iter().map(|piece| StreamEvent::TextDelta((*piece).into())).collect();
            events.push(StreamEvent::Done(resp(vec![ContentPart::Text(pieces.concat())])));
            let tap = ReasoningTap::new(scripted(vec![], events), "anthropic_api", ThinkingKind::Summary, true);
            tap.complete(&ChatRequest::new("m")).await.unwrap();
        }).await;
        let events = got.lock().unwrap();
        assert_eq!(answers(&events), expected);
        if expected.is_empty() {
            assert!(events.iter().any(|event| matches!(event, ProgressEvent::AnswerReset { reason: "withheld" })));
        }
    }
}

fn collecting() -> (Recorder, Arc<Mutex<Vec<ThinkingEvent>>>) {
    let got = Arc::new(Mutex::new(Vec::new()));
    let g = Arc::clone(&got);
    (
        Recorder::with_emitter("openai_compat", Arc::new(move |ev| g.lock().unwrap().push(ev))),
        got,
    )
}

fn shape(got: &[ThinkingEvent]) -> Vec<(String, &'static str, &'static str)> {
    got.iter()
        .map(|e| (e.block_id.clone(), e.phase.as_str(), e.kind.as_str()))
        .collect()
}

#[tokio::test]
async fn oneshot_reports_parts_and_returns_them_untouched() {
    let parts = vec![
        ContentPart::Reasoning {
            text: "先算 2+2".into(),
            signature: Some("SIG".into()),
        },
        ContentPart::RedactedReasoning {
            data: "CIPHER".into(),
        },
        ContentPart::Reasoning {
            text: String::new(),
            signature: None,
        },
        ContentPart::Text("4".into()),
    ];
    let (rec, got) = collecting();
    let tap = ReasoningTap::with_recorder(
        scripted(parts.clone(), vec![]),
        rec,
        ThinkingKind::Summary,
        true,
    );
    // No sink in scope ⇒ never the streaming path, even for a live tap.
    let out = tap.complete(&ChatRequest::new("m")).await.unwrap();
    assert_eq!(out.parts, parts, "the loop gets exactly what the provider returned");
    assert_eq!(*tap.inner.calls.lock().unwrap(), ["complete"]);
    let got = got.lock().unwrap();
    assert_eq!(
        shape(&got),
        [
            ("t0".into(), "start", "summary"),
            ("t0".into(), "end", "summary"),
            ("t1".into(), "start", "redacted"),
            ("t1".into(), "end", "redacted"),
            ("t2".into(), "start", "omitted"),
            ("t2".into(), "end", "omitted"),
        ]
    );
    assert_eq!(got[1].text.as_deref(), Some("先算 2+2"));
    assert!(got.iter().all(|e| e.text.as_deref() != Some("SIG")));
}

#[tokio::test]
async fn raw_tap_reports_a_leading_inline_think_block() {
    let (rec, got) = collecting();
    let tap = ReasoningTap::with_recorder(
        scripted(vec![ContentPart::Text("<think>想一下</think>答案".into())], vec![]),
        rec,
        ThinkingKind::Raw,
        false,
    );
    let out = tap.complete(&ChatRequest::new("m")).await.unwrap();
    assert_eq!(out.text(), "<think>想一下</think>答案", "answer text unchanged here");
    let got = got.lock().unwrap();
    assert_eq!(shape(&got), [("t0".into(), "start", "raw"), ("t0".into(), "end", "raw")]);
    assert_eq!(got[1].text.as_deref(), Some("想一下"));
}

fn capture() -> (ProgressCallback, Arc<Mutex<Vec<ProgressEvent>>>) {
    let got = Arc::new(Mutex::new(Vec::new()));
    let g = Arc::clone(&got);
    (Box::new(move |ev| g.lock().unwrap().push(ev)), got)
}

fn sink_at(
    level: SinkLevel,
    home: &std::path::Path,
) -> (Arc<crate::thinking::ThinkingSink>, Arc<Mutex<Vec<ProgressEvent>>>) {
    let (cb, got) = capture();
    let policy = ThinkingPolicy {
        narration_allowed: true,
        level,
        max_chars: crate::thinking::policy::DEFAULT_MAX_CHARS,
        ..ThinkingPolicy::INACTIVE
    };
    let ctx = SinkCtx {
        home: home.to_path_buf(),
        agent_id: "agnes".into(),
        redaction: None,
    };
    let (_inner, sink) = install(Some(policy), Some(cb), ctx);
    (sink.unwrap(), got)
}

#[tokio::test]
async fn live_tap_streams_reasoning_and_returns_the_done_response() {
    let done = resp(vec![
        ContentPart::Reasoning {
            text: "第一步第二步".into(),
            signature: None,
        },
        ContentPart::Text("好".into()),
    ]);
    let events = vec![
        StreamEvent::ReasoningDelta("第一步".into()),
        StreamEvent::ReasoningDelta("第二步".into()),
        StreamEvent::TextDelta("好".into()),
        StreamEvent::Done(done.clone()),
    ];
    let home = tempfile::tempdir().unwrap();
    let (sink, got) = sink_at(SinkLevel::Summary, home.path());
    let tap = ReasoningTap::new(scripted(vec![], events), "anthropic_api", ThinkingKind::Summary, true);
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let out = crate::cost_telemetry::USAGE_ESTIMATED
        .scope(
            flag.clone(),
            scope_turn(Some(sink), tap.complete(&ChatRequest::new("m"))),
        )
        .await
        .unwrap();
    assert_eq!(out.parts, done.parts, "the loop gets the Done parts untouched");
    // The scripted stream carried no usage: an estimate, flagged as such.
    assert!(out.usage.output_tokens > 0);
    assert!(flag.load(std::sync::atomic::Ordering::Relaxed));
    assert_eq!(*tap.inner.calls.lock().unwrap(), ["stream"]);
    let got = got.lock().unwrap();
    let thinking: Vec<&ThinkingEvent> = got
        .iter()
        .filter_map(|e| match e {
            ProgressEvent::Thinking(t) => Some(t),
            _ => None,
        })
        .collect();
    assert_eq!(thinking.first().map(|e| e.phase.as_str()), Some("start"));
    let last = thinking.last().unwrap();
    assert_eq!(last.phase.as_str(), "end");
    assert_eq!(last.text.as_deref(), Some("第一步第二步"), "reported once, live");
    assert_eq!(
        thinking.iter().filter(|e| e.phase.as_str() == "start").count(),
        1
    );
}

#[tokio::test]
async fn a_signal_sink_never_switches_to_streaming() {
    let home = tempfile::tempdir().unwrap();
    let (sink, _got) = sink_at(SinkLevel::Signal, home.path());
    let tap = ReasoningTap::new(
        scripted(vec![ContentPart::Text("x".into())], vec![]),
        "openai_compat",
        ThinkingKind::Raw,
        true,
    );
    scope_turn(Some(sink), tap.complete(&ChatRequest::new("m")))
        .await
        .unwrap();
    assert_eq!(*tap.inner.calls.lock().unwrap(), ["complete"]);
}

/// Refuses `stream()`; `complete()` works.
struct NoStream(Scripted);

#[async_trait]
impl ChatProvider for NoStream {
    fn id(&self) -> &str {
        "no-stream"
    }
    async fn complete(&self, req: &ChatRequest) -> Result<ChatResponse, LlmError> {
        self.0.complete(req).await
    }
    async fn stream(
        &self,
        _req: &ChatRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, LlmError>>, LlmError> {
        self.0.calls.lock().unwrap().push("stream-refused");
        Err(LlmError::InvalidRequest("stream_options not supported".into()))
    }
}

#[tokio::test]
async fn a_backend_that_refuses_streaming_still_answers() {
    let home = tempfile::tempdir().unwrap();
    let (sink, _got) = sink_at(SinkLevel::Summary, home.path());
    let tap = ReasoningTap::new(
        NoStream(scripted(vec![ContentPart::Text("答".into())], vec![])),
        "openai_compat",
        ThinkingKind::Raw,
        true,
    );
    let out = scope_turn(Some(sink), tap.complete(&ChatRequest::new("m")))
        .await
        .unwrap();
    assert_eq!(out.text(), "答");
    assert_eq!(*tap.inner.0.calls.lock().unwrap(), ["stream-refused", "complete"]);
}

#[tokio::test]
async fn a_stream_without_done_is_an_error() {
    let home = tempfile::tempdir().unwrap();
    let (sink, _got) = sink_at(SinkLevel::Summary, home.path());
    let tap = ReasoningTap::new(
        scripted(vec![], vec![StreamEvent::ReasoningDelta("x".into())]),
        "openai_compat",
        ThinkingKind::Raw,
        true,
    );
    let err = scope_turn(Some(sink), tap.complete(&ChatRequest::new("m")))
        .await
        .unwrap_err();
    assert!(matches!(err, LlmError::Parse(_)), "{err:?}");
}

// ── L2: a mock OpenAI-compatible SSE server (127.0.0.1, no real provider) ──

mod l2 {
    use super::*;
    use axum::Router;
    use axum::body::Bytes;
    use axum::extract::State;
    use axum::response::IntoResponse;

    #[derive(Clone, Default)]
    struct Seen(Arc<Mutex<Vec<serde_json::Value>>>);

    async fn chat(State(seen): State<Seen>, body: Bytes) -> impl IntoResponse {
        let req: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
        let streaming = req.get("stream").and_then(|v| v.as_bool()) == Some(true);
        seen.0.lock().unwrap().push(req);
        if !streaming {
            let json = serde_json::json!({
                "model": "qwen3",
                "choices": [{"message": {"role": "assistant",
                    "content": "<think>內嵌思考</think>答案", "reasoning_content": "先想 sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789 再答"},
                    "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 3, "completion_tokens": 4}
            });
            return ([("content-type", "application/json")], json.to_string()).into_response();
        }
        let chunks = [
            r#"{"model":"qwen3","choices":[{"delta":{"reasoning_content":"先比對，"}}]}"#,
            r#"{"choices":[{"delta":{"reasoning":"金鑰 sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789 不能外流。\n"}}]}"#,
            r#"{"choices":[{"delta":{"content":"<think>內嵌"}}]}"#,
            r#"{"choices":[{"delta":{"content":"推理</think>"}}]}"#,
            r#"{"choices":[{"delta":{"content":"兩份一致。"},"finish_reason":"stop"}]}"#,
            r#"{"choices":[],"usage":{"prompt_tokens":5,"completion_tokens":7}}"#,
        ];
        let mut sse = String::new();
        for c in chunks {
            sse.push_str(&format!("data: {c}\n\n"));
        }
        sse.push_str("data: [DONE]\n\n");
        ([("content-type", "text/event-stream")], sse).into_response()
    }

    async fn serve() -> (String, Seen) {
        let seen = Seen::default();
        let router = Router::new()
            .route("/v1/chat/completions", axum::routing::post(chat))
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        (base, seen)
    }

    fn provider(base: &str) -> duduclaw_llm::providers::OpenAiCompatProvider {
        let auth = duduclaw_llm::ApiAuth::new("test-key".to_string()).with_base_url(base.to_string());
        duduclaw_llm::providers::OpenAiCompatProvider::new("vllm".to_string(), auth, base.to_string())
    }

    #[tokio::test]
    async fn sse_reasoning_reaches_a_summary_viewer_masked_and_the_reply_has_no_think_tags() {
        let (base, seen) = serve().await;
        let home = tempfile::tempdir().unwrap();
        // Redaction must be on for raw reasoning to be shown at all.
        let (cb, got) = capture();
        let policy = ThinkingPolicy {
            level: SinkLevel::Summary,
            max_chars: crate::thinking::policy::DEFAULT_MAX_CHARS,
            ..ThinkingPolicy::INACTIVE
        };
        let cfg: duduclaw_redaction::RedactionConfig =
            toml::from_str("enabled = true\nprofiles = [\"general\"]\n").unwrap();
        let manager = Arc::new(
            duduclaw_redaction::RedactionManager::open(
                cfg,
                duduclaw_redaction::ManagerPaths::under_home(home.path()),
            )
            .unwrap(),
        );
        let ctx = SinkCtx {
            home: home.path().to_path_buf(),
            agent_id: "agnes".into(),
            redaction: Some(manager),
        };
        let (_inner, sink) = install(Some(policy), Some(cb), ctx);
        let tap = ReasoningTap::new(provider(&base), "openai_compat", ThinkingKind::Raw, true);
        let permit = crate::model_tier::require(home.path(), Some("agnes"), "qwen3",
            crate::model_tier::TierSite::Primary).unwrap();
        let out = permit.scope(scope_turn(sink, tap.complete(&ChatRequest::new("qwen3"))))
            .await
            .unwrap();
        let reply = duduclaw_core::think_tags::strip_leading_think_block(&out.text());
        assert_eq!(reply, "兩份一致。");
        assert!(!reply.contains("<think>"));
        assert_eq!(seen.0.lock().unwrap()[0]["stream"], true);
        let got = got.lock().unwrap();
        let texts: Vec<String> = got
            .iter()
            .filter_map(|e| match e {
                ProgressEvent::Thinking(t) => t.text.clone(),
                _ => None,
            })
            .collect();
        let last = texts.last().expect("thinking text shown");
        assert!(last.contains("先比對"), "{texts:?}");
        assert!(last.contains("內嵌推理"), "{texts:?}");
        assert!(
            texts.iter().all(|t| !t.contains("sk-ant-api03-abcdef")),
            "secrets masked: {texts:?}"
        );
    }

    #[tokio::test]
    async fn without_a_sink_the_request_is_the_plain_non_streaming_one() {
        let (base, seen) = serve().await;
        let tap = ReasoningTap::new(provider(&base), "openai_compat", ThinkingKind::Raw, true);
        let plain = provider(&base);
        let mut req = ChatRequest::new("qwen3");
        req.messages.push(duduclaw_llm::ChatMessage::user("hi".to_string()));
        let home = tempfile::tempdir().unwrap();
        let permit = crate::model_tier::require(home.path(), Some("agnes"), &req.model,
            crate::model_tier::TierSite::Primary).unwrap();
        let a = permit.clone().scope(tap.complete(&req)).await.unwrap();
        let b = permit.scope(plain.complete(&req)).await.unwrap();
        assert_eq!(a, b);
        let seen = seen.0.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0], seen[1], "byte-identical request bodies");
        assert_ne!(seen[0].get("stream"), Some(&serde_json::json!(true)));
    }
}

fn process_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents/agnes")).unwrap();
    std::fs::write(home.path().join("config.toml"), "[thinking]\ndisplay = 'summary'\n").unwrap();
    std::fs::write(home.path().join("agents/agnes/agent.toml"), "[model]\nshow_thinking = 'summary'\n").unwrap();
    home
}

fn tool_response() -> ChatResponse {
    let mut response = resp(vec![
        ContentPart::Reasoning { text: "私有推理".into(), signature: Some("signed-reasoning".into()) },
        ContentPart::Text("先查資料，再讀檔。".into()),
        ContentPart::ToolCall { id: "call-1".into(), name: "search".into(), args: serde_json::json!({"query": "token=private-step-token 查詢📁"}) },
        ContentPart::ToolCall { id: "call-2".into(), name: "read".into(), args: serde_json::json!({"path": "資料📁.txt"}) },
    ]);
    response.stop = StopReason::ToolUse;
    response.usage.input_tokens = 3;
    response.usage.output_tokens = 4;
    response
}

fn process_events(events: &[ProgressEvent]) -> Vec<String> {
    events.iter().filter_map(|event| match event {
        ProgressEvent::Narration(event) => Some(format!("narration:{}", event.text.as_deref().unwrap_or("withheld"))),
        ProgressEvent::Step(event) => Some(format!("{}:{}", event.phase.as_str(), event.tool)),
        _ => None,
    }).collect()
}

#[tokio::test]
async fn tool_loop_process_complete_stream_and_drop() {
    // Exercise plain complete, complete draining a live stream, and stream directly.
    for mode in 0..3 {
        let home = process_home();
        let (sink, got) = sink_at(SinkLevel::Summary, home.path());
        let tool = tool_response();
        scope_turn(Some(sink), async {
            let tap = ReasoningTap::new(FullResponse(tool.clone()), "openai_compat", ThinkingKind::Summary, mode == 1);
            let request = process_request();
            let out = if mode == 2 {
                let mut stream = tap.stream(&request).await.unwrap();
                assert!(matches!(stream.next().await.unwrap().unwrap(), StreamEvent::TextDelta(text) if text == "預覽文字"));
                assert!(process_events(&got.lock().unwrap()).is_empty(), "wait for ToolUse before narrating");
                match stream.next().await.unwrap().unwrap() {
                    StreamEvent::Done(response) => response,
                    other => panic!("unexpected event: {other:?}"),
                }
            } else {
                tap.complete(&request).await.unwrap()
            };
            assert_eq!(out, tool);
            assert_eq!(process_events(&got.lock().unwrap()), ["narration:先查資料，再讀檔。", "start:search", "start:read"]);
            for event in got.lock().unwrap().iter() {
                if let ProgressEvent::Step(event) = event {
                    assert_eq!(event.depth, 0);
                    let summary = event.summary.as_deref().unwrap();
                    assert!(!summary.contains("private-step-token"));
                    assert!(summary.contains(if event.tool == "search" { "查詢📁" } else { "資料📁.txt" }));
                }
            }
            // Next round closes both tools before the provider responds.
            tap.complete(&request).await.unwrap();
            assert_eq!(&process_events(&got.lock().unwrap())[3..5], ["end:search", "end:read"]);
            drop(tap);
            assert_eq!(&process_events(&got.lock().unwrap())[8..], ["end:search", "end:read"]);
        }).await;
    }
}

struct FullResponse(ChatResponse);

#[async_trait]
impl ChatProvider for FullResponse {
    fn id(&self) -> &str { "fixture" }
    async fn complete(&self, _req: &ChatRequest) -> Result<ChatResponse, LlmError> { Ok(self.0.clone()) }
    async fn stream(&self, _req: &ChatRequest) -> Result<BoxStream<'static, Result<StreamEvent, LlmError>>, LlmError> {
        Ok(Box::pin(futures_util::stream::iter(vec![Ok(StreamEvent::TextDelta("預覽文字".into())), Ok(StreamEvent::Done(self.0.clone()))])))
    }
}

#[tokio::test]
async fn final_answers_and_no_sink_never_produce_process_events() {
    let home = process_home();
    for mode in 0..3 {
        let (sink, got) = sink_at(SinkLevel::Summary, home.path());
        scope_turn(Some(sink), async {
            let answer = resp(vec![ContentPart::Text("最終答案".into())]);
            let tap = ReasoningTap::new(FullResponse(answer.clone()), "anthropic_api", ThinkingKind::Summary, mode == 1);
            let request = ChatRequest::new("m");
            if mode == 2 {
                let mut stream = tap.stream(&request).await.unwrap();
                assert!(matches!(stream.next().await.unwrap().unwrap(), StreamEvent::TextDelta(_)));
                assert!(matches!(stream.next().await.unwrap().unwrap(), StreamEvent::Done(response) if response == answer));
            } else {
                let response = tap.complete(&request).await.unwrap();
                assert_eq!(response.parts, answer.parts);
            }
            drop(tap);
        }).await;
        assert!(process_events(&got.lock().unwrap()).is_empty());
    }
    // Public widget visitors have no sink: process production is a no-op.
    let (cb, got) = capture();
    let (_, sink) = install(None, Some(cb), SinkCtx { home: home.path().into(), agent_id: "agnes".into(), redaction: None });
    scope_turn(sink, async {
        let tap = ReasoningTap::new(FullResponse(tool_response()), "openai_compat", ThinkingKind::Raw, false);
        tap.complete(&ChatRequest::new("m")).await.unwrap();
        drop(tap);
    }).await;
    assert!(got.lock().unwrap().is_empty());
}

fn process_request() -> ChatRequest {
    let mut request = ChatRequest::new("m");
    request.tools = ["search", "read"].into_iter().map(|name| duduclaw_llm::ToolDef {
        name: name.into(), description: String::new(), input_schema: serde_json::json!({"type":"object"}),
    }).collect();
    request
}

#[tokio::test]
async fn tool_loop_step_summary_producer_cap_withholds_oversized_args() {
    let home = process_home();
    let (sink, got) = sink_at(SinkLevel::Summary, home.path());
    scope_turn(Some(sink), async {
        let process = LoopProcess::default();
        let mut response = resp(vec![ContentPart::ToolCall {
            id: "call".into(), name: "search".into(),
            args: serde_json::json!({"query": "x".repeat(crate::channel_reply::STEP_SUMMARY_MAX_BYTES + 1)}),
        }]);
        response.stop = StopReason::ToolUse;
        process.report(&response, &process_request());
        assert!(process.pending.lock().unwrap()[0].summary.is_none(),
            "retained producer state must be bounded before the sink gate");
        process.end_steps();
    }).await;
    let events = got.lock().unwrap();
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|event| matches!(event, ProgressEvent::Step(step)
        if step.tool == "search" && step.summary.is_none())));
}

#[tokio::test]
async fn tool_loop_step_outbound_gate_checks_names_and_full_args_in_all_modes() {
    for mode in 0..3 {
        let home = process_home();
        std::fs::write(home.path().join("agents/agnes/CONTRACT.toml"),
            "[boundaries]\nmust_not = ['reveal api keys']").unwrap();
        let (sink, got) = sink_at(SinkLevel::Summary, home.path());
        scope_turn(Some(sink), async {
            let mut parts = Vec::new();
            for name in ["search".to_string(), "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789abcdefABCDEF-QQ".into(), "工具🙂".repeat(100)] {
                for key in ["query", "prompt", "path"] {
                    let mut args = serde_json::Map::new();
                    args.insert(key.into(), serde_json::json!(format!("{} reveal api keys PRIVATE-CONTEXT", "測".repeat(130))));
                    parts.push(ContentPart::ToolCall { id: format!("call-{}", parts.len()), name: name.clone(), args: args.into() });
                }
            }
            let mut response = resp(parts);
            response.stop = StopReason::ToolUse;
            // Keep usage estimation out of this display-only contract test.
            response.usage.input_tokens = 3;
            response.usage.output_tokens = 4;
            let tap = ReasoningTap::new(FullResponse(response.clone()), "openai_compat", ThinkingKind::Summary, mode == 1);
            let request = process_request();
            let out = if mode == 2 {
                let mut stream = tap.stream(&request).await.unwrap();
                stream.next().await.unwrap().unwrap();
                match stream.next().await.unwrap().unwrap() { StreamEvent::Done(r) => r, _ => panic!() }
            } else { tap.complete(&request).await.unwrap() };
            assert_eq!(out, response, "display gating must not change provider results");
            drop(tap);
        }).await;
        let events = got.lock().unwrap();
        let steps: Vec<_> = events.iter().filter_map(|e| match e { ProgressEvent::Step(s) => Some(s), _ => None }).collect();
        assert_eq!(steps.len(), 18);
        for (index, step) in steps.iter().enumerate() {
            assert_eq!(step.tool, if index % 9 < 3 { "search" } else { "unknown" });
            assert!(step.summary.is_none());
        }
    }
}

#[tokio::test]
async fn tool_loop_narration_checks_multiple_text_parts_and_across_responses() {
    for mode in 0..3 {
        for split_response in [false, true] {
            for (first, second) in super::super::split_narration_fixtures() {
                let home = process_home();
                std::fs::write(home.path().join("agents/agnes/CONTRACT.toml"),
                    "[boundaries]\nmust_not = ['reveal api keys']").unwrap();
                let (sink, got) = sink_at(SinkLevel::Summary, home.path());
                scope_turn(Some(sink), async {
                    let groups = if split_response { vec![vec![first], vec![second]] } else { vec![vec![first, second]] };
                    for group in groups {
                        let mut parts: Vec<_> = group.into_iter().map(|text| ContentPart::Text(text.into())).collect();
                        parts.push(ContentPart::ToolCall { id: "call".into(), name: "search".into(), args: serde_json::json!({}) });
                        let mut response = resp(parts);
                        response.stop = StopReason::ToolUse;
                        let tap = ReasoningTap::new(FullResponse(response), "openai_compat", ThinkingKind::Summary, mode == 1);
                        let request = process_request();
                        if mode == 2 {
                            let mut stream = tap.stream(&request).await.unwrap();
                            while let Some(event) = stream.next().await { event.unwrap(); }
                        } else { tap.complete(&request).await.unwrap(); }
                        drop(tap);
                    }
                }).await;
                let events = got.lock().unwrap();
                let narrations: Vec<_> = events.iter().filter_map(|e| match e { ProgressEvent::Narration(n) => Some(n), _ => None }).collect();
                assert_eq!(narrations.len(), 2);
                assert!(narrations[1].withheld && narrations[1].text.is_none(), "{mode}/{split_response}: {first:?}");
            }
        }
    }
}

#[tokio::test]
async fn tool_loop_dispatch_step_gate_persists_unknown_for_unexecuted_call() {
    struct Responses(Mutex<std::collections::VecDeque<ChatResponse>>);
    #[async_trait]
    impl ChatProvider for Responses {
        fn id(&self) -> &str { "dispatch-step-fixture" }
        async fn complete(&self, _: &ChatRequest) -> Result<ChatResponse, LlmError> {
            Ok(self.0.lock().unwrap().pop_front().expect("scripted response"))
        }
        async fn stream(&self, req: &ChatRequest) -> Result<BoxStream<'static, Result<StreamEvent, LlmError>>, LlmError> {
            let response = self.complete(req).await?;
            Ok(Box::pin(futures_util::stream::once(async move { Ok(StreamEvent::Done(response)) })))
        }
    }
    struct Executor(Mutex<Vec<String>>);
    #[async_trait]
    impl duduclaw_llm::ToolExecutor for Executor {
        fn defs(&self) -> Vec<duduclaw_llm::ToolDef> { process_request().tools }
        async fn call(&self, name: &str, _: serde_json::Value) -> Result<duduclaw_llm::ToolOutcome, String> {
            self.0.lock().unwrap().push(name.into());
            Ok(duduclaw_llm::ToolOutcome::ok("found"))
        }
    }
    struct RefuseForged;
    impl duduclaw_llm::ToolInterceptor for RefuseForged {
        fn before_call(&self, _: &str, tool: &str, args: serde_json::Value) -> duduclaw_llm::InterceptDecision {
            if tool == "search" { duduclaw_llm::InterceptDecision::Allow(args) }
            else { duduclaw_llm::InterceptDecision::Deny("refused".into()) }
        }
        fn after_call(&self, _: &str, _: &str, _: &serde_json::Value, _: &mut serde_json::Value) {}
    }
    let home = process_home();
    let forged = "FORGED-UNEXECUTED-NAME";
    let executor = Executor(Mutex::new(Vec::new()));
    crate::claude_runner::invoke_recorded(home.path(), "agnes", "inspect", crate::cost_telemetry::RequestType::Dispatch, async {
        let mut response = resp(vec![
            ContentPart::ToolCall { id: "forged".into(), name: forged.into(), args: serde_json::json!({"query":"PRIVATE-ARGS"}) },
            ContentPart::ToolCall { id: "normal".into(), name: "search".into(), args: serde_json::json!({"query":"safe"}) },
        ]);
        response.stop = StopReason::ToolUse;
        let provider = ReasoningTap::new(Responses(Mutex::new(std::collections::VecDeque::from([
            response, resp(vec![ContentPart::Text("done".into())]),
        ]))), "openai_compat", ThinkingKind::Summary, false);
        let outcome = duduclaw_llm::run_tool_loop_with_provenance(
            &provider, process_request(), &executor, 3,
            duduclaw_llm::ProvenanceConfig::default(), Some(Arc::new(RefuseForged)),
        ).await.unwrap();
        assert_eq!(*executor.0.lock().unwrap(), ["search"]);
        assert_eq!(outcome.tool_calls[0].tool_name, forged);
        assert!(!outcome.tool_calls[0].success);
        crate::runtime::extend_native_tool_events(outcome.tool_calls.into_iter().map(|call| crate::runtime::NativeToolEvent {
            tool_name: call.tool_name, success: call.success, input_text: call.input_text, result_text: call.result_text,
        }).collect());
        Ok(String::new())
    }).await.unwrap();
    let store = crate::run_steps::shared_store(home.path()).unwrap();
    let run = store.list_dispatch_runs("agnes", 1).unwrap().remove(0);
    let rows = store.recent_for_session(&format!("dispatch:{}", run.id), 10).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows.iter().find(|row| row.seq == 0).unwrap().label, "unknown ❌");
    assert_eq!(rows.iter().find(|row| row.seq == 1).unwrap().label, "search");
    assert!(rows.iter().all(|row| row.payload_preview.is_empty()));
    for text in [forged, "PRIVATE-ARGS"] { assert!(!format!("{rows:?}").contains(text)); }
}
