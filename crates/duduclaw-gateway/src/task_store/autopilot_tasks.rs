//! Repository-side commit and recovery for automation task steps.

use sha2::{Digest, Sha256};

use super::*;

/// The running step keeps only the account and a digest, never draft text.
/// Scope the receipt to the exact rule revision and durable step as well.
#[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct TaskIntent {
    pub owner: String,
    pub gated: bool,
    content_sha256: String,
}

impl TaskIntent {
    pub fn new(owner: &str, gated: bool, target: &str, title: &str, description: &str) -> Self {
        let bytes = serde_json::to_vec(&(target, title, description, "medium"))
            .expect("string tuple is serializable");
        Self {
            owner: owner.into(),
            gated,
            content_sha256: hex::encode(Sha256::digest(bytes)),
        }
    }

    pub fn digest(&self, run: &crate::autopilot_store::AutopilotRunRow) -> String {
        let bytes = serde_json::to_vec(&(
            "autopilot-task-v1", &run.rule_id, &run.rule_hash, &run.run_id, run.step_index, self,
        )).expect("task intent is serializable");
        hex::encode(Sha256::digest(bytes))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct AutopilotTaskReceipt {
    pub task_id: String,
    pub task_exists: bool,
    pub intent_sha256: String,
}

impl AutopilotTaskReceipt {
    pub fn detail(&self) -> String {
        if self.task_exists { format!("task_id={}", self.task_id) }
        else { format!("task_removed={}", self.task_id) }
    }
}

impl TaskStore {
    pub(super) fn init_autopilot_task_schema(conn: &Connection) -> Result<(), String> {
        conn.execute_batch(include_str!(
            "../../../duduclaw-import/src/tasks-autopilot-receipts-v189.sql"
        ))
        .map_err(|e| format!("init automation task receipts: {e}"))
    }

    pub(crate) async fn autopilot_task_receipt(
        &self,
        run_id: &str,
        step_index: i64,
    ) -> Result<Option<AutopilotTaskReceipt>, String> {
        let conn = self.conn.lock().await;
        conn.query_row(
            "SELECT task_id, EXISTS (SELECT 1 FROM tasks WHERE id = receipt.task_id), intent_sha256
             FROM autopilot_task_receipts receipt WHERE run_id = ?1 AND step_index = ?2",
            params![run_id, step_index],
            |row| {
                Ok(AutopilotTaskReceipt {
                    task_id: row.get(0)?,
                    task_exists: row.get(1)?,
                    intent_sha256: row.get(2)?,
                })
            },
        )
        .optional()
        .map_err(|e| format!("read committed automation task receipt: {e}"))
    }

    /// Save the task, its activity, and the receipt in the same transaction.
    /// The receipt deliberately outlives deletion of the task.
    pub(crate) async fn insert_autopilot_task(
        &self,
        run: &crate::autopilot_store::AutopilotRunRow,
        intent: &TaskIntent,
        task: &TaskRow,
        users: &duduclaw_auth::UserDb,
        edition: &crate::team_edition::EditionSnapshot,
        generation: u64,
    ) -> Result<AutopilotTaskReceipt, String> {
        if intent.gated { return Err("approval required for gated task".into()); }
        let mut conn = self.conn.lock().await;
        Self::insert_task_with_admission(&mut conn, run, intent, task, users, edition, generation, || Ok(()))
    }

    /// Stage all task writes before consuming approval. Never wait for a
    /// second async mutex inside an approvals.db transaction.
    pub(crate) fn insert_approved_task(
        &self, run: &crate::autopilot_store::AutopilotRunRow, intent: &TaskIntent,
        task: &TaskRow, users: &duduclaw_auth::UserDb, edition: &crate::team_edition::EditionSnapshot,
        generation: u64, consume: impl FnOnce() -> Result<(), String>,
    ) -> Result<AutopilotTaskReceipt, String> {
        if !intent.gated { return Err("expected an approval-bound task".into()); }
        let mut conn = self.conn.try_lock().map_err(|_| "automation task store busy")?;
        Self::insert_task_with_admission(&mut conn, run, intent, task, users, edition, generation, consume)
    }

    fn insert_task_with_admission(
        conn: &mut Connection, run: &crate::autopilot_store::AutopilotRunRow, intent: &TaskIntent,
        task: &TaskRow, users: &duduclaw_auth::UserDb, edition: &crate::team_edition::EditionSnapshot,
        generation: u64, admit: impl FnOnce() -> Result<(), String>,
    ) -> Result<AutopilotTaskReceipt, String> {
        let run_id = &run.run_id;
        let step_index = run.step_index;
        if run_id.is_empty()
            || run_id.len() > 512
            || run_id.chars().any(char::is_control)
            || !(0..=4).contains(&step_index)
            || task.kind != TaskKind::Task
            || task.goal_mode
            || task.created_via.as_deref() != Some("autopilot")
            || task.on_behalf_of.as_deref() != Some(format!("user:{}", task.created_by).as_str())
            || task.parent_task_id.is_some()
        {
            return Err("invalid automation task request".into());
        }
        if task.priority != "medium"
            || *intent != TaskIntent::new(&task.created_by, intent.gated, &task.assigned_to, &task.title, &task.description)
        {
            return Err("automation task differs from frozen intent".into());
        }
        let digest = intent.digest(run);
        let tx = begin_live_write(conn)?;
        let existing: Option<(String, String, bool)> = tx
            .query_row(
                "SELECT task_id, intent_sha256,
                        EXISTS (SELECT 1 FROM tasks WHERE id = receipt.task_id)
                 FROM autopilot_task_receipts receipt WHERE run_id = ?1 AND step_index = ?2",
                params![run_id, step_index],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|e| format!("read automation task receipt: {e}"))?;
        if let Some((task_id, old_digest, task_exists)) = existing {
            if old_digest != digest {
                return Err("automation task intent changed after commit".into());
            }
            if intent.gated {
                users.with_acl_generation(generation, || edition.with_current(admit))???;
            }
            return Ok(AutopilotTaskReceipt {
                task_id,
                task_exists,
                intent_sha256: digest,
            });
        }
        super::tasks::insert_task_tx(&tx, task)?;
        tx.execute(
            "INSERT INTO activity (id,event_type,agent_id,task_id,summary,timestamp)
             VALUES (?1,'autopilot_task_created',?2,?3,?4,?5)",
            params![
                uuid::Uuid::new_v4().to_string(),
                task.assigned_to,
                task.id,
                mask_derived_text(&task.title),
                task.created_at,
            ],
        )
        .map_err(|e| format!("record automation task activity: {e}"))?;
        tx.execute(
            "INSERT INTO autopilot_task_receipts (run_id,step_index,task_id,intent_sha256)
             VALUES (?1,?2,?3,?4)",
            params![run_id, step_index, task.id, digest],
        )
        .map_err(|e| format!("record automation task receipt: {e}"))?;
        // As in scheduled WebChat, the users.db reservation is bounded.
        // The edition is pinned only for the final synchronous publication.
        users
            .with_acl_generation(generation, || {
                edition.with_current(|| {
                    admit()?;
                    commit_live_write(tx)
                })
            })
            .map_err(|_| "automation task account authority changed or is unavailable")???;
        Ok(AutopilotTaskReceipt {
            task_id: task.id.clone(),
            task_exists: true,
            intent_sha256: digest,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str) -> TaskRow {
        let mut task = TaskRow::new(
            id.into(),
            "Follow up".into(),
            "Synthetic action".into(),
            "medium".into(),
            "sales".into(),
            "fixture-owner".into(),
        );
        task.on_behalf_of = Some("user:fixture-owner".into());
        task.created_via = Some("autopilot".into());
        task
    }

    fn fixture() -> (crate::autopilot_store::AutopilotRunRow, TaskIntent) {
        let run = crate::autopilot_store::AutopilotRunRow {
            run_id: uuid::Uuid::new_v4().to_string(), rule_id: "rule".into(), rule_name: "Rule".into(), rule_hash: "hash".into(),
            event_name: "task_created".into(), event_ref: "event".into(), dedupe_key: "key".into(),
            fields_json: "{}".into(), state: "running".into(), step_index: 0, step_count: 1,
            next_at: None, lease_owner: None, lease_until: None, owner_department: None, gateway_origin: false,
            outcome: None, detail: None, created_at: String::new(), updated_at: String::new(),
            notice_pending: false, notice_push_state: None, notice_push_attempts: 0, notice_push_next_at: None,
        };
        let intent = TaskIntent::new("fixture-owner", false, "sales", "Follow up", "Synthetic action");
        (run, intent)
    }

    #[tokio::test]
    async fn rm138_retry_retains_original_task_after_reopen_and_deletion() {
        let home = tempfile::tempdir().unwrap();
        let store = TaskStore::open(home.path()).unwrap();
        let (run, intent) = fixture();
        let users = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        let edition = crate::team_edition::snapshot(home.path()).unwrap();
        let generation = users.acl_generation().unwrap();
        let first = store
            .insert_autopilot_task(&run, &intent, &row("task-first"), &users, &edition, generation)
            .await
            .unwrap();
        drop(store);

        let store = TaskStore::open(home.path()).unwrap();
        let retry = row("retry-id");
        assert_eq!(
            store
                .insert_autopilot_task(&run, &intent, &retry, &users, &edition, generation)
                .await
                .unwrap(),
            first
        );
        assert!(store.get_task("retry-id").await.unwrap().is_none());
        let mut changed = row("different-id");
        changed.title = "Conflicting action".into();
        let changed_intent = TaskIntent::new(&changed.created_by, false, &changed.assigned_to,
            &changed.title, &changed.description);
        assert!(
            store
                .insert_autopilot_task(&run, &changed_intent, &changed, &users, &edition, generation)
                .await
                .is_err()
        );
        assert!(store.remove_task(&first.task_id).await.unwrap());
        assert_eq!(
            store
                .insert_autopilot_task(&run, &intent, &retry, &users, &edition, generation)
                .await
                .unwrap(),
            AutopilotTaskReceipt {
                task_id: first.task_id,
                intent_sha256: intent.digest(&run),
                task_exists: false
            },
        );
        assert!(store.get_task("retry-id").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn rm138_failed_receipt_rolls_back_task_and_activity() {
        let home = tempfile::tempdir().unwrap();
        let store = TaskStore::open(home.path()).unwrap();
        let (run, intent) = fixture();
        let users = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        let edition = crate::team_edition::snapshot(home.path()).unwrap();
        let generation = users.acl_generation().unwrap();
        {
            let conn = store.conn.lock().await;
            conn.execute_batch(
                "CREATE TRIGGER reject_receipt BEFORE INSERT ON autopilot_task_receipts
                 BEGIN SELECT RAISE(ABORT, 'fixture write failure'); END;",
            )
            .unwrap();
        }
        assert!(
            store
                .insert_autopilot_task(
                    &run,
                    &intent,
                    &row("rolled-back"),
                    &users,
                    &edition,
                    generation
                )
                .await
                .is_err()
        );
        assert!(store.get_task("rolled-back").await.unwrap().is_none());
        let conn = store.conn.lock().await;
        let count: i64 = conn
            .query_row("SELECT count(*) FROM activity", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }
}
