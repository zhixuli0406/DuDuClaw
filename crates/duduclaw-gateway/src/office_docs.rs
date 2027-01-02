//! Office-document plumbing (Phase 1, WP1.2 + WP1.3 shared core).
//!
//! Two runtime-agnostic, deterministic concerns live here:
//!
//! 1. **Attachment → skill routing** (WP1.2): map an inbound file's extension
//!    to one of the four bundled document skills (`docx` / `xlsx` / `pptx` /
//!    `pdf`) so the progressive-injection ranker can force the right skill into
//!    the active set when a matching file is attached. Pure lookup, zero cost
//!    when nothing matches.
//!
//! 2. **`📎DELIVER:` outbound protocol** (WP1.3): the agent appends a marker
//!    line `📎DELIVER:<absolute-path>` to its reply after producing a file. The
//!    gateway strips the marker, fail-closed-validates the path stays inside the
//!    agent's sandbox (agent dir or the shared `attachments/` fallback), then
//!    reads the bytes and hands them to the channel's `send_document`. Any
//!    failure degrades honestly to a text note naming the file without exposing
//!    host paths — never a silent drop.

use std::path::{Path, PathBuf};

use tokio::io::AsyncWriteExt;
use tracing::warn;

use crate::channel_sender::ChannelSender;
use crate::media::{self, MAX_FILE_SIZE};

pub type DeliveryCheck<'a> = dyn Fn() -> bool + Send + Sync + 'a;

fn delivery_valid(check: Option<&DeliveryCheck<'_>>) -> bool {
    check.is_none_or(|valid| valid())
}

const SOURCE_CHANGED: &str = "source changed during document delivery";

// ── WP1.2: attachment extension → skill routing ─────────────────

/// `(file_extension, skill_name)` — the deterministic routing table. Legacy
/// binary Office formats and CSV fold into the modern skill that handles them.
/// Order is irrelevant (first exact match wins); lookup is case-insensitive.
pub const ATTACHMENT_SKILL_ROUTES: &[(&str, &str)] = &[
    ("docx", "docx"),
    ("doc", "docx"),
    ("xlsx", "xlsx"),
    ("xls", "xlsx"),
    ("csv", "xlsx"),
    ("pptx", "pptx"),
    ("ppt", "pptx"),
    ("pdf", "pdf"),
];

/// Skill name for a file extension, or `None` when the extension is not a
/// routed document type. Leading dot tolerated, case-insensitive.
pub fn skill_for_extension(ext: &str) -> Option<&'static str> {
    let e = ext.trim_start_matches('.').to_ascii_lowercase();
    ATTACHMENT_SKILL_ROUTES
        .iter()
        .find(|(k, _)| *k == e)
        .map(|(_, v)| *v)
}

/// Scan a channel message (which may embed `[📎 name (file)](path)` attachment
/// refs) for routed document extensions and return the distinct skill names to
/// force active. Deterministic, zero cost when nothing matches — no doc file,
/// empty result, ranker unchanged.
pub fn skills_for_attachment_refs(message: &str) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    // Split on whitespace and the delimiters that bracket markdown link/path
    // tokens, so `report.xlsx)` and `/dir/1712_report.xlsx` both yield a bare
    // token whose trailing `.ext` we can read.
    for raw in message.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\'' | ',' | ';'
            )
    }) {
        let tok = raw.trim();
        if tok.is_empty() {
            continue;
        }
        if let Some(dot) = tok.rfind('.') {
            let ext = &tok[dot + 1..];
            if let Some(skill) = skill_for_extension(ext)
                && !out.contains(&skill)
            {
                out.push(skill);
            }
        }
    }
    out
}

// ── WP1.3: 📎DELIVER: outbound protocol ─────────────────────────

/// The marker an agent prepends (on its own line) to a delivered file's
/// absolute path.
pub const DELIVER_MARKER: &str = "📎DELIVER:";

/// Split a reply into (text with all marker lines removed, raw paths in order).
///
/// A marker line is one that — after trimming surrounding whitespace — starts
/// with [`DELIVER_MARKER`]. Everything after the marker is the raw path (still
/// untrusted DATA; validate before use). Non-marker lines are preserved
/// verbatim; when no marker is present the caller should keep the original
/// bytes (see [`process_deliverables`]) rather than the reassembled string.
pub fn parse_deliverables(reply: &str) -> (String, Vec<String>) {
    let mut kept: Vec<&str> = Vec::new();
    let mut paths: Vec<String> = Vec::new();
    for line in reply.lines() {
        if let Some(rest) = line.trim().strip_prefix(DELIVER_MARKER) {
            let p = rest.trim();
            if !p.is_empty() {
                paths.push(p.to_string());
            }
            // marker line is dropped from user-visible text
        } else {
            kept.push(line);
        }
    }
    (kept.join("\n").trim_end().to_string(), paths)
}

/// Fail-closed validation of a delivered path (the file is opened and
/// dropped). Delivery itself goes through [`open_and_read_deliverable`],
/// which reads from the same handle it validated.
pub fn validate_deliver_path(
    raw: &str,
    agent_dir: &Path,
    home_dir: &Path,
) -> Result<PathBuf, String> {
    open_deliverable(raw, agent_dir, home_dir).map(|(path, _file)| path)
}

/// Open a delivered file exactly once, never following a symlink.
///
/// The path MUST be absolute, contain no `.`/`..` component, and lexically
/// live under either the agent's own directory or the shared
/// `{home}/attachments` fallback (matched against the root as configured and
/// its canonical form, so macOS `/var` → `/private/var` does not produce a
/// spurious mismatch). The gateway-chosen root is then opened as a pinned
/// directory handle ([`crate::fs_safe::SafeDir`]) and every remaining
/// component is opened relative to the previous handle with no-follow
/// semantics: a symlinked intermediate directory or final file is refused, and
/// a swap after this point cannot redirect the read because the caller only
/// ever uses the returned handle. Files with more than one hard link are
/// refused too, so a hard link to a host file cannot stand in for a product.
///
/// Returns the display path (canonical root + checked components; used only
/// for the filename, extension and provenance — never reopened) and the open
/// regular-file handle.
fn open_deliverable(
    raw: &str,
    agent_dir: &Path,
    home_dir: &Path,
) -> Result<(PathBuf, std::fs::File), String> {
    use std::path::Component;

    let candidate = Path::new(raw);
    if !candidate.is_absolute() {
        return Err(format!("path is not absolute: {raw}"));
    }
    // The component walk below never interprets `..`; refuse it outright
    // instead of resolving it (`.../agents/me/../victim/secret`).
    if candidate
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(format!("path escapes the agent sandbox: {raw}"));
    }

    for root in [agent_dir.to_path_buf(), home_dir.join("attachments")] {
        // A root that does not exist yet cannot match (fail closed).
        let Ok(canon_root) = std::fs::canonicalize(&root) else {
            continue;
        };
        let Some(rel) = candidate
            .strip_prefix(&root)
            .ok()
            .or_else(|| candidate.strip_prefix(&canon_root).ok())
        else {
            continue;
        };
        let names = rel
            .components()
            .map(|c| match c {
                Component::Normal(name) => name
                    .to_str()
                    .ok_or_else(|| "path is not valid UTF-8".to_string()),
                _ => Err(format!("path escapes the agent sandbox: {raw}")),
            })
            .collect::<Result<Vec<&str>, String>>()?;
        let Some((leaf, dirs)) = names.split_last() else {
            return Err("path is not a regular file".to_string());
        };

        // The root is gateway-chosen; canonicalising it is the trusted step.
        // Opening it no-follow from `/` still refuses a root swapped for a
        // link after the canonicalisation.
        let base = crate::fs_safe::SafeDir::open_nofollow(&canon_root, false)
            .map_err(|e| format!("path not accessible: {e}"))?;
        let parent = if dirs.is_empty() {
            base
        } else {
            base.open_path(dirs, false)
                .map_err(|e| format!("path not accessible: {e}"))?
                .ok_or_else(|| "path not accessible: not found".to_string())?
        };
        let file = parent
            .open_read_checked(leaf, true)
            .map_err(|e| format!("path not accessible: {e}"))?
            .ok_or_else(|| "path not accessible: not found".to_string())?;

        let mut display = canon_root;
        for name in &names {
            display.push(name);
        }
        return Ok((display, file));
    }
    Err(format!("path escapes the agent sandbox: {raw}"))
}

/// Size-check and read an already-open deliverable through its own handle:
/// `fstat` must report a regular file within [`MAX_FILE_SIZE`] (an oversize
/// file is refused before any byte is read), and the read itself is bounded
/// in case the file grows after the check.
fn read_opened_deliverable(file: std::fs::File) -> Result<Vec<u8>, String> {
    use std::io::Read;

    let meta = file.metadata().map_err(|e| format!("stat failed: {e}"))?;
    if !meta.is_file() {
        return Err("path is not a regular file".to_string());
    }
    if meta.len() > MAX_FILE_SIZE {
        return Err(format!(
            "file too large: {} bytes (max {MAX_FILE_SIZE})",
            meta.len()
        ));
    }
    let mut data = Vec::new();
    file.take(MAX_FILE_SIZE + 1)
        .read_to_end(&mut data)
        .map_err(|e| format!("read failed: {e}"))?;
    if data.len() as u64 > MAX_FILE_SIZE {
        return Err(format!("file too large: more than {MAX_FILE_SIZE} bytes"));
    }
    Ok(data)
}

/// Open once (no-follow, relative to the allowed root) and read from that
/// same handle, off the async executor. Every delivery path — interactive
/// replies, cron, reminders, WebChat and the sweep — reaches the file only
/// through here.
async fn open_and_read_deliverable(
    raw: &str,
    agent_dir: &Path,
    home_dir: &Path,
) -> Result<(PathBuf, Vec<u8>), String> {
    let raw = raw.to_owned();
    let agent_dir = agent_dir.to_path_buf();
    let home_dir = home_dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let (path, file) = open_deliverable(&raw, &agent_dir, &home_dir)?;
        let data = read_opened_deliverable(file)?;
        Ok((path, data))
    })
    .await
    .map_err(|e| format!("read task failed: {e}"))?
}

/// Post-process an agent reply: deliver any `📎DELIVER:` files through the
/// channel and return the user-visible text.
///
/// - No marker present → the original reply is returned byte-for-byte (keeps
///   prompt-cache/formatting stable for the overwhelming common case).
/// - Each valid file is sent via [`ChannelSender::send_document`]; on any
///   validation/read/send failure a zh-TW note naming only the file is appended;
///   full paths and internal errors stay in server-side warnings.
pub async fn process_deliverables(
    reply: &str,
    agent_dir: &Path,
    home_dir: &Path,
    sender: &dyn ChannelSender,
) -> String {
    process_deliverables_checked(reply, agent_dir, home_dir, sender, None).await
}

/// Detached WebChat schedules have history, but no live socket for document
/// frames. Stage through the ordinary validation/archive path and leave a
/// filename-only notice pointing to the authenticated employee Files page.
/// Call only after the schedule's WebChat ownership admission.
pub(crate) async fn process_history_deliverables(
    reply: &str,
    agent_dir: &Path,
    home_dir: &Path,
) -> String {
    struct HistorySender(std::sync::Mutex<Vec<String>>);
    #[async_trait::async_trait]
    impl ChannelSender for HistorySender {
        async fn send_text(&self, text: &str) -> Result<(), crate::channel_sender::ChannelSendError> {
            self.0.lock().unwrap().push(text.to_string());
            Ok(())
        }
        async fn send_photo(&self, _: &[u8], _: &str) -> Result<(), crate::channel_sender::ChannelSendError> {
            Err(crate::channel_sender::ChannelSendError("No live WebChat socket".into()))
        }
        async fn send_document_with_archive(
            &self, _: &[u8], filename: &str, _: &str, archived: bool,
        ) -> Result<(), crate::channel_sender::ChannelSendError> {
            if !archived {
                return Err(crate::channel_sender::ChannelSendError("Archive copy is unavailable".into()));
            }
            let filename = crate::channel_sender::delivery_filename(filename);
            self.send_text(&format!("📎 已產生檔案「{filename}」，可至此員工的檔案頁下載。")).await
        }
        async fn request_confirmation(&self, _: &str, _: Option<&[u8]>, _: u64) -> Result<bool, crate::channel_sender::ChannelSendError> {
            Ok(false)
        }
        fn channel_type(&self) -> &'static str { "webchat" }
    }
    let sender = HistorySender(std::sync::Mutex::new(Vec::new()));
    let cleaned = process_deliverables(reply, agent_dir, home_dir, &sender).await;
    let mut parts = vec![cleaned];
    parts.extend(sender.0.into_inner().unwrap());
    parts.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n")
}

/// The guarded path checks again after every awaited staging step and before
/// each outbound document call. Legacy callers pass no check and keep their
/// existing delivery behavior.
pub async fn process_deliverables_checked(
    reply: &str,
    agent_dir: &Path,
    home_dir: &Path,
    sender: &dyn ChannelSender,
    check: Option<&DeliveryCheck<'_>>,
) -> String {
    if !delivery_valid(check) {
        return crate::channel_reply::CCR_DELIVERY_REFUSED_TEXT.to_string();
    }
    let (cleaned, paths) = parse_deliverables(reply);
    if paths.is_empty() {
        return if reply.contains(DELIVER_MARKER) { cleaned } else { reply.to_string() };
    }

    let mut notes: Vec<String> = Vec::new();
    let mut owned_archives: Vec<PathBuf> = Vec::new();
    for raw in &paths {
        if !delivery_valid(check) {
            rollback_owned_archives(&owned_archives).await;
            return crate::channel_reply::CCR_DELIVERY_REFUSED_TEXT.to_string();
        }
        match deliver_one(
            raw,
            agent_dir,
            home_dir,
            sender,
            crate::artifacts::ArtifactOrigin::Declared,
            check,
        )
        .await
        {
            Ok(Some(path)) => owned_archives.push(path),
            Ok(None) => {}
            Err((error, archived)) => {
                if !delivery_valid(check) {
                    rollback_owned_archives(&owned_archives).await;
                    return crate::channel_reply::CCR_DELIVERY_REFUSED_TEXT.to_string();
                }
                warn!(path = %raw, %error, "📎DELIVER: delivery failed");
                notes.push(crate::channel_sender::delivery_notice(
                    Some(home_dir),
                    raw,
                    crate::channel_sender::DeliveryNotice::Failed { archived },
                ));
            }
        }
    }

    if !delivery_valid(check) {
        rollback_owned_archives(&owned_archives).await;
        return crate::channel_reply::CCR_DELIVERY_REFUSED_TEXT.to_string();
    }

    match (cleaned.is_empty(), notes.is_empty()) {
        (_, true) => cleaned,
        (true, false) => notes.join("\n"),
        (false, false) => format!("{cleaned}\n\n{}", notes.join("\n")),
    }
}

async fn rollback_owned_archives(paths: &[PathBuf]) {
    for path in paths {
        let _ = tokio::fs::remove_file(path).await;
    }
}

/// Validate, read, and send one delivered file. Errors are the honest-degrade
/// signal for [`process_deliverables`].
///
/// `origin` (I-2b) is how the deliverable was identified — the agent's own
/// `📎DELIVER:` declaration, or the undeclared sweep recovering it. It is
/// recorded alongside the archived copy so the dashboard can tell a hand-over
/// from a file a human sent in, instead of showing one flat directory.
/// The channel-agnostic first half of a `📎DELIVER:` hand-over: validate the
/// path, enforce the WP-4H delivery gate, and archive a copy into the agent's
/// `attachments/` (provenance ledger included) so the file is genuinely
/// downloadable from the dashboard Files page. Transports with an in-band
/// binary frame then push `data`; transports without one (WebChat) rely on
/// the archival side effect alone — which is exactly why `archived` is
/// reported instead of swallowed: a caller about to promise "可至檔案面板
/// 下載" must not make that claim when the copy failed.
pub struct StagedDeliverable {
    pub data: Vec<u8>,
    pub filename: String,
    pub mime: &'static str,
    /// True when a downloadable copy exists under `attachments/` (either the
    /// archive copy succeeded, or the file already lived there).
    pub archived: bool,
    /// Only a guarded staging path owns this freshly created copy. Existing
    /// attachments are never removed by a revocation check.
    new_archive_path: Option<PathBuf>,
}

impl StagedDeliverable {
    pub fn owned_archive_path(&self) -> Option<&Path> {
        self.new_archive_path.as_deref()
    }

    pub async fn rollback_new_archive(&self) {
        if let Some(path) = &self.new_archive_path {
            let _ = tokio::fs::remove_file(path).await;
        }
    }
}

pub async fn stage_deliverable(
    raw: &str,
    agent_dir: &Path,
    home_dir: &Path,
    origin: crate::artifacts::ArtifactOrigin,
    channel: Option<&str>,
) -> Result<StagedDeliverable, String> {
    stage_deliverable_checked(raw, agent_dir, home_dir, origin, channel, None).await
}

/// A guarded archive uses a create-new UUID path so an invalidated delivery
/// can remove only its own copy; a pre-existing attachment is never deleted.
async fn save_guarded_archive(
    agent_dir: &Path,
    data: &[u8],
    filename: &str,
) -> Result<PathBuf, String> {
    let dir = agent_dir.join("attachments");
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| format!("Failed to create attachments dir: {e}"))?;
    let safe_name: String = filename
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let path = dir.join(format!("{}_{}", uuid::Uuid::new_v4(), safe_name));
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options
        .open(&path)
        .await
        .map_err(|e| format!("Failed to create attachment: {e}"))?;
    if let Err(error) = file.write_all(data).await {
        let _ = tokio::fs::remove_file(&path).await;
        return Err(format!("Failed to write attachment: {error}"));
    }
    Ok(path)
}

pub async fn stage_deliverable_checked(
    raw: &str,
    agent_dir: &Path,
    home_dir: &Path,
    origin: crate::artifacts::ArtifactOrigin,
    channel: Option<&str>,
    check: Option<&DeliveryCheck<'_>>,
) -> Result<StagedDeliverable, String> {
    if !delivery_valid(check) {
        return Err(SOURCE_CHANGED.into());
    }
    // One no-follow open; stat, size check and read all use that handle. The
    // returned path is never reopened below — only its name, extension and
    // display form are used.
    let (path, data) = open_and_read_deliverable(raw, agent_dir, home_dir).await?;
    if !delivery_valid(check) {
        return Err(SOURCE_CHANGED.into());
    }

    // WP-4H: zero-LLM delivery gate. Hard failures (empty / magic mismatch /
    // corrupt zip container) reject the whole delivery here — before
    // anything is archived or sent — and propagate through the caller's
    // existing `Err` degrade-to-text-note path. Soft signals (placeholder
    // residue) are logged and let `data` through unchanged.
    let office_gate_cfg = crate::artifact_gate::OfficeGateConfig::from_home(home_dir);
    crate::artifact_gate::run_delivery_gate(&path, &data, agent_dir, home_dir, &office_gate_cfg)
        .await?;
    if !delivery_valid(check) {
        return Err(SOURCE_CHANGED.into());
    }

    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("document")
        .to_string();
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let mime = media::mime_from_extension(ext);

    // Archive a copy under the agent's attachments/ BEFORE sending, so the
    // deliverable stays browsable/downloadable in the dashboard Files page
    // even after channel delivery (and even when the send fails).
    // Files already inside attachments/ are listed as-is — no duplicate copy.
    // `path` is built on the canonical root by open_deliverable, so the guard
    // base must be canonicalized too (macOS: /var vs /private/var).
    let attach_base = std::fs::canonicalize(agent_dir.join("attachments"))
        .unwrap_or_else(|_| agent_dir.join("attachments"));
    let mut new_archive_path = None;
    let mut archive_to_record = None;
    let archived = if path.starts_with(&attach_base) {
        // A file already living in `attachments/` keeps whatever provenance it
        // was first recorded with (an inbound upload the agent is handing back
        // is still the human's file) — re-labelling it here would rewrite
        // history.
        true
    } else {
        // I-2b: archive WITHOUT the inbound-upload provenance the shared
        // helper stamps, then record this hand-over's real origin (declared /
        // swept) plus the channel it went out on and where it was produced.
        let saved = if check.is_some() {
            save_guarded_archive(agent_dir, &data, &filename).await
        } else {
            media::save_attachment_in_base_untracked(agent_dir, &data, &filename).await
        };
        match saved {
            Ok(saved) => {
                if check.is_some() {
                    new_archive_path = Some(saved.clone());
                }
                if !delivery_valid(check) {
                    if let Some(path) = &new_archive_path {
                        let _ = tokio::fs::remove_file(path).await;
                    }
                    return Err(SOURCE_CHANGED.into());
                }
                archive_to_record = Some(saved);
                true
            }
            Err(e) => {
                warn!(path = %path.display(), error = %e, "📎DELIVER: archive copy failed — delivery continues");
                false
            }
        }
    };

    if !delivery_valid(check) {
        if let Some(path) = &new_archive_path {
            let _ = tokio::fs::remove_file(path).await;
        }
        return Err(SOURCE_CHANGED.into());
    }
    if let Some(saved) = archive_to_record {
        crate::artifacts::record_saved(
            agent_dir,
            &saved,
            &filename,
            data.len() as u64,
            &crate::artifacts::SaveContext::delivered(origin, channel, &path),
        );
    }
    // The provenance ledger is append-only. If this cross-thread check loses
    // a race immediately after the row append, remove the new downloadable
    // copy; the stale content-free ledger row cannot authorize a download.
    if !delivery_valid(check) {
        if let Some(path) = &new_archive_path {
            let _ = tokio::fs::remove_file(path).await;
        }
        return Err(SOURCE_CHANGED.into());
    }

    Ok(StagedDeliverable {
        data,
        filename,
        mime,
        archived,
        new_archive_path,
    })
}

async fn deliver_one(
    raw: &str,
    agent_dir: &Path,
    home_dir: &Path,
    sender: &dyn ChannelSender,
    origin: crate::artifacts::ArtifactOrigin,
    check: Option<&DeliveryCheck<'_>>,
) -> Result<Option<PathBuf>, (String, bool)> {
    let staged = stage_deliverable_checked(
        raw,
        agent_dir,
        home_dir,
        origin,
        Some(sender.channel_type()),
        check,
    )
    .await
    .map_err(|error| (error, false))?;
    send_staged_document(staged, sender, check).await
}

async fn send_staged_document(
    staged: StagedDeliverable,
    sender: &dyn ChannelSender,
    check: Option<&DeliveryCheck<'_>>,
) -> Result<Option<PathBuf>, (String, bool)> {
    if !delivery_valid(check) {
        staged.rollback_new_archive().await;
        return Err((SOURCE_CHANGED.into(), false));
    }
    let result = sender
        .send_document_with_archive(&staged.data, &staged.filename, staged.mime, staged.archived)
        .await
        .map_err(|error| (error.to_string(), staged.archived));
    if !delivery_valid(check) {
        staged.rollback_new_archive().await;
        return Err((SOURCE_CHANGED.into(), false));
    }
    result.map(|_| staged.new_archive_path)
}

// ── WP1.3 hardening: undeclared-deliverable sweep ───────────────
//
// Live incident (2026-07-28): the agent produced a real .docx but wrote it to
// ~/Desktop and never emitted `📎DELIVER:` — the user got prose claiming the
// file exists, the gateway had nothing to send or archive. The always-on
// prompt rule (channel_reply) attacks the cause; this sweep is the
// deterministic net for the "wrote it in the workdir but forgot the marker"
// half: after a marker-less reply that *talks about* a produced document,
// recently-modified office files inside the agent directory are delivered and
// archived exactly as if they had been declared.

/// Extensions the sweep treats as user deliverables. Deliberately excludes
/// `.md`/`.txt`/`.json` — agents constantly write those as internal state.
///
/// Images are deliberately excluded as well and are delivered only through an
/// explicit `📎DELIVER:` marker. The sweep selects files by the shared
/// employee directory, an mtime window and reply keywords — it has no notion
/// of which conversation produced a file — and agents produce images (charts,
/// screenshots) far more often than documents, so a marker-less image sweep
/// would hand one conversation's image to another.
const SWEEP_EXTS: &[&str] = &["docx", "xlsx", "pptx", "pdf", "csv", "odt", "ods", "odp"];
/// Max age of a file's mtime for the sweep to attribute it to the reply that
/// just finished (long CLI runs take minutes).
const SWEEP_WINDOW_SECS: u64 = 15 * 60;
/// Directory recursion cap — deliverables land at or near the workdir root.
const SWEEP_MAX_DEPTH: usize = 3;
/// At most this many files are auto-delivered per reply.
const SWEEP_MAX_FILES: usize = 3;

/// Heuristic gate: does the reply text talk about a produced document? Keeps
/// the sweep from firing on unrelated replies (and narrows the window in
/// which a concurrent conversation on the same agent could pick up the other
/// conversation's file). This is a delivery heuristic, not a security
/// decision — the fence stays `validate_deliver_path`.
pub fn reply_mentions_document(reply: &str) -> bool {
    let lower = reply.to_lowercase();
    const KEYWORDS: &[&str] = &[
        ".docx",
        ".xlsx",
        ".pptx",
        ".pdf",
        ".csv",
        "word",
        "excel",
        "powerpoint",
        "檔案",
        "文件",
        "簡報",
        "報表",
        "試算表",
    ];
    KEYWORDS.iter().any(|k| lower.contains(k))
}

/// Mirror of `media::save_attachment_in_base`'s filename sanitizer, used to
/// match a workdir file against its archived `<ts>_<safe_name>` copies.
fn sanitize_name(filename: &str) -> String {
    filename
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// True when `attachments/` already holds a copy of `filename` with `size`
/// bytes (archive names are `<ts>_<sanitized>`), meaning a previous turn
/// already delivered this exact file — the sweep must not re-send it.
fn already_archived(agent_dir: &Path, filename: &str, size: u64) -> bool {
    let safe = sanitize_name(filename);
    let Ok(entries) = std::fs::read_dir(agent_dir.join("attachments")) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let suffix_match = name.split_once('_').is_some_and(|(_, rest)| rest == safe);
        if suffix_match && entry.metadata().is_ok_and(|m| m.len() == size) {
            return true;
        }
    }
    false
}

/// Collect sweep candidates: office-typed files under `agent_dir` (depth ≤
/// [`SWEEP_MAX_DEPTH`]) modified within [`SWEEP_WINDOW_SECS`], excluding
/// `attachments/` (already archived) and hidden/internal directories. Newest
/// first, capped at [`SWEEP_MAX_FILES`].
pub(crate) fn sweep_candidates(agent_dir: &Path) -> Vec<PathBuf> {
    const SKIP_DIRS: &[&str] = &[
        "attachments",
        "sessions",
        "logs",
        "memory",
        "wiki",
        "node_modules",
        "target",
    ];
    let now = std::time::SystemTime::now();
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    let mut stack: Vec<(PathBuf, usize)> = vec![(agent_dir.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if path.is_dir() {
                if depth + 1 <= SWEEP_MAX_DEPTH
                    && !name.starts_with('.')
                    && !SKIP_DIRS.contains(&name)
                {
                    stack.push((path, depth + 1));
                }
                continue;
            }
            let ext_ok = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| SWEEP_EXTS.contains(&e.to_ascii_lowercase().as_str()));
            if !ext_ok {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let Ok(modified) = meta.modified() else {
                continue;
            };
            let recent = now
                .duration_since(modified)
                .map(|age| age.as_secs() <= SWEEP_WINDOW_SECS)
                .unwrap_or(true); // mtime in the future (clock skew) still counts
            if !recent || already_archived(agent_dir, name, meta.len()) {
                continue;
            }
            found.push((modified, path));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found
        .into_iter()
        .take(SWEEP_MAX_FILES)
        .map(|(_, p)| p)
        .collect()
}

/// Deliver + archive recently-produced office files the agent forgot to
/// declare with `📎DELIVER:`. Returns how many files were sent. Failures are
/// logged and skipped — the sweep is a net, never a new failure mode for the
/// reply itself.
#[cfg(test)]
async fn sweep_undeclared_deliverables(
    agent_dir: &Path,
    home_dir: &Path,
    sender: &dyn ChannelSender,
) -> usize {
    std::fs::write(
        home_dir.join("config.toml"),
        "[office.undeclared_file_sweep]\ntelegram = true\n",
    ).unwrap();
    sweep_undeclared_deliverables_checked(agent_dir, home_dir, sender, Some(&|| true)).await
}

pub fn undeclared_sweep_enabled_for_channel(home_dir: &Path, channel: &str) -> bool {
    if !crate::channel_capabilities::supports(channel, crate::channel_capabilities::Capability::FileUpload) {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(home_dir.join("config.toml")) else {
        return false;
    };
    let Ok(table) = text.parse::<toml::Table>() else {
        return false;
    };
    undeclared_sweep_enabled_in(&table, channel)
}

pub(crate) fn undeclared_sweep_enabled_in(table: &toml::Table, channel: &str) -> bool {
    if !crate::channel_capabilities::supports(channel, crate::channel_capabilities::Capability::FileUpload)
        || table.get("channels").is_some_and(|value| !value.is_table())
    {
        return false;
    }
    matches!(
        table.get("office")
            .and_then(|office| office.get("undeclared_file_sweep"))
            .and_then(|sweep| sweep.get(channel)),
        Some(toml::Value::Boolean(true))
    )
}

pub async fn sweep_undeclared_deliverables_checked(
    agent_dir: &Path,
    home_dir: &Path,
    sender: &dyn ChannelSender,
    check: Option<&DeliveryCheck<'_>>,
) -> usize {
    let channel = sender.channel_type();
    if !crate::channel_capabilities::supports(channel, crate::channel_capabilities::Capability::FileUpload) {
        tracing::debug!(channel, "deliver sweep skipped: channel lacks native file upload");
        return 0;
    }
    if check.is_none() || !delivery_valid(check) || !undeclared_sweep_enabled_for_channel(home_dir, channel) {
        return 0;
    }
    let candidates = sweep_candidates(agent_dir);
    let mut sent = 0usize;
    let mut owned_archives: Vec<PathBuf> = Vec::new();
    for path in candidates {
        if !delivery_valid(check) {
            rollback_owned_archives(&owned_archives).await;
            return 0;
        }
        let raw = path.to_string_lossy();
        match deliver_one(
            &raw,
            agent_dir,
            home_dir,
            sender,
            crate::artifacts::ArtifactOrigin::Swept,
            check,
        )
        .await
        {
            Ok(owned) => {
                if let Some(owned) = owned {
                    owned_archives.push(owned);
                }
                tracing::info!(path = %path.display(), "deliver sweep: sent undeclared produced file");
                sent += 1;
            }
            Err((error, _)) => {
                warn!(path = %path.display(), %error, "deliver sweep: send failed — skipped");
                if !delivery_valid(check) {
                    rollback_owned_archives(&owned_archives).await;
                    return 0;
                }
            }
        }
    }
    if delivery_valid(check) {
        sent
    } else {
        rollback_owned_archives(&owned_archives).await;
        0
    }
}

// ── Tests ───────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel_sender::{ChannelSendError, ChannelSender};
    use async_trait::async_trait;
    use std::sync::{Arc, Mutex};

    /// Recording sender: captures every `send_document` call for assertions.
    struct RecordingSender {
        docs: Arc<Mutex<Vec<(String, String, usize)>>>,
        texts: Arc<Mutex<Vec<String>>>,
        fail_docs: bool,
    }

    #[async_trait]
    impl ChannelSender for RecordingSender {
        async fn send_text(&self, text: &str) -> Result<(), ChannelSendError> {
            self.texts.lock().unwrap().push(text.to_string());
            Ok(())
        }
        async fn send_photo(&self, _png: &[u8], _cap: &str) -> Result<(), ChannelSendError> {
            Ok(())
        }
        async fn send_document(
            &self,
            data: &[u8],
            filename: &str,
            mime: &str,
        ) -> Result<(), ChannelSendError> {
            if self.fail_docs {
                return Err(ChannelSendError("simulated failure".into()));
            }
            self.docs
                .lock()
                .unwrap()
                .push((filename.to_string(), mime.to_string(), data.len()));
            Ok(())
        }
        async fn request_confirmation(
            &self,
            _p: &str,
            _s: Option<&[u8]>,
            _t: u64,
        ) -> Result<bool, ChannelSendError> {
            Ok(false)
        }
        fn channel_type(&self) -> &'static str {
            "telegram"
        }
    }

    /// WP-4H: the delivery gate now rejects docx/xlsx/pptx content whose
    /// bytes aren't a real zip container, so fixtures for those extensions
    /// need to be an actual (minimal) well-formed zip — plain placeholder
    /// bytes like `b"docx"` no longer pass and would make these tests fail
    /// for the wrong reason (blocked by the gate, not exercising what the
    /// test is actually about).
    fn minimal_zip_bytes() -> Vec<u8> {
        use std::io::Write;
        let mut zw = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zw.start_file("test.txt", opts).unwrap();
        zw.write_all(b"hello").unwrap();
        zw.finish().unwrap().into_inner()
    }

    #[test]
    fn skill_for_extension_maps_office_family() {
        assert_eq!(skill_for_extension("docx"), Some("docx"));
        assert_eq!(skill_for_extension(".DOCX"), Some("docx"));
        assert_eq!(skill_for_extension("doc"), Some("docx"));
        assert_eq!(skill_for_extension("xlsx"), Some("xlsx"));
        assert_eq!(skill_for_extension("csv"), Some("xlsx"));
        assert_eq!(skill_for_extension("xls"), Some("xlsx"));
        assert_eq!(skill_for_extension("pptx"), Some("pptx"));
        assert_eq!(skill_for_extension("pdf"), Some("pdf"));
        assert_eq!(skill_for_extension("png"), None);
        assert_eq!(skill_for_extension("txt"), None);
    }

    #[test]
    fn skills_for_attachment_refs_extracts_from_markdown() {
        let msg = "請幫我彙總\n\n[📎 report.xlsx (file)](/home/u/.duduclaw/agents/a/attachments/1712_report.xlsx)";
        assert_eq!(skills_for_attachment_refs(msg), vec!["xlsx"]);

        // Multiple distinct types, deduped, order of first appearance.
        let msg2 = "[📎 a.pdf (file)](/x/a.pdf)\n[📎 b.docx (file)](/x/b.docx)\n[📎 c.pdf (file)](/x/c.pdf)";
        assert_eq!(skills_for_attachment_refs(msg2), vec!["pdf", "docx"]);

        // No document attachment → empty (zero cost, ranker untouched).
        assert!(skills_for_attachment_refs("just a plain question").is_empty());
        assert!(skills_for_attachment_refs("[📎 cat.png (image)](/x/cat.png)").is_empty());
    }

    #[test]
    fn parse_deliverables_strips_marker_lines() {
        let reply = "報告完成，請查收。\n📎DELIVER:/home/u/.duduclaw/agents/a/out.docx\n謝謝";
        let (cleaned, paths) = parse_deliverables(reply);
        assert_eq!(cleaned, "報告完成，請查收。\n謝謝");
        assert_eq!(paths, vec!["/home/u/.duduclaw/agents/a/out.docx"]);

        // Leading whitespace before the marker is tolerated.
        let (_, p2) = parse_deliverables("done\n   📎DELIVER:  /x/y.pdf  ");
        assert_eq!(p2, vec!["/x/y.pdf"]);

        // No marker → no paths (caller keeps original bytes).
        let (c3, p3) = parse_deliverables("just text");
        assert_eq!(c3, "just text");
        assert!(p3.is_empty());
    }

    #[tokio::test]
    async fn validate_deliver_path_accepts_agent_and_rejects_traversal() {
        let home = std::env::temp_dir().join(format!("dd-deliver-{}", uuid::Uuid::new_v4()));
        let agent_dir = home.join("agents").join("sales");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::create_dir_all(home.join("attachments")).unwrap();

        // A legit file inside the agent dir validates.
        let good = agent_dir.join("report.docx");
        std::fs::write(&good, b"docx").unwrap();
        let ok = validate_deliver_path(good.to_str().unwrap(), &agent_dir, &home).unwrap();
        assert!(ok.ends_with("report.docx"));

        // A file under the shared attachments fallback validates.
        let attach = home.join("attachments").join("in.xlsx");
        std::fs::write(&attach, b"xlsx").unwrap();
        assert!(validate_deliver_path(attach.to_str().unwrap(), &agent_dir, &home).is_ok());

        // Traversal escaping the agent dir into a sibling agent is rejected.
        let victim_dir = home.join("agents").join("victim");
        std::fs::create_dir_all(&victim_dir).unwrap();
        let secret = victim_dir.join("secret.txt");
        std::fs::write(&secret, b"top secret").unwrap();
        let evil = format!("{}/../victim/secret.txt", agent_dir.to_str().unwrap());
        let err = validate_deliver_path(&evil, &agent_dir, &home).unwrap_err();
        assert!(err.contains("escapes"), "{err}");

        // Relative path rejected.
        assert!(validate_deliver_path("out.docx", &agent_dir, &home).is_err());
        // Non-existent absolute path rejected (fail-closed).
        assert!(validate_deliver_path("/nope/does/not/exist.docx", &agent_dir, &home).is_err());

        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn process_deliverables_sends_and_strips_on_success() {
        let home = std::env::temp_dir().join(format!("dd-proc-{}", uuid::Uuid::new_v4()));
        let agent_dir = home.join("agents").join("a");
        std::fs::create_dir_all(&agent_dir).unwrap();
        let file = agent_dir.join("summary.xlsx");
        let data = minimal_zip_bytes();
        std::fs::write(&file, &data).unwrap();

        let docs = Arc::new(Mutex::new(Vec::new()));
        let sender = RecordingSender {
            docs: docs.clone(),
            texts: Arc::new(Mutex::new(Vec::new())),
            fail_docs: false,
        };

        let reply = format!("已完成彙總。\n📎DELIVER:{}", file.to_str().unwrap());
        let out = process_deliverables(&reply, &agent_dir, &home, &sender).await;

        assert_eq!(out, "已完成彙總。");
        let sent = docs.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, "summary.xlsx");
        assert_eq!(
            sent[0].1,
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
        );
        assert_eq!(sent[0].2, data.len());

        // The deliverable is archived under the agent's attachments/ so the
        // dashboard Files page can list it after delivery.
        let archived: Vec<_> = std::fs::read_dir(agent_dir.join("attachments"))
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            archived.len(),
            1,
            "expected one archived copy: {archived:?}"
        );
        assert!(archived[0].ends_with("summary.xlsx"), "{archived:?}");

        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn guarded_stage_to_send_revocation_suppresses_document_and_owned_archive() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let home = std::env::temp_dir().join(format!("dd-guarded-doc-{}", uuid::Uuid::new_v4()));
        let agent_dir = home.join("agents").join("a");
        std::fs::create_dir_all(&agent_dir).unwrap();
        let source = agent_dir.join("report.xlsx");
        std::fs::write(&source, minimal_zip_bytes()).unwrap();
        let docs = Arc::new(Mutex::new(Vec::new()));
        let sender = RecordingSender {
            docs: docs.clone(),
            texts: Arc::new(Mutex::new(Vec::new())),
            fail_docs: false,
        };
        let valid = AtomicBool::new(true);
        let check = || valid.load(Ordering::SeqCst);
        let staged = stage_deliverable_checked(
            source.to_str().unwrap(),
            &agent_dir,
            &home,
            crate::artifacts::ArtifactOrigin::Declared,
            Some("recording"),
            Some(&check),
        )
        .await
        .unwrap();
        let owned = staged
            .new_archive_path
            .clone()
            .expect("new guarded archive");
        assert!(owned.is_file());

        // The guard flips after the awaited staging call but before the
        // channel sender. No copied document may enter send_document.
        valid.store(false, Ordering::SeqCst);
        assert!(
            send_staged_document(staged, &sender, Some(&check))
                .await
                .is_err()
        );
        assert!(docs.lock().unwrap().is_empty());
        assert!(!owned.exists(), "only the new guarded copy is rolled back");
        assert!(source.exists(), "the original is never removed");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn guarded_markerless_sweep_stops_before_document_send() {
        let home = std::env::temp_dir().join(format!("dd-guarded-sweep-{}", uuid::Uuid::new_v4()));
        let agent_dir = home.join("agents").join("a");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::write(agent_dir.join("report.xlsx"), minimal_zip_bytes()).unwrap();
        std::fs::write(home.join("config.toml"), "[office.undeclared_file_sweep]\ntelegram = true\n").unwrap();
        let archive_dir = agent_dir.join("attachments");
        let check = || {
            std::fs::read_dir(&archive_dir)
                .map(|mut entries| entries.next().is_none())
                .unwrap_or(true)
        };
        let docs = Arc::new(Mutex::new(Vec::new()));
        let sender = RecordingSender {
            docs: docs.clone(),
            texts: Arc::new(Mutex::new(Vec::new())),
            fail_docs: false,
        };
        assert_eq!(
            sweep_undeclared_deliverables_checked(&agent_dir, &home, &sender, Some(&check)).await,
            0
        );
        assert!(docs.lock().unwrap().is_empty());
        assert!(
            std::fs::read_dir(&archive_dir).unwrap().next().is_none(),
            "failed guarded sweep must remove its newly staged copy"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn deliver_from_attachments_does_not_duplicate_archive() {
        let home = std::env::temp_dir().join(format!("dd-proc-dup-{}", uuid::Uuid::new_v4()));
        let agent_dir = home.join("agents").join("a");
        let attach_dir = agent_dir.join("attachments");
        std::fs::create_dir_all(&attach_dir).unwrap();
        let file = attach_dir.join("already.docx");
        std::fs::write(&file, minimal_zip_bytes()).unwrap();

        let docs = Arc::new(Mutex::new(Vec::new()));
        let sender = RecordingSender {
            docs: docs.clone(),
            texts: Arc::new(Mutex::new(Vec::new())),
            fail_docs: false,
        };

        let reply = format!("done\n📎DELIVER:{}", file.to_str().unwrap());
        let _ = process_deliverables(&reply, &agent_dir, &home, &sender).await;

        assert_eq!(docs.lock().unwrap().len(), 1);
        // Still exactly one file — no timestamped duplicate alongside it.
        let count = std::fs::read_dir(&attach_dir).unwrap().count();
        assert_eq!(count, 1);

        let _ = std::fs::remove_dir_all(&home);
    }

    /// I-2b: the archive copy must carry the hand-over's provenance, so the
    /// dashboard can tell a delivered file from a file the user sent in.
    #[tokio::test]
    async fn deliverable_archive_records_declared_provenance() {
        let home = std::env::temp_dir().join(format!("dd-prov-{}", uuid::Uuid::new_v4()));
        let agent_dir = home.join("agents").join("sales");
        std::fs::create_dir_all(&agent_dir).unwrap();
        let file = agent_dir.join("summary.xlsx");
        std::fs::write(&file, minimal_zip_bytes()).unwrap();

        let sender = RecordingSender {
            docs: Arc::new(Mutex::new(Vec::new())),
            texts: Arc::new(Mutex::new(Vec::new())),
            fail_docs: false,
        };
        let reply = format!("已完成彙總。\n📎DELIVER:{}", file.to_str().unwrap());
        let _ = process_deliverables(&reply, &agent_dir, &home, &sender).await;

        let idx = crate::artifacts::provenance_index(&home, Some("sales"));
        assert_eq!(idx.len(), 1, "exactly one provenance row: {idx:?}");
        let p = idx.values().next().unwrap();
        assert_eq!(p.origin, crate::artifacts::ArtifactOrigin::Declared);
        assert_eq!(p.display_name, "summary.xlsx");
        assert_eq!(p.channel.as_deref(), Some("telegram"));

        let _ = std::fs::remove_dir_all(&home);
    }

    /// The sweep's recovery is recorded as such — 「掃描回收」 is a different
    /// fact from 「員工主動交付」 and the UI shows which one happened.
    #[tokio::test]
    async fn swept_deliverable_is_recorded_as_swept() {
        let home = std::env::temp_dir().join(format!("dd-prov-sweep-{}", uuid::Uuid::new_v4()));
        let agent_dir = home.join("agents").join("ops");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::write(agent_dir.join("總覽.docx"), minimal_zip_bytes()).unwrap();
        let sender = RecordingSender {
            docs: Arc::new(Mutex::new(Vec::new())),
            texts: Arc::new(Mutex::new(Vec::new())),
            fail_docs: false,
        };
        assert_eq!(
            sweep_undeclared_deliverables(&agent_dir, &home, &sender).await,
            1
        );
        let idx = crate::artifacts::provenance_index(&home, Some("ops"));
        assert_eq!(idx.len(), 1);
        assert_eq!(
            idx.values().next().unwrap().origin,
            crate::artifacts::ArtifactOrigin::Swept
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn process_deliverables_degrades_on_send_failure() {
        let home = std::env::temp_dir().join(format!("dd-proc-fail-{}", uuid::Uuid::new_v4()));
        let agent_dir = home.join("agents").join("a");
        std::fs::create_dir_all(&agent_dir).unwrap();
        let file = agent_dir.join("out.docx");
        // A valid zip so this test actually reaches `send_document` (and its
        // simulated failure) rather than being rejected earlier by the
        // WP-4H delivery gate — the assertions below are about the
        // send-failure degrade path, not the gate.
        std::fs::write(&file, minimal_zip_bytes()).unwrap();

        let sender = RecordingSender {
            docs: Arc::new(Mutex::new(Vec::new())),
            texts: Arc::new(Mutex::new(Vec::new())),
            fail_docs: true,
        };

        let reply = format!("完成。\n📎DELIVER:{}", file.to_str().unwrap());
        let out = process_deliverables(&reply, &agent_dir, &home, &sender).await;
        // Text kept + honest note naming only the file.
        assert!(out.starts_with("完成。"));
        assert!(out.contains("\u{7db2}\u{9801}\u{7248}\u{6a94}\u{6848}\u{9801}\u{4e0b}\u{8f09}"));
        assert!(out.contains("out.docx"));
        assert!(!out.contains(file.to_str().unwrap()));

        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn history_deliverables_archive_without_exposing_markers_or_paths() {
        let home = tempfile::tempdir().unwrap();
        let agent = home.path().join("agents/a");
        std::fs::create_dir_all(&agent).unwrap();
        let file = agent.join("report.docx");
        std::fs::write(&file, minimal_zip_bytes()).unwrap();
        let reply = process_history_deliverables(
            &format!("完成\n📎DELIVER:{}", file.display()), &agent, home.path(),
        ).await;
        assert!(reply.contains("report.docx"));
        assert!(reply.contains("檔案頁下載"));
        assert!(!reply.contains("DELIVER:"));
        assert!(!reply.contains(home.path().to_str().unwrap()));
        assert_eq!(std::fs::read_dir(agent.join("attachments")).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn process_deliverables_no_marker_is_byte_identical() {
        let home = std::env::temp_dir().join(format!("dd-proc-nm-{}", uuid::Uuid::new_v4()));
        let agent_dir = home.join("agents").join("a");
        std::fs::create_dir_all(&agent_dir).unwrap();
        let sender = RecordingSender {
            docs: Arc::new(Mutex::new(Vec::new())),
            texts: Arc::new(Mutex::new(Vec::new())),
            fail_docs: false,
        };
        let reply = "一般回覆，沒有附件。\n第二行。";
        let out = process_deliverables(reply, &agent_dir, &home, &sender).await;
        assert_eq!(out, reply);
        let _ = std::fs::remove_dir_all(&home);
    }

    // ── undeclared-deliverable sweep ────────────────────────────────

    #[test]
    fn rm263_sweep_settings_are_strict_and_reloaded_per_reply() {
        let home = tempfile::tempdir().unwrap();
        assert!(!undeclared_sweep_enabled_for_channel(home.path(), "telegram"));
        for config in ["[office", "office = true", "[office]\nundeclared_file_sweep = true",
            "channels = false\n[office.undeclared_file_sweep]\ntelegram = true",
            "[office.undeclared_file_sweep]\ntelegram = 'yes'",
            "[office.undeclared_file_sweep]\ntelegram = false",
            "[office.undeclared_file_sweep]\nslack = true"]
        {
            std::fs::write(home.path().join("config.toml"), config).unwrap();
            assert!(!undeclared_sweep_enabled_for_channel(home.path(), "telegram"), "{config}");
        }
        std::fs::write(home.path().join("config.toml"), "[office.undeclared_file_sweep]\ntelegram = true\nunknown = true").unwrap();
        assert!(undeclared_sweep_enabled_for_channel(home.path(), "telegram"));
        assert!(!undeclared_sweep_enabled_for_channel(home.path(), "unknown"));
    }

    #[test]
    fn reply_mentions_document_gate() {
        assert!(reply_mentions_document("Word 檔已產出：report.docx"));
        assert!(reply_mentions_document("已完成簡報初稿"));
        assert!(reply_mentions_document("The Excel summary is ready"));
        assert!(!reply_mentions_document("今天天氣不錯，行程已確認"));
    }

    #[test]
    fn sweep_candidates_picks_recent_office_files_only() {
        let home = std::env::temp_dir().join(format!("dd-sweep-{}", uuid::Uuid::new_v4()));
        let agent_dir = home.join("agents").join("a");
        std::fs::create_dir_all(agent_dir.join("attachments")).unwrap();
        std::fs::create_dir_all(agent_dir.join("out")).unwrap();

        // Fresh deliverable in the workdir root + one in a subdir.
        std::fs::write(agent_dir.join("報告.docx"), b"d1").unwrap();
        std::fs::write(agent_dir.join("out").join("data.xlsx"), b"d2").unwrap();
        // Internal-state file types are never swept.
        std::fs::write(agent_dir.join("SOUL.md"), b"soul").unwrap();
        std::fs::write(agent_dir.join("state.json"), b"{}").unwrap();
        // Files already under attachments/ are archives, not candidates.
        std::fs::write(agent_dir.join("attachments").join("old.docx"), b"a").unwrap();

        let got = sweep_candidates(&agent_dir);
        let names: Vec<String> = got
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(got.len(), 2, "got: {names:?}");
        assert!(names.contains(&"報告.docx".to_string()));
        assert!(names.contains(&"data.xlsx".to_string()));
        let _ = std::fs::remove_dir_all(&home);
    }

    /// M1: the marker-less sweep has no conversation ownership, so a fresh
    /// image in the shared employee directory must never be swept into a
    /// reply. The same image is delivered once a reply declares it.
    #[tokio::test]
    async fn images_are_delivered_only_with_an_explicit_marker() {
        let home = tempfile::tempdir().unwrap();
        let agent = home.path().join("agents/a");
        std::fs::create_dir_all(&agent).unwrap();
        let png = b"\x89PNG\r\n\x1a\nconversation-a-chart".to_vec();
        for ext in ["png", "jpg", "jpeg", "gif", "webp"] {
            let image = agent.join(format!("chart.{ext}"));
            std::fs::write(&image, &png).unwrap();
            assert!(sweep_candidates(&agent).is_empty(), "{ext} must not be a sweep candidate");
            std::fs::remove_file(image).unwrap();
        }

        let image = agent.join("chart.png");
        std::fs::write(&image, &png).unwrap();
        let docs = Arc::new(Mutex::new(Vec::new()));
        let sender = RecordingSender {
            docs: docs.clone(),
            texts: Arc::new(Mutex::new(Vec::new())),
            fail_docs: false,
        };
        // Conversation B: a reply that talks about a produced file but carries
        // no marker gets nothing.
        assert_eq!(sweep_undeclared_deliverables(&agent, home.path(), &sender).await, 0);
        assert!(docs.lock().unwrap().is_empty());

        // Conversation A declares its image → delivered.
        let reply = format!("圖表完成。\n📎DELIVER:{}", image.display());
        let out = process_deliverables(&reply, &agent, home.path(), &sender).await;
        assert_eq!(out, "圖表完成。");
        let sent = docs.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, "chart.png");
        assert_eq!(sent[0].1, "image/png");
        assert_eq!(sent[0].2, png.len());
    }

    #[cfg(unix)]
    fn sandbox_refusal_fixture() -> (tempfile::TempDir, PathBuf, PathBuf, RecordingSender, Arc<Mutex<Vec<(String, String, usize)>>>) {
        let home = tempfile::tempdir().unwrap();
        let agent = home.path().join("agents/a");
        std::fs::create_dir_all(&agent).unwrap();
        let outside = home.path().join("host-secret");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.docx"), minimal_zip_bytes()).unwrap();
        let docs = Arc::new(Mutex::new(Vec::new()));
        let sender = RecordingSender {
            docs: docs.clone(),
            texts: Arc::new(Mutex::new(Vec::new())),
            fail_docs: false,
        };
        (home, agent, outside, sender, docs)
    }

    /// M2: a symlink as the final component is refused by the no-follow
    /// open, both declared and swept.
    #[cfg(unix)]
    #[tokio::test]
    async fn deliver_refuses_symlink_at_final_component() {
        let (home, agent, outside, sender, docs) = sandbox_refusal_fixture();
        let link = agent.join("report.docx");
        std::os::unix::fs::symlink(outside.join("secret.docx"), &link).unwrap();

        assert!(validate_deliver_path(link.to_str().unwrap(), &agent, home.path()).is_err());
        let reply = format!("完成。\n📎DELIVER:{}", link.display());
        let out = process_deliverables(&reply, &agent, home.path(), &sender).await;
        assert!(out.contains("\u{7121}\u{6cd5}\u{5728}\u{6b64}\u{4ea4}\u{4ed8}"), "{out}");
        assert_eq!(sweep_undeclared_deliverables(&agent, home.path(), &sender).await, 0);
        assert!(docs.lock().unwrap().is_empty());
        assert!(!agent.join("attachments").exists() || std::fs::read_dir(agent.join("attachments")).unwrap().next().is_none());
    }

    /// M2: a symlinked intermediate directory inside the agent root is
    /// refused, even though the final component is a real regular file.
    #[cfg(unix)]
    #[tokio::test]
    async fn deliver_refuses_symlinked_intermediate_directory() {
        let (home, agent, outside, sender, docs) = sandbox_refusal_fixture();
        std::os::unix::fs::symlink(&outside, agent.join("out")).unwrap();
        let through_link = agent.join("out").join("secret.docx");

        assert!(validate_deliver_path(through_link.to_str().unwrap(), &agent, home.path()).is_err());
        let reply = format!("完成。\n📎DELIVER:{}", through_link.display());
        let out = process_deliverables(&reply, &agent, home.path(), &sender).await;
        assert!(out.contains("\u{7121}\u{6cd5}\u{5728}\u{6b64}\u{4ea4}\u{4ed8}"), "{out}");
        assert!(docs.lock().unwrap().is_empty());
    }

    /// M2: a hard link to a file outside the sandbox cannot stand in for a
    /// produced file (checked on the opened handle).
    #[cfg(unix)]
    #[tokio::test]
    async fn deliver_refuses_hard_linked_file() {
        let (home, agent, outside, sender, docs) = sandbox_refusal_fixture();
        let linked = agent.join("report.docx");
        std::fs::hard_link(outside.join("secret.docx"), &linked).unwrap();

        let reply = format!("完成。\n📎DELIVER:{}", linked.display());
        let out = process_deliverables(&reply, &agent, home.path(), &sender).await;
        assert!(out.contains("\u{7121}\u{6cd5}\u{5728}\u{6b64}\u{4ea4}\u{4ed8}"), "{out}");
        assert!(docs.lock().unwrap().is_empty());
    }

    /// M2: an oversize file is refused from the handle's `fstat` before any
    /// read (a sparse file: reading it all would allocate the full size).
    #[tokio::test]
    async fn deliver_refuses_oversize_file_without_reading_it() {
        let home = tempfile::tempdir().unwrap();
        let agent = home.path().join("agents/a");
        std::fs::create_dir_all(&agent).unwrap();
        let big = agent.join("huge.pdf");
        std::fs::File::create(&big).unwrap().set_len(MAX_FILE_SIZE + 1).unwrap();

        let err = stage_deliverable(
            big.to_str().unwrap(),
            &agent,
            home.path(),
            crate::artifacts::ArtifactOrigin::Declared,
            Some("recording"),
        )
        .await
        .err()
        .expect("oversize file must be refused");
        assert!(err.contains("too large"), "{err}");
        assert!(!agent.join("attachments").exists());

        // The refusal comes from the opened handle's metadata.
        let (_, file) = open_deliverable(big.to_str().unwrap(), &agent, home.path()).unwrap();
        let err = read_opened_deliverable(file).unwrap_err();
        assert!(err.contains("too large"), "{err}");
    }

    #[test]
    fn sweep_skips_already_archived_copy() {
        let home = std::env::temp_dir().join(format!("dd-sweep-dup-{}", uuid::Uuid::new_v4()));
        let agent_dir = home.join("agents").join("a");
        std::fs::create_dir_all(agent_dir.join("attachments")).unwrap();
        // Workdir file whose archived copy (same sanitized name + size)
        // already exists — a previous turn delivered it.
        std::fs::write(agent_dir.join("report.docx"), b"same-bytes").unwrap();
        std::fs::write(
            agent_dir
                .join("attachments")
                .join("1785000000000_report.docx"),
            b"same-bytes",
        )
        .unwrap();
        assert!(sweep_candidates(&agent_dir).is_empty());

        // Changed content (different size) → delivered again.
        std::fs::write(agent_dir.join("report.docx"), b"same-bytes-v2!").unwrap();
        assert_eq!(sweep_candidates(&agent_dir).len(), 1);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn sweep_delivers_and_archives_undeclared_file() {
        let home = std::env::temp_dir().join(format!("dd-sweep-send-{}", uuid::Uuid::new_v4()));
        let agent_dir = home.join("agents").join("a");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::write(agent_dir.join("總覽.docx"), minimal_zip_bytes()).unwrap();
        let docs = Arc::new(Mutex::new(Vec::new()));
        let sender = RecordingSender {
            docs: docs.clone(),
            texts: Arc::new(Mutex::new(Vec::new())),
            fail_docs: false,
        };
        let sent = sweep_undeclared_deliverables(&agent_dir, &home, &sender).await;
        assert_eq!(sent, 1);
        assert_eq!(docs.lock().unwrap().len(), 1);
        // Archived copy exists → an immediate second sweep is a no-op.
        let sent2 = sweep_undeclared_deliverables(&agent_dir, &home, &sender).await;
        assert_eq!(sent2, 0, "dedup against the archive must hold");
        let _ = std::fs::remove_dir_all(&home);
    }

    // ── WP-4H: delivery gate integration (end-to-end through deliver_one) ──

    /// A hard-failing file (here: 0 bytes) must never reach `send_document`
    /// or the attachments/ archive, and the reply text must still tell the
    /// human user why nothing arrived — the existing degrade-to-text-note
    /// path is how the gate's rejection reaches the user, since the agent's
    /// own turn has already ended by the time this runs.
    #[tokio::test]
    async fn process_deliverables_blocks_empty_file_end_to_end() {
        let home = std::env::temp_dir().join(format!("dd-gate-e2e-{}", uuid::Uuid::new_v4()));
        let agent_dir = home.join("agents").join("a");
        std::fs::create_dir_all(&agent_dir).unwrap();
        let file = agent_dir.join("empty.docx");
        std::fs::write(&file, b"").unwrap();

        let docs = Arc::new(Mutex::new(Vec::new()));
        let sender = RecordingSender {
            docs: docs.clone(),
            texts: Arc::new(Mutex::new(Vec::new())),
            fail_docs: false,
        };

        let reply = format!("已完成。\n📎DELIVER:{}", file.to_str().unwrap());
        let out = process_deliverables(&reply, &agent_dir, &home, &sender).await;

        // Nothing was sent through the channel.
        assert!(docs.lock().unwrap().is_empty());
        // Nothing was archived either — a rejected file isn't a delivery.
        let archived = std::fs::read_dir(agent_dir.join("attachments"))
            .map(|d| d.count())
            .unwrap_or(0);
        assert_eq!(archived, 0, "a hard-rejected file must not be archived");
        // The user still learns something was attempted and why it failed.
        assert!(out.starts_with("已完成。"));
        assert!(out.contains("\u{91cd}\u{65b0}\u{7522}\u{751f}\u{6a94}\u{6848}"));
        assert!(!out.contains("\u{7db2}\u{9801}\u{7248}\u{6a94}\u{6848}\u{9801}\u{4e0b}\u{8f09}"));
        assert!(out.contains("empty.docx"), "{out}");
        assert!(!out.contains(file.to_str().unwrap()), "{out}");

        let _ = std::fs::remove_dir_all(&home);
    }

    /// `[office] delivery_gate = false` restores pre-WP-4H behavior: even an
    /// empty file is sent through untouched.
    #[tokio::test]
    async fn process_deliverables_gate_disabled_sends_even_broken_file() {
        let home = std::env::temp_dir().join(format!("dd-gate-off-e2e-{}", uuid::Uuid::new_v4()));
        let agent_dir = home.join("agents").join("a");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::write(
            &home.join("config.toml"),
            "[office]\ndelivery_gate = false\n",
        )
        .unwrap();
        let file = agent_dir.join("empty.docx");
        std::fs::write(&file, b"").unwrap();

        let docs = Arc::new(Mutex::new(Vec::new()));
        let sender = RecordingSender {
            docs: docs.clone(),
            texts: Arc::new(Mutex::new(Vec::new())),
            fail_docs: false,
        };

        let reply = format!("已完成。\n📎DELIVER:{}", file.to_str().unwrap());
        let out = process_deliverables(&reply, &agent_dir, &home, &sender).await;

        assert_eq!(
            docs.lock().unwrap().len(),
            1,
            "gate off must let even a broken file through"
        );
        assert_eq!(out, "已完成。");

        let _ = std::fs::remove_dir_all(&home);
    }
}
