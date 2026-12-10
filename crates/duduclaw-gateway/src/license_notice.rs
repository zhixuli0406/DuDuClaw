//! Admin notices for license binding, grace and rebind (RM235-P7).
//!
//! Bodies never include a fingerprint, subscription id, UUID or hostname.
//! Dedupe state is `<home>/license_notice_state.json`: only the process that
//! holds `gateway.lock` writes it, on a blocking thread under
//! `with_file_lock_timeout` (about 2 seconds). A timeout skips this reminder
//! and does not record the dedupe key. The write itself uses a unique temp
//! file, fsync and rename. Subscription ids are stored as the first 16 hex
//! characters of SHA-256. An unreadable, non-regular or oversized file is
//! treated as empty so a notice is repeated rather than dropped.
//!
//! The sidecar `<path>.lock` is opened by `with_file_lock_timeout`. That
//! helper follows symlinks (`OpenOptions::open` has no no-follow flag), so a
//! symlink planted at the lock path is followed. The state file is not:
//! on Unix `read_state` opens it with `O_NOFOLLOW | O_NONBLOCK` and then
//! checks the opened handle. A failed open, or a handle that is not a
//! regular file, is an empty state.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::license_runtime::{RebindState, recoverable_warning};

const STATE_FILE: &str = "license_notice_state.json";
const MAX_STATE_BYTES: u64 = 64 * 1024;
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
const NO_BUTTON_HINT: &str = "這則通知不需要按鈕操作；請打開儀表板的授權頁查看。";

/// What the license runtime observed. `proposed_fingerprint` is set only for
/// a recovery rebind request; the notice stores at most its first 8 characters
/// and never puts them in the body.
#[derive(Clone, Copy)]
pub(crate) struct NoticeInput<'a> {
    pub subscription_id: &'a str,
    pub warning: Option<&'static str>,
    pub rebind_state: Option<RebindState>,
    pub proposed_fingerprint: Option<&'a str>,
    pub grace_days_remaining: Option<i64>,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct NoticeFile {
    #[serde(default)]
    subs: BTreeMap<String, SubNotice>,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct SubNotice {
    #[serde(default)]
    keys: BTreeSet<String>,
    /// Set when a recoverable downgrade was observed. Cleared, along with
    /// every key, once a later observation is not a downgrade.
    #[serde(default)]
    down: bool,
}

/// Record new notices and push them to linked admins.
///
/// Returns the bodies handed to `notify_push` this call (empty when the
/// gateway lock is not held, the subscription id is empty, no admin has a
/// verified channel, the state lock times out, or every event was already
/// recorded). A pass with no verified channel still applies recovery and
/// grace-key removals under the state lock, and does not insert dedupe keys.
/// Quiet hours are applied by `notify_push` from
/// `DecisionSource::LicenseNotice`'s confirm level.
pub(crate) async fn observe(home: &Path, input: NoticeInput<'_>) -> Vec<String> {
    if !duduclaw_core::gateway_instance::held(home) || input.subscription_id.is_empty() {
        return Vec::new();
    }
    let hash = subscription_hash(input.subscription_id);
    let downgrade = input.warning.is_some_and(recoverable_warning);
    let grace_days_remaining = input.grace_days_remaining;
    let events = classify(&input);
    let path = home.join(STATE_FILE);
    let home_for_links = home.to_path_buf();
    // `admin_links` opens `users.db`. It runs in this blocking task, and only
    // when a new dedupe key would be pushed.
    let outcome = match tokio::task::spawn_blocking(move || {
        record_under_lock(
            &path,
            &home_for_links,
            &hash,
            &events,
            downgrade,
            grace_days_remaining,
        )
    })
    .await
    {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(err)) => {
            if err.kind() == std::io::ErrorKind::TimedOut {
                tracing::warn!(
                    kind = %err.kind(),
                    "license notice lock timed out; skipping this reminder"
                );
            } else {
                tracing::warn!(
                    kind = %err.kind(),
                    "license notice state could not be updated"
                );
            }
            return Vec::new();
        }
        Err(_) => {
            tracing::warn!("license notice state update task failed; skipping this reminder");
            return Vec::new();
        }
    };
    let (bodies, targets) = outcome;
    if !bodies.is_empty() {
        push_admins(home, &bodies, &targets).await;
    }
    bodies
}

fn record_under_lock(
    path: &Path,
    home: &Path,
    hash: &str,
    events: &[(String, String)],
    downgrade: bool,
    grace_days_remaining: Option<i64>,
) -> std::io::Result<(Vec<String>, Vec<(String, String)>)> {
    duduclaw_core::with_file_lock_timeout(path, LOCK_WAIT, || {
        record(path, home, hash, events, downgrade, grace_days_remaining)
    })
}

fn classify(input: &NoticeInput<'_>) -> Vec<(String, String)> {
    let mut events = Vec::new();
    if let Some(detail) = input.warning.and_then(downgrade_detail) {
        events.push((input.warning.unwrap_or("").to_string(), compose(detail)));
    }
    if let Some(proposed) = input.proposed_fingerprint {
        // The prefix is the first 8 characters of the proposed fingerprint.
        // Current strong fingerprints all start with the format tag
        // `macos-uuid-v2:`, so those 8 characters are `macos-uu`. The dedupe
        // key is then effectively once per subscription, not once per
        // proposed machine. A legacy hash still varies in those 8 hex digits.
        let prefix = duduclaw_core::plain_line(proposed, 8);
        if !prefix.is_empty() {
            events.push((
                format!("rebind_requested:{prefix}"),
                compose("已自動向原廠送出換綁申請。核准後會自動恢復，不需要重新匯入授權。"),
            ));
        }
    }
    if let Some(key) = input.rebind_state.and_then(RebindState::notice_key) {
        let detail = if key == "nfr_reissue_required" {
            "NFR 測試授權需要原廠重新發放，請聯絡原廠。"
        } else {
            "換綁申請已被拒絕、過期或關閉，請聯絡經銷商。"
        };
        events.push((key.to_string(), compose(detail)));
    }
    // A downgrade already says the commercial license is gone. Calendar
    // expiry (`expired`) is not the offline-grace countdown, so it must not
    // carry the grace text either. The countdown is only for a license that
    // is still entitled. Day 0 is still entitled; the downgrade is a later
    // observation. `grace:1` covers that day and the day before it.
    if grace_notice_allowed(input.warning) {
        if let Some(days) = input.grace_days_remaining {
            if (2..=7).contains(&days) {
                events.push((
                    "grace:7".to_string(),
                    compose(&format!(
                        "授權離線寬限剩 {days} 天，之後會降為免費版。請檢查網路或聯絡經銷商。"
                    )),
                ));
            } else if (0..=1).contains(&days) {
                events.push((
                    "grace:1".to_string(),
                    compose(&format!(
                        "授權離線寬限剩 {days} 天，之後會降為免費版。請檢查網路或聯絡經銷商。"
                    )),
                ));
            }
        }
    }
    events
}

fn grace_notice_allowed(warning: Option<&'static str>) -> bool {
    match warning {
        Some("expired") => false,
        Some(reason) if recoverable_warning(reason) => false,
        _ => true,
    }
}

fn downgrade_detail(reason: &str) -> Option<&'static str> {
    match reason {
        "machine_mismatch" => Some(
            "授權已降為免費版：這台電腦與授權的機器綁定不符。請到儀表板的授權頁查看，或聯絡經銷商。",
        ),
        "weak_binding" => {
            Some("授權已降為免費版：目前的機器綁定強度不足。請到儀表板的授權頁查看，或聯絡經銷商。")
        }
        "grace_period_expired" => {
            Some("授權已降為免費版：已超過離線寬限期。請檢查網路或聯絡經銷商。")
        }
        _ => None,
    }
}

fn compose(detail: &str) -> String {
    let prefix = crate::decision_notify::reason_prefix(
        crate::decision_action::DecisionSource::LicenseNotice,
    );
    format!("{prefix}\n{detail}")
}

/// First 16 hex chars of SHA-256. Built from digest bytes, never by slicing
/// the subscription id.
fn subscription_hash(id: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(id.as_bytes());
    let mut hex = String::with_capacity(16);
    for byte in digest.iter().take(8) {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

fn record(
    path: &Path,
    home: &Path,
    hash: &str,
    events: &[(String, String)],
    downgrade: bool,
    grace_days_remaining: Option<i64>,
) -> std::io::Result<(Vec<String>, Vec<(String, String)>)> {
    let mut state = read_state(path);
    let before = serde_json::to_vec(&state).map_err(std::io::Error::other)?;
    let targets = if would_insert_key(&state, hash, events, downgrade, grace_days_remaining) {
        let targets = admin_links(home);
        if targets.is_empty() {
            tracing::info!(
                "license notice: no admin with a verified channel; reminder not recorded"
            );
        }
        targets
    } else {
        Vec::new()
    };
    let bodies = plan(
        &mut state,
        hash,
        events,
        downgrade,
        grace_days_remaining,
        !targets.is_empty(),
    );
    let bytes = serde_json::to_vec(&state).map_err(std::io::Error::other)?;
    if bytes != before {
        write_atomic(path, &bytes)?;
    }
    Ok((bodies, targets))
}

/// Active admins' verified DM destinations. Same recipient filter as
/// `macos_folder_access::admin_links`, but `users.db` is opened read-only so
/// a notice pass does not migrate or write it. Missing or unreadable user
/// data is an empty list (fail closed).
fn admin_links(home: &Path) -> Vec<(String, String)> {
    use duduclaw_auth::models::{UserRole, UserStatus};
    let Ok(Some(db)) = crate::decision_notify::open_user_db_read_only(home) else {
        return Vec::new();
    };
    let Ok(users) = db.list_users() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for user in users {
        if user.status != UserStatus::Active || user.role != UserRole::Admin {
            continue;
        }
        if let Ok(idents) = db.verified_dm_destinations_for_user(&user.id) {
            for ident in idents {
                out.push((ident.channel, ident.channel_user_id));
            }
        }
    }
    out
}

fn would_insert_key(
    state: &NoticeFile,
    hash: &str,
    events: &[(String, String)],
    downgrade: bool,
    grace_days_remaining: Option<i64>,
) -> bool {
    let mut keys = state
        .subs
        .get(hash)
        .map(|entry| entry.keys.clone())
        .unwrap_or_default();
    let down = state.subs.get(hash).is_some_and(|entry| entry.down);
    if !downgrade && down {
        keys.clear();
    }
    if grace_days_remaining.is_none_or(|days| days > 7) {
        keys.remove("grace:7");
        keys.remove("grace:1");
    }
    events
        .iter()
        .any(|(key, _)| valid_notice_key(key) && !keys.contains(key))
}

fn valid_notice_key(key: &str) -> bool {
    !key.is_empty() && key.chars().count() <= 64
}

fn plan(
    state: &mut NoticeFile,
    hash: &str,
    events: &[(String, String)],
    downgrade: bool,
    grace_days_remaining: Option<i64>,
    allow_insert: bool,
) -> Vec<String> {
    // No subscription row yet, and nobody to push to: do not create a row
    // just to store a key that was never delivered.
    if !allow_insert && !state.subs.contains_key(hash) {
        return Vec::new();
    }
    let empty = {
        let entry = state.subs.entry(hash.to_string()).or_default();
        // A license that was downgraded and is valid again drops every key
        // for that subscription. The next real event can notify once more.
        if !downgrade && entry.down {
            entry.keys.clear();
            entry.down = false;
        }
        // The downgrade flag is only stored with a key we can actually push.
        // A removal-only pass must not create that flag on its own.
        if downgrade && allow_insert {
            entry.down = true;
        }
        // Resyncing into a full grace window (or losing the grace plan)
        // must forget grace:* . Otherwise a later outage never notifies,
        // because those keys were only cleared after a downgrade recovery.
        if grace_days_remaining.is_none_or(|days| days > 7) {
            entry.keys.remove("grace:7");
            entry.keys.remove("grace:1");
        }
        let mut bodies = Vec::new();
        if allow_insert {
            for (key, body) in events {
                if !valid_notice_key(key) {
                    continue;
                }
                if entry.keys.insert(key.clone()) {
                    bodies.push(body.clone());
                }
            }
        }
        let empty = entry.keys.is_empty() && !entry.down;
        (empty, bodies)
    };
    if empty.0 {
        state.subs.remove(hash);
    }
    empty.1
}

fn open_state_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    opts.open(path)
}

fn read_state(path: &Path) -> NoticeFile {
    let file = match open_state_file(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return NoticeFile::default(),
        Err(err) => {
            tracing::warn!(
                kind = %err.kind(),
                "license notice state file is unreadable; treating it as empty"
            );
            return NoticeFile::default();
        }
    };
    // The check is on the opened handle. A symlink fails `O_NOFOLLOW`; a
    // fifo or device is not a regular file, so the read below cannot block.
    let meta = match file.metadata() {
        Ok(meta) => meta,
        Err(err) => {
            tracing::warn!(
                kind = %err.kind(),
                "license notice state file is unreadable; treating it as empty"
            );
            return NoticeFile::default();
        }
    };
    if !meta.is_file() || meta.len() > MAX_STATE_BYTES {
        tracing::warn!(
            "license notice state file is not a regular file or is too large; treating it as empty"
        );
        return NoticeFile::default();
    }
    use std::io::Read;
    let mut bytes = Vec::new();
    if let Err(err) = file.take(MAX_STATE_BYTES + 1).read_to_end(&mut bytes) {
        tracing::warn!(
            kind = %err.kind(),
            "license notice state file is unreadable; treating it as empty"
        );
        return NoticeFile::default();
    }
    if bytes.len() as u64 > MAX_STATE_BYTES {
        tracing::warn!("license notice state file is too large; treating it as empty");
        return NoticeFile::default();
    }
    match serde_json::from_slice(&bytes) {
        Ok(state) => state,
        Err(_) => {
            tracing::warn!("license notice state file is malformed; treating it as empty");
            NoticeFile::default()
        }
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("license notice state has no parent"))?;
    let tmp = temp_path(parent);
    if let Err(err) = write_temp(&tmp, bytes) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = replace_file(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

fn temp_path(parent: &Path) -> PathBuf {
    parent.join(format!(
        ".license_notice_state.{}.{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4().as_simple()
    ))
}

fn write_temp(tmp: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn replace_file(tmp: &Path, dest: &Path) -> std::io::Result<()> {
    if let Err(err) = std::fs::rename(tmp, dest) {
        // Windows rename does not replace an existing file.
        if cfg!(windows) {
            let _ = std::fs::remove_file(dest);
            return std::fs::rename(tmp, dest);
        }
        return Err(err);
    }
    Ok(())
}

async fn push_admins(home: &Path, bodies: &[String], targets: &[(String, String)]) {
    let mut attempted = 0usize;
    let mut delivered = 0usize;
    for body in bodies {
        let id = uuid::Uuid::new_v4().to_string();
        let link = crate::deep_link::public_deep_link(
            home,
            crate::deep_link::DeepLinkKind::License,
            "",
        );
        let card = crate::notify_push::NotifyCard {
            source: crate::decision_action::DecisionSource::LicenseNotice,
            decision_id: &id,
            body,
            link: link.as_deref(),
            no_button_hint: NO_BUTTON_HINT,
        };
        let receipt = crate::notify_push::push(
            home,
            &card,
            &crate::notify_push::NotifyDest::LinkedUsers {
                targets: targets.to_vec(),
            },
        )
        .await;
        attempted += receipt.attempted;
        if receipt.delivered.is_some() {
            delivered += 1;
        }
    }
    tracing::info!(attempted, delivered, "license notice pushed");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::license_runtime::RebindState;

    fn locked_home() -> tempfile::TempDir {
        let home = tempfile::tempdir().expect("temp home");
        duduclaw_core::gateway_instance::acquire(home.path()).expect("gateway lock");
        home
    }

    fn seed_verified_admin(home: &Path) {
        let db = duduclaw_auth::UserDb::new(&home.join("users.db")).expect("users db");
        let admin = db
            .create_user(
                "admin@example.test",
                "Admin",
                "password123",
                duduclaw_auth::UserRole::Admin,
            )
            .expect("admin");
        db.bind_channel_identity(&admin.id, "line", "U-admin", true)
            .expect("verified channel");
    }

    fn locked_home_with_admin() -> tempfile::TempDir {
        let home = locked_home();
        seed_verified_admin(home.path());
        home
    }

    fn input<'a>(
        subscription_id: &'a str,
        warning: Option<&'static str>,
        rebind_state: Option<RebindState>,
        proposed_fingerprint: Option<&'a str>,
        grace_days_remaining: Option<i64>,
    ) -> NoticeInput<'a> {
        NoticeInput {
            subscription_id,
            warning,
            rebind_state,
            proposed_fingerprint,
            grace_days_remaining,
        }
    }

    async fn once(home: &Path, notice: NoticeInput<'_>) -> Vec<String> {
        let first = observe(home, notice).await;
        let second = observe(
            home,
            NoticeInput {
                subscription_id: notice.subscription_id,
                warning: notice.warning,
                rebind_state: notice.rebind_state,
                proposed_fingerprint: notice.proposed_fingerprint,
                grace_days_remaining: notice.grace_days_remaining,
            },
        )
        .await;
        assert!(second.is_empty(), "same dedupe key pushed twice: {second:?}");
        first
    }

    #[tokio::test]
    async fn each_event_pushes_once_per_dedupe_key() {
        let unlocked = tempfile::tempdir().unwrap();
        let missed = observe(
            unlocked.path(),
            input("sub-unlocked", Some("machine_mismatch"), None, None, None),
        )
        .await;
        assert!(missed.is_empty());
        assert!(!unlocked.path().join(STATE_FILE).exists());

        let home = locked_home_with_admin();
        let sub = "sub-events";
        let mismatch = once(
            home.path(),
            input(sub, Some("machine_mismatch"), None, None, None),
        )
        .await;
        assert_eq!(mismatch.len(), 1);
        let weak = once(home.path(), input(sub, Some("weak_binding"), None, None, None)).await;
        assert_eq!(weak.len(), 1);
        assert_ne!(mismatch[0], weak[0]);
        let expired = once(
            home.path(),
            input(sub, Some("grace_period_expired"), None, None, None),
        )
        .await;
        assert_eq!(expired.len(), 1);

        let proposal = "abcdef0123456789abcdef0123456789";
        let requested = once(
            home.path(),
            input(sub, Some("machine_mismatch"), None, Some(proposal), None),
        )
        .await;
        assert_eq!(requested.len(), 1, "rebind request is its own key");
        let other_proposal = "1234567890abcdef1234567890abcdef";
        let requested_again = once(
            home.path(),
            input(sub, Some("machine_mismatch"), None, Some(other_proposal), None),
        )
        .await;
        assert_eq!(requested_again.len(), 1, "a different proposal prefix is a new key");

        for state in [
            RebindState::Rejected,
            RebindState::Expired,
            RebindState::Closed,
            RebindState::NfrReissueRequired,
        ] {
            let id = format!("sub-terminal-{}", state.notice_key().unwrap_or("none"));
            let bodies = once(home.path(), input(&id, None, Some(state), None, None)).await;
            assert_eq!(bodies.len(), 1, "{state:?}");
            // A later valid observation must not clear a terminal key that
            // was never part of a downgrade.
            assert!(
                observe(home.path(), input(&id, None, None, None, None)).await.is_empty()
            );
            assert!(
                observe(home.path(), input(&id, None, Some(state), None, None))
                    .await
                    .is_empty()
            );
        }

        let other = once(
            home.path(),
            input("sub-other", Some("machine_mismatch"), None, None, None),
        )
        .await;
        assert_eq!(other.len(), 1, "a different subscription hashes to a different key");

        let quiet = "sub-quiet";
        for state in [
            RebindState::Pending,
            RebindState::PendingManufacturer,
            RebindState::RateLimited,
            RebindState::Unavailable,
            RebindState::Unresolved,
        ] {
            assert!(
                observe(home.path(), input(quiet, None, Some(state), None, None))
                    .await
                    .is_empty(),
                "{state:?} is not a push"
            );
        }
        assert!(
            observe(home.path(), input(quiet, Some("expired"), None, None, None))
                .await
                .is_empty()
        );
        for days in [Some(0_i64), Some(1), Some(7)] {
            let bodies = observe(
                home.path(),
                input(quiet, Some("expired"), None, None, days),
            )
            .await;
            assert!(bodies.is_empty(), "expired must not push grace text for {days:?}");
            assert!(!bodies.join("\n").contains("寬限"));
            assert!(!bodies.join("\n").contains("降為免費版"));
        }
        assert!(
            observe(home.path(), input(quiet, Some("invalid_signature"), None, None, None))
                .await
                .is_empty()
        );
        assert!(
            observe(home.path(), input(quiet, None, None, Some(""), None))
                .await
                .is_empty()
        );
        assert!(
            observe(home.path(), input("", Some("machine_mismatch"), None, None, None))
                .await
                .is_empty()
        );
    }

    #[tokio::test]
    async fn grace_thresholds_7_and_1() {
        let home = locked_home_with_admin();
        let sub = "sub-grace";
        for days in [8_i64, 9, 30, -1] {
            assert!(
                observe(home.path(), input(sub, None, None, None, Some(days)))
                    .await
                    .is_empty(),
                "day {days} is outside both thresholds"
            );
        }
        let seven = once(home.path(), input(sub, None, None, None, Some(7))).await;
        assert_eq!(seven.len(), 1);
        assert!(seven[0].contains("剩 7 天"));
        assert!(!seven[0].contains("剩 1 天"));
        for days in [6_i64, 5, 4, 3, 2] {
            assert!(
                observe(home.path(), input(sub, None, None, None, Some(days)))
                    .await
                    .is_empty(),
                "day {days} stays inside the grace:7 key"
            );
        }
        let one = once(home.path(), input(sub, None, None, None, Some(1))).await;
        assert_eq!(one.len(), 1);
        assert!(one[0].contains("剩 1 天"));
        assert!(!one[0].contains("剩 7 天"));
        assert!(
            observe(home.path(), input(sub, None, None, None, Some(0)))
                .await
                .is_empty(),
            "day 0 shares the grace:1 key with day 1"
        );
        let zero = once(home.path(), input("sub-grace-zero", None, None, None, Some(0))).await;
        assert_eq!(zero.len(), 1);
        assert!(zero[0].contains("剩 0 天"));
        assert!(
            observe(home.path(), input("sub-grace-zero", None, None, None, Some(1)))
                .await
                .is_empty(),
            "day 1 stays inside the grace:1 key after day 0"
        );
        assert!(
            observe(home.path(), input(sub, None, None, None, Some(30)))
                .await
                .is_empty()
        );
        let seven_again = observe(home.path(), input(sub, None, None, None, Some(7))).await;
        assert_eq!(seven_again.len(), 1, "grace above 7 days clears grace:* so the next outage notifies");
        assert!(
            observe(home.path(), input("sub-grace-zero", None, None, None, None))
                .await
                .is_empty()
        );
        let zero_again = observe(home.path(), input("sub-grace-zero", None, None, None, Some(0))).await;
        assert_eq!(zero_again.len(), 1, "grace_days_remaining None clears grace:1");
        let downgraded = once(
            home.path(),
            input(sub, Some("grace_period_expired"), None, None, Some(0)),
        )
        .await;
        assert_eq!(downgraded.len(), 1);
        assert!(!downgraded[0].contains("剩 1 天"));
        assert!(!downgraded[0].contains("剩 7 天"));
    }

    #[tokio::test]
    async fn unreadable_state_file_treated_as_empty() {
        let home = locked_home_with_admin();
        let path = home.path().join(STATE_FILE);
        std::fs::write(&path, b"not-json").unwrap();
        let first = observe(
            home.path(),
            input("sub-bad-file", Some("weak_binding"), None, None, None),
        )
        .await;
        assert_eq!(first.len(), 1);
        let raw = std::fs::read_to_string(&path).unwrap();
        serde_json::from_str::<serde_json::Value>(&raw).expect("rewritten state is json");
        assert!(
            observe(
                home.path(),
                input("sub-bad-file", Some("weak_binding"), None, None, None),
            )
            .await
            .is_empty()
        );
        std::fs::write(&path, b"not-json").unwrap();
        let again = observe(
            home.path(),
            input("sub-bad-file", Some("weak_binding"), None, None, None),
        )
        .await;
        assert_eq!(again.len(), 1, "a corrupt file must not suppress the notice");
    }

    #[tokio::test]
    async fn notice_text_has_no_fingerprint_or_subscription() {
        let home = locked_home_with_admin();
        let subscription = "sub-SECRET-9f3c1a7e-do-not-leak";
        let fingerprint = "deadbeefcafebabe0123456789abcdefEXTRA";
        let bodies = observe(
            home.path(),
            input(
                subscription,
                Some("machine_mismatch"),
                Some(RebindState::Rejected),
                Some(fingerprint),
                Some(3),
            ),
        )
        .await;
        assert!(bodies.len() >= 2);
        let blob = bodies.join("\n");
        assert!(!blob.contains(subscription));
        assert!(!blob.contains("SECRET"));
        assert!(!blob.contains(fingerprint));
        assert!(!blob.contains("deadbeef"));
        assert!(!blob.contains("cafebabe"));
        assert!(!blob.contains("9f3c1a7e"));
        let file = std::fs::read_to_string(home.path().join(STATE_FILE)).unwrap();
        assert!(!file.contains(subscription));
        assert!(!file.contains("SECRET"));
        assert!(!file.contains(fingerprint));
        assert!(!file.contains("cafebabe"));
        assert!(!file.contains("9f3c1a7e"));
        let parsed: serde_json::Value = serde_json::from_str(&file).unwrap();
        let subs = parsed["subs"].as_object().unwrap();
        assert_eq!(subs.len(), 1);
        let hash = subs.keys().next().unwrap();
        assert_eq!(hash.len(), 16);
        assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(hash.as_str(), subscription);
        let keys = subs[hash]["keys"].as_array().unwrap();
        let joined = keys
            .iter()
            .filter_map(|key| key.as_str())
            .collect::<Vec<_>>()
            .join(",");
        assert!(joined.contains("rebind_requested:deadbeef"));
        assert!(!joined.contains(fingerprint));
    }

    #[tokio::test]
    async fn recovered_license_clears_keys() {
        let home = locked_home_with_admin();
        let sub = "sub-recover";
        let first = observe(
            home.path(),
            input(sub, Some("machine_mismatch"), None, None, None),
        )
        .await;
        assert_eq!(first.len(), 1);
        let recovered = observe(home.path(), input(sub, None, None, None, None)).await;
        assert!(recovered.is_empty(), "recovery itself is not a notice");
        let file = std::fs::read_to_string(home.path().join(STATE_FILE)).unwrap_or_default();
        assert!(!file.contains("machine_mismatch"));
        let again = observe(
            home.path(),
            input(sub, Some("machine_mismatch"), None, None, None),
        )
        .await;
        assert_eq!(again.len(), 1, "the same downgrade notifies again after recovery");
    }

    #[tokio::test]
    async fn missing_admin_channel_does_not_record_the_dedupe_key() {
        let home = locked_home();
        let missed = observe(
            home.path(),
            input("sub-no-admin", Some("machine_mismatch"), None, None, None),
        )
        .await;
        assert!(missed.is_empty());
        assert!(!home.path().join(STATE_FILE).exists());
        seed_verified_admin(home.path());
        let bodies = observe(
            home.path(),
            input("sub-no-admin", Some("machine_mismatch"), None, None, None),
        )
        .await;
        assert_eq!(bodies.len(), 1, "the reminder is still available once an admin channel exists");
    }

    #[tokio::test]
    async fn missing_admin_still_applies_key_removals() {
        let home = locked_home_with_admin();
        let sub = "sub-clear-offline";
        let marked = "sub-recover-offline";
        assert_eq!(
            observe(home.path(), input(sub, None, None, None, Some(7)))
                .await
                .len(),
            1
        );
        assert_eq!(
            observe(
                home.path(),
                input(marked, Some("machine_mismatch"), None, None, None),
            )
            .await
            .len(),
            1
        );
        for name in ["users.db", "users.db-wal", "users.db-shm"] {
            let _ = std::fs::remove_file(home.path().join(name));
        }
        assert!(
            observe(home.path(), input(marked, None, None, None, None))
                .await
                .is_empty()
        );
        let file = std::fs::read_to_string(home.path().join(STATE_FILE)).unwrap_or_default();
        assert!(
            !file.contains("machine_mismatch"),
            "recovery clears a delivered key without an admin channel"
        );
        assert!(
            observe(home.path(), input(sub, None, None, None, Some(30)))
                .await
                .is_empty()
        );
        let file = std::fs::read_to_string(home.path().join(STATE_FILE)).unwrap_or_default();
        assert!(
            !file.contains("grace:7"),
            "grace reset runs without an admin channel"
        );
        assert!(
            observe(
                home.path(),
                input(sub, Some("machine_mismatch"), None, None, None),
            )
            .await
            .is_empty()
        );
        let file = std::fs::read_to_string(home.path().join(STATE_FILE)).unwrap_or_default();
        assert!(
            !file.contains("machine_mismatch"),
            "a new key is not stored when nobody can be notified"
        );
        seed_verified_admin(home.path());
        let again = observe(
            home.path(),
            input(sub, Some("machine_mismatch"), None, None, None),
        )
        .await;
        assert_eq!(again.len(), 1, "the unrecorded downgrade still notifies");
        let grace = observe(home.path(), input(sub, None, None, None, Some(7))).await;
        assert_eq!(grace.len(), 1, "the cleared grace key notifies again");
    }

    #[tokio::test]
    async fn oversized_state_file_is_treated_as_empty() {
        let home = locked_home_with_admin();
        let path = home.path().join(STATE_FILE);
        std::fs::write(&path, vec![b'x'; (MAX_STATE_BYTES + 1) as usize]).unwrap();
        let bodies = observe(
            home.path(),
            input("sub-huge", Some("weak_binding"), None, None, None),
        )
        .await;
        assert_eq!(bodies.len(), 1);
        let raw = std::fs::read(&path).unwrap();
        assert!(raw.len() as u64 <= MAX_STATE_BYTES);
        serde_json::from_slice::<serde_json::Value>(&raw).expect("rewritten state is json");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn non_regular_state_file_is_treated_as_empty() {
        let home = locked_home_with_admin();
        let path = home.path().join(STATE_FILE);
        let outside = home.path().join("outside.json");
        std::fs::write(&outside, b"{\"subs\":{}}").unwrap();
        std::os::unix::fs::symlink(&outside, &path).unwrap();
        let bodies = observe(
            home.path(),
            input("sub-link", Some("machine_mismatch"), None, None, None),
        )
        .await;
        assert_eq!(bodies.len(), 1, "a symlink must not suppress the notice");
        assert!(std::fs::symlink_metadata(&path).unwrap().file_type().is_file());
        assert_eq!(std::fs::read(&outside).unwrap(), b"{\"subs\":{}}");

        let home = locked_home_with_admin();
        let path = home.path().join(STATE_FILE);
        use std::os::unix::ffi::OsStrExt;
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo");
        let bodies = observe(
            home.path(),
            input("sub-fifo", Some("weak_binding"), None, None, None),
        )
        .await;
        assert_eq!(bodies.len(), 1, "a fifo must not suppress or block the notice");
        assert!(std::fs::symlink_metadata(&path).unwrap().file_type().is_file());
    }
}
