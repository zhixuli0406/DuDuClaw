use super::*;
use duduclaw_isolation::{bounded::{List, Text}, capability::{CapabilityId, CapabilityRecord,
    EmployeeBinding, Principal as RunPrincipal}, ids::{RunId, Sha256Digest}};
use duduclaw_mcp_boundary::server::Dispatcher;

#[path = "mcp_file_isolation_tests.rs"]
mod file_tests;

#[path = "mcp_files_h11_tests.rs"]
mod h11_file_tests;

#[path = "mcp_isolation_parity_tests.rs"]
mod parity_tests;

#[test]
fn isolated_schema_preserves_original_record_target_selectors() {
    let mut tool = json!({"name":"agent_status", "inputSchema":{"properties":{
        "agent_id":{"type":"string"},"principal":{"type":"string"}},"required":["agent_id"]}});
    project_tool_schema(&mut tool);
    assert_eq!(tool["inputSchema"]["required"], json!(["agent_id"]));
    assert!(tool["inputSchema"]["properties"].get("agent_id").is_some());
    assert!(check_tool_arguments("agent_status", &json!({"agent_id":"other"})).is_ok());
    assert!(check_tool_arguments("agent_status", &json!({"principal":"other"})).is_err());
    let mut code = json!({"name":"code_map", "inputSchema":{"properties":{
        "query":{"type":"string"},"root":{"type":"string"}},"required":["query"]}});
    project_tool_schema(&mut code);
    // HX5: synchronous in-run helper, no job selector.
    assert_eq!(code["inputSchema"]["required"], json!(["query", "workspace"]));
    assert!(code["inputSchema"].get("anyOf").is_none());
    assert!(code["inputSchema"]["properties"].get("root").is_none());
}

fn principal() -> Principal {
    Principal { client_id: duduclaw_gateway::mcp_internal_key::INTERNAL_CLIENT_ID.into(),
        scopes: [crate::mcp_auth::Scope::FilesRead].into_iter().collect(),
        is_external: false, created_at: chrono::Utc::now() }
}
struct TestLiveAuthority;
impl duduclaw_isolation::capability::LiveRequestVerifier for TestLiveAuthority {
    fn verify_live(&self, _: &CapabilityRecord, _: u64) -> Result<(), VerificationError> { Ok(()) }
}
fn live_context(mut record: CapabilityRecord) -> RequestContext {
    record.not_before = 1;
    record.expires_at = u64::MAX;
    RequestContext::with_live_verifier(record, Arc::new(TestLiveAuthority))
}
fn context() -> RequestContext {
    RequestContext::from_verified_record(CapabilityRecord {
        id: CapabilityId(Sha256Digest([1; 32])), employee: EmployeeId([2; 16]), run: RunId([3; 16]),
        task: None, principal: RunPrincipal::Human { user_id: Text::new("owner".into()).unwrap(), generation: 1 },
        employee_binding: EmployeeBinding::Personal(Text::new("owner".into()).unwrap()), lane: Lane::Explore,
        tools: List::new(vec![Text::new("file_read".into()).unwrap(), Text::new("code_map".into()).unwrap()]).unwrap(),
        resources: List::new(vec![ResourceGrant::Workspace { handle: Text::new("work".into()).unwrap() }]).unwrap(),
        policy_revision: 1, gateway_epoch: [4; 16], issued_at: 1, not_before: 1, expires_at: 2,
        nonce: [5; 32], jti: [6; 16],
    })
}
fn call() -> Arc<IsolatedCall> {
    Arc::new(IsolatedCall { forks: None, home: PathBuf::new(), execution: None, worker: None, record_resolver: None, context: context(), agent: "main".into(), roots: Arc::new(ResourceRoots::default()), parser: None, services: None })
}
fn adapter(home: &std::path::Path) -> IsolationDispatcher {
    std::fs::create_dir_all(home.join("agents/main")).unwrap();
    std::fs::write(home.join("agents/main/agent.toml"), "[agent]\nname = \"main\"\n").unwrap();
    IsolationDispatcher::new(home.to_owned(), EmployeeId([2; 16]), "main".into(),
        principal(), Arc::new(ResourceRoots::default())).unwrap()
}

#[tokio::test]
async fn isolated_identity_lane_and_scope_do_not_leak() {
    assert!(current().is_none());
    ISOLATED_CALL.scope(call(), async {
        assert_eq!(process_lane(), duduclaw_core::ProcessLane::Explore);
        assert!(crate::mcp::employee_process_from_env());
        let home = tempfile::tempdir().unwrap();
        assert_eq!(crate::mcp::resolve_audit_agent(home.path(), None, "wrong"), "main");
        let actor = crate::mcp::record_actor_for(home.path(), "gateway-internal", "main");
        assert_eq!(actor.agent(), Some("main"));
        let wrong = crate::mcp::record_actor_for(home.path(), "gateway-internal", "other");
        assert_eq!(wrong.agent(), Some(duduclaw_core::UNTRUSTED_AGENT_ID));
        assert!(tool_allowed("file_read", &principal()));
        assert!(!tool_allowed("code_map", &principal()));
        assert!(!tool_allowed("office_script", &principal()));
        let mut denied = principal();
        denied.scopes.clear();
        assert!(!tool_allowed("file_read", &denied));
    }).await;
    assert!(current().is_none());
}

#[tokio::test]
async fn isolated_adapter_rejects_forged_authority_and_employee_mismatch() {
    let home = tempfile::tempdir().unwrap();
    let adapter = adapter(home.path());
    for key in ["agent_id", "principal", "root", "cwd", "run_id", "employee_id"] {
        let mut args = json!({"workspace": "work", "path": "file.txt"});
        args[key] = json!("other");
        let result = adapter.dispatch(context(), "main", json!({"jsonrpc":"2.0", "id":1,
            "method":"tools/call", "params":{"name":"file_read", "arguments":args}})).await;
        assert!(result.is_err(), "{key}");
    }
    assert!(adapter.dispatch(context(), "other", json!({"jsonrpc":"2.0", "id":1,
        "method":"ping"})).await.is_err());
    let mut wrong = context().record().clone();
    wrong.employee = EmployeeId([9; 16]);
    assert!(adapter.dispatch(RequestContext::from_verified_record(wrong), "main",
        json!({"jsonrpc":"2.0", "id":1, "method":"ping"})).await.is_err());
}

#[tokio::test]
async fn isolated_list_and_call_refuse_unmigrated_tools() {
    let home = tempfile::tempdir().unwrap();
    let adapter = adapter(home.path());
    let listed = adapter.dispatch(context(), "main", json!({"jsonrpc":"2.0", "id":1,
        "method":"tools/list"})).await.unwrap().unwrap();
    let names = crate::mcp::advertised_tool_names(&listed);
    assert_eq!(names, vec!["file_read"]);
    assert!(names.iter().all(|name| name == "file_read"));
    for name in ["code_map", "office_script", "codrive_run", "unknown"] {
        let result = adapter.dispatch(context(), "main", json!({"jsonrpc":"2.0", "id":2,
            "method":"tools/call", "params":{"name":name,"arguments":{}}})).await.unwrap().unwrap();
        assert!(result.get("error").is_some(), "{name}");
        assert!(!names.iter().any(|listed| listed == name));
    }
}

#[tokio::test]
async fn isolated_file_read_never_falls_back_to_host_paths() {
    let home = tempfile::tempdir().unwrap();
    let secret = home.path().join("secret.txt");
    std::fs::write(&secret, "SHOULD_NOT_BE_READ").unwrap();
    ISOLATED_CALL.scope(call(), async {
        for path in [secret.to_string_lossy().into_owned(), "../secret.txt".into(), "secret.txt".into()] {
            let result = crate::mcp_files::handle_file_read(&json!({"workspace":"work", "path":path}), home.path(), "main");
            assert_eq!(result["isError"], true);
            assert!(!result.to_string().contains("SHOULD_NOT_BE_READ"));
        }
        let result = crate::mcp_files::handle_file_read(&json!({"workspace":"work", "path":"sheet.csv"}), home.path(), "main");
        assert_eq!(result["isError"], true);
    }).await;
}

#[tokio::test]
async fn isolated_constructor_preserves_scope_ceiling_and_rejects_external() {
    let home = tempfile::tempdir().unwrap();
    let adapter = adapter(home.path());
    assert_eq!(adapter.principal.scopes, principal().scopes);
    let mut external = principal();
    external.is_external = true;
    assert!(IsolationDispatcher::new(home.path().to_owned(), EmployeeId([2; 16]), "main".into(),
        external, Arc::new(ResourceRoots::default())).is_err());
    let mut wrong = principal();
    wrong.client_id = "other".into();
    assert!(IsolationDispatcher::new(home.path().to_owned(), EmployeeId([2; 16]), "main".into(),
        wrong, Arc::new(ResourceRoots::default())).is_err());
}

#[tokio::test]
async fn isolated_constructor_refuses_broken_redaction_config() {
    let home = tempfile::tempdir().unwrap();
    let _adapter = adapter(home.path());
    std::fs::write(home.path().join("config.toml"), "[redaction]\nenabled = \"bad\"\n").unwrap();
    assert!(IsolationDispatcher::new(home.path().to_owned(), EmployeeId([2; 16]), "main".into(),
        principal(), Arc::new(ResourceRoots::default())).is_err());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn isolated_file_read_uses_granted_fd_and_keeps_bounded_result() {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir_in("/dev/shm").unwrap();
    std::fs::write(work.path().join("note.txt"), "abcdef").unwrap();
    let mut roots = ResourceRoots::default();
    roots.insert("work".into(), EmployeeId([2; 16]), std::fs::File::open(work.path()).unwrap()).unwrap();
    let call = Arc::new(IsolatedCall { forks: None, home: PathBuf::new(), execution: None, worker: None, record_resolver: None, context: live_context(context().record().clone()), agent: "main".into(), roots: Arc::new(roots), parser: None, services: None });
    ISOLATED_CALL.scope(call, async {
        let value = crate::mcp_files::handle_file_read(
            &json!({"workspace":"work", "path":"note.txt", "max_bytes":3}), home.path(), "main");
        assert_ne!(value["isError"], true);
        let body: Value = serde_json::from_str(value["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["text"], "abc");
        assert_eq!(body["truncated"], true);
        let wrong = crate::mcp_files::handle_file_read(
            &json!({"workspace":"work", "path":"note.txt"}), home.path(), "other");
        assert_eq!(wrong["isError"], true);
    }).await;
}

#[tokio::test]
async fn isolated_denials_keep_existing_rate_limit_and_redacted_audit() {
    let home = tempfile::tempdir().unwrap();
    let adapter = adapter(home.path());
    let request = json!({"jsonrpc":"2.0", "id":1, "method":"tools/call",
        "params":{"name":"unknown", "arguments":{"data":"UNTRUSTED_SECRET_MARKER"}}});
    let denied = adapter.dispatch(context(), "main", request.clone()).await.unwrap().unwrap();
    assert_eq!(denied["error"]["code"], -32003);
    // Drain the shared legacy bucket without relying on wall-clock sleeps.
    while adapter.dispatcher.rate_limiter.check(&adapter.principal.client_id,
        crate::mcp_rate_limit::OpType::Read).is_ok() {}
    let limited = adapter.dispatch(context(), "main", request).await.unwrap().unwrap();
    assert_eq!(limited["error"]["code"], -32029);
    // The denial audit must not retain employee-controlled arguments.
    let audit = std::fs::read_to_string(home.path().join("tool_calls.jsonl")).unwrap();
    assert!(audit.contains("isolation_boundary"));
    assert!(!audit.contains("UNTRUSTED_SECRET_MARKER"));
}

#[test]
fn isolated_every_tool_def_has_exact_boundary_route_and_effect() {
    let mut seen = std::collections::BTreeSet::new();
    // CLI tools_def re-exports this dependency-neutral registry. Iterate the
    // actual ToolDefs, not a source-text count or a duplicated name fixture.
    for tool in crate::mcp::tools() {
        assert!(seen.insert(tool.name), "duplicate ToolDef: {}", tool.name);
        assert!(boundary_route(tool.name).is_some(), "missing route: {}", tool.name);
        assert!(duduclaw_core::tool_effect::effect_of_builtin(tool.name).is_some(),
            "missing effect: {}", tool.name);
    }
    assert!(!seen.is_empty());
    for policy in duduclaw_mcp_boundary::tool_policy::POLICIES {
        assert!(seen.contains(policy.name), "stale boundary route: {}", policy.name);
    }
    for name in ["unknown", "tasks_list_extra", "xmemory_search", "TASKS_LIST"] {
        assert_eq!(boundary_route(name), None);
    }
    for name in ["hardware_info", "model_search", "model_recommend"] {
        if cfg!(target_os = "linux") {
            assert!(matches!(boundary_route(name), Some(BoundaryRoute::GatewayHandler(_))));
        } else {
            let expected = if name == "hardware_info" { BoundaryRoute::Execution } else { BoundaryRoute::Resource };
            assert_eq!(boundary_route(name), Some(expected));
        }
    }
    for name in ["execute_program"] {
        assert_eq!(boundary_route(name), Some(BoundaryRoute::Execution));
    }
    for name in ["cost_recent", "cost_users", "wiki_read", "identity_resolve", "computer_session_start", "computer_workspace_write"] {
        assert!(matches!(boundary_route(name), Some(BoundaryRoute::Resource)));
    }
    assert!(matches!(boundary_route("google_status"), Some(BoundaryRoute::Resource)));
}

struct RecordProbe;
impl duduclaw_mcp_boundary::tool_policy::ResourceResolver for RecordProbe {
    fn resolve(&self, context: &RequestContext, _: &duduclaw_mcp_boundary::tool_policy::ToolPolicy,
        arguments: &Value) -> Result<Vec<ResourceGrant>, VerificationError> {
        let mut resources = vec![ResourceGrant::Employee { id: context.record().employee }];
        if let Some(task) = arguments.get("task_id").and_then(Value::as_str) {
            resources.push(ResourceGrant::Task { id: Text::new(task.to_string()).unwrap() });
        }
        Ok(resources)
    }
}

impl ResourceToolService for RecordProbe {
    fn supports(&self, name: &str) -> bool { legacy_resource_handler(name) }
    fn resolver(&self) -> &dyn duduclaw_mcp_boundary::tool_policy::ResourceResolver { self }
    fn check_handler_policy<'a>(&'a self, _: &'a duduclaw_mcp_boundary::tool_policy::AuthorizedToolCall)
        -> Pin<Box<dyn Future<Output = Result<(), VerificationError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
    fn execute<'a>(&'a self, _: duduclaw_mcp_boundary::tool_policy::AuthorizedToolCall)
        -> Pin<Box<dyn Future<Output = Result<Value, VerificationError>> + Send + 'a>> {
        Box::pin(async { Err(VerificationError::Unavailable) })
    }
}

#[tokio::test]
async fn isolated_records_enforce_explicit_run_grants_before_the_handler() {
    let home = tempfile::tempdir().unwrap();
    let mut record = context().record().clone();
    record.lane = Lane::Standard;
    record.tools = List::new(vec![Text::new("tasks_update".into()).unwrap()]).unwrap();
    record.resources = List::new(vec![ResourceGrant::Employee { id: record.employee },
        ResourceGrant::Task { id: Text::new("task-a".into()).unwrap() }]).unwrap();
    let call = Arc::new(IsolatedCall { forks: None, home: home.path().into(), context: live_context(record),
        agent: "main".into(), roots: Arc::new(ResourceRoots::default()), parser: None,
        services: Some(Arc::new(RecordProbe)), execution: None, worker: None, record_resolver: Some(Arc::new(RecordProbe)) });
    ISOLATED_CALL.scope(call, async {
        let allowed = authorize_gateway_handler(home.path(), "tasks_update", &json!({"task_id":"task-a"})).await.unwrap();
        assert_eq!(allowed.arguments()["task_id"], "task-a");
        assert!(authorize_gateway_handler(home.path(), "tasks_update", &json!({"task_id":"task-b"})).await.is_err());
        // The original handler still checks record ownership/delegation.
        let denied = dispatch_resource_tool(home.path(), "tasks_update", &json!({"principal":"operator"})).await.unwrap();
        assert_eq!(denied["isError"], true);
    }).await;
}

#[tokio::test]
async fn isolated_record_route_reuses_original_dispatch_and_handler() {
    let home = tempfile::tempdir().unwrap();
    let mut adapter = adapter(home.path());
    adapter.principal.scopes = [crate::mcp_auth::Scope::Admin].into_iter().collect();
    adapter = adapter.with_record_resolver(Arc::new(RecordProbe)).with_resource_services(Arc::new(RecordProbe));
    std::fs::write(home.path().join("agents/main/agent.toml"),
        "[agent]\nname = \"main\"\n[capabilities]\nallowed_tools = [\"mcp__duduclaw__*\"]\n").unwrap();
    let mut record = context().record().clone();
    record.tools = List::new(vec![Text::new("plan_start".into()).unwrap()]).unwrap();
    record.resources = List::new(vec![ResourceGrant::Employee { id: record.employee }]).unwrap();
    let request = json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
        "params":{"name":"plan_start","arguments":{"task":"isolation plan"}}});
    let response = adapter.dispatch(live_context(record.clone()), "main", request.clone()).await.unwrap().unwrap();
    assert!(response.get("error").is_none(), "{response}");
    let body: Value = serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["task"], "isolation plan");
    assert_eq!(body["clarify_first"], true);
    std::fs::write(home.path().join("agents/main/agent.toml"),
        "[agent]\nname = \"main\"\n[capabilities]\ndenied_tools = [\"plan_start\"]\n").unwrap();
    let response = adapter.dispatch(live_context(record), "main", request).await.unwrap().unwrap();
    assert!(response.get("error").is_some(), "{response}");
}

#[test]
fn isolated_round4_inventory_has_no_implicit_resource_fallback() {
    use crate::mcp_isolation_disposition::intentional_refusal;
    let tools: Vec<_> = crate::mcp::tools().collect();
    // v1.80 merge: +google_chat_spaces/google_chat_messages, Google connector route.
    // v1.81 main merge: +odoo_create/odoo_write (RM-120), Odoo connector route.
    // 141K-P5: +two person tools, intentionally refused for all employees.
    // Includes nine RM-131 Drive writes with explicit routes and intentional refusal.
    // RM-194: both admin settings tools are refused and hidden in protected mode.
    // RM-141: includes four Odoo write-back tools with connector routes.
    // 060-P10: includes goal_ask, routed to its authenticated goal-round handler.
    assert_eq!(tools.len(), 287, "review every new tool's isolation disposition");
    for tool in tools {
        if intentional_refusal(tool.name).is_some() { continue; }
        let route = boundary_route(tool.name).expect("exact route");
        if route == BoundaryRoute::Resource {
            assert!(legacy_resource_handler(tool.name)
                || duduclaw_gateway::isolation_connectors::provider_for_tool(tool.name).is_some(),
                "resource tool has neither production adapter nor intentional refusal: {}", tool.name);
        }
    }
}

#[tokio::test]
async fn isolated_round4_intentional_refusals_stay_hidden_with_grants() {
    use crate::mcp_isolation_disposition::intentional_refusal;
    for tool in crate::mcp::tools() {
        if let Some(reason) = intentional_refusal(tool.name) {
            let mut record = context().record().clone();
            record.tools = List::new(vec![Text::new(tool.name.into()).unwrap()]).unwrap();
            let mut resources = vec![ResourceGrant::Employee { id: record.employee }];
            if duduclaw_core::google_identity::is_drive_write_tool(tool.name) {
                assert_eq!(reason, crate::mcp_isolation_disposition::Refusal::DriveWriteUnavailable);
                resources.push(ResourceGrant::Connector {
                    account: Text::new("drive-account".into()).unwrap(),
                    binding: record.employee_binding.clone(),
                });
                assert_eq!(boundary_route(tool.name), Some(BoundaryRoute::Resource));
            }
            record.resources = List::new(resources).unwrap();
            let call = Arc::new(IsolatedCall { forks: None, home: PathBuf::new(), context: live_context(record),
                agent: "main".into(), roots: Arc::new(ResourceRoots::default()), parser: None,
                services: None, execution: None, worker: None, record_resolver: Some(Arc::new(RecordProbe)) });
            ISOLATED_CALL.scope(call, async {
                assert!(!tool_allowed(tool.name, &principal()), "{}", tool.name);
                let result = dispatch_resource_tool(std::path::Path::new(""), tool.name, &json!({})).await.unwrap();
                assert_eq!(result["isError"], true);
                assert_eq!(result["content"][0]["text"], reason.message());
            }).await;
        }
    }
}

#[test]
fn isolated_round4_boot_manifest_distinguishes_refusal_from_missing_factory() {
    use duduclaw_core::mcp_person_tools::PersonToolHost;
    let home = tempfile::tempdir().unwrap();
    let dispatcher = adapter(home.path());
    let manifest = dispatcher.service_manifest();
    assert_eq!(manifest.len(), 287);
    for tool in duduclaw_core::mcp_person_tools::PERSON_TOOLS {
        let without_provider = match tool.executes_in {
            PersonToolHost::Gateway => {
                ServiceState::IntentionalRefusal(
                    crate::mcp_isolation_disposition::Refusal::PersonalKeyRequired)
            }
            PersonToolHost::McpWithPersonalOdoo => {
                assert_eq!(boundary_route(tool.name), Some(BoundaryRoute::Resource), "{}", tool.name);
                assert_eq!(duduclaw_gateway::isolation_connectors::provider_for_tool(tool.name),
                    Some("odoo"), "{}", tool.name);
                ServiceState::MissingFactory
            }
        };
        assert_eq!(manifest.iter().find(|(name, _)| *name == tool.name).unwrap().1,
            without_provider, "{} without provider", tool.name);
    }
    #[cfg(target_os = "linux")]
    {
        // Reuse production resource-service wiring with discovery-only providers.
        let connected_home = tempfile::tempdir().unwrap();
        let (connected, _) = parity_tests::fixture(connected_home.path());
        let connected_manifest = connected.service_manifest();
        for tool in duduclaw_core::mcp_person_tools::PERSON_TOOLS {
            let with_provider = match tool.executes_in {
                PersonToolHost::Gateway => ServiceState::IntentionalRefusal(
                    crate::mcp_isolation_disposition::Refusal::PersonalKeyRequired),
                PersonToolHost::McpWithPersonalOdoo => ServiceState::Ready,
            };
            assert_eq!(connected_manifest.iter().find(|(name, _)| *name == tool.name).unwrap().1,
                with_provider, "{} with provider", tool.name);
        }
    }
    assert_eq!(manifest.iter().find(|(name, _)| *name == "file_read").unwrap().1, ServiceState::Ready);
    assert_eq!(manifest.iter().find(|(name, _)| *name == "execute_program").unwrap().1, ServiceState::MissingFactory);
    assert_eq!(manifest.iter().find(|(name, _)| *name == "transcribe_audio").unwrap().1, ServiceState::MissingFactory);
    assert!(matches!(manifest.iter().find(|(name, _)| *name == "os_power").unwrap().1,
        ServiceState::IntentionalRefusal(_)));
    assert!(dispatcher.require_complete_services().is_err());
}

#[tokio::test]
async fn isolated_admin_settings_are_refused_and_not_listed_even_with_admin_grants() {
    use crate::mcp_isolation_disposition::{Refusal, intentional_refusal};
    use duduclaw_core::tool_effect::{ToolEffect, effect_of_builtin};
    let home = tempfile::tempdir().unwrap();
    let manifest = adapter(home.path()).service_manifest();
    let mut admin = principal();
    admin.scopes = [crate::mcp_auth::Scope::Admin].into_iter().collect();
    for binding in [EmployeeBinding::Personal(Text::new("owner".into()).unwrap()),
        EmployeeBinding::Shared(Text::new("tenant".into()).unwrap())] {
        for (name, effect) in [("admin_settings_read", ToolEffect::Read),
            ("admin_settings_propose", ToolEffect::Admin)] {
            assert_eq!(boundary_route(name), Some(BoundaryRoute::Resource));
            assert_eq!(effect_of_builtin(name), Some(effect));
            assert_eq!(intentional_refusal(name), Some(Refusal::AdminSettingsUnavailable));
            assert_eq!(manifest.iter().find(|(tool, _)| *tool == name).unwrap().1,
                ServiceState::IntentionalRefusal(Refusal::AdminSettingsUnavailable));
            let mut record = context().record().clone();
            record.lane = Lane::Standard;
            record.employee_binding = binding.clone();
            record.tools = List::new(vec![Text::new(name.into()).unwrap()]).unwrap();
            record.resources = List::new(vec![ResourceGrant::Employee { id: record.employee }]).unwrap();
            let call = Arc::new(IsolatedCall { forks: None, home: home.path().into(), context: live_context(record),
                agent: "main".into(), roots: Arc::new(ResourceRoots::default()), parser: None,
                services: Some(Arc::new(RecordProbe)), execution: None, worker: None,
                record_resolver: Some(Arc::new(RecordProbe)) });
            ISOLATED_CALL.scope(call, async {
                // The shared tools/list predicate must refuse even an installed service.
                assert!(!tool_allowed(name, &admin), "{name}");
                let result = dispatch_resource_tool(home.path(), name, &json!({})).await.unwrap();
                assert_eq!(result["isError"], true, "{name}: {result}");
                assert_eq!(result["content"][0]["text"], Refusal::AdminSettingsUnavailable.message());
            }).await;
        }
    }
}

#[tokio::test]
async fn isolated_mail_read_preserves_original_employee_ownership_rule() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "[general]\ndefault_agent = \"main\"\n[mail]\nenabled = true\n").unwrap();
    let row: duduclaw_gateway::mail::MailRow = serde_json::from_value(json!({
        "kind":"received", "mail_id":"unowned", "at":"2026-11-05T00:00:00Z", "agent_id":"other",
        "from":"sender@example.com", "subject":"private", "body":"PRIVATE_UNOWNED_BODY", "source":"dropfolder"
    })).unwrap();
    duduclaw_gateway::mail::append_row(home.path(), &row);
    let isolated = Arc::new(IsolatedCall { forks: None, home: home.path().into(), context: context(), agent: "main".into(),
        roots: Arc::new(ResourceRoots::default()), parser: None, services: None,
        execution: None, worker: None, record_resolver: None });
    ISOLATED_CALL.scope(isolated, async {
        let result = crate::mcp::handle_mail_read(&json!({"mail_id":"unowned"}), home.path(), "main").await;
        assert_eq!(result["isError"], true);
        assert!(!result.to_string().contains("PRIVATE_UNOWNED_BODY"));
    }).await;
    assert!(!duduclaw_gateway::mail::get_inbox_item(home.path(), "unowned").unwrap().read);
}

#[tokio::test]
async fn isolated_round5_workflow_session_is_host_only_and_bound_to_one_run() {
    let home = tempfile::tempdir().unwrap();
    // Workflow sessions bind their identity to the canonical home. Use the
    // same host path for the dispatcher (macOS temp paths can be aliases).
    let canonical_home = home.path().canonicalize().unwrap();
    let mut adapter = adapter(&canonical_home).with_resource_services(Arc::new(RecordProbe));
    adapter.principal.scopes = [crate::mcp_auth::Scope::Admin].into_iter().collect();
    std::fs::write(home.path().join("agents/main/agent.toml"),
        "[agent]\nname = \"main\"\n[capabilities]\nallowed_tools = [\"mcp__duduclaw__*\"]\n").unwrap();
    let mut record = context().record().clone();
    record.lane = Lane::Standard;
    record.tools = List::new(vec![Text::new("plan_start".into()).unwrap()]).unwrap();
    // plan_start requires the caller employee grant before workflow validation.
    record.resources = List::new(vec![ResourceGrant::Employee { id: record.employee }]).unwrap();
    let secret = "ab".repeat(32);
    let adapter = adapter.with_workflow_session(record.run, "host-session".into(), secret.clone()).unwrap();
    let request = json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{
        "name":"plan_start", "arguments":{"task":"workflow parity"},
        "_meta":{"duduclaw_workflow":{"phase":"prepare", "version":1, "context":{
            "run_id":"workflow-run", "step_key":"step", "input_hash":"hash",
            "session_id":"different-session", "expires_at":"2099-01-01T00:00:00Z", "mac":"invalid"
        }}}
    }});
    for resources in [vec![], vec![ResourceGrant::Employee { id: EmployeeId([8; 16]) }]] {
        let mut denied_record = record.clone();
        denied_record.resources = List::new(resources).unwrap();
        let denied = adapter.dispatch(live_context(denied_record), "main", request.clone())
            .await.unwrap().unwrap();
        assert_eq!(denied["error"]["code"], -32003);
        assert_eq!(denied["error"]["message"], "隔離執行不允許此工具或參數，或所需服務尚未就緒。");
        assert!(!denied.to_string().contains(&secret));
    }
    let matching = adapter.dispatch(live_context(record.clone()), "main", request.clone())
        .await.unwrap().unwrap();
    assert_eq!(matching["error"]["code"], -32003);
    assert_eq!(matching["error"]["message"], "workflow session mismatch");
    assert!(!matching.to_string().contains(&secret));
    record.run = RunId([9; 16]);
    let other = adapter.dispatch(live_context(record), "main", request)
        .await.unwrap().unwrap();
    assert_eq!(other["error"]["code"], -32003);
    assert_eq!(other["error"]["message"], "workflow extension unavailable on this transport/session");
    assert!(!other.to_string().contains(&secret));
}

#[tokio::test]
async fn i1c_protected_fetch_without_origin_resolver_never_uses_legacy_fetch() {
    let home = tempfile::tempdir().unwrap();
    let mut isolated = call();
    Arc::get_mut(&mut isolated).unwrap().home = home.path().to_owned();
    ISOLATED_CALL.scope(isolated, async {
        let response = crate::mcp::handle_web_fetch_cached(
            &json!({"url":"http://127.0.0.1/","ttl_seconds":60}), home.path()).await;
        assert_eq!(response["isError"], true);
        assert_eq!(response["content"][0]["text"], "無法在授權範圍內取得這個網頁，已停止。");
        assert!(!home.path().join("web_cache").exists());
    }).await;
}

#[tokio::test]
async fn i1c_protected_fetch_listing_still_requires_origin_and_resolver_without_worker() {
    for (resolver, origin, expected) in [(false, true, false), (true, false, false), (true, true, true)] {
        let mut isolated = call();
        let call = Arc::get_mut(&mut isolated).unwrap();
        let mut record = call.context.record().clone();
        record.tools = List::new(vec![Text::new("web_fetch_cached".into()).unwrap()]).unwrap();
        let mut resources = vec![ResourceGrant::Employee { id: record.employee }];
        if origin { resources.push(ResourceGrant::UrlOrigin { origin: Text::new("https://example.com".into()).unwrap() }); }
        record.resources = List::new(resources).unwrap();
        call.context = RequestContext::from_verified_record(record);
        if resolver {
            call.record_resolver = Some(Arc::new(RecordProbe));
            call.services = Some(Arc::new(RecordProbe));
        }
        let mut principal = principal();
        principal.scopes.insert(crate::mcp_auth::Scope::Admin);
        ISOLATED_CALL.scope(isolated, async {
            assert_eq!(tool_allowed("web_fetch_cached", &principal), expected);
            assert!(!tool_allowed("web_extract", &principal));
        }).await;
    }
}

#[test]
fn i1c_host_e_controls_retain_resource_eligibility_and_exact_inventory() {
    for name in ["skill_from_recording", "skill_hub_install", "skill_synthesis_run", "meeting_transcribe"] {
        assert!(super::host_e_control(name));
        assert!(duduclaw_mcp_boundary::tool_policy::policy(name).unwrap().required.contains(
            &duduclaw_mcp_boundary::tool_policy::ResourceKind::Employee));
    }
    for name in ["skill_hub_install_extra", "meeting_transcribe_status", "route_query"] {
        assert!(!super::host_e_control(name));
    }
}

#[tokio::test]
async fn isolated_records_use_employee_authority_not_run_record_grants() {
    let home = tempfile::tempdir().unwrap();
    let mut record = context().record().clone();
    record.lane = Lane::Standard;
    record.tools = List::new(vec![Text::new("tasks_update".into()).unwrap()]).unwrap();
    record.resources = List::new(vec![ResourceGrant::EmployeeScope { id: record.employee }]).unwrap();
    let call = Arc::new(IsolatedCall { forks: None, home: home.path().into(), context: live_context(record),
        agent: "main".into(), roots: Arc::new(ResourceRoots::default()), parser: None,
        services: Some(Arc::new(RecordProbe)), execution: None, worker: None, record_resolver: Some(Arc::new(RecordProbe)) });
    ISOLATED_CALL.scope(call, async {
        for task in ["task-a", "task-b"] {
            let authorized = authorize_gateway_handler(home.path(), "tasks_update", &json!({"task_id":task})).await.unwrap();
            assert!(authorized.employee_scope());
            assert_eq!(authorized.arguments()["task_id"], task);
        }
        // The original handler still checks record ownership/delegation.
        let denied = dispatch_resource_tool(home.path(), "tasks_update", &json!({"principal":"operator"})).await.unwrap();
        assert_eq!(denied["isError"], true);
    }).await;
}

#[test]
fn h12a_worker_skill_schema_offers_no_subject_selector() {
    for name in ["skill_security_scan", "skill_graduate", "skill_extract", "shared_skill_adopt"] {
        let mut tool = json!({"name":name,"inputSchema":{"properties":{
            "agent_id":{"type":"string"},"target_agent":{"type":"string"},"skill_name":{"type":"string"}},
            "required":["agent_id","skill_name"]}});
        project_tool_schema(&mut tool);
        assert_eq!(tool["inputSchema"]["required"], json!(["skill_name"]), "{name}");
        for key in ["agent_id", "target_agent", "target_employee"] {
            assert!(tool["inputSchema"]["properties"].get(key).is_none(), "{name} {key}");
        }
        assert!(check_tool_arguments(name, &json!({"skill_name":"demo"})).is_ok(), "{name}");
        for args in [json!({"skill_name":"demo","target_agent":"bob"}), json!({"skill_name":"demo","employee_id":"x"}),
            json!({"skill_name":"../demo"}), json!({"skill_name":"demo","path":"SKILLS/demo.md"})] {
            assert!(check_tool_arguments(name, &args).is_err(), "{name} {args}");
        }
    }
    // The legacy self-reference stays accepted (the producer requires equality).
    for name in ["skill_security_scan", "skill_graduate", "skill_extract"] {
        assert!(check_tool_arguments(name, &json!({"agent_id":"main","skill_name":"demo"})).is_ok());
    }
    assert!(check_tool_arguments("shared_skill_adopt", &json!({"agent_id":"main","skill_name":"demo"})).is_err());
}

#[test]
fn isolated_i1b_host_routes_preserve_full_inventory_and_missing_helpers() {
    let home = tempfile::tempdir().unwrap();
    let dispatcher = adapter(home.path());
    let manifest = dispatcher.service_manifest();
    // The original 22 A operations remain advertised in the implementation
    // inventory. Only concrete queue/store/control/host-query handlers are ready here.
    for name in ["create_task", "spawn_agent", "spawn_ephemeral", "discovery_catalog", "discovery_list",
        "discovery_tree", "discovery_cancel"] {
        assert!(matches!(boundary_route(name), Some(BoundaryRoute::GatewayHandler(_))), "{name}");
        assert_eq!(manifest.iter().find(|(tool, _)| *tool == name).unwrap().1,
            ServiceState::Ready, "{name}");
    }
    for name in ["hardware_info", "model_search", "model_recommend"] {
        if cfg!(target_os = "linux") {
            assert!(matches!(boundary_route(name), Some(BoundaryRoute::GatewayHandler(_))), "{name}");
            assert_eq!(manifest.iter().find(|(tool, _)| *tool == name).unwrap().1, ServiceState::Ready, "{name}");
        } else {
            let expected = if name == "hardware_info" { BoundaryRoute::Execution } else { BoundaryRoute::Resource };
            assert_eq!(boundary_route(name), Some(expected), "{name}");
            assert_eq!(manifest.iter().find(|(tool, _)| *tool == name).unwrap().1, ServiceState::MissingFactory, "{name}");
        }
    }
    for name in ["fork_run", "merge_or_select", "terminate_branch"] {
        assert!(matches!(boundary_route(name), Some(BoundaryRoute::GatewayHandler(_))), "{name}");
        assert_eq!(manifest.iter().find(|(tool, _)| *tool == name).unwrap().1,
            ServiceState::IntentionalRefusal(crate::mcp_isolation_disposition::Refusal::ForkNextRelease), "{name}");
    }
    for name in ["inspect_branches", "diff_branches", "fork_cost"] {
        assert!(matches!(boundary_route(name), Some(BoundaryRoute::GatewayHandler(_))), "{name}");
        assert_eq!(manifest.iter().find(|(tool, _)| *tool == name).unwrap().1, ServiceState::MissingFactory, "{name}");
    }
    for name in ["execute_program", "office_script", "browser_record_start", "browser_record_stop",
        "code_map"] {
        assert_eq!(boundary_route(name), Some(BoundaryRoute::Execution), "{name}");
        assert_eq!(manifest.iter().find(|(tool, _)| *tool == name).unwrap().1,
            ServiceState::MissingFactory, "{name}");
    }
    if cfg!(target_os = "linux") {
        assert!(matches!(boundary_route("discovery_artifact"), Some(BoundaryRoute::GatewayHandler(_))));
        assert_eq!(manifest.iter().find(|(tool, _)| *tool == "discovery_artifact").unwrap().1, ServiceState::Ready);
    } else {
        assert_eq!(manifest.iter().find(|(tool, _)| *tool == "discovery_artifact").unwrap().1, ServiceState::MissingFactory);
    }
    assert!(dispatcher.require_complete_services().is_err());
}

#[tokio::test]
async fn isolated_i1b_round6_dispatch_localizes_deferred_forks_even_with_explicit_grants() {
    let home = tempfile::tempdir().unwrap();
    let mut dispatcher = adapter(home.path());
    dispatcher.principal.scopes = [crate::mcp_auth::Scope::Admin].into_iter().collect();
    let mut record = context().record().clone();
    record.lane = Lane::Standard;
    record.tools = List::new(duduclaw_mcp_boundary::fork_policy::DEFERRED_TOOLS.into_iter()
        .map(|name| Text::new(name.into()).unwrap()).collect()).unwrap();
    record.resources = List::new(vec![ResourceGrant::Employee { id: record.employee },
        ResourceGrant::Workspace { handle: Text::new("employee-work".into()).unwrap() }]).unwrap();
    for language in ["zh-TW", "en", "ja"] {
        std::fs::write(home.path().join("config.toml"),
            format!("[general]\ndefault_language = '{language}'\n")).unwrap();
        for name in duduclaw_mcp_boundary::fork_policy::DEFERRED_TOOLS {
            let response = dispatcher.dispatch(live_context(record.clone()), "main",
                json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                    "params":{"name":name,"arguments":{}}})).await.unwrap().unwrap();
            assert_eq!(response["error"]["code"], -32003, "{response}");
            assert_eq!(response["error"]["message"], duduclaw_mcp_boundary::fork_policy::message(Some(language)));
        }
    }
    assert!(!home.path().join("fork_store.db").exists());
    assert!(!home.path().join("fork_ws").exists());
}

#[tokio::test]
async fn isolated_i1b_host_controls_still_require_the_exact_capability() {
    ISOLATED_CALL.scope(call(), async {
        for name in ["create_task", "spawn_agent", "spawn_ephemeral", "inspect_branches",
            "diff_branches", "fork_cost", "discovery_catalog", "discovery_list",
            "discovery_tree", "discovery_cancel"] {
            assert!(!tool_allowed(name, &principal()), "{name}");
            let denied = dispatch_resource_tool(std::path::Path::new(""), name, &json!({})).await.unwrap();
            assert_eq!(denied["isError"], true, "{name}");
        }
    }).await;
}

#[test]
fn isolated_i1b_helper_control_schema_preserves_start_fields_and_host_controls() {
    let mut tool = json!({"name":"execute_program", "inputSchema":{
        "required":["code","language"], "properties":{"code":{"type":"string"},"language":{"type":"string"}}
    }});
    project_tool_schema(&mut tool);
    // HX5: the in-run helper tools return their result synchronously; the
    // pending-job controls (`action`/`job`) are gone from their schema.
    assert_eq!(tool["inputSchema"]["required"], json!(["code","language"]));
    assert!(tool["inputSchema"].get("anyOf").is_none());
    assert!(tool["inputSchema"]["properties"].get("action").is_none());
    assert!(tool["inputSchema"]["properties"].get("job").is_none());

    let mut tool = json!({"name":"code_map", "inputSchema":{"properties":{"root":{"type":"string"}, "query":{"type":"string"}}}});
    project_tool_schema(&mut tool);
    assert!(tool["inputSchema"]["properties"].get("root").is_none());
    assert_eq!(tool["inputSchema"]["required"], json!(["workspace"]));
    assert!(tool["inputSchema"]["properties"].get("action").is_none());
}

#[test]
fn isolated_i1b_recording_schema_requires_headless_and_reports_host_stop_semantics() {
    let mut start = json!({"name":"browser_record_start","inputSchema":{"required":["url"],"properties":{"url":{"type":"string"}}}});
    project_tool_schema(&mut start);
    assert_eq!(start["inputSchema"]["properties"]["headless"]["const"], true);
    assert_eq!(start["inputSchema"]["properties"]["max_seconds"]["maximum"], 300);
    // HX6: in-run recording; no pending-job controls remain.
    assert_eq!(start["inputSchema"]["required"], json!(["url","headless"]));
    assert!(start["inputSchema"].get("anyOf").is_none());
    assert!(start["inputSchema"]["properties"].get("action").is_none());
    assert!(start["inputSchema"]["properties"].get("job").is_none());
    let mut stop = json!({"name":"browser_record_stop","inputSchema":{"required":["id"],"properties":{"id":{"type":"string"}}}});
    project_tool_schema(&mut stop);
    assert_eq!(stop["inputSchema"]["properties"]["id"]["pattern"], "^[0-9a-f]{32}$");
    assert!(stop["description"].as_str().unwrap().contains("stop_requested"));
}

#[test]
fn isolated_i1b_fork_selection_schema_requires_exact_parent_cas() {
    let mut selection = json!({"name":"merge_or_select","inputSchema":{"properties":{},"required":[]}});
    project_tool_schema(&mut selection);
    assert_eq!(selection["inputSchema"]["required"],
        json!(["fork_id","branch_id","expected_revision","expected_parent_digest"]));
    assert_eq!(selection["inputSchema"]["additionalProperties"], false);
    assert!(selection["description"].as_str().unwrap().contains("does not overwrite"));
    let mut diff = json!({"name":"diff_branches","inputSchema":{"properties":{},"required":[]}});
    project_tool_schema(&mut diff);
    assert_eq!(diff["inputSchema"]["required"], json!(["fork_id","left_branch_id","right_branch_id"]));
    assert!(diff["inputSchema"]["properties"].get("branch_a").is_none());
}

#[test]
fn isolated_i1b_round6_cost_schema_marks_missing_measurement() {
    let mut tool = json!({"name":"fork_cost","inputSchema":{"properties":{"fork_id":{"type":"string"}},"required":["fork_id"]}});
    project_tool_schema(&mut tool);
    let description = tool["description"].as_str().unwrap();
    assert!(description.contains("unavailable") && description.contains("null") && description.contains("never zero"));
    assert_eq!(tool["inputSchema"]["required"], json!(["fork_id"]));
}

#[test]
fn isolated_background_dispatch_future_sizes() {
    let home = tempfile::tempdir().unwrap();
    let dispatcher = adapter(home.path());
    let request = json!({"jsonrpc":"2.0", "id":3, "method":"tools/call",
        "params":{"name":"memory_store", "arguments":{"content":"size probe"}}});
    let sizes = [
        ("isolated.request", std::mem::size_of_val(&dispatcher.request(request.clone())), 8 * 1024),
        ("mcp.dispatch", std::mem::size_of_val(&dispatcher.dispatcher.dispatch_tool_call(
            &dispatcher.principal, &dispatcher.namespace, &request["params"], &request["id"])), 16 * 1024),
    ];
    for (name, size, limit) in sizes {
        eprintln!("{name}: {size} bytes");
        assert!(size <= limit, "{name}: {size} > {limit}; keep dispatch boundaries boxed");
    }
}

fn background_memory_adapter(home: &std::path::Path) -> (IsolationDispatcher, RequestContext) {
    let mut dispatcher = adapter(home);
    dispatcher.principal.client_id = "main".into();
    dispatcher.principal.scopes = [crate::mcp_auth::Scope::Admin].into_iter().collect();
    std::fs::write(home.join("agents/main/agent.toml"),
        "[agent]\nname = \"main\"\n[capabilities]\nallowed_tools = [\"mcp__duduclaw__*\"]\n").unwrap();
    let mut record = context().record().clone();
    record.lane = Lane::Standard;
    record.principal = RunPrincipal::Background { tenant_id: Text::new("tenant".into()).unwrap(), generation: 1 };
    record.employee_binding = EmployeeBinding::Shared(Text::new("tenant".into()).unwrap());
    record.tools = List::new(vec![Text::new("memory_store".into()).unwrap()]).unwrap();
    record.resources = List::new(vec![ResourceGrant::Employee { id: record.employee },
        ResourceGrant::EmployeeScope { id: record.employee },
        ResourceGrant::Confined { resource: Box::new(ResourceGrant::DatabaseTable {
            database: Text::new("agent:main".into()).unwrap(), table: Text::new("memory".into()).unwrap() }) },
    ]).unwrap();
    let mut bindings = duduclaw_mcp_boundary::bindings::BindingStore::new(
        rusqlite::Connection::open_in_memory().unwrap()).unwrap();
    bindings.register_principal(&record.principal).unwrap();
    bindings.create_employee(record.employee, &record.employee_binding).unwrap();
    let resolver = Arc::new(duduclaw_gateway::isolation_resources::GatewayResourceResolver::new(
        home.to_owned(), record.employee, "main".into(), Arc::new(std::sync::Mutex::new(bindings))).unwrap());
    let services = Arc::new(crate::mcp_isolation_resources::GatewayResourceToolService::new(
        home.to_owned(), "main".into(), dispatcher.roots.clone(), resolver.clone(), None));
    dispatcher = dispatcher.with_record_resolver(resolver).with_resource_services(services);
    (dispatcher, live_context(record))
}

struct BackgroundTurn;
impl duduclaw_gateway::isolation_egress::RunTurnResolver for BackgroundTurn {
    fn resolve(&self, _: &RequestContext) -> Result<duduclaw_gateway::isolation_egress::RunTurnIdentity, VerificationError> {
        Ok(duduclaw_gateway::isolation_egress::RunTurnIdentity {
            turn: "parity-background-run".into(), approval_session: None,
        })
    }
    fn metadata(&self, _: &RequestContext) -> Result<Option<duduclaw_gateway::isolation_egress::RunMetadata>, VerificationError> {
        let mut metadata = duduclaw_gateway::isolation_egress::RunMetadata::root();
        metadata.dispatch_run = Some(("cron:main".into(), "parity-run".into()));
        Ok(Some(metadata))
    }
}

#[test]
fn isolated_background_memory_store_on_two_mib_stack() {
    std::thread::Builder::new().name("isolated-memory-2mib".into())
        .stack_size(2 * 1024 * 1024).spawn(|| {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
                .block_on(background_memory_store_with_dispatch_provenance());
        }).unwrap().join().unwrap();
}

async fn background_memory_store_with_dispatch_provenance() {
    let home = tempfile::tempdir().unwrap();
    let (dispatcher, context) = background_memory_adapter(home.path());
    let dispatcher = dispatcher.with_turn_resolver(Arc::new(BackgroundTurn));
    let request = json!({"jsonrpc":"2.0", "id":3, "method":"tools/call",
        "params":{"name":"memory_store", "arguments":{"content":"The daily report is prepared at nine."}}});
    let ordinary = dispatcher.dispatcher.dispatch_tool_call(&dispatcher.principal, &dispatcher.namespace,
        &request["params"], &request["id"]).await;
    let isolated = dispatcher.dispatch(context, "main", request).await.unwrap().unwrap();
    let database = rusqlite::Connection::open(home.path().join("memory.db")).unwrap();
    for response in [&ordinary, &isolated] {
        assert!(response.get("error").is_none(), "{response}");
        assert_ne!(response["result"]["isError"], true, "{response}");
        let id = response["result"]["memory_id"].as_str().unwrap();
        let (employee, content): (String, String) = database.query_row(
            "SELECT agent_id,content FROM memories WHERE id=?1", [id], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
        assert_eq!(employee, "main");
        assert_eq!(content, "The daily report is prepared at nine.");
    }
    let id = isolated["result"]["memory_id"].as_str().unwrap();
    let dispatch_origin: i64 = database.query_row(
        "SELECT COUNT(*) FROM memory_origins WHERE memory_id=?1 AND agent_id='main'
         AND source_kind='dispatch_run' AND source_session='cron:main' AND source_message='run:parity-run'",
        [id], |row| row.get(0)).unwrap();
    assert_eq!(dispatch_origin, 1, "background memory must retain its gateway-issued dispatch source");
}

#[tokio::test]
async fn isolated_odoo_message_still_requires_single_use_approval() {
    use duduclaw_gateway::approval::ApprovalBroker;
    use crate::mcp::approval::{gate_tool_approval_dispatch, static_gate_flags};
    for approved in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let agent_dir = home.path().join("agents/main");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::write(agent_dir.join("agent.toml"),
            "[capabilities]\naction_rules=[{tool='odoo_message_send',verdict='allow'}]\n").unwrap();
        let payload = json!({"name":"odoo_message_send",
            "arguments":{"model":"crm.lead","res_id":9,"body":"approved content"}});
        let broker = ApprovalBroker::open(home.path()).unwrap();
        let observer = broker.clone();
        let answer = tokio::spawn(async move {
            for _ in 0..200 {
                let pending = observer.list_pending(Some("main")).await.unwrap();
                if let Some(card) = pending.first() {
                    assert_eq!(card.payload["action_grant"]["single_use"], true);
                    assert_eq!(card.payload["arguments"]["body"], "approved content");
                    observer.decide(&card.id, approved, "dashboard:admin").await.unwrap();
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            panic!("protected message did not request approval");
        });
        let mut isolated = call();
        Arc::get_mut(&mut isolated).unwrap().home = home.path().to_path_buf();
        Arc::get_mut(&mut isolated).unwrap().context = live_context(context().record().clone());
        ISOLATED_CALL.scope(isolated, async {
            assert!(crate::mcp_isolation_disposition::intentional_refusal("odoo_message_send").is_none());
            assert!(static_gate_flags(&agent_dir, "odoo_message_send", &payload, crate::mcp::approval::OdooApprovalMode::Engine).0);
            let result = tokio::time::timeout(std::time::Duration::from_secs(5),
                gate_tool_approval_dispatch(home.path(), "main", "odoo_message_send", payload)).await.unwrap();
            assert_eq!(result.is_ok(), approved);
        }).await;
        answer.await.unwrap();
    }
}

#[test]
fn protected_person_only_refusal_does_not_hide_employee_odoo_tools() {
    use crate::mcp_isolation_disposition::{intentional_refusal, Refusal};
    for tool in ["my_agents_status", "my_tasks_list"] {
        assert_eq!(intentional_refusal(tool), Some(Refusal::PersonalKeyRequired));
    }
    for tool in crate::mcp_isolation_connector_odoo::ODOO_EXECUTOR_TOOLS {
        assert_eq!(intentional_refusal(tool), None, "{tool}");
    }
}

#[tokio::test]
async fn goal_ask_only_in_goal_round_and_list_and_dispatch_agree() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents/alice")).unwrap();
    std::fs::write(home.path().join("agents/alice/agent.toml"),
        "[agent]\nname = 'alice'\nstatus = 'active'\nrole = 'specialist'\n[capabilities]\nallowed_tools = ['mcp__duduclaw__*']\n").unwrap();
    std::fs::write(home.path().join("config.toml"), "").unwrap();
    let store = duduclaw_gateway::task_store::TaskStore::open(home.path()).unwrap();
    let mut task = duduclaw_gateway::task_store::TaskRow::new("ask-task".into(), "ask".into(),
        "work".into(), "medium".into(), "alice".into(), "owner".into());
    task.goal_mode = true;
    task.status = "in_progress".into();
    store.insert_task(&task).await.unwrap();
    let mut principal = principal();
    principal.scopes.insert(crate::mcp_auth::Scope::Admin);
    assert!(!crate::mcp::goal_ask::allowed(home.path(), "alice").await);
    for (task_id, agent, expected) in [(None, "alice", false), (Some("ask-task"), "bob", false),
        (Some("ask-task"), "alice", true)] {
        let mut record = context().record().clone();
        record.task = task_id.map(|id| Text::new(id.into()).unwrap());
        record.tools = List::new(vec![Text::new("goal_ask".into()).unwrap()]).unwrap();
        record.resources = List::new(vec![ResourceGrant::Employee { id: record.employee },
            ResourceGrant::Task { id: Text::new("ask-task".into()).unwrap() }]).unwrap();
        let call = Arc::new(IsolatedCall { forks: None, home: home.path().into(), context: live_context(record),
            agent: agent.into(), roots: Arc::new(ResourceRoots::default()), parser: None, services: None,
            execution: None, worker: None, record_resolver: None });
        ISOLATED_CALL.scope(call, async {
            let listed = crate::mcp::visible_tools_for_principal(&principal, home.path(), agent, true,
                &duduclaw_core::ProcessLane::Explore, None).await;
            assert_eq!(listed.iter().any(|t| t.name == "goal_ask"), expected, "{agent}/{task_id:?}");
            let result = crate::mcp::goal_ask::handle(&json!({"question":"哪個版本？"}),
                home.path(), crate::mcp::RecordActor::Agent(agent)).await;
            assert_eq!(result["isError"] != true, expected, "{result}");
            assert!(!crate::mcp::goal_ask::allowed(home.path(), agent).await);
            if expected {
                assert!(crate::mcp::goal_ask::round_paused(home.path()).await);
                let after = crate::mcp::visible_tools_for_principal(&principal, home.path(), agent, true,
                    &duduclaw_core::ProcessLane::Explore, None).await;
                assert!(after.is_empty());
            }
        }).await;
    }
}
