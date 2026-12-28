//! Unit tests for RM-256 WP2: CronScheduler persistent queue dispatch,
//! InteractiveActivityGate deferral + anti-starvation, queue timeout notices,
//! non-blocking `run_now` bypass, dynamic concurrency resizing, and
//! `gateway_instance::held` lock-acquisition edge recovery.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use chrono::{TimeZone, Utc};
use duduclaw_agent::registry::AgentRegistry;
use tokio::sync::{Notify, RwLock};

use super::queue_dispatch::DispatchStepOutcome;
use super::{AgentInvoker, CronScheduler};
use crate::cron_store::{
    CronStore, CronTaskRow, EnqueueOutcome, EnqueueRequest, QueueRunStatus, QueueRunSubstatus,
};

struct RecordingInvoker {
    calls: Arc<StdMutex<Vec<(String, String)>>>,
    gate: Option<Arc<Notify>>,
    started: Option<Arc<Notify>>,
}

impl RecordingInvoker {
    fn immediate() -> (Arc<Self>, Arc<StdMutex<Vec<(String, String)>>>) {
        let calls = Arc::new(StdMutex::new(Vec::new()));
        (
            Arc::new(Self {
                calls: Arc::clone(&calls),
                gate: None,
                started: None,
            }),
            calls,
        )
    }

    fn blocking() -> (
        Arc<Self>,
        Arc<StdMutex<Vec<(String, String)>>>,
        Arc<Notify>,
        Arc<Notify>,
    ) {
        let calls = Arc::new(StdMutex::new(Vec::new()));
        let gate = Arc::new(Notify::new());
        let started = Arc::new(Notify::new());
        (
            Arc::new(Self {
                calls: Arc::clone(&calls),
                gate: Some(Arc::clone(&gate)),
                started: Some(Arc::clone(&started)),
            }),
            calls,
            started,
            gate,
        )
    }
}

#[async_trait::async_trait]
impl AgentInvoker for RecordingInvoker {
    async fn invoke(
        &self,
        _home_dir: &Path,
        _registry: &Arc<RwLock<AgentRegistry>>,
        agent_id: &str,
        prompt: &str,
    ) -> Result<String, String> {
        self.calls
            .lock()
            .unwrap()
            .push((agent_id.to_string(), prompt.to_string()));
        if let Some(started) = &self.started {
            started.notify_waiters();
        }
        if let Some(gate) = &self.gate {
            gate.notified().await;
        }
        Ok("ok".into())
    }
}

fn write_active_agent(home: &Path, agent: &str) {
    let dir = home.join("agents").join(agent);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("agent.toml"),
        format!("[agent]\nname = {agent:?}\nstatus = \"active\"\n"),
    )
    .unwrap();
}

fn new_test_scheduler(
    home: &Path,
    store: Arc<CronStore>,
    lock_held: Arc<AtomicBool>,
) -> CronScheduler {
    let registry = Arc::new(RwLock::new(AgentRegistry::new(home.join("agents"))));
    let mut scheduler = CronScheduler::new(home.to_path_buf(), store, registry);
    scheduler.test_lock_held = Some(lock_held);
    scheduler
}

#[tokio::test(start_paused = true)]
async fn interactive_deferral_does_not_wake_its_own_slot_listener() {
    let home = crate::fs_safe::private_test_home().unwrap();
    let store = Arc::new(CronStore::open(home.path()).unwrap());
    let scheduler = new_test_scheduler(
        home.path(),
        Arc::clone(&store),
        Arc::new(AtomicBool::new(true)),
    );
    let (invoker, calls) = RecordingInvoker::immediate();
    let now = 1_750_000_000;
    assert!(scheduler.ensure_lock_held_and_recover(now).await);
    drop(scheduler.interactive_gate.enter());

    for has_pending_run in [false, true] {
        if has_pending_run {
            let task = CronTaskRow::new(
                "pending".into(), "Pending".into(), "worker".into(), "0 8 * * *".into(),
                "run report".into(),
            );
            store.insert(&task).await.unwrap();
            assert!(matches!(
                store.enqueue_run(EnqueueRequest::scheduled("pending", now, None, None), now, 1800, 200)
                    .await.unwrap(),
                EnqueueOutcome::Enqueued(_)
            ));
        }
        // Use the same pre-armed slot listener as the dispatcher loop.
        let slot = scheduler.concurrency_gate.notified();
        tokio::pin!(slot);
        slot.as_mut().enable();
        let DispatchStepOutcome::DeferredInteractive { cooldown_remaining_ms: Some(wait_ms) } =
            scheduler.dispatch_step_with_invoker(now, invoker.clone()).await
        else {
            panic!("expected interactive cooldown");
        };
        assert!(wait_ms > 0);
        tokio::select! {
            biased;
            _ = slot => panic!("the deferred dispatcher woke its own slot listener"),
            _ = tokio::time::sleep(std::time::Duration::from_millis(wait_ms)) => {}
        }
        assert_eq!(scheduler.concurrency_gate.in_flight(), 0);
    }
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn owner_ask_resume_waits_for_answer_and_releases_unclaimed_dedupe_key() {
    use crate::owner_ask::{background, route::Kind, schedule, state::Answer, test_support::Fixture};

    let fixture = Fixture::new(Kind::Schedule).await;
    let home = fixture.home.path();
    let store = Arc::new(CronStore::open(home).unwrap());
    let row = store.get(&fixture.ask.ref_id).await.unwrap().unwrap();
    let attempt = crate::execution_source::scope(
        "worker",
        fixture.ask.execution_source.clone(),
        async {
            let attempt = schedule::start(home, &row, "Continue the report").unwrap().unwrap();
            schedule::bind(home, &fixture.ask).unwrap();
            schedule::finish(home, &attempt, "Report drafted").unwrap().unwrap();
            attempt
        },
    )
    .await;
    let scheduler = new_test_scheduler(home, Arc::clone(&store), Arc::new(AtomicBool::new(true)));
    scheduler.registry.write().await.scan().await.unwrap();
    let (invoker, calls) = RecordingInvoker::immediate();
    let now = Utc::now();
    for _ in 0..2 {
        assert_eq!(scheduler.enqueue_due_tasks_at(now).await.resumes_enqueued, 0);
        assert!(matches!(
            scheduler.dispatch_step_with_invoker(now.timestamp(), invoker.clone()).await,
            DispatchStepOutcome::QueueEmpty
        ));
    }
    assert!(store.list_runs_for_task(&row.id, 10).await.unwrap().is_empty());

    // A row written by a pre-fix producer must not consume the resume key.
    let premature = store.enqueue_run(
        EnqueueRequest::owner_ask_resume(&row.id, &attempt.id, Some(fixture.user.clone())),
        now.timestamp(), 1800, 200,
    ).await.unwrap();
    let EnqueueOutcome::Enqueued(premature) = premature else {
        panic!("expected a premature resume row");
    };
    let DispatchStepOutcome::Dispatched { join_handle, .. } =
        scheduler.dispatch_step_with_invoker(now.timestamp(), invoker.clone()).await
    else {
        panic!("expected stale queue row to be processed");
    };
    join_handle.await.unwrap();
    assert!(store.get_queued_run(&premature.id).await.unwrap().is_none());
    assert!(calls.lock().unwrap().is_empty());

    background::answer(home, &fixture.ask.id, &fixture.user, "dashboard", Answer::Option(0), None)
        .await.unwrap();
    assert_eq!(scheduler.enqueue_due_tasks_at(now).await.resumes_enqueued, 1);
    assert_eq!(scheduler.enqueue_due_tasks_at(now).await.resumes_enqueued, 0);
    let DispatchStepOutcome::Dispatched { run_id, join_handle, .. } =
        scheduler.dispatch_step_with_invoker(now.timestamp(), invoker).await
    else {
        panic!("expected answered resume to dispatch");
    };
    join_handle.await.unwrap();
    let settled = store.get_queued_run(&run_id).await.unwrap().unwrap();
    assert_eq!(settled.status, QueueRunStatus::Completed);
    assert!(schedule::active_runs(home).unwrap().is_empty());
    assert_eq!(scheduler.enqueue_due_tasks_at(now).await.resumes_enqueued, 0);
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].1.contains("Report drafted"));
    assert!(calls[0].1.contains("picked=\"0\""));
}

#[tokio::test]
async fn interactive_deferral_stamps_first_deferred_once_and_releases_on_max_defer() {
    let home = crate::fs_safe::private_test_home().unwrap();
    write_active_agent(home.path(), "worker");
    std::fs::write(
        home.path().join("config.toml"),
        "[cron]\nmax_concurrent = 2\nmax_defer_secs = 60\ninteractive_priority = true\ninteractive_cron_concurrency = 0\ninteractive_cooldown_secs = 5\n",
    )
    .unwrap();

    let store = Arc::new(CronStore::open(home.path()).unwrap());
    let task = CronTaskRow::new(
        "t-defer".into(),
        "Defer Test".into(),
        "worker".into(),
        "0 8 * * *".into(),
        "run report".into(),
    );
    store.insert(&task).await.unwrap();

    let lock_held = Arc::new(AtomicBool::new(true));
    let scheduler = new_test_scheduler(home.path(), Arc::clone(&store), lock_held);
    let (invoker, calls) = RecordingInvoker::immediate();

    let enqueued = match store
        .enqueue_run(
            EnqueueRequest::scheduled("t-defer", 1_750_000_000, None, None),
            1_750_000_000,
            1800,
            200,
        )
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(r) => r,
        other => panic!("unexpected {other:?}"),
    };

    // Hold an active interactive human turn.
    let _human_guard = scheduler.interactive_gate.enter();

    // T+10s: deferred, first_deferred_at written once.
    let step1 = scheduler
        .dispatch_step_with_invoker(1_750_000_010, invoker.clone())
        .await;
    assert!(matches!(step1, DispatchStepOutcome::DeferredInteractive { .. }));
    assert_eq!(
        store.get_queued_run(&enqueued.id).await.unwrap().unwrap().first_deferred_at,
        Some(1_750_000_010)
    );
    assert!(calls.lock().unwrap().is_empty());

    // T+50s (40s deferred < 60s): still deferred, first_deferred_at NEVER overwritten.
    let step2 = scheduler
        .dispatch_step_with_invoker(1_750_000_050, invoker.clone())
        .await;
    assert!(matches!(step2, DispatchStepOutcome::DeferredInteractive { .. }));
    assert_eq!(
        store.get_queued_run(&enqueued.id).await.unwrap().unwrap().first_deferred_at,
        Some(1_750_000_010)
    );
    assert!(calls.lock().unwrap().is_empty());

    // T+70s (60s deferred >= max_defer_secs=60): anti-starvation releases the run
    // even while `_human_guard` is still active.
    let step3 = scheduler
        .dispatch_step_with_invoker(1_750_000_070, invoker.clone())
        .await;
    let join = match step3 {
        DispatchStepOutcome::Dispatched { run_id, join_handle, .. } => {
            assert_eq!(run_id, enqueued.id);
            join_handle
        }
        _ => panic!("expected Dispatched via anti-starvation override"),
    };
    join.await.unwrap();

    assert_eq!(calls.lock().unwrap().len(), 1);
    let settled = store.get_queued_run(&enqueued.id).await.unwrap().unwrap();
    assert_eq!(settled.status, QueueRunStatus::Completed);
    assert_eq!(settled.substatus, Some(QueueRunSubstatus::Ok));
    // Execution started_at is strictly separated from enqueued_at.
    assert_eq!(settled.enqueued_at, 1_750_000_000);
    assert_eq!(settled.started_at, Some(1_750_000_070));
}

#[tokio::test]
async fn interactive_cron_concurrency_allows_bounded_background_runs_during_human_turn() {
    let home = crate::fs_safe::private_test_home().unwrap();
    write_active_agent(home.path(), "worker");
    std::fs::write(
        home.path().join("config.toml"),
        "[cron]\nmax_concurrent = 4\ninteractive_priority = true\ninteractive_cron_concurrency = 1\nmax_defer_secs = 300\n",
    )
    .unwrap();

    let store = Arc::new(CronStore::open(home.path()).unwrap());
    for id in ["t1", "t2"] {
        store
            .insert(&CronTaskRow::new(
                id.into(),
                id.into(),
                "worker".into(),
                "0 8 * * *".into(),
                "work".into(),
            ))
            .await
            .unwrap();
        store
            .enqueue_run(EnqueueRequest::scheduled(id, 1_750_000_000, None, None), 1_750_000_000, 1800, 200)
            .await
            .unwrap();
    }

    let lock_held = Arc::new(AtomicBool::new(true));
    let scheduler = new_test_scheduler(home.path(), Arc::clone(&store), lock_held);
    let (invoker, _calls, started, release) = RecordingInvoker::blocking();

    let _human_guard = scheduler.interactive_gate.enter();

    // 1st run is admitted under interactive_cron_concurrency = 1.
    let join1 = match scheduler
        .dispatch_step_with_invoker(1_750_000_010, invoker.clone())
        .await
    {
        DispatchStepOutcome::Dispatched { join_handle, .. } => join_handle,
        _ => panic!("expected first run dispatched under interactive_cron_concurrency=1"),
    };
    started.notified().await;

    // 2nd run is deferred because in_flight (1) == interactive_cron_concurrency (1).
    let step2 = scheduler
        .dispatch_step_with_invoker(1_750_000_015, invoker.clone())
        .await;
    assert!(matches!(step2, DispatchStepOutcome::DeferredInteractive { .. }));

    release.notify_waiters();
    join1.await.unwrap();
}

#[tokio::test]
async fn queue_timeout_marks_queue_timed_out_and_notifies_owner() {
    let home = crate::fs_safe::private_test_home().unwrap();
    write_active_agent(home.path(), "worker");
    std::fs::write(
        home.path().join("config.toml"),
        "[cron]\nmax_queue_wait_secs = 60\n",
    )
    .unwrap();

    let store = Arc::new(CronStore::open(home.path()).unwrap());
    let mut task = CronTaskRow::new(
        "t-timeout".into(),
        "Timeout Task".into(),
        "worker".into(),
        "0 8 * * *".into(),
        "work".into(),
    );
    task.created_by_user_id = Some("owner-42".into());
    store.insert(&task).await.unwrap();

    let enqueued = match store
        .enqueue_run(
            EnqueueRequest::scheduled("t-timeout", 1_750_000_000, Some("owner-42".into()), None),
            1_750_000_000,
            60,
            200,
        )
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(r) => r,
        other => panic!("unexpected {other:?}"),
    };

    let lock_held = Arc::new(AtomicBool::new(true));
    let scheduler = new_test_scheduler(home.path(), Arc::clone(&store), lock_held);
    let (invoker, calls) = RecordingInvoker::immediate();

    let outcome = scheduler
        .dispatch_step_with_invoker(1_750_000_065, invoker)
        .await;
    assert!(matches!(outcome, DispatchStepOutcome::QueueEmpty));
    assert!(calls.lock().unwrap().is_empty());

    let row = store.get_queued_run(&enqueued.id).await.unwrap().unwrap();
    assert_eq!(row.status, QueueRunStatus::QueueTimedOut);
    assert!(row.notified_timeout);

    let notices = crate::notify_push::person_notice_test::take(home.path());
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].0, "owner-42");
    assert!(notices[0].1.contains("t-timeout"));
}

#[tokio::test]
async fn run_now_bypasses_queue_and_interactive_deferral_and_rejects_when_busy() {
    let home = crate::fs_safe::private_test_home().unwrap();
    write_active_agent(home.path(), "worker");
    std::fs::write(
        home.path().join("config.toml"),
        "[cron]\nmax_concurrent = 1\ninteractive_priority = true\ninteractive_cron_concurrency = 0\n",
    )
    .unwrap();

    let store = Arc::new(CronStore::open(home.path()).unwrap());
    let task = CronTaskRow::new(
        "t-manual".into(),
        "Manual Task".into(),
        "worker".into(),
        "0 8 * * *".into(),
        "manual check".into(),
    );
    store.insert(&task).await.unwrap();

    let lock_held = Arc::new(AtomicBool::new(true));
    let mut scheduler = new_test_scheduler(home.path(), Arc::clone(&store), lock_held);
    let (invoker, calls, started, release) = RecordingInvoker::blocking();
    scheduler.test_manual_invoker = Some(invoker);

    // Even with an active interactive human turn, run_now executes immediately
    // without enqueueing into cron_run_queue.
    let _human_guard = scheduler.interactive_gate.enter();
    let name = scheduler.run_now("t-manual").await.unwrap();
    assert_eq!(name, "Manual Task");
    started.notified().await;

    assert_eq!(calls.lock().unwrap().len(), 1);
    assert!(store.list_runs_for_task("t-manual", 10).await.unwrap().is_empty());

    // While the single concurrency slot is held, a second run_now fails fast
    // with busy instead of entering cron_run_queue.
    let busy_err = scheduler.run_now("t-manual").await.unwrap_err();
    assert!(busy_err.contains("Automation busy"), "unexpected: {busy_err}");
    assert!(store.list_runs_for_task("t-manual", 10).await.unwrap().is_empty());

    release.notify_waiters();
}

#[tokio::test]
async fn gateway_lock_gate_stays_silent_when_unheld_and_recovers_on_acquisition_edge() {
    let home = crate::fs_safe::private_test_home().unwrap();
    write_active_agent(home.path(), "worker");
    let store = Arc::new(CronStore::open(home.path()).unwrap());

    let mut t_due = CronTaskRow::new(
        "t-due".into(),
        "Due Task".into(),
        "worker".into(),
        "0 8 * * *".into(),
        "morning brief".into(),
    );
    t_due.created_at = "2026-04-01T00:00:00Z".into();
    store.insert(&t_due).await.unwrap();

    let t_orphan = CronTaskRow::new(
        "t-orphan".into(),
        "Orphan Task".into(),
        "worker".into(),
        "0 9 * * *".into(),
        "orphan".into(),
    );
    store.insert(&t_orphan).await.unwrap();

    // Seed an orphaned running row from a previous boot + a valid queued row.
    let slot_ts = Utc.with_ymd_and_hms(2026, 4, 22, 8, 0, 0).unwrap().timestamp();
    let orphan_row = match store
        .enqueue_run(EnqueueRequest::scheduled("t-orphan", slot_ts, None, None), slot_ts, 1800, 200)
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(r) => r,
        other => panic!("{other:?}"),
    };
    store
        .claim_next_run("boot-crashed", slot_ts + 1, None)
        .await
        .unwrap()
        .unwrap();

    let queued_row = match store
        .enqueue_run(EnqueueRequest::scheduled("t-due", slot_ts, None, None), slot_ts + 5, 1800, 200)
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(r) => r,
        other => panic!("{other:?}"),
    };

    let lock_held = Arc::new(AtomicBool::new(false));
    let scheduler = new_test_scheduler(home.path(), Arc::clone(&store), Arc::clone(&lock_held));
    scheduler.reload().await;
    let (invoker, calls) = RecordingInvoker::immediate();

    // While lock is NOT held: producer and dispatcher do nothing and do not touch DB.
    let now_dt = Utc.with_ymd_and_hms(2026, 4, 22, 8, 5, 0).unwrap();
    let prod_unheld = scheduler.enqueue_due_tasks_at(now_dt).await;
    assert_eq!(prod_unheld.enqueued, 0);
    assert!(matches!(
        scheduler
            .dispatch_step_with_invoker(now_dt.timestamp(), invoker.clone())
            .await,
        DispatchStepOutcome::NotLockHolder
    ));
    assert_eq!(
        store.get_queued_run(&orphan_row.id).await.unwrap().unwrap().status,
        QueueRunStatus::Running
    );

    // Acquire gateway lock (`false -> true` edge): recovery settles orphan to
    // interrupted_by_restart (without replaying) and dispatches the valid queued row.
    lock_held.store(true, Ordering::Release);
    let join = match scheduler
        .dispatch_step_with_invoker(now_dt.timestamp(), invoker)
        .await
    {
        DispatchStepOutcome::Dispatched { run_id, join_handle, .. } => {
            assert_eq!(run_id, queued_row.id);
            join_handle
        }
        _ => panic!("expected Dispatched after lock acquisition recovery"),
    };
    join.await.unwrap();

    let orphan_after = store.get_queued_run(&orphan_row.id).await.unwrap().unwrap();
    assert_eq!(orphan_after.status, QueueRunStatus::Failed);
    assert_eq!(
        orphan_after.substatus,
        Some(QueueRunSubstatus::InterruptedByRestart)
    );
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert_eq!(
        store.get_queued_run(&queued_row.id).await.unwrap().unwrap().status,
        QueueRunStatus::Completed
    );
}

#[tokio::test]
async fn cron_config_drives_dynamic_concurrency_gate_limit() {
    let home = crate::fs_safe::private_test_home().unwrap();
    std::fs::write(home.path().join("config.toml"), "[cron]\nmax_concurrent = 2\n").unwrap();
    let store = Arc::new(CronStore::open(home.path()).unwrap());
    let lock_held = Arc::new(AtomicBool::new(true));
    let scheduler = new_test_scheduler(home.path(), store, lock_held);
    assert_eq!(scheduler.concurrency_gate.limit(), 2);

    std::fs::write(home.path().join("config.toml"), "[cron]\nmax_concurrent = 6\n").unwrap();
    let (invoker, _) = RecordingInvoker::immediate();
    let _ = scheduler
        .dispatch_step_with_invoker(1_750_000_000, invoker)
        .await;
    assert_eq!(scheduler.concurrency_gate.limit(), 6);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn concurrent_lock_acquisition_serializes_startup_recovery_once() {
    let home = crate::fs_safe::private_test_home().unwrap();
    write_active_agent(home.path(), "worker");
    let store = Arc::new(CronStore::open(home.path()).unwrap());

    let t_orphan = CronTaskRow::new(
        "t-orphan-race".into(),
        "Orphan Race Task".into(),
        "worker".into(),
        "0 9 * * *".into(),
        "orphan race".into(),
    );
    store.insert(&t_orphan).await.unwrap();

    let slot_ts = Utc.with_ymd_and_hms(2026, 4, 22, 9, 0, 0).unwrap().timestamp();
    let orphan_row = match store
        .enqueue_run(
            EnqueueRequest::scheduled("t-orphan-race", slot_ts, None, None),
            slot_ts,
            1800,
            200,
        )
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(r) => r,
        other => panic!("{other:?}"),
    };
    store
        .claim_next_run("boot-crashed-1", slot_ts + 1, None)
        .await
        .unwrap()
        .unwrap();

    let lock_held = Arc::new(AtomicBool::new(false));
    let scheduler = Arc::new(new_test_scheduler(
        home.path(),
        Arc::clone(&store),
        Arc::clone(&lock_held),
    ));

    // Hold a SQLite write transaction on cron_tasks.db via an explicit channel
    // handshake so Task A stays inside `recover_on_startup` while Task B arrives.
    let db_path = home.path().join("cron_tasks.db");
    let (locked_tx, locked_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let blocker = std::thread::spawn(move || {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
        let _ = locked_tx.send(());
        let _ = release_rx.recv_timeout(std::time::Duration::from_secs(5));
        conn.execute_batch("COMMIT;").unwrap();
    });
    locked_rx.await.unwrap();

    lock_held.store(true, Ordering::Release);
    let now_ts = slot_ts + 10;

    let sched_a = Arc::clone(&scheduler);
    let mut task_a = tokio::spawn(async move { sched_a.ensure_lock_held_and_recover(now_ts).await });

    // Confirm Task A has entered `recover_on_startup` and is blocked on SQLite.
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(40), &mut task_a)
            .await
            .is_err(),
        "first caller should block while SQLite write lock is held"
    );

    let sched_b = Arc::clone(&scheduler);
    let mut task_b = tokio::spawn(async move { sched_b.ensure_lock_held_and_recover(now_ts).await });

    // While recovery is still blocked on SQLite, Task B MUST wait on `recovery_state`.
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), &mut task_b)
            .await
            .is_err(),
        "second caller bypassed in-flight startup recovery"
    );

    // Release SQLite write lock so Task A finishes recovery and unblocks Task B.
    let _ = release_tx.send(());
    assert!(task_b.await.unwrap());
    assert!(task_a.await.unwrap());
    blocker.join().unwrap();

    // Orphan settlement must be visible immediately and executed exactly once.
    let orphan_after = store.get_queued_run(&orphan_row.id).await.unwrap().unwrap();
    assert_eq!(orphan_after.status, QueueRunStatus::Failed);
    assert_eq!(
        orphan_after.substatus,
        Some(QueueRunSubstatus::InterruptedByRestart)
    );
    let task_after = store.get("t-orphan-race").await.unwrap().unwrap();
    assert_eq!(task_after.failure_count, 1);

    // Losing the gateway lock resets `recovery_state` so a subsequent lock
    // acquisition runs recovery again.
    lock_held.store(false, Ordering::Release);
    assert!(!scheduler.ensure_lock_held_and_recover(now_ts + 1).await);

    let orphan_row_2 = match store
        .enqueue_run(
            EnqueueRequest::scheduled("t-orphan-race", slot_ts + 3600, None, None),
            slot_ts + 3600,
            1800,
            200,
        )
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(r) => r,
        other => panic!("{other:?}"),
    };
    store
        .claim_next_run("boot-crashed-2", slot_ts + 3601, None)
        .await
        .unwrap()
        .unwrap();

    lock_held.store(true, Ordering::Release);
    assert!(scheduler.ensure_lock_held_and_recover(slot_ts + 3610).await);
    let orphan_after_2 = store.get_queued_run(&orphan_row_2.id).await.unwrap().unwrap();
    assert_eq!(orphan_after_2.status, QueueRunStatus::Failed);
    assert_eq!(
        orphan_after_2.substatus,
        Some(QueueRunSubstatus::InterruptedByRestart)
    );
    let task_after_2 = store.get("t-orphan-race").await.unwrap().unwrap();
    assert_eq!(task_after_2.failure_count, 2);
}
