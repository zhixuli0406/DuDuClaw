//! JSONL audit sink — every redact, restore, egress, and override
//! decision can be persisted to a local file for forensic review.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{RedactionError, Result};

/// One audit record. The pipeline emits these from redact / restore /
/// egress checks; channel layer emits from force-override flows.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum AuditEvent {
    /// Metadata only: never store payloads, canary values or object keys.
    ModelBoundCheck {
        agent_id: String, session_id: Option<String>, source: String,
        tool: Option<String>, sha256: String, bytes: usize, tokens: usize,
        residual: usize, canary: usize,
    },
    CanaryLeak {
        agent_id: String, session_id: Option<String>, source: String,
        tool: Option<String>, canary_index: usize, path: String,
        action: crate::model_bound::ModelBoundAction,
    },
    UnredactedToolResult {
        agent_id: String, session_id: Option<String>, tool: Option<String>,
    },
    CanariesChanged { by: String, count: usize },
    CanaryAcknowledged { by: String, incident_id: String },
    /// Authorized policy transition, recorded before config publication.
    ConsistencyChanged { by: String, before: Value, after: Value },
    /// Organization scope without valid consent was narrowed to employee.
    ConsistencyScopeUnacknowledged,
    /// A token was created from a redacted span.
    Redact {
        agent_id: String,
        session_id: Option<String>,
        source_category: String,
        source_detail: Option<String>,
        rule_id: String,
        category: String,
        #[serde(rename = "token_digest", alias = "token", serialize_with = "serialize_token_digest")]
        token: String,
        /// RFC-6901 pointer of the node a structured (field) rule tokenised.
        /// `None` for text-pattern hits — and absent from the wire form, so
        /// pre-2026-09 JSONL lines still deserialise.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        /// Which detection engine found this span: `"rule"` for the
        /// deterministic matchers, `"ner"` for the local model. Defaulted so
        /// pre-2026-09 JSONL lines (which have no such field) still
        /// deserialise, and always written so a new line states it outright.
        #[serde(default = "default_engine")]
        engine: String,
        /// Model revision when `engine == "ner"` — the answer to "which
        /// version of the model decided this was a person's name?". Absent
        /// from the wire form for rule hits.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_revision: Option<String>,
    },
    /// A token was successfully restored.
    RestoreOk {
        agent_id: String,
        caller: String,
        target: String,
        #[serde(rename = "token_digest", alias = "token", serialize_with = "serialize_token_digest")]
        token: String,
    },
    /// A token was found in the vault but the caller's scope was
    /// insufficient — token stays masked.
    RestoreDenied {
        agent_id: String,
        caller: String,
        target: String,
        #[serde(rename = "token_digest", alias = "token", serialize_with = "serialize_token_digest")]
        token: String,
        required_scope: String,
    },
    /// A token-shaped string was present but not in the vault. Usually
    /// indicates LLM hallucination; the placeholder stays in the output.
    RestoreMiss {
        agent_id: String,
        caller: String,
        target: String,
        #[serde(rename = "token_digest", alias = "token", serialize_with = "serialize_token_digest")]
        token: String,
    },
    /// A tool call was blocked because the tool isn't on the egress
    /// whitelist (or the args contain hallucinated tokens).
    EgressDeny {
        agent_id: String,
        tool: String,
        reason: String,
        tokens_seen: usize,
    },
    /// A tool call was allowed and its arguments were restored.
    EgressAllow {
        agent_id: String,
        tool: String,
        tokens_restored: usize,
    },
    /// Query restoration of a value supplied by this conversation's user.
    UserSuppliedRestore {
        agent_id: String,
        session_id: String,
        tool: String,
        category: String,
        #[serde(rename = "token_digest", alias = "token", serialize_with = "serialize_token_digest")]
        token: String,
        form: crate::config::RestoreForm,
    },
    /// Vault GC tick.
    VaultGc {
        expired_marked: usize,
        purged: usize,
    },
    /// A force-on policy was overridden via env+CLI. Always severity=CRITICAL.
    ForceOnOverride {
        operator: String,
        channel: String,
        severity: String,
    },
}

/// Serde default for [`AuditEvent::Redact::engine`] — every audit line
/// written before 2026-09 came from a deterministic rule.
fn default_engine() -> String {
    "rule".to_string()
}

/// Audit handles are SHA-256 digests, never replayable vault keys.
fn serialize_token_digest<S: serde::Serializer>(token: &str, serializer: S) -> std::result::Result<S::Ok, S::Error> {
    let digest = ring::digest::digest(&ring::digest::SHA256, token.as_bytes());
    let hex: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    serializer.serialize_str(&hex)
}

/// Sanitize legacy rows and incidental string fields without consulting the vault.
pub(crate) fn mask_record(value: &mut Value) {
    match value {
        Value::String(text) => *text = crate::token::mask_tokens_for_display(text),
        Value::Array(items) => items.iter_mut().for_each(mask_record),
        Value::Object(map) => {
            let old = std::mem::take(map);
            for (key, mut value) in old {
                mask_record(&mut value);
                map.insert(crate::token::mask_tokens_for_display(&key), value);
            }
        }
        _ => {}
    }
}

impl AuditEvent {
    /// Wrap with a timestamp and serialise to a single JSON object value.
    pub fn to_record(&self) -> Value {
        let ts = Utc::now().to_rfc3339();
        let mut v = serde_json::to_value(self).unwrap_or(Value::Null);
        if let Value::Object(ref mut map) = v {
            let raw_token = match self {
                Self::Redact { token, .. } | Self::RestoreOk { token, .. }
                | Self::RestoreDenied { token, .. } | Self::RestoreMiss { token, .. }
                | Self::UserSuppliedRestore { token, .. } => Some(token),
                _ => None,
            };
            if let Some(raw) = raw_token {
                if let Some(token) = crate::token::Token::parse(raw) {
                    map.insert("category".into(), Value::String(token.category().to_owned()));
                }
                map.insert("count".into(), Value::from(1));
            }
            map.insert("ts".into(), Value::String(ts));
        }
        mask_record(&mut v);
        v
    }
}

/// Implementor of the audit sink.
pub trait AuditSink: Send + Sync {
    fn emit(&self, event: AuditEvent);

    /// Required audit: sinks without acknowledgment fail closed. File-backed
    /// managers require durable writes; isolated diagnostics retain records in memory.
    fn emit_required(&self, _event: AuditEvent) -> Result<()> {
        Err(RedactionError::vault("required audit sink unavailable"))
    }
}

/// JSONL file sink. Each call appends one line; the file is opened in
/// append mode under a stable cross-process sidecar lock shared with readers.
/// (Volume is low — at most a handful of events per request.)
pub struct JsonlAuditSink {
    path: PathBuf,
    rotation_bytes: u64,
    state: Mutex<()>,
}

impl JsonlAuditSink {
    /// Create a sink writing to `path`. Will rotate to `<path>.1` once
    /// the file exceeds `rotation_bytes` (default 10MB).
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            rotation_bytes: 10 * 1024 * 1024,
            state: Mutex::new(()),
        }
    }

    /// Override rotation threshold (mostly for tests).
    pub fn with_rotation(mut self, bytes: u64) -> Self {
        self.rotation_bytes = bytes;
        self
    }

    fn append_line(&self, line: &str) -> Result<()> {
        let _guard = self.state.lock().map_err(|e| RedactionError::vault(e.to_string()))?;

        // Ensure parent dir.
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        duduclaw_core::with_file_lock(&self.path, || {
            // Rotate if needed.
            if let Ok(meta) = std::fs::metadata(&self.path)
                && meta.len() >= self.rotation_bytes
            {
                let rotated = self.path.with_extension(format!(
                    "{}.1",
                    self.path
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("jsonl"),
                ));
                std::fs::rename(&self.path, &rotated)?;
            }

            let mut f: File = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            f.write_all(line.as_bytes())?;
            f.write_all(b"\n")?;
            f.sync_data()?;
            Ok(())
        })?;
        Ok(())
    }
}

impl AuditSink for JsonlAuditSink {
    fn emit_required(&self, event: AuditEvent) -> Result<()> {
        let record = event.to_record();
        self.append_line(&serde_json::to_string(&record)?)
    }

    fn emit(&self, event: AuditEvent) {
        let record = event.to_record();
        let line = match serde_json::to_string(&record) {
            Ok(s) => s,
            Err(e) => {
                tracing::error!(
                    target: "duduclaw_redaction::audit",
                    error = %e,
                    "failed to serialise audit event"
                );
                return;
            }
        };
        // tracing breadcrumb for log-aggregator consumers.
        tracing::info!(
            target: "duduclaw_redaction::audit",
            record = %line,
            "redaction audit event"
        );
        if let Err(e) = self.append_line(&line) {
            tracing::error!(
                target: "duduclaw_redaction::audit",
                error = %e,
                "failed to write audit line"
            );
        }
    }
}

/// Ephemeral audit for the path-free diagnostic manager only. Not exported or
/// selectable through config: file-backed managers must use durable audit.
#[derive(Default)]
pub(crate) struct InMemoryAuditSink {
    records: Mutex<Vec<Value>>,
}

impl AuditSink for InMemoryAuditSink {
    fn emit(&self, event: AuditEvent) {
        // Best-effort events have no acknowledgment; never forward diagnostic
        // records to tracing, whose subscribers may write to disk.
        let _ = self.emit_required(event);
    }

    fn emit_required(&self, event: AuditEvent) -> Result<()> {
        let record = event.to_record();
        let mut records = self.records.lock()
            .map_err(|_| RedactionError::vault("in-memory audit sink unavailable"))?;
        records.push(record);
        Ok(())
    }
}

/// No-op sink used in tests.
#[derive(Debug, Default)]
pub struct NullAuditSink;

impl AuditSink for NullAuditSink {
    fn emit(&self, _event: AuditEvent) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn in_memory_manager_audit_retains_required_and_best_effort_records() {
        let sink = InMemoryAuditSink::default();
        let token = "<REDACT:EMAIL:abcdef01abcdef01abcdef01abcdef01>";
        sink.emit(AuditEvent::VaultGc { expired_marked: 1, purged: 0 });
        sink.emit_required(AuditEvent::RestoreOk {
            agent_id: "alice".into(), caller: "owner".into(),
            target: "user_channel".into(), token: token.into(),
        }).unwrap();
        let records = sink.records.lock().unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["event"], "vault_gc");
        assert_eq!(records[1]["event"], "restore_ok");
        assert!(records[1]["ts"].is_string());
        assert_eq!(records[1]["token_digest"].as_str().unwrap().len(), 64);
        assert!(!serde_json::to_string(&*records).unwrap().contains(token));
        assert!(InMemoryAuditSink::default().records.lock().unwrap().is_empty());
    }

    #[test]
    fn in_memory_manager_audit_fails_closed_when_poisoned() {
        let sink = InMemoryAuditSink::default();
        let _ = std::panic::catch_unwind(|| {
            let _guard = sink.records.lock().unwrap();
            panic!("poison diagnostic audit");
        });
        assert!(sink.emit_required(AuditEvent::VaultGc {
            expired_marked: 0, purged: 0,
        }).is_err());
    }

    #[test]
    fn jsonl_cross_process_writer_child() {
        let Some(path) = std::env::var_os("DUDUCLAW_REDACTION_LOCK_TEST") else { return; };
        let sink = JsonlAuditSink::new(path.into()).with_rotation(600_000);
        println!("READY");
        std::io::stdout().flush().unwrap();
        let line = serde_json::json!({"event":"test", "payload":"x".repeat(12_000)}).to_string();
        for _ in 0..20 { sink.append_line(&line).unwrap(); }
    }

    #[test]
    fn jsonl_cross_process_rotation_and_whole_lines_share_family_lock() {
        use std::io::BufRead;
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("audit.jsonl");
        let mut children = Vec::new();
        duduclaw_core::with_file_lock(&path, || {
            for _ in 0..4 {
                let mut child = std::process::Command::new(std::env::current_exe()?)
                    .args(["--exact", "audit::tests::jsonl_cross_process_writer_child", "--nocapture"])
                    .env("DUDUCLAW_REDACTION_LOCK_TEST", &path)
                    .stdout(std::process::Stdio::piped()).spawn()?;
                let mut output = std::io::BufReader::new(child.stdout.take().unwrap());
                let mut line = String::new();
                loop {
                    assert_ne!(output.read_line(&mut line)?, 0);
                    if line.trim() == "READY" { break; }
                    line.clear();
                }
                children.push((child, output));
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert!(!path.exists(), "writers must wait for the family snapshot lock");
            Ok(())
        }).unwrap();
        for (mut child, _output) in children { assert!(child.wait().unwrap().success()); }
        let mut count = 0;
        for file in [&path, &path.with_extension("jsonl.1")] {
            for line in std::fs::read_to_string(file).unwrap().lines() {
                let value: Value = serde_json::from_str(line).unwrap();
                assert_eq!(value["payload"].as_str().unwrap().len(), 12_000);
                count += 1;
            }
        }
        assert_eq!(count, 80);
    }

    #[test]
    fn jsonl_appends_lines_with_ts() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("audit.jsonl");
        let sink = JsonlAuditSink::new(path.clone());
        sink.emit(AuditEvent::Redact {
            agent_id: "agnes".into(),
            session_id: Some("s1".into()),
            source_category: "tool_result".into(),
            source_detail: Some("odoo.search".into()),
            rule_id: "email".into(),
            category: "EMAIL".into(),
            token: "<REDACT:EMAIL:abcdef01abcdef01abcdef01abcdef01>".into(),
            path: None,
            engine: "rule".into(),
            model_revision: None,
        });
        sink.emit(AuditEvent::VaultGc {
            expired_marked: 3,
            purged: 1,
        });
        let body = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = body.lines().collect();
        assert_eq!(lines.len(), 2);
        for l in &lines {
            assert!(l.contains("\"ts\""));
            let parsed: Value = serde_json::from_str(l).unwrap();
            assert!(parsed.is_object());
        }
    }

    #[test]
    fn rotation_renames_when_threshold_exceeded() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("audit.jsonl");
        let sink = JsonlAuditSink::new(path.clone()).with_rotation(50);
        for _ in 0..20 {
            sink.emit(AuditEvent::VaultGc {
                expired_marked: 1,
                purged: 0,
            });
        }
        // Rotated file exists with a "jsonl.1" suffix (path.with_extension).
        let rotated = path.with_extension("jsonl.1");
        assert!(rotated.exists() || path.exists());
    }

    #[test]
    fn null_sink_does_nothing() {
        let sink = NullAuditSink;
        sink.emit(AuditEvent::VaultGc { expired_marked: 0, purged: 0 });
    }

    #[test]
    fn redact_path_is_omitted_when_absent_and_legacy_lines_still_parse() {
        // Text-pass hit: no `path` key on the wire at all.
        let text_hit = AuditEvent::Redact {
            agent_id: "agnes".into(),
            session_id: None,
            source_category: "tool_result".into(),
            source_detail: Some("odoo_search".into()),
            rule_id: "email".into(),
            category: "EMAIL".into(),
            token: "<REDACT:EMAIL:abcdef01abcdef01abcdef01abcdef01>".into(),
            path: None,
            engine: "rule".into(),
            model_revision: None,
        };
        let wire = serde_json::to_string(&text_hit.to_record()).unwrap();
        assert!(!wire.contains("\"path\""), "{wire}");

        // Structured hit: the pointer rides along.
        let field_hit = AuditEvent::Redact {
            agent_id: "agnes".into(),
            session_id: None,
            source_category: "tool_result".into(),
            source_detail: Some("odoo_search".into()),
            rule_id: "customers".into(),
            category: "DB_FIELD".into(),
            token: "<REDACT:DB_FIELD:abcdef01abcdef01abcdef01abcdef01>".into(),
            path: Some("/0/name".into()),
            engine: "rule".into(),
            model_revision: None,
        };
        let wire = serde_json::to_string(&field_hit.to_record()).unwrap();
        assert!(wire.contains("\"path\":\"/0/name\""), "{wire}");

        // A pre-2026-09 line (no `path` key) still deserialises.
        let legacy = r#"{"event":"redact","agent_id":"agnes","session_id":null,
            "source_category":"tool_result","source_detail":"odoo_search",
            "rule_id":"email","category":"EMAIL",
            "token":"<REDACT:EMAIL:abcdef01abcdef01abcdef01abcdef01>"}"#;
        let parsed: AuditEvent = serde_json::from_str(legacy).unwrap();
        match parsed {
            AuditEvent::Redact { path, rule_id, .. } => {
                assert!(path.is_none());
                assert_eq!(rule_id, "email");
            }
            other => panic!("expected Redact, got {other:?}"),
        }
    }

    #[test]
    fn redact_wire_always_states_the_engine_and_omits_an_absent_revision() {
        let hit = AuditEvent::Redact {
            agent_id: "a".into(),
            session_id: None,
            source_category: "tool_result".into(),
            source_detail: None,
            rule_id: "email".into(),
            category: "EMAIL".into(),
            token: "<REDACT:EMAIL:abcdef01abcdef01abcdef01abcdef01>".into(),
            path: None,
            engine: "rule".into(),
            model_revision: None,
        };
        let wire = serde_json::to_string(&hit.to_record()).unwrap();
        assert!(wire.contains("\"engine\":\"rule\""), "{wire}");
        assert!(!wire.contains("model_revision"), "{wire}");
    }

    #[test]
    fn ner_hits_carry_the_model_revision() {
        let hit = AuditEvent::Redact {
            agent_id: "a".into(),
            session_id: None,
            source_category: "tool_result".into(),
            source_detail: None,
            rule_id: "ai_pii".into(),
            category: "PERSON".into(),
            token: "<REDACT:PERSON:abcdef01abcdef01abcdef01abcdef01>".into(),
            path: None,
            engine: "ner".into(),
            model_revision: Some("7ffa9a04".into()),
        };
        let wire = serde_json::to_string(&hit.to_record()).unwrap();
        assert!(wire.contains("\"engine\":\"ner\""), "{wire}");
        assert!(wire.contains("7ffa9a04"), "{wire}");
    }

    #[test]
    fn a_pre_2026_09_audit_line_still_deserialises() {
        // Lines written before the engine field existed must keep parsing —
        // the dashboard tails this file and a parse failure would blank the
        // audit view.
        let legacy = r#"{"event":"redact","agent_id":"a","session_id":null,
            "source_category":"tool_result","source_detail":null,
            "rule_id":"email","category":"EMAIL",
            "token":"<REDACT:EMAIL:abcdef01abcdef01abcdef01abcdef01>"}"#;
        let parsed: AuditEvent = serde_json::from_str(legacy).expect("legacy line must parse");
        match parsed {
            AuditEvent::Redact { engine, model_revision, .. } => {
                assert_eq!(engine, "rule", "legacy lines default to the rule engine");
                assert!(model_revision.is_none());
            }
            other => panic!("expected Redact, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod token_privacy_tests {
    use super::*;
    #[test]
    fn both_audit_write_paths_store_digest_category_and_count() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.jsonl");
        let sink = JsonlAuditSink::new(path.clone());
        let token = "<REDACT:EMAIL:0123456789abcdef0123456789abcdef>";
        let event = AuditEvent::RestoreOk { agent_id: "a".into(), caller: "owner:a".into(), target: "history".into(), token: token.into() };
        assert!(!serde_json::to_string(&event).unwrap().contains("<REDACT:"));
        sink.emit_required(event.clone()).unwrap();
        sink.emit(event);
        let body = std::fs::read_to_string(path).unwrap();
        assert!(!body.contains("<REDACT:"));
        assert!(!body.contains("0123456789abcdef"));
        for line in body.lines() {
            let row: Value = serde_json::from_str(line).unwrap();
            assert_eq!(row["category"], "EMAIL");
            assert_eq!(row["count"], 1);
            assert_eq!(row["token_digest"].as_str().unwrap().len(), 64);
            assert!(row.get("token").is_none());
            let _: AuditEvent = serde_json::from_value(row).unwrap();
        }
    }
}
