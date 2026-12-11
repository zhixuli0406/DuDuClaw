use super::*;
use std::path::PathBuf;
use std::os::unix::fs::PermissionsExt;
use crate::native_sessions::{NativeTurnRef, ResumeDecision};
use crate::native_sessions::store::NativeSessionStore;
use crate::session_notice::PreparedPrompt;

tokio::task_local! { pub(super) static AUTH_HOME: PathBuf; }
const ID: &str = "98d58135-4de4-46a5-863d-3bfcc4ca72b4";
pub(crate) const SESSION: &str = "webchat:native-fixture";

const FAKE: &str = r#"#!/bin/sh
if [ "$1" = '--version' ]; then printf 'codex-cli 0.175.0\n'; exit 0; fi
base=${0%/*}
n=0
if [ -f "$base/count" ]; then read -r n < "$base/count"; fi
n=$((n + 1))
printf '%s\n' "$n" > "$base/count"
out="$base/call-$n"
/bin/mkdir "$out"
printf '%s\n' "$@" > "$out/args"
printf '%s' "$CODEX_HOME" > "$out/home"
/bin/cat > "$out/input"
/bin/cp "$CODEX_HOME/AGENTS.md" "$out/instructions"
resume=0
for arg in "$@"; do
    if [ "$arg" = resume ]; then resume=1; fi
done
if [ -f "$CODEX_HOME/sessions/state" ]; then /bin/cp "$CODEX_HOME/sessions/state" "$out/restored"; fi
mode=success
if [ -f "$base/mode" ]; then read -r mode < "$base/mode"; fi
if [ "$resume" = 1 ] && [ "$mode" = missing ]; then
    printf 'Error: No saved session found with ID 98d58135-4de4-46a5-863d-3bfcc4ca72b4\n' >&2
    exit 1
fi
/bin/mkdir -p "$CODEX_HOME/sessions"
printf 'private native history\n' >> "$CODEX_HOME/sessions/state"
printf '%s\n' '{"type":"thread.started","thread_id":"98d58135-4de4-46a5-863d-3bfcc4ca72b4"}'
if [ "$mode" = after-output ]; then
    printf 'Error: No saved session found with ID 98d58135-4de4-46a5-863d-3bfcc4ca72b4\n' >&2
    exit 1
fi
if [ "$mode" = hang ]; then exec /bin/sleep 300; fi
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"answer"}}'
printf '%s\n' '{"type":"turn.completed","usage":{"input_tokens":100,"cached_input_tokens":80,"output_tokens":5}}'
"#;

pub(crate) struct Fixture {
    pub(crate) home: crate::fs_safe::GatewayTestHome,
    sessions: crate::session::SessionManager,
    pub(crate) context: RuntimeContext,
    runtime: CodexRuntime,
    generation: String,
}

impl Fixture {
    pub(crate) async fn new() -> Self {
        let home = crate::fs_safe::gateway_test_home();
        duduclaw_core::gateway_instance::acquire(home.path()).unwrap();
        std::fs::write(home.path().join("config.toml"), "[security]\negress_guard='off'\n").unwrap();
        let dir = home.path().join("agents/worker");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), "[runtime]\nprovider='codex'\nnative_resume=true\n").unwrap();
        let host = home.path().join("auth");
        std::fs::create_dir(&host).unwrap();
        std::fs::write(host.join("auth.json"), r#"{"tokens":{"account_id":"fixture-account"}}"#).unwrap();
        let bin = home.path().join("fake-codex");
        std::fs::write(&bin, FAKE).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let (mut turn, _) = crate::native_sessions::eligibility::tests::clean();
        turn.home = home.path().into();
        turn.agent_dir = dir;
        turn.full_system = "base\nvolatile".into();
        let context = crate::native_sessions::eligibility::tests::context(&turn);
        let sessions = crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap();
        let generation = sessions.get_or_create(SESSION, "worker").await.unwrap().created_at;
        Self { home, sessions, context, runtime: CodexRuntime { codex_path: bin.to_str().unwrap().into() }, generation }
    }

    pub(crate) fn generation(&self) -> &str { &self.generation }

    pub(crate) async fn prepare(&mut self, message: &str) {
        use crate::runtime::prompt_budget::{PromptLayout, PromptSection};
        let user = self.sessions.append_message_with_id(SESSION, "user", message, 1).await.unwrap();
        let mut layout = PromptLayout::default();
        layout.mark(PromptSection::Base, "base");
        layout.mark(PromptSection::KnowledgeRules, &self.context.system_prompt);
        let layout = layout.finish(&self.context.system_prompt).unwrap();
        self.context.native = Some(crate::native_sessions::chat::prepare(
            crate::native_sessions::chat::ChatTurn {
                home: self.home.path(), agent_dir: self.context.agent_dir.as_deref().unwrap(),
                agent_id: "worker", session: SESSION, generation: Some(&self.generation),
                user_message_id: Some(user), runtime: duduclaw_core::types::RuntimeType::Codex,
                model: &self.context.model, system: &self.context.system_prompt,
                current: &PreparedPrompt::data(message), layout: Some(&layout), compressed: false,
            }, &self.sessions, &crate::channel_reply::history::ThreadMerge::default()).await);
    }

    pub(crate) async fn run(&self, message: &str) -> Result<RuntimeResponse, String> {
        AUTH_HOME.scope(self.home.path().join("auth"), MCP_CONFIG_TEST_PATHS.scope(vec![],
            self.runtime.execute(message, &self.context))).await
    }

    pub(crate) async fn first(&mut self) {
        self.prepare("first").await;
        let response = self.run("first").await.unwrap();
        self.sessions.append_message(SESSION, "assistant", &response.content, 1).await.unwrap();
        self.context.conversation_history.push(crate::runtime::ConversationTurn {
            trusted_notice: false, role: "assistant".into(), content: "answer".into(),
        });
        assert_eq!(self.opened().row.native_id, ID);
        self.assert_clean();
    }

    fn opened(&self) -> crate::native_sessions::store::OpenedSession {
        NativeSessionStore::open(self.home.path()).unwrap()
            .load("codex", "worker", SESSION, &self.generation).unwrap().unwrap()
    }

    pub(crate) fn read(&self, call: usize, name: &str) -> String {
        std::fs::read_to_string(self.home.path().join(format!("call-{call}/{name}"))).unwrap()
    }

    fn mode(&self, mode: &str) { std::fs::write(self.home.path().join("mode"), format!("{mode}\n")).unwrap(); }
    pub(crate) fn count(&self) -> usize { std::fs::read_to_string(self.home.path().join("count")).unwrap().trim().parse().unwrap() }
    fn assert_clean(&self) {
        assert_eq!(std::fs::read_dir(owned_home::run_parent(self.home.path())).unwrap().count(), 0);
    }
}

#[test]
fn codex_parses_thread_started_id() {
    for (id, valid) in [(ID, true), ("--last", false), ("../session", false), ("not-uuid", false)] {
        let mut output = CodexOutput::default();
        output.stdout_bytes(format!("{{\"type\":\"thread.started\",\"thread_id\":\"{id}\"}}\n").as_bytes());
        assert_eq!(output.thread_id.as_deref(), valid.then_some(id));
    }
}

#[tokio::test]
async fn codex_reports_cached_input_tokens() {
    let fixture = Fixture::new().await;
    assert!(fixture.context.native.is_none());
    let response = fixture.run("without resume").await.unwrap();
    assert_eq!((response.input_tokens, response.cache_read_tokens, response.output_tokens), (100, 80, 5));
    let mut output = CodexOutput::default();
    output.stdout = vec![b' '; MAX_STDOUT_BYTES];
    output.stdout_bytes(b"{\"type\":\"turn.completed\",\"usage\":{\"cached_input_tokens\":81}}\n");
    assert_eq!(output.cache_read_tokens, 81);
    fixture.assert_clean();
}

#[tokio::test]
async fn codex_resume_argv_places_sandbox_flags_before_resume() {
    let mut fixture = Fixture::new().await;
    fixture.first().await;
    fixture.prepare("new turn").await;
    let response = fixture.run("new turn").await.unwrap();
    assert_eq!(response.cache_read_tokens, 80);
    assert_eq!(fixture.context.native.as_ref().unwrap().decision(), ResumeDecision::Resumed);
    let args = fixture.read(2, "args");
    let args: Vec<_> = args.lines().collect();
    let resume = args.iter().position(|arg| *arg == "resume").unwrap();
    assert_eq!(&args[resume..], &["resume", ID, "-"]);
    assert!(args[..resume].iter().any(|arg| *arg == "--approve-for-me"));
    assert!(args[..resume].iter().any(|arg| arg.starts_with("permissions.duduclaw-employee.filesystem=")));
    assert!(args[..resume].iter().any(|arg| *arg == "--cd"));
    let input = fixture.read(2, "input");
    assert!(input.contains("<turn_context>"));
    assert!(input.contains("volatile"));
    assert!(input.ends_with("new turn"));
    assert!(!input.contains("old history sentinel"));
    assert!(!input.contains("<conversation_history>"));
    assert_eq!(fixture.read(1, "instructions"), "base\nvolatile");
    assert_eq!(fixture.read(2, "instructions"), "base");
    assert_ne!(fixture.read(1, "home"), fixture.read(2, "home"));
    assert_eq!(fixture.read(2, "restored"), "private native history\n");
    fixture.assert_clean();
}

#[tokio::test]
async fn codex_resume_missing_session_restarts_once() {
    let mut fixture = Fixture::new().await;
    fixture.first().await;
    fixture.prepare("new turn").await;
    fixture.mode("missing");
    fixture.run("new turn").await.unwrap();
    assert_eq!(fixture.count(), 3);
    assert!(fixture.read(2, "args").lines().any(|arg| arg == "resume"));
    assert!(!fixture.read(3, "args").lines().any(|arg| arg == "resume"));
    assert!(fixture.read(3, "input").contains("old history sentinel"));
    assert_eq!(fixture.read(3, "instructions"), "base\nvolatile");
    assert_ne!(fixture.read(2, "home"), fixture.read(3, "home"));
    assert!(!fixture.home.path().join("call-3/restored").exists());
    fixture.assert_clean();
}

#[tokio::test]
async fn codex_resume_never_retries_after_output() {
    let mut fixture = Fixture::new().await;
    fixture.first().await;
    fixture.prepare("new turn").await;
    fixture.mode("after-output");
    assert!(fixture.run("new turn").await.is_err());
    assert_eq!(fixture.count(), 2);
    assert!(fixture.opened().row.last_assistant_digest.is_empty());
    fixture.assert_clean();
}

#[tokio::test]
async fn codex_seal_runs_on_timeout_and_cancel() {
    let mut fixture = Fixture::new().await;
    fixture.first().await;
    let turn: NativeTurnRef = fixture.context.native.clone().unwrap();
    fixture.mode("hang");
    for cancel in [false, true] {
        let root = owned_home::OwnedCallDir::create(fixture.home.path(), owned_home::CALL_PREFIX).unwrap();
        let codex_home = prepare_owned_codex_home_with_auth(root.path(), None).unwrap();
        write_owned_instructions(&codex_home, "base").unwrap();
        let call = native_resume::Call::new(turn.clone(), &codex_home, Some(ID.into())).unwrap();
        let path = root.path().to_owned();
        let bin = fixture.runtime.codex_path.clone();
        // The CLI spawn requires an admitted model-call scope (RM-217).
        let permit = crate::model_tier::require(fixture.home.path(), Some("worker"), &fixture.context.model,
            crate::model_tier::TierSite::Primary).unwrap();
        let future = permit.scope(async move {
            // Keep both guards inside the dropped future, in destruction order.
            let _root = root;
            let call = call;
            let mut cmd = tokio::process::Command::new(bin);
            cmd.env("CODEX_HOME", &codex_home);
            let output = native_resume::THREAD_ID.scope(call.thread.clone(), collect_codex_output_with_input(
                &mut cmd, std::time::Duration::from_millis(if cancel { 5000 } else { 1000 }), Some(b"new turn"), None,
            )).await.unwrap();
            assert!(output.status.is_none());
        });
        if cancel {
            assert!(tokio::time::timeout(std::time::Duration::from_secs(1), future).await.is_err());
        } else { future.await; }
        assert!(!path.exists());
        let opened = fixture.opened();
        assert_eq!(opened.row.native_id, ID);
        assert!(opened.row.last_assistant_digest.is_empty());
        let restored = tempfile::tempdir().unwrap();
        opened.restore(restored.path()).unwrap();
        assert_eq!(std::fs::read_to_string(restored.path().join("sessions/state")).unwrap(), "private native history\n");
    }
}

#[tokio::test]
async fn codex_resume_rejects_full_access() {
    let mut fixture = Fixture::new().await;
    fixture.first().await;
    fixture.prepare("new turn").await;
    fixture.context.capabilities = Some(CapabilitiesConfig { computer_use: true, ..Default::default() });
    fixture.run("new turn").await.unwrap();
    assert!(!fixture.read(2, "args").lines().any(|arg| arg == "resume"));
    assert_ne!(fixture.context.native.as_ref().unwrap().decision(), ResumeDecision::Resumed);
    fixture.assert_clean();
}

#[tokio::test]
async fn codex_resume_permission_change_restarts_then_keeps_read_only() {
    let mut fixture = Fixture::new().await;
    fixture.first().await;
    fixture.prepare("narrow permissions").await;
    fixture.context.capabilities = Some(CapabilitiesConfig {
        allowed_tools: vec!["Read".into()], ..Default::default()
    });
    let response = fixture.run("narrow permissions").await.unwrap();
    assert!(!fixture.read(2, "args").lines().any(|arg| arg == "resume"));
    assert_eq!(fixture.context.native.as_ref().unwrap().decision(), ResumeDecision::Restarted {
        reason: crate::native_sessions::MismatchReason::PermissionsChanged,
    });
    fixture.sessions.append_message(SESSION, "assistant", &response.content, 1).await.unwrap();
    fixture.prepare("next read only").await;
    fixture.run("next read only").await.unwrap();
    let args = fixture.read(3, "args");
    let args: Vec<_> = args.lines().collect();
    let resume = args.iter().position(|arg| *arg == "resume").unwrap();
    assert!(args[..resume].windows(2).any(|pair| pair == ["-s", "read-only"]));
    assert!(!args.iter().any(|arg| *arg == "--approve-for-me"));
    fixture.assert_clean();
}

#[tokio::test]
async fn codex_resume_does_not_bind_an_edited_or_failed_reply() {
    let mut fixture = Fixture::new().await;
    fixture.first().await;
    fixture.sessions.acquire().await.execute(
        "UPDATE session_messages SET content='edited' WHERE session_id=?1 AND role='assistant'", [SESSION]).unwrap();
    fixture.prepare("next").await;
    fixture.run("next").await.unwrap();
    assert!(!fixture.read(2, "args").lines().any(|arg| arg == "resume"));
    let pending = fixture.opened();
    assert_eq!(pending.row.last_assistant_message_id, 0);
    assert_eq!(pending.row.last_assistant_digest.len(), 32);
    // No persisted assistant, so even a successful native result is ineligible.
    fixture.prepare("another").await;
    fixture.run("another").await.unwrap();
    assert!(!fixture.read(3, "args").lines().any(|arg| arg == "resume"));
}

#[test]
fn codex_resume_evidence_tracks_permissions_but_not_fresh_proofs() {
    let mut cmd = employee_base_command("fake", "model");
    cmd.args(["-c", "mcp_servers.duduclaw.env.DUDUCLAW_DELEGATION_CONTEXT=\"first\""]);
    let before = native_resume::permissions(&cmd, &[], duduclaw_core::egress_guard::Mode::Off).unwrap();
    let mut next = employee_base_command("fake", "model");
    next.args(["-c", "mcp_servers.duduclaw.env.DUDUCLAW_DELEGATION_CONTEXT=\"second\""]);
    assert_eq!(before, native_resume::permissions(&next, &[], duduclaw_core::egress_guard::Mode::Off).unwrap());
    next.args(["-s", "read-only"]);
    assert_ne!(before, native_resume::permissions(&next, &[], duduclaw_core::egress_guard::Mode::Off).unwrap());
}
