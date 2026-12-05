//! Goal-round discovery and calls share the same authenticated task predicate.
use super::*;
use duduclaw_isolation::{
    bounded::{List, Text},
    capability::{CapabilityId, CapabilityRecord, EmployeeBinding, Lane, Principal as RunPrincipal, ResourceGrant},
    ids::{EmployeeId, RunId, Sha256Digest},
};
use duduclaw_mcp_boundary::{RequestContext, VerificationError, resources::ResourceRoots};
use crate::mcp_isolation::{ISOLATED_CALL, IsolatedCall};

struct LiveAuthority;
impl duduclaw_isolation::capability::LiveRequestVerifier for LiveAuthority {
    fn verify_live(&self, _: &CapabilityRecord, _: u64) -> Result<(), VerificationError> { Ok(()) }
}

fn round(home: &Path, task: Option<&str>, grants: bool) -> Arc<IsolatedCall> {
    let employee = EmployeeId([2; 16]);
    let resources = if grants {
        vec![ResourceGrant::Employee { id: employee },
            ResourceGrant::Task { id: Text::new("ask-task".into()).unwrap() }]
    } else { Vec::new() };
    let record = CapabilityRecord {
        id: CapabilityId(Sha256Digest([1; 32])), employee, run: RunId([3; 16]),
        task: task.map(|id| Text::new(id.into()).unwrap()),
        principal: RunPrincipal::Human { user_id: Text::new("owner".into()).unwrap(), generation: 1 },
        employee_binding: EmployeeBinding::Personal(Text::new("owner".into()).unwrap()),
        lane: Lane::Explore,
        tools: List::new(vec![Text::new("goal_ask".into()).unwrap()]).unwrap(),
        resources: List::new(resources).unwrap(), policy_revision: 1, gateway_epoch: [4; 16],
        issued_at: 1, not_before: 1, expires_at: u64::MAX, nonce: [5; 32], jti: [6; 16],
    };
    Arc::new(IsolatedCall {
        home: home.into(), context: RequestContext::with_live_verifier(record, Arc::new(LiveAuthority)),
        agent: "dudu".into(), roots: Arc::new(ResourceRoots::default()), parser: None,
        services: None, worker: None, execution: None, forks: None, record_resolver: None,
    })
}

async fn fixture(assigned: &str, goal: bool, status: &str) -> (tempfile::TempDir, McpDispatcher) {
    let home = tempfile::tempdir().unwrap();
    let dispatcher = make_dispatcher(&home).await;
    std::fs::write(home.path().join("agents/dudu/agent.toml"),
        "[agent]\nname='dudu'\nstatus='active'\nrole='specialist'\n[capabilities]\nallowed_tools=['mcp__duduclaw__*']\n").unwrap();
    let store = duduclaw_gateway::task_store::TaskStore::open(home.path()).unwrap();
    let mut task = duduclaw_gateway::task_store::TaskRow::new("ask-task".into(), "ask".into(),
        "work".into(), "medium".into(), assigned.into(), "owner".into());
    task.goal_mode = goal;
    task.status = status.into();
    store.insert_task(&task).await.unwrap();
    (home, dispatcher)
}

async fn list_and_call(home: &Path, dispatcher: &McpDispatcher, expected: bool) {
    let mut principal = make_principal(vec![Scope::Admin], false);
    principal.client_id = duduclaw_gateway::mcp_internal_key::INTERNAL_CLIENT_ID.into();
    let listed = crate::mcp::visible_tools_for_principal(&principal, home, "dudu", true,
        &duduclaw_core::ProcessLane::Explore, None).await;
    let visible = listed.iter().any(|tool| tool.name == "goal_ask");
    assert_eq!(visible, expected);
    let result = dispatcher.dispatch_tool_call(&principal, &make_ns_ctx(false),
        &make_params("goal_ask", json!({"question":"要選哪一個？", "options":["甲", "乙"]})),
        &json!(1)).await;
    let callable = result.get("error").is_none() && result["result"]["isError"] != true;
    assert_eq!(callable, visible, "{result}");
    let store = duduclaw_gateway::task_store::TaskStore::open(home).unwrap();
    let task = store.get_task("ask-task").await.unwrap().unwrap();
    assert_eq!(task.pending_question_json.is_some(), expected);
    if expected {
        assert_eq!(task.status, "needs_human");
        assert_eq!(task.pause_reason.as_deref(), Some("awaiting_reply"));
        assert!(crate::mcp::visible_tools_for_principal(&principal, home, "dudu", true,
            &duduclaw_core::ProcessLane::Explore, None).await.is_empty());
        let denied = dispatcher.dispatch_tool_call(&principal, &make_ns_ctx(false),
            &make_params("goal_ask", json!({"question":"再問一次"})), &json!(2)).await;
        assert_eq!(denied["error"]["code"], -32003);
    }
}

#[tokio::test]
async fn goal_ask_only_in_goal_round() {
    let (home, dispatcher) = fixture("dudu", true, "in_progress").await;
    assert!(crate::mcp_isolation::current().is_none());
    list_and_call(home.path(), &dispatcher, false).await;
    for (task, goal, status, expected) in [
        (None, true, "in_progress", false),
        (Some("missing"), true, "in_progress", false),
        (Some("ask-task"), false, "in_progress", false),
        (Some("ask-task"), true, "pending", false),
        (Some("ask-task"), true, "in_progress", true),
    ] {
        let (home, dispatcher) = fixture("dudu", goal, status).await;
        ISOLATED_CALL.scope(round(home.path(), task, true),
            list_and_call(home.path(), &dispatcher, expected)).await;
    }
}

#[tokio::test]
async fn goal_ask_only_by_assignee() {
    for (assigned, expected) in [("other", false), ("dudu", true)] {
        let (home, dispatcher) = fixture(assigned, true, "in_progress").await;
        ISOLATED_CALL.scope(round(home.path(), Some("ask-task"), true), async {
            assert!(!crate::mcp::goal_ask::allowed(home.path(), "other").await);
            let operator = crate::mcp::goal_ask::handle(&json!({"question":"問題"}), home.path(),
                crate::mcp::RecordActor::Operator("dudu")).await;
            assert_eq!(operator["isError"], true);
            list_and_call(home.path(), &dispatcher, expected).await;
        }).await;
    }
}

#[tokio::test]
async fn list_and_dispatch_agree() {
    for grants in [false, true] {
        let (home, dispatcher) = fixture("dudu", true, "in_progress").await;
        ISOLATED_CALL.scope(round(home.path(), Some("ask-task"), grants),
            list_and_call(home.path(), &dispatcher, grants)).await;
    }
    // A valid signed task selector still cannot substitute a different home.
    let (home, dispatcher) = fixture("dudu", true, "in_progress").await;
    let other = tempfile::tempdir().unwrap();
    ISOLATED_CALL.scope(round(other.path(), Some("ask-task"), true),
        list_and_call(home.path(), &dispatcher, false)).await;
}
