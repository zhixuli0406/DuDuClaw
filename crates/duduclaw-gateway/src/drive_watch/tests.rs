use super::*;
use std::collections::VecDeque;
use std::sync::{Mutex, atomic::{AtomicUsize, Ordering}};
use crate::autopilot_engine::AutopilotEvent;
use crate::events_store::EventBusStore;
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
    async fn changes(&self, _: &Path, connection_id: &str, _: &str) -> Result<ChangesPage, DriveError> {
        assert_eq!(connection_id, "company:oauth:fixture");
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.replies.lock().unwrap().pop_front().expect("unexpected Drive API call")
    }
}

fn setup(held: bool) -> (crate::fs_safe::GatewayTestHome, DriveWatch) {
    let dir = crate::fs_safe::gateway_private_test_home();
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
    async fn write_page(&self, home: &Path, watch: &DriveWatch, events: &[AutopilotEvent]) -> Result<(), String> {
        assert_eq!(store::get(home, &watch.id)?.unwrap().cursor, watch.cursor,
            "the cursor must still be old while events are written");
        let mode = self.0.lock().unwrap().pop_front().unwrap();
        if matches!(mode, WriteMode::FailBeforeWrite) { return Err("fixture write failure".into()); }
        DurableEvents.write_page(home, watch, events).await?;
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
        Ok(page(vec![first.clone()], "next")), Ok(page(vec![first, second], "latest"))]);
    let writer = CheckedWriter(Mutex::new(VecDeque::from([
        WriteMode::FailBeforeWrite, WriteMode::FailAfterWrite, WriteMode::Success,
    ])));
    let bus = EventBusStore::open(dir.path()).unwrap();
    assert!(poll_with(dir.path(), &watch.id, &api, &writer).await.is_err());
    assert_eq!(store::get(dir.path(), &watch.id).unwrap().unwrap().cursor, "start");
    assert!(bus.fetch_since(0, 100).await.unwrap().is_empty());
    due(dir.path(), &watch.id);
    assert!(poll_with(dir.path(), &watch.id, &api, &writer).await.is_err());
    assert_eq!(store::get(dir.path(), &watch.id).unwrap().unwrap().cursor, "start");
    assert_eq!(bus.fetch_since(0, 100).await.unwrap().len(), 1);
    due(dir.path(), &watch.id);
    assert_eq!(poll_with(dir.path(), &watch.id, &api, &writer).await.unwrap(), PollOutcome::Polled);
    let current = store::get(dir.path(), &watch.id).unwrap().unwrap();
    assert_eq!(current.cursor, "latest");
    assert_eq!(current.start_page_token, "start");
    assert!(current.last_ok.is_some());
    assert_eq!(current.failures, 0);
    let rows = bus.fetch_since(0, 100).await.unwrap();
    assert_eq!(rows.len(), 2, "replay must deduplicate old events but retain new changes on the page");
    assert!(rows.iter().all(|r| r.event == "drive_file"));

    // A real SQLite failure also preserves the cursor, not just a fake sink.
    let (blocked, w) = setup(true);
    std::fs::create_dir(blocked.path().join("events.db")).unwrap();
    let api = FakeDrive::new(vec![Ok(page(vec![change("f", "folder_1", "a")], "next"))]);
    assert!(poll_with(blocked.path(), &w.id, &api, &DurableEvents).await.is_err());
    assert_eq!(store::get(blocked.path(), &w.id).unwrap().unwrap().cursor, "start");
}

#[tokio::test]
async fn non_watched_parent_ignored() {
    let (dir, watch) = setup(true);
    let mut missing = change("missing", "folder_1", "removed");
    missing.file = None;
    missing.removed = true;
    let api = FakeDrive::new(vec![Ok(page(vec![
        change("other", "folder_10", "not our folder"), missing,
    ], "next"))]);
    assert_eq!(poll_with(dir.path(), &watch.id, &api, &DurableEvents).await.unwrap(), PollOutcome::Polled);
    let bus = EventBusStore::open(dir.path()).unwrap();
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
        assert!(!std::fs::read_to_string(store::store_path(dir.path())).unwrap().contains("sensitive provider response"));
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
    let rows = EventBusStore::open(dir.path()).unwrap().fetch_since(0, 100).await.unwrap();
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
