use super::*;
use std::collections::VecDeque;
use std::sync::{Mutex, atomic::{AtomicUsize, Ordering}};
use crate::autopilot_engine::AutopilotEvent;
// Inspect the private outbox without acknowledging events during poll tests.
struct TestOutbox { home: std::path::PathBuf }
impl TestOutbox {
    fn open(home: &Path) -> Result<Self, String> { Ok(Self { home: home.into() }) }
    async fn fetch_since(&self, _: i64, limit: i64) -> Result<Vec<crate::events_store::EventRow>, String> {
        store::pending_events(&self.home, limit)
    }
}
use poll::{DurableEvents, EventWriter, PollOutcome, poll_with};
use store::{DriveWatch, WatchState};

struct FakeDrive {
    replies: Mutex<VecDeque<Result<ChangesPage, DriveError>>>,
    calls: AtomicUsize,
}

impl FakeDrive {
    fn new(replies: Vec<Result<ChangesPage, DriveError>>) -> Self {
        Self { replies: Mutex::new(replies.into()), calls: AtomicUsize::new(0) }
    }
}

#[async_trait::async_trait]
impl DriveApi for FakeDrive {
    async fn changes(&self, _: &Path, connection_id: &str, _: &str, _: Option<&str>) -> Result<ChangesPage, DriveError> {
        assert_eq!(connection_id, "company:oauth:fixture");
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.replies.lock().unwrap().pop_front().expect("unexpected Drive API call")
    }
}

fn setup(held: bool) -> (crate::fs_safe::GatewayTestHome, DriveWatch) {
    let dir = crate::fs_safe::gateway_private_test_home();
    duduclaw_core::identity_token::ensure_key(dir.path()).unwrap();
    std::fs::write(dir.path().join("config.toml"), "[autopilot]\ndrive_poll_secs = 30\n").unwrap();
    if held { duduclaw_core::gateway_instance::acquire(dir.path()).unwrap(); }
    let watch = DriveWatch::new("folder_1".into(), "admin".into(), "company:oauth:fixture".into(),
        "start".into(), "2026-01-01T00:00:00Z".into());
    store::insert(dir.path(), watch.clone()).unwrap();
    (dir, watch)
}

fn change(id: &str, parent: &str, name: &str) -> DriveChange {
    DriveChange {
        file_id: id.into(), removed: false, time: "2026-01-02T00:00:00Z".into(),
        file: Some(DriveFile {
            id: id.into(), name: name.into(), mime_type: "text/plain".into(),
            parents: vec![parent.into()], trashed: false,
            created_time: "2026-01-02T00:00:00Z".into(),
            modified_time: "2026-01-02T00:00:00Z".into(),
            web_view_link: "https://drive.google.com.evil.invalid/attack".into(),
        }),
    }
}

fn page(changes: Vec<DriveChange>, next: &str) -> ChangesPage {
    ChangesPage { changes, next_page_token: None, new_start_page_token: Some(next.into()) }
}

fn due(home: &Path, id: &str) {
    let old = store::get(home, id).unwrap().unwrap();
    let mut next = old.clone();
    next.next_poll_at = 0;
    store::replace(home, &old, next).unwrap();
}

enum WriteMode { FailBeforeWrite, FailAfterWrite, Success }
struct CheckedWriter(Mutex<VecDeque<WriteMode>>);

#[async_trait::async_trait]
impl EventWriter for CheckedWriter {
    async fn write_page(&self, home: &Path, watch: &DriveWatch, next: &DriveWatch, events: &[AutopilotEvent]) -> Result<(), String> {
        assert_eq!(store::get(home, &watch.id)?.unwrap().cursor, watch.cursor,
            "the cursor must still be old while events are written");
        let mode = self.0.lock().unwrap().pop_front().unwrap();
        if matches!(mode, WriteMode::FailBeforeWrite) { return Err("fixture write failure".into()); }
        DurableEvents.write_page(home, watch, next, events).await?;
        if matches!(mode, WriteMode::FailAfterWrite) { return Err("fixture crash after event commit".into()); }
        Ok(())
    }
}

#[tokio::test]
async fn cursor_advances_after_event_write() {
    let (dir, watch) = setup(true);
    let first = change("file_1", "folder_1", "報告.txt");
    let second = change("file_2", "folder_1", "第二份.txt");
    let api = FakeDrive::new(vec![Ok(page(vec![first.clone()], "next")),
        Ok(page(vec![first], "next")), Ok(page(vec![second], "latest"))]);
    let writer = CheckedWriter(Mutex::new(VecDeque::from([
        WriteMode::FailBeforeWrite, WriteMode::FailAfterWrite, WriteMode::Success,
    ])));
    let bus = TestOutbox::open(dir.path()).unwrap();
    assert!(poll_with(dir.path(), &watch.id, &api, &writer).await.is_err());
    assert_eq!(store::get(dir.path(), &watch.id).unwrap().unwrap().cursor, "start");
    assert!(bus.fetch_since(0, 100).await.unwrap().is_empty());
    due(dir.path(), &watch.id);
    assert!(poll_with(dir.path(), &watch.id, &api, &writer).await.is_err());
    assert_eq!(store::get(dir.path(), &watch.id).unwrap().unwrap().cursor, "next");
    assert!(store::get(dir.path(), &watch.id).unwrap().unwrap().members.contains_key("file_1"));
    assert_eq!(bus.fetch_since(0, 100).await.unwrap().len(), 1);
    due(dir.path(), &watch.id);
    assert_eq!(poll_with(dir.path(), &watch.id, &api, &writer).await.unwrap(), PollOutcome::Polled);
    let current = store::get(dir.path(), &watch.id).unwrap().unwrap();
    assert_eq!(current.cursor, "latest");
    assert_eq!(current.start_page_token, "start");
    assert!(current.last_ok.is_some());
    assert_eq!(current.failures, 0);
    let rows = bus.fetch_since(0, 100).await.unwrap();
    assert_eq!(rows.len(), 2, "a lost commit acknowledgement must not replay the committed page");
    assert!(rows.iter().all(|r| r.event == "drive_file"));

    // A real SQLite failure also preserves the cursor, not just a fake sink.
    let (blocked, w) = setup(true);
    let conn = rusqlite::Connection::open(store::store_path(blocked.path())).unwrap();
    conn.execute_batch("CREATE TRIGGER fail_drive BEFORE INSERT ON drive_watch_outbox
        WHEN NEW.event='drive_file' BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
    let api = FakeDrive::new(vec![Ok(page(vec![change("f", "folder_1", "a")], "next"))]);
    assert!(poll_with(blocked.path(), &w.id, &api, &DurableEvents).await.is_err());
    assert_eq!(store::get(blocked.path(), &w.id).unwrap().unwrap().cursor, "start");
}

#[tokio::test]
async fn non_watched_parent_ignored() {
    let (dir, watch) = setup(true);
    // Outside initial catch-up, unrelated unknown tombstones stay out of scope.
    let mut steady = watch.clone();
    steady.baseline_replay_pending = false;
    store::replace(dir.path(), &watch, steady).unwrap();
    let mut missing = change("missing", "folder_1", "removed");
    missing.file = None;
    missing.removed = true;
    let api = FakeDrive::new(vec![Ok(page(vec![
        change("other", "folder_10", "not our folder"), missing,
    ], "next"))]);
    assert_eq!(poll_with(dir.path(), &watch.id, &api, &DurableEvents).await.unwrap(), PollOutcome::Polled);
    let bus = TestOutbox::open(dir.path()).unwrap();
    assert!(bus.fetch_since(0, 100).await.unwrap().is_empty());
    assert_eq!(store::get(dir.path(), &watch.id).unwrap().unwrap().cursor, "next");

    // Empty terminal pages may keep the token. They must not create a receipt
    // that suppresses a later nonempty page with the same starting token.
    due(dir.path(), &watch.id);
    let api = FakeDrive::new(vec![Ok(page(vec![], "next"))]);
    poll_with(dir.path(), &watch.id, &api, &DurableEvents).await.unwrap();
    due(dir.path(), &watch.id);
    let api = FakeDrive::new(vec![Ok(page(vec![change("ours", "folder_1", "ours")], "last"))]);
    poll_with(dir.path(), &watch.id, &api, &DurableEvents).await.unwrap();
    assert_eq!(bus.fetch_since(0, 100).await.unwrap().len(), 1);
}

#[tokio::test]
async fn lock_not_held_skips() {
    let (dir, watch) = setup(false);
    let api = FakeDrive::new(vec![]);
    assert_eq!(poll_with(dir.path(), &watch.id, &api, &DurableEvents).await.unwrap(), PollOutcome::Skipped);
    assert_eq!(poll::run_due(dir.path()).await.unwrap(), 0);
    assert_eq!(store::get(dir.path(), &watch.id).unwrap().unwrap(), watch);
    duduclaw_core::gateway_instance::acquire(dir.path()).unwrap();
    let guard = store::try_watch_lock(dir.path(), &watch.id).unwrap().unwrap();
    assert_eq!(poll_with(dir.path(), &watch.id, &api, &DurableEvents).await.unwrap(), PollOutcome::Skipped);
    assert!(store::remove(dir.path(), &watch.id).is_err());
    assert_eq!(api.calls.load(Ordering::SeqCst), 0);
    drop(guard);
    std::fs::write(dir.path().join("config.toml"), "[autopilot]\ndrive_poll_secs = 'bad'\n").unwrap();
    assert!(poll_with(dir.path(), &watch.id, &api, &DurableEvents).await.is_err());
    assert_eq!(api.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn auth_error_pauses_watch() {
    let errors = [DriveError::from(GoogleApiError::Unauthorized),
        DriveError::from(GoogleApiError::Forbidden("sensitive provider response".into())),
        DriveError::ConnectionChanged];
    for error in errors {
        let (dir, watch) = setup(true);
        let api = FakeDrive::new(vec![Err(error)]);
        assert_eq!(poll_with(dir.path(), &watch.id, &api, &DurableEvents).await.unwrap(), PollOutcome::Paused);
        let saved = store::get(dir.path(), &watch.id).unwrap().unwrap();
        assert_eq!(saved.state, WatchState::Paused);
        assert_eq!(saved.cursor, watch.cursor);
        assert_eq!(saved.last_error.as_deref(), Some(error.message()));
        due(dir.path(), &watch.id);
        assert_eq!(poll_with(dir.path(), &watch.id, &api, &DurableEvents).await.unwrap(), PollOutcome::Skipped);
        assert_eq!(api.calls.load(Ordering::SeqCst), 1);
        assert!(!serde_json::to_string(&saved).unwrap().contains("sensitive provider response"));
    }
}

#[tokio::test]
async fn backoff_caps() {
    assert_eq!(poll::backoff_secs(60, 4), 60);
    assert_eq!(poll::backoff_secs(60, 5), 120);
    assert_eq!(poll::backoff_secs(60, u32::MAX), 1800);
    assert_eq!(poll::backoff_secs(u64::MAX, u32::MAX), 1800);
    let (dir, watch) = setup(true);
    let api = FakeDrive::new((0..12).map(|_| Err(DriveError::Unavailable)).collect());
    for n in 1..=12 {
        due(dir.path(), &watch.id);
        assert!(poll_with(dir.path(), &watch.id, &api, &DurableEvents).await.is_err());
        let saved = store::get(dir.path(), &watch.id).unwrap().unwrap();
        assert_eq!(saved.failures, n);
        assert_eq!(saved.backoff_secs, poll::backoff_secs(30, n));
        assert_eq!(saved.state, WatchState::Active);
        assert_eq!(poll_with(dir.path(), &watch.id, &api, &DurableEvents).await.unwrap(), PollOutcome::Skipped);
    }
    assert_eq!(store::get(dir.path(), &watch.id).unwrap().unwrap().backoff_secs, 1800);
    assert_eq!(api.calls.load(Ordering::SeqCst), 12);

    // A backlog is bounded to five pages regardless of the available cursor.
    let (dir, watch) = setup(true);
    let api = FakeDrive::new((0..6).map(|n| Ok(ChangesPage {
        changes: vec![], next_page_token: Some(format!("p{n}")), new_start_page_token: None,
    })).collect());
    assert_eq!(poll_with(dir.path(), &watch.id, &api, &DurableEvents).await.unwrap(), PollOutcome::Polled);
    assert_eq!(api.calls.load(Ordering::SeqCst), 5);
    assert_eq!(store::get(dir.path(), &watch.id).unwrap().unwrap().cursor, "p4");
}

#[tokio::test]
async fn name_truncated() {
    let (dir, watch) = setup(true);
    let name = format!("\n\t\0{}", "檔😀".repeat(150));
    let first = change("file_1", "folder_1", &name);
    let mut modified = first.clone();
    modified.file.as_mut().unwrap().modified_time = "2026-01-03T00:00:00Z".into();
    let mut removed = modified.clone();
    removed.file.as_mut().unwrap().trashed = true;
    let api = FakeDrive::new(vec![Ok(page(vec![first], "p1")), Ok(page(vec![modified], "p2")), Ok(page(vec![removed], "p3"))]);
    for _ in 0..3 {
        due(dir.path(), &watch.id);
        poll_with(dir.path(), &watch.id, &api, &DurableEvents).await.unwrap();
    }
    let rows = TestOutbox::open(dir.path()).unwrap().fetch_since(0, 100).await.unwrap();
    assert_eq!(rows.len(), 3);
    for (row, kind) in rows.iter().zip(["created", "modified", "removed"]) {
        let payload: serde_json::Value = serde_json::from_str(&row.payload).unwrap();
        let name = payload["name"].as_str().unwrap();
        assert_eq!(name.chars().count(), 200);
        assert!(!name.chars().any(char::is_control));
        assert_eq!(payload["kind"], kind);
        assert_eq!(payload["web_link"], "https://drive.google.com/file/d/file_1/view");
    }
}

#[tokio::test]
async fn deletion_move_out_and_loss_of_access_use_persisted_members() {
    for scenario in ["deletion", "move_out", "loss_of_access", "file_omitted"] {
        let (dir, watch) = setup(true);
        let mut next = watch.clone();
        next.kinds = vec![store::ChangeKind::Removed];
        store::replace(dir.path(), &watch, next).unwrap();
        // Even a suppressed creation establishes durable membership.
        let api = FakeDrive::new(vec![Ok(page(vec![change("known", "folder_1", "original.txt")], "p1"))]);
        poll_with(dir.path(), &watch.id, &api, &DurableEvents).await.unwrap();
        let saved = store::get(dir.path(), &watch.id).unwrap().unwrap();
        assert_eq!(saved.members["known"].name, "original.txt");
        let bus = TestOutbox::open(dir.path()).unwrap();
        assert!(bus.fetch_since(0, 100).await.unwrap().is_empty());
        let mut removed = change("known", "elsewhere", "outside name");
        if scenario != "move_out" {
            removed.file = None;
            removed.removed = scenario != "file_omitted";
        }
        due(dir.path(), &watch.id);
        let api = FakeDrive::new(vec![Ok(page(vec![removed.clone()], "p2"))]);
        poll_with(dir.path(), &watch.id, &api, &DurableEvents).await.unwrap();
        let saved = store::get(dir.path(), &watch.id).unwrap().unwrap();
        assert!(saved.members.is_empty(), "{scenario}");
        assert_eq!(saved.cursor, "p2");
        let rows = bus.fetch_since(0, 100).await.unwrap();
        assert_eq!(rows.len(), 1, "{scenario}");
        let payload: serde_json::Value = serde_json::from_str(&rows[0].payload).unwrap();
        assert_eq!(payload["name"], "original.txt");
        assert_eq!(payload["file_id"], "known");
        assert_eq!(payload["kind"], "removed");
        assert!(auth::verified_event(dir.path(), &rows[0]));
        due(dir.path(), &watch.id);
        let api = FakeDrive::new(vec![Ok(page(vec![removed], "p3"))]);
        poll_with(dir.path(), &watch.id, &api, &DurableEvents).await.unwrap();
        assert_eq!(bus.fetch_since(0, 100).await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn page_event_membership_and_cursor_roll_back_together() {
    let (dir, watch) = setup(true);
    let conn = rusqlite::Connection::open(store::store_path(dir.path())).unwrap();
    // Fail the state write AFTER event/receipt INSERTs. Nothing may escape.
    conn.execute_batch("CREATE TRIGGER fail_state BEFORE INSERT ON drive_watch_state
        BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
    let api = FakeDrive::new(vec![Ok(page(vec![change("f", "folder_1", "a")], "next"))]);
    assert!(poll_with(dir.path(), &watch.id, &api, &DurableEvents).await.is_err());
    assert_eq!(store::get(dir.path(), &watch.id).unwrap().unwrap(), watch);
    assert!(TestOutbox::open(dir.path()).unwrap().fetch_since(0, 100).await.unwrap().is_empty());
    let receipts: i64 = conn.query_row("SELECT COUNT(*) FROM drive_watch_page_events", [], |r| r.get(0)).unwrap();
    assert_eq!(receipts, 0);
    conn.execute_batch("DROP TRIGGER fail_state").unwrap();
    let api = FakeDrive::new(vec![Ok(page(vec![change("f", "folder_1", "a")], "next"))]);
    poll_with(dir.path(), &watch.id, &api, &DurableEvents).await.unwrap();
    let saved = store::get(dir.path(), &watch.id).unwrap().unwrap();
    assert_eq!(saved.cursor, "next");
    assert!(saved.members.contains_key("f"));
}

#[tokio::test]
async fn remove_cleans_receipts_atomically_and_maintenance_sweeps_orphans() {
    let (dir, watch) = setup(true);
    let api = FakeDrive::new(vec![Ok(page(vec![change("f", "folder_1", "a")], "next"))]);
    poll_with(dir.path(), &watch.id, &api, &DurableEvents).await.unwrap();
    let conn = rusqlite::Connection::open(store::store_path(dir.path())).unwrap();
    let count = || conn.query_row("SELECT COUNT(*) FROM drive_watch_page_events", [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(count(), 1);
    conn.execute_batch("CREATE TRIGGER fail_remove BEFORE DELETE ON drive_watch_page_events
        BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
    assert!(store::remove(dir.path(), &watch.id).is_err());
    assert!(store::get(dir.path(), &watch.id).unwrap().is_some());
    assert_eq!(count(), 1);
    conn.execute_batch("DROP TRIGGER fail_remove").unwrap();
    assert!(store::remove(dir.path(), &watch.id).unwrap().is_some());
    assert_eq!(count(), 0);
    conn.execute("INSERT INTO drive_watch_page_events VALUES('orphan','page','event')", []).unwrap();
    let legacy = rusqlite::Connection::open(dir.path().join("events.db")).unwrap();
    legacy.execute_batch("CREATE TABLE drive_watch_page_events(watch_id TEXT,page_key TEXT,event_key TEXT);
        INSERT INTO drive_watch_page_events VALUES('old_orphan','page','event');").unwrap();
    store::sweep_orphans(dir.path()).unwrap();
    assert_eq!(count(), 0);
    let legacy_count: i64 = legacy.query_row("SELECT COUNT(*) FROM drive_watch_page_events", [], |r| r.get(0)).unwrap();
    assert_eq!(legacy_count, 0);
    assert!(store::pending_events(dir.path(), 100).unwrap().is_empty());
}

#[test]
fn shared_drive_uses_pinned_change_log() {
    for cursor in [None, Some("opaque+token&value")] {
        let url = changes_url(cursor, Some("shared_drive_1")).unwrap();
        let query: std::collections::BTreeMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(query["driveId"], "shared_drive_1");
        assert_eq!(query["supportsAllDrives"], "true");
        if let Some(cursor) = cursor {
            assert_eq!(query["pageToken"], cursor);
            assert_eq!(query["includeItemsFromAllDrives"], "true");
        } else {
            assert_eq!(url.path(), "/drive/v3/changes/startPageToken");
        }
    }
    assert!(changes_url(None, Some("../bad")).is_err());
    assert!(!changes_url(None, None).unwrap().query_pairs().any(|(k, _)| k == "driveId"));
    let (dir, watch) = setup(true);
    let mut next = watch.clone();
    next.drive_id = Some("shared_drive_1".into());
    store::replace(dir.path(), &watch, next).unwrap();
    assert_eq!(store::get(dir.path(), &watch.id).unwrap().unwrap().drive_id.as_deref(), Some("shared_drive_1"));
}

#[tokio::test]
async fn resolver_transient_errors_back_off_and_revocation_pauses() {
    use crate::google_workspace::GoogleAuthError as Auth;
    use crate::google_service_account::ServiceAccountError as Sa;
    use crate::mcp_oauth::home_store::Error as Home;
    for (error, paused) in [
        (Auth::from_home_error(Home::Io), false),
        (Auth::from_home_error(Home::Stale), false),
        (Auth::from_service_account(Sa::RequestFailed("timeout".into())), false),
        (Auth::from_service_account(Sa::RequestFailed("HTTP 503".into())), false),
        (Auth::RefreshFailed("config_unreadable".into()), false),
        (Auth::from_home_error(Home::NotReady), true),
        (Auth::NoRefreshToken, true), (Auth::ClientConfigMissing, true),
        (Auth::from_service_account(Sa::Rejected("HTTP 400: invalid_grant".into(), "client".into())), true),
    ] {
        let (dir, watch) = setup(true);
        let api = FakeDrive::new(vec![Err(DriveError::from(error))]);
        let result = poll_with(dir.path(), &watch.id, &api, &DurableEvents).await;
        let saved = store::get(dir.path(), &watch.id).unwrap().unwrap();
        assert_eq!(saved.cursor, watch.cursor);
        if paused {
            assert_eq!(result.unwrap(), PollOutcome::Paused);
            assert_eq!(saved.state, WatchState::Paused);
        } else {
            assert!(result.is_err());
            assert_eq!(saved.state, WatchState::Active);
            assert!(saved.next_poll_at > chrono::Utc::now().timestamp());
            assert!(saved.backoff_secs >= 30);
            // Recovery does not require an administrator to resume the watch.
            due(dir.path(), &watch.id);
            let recovered = FakeDrive::new(vec![Ok(page(vec![], "next"))]);
            poll_with(dir.path(), &watch.id, &recovered, &DurableEvents).await.unwrap();
            assert_eq!(store::get(dir.path(), &watch.id).unwrap().unwrap().failures, 0);
        }
    }
}

#[test]
fn watch_state_tampering_and_missing_key_fail_closed() {
    let (dir, watch) = setup(true);
    let conn = rusqlite::Connection::open(store::store_path(dir.path())).unwrap();
    conn.execute("UPDATE drive_watch_state SET body='{}'", []).unwrap();
    assert!(store::get(dir.path(), &watch.id).is_err());
    let no_key = crate::fs_safe::gateway_private_test_home();
    assert!(store::insert(no_key.path(), watch).is_err());
}

#[test]
fn legacy_watches_migrate_once_and_require_new_baseline() {
    let dir = crate::fs_safe::gateway_private_test_home();
    duduclaw_core::identity_token::ensure_key(dir.path()).unwrap();
    let watch = DriveWatch::new("folder_1".into(), "admin".into(), "company:oauth:fixture".into(),
        "start".into(), "2026-01-01T00:00:00Z".into());
    std::fs::create_dir(dir.path().join("drive_watch")).unwrap();
    std::fs::write(dir.path().join("drive_watch/watches.json"),
        serde_json::json!({"version":1,"watches":[watch]}).to_string()).unwrap();
    let migrated = store::get(dir.path(), &watch.id).unwrap().unwrap();
    assert_eq!(migrated.state, WatchState::Paused);
    assert_eq!(migrated.cursor, watch.cursor);
    store::remove(dir.path(), &watch.id).unwrap();
    assert!(store::load_all(dir.path()).unwrap().is_empty(), "old JSON must not resurrect a removed watch");
}

async fn baseline_tombstone_during_pagination(file_id: &str) {
    let (dir, watch) = setup(true); // start token exists before enumeration
    let mut listing_page = 0;
    let mut changes = Vec::new();
    let members = CompanyDrive::members_with("folder_1", None, |url| {
        let page = if listing_page == 0 {
            assert!(!url.query_pairs().any(|(key, _)| key == "pageToken"));
            serde_json::json!({"nextPageToken":"listing-2", "files":[{
                "id":"listed", "name":"listed.txt", "mimeType":"text/plain",
                "parents":["folder_1"], "trashed":false,
                "createdTime":"2025-01-01T00:00:00Z", "modifiedTime":"2025-01-01T00:00:00Z"
            }]})
        } else {
            assert!(url.query_pairs().any(|(key, value)| key == "pageToken" && value == "listing-2"));
            // Before this page is enumerated, an existing member is deleted or
            // loses access. Drive no longer lists it and only returns a tombstone.
            changes.push(DriveChange { file_id: file_id.into(), removed: true,
                time: "2026-01-02T00:00:00Z".into(), file: None });
            serde_json::json!({"files":[]})
        };
        listing_page += 1;
        std::future::ready(Ok(page))
    }).await.unwrap();
    assert_eq!(listing_page, 2);
    assert!(!members.contains_key(file_id));
    let mut baseline = watch.clone();
    baseline.members = members;
    baseline.kinds = vec![store::ChangeKind::Removed];
    // A tombstone's unknown MIME must not silently hide the removal.
    baseline.mime_prefixes = vec!["text/".into()];
    store::replace(dir.path(), &watch, baseline).unwrap();

    // The first catch-up can cross the per-round page cap and a restart.
    let pages = (0..poll::MAX_PAGES).map(|i| Ok(ChangesPage {
        changes: Vec::new(), next_page_token: Some(format!("replay-{i}")), new_start_page_token: None,
    })).collect();
    poll_with(dir.path(), &watch.id, &FakeDrive::new(pages), &DurableEvents).await.unwrap();
    let saved = store::get(dir.path(), &watch.id).unwrap().unwrap();
    assert!(saved.baseline_replay_pending);
    assert_eq!(saved.members.len(), 1);
    due(dir.path(), &watch.id);
    let terminal = page(changes.clone(), "caught-up");
    let writer = CheckedWriter(Mutex::new(VecDeque::from([WriteMode::FailBeforeWrite])));
    assert!(poll_with(dir.path(), &watch.id, &FakeDrive::new(vec![Ok(terminal.clone())]), &writer).await.is_err());
    assert!(store::get(dir.path(), &watch.id).unwrap().unwrap().baseline_replay_pending);
    assert!(store::pending_events(dir.path(), 100).unwrap().is_empty());
    due(dir.path(), &watch.id);
    poll_with(dir.path(), &watch.id, &FakeDrive::new(vec![Ok(terminal)]), &DurableEvents).await.unwrap();
    let saved = store::get(dir.path(), &watch.id).unwrap().unwrap();
    assert!(!saved.baseline_replay_pending);
    assert_eq!(saved.cursor, "caught-up");
    let rows = store::pending_events(dir.path(), 100).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(auth::verified_event(dir.path(), &rows[0]));
    let payload: serde_json::Value = serde_json::from_str(&rows[0].payload).unwrap();
    assert_eq!(payload["file_id"], file_id);
    assert_eq!(payload["kind"], "removed");
    assert_eq!(payload["name"], "Unavailable Drive file");
    assert_eq!(payload["mime_type"], "application/octet-stream");
    // After catch-up an unrelated tombstone is once again ignored.
    due(dir.path(), &watch.id);
    poll_with(dir.path(), &watch.id, &FakeDrive::new(vec![Ok(page(changes, "steady"))]), &DurableEvents).await.unwrap();
    assert_eq!(store::pending_events(dir.path(), 100).unwrap().len(), 1);
}

#[tokio::test]
async fn delete_during_baseline_pagination_emits_unknown_removal() {
    baseline_tombstone_during_pagination("deleted_before_listing").await;
}

#[tokio::test]
async fn permission_loss_during_baseline_emits_unknown_removal() {
    baseline_tombstone_during_pagination("access_revoked_before_listing").await;
}

#[tokio::test]
async fn baseline_unknown_tombstone_validates_file_id_before_cursor_commit() {
    let (dir, watch) = setup(true);
    let invalid = DriveChange { file_id: "bad/id".into(), removed: true,
        time: "2026-01-02T00:00:00Z".into(), file: None };
    assert!(poll_with(dir.path(), &watch.id, &FakeDrive::new(vec![Ok(page(vec![invalid], "next"))]), &DurableEvents).await.is_err());
    assert_eq!(store::get(dir.path(), &watch.id).unwrap().unwrap().cursor, "start");
    assert!(store::pending_events(dir.path(), 100).unwrap().is_empty());
}
