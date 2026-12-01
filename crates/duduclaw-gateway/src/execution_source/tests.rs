use super::*;
use crate::turn_context::{execution_source_for, register};

fn cron_row() -> crate::cron_store::CronTaskRow {
    let mut row = crate::cron_store::CronTaskRow::new("weekly-report".into(), "Weekly report".into(),
        "source-bot".into(), "0 9 * * 1".into(), "Send the report".into());
    row.on_behalf_of = Some("user:source-owner".into());
    row.created_by_user_id = Some("source-owner".into());
    row.scoped_by_user_id = row.created_by_user_id.clone();
    row
}

#[tokio::test]
async fn cron_turn_has_source() {
    let source = cron(&cron_row()).unwrap();
    let guard = scope("source-bot", Some(source.clone()), async {
        register("source-bot", "cron-source-turn", "runtime:cron").unwrap()
    }).await;
    assert_eq!(execution_source_for("source-bot", "cron-source-turn"), Some(source));
    assert_eq!(execution_source_for("other-bot", "cron-source-turn"), None);
    assert_eq!(execution_source_for("source-bot", "cron-source"), None);
    assert_eq!(execution_source_for("source-bot", "cron-source-turn\n"), None);
    drop(guard);
    assert_eq!(execution_source_for("source-bot", "cron-source-turn"), None);
}

#[test]
fn interactive_turn_has_no_source() {
    let _turn = register("interactive-source-bot", "interactive-source-turn", "webchat:session").unwrap();
    assert_eq!(execution_source_for("interactive-source-bot", "interactive-source-turn"), None);
    assert_eq!(execution_source_for("interactive-source-bot", "unknown"), None);
}

#[test]
fn env_var_never_sets_source() {
    const CHILD: &str = "DUDUCLAW_EXECUTION_SOURCE_ENV_TEST";
    if std::env::var_os(CHILD).is_none() {
        let source = serde_json::to_string(&cron(&cron_row()).unwrap()).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "execution_source::tests::env_var_never_sets_source", "--nocapture"])
            .env(CHILD, "1").env("DUDUCLAW_EXECUTION_SOURCE", source)
            .env("DUDUCLAW_SOURCE_KIND", "cron").env("DUDUCLAW_SOURCE_ID", "weekly-report")
            .env("DUDUCLAW_ON_BEHALF_OF", "user:source-owner")
            .env("DUDUCLAW_SKILL_NAME", "weekly-report").status().unwrap();
        assert!(status.success());
        return;
    }
    let _turn = register("forged-source-bot", "forged-source-turn", "webchat:real").unwrap();
    assert_eq!(current_for("forged-source-bot"), None);
    assert_eq!(execution_source_for("forged-source-bot", "forged-source-turn"), None);
}

#[tokio::test]
async fn overlapping_and_nested_turns_do_not_borrow_a_source() {
    scope("source-bot", cron(&cron_row()), async {
        let first = register("source-bot", "overlap-source", "runtime:cron").unwrap();
        let _other = register("other-bot", "overlap-source", "runtime:cron").unwrap();
        assert!(execution_source_for("other-bot", "overlap-source").is_none());
        scope("source-bot", None, async {
            let _second = register("source-bot", "overlap-source", "webchat:interactive").unwrap();
            assert!(execution_source_for("source-bot", "overlap-source").is_none());
        }).await;
        assert!(execution_source_for("source-bot", "overlap-source").is_some());
        drop(first);
    }).await;
    assert!(execution_source_for("source-bot", "overlap-source").is_none());
}

#[tokio::test]
async fn cancelled_turn_drops_source_registration() {
    let (ready, seen) = tokio::sync::oneshot::channel();
    let run = tokio::spawn(scope("source-bot", cron(&cron_row()), async move {
        let _guard = register("source-bot", "cancelled-source", "runtime:cron").unwrap();
        ready.send(()).unwrap();
        std::future::pending::<()>().await;
    }));
    seen.await.unwrap();
    assert!(execution_source_for("source-bot", "cancelled-source").is_some());
    run.abort();
    assert!(run.await.unwrap_err().is_cancelled());
    assert!(execution_source_for("source-bot", "cancelled-source").is_none());
}

#[test]
fn source_revision_tracks_definition_not_run_counters_and_requires_owner() {
    let mut row = cron_row();
    let original = cron(&row).unwrap();
    row.run_count += 1;
    row.last_run_at = Some("2026-12-02T00:00:00Z".into());
    row.condition_state = Some("runtime data".into());
    assert_eq!(cron(&row), Some(original.clone()));
    row.task.push_str(" with different recipients");
    assert_ne!(cron(&row).unwrap().revision_hash, original.revision_hash);
    row.scoped_by_user_id = Some("another-owner".into());
    assert!(cron(&row).is_none());
    row.scoped_by_user_id = None;
    row.created_by_user_id = None;
    assert!(cron(&row).is_none());
}

#[test]
fn scheduled_binding_validates() {
    let payload = json!({"name":"mail_send", "arguments":{"subject":"週報 🐾"}});
    let mut binding = crate::approval::ExecutionBinding {
        schema_version:1, run_id:"scheduled-turn".into(), run_origin_kind:"scheduled".into(),
        actor_principal:"source-bot".into(), conversation_audience:crate::approval::ConversationAudience::MultiParty,
        decision_context:crate::approval::DecisionContext { channel:"webchat".into(), account_id:"gateway".into(),
            conversation_id:"scheduled:cron:weekly-report".into(), principal_id:"source-owner".into() },
        task_id:None, task_revision:None, task_snapshot_hash:None,
        payload_hash:crate::approval::payload_hash(&payload), policy_revision:"policy".into(),
        cwd:None, environment_hash:"environment".into(), file_hashes:Default::default(),
        expires_at:(chrono::Utc::now() + chrono::Duration::minutes(5)).to_rfc3339(),
        resume_handler:"live_only_v1".into(), resume_version:1,
    };
    assert!(binding.validate(&payload).is_ok());
    for kind in ["scheduled-forged", "unknown", ""] {
        binding.run_origin_kind = kind.into();
        assert!(binding.validate(&payload).is_err());
    }
}

#[cfg(unix)]
#[test]
fn private_handoff_binds_employee_work_and_survives_reopen() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let source = cron(&cron_row()).unwrap();
    let work = json!({"prompt":"週報 🐾", "target":"source-bot"});
    assert!(load(home.path(), "queue", "missing", "source-bot", &work).is_none());
    assert!(!home.path().join(STORE).exists());
    save(home.path(), "queue", "receipt", "source-bot", &work, &source).unwrap();
    assert_eq!(load(home.path(), "queue", "receipt", "source-bot", &work), Some(source.clone()));
    assert!(load(home.path(), "queue", "receipt", "other-bot", &work).is_none());
    assert!(load(home.path(), "queue", "receipt", "source-bot", &json!({"prompt":"forged"})).is_none());
    assert!(save(home.path(), "queue", "receipt", "source-bot", &json!({"prompt":"forged"}), &source).is_err());
    let conn = crate::fs_safe::sqlite::open(home.path(), STORE).unwrap();
    conn.execute("UPDATE execution_sources SET source='{}'", []).unwrap();
    assert!(load(home.path(), "queue", "receipt", "source-bot", &work).is_none());
}

fn assignment_row() -> crate::task_store::AssignScheduleRow {
    serde_json::from_value(json!({
        "id":"assignment-source", "creator_user_id":"source-owner", "agent_id":"source-bot",
        "kind":"goal", "title":"週報", "payload_json":"{\"description\":\"Report\"}",
        "schedule_json":"{}", "timezone":"Asia/Taipei", "status":"active",
        "pause_reason":null, "created_via":"dashboard", "source_channel":null, "source_chat_id":null,
        "next_fire_at":"2026-12-03T01:00:00Z", "last_fire_at":null, "last_task_id":null,
        "last_outcome":null, "fire_count":0, "skip_count":0, "consecutive_failures":0,
        "created_at":"2026-12-02T01:00:00Z", "updated_at":"2026-12-02T01:00:00Z"
    })).unwrap()
}

#[tokio::test]
async fn assign_schedule_turn_has_source_and_definition_changes_revision() {
    let mut row = assignment_row();
    let original = assign_schedule(&row).unwrap();
    row.fire_count += 1;
    row.last_task_id = Some("task".into());
    row.next_fire_at = None;
    row.status = "done".into();
    row.updated_at = "2026-12-03T01:00:00Z".into();
    assert_eq!(assign_schedule(&row), Some(original.clone()));
    scope("source-bot", Some(original.clone()), async {
        let _turn = register("source-bot", "assignment-turn", "runtime:assignment").unwrap();
        assert_eq!(execution_source_for("source-bot", "assignment-turn"), Some(original.clone()));
    }).await;
    row.payload_json = "{\"description\":\"Different work\"}".into();
    assert_ne!(assign_schedule(&row).unwrap().revision_hash, original.revision_hash);
}

#[tokio::test]
async fn autopilot_skill_turn_binds_frozen_bytes_and_requires_owner() {
    let mut rule: crate::autopilot_store::AutopilotRuleRow = serde_json::from_value(json!({
        "id":"skill-rule", "name":"Weekly skill", "enabled":true, "trigger_event":"tick",
        "conditions":"[]", "action":"{\"type\":\"run_skill\",\"skill_name\":\"weekly\",\"target_agent\":\"source-bot\"}",
        "created_at":"2026-12-02T01:00:00Z", "last_triggered_at":null, "trigger_count":0,
        "sequence":null, "metadata":null, "created_by_user_id":"source-owner"
    })).unwrap();
    let hash = skill_hash("技能內容 🐾".as_bytes());
    let source = autopilot_rule(&rule, "weekly", &hash).unwrap();
    scope("source-bot", Some(source.clone()), async {
        let _turn = register("source-bot", "skill-turn", "runtime:skill").unwrap();
        assert_eq!(execution_source_for("source-bot", "skill-turn"), Some(source.clone()));
        // Spawned tasks must explicitly restore a private receipt.
        assert!(tokio::spawn(async { current_for("source-bot") }).await.unwrap().is_none());
    }).await;
    rule.trigger_count += 1;
    assert_eq!(autopilot_rule(&rule, "weekly", &hash), Some(source.clone()));
    assert_ne!(autopilot_rule(&rule, "weekly", &skill_hash(b"changed")), Some(source));
    rule.created_by_user_id = None;
    assert!(autopilot_rule(&rule, "weekly", &hash).is_none());
    assert!(autopilot_rule(&rule, "../weekly", &hash).is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn assignment_task_receipt_crosses_slot_insert_and_refuses_changed_work() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let store = crate::task_store::TaskStore::open(home.path()).unwrap();
    let row = assignment_row();
    store.insert_assign_schedule(&row, 20).await.unwrap();
    let task = crate::task_store::TaskRow::new("assignment-task".into(), "Report".into(),
        "Send report".into(), "medium".into(), "source-bot".into(), "source-owner".into());
    let source = assign_schedule(&row).unwrap();
    let slot = crate::task_store::AssignScheduleSlot { id:&row.id,
        slot:row.next_fire_at.as_deref().unwrap(), next:None, now:chrono::Utc::now() };
    scope("source-bot", Some(source.clone()), store.insert_assign_schedule_task(&task, &slot)).await.unwrap();
    let stored = store.get_task(&task.id).await.unwrap().unwrap();
    assert_eq!(source_for_task(home.path(), &stored), Some(source));
    let mut changed = stored;
    changed.description.push_str(" with a forged recipient");
    assert!(source_for_task(home.path(), &changed).is_none());
}
