//! Private outbox acceptance/restart tests; no network or real sleeps.
use super::*;
use crate::drive_watch::{auth, store as drive};

struct Harness {
    home: crate::fs_safe::GatewayTestHome,
    store: Arc<AutopilotStore>,
    tasks: Arc<TaskStore>,
    queue: Arc<MessageQueue>,
    tx: broadcast::Sender<AutopilotEvent>,
}

impl Harness {
    async fn new(events: usize) -> Self {
        let home = crate::fs_safe::gateway_private_test_home();
        duduclaw_core::identity_token::ensure_key(home.path()).unwrap();
        duduclaw_core::gateway_instance::acquire(home.path()).unwrap();
        let agent = home.path().join("agents/worker");
        std::fs::create_dir_all(&agent).unwrap();
        std::fs::write(agent.join("agent.toml"), "[agent]\nname = 'worker'\nstatus = 'active'\n").unwrap();
        let store = Arc::new(AutopilotStore::open(home.path()).unwrap());
        let watch = drive::DriveWatch::new("folder".into(), "admin".into(), "company:oauth:fixture".into(),
            "start".into(), "2026-01-01T00:00:00Z".into());
        drive::insert(home.path(), watch.clone()).unwrap();
        let rule = AutopilotRuleRow {
            id: "drive-rule".into(), name: "Drive fixture".into(), enabled: true,
            trigger_event: "drive_file".into(), conditions: serde_json::json!({"all":[
                {"field":"watch_id","op":"eq","value":watch.id},
                {"field":"kind","op":"in","value":["removed"]}
            ]}).to_string(),
            action: serde_json::json!({"type":"delegate", "target_agent":"worker", "prompt":"Check {name}"}).to_string(),
            created_at: chrono::Utc::now().to_rfc3339(), last_triggered_at: None, trigger_count: 0,
            sequence: None, metadata: None, active_window: None, run_policy: None,
            owner_department: None, created_by_user_id: None, updated_by_user_id: None, updated_at: None,
        };
        store.insert_rule(&rule).await.unwrap();
        let conn = rusqlite::Connection::open(drive::store_path(home.path())).unwrap();
        for n in 1..=events {
            let id = n as i64;
            // Identical payloads with distinct row IDs must remain distinct events.
            let payload = serde_json::json!({"watch_id":watch.id,"file_id":"file_1","kind":"removed",
                "name":"report.txt","mime_type":"text/plain","modified_time":"2026-01-02T00:00:00Z"}).to_string();
            let ts = "2026-01-02T00:00:00Z";
            let tag = auth::sign(home.path(), b"event", &[&id.to_be_bytes(), b"drive_file", payload.as_bytes(), ts.as_bytes()]).unwrap();
            conn.execute("INSERT INTO drive_watch_outbox(id,event,payload,ts,source) VALUES(?1,'drive_file',?2,?3,?4)",
                rusqlite::params![id, payload, ts, tag]).unwrap();
        }
        let tasks = Arc::new(TaskStore::open(home.path()).unwrap());
        let queue = Arc::new(MessageQueue::open(home.path()).unwrap());
        let (tx, _) = broadcast::channel(2);
        Self { home, store, tasks, queue, tx }
    }

    fn engine(&self) -> AutopilotEngine {
        AutopilotEngine::new(self.home.path().into(), self.store.clone(), self.tasks.clone(),
            Some(self.queue.clone()), self.tx.subscribe())
    }

    fn pending(&self) -> Vec<crate::events_store::EventRow> {
        drive::pending_events(self.home.path(), 1000).unwrap()
    }

    async fn runs(&self) -> Vec<crate::autopilot_store::AutopilotRunRow> {
        self.store.list_runs_for_rule("drive-rule", 100).await.unwrap()
    }
}

#[tokio::test]
async fn drive_outbox_revalidates_persisted_conditions_before_acceptance() {
    let h = Harness::new(1).await;
    let original = h.store.get_rule("drive-rule").await.unwrap().unwrap();
    let row = h.pending().remove(0);
    let event = drive_row_to_event(h.home.path(), &row).unwrap();
    let engine = h.engine();
    for conditions in ["{}", "null", "not JSON", "{\"any\":[]}"] {
        let mut invalid = original.clone();
        invalid.conditions = conditions.into();
        h.store.replace_company_rule_definition("drive-rule", &invalid, None, "test").await.unwrap().unwrap();
        engine.process_event_delivery(&event, Some(row.id)).await.unwrap();
        assert!(h.runs().await.is_empty(), "{conditions}");
        assert!(h.queue.pending_messages(10).await.unwrap().is_empty());
    }
    h.store.replace_company_rule_definition("drive-rule", &original, None, "test").await.unwrap().unwrap();
    engine.process_event(&AutopilotEvent::CepTrigger {
        rule_id: "drive-rule".into(), then_event: "drive_file".into(),
        fields: Value::Object(event.to_fields()),
    }).await.unwrap();
    assert!(h.runs().await.is_empty(), "Drive rules must not accept CEP delivery");
    engine.process_event_delivery(&event, Some(row.id)).await.unwrap();
    assert_eq!(h.runs().await.len(), 1);
}

#[tokio::test]
async fn drive_outbox_rejects_persisted_rule_after_watch_removal() {
    let h = Harness::new(1).await;
    let row = h.pending().remove(0);
    let event = drive_row_to_event(h.home.path(), &row).unwrap();
    let watch_id = event.to_fields()["watch_id"].as_str().unwrap().to_string();
    drive::remove(h.home.path(), &watch_id).unwrap();
    h.engine().process_event_delivery(&event, Some(row.id)).await.unwrap();
    assert!(h.runs().await.is_empty());
    assert!(h.queue.pending_messages(10).await.unwrap().is_empty());
}

#[tokio::test]
async fn drive_outbox_crash_after_send_before_process_redelivers() {
    let h = Harness::new(1).await;
    let engine = h.engine();
    let row = h.pending().remove(0);
    // A bus send (including an obsolete producer) can never ACK the outbox.
    h.tx.send(drive_row_to_event(h.home.path(), &row).unwrap()).unwrap();
    drop(engine); // crash before recv/process
    assert_eq!(h.pending()[0].id, row.id);
    assert!(h.runs().await.is_empty());
    let restarted = h.engine();
    restarted.process_drive_outbox().await.unwrap();
    assert!(h.pending().is_empty());
    assert_eq!(h.runs().await.len(), 1);
    assert!(h.queue.pending_messages(10).await.unwrap().is_empty(), "ACK follows durable acceptance, before execution");
    restarted.resume_runs_once(chrono::Utc::now()).await.unwrap();
    assert_eq!(h.queue.pending_messages(10).await.unwrap().len(), 1);
}

#[tokio::test]
async fn drive_outbox_engine_gone_other_receivers_cannot_ack() {
    let h = Harness::new(1).await;
    let engine = h.engine();
    let mut observer = h.tx.subscribe();
    drop(engine);
    let event = drive_row_to_event(h.home.path(), &h.pending()[0]).unwrap();
    assert!(h.tx.send(event).is_ok());
    observer.recv().await.unwrap();
    assert_eq!(h.pending().len(), 1);
    assert!(h.runs().await.is_empty());
    h.engine().process_drive_outbox().await.unwrap();
    assert!(h.pending().is_empty());
    assert_eq!(h.runs().await.len(), 1);
}

#[tokio::test]
async fn drive_outbox_broadcast_lag_does_not_lose_events() {
    let h = Harness::new(5).await;
    let mut engine = h.engine();
    let mut observer = h.tx.subscribe();
    for row in h.pending() {
        h.tx.send(drive_row_to_event(h.home.path(), &row).unwrap()).unwrap();
    }
    assert!(matches!(observer.try_recv(), Err(broadcast::error::TryRecvError::Lagged(_))));
    assert!(matches!(engine.event_rx.try_recv(), Err(broadcast::error::TryRecvError::Lagged(_))));
    assert_eq!(h.pending().len(), 5);
    engine.process_drive_outbox().await.unwrap();
    assert!(h.pending().is_empty());
    assert_eq!(h.runs().await.len(), 5);
    engine.resume_runs_once(chrono::Utc::now()).await.unwrap();
    assert_eq!(h.queue.pending_messages(10).await.unwrap().len(), 5);
}

#[tokio::test]
async fn drive_outbox_ack_failure_after_acceptance_is_idempotent_on_restart() {
    let h = Harness::new(1).await;
    let conn = rusqlite::Connection::open(drive::store_path(h.home.path())).unwrap();
    conn.execute_batch("CREATE TRIGGER fail_ack BEFORE DELETE ON drive_watch_outbox
        BEGIN SELECT RAISE(ABORT,'fixture crash before ACK'); END;").unwrap();
    let engine = h.engine();
    assert!(engine.process_drive_outbox().await.is_err());
    assert_eq!(h.pending().len(), 1);
    assert_eq!(h.runs().await.len(), 1);
    // Execution can finish before ACK is retried; it must not be duplicated.
    engine.resume_runs_once(chrono::Utc::now()).await.unwrap();
    assert_eq!(h.queue.pending_messages(10).await.unwrap().len(), 1);
    drop(engine);
    conn.execute_batch("DROP TRIGGER fail_ack").unwrap();
    let restarted = h.engine();
    restarted.process_drive_outbox().await.unwrap();
    restarted.resume_runs_once(chrono::Utc::now()).await.unwrap();
    assert!(h.pending().is_empty());
    assert_eq!(h.runs().await.len(), 1);
    assert_eq!(h.queue.pending_messages(10).await.unwrap().len(), 1);
}

#[tokio::test]
async fn drive_outbox_full_run_queue_keeps_unaccepted_row() {
    let h = Harness::new(1).await;
    let engine = h.engine();
    let event = drive_row_to_event(h.home.path(), &h.pending()[0]).unwrap();
    let rule = h.store.get_rule("drive-rule").await.unwrap().unwrap();
    for id in 100..120 {
        engine.start_run_delivery(
            EventOrigin::gateway(), &rule, "drive_file", &event.to_fields(),
            chrono::Utc::now(), Some(DurableDelivery::Drive(id)),
        ).await.unwrap();
    }
    assert!(engine.process_drive_outbox().await.is_err());
    assert_eq!(h.pending().len(), 1);
    assert_eq!(h.runs().await.len(), 20);
    engine.resume_runs_once(chrono::Utc::now()).await.unwrap();
    engine.process_drive_outbox().await.unwrap();
    assert!(h.pending().is_empty());
    assert_eq!(h.runs().await.len(), 21);
}
