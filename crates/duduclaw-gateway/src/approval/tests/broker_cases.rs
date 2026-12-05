//! Unit tests for [`super`], moved verbatim out of the former `approval.rs` — broker cases.

use super::*;

#[test]
fn default_direction_tool_lists_absent_are_empty_not_everything() {
    for body in [
        "",                                    // no sections at all
        "[agent]\nname = \"a\"\n",             // no [capabilities]
        "[capabilities]\n",                    // section, no keys
        "[capabilities]\nscoped_tools = []\n", // unrelated sibling only
        "this is not toml {{{",                // malformed file
    ] {
        let dir = with_toml(body);
        assert!(approval_required_tools(&dir).is_empty(), "for {body:?}");
        assert!(irreversible_tools(&dir).is_empty(), "for {body:?}");
        assert!(maybe_irreversible_tools(&dir).is_empty(), "for {body:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // Missing file entirely — same direction.
    let dir = tmp_agent_dir();
    assert!(approval_required_tools(&dir).is_empty());
    assert!(irreversible_tools(&dir).is_empty());
    assert!(maybe_irreversible_tools(&dir).is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn default_direction_tool_lists_survive_wrong_types() {
    // The old `.and_then(|t| t.as_array())` ignored a non-array, and
    // `filter_map(as_str)` dropped non-string elements without failing.
    let dir = with_toml("[capabilities]\napproval_required_tools = \"Bash\"\n");
    assert!(
        approval_required_tools(&dir).is_empty(),
        "non-array ⇒ empty, not error"
    );
    std::fs::remove_dir_all(&dir).unwrap();

    let dir = with_toml("[capabilities]\nirreversible_tools = [\"a\", 7, \"b\"]\n");
    let set = irreversible_tools(&dir);
    assert_eq!(set.len(), 2, "non-string elements dropped, not fatal");
    assert!(set.contains("a") && set.contains("b"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn default_direction_auto_approve_install_is_fail_closed() {
    // Opposite direction from its section-mates: only an explicit `true`
    // disables the install-class approval gate.
    for body in [
        "",
        "[capabilities]\n",
        "[capabilities]\nauto_approve_install = false\n",
        "[capabilities]\nauto_approve_install = \"true\"\n", // wrong type
        "[capabilities]\nauto_approve_install = 1\n",        // wrong type
        "not toml [[[",
    ] {
        let dir = with_toml(body);
        assert!(
            !auto_approve_install(&dir),
            "gate must stay ON for {body:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    let dir = with_toml("[capabilities]\nauto_approve_install = true\n");
    assert!(
        auto_approve_install(&dir),
        "explicit true is the sole opt-out"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn default_direction_tool_lists_coexist_in_one_section() {
    // All four keys live in the SAME `[capabilities]` table as the
    // long-typed fields. Reading one must not disturb the others.
    let dir = with_toml(
        "[capabilities]\n\
             computer_use = true\n\
             approval_required_tools = [\"send_email\"]\n\
             irreversible_tools = [\"wire_transfer\"]\n\
             maybe_irreversible_tools = [\"post_message\"]\n\
             auto_approve_install = true\n",
    );
    assert!(tool_requires_approval(&dir, "send_email"));
    assert!(
        !tool_requires_approval(&dir, "send_email_draft"),
        "exact match only"
    );
    assert!(tool_is_irreversible(&dir, "wire_transfer"));
    assert!(tool_is_maybe_irreversible(&dir, "post_message"));
    assert!(auto_approve_install(&dir));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn request_creates_pending() {
    let b = broker();
    let id = b
        .request(
            "agent-1",
            "mcp_tool",
            "run Bash rm -rf",
            json!({"tool":"Bash"}),
            60,
        )
        .await
        .unwrap();
    assert_eq!(b.poll(&id).await.unwrap(), ApprovalStatus::Pending);
    let rec = b.get(&id).await.unwrap().unwrap();
    assert_eq!(rec.agent_id, "agent-1");
    assert_eq!(rec.payload, json!({"tool":"Bash"}));
    assert_eq!(rec.ttl_seconds, 60);
}

#[tokio::test(flavor = "current_thread")]
async fn non_positive_ttl_falls_back_to_default() {
    let b = broker();
    let id = b.request("a", "bus_task", "s", json!({}), 0).await.unwrap();
    let rec = b.get(&id).await.unwrap().unwrap();
    assert_eq!(rec.ttl_seconds, DEFAULT_TTL_SECONDS);
}

#[tokio::test(flavor = "current_thread")]
async fn decide_approve_transition() {
    let b = broker();
    let id = b
        .request("a", "mcp_tool", "s", json!({}), 60)
        .await
        .unwrap();
    b.decide(&id, true, "dashboard:alice").await.unwrap();
    assert_eq!(b.poll(&id).await.unwrap(), ApprovalStatus::Approved);
    let rec = b.get(&id).await.unwrap().unwrap();
    assert_eq!(rec.decided_by.as_deref(), Some("dashboard:alice"));
    assert!(rec.decided_at.is_some());
    assert!(rec.status.is_granted());
}

#[tokio::test(flavor = "current_thread")]
async fn decide_deny_transition() {
    let b = broker();
    let id = b
        .request("a", "mcp_tool", "s", json!({}), 60)
        .await
        .unwrap();
    b.decide(&id, false, "channel:user").await.unwrap();
    let status = b.poll(&id).await.unwrap();
    assert_eq!(status, ApprovalStatus::Denied);
    assert!(!status.is_granted());
}

#[tokio::test(flavor = "current_thread")]
async fn double_approve_refused() {
    let b = broker();
    let id = b
        .request("a", "mcp_tool", "s", json!({}), 60)
        .await
        .unwrap();
    b.decide(&id, true, "u1").await.unwrap();
    // Second decide on a terminal state is refused (no silent flip).
    let err = b.decide(&id, true, "u2").await.unwrap_err();
    assert!(err.contains("terminal"), "unexpected: {err}");
    // And a contradictory decision is likewise refused.
    assert!(b.decide(&id, false, "u3").await.is_err());
    // Original decider is preserved.
    let rec = b.get(&id).await.unwrap().unwrap();
    assert_eq!(rec.decided_by.as_deref(), Some("u1"));
    assert_eq!(rec.status, ApprovalStatus::Approved);
}

#[tokio::test(flavor = "current_thread")]
async fn decide_missing_id_errs() {
    let b = broker();
    let ghost = ApprovalId::new();
    assert!(b.decide(&ghost, true, "u").await.is_err());
}

#[tokio::test(flavor = "current_thread")]
async fn ttl_expiry_treated_as_deny() {
    let b = broker();
    // ttl of 0 would default; force an already-expired row via -1 stored
    // directly is not possible through request(), so insert manually.
    let rec = ApprovalRecord {
        id: ApprovalId::new(),
        agent_id: "a".into(),
        action_kind: "bus_task".into(),
        summary: "s".into(),
        payload: json!({}),
        status: ApprovalStatus::Pending,
        // created 10 minutes ago with 1s ttl ⇒ long expired.
        created_at: (Utc::now() - chrono::Duration::seconds(600)).to_rfc3339(),
        decided_at: None,
        decided_by: None,
        ttl_seconds: 1,
        notify_channel: None,
        notify_chat_id: None,
        reminded_at: None,
        simulation: None,
        request_kind: crate::approval::RequestKind::Approval,
        binding: None,
        answer: None,
        invalidated_reason: None,
        on_behalf_of: None,
        execution_result: None,
    };
    let id = rec.id.clone();
    b.store.insert(&rec).await.unwrap();

    // expire_stale sweeps it.
    let n = b.expire_stale().await.unwrap();
    assert_eq!(n, 1);
    let status = b.poll(&id).await.unwrap();
    assert_eq!(status, ApprovalStatus::Expired);
    assert!(
        !status.is_granted(),
        "expired must NOT be granted (fail-closed)"
    );
    let stored = b.get(&id).await.unwrap().unwrap();
    assert_eq!(stored.decided_by.as_deref(), Some(DECIDED_BY_TTL));
}

#[tokio::test(flavor = "current_thread")]
async fn poll_expires_stale_on_read() {
    let b = broker();
    let rec = ApprovalRecord {
        id: ApprovalId::new(),
        agent_id: "a".into(),
        action_kind: "bus_task".into(),
        summary: "s".into(),
        payload: json!({}),
        status: ApprovalStatus::Pending,
        created_at: (Utc::now() - chrono::Duration::seconds(600)).to_rfc3339(),
        decided_at: None,
        decided_by: None,
        ttl_seconds: 1,
        notify_channel: None,
        notify_chat_id: None,
        reminded_at: None,
        simulation: None,
        request_kind: crate::approval::RequestKind::Approval,
        binding: None,
        answer: None,
        invalidated_reason: None,
        on_behalf_of: None,
        execution_result: None,
    };
    let id = rec.id.clone();
    b.store.insert(&rec).await.unwrap();
    // poll() alone (no explicit sweep) must observe Expired.
    assert_eq!(b.poll(&id).await.unwrap(), ApprovalStatus::Expired);
}

#[tokio::test(flavor = "current_thread")]
async fn list_pending_filters_by_agent() {
    let b = broker();
    b.request("agent-a", "mcp_tool", "s", json!({}), 60)
        .await
        .unwrap();
    b.request("agent-a", "bus_task", "s", json!({}), 60)
        .await
        .unwrap();
    b.request("agent-b", "mcp_tool", "s", json!({}), 60)
        .await
        .unwrap();

    let all = b.list_pending(None).await.unwrap();
    assert_eq!(all.len(), 3);
    let only_a = b.list_pending(Some("agent-a")).await.unwrap();
    assert_eq!(only_a.len(), 2);
    assert!(only_a.iter().all(|r| r.agent_id == "agent-a"));

    // Decided rows drop out of pending.
    let id = only_a[0].id.clone();
    b.decide(&id, true, "u").await.unwrap();
    assert_eq!(b.list_pending(Some("agent-a")).await.unwrap().len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn list_pending_sweeps_expired() {
    let b = broker();
    // one live, one already-expired
    b.request("a", "mcp_tool", "live", json!({}), 60)
        .await
        .unwrap();
    let stale = ApprovalRecord {
        id: ApprovalId::new(),
        agent_id: "a".into(),
        action_kind: "bus_task".into(),
        summary: "stale".into(),
        payload: json!({}),
        status: ApprovalStatus::Pending,
        created_at: (Utc::now() - chrono::Duration::seconds(600)).to_rfc3339(),
        decided_at: None,
        decided_by: None,
        ttl_seconds: 1,
        notify_channel: None,
        notify_chat_id: None,
        reminded_at: None,
        simulation: None,
        request_kind: crate::approval::RequestKind::Approval,
        binding: None,
        answer: None,
        invalidated_reason: None,
        on_behalf_of: None,
        execution_result: None,
    };
    b.store.insert(&stale).await.unwrap();
    let pending = b.list_pending(None).await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].summary, "live");
}

#[tokio::test(flavor = "current_thread")]
async fn await_decision_returns_promptly_when_decided() {
    let b = broker();
    let id = b
        .request("a", "mcp_tool", "s", json!({}), 60)
        .await
        .unwrap();
    let b2 = b.clone();
    let id2 = id.clone();
    // decide almost immediately from another task
    tokio::spawn(async move {
        b2.decide(&id2, true, "u").await.unwrap();
    });
    let status = b
        .await_decision(&id, Duration::from_millis(5))
        .await
        .unwrap();
    assert_eq!(status, ApprovalStatus::Approved);
}

#[tokio::test(flavor = "current_thread")]
async fn await_decision_returns_expired_past_ttl() {
    let b = broker();
    // insert an already-expired pending row
    let rec = ApprovalRecord {
        id: ApprovalId::new(),
        agent_id: "a".into(),
        action_kind: "bus_task".into(),
        summary: "s".into(),
        payload: json!({}),
        status: ApprovalStatus::Pending,
        created_at: (Utc::now() - chrono::Duration::seconds(600)).to_rfc3339(),
        decided_at: None,
        decided_by: None,
        ttl_seconds: 1,
        notify_channel: None,
        notify_chat_id: None,
        reminded_at: None,
        simulation: None,
        request_kind: crate::approval::RequestKind::Approval,
        binding: None,
        answer: None,
        invalidated_reason: None,
        on_behalf_of: None,
        execution_result: None,
    };
    let id = rec.id.clone();
    b.store.insert(&rec).await.unwrap();
    let status = b
        .await_decision(&id, Duration::from_millis(5))
        .await
        .unwrap();
    assert_eq!(status, ApprovalStatus::Expired);
}

// Written for F1; not run (the review task prohibits builds/tests).
#[tokio::test(flavor = "current_thread")]
async fn approval_sinks_mask_display_and_refuse_nested_credentials() {
    let b = broker();
    let id = b.request_with_simulation(
        "alice", "send", "password: fixture-summary", json!({"body":"hello"}), 300,
        json!({"world_state_change":"password: fixture-simulation",
            "risk_points":["token: fixture-risk"]}),
    ).await.unwrap();
    let rec = b.get(&id).await.unwrap().unwrap();
    assert!(!rec.summary.contains("fixture-summary"));
    let simulation = rec.simulation.as_ref().unwrap().to_string();
    assert!(!simulation.contains("fixture-simulation"));
    assert!(!simulation.contains("fixture-risk"));
    assert_eq!(rec.payload, json!({"body":"hello"}));

    let mut direct = rec.clone();
    direct.id = ApprovalId::new();
    direct.payload = json!({"nested":{"password": format!("sk-{}", "x".repeat(40))}});
    assert_eq!(b.store.insert(&direct).await.unwrap_err(),
        "credentials are not accepted in approval payloads");
    assert!(b.get(&direct.id).await.unwrap().is_none());
    assert!(b.store.replace_text(&id, "safe", &direct.payload).await.is_err());
    assert_eq!(b.get(&id).await.unwrap().unwrap().payload, rec.payload);
}

/// Move a row's `created_at` `secs` into the past (TTL tests).
async fn backdate(b: &ApprovalBroker, id: &ApprovalId, secs: i64) {
    let at = (Utc::now() - chrono::Duration::seconds(secs)).to_rfc3339();
    b.store
        .conn
        .lock()
        .await
        .execute("UPDATE approvals SET created_at=?1 WHERE id=?2", rusqlite::params![at, id.as_str()])
        .unwrap();
}

/// RM-027 round 3, finding 5: the decision lease is exclusive, keeps the TTL
/// sweep / plain deciders / `withdraw` off the row, cannot be taken or
/// renewed past the TTL, and records a decision whose effect landed inside
/// it even when the TTL passed meanwhile.
#[tokio::test(flavor = "current_thread")]
async fn a_decision_lease_holds_off_the_ttl_sweep_and_other_deciders() {
    let b = broker();
    let id = b.request("a", "org_change", "s", json!({}), 60).await.unwrap();
    let lease = b.take_decision_lease(&id, 30).await.unwrap().expect("a live pending row can be leased");
    assert!(b.take_decision_lease(&id, 30).await.unwrap().is_none(), "the lease is exclusive");
    assert!(b.decide(&id, false, "someone").await.is_err(), "a plain decider must not race the holder");
    assert!(!b.withdraw(&id, "system:withdraw").await.unwrap());

    // The TTL passes while the lease holds the row: the sweep leaves it alone…
    backdate(&b, &id, 600).await;
    assert_eq!(b.expire_stale().await.unwrap(), 0);
    assert_eq!(b.poll(&id).await.unwrap(), ApprovalStatus::Pending);
    // …the holder may not start applying past the TTL (renew refuses)…
    assert!(!b.renew_decision_lease(&id, &lease, 30).await.unwrap());
    // …but an outcome that landed inside the lease is recorded.
    b.decide_with_lease(&id, &lease, true, "dashboard:admin").await.unwrap();
    assert_eq!(b.get(&id).await.unwrap().unwrap().status, ApprovalStatus::Approved);
    assert!(b.take_decision_lease(&id, 30).await.unwrap().is_none(), "a decided row cannot be leased");

    // An expired row cannot be leased at all.
    let late = b.request("a", "org_change", "s", json!({}), 60).await.unwrap();
    backdate(&b, &late, 600).await;
    assert!(b.take_decision_lease(&late, 30).await.unwrap().is_none());

    // A released lease frees the row (the sweep expires it) and cannot decide.
    let freed = b.request("a", "org_change", "s", json!({}), 60).await.unwrap();
    let held = b.take_decision_lease(&freed, 30).await.unwrap().unwrap();
    assert!(b.renew_decision_lease(&freed, &held, 30).await.unwrap(), "a live lease inside the TTL renews");
    b.release_decision_lease(&freed, &held).await;
    backdate(&b, &freed, 600).await;
    assert_eq!(b.expire_stale().await.unwrap(), 2);
    assert_eq!(b.get(&freed).await.unwrap().unwrap().status, ApprovalStatus::Expired);
    assert!(b.decide_with_lease(&freed, &held, true, "x").await.is_err());
}

/// RM-027 round 4, finding 3: a lease renewed once lapses during a long
/// internal wait (an `agent.toml` lock) and the sweep expires the card under
/// a commit that is still landing. The keeper renews it for the whole
/// decision — after `mark_committed` even past the TTL — so the terminal
/// decision is recorded under it.
#[tokio::test(flavor = "current_thread")]
async fn a_kept_lease_outlives_its_length_and_the_ttl_once_committed() {
    let b = broker();
    // Control: a 1 s lease left alone lapses and the sweep takes the row.
    let bare = b.request("a", "org_change", "s", json!({}), 60).await.unwrap();
    let bare_lease = b.take_decision_lease(&bare, 1).await.unwrap().unwrap();
    backdate(&b, &bare, 600).await;
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    assert_eq!(b.expire_stale().await.unwrap(), 1);
    assert!(b.decide_with_lease(&bare, &bare_lease, true, "x").await.is_err());

    // Kept and committed: alive well past its 1 s length and past the TTL.
    let id = b.request("a", "org_change", "s", json!({}), 60).await.unwrap();
    let lease = b.take_decision_lease(&id, 1).await.unwrap().unwrap();
    let keeper = b.keep_decision_lease(&id, &lease, 1, std::time::Duration::from_secs(60));
    keeper.mark_committed();
    backdate(&b, &id, 600).await;
    tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
    assert!(!keeper.lost());
    assert_eq!(b.expire_stale().await.unwrap(), 0, "the sweep must stay off a kept lease");
    assert_eq!(b.poll(&id).await.unwrap(), ApprovalStatus::Pending);
    b.decide_with_lease(&id, &lease, true, "dashboard:admin").await.unwrap();
    drop(keeper);
    assert_eq!(b.get(&id).await.unwrap().unwrap().status, ApprovalStatus::Approved);

    // Kept but NOT committed: the in-TTL renewal refuses once the TTL
    // passed — the keeper reports the loss, the lease lapses, the sweep
    // expires the row (nothing may be committed under it any more).
    let early = b.request("a", "org_change", "s", json!({}), 60).await.unwrap();
    let early_lease = b.take_decision_lease(&early, 1).await.unwrap().unwrap();
    let keeper = b.keep_decision_lease(&early, &early_lease, 1, std::time::Duration::from_secs(60));
    backdate(&b, &early, 600).await;
    tokio::time::sleep(std::time::Duration::from_millis(1600)).await;
    assert!(keeper.lost());
    assert!(!b.renew_decision_lease(&early, &early_lease, 1).await.unwrap());
    assert_eq!(b.expire_stale().await.unwrap(), 1);
    drop(keeper);
}

/// RM-027 round 5, finding 1: after `mark_committed` the keeper used to
/// extend the lease forever, so a holder stuck after its commit kept the
/// card pending (and `await_decision` waiting) indefinitely. A committed
/// lease now lives at most `committed_max`: it is held up to the cap, then
/// the keeper stops (`expired`), the lease lapses, the TTL sweep can expire
/// the row and a recovery can take a lease of its own.
#[tokio::test(flavor = "current_thread")]
async fn committed_lease_has_max_lifetime() {
    let b = broker();
    let id = b.request("a", "org_change", "s", json!({}), 60).await.unwrap();
    let lease = b.take_decision_lease(&id, 1).await.unwrap().unwrap();
    let keeper = b.keep_decision_lease(&id, &lease, 1, std::time::Duration::from_millis(1500));
    keeper.mark_committed();
    // Past the TTL, so only the lease keeps the row pending.
    backdate(&b, &id, 600).await;

    // Inside the cap: still held (past its 1 s length).
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    assert!(!keeper.expired());
    assert_eq!(b.expire_stale().await.unwrap(), 0, "held inside the committed lifetime");

    // Past the cap (+ the last ≤ 1 s grant + a tick): stopped and lapsed.
    tokio::time::sleep(std::time::Duration::from_millis(2600)).await;
    assert!(keeper.expired(), "the keeper must stop at the committed cap");
    assert!(!b.extend_decision_lease(&id, &lease, 1).await.unwrap(), "the lease lapsed");
    assert!(b.decide_with_lease(&id, &lease, true, "x").await.is_err());
    // The row is free again: the sweep records the honest TTL outcome.
    assert_eq!(b.expire_stale().await.unwrap(), 1);
    assert_eq!(b.get(&id).await.unwrap().unwrap().status, ApprovalStatus::Expired);
    drop(keeper);

    // Inside the TTL, a recovery can take its own lease once the cap ran out.
    let live = b.request("a", "org_change", "s", json!({}), 3600).await.unwrap();
    let first = b.take_decision_lease(&live, 1).await.unwrap().unwrap();
    let keeper = b.keep_decision_lease(&live, &first, 1, std::time::Duration::from_millis(500));
    keeper.mark_committed();
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    assert!(b.take_decision_lease(&live, 1).await.unwrap().is_none(), "still held right at the cap");
    tokio::time::sleep(std::time::Duration::from_millis(2400)).await;
    assert!(keeper.expired());
    let recovery = b.take_decision_lease(&live, 30).await.unwrap().expect("a recovery takes its own lease after the cap");
    b.decide_with_lease(&live, &recovery, true, "dashboard:admin").await.unwrap();
    drop(keeper);
}

/// RM-027 round 4, finding 3: `await_decision` past the deadline used to
/// return `Expired` even when its expiry UPDATE affected no row (a live
/// lease held it — its holder was committing an approval). It now re-reads
/// the authoritative status and keeps waiting for the holder.
#[tokio::test(flavor = "current_thread")]
async fn await_decision_does_not_report_expired_under_a_live_lease() {
    let b = broker();
    let id = b.request("a", "org_change", "s", json!({}), 60).await.unwrap();
    let lease = b.take_decision_lease(&id, 30).await.unwrap().unwrap();
    backdate(&b, &id, 600).await;
    let waiter = {
        let b = b.clone();
        let id = id.clone();
        tokio::spawn(async move { b.await_decision(&id, std::time::Duration::from_millis(50)).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert!(!waiter.is_finished(), "a row held by a live lease is not expired");
    b.decide_with_lease(&id, &lease, true, "dashboard:admin").await.unwrap();
    let status = tokio::time::timeout(std::time::Duration::from_secs(5), waiter).await.unwrap().unwrap().unwrap();
    assert_eq!(status, ApprovalStatus::Approved);

    // Without a lease the expiry lands and is reported.
    let lone = b.request("a", "org_change", "s", json!({}), 60).await.unwrap();
    backdate(&b, &lone, 600).await;
    assert_eq!(
        b.await_decision(&lone, std::time::Duration::from_millis(50)).await.unwrap(),
        ApprovalStatus::Expired
    );
}

#[tokio::test]
async fn structural_payload_fields_and_context_only_values_keep_exact_authority() {
    let b = broker();
    let payload = json!({"token":"authority-revision", "secret":"marker",
        "nested":{"password":"not-a-provider-key"}, "note":"token: workflow-revision"});
    let id = b.request("alice", "send", "password: display-secret", payload.clone(), 300)
        .await.unwrap();
    let rec = b.get(&id).await.unwrap().unwrap();
    assert_eq!(rec.payload, payload);
    assert!(!rec.summary.contains("display-secret"));
}


#[tokio::test]
async fn fresh_and_existing_store_reopen_and_decide() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!duduclaw_core::private_sqlite::approvals_db_path(dir.path()).exists());
    let first = ApprovalBroker::open(dir.path()).unwrap();
    let second = ApprovalBroker::open(dir.path()).unwrap();
    let id = first.request("alice", "mcp_tool", "test", json!({}), 60).await.unwrap();
    second.decide(&id, true, "dashboard:admin").await.unwrap();
    assert_eq!(first.poll(&id).await.unwrap(), ApprovalStatus::Approved);
    drop(first);
    drop(second);

    let first = ApprovalBroker::open(dir.path()).unwrap();
    let second = ApprovalBroker::open(dir.path()).unwrap();
    assert_eq!(first.poll(&id).await.unwrap(), ApprovalStatus::Approved);
    let id = second.request("alice", "mcp_tool", "test", json!({}), 60).await.unwrap();
    first.decide(&id, false, "dashboard:admin").await.unwrap();
    assert_eq!(second.poll(&id).await.unwrap(), ApprovalStatus::Denied);
}

#[tokio::test]
async fn legacy_store_migrates_and_reopens_with_approval_intact() {
    let dir = tempfile::tempdir().unwrap();
    let conn = Connection::open(dir.path().join("approvals.db")).unwrap();
    conn.execute_batch("CREATE TABLE approvals (
        id TEXT PRIMARY KEY, agent_id TEXT NOT NULL, action_kind TEXT NOT NULL,
        summary TEXT NOT NULL, payload TEXT NOT NULL DEFAULT '{}',
        status TEXT NOT NULL DEFAULT 'pending', created_at TEXT NOT NULL,
        decided_at TEXT, decided_by TEXT, ttl_seconds INTEGER NOT NULL DEFAULT 3600);").unwrap();
    conn.execute("INSERT INTO approvals(id,agent_id,action_kind,summary,created_at)
        VALUES('legacy','alice','mcp_tool','legacy approval',?1)", [Utc::now().to_rfc3339()]).unwrap();
    drop(conn);

    let first = ApprovalBroker::open(dir.path()).unwrap();
    let second = ApprovalBroker::open(dir.path()).unwrap();
    let id = ApprovalId::from("legacy".to_string());
    second.decide(&id, true, "dashboard:admin").await.unwrap();
    assert_eq!(first.poll(&id).await.unwrap(), ApprovalStatus::Approved);
    let id = first.request("alice", "mcp_tool", "test", json!({}), 60).await.unwrap();
    second.decide(&id, true, "dashboard:admin").await.unwrap();
    assert_eq!(first.poll(&id).await.unwrap(), ApprovalStatus::Approved);
}

#[tokio::test]
async fn execution_result_write_once_uses_exact_card_id_and_kind() {
    let b = broker();
    let admin = uuid::Uuid::new_v4().to_string();
    let payload = json!({"admin_user_id":admin, "name":"admin_settings_propose", "items":[]});
    let binding = ExecutionBinding {
        schema_version:1, run_id:uuid::Uuid::new_v4().to_string(), run_origin_kind:"ingress".into(),
        actor_principal:"a".into(), conversation_audience:ConversationAudience::Private,
        decision_context:DecisionContext { channel:"webchat".into(), account_id:"dashboard".into(),
            conversation_id:"execution-result-fixture".into(), principal_id:admin.clone() },
        task_id:None, task_revision:None, task_snapshot_hash:None,
        payload_hash:payload_hash(&payload), policy_revision:"fixture".into(),
        cwd:None, environment_hash:"fixture".into(), file_hashes:Default::default(),
        expires_at:(Utc::now() + chrono::Duration::seconds(300)).to_rfc3339(),
        resume_handler:"live_only_v1".into(), resume_version:1,
    };
    let principal = duduclaw_core::HumanPrincipal::user(&admin).unwrap().to_string();
    let id = crate::on_behalf_of::ON_BEHALF_OF.scope(Some(principal),
        b.request_admin_ai(ApprovalId::new(), "a", payload, binding)).await.unwrap();
    let other = b.request("a", "mcp_call", "other", json!({}), 300).await.unwrap();
    let result = json!({"outcome":"complete", "reason":null, "completed":1,
        "not_executed":0, "message":"已完成 1 項設定變更。", "items":[]});
    assert!(!b.set_execution_result_once(&ApprovalId::from(format!("{}-suffix", id.as_str())), &result).await.unwrap());
    assert!(!b.set_execution_result_once(&other, &result).await.unwrap());
    let mut audit_result = result.clone();
    audit_result["admin_user_id"] = json!("user-id-canary");
    audit_result["token"] = json!("token-canary");
    audit_result["items"] = json!([{"seq":1, "result":"complete", "error":null,
        "target":"internal-target", "before":"user-id-canary", "after":"token-canary"}]);
    let mut expected = result.clone();
    expected["items"] = json!([{"seq":1, "result":"complete", "error":null}]);
    assert!(b.set_execution_result_once(&id, &audit_result).await.unwrap());
    assert!(!b.set_execution_result_once(&id, &json!({"outcome":"voided"})).await.unwrap());
    let stored = b.get(&id).await.unwrap().unwrap().execution_result.unwrap();
    assert_eq!(stored, expected);
    for secret in ["user-id-canary", "token-canary", "internal-target"] {
        assert!(!stored.to_string().contains(secret));
    }
    assert_eq!(b.get(&other).await.unwrap().unwrap().execution_result, None);
}
