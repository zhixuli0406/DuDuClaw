use super::*;
use std::{future::Future, pin::Pin, sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}}};
use serde_json::json;
use duduclaw_isolation::{bounded::{List, Text}, capability::{CapabilityId, CapabilityRecord,
    EmployeeBinding, Lane, Principal as RunPrincipal, ResourceGrant}, ids::{EmployeeId, RunId, Sha256Digest}};
use duduclaw_mcp_boundary::{RequestContext, VerificationError, resources::ResourceRoots};
use duduclaw_gateway::{isolation_egress::{RunTurnIdentity, RunTurnResolver}, owner_ask::route::{Backend, ResolvedTurn}};
use crate::mcp_isolation::{ISOLATED_CALL, IsolatedCall};

#[derive(Default)]
pub(crate) struct TestBackend {
    pub enabled: AtomicBool,
    pub fail_ask: AtomicBool,
    pub asks: Mutex<Vec<AskArguments>>,
}
impl Backend for TestBackend {
    fn available(&self, _: &ResolvedTurn) -> bool { self.enabled.load(Ordering::SeqCst) }
    fn ask<'a>(&'a self, _: ResolvedTurn, args: AskArguments)
        -> Pin<Box<dyn Future<Output = Result<String, ()>> + Send + 'a>> {
        Box::pin(async move {
            self.asks.lock().unwrap().push(args);
            if self.fail_ask.load(Ordering::SeqCst) { Err(()) } else { Ok("ask-1".into()) }
        })
    }
}

pub(crate) struct Server { pub backend: Arc<TestBackend>, task: tokio::task::JoinHandle<()> }
impl Drop for Server { fn drop(&mut self) { self.task.abort(); } }

pub(crate) async fn serve(home: &Path, agent: &str) -> Server {
    let dir = home.join("agents").join(agent);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("agent.toml"), format!(
        "[agent]\nname='{agent}'\nstatus='active'\nrole='specialist'\n[capabilities]\nallowed_tools=['mcp__duduclaw__*']\n")).unwrap();
    duduclaw_core::ensure_identity_key(home).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    duduclaw_gateway::mcp_internal_key::ensure_internal_mcp_key_for_gateway(home, addr, true, None).unwrap();
    let config_path = home.join("config.toml");
    let mut config: toml::Value = std::fs::read_to_string(&config_path).unwrap().parse().unwrap();
    config.as_table_mut().unwrap().insert("gateway".into(), toml::Value::Table(
        [("port".into(), toml::Value::Integer(addr.port().into()))].into_iter().collect()));
    std::fs::write(config_path, toml::to_string(&config).unwrap()).unwrap();
    let backend = Arc::new(TestBackend::default());
    backend.enabled.store(true, Ordering::SeqCst);
    let app = duduclaw_gateway::owner_ask::route::router_with_backend(home.into(), Some(backend.clone()));
    let task = tokio::spawn(async move {
        axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });
    Server { backend, task }
}

struct LiveAuthority;
impl duduclaw_isolation::capability::LiveRequestVerifier for LiveAuthority {
    fn verify_live(&self, _: &CapabilityRecord, _: u64) -> Result<(), VerificationError> { Ok(()) }
}
struct Resolver(String);
impl RunTurnResolver for Resolver {
    fn resolve(&self, _: &RequestContext) -> Result<RunTurnIdentity, VerificationError> {
        // No session linkage is needed for the owner-ask conversation turn.
        Ok(RunTurnIdentity { turn: self.0.clone(), approval_session: None })
    }
}

pub(crate) async fn in_turn<F: Future>(home: &Path, agent: &str, turn: &str, task: Option<&str>, future: F) -> F::Output {
    let employee = EmployeeId([2; 16]);
    let mut resources = vec![ResourceGrant::Employee { id: employee }];
    if let Some(task) = task { resources.push(ResourceGrant::Task { id: Text::new(task.into()).unwrap() }); }
    let context = RequestContext::with_live_verifier(CapabilityRecord {
        id: CapabilityId(Sha256Digest([1; 32])), employee, run: RunId([3; 16]),
        task: task.map(|task| Text::new(task.into()).unwrap()),
        principal: RunPrincipal::Human { user_id: Text::new("owner".into()).unwrap(), generation: 1 },
        employee_binding: EmployeeBinding::Personal(Text::new("owner".into()).unwrap()), lane: Lane::Explore,
        tools: List::new(["ask_owner", "goal_ask", "plan_get"].iter().map(|name| Text::new((*name).into()).unwrap()).collect()).unwrap(),
        resources: List::new(resources).unwrap(), policy_revision: 1, gateway_epoch: [4; 16],
        issued_at: 1, not_before: 1, expires_at: u64::MAX, nonce: [5; 32], jti: [6; 16],
    }, Arc::new(LiveAuthority));
    let roots = Arc::new(ResourceRoots::default());
    // Task-backed read tools need both a signed resource grant and the host
    // service adapter; an allowlist and Admin scope alone do not list them.
    let services = task.map(|_| {
        let record = context.record();
        let mut bindings = duduclaw_mcp_boundary::bindings::BindingStore::new(
            rusqlite::Connection::open_in_memory().unwrap()).unwrap();
        bindings.register_principal(&record.principal).unwrap();
        bindings.create_employee(employee, &record.employee_binding).unwrap();
        let resolver = Arc::new(duduclaw_gateway::isolation_resources::GatewayResourceResolver::new(
            home.into(), employee, agent.into(), Arc::new(Mutex::new(bindings))).unwrap());
        Arc::new(crate::mcp_isolation_resources::GatewayResourceToolService::new(
            home.into(), agent.into(), roots.clone(), resolver, None))
            as Arc<dyn crate::mcp_isolation::ResourceToolService>
    });
    let call = Arc::new(IsolatedCall { home: home.into(), agent: agent.into(), context: context.clone(),
        roots, parser: None, services, worker: None,
        execution: None, forks: None, record_resolver: None });
    duduclaw_gateway::isolation_egress::scope(home, agent, &context, Some(Arc::new(Resolver(turn.into()))),
        ISOLATED_CALL.scope(call, future)).await.unwrap()
}

pub(crate) async fn register_turn(agent: &str, turn: &str, private: bool) -> duduclaw_gateway::turn_context::TurnGuard {
    use duduclaw_knowledge::requester::RequesterIdentity;
    let chat = if private { "42" } else { "-99" };
    let session = format!("telegram:{chat}#agent:{agent}");
    duduclaw_gateway::knowledge::turn_requesters::CURRENT_REQUESTER.scope(RequesterIdentity::ChannelUser {
        channel: "telegram".into(), chat: chat.into(), sender: "42".into(),
        user_id: Some("owner".into()), attested_private: false,
    }, duduclaw_memory::feedback::CURRENT_SESSION_ID.scope(Some(session.clone()), async {
        duduclaw_gateway::turn_context::register(agent, turn, &session).unwrap()
    })).await
}

pub(crate) fn principal() -> crate::mcp_auth::Principal {
    crate::mcp_auth::Principal { client_id: duduclaw_gateway::mcp_internal_key::INTERNAL_CLIENT_ID.into(),
        scopes: [duduclaw_core::mcp_tool_scope::Scope::Admin].into_iter().collect(),
        is_external: false, created_at: chrono::Utc::now() }
}
async fn listed(home: &Path, agent: &str) -> bool {
    super::super::visible_tools_for_principal(&principal(), home, agent, true,
        &duduclaw_core::ProcessLane::Explore, None).await.iter().any(|t| t.name == "ask_owner")
}
fn valid_args() -> Value { json!({"question":"採用哪一個？","options":["甲","乙"],"default_option":1}) }

#[tokio::test]
async fn ask_owner_listed_iff_route_eligible() {
    for (private, enabled, expected) in [(true, true, true), (false, true, false), (true, false, false)] {
        let home = tempfile::tempdir().unwrap();
        let agent = format!("ask-{}", uuid::Uuid::new_v4().simple());
        let server = serve(home.path(), &agent).await;
        server.backend.enabled.store(enabled, Ordering::SeqCst);
        let _turn = register_turn(&agent, "turn", private).await;
        in_turn(home.path(), &agent, "turn", None, async {
            assert_eq!(listed(home.path(), &agent).await, expected);
            assert_eq!(allowed(home.path(), &agent).await, expected);
            let out = handle(&valid_args(), home.path(), RecordActor::Agent(&agent)).await;
            assert_eq!(out["isError"] != true, expected, "{out}");
            assert_eq!(server.backend.asks.lock().unwrap().len(), usize::from(expected));
            // Reserving an ask pauses the turn before admission, even if the
            // eventual eligibility check refuses submission.
            assert!(round_paused(home.path(), &agent).await);
            assert!(!listed(home.path(), &agent).await);
        }).await;
    }
}

#[tokio::test]
async fn ask_owner_hidden_when_route_unreachable() {
    let home = tempfile::tempdir().unwrap();
    let server = serve(home.path(), "ask-offline").await;
    server.task.abort();
    // Wait for listener destruction, avoiding a transient successful query.
    while !server.task.is_finished() { tokio::task::yield_now().await; }
    let _turn = register_turn("ask-offline", "turn", true).await;
    in_turn(home.path(), "ask-offline", "turn", None, async {
        assert!(!listed(home.path(), "ask-offline").await);
        assert!(!allowed(home.path(), "ask-offline").await);
        assert!(!round_paused(home.path(), "ask-offline").await);
        assert_eq!(handle(&valid_args(), home.path(), RecordActor::Agent("ask-offline")).await["isError"], true);
        assert!(round_paused(home.path(), "ask-offline").await);
        let tools = super::super::visible_tools_for_principal(&principal(), home.path(), "ask-offline", true,
            &duduclaw_core::ProcessLane::Explore, None).await;
        assert!(tools.is_empty());
    }).await;
}

#[tokio::test]
async fn pause_gate_does_not_apply_to_unknown_or_unlinked_turns() {
    let home = tempfile::tempdir().unwrap();
    let _server = serve(home.path(), "ask-no-turn").await;
    // A signed task grant does not create the task. The independent goal-ask
    // pause gate fails closed on a missing task, in both listing and dispatch.
    let store = duduclaw_gateway::task_store::TaskStore::open(home.path()).unwrap();
    let mut task = duduclaw_gateway::task_store::TaskRow::new("plan:pause-gate".into(), "pause gate".into(),
        "work".into(), "medium".into(), "ask-no-turn".into(), "owner".into());
    task.status = "in_progress".into();
    store.insert_task(&task).await.unwrap();
    for turn in ["unknown-turn", "isolated-run-03030303030303030303030303030303"] {
        in_turn(home.path(), "ask-no-turn", turn, Some("plan:pause-gate"), async {
            assert!(crate::mcp_isolation::tool_allowed("plan_get", &principal()));
            assert!(!super::super::goal_ask::round_paused(home.path()).await);
            assert!(!round_paused(home.path(), "ask-no-turn").await);
            assert!(!allowed(home.path(), "ask-no-turn").await);
            assert!(!listed(home.path(), "ask-no-turn").await);
            let tools = super::super::visible_tools_for_principal(&principal(), home.path(), "ask-no-turn", true,
                &duduclaw_core::ProcessLane::Explore, None).await;
            assert!(tools.iter().any(|tool| tool.name == "plan_get"));
        }).await;
    }
}

#[tokio::test]
async fn ask_attempt_stays_paused_during_outage_only_for_its_turn() {
    for fail in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let agent = format!("ask-{}", uuid::Uuid::new_v4().simple());
        let server = serve(home.path(), &agent).await;
        server.backend.fail_ask.store(fail, Ordering::SeqCst);
        let _turn = register_turn(&agent, "asked-turn", true).await;
        let _other = register_turn(&agent, "other-turn", true).await;
        in_turn(home.path(), &agent, "asked-turn", None, async {
            let out = handle(&valid_args(), home.path(), RecordActor::Agent(&agent)).await;
            assert_eq!(out["isError"] == true, fail, "{out}");
            assert_eq!(server.backend.asks.lock().unwrap().len(), 1);
        }).await;
        server.task.abort();
        while !server.task.is_finished() { tokio::task::yield_now().await; }
        // Discard process memory as a fresh MCP process would. The durable
        // attempt still closes this turn when the signed route is unavailable.
        attempts().lock().unwrap().remove(&TurnKey {
            home: home.path().into(), agent: agent.clone(), turn: "asked-turn".into(),
        });
        in_turn(home.path(), &agent, "asked-turn", None, async {
            assert!(round_paused(home.path(), &agent).await);
            assert!(!allowed(home.path(), &agent).await);
            assert!(!listed(home.path(), &agent).await);
        }).await;
        in_turn(home.path(), &agent, "other-turn", None, async {
            assert!(!round_paused(home.path(), &agent).await);
            assert!(!allowed(home.path(), &agent).await);
        }).await;
    }
}

#[tokio::test]
async fn pause_gate_observes_asks_from_another_client() {
    let home = tempfile::tempdir().unwrap();
    let agent = format!("ask-{}", uuid::Uuid::new_v4().simple());
    let _server = serve(home.path(), &agent).await;
    let _turn = register_turn(&agent, "shared-turn", true).await;
    in_turn(home.path(), &agent, "shared-turn", None, async {
        // Submit without the local handler/latch, as another MCP process would.
        let out = query(home.path(), &agent, Operation::Ask, Some(arguments(&valid_args()).unwrap())).await.unwrap();
        assert_eq!(out["paused"], true);
        assert!(!attempted(&turn_key(home.path(), &agent).unwrap()));
        assert!(round_paused(home.path(), &agent).await);
        assert!(!listed(home.path(), &agent).await);
    }).await;
}

#[test]
fn ask_owner_rejects_approval_id_argument() {
    let mut args = valid_args();
    args["approval_id"] = json!("approval-1");
    assert!(arguments(&args).is_err());
    for field in ["owner_user_id", "turn_id", "session_id", "agent_id"] {
        let mut args = valid_args(); args[field] = json!("forged");
        assert!(arguments(&args).is_err());
    }
}

#[test]
fn ask_owner_schema_and_unicode_bounds() {
    let tool = duduclaw_core::mcp_tool_defs::tools().find(|t| t.name == "ask_owner").unwrap();
    let schema = duduclaw_core::mcp_tool_defs::build_tool_schema(tool);
    assert_eq!(schema["inputSchema"]["additionalProperties"], false);
    assert_eq!(schema["inputSchema"]["properties"]["options"]["minItems"], 2);
    assert_eq!(schema["inputSchema"]["properties"]["options"]["maxItems"], 4);
    assert_eq!(duduclaw_core::tool_effect::effect_of_builtin("ask_owner"), Some(duduclaw_core::tool_effect::ToolEffect::Draft));
    assert_eq!(duduclaw_core::tool_effect::reads_private("ask_owner"), Some(false));
    assert_eq!(duduclaw_core::mcp_tool_scope::tool_requires_scope("ask_owner"), Some(duduclaw_core::mcp_tool_scope::Scope::Admin));
    let mut args = valid_args(); args["question"] = json!("問".repeat(1000));
    assert!(arguments(&args).is_ok());
    args["question"] = json!("問".repeat(1001)); assert!(arguments(&args).is_err());
    for patch in [json!({"default_option":2}), json!({"default_option":-1}), json!({"wait_mins":1.5}),
        json!({"options":["甲"]}), json!({"options":["甲","乙","丙","丁","戊"]}), json!({"question":" "})] {
        let mut args = valid_args(); args.as_object_mut().unwrap().extend(patch.as_object().unwrap().clone());
        assert!(arguments(&args).is_err(), "{args}");
    }
}

#[test]
fn ask_owner_response_requires_bound_signature() {
    let bytes = br#"{"ok":true,"eligible":true,"paused":false}"#;
    let signature = duduclaw_core::internal_request_signature(b"key", "bot", "token", RESPONSE_DOMAIN, "nonce", bytes);
    assert!(interpret("key", "bot", "token", "nonce", bytes, &signature).is_ok());
    assert!(interpret("key", "other", "token", "nonce", bytes, &signature).is_err());
    assert!(interpret("key", "bot", "token", "old-nonce", bytes, &signature).is_err());
    assert!(interpret("key", "bot", "token", "nonce", br#"{"paused":false}"#, &signature).is_err());
}

#[test]
fn goal_ask_description_has_deprecated_prefix() {
    let tool = duduclaw_core::mcp_tool_defs::tools().find(|t| t.name == "goal_ask").unwrap();
    assert!(tool.description.starts_with("[deprecated → ask_owner]"));
    assert!(tool.description.len() <= 200);
}

#[tokio::test]
async fn removed_marker_still_blocks_tools_with_no_process_latch_or_gateway() {
    let home = tempfile::tempdir().unwrap();
    let agent = format!("ask-{}", uuid::Uuid::new_v4().simple());
    let server = serve(home.path(), &agent).await;
    let _turn = register_turn(&agent, "asked-turn", true).await;
    in_turn(home.path(), &agent, "asked-turn", None, async {
        assert_ne!(handle(&valid_args(), home.path(), RecordActor::Agent(&agent)).await["isError"], true);
    }).await;
    // Locate the one host-owned turn without duplicating its hash algorithm.
    let turn_dir = std::fs::read_dir(home.path().join("run/owner-ask").join(&agent))
        .unwrap().map(Result::unwrap).find(|entry| entry.file_type().unwrap().is_dir()).unwrap().path();
    std::fs::remove_file(turn_dir.join("attempted")).unwrap();
    attempts().lock().unwrap().remove(&TurnKey {
        home: home.path().into(), agent: agent.clone(), turn: "asked-turn".into(),
    });
    server.task.abort();
    while !server.task.is_finished() { tokio::task::yield_now().await; }
    in_turn(home.path(), &agent, "asked-turn", None, async {
        assert!(round_paused(home.path(), &agent).await);
        assert!(!allowed(home.path(), &agent).await);
        assert!(!listed(home.path(), &agent).await);
        // The sticky pause now refuses admission before a reader lease exists.
        let mut dispatched = false;
        assert!(with_dispatch_barrier(home.path(), &agent, "plan_get", async {
            dispatched = true;
        }).await.is_err());
        assert!(!dispatched);
    }).await;
}
