//! Bounded, single-gateway polling. Page writes are atomic/idempotent; the
//! watch cursor and creation bookkeeping are committed only after the page.
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::autopilot_engine::AutopilotEvent;
use super::{ChangesPage, CompanyDrive, DriveApi, DriveError, clean_name, store};
use store::{ChangeKind, DriveWatch, WatchState};

pub const MAX_PAGES: usize = 5;
pub const MAX_BACKOFF_SECS: u64 = 1800;
pub const DEFAULT_POLL_SECS: u64 = 60;
const EVENT_WRITE_ERROR: &str = "無法儲存雲端硬碟事件，未更新監看進度";

/// Missing config/unreadable config/invalid types disable the round. An absent
/// key inside a readable config is the documented 60-second default.
pub fn poll_secs(home: &Path) -> Result<u64, String> {
    let raw = std::fs::read_to_string(home.join("config.toml")).map_err(|_| "cannot read Drive poll config")?;
    let config: toml::Table = raw.parse().map_err(|_| "invalid Drive poll config")?;
    let Some(autopilot) = config.get("autopilot") else { return Ok(DEFAULT_POLL_SECS); };
    let table = autopilot.as_table().ok_or("invalid autopilot config")?;
    match table.get("drive_poll_secs") {
        None => Ok(DEFAULT_POLL_SECS),
        Some(value) => {
            let value = value.as_integer().filter(|n| *n >= 0).ok_or("invalid Drive poll interval")?;
            Ok((value as u64).max(30))
        }
    }
}

pub fn backoff_secs(interval: u64, failures: u32) -> u64 {
    let interval = interval.clamp(30, MAX_BACKOFF_SECS);
    // Four ordinary retries; the fifth consecutive error begins backoff.
    let exponent = failures.saturating_sub(4).min(16);
    interval.saturating_mul(1u64 << exponent).min(MAX_BACKOFF_SECS)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PollOutcome { Skipped, Polled, Paused }

#[async_trait::async_trait]
pub(super) trait EventWriter: Send + Sync {
    async fn write_page(&self, home: &Path, watch: &DriveWatch, events: &[AutopilotEvent]) -> Result<(), String>;
}

pub(super) struct DurableEvents;

#[async_trait::async_trait]
impl EventWriter for DurableEvents {
    async fn write_page(&self, home: &Path, watch: &DriveWatch, events: &[AutopilotEvent]) -> Result<(), String> {
        use sha2::{Digest, Sha256};
        let page_key = format!("{:x}", Sha256::digest(watch.cursor.as_bytes()));
        let payloads: Vec<String> = events.iter().map(|event| {
            serde_json::Value::Object(event.to_fields()).to_string()
        }).collect();
        crate::events_store::EventBusStore::open(home)?
            .append_drive_page(&watch.id, &page_key, &payloads).await
    }
}

fn prepare_page(watch: &DriveWatch, page: &ChangesPage) -> Result<(DriveWatch, Vec<AutopilotEvent>), DriveError> {
    if page.changes.len() > 100 { return Err(DriveError::InvalidResponse); }
    let cursor = page.next_page_token.as_ref().or(page.new_start_page_token.as_ref())
        .filter(|s| store::valid_cursor(s)).ok_or(DriveError::InvalidResponse)?;
    // An empty terminal page may reuse its token. A nonempty page cannot:
    // otherwise idempotency would hide later changes under that same token.
    if cursor == &watch.cursor && (page.next_page_token.is_some() || !page.changes.is_empty()) {
        return Err(DriveError::InvalidResponse);
    }
    let started = chrono::DateTime::parse_from_rfc3339(&watch.created_at).map_err(|_| DriveError::InvalidResponse)?;
    let mut next = watch.clone();
    let mut events = Vec::new();
    for change in &page.changes {
        // Removed/inaccessible files can omit file/parents. Never infer that
        // such a change belongs to this folder from an account-wide feed.
        let Some(file) = &change.file else { continue; };
        if !file.parents.iter().any(|parent| parent == &watch.folder_id) { continue; }
        if !store::valid_id(&file.id) || change.file_id != file.id
            || file.mime_type.is_empty() || file.mime_type.len() > 256
            || !file.mime_type.is_ascii() || file.mime_type.chars().any(char::is_control)
            || chrono::DateTime::parse_from_rfc3339(&change.time).is_err()
            || chrono::DateTime::parse_from_rfc3339(&file.modified_time).is_err() {
            return Err(DriveError::InvalidResponse);
        }
        let created = chrono::DateTime::parse_from_rfc3339(&file.created_time).map_err(|_| DriveError::InvalidResponse)?;
        let new_file = created >= started && !next.observed_new_files.contains(&file.id);
        // Persist even when kinds/MIME suppress this event, so a later update
        // is not incorrectly reported as another creation.
        if new_file {
            if next.observed_new_files.len() >= store::MAX_NEW_FILES { return Err(DriveError::Capacity); }
            next.observed_new_files.insert(file.id.clone());
        }
        let kind = if change.removed || file.trashed { ChangeKind::Removed }
            else if new_file { ChangeKind::Created } else { ChangeKind::Modified };
        if !watch.kinds.contains(&kind) { continue; }
        // This is the explicitly configured MIME prefix filter, not an
        // identity, origin, authorization, or routing substring decision.
        if !watch.mime_prefixes.is_empty()
            && !watch.mime_prefixes.iter().any(|prefix| file.mime_type.starts_with(prefix)) { continue; }
        // Do not let a provider field inject arbitrary URLs into notifications.
        // The canonical link uses only a validated Drive file id.
        events.push(AutopilotEvent::DriveFileEvent {
            watch_id: watch.id.clone(), file_id: file.id.clone(), name: clean_name(&file.name),
            mime_type: file.mime_type.clone(), kind: kind.as_str().into(),
            modified_time: file.modified_time.clone(),
            web_link: format!("https://drive.google.com/file/d/{}/view", file.id),
        });
    }
    next.cursor = cursor.clone();
    Ok((next, events))
}

fn note_failure(home: &Path, watch: &DriveWatch, interval: u64, error: Option<DriveError>) -> Result<PollOutcome, String> {
    let mut next = watch.clone();
    next.failures = next.failures.saturating_add(1);
    next.backoff_secs = backoff_secs(interval, next.failures);
    next.next_poll_at = chrono::Utc::now().timestamp().saturating_add(interval.max(next.backoff_secs) as i64);
    next.last_error = Some(error.map_or(EVENT_WRITE_ERROR, DriveError::message).into());
    if error.is_some_and(DriveError::pauses) { next.state = WatchState::Paused; }
    let paused = next.state == WatchState::Paused;
    store::replace(home, watch, next)?;
    if paused { Ok(PollOutcome::Paused) } else { Err(error.map_or(EVENT_WRITE_ERROR, DriveError::message).into()) }
}

pub async fn poll_once(home: &Path, watch_id: &str) -> Result<PollOutcome, String> {
    poll_with(home, watch_id, &CompanyDrive, &DurableEvents).await
}

pub(super) async fn poll_with(home: &Path, watch_id: &str, api: &dyn DriveApi, writer: &dyn EventWriter) -> Result<PollOutcome, String> {
    if !duduclaw_core::gateway_instance::held(home) { return Ok(PollOutcome::Skipped); }
    let interval = poll_secs(home)?;
    let Some(_lock) = store::try_watch_lock(home, watch_id)? else { return Ok(PollOutcome::Skipped); };
    let Some(mut watch) = store::get(home, watch_id)? else { return Ok(PollOutcome::Skipped); };
    if watch.state != WatchState::Active || watch.next_poll_at > chrono::Utc::now().timestamp() {
        return Ok(PollOutcome::Skipped);
    }
    for _ in 0..MAX_PAGES {
        if !duduclaw_core::gateway_instance::held(home) { return Ok(PollOutcome::Skipped); }
        let page = match api.changes(home, &watch.connection_id, &watch.cursor).await {
            Ok(page) => page,
            Err(error) => return note_failure(home, &watch, interval, Some(error)),
        };
        let (mut next, events) = match prepare_page(&watch, &page) {
            Ok(result) => result,
            Err(error) => return note_failure(home, &watch, interval, Some(error)),
        };
        if !duduclaw_core::gateway_instance::held(home) { return Ok(PollOutcome::Skipped); }
        if writer.write_page(home, &watch, &events).await.is_err() {
            return note_failure(home, &watch, interval, None);
        }
        // A store failure leaves the old cursor. The events.db receipts
        // then suppress duplicate events when that page is retried.
        next.last_ok = Some(chrono::Utc::now().to_rfc3339());
        next.last_error = None;
        next.failures = 0;
        next.backoff_secs = 0;
        next.next_poll_at = chrono::Utc::now().timestamp().saturating_add(interval as i64);
        store::replace(home, &watch, next.clone())?;
        watch = next;
        if page.next_page_token.is_none() { break; }
    }
    Ok(PollOutcome::Polled)
}

/// Scheduling state is durable (`next_poll_at`, failures, backoff). Restarting
/// the gateway cannot reset an upstream error storm to its first retry.
pub async fn run_due(home: &Path) -> Result<usize, String> {
    if !duduclaw_core::gateway_instance::held(home) { return Ok(0); }
    poll_secs(home)?;
    let mut ran = 0;
    for watch in store::load_all(home)? {
        if watch.state != WatchState::Active || watch.next_poll_at > chrono::Utc::now().timestamp() { continue; }
        match poll_once(home, &watch.id).await {
            Ok(PollOutcome::Skipped) => {},
            Ok(_) => ran += 1,
            Err(_) => {
                ran += 1;
                // Error bodies and cursor/token material never enter logs.
                tracing::warn!("Drive watch poll deferred; inspect watch status");
            }
        }
    }
    Ok(ran)
}

pub fn spawn_poll_loop(home: PathBuf, ready: tokio::sync::oneshot::Receiver<()>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if ready.await.is_err() { return; }
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if !duduclaw_core::gateway_instance::held(&home) || !store::store_path(&home).exists() { continue; }
            if run_due(&home).await.is_err() {
                tracing::warn!("Drive watch polling unavailable; check configuration and watch store");
                tokio::time::sleep(Duration::from_secs(DEFAULT_POLL_SECS)).await;
            }
        }
    })
}
