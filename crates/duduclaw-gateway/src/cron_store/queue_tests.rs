//! Unit tests for `cron_run_queue` persistence, deduplication, startup recovery,
//! routed receipt reconciliation, and `SQLITE_BUSY` retry/backfill.

use super::*;
use chrono::{TimeZone, Utc};
use rusqlite::{Connection, TransactionBehavior, params};
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration as StdDuration;

async fn insert_task_async(store: &CronStore, id: &str, name: &str, enabled: bool) -> CronTaskRow {
    let mut row = CronTaskRow::new(
        id.into(),
        name.into(),
        "worker".into(),
        "0 8 * * *".into(),
        "daily report".into(),
    );
    row.enabled = enabled;
    store.insert(&row).await.unwrap();
    row
}

async fn mark_task_routed(store: &CronStore, task_id: &str, proof: &str) {
    let guard = store.conn.lock().await;
    guard
        .execute(
            "INSERT INTO cron_routed_sources_v1(cron_id, proof, created_at) VALUES (?1, ?2, ?3)",
            params![task_id, proof, Utc::now().to_rfc3339()],
        )
        .unwrap();
}

fn setup_sessions_db_with_occurrences(home: &Path, entries: &[(&str, i64, &str)]) {
    let db_path = home.join("sessions.db");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(crate::cron_scheduler::routed::SCHEMA)
        .unwrap();
    for (task_id, slot_unix, state) in entries {
        let ticket = if *state == "attempting" {
            Some("lost-ticket-1")
        } else {
            None
        };
        let body = if matches!(*state, "ready" | "attempting") {
            Some("prepared payload")
        } else {
            None
        };
        conn.execute(
            "INSERT INTO routed_cron_occurrences_v1
                 (cron_id, trigger_kind, trigger_key, revision, proof, state, body, attempts, ticket, recorded_at, next_check)
             VALUES (?1, 'slot', ?2, 'rev-1', 'proof-1', ?3, ?4, 1, ?5, ?6, ?6)",
            params![task_id, slot_unix.to_string(), state, body, ticket, *slot_unix],
        )
        .unwrap();
    }
    drop(conn);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

#[tokio::test]
async fn enqueue_claim_complete_lifecycle_separates_timestamps_and_dedupes() {
    let home = crate::fs_safe::private_test_home().unwrap();
    let store = CronStore::open(home.path()).unwrap();
    insert_task_async(&store, "t1", "Task 1", true).await;

    let slot = 1_700_000_000i64;
    let req = EnqueueRequest::scheduled(
        "t1",
        slot,
        Some("user-1".into()),
        Some(r#"{"slot":1700000000}"#.into()),
    );
    let enqueued = match store
        .enqueue_run(req.clone(), 1_700_000_010, 1800, 200)
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(row) => row,
        other => panic!("expected Enqueued, got {other:?}"),
    };
    assert_eq!(enqueued.status, QueueRunStatus::Queued);
    assert_eq!(enqueued.enqueued_at, 1_700_000_010);
    assert_eq!(enqueued.queue_deadline_at, 1_700_001_810);
    assert_eq!(enqueued.first_deferred_at, None);
    assert_eq!(enqueued.started_at, None);
    assert_eq!(enqueued.finished_at, None);
    assert_eq!(enqueued.dedupe_key, format!("sched:t1:{slot}"));

    // Exact same dedupe_key is idempotently dropped.
    assert_eq!(
        store
            .enqueue_run(req, 1_700_000_020, 1800, 200)
            .await
            .unwrap(),
        EnqueueOutcome::Duplicate
    );

    // A second scheduled slot for the same task while one is already queued is suppressed.
    let next_slot_req = EnqueueRequest::scheduled("t1", slot + 3600, Some("user-1".into()), None);
    assert_eq!(
        store
            .enqueue_run(next_slot_req, 1_700_000_025, 1800, 200)
            .await
            .unwrap(),
        EnqueueOutcome::Duplicate
    );

    // owner_ask_resume has higher priority (5 > 0) and is claimed before scheduled runs.
    let resume_req = EnqueueRequest::owner_ask_resume("t1", "ask-run-1", Some("user-1".into()));
    let resume_row = match store
        .enqueue_run(resume_req, 1_700_000_030, 1800, 200)
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(row) => row,
        other => panic!("expected Enqueued resume, got {other:?}"),
    };
    assert_eq!(resume_row.priority, queue::PRIORITY_OWNER_ASK_RESUME);

    let first_claimed = store
        .claim_next_run("boot-1", 1_700_000_100, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first_claimed.id, resume_row.id);
    assert_eq!(first_claimed.status, QueueRunStatus::Running);
    assert_eq!(first_claimed.enqueued_at, 1_700_000_030);
    assert_eq!(first_claimed.started_at, Some(1_700_000_100));
    assert_eq!(first_claimed.worker_instance_id.as_deref(), Some("boot-1"));

    let second_claimed = store
        .claim_next_run("boot-1", 1_700_000_200, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second_claimed.id, enqueued.id);
    assert_eq!(second_claimed.enqueued_at, 1_700_000_010);
    assert_eq!(second_claimed.started_at, Some(1_700_000_200));

    // Settle scheduled run into completed / ok.
    let settled = store
        .complete_run(&QueueSettlement::Finished {
            run_id: enqueued.id.clone(),
            status: QueueRunStatus::Completed,
            substatus: Some(QueueRunSubstatus::Ok),
            finished_at: 1_700_000_250,
            error: None,
        })
        .await
        .unwrap();
    assert!(settled);

    let persisted = store.get_queued_run(&enqueued.id).await.unwrap().unwrap();
    assert_eq!(persisted.status, QueueRunStatus::Completed);
    assert_eq!(persisted.substatus, Some(QueueRunSubstatus::Ok));
    assert_eq!(persisted.enqueued_at, 1_700_000_010);
    assert_eq!(persisted.started_at, Some(1_700_000_200));
    assert_eq!(persisted.finished_at, Some(1_700_000_250));

    // Dedupe key remains occupied after terminal completion (prevents replay).
    assert_eq!(
        store
            .enqueue_run(
                EnqueueRequest::scheduled("t1", slot, None, None),
                1_700_000_300,
                1800,
                200,
            )
            .await
            .unwrap(),
        EnqueueOutcome::Duplicate
    );
}

#[tokio::test]
async fn queue_depth_cap_marks_task_skipped_and_rejects_enqueue() {
    let home = crate::fs_safe::private_test_home().unwrap();
    let store = CronStore::open(home.path()).unwrap();
    insert_task_async(&store, "t1", "T1", true).await;
    insert_task_async(&store, "t2", "T2", true).await;
    insert_task_async(&store, "t3", "T3", true).await;

    let slot = 1_700_000_000i64;
    assert!(matches!(
        store
            .enqueue_run(EnqueueRequest::scheduled("t1", slot, None, None), 1000, 1800, 2)
            .await
            .unwrap(),
        EnqueueOutcome::Enqueued(_)
    ));
    assert!(matches!(
        store
            .enqueue_run(EnqueueRequest::scheduled("t2", slot, None, None), 1001, 1800, 2)
            .await
            .unwrap(),
        EnqueueOutcome::Enqueued(_)
    ));

    let third = store
        .enqueue_run(EnqueueRequest::scheduled("t3", slot, None, None), 1002, 1800, 2)
        .await
        .unwrap();
    assert_eq!(
        third,
        EnqueueOutcome::QueueFull {
            current_depth: 2,
            max_depth: 2
        }
    );

    let t3 = store.get("t3").await.unwrap().unwrap();
    assert_eq!(t3.last_status.as_deref(), Some("skipped"));
    assert_eq!(t3.last_error.as_deref(), Some(ERROR_CRON_QUEUE_FULL));
}

#[tokio::test]
async fn first_deferred_at_written_once_never_overwritten_and_enables_starvation_claim() {
    let home = crate::fs_safe::private_test_home().unwrap();
    let store = CronStore::open(home.path()).unwrap();
    insert_task_async(&store, "t1", "T1", true).await;
    insert_task_async(&store, "t2", "T2", true).await;

    let run_a = match store
        .enqueue_run(EnqueueRequest::scheduled("t1", 1000, None, None), 1000, 1800, 200)
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(row) => row,
        other => panic!("unexpected {other:?}"),
    };

    // First defer writes first_deferred_at = 1010.
    assert_eq!(store.mark_first_deferred_once(1010).await.unwrap(), 1);
    assert_eq!(
        store.get_queued_run(&run_a.id).await.unwrap().unwrap().first_deferred_at,
        Some(1010)
    );

    // Subsequent defer ticks do NOT overwrite first_deferred_at and perform 0 writes.
    assert_eq!(store.mark_first_deferred_once(1050).await.unwrap(), 0);
    assert_eq!(
        store.get_queued_run(&run_a.id).await.unwrap().unwrap().first_deferred_at,
        Some(1010)
    );

    // A later queued run gets its own first_deferred_at without touching run_a.
    let run_b = match store
        .enqueue_run(EnqueueRequest::scheduled("t2", 1060, None, None), 1060, 1800, 200)
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(row) => row,
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(store.mark_first_deferred_once(1070).await.unwrap(), 1);
    assert_eq!(
        store.get_queued_run(&run_a.id).await.unwrap().unwrap().first_deferred_at,
        Some(1010)
    );
    assert_eq!(
        store.get_queued_run(&run_b.id).await.unwrap().unwrap().first_deferred_at,
        Some(1070)
    );

    let summary = store.active_queue_summary(1120).await.unwrap();
    assert_eq!(summary.queued_count, 2);
    assert_eq!(summary.deferred_count, 2);
    assert_eq!(summary.per_task["t1"].deferred_secs, Some(110));
    assert_eq!(summary.per_task["t1"].queue_position, Some(1));
    assert_eq!(summary.per_task["t2"].deferred_secs, Some(50));
    assert_eq!(summary.per_task["t2"].queue_position, Some(2));

    // Starvation cutoff (now=1315, max_defer=300 -> cutoff=1015): only run_a qualifies.
    let starved = store
        .claim_next_run("boot-1", 1315, Some(1015))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(starved.id, run_a.id);

    // run_b (first_deferred_at=1070 > 1015) is NOT eligible for starvation override yet.
    assert!(
        store
            .claim_next_run("boot-1", 1315, Some(1015))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn expire_timed_out_runs_and_cancel_only_queued() {
    let home = crate::fs_safe::private_test_home().unwrap();
    let store = CronStore::open(home.path()).unwrap();
    insert_task_async(&store, "t1", "T1", true).await;
    insert_task_async(&store, "t2", "T2", true).await;

    let run_expire = match store
        .enqueue_run(EnqueueRequest::scheduled("t1", 1000, Some("u1".into()), None), 1000, 60, 200)
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(row) => row,
        other => panic!("unexpected {other:?}"),
    };
    let run_active = match store
        .enqueue_run(EnqueueRequest::scheduled("t2", 1000, Some("u2".into()), None), 1000, 1800, 200)
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(row) => row,
        other => panic!("unexpected {other:?}"),
    };

    // Move run_active to running; cancel_queued_run must refuse to cancel a running row.
    let claimed = store.claim_next_run("boot-1", 1070, None).await.unwrap().unwrap();
    assert_eq!(claimed.id, run_active.id);
    assert!(!store.cancel_queued_run(&run_active.id, 1075, Some("manual")).await.unwrap());

    // Expire run_expire once; a second sweep returns nothing.
    let expired = store.expire_timed_out_runs(1080).await.unwrap();
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].id, run_expire.id);
    assert_eq!(expired[0].status, QueueRunStatus::QueueTimedOut);
    assert!(expired[0].notified_timeout);
    assert_eq!(expired[0].error.as_deref(), Some(ERROR_QUEUE_TIMED_OUT));
    assert!(store.expire_timed_out_runs(1081).await.unwrap().is_empty());
}

#[tokio::test]
async fn delete_and_disable_cancel_queued_but_preserve_running() {
    let home = crate::fs_safe::private_test_home().unwrap();
    let store = CronStore::open(home.path()).unwrap();
    insert_task_async(&store, "t1", "TaskOne", true).await;
    insert_task_async(&store, "t2", "TaskTwo", true).await;
    insert_task_async(&store, "t3", "TaskThree", true).await;

    let q1 = match store
        .enqueue_run(EnqueueRequest::scheduled("t1", 1000, None, None), 1000, 1800, 200)
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(row) => row,
        other => panic!("unexpected {other:?}"),
    };
    let r2 = match store
        .enqueue_run(EnqueueRequest::scheduled("t2", 1000, None, None), 1001, 1800, 200)
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(row) => row,
        other => panic!("unexpected {other:?}"),
    };
    let q2_resume = match store
        .enqueue_run(EnqueueRequest::owner_ask_resume("t2", "ask-1", None), 1002, 1800, 200)
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(row) => row,
        other => panic!("unexpected {other:?}"),
    };
    let q3 = match store
        .enqueue_run(EnqueueRequest::scheduled("t3", 1000, None, None), 1003, 1800, 200)
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(row) => row,
        other => panic!("unexpected {other:?}"),
    };

    // Move r2 into running directly (claim q2_resume first would claim resume; force r2 running via SQL).
    {
        let guard = store.conn.lock().await;
        guard
            .execute(
                "UPDATE cron_run_queue SET status = 'running', started_at = 1010, worker_instance_id = 'boot-1' WHERE id = ?1",
                params![&r2.id],
            )
            .unwrap();
    }

    assert!(store.delete("t1").await.unwrap());
    assert_eq!(
        store.get_queued_run(&q1.id).await.unwrap().unwrap().status,
        QueueRunStatus::Cancelled
    );

    assert!(store.delete_by_name("TaskTwo").await.unwrap());
    assert_eq!(
        store.get_queued_run(&q2_resume.id).await.unwrap().unwrap().status,
        QueueRunStatus::Cancelled
    );
    assert_eq!(
        store.get_queued_run(&r2.id).await.unwrap().unwrap().status,
        QueueRunStatus::Running
    );

    assert!(store.set_enabled("t3", false).await.unwrap());
    let q3_after = store.get_queued_run(&q3.id).await.unwrap().unwrap();
    assert_eq!(q3_after.status, QueueRunStatus::Cancelled);
    assert_eq!(q3_after.error.as_deref(), Some("task_disabled"));
}

#[tokio::test]
async fn recover_on_startup_handles_queued_running_and_routed_receipts_honestly() {
    let home = crate::fs_safe::private_test_home().unwrap();
    let store = CronStore::open(home.path()).unwrap();

    // Create tasks covering all startup recovery branches.
    insert_task_async(&store, "q_valid", "Queued Valid", true).await;
    insert_task_async(&store, "q_expired", "Queued Expired", true).await;
    insert_task_async(&store, "q_disabled", "Queued Disabled", true).await;
    insert_task_async(&store, "r_legacy", "Running Legacy", true).await;
    insert_task_async(&store, "r_ready", "Routed Ready", true).await;
    insert_task_async(&store, "r_sent", "Routed Sent", true).await;
    insert_task_async(&store, "r_attempting", "Routed Attempting", true).await;
    insert_task_async(&store, "r_missing", "Routed Missing Receipt", true).await;
    insert_task_async(&store, "r_still_running_receipt", "Routed Receipt Running", true).await;
    insert_task_async(&store, "q_routed_already_ready", "Queued Routed Ready", true).await;
    insert_task_async(&store, "r_own_boot", "Running Own Boot", true).await;

    for (tid, proof) in [
        ("r_ready", "p-ready"),
        ("r_sent", "p-sent"),
        ("r_attempting", "p-attempt"),
        ("r_missing", "p-missing"),
        ("r_still_running_receipt", "p-running"),
        ("q_routed_already_ready", "p-qready"),
    ] {
        mark_task_routed(&store, tid, proof).await;
    }

    let slot = 1_750_000_000i64;
    let boot_now = 1_750_000_600i64;

    setup_sessions_db_with_occurrences(
        home.path(),
        &[
            ("r_ready", slot, "ready"),
            ("r_sent", slot, "sent"),
            ("r_attempting", slot, "attempting"),
            ("r_still_running_receipt", slot, "running"),
            ("q_routed_already_ready", slot, "ready"),
        ],
    );

    // Enqueue all rows.
    let q_valid = match store
        .enqueue_run(EnqueueRequest::scheduled("q_valid", slot, None, None), slot + 10, 1800, 200)
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(r) => r,
        other => panic!("{other:?}"),
    };
    store.mark_first_deferred_once(slot + 20).await.unwrap();

    let q_expired = match store
        .enqueue_run(EnqueueRequest::scheduled("q_expired", slot, Some("owner-1".into()), None), slot + 10, 100, 200)
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(r) => r,
        other => panic!("{other:?}"),
    };
    let q_disabled = match store
        .enqueue_run(EnqueueRequest::scheduled("q_disabled", slot, None, None), slot + 10, 1800, 200)
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(r) => r,
        other => panic!("{other:?}"),
    };
    let q_routed_ready = match store
        .enqueue_run(EnqueueRequest::scheduled("q_routed_already_ready", slot, None, None), slot + 10, 1800, 200)
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(r) => r,
        other => panic!("{other:?}"),
    };

    // Disable q_disabled directly in SQL to simulate disable before/outside queue cancellation.
    {
        let guard = store.conn.lock().await;
        guard
            .execute("UPDATE cron_tasks SET enabled = 0 WHERE id = 'q_disabled'", [])
            .unwrap();
    }

    // Create orphaned running rows from previous boot (`boot-old`) and one from `boot-new`.
    let mut running_ids = std::collections::BTreeMap::new();
    for tid in [
        "r_legacy",
        "r_ready",
        "r_sent",
        "r_attempting",
        "r_missing",
        "r_still_running_receipt",
        "r_own_boot",
    ] {
        let row = match store
            .enqueue_run(EnqueueRequest::scheduled(tid, slot, None, None), slot + 5, 1800, 200)
            .await
            .unwrap()
        {
            EnqueueOutcome::Enqueued(r) => r,
            other => panic!("{other:?}"),
        };
        let worker = if tid == "r_own_boot" { "boot-new" } else { "boot-old" };
        let guard = store.conn.lock().await;
        guard
            .execute(
                "UPDATE cron_run_queue SET status = 'running', started_at = ?2, worker_instance_id = ?3 WHERE id = ?1",
                params![&row.id, slot + 15, worker],
            )
            .unwrap();
        running_ids.insert(tid, row.id);
    }

    let report = store.recover_on_startup(boot_now, "boot-new").await.unwrap();

    // 1. Valid queued row preserved with original enqueued_at/deadline and cleared first_deferred_at.
    assert_eq!(report.recovered_queued.len(), 1);
    assert_eq!(report.recovered_queued[0].id, q_valid.id);
    assert_eq!(report.recovered_queued[0].enqueued_at, slot + 10);
    assert_eq!(report.recovered_queued[0].queue_deadline_at, slot + 10 + 1800);
    assert_eq!(report.recovered_queued[0].first_deferred_at, None);

    // 2. Disabled queued row cancelled.
    assert_eq!(report.cancelled_stale_queued, 1);
    assert_eq!(
        store.get_queued_run(&q_disabled.id).await.unwrap().unwrap().status,
        QueueRunStatus::Cancelled
    );

    // 3. Expired queued row timed out with notified_timeout = true.
    assert_eq!(report.timed_out_queued.len(), 1);
    assert_eq!(report.timed_out_queued[0].id, q_expired.id);
    assert_eq!(report.timed_out_queued[0].status, QueueRunStatus::QueueTimedOut);
    assert!(report.timed_out_queued[0].notified_timeout);

    // 4. Routed ready/sent (running + queued) -> completed_via_receipt_recovery, no failure_count bump.
    let recovered_receipt_ids: std::collections::BTreeSet<&str> = report
        .recovered_via_receipt
        .iter()
        .map(|r| r.id.as_str())
        .collect();
    assert_eq!(recovered_receipt_ids.len(), 3);
    assert!(recovered_receipt_ids.contains(running_ids["r_ready"].as_str()));
    assert!(recovered_receipt_ids.contains(running_ids["r_sent"].as_str()));
    assert!(recovered_receipt_ids.contains(q_routed_ready.id.as_str()));
    for tid in ["r_ready", "r_sent", "q_routed_already_ready"] {
        let task = store.get(tid).await.unwrap().unwrap();
        assert_eq!(task.failure_count, 0, "{tid} must not bump failure_count");
        assert!(task.last_run_at.is_some(), "{tid} must advance last_run_at");
    }

    // 5. Routed attempting (P2-S1) -> completed / delivery_uncertain, no failure_count bump,
    //    and surfaces delivery_uncertain_on_restart on cron_tasks for dashboard visibility.
    assert_eq!(report.delivery_uncertain.len(), 1);
    assert_eq!(report.delivery_uncertain[0].id, running_ids["r_attempting"]);
    assert_eq!(report.delivery_uncertain[0].status, QueueRunStatus::Completed);
    assert_eq!(
        report.delivery_uncertain[0].substatus,
        Some(QueueRunSubstatus::DeliveryUncertain)
    );
    let attempting_task = store.get("r_attempting").await.unwrap().unwrap();
    assert_eq!(attempting_task.failure_count, 0);
    assert_eq!(
        attempting_task.last_delivery_status.as_deref(),
        Some("delivery_failed")
    );
    assert_eq!(
        attempting_task.last_delivery_reason.as_deref(),
        Some(DELIVERY_UNCERTAIN_ON_RESTART)
    );
    assert_eq!(
        attempting_task.last_error.as_deref(),
        Some(DELIVERY_UNCERTAIN_ON_RESTART)
    );
    assert!(attempting_task.last_run_at.is_some());

    // 6. Legacy running + routed missing/running receipts -> failed / interrupted_by_restart.
    let interrupted_ids: std::collections::BTreeSet<&str> = report
        .interrupted_running
        .iter()
        .map(|r| r.id.as_str())
        .collect();
    assert_eq!(interrupted_ids.len(), 3);
    assert!(interrupted_ids.contains(running_ids["r_legacy"].as_str()));
    assert!(interrupted_ids.contains(running_ids["r_missing"].as_str()));
    assert!(interrupted_ids.contains(running_ids["r_still_running_receipt"].as_str()));
    for tid in ["r_legacy", "r_missing", "r_still_running_receipt"] {
        let row = store.get_queued_run(&running_ids[tid]).await.unwrap().unwrap();
        assert_eq!(row.status, QueueRunStatus::Failed);
        assert_eq!(row.substatus, Some(QueueRunSubstatus::InterruptedByRestart));
        assert_eq!(row.error.as_deref(), Some(ERROR_INTERRUPTED_BY_RESTART));
        let task = store.get(tid).await.unwrap().unwrap();
        assert_eq!(task.failure_count, 1);
        assert_eq!(task.last_status.as_deref(), Some("failure"));
        assert_eq!(task.last_error.as_deref(), Some(ERROR_INTERRUPTED_BY_RESTART));
        assert!(task.last_run_at.is_some());
    }

    // Dedupe key for interrupted legacy run stays occupied, preventing auto-replay on restart.
    assert_eq!(
        store
            .enqueue_run(EnqueueRequest::scheduled("r_legacy", slot, None, None), boot_now + 5, 1800, 200)
            .await
            .unwrap(),
        EnqueueOutcome::Duplicate
    );

    // 7. Current boot's own running row is untouched.
    assert_eq!(
        store.get_queued_run(&running_ids["r_own_boot"]).await.unwrap().unwrap().status,
        QueueRunStatus::Running
    );
}

#[tokio::test]
async fn prune_terminal_runs_keeps_active_and_monotonic_last_run_at_blocks_replay() {
    let home = crate::fs_safe::private_test_home().unwrap();
    let store = CronStore::open(home.path()).unwrap();
    insert_task_async(&store, "weekly", "Weekly Legacy", true).await;
    insert_task_async(&store, "active_q", "Still Queued", true).await;

    // Weekly Monday 08:00 UTC slot crashed and recovered.
    let crashed_slot = Utc.with_ymd_and_hms(2026, 4, 20, 8, 0, 0).unwrap();
    let crashed_unix = crashed_slot.timestamp();
    let row = match store
        .enqueue_run(EnqueueRequest::scheduled("weekly", crashed_unix, None, None), crashed_unix + 1, 1800, 200)
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(r) => r,
        other => panic!("{other:?}"),
    };
    {
        let guard = store.conn.lock().await;
        guard
            .execute(
                "UPDATE cron_run_queue SET status = 'running', started_at = ?2, worker_instance_id = 'boot-old' WHERE id = ?1",
                params![&row.id, crashed_unix + 2],
            )
            .unwrap();
    }
    let q_active = match store
        .enqueue_run(EnqueueRequest::scheduled("active_q", crashed_unix, None, None), crashed_unix + 10, 86_400 * 30, 200)
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(r) => r,
        other => panic!("{other:?}"),
    };

    let recover_at = crashed_unix + 300;
    store.recover_on_startup(recover_at, "boot-new").await.unwrap();

    // Days later, terminal rows are pruned while active queued rows remain untouched.
    let deleted = store.prune_terminal_runs(recover_at + 10).await.unwrap();
    assert_eq!(deleted, 1);
    assert!(store.get_queued_run(&row.id).await.unwrap().is_none());
    assert!(store.get_queued_run(&q_active.id).await.unwrap().is_some());

    // Even after pruning the queue row, cron_tasks.last_run_at was advanced to the crashed slot,
    // so canonical_due_slot(catch_up_horizon = None) does NOT replay the crashed Monday slot.
    let task = store.get("weekly").await.unwrap().unwrap();
    let last_run = chrono::DateTime::parse_from_rfc3339(task.last_run_at.as_deref().unwrap())
        .unwrap()
        .with_timezone(&Utc);
    let created = Utc.with_ymd_and_hms(2026, 4, 1, 0, 0, 0).unwrap();
    let schedule: cron::Schedule = duduclaw_core::cron_tz::normalise_cron("0 8 * * 1")
        .parse()
        .unwrap();
    let wednesday = Utc.with_ymd_and_hms(2026, 4, 22, 12, 0, 0).unwrap();
    assert_eq!(
        duduclaw_core::canonical_due_slot(&schedule, None, Some(last_run), created, wednesday, None),
        None
    );
}

#[tokio::test]
async fn complete_run_with_retry_recovers_after_transient_sqlite_busy() {
    let home = crate::fs_safe::private_test_home().unwrap();
    let store = CronStore::open(home.path()).unwrap();
    insert_task_async(&store, "t1", "Busy Retry", true).await;

    let enqueued = match store
        .enqueue_run(EnqueueRequest::scheduled("t1", 1000, None, None), 1000, 1800, 200)
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(r) => r,
        other => panic!("{other:?}"),
    };
    let claimed = store.claim_next_run("boot-1", 1010, None).await.unwrap().unwrap();
    assert_eq!(claimed.id, enqueued.id);

    // Zero busy_timeout so the external IMMEDIATE lock triggers SQLITE_BUSY immediately.
    store
        .conn
        .lock()
        .await
        .busy_timeout(StdDuration::from_millis(0))
        .unwrap();

    let db_path = home.path().join("cron_tasks.db");
    let (locked_tx, locked_rx) = mpsc::channel();
    let holder = std::thread::spawn(move || {
        let mut other = Connection::open(db_path).unwrap();
        let tx = other
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        locked_tx.send(()).unwrap();
        std::thread::sleep(StdDuration::from_millis(45));
        drop(tx);
    });
    locked_rx.recv().unwrap();

    let pending = PendingSettlements::new();
    let outcome = store
        .complete_run_with_retry_delays(
            QueueSettlement::Finished {
                run_id: enqueued.id.clone(),
                status: QueueRunStatus::Completed,
                substatus: Some(QueueRunSubstatus::Ok),
                finished_at: 1050,
                error: None,
            },
            &[15, 30, 60, 120, 240],
            Some(&pending),
        )
        .await
        .unwrap();
    holder.join().unwrap();

    assert_eq!(outcome, SettlementOutcome::Settled(true));
    assert!(pending.is_empty());
    let row = store.get_queued_run(&enqueued.id).await.unwrap().unwrap();
    assert_eq!(row.status, QueueRunStatus::Completed);
    assert_eq!(row.substatus, Some(QueueRunSubstatus::Ok));
    assert_eq!(row.finished_at, Some(1050));
}

#[tokio::test]
async fn complete_run_with_retry_buffers_pending_settlements_and_drains_on_recovery() {
    let home = crate::fs_safe::private_test_home().unwrap();
    let store = CronStore::open(home.path()).unwrap();
    insert_task_async(&store, "t1", "Pending Backfill", true).await;

    let enqueued = match store
        .enqueue_run(EnqueueRequest::scheduled("t1", 2000, None, None), 2000, 1800, 200)
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(r) => r,
        other => panic!("{other:?}"),
    };
    store.claim_next_run("boot-1", 2010, None).await.unwrap().unwrap();

    store
        .conn
        .lock()
        .await
        .busy_timeout(StdDuration::from_millis(0))
        .unwrap();

    let db_path = home.path().join("cron_tasks.db");
    let (locked_tx, locked_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let holder = std::thread::spawn(move || {
        let mut other = Connection::open(db_path).unwrap();
        let tx = other
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        locked_tx.send(()).unwrap();
        release_rx.recv().unwrap();
        drop(tx);
    });
    locked_rx.recv().unwrap();

    let pending = PendingSettlements::new();
    let outcome = store
        .complete_run_with_retry_delays(
            QueueSettlement::Finished {
                run_id: enqueued.id.clone(),
                status: QueueRunStatus::Failed,
                substatus: None,
                finished_at: 2050,
                error: Some("agent_timeout".into()),
            },
            &[5, 5, 5, 5, 5],
            Some(&pending),
        )
        .await
        .unwrap();

    assert_eq!(outcome, SettlementOutcome::DeferredToPending);
    assert_eq!(pending.len(), 1);

    // While lock is still held, draining preserves the settlement in pending.
    let busy_flush = pending.drain_into_store(&store).await;
    assert_eq!(busy_flush.flushed, 0);
    assert_eq!(busy_flush.remaining, 1);

    // Release external write lock and verify backfill persists the exact settlement.
    release_tx.send(()).unwrap();
    holder.join().unwrap();

    let recovered_flush = pending.drain_into_store(&store).await;
    assert_eq!(
        recovered_flush,
        SettlementFlushReport {
            flushed: 1,
            remaining: 0,
            dropped: 0,
        }
    );
    assert!(pending.is_empty());

    let row = store.get_queued_run(&enqueued.id).await.unwrap().unwrap();
    assert_eq!(row.status, QueueRunStatus::Failed);
    assert_eq!(row.finished_at, Some(2050));
    assert_eq!(row.error.as_deref(), Some("agent_timeout"));
}
