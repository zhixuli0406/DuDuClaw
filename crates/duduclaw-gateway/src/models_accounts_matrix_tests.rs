//! X-P1: role × employee kind × dispatch path × cap state.
//! Tier decisions go through the entry each path actually calls.
//! Model edits go through the live `agents.update` Owner check.

use std::path::Path;

use duduclaw_auth::model_tier_caps::CapScope;
use duduclaw_auth::{AccessLevel, UserContext, UserDb, UserRole};
use duduclaw_core::types::TeamGateMode;

use crate::model_tier::{TierRefusal, TierSite};
use crate::team_composer::{FrozenRole, FrozenTeamSpec, FROZEN_TEAM_SPEC_SCHEMA};

const AGENT: &str = "worker";
const BASIC: &str = "claude-haiku-4-5";
const ADVANCED: &str = "claude-sonnet-4-6";
const CONFIG: &str = r#"
[model_tiers]
levels = [{id = "basic", label = "基本"}, {id = "standard", label = "標準"}, {id = "advanced", label = "進階"}]
[model_tiers.assign]
"claude-haiku-4-5" = "basic"
"claude-sonnet-4-6" = "advanced"
"gpt-5.4" = "advanced"
"grok-4.7" = "advanced"
"grok-4.1-fast" = "basic"
"#;
const TIER_SECTION_UNREADABLE: &str = "model_tiers = false\n";

#[derive(Clone, Copy, Debug)]
enum Actor {
    Admin,
    Manager,
    OwnerMember,
    Operator,
    MemberApiKey,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Company,
    Avatar,
    SelfCreated,
}

#[derive(Clone, Copy, Debug)]
enum PathKind {
    Primary,
    ThreeHop,
    Team,
    Background,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    NoCap,
    Within,
    Over,
    ConfigUnreadable,
    MissingDb,
    UnreadableDb,
}

#[derive(Clone, Copy, Debug)]
enum Expect {
    Allow,
    Code(&'static str),
    StoreUnreadable,
}

struct Home {
    db: Option<UserDb>,
    root: crate::fs_safe::GatewayTestHome,
}

impl Home {
    fn path(&self) -> &Path { self.root.path() }
}

fn prepare(kind: Kind, state: State) -> Home {
    let root = crate::fs_safe::gateway_private_test_home();
    let home = root.path();
    let config = match state {
        State::ConfigUnreadable | State::MissingDb => TIER_SECTION_UNREADABLE,
        _ => CONFIG,
    };
    std::fs::write(home.join("config.toml"), config).unwrap();
    let model = model_for(state);
    let dir = home.join("agents").join(AGENT);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("agent.toml"), format!(
        "[agent]\nname = \"worker\"\nstatus = \"active\"\n[runtime]\nprovider = \"claude\"\n[model]\npreferred = \"{model}\"\nutility = \"{model}\"\n",
    )).unwrap();
    if state == State::MissingDb {
        return Home { db: None, root };
    }
    if state == State::UnreadableDb {
        std::fs::write(home.join("users.db"), "not a database").unwrap();
        return Home { db: None, root };
    }
    let db = UserDb::new(&home.join("users.db")).unwrap();
    // UserDb::conn is crate-private to duduclaw-auth. A second connection writes
    // the rows the live dashboard read actually selects.
    {
        let conn = rusqlite::Connection::open(home.join("users.db")).unwrap();
        for (id, role) in [("admin", "admin"), ("manager", "manager"), ("member", "employee"), ("operator", "employee")] {
            conn.execute(
                "INSERT INTO users(id, email, display_name, password_hash, role, status, created_at, updated_at, must_change_password, credential_epoch)
                 VALUES(?1, ?2, ?1, 'unused-test-hash', ?3, 'active', 'now', 'now', 0, 0)",
                rusqlite::params![id, format!("{id}@test.invalid"), role],
            ).unwrap();
        }
        match kind {
            Kind::Company => {}
            Kind::Avatar => {
                conn.execute("UPDATE users SET avatar_agent_id = ?1 WHERE id = 'member'", [AGENT]).unwrap();
            }
            Kind::SelfCreated => {
                conn.execute(
                    "INSERT INTO member_self_created_agents(agent_name, owner_user_id, template_key, template_revision, created_at)
                     VALUES(?1, 'member', 'matrix', 1, 'now')",
                    [AGENT],
                ).unwrap();
            }
        }
    }
    db.bind_agent("operator", AGENT, AccessLevel::Operator).unwrap();
    if kind != Kind::Company {
        db.bind_agent("member", AGENT, AccessLevel::Owner).unwrap();
    }
    if matches!(state, State::Within | State::Over | State::ConfigUnreadable) {
        db.set_model_tier_cap(&UserContext::admin_fallback(), CapScope::User, "member", "basic", || Ok(())).unwrap();
    }
    Home { db: Some(db), root }
}

fn model_for(state: State) -> &'static str {
    match state {
        State::Within | State::ConfigUnreadable | State::UnreadableDb => BASIC,
        State::NoCap | State::Over | State::MissingDb => ADVANCED,
    }
}

fn expect_gate(kind: Kind, state: State) -> Expect {
    match state {
        State::NoCap | State::Within | State::MissingDb => Expect::Allow,
        State::UnreadableDb => Expect::StoreUnreadable,
        // A cap on someone who is not an Owner does not apply to a company employee.
        State::Over => if kind == Kind::Company { Expect::Allow } else { Expect::Code("model_tier_exceeded") },
        State::ConfigUnreadable => {
            if kind == Kind::Company { Expect::Allow } else { Expect::Code("model_tier_config_unreadable") }
        }
    }
}

fn expect_edit(actor: Actor, kind: Kind, state: State) -> bool {
    match state {
        // No identity store: only the gateway admin token still resolves.
        State::MissingDb => matches!(actor, Actor::Admin),
        // A present but unreadable store cannot refresh a dashboard principal.
        State::UnreadableDb => false,
        _ => match actor {
            Actor::Admin => true,
            Actor::OwnerMember | Actor::MemberApiKey => kind != Kind::Company,
            Actor::Manager | Actor::Operator => false,
        },
    }
}

fn session(id: &str, role: UserRole, key: Option<&str>) -> UserContext {
    UserContext {
        origin: if key.is_some() {
            duduclaw_auth::acl::ContextOrigin::MemberKey
        } else {
            duduclaw_auth::acl::ContextOrigin::DashboardSession
        },
        member_key_id: key.map(str::to_owned),
        credential_epoch: 0,
        user_id: id.to_owned(),
        email: format!("{id}@test.invalid"),
        role,
        agent_access: Default::default(),
        must_change_password: false,
        team_access: Default::default(),
        acl_generation: 0,
    }
}

fn actors(state: State) -> Vec<(Actor, UserContext)> {
    let admin = if state == State::MissingDb {
        UserContext::admin_fallback()
    } else {
        session("admin", UserRole::Admin, None)
    };
    vec![
        (Actor::Admin, admin),
        (Actor::Manager, session("manager", UserRole::Manager, None)),
        (Actor::OwnerMember, session("member", UserRole::Employee, None)),
        (Actor::Operator, session("operator", UserRole::Employee, None)),
        (Actor::MemberApiKey, session("member", UserRole::Employee, Some("member-key"))),
    ]
}

fn matches_expect(actual: Option<&str>, expect: Expect) -> bool {
    match expect {
        Expect::Allow => actual.is_none(),
        Expect::Code(code) => actual == Some(code),
        Expect::StoreUnreadable => matches!(
            actual,
            Some("model_tier_caps_unreadable" | "model_tier_authority_recovery_required")
        ),
    }
}

fn refusal_code(result: Result<(), TierRefusal>) -> Option<&'static str> {
    result.err().map(|error| error.code())
}

fn team_spec(model: &str) -> FrozenTeamSpec {
    let role = |family: &str| FrozenRole {
        runtime: "claude".into(),
        model: Some(model.to_owned()),
        effort: None,
        family: family.into(),
    };
    FrozenTeamSpec {
        schema: FROZEN_TEAM_SPEC_SCHEMA,
        frozen_at: "2026-12-10T00:00:00Z".into(),
        gate: TeamGateMode::Auto,
        executor_fanout: 1,
        planner: Some(role("planner")),
        executor: role("executor"),
        verifier: role("verifier"),
        utility: None,
    }
}

fn path_code(home: &Path, path: PathKind, model: &str) -> Option<String> {
    match path {
        PathKind::Primary => match crate::entry_gate::check_task_assignee(home, AGENT) {
            Ok(()) => None,
            Err(crate::entry_gate::EntryRefusal::ModelTier(error)) => Some(error.code().to_owned()),
            Err(other) => panic!("primary entry refused outside the tier gate: {other:?}"),
        },
        PathKind::ThreeHop => {
            let mut seen = None;
            for hop in 1u8..=3 {
                let code = refusal_code(
                    crate::model_tier::require(home, Some(AGENT), model, TierSite::FallbackHop(hop))
                        .and_then(|permit| permit.revalidate()),
                );
                if hop == 1 {
                    seen = code;
                } else {
                    assert_eq!(seen, code, "fallback hop {hop} disagreed");
                }
            }
            seen.map(str::to_owned)
        }
        PathKind::Team => {
            refusal_code(crate::team_composer::check_team_tiers(home, AGENT, &team_spec(model)))
                .map(str::to_owned)
        }
        PathKind::Background => {
            let dir = home.join("agents").join(AGENT);
            let resolved = crate::runtime_config::resolve_utility(home, Some(&dir));
            assert_eq!(resolved.model, model, "background job checked a different utility model");
            refusal_code(
                crate::model_tier::require(home, Some(AGENT), &resolved.model, TierSite::Utility)
                    .and_then(|permit| permit.revalidate()),
            ).map(str::to_owned)
        }
    }
}

/// `agents.update` requires a live Owner binding. Admins pass that check.
/// A member key may send `preferred` only after the same binding check.
fn may_edit_model(home: &Path, actor: &UserContext) -> bool {
    if crate::agent_files::flow::require_live_agent_access(home, actor, AGENT, AccessLevel::Owner).is_err() {
        return false;
    }
    if actor.member_key_id.is_some() {
        let params = serde_json::json!({"agent_id": AGENT, "preferred": BASIC});
        return crate::handlers::member_contract::member_key_agent_update_params(&params).is_ok();
    }
    true
}

#[test]
fn models_accounts_cross_card_matrix() {
    for kind in [Kind::Company, Kind::Avatar, Kind::SelfCreated] {
        for state in [
            State::NoCap, State::Within, State::Over, State::ConfigUnreadable,
            State::MissingDb, State::UnreadableDb,
        ] {
            let home = prepare(kind, state);
            let expect = expect_gate(kind, state);
            let model = model_for(state);
            for path in [PathKind::Primary, PathKind::ThreeHop, PathKind::Team, PathKind::Background] {
                let actual = path_code(home.path(), path, model);
                assert!(
                    matches_expect(actual.as_deref(), expect),
                    "{kind:?} {path:?} {state:?}: gate {actual:?}, expected {expect:?}",
                );
            }
            for (actor, ctx) in actors(state) {
                assert_eq!(
                    may_edit_model(home.path(), &ctx),
                    expect_edit(actor, kind, state),
                    "{actor:?} {kind:?} {state:?}: model edit permission",
                );
            }
            if state == State::MissingDb {
                assert!(!home.path().join("users.db").exists(), "missing users.db must stay missing");
            }
        }
    }
}

fn context(home: &Path, model: &str) -> crate::runtime::RuntimeContext {
    crate::runtime::RuntimeContext {
        native: None,
        agent_dir: Some(home.join("agents").join(AGENT)),
        home_dir: home.to_owned(),
        agent_id: AGENT.into(),
        model: model.into(),
        system_prompt: String::new(),
        max_tokens: 16,
        preferred_provider: None,
        conversation_history: Vec::new(),
        capabilities: None,
        account_pool: Vec::new(),
        effort: None,
        effort_by_runtime: Default::default(),
        explicit_effort: false,
        default_effort: None,
        allow_cross_family_failover: true,
    }
}

struct Recorder {
    calls: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    fail: bool,
}

#[async_trait::async_trait]
impl crate::runtime::AgentRuntime for Recorder {
    fn name(&self) -> &str { "matrix" }
    async fn is_available(&self) -> bool { true }
    async fn execute_prepared(
        &self,
        _: &crate::session_notice::PreparedPrompt,
        ctx: &crate::runtime::RuntimeContext,
    ) -> Result<crate::runtime::RuntimeResponse, String> {
        self.calls.lock().unwrap().push(ctx.model.clone());
        if self.fail {
            return Err("503 overloaded".into());
        }
        Ok(crate::runtime::RuntimeResponse {
            content: "allowed".into(),
            model_used: ctx.model.clone(),
            runtime_name: "matrix".into(),
            ..Default::default()
        })
    }
}

fn registry(calls: &std::sync::Arc<std::sync::Mutex<Vec<String>>>, claude_fails: bool) -> crate::runtime::RuntimeRegistry {
    use crate::runtime::RuntimeType;
    let mut map = std::collections::HashMap::new();
    map.insert(RuntimeType::Claude, Box::new(Recorder { calls: calls.clone(), fail: claude_fails }) as Box<dyn crate::runtime::AgentRuntime>);
    map.insert(RuntimeType::Codex, Box::new(Recorder { calls: calls.clone(), fail: false }));
    map.insert(RuntimeType::Grok, Box::new(Recorder { calls: calls.clone(), fail: false }));
    crate::runtime::RuntimeRegistry::with_runtimes(map)
}

fn chain_code(failure: &crate::failover::RuntimeDispatchFailure) -> Option<&str> {
    // A primary-model refusal is stored on the preflight, before any hop runs.
    failure.preflight.as_ref()
        .and_then(|preflight| crate::entry_gate::background_refusal_code(&preflight.error))
}

#[tokio::test]
async fn three_hop_failover_skips_over_cap_and_runs_within_cap() {
    use crate::runtime::RuntimeType;
    let home = prepare(Kind::Avatar, State::Within);
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    // Codex's discovered default is also over the basic cap, so hop 1 cannot run.
    let cache = crate::runtime_models::RuntimeModelsCache {
        fetched_at: chrono::Utc::now().to_rfc3339(),
        providers: [(
            "codex".into(),
            crate::runtime_models::ProviderModels {
                source: crate::runtime_models::DiscoverySource::CliCatalog,
                fetched_at: chrono::Utc::now().to_rfc3339(),
                models: vec![crate::runtime_models::RuntimeModel {
                    id: "gpt-5.4".into(),
                    label: "GPT".into(),
                    provider: "codex".into(),
                    priority: Some(1),
                    reasoning_levels: vec![],
                    default_reasoning_level: None,
                }],
            },
        )].into_iter().collect(),
    };
    crate::runtime_models::save_cache(home.path(), &cache).await.unwrap();
    let response = crate::failover::FailoverManager::new(1).execute_with_failover_detailed(
        &registry(&calls, true),
        &RuntimeType::Claude,
        &[RuntimeType::Codex, RuntimeType::OpenAiCompat, RuntimeType::Grok],
        "hi",
        &context(home.path(), BASIC),
        &["gpt-5.4".into(), "grok-4.7".into(), "grok-4.1-fast".into()],
    ).await.unwrap();
    assert_eq!(response.model_used, "grok-4.1-fast");
    assert_eq!(*calls.lock().unwrap(), [BASIC, "grok-4.1-fast"]);

    let over = prepare(Kind::Avatar, State::Over);
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let failure = crate::failover::FailoverManager::new(1).execute_with_failover_detailed(
        &registry(&calls, true),
        &RuntimeType::Claude,
        &[RuntimeType::Codex, RuntimeType::Grok, RuntimeType::OpenAiCompat],
        "hi",
        &context(over.path(), ADVANCED),
        &["grok-4.1-fast".into()],
    ).await.unwrap_err();
    assert_eq!(chain_code(&failure), Some("model_tier_exceeded"));
    assert!(calls.lock().unwrap().is_empty(), "an over-cap primary must not enter fallback");

    let broken = prepare(Kind::SelfCreated, State::ConfigUnreadable);
    let failure = crate::failover::FailoverManager::new(1).execute_with_failover_detailed(
        &registry(&std::sync::Arc::new(std::sync::Mutex::new(Vec::new())), true),
        &RuntimeType::Claude,
        &[RuntimeType::Grok, RuntimeType::Codex, RuntimeType::OpenAiCompat],
        "hi",
        &context(broken.path(), BASIC),
        &["grok-4.1-fast".into()],
    ).await.unwrap_err();
    assert_eq!(chain_code(&failure), Some("model_tier_config_unreadable"));

    let company = prepare(Kind::Company, State::Over);
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    crate::failover::FailoverManager::new(1).execute_with_failover_detailed(
        &registry(&calls, false),
        &RuntimeType::Claude,
        &[RuntimeType::Grok, RuntimeType::Codex, RuntimeType::OpenAiCompat],
        "hi",
        &context(company.path(), ADVANCED),
        &[],
    ).await.unwrap();
    assert_eq!(*calls.lock().unwrap(), [ADVANCED]);

    let missing = prepare(Kind::Avatar, State::MissingDb);
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    crate::failover::FailoverManager::new(1).execute_with_failover_detailed(
        &registry(&calls, false),
        &RuntimeType::Claude,
        &[RuntimeType::Grok, RuntimeType::Codex, RuntimeType::OpenAiCompat],
        "hi",
        &context(missing.path(), ADVANCED),
        &[],
    ).await.unwrap();
    assert_eq!(*calls.lock().unwrap(), [ADVANCED]);
    assert!(!missing.path().join("users.db").exists());
}

#[tokio::test]
async fn background_utility_entry_refuses_with_tier_code() {
    for (kind, state, code) in [
        (Kind::Avatar, State::Over, "model_tier_exceeded"),
        (Kind::SelfCreated, State::ConfigUnreadable, "model_tier_config_unreadable"),
    ] {
        let home = prepare(kind, state);
        let dir = home.path().join("agents").join(AGENT);
        let error = crate::runtime_dispatch::with_utility_context(
            home.path(),
            crate::runtime_dispatch::UtilityContext::HumanInteractive,
            crate::runtime_dispatch::run_utility_prompt(home.path(), Some(&dir), AGENT, "", "hi", 16),
        ).await.unwrap_err();
        assert_eq!(crate::entry_gate::background_refusal_code(&error), Some(code), "{kind:?} {state:?} {error}");
    }
}
