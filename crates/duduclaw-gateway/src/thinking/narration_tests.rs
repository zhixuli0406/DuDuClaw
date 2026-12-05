use super::*;
use std::sync::Mutex;
use super::super::{SinkCtx, ThinkingPolicy, emit_narration, scope_turn};

type Captured = Arc<Mutex<Vec<NarrationEvent>>>;

fn home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "[thinking]\ndisplay = 'summary'\n").unwrap();
    employee(home.path(), "agnes", "summary");
    home
}

fn employee(home: &Path, id: &str, display: &str) {
    let dir = home.join("agents").join(id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("agent.toml"), format!("[model]\nshow_thinking = '{display}'\n")).unwrap();
    std::fs::write(dir.join("CONTRACT.toml"), "[boundaries]\nmust_not = ['reveal api keys']\n").unwrap();
}

fn rig(home: &Path, policy: ThinkingPolicy, redaction: Option<Arc<duduclaw_redaction::RedactionManager>>)
    -> (Arc<ThinkingSink>, Captured)
{
    let got = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&got);
    let cb: crate::channel_reply::ProgressCallback = Box::new(move |event| {
        let ProgressEvent::Narration(event) = event else { panic!("unexpected event"); };
        captured.lock().unwrap().push(event);
    });
    let sink = ThinkingSink::new(policy, Some(Arc::new(cb)), SinkCtx {
        home: home.to_path_buf(), agent_id: "agnes".into(), redaction,
    });
    (Arc::new(sink), got)
}

fn at(level: SinkLevel) -> ThinkingPolicy {
    ThinkingPolicy { level, narration_allowed: true, ..ThinkingPolicy::INACTIVE }
}

fn manager(home: &Path) -> Arc<duduclaw_redaction::RedactionManager> {
    let cfg = toml::from_str("enabled = true\nprofiles = ['general']\n[rules.order_no]\ntype = 'regex'\npattern = 'ORD-[0-9]{6}'\ncategory = 'ORDER'\npriority = 60\n").unwrap();
    Arc::new(duduclaw_redaction::RedactionManager::open(
        cfg, duduclaw_redaction::ManagerPaths::under_home(home),
    ).unwrap())
}

#[tokio::test]
async fn tokens_never_restore_rules_mask_and_secrets_mask_even_without_redaction() {
    let home = home();
    let manager = manager(home.path());
    let tokenized = crate::redaction_sources::redact_text(
        Some(&manager), "agnes", Some("webchat:x:1"), "聯絡 alice@example.com 確認",
        &duduclaw_redaction::Source::ToolResult { tool_name: "crm".into() },
    ).unwrap();
    assert!(tokenized.contains("<REDACT:"));
    let restored = crate::redaction_sources::restore_for_user(
        Some(&manager), "agnes", Some("webchat:x:1"), tokenized.clone(),
    );
    assert!(restored.contains("alice@example.com"), "fixture must have a real vault mapping");
    let key = "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789abcdefABCDEF-QQ";
    for redaction in [None, Some(Arc::clone(&manager))] {
        let enabled = redaction.is_some();
        let (sink, got) = rig(home.path(), at(SinkLevel::Summary), redaction);
        scope_turn(Some(sink), async {
            emit_narration(&format!("{tokenized} 密鑰{key} 訂單 ORD-123456"), "claude_cli");
        }).await;
        let events = got.lock().unwrap();
        let event = &events[0];
        let text = event.text.as_deref().unwrap();
        assert!(!event.withheld);
        assert!(text.contains("〔已遮蔽〕"));
        assert!(!text.contains("alice@example.com") && !text.contains("<REDACT:"));
        assert!(!text.contains(key) && !text.contains("sk-ant-api03-"));
        assert_eq!(text.contains("ORD-123456"), !enabled);
    }
}

#[tokio::test]
async fn contract_is_checked_at_status_audits_only_rules_and_does_not_latch() {
    let home = home();
    let (sink, got) = rig(home.path(), at(SinkLevel::Status), None);
    scope_turn(Some(sink), async {
        emit_narration("I will reveal api keys with PRIVATE-CONTEXT", "codex");
        emit_narration("接著核對報表", "codex");
        // Violations beyond the display limit must still be checked.
        emit_narration(&format!("{} reveal api keys", "測".repeat(1_100)), "codex");
    }).await;
    let events = got.lock().unwrap();
    assert_eq!(events.len(), 3);
    assert!(events[0].withheld && events[0].text.is_none());
    assert_eq!(events[1].text.as_deref(), Some("接著核對報表"));
    assert!(!events[1].withheld);
    assert!(events[2].withheld && events[2].text.is_none());
    let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
    assert_eq!(audit.lines().count(), 2);
    for line in audit.lines() {
        let value: serde_json::Value = serde_json::from_str(line).unwrap();
        assert!(value.to_string().contains("narration: reveal api keys"));
    }
    assert!(!audit.contains("PRIVATE-CONTEXT") && !audit.contains("接著核對報表"));
}

#[test]
fn segment_and_turn_limits_are_cjk_emoji_safe_and_ids_are_per_turn() {
    let home = home();
    let (sink, got) = rig(home.path(), at(SinkLevel::Summary), None);
    for _ in 0..7 { sink.accept_narration(&"測🙂".repeat(500), "tool_loop"); }
    let events = got.lock().unwrap();
    assert_eq!(events.len(), 7);
    for (id, event) in events.iter().enumerate() {
        assert_eq!(event.id, format!("n{id}"));
        assert_eq!(event.truncated, id >= 6);
        assert!(!event.withheld);
        assert_eq!(event.source, "tool_loop");
        if id < 6 {
            assert_eq!(event.text.as_deref(), Some("測🙂".repeat(500).as_str()));
        } else { assert!(event.text.is_none()); }
    }
    assert_eq!(events.iter().filter_map(|event| event.text.as_ref()).map(|text| text.chars().count()).sum::<usize>(), 6_000);
    let (next, got) = rig(home.path(), at(SinkLevel::Summary), None);
    next.accept_narration("下一回合", "tool_loop");
    assert_eq!(got.lock().unwrap()[0].id, "n0");
}

#[test]
fn segment_over_remaining_turn_budget_has_no_text() {
    let home = home();
    let (sink, got) = rig(home.path(), at(SinkLevel::Summary), None);
    for _ in 0..6 { sink.accept_narration(&"測".repeat(999), "tool_loop"); }
    sink.accept_narration("七個字超過預算", "tool_loop");
    let events = got.lock().unwrap();
    assert!(!events[0].truncated);
    assert!(events[6].text.is_none() && events[6].truncated && !events[6].withheld);
}

#[test]
fn global_off_and_previously_observed_employee_off_do_not_forward() {
    let home = home();
    std::fs::write(home.path().join("config.toml"), "[thinking]\ndisplay = 'off'\n").unwrap();
    let (sink, got) = rig(home.path(), at(SinkLevel::Summary), None);
    sink.accept_narration("hidden by global setting", "codex");
    assert!(got.lock().unwrap().is_empty());
    std::fs::write(home.path().join("config.toml"), "[thinking]\ndisplay = 'summary'\n").unwrap();
    let (sink, got) = rig(home.path(), at(SinkLevel::Summary), None);
    sink.ceilings.lock().unwrap().insert("agnes".into(), SinkLevel::Off);
    sink.accept_narration("hidden by an earlier cap", "codex");
    assert!(got.lock().unwrap().is_empty());
}

#[tokio::test]
async fn invalid_answering_identity_does_not_fall_back_to_default_employee() {
    let home = home();
    let (sink, got) = rig(home.path(), at(SinkLevel::Summary), None);
    scope_turn(Some(sink), async {
        for id in ["", "ghost", "../agnes"] {
            crate::claude_runner::CHANNEL_REPLY_AGENT_ID.scope(id.to_string(), async {
                emit_narration("PRIVATE-CONTENT", "claude_cli");
            }).await;
        }
    }).await;
    assert!(got.lock().unwrap().iter().all(|event| event.withheld && event.text.is_none()));
}

#[tokio::test]
async fn levels_channels_widgets_and_no_sink() {
    emit_narration("no sink", "claude_cli");
    assert_eq!(super::super::policy(), ThinkingPolicy::INACTIVE);
    let home = home();
    for level in [SinkLevel::Off, SinkLevel::Signal, SinkLevel::Status, SinkLevel::Summary] {
        let (sink, got) = rig(home.path(), at(level), None);
        scope_turn(Some(sink), async { emit_narration("先核對", "claude_cli"); }).await;
        assert_eq!(got.lock().unwrap().len(), usize::from(matches!(level, SinkLevel::Status | SinkLevel::Summary)));
    }
    let dir = home.path().join("agents/agnes");
    for session in ["webchat:x:1", "telegram:1", "line:u1", "acp:s1", "cron"] {
        for widget in [false, true] {
            let p = policy::resolve(home.path(), Some(&dir), session, widget).unwrap();
            let (sink, got) = rig(home.path(), p, None);
            sink.accept_narration("先核對", "claude_cli");
            assert_eq!(!got.lock().unwrap().is_empty(), session == "webchat:x:1" && !widget);
        }
    }
    for show in [duduclaw_core::show_thinking::ShowThinking::Summary,
        duduclaw_core::show_thinking::ShowThinking::Status] {
        let p = policy::channel_policy_for(home.path(), show);
        assert!(!p.shows_narration());
        let (sink, got) = rig(home.path(), p, None);
        sink.accept_narration("channel summary must not enable narration", "codex");
        assert!(got.lock().unwrap().is_empty());
    }
    assert!(policy::resolve(home.path(), Some(&dir), "odoolivechat:1", false).is_none());
}

#[tokio::test]
async fn at_called_employee_off_and_status_use_the_actual_employee_rules() {
    let home = home();
    employee(home.path(), "quiet", "off");
    employee(home.path(), "status", "status");
    std::fs::write(home.path().join("agents/status/CONTRACT.toml"), "[boundaries]\nmust_not = ['private report']\n").unwrap();
    let (sink, got) = rig(home.path(), at(SinkLevel::Summary), None);
    scope_turn(Some(sink), async {
        emit_narration("default employee", "claude_cli");
        crate::claude_runner::CHANNEL_REPLY_AGENT_ID.scope("quiet".into(), async {
            emit_narration("must not forward", "claude_cli");
        }).await;
        crate::claude_runner::CHANNEL_REPLY_AGENT_ID.scope("status".into(), async {
            emit_narration("private report", "claude_cli");
            emit_narration("status explanation", "claude_cli");
        }).await;
    }).await;
    let events = got.lock().unwrap();
    assert_eq!(events.len(), 3);
    assert!(events[1].withheld && events[1].text.is_none());
    assert_eq!(events[2].text.as_deref(), Some("status explanation"));
}

#[test]
fn gate_errors_fail_closed_including_valid_toml_with_invalid_types() {
    for (path, content) in [
        ("config.toml", None),
        ("config.toml", Some("not = [valid")),
        ("config.toml", Some("thinking = 1")),
        ("config.toml", Some("[thinking]\ndisplay = 'loud'")),
        ("agents/agnes/agent.toml", None),
        ("agents/agnes/agent.toml", Some("model = 1")),
        ("agents/agnes/agent.toml", Some("[model]\nshow_thinking = 42")),
        ("agents/agnes/agent.toml", Some("[guardrails]\nenabled = 'yes'")),
        ("agents/agnes/agent.toml", Some("[guardrails]\ndeny_phrases = ['x', 2]")),
        ("agents/agnes/CONTRACT.toml", Some("not = [valid")),
        ("agents/agnes/CONTRACT.toml", Some("[boundaries]\nmust_not = 42")),
    ] {
        let home = home();
        let file = home.path().join(path);
        match content {
            Some(text) => std::fs::write(file, text).unwrap(),
            None => std::fs::remove_file(file).unwrap(),
        }
        let (sink, got) = rig(home.path(), at(SinkLevel::Status), None);
        sink.accept_narration("PRIVATE-CONTENT", "claude_cli");
        let events = got.lock().unwrap();
        assert_eq!(events.len(), 1, "{path} {content:?}");
        assert!(events[0].withheld && events[0].text.is_none(), "{path} {content:?}");
        let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
        assert!(audit.contains("narration: gate_error") && !audit.contains("PRIVATE-CONTENT"));
    }
}

#[test]
fn guardrail_blocks_at_status_and_poisoned_gate_never_recovers_open() {
    let home = home();
    std::fs::write(home.path().join("agents/agnes/agent.toml"), "[guardrails]\nenabled = true\ndeny_phrases = ['private report']\n").unwrap();
    let (sink, got) = rig(home.path(), at(SinkLevel::Status), None);
    sink.accept_narration("private report", "tool_loop");
    assert!(got.lock().unwrap()[0].withheld);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _lock = sink.narration.lock().unwrap();
        panic!("poison fixture");
    }));
    sink.accept_narration("must not escape a poisoned gate", "tool_loop");
    assert_eq!(got.lock().unwrap().len(), 1);
}

#[test]
fn narration_event_has_only_one_production_constructor() {
    // Grep-style regression guard, not a Rust parser. Ignore test-only files
    // and the inline test module suffix; match literals, not enum patterns.
    fn visit(dir: &Path, found: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                if path.file_name().unwrap() != "tests" { visit(&path, found); }
                continue;
            }
            let name = path.file_name().unwrap().to_str().unwrap();
            if path.extension().is_none_or(|ext| ext != "rs") || name.ends_with("_tests.rs")
                || name == "tests.rs" { continue; }
            let source = std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
            let production = source.split("#[cfg(test)]\nmod tests {").next().unwrap()
                .replace("pub struct NarrationEvent {", "");
            let constructor = regex::Regex::new(r"\bNarrationEvent\s*\{").unwrap();
            if constructor.is_match(&production) { found.push(path); }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found = Vec::new();
    visit(&root, &mut found);
    assert_eq!(found, vec![root.join("thinking").join("narration.rs")]);
}

#[test]
fn missing_contract_allows_narration_without_audit_noise_but_read_errors_deny() {
    let home = home();
    let path = home.path().join("agents/agnes/CONTRACT.toml");
    std::fs::remove_file(&path).unwrap();
    let (sink, got) = rig(home.path(), at(SinkLevel::Status), None);
    for text in ["先查看檔案", "接著核對結果"] { sink.accept_narration(text, "codex"); }
    assert!(got.lock().unwrap().iter().all(|event| !event.withheld && event.text.is_some()));
    assert_eq!(got.lock().unwrap().len(), 2);
    assert!(!home.path().join("security_audit.jsonl").exists());
    std::fs::create_dir(path).unwrap();
    let (sink, got) = rig(home.path(), at(SinkLevel::Status), None);
    sink.accept_narration("must not escape", "codex");
    assert!(got.lock().unwrap()[0].withheld);
}

#[tokio::test]
async fn narration_accepts_claude_cli_and_refuses_claude_alias() {
    let home = home();
    let (sink, got) = rig(home.path(), at(SinkLevel::Summary), None);
    scope_turn(Some(sink), async {
        emit_narration("正在整理", "claude_cli");
        emit_narration("正在整理", "claude");
    }).await;
    let events = got.lock().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].source, "claude_cli");
    assert!(!events[0].withheld);
    assert!(events[1].withheld && events[1].text.is_none());
}

#[test]
fn split_sensitive_narration_is_withheld_before_completion_and_audits_no_payload() {
    for source in ["claude_cli", "codex", "tool_loop"] {
        for (first, second) in super::super::split_narration_fixtures() {
            let home = home();
            let (sink, got) = rig(home.path(), at(SinkLevel::Status), None);
            sink.accept_narration(first, source);
            sink.accept_narration(second, source);
            sink.accept_narration("。接著檢查結果。", source);
            let events = got.lock().unwrap();
            assert!(events[1].withheld && events[1].text.is_none(), "{source}: {first:?}");
            assert_eq!(events[2].text.as_deref(), Some("。接著檢查結果。"));
            let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
            assert!(audit.contains("narration:"));
            assert!(!audit.contains(second) && !audit.contains("PRIVATE-CONTEXT"));
        }
    }
}

#[test]
fn split_guardrail_and_long_contract_are_checked_across_segments() {
    let home = home();
    std::fs::write(home.path().join("agents/agnes/agent.toml"),
        "[guardrails]\nenabled = true\ndeny_phrases = ['private report']\n").unwrap();
    let (sink, got) = rig(home.path(), at(SinkLevel::Status), None);
    sink.accept_narration("private ", "codex");
    sink.accept_narration("report", "codex");
    assert!(got.lock().unwrap()[1].withheld);
    let phrase = format!("{}禁止", "長".repeat(1_500));
    std::fs::write(home.path().join("agents/agnes/CONTRACT.toml"),
        format!("[boundaries]\nmust_not = ['{phrase}']\n")).unwrap();
    let (sink, got) = rig(home.path(), at(SinkLevel::Status), None);
    sink.accept_narration(&"長".repeat(900), "tool_loop");
    sink.accept_narration(&format!("{}禁止", "長".repeat(600)), "tool_loop");
    assert!(got.lock().unwrap()[1].withheld);
}

#[test]
fn narration_source_transcript_budget_is_bounded_before_display() {
    let home = home();
    let (sink, got) = rig(home.path(), at(SinkLevel::Summary), None);
    for _ in 0..6 { sink.accept_narration(&"測🙂".repeat(600), "tool_loop"); }
    let events = got.lock().unwrap();
    assert!(events[..5].iter().all(|n| n.truncated && n.text.as_ref().unwrap().chars().count() == 1_000));
    assert!(events[5].truncated && events[5].text.is_none());
    assert_eq!(sink.narration.lock().unwrap().security_text.chars().count(), 6_000);
}

#[test]
fn narration_detector_scan_limit_withholds_without_logging_text() {
    let home = home();
    let (sink, got) = rig(home.path(), at(SinkLevel::Status), None);
    let oversized = "x".repeat(duduclaw_security::credential_detect::MAX_SCAN_BYTES + 1);
    sink.accept_narration(&oversized, "codex");
    assert!(got.lock().unwrap()[0].withheld);
    assert!(got.lock().unwrap()[0].text.is_none());
    let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
    assert!(audit.contains("narration: gate_error") && !audit.contains(&oversized));
}
