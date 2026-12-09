//! Native resume authority checks through live RPC authorization and writes.
use super::agent_files_rpc_tests::{fixture, ok};
use super::*;

#[tokio::test]
async fn native_resume_owner_and_member_writes_are_refused() {
    let f = fixture().await;
    let path = f.home.join("agents/a1/agent.toml");
    let before = std::fs::read(&path).unwrap();
    for caller in [&f.owner_a, &f.owner_b, &f.operator, &f.viewer] {
        for setting in [json!({"runtime":{"native_resume":true}}), json!({"runtime.native_resume":true})] {
            let mut params = setting;
            params["agent_id"] = json!("a1");
            let frame = f.call("agents.update", params, caller).await;
            assert!(matches!(frame, WsFrame::Response { ok: false, .. }), "{frame:?}");
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
    }
    // The owner has authority for an ordinary field: the protected-field
    // denial above must not be an accidental blanket rejection of all writes.
    ok(&f.call("agents.update", json!({"agent_id":"a1", "icon":"🦊"}), &f.owner_a).await);
}

#[tokio::test]
async fn native_resume_admin_can_store_unsupported_preference_with_reason() {
    let f = fixture().await;
    ok(&f.call("agents.update", json!({"agent_id":"a1", "runtime":{"native_resume":true}}), &f.admin).await);
    let table: toml::Table = std::fs::read_to_string(f.home.join("agents/a1/agent.toml")).unwrap().parse().unwrap();
    assert_eq!(table["runtime"]["native_resume"].as_bool(), Some(true));
    // The existing read RPC is agents.inspect (the design calls it agents.get).
    let result = ok(&f.call("agents.inspect", json!({"agent_id":"a1"}), &f.owner_a).await);
    assert_eq!(result["native_resume"]["enabled"], false);
    assert_eq!(result["native_resume"]["supported"], false);
    assert_eq!(result["native_resume"]["unsupported_reason"], "unsupported_runtime");
    assert_eq!(result["settings"]["runtime"]["native_resume"], true);
}
