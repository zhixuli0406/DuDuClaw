//! P2-A ET1.4: stop vs. dispatch at the three fixed points. The dispatcher
//! runs for real (`poll_and_dispatch_sqlite`); the agent turn itself is the
//! test probe's dry run, so "spawned" is counted without spawning anything.

use super::*;
use crate::message_queue::{MessageQueue, MessageStatus, QueueMessage};
use crate::model_call_probe;
use crate::responsibility::test_hooks;
use crate::task_store::{TaskRow, TaskStore};

struct Rig {
    dir: crate::fs_safe::GatewayTestHome,
    store: Arc<TaskStore>,
    queue: Arc<MessageQueue>,
    registry: Arc<RwLock<AgentRegistry>>,
}

impl Rig {
    async fn new() -> Self {
        let dir = crate::fs_safe::gateway_test_home();
        // These fixtures carry user:owner across real admission gates. Give
        // that identity a live account rather than relying on record mode to
        // accept an unresolvable principal.
        let db = duduclaw_auth::UserDb::new(&dir.path().join("users.db")).unwrap();
        let owner = db.create_user("owner@test.invalid", "owner", "isolated-test-password",
            duduclaw_auth::UserRole::Admin).unwrap();
        rusqlite::Connection::open(dir.path().join("users.db")).unwrap()
            .execute("UPDATE users SET id = 'owner' WHERE id = ?1", [&owner.id]).unwrap();
        let agent_dir = dir.path().join("agents/alice");
        write_alias_agent(&agent_dir, "alice", "specialist");

        std::fs::write(
            dir.path().join("config.toml"),
            "[dispatch]\nenabled = true\n\n[goal_loop]\nsteering_enabled = true\n",
        )
        .unwrap();
        let store = Arc::new(TaskStore::open(dir.path()).unwrap());
        let queue = Arc::new(MessageQueue::open(dir.path()).unwrap());
        let registry = Arc::new(RwLock::new(AgentRegistry::new(dir.path().join("agents"))));
        registry.write().await.scan().await.unwrap();
        assert!(registry.read().await.get("alice").is_some(), "fixture alice must be registered");
        Self {
            dir,
            store,
            queue,
            registry,
        }
    }

    async fn steered_task(&self, id: &str) -> TaskRow {
        let mut t = TaskRow::new(
            id.into(),
            id.into(),
            "work".into(),
            "medium".into(),
            "alice".into(),
            "s".into(),
        );
        t.status = "todo".into();
        t.goal_mode = true;
        self.store.insert_task(&t).await.unwrap();
        crate::responsibility::steering::submit(
            &self.store,
            self.dir.path(),
            id,
            "先做 A",
            "op",
            "c-1",
            Utc::now(),
        )
        .await
        .unwrap();
        self.store.get_task(id).await.unwrap().unwrap()
    }

    fn driver(&self) -> Arc<crate::goal_loop::GoalLoopDriver> {
        Arc::new(
            crate::goal_loop::GoalLoopDriver::new(
                Arc::clone(&self.store),
                Arc::clone(&self.queue),
                crate::goal_loop::GoalLoopConfig::default(),
            )
            .with_home_dir(self.dir.path().to_path_buf()),
        )
    }

    async fn stop(&self, id: &str) -> crate::responsibility::stop::StopStatus {
        let rev = self
            .store
            .get_task(id)
            .await
            .unwrap()
            .unwrap()
            .authority_revision;
        let broker = crate::approval::ApprovalBroker::open(self.dir.path()).unwrap();
        crate::responsibility::stop::stop_task(
            &self.store,
            &self.queue,
            Some(&broker),
            None,
            self.dir.path(),
            id,
            rev,
            "op",
            false,
            Utc::now(),
        )
        .await
        .unwrap()
    }

    async fn poll(&self) {
        poll_and_dispatch_sqlite(&self.queue, self.dir.path(), &self.registry, None, None)
            .await
            .unwrap();
    }
}

/// Stop at point (a) (intent committed) or (b) (just before the enqueue):
/// the dispatcher never spawns the round.
async fn stop_before_enqueue(point: &str) {
    let rig = Rig::new().await;
    let t = rig.steered_task("fa").await;
    let gate = test_hooks::install(point, &t.id);
    let driver = rig.driver();
    let d = Arc::clone(&driver);
    let tick = tokio::spawn(async move { d.tick_once().await });
    tokio::time::timeout(std::time::Duration::from_secs(5), gate.arrived.wait())
        .await.expect(&format!("{point}: arrived hook timed out"));
    rig.stop(&t.id).await;
    tokio::time::timeout(std::time::Duration::from_secs(5), gate.release.wait())
        .await.expect(&format!("{point}: release hook timed out"));
    tick.await.unwrap().unwrap();
    model_call_probe::set_dry_run(true);
    let before = model_call_probe::calls();
    rig.poll().await;
    model_call_probe::set_dry_run(false);
    assert_eq!(
        model_call_probe::calls(),
        before,
        "{point}: nothing spawned"
    );
    for m in rig.queue.goal_messages_for_task(&t.id).await.unwrap() {
        assert_eq!(m.status, MessageStatus::Failed, "{point}: {m:?}");
    }
    assert_eq!(
        rig.store.get_task(&t.id).await.unwrap().unwrap().status,
        "cancelled"
    );
}

#[tokio::test]
async fn stop_after_intent_commit_spawns_nothing() {
    stop_before_enqueue("intent_committed").await;
}

#[tokio::test]
async fn stop_before_enqueue_spawns_nothing() {
    stop_before_enqueue("before_enqueue").await;
}

/// The queue row is still `pending` when the stop lands (no reconcile ran):
/// the fence alone refuses it.
#[tokio::test]
async fn fence_alone_refuses_a_stopped_round() {
    let rig = Rig::new().await;
    let t = rig.steered_task("fb").await;
    rig.driver().tick_once().await.unwrap();
    let id = format!("goal:{}:1", t.id);
    assert_eq!(
        rig.queue.get_by_id(&id).await.unwrap().unwrap().status,
        MessageStatus::Pending
    );
    rig.store
        .stop_task_tree(&t.id, t.authority_revision, "op", false, Utc::now())
        .await
        .unwrap();
    model_call_probe::set_dry_run(true);
    let before = model_call_probe::calls();
    rig.poll().await;
    model_call_probe::set_dry_run(false);
    assert_eq!(model_call_probe::calls(), before);
    let m = rig.queue.get_by_id(&id).await.unwrap().unwrap();
    assert_eq!(m.status, MessageStatus::Failed);
    assert!(
        m.error
            .unwrap()
            .starts_with(crate::responsibility::FENCE_ERROR_PREFIX)
    );
}

/// Stop at point (c) (fence passed, turn about to run): one turn runs —
/// the stop says `cancel_pending` meanwhile, `stopped` after the turn ends,
/// and the late `tasks_complete` cannot revive the task.
#[tokio::test]
async fn stop_after_fence_waits_for_the_running_turn() {
    let rig = Rig::new().await;
    let t = rig.steered_task("fc").await;
    rig.driver().tick_once().await.unwrap();
    let id = format!("goal:{}:1", t.id);
    let gate = test_hooks::install("after_fence", &id);
    model_call_probe::set_dry_run(true);
    let before = model_call_probe::calls();
    let rig = Arc::new(rig);
    let r2 = Arc::clone(&rig);
    let poll = tokio::spawn(async move { r2.poll().await });
    tokio::time::timeout(std::time::Duration::from_secs(5), gate.arrived.wait())
        .await.expect("after_fence: arrived hook timed out");
    let st = rig.stop(&t.id).await;
    assert_eq!(st.state, "cancel_pending");
    assert_eq!(st.detail.running_turns, 1);
    tokio::time::timeout(std::time::Duration::from_secs(5), gate.release.wait())
        .await.expect("after_fence: release hook timed out");
    poll.await.unwrap();
    model_call_probe::set_dry_run(false);
    assert_eq!(
        model_call_probe::calls(),
        before + 1,
        "exactly one turn ran"
    );
    let broker = crate::approval::ApprovalBroker::open(rig.dir.path()).unwrap();
    let fin = crate::responsibility::stop::stop_status(
        &rig.store,
        &rig.queue,
        Some(&broker),
        None,
        &t.id,
        Utc::now(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(fin.state, "stopped");
    let _ = rig.store.complete_task(&t.id, "late", "alice").await;
    assert_eq!(
        rig.store.get_task(&t.id).await.unwrap().unwrap().status,
        "cancelled"
    );
}

/// Non-`goal:` messages never touch the fence (unchanged dispatcher path).
#[tokio::test]
async fn ordinary_messages_skip_the_fence() {
    let rig = Rig::new().await;
    let mut t = TaskRow::new(
        "plain".into(),
        "p".into(),
        "w".into(),
        "medium".into(),
        "alice".into(),
        "s".into(),
    );
    t.status = "todo".into();
    t.goal_mode = true;
    rig.store.insert_task(&t).await.unwrap();
    rig.driver().tick_once().await.unwrap();
    let msgs = rig.queue.goal_messages_for_task("plain").await.unwrap();
    assert_eq!(msgs.len(), 1);
    assert!(!msgs[0].id.starts_with("goal:"));
    model_call_probe::set_dry_run(true);
    let before = model_call_probe::calls();
    rig.poll().await;
    model_call_probe::set_dry_run(false);
    assert_eq!(model_call_probe::calls(), before + 1);
    assert_eq!(
        rig.queue
            .get_by_id(&msgs[0].id)
            .await
            .unwrap()
            .unwrap()
            .status,
        MessageStatus::Done
    );
}

/// Ruling 1: the message is already in the queue while its intent is still
/// `intended` (crash after enqueue, before the mark). The fence accepts
/// `intended`, so the dispatcher runs the round — exactly once, and a later
/// driver tick neither resends nor duplicates it.
#[tokio::test]
async fn queued_message_with_intent_still_intended_runs_exactly_once() {
    let rig = Rig::new().await;
    let t = rig.steered_task("fd").await;
    let crate::task_store::IntentBegin::Ready { intent, .. } = rig
        .store
        .begin_dispatch_intent(&t.id, 1, Utc::now())
        .await
        .unwrap()
    else {
        panic!("intent refused");
    };
    assert_eq!(intent.state, "intended");
    let msg = QueueMessage {
        autopilot_department: None,
        autopilot_rule_id: None,
        id: intent.intent_id.clone(),
        sender: "goal-loop-driver".into(),
        target: "alice".into(),
        payload: format!("[goal-loop task_id={} iter=1] work", t.id),
        status: MessageStatus::Pending,
        retry_count: 0,
        delegation_depth: 0,
        origin_agent: Some("goal-loop-driver".into()),
        sender_agent: Some("goal-loop-driver".into()),
        error: None,
        response: None,
        created_at: Utc::now().to_rfc3339(),
        acked_at: None,
        completed_at: None,
        reply_channel: None,
        turn_id: None,
        session_id: None,
        upstream_unknown: false,
        lane: None,
        on_behalf_of: None,
    };
    rig.queue.enqueue(&msg).await.unwrap();
    model_call_probe::set_dry_run(true);
    let before = model_call_probe::calls();
    rig.poll().await;
    rig.poll().await;
    model_call_probe::set_dry_run(false);
    assert_eq!(
        model_call_probe::calls(),
        before + 1,
        "dispatched exactly once"
    );
    assert_eq!(
        rig.queue
            .get_by_id(&intent.intent_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        MessageStatus::Done
    );
    rig.driver().reconcile_durable_dispatch().await.unwrap();
    rig.driver().tick_once().await.unwrap();
    let msgs = rig.queue.goal_messages_for_task(&t.id).await.unwrap();
    assert_eq!(
        msgs.iter().filter(|m| m.id == intent.intent_id).count(),
        1,
        "{msgs:?}"
    );
}

fn plain_goal_message(id: &str, task_id: &str) -> QueueMessage {
    QueueMessage {
        autopilot_department: None,
        autopilot_rule_id: None,
        id: id.into(),
        sender: "goal-loop-driver".into(),
        target: "alice".into(),
        payload: format!("[goal-loop task_id={task_id} iter=1] work"),
        status: MessageStatus::Pending,
        retry_count: 0,
        delegation_depth: 0,
        origin_agent: Some("goal-loop-driver".into()),
        sender_agent: Some("goal-loop-driver".into()),
        error: None,
        response: None,
        created_at: Utc::now().to_rfc3339(),
        acked_at: None,
        completed_at: None,
        reply_channel: None,
        turn_id: None,
        session_id: None,
        upstream_unknown: false,
        lane: None,
        on_behalf_of: None,
    }
}

/// E-H2: a plain goal round (random id, no intent row) of a task stopped
/// after the driver read it is fenced too; an unstopped one still runs.
#[tokio::test]
async fn a_plain_goal_round_of_a_stopped_task_is_fenced() {
    let rig = Rig::new().await;
    let mut t = TaskRow::new(
        "pg".into(),
        "p".into(),
        "w".into(),
        "medium".into(),
        "alice".into(),
        "s".into(),
    );
    t.goal_mode = true;
    rig.store.insert_task(&t).await.unwrap();
    let t = rig.store.get_task("pg").await.unwrap().unwrap();
    rig.queue
        .enqueue(&plain_goal_message("m-plain", &t.id))
        .await
        .unwrap();
    rig.store
        .stop_task_tree(&t.id, t.authority_revision, "op", false, Utc::now())
        .await
        .unwrap();
    model_call_probe::set_dry_run(true);
    let before = model_call_probe::calls();
    rig.poll().await;
    model_call_probe::set_dry_run(false);
    assert_eq!(model_call_probe::calls(), before, "nothing spawned");
    let m = rig.queue.get_by_id("m-plain").await.unwrap().unwrap();
    assert_eq!(m.status, MessageStatus::Failed);
    assert!(
        m.error
            .unwrap()
            .starts_with(crate::responsibility::FENCE_ERROR_PREFIX)
    );
}

fn set_claim(rig: &Rig, id: &str, lease: chrono::DateTime<Utc>, claimed_at: chrono::DateTime<Utc>) {
    let conn = rusqlite::Connection::open(rig.dir.path().join("tasks.db")).unwrap();
    conn.execute(
        "UPDATE tasks SET status='in_progress', claimed_by='alice', claimed_at=?2,
                lease_expires_at=?3, lease_renewed_at=NULL WHERE id=?1",
        rusqlite::params![id, claimed_at.to_rfc3339(), lease.to_rfc3339()],
    )
    .unwrap();
}

async fn plain_goal_task(rig: &Rig, id: &str) -> TaskRow {
    let mut t = TaskRow::new(
        id.into(),
        "p".into(),
        "w".into(),
        "medium".into(),
        "alice".into(),
        "s".into(),
    );
    t.goal_mode = true;
    rig.store.insert_task(&t).await.unwrap();
    rig.store.get_task(id).await.unwrap().unwrap()
}

/// (a) A retried round of a task the employee already claimed (lease still
/// live) is fenced, and the end is quiet: the task stays `in_progress`, is
/// not failed and not sent to a human, and the driver does not count it as
/// a dispatch failure.
#[tokio::test]
async fn a_retried_round_of_a_claimed_task_is_fenced_quietly() {
    let rig = Rig::new().await;
    let t = plain_goal_task(&rig, "retry").await;
    let now = Utc::now();
    set_claim(&rig, &t.id, now + chrono::Duration::minutes(5), now);
    let mut m = plain_goal_message("m-retry", &t.id);
    m.retry_count = 1;
    rig.queue.enqueue(&m).await.unwrap();
    model_call_probe::set_dry_run(true);
    let before = model_call_probe::calls();
    rig.poll().await;
    model_call_probe::set_dry_run(false);
    assert_eq!(model_call_probe::calls(), before);
    let m = rig.queue.get_by_id("m-retry").await.unwrap().unwrap();
    assert_eq!(m.status, MessageStatus::Failed);
    assert!(
        m.error
            .unwrap()
            .starts_with(crate::responsibility::FENCE_ERROR_PREFIX)
    );
    rig.driver().tick_once().await.unwrap();
    let after = rig.store.get_task(&t.id).await.unwrap().unwrap();
    assert_eq!(after.status, "in_progress");
    assert_eq!(after.pause_reason, None);
    assert_eq!(after.claimed_by.as_deref(), Some("alice"));
}

/// (b) Recovery of an expired claim is zombie reclaim → `pending`; the round
/// the driver then sends is not stopped by the fence.
#[tokio::test]
async fn a_round_after_zombie_reclaim_passes_the_fence() {
    let rig = Rig::new().await;
    let t = plain_goal_task(&rig, "zombie").await;
    let long_ago = Utc::now() - chrono::Duration::hours(2);
    set_claim(&rig, &t.id, long_ago, long_ago);
    let out = rig
        .store
        .reclaim_zombies(&Utc::now().to_rfc3339())
        .await
        .unwrap();
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(
        rig.store.get_task(&t.id).await.unwrap().unwrap().status,
        "pending"
    );
    rig.queue
        .enqueue(&plain_goal_message("m-zombie", &t.id))
        .await
        .unwrap();
    model_call_probe::set_dry_run(true);
    let before = model_call_probe::calls();
    rig.poll().await;
    model_call_probe::set_dry_run(false);
    assert_eq!(model_call_probe::calls(), before + 1, "the round ran");
    let m = rig.queue.get_by_id("m-zombie").await.unwrap().unwrap();
    assert!(
        !m.error
            .unwrap_or_default()
            .starts_with(crate::responsibility::FENCE_ERROR_PREFIX)
    );
}

/// Round 4 (M-2): the dispatcher finds the task a heartbeat task-board wake-up
/// is about from the marker the heartbeat writes at the start of the payload.
#[test]
fn heartbeat_marker_names_the_task() {
    assert_eq!(
        extract_heartbeat_task_id("[heartbeat-pull task_id=t-1] 任務看板有一筆待辦"),
        Some("t-1")
    );
    assert_eq!(
        extract_heartbeat_task_id("[heartbeat-stall task_id=t-2] 停滯"),
        Some("t-2")
    );
    // Not at the start, empty, or malformed: not a heartbeat wake-up.
    assert_eq!(
        extract_heartbeat_task_id("hi [heartbeat-pull task_id=t-1]"),
        None
    );
    assert_eq!(extract_heartbeat_task_id("[heartbeat-pull task_id=]"), None);
    assert_eq!(
        extract_heartbeat_task_id("[heartbeat-pull task_id=a b]"),
        None
    );
    assert_eq!(
        extract_heartbeat_task_id("[heartbeat-pull task_id=t-1"),
        None
    );
}

/// M3-3: the goal marker counts only at the very start of the payload.
#[test]
fn goal_marker_is_anchored_at_the_start() {
    assert_eq!(
        extract_goal_loop_task_id_and_round("[goal-loop task_id=t-1 iter=3] work"),
        Some(("t-1", 3))
    );
    let buried = "請看 [goal-loop task_id=t-1 iter=3] 這段";
    assert_eq!(extract_goal_loop_task_id_and_round(buried), None);
    assert_eq!(
        extract_goal_loop_task_id_and_round(" [goal-loop task_id=t-1 iter=3]"),
        None
    );
    // The run history may still link a recorded prompt for display.
    assert_eq!(goal_marker_linkage_for_display(buried), Some(("t-1", 3)));
}

/// M3-3: a message from anyone but the goal-loop driver carries no round,
/// even with a well-formed marker at its start; the driver's own does.
#[tokio::test]
async fn only_the_drivers_goal_marker_gives_a_round() {
    let rig = Rig::new().await;
    let t = plain_goal_task(&rig, "marker").await;
    let mut forged = plain_goal_message("m-forged", &t.id);
    forged.sender = "dashboard".into();
    rig.queue.enqueue(&forged).await.unwrap();
    model_call_probe::set_dry_run(true);
    model_call_probe::set_last_round(Some("unset".into()));
    rig.poll().await;
    model_call_probe::set_dry_run(false);
    assert_eq!(
        model_call_probe::last_round(),
        None,
        "no round for a non-driver message"
    );

    rig.queue
        .enqueue(&plain_goal_message("m-driver", &t.id))
        .await
        .unwrap();
    model_call_probe::set_dry_run(true);
    rig.poll().await;
    model_call_probe::set_dry_run(false);
    assert_eq!(
        model_call_probe::last_round().as_deref(),
        Some(t.id.as_str())
    );
}

/// M4-3 (a), through the real dispatcher: the start mark is written after
/// the fence and before the runtime is called; when the mark cannot be
/// written (here: the intent row vanished between the fence and the mark)
/// the runtime is never called.
#[tokio::test]
async fn the_start_mark_comes_before_the_runtime_and_gates_it() {
    let rig = Rig::new().await;
    let t = rig.steered_task("mark-ok").await;
    rig.driver().tick_once().await.unwrap();
    let id = format!("goal:{}:1", t.id);
    let gate = test_hooks::install("after_fence", &id);
    model_call_probe::set_dry_run(true);
    let before = model_call_probe::calls();
    let rig = Arc::new(rig);
    let r2 = Arc::clone(&rig);
    let poll = tokio::spawn(async move { r2.poll().await });
    tokio::time::timeout(std::time::Duration::from_secs(5), gate.arrived.wait())
        .await.expect("after_fence: arrived hook timed out");
    assert!(
        !rig.store.any_round_started(&t.id).await.unwrap(),
        "not yet marked"
    );
    tokio::time::timeout(std::time::Duration::from_secs(5), gate.release.wait())
        .await.expect("after_fence: release hook timed out");
    poll.await.unwrap();
    model_call_probe::set_dry_run(false);
    assert_eq!(model_call_probe::calls(), before + 1, "the round ran");
    assert!(rig.store.any_round_started(&t.id).await.unwrap(), "marked");

    // The mark cannot be written: the round does not start.
    let rig2 = Rig::new().await;
    let t2 = rig2.steered_task("mark-gone").await;
    rig2.driver().tick_once().await.unwrap();
    let id2 = format!("goal:{}:1", t2.id);
    let gate = test_hooks::install("after_fence", &id2);
    model_call_probe::set_dry_run(true);
    let before = model_call_probe::calls();
    let rig2 = Arc::new(rig2);
    let r3 = Arc::clone(&rig2);
    let poll = tokio::spawn(async move { r3.poll().await });
    tokio::time::timeout(std::time::Duration::from_secs(5), gate.arrived.wait())
        .await.expect("after_fence: arrived hook timed out");
    let conn = rusqlite::Connection::open(rig2.dir.path().join("tasks.db")).unwrap();
    conn.execute(
        "DELETE FROM task_dispatch_intents WHERE intent_id = ?1",
        rusqlite::params![id2],
    )
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), gate.release.wait())
        .await.expect("after_fence: release hook timed out");
    poll.await.unwrap();
    model_call_probe::set_dry_run(false);
    assert_eq!(
        model_call_probe::calls(),
        before,
        "no runtime without the mark"
    );
    let m = rig2.queue.get_by_id(&id2).await.unwrap().unwrap();
    assert_eq!(m.status, MessageStatus::Failed);
    assert!(
        m.error
            .unwrap_or_default()
            .contains("round start could not be recorded"),
        "the failure names why"
    );
}

#[tokio::test]
async fn autonomy_pause_dispatcher_never_claims_then_resume_runs() {
    let rig = Rig::new().await;
    let task = rig.steered_task("autonomy-dispatch").await;
    rig.queue.enqueue(&plain_goal_message("autonomy-message", &task.id)).await.unwrap();
    duduclaw_core::autonomy_gate::set_pause(rig.dir.path(), Some("alice"), "休息", "op").unwrap();
    model_call_probe::set_dry_run(true);
    let before = model_call_probe::calls();
    rig.poll().await;
    assert_eq!(model_call_probe::calls(), before);
    let pending = rig.queue.get_by_id("autonomy-message").await.unwrap().unwrap();
    assert_eq!(pending.status, MessageStatus::Pending);
    assert!(pending.acked_at.is_none());
    duduclaw_core::autonomy_gate::resume(rig.dir.path(), Some("alice")).unwrap();
    rig.poll().await;
    model_call_probe::set_dry_run(false);
    assert_eq!(model_call_probe::calls(), before + 1);
    assert_eq!(rig.queue.get_by_id("autonomy-message").await.unwrap().unwrap().status, MessageStatus::Done);
}

#[tokio::test]
async fn autonomy_pause_finished_turn_parks_then_human_can_resume() {
    let rig = Rig::new().await;
    let task = rig.steered_task("autonomy-finished").await;
    rig.store.update_task(&task.id, &serde_json::json!({"status": "pending"})).await.unwrap();
    // The task-store claim reproduces the state during a running turn.
    rig.store.atomic_claim(&task.id, "alice", &Utc::now().to_rfc3339(), "2099-01-01T00:00:00Z").await.unwrap();
    duduclaw_core::autonomy_gate::set_pause(rig.dir.path(), None, "維護", "op").unwrap();
    assert_eq!(rig.store.get_task(&task.id).await.unwrap().unwrap().status, "in_progress");
    park_paused_goal_after_turn(rig.dir.path(), &rig.registry, "alice", &task.id).await.unwrap();
    let stopped = rig.store.get_task(&task.id).await.unwrap().unwrap();
    assert_eq!(stopped.status, "needs_human");
    assert_eq!(stopped.pause_reason.as_deref(), Some("operator_paused"));
    duduclaw_core::autonomy_gate::resume(rig.dir.path(), None).unwrap();
    rig.store.resolve_needs_human(&task.id, "retry", "繼續").await.unwrap();
    rig.queue.enqueue(&plain_goal_message("autonomy-after-turn", &task.id)).await.unwrap();
    model_call_probe::set_dry_run(true);
    let before = model_call_probe::calls();
    rig.poll().await;
    model_call_probe::set_dry_run(false);
    assert_eq!(model_call_probe::calls(), before + 1);
}

#[tokio::test]
async fn autonomy_pause_waits_for_running_unclaimed_round() {
    let rig = Rig::new().await;
    let mut task = TaskRow::new("autonomy-unclaimed".into(), "work".into(), "work".into(),
        "medium".into(), "alice".into(), "system".into());
    task.goal_mode = true;
    task.status = "revising".into();
    task.revision_round = 1;
    rig.store.insert_task(&task).await.unwrap();
    rig.queue.enqueue(&plain_goal_message("autonomy-live", &task.id)).await.unwrap();
    rig.queue.ack("autonomy-live").await.unwrap();
    duduclaw_core::autonomy_gate::set_pause(rig.dir.path(), Some("alice"), "pause", "op").unwrap();
    rig.driver().tick_once().await.unwrap();
    assert_eq!(rig.store.get_task(&task.id).await.unwrap().unwrap().status, "revising",
        "an acknowledged runtime turn may not have called tasks_claim yet");
    park_paused_goal_after_turn(rig.dir.path(), &rig.registry, "alice", &task.id).await.unwrap();
    assert_eq!(rig.store.get_task(&task.id).await.unwrap().unwrap().pause_reason.as_deref(),
        Some("operator_paused"));
    rig.queue.complete("autonomy-live", "finished turn").await.unwrap();
    duduclaw_core::autonomy_gate::resume(rig.dir.path(), Some("alice")).unwrap();
    rig.store.resolve_needs_human(&task.id, "retry", "resume").await.unwrap();
    rig.driver().tick_once().await.unwrap();
    assert_eq!(rig.queue.pending_messages(10).await.unwrap().len(), 1);
}

#[tokio::test]
async fn autonomy_pause_backlog_does_not_starve_other_agents() {
    let rig = Rig::new().await;
    let dir = rig.dir.path().join("agents/bob");
    write_alias_agent(&dir, "bob", "specialist");
    rig.registry.write().await.scan().await.unwrap();
    // Cross a complete page, not merely the 10-message dispatch batch.
    for i in 0..112 {
        let mut message = plain_goal_message(&format!("paused-{i:03}"), "alice-task");
        message.created_at = "2026-10-27T00:00:00Z".into();
        rig.queue.enqueue(&message).await.unwrap();
    }
    let mut task = TaskRow::new("bob-task".into(), "work".into(), "work".into(),
        "medium".into(), "bob".into(), "system".into());
    task.goal_mode = true;
    task.status = "pending".into();
    rig.store.insert_task(&task).await.unwrap();
    let mut message = plain_goal_message("active-tail", &task.id);
    message.target = "bob".into();
    message.created_at = "2026-10-28T00:00:00Z".into();
    rig.queue.enqueue(&message).await.unwrap();
    duduclaw_core::autonomy_gate::set_pause(rig.dir.path(), Some("alice"), "pause", "op").unwrap();
    model_call_probe::set_dry_run(true);
    let before = model_call_probe::calls();
    rig.poll().await;
    model_call_probe::set_dry_run(false);
    assert_eq!(model_call_probe::calls(), before + 1);
    assert_eq!(rig.queue.get_by_id("active-tail").await.unwrap().unwrap().status, MessageStatus::Done);
    assert_eq!(rig.queue.pending_messages(200).await.unwrap().len(), 112);
    assert!(rig.queue.pending_messages(200).await.unwrap().iter().all(|m| m.acked_at.is_none()));
}

#[tokio::test]
async fn autonomy_pause_at_sqlite_handoff_defers_without_start_charge() {
    let rig = Rig::new().await;
    let task = rig.steered_task("autonomy-late-sqlite").await;
    rig.driver().tick_once().await.unwrap();
    let message = rig.queue.pending_messages(10).await.unwrap().remove(0);
    let gate = test_hooks::install("autonomy_dispatch_handoff", &message.id);
    model_call_probe::set_dry_run(true);
    let before = model_call_probe::calls();
    let pause = async {
        tokio::time::timeout(std::time::Duration::from_secs(5), gate.arrived.wait())
            .await.expect("autonomy_dispatch_handoff: arrived hook timed out");
        duduclaw_core::autonomy_gate::set_pause(rig.dir.path(), Some("alice"), "late pause", "op").unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), gate.release.wait())
            .await.expect("autonomy_dispatch_handoff: release hook timed out");
    };
    tokio::join!(rig.poll(), pause);
    assert_eq!(model_call_probe::calls(), before);
    assert!(!rig.store.any_round_started(&task.id).await.unwrap());
    let pending = rig.queue.get_by_id(&message.id).await.unwrap().unwrap();
    assert_eq!(pending.status, MessageStatus::Pending);
    assert_eq!(pending.retry_count, 0);
    assert!(pending.error.is_none());
    duduclaw_core::autonomy_gate::resume(rig.dir.path(), Some("alice")).unwrap();
    rig.poll().await;
    model_call_probe::set_dry_run(false);
    assert_eq!(model_call_probe::calls(), before + 1);
    assert!(rig.store.any_round_started(&task.id).await.unwrap());
    assert_eq!(rig.queue.get_by_id(&message.id).await.unwrap().unwrap().status, MessageStatus::Done);
}

#[tokio::test]
async fn autonomy_pause_at_taskspec_handoff_preserves_retry_budget() {
    use crate::task_spec::{Step, StepStatus, TaskSpec, TaskStatus};
    let rig = Rig::new().await;
    let agent = "taskspec-late-pause";
    let agent_dir = rig.dir.path().join("agents").join(agent);
    write_alias_agent(&agent_dir, agent, "specialist");
    rig.registry.write().await.scan().await.unwrap();
    let mut spec = TaskSpec::new(agent, "finish one step", vec![Step {
        id: 0, description: "work".into(), agent: agent.into(), depends_on: vec![],
        acceptance_criteria: vec![], status: StepStatus::Pending, result: None, retry_count: 2,
    }]);
    let gate = test_hooks::install("autonomy_dispatch_handoff", agent);
    model_call_probe::set_dry_run(true);
    let before = model_call_probe::calls();
    let pause = async {
        tokio::time::timeout(std::time::Duration::from_secs(5), gate.arrived.wait())
            .await.expect("autonomy_dispatch_handoff: arrived hook timed out");
        duduclaw_core::autonomy_gate::set_pause(rig.dir.path(), Some(agent), "late pause", "op").unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), gate.release.wait())
            .await.expect("autonomy_dispatch_handoff: release hook timed out");
    };
    let (result, ()) = tokio::join!(dispatch_taskspec(rig.dir.path(), &rig.registry, &mut spec, &agent_dir), pause);
    result.unwrap();
    assert_eq!(model_call_probe::calls(), before);
    assert_eq!(spec.status, TaskStatus::Planned);
    assert_eq!(spec.steps[0].status, StepStatus::Pending);
    assert_eq!(spec.steps[0].retry_count, 2);
    assert_eq!(spec.replan_count, 0);
    let reopened = TaskSpec::load(&agent_dir, &spec.task_id).unwrap();
    assert_eq!(reopened.status, TaskStatus::Planned);
    duduclaw_core::autonomy_gate::resume(rig.dir.path(), Some(agent)).unwrap();
    dispatch_taskspec(rig.dir.path(), &rig.registry, &mut spec, &agent_dir).await.unwrap();
    model_call_probe::set_dry_run(false);
    assert_eq!(model_call_probe::calls(), before + 1);
    assert_eq!(spec.steps[0].status, StepStatus::Passed);
}

#[tokio::test]
async fn jsonl_rewrite_holds_sidecar_lock_across_read_and_rename() {
    let home = crate::fs_safe::gateway_test_home();
    let registry = Arc::new(RwLock::new(AgentRegistry::new(home.path().join("agents"))));
    let queue = home.path().join("bus_queue.jsonl");
    let consumed = serde_json::json!({
        "type": "agent_message", "message_id": "consumed", "agent_id": "../invalid",
        "payload": "work", "timestamp": "2026-01-01T00:00:00Z",
    });
    let retained = r#"{"type":"agent_response","message_id":"retained"}"#;
    let appended = r#"{"type":"agent_response","message_id":"appended"}"#;
    std::fs::write(&queue, format!("{consumed}\n{retained}\n")).unwrap();

    // On Unix, keep a legacy lock on the old inode throughout publication
    // and append. The writer must open the replacement after the sidecar.
    #[cfg(unix)]
    let _old_inode = {
        let file = std::fs::File::open(&queue).unwrap();
        duduclaw_core::platform::flock_exclusive(&file).unwrap();
        file
    };

    let key = queue.to_string_lossy();
    let after_read = test_hooks::install("jsonl_rewrite_after_read", &key);
    let before_publish = test_hooks::install("jsonl_rewrite_before_publish", &key);

    let writer = async {
        use duduclaw_core::fs_lock::lock_exclusive_within;
        use std::time::Duration;

        after_read.arrived.wait().await;
        let error = lock_exclusive_within(&queue, Duration::ZERO).err().expect("sidecar free after read");
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);

        after_read.release.wait().await;

        before_publish.arrived.wait().await;
        let error = lock_exclusive_within(&queue, Duration::ZERO).err().expect("sidecar free before publication");
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);

        let append = append_line(&queue, appended);
        tokio::pin!(append);
        tokio::select! {
            biased;
            result = &mut append => panic!("append completed before publication: {result:?}"),
            _ = before_publish.release.wait() => {}
        }
        append.await.unwrap();
    };

    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(poll_and_dispatch(home.path(), &registry, None, None), writer)
    })
    .await
    .expect("queue rewrite and append failed to finish");
    result.unwrap();
    assert_eq!(std::fs::read_to_string(&queue).unwrap(), format!("{retained}\n{appended}\n"));
}

#[tokio::test]
async fn autonomy_pause_at_jsonl_handoff_restores_original_messages() {
    let rig = Rig::new().await;
    let agent = "jsonl-late-pause";
    let agent_dir = rig.dir.path().join("agents").join(agent);
    write_alias_agent(&agent_dir, agent, "specialist");
    rig.registry.write().await.scan().await.unwrap();
    let path = rig.dir.path().join("bus_queue.jsonl");
    let originals: Vec<serde_json::Value> = (0..2).map(|i| serde_json::json!({
        "type":"agent_message", "message_id":format!("late-jsonl-{i}"),
        "agent_id":agent, "payload":format!("original {i}"),
        "timestamp":Utc::now().to_rfc3339(), "sender_agent":"dashboard",
    })).collect();
    std::fs::write(&path, originals.iter().map(|message| format!("{message}\n")).collect::<String>()).unwrap();
    let gate = test_hooks::install("autonomy_dispatch_handoff", agent);
    model_call_probe::set_dry_run(true);
    let before = model_call_probe::calls();
    let pause = async {
        tokio::time::timeout(std::time::Duration::from_secs(5), gate.arrived.wait())
            .await.expect("autonomy_dispatch_handoff: arrived hook timed out");
        duduclaw_core::autonomy_gate::set_pause(rig.dir.path(), Some(agent), "late pause", "op").unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), gate.release.wait())
            .await.expect("autonomy_dispatch_handoff: release hook timed out");
    };
    let (result, ()) = tokio::join!(poll_and_dispatch(rig.dir.path(), &rig.registry, None, None), pause);
    result.unwrap();
    assert_eq!(model_call_probe::calls(), before);
    let restored: Vec<serde_json::Value> = std::fs::read_to_string(&path).unwrap().lines()
        .map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(restored.len(), 2);
    for (actual, expected) in restored.iter().zip(&originals) {
        assert_eq!(actual["type"], "agent_message");
        assert_eq!(actual["message_id"], expected["message_id"]);
        assert_eq!(actual["payload"], expected["payload"]);
    }
    duduclaw_core::autonomy_gate::resume(rig.dir.path(), Some(agent)).unwrap();
    poll_and_dispatch(rig.dir.path(), &rig.registry, None, None).await.unwrap();
    model_call_probe::set_dry_run(false);
    assert_eq!(model_call_probe::calls(), before + 1);
    let response: serde_json::Value = serde_json::from_str(std::fs::read_to_string(&path).unwrap().trim()).unwrap();
    assert_eq!(response["type"], "agent_response");
}

#[tokio::test]
async fn autonomy_pause_proactive_delivery_preserves_queue_then_resumes() {
    let rig = Rig::new().await;
    let queue = rig.dir.path().join("bus_queue.jsonl");
    let original = serde_json::json!({
        "type":"proactive_notification", "agent_id":"alice", "channel":"telegram",
        "chat_id":"123456", "message":"scheduled update",
    }).to_string();
    std::fs::write(&queue, format!("{original}\n")).unwrap();
    duduclaw_core::autonomy_gate::set_pause(rig.dir.path(), Some("alice"), "pause", "op").unwrap();
    poll_and_dispatch(rig.dir.path(), &rig.registry, None, None).await.unwrap();
    assert_eq!(std::fs::read_to_string(&queue).unwrap(), format!("{original}\n"));
    // Also cover a pause after classification removed the line, at delivery.
    std::fs::write(&queue, "").unwrap();
    let send = parse_proactive_line(&original).unwrap();
    let deliveries = std::cell::Cell::new(0);
    let invoke = || async {
        deliveries.set(deliveries.get() + 1);
        Ok(())
    };
    assert!(!deliver_proactive_if_allowed(rig.dir.path(), &rig.registry, &queue, &original, &send, invoke).await.unwrap());
    assert_eq!(deliveries.get(), 0);
    assert_eq!(std::fs::read_to_string(&queue).unwrap(), format!("{original}\n"));
    duduclaw_core::autonomy_gate::resume(rig.dir.path(), Some("alice")).unwrap();
    assert!(deliver_proactive_if_allowed(rig.dir.path(), &rig.registry, &queue, &original, &send, invoke).await.unwrap());
    assert_eq!(deliveries.get(), 1);
}

#[tokio::test]
async fn queued_delegation_from_paused_sender_stays_pending() {
    let rig = Rig::new().await;
    let dir = rig.dir.path().join("agents/bob");
    write_alias_agent(&dir, "bob", "specialist");
    rig.registry.write().await.scan().await.unwrap();
    let mut message = plain_goal_message("sender-paused", "unused");
    message.sender = "alice".into();
    message.sender_agent = Some("alice".into());
    message.origin_agent = Some("alice".into());
    message.target = "bob".into();
    message.payload = "delegated work".into();
    rig.queue.enqueue(&message).await.unwrap();
    duduclaw_core::autonomy_gate::set_pause(rig.dir.path(), Some("alice"), "test", "operator").unwrap();
    let before = model_call_probe::calls();
    rig.poll().await;
    assert_eq!(model_call_probe::calls(), before);
    let row = rig.queue.get_by_id(&message.id).await.unwrap().unwrap();
    assert_eq!(row.status, MessageStatus::Pending);
    assert!(row.acked_at.is_none());
    assert_eq!(row.retry_count, 0);
}

    fn write_alias_agent(dir: &Path, name: &str, role: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("agent.toml"),
            format!(
                r#"[agent]
name = "{name}"
display_name = "{name}"
role = "{role}"
status = "active"
trigger = "@{name}"
reports_to = ""
icon = "🤖"
department = ""

[model]
preferred = "claude-sonnet-4-6"
fallback = "claude-haiku-4-5"
account_pool = ["main"]

[container]
timeout_ms = 1800000
max_concurrent = 1
readonly_project = true
additional_mounts = []

[heartbeat]
enabled = false
interval_seconds = 3600
max_concurrent_runs = 1
cron = ""

[budget]
monthly_limit_cents = 5000
warn_threshold_percent = 80
hard_stop = true

[permissions]
can_create_agents = false
can_send_cross_agent = true
can_modify_own_skills = true
can_modify_own_soul = false
can_schedule_tasks = false
allowed_channels = ["*"]

[evolution]
skill_auto_activate = false
skill_security_scan = true
"#
            ),
        )
        .unwrap();
    }

#[tokio::test]
async fn default_alias_cannot_retarget_after_admission_identity_is_selected() {
    let rig = Rig::new().await;
    let home = rig.dir.path();
    write_alias_agent(&home.join("agents/alice"), "alice", "main");
    write_alias_agent(&home.join("agents/bob"), "bob", "specialist");
    rig.registry.write().await.scan().await.unwrap();
    let task = rig.steered_task("alias-retarget").await;
    rig.driver().tick_once().await.unwrap();
    let message_id = format!("goal:{}:1", task.id);
    let hook = test_hooks::install("autonomy_dispatch_handoff", &message_id);
    duduclaw_core::autonomy_gate::set_pause(home, Some("bob"), "test", "operator").unwrap();
    let delegation = DelegationEnv {
        credential_source: format!("test:{message_id}"),
        depth: 0, origin: String::new(), sender: String::new(), hop_depth: 0,
    };
    model_call_probe::set_dry_run(true);
    let before = model_call_probe::calls();
    let retarget = async {
        tokio::time::timeout(std::time::Duration::from_secs(5), hook.arrived.wait())
            .await.expect("autonomy_dispatch_handoff: arrived hook timed out");
        write_alias_agent(&home.join("agents/alice"), "alice", "specialist");
        write_alias_agent(&home.join("agents/bob"), "bob", "main");
        rig.registry.write().await.scan().await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), hook.release.wait())
            .await.expect("autonomy_dispatch_handoff: release hook timed out");
    };
    let (result, ()) = tokio::join!(
        dispatch_to_agent_outcome(home, &rig.registry, "default", "work", &delegation, Some(&message_id)),
        retarget,
    );
    model_call_probe::set_dry_run(false);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(model_call_probe::calls(), before + 1);
    assert_eq!(resolve_dispatch_agent(&rig.registry, "default").await.unwrap(), "bob");
}

#[tokio::test]
async fn paused_task_creator_cannot_hide_behind_goal_loop_sender() {
    let rig = Rig::new().await;
    let bob = rig.dir.path().join("agents/bob");
    write_alias_agent(&bob, "bob", "specialist");
    rig.registry.write().await.scan().await.unwrap();
    let mut task = TaskRow::new("origin-goal".into(), "work".into(), "work".into(),
        "medium".into(), "alice".into(), "bob".into());
    task.goal_mode = true;
    task.created_via = Some("agent".into());
    rig.store.insert_task(&task).await.unwrap();
    let message = plain_goal_message("origin-message", &task.id);
    rig.queue.enqueue(&message).await.unwrap();
    duduclaw_core::autonomy_gate::set_pause(rig.dir.path(), Some("bob"), "pause", "user").unwrap();
    model_call_probe::set_dry_run(true);
    let before = model_call_probe::calls();
    rig.poll().await;
    assert_eq!(model_call_probe::calls(), before);
    let retained = rig.queue.get_by_id(&message.id).await.unwrap().unwrap();
    assert_eq!(retained.status, MessageStatus::Pending);
    assert_eq!(retained.retry_count, 0);
    duduclaw_core::autonomy_gate::resume(rig.dir.path(), Some("bob")).unwrap();
    rig.poll().await;
    model_call_probe::set_dry_run(false);
    assert_eq!(model_call_probe::calls(), before + 1);
}

#[tokio::test]
async fn sandbox_admission_refusal_defers_only_before_first_handoff() {
    let rig = Rig::new().await;
    let home = rig.dir.path();
    let failure = || crate::task_sandbox::SandboxFailure::failed(
        crate::task_sandbox::failure_code::TRANSPORT_FAILED, "sandbox transport failed",
    );
    crate::autonomous_runtime::scope(home, "alice", &[], async {
        assert!(matches!(DispatchError::from_sandbox(failure()), DispatchError::Sandbox(_)));
        duduclaw_core::autonomy_gate::set_pause(home, None, "pause", "operator").unwrap();
        assert!(duduclaw_core::autonomy_handoff::admit_autonomy().await.is_err());
        assert!(matches!(DispatchError::from_sandbox(failure()), DispatchError::AutonomyPaused(_)));
    }).await;
    duduclaw_core::autonomy_gate::resume(home, None).unwrap();
    crate::autonomous_runtime::scope(home, "alice", &[], async {
        duduclaw_core::autonomy_handoff::admit_autonomy().await.unwrap().handed_off();
        duduclaw_core::autonomy_gate::set_pause(home, None, "pause", "operator").unwrap();
        assert!(duduclaw_core::autonomy_handoff::admit_autonomy().await.is_err());
        // A later refused attempt cannot replay an already-started sandbox run.
        assert!(matches!(DispatchError::from_sandbox(failure()), DispatchError::Sandbox(_)));
    }).await;
}

/// The full dispatcher runs with only the runtime call replaced by the probe.
/// A row enqueued after the pending cleanup must still hit the durable fence.
async fn cancelled_webchat_delegation_dispatch(racing_enqueue: bool) {
    let rig = Rig::new().await;
    let broker = crate::approval::ApprovalBroker::open(rig.dir.path()).unwrap();
    let conn = rusqlite::Connection::open(rig.dir.path().join("message_queue.db")).unwrap();
    // Model the initial dashboard request, with the sender metadata stamped
    // by that producer, so the unaffected turn reaches the cancellation fence.
    let insert = |id: &str, turn: &str| {
        conn.execute(
            "INSERT INTO message_queue(id,sender,target,payload,created_at,session_id,turn_id,sender_agent,origin_agent)
             VALUES (?1,'dashboard','alice','work',datetime('now'),'session',?2,'dashboard','dashboard')",
            rusqlite::params![id, turn],
        ).unwrap();
    };
    if !racing_enqueue { insert("cancelled-delegation", "cancelled"); }
    insert("other-delegation", "other");
    broker.withdraw_turn("session", "cancelled").await.unwrap();
    assert_eq!(rig.queue.cancel_pending_turn("session", "cancelled").await.unwrap(),
        usize::from(!racing_enqueue));
    if racing_enqueue { insert("cancelled-delegation", "cancelled"); }
    model_call_probe::set_dry_run(true);
    let before = model_call_probe::calls();
    rig.poll().await;
    model_call_probe::set_dry_run(false);
    assert_eq!(model_call_probe::calls() - before, 1, "only the other turn dispatches");
    let cancelled = rig.queue.get_by_id("cancelled-delegation").await.unwrap().unwrap();
    assert_eq!(cancelled.status, MessageStatus::Failed);
    assert_eq!(cancelled.error.as_deref(), Some("origin turn cancelled"));
    assert_eq!(rig.queue.get_by_id("other-delegation").await.unwrap().unwrap().status, MessageStatus::Done);
    rig.poll().await;
    assert!(rig.queue.pending_messages(10).await.unwrap().is_empty());
}

#[tokio::test]
async fn cancelled_webchat_pending_delegation_never_dispatches_other_turn_does() {
    cancelled_webchat_delegation_dispatch(false).await;
}

#[tokio::test]
async fn cancelled_webchat_racing_enqueue_is_dropped_before_dispatch() {
    cancelled_webchat_delegation_dispatch(true).await;
}

#[tokio::test]
async fn downstream_sqlite_running_stop_is_terminal_and_callback_is_untouched() {
    let rig = Rig::new().await;
    let key = uuid::Uuid::new_v4().to_string();
    let conn = rusqlite::Connection::open(rig.dir.path().join("message_queue.db")).unwrap();
    conn.execute("INSERT INTO message_queue(id,sender,target,payload,created_at,session_id,turn_id,on_behalf_of,sender_agent,origin_agent)
        VALUES (?1,'dashboard','alice',?1,datetime('now'),'s','t','user:owner','dashboard','dashboard')", [&key]).unwrap();
    conn.execute("INSERT INTO delegation_callbacks(message_id,agent_id,channel_type,channel_id,created_at)
        VALUES (?1,'alice','webchat','s',datetime('now'))", [&key]).unwrap();
    let gate = test_hooks::install("downstream_runtime", &key);
    model_call_probe::set_dry_run(true);
    let dispatch = rig.poll();
    let stop = async {
        tokio::time::timeout(std::time::Duration::from_secs(5), gate.arrived.wait())
            .await.expect("downstream_runtime: arrived hook timed out");
        assert_eq!(crate::downstream_runs::count(rig.dir.path(), "s", "t", "user:owner"), 1);
        let result = crate::downstream_runs::stop(rig.dir.path(), "s", "t", "user:owner",
            std::time::Duration::from_secs(2), "test").await;
        assert_eq!(result.stopped, 1);
        assert_eq!(result.still_stopping, 0);
    };
    tokio::join!(dispatch, stop);
    model_call_probe::set_dry_run(false);
    let row = rig.queue.get_by_id(&key).await.unwrap().unwrap();
    assert_eq!(row.status, MessageStatus::Failed);
    assert_eq!(row.error.as_deref(), Some(crate::downstream_runs::STOPPED));
    assert!(row.response.is_none());
    assert_eq!(conn.query_row("SELECT COUNT(*) FROM delegation_callbacks WHERE message_id=?1", [&key], |r| r.get::<_, i64>(0)).unwrap(), 1);
    rig.queue.reset_to_pending(&key).await.unwrap();
    sweep_stale_messages(rig.dir.path(), &rig.queue).await.unwrap();
    assert_eq!(rig.queue.get_by_id(&key).await.unwrap().unwrap().status, MessageStatus::Failed);
}

#[tokio::test]
async fn downstream_register_before_fence_closes_cancel_race() {
    let rig = Rig::new().await;
    let key = uuid::Uuid::new_v4().to_string();
    let conn = rusqlite::Connection::open(rig.dir.path().join("message_queue.db")).unwrap();
    conn.execute("INSERT INTO message_queue(id,sender,target,payload,created_at,session_id,turn_id,sender_agent,origin_agent)
        VALUES (?1,'dashboard','alice','work',datetime('now'),'s','t','dashboard','dashboard')", [&key]).unwrap();
    let gate = test_hooks::install("downstream_registered", &key);
    let broker = crate::approval::ApprovalBroker::open(rig.dir.path()).unwrap();
    model_call_probe::set_dry_run(true);
    let before = model_call_probe::calls();
    tokio::join!(rig.poll(), async {
        tokio::time::timeout(std::time::Duration::from_secs(5), gate.arrived.wait())
            .await.expect("downstream_registered: arrived hook timed out");
        assert_eq!(crate::downstream_runs::count(rig.dir.path(), "s", "t", "user:owner"), 1);
        broker.withdraw_turn_for_principal("s", "t", Some("user:owner")).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), gate.release.wait())
            .await.expect("downstream_registered: release hook timed out");
    });
    assert_eq!(model_call_probe::calls(), before);
    model_call_probe::set_dry_run(false);
    assert_eq!(rig.queue.get_by_id(&key).await.unwrap().unwrap().status, MessageStatus::Failed);
}

#[test]
fn downstream_bus_stop_writes_no_response_or_retry_and_preserves_callback() {
    crate::test_support::run_on_big_stack(
        downstream_bus_stop_writes_no_response_or_retry_and_preserves_callback_body,
        false,
    );
}

async fn downstream_bus_stop_writes_no_response_or_retry_and_preserves_callback_body() {
    let rig = Rig::new().await;
    let key = uuid::Uuid::new_v4().to_string();
    let conn = rusqlite::Connection::open(rig.dir.path().join("message_queue.db")).unwrap();
    conn.execute("INSERT INTO delegation_callbacks(message_id,agent_id,channel_type,channel_id,created_at)
        VALUES (?1,'alice','webchat','s',datetime('now'))", [&key]).unwrap();
    let message = serde_json::json!({"type":"agent_message", "message_id":key, "agent_id":"alice",
        "payload":key, "timestamp":Utc::now().to_rfc3339(), "sender_agent":"cron", "origin_agent":null,
        "session_id":"s", "turn_id":"t", "on_behalf_of":"user:owner"});
    std::fs::write(rig.dir.path().join("bus_queue.jsonl"), format!("{message}\n")).unwrap();
    let gate = test_hooks::install("downstream_runtime", &key);
    model_call_probe::set_dry_run(true);
    tokio::join!(async { poll_and_dispatch(rig.dir.path(), &rig.registry, None, None).await.unwrap(); }, async {
        tokio::time::timeout(std::time::Duration::from_secs(5), gate.arrived.wait())
            .await.expect("downstream_runtime: arrived hook timed out");
        let result = crate::downstream_runs::stop(rig.dir.path(), "s", "t", "user:owner",
            std::time::Duration::from_secs(2), "test").await;
        assert_eq!(result.stopped, 1);
    });
    model_call_probe::set_dry_run(false);
    assert!(std::fs::read_to_string(rig.dir.path().join("bus_queue.jsonl")).unwrap().trim().is_empty());
    assert_eq!(conn.query_row("SELECT COUNT(*) FROM delegation_callbacks WHERE message_id=?1", [&key], |r| r.get::<_, i64>(0)).unwrap(), 1);
    poll_and_dispatch(rig.dir.path(), &rig.registry, None, None).await.unwrap();
    assert!(std::fs::read_to_string(rig.dir.path().join("bus_queue.jsonl")).unwrap().trim().is_empty());
}

#[test]
fn downstream_coalescing_never_crosses_origin_pairs() {
    let base = serde_json::json!({"type":"agent_message", "message_id":"a", "agent_id":"alice",
        "payload":"work", "timestamp":"now", "session_id":"s", "turn_id":"t"});
    let a: BusMessage = serde_json::from_value(base).unwrap();
    let mut b = a.clone(); b.message_id = "b".into(); b.turn_id = Some("other".into());
    let mut c = a.clone(); c.message_id = "c".into(); c.session_id = Some("other".into());
    assert_eq!(coalesce_messages(vec![a, b, c]).len(), 3);
}

#[tokio::test]
async fn downstream_bus_fence_stops_foreign_principal_after_restart() {
    let rig = Rig::new().await;
    let broker = crate::approval::ApprovalBroker::open(rig.dir.path()).unwrap();
    broker.withdraw_turn_for_principal("s", "t", Some("user:owner")).await.unwrap();
    drop(broker);
    let lines = ["user:owner", "user:other", "garbage", ""].into_iter().map(|principal| {
        serde_json::json!({"type":"agent_message", "message_id":uuid::Uuid::new_v4().to_string(),
            "agent_id":"alice", "payload":"work", "timestamp":Utc::now().to_rfc3339(),
            "sender_agent":"cron", "origin_agent":null, "session_id":"s", "turn_id":"t",
            "on_behalf_of":principal}).to_string()
    }).collect::<Vec<_>>().join("\n");
    std::fs::write(rig.dir.path().join("bus_queue.jsonl"), lines).unwrap();
    model_call_probe::set_dry_run(true);
    let before = model_call_probe::calls();
    poll_and_dispatch(rig.dir.path(), &rig.registry, None, None).await.unwrap();
    assert_eq!(model_call_probe::calls(), before);
    model_call_probe::set_dry_run(false);
    let output = std::fs::read_to_string(rig.dir.path().join("bus_queue.jsonl")).unwrap();
    assert!(output.trim().is_empty());
}

#[test]
fn downstream_bus_admission_and_fence_errors_reply_instead_of_disappearing() {
    crate::test_support::run_on_big_stack(
        downstream_bus_admission_and_fence_errors_reply_instead_of_disappearing_body,
        false,
    );
}

async fn downstream_bus_admission_and_fence_errors_reply_instead_of_disappearing_body() {
    for registration_failure in [false, true] {
        let rig = Rig::new().await;
        let home = rig.dir.path();
        if registration_failure {
            model_call_probe::fail_downstream_registration(Some(home));
        } else {
            crate::fs_safe::sqlite::ensure_private_directory_for_tests(home);
            std::fs::write(duduclaw_core::private_sqlite::approvals_db_path(home), "not a database").unwrap();
        }
        let id = uuid::Uuid::new_v4().to_string();
        let row = serde_json::json!({"type":"agent_message", "message_id":id, "agent_id":"alice",
            "payload":"work", "timestamp":"now", "sender_agent":"cron", "session_id":"s", "turn_id":"t",
            "spawned":true});
        std::fs::write(home.join("bus_queue.jsonl"), format!("{row}\n")).unwrap();
        let before = model_call_probe::calls();
        model_call_probe::set_dry_run(true);
        poll_and_dispatch(home, &rig.registry, None, None).await.unwrap();
        model_call_probe::set_dry_run(false);
        model_call_probe::fail_downstream_registration(None);
        assert_eq!(model_call_probe::calls(), before);
        let bus = std::fs::read_to_string(home.join("bus_queue.jsonl")).unwrap();
        let reply: BusMessage = serde_json::from_str(bus.trim()).unwrap();
        assert_eq!(reply.msg_type, "agent_response");
        assert_eq!(reply.in_reply_to.as_deref(), Some(id.as_str()));
        let error = DispatchError::Other(if registration_failure {
            "Downstream run admission unavailable"
        } else { "Origin turn cancellation check unavailable" }.into());
        assert_eq!(reply.payload, dispatch_failure_reply(&error));
        assert!(!reply.payload.is_empty(), "ordinary failures must reach the requester");
        assert!(!reply.payload.contains("not a database"));
        assert_eq!(crate::downstream_runs::count(home, "s", "t", "user:owner"), 0);
    }
}

#[tokio::test]
async fn downstream_dispatch_panic_unwinds_and_deregisters() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().to_owned();
    let task = tokio::spawn(async move {
        let guard = crate::downstream_runs::register(&path, Some("s"), Some("t"), None).unwrap();
        cancellable_dispatch(guard.as_ref(), async { panic!("runtime panic") }).await
    });
    assert!(task.await.unwrap_err().is_panic());
    assert_eq!(crate::downstream_runs::count(home.path(), "s", "t", "user:owner"), 0);
}

#[tokio::test]
async fn downstream_fence_and_pending_cleanup_ignore_unsigned_principals() {
    let rig = Rig::new().await;
    let home = rig.dir.path();
    let broker = crate::approval::ApprovalBroker::open(home).unwrap();
    broker.withdraw_turn_for_principal("s", "t", Some("user:owner")).await.unwrap();
    let conn = rusqlite::Connection::open(home.join("message_queue.db")).unwrap();
    for (id, principal) in [
        ("background", None), ("same", Some("user:owner")),
        ("foreign", Some("user:other")), ("garbage", Some("garbage")),
    ] {
        conn.execute("INSERT INTO message_queue(id,sender,target,payload,created_at,session_id,turn_id,on_behalf_of,sender_agent,origin_agent)
            VALUES (?1,'dashboard','alice','work',datetime('now'),'s','t',?2,'dashboard','dashboard')",
            rusqlite::params![id, principal]).unwrap();
        let msg = rig.queue.get_by_id(id).await.unwrap().unwrap();
        assert!(fence_cancelled_turn(home, &rig.queue, &msg).await.unwrap(), "{id}");
    }
    conn.execute("INSERT INTO message_queue(id,sender,target,payload,created_at,session_id,turn_id,on_behalf_of,sender_agent,origin_agent)
        VALUES ('pending-foreign','dashboard','alice','work',datetime('now'),'s','t','user:other','dashboard','dashboard')", []).unwrap();
    assert_eq!(rig.queue.cancel_pending_turn("s", "t").await.unwrap(), 1);
    assert!(rig.queue.pending_messages(10).await.unwrap().is_empty());
    assert_eq!(rig.queue.get_by_id("pending-foreign").await.unwrap().unwrap().status, MessageStatus::Failed);
}

#[test]
fn downstream_real_two_hop_inherits_scopes_and_stops_both_rails() {
    crate::test_support::run_on_big_stack(
        downstream_real_two_hop_inherits_scopes_and_stops_both_rails_body,
        false,
    );
}

async fn downstream_real_two_hop_inherits_scopes_and_stops_both_rails_body() {
    let rig = Rig::new().await;
    let home = rig.dir.path();
    crate::trigger_route::tests::write_agent(&home.join("agents"), "alice", "Parent", "@alice", "main", "");
    crate::trigger_route::tests::write_agent(&home.join("agents"), "bob", "Child", "@bob", "specialist", "");
    let child_config = home.join("agents/bob/agent.toml");
    let config = std::fs::read_to_string(&child_config).unwrap().replace("reports_to = \"\"", "reports_to = \"alice\"");
    std::fs::write(child_config, config).unwrap();
    rig.registry.write().await.scan().await.unwrap();
    let b = uuid::Uuid::new_v4().to_string();
    let c = uuid::Uuid::new_v4().to_string();
    let conn = rusqlite::Connection::open(home.join("message_queue.db")).unwrap();
    conn.execute("INSERT INTO message_queue(id,sender,target,payload,created_at,session_id,turn_id,on_behalf_of,sender_agent,origin_agent)
        VALUES (?1,'dashboard','alice',?1,datetime('now'),'origin-session','origin-turn','user:owner','dashboard','dashboard')", [&b]).unwrap();
    let bgate = test_hooks::install("downstream_runtime", &b);
    let cgate = test_hooks::install("downstream_runtime", &c);
    model_call_probe::set_dry_run(true);
    model_call_probe::delegate_on_run(&b, &c, "bob");
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
    tokio::join!(rig.poll(), async {
        tokio::time::timeout(std::time::Duration::from_secs(5), bgate.arrived.wait())
            .await.expect("downstream_runtime: arrived hook timed out");
        // C was created inside B's real dispatch scopes, without supplying
        // a new scope or a pair from the test.
        let bus = std::fs::read_to_string(home.join("bus_queue.jsonl")).unwrap();
        let child: BusMessage = serde_json::from_str(bus.trim()).unwrap();
        assert_eq!(child.message_id, c);
        assert_eq!(child.agent_id, "bob");
        assert_eq!(child.session_id.as_deref(), Some("origin-session"));
        assert_eq!(child.turn_id.as_deref(), Some("origin-turn"));
        assert_eq!(child.on_behalf_of.as_deref(), Some("user:owner"));
        tokio::join!(async { poll_and_dispatch(home, &rig.registry, None, None).await.unwrap(); }, async {
            tokio::time::timeout(std::time::Duration::from_secs(5), cgate.arrived.wait())
                .await.expect("downstream_runtime: arrived hook timed out");
            assert_eq!(crate::downstream_runs::count(home, "origin-session", "origin-turn", "user:owner"), 2);
            let result = crate::downstream_runs::stop(home, "origin-session", "origin-turn", "user:owner",
                std::time::Duration::from_secs(2), "test").await;
            assert_eq!(result, crate::downstream_runs::StopResult { stopped: 2, still_stopping: 0 });
        });
    });
    }).await.expect("both real rails must enter and stop");
    model_call_probe::set_dry_run(false);
    let row = rig.queue.get_by_id(&b).await.unwrap().unwrap();
    assert_eq!(row.status, MessageStatus::Failed);
    assert_eq!(row.error.as_deref(), Some(crate::downstream_runs::STOPPED));
    assert!(std::fs::read_to_string(home.join("bus_queue.jsonl")).unwrap().trim().is_empty());
}

#[tokio::test]
async fn downstream_sqlite_child_completion_keeps_queued_origin_tickets() {
    use crate::ephemeral::EPHEMERAL_ADMISSION_CLASS as CLASS;
    use duduclaw_core::spawn_admission::{self, AdmissionConfig};
    let rig = Rig::new().await;
    let home = rig.dir.path();
    crate::trigger_route::tests::write_agent(&home.join("agents"), "alice", "Parent", "@alice", "main", "");
    crate::trigger_route::tests::write_agent(&home.join("agents"), "bob", "Child", "@bob", "specialist", "");
    let child_config = home.join("agents/bob/agent.toml");
    let config = std::fs::read_to_string(&child_config).unwrap().replace("reports_to = \"\"", "reports_to = \"alice\"");
    std::fs::write(child_config, config).unwrap();
    rig.registry.write().await.scan().await.unwrap();
    let cfg = AdmissionConfig::from_home(home);
    let mut ticket_ids = Vec::new();
    for i in 0..2 {
        let outcome = spawn_admission::enqueue(home, CLASS, &cfg, Some("origin-turn"),
            serde_json::json!({"parent":"alice", "instruction":"Read report", "context":format!("queued-{i}"),
                "tools":["Read"], "tier":"cheap", "origin":"alice", "outgoing_depth":1,
                "turn_id":"origin-turn", "session_id":"origin-session", "on_behalf_of":"user:owner",
                "spawned":true})).unwrap();
        let spawn_admission::EnqueueOutcome::Queued { ticket_id, .. } = outcome else {
            panic!("origin work must be queued");
        };
        ticket_ids.push(ticket_id);
    }
    assert_eq!(spawn_admission::queue_depth(home, CLASS), 2);
    let origin_guard = crate::downstream_runs::register(home, Some("origin-session"), Some("origin-turn"), Some("user:owner")).unwrap();
    // send_to_agent stamps the origin's identity on its SQLite child row.
    let conn = rusqlite::Connection::open(home.join("message_queue.db")).unwrap();
    conn.execute("INSERT INTO message_queue(id,sender,target,payload,created_at,delegation_depth,origin_agent,sender_agent,session_id,turn_id,on_behalf_of)
        VALUES ('sqlite-child','alice','bob','child work',datetime('now'),1,'alice','alice','origin-session','origin-turn','user:owner')", []).unwrap();
    model_call_probe::set_dry_run(true);
    let before = model_call_probe::calls();
    rig.poll().await;
    model_call_probe::set_dry_run(false);
    assert_eq!(model_call_probe::calls(), before + 1);
    assert_eq!(rig.queue.get_by_id("sqlite-child").await.unwrap().unwrap().status, MessageStatus::Done);
    assert_eq!(crate::downstream_runs::count(home, "origin-session", "origin-turn", "user:owner"), 1);
    assert_eq!(spawn_admission::queue_depth(home, CLASS), 2, "a SQLite child's completion must preserve its live origin's tickets");
    for ticket_id in ticket_ids {
        let ticket = spawn_admission::dequeue_next(home, CLASS).ticket.unwrap();
        assert_eq!(ticket.ticket_id, ticket_id);
        assert_eq!(ticket.payload["turn_id"], "origin-turn");
    }
    drop(origin_guard);
}

#[test]
fn downstream_ephemeral_child_completion_keeps_two_queued_owner_tickets_and_replay_fences_cancel() {
    crate::test_support::run_on_big_stack(
        downstream_ephemeral_child_completion_keeps_two_queued_owner_tickets_and_replay_fences_cancel_body,
        false,
    );
}

async fn downstream_ephemeral_child_completion_keeps_two_queued_owner_tickets_and_replay_fences_cancel_body() {
    use crate::ephemeral::{self, EphemeralSpawnSpec, EPHEMERAL_ADMISSION_CLASS as CLASS};
    use duduclaw_core::spawn_admission::{self, AdmissionConfig};
    let rig = Rig::new().await;
    let home = rig.dir.path();
    std::fs::write(home.join("config.toml"), "[dispatch]\nenabled = true\nephemeral_max_active = 3\n").unwrap();
    crate::trigger_route::tests::write_agent(&home.join("agents"), "alice", "Parent", "@alice", "main",
        "[capabilities]\nallowed_tools = [\"Read\"]\n");
    rig.registry.write().await.scan().await.unwrap();
    let cfg = AdmissionConfig::from_home(home);
    let spec = EphemeralSpawnSpec { parent: "alice".into(), instruction: "Read report".into(),
        tools: vec!["Read".into()], tier: "cheap".into() };
    let mut children = Vec::new();
    // The same admission boundaries as spawn_ephemeral: three admitted
    // scaffolds followed by two capacity-refused requests in the real queue.
    for i in 0..5 {
        match ephemeral::scaffold(home, &spec) {
            Ok(child) => children.push(child),
            Err(error) => {
                assert!(error.starts_with(ephemeral::EPHEMERAL_CAPACITY_ERROR_PREFIX), "{error}");
                let outcome = spawn_admission::enqueue(home, CLASS, &cfg, Some("origin-turn"),
                    serde_json::json!({"parent":"alice", "instruction":"Read report", "context":format!("queued-{i}"),
                        "tools":["Read"], "tier":"cheap", "origin":"alice", "outgoing_depth":1,
                        "turn_id":"origin-turn", "session_id":"origin-session", "on_behalf_of":"user:owner",
                        "spawned":true})).unwrap();
                assert!(matches!(outcome, spawn_admission::EnqueueOutcome::Queued { .. }));
            }
        }
    }
    assert_eq!(children.len(), 3);
    assert_eq!(spawn_admission::queue_depth(home, CLASS), 2);
    let origin_guard = crate::downstream_runs::register(home, Some("origin-session"), Some("origin-turn"), Some("user:owner")).unwrap();
    let child = serde_json::json!({"type":"agent_message", "message_id":"first-child", "agent_id":children[0].agent_id,
        "payload":"child work", "timestamp":"now", "sender_agent":"alice", "origin_agent":"alice",
        "session_id":"origin-session", "turn_id":"origin-turn", "spawned":true, "on_behalf_of":"user:owner"});
    std::fs::write(home.join("bus_queue.jsonl"), format!("{child}\n")).unwrap();
    model_call_probe::set_dry_run(true);
    let before = model_call_probe::calls();
    poll_and_dispatch(home, &rig.registry, None, None).await.unwrap();
    assert_eq!(model_call_probe::calls(), before + 1);
    assert_eq!(spawn_admission::queue_depth(home, CLASS), 2, "a child's completion must not purge its live origin's queued work");
    assert_eq!(crate::downstream_runs::count(home, "origin-session", "origin-turn", "user:owner"), 1);
    // A replayed child also cannot conclude its owner. Release exactly one
    // slot so there is still one queued ticket when that replay completes.
    std::fs::remove_dir_all(children.remove(0).dir).unwrap();
    assert_eq!(ephemeral::drain_admission_queue(home).await.admitted, 1);
    assert_eq!(spawn_admission::queue_depth(home, CLASS), 1);
    poll_and_dispatch(home, &rig.registry, None, None).await.unwrap();
    assert_eq!(model_call_probe::calls(), before + 2);
    assert_eq!(spawn_admission::queue_depth(home, CLASS), 1, "a replayed child's completion must preserve its owner's remaining ticket");
    let broker = crate::approval::ApprovalBroker::open(home).unwrap();
    broker.withdraw_turn_for_principal("origin-session", "origin-turn", Some("user:owner")).await.unwrap();
    // Free capacity as GC would, then replay the remaining cancelled ticket.
    for child in children { std::fs::remove_dir_all(child.dir).unwrap(); }
    assert_eq!(ephemeral::drain_admission_queue(home).await.admitted, 1);
    let bus = std::fs::read_to_string(home.join("bus_queue.jsonl")).unwrap();
    let replayed = bus.lines().map(|line| serde_json::from_str::<BusMessage>(line).unwrap())
        .filter(|m| m.msg_type == "agent_message").collect::<Vec<_>>();
    assert_eq!(replayed.len(), 1);
    assert!(replayed.iter().all(|m| m.spawned));
    poll_and_dispatch(home, &rig.registry, None, None).await.unwrap();
    assert_eq!(model_call_probe::calls(), before + 2, "cancelled queued tickets must be fenced on replay");
    let bus = std::fs::read_to_string(home.join("bus_queue.jsonl")).unwrap();
    assert_eq!(bus.lines().count(), 2, "only the completed children's responses remain");
    assert_eq!(spawn_admission::queue_depth(home, CLASS), 0);
    model_call_probe::set_dry_run(false);
    drop(origin_guard);
}

#[test]
fn downstream_spawn_marker_survives_coalescing_without_changing_legacy_rows() {
    let a: BusMessage = serde_json::from_value(serde_json::json!({"type":"agent_message",
        "message_id":"legacy", "agent_id":"alice", "payload":"work", "timestamp":"now",
        "session_id":"s", "turn_id":"t"})).unwrap();
    assert!(!a.spawned);
    let mut b = a.clone(); b.spawned = true; b.message_id = "child-1".into();
    let mut c = b.clone(); c.message_id = "child-2".into();
    let merged = coalesce_messages(vec![a, b, c]);
    assert_eq!(merged.len(), 2);
    assert!(!merged[0].spawned);
    assert!(merged[1].spawned);
    assert_eq!(merged[1].coalesced_ids, vec!["child-2"]);
}

#[tokio::test]
async fn queued_department_work_is_checked_again_before_dispatch() {
    use crate::dept_grants::rules::runtime_tests::{employee, rule};
    for case in ["same", "moved", "disabled", "removed", "changed", "missing_id", "odd_sender", "main", "default", "personal", "unreadable", "legacy"] {
        let rig = Rig::new().await;
        employee(rig.dir.path(), "alice", "sales");
        rig.registry.write().await.scan().await.unwrap();
        let store = crate::autopilot_store::AutopilotStore::open(rig.dir.path()).unwrap();
        let row = rule(serde_json::json!({"type":"delegate", "target_agent":"alice", "prompt":"work"}));
        store.insert_rule(&row).await.unwrap();
        let mut msg = plain_goal_message("department-message", "unused");
        msg.sender = "autopilot".into();
        msg.sender_agent = Some("autopilot".into());
        msg.origin_agent = Some("autopilot".into());
        msg.payload = "work".into();
        msg.on_behalf_of = Some("user:owner".into());
        msg.autopilot_department = Some("sales".into());
        msg.autopilot_rule_id = Some(row.id.clone());
        if case == "missing_id" { msg.autopilot_rule_id = None; }
        if case == "odd_sender" { msg.sender = "workflow".into(); msg.sender_agent = None; }
        if case == "legacy" { msg.autopilot_department = None; msg.autopilot_rule_id = None; }
        rig.queue.enqueue(&msg).await.unwrap();
        if matches!(case, "moved" | "odd_sender" | "legacy") { employee(rig.dir.path(), "alice", "mfg"); }
        match case {
            "main" => {
                let path = rig.dir.path().join("agents/alice/agent.toml");
                let raw = std::fs::read_to_string(&path).unwrap();
                std::fs::write(path, raw.replace("specialist", "main")).unwrap();
            }
            "default" => {
                let path = rig.dir.path().join("config.toml");
                let raw = std::fs::read_to_string(&path).unwrap();
                std::fs::write(path, format!("{raw}\n[general]\ndefault_agent = 'alice'\n")).unwrap();
            }
            "personal" => {
                rusqlite::Connection::open(rig.dir.path().join("users.db")).unwrap().execute(
                    "INSERT INTO isolation_personal_agents(agent_name,owner_user_id,created_at) VALUES('alice','owner','now')",
                    []).unwrap();
            }
            "unreadable" => { std::fs::write(rig.dir.path().join("org.toml"), "[broken").unwrap(); }
            _ => {}
        }
        rig.registry.write().await.scan().await.unwrap();
        let conn = rusqlite::Connection::open(duduclaw_core::private_sqlite::private_db_path(rig.dir.path(), "autopilot.db")).unwrap();
        match case {
            "disabled" => { conn.execute("UPDATE autopilot_rules SET enabled=0", []).unwrap(); }
            "removed" => { conn.execute("DELETE FROM autopilot_rules", []).unwrap(); }
            "changed" => { conn.execute("UPDATE autopilot_rules SET owner_department='mfg'", []).unwrap(); }
            _ => {}
        }
        model_call_probe::set_dry_run(true);
        let before = model_call_probe::calls();
        rig.poll().await;
        model_call_probe::set_dry_run(false);
        let stored = rig.queue.get_by_id(&msg.id).await.unwrap().unwrap();
        if matches!(case, "same" | "legacy") {
            assert_eq!(model_call_probe::calls(), before + 1, "{case}");
            assert_eq!(stored.status, MessageStatus::Done, "{case}");
        } else {
            assert_eq!(model_call_probe::calls(), before, "{case}");
            assert_eq!(stored.status, MessageStatus::Failed, "{case}");
            assert_eq!(stored.error.as_deref(), Some(AUTOPILOT_SCOPE_DENIED), "{case}");
        }
    }
}
