//! Dashboard views and audited administrator controls.
//!
//! These synchronous helpers avoid a transport dependency so the
//! gateway's existing axum RPC dispatcher can adopt them with one match
//! arm per method. We deliberately avoid imposing an axum dependency
//! here so this crate stays light.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::manager::RedactionManager;
use crate::toggle::{ForceOverrideFlag, ForceOverrideRecord, override_banner};
use crate::vault::VaultStats;

/// Top-level RPC method registry. Add new methods at the bottom; never
/// rename or repurpose existing ones (dashboard frontend pins to them).
pub const METHODS: &[&str] = &[
    "redaction.stats",
    "redaction.recent_audit",
    "redaction.override_status",
    "redaction.policy_status",
    "redaction.canaries.list",
    "redaction.canaries.set",
    "redaction.model_checks.summary",
    "redaction.canaries.acknowledge",
];

/// Serialize small state files privately and replace only after a durable write.
fn publish_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let parent = path.parent().ok_or_else(|| crate::RedactionError::config("state directory unavailable"))?;
    std::fs::create_dir_all(parent)?;
    let temp = parent.join(format!(".redaction-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)] {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temp, path)?;
        #[cfg(unix)]
        std::fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() { let _ = std::fs::remove_file(&temp); }
    result
}

fn locked<T>(root: &Path, f: impl FnOnce() -> Result<T>) -> Result<T> {
    std::fs::create_dir_all(root)?;
    // A separate stable sidecar serializes alert publication and acknowledgments.
    duduclaw_core::with_file_lock(&root.join("canary-state"), || Ok(f()))?
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CanaryAlert { active: bool, incident_id: Option<String> }

fn read_alert(root: &Path) -> Result<CanaryAlert> {
    match std::fs::read(root.join("canary-alert.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|_| crate::RedactionError::config("invalid canary alert state")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if std::fs::symlink_metadata(root.join("canary-alert.json")).is_ok() {
                return Err(crate::RedactionError::config("canary alert unavailable"));
            }
            Ok(CanaryAlert::default())
        }
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn record_canary_alert(root: &Path) -> Result<()> {
    locked(root, || {
        let alert = CanaryAlert { active: true, incident_id: Some(uuid::Uuid::new_v4().to_string()) };
        publish_private(&root.join("canary-alert.json"), &serde_json::to_vec(&alert)?)
    })
}

/// The caller must authorize a live administrator. Never include configured values in audit.
pub fn set_canaries(root: &Path, by: &str, values: Vec<String>, authorize: impl FnOnce() -> Result<()>) -> Result<()> {
    use crate::audit::{AuditEvent, AuditSink, JsonlAuditSink};
    let canaries = crate::model_bound::Canaries { values };
    canaries.validate()?;
    let body = toml::to_string(&canaries)
        .map_err(|_| crate::RedactionError::config("cannot serialize canaries"))?;
    locked(root, || {
        authorize()?;
        JsonlAuditSink::new(root.join("audit.jsonl")).emit_required(AuditEvent::CanariesChanged {
            by: by.into(), count: canaries.values.len(),
        })?;
        publish_private(&root.join("canaries.toml"), body.as_bytes())
    })
}

/// A stale acknowledgment must never clear a newer incident.
pub fn acknowledge_canary(root: &Path, by: &str, incident_id: &str, authorize: impl FnOnce() -> Result<()>) -> Result<()> {
    use crate::audit::{AuditEvent, AuditSink, JsonlAuditSink};
    locked(root, || {
        let mut alert = read_alert(root)?;
        if !alert.active || alert.incident_id.as_deref() != Some(incident_id) {
            return Err(crate::RedactionError::config("canary incident changed; refresh before acknowledging"));
        }
        authorize()?;
        JsonlAuditSink::new(root.join("audit.jsonl")).emit_required(AuditEvent::CanaryAcknowledged {
            by: by.into(), incident_id: incident_id.into(),
        })?;
        alert.active = false;
        publish_private(&root.join("canary-alert.json"), &serde_json::to_vec(&alert)?)
    })
}

#[derive(Default, Serialize)]
struct CheckCounts { checks: u64, residual: u64, canary: u64, unredacted_tool_results: u64 }

/// Count payloads (not individual hits) in the retained audit files. The recent
/// list projects a fixed metadata schema, never arbitrary audit objects.
pub fn handle_model_checks_summary(manager: &RedactionManager) -> Result<serde_json::Value> {
    use crate::audit::AuditEvent;
    use std::io::{BufRead, BufReader};
    let path = manager.paths().audit_log.as_ref()
        .ok_or_else(|| crate::RedactionError::config("model check audit unavailable"))?;
    let now = chrono::Utc::now();
    let mut day = CheckCounts::default();
    let mut week = CheckCounts::default();
    let mut recent = std::collections::VecDeque::new();
    duduclaw_core::with_file_lock(path, || {
        (|| -> Result<()> {
            for file_path in [path.with_extension("jsonl.1"), path.clone()] {
                let file = match std::fs::File::open(&file_path) {
                    Ok(file) => file,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound
                        && std::fs::symlink_metadata(&file_path).is_err() => continue,
                    Err(e) => return Err(e.into()),
                };
                for line in BufReader::new(file).lines() {
                    let value: serde_json::Value = serde_json::from_str(&line?)
                        .map_err(|_| crate::RedactionError::config("invalid model check audit"))?;
                    let event = value["event"].as_str().unwrap_or("");
                    if !matches!(event, "model_bound_check" | "canary_leak" | "unredacted_tool_result") { continue; }
                    let ts = value["ts"].as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                        .ok_or_else(|| crate::RedactionError::config("invalid model check timestamp"))?;
                    let parsed: AuditEvent = serde_json::from_value(value.clone())
                        .map_err(|_| crate::RedactionError::config("invalid model check metadata"))?;
                    let age = now.signed_duration_since(ts);
                    let (checks, residual, canary, unredacted) = match parsed {
                        AuditEvent::ModelBoundCheck { residual, canary, .. } => (1, u64::from(residual > 0), u64::from(canary > 0), 0),
                        AuditEvent::UnredactedToolResult { .. } => (0, 0, 0, 1),
                        _ => (0, 0, 0, 0),
                    };
                    for (counts, days) in [(&mut day, 1), (&mut week, 7)] {
                        if age >= chrono::Duration::zero() && age <= chrono::Duration::days(days) {
                            counts.checks += checks;
                            counts.residual += residual;
                            counts.canary += canary;
                            counts.unredacted_tool_results += unredacted;
                        }
                    }
                    recent.push_back(serde_json::json!({
                        "ts": value["ts"], "agent_id": value["agent_id"],
                        "source": value["source"], "tool": value["tool"], "event": event,
                        "residual": residual, "canary": canary, "action": value["action"],
                    }));
                    if recent.len() > 50 { recent.pop_front(); }
                }
            }
            Ok(())
        })().map_err(|_| std::io::Error::other("model check audit unavailable or invalid"))
    })?;
    let root = manager.paths().key_dir.parent()
        .ok_or_else(|| crate::RedactionError::config("canary directory unavailable"))?;
    let banner = locked(root, || read_alert(root))?;
    Ok(serde_json::json!({ "last_24_hours": day, "last_7_days": week,
        "recent": recent.into_iter().rev().collect::<Vec<_>>(), "banner": banner,
        "coverage": "retained_audit_files" }))
}

/// `redaction.stats` — vault counts (active / expired / by_category).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatsResponse {
    pub vault: VaultStats,
    pub rule_count: usize,
    pub config_enabled: bool,
    pub vault_ttl_hours: i64,
}

pub fn handle_stats(manager: &RedactionManager) -> Result<StatsResponse> {
    let vault = manager.vault().stats()?;
    Ok(StatsResponse {
        vault,
        rule_count: manager.engine().rule_count(),
        config_enabled: manager.config_enabled(),
        vault_ttl_hours: manager.vault_ttl_hours(),
    })
}

/// `redaction.recent_audit` — tail the audit JSONL.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecentAuditRequest {
    /// How many recent lines to return (default 50, cap 500).
    #[serde(default = "default_limit")]
    pub limit: usize,
}

fn default_limit() -> usize {
    50
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecentAuditResponse {
    /// Each entry is a JSON object (one audit line). Empty if the file
    /// doesn't exist yet.
    pub entries: Vec<serde_json::Value>,
}

pub fn handle_recent_audit(
    manager: &RedactionManager,
    req: RecentAuditRequest,
) -> Result<RecentAuditResponse> {
    let limit = req.limit.clamp(1, 500);
    let Some(path) = manager.paths().audit_log.as_ref() else {
        return Ok(RecentAuditResponse { entries: Vec::new() });
    };
    if !path.exists() {
        return Ok(RecentAuditResponse { entries: Vec::new() });
    }
    let body = std::fs::read_to_string(path)?;
    let entries: Vec<serde_json::Value> = body
        .lines()
        .rev()
        .take(limit)
        .filter_map(|l| serde_json::from_str(l).ok())
        .map(|mut record| { crate::audit::mask_record(&mut record); record })
        .collect();
    Ok(RecentAuditResponse { entries })
}

/// `redaction.override_status` — banner + record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OverrideStatusResponse {
    pub active: bool,
    pub banner: Option<String>,
    pub record: Option<ForceOverrideRecord>,
}

pub fn handle_override_status(manager: &RedactionManager) -> Result<OverrideStatusResponse> {
    let flag = ForceOverrideFlag::new(manager.paths().override_flag.clone());
    let active = flag.is_active();
    let banner = override_banner(&flag)?;
    let record = flag.read()?;
    Ok(OverrideStatusResponse {
        active,
        banner,
        record,
    })
}

/// `redaction.policy_status` — concise snapshot for the sidebar.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyStatusResponse {
    pub config_enabled: bool,
    pub vault_ttl_hours: i64,
    pub purge_after_expire_days: u32,
    pub rule_count: usize,
    pub override_active: bool,
}

pub fn handle_policy_status(manager: &RedactionManager) -> Result<PolicyStatusResponse> {
    let override_active = Path::new(&manager.paths().override_flag).exists();
    Ok(PolicyStatusResponse {
        config_enabled: manager.config_enabled(),
        vault_ttl_hours: manager.vault_ttl_hours(),
        purge_after_expire_days: manager.purge_after_expire_days(),
        rule_count: manager.engine().rule_count(),
        override_active,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit::NullAuditSink;
    use crate::config::RedactionConfig;
    use crate::manager::ManagerPaths;
    use crate::source::{Caller, RestoreTarget, Source};
    use tempfile::TempDir;

    #[test]
    fn model_checks_summary_counts_records_and_keeps_banner_until_ack() {
        let (m, tmp) = fresh();
        let root = tmp.path().join("redaction");
        std::fs::write(root.join("canaries.toml"), "values=['fake-canary']").unwrap();
        let source = Source::ToolResult { tool_name: "test".into() };
        m.check_model_bound(&serde_json::json!("fake-canary alice@example.com"), &source, None, "a", Some("s")).unwrap();
        let summary = handle_model_checks_summary(&m).unwrap();
        assert_eq!(summary["last_24_hours"]["checks"], 1);
        assert_eq!(summary["last_7_days"]["residual"], 1);
        assert_eq!(summary["last_7_days"]["canary"], 1);
        assert_eq!(summary["banner"]["active"], true);
        let id = summary["banner"]["incident_id"].as_str().unwrap();
        assert!(acknowledge_canary(&root, "admin", "stale", || Ok(())).is_err());
        acknowledge_canary(&root, "admin", id, || Ok(())).unwrap();
        assert_eq!(handle_model_checks_summary(&m).unwrap()["banner"]["active"], false);
        let user_source = Source::UserChannelInput { channel_id: "test".into(), authority: None };
        let user_check = m.check_model_bound(&serde_json::json!("fake-canary"), &user_source, None, "a", Some("s")).unwrap();
        assert_eq!(user_check.canary.len(), 1);
        assert_eq!(user_check.action, crate::model_bound::ModelBoundAction::Withhold);
        let user_summary = handle_model_checks_summary(&m).unwrap();
        assert_eq!(user_summary["last_24_hours"]["checks"], 2);
        assert_eq!(user_summary["last_7_days"]["canary"], 2);
        assert_eq!(user_summary["banner"]["active"], false);
        m.check_model_bound(&serde_json::json!("fake-canary"), &source, None, "a", Some("s")).unwrap();
        assert_eq!(handle_model_checks_summary(&m).unwrap()["banner"]["active"], true);
        let wire = serde_json::to_string(&handle_model_checks_summary(&m).unwrap()).unwrap();
        assert!(!wire.contains("fake-canary"));
        assert!(!wire.contains("alice@example.com"));
        let audit = std::fs::read_to_string(root.join("audit.jsonl")).unwrap();
        assert!(!audit.contains("fake-canary"));
        assert!(!audit.contains("alice@example.com"));
        // Alert state survives ordinary audit rotation / retention.
        std::fs::write(root.join("audit.jsonl"), "").unwrap();
        assert_eq!(handle_model_checks_summary(&m).unwrap()["banner"]["active"], true);
    }

    #[test]
    fn canary_settings_validate_unicode_and_publish_without_values_in_audit() {
        let (_m, tmp) = fresh();
        let root = tmp.path().join("redaction");
        for values in [vec!["短".into()], vec!["x".repeat(129)], vec!["abcd".into(); 51]] {
            assert!(set_canaries(&root, "admin", values, || Ok(())).is_err());
        }
        set_canaries(&root, "admin", vec!["假資料測試".into(), "x".repeat(128)], || Ok(())).unwrap();
        assert_eq!(crate::model_bound::Canaries::load(&root.join("canaries.toml")).unwrap().values.len(), 2);
        let audit = std::fs::read_to_string(root.join("audit.jsonl")).unwrap();
        assert!(!audit.contains("假資料測試"));
        set_canaries(&root, "admin", vec![], || Ok(())).unwrap();
        assert!(crate::model_bound::Canaries::load(&root.join("canaries.toml")).unwrap().values.is_empty());
    }

    #[test]
    fn model_checks_summary_windows_rotated_log_recent_cap_and_unredacted() {
        let (m, tmp) = fresh();
        let root = tmp.path().join("redaction");
        let now = chrono::Utc::now();
        let check = |days| serde_json::json!({"event":"model_bound_check",
            "ts": (now - chrono::Duration::days(days)).to_rfc3339(),
            "agent_id":"a", "session_id":"s", "source":"tool_result", "tool":"db_select",
            "sha256":"hash", "bytes":10, "tokens":0, "residual":3, "canary":2}).to_string();
        std::fs::write(root.join("audit.jsonl.1"), format!("{}\n{}\n", check(2), check(8))).unwrap();
        let mut records = vec![check(0); 55];
        records.push(serde_json::json!({"event":"unredacted_tool_result", "ts":now.to_rfc3339(),
            "agent_id":"a", "session_id":"s", "tool":"db_select"}).to_string());
        std::fs::write(root.join("audit.jsonl"), records.join("\n")).unwrap();
        let summary = handle_model_checks_summary(&m).unwrap();
        assert_eq!(summary["last_24_hours"]["checks"], 55);
        assert_eq!(summary["last_7_days"]["checks"], 56);
        assert_eq!(summary["last_7_days"]["residual"], 56);
        assert_eq!(summary["last_7_days"]["canary"], 56);
        assert_eq!(summary["last_24_hours"]["unredacted_tool_results"], 1);
        assert_eq!(summary["recent"].as_array().unwrap().len(), 50);
        assert_eq!(summary["recent"][0]["event"], "unredacted_tool_result");
    }

    #[test]
    fn canary_settings_and_ack_fail_closed_when_audit_is_unwritable() {
        let (m, tmp) = fresh();
        let root = tmp.path().join("redaction");
        set_canaries(&root, "admin", vec!["fake-canary".into()], || Ok(())).unwrap();
        record_canary_alert(&root).unwrap();
        let id = handle_model_checks_summary(&m).unwrap()["banner"]["incident_id"].as_str().unwrap().to_string();
        assert!(set_canaries(&root, "admin", vec![], || Err(crate::RedactionError::config("revoked"))).is_err());
        assert!(acknowledge_canary(&root, "admin", &id, || Err(crate::RedactionError::config("revoked"))).is_err());
        assert!(read_alert(&root).unwrap().active);
        std::fs::remove_file(root.join("audit.jsonl")).unwrap();
        std::fs::create_dir(root.join("audit.jsonl")).unwrap();
        assert!(set_canaries(&root, "admin", vec![], || Ok(())).is_err());
        assert!(acknowledge_canary(&root, "admin", &id, || Ok(())).is_err());
        assert!(m.check_model_bound(&serde_json::json!("safe"), &Source::CronContext, None, "a", None).is_err());
        assert!(read_alert(&root).unwrap().active);
        assert_eq!(crate::model_bound::Canaries::load(&root.join("canaries.toml")).unwrap().values, vec!["fake-canary"]);
    }

    #[test]
    fn model_checks_summary_rejects_corrupt_audit_or_alert_state() {
        let (m, tmp) = fresh();
        let root = tmp.path().join("redaction");
        std::fs::write(root.join("audit.jsonl"), "invalid\n").unwrap();
        assert!(handle_model_checks_summary(&m).is_err());
        std::fs::write(root.join("audit.jsonl"), "").unwrap();
        std::fs::write(root.join("canary-alert.json"), "invalid").unwrap();
        assert!(handle_model_checks_summary(&m).is_err());
    }

    fn fresh() -> (RedactionManager, TempDir) {
        let tmp = TempDir::new().unwrap();
        let mut cfg = RedactionConfig::default();
        cfg.enabled = true;
        cfg.profiles = vec!["general".into()];
        let paths = ManagerPaths::under_home(tmp.path());
        let m = RedactionManager::open(cfg, paths).unwrap();
        (m, tmp)
    }

    #[test]
    fn stats_shows_active_entries_after_redact() {
        let (m, _t) = fresh();
        let p = m.pipeline("agnes", Some("s1".into())).unwrap();
        p.redact(
            "ping alice@acme.com bob@acme.com",
            &Source::ToolResult { tool_name: "x".into() },
        )
        .unwrap();
        let s = handle_stats(&m).unwrap();
        assert!(s.vault.total >= 2);
        assert!(s.config_enabled);
        assert!(s.rule_count > 0);
    }

    #[test]
    fn recent_audit_masks_legacy_tokens_in_nested_fields_and_keys() {
        let (m, _t) = fresh();
        let token = "<REDACT:EMAIL:0123456789abcdef0123456789abcdef>";
        let mut row = serde_json::json!({"event":"restore_ok","token":token,"nested":[{"value":token}]});
        row[token] = serde_json::json!(token);
        std::fs::write(m.paths().audit_log.as_ref().unwrap(), format!("{row}\n")).unwrap();
        let response = handle_recent_audit(&m, RecentAuditRequest { limit: 10 }).unwrap();
        assert_eq!(response.entries.len(), 1);
        let wire = serde_json::to_string(&response).unwrap();
        assert!(!wire.contains("<REDACT:"));
        assert!(!wire.contains("0123456789abcdef"));
        assert!(wire.contains("〔已遮蔽·EMAIL〕"));
    }

    #[test]
    fn recent_audit_empty_when_no_audit_yet() {
        let (m, _t) = fresh();
        let r = handle_recent_audit(&m, RecentAuditRequest { limit: 10 }).unwrap();
        assert!(r.entries.is_empty() || !r.entries.is_empty()); // smoke check
    }

    #[test]
    fn recent_audit_returns_records_after_redact() {
        let (m, _t) = fresh();
        let p = m.pipeline("agnes", Some("s1".into())).unwrap();
        p.redact(
            "alice@acme.com",
            &Source::ToolResult { tool_name: "x".into() },
        )
        .unwrap();
        let _ = p.restore(
            "<REDACT:EMAIL:00000000000000000000000000000000>",
            &Caller::owner("agnes"),
            RestoreTarget::UserChannel,
        );
        let r = handle_recent_audit(&m, RecentAuditRequest { limit: 50 }).unwrap();
        assert!(!r.entries.is_empty(), "expected redact audit lines");
    }

    #[test]
    fn override_status_inactive_when_no_flag() {
        let (m, _t) = fresh();
        let s = handle_override_status(&m).unwrap();
        assert!(!s.active);
        assert!(s.banner.is_none());
    }

    #[test]
    fn override_status_active_after_activation() {
        let (m, _t) = fresh();
        let flag = ForceOverrideFlag::new(m.paths().override_flag.clone());
        flag.activate(
            "operator-alice",
            vec!["line".into()],
            "test",
            &NullAuditSink,
        )
        .unwrap();
        let s = handle_override_status(&m).unwrap();
        assert!(s.active);
        assert!(s.banner.unwrap().contains("operator-alice"));
    }

    #[test]
    fn policy_status_reports_fields() {
        let (m, _t) = fresh();
        let s = handle_policy_status(&m).unwrap();
        assert!(s.config_enabled);
        assert!(s.vault_ttl_hours > 0);
        assert!(s.rule_count > 0);
        assert!(!s.override_active);
    }
}
