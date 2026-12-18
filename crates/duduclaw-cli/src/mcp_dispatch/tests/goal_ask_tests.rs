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
    let listed = Box::pin(crate::mcp::visible_tools_for_principal(&principal, home, "dudu", true,
        &duduclaw_core::ProcessLane::Explore, None)).await;
    let visible = listed.iter().any(|tool| tool.name == "goal_ask");
    assert_eq!(visible, expected);
    let result = Box::pin(dispatcher.dispatch_tool_call(&principal, &make_ns_ctx(false),
        &make_params("goal_ask", json!({"question":"要選哪一個？", "options":["甲"]})),
        &json!(1))).await;
    let callable = result.get("error").is_none() && result["result"]["isError"] != true;
    assert_eq!(callable, visible, "{result}");
    let store = duduclaw_gateway::task_store::TaskStore::open(home).unwrap();
    let task = store.get_task("ask-task").await.unwrap().unwrap();
    assert_eq!(task.pending_question_json.is_some(), expected);
    if expected {
        assert_eq!(task.status, "needs_human");
        assert_eq!(task.pause_reason.as_deref(), Some("awaiting_reply"));
        assert!(Box::pin(crate::mcp::visible_tools_for_principal(&principal, home, "dudu", true,
            &duduclaw_core::ProcessLane::Explore, None)).await.is_empty());
        let denied = Box::pin(dispatcher.dispatch_tool_call(&principal, &make_ns_ctx(false),
            &make_params("goal_ask", json!({"question":"再問一次"})), &json!(2))).await;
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
            assert!(!Box::pin(crate::mcp::goal_ask::allowed(home.path(), "other")).await);
            let operator = Box::pin(crate::mcp::goal_ask::handle(&json!({"question":"問題"}), home.path(),
                crate::mcp::RecordActor::Operator("dudu"))).await;
            assert_eq!(operator["isError"], true);
            Box::pin(list_and_call(home.path(), &dispatcher, expected)).await;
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

#[tokio::test]
async fn goal_ask_forwards_to_ask_owner() {
    use crate::mcp::ask_owner::tests::{serve, register_turn, in_turn};
    for count in 2..=4 {
        let (home, _) = fixture("dudu", true, "in_progress").await;
        let server = serve(home.path(), "dudu").await;
        let turn = format!("forward-{}", uuid::Uuid::new_v4().simple());
        let _turn = register_turn("dudu", &turn, true).await;
        in_turn(home.path(), "dudu", &turn, Some("ask-task"), async {
            let options: Vec<_> = (0..count).map(|n| format!("選項{n}")).collect();
            let result = crate::mcp::goal_ask::handle(&json!({"question":"哪一個？", "options":options, "ttl_secs":61}),
                home.path(), crate::mcp::RecordActor::Agent("dudu")).await;
            assert_ne!(result["isError"], true, "{result}");
            let asks = server.backend.asks.lock().unwrap();
            assert_eq!(asks.len(), 1);
            assert_eq!(asks[0].question, "哪一個？");
            assert_eq!(asks[0].options, options);
            assert_eq!(asks[0].default_option, 0);
            assert_eq!(asks[0].wait_mins, Some(2));
            drop(asks);
            // No second legacy question is written during forwarding. The goal
            // projection is the separate gateway integration package's job.
            let store = duduclaw_gateway::task_store::TaskStore::open(home.path()).unwrap();
            assert!(store.get_task("ask-task").await.unwrap().unwrap().pending_question_json.is_none());
            assert!(crate::mcp::ask_owner::round_paused(home.path(), "dudu").await);
        }).await;
    }
}

#[tokio::test]
async fn goal_ask_keeps_zero_and_one_option_legacy_calls() {
    for options in [json!([]), json!(["一個選項"])] {
        let (home, _) = fixture("dudu", true, "in_progress").await;
        ISOLATED_CALL.scope(round(home.path(), Some("ask-task"), true), async {
            let result = crate::mcp::goal_ask::handle(&json!({"question":"請補充說明", "options":options}),
                home.path(), crate::mcp::RecordActor::Agent("dudu")).await;
            assert_ne!(result["isError"], true, "{result}");
            assert!(crate::mcp::goal_ask::round_paused(home.path()).await);
        }).await;
    }
}

#[tokio::test]
async fn tools_blocked_after_ask_in_same_turn() {
    use crate::mcp::ask_owner::tests::{serve, register_turn, in_turn, principal};
    let home = tempfile::tempdir().unwrap();
    let dispatcher = make_dispatcher(&home).await;
    let _server = serve(home.path(), "dudu").await;
    let turn = format!("pause-{}", uuid::Uuid::new_v4().simple());
    let _turn = register_turn("dudu", &turn, true).await;
    in_turn(home.path(), "dudu", &turn, None, async {
        let out = crate::mcp::ask_owner::handle(&json!({"question":"要繼續嗎？", "options":["繼續","停止"], "default_option":1}),
            home.path(), crate::mcp::RecordActor::Agent("dudu")).await;
        assert_ne!(out["isError"], true, "{out}");
    }).await;
    // A fresh request scope must see the pause through the signed route;
    // state in the previous handler or MCP client is insufficient.
    in_turn(home.path(), "dudu", &turn, None, async {
        assert!(crate::mcp::visible_tools_for_principal(&principal(), home.path(), "dudu", true,
            &duduclaw_core::ProcessLane::Explore, None).await.is_empty());
        for tool in ["ask_owner", "goal_ask", "plan_get", "send_message"] {
            let out = dispatcher.dispatch_tool_call(&principal(), &make_ns_ctx(false),
                &make_params(tool, json!({})), &json!(1)).await;
            assert_eq!(out["error"]["code"], -32003, "{tool}: {out}");
            assert!(out["error"]["message"].as_str().unwrap().contains("請結束本輪"));
        }
    }).await;
}

#[test]
fn concurrent_tool_is_refused_before_ask_claim_across_clients() {
    // Construct both the runtime and the async state machine on the crate's
    // established 32 MiB test thread, never on nextest's 2 MiB caller thread.
    crate::test_support::run_on_big_stack(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(concurrent_tool_is_refused_before_ask_claim_across_clients_inner());
    });
}

async fn concurrent_tool_is_refused_before_ask_claim_across_clients_inner() {
    use crate::mcp::ask_owner::{with_dispatch_barrier, tests::{serve, register_turn, in_turn, principal}};
    // Independent dispatchers share only the home and authenticated turn.
    let home = tempfile::tempdir().unwrap();
    let asker = make_dispatcher(&home).await;
    let reader = make_dispatcher(&home).await;
    let server = serve(home.path(), "dudu").await;
    let turn = format!("parallel-{}", uuid::Uuid::new_v4().simple());
    let _turn = register_turn("dudu", &turn, true).await;
    let entered = tokio::sync::Notify::new();
    let proceed = tokio::sync::Notify::new();
    // Box the request futures so joining them does not combine their stack footprints.
    let ask = Box::pin(in_turn(home.path(), "dudu", &turn, None, async {
        // Stop before the gateway claim, precisely in the original race window.
        with_dispatch_barrier(home.path(), "dudu", "ask_owner", async {
            entered.notify_one();
            proceed.notified().await;
            Box::pin(asker.dispatch_tool_call(&principal(), &make_ns_ctx(false), &make_params("ask_owner",
                json!({"question":"格式？","options":["文字","表格"],"default_option":0})), &json!(1))).await
        }).await.unwrap()
    }));
    let tool = Box::pin(async {
        entered.notified().await;
        let call = in_turn(home.path(), "dudu", &turn, None, async {
            Box::pin(reader.dispatch_tool_call(&principal(), &make_ns_ctx(false),
                &make_params("plan_get", json!({})), &json!(2))).await
        });
        let out = call.await;
        assert_eq!(out["error"]["code"], -32003, "{out}");
        assert!(out["error"]["message"].as_str().unwrap().contains("請結束本輪"));
        assert!(server.backend.asks.lock().unwrap().is_empty());
        proceed.notify_one();
    });
    let (out, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(ask, tool)
    }).await.unwrap();
    assert!(out.get("error").is_none(), "{out}");
    assert_ne!(out["result"]["isError"], true, "{out}");
    assert_eq!(server.backend.asks.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn ask_claim_waits_for_already_admitted_tool() {
    use crate::mcp::ask_owner::{with_dispatch_barrier, tests::{serve, register_turn, in_turn}};
    let home = tempfile::tempdir().unwrap();
    let server = serve(home.path(), "dudu").await;
    let turn = format!("drain-{}", uuid::Uuid::new_v4().simple());
    let _turn = register_turn("dudu", &turn, true).await;
    let entered = tokio::sync::Notify::new();
    let finish = tokio::sync::Notify::new();
    let tool = in_turn(home.path(), "dudu", &turn, None, async {
        with_dispatch_barrier(home.path(), "dudu", "plan_get", async {
            assert!(!crate::mcp::ask_owner::round_paused(home.path(), "dudu").await);
            entered.notify_one();
            finish.notified().await;
        }).await.unwrap();
    });
    let ask = async {
        entered.notified().await;
        let call = in_turn(home.path(), "dudu", &turn, None, async {
            crate::mcp::ask_owner::handle(&json!({"question":"格式？","options":["文字","表格"],"default_option":0}),
                home.path(), crate::mcp::RecordActor::Agent("dudu")).await
        });
        tokio::pin!(call);
        tokio::select! {
            out = &mut call => panic!("ask claimed while another tool was executing: {out}"),
            _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => {},
        }
        assert!(server.backend.asks.lock().unwrap().is_empty());
        finish.notify_one();
        assert_ne!(call.await["isError"], true);
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), async { tokio::join!(tool, ask); }).await.unwrap();
    assert_eq!(server.backend.asks.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn goal_ask_alias_forwards_without_legacy_goal_capability() {
    use crate::mcp::ask_owner::tests::{serve, register_turn, in_turn};
    let (home, _) = fixture("dudu", true, "in_progress").await;
    let server = serve(home.path(), "dudu").await;
    let turn = format!("alias-{}", uuid::Uuid::new_v4().simple());
    let _turn = register_turn("dudu", &turn, true).await;
    in_turn(home.path(), "dudu", &turn, None, async {
        assert!(crate::mcp::goal_ask::allowed(home.path(), "dudu").await);
        let result = crate::mcp::goal_ask::handle(&json!({"question":"格式？", "options":["文字", "表格"]}),
            home.path(), crate::mcp::RecordActor::Agent("dudu")).await;
        assert_ne!(result["isError"], true, "{result}");
        assert_eq!(server.backend.asks.lock().unwrap().len(), 1);
    }).await;
}
