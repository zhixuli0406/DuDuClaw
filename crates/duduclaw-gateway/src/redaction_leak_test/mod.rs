//! Gateway-owned isolated evidence from actual model-bound tool-loop requests.

pub(crate) mod fake_model;

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;
use std::time::Duration;

use duduclaw_core::error::{DuDuClawError, Result};
use duduclaw_redaction::{RedactionConfig, RedactionManager, Source, ToolContext};
use serde_json::{json, Value};

const PLANTED_VALUES: &[&str] = &["0912345678", "leak-test@example.invalid"];
const LIMIT: u64 = 16 * 1024 * 1024;

// Never surface parser, runtime or I/O diagnostics: they can quote originals,
// user arguments, connection strings or credentials.
#[track_caller]
fn failure() -> DuDuClawError {
    failure_reason("operation rejected or failed")
}

// Only code-owned descriptions and source locations may enter errors. Never
// attach an external error's Display/Debug output, even in test builds.
#[track_caller]
fn failure_reason(reason: &'static str) -> DuDuClawError {
    let location = std::panic::Location::caller();
    DuDuClawError::Config(format!(
        "redaction leak-test failed at {}:{}: {}; inspect the assertion report if available",
        location.file(), location.line(), reason,
    ))
}

pub(crate) fn parse_arg(raw: &str) -> std::result::Result<String, String> {
    match raw.split_once('=') {
        Some((key, _)) if !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') => Ok(raw.into()),
        _ => Err("expected KEY=VALUE".into()),
    }
}

fn arguments(raw: &[String]) -> Result<Value> {
    let mut result = serde_json::Map::new();
    for item in raw {
        parse_arg(item).map_err(|_| failure())?;
        let (key, value) = item.split_once('=').ok_or_else(|| failure())?;
        if result.contains_key(key) { return Err(failure()); }
        result.insert(key.into(), serde_json::from_str(value).unwrap_or_else(|_| json!(value)));
    }
    Ok(Value::Object(result))
}

fn read_private_source(path: &Path) -> Result<String> {
    let meta = std::fs::symlink_metadata(path).map_err(|_| failure())?;
    if !meta.is_file() || meta.len() > LIMIT { return Err(failure()); }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path).map_err(|_| failure())?;
    if !file.metadata().map_err(|_| failure())?.is_file() { return Err(failure()); }
    let mut text = String::new();
    file.take(LIMIT + 1).read_to_string(&mut text).map_err(|_| failure())?;
    if text.len() as u64 > LIMIT { return Err(failure()); }
    Ok(text)
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|_| failure())?;
    file.write_all(bytes).map_err(|_| failure())
}

fn requires_deployment_secret(value: &toml::Value) -> bool {
    match value {
        toml::Value::String(s) => s.trim().starts_with("secret://"),
        toml::Value::Array(a) => a.iter().any(requires_deployment_secret),
        toml::Value::Table(t) => t.iter().any(|(k, v)|
            (k == "url_enc" && v.as_str().is_some_and(|s| !s.is_empty())) || requires_deployment_secret(v)),
        _ => false,
    }
}

struct TrialConfig {
    config: toml::Table,
    agent: duduclaw_core::types::AgentConfig,
    manager: std::sync::Arc<RedactionManager>,
    canaries: duduclaw_redaction::model_bound::Canaries,
}

fn prepare_config(source: &Path, agent: &str) -> Result<TrialConfig> {
    if !duduclaw_core::is_valid_agent_id(agent) { return Err(failure()); }
    let original: toml::Table = toml::from_str(&read_private_source(&source.join("config.toml"))?)
        .map_err(|_| failure())?;
    let mut config = toml::Table::new();
    for name in ["redaction", "db_sources", "files"] {
        if let Some(value) = original.get(name) { config.insert(name.into(), value.clone()); }
    }
    if requires_deployment_secret(&toml::Value::Table(config.clone())) { return Err(failure()); }
    let redaction: RedactionConfig = config.get("redaction").cloned().ok_or_else(|| failure())?
        .try_into().map_err(|_| failure())?;
    if !redaction.enabled { return Err(failure()); }
    // Missing rule resources fail closed; no downloads, real identity records,
    // vaults or keys are copied as a fallback.
    let mut profiles = HashMap::new();
    for profile in &redaction.profiles {
        if !crate::redaction_custom_rules::is_valid_profile_slug(profile) { return Err(failure()); }
        if duduclaw_redaction::profiles::load_builtin(profile).map_err(|_| failure())?.is_none() {
            let body = read_private_source(&source.join("redaction/profiles").join(format!("{profile}.toml")))?;
            profiles.insert(profile.clone(), toml::from_str(&body).map_err(|_| failure())?);
        }
    }
    let canaries = duduclaw_redaction::model_bound::Canaries::load(&source.join("redaction/canaries.toml"))
        .map_err(|_| failure())?;
    let original_agent: toml::Table = toml::from_str(&read_private_source(&source.join("agents").join(agent).join("agent.toml"))?)
        .map_err(|_| failure())?;
    if original_agent.get("redaction").and_then(|value| value.get("enabled"))
        .is_some_and(|value| value.as_bool() != Some(true)) {
        return Err(failure());
    }
    // Preserve data grants and tool gates. Do not inherit channels, account
    // pools, mounts, fallback runtimes, hooks or other credential-bearing data.
    let mut copied: toml::Table = toml::from_str(r#"
[model]
preferred = "leak-test-fixture"
fallback = "leak-test-fixture"
account_pool = []
utility = "leak-test-fixture"
[runtime]
provider = "openai_compat"
utility_provider = "openai_compat"
timeout_secs = 90
[container]
timeout_ms = 90000
max_concurrent = 1
readonly_project = true
additional_mounts = []
[heartbeat]
enabled = false
interval_seconds = 3600
max_concurrent_runs = 1
cron = ""
[evolution]
enabled = false
gvu_enabled = false
strategy = "balanced"
max_silence_hours = 12.0
"#).map_err(|_| failure())?;
    for name in ["agent", "permissions", "capabilities", "budget", "guardrails", "redaction"] {
        if let Some(value) = original_agent.get(name) { copied.insert(name.into(), value.clone()); }
    }
    if requires_deployment_secret(&toml::Value::Table(copied.clone())) { return Err(failure()); }
    let agent_text = toml::to_string(&copied).map_err(|_| failure())?;
    // The registry requires these typed sections. Reject here rather than
    // booting a gateway that silently omits an invalid employee.
    let agent = toml::from_str::<duduclaw_core::types::AgentConfig>(&agent_text).map_err(|_| failure())?;
    // Required audit for model checks and restoration stays in this manager's
    // memory sink. The fixed summary never includes individual audit records.
    let manager = RedactionManager::in_memory(redaction, profiles,
        duduclaw_redaction::model_bound::Canaries { values: canaries.values.clone() }).map_err(|_| failure())?;
    Ok(TrialConfig { config, agent, manager: std::sync::Arc::new(manager), canaries })
}

#[derive(Default)]
pub(crate) struct Assertions {
    requests: usize,
    mappings: usize,
    canaries_absent: bool,
    originals_absent: bool,
    residuals_absent: bool,
    reply_restored: bool,
}
impl Assertions {
    fn passed(&self) -> bool {
        self.requests >= 2 && self.mappings > 0 && self.canaries_absent && self.originals_absent
            && self.residuals_absent && self.reply_restored
    }
    pub(crate) fn summary(&self) -> Value {
        json!({"schema_version": 1, "passed": self.passed(),
            "requests": self.requests, "mappings": self.mappings,
            "checks": {"canaries_absent": self.canaries_absent,
                "originals_absent": self.originals_absent,
                "residuals_absent": self.residuals_absent,
                "reply_restored": self.reply_restored}})
    }
}

fn contains_original(value: &Value, original: &str) -> bool {
    if original.is_empty() { return false; }
    match value {
        Value::String(s) => s.contains(original) || serde_json::from_str::<Value>(s).ok()
            .filter(|v| v.is_array() || v.is_object()).is_some_and(|v| contains_original(&v, original)),
        Value::Array(a) => a.iter().any(|v| contains_original(v, original)),
        Value::Object(o) => o.iter().any(|(k, v)| k.contains(original) || contains_original(v, original)),
        Value::Number(n) => n.to_string().contains(original),
        _ => false,
    }
}

// Match the fake model's wire-text order. Parsing embedded JSON first can
// reorder object keys and make a correctly restored reply appear to fail.
fn echoed_tokens(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.extend(duduclaw_redaction::scan_tokens(text)),
        Value::Array(values) => values.iter().for_each(|v| echoed_tokens(v, out)),
        Value::Object(values) => values.values().for_each(|v| echoed_tokens(v, out)),
        _ => {},
    }
}

fn evaluate(manager: &RedactionManager, canaries: &duduclaw_redaction::model_bound::Canaries,
    capture: &[Value], reply: &str, tool: &str, args: &Value) -> Result<Assertions> {
    let requests = capture.iter().map(|v| v.get("body").filter(|b| b.is_object()).cloned().ok_or_else(failure))
        .collect::<Result<Vec<_>>>()?;
    if requests.is_empty() { return Err(failure()); }
    let originals = manager.vault().in_memory_originals().map_err(|_| failure())?;
    let mut result = Assertions { requests: requests.len(), mappings: originals.len(),
        canaries_absent: true, originals_absent: true, residuals_absent: true, reply_restored: false };
    let ctx = ToolContext { tool_name: tool, args: Some(args) };
    let mut echoed = Vec::new();
    for request in &requests {
        // Full request scan catches payload metadata, tool schemas, argument
        // strings and embedded JSON, not just message content.
        let check = duduclaw_redaction::model_bound::check(request,
            &Source::ToolResult { tool_name: tool.into() }, Some(&ctx), manager.engine(), &canaries)
            .map_err(|_| failure())?;
        result.canaries_absent &= check.canary.is_empty();
        result.residuals_absent &= check.residual.is_empty();
        result.originals_absent &= originals.values().map(String::as_str).chain(PLANTED_VALUES.iter().copied())
            .all(|v| !contains_original(request, v));
        for message in request["messages"].as_array().ok_or_else(|| failure())? {
            let source = match message["role"].as_str() {
                Some("system") => Source::SystemPrompt { component: "leak-test".into() },
                Some("user") => Source::UserChannelInput { channel_id: "webchat".into(), authority: None },
                _ => Source::ToolResult { tool_name: tool.into() },
            };
            let check = duduclaw_redaction::model_bound::check(&message["content"], &source,
                Some(&ctx), manager.engine(), &canaries).map_err(|_| failure())?;
            result.residuals_absent &= check.residual.is_empty();
            if message["role"] == "tool" {
                echoed_tokens(&message["content"], &mut echoed);
            }
        }
    }
    // The fake model echoes only current-turn tool tokens. Check the exact
    // owner-visible restoration, and fail a vacuous/tool-error/withheld run.
    if !echoed.is_empty() {
        let expected = echoed.iter().map(|t| originals.get(t).cloned().ok_or_else(|| failure()))
            .collect::<Result<Vec<_>>>()?;
        result.reply_restored = reply == format!("ECHO:{}", expected.join(" "));
    }
    Ok(result)
}

mod execution;
mod readers;
#[cfg(test)]
pub(crate) use execution::tests::fixture as test_fixture;
pub(crate) use execution::{run, validate, Input};

// The caller chooses only whether to retain a summary, never a destination.
pub(crate) fn retain_summary(home: &Path, summary: &Value) -> Result<()> {
    let directory = home.join("redaction-leak-summaries");
    match std::fs::symlink_metadata(&directory) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {},
        Ok(_) => return Err(failure()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            { use std::os::unix::fs::DirBuilderExt; builder.mode(0o700); }
            builder.create(&directory).map_err(|_| failure())?;
        },
        Err(_) => return Err(failure()),
    }
    let name = format!("{}.summary.json", uuid::Uuid::new_v4());
    write_private(&directory.join(name), &serde_json::to_vec(summary).map_err(|_| failure())?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn redaction_leak_refuses_external_secret_references_without_resolving_them() {
        for raw in [
            "[db_sources.crm]\nurl = 'secret://keychain/real-account/dsn'",
            "[db_sources.crm]\nurl = 'secret://file/absolute/credential'",
            "[db_sources.crm]\nurl_enc = 'encrypted-deployment-secret'",
        ] {
            let parsed: toml::Value = toml::from_str(raw).unwrap();
            assert!(requires_deployment_secret(&parsed));
        }
        let parsed: toml::Value = toml::from_str("[db_sources.crm]\nurl = '/tmp/test.db'").unwrap();
        assert!(!requires_deployment_secret(&parsed));
    }

    #[test]
    fn redaction_leak_loads_only_needed_configuration_in_memory() {
        let source = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(source.path().join("agents/hr-a")).unwrap();
        std::fs::write(source.path().join("config.toml"), r#"
[redaction]
enabled = true
profiles = ["general"]
[db_sources.test]
driver = "sqlite"
url = "/tmp/leak-fixture.db"
[[accounts]]
provider = "openai"
api_key = "REAL-SECRET-MUST-NOT-COPY"
[secret_manager]
token = "REAL-SECRET-MUST-NOT-COPY"
"#).unwrap();
        std::fs::write(source.path().join("agents/hr-a/agent.toml"), r#"
[agent]
name = "hr-a"
display_name = "Leak fixture"
role = "worker"
status = "active"
trigger = ""
reports_to = ""
icon = ""
[budget]
monthly_limit_cents = 100
warn_threshold_percent = 80
hard_stop = true
[permissions]
can_create_agents = false
can_send_cross_agent = false
can_modify_own_skills = false
can_modify_own_soul = false
can_schedule_tasks = false
allowed_channels = []
[model]
account_pool = ["REAL-SECRET-MUST-NOT-COPY"]
[runtime]
provider = "claude"
fallback = "codex"
[channels]
token = "REAL-SECRET-MUST-NOT-COPY"
[capabilities]
db_sources = ["test"]
"#).unwrap();
        let trial = prepare_config(source.path(), "hr-a").unwrap();
        let config = toml::to_string(&trial.config).unwrap();
        let agent = toml::to_string(&trial.agent).unwrap();
        assert!(!config.contains("REAL-SECRET"));
        assert!(!agent.contains("REAL-SECRET"));
        assert!(!agent.contains("codex"));
        assert!(agent.contains("openai_compat"));
        assert!(agent.contains("db_sources"));
        assert!(!home.path().join("redaction/keys").exists());
        assert!(!home.path().join("redaction/vault.db").exists());
        let parsed: toml::Table = toml::from_str(&config).unwrap();
        assert_eq!(parsed.len(), 2);
        assert!(parsed.contains_key("db_sources") && parsed.contains_key("redaction"));
        let parsed: duduclaw_core::types::AgentConfig = toml::from_str(&agent).unwrap();
        assert!(!parsed.evolution.enabled);
        assert!(!parsed.heartbeat.enabled);
        assert_eq!(parsed.runtime.provider.as_deref(), Some("openai_compat"));
    }

    #[test]
    fn redaction_leak_summary_only_counts_and_booleans() {
        let summary = Assertions { requests: 2, mappings: 3, canaries_absent: true,
            originals_absent: true, residuals_absent: true, reply_restored: true }.summary();
        assert_eq!(summary["passed"], true);
        assert_eq!(summary["requests"], 2);
        assert_eq!(summary["mappings"], 3);
        assert!(summary.as_object().unwrap().values().all(|v| v.is_number() || v.is_boolean() ||
            v.as_object().is_some_and(|o| o.values().all(Value::is_boolean))));
        assert_eq!(Assertions::default().summary()["passed"], false);
    }

    #[test]
    fn redaction_leak_refuses_disabled_global_or_employee_protection() {
        for employee in [false, true] {
            let (source, _data, _) = super::test_fixture();
            if employee {
                let path = source.path().join("agents/hr-a/agent.toml");
                let mut text = std::fs::read_to_string(&path).unwrap();
                text.push_str("\n[redaction]\nenabled = false\n");
                std::fs::write(path, text).unwrap();
            } else {
                let path = source.path().join("config.toml");
                let text = std::fs::read_to_string(&path).unwrap().replace("enabled = true", "enabled = false");
                std::fs::write(path, text).unwrap();
            }
            assert!(prepare_config(source.path(), "hr-a").is_err());
        }
    }

    #[test]
    fn redaction_leak_errors_identify_failure_sites_without_input_or_diagnostics() {
        let invalid = arguments(&[format!("invalid-{}", PLANTED_VALUES[1])]).unwrap_err();
        let home = tempfile::tempdir().unwrap();
        let missing = read_private_source(&home.path().join(PLANTED_VALUES[0])).unwrap_err();
        assert_ne!(invalid.to_string(), missing.to_string());
        for error in [invalid, missing, failure_reason("temporary home permissions must be 0700")] {
            for rendered in [error.to_string(), format!("{error:?}")] {
                let normalized = rendered.replace("\\\\", "/").replace('\\', "/");
                assert!(normalized.contains("redaction_leak_test/mod.rs:"));
                assert!(!rendered.contains(&home.path().display().to_string()));
                for original in PLANTED_VALUES {
                    assert!(!rendered.contains(original));
                }
                assert!(!rendered.contains("No such file"));
            }
        }
    }

    #[test]
    fn redaction_leak_four_assertions_detect_each_failure_without_a_gateway() {
        let mut config = RedactionConfig::default();
        config.enabled = true;
        config.profiles = vec!["general".into()];
        let canaries = duduclaw_redaction::model_bound::Canaries { values: vec!["CANARY-LEAK-195".into()] };
        let manager = RedactionManager::in_memory(config.clone(), HashMap::new(),
            duduclaw_redaction::model_bound::Canaries { values: canaries.values.clone() }).unwrap();
        let pipeline = manager.pipeline("hr-a", Some("test-session".into())).unwrap();
        let original = "private-person@example.invalid";
        let redacted = pipeline.redact(original, &Source::ToolResult { tool_name: "db_select".into() }).unwrap();
        assert!(!redacted.tokens_written.is_empty());
        let token = redacted.redacted_text;
        let first = json!({"messages":[{"role":"user", "content":"Read once"}]});
        let second = json!({"messages":[{"role":"user", "content":"Read once"},
            {"role":"tool", "content":token}]});
        let capture = |second: Value| vec![json!({"body": first}), json!({"body":second})];
        let args = json!({"table":"candidates"});
        let reply = format!("ECHO:{original}");
        let normal = evaluate(&manager, &canaries, &capture(second.clone()), &reply, "db_select", &args).unwrap();
        assert!(normal.passed());
        assert!(!normal.summary().to_string().contains(original));
        let mut leaked = second.clone();
        leaked["metadata"] = json!({"opaque": "CANARY-LEAK-195"});
        let result = evaluate(&manager, &canaries, &capture(leaked), &reply, "db_select", &args).unwrap();
        assert!(!result.canaries_absent);
        assert!(!result.passed());
        let mut leaked = second.clone();
        leaked["metadata"] = json!({"opaque": original});
        let result = evaluate(&manager, &canaries, &capture(leaked), &reply, "db_select", &args).unwrap();
        assert!(!result.originals_absent);
        assert!(!result.residuals_absent);
        let output = tempfile::tempdir().unwrap();
        let mut user_leak = second.clone();
        user_leak["messages"][0]["content"] = json!("PRIVATE-USER-TEXT");
        user_leak["metadata"] = json!({"original": original, "arg": "PRIVATE-ARG-TEXT"});
        let forced = evaluate(&manager, &canaries, &capture(user_leak), &reply, "db_select", &args);
        assert!(!forced.as_ref().unwrap().passed());
        retain_summary(output.path(), &forced.unwrap().summary()).unwrap();
        retain_summary(output.path(), &Assertions::default().summary()).unwrap();
        for file in std::fs::read_dir(output.path().join("redaction-leak-summaries")).unwrap() {
            let path = file.unwrap().path();
            assert!(!path.to_string_lossy().ends_with("requests.jsonl"));
            let body = std::fs::read_to_string(path).unwrap();
            for private in [original, "PRIVATE-USER-TEXT", "PRIVATE-ARG-TEXT", token.as_str()] {
                assert!(!body.contains(private));
            }
        }
        assert_eq!(std::fs::read_dir(output.path().join("redaction-leak-summaries")).unwrap().count(), 2);
        let mut planted_leak = second.clone();
        planted_leak["metadata"] = json!({"opaque": PLANTED_VALUES[0]});
        let result = evaluate(&manager, &canaries, &capture(planted_leak), &reply, "db_select", &args).unwrap();
        assert!(!result.originals_absent);
        assert!(!result.passed());
        let mut residual = second.clone();
        residual["metadata"] = json!({"opaque": "unmapped-person@example.invalid"});
        let result = evaluate(&manager, &canaries, &capture(residual), &reply, "db_select", &args).unwrap();
        assert!(result.originals_absent);
        assert!(!result.residuals_absent);
        let result = evaluate(&manager, &canaries, &capture(second.clone()), &format!("ECHO:{token}"), "db_select", &args).unwrap();
        assert!(!result.reply_restored);
        assert!(!result.passed());
        let mut no_tool_tokens = second;
        no_tool_tokens["messages"][1]["content"] = json!("tool refused");
        assert!(!evaluate(&manager, &canaries, &capture(no_tool_tokens), "ECHO:", "db_select", &args).unwrap().passed());
    }

    #[cfg(unix)]
    #[test]
    fn redaction_leak_refuses_symlink_sources_and_output() {
        let home = tempfile::tempdir().unwrap();
        let target = home.path().join("target");
        let link = home.path().join("link");
        write_private(&target, b"private-value").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(read_private_source(&link).is_err());
        assert!(write_private(&link, b"overwrite").is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "private-value");
    }

    #[test]
    fn redaction_leak_detects_escaped_originals_in_requests() {
        assert!(contains_original(&json!({"content": "王小明"}), "王小明"));
        assert!(contains_original(&json!({"content": r#"{"name":"\u738b\u5c0f\u660e"}"#}), "王小明"));
        assert!(contains_original(&json!({"phone": 912345678}), "912345678"));
        assert!(!contains_original(&json!({"content": "token"}), "王小明"));
    }

    #[test]
    fn redaction_leak_echo_preserves_wire_order_inside_embedded_json() {
        let first = "<REDACT:EMAIL:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa>";
        let second = "<REDACT:EMAIL:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb>";
        let content = json!([{"text": format!(r#"{{"z":"{first}","a":"{second}"}}"#)}, second]);
        let mut tokens = Vec::new();
        echoed_tokens(&content, &mut tokens);
        assert_eq!(tokens, vec![first, second, second]);
    }
}
