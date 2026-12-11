//! Runtime × condition matrix for native resume. The decision table calls the
//! same eligibility and chat-attachment gates production uses. The unix cases
//! reuse the codex/grok fake CLIs and assert what those CLIs actually receive.
use duduclaw_core::types::RuntimeType;

use super::eligibility::tests::{clean, context};
use super::store::NativeThreadRow;
use super::{MismatchReason as R, NativeTurnRef, ResumeDecision};

const NEW_TURN: &str = "matrix-new-turn";
const HISTORY: &str = "old history sentinel";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cond {
    SettingOff,
    Unsandboxed,
    Protected,
    Goal,
    Schedule,
    Delegation,
    Team,
    Explore,
    FirstTurn,
    SecondTurn,
    ModelChanged,
    RuntimeChanged,
    AccountChanged,
    ArchiveMissing,
    ArchiveCorrupt,
    FailoverHop,
}

const CONDITIONS: [Cond; 16] = [
    Cond::SettingOff, Cond::Unsandboxed, Cond::Protected, Cond::Goal, Cond::Schedule,
    Cond::Delegation, Cond::Team, Cond::Explore, Cond::FirstTurn, Cond::SecondTurn,
    Cond::ModelChanged, Cond::RuntimeChanged, Cond::AccountChanged, Cond::ArchiveMissing,
    Cond::ArchiveCorrupt, Cond::FailoverHop,
];

const RUNTIMES: [RuntimeType; 4] = [
    RuntimeType::Codex, RuntimeType::Grok, RuntimeType::Claude, RuntimeType::OpenAiCompat,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cell {
    Resumed,
    Restarted(R),
    /// Goal, schedule and delegation never receive a native turn, so there is
    /// no mismatch reason. The spawn sends the full history.
    Unattached,
}

fn supports(runtime: RuntimeType) -> bool {
    matches!(runtime, RuntimeType::Codex | RuntimeType::Grok)
}

fn cell(runtime: RuntimeType, cond: Cond) -> Cell {
    if matches!(cond, Cond::Goal | Cond::Schedule | Cond::Delegation) {
        return Cell::Unattached;
    }
    // Disabled is checked before the runtime allowlist.
    if cond == Cond::SettingOff {
        return Cell::Restarted(R::Disabled);
    }
    if !supports(runtime) {
        return Cell::Restarted(R::UnsupportedRuntime);
    }
    match cond {
        Cond::Unsandboxed => Cell::Restarted(R::Unguarded),
        Cond::Protected => Cell::Restarted(R::ProtectedMode),
        Cond::Team => Cell::Restarted(R::TeamRole),
        Cond::Explore => Cell::Restarted(R::ExploreLane),
        Cond::FirstTurn => Cell::Restarted(R::NoThread),
        Cond::SecondTurn => Cell::Resumed,
        Cond::ModelChanged => Cell::Restarted(R::ModelChanged),
        // A row that is still in hand, but was stored for another runtime.
        Cond::RuntimeChanged => Cell::Restarted(R::Failover),
        Cond::AccountChanged => Cell::Restarted(R::Failover),
        Cond::ArchiveMissing | Cond::ArchiveCorrupt => Cell::Restarted(R::SealInvalid),
        Cond::FailoverHop => Cell::Restarted(R::Failover),
        Cond::SettingOff | Cond::Goal | Cond::Schedule | Cond::Delegation => unreachable!(),
    }
}

fn mutate(cond: Cond, turn: &mut NativeTurnRef, row: &mut NativeThreadRow) -> bool {
    if cond == Cond::FirstTurn {
        return false;
    }
    match cond {
        Cond::SettingOff => turn.enabled = false,
        Cond::Unsandboxed => turn.sandboxed = false,
        Cond::Protected => turn.protected = true,
        Cond::Explore => turn.explore = true,
        Cond::Team => turn.team_role = true,
        Cond::ModelChanged => turn.model.push_str("-other"),
        Cond::RuntimeChanged => row.runtime = "qwen".into(),
        Cond::AccountChanged => turn.exec_digest[64] ^= 1,
        Cond::ArchiveMissing => turn.load_failure = Some(R::SealInvalid),
        Cond::ArchiveCorrupt => turn.seal_valid = false,
        Cond::FailoverHop => turn.failover = true,
        Cond::SecondTurn | Cond::Goal | Cond::Schedule | Cond::Delegation | Cond::FirstTurn => {}
    }
    true
}

async fn gate_refuses(cond: Cond) -> bool {
    let (turn, _) = clean();
    let ctx = context(&turn);
    let prompt = turn.current.clone();
    let attached = match cond {
        Cond::Goal | Cond::Schedule => super::chat::scope(Some(turn), async {
            super::chat::take(&ctx, &prompt, false)
        }).await,
        Cond::Delegation => crate::runtime_dispatch::UTILITY_CALL.scope((), super::chat::scope(Some(turn), async {
            super::chat::take(&ctx, &prompt, true)
        })).await,
        Cond::Team => crate::runtime::ROLE_COST_ATTRIBUTION.scope(
            crate::runtime::RoleCostAttribution { role: "executor", episode_id: "matrix".into() },
            super::chat::scope(Some(turn), async { super::chat::take(&ctx, &prompt, true) }),
        ).await,
        _ => unreachable!("only non-chat gates"),
    };
    attached.is_none()
}

async fn evaluate(runtime: RuntimeType, cond: Cond) -> Cell {
    if matches!(cond, Cond::Goal | Cond::Schedule | Cond::Delegation | Cond::Team) {
        assert!(gate_refuses(cond).await, "{runtime:?} {cond:?} attached a native turn");
    }
    if matches!(cond, Cond::Goal | Cond::Schedule | Cond::Delegation) {
        return Cell::Unattached;
    }
    let (mut turn, mut row) = clean();
    turn.runtime = runtime;
    row.runtime = runtime.as_str().into();
    let pass_row = mutate(cond, &mut turn, &mut row);
    match super::eligibility::eligibility(&turn, pass_row.then_some(&row)) {
        Ok(()) => Cell::Resumed,
        Err(reason) => Cell::Restarted(reason),
    }
}

#[tokio::test]
async fn native_resume_matrix_decides_each_runtime_and_condition() {
    for runtime in RUNTIMES {
        for cond in CONDITIONS {
            let actual = evaluate(runtime, cond).await;
            assert_eq!(actual, cell(runtime, cond), "{runtime:?} x {cond:?}");
            if supports(runtime) && cond == Cond::SecondTurn {
                assert_eq!(actual, Cell::Resumed);
            }
        }
    }
}

#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Prompt {
    NewTurnOnly,
    FullHistory,
    /// Grok cannot carry the explore lane, so it refuses before any prompt.
    Refused(&'static str),
}

#[cfg(unix)]
fn live_cell(cond: Cond) -> Cell {
    match cond {
        Cond::SettingOff => Cell::Restarted(R::Disabled),
        Cond::Unsandboxed => Cell::Restarted(R::Unguarded),
        Cond::Protected => Cell::Restarted(R::ProtectedMode),
        Cond::Goal | Cond::Schedule | Cond::Delegation => Cell::Unattached,
        Cond::Team => Cell::Restarted(R::TeamRole),
        Cond::Explore => Cell::Restarted(R::ExploreLane),
        Cond::FirstTurn => Cell::Restarted(R::NoThread),
        Cond::SecondTurn => Cell::Resumed,
        Cond::ModelChanged => Cell::Restarted(R::ModelChanged),
        // The store key includes runtime, so a switched runtime does not load
        // the previous row. The pure comparison above is Failover when that
        // row is still supplied.
        Cond::RuntimeChanged => Cell::Restarted(R::NoThread),
        Cond::AccountChanged | Cond::FailoverHop => Cell::Restarted(R::Failover),
        Cond::ArchiveMissing | Cond::ArchiveCorrupt => Cell::Restarted(R::SealInvalid),
    }
}

#[cfg(unix)]
fn live_prompt(runtime: RuntimeType, cond: Cond) -> Prompt {
    if runtime == RuntimeType::Grok && cond == Cond::Explore {
        return Prompt::Refused("explore_lane_unsupported");
    }
    if cond == Cond::SecondTurn { Prompt::NewTurnOnly } else { Prompt::FullHistory }
}

#[cfg(unix)]
fn seals(home: &std::path::Path, runtime: &str) -> Vec<std::path::PathBuf> {
    let dir = home.join("run/native").join(runtime).join("worker");
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&dir).unwrap_or_else(|error| panic!("native dir {dir:?}: {error}")) {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "seal") {
            files.push(path);
        }
    }
    assert!(!files.is_empty(), "expected a sealed archive in {dir:?}");
    files
}

#[cfg(unix)]
fn disable_resume(agent_toml: &std::path::Path) {
    let text = std::fs::read_to_string(agent_toml).unwrap();
    let next = text.replace("native_resume=true", "native_resume=false");
    assert_ne!(text, next, "agent.toml had no native_resume flag");
    std::fs::write(agent_toml, next).unwrap();
}

#[cfg(unix)]
fn rotate_account(home: &std::path::Path) {
    let path = home.join("auth/auth.json");
    let text = std::fs::read_to_string(&path).unwrap();
    let next = text.replace("fixture-account", "matrix-other-account")
        .replace("fixture-token", "matrix-other-token");
    assert_ne!(text, next, "auth fixture had no account marker");
    std::fs::write(&path, next).unwrap();
}

#[cfg(unix)]
fn switch_stored_runtime(home: &std::path::Path, runtime: &str) {
    let conn = rusqlite::Connection::open(home.join("run/native/threads.db")).unwrap();
    let changed = conn.execute("UPDATE native_threads SET runtime='qwen' WHERE runtime=?1", [runtime]).unwrap();
    assert_eq!(changed, 1, "stored native row was not retargeted");
}

#[cfg(unix)]
fn corrupt_archive(home: &std::path::Path, runtime: &str) {
    for path in seals(home, runtime) {
        let mut bytes = std::fs::read(&path).unwrap();
        assert!(!bytes.is_empty());
        bytes[0] ^= 0xff;
        std::fs::write(&path, bytes).unwrap();
    }
}

#[cfg(unix)]
fn drop_archive(home: &std::path::Path, runtime: &str) {
    for path in seals(home, runtime) {
        std::fs::remove_file(path).unwrap();
    }
}

#[cfg(unix)]
fn mark_unsandboxed(ctx: &mut crate::runtime::RuntimeContext) {
    ctx.capabilities = Some(duduclaw_core::types::CapabilitiesConfig {
        computer_use: true, ..Default::default()
    });
}

#[cfg(unix)]
fn assert_prompt(prompt: Prompt, input: &str, args: &str, resume_flag: &str) {
    assert!(input.contains(NEW_TURN), "prompt missing the new turn: {input}");
    let resumed = args.lines().any(|arg| arg == resume_flag);
    match prompt {
        Prompt::NewTurnOnly => {
            assert!(resumed, "eligible turn was not resumed: {args}");
            assert!(input.contains("<turn_context>"), "{input}");
            assert!(!input.contains(HISTORY), "resumed prompt included history: {input}");
            assert!(!input.contains("<conversation_history>"), "{input}");
        }
        Prompt::FullHistory => {
            assert!(!resumed, "ineligible turn resumed: {args}");
            assert!(input.contains(HISTORY), "full history was not sent: {input}");
            assert!(input.contains("<conversation_history>"), "{input}");
        }
        Prompt::Refused(_) => unreachable!("refused spawns have no prompt"),
    }
}

#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cli { Codex, Grok }

#[cfg(unix)]
impl Cli {
    fn name(self) -> &'static str {
        match self { Self::Codex => "codex", Self::Grok => "grok" }
    }
    fn runtime(self) -> RuntimeType {
        match self { Self::Codex => RuntimeType::Codex, Self::Grok => RuntimeType::Grok }
    }
    fn resume_flag(self) -> &'static str {
        match self { Self::Codex => "resume", Self::Grok => "-r" }
    }
    fn session(self) -> &'static str {
        match self {
            Self::Codex => crate::runtime::codex::native_resume_tests::SESSION,
            Self::Grok => crate::runtime::grok::native_resume_tests::SESSION,
        }
    }
}

// The two fixtures are different types. A small macro keeps the case body once.
#[cfg(unix)]
macro_rules! execute_case {
    ($cli:expr, $cond:expr, $fixture:ident) => {{
        let cli = $cli;
        let cond = $cond;
        let home = $fixture.home.path().to_path_buf();
        let runtime_name = cli.name();
        if cond != Cond::FirstTurn {
            $fixture.first().await;
            let generation = $fixture.generation().to_owned();
            let stored = super::store::NativeSessionStore::open(&home).unwrap()
                .load(runtime_name, "worker", cli.session(), &generation).unwrap().unwrap();
            assert_eq!(stored.row.runtime, runtime_name);
        }
        match cond {
            Cond::SettingOff => disable_resume(&$fixture.context.agent_dir.as_ref().unwrap().join("agent.toml")),
            Cond::ModelChanged => $fixture.context.model = "matrix-other-model".into(),
            Cond::AccountChanged => rotate_account(&home),
            Cond::RuntimeChanged => switch_stored_runtime(&home, runtime_name),
            Cond::ArchiveMissing => drop_archive(&home, runtime_name),
            Cond::ArchiveCorrupt => corrupt_archive(&home, runtime_name),
            _ => {}
        }
        let run_result = if matches!(cond, Cond::Goal | Cond::Schedule | Cond::Delegation) {
            $fixture.context.native = None;
            $fixture.run(NEW_TURN).await
        } else if cond == Cond::Explore {
            crate::explore_lane::EXPLORE.scope(true, async {
                $fixture.prepare(NEW_TURN).await;
                $fixture.run(NEW_TURN).await
            }).await
        } else if cond == Cond::Team {
            crate::runtime::ROLE_COST_ATTRIBUTION.scope(
                crate::runtime::RoleCostAttribution { role: "executor", episode_id: "matrix".into() },
                async {
                    $fixture.prepare(NEW_TURN).await;
                    $fixture.run(NEW_TURN).await
                },
            ).await
        } else {
            $fixture.prepare(NEW_TURN).await;
            if cond == Cond::Protected {
                $fixture.context.native.as_mut().unwrap().protected = true;
            }
            if cond == Cond::FailoverHop {
                $fixture.context.native.as_mut().unwrap().force_restart(R::Failover);
            }
            if cond == Cond::Unsandboxed {
                mark_unsandboxed(&mut $fixture.context);
            }
            $fixture.run(NEW_TURN).await
        };
        let decision = $fixture.context.native.as_ref().map(|turn| turn.decision());
        let calls = $fixture.count();
        let prompt = live_prompt(cli.runtime(), cond);
        let cell = match (prompt, decision) {
            (Prompt::Refused(marker), Some(decision)) => {
                let error = run_result.expect_err("explore grok should refuse");
                assert!(error.contains(marker), "{runtime_name} {cond:?}: {error}");
                assert_eq!(calls, 1, "{runtime_name} explore spawned a CLI");
                assert_eq!(Cell::Restarted(decision_reason(decision)), live_cell(cond));
                return;
            }
            (Prompt::Refused(_), None) => panic!("{runtime_name} {cond:?} refused without a decision"),
            (_, None) => {
                run_result.unwrap_or_else(|error| panic!("{runtime_name} {cond:?}: {error}"));
                Cell::Unattached
            }
            (_, Some(decision)) => {
                run_result.unwrap_or_else(|error| panic!("{runtime_name} {cond:?}: {error}"));
                match decision {
                    ResumeDecision::Resumed => Cell::Resumed,
                    ResumeDecision::Restarted { reason } => Cell::Restarted(reason),
                }
            }
        };
        assert_eq!(cell, live_cell(cond), "{runtime_name} x {cond:?}");
        let call = calls;
        let expected_calls = if cond == Cond::FirstTurn { 1 } else { 2 };
        assert_eq!(call, expected_calls, "{runtime_name} {cond:?} call count");
        let input = $fixture.read(call, "input");
        let args = $fixture.read(call, "args");
        assert_prompt(prompt, &input, &args, cli.resume_flag());
    }};
}

#[cfg(unix)]
fn decision_reason(decision: ResumeDecision) -> R {
    match decision {
        ResumeDecision::Resumed => panic!("refused explore resumed"),
        ResumeDecision::Restarted { reason } => reason,
    }
}

#[cfg(unix)]
async fn probe(cli: Cli, cond: Cond) {
    match cli {
        Cli::Codex => {
            let mut fixture = crate::runtime::codex::native_resume_tests::Fixture::new().await;
            execute_case!(cli, cond, fixture);
        }
        Cli::Grok => {
            let mut fixture = crate::runtime::grok::native_resume_tests::Fixture::new().await;
            execute_case!(cli, cond, fixture);
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn native_resume_matrix_token_saving_sends_only_the_new_turn() {
    for cli in [Cli::Codex, Cli::Grok] {
        for cond in CONDITIONS {
            probe(cli, cond).await;
        }
    }
}
