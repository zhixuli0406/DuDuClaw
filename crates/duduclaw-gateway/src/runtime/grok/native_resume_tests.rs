use super::*;
use std::path::PathBuf;
use std::os::unix::fs::PermissionsExt;
use crate::native_sessions::{ResumeDecision, MismatchReason};
use crate::native_sessions::store::NativeSessionStore;
use crate::session_notice::PreparedPrompt;

tokio::task_local! {
    pub(super) static AUTH_HOME: PathBuf;
    pub(super) static TIMEOUT_SECS: u64;
}
pub(crate) const SESSION: &str = "webchat:native-fixture";

// No network, model or actual Grok invocation. Reject precreated -s UUIDs
// just like Grok; record argv and restored bytes before writing a response.
const FAKE: &str = r#"#!/usr/bin/env python3
import os, sys, pathlib, urllib.parse, time
args = sys.argv[1:]
if args == ['--version']:
    print('grok 1.0.106 (fixture)')
    sys.exit(0)
base = pathlib.Path(__file__).parent
counter = base / 'count'
n = int(counter.read_text()) + 1 if counter.exists() else 1
counter.write_text(str(n))
out = base / ('call-' + str(n))
out.mkdir()
(out / 'args').write_text('\n'.join(args))
home = pathlib.Path(os.environ['GROK_HOME'])
(out / 'home').write_text(str(home))
(out / 'profile').write_text((home / 'sandbox.toml').read_text())
(out / 'memory').write_text(os.environ.get('GROK_MEMORY', ''))
resume = '-r' in args
id = args[args.index('-r' if resume else '-s') + 1]
(out / 'id').write_text(id)
(out / 'input').write_text(args[args.index('-p') + 1])
state = home / 'sessions' / urllib.parse.quote(os.getcwd(), safe='-_.~') / id
if not resume and state.exists():
    print('new session already exists', file=sys.stderr)
    sys.exit(1)
if (state / 'transcript').exists():
    (out / 'restored').write_bytes((state / 'transcript').read_bytes())
mode = (base / 'mode').read_text().strip() if (base / 'mode').exists() else 'success'
if resume and mode in ('missing', 'missing-full-fails'):
    print('Error: Session ' + id + ' not found', file=sys.stderr)
    sys.exit(1)
if not resume and mode == 'missing-full-fails':
    print('Error: Session ' + id + ' not found', file=sys.stderr)
    sys.exit(1)
state.mkdir(parents=True, exist_ok=True)
with (state / 'transcript').open('a') as f:
    f.write('private native history\n')
if mode == 'hang':
    (out / 'ready').write_text('ready')
    time.sleep(300)
if mode == 'after-output':
    print('partial output', flush=True)
    print('Error: Session ' + id + ' not found', file=sys.stderr)
    sys.exit(1)
print('answer', flush=True)
"#;

pub(crate) struct Fixture {
    pub(crate) home: crate::fs_safe::GatewayTestHome,
    sessions: crate::session::SessionManager,
    pub(crate) context: RuntimeContext,
    runtime: GrokRuntime,
    generation: String,
}

impl Fixture {
    pub(crate) async fn new() -> Self {
        let home = crate::fs_safe::gateway_private_test_home();
        duduclaw_core::gateway_instance::acquire(home.path()).unwrap();
        std::fs::write(home.path().join("config.toml"), "[security]\negress_guard='off'\n").unwrap();
        let dir = home.path().join("agents/worker");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), "[runtime]\nprovider='grok'\nnative_resume=true\n").unwrap();
        let host = home.path().join("auth");
        std::fs::create_dir(&host).unwrap();
        std::fs::write(host.join("sandbox.toml"), "[profiles.duduclaw-ww]\nread_write=['/']\n").unwrap();
        std::fs::create_dir(host.join("sessions")).unwrap();
        std::fs::write(host.join("sessions/user-owned"), "untouched").unwrap();
        std::fs::write(host.join("auth.json"), r#"{"access_token":"fixture-token"}"#).unwrap();
        let bin = home.path().join("fake-grok");
        std::fs::write(&bin, FAKE).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let (mut turn, _) = crate::native_sessions::eligibility::tests::clean();
        turn.home = home.path().into();
        turn.agent_dir = dir;
        turn.full_system = "base\nvolatile".into();
        let context = crate::native_sessions::eligibility::tests::context(&turn);
        let sessions = crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap();
        let generation = sessions.get_or_create(SESSION, "worker").await.unwrap().created_at;
        Self { home, sessions, context, runtime: GrokRuntime { grok_path: bin.to_str().unwrap().into() }, generation }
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
                user_message_id: Some(user), runtime: duduclaw_core::types::RuntimeType::Grok,
                model: &self.context.model, system: &self.context.system_prompt,
                current: &PreparedPrompt::data(message), layout: Some(&layout), compressed: false,
            }, &self.sessions, &crate::channel_reply::history::ThreadMerge::default()).await);
    }

    pub(crate) async fn run(&self, message: &str) -> Result<RuntimeResponse, String> {
        AUTH_HOME.scope(self.home.path().join("auth"), self.runtime.execute(message, &self.context)).await
    }

    pub(crate) async fn first(&mut self) {
        self.prepare("first").await;
        let response = self.run("first").await.unwrap();
        self.sessions.append_message(SESSION, "assistant", &response.content, 1).await.unwrap();
        self.context.conversation_history.push(crate::runtime::ConversationTurn {
            trusted_notice: false, role: "assistant".into(), content: "answer".into(),
        });
        assert_eq!(self.opened().row.native_id, self.read(1, "id"));
        self.assert_clean();
    }

    fn opened(&self) -> crate::native_sessions::store::OpenedSession {
        NativeSessionStore::open(self.home.path()).unwrap()
            .load("grok", "worker", SESSION, &self.generation).unwrap().unwrap()
    }

    pub(crate) fn read(&self, call: usize, name: &str) -> String {
        std::fs::read_to_string(self.home.path().join(format!("call-{call}/{name}"))).unwrap()
    }

    // Reuse the production-shaped isolated runtime fixture, retaining its
    // session/argv recording. No actual Grok binary or prompt is invoked.
    pub(super) fn output_script(&self, script: &str) {
        let fake = FAKE.replace("print('answer', flush=True)", script);
        std::fs::write(&self.runtime.grok_path, fake).unwrap();
    }

    fn mode(&self, mode: &str) { std::fs::write(self.home.path().join("mode"), format!("{mode}\n")).unwrap(); }
    pub(crate) fn count(&self) -> usize { std::fs::read_to_string(self.home.path().join("count")).unwrap().trim().parse().unwrap() }
    fn assert_clean(&self) {
        assert_eq!(std::fs::read_dir(crate::runtime::codex::owned_home::run_parent(self.home.path())).unwrap().count(), 0);
    }
}

#[tokio::test]
async fn grok_streaming_preserves_native_resume_session() {
    use crate::thinking::answer_stream::tests::{home, rig};
    let _streaming = super::lock_grok_streaming_tests().await;
    let mut fixture = Fixture::new().await;
    fixture.output_script(r#"
import json
assert args[args.index('--output-format') + 1] == 'streaming-json'
print(json.dumps({'type':'text','data':'answer'}), flush=True)
print(json.dumps({'type':'end','sessionId':id,'stopReason':'end_turn'}), flush=True)
"#);
    let dir = home();
    let (sink, _) = rig(dir.path());
    crate::thinking::scope_turn(Some(std::sync::Arc::new(sink)), fixture.first()).await;
    fixture.prepare("new turn").await;
    let (sink, _) = rig(dir.path());
    let response = crate::thinking::scope_turn(Some(std::sync::Arc::new(sink)), fixture.run("new turn"))
        .await.unwrap();
    assert_eq!(response.content, "answer");
    assert_eq!(fixture.context.native.as_ref().unwrap().decision(), ResumeDecision::Resumed);
    assert!(fixture.read(2, "args").lines().any(|arg| arg == "-r"));
    assert_eq!(fixture.read(2, "id"), fixture.read(1, "id"));
    assert_eq!(fixture.opened().row.native_id, fixture.read(2, "id"));
    assert_eq!(fixture.read(2, "restored"), "private native history\n");
    fixture.assert_clean();
}

#[tokio::test]
async fn grok_resume_uses_r_flag_without_add_dir() {
    let mut fixture = Fixture::new().await;
    fixture.first().await;
    fixture.prepare("new turn").await;
    fixture.run("new turn").await.unwrap();
    assert_eq!(fixture.context.native.as_ref().unwrap().decision(), ResumeDecision::Resumed);
    let args = fixture.read(2, "args");
    let args: Vec<_> = args.lines().collect();
    let resume = args.iter().position(|arg| *arg == "-r").unwrap();
    assert_eq!(args[resume + 1], fixture.read(1, "id"));
    assert!(!args.contains(&"-s"));
    assert!(!args.contains(&"--add-dir"));
    assert!(args.contains(&"--no-memory"));
    assert!(args.contains(&"--no-subagents"));
    assert!(args.contains(&"--sandbox"));
    assert_eq!(fixture.read(2, "memory"), "0");
    let input = fixture.read(2, "input");
    assert!(input.contains("<turn_context>"));
    assert!(input.contains("volatile"));
    assert!(input.ends_with("new turn"));
    assert!(!input.contains("old history sentinel"));
    assert!(!input.contains("<conversation_history>"));
    assert_eq!(fixture.read(2, "restored"), "private native history\n");
    assert_ne!(fixture.read(1, "home"), fixture.read(2, "home"));
    assert!(!Path::new(&fixture.read(2, "home")).exists());
    let profile: toml::Value = toml::from_str(&fixture.read(2, "profile")).unwrap();
    assert!(profile["profiles"][SANDBOX_PROFILE_WW]["read_write"].as_array().unwrap().is_empty());
    assert_eq!(std::fs::read_to_string(fixture.home.path().join("auth/sessions/user-owned")).unwrap(), "untouched");
    let restored = crate::fs_safe::private_test_home().unwrap();
    fixture.opened().restore(restored.path()).unwrap();
    assert!(!restored.path().join("auth.json").exists());
    assert_eq!(std::fs::read_to_string(restored.path().join("transcript")).unwrap(),
        "private native history\nprivate native history\n");
    fixture.assert_clean();
}

#[tokio::test]
async fn grok_profile_denies_native_store() {
    let fixture = Fixture::new().await;
    let dir = fixture.context.agent_dir.as_ref().unwrap();
    GrokRuntime::ensure_sandbox_profiles(dir, fixture.home.path()).await.unwrap();
    // A formerly broad managed profile is replaced; unrelated names survive.
    let path = dir.join(".grok/sandbox.toml");
    std::fs::write(&path, format!("[profiles.duduclaw-ww]\nread_write=[{:?}]\n[profiles.unrelated]\nextends='strict'\n",
        fixture.home.path().to_str().unwrap())).unwrap();
    GrokRuntime::ensure_sandbox_profiles(dir, fixture.home.path()).await.unwrap();
    let raw = std::fs::read_to_string(&path).unwrap();
    let parsed: toml::Value = toml::from_str(&raw).unwrap();
    assert_eq!(parsed["profiles"]["unrelated"]["extends"].as_str(), Some("strict"));
    for name in [SANDBOX_PROFILE_WW, SANDBOX_PROFILE_RO] {
        let profile = &parsed["profiles"][name];
        assert!(profile["read_write"].as_array().unwrap().is_empty());
        assert_eq!(profile["deny"][0].as_str(), fixture.home.path().join("run/native").to_str());
    }
}

#[tokio::test]
async fn grok_resume_missing_session_restarts_once() {
    for mode in ["missing", "missing-full-fails"] {
        let mut fixture = Fixture::new().await;
        fixture.first().await;
        fixture.mode(mode);
        fixture.prepare("new turn").await;
        let result = fixture.run("new turn").await;
        assert_eq!(result.is_ok(), mode == "missing");
        assert_eq!(fixture.count(), 3);
        assert!(fixture.read(2, "args").lines().any(|arg| arg == "-r"));
        assert!(fixture.read(3, "args").lines().any(|arg| arg == "-s"));
        assert_ne!(fixture.read(2, "id"), fixture.read(3, "id"));
        assert_ne!(fixture.read(2, "home"), fixture.read(3, "home"));
        assert!(fixture.read(3, "input").contains("old history sentinel"));
        assert_ne!(fixture.context.native.as_ref().unwrap().decision(), ResumeDecision::Resumed);
        fixture.assert_clean();
    }
}

#[tokio::test]
async fn grok_resume_never_retries_after_output() {
    let mut fixture = Fixture::new().await;
    fixture.first().await;
    fixture.mode("after-output");
    fixture.prepare("new turn").await;
    assert!(fixture.run("new turn").await.is_err());
    assert_eq!(fixture.count(), 2);
    assert!(fixture.opened().row.last_assistant_digest.is_empty());
    fixture.assert_clean();
}

#[tokio::test]
async fn grok_resume_refused_when_unsandboxed() {
    let mut fixture = Fixture::new().await;
    fixture.first().await;
    fixture.prepare("new turn").await;
    with_eval_sandbox_off(fixture.run("new turn")).await.unwrap();
    assert_eq!(fixture.context.native.as_ref().unwrap().decision(),
        ResumeDecision::Restarted { reason: MismatchReason::Unguarded });
    assert!(fixture.read(2, "args").lines().any(|arg| arg == "-s"));
    assert!(!fixture.read(2, "args").lines().any(|arg| arg == "-r"));
    assert!(!native_resume::sandboxed(None));
    assert!(!native_resume::sandboxed(Some("off")));
    fixture.assert_clean();
}

#[tokio::test]
async fn grok_seal_runs_on_timeout_and_cancel() {
    for cancel in [false, true] {
        let mut fixture = Fixture::new().await;
        fixture.first().await;
        fixture.mode("hang");
        fixture.prepare("new turn").await;
        if cancel {
            let run = fixture.run("new turn");
            tokio::pin!(run);
            let deadline = tokio::time::sleep(std::time::Duration::from_secs(5));
            tokio::pin!(deadline);
            loop {
                tokio::select! {
                    _ = &mut deadline => panic!("fake Grok never became ready"),
                    result = &mut run => panic!("expected pending call: {result:?}"),
                    _ = tokio::time::sleep(std::time::Duration::from_millis(10)) => {
                        if fixture.home.path().join("call-2/ready").exists() { break; }
                    }
                }
            }
            // Dropping the future seals without a success anchor, then removes plaintext.
        } else {
            assert!(TIMEOUT_SECS.scope(1, fixture.run("new turn")).await.is_err());
        }
        assert!(fixture.opened().row.last_assistant_digest.is_empty());
        fixture.assert_clean();
    }
}

#[tokio::test]
async fn grok_profile_write_refuses_symlink() {
    let fixture = Fixture::new().await;
    let dir = fixture.context.agent_dir.as_ref().unwrap();
    std::fs::create_dir_all(dir.join(".grok")).unwrap();
    let outside = fixture.home.path().join("outside");
    std::fs::write(&outside, "untouched").unwrap();
    std::os::unix::fs::symlink(&outside, dir.join(".grok/sandbox.toml")).unwrap();
    assert!(GrokRuntime::ensure_sandbox_profiles(dir, fixture.home.path()).await.is_err());
    assert_eq!(std::fs::read_to_string(outside).unwrap(), "untouched");
}

#[test]
fn grok_missing_session_requires_exact_diagnostic_and_no_output() {
    use std::os::unix::process::ExitStatusExt;
    let id = uuid::Uuid::new_v4().to_string();
    let diagnostic = format!("Error: Session {id} not found\n");
    let mut output = std::process::Output {
        status: std::process::ExitStatus::from_raw(256), stdout: vec![], stderr: diagnostic.as_bytes().into(),
    };
    assert!(native_resume::missing_session(&output, &id));
    assert!(!native_resume::missing_session(&output, &uuid::Uuid::new_v4().to_string()));
    output.stdout = b" ".to_vec();
    assert!(!native_resume::missing_session(&output, &id));
    output.stdout.clear();
    output.stderr = format!("tool progress\n{diagnostic}").into_bytes();
    assert!(!native_resume::missing_session(&output, &id));
    output.stderr = diagnostic.into_bytes();
    output.status = std::process::ExitStatus::from_raw(0);
    assert!(!native_resume::missing_session(&output, &id));
}
