//! L1 (zero quota): a stub `claude` CLI that records its argv and prints a
//! partial-message stream-json fixture, driven through the real channel
//! spawn path with and without a thinking sink in scope.

use super::*;
use crate::thinking::policy::{SinkLevel, ThinkingPolicy};
use std::sync::{Arc, Mutex};

tokio::task_local! {
    pub(super) static COMMAND_CAPTURE: Arc<Mutex<Option<tokio::process::Command>>>;
}

const CHILD_HOME: &str = "DUDU_TEST_THINKING_CLI_HOME";
const SECRET: &str = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789";

fn fixture() -> String {
    crate::thinking::claude_stream::tests::PARTIAL_FIXTURE
        .iter()
        .map(|l| format!("{l}\n"))
        .collect()
}

fn sink_at(
    level: SinkLevel,
    home: &Path,
) -> (
    Arc<crate::thinking::ThinkingSink>,
    Arc<Mutex<Vec<crate::thinking::ThinkingEvent>>>,
) {
    let got = Arc::new(Mutex::new(Vec::new()));
    let g = Arc::clone(&got);
    let cb: ProgressCallback = Box::new(move |ev| {
        if let ProgressEvent::Thinking(t) = ev {
            g.lock().unwrap().push(t);
        }
    });
    let policy = ThinkingPolicy {
        level,
        max_chars: crate::thinking::policy::DEFAULT_MAX_CHARS,
        ..ThinkingPolicy::INACTIVE
    };
    let ctx = crate::thinking::SinkCtx {
        home: home.to_path_buf(),
        agent_id: "agnes".into(),
        redaction: None,
    };
    let (_inner, sink) = crate::thinking::install(Some(policy), Some(cb), ctx);
    (sink.expect("sink"), got)
}

async fn spawn(home: &Path) -> Result<String, String> {
    // Directory-less spawns must be utility work with an explicit allowlist.
    let caps = crate::night_llm::night_capabilities();
    spawn_claude_cli_with_env(
        "hi",
        "claude-opus-5",
        "",
        home,
        None,
        None,
        Some(&caps),
        &std::collections::HashMap::new(),
        None,
        None,
        crate::runtime_dispatch::SpawnPurpose::Utility,
    )
    .await
}

fn argv(home: &Path, n: u32) -> Vec<String> {
    std::fs::read_to_string(home.join(format!("argv-{n}")))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

fn child(home: std::path::PathBuf) {
    assert_eq!(
        duduclaw_core::which_claude().as_deref(),
        home.join("bin/claude").to_str()
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let captured = Arc::new(Mutex::new(None));
        assert_eq!(COMMAND_CAPTURE.scope(captured.clone(), spawn(&home)).await.unwrap_err(),
            "channel command captured before backend execution");
        let command = captured.lock().unwrap().take().unwrap();
        let before = duduclaw_core::execution_gate::command_snapshot(&command);
        assert!(before.argv.iter().any(|arg| arg == "hi"));
        assert!(before.argv.windows(2).any(|w| w[0] == "--disallowedTools" && w[1].to_string_lossy().split(',').any(|t| t == "AskUserQuestion")));
        for minimal in [true, false] {
            let dir = home.join("agents/agnes");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("agent.toml"), format!("[runtime]\nminimal_context={minimal}\nmax_turns=73\n")).unwrap();
            let capture = Arc::new(Mutex::new(None));
            let caps = crate::night_llm::night_capabilities();
            // The raised budget needs a positively identified work turn (fail closed).
            let error = COMMAND_CAPTURE.scope(capture.clone(), crate::runtime_dispatch::with_work_request_type(
                crate::cost_telemetry::RequestType::Chat, spawn_claude_cli_with_env(
                "hi", "m", "stable", &home, Some(&dir), None, Some(&caps), &Default::default(),
                None, None, crate::runtime_dispatch::SpawnPurpose::EmployeeTurn,
            ))).await.unwrap_err();
            assert!(error.contains("captured"), "{error}");
            let cmd = capture.lock().unwrap().take().unwrap();
            let _proof = crate::run_identity::assert_command_identity(&cmd, false);
            let args = duduclaw_core::execution_gate::command_snapshot(&cmd).argv;
            assert!(args.windows(2).any(|w| w[0] == "--max-turns" && w[1] == "73"));
            assert!(args.windows(2).any(|w| w[0] == "--disallowedTools" && w[1].to_string_lossy().split(',').any(|t| t == "AskUserQuestion")));
        }
        // No request-type scope ⇒ the raised budget is not granted.
        let capture = Arc::new(Mutex::new(None));
        let caps = crate::night_llm::night_capabilities();
        let dir = home.join("agents/agnes");
        let _ = COMMAND_CAPTURE.scope(capture.clone(), spawn_claude_cli_with_env(
            "hi", "m", "stable", &home, Some(&dir), None, Some(&caps), &Default::default(),
            None, None, crate::runtime_dispatch::SpawnPurpose::EmployeeTurn,
        )).await.unwrap_err();
        let cmd = capture.lock().unwrap().take().unwrap();
        let args = duduclaw_core::execution_gate::command_snapshot(&cmd).argv;
        assert!(args.windows(2).any(|w| w[0] == "--max-turns" && w[1] == "50"));
        assert_eq!(duduclaw_core::execution_gate::local_command_roundtrip(command).await.unwrap(), before,
            "channel argv, env removals and cwd survive LocalBackend registration unchanged");

        // 1. No sink (cron / dispatch / any non-reply spawn): argv has no
        //    partial-messages flag, the answer is the plain text.
        assert_eq!(spawn(&home).await.unwrap(), "兩份報表一致。");
        let plain = argv(&home, 1);
        assert!(!plain.iter().any(|a| a == "--include-partial-messages"), "{plain:?}");

        // 2. A signed-in WebChat viewer (summary): flag added, thinking text
        //    arrives masked, signatures never, the answer is not doubled.
        let (sink, got) = sink_at(SinkLevel::Summary, &home);
        let out = crate::thinking::scope_turn(Some(Arc::clone(&sink)), spawn(&home))
            .await
            .unwrap();
        assert_eq!(out, "兩份報表一致。");
        let live = argv(&home, 2);
        assert!(live.iter().any(|a| a == "--include-partial-messages"), "{live:?}");
        let mut without_flag = live.clone();
        assert!(live.windows(2).any(|w| w == ["--thinking-display", "summarized"]));
        without_flag.retain(|a| !matches!(a.as_str(), "--include-partial-messages" | "--thinking-display" | "summarized"));
        let normalize = |args: &[String]| {
            let mut args = args.to_vec();
            if let Some(i) = args.iter().position(|a| a == "--system-prompt-file") { args[i + 1] = "<prompt-file>".into(); }
            args
        };
        assert_eq!(normalize(&without_flag), normalize(&plain), "the flag is the only difference");
        let events = got.lock().unwrap().clone();
        let texts: Vec<String> = events.iter().filter_map(|e| e.text.clone()).collect();
        let last = texts.last().expect("thinking text shown");
        assert!(last.contains("先比對兩份報表"), "{texts:?}");
        assert!(last.contains("〔已遮蔽·EMAIL〕"), "{texts:?}");
        assert!(texts.iter().all(|t| !t.contains(SECRET)), "{texts:?}");
        assert!(texts.iter().all(|t| !t.contains("SIG-NEVER-SHOWN")));
        assert!(events.iter().any(|e| e.is_turn_usage() && e.tokens == Some(31)));
        sink.finish("agnes", "webchat:u:1").await;
        let rows = crate::run_steps::shared_store(&home)
            .unwrap()
            .recent_for_session("webchat:u:1", 10)
            .unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].kind, crate::run_steps::KIND_THINKING);
        assert!(rows[0].payload_preview.contains("31 token"), "{rows:?}");
        assert!(!rows[0].payload_preview.contains("比對"), "no thinking text stored");

        // Status has the exact inactive/cron argv too (captured, no spawn).
        let capture = Arc::new(Mutex::new(None));
        let (status_sink, _) = sink_at(SinkLevel::Status, &home);
        let _ = crate::thinking::scope_turn(Some(status_sink),
            COMMAND_CAPTURE.scope(capture.clone(), spawn(&home))).await;
        let status_cmd = capture.lock().unwrap().take().unwrap();
        let status_argv: Vec<String> = status_cmd.as_std().get_args()
            .map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(normalize(&status_argv), normalize(&plain));

        // 3. An external channel (signal): argv unchanged, no text at all.
        let (sink, got) = sink_at(SinkLevel::Signal, &home);
        crate::thinking::scope_turn(Some(sink), spawn(&home))
            .await
            .unwrap();
        assert_eq!(normalize(&argv(&home, 3)), normalize(&plain));
        let events = got.lock().unwrap().clone();
        assert!(!events.is_empty(), "the turn still knows it thought");
        assert!(events.iter().all(|e| e.text.is_none() && e.line.is_none()));

        // DUDUCLAW_STREAM_DEBUG=1 (set for this child): thinking_delta lines
        // are logged as a marker only.
        let log = std::fs::read_to_string(home.join("claude_stream.log")).unwrap();
        assert!(log.contains(r#""elided":"thinking_delta""#));
        assert!(!log.contains(SECRET), "debug log never holds thinking text");
        for terminal in [r#"{"type":"result","subtype":"error_max_turns","is_error":true,"result":""}"#,
                         r#"{"type":"result","subtype":"error_max_turns","is_error":true}"#] {
            std::fs::write(home.join("stream.jsonl"), format!("{}\n{terminal}\n",
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"已完成第一份報表"}]}}"#)).unwrap();
            let error = spawn(&home).await.unwrap_err();
            let outcome = crate::work_outcome::WorkOutcome::decode(&error).unwrap();
            assert_eq!(outcome, crate::work_outcome::WorkOutcome::MaxTurns { limit: 50, partial: "已完成第一份報表".into() });
        }

        // A canonical result must survive a process that never exits.
        // A valid idle policy must not delay returning a completed answer.
        std::fs::write(home.join("config.toml"), "[runtime]\ndefault_idle_timeout_secs=60\n").unwrap();
        std::fs::write(home.join("stream.jsonl"),
            r#"{"type":"result","subtype":"success","is_error":false,"result":"完成"}
"#).unwrap();
        std::fs::write(home.join("hang-after-result"), "").unwrap();
        let answer = tokio::time::timeout(std::time::Duration::from_secs(10), spawn(&home)).await
            .expect("terminal cleanup must be bounded").expect("terminal result survives cleanup");
        assert_eq!(answer, "完成");
        std::fs::remove_file(home.join("hang-after-result")).unwrap();

        // Neither a different rejected option nor a rejection after JSON
        // output is eligible for the compatibility retry.
        for (mode, expected_count) in [("other", 7), ("json", 8)] {
            std::fs::write(home.join("reject-mode"), mode).unwrap();
            let (sink, _) = sink_at(SinkLevel::Summary, &home);
            assert!(crate::thinking::scope_turn(Some(sink), spawn(&home)).await.is_err());
            assert_eq!(std::fs::read_to_string(home.join("count")).unwrap(), expected_count.to_string());
        }
        std::fs::write(home.join("reject-mode"), "option").unwrap();
        let (sink, _) = sink_at(SinkLevel::Summary, &home);
        // Only the successful result leaves this call for the account rotator.
        let result_for_rotation = crate::thinking::scope_turn(Some(sink), spawn(&home)).await;
        assert_eq!(result_for_rotation.unwrap(), "完成");
        assert_eq!(std::fs::read_to_string(home.join("count")).unwrap(), "10");
        assert!(argv(&home, 9).windows(2).any(|w| w == ["--thinking-display", "summarized"]));
        assert!(!argv(&home, 10).iter().any(|a| a == "--thinking-display"));
        for attempt in [9, 10] {
            assert!(argv(&home, attempt).iter().any(|a| a == "--include-partial-messages"));
        }
        let (sink, _) = sink_at(SinkLevel::Summary, &home);
        assert_eq!(crate::thinking::scope_turn(Some(sink), spawn(&home)).await.unwrap(), "完成");
        assert!(!argv(&home, 11).iter().any(|a| a == "--thinking-display"));
        // A failure without the option is returned once, never retried again.
        std::fs::write(home.join("reject-mode"), "always").unwrap();
        let (sink, _) = sink_at(SinkLevel::Summary, &home);
        assert!(crate::thinking::scope_turn(Some(sink), spawn(&home)).await.is_err());
        assert_eq!(std::fs::read_to_string(home.join("count")).unwrap(), "12");
        answer_stream_fixture_checks(&home).await;
    });
}

async fn answer_stream_fixture_checks(home: &Path) {
    use crate::thinking::claude_stream::tests::{answer_blocks, answer_sink_at, ANSWER_TOOL_FIXTURE};
    std::fs::remove_file(home.join("reject-mode")).unwrap();
    std::fs::write(home.join("stream.jsonl"), ANSWER_TOOL_FIXTURE.join("\n") + "\n").unwrap();
    let (sink, got) = answer_sink_at(home);
    let answer = crate::thinking::scope_turn(Some(sink), spawn(home)).await.unwrap();
    assert_eq!(answer, "兩份報表一致。", "the final answer must not duplicate deltas or pre-tool text");
    assert_eq!(answer_blocks(&got.lock().unwrap()), [
        (0, 0, "先查報表".into()), (1, 0, "兩份報表一致。".into()),
    ]);
    let args = argv(home, 13);
    assert!(args.iter().any(|arg| arg == "--include-partial-messages"));
    assert!(!args.iter().any(|arg| arg == "--thinking-display"));

    // A CLI without partial-message support returns only complete messages.
    std::fs::write(home.join("plain.jsonl"), ANSWER_TOOL_FIXTURE.iter()
        .filter(|line| !crate::thinking::claude_stream::is_stream_event(&serde_json::from_str(line).unwrap()))
        .copied().collect::<Vec<_>>().join("\n") + "\n").unwrap();
    std::fs::write(home.join("reject-mode"), "partial").unwrap();
    let (sink, got) = answer_sink_at(home);
    crate::thinking::scope_turn(Some(sink), async {
        assert_eq!(spawn(home).await.unwrap(), "兩份報表一致。");
        assert!(answer_blocks(&got.lock().unwrap()).is_empty());
        // Observe the retry epoch through the gate after the compatibility call.
        crate::thinking::emit_answer_delta("重試後", 0, "fixture");
        crate::thinking::flush_answer_block();
    }).await;
    assert_eq!(answer_blocks(&got.lock().unwrap()), [(0, 1, "重試後".into())]);
    assert!(argv(home, 14).iter().any(|a| a == "--include-partial-messages"));
    assert!(!argv(home, 15).iter().any(|a| a == "--include-partial-messages"));

    // JSON output or a different rejected flag forbids a local retry; even an
    // exact rejection is bounded when the CLI repeats it without the option.
    for (mode, expected) in [("partial-json", 16), ("partial-other", 17), ("partial-always", 19)] {
        std::fs::write(home.join("reject-mode"), mode).unwrap();
        let (sink, _) = answer_sink_at(home);
        assert!(crate::thinking::scope_turn(Some(sink), spawn(home)).await.is_err());
        assert_eq!(std::fs::read_to_string(home.join("count")).unwrap(), expected.to_string());
    }
}

#[test]
fn l1_stub_claude_thinking_flows_by_policy() {
    if let Some(home) = std::env::var_os(CHILD_HOME) {
        child(std::path::PathBuf::from(home));
        return;
    }
    use std::os::unix::process::CommandExt;
    for version in ["99999.0.0", "unknown"] {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let bin = home.join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::fs::write(home.join("config.toml"), "").unwrap();
    std::fs::write(home.join("stream.jsonl"), fixture()).unwrap();
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = --version ]; then printf '{version}\\n'; exit 0; fi\n\
         if [ \"$1\" = auth ]; then printf '%s\\n' '{{\"loggedIn\":false}}'; exit 0; fi\n\
         n=0\nif [ -f '{h}/count' ]; then n=$(/bin/cat '{h}/count'); fi\nn=$((n+1))\n\
         printf '%s' \"$n\" > '{h}/count'\n\
         for a in \"$@\"; do printf '%s\\n' \"$a\"; done > '{h}/argv-'\"$n\"\n\
         if [ -f '{h}/reject-mode' ]; then\n\
           mode=$(/bin/cat '{h}/reject-mode')\n\
           if [ \"$mode\" = partial-json ]; then printf '%s\\n' '{{\"type\":\"system\"}}'; printf \"error: unknown option '--include-partial-messages'\\n\" >&2; exit 1; fi\n\
           if [ \"$mode\" = partial-other ]; then printf \"error: unknown option '--model'\\ntry --include-partial-messages\\n\" >&2; exit 1; fi\n\
           if [ \"$mode\" = partial-always ]; then printf \"error: unknown option '--include-partial-messages'\\n\" >&2; exit 1; fi\n\
           if [ \"$mode\" = partial ]; then\n\
             for a in \"$@\"; do if [ \"$a\" = --include-partial-messages ]; then printf \"error: unknown option '--include-partial-messages'\\n\" >&2; exit 1; fi; done\n\
             /bin/cat '{h}/plain.jsonl'; exit 0\n\
           fi\n\
           if [ \"$mode\" = other ]; then printf \"error: unknown option '--model'\\ntry --thinking-display\\n\" >&2; exit 1; fi\n\
           if [ \"$mode\" = json ]; then printf '%s\\n' '{{\"type\":\"system\"}}'; printf \"error: unknown option '--thinking-display'\\n\" >&2; exit 1; fi\n\
           for a in \"$@\"; do\n\
             if [ \"$a\" = --thinking-display ]; then printf \"error: unknown option '--thinking-display'\\n\" >&2; exit 1; fi\n\
           done\n\
           if [ \"$mode\" = always ]; then printf \"error: unknown option '--thinking-display'\\n\" >&2; exit 1; fi\n\
         fi\n\
         /bin/cat '{h}/stream.jsonl'\n\
         if [ -f '{h}/hang-after-result' ]; then exec /bin/sleep 300; fi\n",
        h = home.display()
    );
    crate::test_exec::write_executable(&bin.join("claude"), script, 0o755);
    let full = concat!(module_path!(), "::l1_stub_claude_thinking_flows_by_policy");
    let name = full.split_once("::").unwrap().1;
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("HOME", home)
        .env(CHILD_HOME, home)
        .env("DUDUCLAW_STREAM_DEBUG", "1")
        .args(["--exact", name, "--nocapture"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0);
    let mut child = command.spawn().unwrap();
    let started = std::time::Instant::now();
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        if started.elapsed() > std::time::Duration::from_secs(30) {
            let _ = duduclaw_core::platform::kill_process_group(child.id());
            let _ = child.wait();
            panic!("isolated thinking CLI fixture exceeded its deadline");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("running 1 test"),
        "child must run the fixture test: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read_to_string(home.join("count")).unwrap(), "19");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn thinking_version_probe_keeps_async_worker_available() {
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("claude");
    let released = dir.path().join("released");
    crate::test_exec::write_executable(&binary, format!(
        "#!/bin/sh\ni=0\nwhile [ ! -f '{}' ] && [ \"$i\" -lt 20 ]; do /bin/sleep 0.05; i=$((i+1)); done\nprintf '2.1.316\\n'\n",
        released.display(),
    ), 0o755);
    let release_path = released.clone();
    let heartbeat = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        std::fs::write(release_path, "ready").unwrap();
    });
    let policy = ThinkingPolicy { level: SinkLevel::Summary, ..ThinkingPolicy::INACTIVE };
    let cold_args = crate::thinking::claude_stream::extra_args(&policy, binary.to_str().unwrap());
    assert!(cold_args.contains(&crate::thinking::claude_stream::THINKING_DISPLAY_FLAG));
    assert!(!released.exists(), "synchronous argv assembly must not probe the binary");
    crate::thinking::claude_stream::warm_version_cache(&policy, binary.to_str().unwrap()).await;
    let args = crate::thinking::claude_stream::extra_args(&policy, binary.to_str().unwrap());
    assert!(released.exists(), "the async worker must run while the cold version probe waits");
    assert_eq!(args, [crate::thinking::claude_stream::PARTIAL_MESSAGES_FLAG]);
    heartbeat.await.unwrap();
}
