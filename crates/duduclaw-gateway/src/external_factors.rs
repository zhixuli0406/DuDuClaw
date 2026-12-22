//! External factors collector for the evolution engine.
//!
//! Gathers signals from outside the agent's own conversation history
//! to enrich reflection with real-world context.

use std::path::Path;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::info;

use duduclaw_core::types::ExternalFactorsConfig;

/// Collected external context for a single reflection cycle.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalContext {
    /// User feedback signals since last reflection.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub user_feedback: Vec<FeedbackSignal>,
    /// Security events relevant to this agent.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub security_events: Vec<SecurityEvent>,
    /// Channel performance metrics.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_metrics: Option<ChannelMetrics>,
    /// Business context from Odoo or external systems.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub business_context: Vec<BusinessSignal>,
    /// Peer agent observations.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub peer_signals: Vec<PeerSignal>,
}

impl ExternalContext {
    pub fn empty() -> Self {
        Self {
            user_feedback: Vec::new(),
            security_events: Vec::new(),
            channel_metrics: None,
            business_context: Vec::new(),
            peer_signals: Vec::new(),
        }
    }

    /// Check if there's anything meaningful to include.
    pub fn has_content(&self) -> bool {
        !self.user_feedback.is_empty()
            || !self.security_events.is_empty()
            || self.channel_metrics.is_some()
            || !self.business_context.is_empty()
            || !self.peer_signals.is_empty()
    }

    /// Convert to a text prompt addendum for the evolution engine.
    pub fn to_prompt(&self) -> String {
        if !self.has_content() {
            return String::new();
        }

        let mut sections = Vec::new();

        if !self.user_feedback.is_empty() {
            let mut lines = vec!["## User Feedback Signals".to_string()];
            for fb in &self.user_feedback {
                let icon = match fb.signal_type.as_str() {
                    "positive" => "+",
                    "negative" => "-",
                    "correction" => "~",
                    _ => "?",
                };
                lines.push(format!("[{icon}] {}: {}", fb.channel, fb.detail));
            }
            sections.push(lines.join("\n"));
        }

        if !self.security_events.is_empty() {
            let mut lines = vec!["## Security Events".to_string()];
            for evt in &self.security_events {
                lines.push(format!(
                    "[{}] {}: {}",
                    evt.severity, evt.event_type, evt.summary
                ));
            }
            sections.push(lines.join("\n"));
        }

        if let Some(metrics) = &self.channel_metrics {
            sections.push(format!(
                "## Channel Metrics\n\
                 Messages handled: {}\n\
                 Avg response time: {:.1}s\n\
                 Error rate: {:.1}%\n\
                 Active channels: {}",
                metrics.messages_handled,
                metrics.avg_response_time_ms as f64 / 1000.0,
                metrics.error_rate_pct,
                metrics.active_channels,
            ));
        }

        if !self.business_context.is_empty() {
            let mut lines = vec!["## Business Context".to_string()];
            for sig in &self.business_context {
                lines.push(format!("[{}] {}: {}", sig.source, sig.metric, sig.value));
            }
            sections.push(lines.join("\n"));
        }

        if !self.peer_signals.is_empty() {
            let mut lines = vec!["## Peer Agent Observations".to_string()];
            for peer in &self.peer_signals {
                lines.push(format!(
                    "{} ({}): {} tasks, {:.0}% success",
                    peer.agent_id,
                    peer.role,
                    peer.tasks_completed,
                    peer.success_rate * 100.0
                ));
            }
            sections.push(lines.join("\n"));
        }

        format!("\n---\n# External Context\n{}", sections.join("\n\n"))
    }
}

// ── Signal types ────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedbackSignal {
    pub signal_type: String, // positive, negative, correction
    pub channel: String,
    pub detail: String,
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecurityEvent {
    pub event_type: String,
    pub severity: String,
    pub summary: String,
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelMetrics {
    pub messages_handled: u64,
    pub avg_response_time_ms: u64,
    pub error_rate_pct: f64,
    pub active_channels: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusinessSignal {
    pub source: String, // odoo, webhook, manual
    pub metric: String,
    pub value: String,
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerSignal {
    pub agent_id: String,
    pub role: String,
    pub tasks_completed: u32,
    pub success_rate: f64,
}

// ── Collector ───────────────────────────────────────────────

/// Collect external factors for an agent's reflection.
pub async fn collect_external_factors(
    home_dir: &Path,
    agent_id: &str,
    config: &ExternalFactorsConfig,
) -> ExternalContext {
    let mut ctx = ExternalContext::empty();

    if config.user_feedback {
        ctx.user_feedback = collect_user_feedback(home_dir, agent_id).await;
    }

    if config.security_events {
        ctx.security_events = collect_security_events(home_dir, agent_id).await;
    }

    if config.channel_metrics {
        ctx.channel_metrics = collect_channel_metrics(home_dir).await;
    }

    if config.business_context {
        ctx.business_context = collect_business_context(home_dir).await;
    }

    if config.peer_signals {
        ctx.peer_signals = collect_peer_signals(home_dir, agent_id).await;
    }

    if ctx.has_content() {
        info!(
            agent = agent_id,
            "External factors collected for reflection"
        );
    }

    ctx
}

// ── Individual collectors ───────────────────────────────────

/// Maximum feedback.jsonl file size before truncation (5 MB).
const MAX_FEEDBACK_SIZE: u64 = 5 * 1024 * 1024;
/// Number of trailing lines retained when truncating feedback.jsonl.
const FEEDBACK_TRUNCATE_KEEP_LINES: usize = 1000;

/// Collect user feedback from bus_queue (thumbs up/down, corrections).
async fn collect_user_feedback(home_dir: &Path, agent_id: &str) -> Vec<FeedbackSignal> {
    let feedback_path = home_dir.join("feedback.jsonl");

    // Truncate if file exceeds size limit (BE-M3)
    if let Ok(meta) = tokio::fs::metadata(&feedback_path).await {
        if meta.len() > MAX_FEEDBACK_SIZE {
            tracing::warn!(
                size = meta.len(),
                "feedback.jsonl exceeds {}MB — truncating old entries",
                MAX_FEEDBACK_SIZE / 1024 / 1024
            );
            let truncate_path = feedback_path.clone();
            match tokio::task::spawn_blocking(move || {
                truncate_feedback_log(
                    &truncate_path,
                    MAX_FEEDBACK_SIZE,
                    FEEDBACK_TRUNCATE_KEEP_LINES,
                )
            })
            .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    tracing::warn!(
                        path = %feedback_path.display(),
                        %error,
                        "Failed to truncate feedback.jsonl; keeping original file"
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        path = %feedback_path.display(),
                        %error,
                        "Feedback truncation task failed; keeping original file"
                    );
                }
            }
        }
    }

    let content = match tokio::fs::read_to_string(&feedback_path).await {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };

    let since = (Utc::now() - chrono::Duration::hours(24)).to_rfc3339();
    content
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|v| {
            v.get("agent_id").and_then(|a| a.as_str()) == Some(agent_id)
                && v.get("timestamp")
                    .and_then(|t| t.as_str())
                    .is_some_and(|t| t > since.as_str())
        })
        .map(|v| FeedbackSignal {
            signal_type: feedback_signal_kind(&v).to_string(),
            channel: v["channel"].as_str().unwrap_or("").to_string(),
            detail: v["detail"].as_str().unwrap_or("").to_string(),
            timestamp: v["timestamp"].as_str().unwrap_or("").to_string(),
        })
        .collect()
}

/// The discriminator of one `feedback.jsonl` row.
///
/// `type` is canonical (what [`submit_feedback`] writes). `signal_type` is the
/// legacy spelling that `skill_lifecycle::gap` and the synthesis trigger used
/// until 2026-09 — rows written before that fix are still on disk, so both
/// spellings are accepted here rather than silently degrading to `unknown`
/// (H2). Same fallback order `handlers.rs`'s Activity-Feed reader already uses.
pub(crate) fn feedback_signal_kind(v: &serde_json::Value) -> &str {
    v.get("type")
        .or_else(|| v.get("signal_type"))
        .and_then(|t| t.as_str())
        .unwrap_or("unknown")
}

/// Collect security events from the audit log.
async fn collect_security_events(home_dir: &Path, agent_id: &str) -> Vec<SecurityEvent> {
    let events = duduclaw_security::audit::read_recent_events(home_dir, 20);
    events
        .into_iter()
        .filter(|e| e.agent_id == agent_id || e.agent_id == "*")
        .map(|e| SecurityEvent {
            event_type: e.event_type,
            severity: format!("{:?}", e.severity),
            summary: e.details.to_string().chars().take(100).collect(),
            timestamp: e.timestamp,
        })
        .collect()
}

/// Collect channel activity metrics from session DB.
async fn collect_channel_metrics(home_dir: &Path) -> Option<ChannelMetrics> {
    // Read from a metrics file that channel bots write to
    let metrics_path = home_dir.join("channel_metrics.json");
    let content = tokio::fs::read_to_string(&metrics_path).await.ok()?;
    serde_json::from_str(&content).ok()
}

/// Collect business context from Odoo events or external webhooks.
async fn collect_business_context(home_dir: &Path) -> Vec<BusinessSignal> {
    let queue_path = home_dir.join("bus_queue.jsonl");
    let content = match tokio::fs::read_to_string(&queue_path).await {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };

    let since = (Utc::now() - chrono::Duration::hours(24)).to_rfc3339();
    content
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|v| {
            v.get("type").and_then(|t| t.as_str()) == Some("odoo_event")
                && v.get("timestamp")
                    .and_then(|t| t.as_str())
                    .is_some_and(|t| t > since.as_str())
        })
        .map(|v| BusinessSignal {
            source: "odoo".to_string(),
            metric: v["event_type"].as_str().unwrap_or("").to_string(),
            value: v["data"].to_string().chars().take(100).collect(),
            timestamp: v["timestamp"].as_str().unwrap_or("").to_string(),
        })
        .collect()
}

/// Collect peer agent performance signals.
async fn collect_peer_signals(home_dir: &Path, self_agent_id: &str) -> Vec<PeerSignal> {
    let agents_dir = home_dir.join("agents");
    let mut entries = match tokio::fs::read_dir(&agents_dir).await {
        Ok(e) => e,
        Err(_) => return Vec::new(),
    };

    let mut peers = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }

        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        if name == self_agent_id || name.starts_with('_') {
            continue;
        }

        let toml_path = path.join("agent.toml");
        if let Ok(content) = tokio::fs::read_to_string(&toml_path).await {
            if let Ok(config) = toml::from_str::<duduclaw_core::types::AgentConfig>(&content) {
                peers.push(PeerSignal {
                    agent_id: name,
                    role: format!("{:?}", config.agent.role),
                    tasks_completed: 0, // Would be populated from actual metrics
                    success_rate: 0.0,
                });
            }
        }
    }

    peers
}

// ── MCP tool: submit user feedback ──────────────────────────

/// Write a feedback signal to feedback.jsonl.
pub async fn submit_feedback(
    home_dir: &Path,
    agent_id: &str,
    signal_type: &str,
    channel: &str,
    detail: &str,
) -> Result<(), String> {
    let path = home_dir.join("feedback.jsonl");
    let entry = json!({
        "agent_id": agent_id,
        "type": signal_type,
        "channel": channel,
        "detail": detail,
        "timestamp": Utc::now().to_rfc3339(),
    });

    let line = serde_json::to_string(&entry).map_err(|e| format!("Serialize: {e}"))?;

    let log_path = path.clone();
    let error =
        match tokio::task::spawn_blocking(move || append_feedback_record(&path, &line)).await {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(error)) => format!("Feedback append or flush failed: {error}"),
            Err(error) => format!("Feedback writer task failed: {error}"),
        };
    tracing::warn!(path = %log_path.display(), %error, "Failed to write feedback record");
    Err(error)
}

/// Keep the last `keep_lines` of `feedback.jsonl` under the shared sidecar lock
/// whenever the re-measured file size still exceeds `max_bytes`.
fn truncate_feedback_log(path: &Path, max_bytes: u64, keep_lines: usize) -> std::io::Result<bool> {
    truncate_feedback_log_with(path, max_bytes, keep_lines, replace_feedback_file_atomically)
}

fn truncate_feedback_log_with(
    path: &Path,
    max_bytes: u64,
    keep_lines: usize,
    replace: impl FnOnce(&Path, &[u8]) -> std::io::Result<()>,
) -> std::io::Result<bool> {
    duduclaw_core::with_file_lock(path, || {
        let meta = match std::fs::metadata(path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        if meta.len() <= max_bytes {
            return Ok(false);
        }
        let content = std::fs::read_to_string(path)?;
        let lines: Vec<&str> = content.lines().collect();
        let keep = lines.len().saturating_sub(keep_lines);
        let mut truncated = lines[keep..].join("\n");
        if !truncated.is_empty() {
            truncated.push('\n');
        }
        replace(path, truncated.as_bytes())?;
        Ok(true)
    })
}

fn write_feedback_bytes<W: std::io::Write>(writer: &mut W, bytes: &[u8]) -> std::io::Result<()> {
    writer.write_all(bytes)?;
    writer.flush()
}

fn replace_feedback_file_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let tmp_path = parent.join(format!(".feedback.jsonl.tmp.{}", uuid::Uuid::new_v4()));
    replace_feedback_file_at(path, &tmp_path, bytes, |file, data| {
        let mut writer = std::io::BufWriter::new(file);
        write_feedback_bytes(&mut writer, data)
    })
}

fn replace_feedback_file_at(
    path: &Path,
    tmp_path: &Path,
    bytes: &[u8],
    write_fn: impl FnOnce(std::fs::File, &[u8]) -> std::io::Result<()>,
) -> std::io::Result<()> {
    // Exclusively create the temp file first; if open fails we do not own
    // `tmp_path` and must never remove whatever already exists there.
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(tmp_path)?;
    if let Err(error) = write_fn(file, bytes) {
        let _ = std::fs::remove_file(tmp_path);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(tmp_path, path) {
        let _ = std::fs::remove_file(tmp_path);
        return Err(error);
    }
    Ok(())
}

/// Append a complete record under the shared feedback.jsonl.lock sidecar.
pub(crate) fn append_feedback_record(path: &Path, line: &str) -> std::io::Result<()> {
    use std::io::Write;

    duduclaw_core::with_file_lock(path, || {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        let mut writer = std::io::BufWriter::new(file);
        writer.write_all(format!("{line}\n").as_bytes())?;
        writer.flush()
    })
}

#[cfg(test)]
mod feedback_write_tests {
    use super::*;

    struct FailingWriter {
        fail_write: bool,
        fail_flush: bool,
    }

    impl std::io::Write for FailingWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.fail_write {
                Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "write failed",
                ))
            } else {
                Ok(buf.len())
            }
        }

        fn flush(&mut self) -> std::io::Result<()> {
            if self.fail_flush {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "flush failed",
                ))
            } else {
                Ok(())
            }
        }
    }

    #[tokio::test]
    async fn submit_feedback_reports_open_failure() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("feedback.jsonl")).unwrap();
        let error = submit_feedback(home.path(), "worker", "rating", "test", "good")
            .await
            .unwrap_err();
        assert!(error.contains("Feedback append or flush failed"), "{error}");
    }

    #[test]
    fn feedback_writer_uses_the_shared_sidecar_and_appends_complete_rows() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("feedback.jsonl");
        let lock = duduclaw_core::fs_lock::lock_exclusive(&path).unwrap();
        let error = duduclaw_core::fs_lock::with_lock_deadline(
            std::time::Instant::now() + std::time::Duration::from_millis(25),
            || append_feedback_record(&path, "{}"),
        )
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        assert!(!path.exists());
        drop(lock);

        let first = json!({"detail": "a".repeat(128 * 1024)}).to_string();
        let second = json!({"detail": "second\nrecord"}).to_string();
        append_feedback_record(&path, &first).unwrap();
        append_feedback_record(&path, &second).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{first}\n{second}\n"),
        );
    }

    #[test]
    fn truncate_preserves_trailing_lf_so_subsequent_append_parses_line_by_line() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("feedback.jsonl");
        for idx in 0..5 {
            let row = json!({"seq": idx, "detail": format!("row-{idx}")}).to_string();
            append_feedback_record(&path, &row).unwrap();
        }
        assert!(truncate_feedback_log(&path, 10, 3).unwrap());
        let after_truncate = std::fs::read_to_string(&path).unwrap();
        assert!(after_truncate.ends_with('\n'));
        assert_eq!(after_truncate.lines().count(), 3);

        let appended = json!({"seq": 5, "detail": "after-truncate"}).to_string();
        append_feedback_record(&path, &appended).unwrap();
        let parsed: Vec<u64> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| {
                serde_json::from_str::<serde_json::Value>(line).unwrap()["seq"]
                    .as_u64()
                    .unwrap()
            })
            .collect();
        assert_eq!(parsed, vec![2, 3, 4, 5]);
        assert!(!truncate_feedback_log(&path, 1024 * 1024, 3).unwrap());
    }

    #[test]
    fn truncate_and_append_share_sidecar_lock() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("feedback.jsonl");
        for idx in 0..4 {
            append_feedback_record(&path, &json!({"seq": idx}).to_string()).unwrap();
        }
        let original = std::fs::read_to_string(&path).unwrap();
        let lock = duduclaw_core::fs_lock::lock_exclusive(&path).unwrap();
        let error = duduclaw_core::fs_lock::with_lock_deadline(
            std::time::Instant::now() + std::time::Duration::from_millis(25),
            || truncate_feedback_log(&path, 1, 2),
        )
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        drop(lock);

        let truncated = truncate_feedback_log_with(&path, 1, 2, |target, bytes| {
            let append_err = duduclaw_core::fs_lock::with_lock_deadline(
                std::time::Instant::now() + std::time::Duration::from_millis(25),
                || append_feedback_record(target, r#"{"seq":99}"#),
            )
            .unwrap_err();
            assert_eq!(append_err.kind(), std::io::ErrorKind::TimedOut);
            replace_feedback_file_atomically(target, bytes)
        })
        .unwrap();
        assert!(truncated);
        let kept_seqs: Vec<u64> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| {
                serde_json::from_str::<serde_json::Value>(line).unwrap()["seq"]
                    .as_u64()
                    .unwrap()
            })
            .collect();
        assert_eq!(kept_seqs, vec![2, 3]);
    }

    #[test]
    fn truncate_create_new_collision_preserves_original_and_existing_temp_file() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("feedback.jsonl");
        let original = "{\"seq\":0}\n{\"seq\":1}\n{\"seq\":2}\n";
        std::fs::write(&path, original).unwrap();
        let colliding_tmp = home.path().join(".feedback.jsonl.tmp.existing");
        std::fs::write(&colliding_tmp, "pre-existing-content").unwrap();

        let error = truncate_feedback_log_with(&path, 1, 1, |target, bytes| {
            replace_feedback_file_at(target, &colliding_tmp, bytes, |file, data| {
                let mut writer = std::io::BufWriter::new(file);
                write_feedback_bytes(&mut writer, data)
            })
        })
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        assert_eq!(
            std::fs::read_to_string(&colliding_tmp).unwrap(),
            "pre-existing-content"
        );
    }

    #[test]
    fn truncate_failure_on_write_flush_or_rename_cleans_temp_and_keeps_original() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("feedback.jsonl");
        let original = "{\"seq\":0}\n{\"seq\":1}\n{\"seq\":2}\n";
        std::fs::write(&path, original).unwrap();

        for (fail_write, fail_flush, expected_kind, tmp_name) in [
            (
                true,
                false,
                std::io::ErrorKind::BrokenPipe,
                ".feedback.jsonl.tmp.write-err",
            ),
            (
                false,
                true,
                std::io::ErrorKind::PermissionDenied,
                ".feedback.jsonl.tmp.flush-err",
            ),
        ] {
            let tmp_path = home.path().join(tmp_name);
            let error = truncate_feedback_log_with(&path, 1, 1, |target, bytes| {
                replace_feedback_file_at(target, &tmp_path, bytes, |_file, data| {
                    let mut writer = FailingWriter {
                        fail_write,
                        fail_flush,
                    };
                    write_feedback_bytes(&mut writer, data)
                })
            })
            .unwrap_err();
            assert_eq!(error.kind(), expected_kind);
            assert!(!tmp_path.exists());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        }

        let dir_target = home.path().join("feedback-dir.jsonl");
        std::fs::create_dir(&dir_target).unwrap();
        assert!(replace_feedback_file_atomically(&dir_target, b"{\"seq\":1}\n").is_err());
        assert!(dir_target.is_dir());
        let leftover_temps = std::fs::read_dir(home.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".feedback.jsonl.tmp.")
            })
            .count();
        assert_eq!(leftover_temps, 0);
    }
}
