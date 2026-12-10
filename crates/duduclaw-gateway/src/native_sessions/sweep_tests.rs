use super::*;
use crate::native_sessions::store::NativeThreadRow;
use crate::session::SessionManager;

pub(crate) const SESSION: &str = "telegram:private#agent:employee";
pub(crate) const OTHER: &str = "webchat:other#agent:other";

pub(crate) struct Fixture {
    pub home: crate::fs_safe::GatewayTestHome,
    pub sessions: SessionManager,
    pub generation: String,
}

impl Fixture {
    pub(crate) async fn new() -> Self {
        let home = crate::fs_safe::gateway_test_home();
        duduclaw_core::gateway_instance::acquire(home.path()).unwrap();
        std::fs::write(home.path().join("config.toml"), "[native_sessions]\nidle_days=14\n").unwrap();
        for (agent, runtime) in [("employee", "codex"), ("other", "grok")] {
            let dir = home.path().join("agents").join(agent);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("agent.toml"), format!("[runtime]\nprovider='{runtime}'\nnative_resume=true\n")).unwrap();
        }
        let sessions = SessionManager::new(&home.path().join("sessions.db")).unwrap();
        let generation = sessions.get_or_create(SESSION, "employee").await.unwrap().created_at;
        sessions.get_or_create(OTHER, "other").await.unwrap();
        Self { home, sessions, generation }
    }

    pub(crate) fn seed(&self, runtime: &str, agent: &str, session: &str, generation: &str, age: i64) -> std::path::PathBuf {
        let source = tempfile::tempdir().unwrap();
        std::fs::create_dir(source.path().join("sessions")).unwrap();
        std::fs::write(source.path().join("sessions/transcript"), "private transcript").unwrap();
        let store = NativeSessionStore::open(self.home.path()).unwrap();
        store.save(session, generation, self.row(runtime, agent, age), source.path()).unwrap();
        self.home.path().join("run/native").join(runtime).join(agent)
            .join(format!("{}.seal", store.session_key(session, generation).unwrap()))
    }

    fn row(&self, runtime: &str, agent: &str, age: i64) -> NativeThreadRow {
        let at = (Utc::now() - chrono::Duration::days(age)).to_rfc3339();
        NativeThreadRow {
            runtime: runtime.into(), agent_id: agent.into(), session_key: String::new(),
            native_id: uuid::Uuid::new_v4().to_string(), gateway_epoch: vec![],
            base_digest: vec![1; 32], exec_digest: vec![2; 32], model: "fixture".into(),
            effort: "medium".into(), cli_version: "fixture".into(), last_user_message_id: 1,
            last_assistant_message_id: 2, last_assistant_digest: vec![3; 32],
            summarized_through_turn: 0, created_at: at.clone(), last_used_at: at,
        }
    }

    fn rows(&self) -> i64 {
        NativeSessionStore::open(self.home.path()).unwrap().db
            .query_row("SELECT COUNT(*) FROM native_threads", [], |r| r.get(0)).unwrap()
    }
}

#[tokio::test]
async fn purge_removes_all_generations() {
    let f = Fixture::new().await;
    let a = f.seed("codex", "employee", SESSION, "old-generation", 0);
    let b = f.seed("grok", "employee", SESSION, &f.generation, 0);
    let keep = f.seed("grok", "other", OTHER, "unrelated", 0);
    f.sessions.purge_session(SESSION).await.unwrap();
    assert!(!a.exists());
    assert!(!b.exists());
    assert!(keep.exists());
    assert_eq!(f.rows(), 1);
    f.sessions.purge_session(SESSION).await.unwrap();
    assert_eq!(f.rows(), 1);
}

#[tokio::test]
async fn agent_delete_removes_dir() {
    let f = Fixture::new().await;
    f.seed("codex", "employee", SESSION, &f.generation, 0);
    f.seed("grok", "employee", SESSION, "older", 0);
    let keep = f.seed("grok", "other", OTHER, "other-generation", 0);
    let dir = f.home.path().join("run/native/codex/employee");
    std::fs::create_dir(dir.join("leftover")).unwrap();
    std::fs::write(dir.join("leftover/plaintext"), "unsealed leftover").unwrap();
    remove_agent(f.home.path(), "employee").unwrap();
    assert!(!dir.exists());
    assert!(!f.home.path().join("run/native/grok/employee").exists());
    assert!(keep.exists());
    assert_eq!(f.rows(), 1);
}

#[tokio::test]
async fn toggle_off_removes_dir() {
    let f = Fixture::new().await;
    for after in ["[runtime]\nprovider='codex'\nnative_resume=false\n",
        "[runtime]\nprovider='claude'\nnative_resume=true\n"] {
        let file = f.seed("codex", "employee", SESSION, &f.generation, 0);
        let path = f.home.path().join("agents/employee/agent.toml");
        let before = std::fs::read_to_string(&path).unwrap();
        crate::handlers::config_commit::commit_text_locked(&path,
            &crate::handlers::config_commit::content_hash(&before), after).unwrap();
        assert!(!file.parent().unwrap().exists());
        assert_eq!(f.rows(), 0);
    }
}

#[tokio::test]
async fn key_rotation_wipes_all() {
    let f = Fixture::new().await;
    f.seed("codex", "employee", SESSION, &f.generation, 0);
    f.seed("grok", "other", OTHER, "other-generation", 0);
    let admitted = revision(f.home.path()).unwrap();
    wipe_all(f.home.path()).unwrap();
    for runtime in ["codex", "grok"] { assert!(!f.home.path().join("run/native").join(runtime).exists()); }
    assert_eq!(f.rows(), 0);
    let store = NativeSessionStore::open(f.home.path()).unwrap();
    let source = tempfile::tempdir().unwrap();
    std::fs::write(source.path().join("transcript"), "late old-key turn").unwrap();
    assert!(store.save_guarded(SESSION, &f.generation, f.row("codex", "employee", 0), source.path(), admitted).is_err());
    assert_eq!(f.rows(), 0);
}

#[tokio::test]
async fn idle_sweep_respects_days() {
    let f = Fixture::new().await;
    let file = f.seed("codex", "employee", SESSION, &f.generation, 3);
    run(f.home.path()).unwrap();
    assert!(file.exists(), "14 days keeps a three-day-old thread");
    std::fs::write(f.home.path().join("config.toml"), "[native_sessions]\nidle_days=2\n").unwrap();
    run(f.home.path()).unwrap();
    assert!(!file.exists(), "each pass reads the actual configured retention");
    assert_eq!(f.rows(), 0);
}

#[test]
fn sweep_runs_only_with_gateway_lock() {
    let home = crate::fs_safe::gateway_test_home();
    let dir = home.path().join("run/native/codex/employee");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("orphan.seal");
    std::fs::write(&file, "untouched").unwrap();
    assert!(run(home.path()).is_err());
    assert_eq!(std::fs::read(&file).unwrap(), b"untouched");
    assert!(!home.path().join("run/native/threads.db").exists());
    assert!(!crate::fs_safe::sqlite::database_path(home.path(), "native_cleanup.db").exists());
    duduclaw_core::gateway_instance::acquire(home.path()).unwrap();
    run(home.path()).unwrap();
    assert!(!file.exists());
}

#[tokio::test]
async fn retention_purge_cleans_non_webchat_native_history() {
    let f = Fixture::new().await;
    let file = f.seed("codex", "employee", SESSION, &f.generation, 0);
    let old = (Utc::now() - chrono::Duration::days(30)).to_rfc3339();
    f.sessions.acquire().await.execute("UPDATE sessions SET archived_at=?2,last_active=?2 WHERE id=?1", params![SESSION, old]).unwrap();
    std::fs::write(f.home.path().join("config.toml"), "[sessions]\narchive_after_days=0\npurge_after_days=1\n").unwrap();
    assert_eq!(crate::session_retention::run(f.home.path(), &f.sessions).await.purged, 1);
    assert!(!file.exists());
}

#[tokio::test]
async fn sweep_removes_old_epoch_orphans_and_missing_sessions() {
    let f = Fixture::new().await;
    let file = f.seed("codex", "employee", SESSION, &f.generation, 0);
    let orphan = file.parent().unwrap().join("interrupted.tmp");
    std::fs::write(&orphan, "unsealed data").unwrap();
    let store = NativeSessionStore::open(f.home.path()).unwrap();
    store.db.execute("UPDATE native_threads SET gateway_epoch=zeroblob(32)", []).unwrap();
    run(f.home.path()).unwrap();
    assert!(!file.exists());
    assert!(!orphan.exists());
    let missing = f.seed("codex", "employee", "missing-session", "generation", 0);
    run(f.home.path()).unwrap();
    assert!(!missing.exists());
}

#[tokio::test]
async fn queued_forget_fences_old_turns_until_gateway_cleanup() {
    let f = Fixture::new().await;
    let file = f.seed("codex", "employee", SESSION, &f.generation, 0);
    let old_revision = revision(f.home.path()).unwrap();
    // This is exactly the durable operation performed by an offline CLI.
    enqueue(f.home.path(), "session", &session_tag(SESSION)).unwrap();
    let store = NativeSessionStore::open(f.home.path()).unwrap();
    assert!(store.load("codex", "employee", SESSION, &f.generation).is_err());
    run(f.home.path()).unwrap();
    assert!(!file.exists());
    assert!(check_revision(&request_db(f.home.path()).unwrap(), old_revision).is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn deletion_refuses_symlinks_and_retries_without_touching_target() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new().await;
    let file = f.seed("codex", "employee", SESSION, &f.generation, 0);
    let outside = tempfile::tempdir().unwrap();
    let sentinel = outside.path().join("keep");
    std::fs::write(&sentinel, "user data").unwrap();
    let link = file.parent().unwrap().join("linked");
    symlink(outside.path(), &link).unwrap();
    assert!(remove_agent(f.home.path(), "employee").is_err());
    assert_eq!(std::fs::read(&sentinel).unwrap(), b"user data");
    assert!(run(f.home.path()).is_err());
    std::fs::remove_file(&link).unwrap();
    run(f.home.path()).unwrap();
    assert!(!file.parent().unwrap().exists());
    assert_eq!(std::fs::read(&sentinel).unwrap(), b"user data");
}
