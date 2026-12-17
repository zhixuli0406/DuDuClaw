//! Offline native regression cases. These never start a listener or an Odoo client.
use super::*;
use crate::autopilot_store::{AutopilotRuleRow, AutopilotStore};

fn request() -> String {
    json!({"secret":"synthetic","event":"odoo_assignee","model":"sale.order","record_id":42,
           "data":{"write_date":"2026-12-17 10:00:00","user_id":999,"company_id":777}})
    .to_string()
}

async fn fixture(
    lock: bool,
) -> (
    tempfile::TempDir,
    OdooWebhookState,
    broadcast::Receiver<AutopilotEvent>,
    AutopilotStore,
) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    if lock {
        duduclaw_core::gateway_instance::acquire(home).unwrap();
    }
    std::fs::write(
        home.join("config.toml"),
        "[odoo]\nurl='https://odoo.example.com'\ndb='synthetic'\nwebhook_enabled=true\nwebhook_secret='synthetic'\nmember_credentials=true\n",
    )
    .unwrap();
    let store = AutopilotStore::open(home).unwrap();
    let rule: AutopilotRuleRow = serde_json::from_value(json!({
        "id":"r","name":"sales","enabled":true,"trigger_event":"odoo_assignee",
        "conditions":"{}","action":"{}","created_at":"now","trigger_count":0
    }))
    .unwrap();
    store.insert_rule(&rule).await.unwrap();
    let (tx, rx) = broadcast::channel(8);
    let state = OdooWebhookState {
        home_dir: home.to_owned(),
        tx,
    };
    (dir, state, rx, store)
}

async fn ordinary(state: &OdooWebhookState, rx: &mut broadcast::Receiver<AutopilotEvent>) {
    let response = webhook_handler(State(state.clone()), request()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        json!({"ok":true,"delivered":true})
    );
    let AutopilotEvent::OdooEvent {
        record_id, record, ..
    } = rx.try_recv().unwrap()
    else {
        panic!("ordinary event expected")
    };
    assert_eq!(record_id, 42);
    assert_eq!(record["user_id"], 999);
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn busy_private_retry_never_replays_the_ordinary_event() {
    let (_dir, state, mut rx, store) = fixture(true).await;
    let conn = odoo::open(&state.home_dir).unwrap();
    conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    ordinary(&state, &mut rx).await;
    assert_eq!(
        handle(State(state.clone()), request()).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(rx.try_recv().is_err());
    conn.execute_batch("ROLLBACK").unwrap();
    drop(conn);
    assert!(store.odoo_claim().await.unwrap().is_none());
    assert_eq!(
        handle(State(state.clone()), request()).await.status(),
        StatusCode::ACCEPTED
    );
    assert!(rx.try_recv().is_err());
    drop(store);
    drop(rx);
    let next = AutopilotStore::open(&state.home_dir).unwrap();
    assert_eq!(
        handle(State(state.clone()), request()).await.status(),
        StatusCode::ACCEPTED
    );
    let receipt = next.odoo_claim().await.unwrap().unwrap();
    assert_eq!((receipt.model.as_str(), receipt.record), ("sale.order", 42));
    assert!(receipt.frozen.is_none() && !receipt.source.polled());
    assert_eq!(receipt.version, "2026-12-17 10:00:00");
    next.odoo_finish(&receipt, "scope_denied", false)
        .await
        .unwrap();
    assert_eq!(
        handle(State(state.clone()), request()).await.status(),
        StatusCode::ACCEPTED
    );
    assert!(next.odoo_claim().await.unwrap().is_none());
    let response = webhook_handler(State(state), request()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        json!({"ok":true,"delivered":false})
    );
}

#[tokio::test]
async fn private_schema_drift_and_lock_transition_do_not_unmount_ordinary_bus() {
    let (_dir, state, mut rx, store) = fixture(false).await;
    ordinary(&state, &mut rx).await;
    assert_eq!(
        handle(State(state.clone()), request()).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    duduclaw_core::gateway_instance::acquire(&state.home_dir).unwrap();
    let conn = odoo::open(&state.home_dir).unwrap();
    conn.execute_batch("CREATE TABLE autopilot_odoo_unexpected(x TEXT)")
        .unwrap();
    drop(store);
    let reopened = AutopilotStore::open(&state.home_dir).unwrap();
    assert!(reopened.get_rule("r").await.unwrap().is_some());
    assert!(reopened.odoo_claim().await.is_err());
    assert_eq!(
        handle(State(state.clone()), request()).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    ordinary(&state, &mut rx).await;
    conn.execute_batch("DROP TABLE autopilot_odoo_unexpected")
        .unwrap();
    assert_eq!(
        handle(State(state.clone()), request()).await.status(),
        StatusCode::ACCEPTED
    );
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn private_hints_require_secret_and_version_even_with_no_receiver() {
    let (_dir, state, rx, store) = fixture(true).await;
    drop(rx);
    for (key, replacement, status) in [
        ("synthetic", "wrong", StatusCode::UNAUTHORIZED),
        ("odoo_assignee", "ordinary", StatusCode::BAD_REQUEST),
        ("sale.order", "project.task", StatusCode::BAD_REQUEST),
        ("2026-12-17 10:00:00", "invalid", StatusCode::BAD_REQUEST),
    ] {
        assert_eq!(
            handle(State(state.clone()), request().replace(key, replacement))
                .await
                .status(),
            status
        );
    }
    assert!(store.odoo_claim().await.unwrap().is_none());
}

#[tokio::test]
async fn lost_ack_cannot_create_a_second_receipt_after_cleanup_and_later_consent() {
    let (_dir, state, mut rx, store) = fixture(true).await;
    assert_eq!(
        handle(State(state.clone()), request()).await.status(),
        StatusCode::ACCEPTED
    );
    let item = store.odoo_claim().await.unwrap().unwrap();
    assert_eq!(item.max_grant, 0);
    store
        .odoo_finish(&item, "odoo_owner_consent_required", false)
        .await
        .unwrap();
    let conn = odoo::open(&state.home_dir).unwrap();
    conn.execute_batch("UPDATE autopilot_odoo_inbox SET finished=1")
        .unwrap();
    // Drop the ACK and force housekeeping before adding the new grant.
    assert_eq!(
        handle(State(state.clone()), request()).await.status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        conn.query_row("SELECT count(*) FROM autopilot_odoo_inbox", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    conn.execute_batch(
        "INSERT INTO autopilot_odoo_grants(member,rule_id,digest,generation,allowed)
                       VALUES('owner','r','synthetic','generation',1)",
    )
    .unwrap();
    drop(conn);
    drop(store);
    let reopened = AutopilotStore::open(&state.home_dir).unwrap();
    assert_eq!(
        handle(State(state.clone()), request()).await.status(),
        StatusCode::ACCEPTED
    );
    assert!(reopened.odoo_claim().await.unwrap().is_none());
    assert_eq!(
        handle(
            State(state.clone()),
            request().replace("10:00:00", "10:00:01")
        )
        .await
        .status(),
        StatusCode::ACCEPTED
    );
    let new = reopened.odoo_claim().await.unwrap().unwrap();
    assert_eq!(new.version, "2026-12-17 10:00:01");
    assert_eq!(new.max_grant, 1);
    assert!(rx.try_recv().is_err());
    ordinary(&state, &mut rx).await;
}

// Seed the old catalog before opening the production store. No remote call.
async fn legacy_fixture(
    with_replay: bool,
) -> (tempfile::TempDir, OdooWebhookState, AutopilotStore) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    duduclaw_core::gateway_instance::acquire(home).unwrap();
    std::fs::write(home.join("config.toml"),
        "[odoo]\nurl='https://odoo.example.com'\ndb='synthetic'\nwebhook_enabled=true\nwebhook_secret='synthetic'\nmember_credentials=true\n").unwrap();
    let (db, _) = crate::approval::open_private_sqlite(home, "autopilot.db", "autopilot").unwrap();
    db.execute_batch(include_str!(
        "../../../../duduclaw-import/src/autopilot-odoo-v189.sql"
    ))
    .unwrap();
    if with_replay {
        db.execute_batch(include_str!(
            "../../../../duduclaw-import/src/autopilot-odoo-replay-v189.sql"
        ))
        .unwrap();
    }
    drop(db);
    let store = AutopilotStore::open(home).unwrap();
    let rule: AutopilotRuleRow = serde_json::from_value(json!({
        "id":"r","name":"sales","enabled":true,"trigger_event":"odoo_assignee",
        "conditions":"{}","action":"{}","created_at":"now","trigger_count":0
    }))
    .unwrap();
    store.insert_rule(&rule).await.unwrap();
    let db = odoo::open(home).unwrap();
    db.execute_batch(
        "INSERT INTO autopilot_odoo_grants(member,rule_id,digest,generation,allowed)
        VALUES('owner','r','synthetic','generation',1)",
    )
    .unwrap();
    let state = OdooWebhookState {
        home_dir: home.to_owned(),
        tx: broadcast::channel(8).0,
    };
    (dir, state, store)
}

async fn private_page(state: &OdooWebhookState, at: &str, previous: Option<&str>) {
    let table = read_config_table(&state.home_dir).unwrap();
    let mut source = serde_json::to_value(assignee::Source::new(&table["odoo"], None)).unwrap();
    source["poll_connection"] = json!("synthetic-poll");
    odoo::accept(
        &state.home_dir,
        serde_json::from_value(source).unwrap(),
        vec![("sale.order".into(), 42, at.into())],
        Some((
            "key".into(),
            "sale.order".into(),
            at.into(),
            previous.map(String::from),
        )),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn empty_old_inbox_and_history_require_a_server_observation_after_restart() {
    let (_dir, state, store) = legacy_fixture(false).await;
    assert_eq!(
        handle(State(state.clone()), request()).await.status(),
        StatusCode::ACCEPTED
    );
    let probe = store.odoo_claim().await.unwrap().unwrap();
    assert!(probe.observe_only);
    assert_eq!(probe.max_grant, 0);
    let trusted = "2026-12-17 10:00:12";
    odoo::observe(&state.home_dir, &probe.source, "sale.order", 42, trusted).unwrap();
    store
        .odoo_finish(&probe, "odoo_upgrade_baseline", false)
        .await
        .unwrap();
    drop(store);
    let store = AutopilotStore::open(&state.home_dir).unwrap();
    private_page(&state, "2026-12-17 10:00:00", None).await;
    assert_eq!(
        handle(
            State(state.clone()),
            request().replace("10:00:00", "10:00:11")
        )
        .await
        .status(),
        StatusCode::ACCEPTED
    );
    assert!(store.odoo_claim().await.unwrap().is_none());
    private_page(&state, "2026-12-17 10:00:13", Some("2026-12-17 10:00:00")).await;
    let new = store.odoo_claim().await.unwrap().unwrap();
    assert!(!new.observe_only);
    assert_eq!(new.max_grant, 1);
    assert_eq!(new.version, "2026-12-17 10:00:13");
}

#[tokio::test]
async fn existing_replay_catalog_is_not_proof_of_complete_history() {
    let (_dir, state, store) = legacy_fixture(true).await;
    private_page(&state, "2026-12-17 10:00:00", None).await;
    assert!(store.odoo_claim().await.unwrap().is_none());
    drop(store);
    let store = AutopilotStore::open(&state.home_dir).unwrap();
    assert_eq!(
        handle(State(state.clone()), request()).await.status(),
        StatusCode::ACCEPTED
    );
    assert!(store.odoo_claim().await.unwrap().is_none());
    assert_eq!(
        handle(
            State(state.clone()),
            request().replace("10:00:00", "10:00:01")
        )
        .await
        .status(),
        StatusCode::ACCEPTED
    );
    let new = store.odoo_claim().await.unwrap().unwrap();
    assert!(!new.observe_only);
    assert_eq!(new.max_grant, 1);
}
