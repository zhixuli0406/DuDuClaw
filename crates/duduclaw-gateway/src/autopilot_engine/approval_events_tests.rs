//! Isolated stores and synthetic employees. The engine writes to a local queue only.
use super::*;
use crate::approval::{ApprovalBroker, ApprovalId, DecisionContext, ExecutionBinding, RequestKind};
use crate::approval::lifecycle::{CREATED, RESOLVED};
use crate::autopilot_scope::{QueueGate, approval_queue_gate};
use crate::autopilot_store::approval_queue::{HandoffResult, HandoffUpdate};
use crate::dept_grants::{GrantGroup, tests::{Fixture, fixture}};
use chrono::{Duration as Delta, Utc};
use duduclaw_auth::AccessLevel;
use serde_json::json;

struct Harness {
    fixture: Fixture,
    broker: Arc<ApprovalBroker>,
    store: Arc<AutopilotStore>,
    tasks: Arc<TaskStore>,
    queue: Arc<MessageQueue>,
}

impl Harness {
    async fn new() -> Self {
        let fixture = fixture().await;
        duduclaw_core::gateway_instance::acquire(&fixture.home).unwrap();
        let store = Arc::new(AutopilotStore::open(&fixture.home).unwrap());
        fixture.h.set_autopilot_store(store.clone()).await;
        Self {
            broker: Arc::new(ApprovalBroker::open(&fixture.home).unwrap()),
            store,
            tasks: Arc::new(TaskStore::open(&fixture.home).unwrap()),
            queue: Arc::new(MessageQueue::open(&fixture.home).unwrap()),
            fixture,
        }
    }

    fn engine(&self, broker: Arc<ApprovalBroker>) -> AutopilotEngine {
        let (_, rx) = broadcast::channel(4);
        AutopilotEngine::new(self.fixture.home.clone(), self.store.clone(), self.tasks.clone(),
            Some(self.queue.clone()), rx).with_approval_broker(broker)
    }

    async fn request(&self, agent: &str) -> ApprovalId {
        self.broker.request(agent, "approval_rule_fixture", "synthetic summary",
            json!({"private_body":"omit this from the event"}), 60).await.unwrap()
    }

    async fn install_rule(&self, trigger: &str, action: Value, dept: bool) -> AutopilotRuleRow {
        let status = if trigger == CREATED { "pending" } else { "approved" };
        self.install_rule_for_status(trigger, action, dept, status).await
    }

    async fn install_rule_for_status(&self, trigger: &str, action: Value, dept: bool, status: &str) -> AutopilotRuleRow {
        let ctx = if dept { &self.fixture.mgr_a } else { &self.fixture.admin };
        let params = json!({"name":"local rule","trigger_event":trigger,"action":action,
            "conditions":{"field":"status","op":"eq","value":status}});
        let frame = self.fixture.h.handle_department_autopilot(
            "autopilot.create",
            if dept { let mut p = params; p["owner_department"] = json!("sales"); p } else { params },
            ctx,
        ).await;
        let crate::protocol::WsFrame::Response { ok: true, payload: Some(body), .. } = frame else {
            panic!("rule create failed: {frame:?}");
        };
        self.store.get_rule(body["rule"]["id"].as_str().unwrap()).await.unwrap().unwrap()
    }

    fn allow_manager(&self, target: &str) {
        let user = &self.fixture.mgr_a.user_id;
        self.fixture.db.bind_agent(user, "a1", AccessLevel::Viewer).unwrap();
        self.fixture.db.bind_agent(user, target, AccessLevel::Operator).unwrap();
    }
}

fn delegate(target: &str) -> Value {
    json!({"type":"delegate","target_agent":target,"prompt":"{approval_id} {status}"})
}

#[tokio::test]
async fn approval_events_lifecycle_restart_and_projection() {
    let h = Harness::new().await;
    let created_rule = h.install_rule(CREATED, delegate("a2"), false).await;
    let resolved_rule = h.install_rule(RESOLVED, delegate("a2"), false).await;
    let id = h.request("a1").await;
    h.broker.decide(&id, true, "fixture").await.unwrap();
    assert!(h.broker.decide(&id, true, "fixture").await.is_err());
    let pending = h.broker.pending_rule_events().await.unwrap();
    assert_eq!(pending.iter().map(|r| (r.name(), r.status())).collect::<Vec<_>>(),
        [(CREATED, "pending"), (RESOLVED, "approved")]);
    assert_ne!(pending[0].event_id(), pending[1].event_id());

    let denied = h.request("a1").await;
    h.broker.decide(&denied, false, "system:cancel:webchat_turn").await.unwrap();
    let cancelled = crate::approval::scope_turn("session-1", "turn-1", h.request("a1")).await;
    // Metadata left by an older generation with the same approval id has no
    // authority to cancel or keep the new generation alive.
    h.broker.connection_for_tests().lock().await.execute(
        "INSERT INTO approval_turn_origins VALUES (?1,'old-session','old-turn'),(?1,'old-session','still-open')",
        [cancelled.as_str()],
    ).unwrap();
    assert_eq!(h.broker.withdraw_turn("old-session", "old-turn").await.unwrap().withdrawn, 0);
    assert_eq!(h.broker.withdraw_turn("session-1", "turn-1").await.unwrap().withdrawn, 1);
    assert_eq!(h.broker.withdraw_turn("session-1", "turn-1").await.unwrap().withdrawn, 0);
    let expired = h.request("a1").await;
    h.broker.connection_for_tests().lock().await.execute(
        "UPDATE approvals SET created_at='2001-01-01T00:00:00Z' WHERE id=?1", [expired.as_str()],
    ).unwrap();
    assert_eq!(h.broker.poll(&expired).await.unwrap().as_str(), "expired");
    let events = h.broker.pending_rule_events().await.unwrap();
    let statuses: Vec<_> = events.iter().filter(|r| r.name() == RESOLVED)
        .map(|r| (r.approval_id.as_str(), r.status())).collect();
    assert_eq!(statuses, [(id.as_str(), "approved"), (denied.as_str(), "denied"),
        (cancelled.as_str(), "cancelled"), (expired.as_str(), "expired")]);

    // Simulate a crash after durable acceptance but before acknowledging the receipt.
    let engine = h.engine(h.broker.clone());
    let event = AutopilotEvent::ApprovalLifecycle(pending[0].clone());
    let event_id = pending[0].event_id();
    let fields = event.to_fields();
    assert_eq!(json!(fields), json!({"event":CREATED,"event_id":event_id,"approval_id":id.as_str(),
        "agent_id":"a1","status":"pending"}));
    engine.process_ordinary_rules(&event, Some(DurableDelivery::Approval(&event_id))).await.unwrap();
    drop(engine);

    let broker = Arc::new(ApprovalBroker::open(&h.fixture.home).unwrap());
    let restarted = h.engine(broker.clone());
    restarted.process_approval_outbox().await.unwrap();
    restarted.process_approval_outbox().await.unwrap();
    assert!(broker.pending_rule_events().await.unwrap().is_empty());
    assert_eq!(h.store.list_runs_for_rule(&created_rule.id, 20).await.unwrap().len(), 3);
    assert_eq!(h.store.list_runs_for_rule(&resolved_rule.id, 20).await.unwrap().len(), 1);
    restarted.resume_runs_once(Utc::now()).await.unwrap();
    restarted.resume_runs_once(Utc::now()).await.unwrap();
    let messages = h.queue.pending_messages(20).await.unwrap();
    assert_eq!(messages.len(), 4);
    for message in messages {
        assert_eq!(message.target, "a2");
        assert!(crate::autopilot_scope::queued_work_allowed(&h.fixture.home, &message).await);
        assert!(!message.payload.contains("synthetic summary") && !message.payload.contains("private_body"));
    }
}

#[tokio::test]
async fn approval_events_keyed_retry_and_new_generation() {
    let h = Harness::new().await;
    let rule = h.install_rule(CREATED, delegate("a2"), false).await;
    let payload = json!({"name":"fixture"});
    let binding = ExecutionBinding {
        schema_version: 1, run_id: "run-1".into(), run_origin_kind: "ingress".into(),
        actor_principal: "a1".into(), conversation_audience: crate::approval::ConversationAudience::Private,
        decision_context: DecisionContext { channel: "webchat".into(), account_id: "dashboard".into(),
            conversation_id: "fixture".into(), principal_id: "synthetic".into() },
        task_id: None, task_revision: None, task_snapshot_hash: None,
        payload_hash: crate::approval::payload_hash(&payload),
        policy_revision: crate::approval::policy_revision(&h.fixture.home, "a1").unwrap(),
        cwd: None, environment_hash: "fixture".into(), file_hashes: Default::default(),
        expires_at: (Utc::now() + Delta::minutes(2)).to_rfc3339(),
        resume_handler: "live_only_v1".into(), resume_version: 1,
    };
    let request = || h.broker.request_bound_keyed(
        "synthetic-key", RequestKind::Approval, "a1", "fixture", payload.clone(), binding.clone(),
    );
    let id = request().await.unwrap();
    assert_eq!(request().await.unwrap(), id);
    let mut pending = h.broker.pending_rule_events().await.unwrap();
    assert_eq!(pending.len(), 1);
    let first = pending.remove(0);
    let engine = h.engine(h.broker.clone());
    engine.process_approval_outbox().await.unwrap();
    assert!(h.broker.connection_for_tests().lock().await.execute(
        "DELETE FROM approvals WHERE id=?1", [id.as_str()],
    ).is_err());

    // Pair a fresh approval authority with the retained run ledger, as after
    // replacing a backup. The broker still derives the same keyed card id.
    let replacement = Harness::new().await;
    let mut next_binding = binding;
    next_binding.policy_revision = crate::approval::policy_revision(&replacement.fixture.home, "a1").unwrap();
    assert_eq!(replacement.broker.request_bound_keyed(
        "synthetic-key", RequestKind::Approval, "a1", "fixture", payload, next_binding,
    ).await.unwrap(), id);
    let second = replacement.broker.pending_rule_events().await.unwrap().remove(0);
    assert_ne!(first.event_id(), second.event_id());
    let fields = AutopilotEvent::ApprovalLifecycle(first).to_fields();
    assert!(crate::approval::lifecycle::live_card(&replacement.fixture.home, CREATED, &fields).is_none());
    let (_, rx) = broadcast::channel(4);
    let restored = AutopilotEngine::new(replacement.fixture.home.clone(), h.store.clone(),
        replacement.tasks.clone(), Some(replacement.queue.clone()), rx)
        .with_approval_broker(replacement.broker.clone());
    restored.process_approval_outbox().await.unwrap();
    assert_eq!(h.store.list_runs_for_rule(&rule.id, 20).await.unwrap().len(), 2);
    restored.resume_runs_once(Utc::now()).await.unwrap();
    assert_eq!(replacement.queue.pending_messages(20).await.unwrap().len(), 1);
    replacement.broker.decide_bound_dashboard(&id, &replacement.fixture.admin, false).await.unwrap();
    let decided = replacement.broker.pending_rule_events().await.unwrap().remove(0);
    assert_eq!((decided.name(), decided.status()), (RESOLVED, "denied"));
    assert_eq!(decided.event_id().split_once(':').unwrap().0, second.event_id().split_once(':').unwrap().0);
}

#[tokio::test]
async fn approval_events_external_ingress_and_old_records_stay_inert() {
    let h = Harness::new().await;
    // New rule definitions do not replay approvals that predate their creation.
    h.request("a1").await;
    let rule = h.install_rule(CREATED, delegate("a2"), false).await;
    let fake = json!({"event_id":"spoof", "approval_id":"spoof", "agent_id":"a1","status":"approved",
        "origin":{"gateway":true}});
    let engine = h.engine(h.broker.clone());
    for name in [CREATED, RESOLVED, "approval.created", "approval.decided"] {
        assert!(row_to_event(name, &fake.to_string()).is_none());
        let mut wire = fake.clone();
        wire["kind"] = json!(name);
        assert!(serde_json::from_value::<AutopilotEvent>(wire).is_err());
        assert!(!crate::cep_matcher::KNOWN_EVENT_NAMES.contains(&name));
    }
    assert!(serde_json::from_value::<AutopilotEvent>(json!({"kind":"approval_lifecycle","event":fake})).is_err());
    engine.process_event(&AutopilotEvent::CepTrigger {
        rule_id:rule.id.clone(), then_event:CREATED.into(), fields:fake,
    }).await.unwrap();
    let old = ApprovalId::new();
    h.broker.connection_for_tests().lock().await.execute(
        "INSERT INTO approvals (id,agent_id,action_kind,summary,created_at) VALUES (?1,'a1','legacy','fixture',?2)",
        rusqlite::params![old.as_str(), Utc::now().to_rfc3339()],
    ).unwrap();
    h.broker.decide(&old, false, "fixture").await.unwrap();
    h.broker.request("a1", crate::autopilot_approval::ACTION_KIND, "synthetic", json!({}), 60).await.unwrap();
    assert_eq!(h.broker.pending_rule_events().await.unwrap().len(), 1);
    engine.process_approval_outbox().await.unwrap();
    assert!(h.broker.pending_rule_events().await.unwrap().is_empty());
    assert!(h.store.list_runs_for_rule(&rule.id, 20).await.unwrap().is_empty());
}

#[tokio::test]
async fn approval_events_department_scope_and_revocation_in_flight() {
    let h = Harness::new().await;
    h.allow_manager("a2");
    let rule = h.install_rule(CREATED, json!({"type":"steps","steps":[
        delegate("a2"), {"type":"wait","minutes":1}, delegate("a2"),
    ]}), true).await;
    let engine = h.engine(h.broker.clone());
    h.request("b1").await;
    engine.process_approval_outbox().await.unwrap();
    assert!(h.store.list_runs_for_rule(&rule.id, 20).await.unwrap().is_empty());
    h.request("a1").await;
    engine.process_approval_outbox().await.unwrap();
    let runs = h.store.list_runs_for_rule(&rule.id, 20).await.unwrap();
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    let now = Utc::now();
    engine.resume_runs_once(now).await.unwrap();
    assert_eq!(h.store.get_run(&run.run_id).await.unwrap().unwrap().state, "awaiting_handoff");
    let messages = h.queue.pending_messages(20).await.unwrap();
    assert_eq!(messages.len(), 1);
    let message = &messages[0];
    assert!(crate::autopilot_scope::queued_work_allowed(&h.fixture.home, message).await);

    let db = &h.fixture.db;
    let manager = &h.fixture.mgr_a.user_id;
    db.bind_agent(manager, "a2", AccessLevel::Viewer).unwrap();
    assert!(!crate::autopilot_scope::queued_work_allowed(&h.fixture.home, message).await);
    db.bind_agent(manager, "a2", AccessLevel::Operator).unwrap();
    crate::dept_grants::rules::runtime_tests::employee(&h.fixture.home, "a2", "mfg");
    assert!(!crate::autopilot_scope::queued_work_allowed(&h.fixture.home, message).await);
    crate::dept_grants::rules::runtime_tests::employee(&h.fixture.home, "a2", "sales");
    db.set_dept_grants(&h.fixture.admin.user_id, manager, "sales", &[], true).unwrap();
    assert!(!crate::autopilot_scope::queued_work_allowed(&h.fixture.home, message).await);
    db.set_dept_grants(&h.fixture.admin.user_id, manager, "sales", &[GrantGroup::Automation], true).unwrap();
    let message = h.queue.claim_approval_pending(message).await.unwrap().unwrap();
    let QueueGate::Dispatch(claim) = approval_queue_gate(&h.fixture.home, &message, Some(&h.queue)).await.unwrap() else {
        panic!("restored scope should permit the exact queue row");
    };
    assert!(h.store.update_approval_handoff(&h.queue, &message,
        HandoffUpdate::Runtime(&claim, HandoffResult::Delivered, "fixture"), Utc::now()).await.unwrap());
    drop(claim);
    let now = Utc::now();
    engine.resume_runs_once(now).await.unwrap();
    assert_eq!(h.store.get_run(&run.run_id).await.unwrap().unwrap().state, "waiting");
    h.store.update_rule(&rule.id, &json!({"enabled":false})).await.unwrap();
    assert!(!crate::autopilot_scope::queued_work_allowed(&h.fixture.home, &message).await);
    engine.resume_runs_once(now + Delta::minutes(2)).await.unwrap();
    assert_eq!(h.store.get_run(&run.run_id).await.unwrap().unwrap().outcome.as_deref(), Some("rule_disabled"));
    assert!(h.queue.pending_messages(20).await.unwrap().is_empty());
}

#[tokio::test]
async fn approval_events_authority_rejects_unreceipted_decisions_and_invalid_projections() {
    let h = Harness::new().await;
    let id = h.request("a1").await;
    let first = h.broker.pending_rule_events().await.unwrap().remove(0);
    let real = AutopilotEvent::ApprovalLifecycle(first.clone()).to_fields();
    assert!(crate::approval::lifecycle::live_card(&h.fixture.home, CREATED, &real).is_some());
    for (field, value) in [
        ("event", json!(RESOLVED)), ("status", json!("approved")), ("agent_id", json!("a2")),
        ("approval_id", json!(ApprovalId::new().as_str())), ("body", json!("forged extra")),
        ("event_id", json!(first.event_id().replace(":created", ":unknown"))),
    ] {
        let mut forged = real.clone();
        forged.insert(field.into(), value);
        assert!(crate::approval::lifecycle::live_card(&h.fixture.home, CREATED, &forged).is_none(), "{field}");
    }
    h.broker.connection_for_tests().lock().await.execute(
        "UPDATE approvals SET status='approved',decided_by='fixture',decided_at=?2 WHERE id=?1",
        rusqlite::params![id.as_str(), Utc::now().to_rfc3339()],
    ).unwrap();
    assert_eq!(h.broker.pending_rule_events().await.unwrap().len(), 1);
    let mut forged = real.clone();
    forged.insert("event".into(), json!(RESOLVED));
    forged.insert("status".into(), json!("approved"));
    forged.insert("event_id".into(), json!(first.event_id().replace(":created", ":resolved")));
    assert!(crate::approval::lifecycle::live_card(&h.fixture.home, RESOLVED, &forged).is_none());
    h.broker.ack_rule_event(&first).await.unwrap();
    assert!(h.broker.pending_rule_events().await.unwrap().is_empty());
    assert!(crate::approval::lifecycle::live_card(&h.fixture.home, CREATED, &real).is_some());
}

#[tokio::test]
async fn approval_events_last_origin_withdrawal_revokes_already_enqueued_creation() {
    let h = Harness::new().await;
    h.install_rule(CREATED, delegate("a2"), false).await;
    let id = crate::approval::scope_turn("fixture-session", "fixture-turn", h.request("a1")).await;
    let created = h.broker.pending_rule_events().await.unwrap().remove(0);
    let fields = AutopilotEvent::ApprovalLifecycle(created).to_fields();
    let engine = h.engine(h.broker.clone());
    engine.process_approval_outbox().await.unwrap();
    engine.resume_runs_once(Utc::now()).await.unwrap();
    let message = h.queue.pending_messages(10).await.unwrap().remove(0);
    assert_eq!(approval_queue_gate(&h.fixture.home, &message, None).await.unwrap(), QueueGate::Ready);

    assert_eq!(h.broker.withdraw_turn("fixture-session", "fixture-turn").await.unwrap().withdrawn, 1);
    let resolved = h.broker.pending_rule_events().await.unwrap().remove(0);
    assert_eq!((resolved.approval_id.as_str(), resolved.status()), (id.as_str(), "cancelled"));
    assert!(crate::approval::lifecycle::live_card(&h.fixture.home, CREATED, &fields).is_none());
    assert!(crate::approval::lifecycle::live_card(&h.fixture.home, RESOLVED,
        &AutopilotEvent::ApprovalLifecycle(resolved).to_fields()).is_some());
    assert_eq!(approval_queue_gate(&h.fixture.home, &message, None).await.unwrap(), QueueGate::Denied);
}

#[tokio::test]
async fn approval_events_failed_generation_binding_rolls_back_creation() {
    let h = Harness::new().await;
    h.broker.connection_for_tests().lock().await.execute_batch(
        "CREATE TEMP TRIGGER test_broker_generation_refused BEFORE UPDATE OF lifecycle_generation ON approvals
         BEGIN SELECT RAISE(IGNORE); END;",
    ).unwrap();
    for agent in ["bad/employee", "a1"] {
        assert!(h.broker.request(agent, "generation_fixture", "synthetic", json!({}), 60).await.is_err());
    }
    let count: i64 = h.broker.connection_for_tests().lock().await
        .query_row("SELECT COUNT(*) FROM approvals WHERE action_kind='generation_fixture'", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 0);
    assert!(h.broker.pending_rule_events().await.unwrap().is_empty());
}

#[tokio::test]
async fn approval_events_queue_projection_and_claim_survive_ack_and_restart() {
    let h = Harness::new().await;
    let home = &h.fixture.home;
    let skills = home.join("agents/a2/SKILLS");
    std::fs::create_dir_all(&skills).unwrap();
    let skill = skills.join("review.md");
    std::fs::write(&skill, "Review the approval status.").unwrap();
    h.install_rule(CREATED, json!({"type":"run_skill", "target_agent":"a2", "skill_name":"review",
        "params":{"status":"{{status}}"}}), false).await;
    h.request("a1").await;
    let engine = h.engine(h.broker.clone());
    engine.process_approval_outbox().await.unwrap();
    assert!(h.broker.pending_rule_events().await.unwrap().is_empty());
    drop(engine);
    h.engine(Arc::new(ApprovalBroker::open(home).unwrap())).resume_runs_once(Utc::now()).await.unwrap();
    let messages = h.queue.pending_messages(10).await.unwrap();
    assert_eq!(messages.len(), 1);
    let message = &messages[0];
    assert_eq!(approval_queue_gate(home, message, None).await.unwrap(), QueueGate::Ready);
    let mut wrong = message.clone();
    wrong.payload = wrong.payload.replace("pending", "approved");
    assert_ne!(wrong.payload, message.payload);
    assert_eq!(approval_queue_gate(home, &wrong, None).await.unwrap(), QueueGate::Denied);
    let mut wrong_id = message.clone();
    wrong_id.id = "unreceipted".into();
    assert!(!crate::autopilot_scope::queued_work_allowed(home, &wrong_id).await);
    std::fs::write(&skill, "Different skill revision.").unwrap();
    assert_eq!(approval_queue_gate(home, message, None).await.unwrap(), QueueGate::Denied);
    std::fs::write(&skill, "Review the approval status.").unwrap();

    let message = h.queue.claim_approval_pending(message).await.unwrap().unwrap();
    let queue = MessageQueue::open(home).unwrap();
    let raw = rusqlite::Connection::open(home.join("message_queue.db")).unwrap();
    raw.execute("UPDATE message_queue SET payload=?2 WHERE id=?1",
        rusqlite::params![message.id, wrong.payload]).unwrap();
    assert_eq!(approval_queue_gate(home, &message, Some(&queue)).await.unwrap(), QueueGate::Denied);
    assert!(!h.store.update_approval_handoff(&queue, &message,
        HandoffUpdate::Reject("mismatched"), Utc::now()).await.unwrap());
    raw.execute("UPDATE message_queue SET payload=?2 WHERE id=?1",
        rusqlite::params![message.id, message.payload]).unwrap();
    let claims = tokio::join!(
        approval_queue_gate(home, &message, Some(&queue)),
        approval_queue_gate(home, &message, Some(&queue)),
    );
    let claim = match (claims.0.unwrap(), claims.1.unwrap()) {
        (QueueGate::Dispatch(token), QueueGate::Claimed) | (QueueGate::Claimed, QueueGate::Dispatch(token)) => token,
        other => panic!("expected one exact runtime claim: {other:?}"),
    };
    let mut wrong = message.clone();
    wrong.sender = "external".into();
    assert_eq!(approval_queue_gate(home, &wrong, None).await.unwrap(), QueueGate::Denied);
    let mut wrong = message.clone();
    wrong.target = "a1".into();
    assert_eq!(approval_queue_gate(home, &wrong, None).await.unwrap(), QueueGate::Denied);
    raw.execute("UPDATE message_queue SET payload='wrong claimed payload' WHERE id=?1", [&message.id]).unwrap();
    assert_eq!(approval_queue_gate(home, &message, Some(&queue)).await.unwrap(), QueueGate::Denied);
    assert!(!h.store.update_approval_handoff(&queue, &message,
        HandoffUpdate::ReconcileQueue, Utc::now()).await.unwrap());
    assert!(!h.store.update_approval_handoff(&queue, &message,
        HandoffUpdate::Runtime(&claim, HandoffResult::Delivered, "fixture"), Utc::now()).await.unwrap());
    raw.execute("UPDATE message_queue SET payload=?2 WHERE id=?1",
        rusqlite::params![message.id, message.payload]).unwrap();
    let with_active_claim = Utc::now();
    h.store.recover_previous_approval_handoffs(&queue, with_active_claim).await.unwrap();
    assert!(!h.store.update_approval_handoff(&queue, &message,
        HandoffUpdate::ReconcileQueue, with_active_claim).await.unwrap());
    h.store.update_rule(message.autopilot_rule_id.as_deref().unwrap(), &json!({"enabled":false})).await.unwrap();
    assert_eq!(approval_queue_gate(home, &message, Some(&queue)).await.unwrap(), QueueGate::Claimed);
    assert!(h.store.update_approval_handoff(&queue, &message,
        HandoffUpdate::Runtime(&claim, HandoffResult::Delivered, "fixture"), Utc::now()).await.unwrap());
    drop(claim);
    assert!(h.store.remove_rule(message.autopilot_rule_id.as_deref().unwrap()).await.unwrap());
    // Simulate losing the secondary queue write after the private result committed.
    raw.execute("UPDATE message_queue SET status='acked',response=NULL,completed_at=NULL WHERE id=?1",
        [&message.id]).unwrap();
    let reopened = MessageQueue::open(home).unwrap();
    assert!(h.store.update_approval_handoff(&reopened, &message,
        HandoffUpdate::ReconcileQueue, Utc::now()).await.unwrap());
    let completed = reopened.get_by_id(&message.id).await.unwrap().unwrap();
    assert_eq!(completed.status, crate::message_queue::MessageStatus::Done);
    assert_eq!(approval_queue_gate(home, &completed, Some(&reopened)).await.unwrap(), QueueGate::Claimed);
}

#[tokio::test]
async fn approval_events_restart_reconciles_an_enqueued_running_step() {
    use crate::autopilot_scope::APPROVAL_QUEUE_PREFIX;
    use crate::autopilot_store::approval_queue::{Projection, material_hash};
    let h = Harness::new().await;
    let rule = h.install_rule(CREATED, delegate("a2"), false).await;
    let approval = h.request("a1").await;
    let engine = h.engine(h.broker.clone());
    engine.process_approval_outbox().await.unwrap();
    let run = h.store.list_runs_for_rule(&rule.id, 10).await.unwrap().remove(0);
    let prior = Utc::now() - Delta::seconds(crate::autopilot_store::RUN_LEASE_SECS + 1);
    assert!(h.store.claim_run(&run.run_id, runs::lease_owner(), prior).await.unwrap());
    let id = format!("{APPROVAL_QUEUE_PREFIX}{}:0", run.run_id);
    let msg = AutopilotEngine::prompt_queue_message(
        "a2", &format!("{approval} pending"), None, Some(&id), prior, Some(&rule));
    let projection = Projection { target:"a2".into(), kind:"delegate".into(),
        material_hash:material_hash(&msg), skill:None };
    let (fence, _) = h.store.fence_rule(&rule.id).await.unwrap();
    assert!(fence.seal_approval_message(&run, runs::lease_owner(), prior, &id, &projection, false).unwrap());
    fence.release().unwrap();
    h.queue.enqueue_or_verify_exact(&msg).await.unwrap();
    assert_eq!(approval_queue_gate(&h.fixture.home, &msg, None).await.unwrap(), QueueGate::Wait);
    let acked = h.queue.claim_approval_pending(&msg).await.unwrap().unwrap();
    assert_eq!(approval_queue_gate(&h.fixture.home, &acked, Some(&h.queue)).await.unwrap(), QueueGate::Wait);
    let mut mismatched = acked.clone();
    mismatched.payload.push_str(" wrong payload");
    assert_eq!(approval_queue_gate(&h.fixture.home, &mismatched, Some(&h.queue)).await.unwrap(), QueueGate::Denied);
    assert!(!h.store.update_approval_handoff(&h.queue, &acked,
        HandoffUpdate::ReconcileQueue, Utc::now()).await.unwrap());
    drop(engine);
    let reopened = h.engine(Arc::new(ApprovalBroker::open(&h.fixture.home).unwrap()));
    reopened.resume_runs_once(Utc::now()).await.unwrap();
    assert_eq!(h.store.get_run(&run.run_id).await.unwrap().unwrap().state, "awaiting_handoff");
    let QueueGate::Dispatch(claim) = approval_queue_gate(&h.fixture.home, &acked, Some(&h.queue)).await.unwrap() else {
        panic!("exact acked row should be dispatchable after run recovery");
    };
    assert!(h.store.update_approval_handoff(&h.queue, &acked,
        HandoffUpdate::Runtime(&claim, HandoffResult::Rejected, "fixture runtime refusal"), Utc::now()).await.unwrap());
    assert_eq!(h.store.get_run(&run.run_id).await.unwrap().unwrap().outcome.as_deref(), Some("delivery_failed"));
}

#[tokio::test]
async fn approval_events_claim_from_prior_process_settles_unknown_without_replay() {
    let h = Harness::new().await;
    let rule = h.install_rule(CREATED, delegate("a2"), false).await;
    h.request("a1").await;
    let engine = h.engine(h.broker.clone());
    engine.process_approval_outbox().await.unwrap();
    engine.resume_runs_once(Utc::now()).await.unwrap();
    let message = h.queue.pending_messages(10).await.unwrap().remove(0);
    let message = h.queue.claim_approval_pending(&message).await.unwrap().unwrap();
    // Simulate a previous process which committed the claim without recording a runtime result.
    let raw = rusqlite::Connection::open(
        duduclaw_core::private_sqlite::private_db_path(&h.fixture.home, "autopilot.db"),
    ).unwrap();
    raw.execute_batch("BEGIN IMMEDIATE").unwrap();
    raw.execute("UPDATE autopilot_approval_queue SET claimed=1 WHERE message_id=?1", [&message.id]).unwrap();
    raw.execute("INSERT INTO autopilot_approval_handoff_owners VALUES (?1, 'previous-fixture-owner')", [&message.id]).unwrap();
    raw.execute_batch("COMMIT").unwrap();
    drop(engine);
    let reopened = h.engine(Arc::new(ApprovalBroker::open(&h.fixture.home).unwrap()));
    let raw_queue = rusqlite::Connection::open(h.fixture.home.join("message_queue.db")).unwrap();
    raw_queue.execute("UPDATE message_queue SET target='wrong' WHERE id=?1", [&message.id]).unwrap();
    reopened.resume_runs_once(Utc::now()).await.unwrap();
    assert_eq!(h.store.list_runs_for_rule(&rule.id, 10).await.unwrap()[0].state, "awaiting_handoff");
    raw_queue.execute("UPDATE message_queue SET target=?2 WHERE id=?1", rusqlite::params![message.id, message.target]).unwrap();
    reopened.resume_runs_once(Utc::now()).await.unwrap();
    reopened.resume_runs_once(Utc::now()).await.unwrap();
    let run = h.store.list_runs_for_rule(&rule.id, 10).await.unwrap().remove(0);
    assert_eq!((run.state.as_str(), run.outcome.as_deref()), ("settled", Some("handoff_unknown")));
    assert_eq!(h.store.list_run_steps(&run.run_id).await.unwrap()[0].state, "failed");
    let failed = h.queue.get_by_id(&message.id).await.unwrap().unwrap();
    assert_eq!(failed.status, crate::message_queue::MessageStatus::Failed);
    assert_eq!(approval_queue_gate(&h.fixture.home, &failed, Some(&h.queue)).await.unwrap(), QueueGate::Claimed);
    assert!(h.queue.pending_messages(10).await.unwrap().is_empty());
}

#[tokio::test]
async fn approval_events_restart_repairs_queue_after_private_settlement() {
    use crate::message_queue::MessageStatus;
    for (outcome, step_state, detail, queue_status, has_next_step) in [
        ("completed", "done", None, MessageStatus::Done, false),
        ("delivery_failed", "failed", Some("delivery_failed"), MessageStatus::Failed, false),
        ("handoff_unknown", "failed", Some("handoff_unknown"), MessageStatus::Failed, false),
        ("completed", "done", None, MessageStatus::Done, true),
    ] {
        let h = Harness::new().await;
        let mut steps = vec![delegate("a2")];
        if has_next_step { steps.push(delegate("a2")); }
        let rule = h.install_rule(CREATED, json!({"type":"steps","steps":steps}), false).await;
        h.request("a1").await;
        let engine = h.engine(h.broker.clone());
        engine.process_approval_outbox().await.unwrap();
        engine.resume_runs_once(Utc::now()).await.unwrap();
        let run = h.store.list_runs_for_rule(&rule.id, 10).await.unwrap().remove(0);
        let pending = h.queue.pending_messages(10).await.unwrap().remove(0);
        let acked = h.queue.claim_approval_pending(&pending).await.unwrap().unwrap();
        let raw = rusqlite::Connection::open(
            duduclaw_core::private_sqlite::private_db_path(&h.fixture.home, "autopilot.db"),
        ).unwrap();
        // The prior process committed its private transaction and stopped
        // before committing the queue transaction. Leave that ACK fresh.
        let now = Utc::now();
        let timestamp = crate::autopilot_store::run_ts(now);
        raw.execute_batch("BEGIN IMMEDIATE").unwrap();
        raw.execute("UPDATE autopilot_approval_queue SET claimed=1 WHERE message_id=?1", [&acked.id]).unwrap();
        raw.execute("INSERT INTO autopilot_approval_handoff_owners VALUES (?1, 'previous-fixture-owner')", [&acked.id]).unwrap();
        raw.execute("UPDATE autopilot_run_steps SET state=?2,detail=?3,finished_at=?4 WHERE run_id=?1 AND step_index=0",
            rusqlite::params![run.run_id, step_state, detail, timestamp]).unwrap();
        raw.execute("UPDATE autopilot_runs SET state=?2,step_index=?3,outcome=?4,detail=?5,updated_at=?6 WHERE run_id=?1",
            rusqlite::params![run.run_id, if has_next_step { "pending" } else { "settled" },
                i64::from(has_next_step), (!has_next_step).then_some(outcome), detail, timestamp]).unwrap();
        raw.execute_batch("COMMIT").unwrap();
        drop(engine);
        let home = &h.fixture.home;
        let (_, rx) = broadcast::channel(4);
        let reopened = AutopilotEngine::new(home.clone(), Arc::new(AutopilotStore::open(home).unwrap()),
            h.tasks.clone(), Some(Arc::new(MessageQueue::open(home).unwrap())), rx)
            .with_approval_broker(Arc::new(ApprovalBroker::open(home).unwrap()));
        let raw_queue = rusqlite::Connection::open(h.fixture.home.join("message_queue.db")).unwrap();
        raw_queue.execute("UPDATE message_queue SET payload='mismatched' WHERE id=?1", [&acked.id]).unwrap();
        h.store.recover_previous_approval_handoffs(&h.queue, now).await.unwrap();
        assert_eq!(h.queue.get_by_id(&acked.id).await.unwrap().unwrap().status, MessageStatus::Acked);
        raw_queue.execute("UPDATE message_queue SET payload=?2 WHERE id=?1",
            rusqlite::params![acked.id, acked.payload]).unwrap();

        reopened.resume_runs_once(now).await.unwrap();
        let repaired = h.queue.get_by_id(&acked.id).await.unwrap().unwrap();
        assert_eq!((repaired.status, repaired.retry_count), (queue_status, 0));
        assert!(repaired.completed_at.is_some());
        let private = h.store.get_run(&run.run_id).await.unwrap().unwrap();
        assert_eq!(private.outcome.as_deref(), (!has_next_step).then_some(outcome));
        let stored_steps = h.store.list_run_steps(&run.run_id).await.unwrap();
        let first_step = &stored_steps[0];
        assert_eq!((first_step.state.as_str(), first_step.detail.as_deref()), (step_state, detail));
        let pending = h.queue.pending_messages(10).await.unwrap();
        if has_next_step {
            assert_eq!((private.state.as_str(), private.step_index), ("awaiting_handoff", 1));
            assert_eq!(pending.len(), 1);
            assert_ne!(pending[0].id, acked.id);
        } else {
            assert!(pending.is_empty());
        }
        reopened.resume_runs_once(now + Delta::seconds(1)).await.unwrap();
        assert_eq!(h.queue.get_by_id(&acked.id).await.unwrap().unwrap().completed_at, repaired.completed_at);
    }
}

#[tokio::test]
async fn approval_events_delivery_leaves_next_step_immediately_due() {
    let h = Harness::new().await;
    let rule = h.install_rule(CREATED, json!({"type":"steps","steps":[
        delegate("a2"), delegate("a2"),
    ]}), false).await;
    h.request("a1").await;
    let engine = h.engine(h.broker.clone());
    engine.process_approval_outbox().await.unwrap();
    let run_id = h.store.list_runs_for_rule(&rule.id, 10).await.unwrap().remove(0).run_id;
    let now = Utc::now();
    let mut previous = None;
    for index in 0..2 {
        engine.resume_runs_once(now).await.unwrap();
        let run = h.store.get_run(&run_id).await.unwrap().unwrap();
        assert_eq!((run.state.as_str(), run.step_index), ("awaiting_handoff", index));
        let pending = h.queue.pending_messages(10).await.unwrap();
        assert_eq!(pending.len(), 1);
        let acked = h.queue.claim_approval_pending(&pending[0]).await.unwrap().unwrap();
        assert_ne!(Some(&acked.id), previous.as_ref());
        previous = Some(acked.id.clone());
        let QueueGate::Dispatch(claim) = approval_queue_gate(&h.fixture.home, &acked, Some(&h.queue)).await.unwrap() else {
            panic!("step {index} was not dispatchable");
        };
        assert!(h.store.update_approval_handoff(&h.queue, &acked,
            HandoffUpdate::Runtime(&claim, HandoffResult::Delivered, "fixture"), now).await.unwrap());
        let run = h.store.get_run(&run_id).await.unwrap().unwrap();
        if index == 0 {
            assert_eq!((run.state.as_str(), run.step_index, run.next_at), ("pending", 1, None));
            assert_eq!(h.store.list_due_runs(now, 10).await.unwrap(), [run_id.clone()]);
        } else {
            assert_eq!((run.state.as_str(), run.outcome.as_deref()), ("settled", Some("completed")));
        }
    }
}

#[tokio::test]
async fn approval_events_stale_retry_and_inactive_claim_are_exact() {
    let h = Harness::new().await;
    let rule = h.install_rule(CREATED, delegate("a2"), false).await;
    h.request("a1").await;
    h.request("a1").await;
    let engine = h.engine(h.broker.clone());
    engine.process_approval_outbox().await.unwrap();
    engine.resume_runs_once(Utc::now()).await.unwrap();
    let messages = h.queue.pending_messages(10).await.unwrap();
    assert_eq!(messages.len(), 2);
    let mut snapshot = messages[0].clone();
    let mut last_attempt = None;
    for attempt in 0..=3 {
        let acked = h.queue.claim_approval_pending(&snapshot).await.unwrap().unwrap();
        if let Some(last) = last_attempt.take() {
            assert!(!h.store.update_approval_handoff(&h.queue, &last,
                HandoffUpdate::ReconcileQueue, Utc::now()).await.unwrap());
        }
        assert_eq!(acked.retry_count, attempt);
        assert!(h.store.update_approval_handoff(&h.queue, &acked,
            HandoffUpdate::ReconcileQueue, Utc::now()).await.unwrap());
        snapshot = h.queue.get_by_id(&acked.id).await.unwrap().unwrap();
        last_attempt = Some(acked);
    }
    assert_eq!(snapshot.status, crate::message_queue::MessageStatus::Failed);

    let acked = h.queue.claim_approval_pending(&messages[1]).await.unwrap().unwrap();
    let QueueGate::Dispatch(claim) = approval_queue_gate(&h.fixture.home, &acked, Some(&h.queue)).await.unwrap() else {
        panic!("exact queue row should be dispatchable");
    };
    assert!(!h.store.update_approval_handoff(&h.queue, &acked,
        HandoffUpdate::ReconcileQueue, Utc::now()).await.unwrap());
    drop(claim);
    assert!(h.store.update_approval_handoff(&h.queue, &acked,
        HandoffUpdate::ReconcileQueue, Utc::now()).await.unwrap());
    let mut outcomes: Vec<_> = h.store.list_runs_for_rule(&rule.id, 10).await.unwrap()
        .into_iter().filter_map(|run| run.outcome).collect();
    outcomes.sort();
    assert_eq!(outcomes, ["delivery_failed", "handoff_unknown"]);
    assert!(h.queue.pending_messages(10).await.unwrap().is_empty());
}

#[tokio::test]
async fn approval_events_non_approval_company_queue_preserves_valid_tags() {
    use crate::autopilot_scope::queued_work_allowed;
    let h = Harness::new().await;
    for trigger in ["task_created", "drive_file"] {
        // The producer leaves company-level messages untagged. Exercise the
        // serialized legacy shape too, including a revoked rule below.
        let rule = h.install_rule(CREATED, delegate("a2"), false).await;
        let raw = rusqlite::Connection::open(
            duduclaw_core::private_sqlite::private_db_path(&h.fixture.home, "autopilot.db"),
        ).unwrap();
        raw.execute("UPDATE autopilot_rules SET trigger_event=?2 WHERE id=?1", rusqlite::params![rule.id, trigger]).unwrap();
        let rule = h.store.get_rule(&rule.id).await.unwrap().unwrap();
        let mut message = AutopilotEngine::prompt_queue_message("a2", "fixture", None, None, Utc::now(), Some(&rule));
        assert!(message.autopilot_rule_id.is_none());
        assert!(queued_work_allowed(&h.fixture.home, &message).await);
        message.autopilot_rule_id = Some(rule.id.clone());
        assert!(queued_work_allowed(&h.fixture.home, &message).await);
        raw.execute("UPDATE autopilot_rules SET enabled=0 WHERE id=?1", [&rule.id]).unwrap();
        assert!(!queued_work_allowed(&h.fixture.home, &message).await);
        raw.execute("UPDATE autopilot_rules SET enabled=1,trigger_event=?2 WHERE id=?1",
            rusqlite::params![rule.id, CREATED]).unwrap();
        assert!(!queued_work_allowed(&h.fixture.home, &message).await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_events_capacity_defers_partial_batch_until_retried() {
    use crate::autopilot_store::{MAX_UNSETTLED_RUNS_PER_RULE, MAX_UNSETTLED_RUNS_TOTAL};
    let h = Harness::new().await;
    let first = h.install_rule(CREATED, delegate("a2"), false).await;
    let later = h.install_rule(CREATED, delegate("a2"), false).await;
    let raw = rusqlite::Connection::open(
        duduclaw_core::private_sqlite::private_db_path(&h.fixture.home, "autopilot.db"),
    ).unwrap();
    let fill = |n, rule_id: &str, key: &str| {
        raw.execute("WITH RECURSIVE slots(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM slots WHERE i<?1)
            INSERT INTO autopilot_runs (run_id,rule_id,rule_name,rule_hash,event_name,event_ref,dedupe_key,
                fields_json,state,step_count,created_at,updated_at)
            SELECT ?3 || i,?2,'fixture','fixture','task_created','fixture',?3 || i,'{}','pending',1,
                '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z' FROM slots",
            rusqlite::params![n, rule_id, key]).unwrap()
    };
    assert_eq!(fill(MAX_UNSETTLED_RUNS_PER_RULE, &later.id, "rule-load:"), MAX_UNSETTLED_RUNS_PER_RULE as usize);
    h.request("a1").await;
    let engine = h.engine(h.broker.clone());
    for _ in 0..12 {
        assert!(engine.process_approval_outbox().await.unwrap_err().contains("capacity"));
    }
    {
        let circuit = engine.circuit.lock().await;
        assert!(matches!(circuit.get(&first.id), Some(CircuitState::Closed { fires }) if fires.len() == 1));
        assert!(!circuit.contains_key(&later.id));
    }
    assert_eq!(h.broker.pending_rule_events().await.unwrap().len(), 1);
    assert_eq!(h.store.list_runs_for_rule(&first.id, 20).await.unwrap().len(), 1);
    assert_eq!(h.store.list_runs_for_rule(&later.id, 100).await.unwrap().len(), MAX_UNSETTLED_RUNS_PER_RULE as usize);
    raw.execute("UPDATE autopilot_runs SET state='settled',outcome='completed' WHERE run_id='rule-load:1'", []).unwrap();
    let global_slots = MAX_UNSETTLED_RUNS_TOTAL - MAX_UNSETTLED_RUNS_PER_RULE;
    assert_eq!(fill(global_slots, "global-fixture", "global-load:"), global_slots as usize);
    drop(engine);
    let restarted = h.engine(Arc::new(ApprovalBroker::open(&h.fixture.home).unwrap()));
    assert!(restarted.process_approval_outbox().await.unwrap_err().contains("capacity"));
    assert_eq!(h.broker.pending_rule_events().await.unwrap().len(), 1);
    raw.execute("UPDATE autopilot_runs SET state='settled',outcome='completed' WHERE run_id='global-load:1'", []).unwrap();
    restarted.process_approval_outbox().await.unwrap();
    restarted.process_approval_outbox().await.unwrap();
    assert!(h.broker.pending_rule_events().await.unwrap().is_empty());
    assert_eq!(h.store.list_runs_for_rule(&first.id, 20).await.unwrap().len(), 1);
    assert_eq!(h.store.list_runs_for_rule(&later.id, 100).await.unwrap().iter()
        .filter(|run| run.event_name == CREATED).count(), 1);

    // Both new events contend for a single global slot. An exact replay of
    // the winner has to succeed while capacity is again full.
    raw.execute("UPDATE autopilot_runs SET state='settled',outcome='completed' WHERE run_id='global-load:2'", []).unwrap();
    h.request("a1").await;
    h.request("a1").await;
    let events = h.broker.pending_rule_events().await.unwrap();
    let attempt = |event: crate::approval::lifecycle::RuleEvent| {
        let rule = first.clone();
        let home = h.fixture.home.clone();
        let tasks = h.tasks.clone();
        tokio::spawn(async move {
            let (_, rx) = broadcast::channel(4);
            let engine = AutopilotEngine::new(home.clone(), Arc::new(AutopilotStore::open(&home).unwrap()),
                tasks, None, rx);
            let key = event.event_id();
            let fields = AutopilotEvent::ApprovalLifecycle(event).to_fields();
            engine.start_run_delivery(EventOrigin::gateway(), &rule, CREATED, &fields, Utc::now(),
                Some(DurableDelivery::Approval(&key))).await
        })
    };
    let (a, b) = tokio::join!(attempt(events[0].clone()), attempt(events[1].clone()));
    let (winner, loser) = match (a.unwrap(), b.unwrap()) {
        (Ok(()), Err(reason)) => (0, reason),
        (Err(reason), Ok(())) => (1, reason),
        other => panic!("expected a single admission: {other:?}"),
    };
    assert!(loser.contains("capacity"));
    attempt(events[winner].clone()).await.unwrap().unwrap();
    assert_eq!(h.store.count_unsettled_runs(None).await.unwrap(), MAX_UNSETTLED_RUNS_TOTAL);
}

#[tokio::test]
async fn vendor_budget_event_uses_metered_ledger_and_rechecks_admin_at_queue() {
    use crate::autopilot_store::budget_events::TRIGGER;
    let h = Harness::new().await;
    let home = &h.fixture.home;
    let config = home.join("config.toml");
    let settings = "[account_loading]\ninherit_host_credentials = false\n[vendor_budgets.openai]\nmonthly_cents = 10";
    std::fs::write(&config, settings).unwrap();
    let action = json!({"type":"delegate","target_agent":"a2","prompt":"{vendor} {month_key}"});
    let params = json!({"name":"budget fixture","trigger_event":TRIGGER,"action":action});
    let frame = h.fixture.h.handle_department_autopilot("autopilot.create", params, &h.fixture.admin).await;
    let crate::protocol::WsFrame::Response { ok: true, payload: Some(body), .. } = frame else {
        panic!("failed to create vendor budget rule");
    };
    let rule_id = body["rule"]["id"].as_str().unwrap();
    assert!(row_to_event(TRIGGER, "{}").is_none());
    assert!(!crate::cep_matcher::KNOWN_EVENT_NAMES.contains(&TRIGGER));

    assert!(crate::vendor_budget::gate(home, "openai", true).await.is_ok());
    let ledger = home.join("cost_telemetry.db");
    crate::cost_telemetry::CostTelemetry::new(&ledger).unwrap();
    let conn = rusqlite::Connection::open(&ledger).unwrap();
    let add = |billing| conn.execute("INSERT INTO token_usage (agent_id,request_type,vendor,billing,cost_millicents,
              input_tokens,output_tokens,cache_read_tokens,cache_creation_tokens,created_at)
              VALUES ('worker','chat','openai',?1,10,1,0,0,0,?2)",
        rusqlite::params![billing, Utc::now().to_rfc3339()]).unwrap();
    add("subscription");
    assert!(crate::vendor_budget::gate(home, "openai", true).await.is_ok());
    add("metered");
    crate::vendor_budget::gate(home, "openai", false).await.unwrap();
    std::fs::write(&config, "malformed = [").unwrap();
    assert!(crate::vendor_budget::gate(home, "openai", true).await.is_err());
    assert!(h.store.pending_budget_events().await.unwrap().is_empty());
    std::fs::write(&config, settings).unwrap();
    assert!(crate::vendor_budget::gate(home, "openai", true).await.is_err());
    assert!(crate::vendor_budget::gate(home, "openai", true).await.is_err());

    let reopened = Arc::new(AutopilotStore::open(home).unwrap());
    let receipts = reopened.pending_budget_events().await.unwrap();
    assert_eq!(receipts.len(), 1);
    let fields = AutopilotEvent::VendorBudget(receipts[0].clone()).to_fields();
    assert_eq!(fields.len(), 4);
    let engine = h.engine(h.broker.clone());
    engine.process_budget_outbox().await.unwrap();
    engine.process_budget_outbox().await.unwrap();
    assert_eq!(reopened.list_runs_for_rule(rule_id, 10).await.unwrap().len(), 1);
    engine.resume_runs_once(Utc::now()).await.unwrap();
    let message = h.queue.pending_messages(10).await.unwrap().remove(0);
    assert_eq!(approval_queue_gate(home, &message, None).await.unwrap(), QueueGate::Ready);

    // Revocation changes the live ACL while leaving the sealed rule intact.
    h.fixture.db.set_user_status(&h.fixture.admin.user_id, duduclaw_auth::UserStatus::Suspended).unwrap();
    let acked = h.queue.claim_approval_pending(&message).await.unwrap().unwrap();
    assert_eq!(approval_queue_gate(home, &acked, Some(&h.queue)).await.unwrap(), QueueGate::Denied);
}

#[tokio::test]
async fn paused_lifecycle_replays_exact_outbox_deliveries_only_after_both_employees_resume() {
    for paused in [None, Some("a1"), Some("a2")] {
        let h = Harness::new().await;
        let home = &h.fixture.home;
        let created = h.install_rule(CREATED, delegate("a2"), false).await;
        let resolved = h.install_rule_for_status(RESOLVED, delegate("a2"), false, "denied").await;
        duduclaw_core::autonomy_gate::set_pause(home, paused, "test", "admin").unwrap();
        let id = h.request("a1").await;
        h.broker.decide(&id, false, "fixture").await.unwrap();
        let engine = h.engine(h.broker.clone());
        engine.process_approval_outbox().await.unwrap();
        assert!(h.broker.pending_rule_events().await.unwrap().is_empty());
        let now = Utc::now();
        engine.resume_runs_once(now).await.unwrap();
        drop(engine);
        let reopened = Arc::new(AutopilotStore::open(home).unwrap());
        let mut ids = Vec::new();
        for rule in [&created, &resolved] {
            let rows = reopened.list_runs_for_rule(&rule.id, 10).await.unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].state, "deferred");
            assert_eq!(rows[0].run_id, rows[0].dedupe_key);
            ids.push(rows[0].run_id.clone());
        }
        assert!(h.queue.pending_messages(10).await.unwrap().is_empty());
        let mut restarted = h.engine(Arc::new(ApprovalBroker::open(home).unwrap()));
        restarted.store = reopened.clone();
        let other = if paused == Some("a2") { Some("a1") } else { Some("a2") };
        duduclaw_core::autonomy_gate::set_pause(home, other, "test", "admin").unwrap();
        duduclaw_core::autonomy_gate::resume(home, paused).unwrap();
        restarted.resume_runs_once(now + Delta::seconds(20)).await.unwrap();
        assert!(h.queue.pending_messages(10).await.unwrap().is_empty());
        duduclaw_core::autonomy_gate::resume(home, other).unwrap();
        restarted.resume_runs_once(now + Delta::seconds(40)).await.unwrap();
        restarted.process_approval_outbox().await.unwrap();
        restarted.resume_runs_once(now + Delta::seconds(60)).await.unwrap();
        let messages = h.queue.pending_messages(10).await.unwrap();
        assert_eq!(messages.len(), 2);
        for id in ids {
            assert_eq!(reopened.get_run(&id).await.unwrap().unwrap().state, "awaiting_handoff");
            let message = messages.iter().find(|m| m.id == format!("ap-approval:{id}:0")).unwrap();
            assert_eq!(approval_queue_gate(home, message, None).await.unwrap(), QueueGate::Ready);
        }
    }
}

#[tokio::test]
async fn paused_approval_queue_commit_serializes_source_recipient_and_revocation() {
    use duduclaw_core::autonomy_gate::{self, ADMISSION_LOCK_FILE};
    for race in ["revoke_source", "revoke_recipient", "pause_source", "pause_recipient", "commit_first"] {
        let h = Harness::new().await;
        h.allow_manager("a2");
        let rule = h.install_rule(CREATED, delegate("a2"), true).await;
        let home = h.fixture.home.clone();
        autonomy_gate::set_pause(&home, Some("a1"), "initial", "admin").unwrap();
        h.request("a1").await;
        let engine = h.engine(h.broker.clone());
        engine.process_approval_outbox().await.unwrap();
        let start = Utc::now();
        engine.resume_runs_once(start).await.unwrap();
        let rows = h.store.list_runs_for_rule(&rule.id, 10).await.unwrap();
        assert_eq!(rows[0].state, "deferred");
        autonomy_gate::resume(&home, Some("a1")).unwrap();
        let manager = h.fixture.mgr_a.user_id.clone();
        let root = home.clone();
        if race == "commit_first" {
            *engine.before_queue_commit_hook.lock().unwrap() = Some(Box::new(move || {
                // Check the real locks while the staged row is still invisible.
                let file = std::fs::OpenOptions::new().read(true).write(true)
                    .open(root.join(ADMISSION_LOCK_FILE)).unwrap();
                let error = fs2::FileExt::try_lock_exclusive(&file).unwrap_err();
                assert!(error.kind() == std::io::ErrorKind::WouldBlock
                    || error.raw_os_error() == fs2::lock_contended_error().raw_os_error());
                let users = rusqlite::Connection::open(root.join("users.db")).unwrap();
                users.busy_timeout(std::time::Duration::ZERO).unwrap();
                let denied = users.execute_batch("BEGIN IMMEDIATE").unwrap_err();
                assert_eq!(denied.sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseBusy));
                let queue = rusqlite::Connection::open(root.join("message_queue.db")).unwrap();
                assert_eq!(queue.query_row("SELECT COUNT(*) FROM message_queue", [],
                    |row| row.get::<_, i64>(0)).unwrap(), 0);
            }));
        } else {
            *engine.before_queue_admission_hook.lock().unwrap() = Some(Box::new(move || {
                match race {
                    "pause_source" | "pause_recipient" => {
                        let employee = if race == "pause_source" { "a1" } else { "a2" };
                        autonomy_gate::set_pause(&root, Some(employee), "race", "admin").unwrap();
                    }
                    _ => {
                        let employee = if race == "revoke_source" { "a1" } else { "a2" };
                        let db = duduclaw_auth::UserDb::new(&root.join("users.db")).unwrap();
                        db.unbind_agent(&manager, employee).unwrap();
                    }
                }
            }));
        }
        engine.resume_runs_once(start + Delta::seconds(20)).await.unwrap();
        assert!(engine.before_queue_admission_hook.lock().unwrap().is_none());
        assert!(engine.before_queue_commit_hook.lock().unwrap().is_none());
        let count = usize::from(race == "commit_first");
        assert_eq!(h.queue.pending_messages(10).await.unwrap().len(), count, "{race}");
        for agent in ["a1", "a2"] { autonomy_gate::resume(&home, Some(agent)).unwrap(); }
        h.allow_manager("a2");
        h.engine(h.broker.clone()).resume_runs_once(start + Delta::minutes(2)).await.unwrap();
        assert_eq!(h.queue.pending_messages(10).await.unwrap().len(), count, "{race}");
        let run = h.store.get_run(&rows[0].run_id).await.unwrap().unwrap();
        assert_eq!(run.state, if count == 0 { "settled" } else { "awaiting_handoff" });
    }
}

#[tokio::test]
async fn delivery_failure_cron_rule_rechecks_origin_after_ack_and_restart() {
    use crate::autopilot_store::delivery_failures::{self, CRON, TRIGGER};
    use crate::cron_store::{CronStore, CronTaskRow};
    use crate::recipient_guard::origin::{self, tests as origin_fixture};

    let h = Harness::new().await;
    let home = &h.fixture.home;
    let owner = &h.fixture.admin.user_id;
    let recipient = "telegram:-100912345";
    h.fixture.db.bind_channel_identity(owner, "telegram", "912345", true).unwrap();
    let session = "telegram:-100912345:27#agent:a1";
    origin_fixture::channel_session(home, session, "a1").await;
    let mut proof = origin_fixture::draft(home, "a1", recipient, session, owner);
    proof.channel = "telegram".into();
    proof.channel_user_id = "912345".into();
    let proof_id = origin_fixture::insert_for_test(home, proof);
    assert!(origin::verify(home, "a1", recipient, Some(&proof_id)).is_ok());

    let mut schedule = CronTaskRow::new("synthetic-schedule".into(), "Schedule".into(), "a1".into(),
        "0 9 * * *".into(), "Synthetic".into());
    schedule.notify_channel = Some("telegram".into());
    schedule.notify_chat_id = Some("-100912345".into());
    schedule.notify_origin = Some(recipient.into());
    schedule.notify_thread_id = Some("27".into());
    schedule.notify_origin_proof = Some(proof_id);
    let schedules = CronStore::open(home).unwrap();
    schedules.insert(&schedule).await.unwrap();
    let generation = crate::cron_scheduler::delivery_failure_generation(&schedule).unwrap();
    let mut accounts = rusqlite::Connection::open(home.join("users.db")).unwrap();
    let account_fence = accounts.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
    assert_eq!(crate::cron_scheduler::delivery_failure_owner(home, &schedule.id, &generation).unwrap(),
        Some((owner.to_owned(), "a1".into())));
    drop(account_fence);
    let mut wrong_topic = schedule.clone();
    wrong_topic.id = "other-topic".into();
    wrong_topic.notify_thread_id = Some("28".into());
    schedules.insert(&wrong_topic).await.unwrap();
    let wrong_generation = crate::cron_scheduler::delivery_failure_generation(&wrong_topic).unwrap();
    assert!(crate::cron_scheduler::delivery_failure_owner(home, &wrong_topic.id, &wrong_generation).unwrap().is_none());

    // An interrupted occurrence remains unconfirmed in the reopened store.
    assert!(delivery_failures::claim_cron(home, &schedule.id, &generation, 0).unwrap().is_some());
    let reopened = AutopilotStore::open(home).unwrap();
    assert!(reopened.pending_cron_failures().await.unwrap().is_empty());
    assert!(delivery_failures::claim_cron(home, &schedule.id, &generation, 0).unwrap().is_none());

    let frame = h.fixture.h.handle_department_autopilot("autopilot.create", json!({
        "name":"managed delivery failure","trigger_event":TRIGGER,
        "conditions":{"field":"source","op":"eq","value":"cron"},
        "action":{"type":"steps","steps":[{"type":"delegate","target_agent":"a2","prompt":"Delivery {event_id}"}]},
    }), &h.fixture.admin).await;
    let crate::protocol::WsFrame::Response { ok: true, payload: Some(body), .. } = frame else {
        panic!("delivery rule create failed: {frame:?}");
    };
    let rule = body["rule"]["id"].as_str().unwrap();

    let id = delivery_failures::claim_cron(home, &schedule.id, &generation, 1).unwrap().unwrap();
    delivery_failures::complete_cron(home, &id, true).unwrap();
    let receipt = h.store.pending_cron_failures().await.unwrap().remove(0);
    let event = AutopilotEvent::DeliveryFailure(receipt);
    let engine = h.engine(h.broker.clone());

    let sessions = home.join("sessions.db");
    let offline_sessions = home.join("sessions.moved");
    std::fs::rename(&sessions, &offline_sessions).unwrap();
    let poll = engine.process_delivery_failures(CRON).await;
    let admission = engine.process_ordinary_rules(&event, Some(DurableDelivery::DeliveryFailure(&id))).await;
    let reopened = AutopilotStore::open(home).unwrap();
    let pending = reopened.pending_cron_failures().await.unwrap();
    std::fs::rename(&offline_sessions, &sessions).unwrap();

    let unavailable = crate::cron_scheduler::DELIVERY_ORIGIN_UNREADABLE;
    assert_eq!(poll.unwrap_err(), unavailable);
    assert_eq!(admission.unwrap_err(), unavailable);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, id);
    assert!(h.store.list_runs_for_rule(rule, 10).await.unwrap().is_empty());
    assert!(h.queue.pending_messages(10).await.unwrap().is_empty());
    drop(engine);

    let engine = h.engine(h.broker.clone());
    let created_rule = h.store.get_rule(rule).await.unwrap().unwrap();
    let action = serde_json::from_str(&created_rule.action).unwrap();
    assert!(!super::runs::replayable(event.origin(), &created_rule, TRIGGER, &action, &event.to_fields()));
    engine.process_ordinary_rules(&event, Some(DurableDelivery::DeliveryFailure(&id))).await.unwrap();
    drop(engine);

    let engine = h.engine(h.broker.clone());
    engine.process_delivery_failures(CRON).await.unwrap();
    assert!(h.store.pending_cron_failures().await.unwrap().is_empty());
    assert_eq!(h.store.list_runs_for_rule(rule, 10).await.unwrap().len(), 1);
    engine.resume_runs_once(Utc::now()).await.unwrap();
    let mut messages = h.queue.pending_messages(10).await.unwrap();
    assert_eq!(messages.len(), 1);
    let message = messages.remove(0);
    assert!(crate::autopilot_scope::queued_work_allowed(home, &message).await);
    let revoked = delivery_failures::claim_cron(home, &schedule.id, &generation, 2).unwrap().unwrap();
    delivery_failures::complete_cron(home, &revoked, true).unwrap();
    h.fixture.db.unbind_channel_identity("telegram", "912345").unwrap();
    assert!(!crate::autopilot_scope::queued_work_allowed(home, &message).await);
    engine.process_delivery_failures(CRON).await.unwrap();
    assert!(reopened.pending_cron_failures().await.unwrap().is_empty());
    assert_eq!(reopened.list_runs_for_rule(rule, 10).await.unwrap().len(), 1);
}
