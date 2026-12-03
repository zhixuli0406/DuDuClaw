//! Final model-bound checks. Detection never creates tokens or stores content.

use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::SourceSetting;
use crate::engine::RuleEngine;
use crate::error::{RedactionError, Result};
use crate::pipeline::{ToolContext, token_spans, validate_structured_value};
use crate::source::Source;

pub const WITHHELD_PLACEHOLDER: &str = "[redaction failed — value withheld]";
const MAX_CANARY_FILE_BYTES: u64 = 64 * 1024;
const MAX_HITS: usize = 4096;
const CATEGORIES: &[&str] = &["TW_MOBILE", "TW_LANDLINE", "EMAIL", "TW_ID", "CREDIT_CARD", "TW_NHI", "TW_BIZ_ID"];

/// Config actions are deliberately restricted to the two documented values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckAction { Audit, Withhold }

/// Withhold canary-bearing content locally; residual policy may stop a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelBoundAction { Audit, Withhold, Stop }

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Canaries { pub values: Vec<String> }

impl Canaries {
    /// Write-only values: expose only full irreversible SHA-256 digests.
    pub fn metadata(&self) -> Value {
        let ids: Vec<String> = self.values.iter().map(|value| {
            ring::digest::digest(&ring::digest::SHA256, value.as_bytes()).as_ref()
                .iter().map(|byte| format!("{byte:02x}")).collect()
        }).collect();
        serde_json::json!({"count": ids.len(), "ids": ids})
    }

    pub fn validate(&self) -> Result<()> {
        if self.values.len() > 50 || self.values.iter().any(|v| !(4..=128).contains(&v.chars().count())) {
            return Err(RedactionError::config("invalid canary count or length"));
        }
        Ok(())
    }

    /// Absence means no configured canaries. Every other read/parse error denies.
    pub fn load(path: &Path) -> Result<Self> {
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // A dangling symlink is a broken configuration, not absence.
                if std::fs::symlink_metadata(path).is_ok() {
                    return Err(RedactionError::config("canary file unavailable"));
                }
                return Ok(Self::default());
            }
            Err(_) => return Err(RedactionError::config("canary file unavailable")),
        };
        let mut body = String::new();
        file.take(MAX_CANARY_FILE_BYTES + 1).read_to_string(&mut body)
            .map_err(|_| RedactionError::config("canary file unreadable"))?;
        if body.len() as u64 > MAX_CANARY_FILE_BYTES {
            return Err(RedactionError::config("canary file exceeds size limit"));
        }
        // Parser errors can quote the offending line, so never expose them.
        let canaries: Self = toml::from_str(&body)
            .map_err(|_| RedactionError::config("invalid canary file"))?;
        canaries.validate()?;
        Ok(canaries)
    }
}

/// Search normalised values inside prose as well as standalone leaves. Keep
/// letters in the surface so digit runs separated by words cannot be joined.
fn normalized_surface(category: &str, text: &str) -> String {
    match category {
        "EMAIL" => text.to_ascii_lowercase(),
        "TW_ID" => text.chars().filter(|c| !c.is_whitespace()).map(|c| c.to_ascii_uppercase()).collect(),
        _ => {
            let compact: String = text.chars()
                .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '－' | '.' | '(' | ')' | '（' | '）'))
                .map(|c| if ('０'..='９').contains(&c) {
                    char::from_u32('0' as u32 + c as u32 - '０' as u32).unwrap_or(c)
                } else { c }).collect();
            if matches!(category, "TW_MOBILE" | "TW_LANDLINE") {
                compact.replace("+886", "0")
            } else { compact }
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResidualHit { pub rule_id: String, pub category: String, pub path: String }
#[derive(Debug, Clone)]
pub struct CanaryHit { pub index: usize, pub path: String }
#[derive(Debug, Clone)]
pub struct CheckOutcome {
    pub sha256: String,
    pub bytes: usize,
    pub tokens: usize,
    pub residual: Vec<ResidualHit>,
    pub canary: Vec<CanaryHit>,
    pub action: ModelBoundAction,
}

impl CheckOutcome {
    pub fn action_for(&self, source: &Source, residual: CheckAction, canary: CheckAction) -> ModelBoundAction {
        if !self.canary.is_empty() && !matches!(source, Source::ToolResult { .. }) {
            return ModelBoundAction::Withhold;
        }
        if (!self.canary.is_empty() && canary == CheckAction::Withhold)
            || (!self.residual.is_empty() && residual == CheckAction::Withhold)
        {
            if matches!(source, Source::ToolResult { .. }) { ModelBoundAction::Withhold }
            else { ModelBoundAction::Stop }
        } else { ModelBoundAction::Audit }
    }
}

/// Paths use object member ordinals (`/@0`) rather than untrusted keys. They
/// identify structure without copying potentially sensitive object names into audit.
pub fn check(value: &Value, source: &Source, ctx: Option<&ToolContext<'_>>,
    engine: &RuleEngine, canaries: &Canaries) -> Result<CheckOutcome>
{
    validate_structured_value(value)?;
    canaries.validate()?;
    let encoded = serde_json::to_vec(value)?;
    let digest = ring::digest::digest(&ring::digest::SHA256, &encoded);
    let mut outcome = CheckOutcome {
        sha256: digest.as_ref().iter().map(|b| format!("{b:02x}")).collect(),
        bytes: encoded.len(), tokens: 0, residual: Vec::new(), canary: Vec::new(),
        action: ModelBoundAction::Audit,
    };
    let mut scanner = Scanner { engine, canaries, source, ctx, outcome: &mut outcome,
        remaining: crate::pipeline::MAX_EMBEDDED_JSON_BYTES, budget: crate::rules::ScanBudget::default() };
    scanner.walk(value, "", 0, true)?;
    let mut seen = std::collections::HashSet::new();
    outcome.residual.retain(|hit| seen.insert((hit.rule_id.clone(), hit.category.clone(), hit.path.clone())));
    Ok(outcome)
}

fn structural_pointer(mut value: &Value, pointer: &str) -> String {
    let mut path = String::new();
    for part in pointer.split('/').skip(1) {
        let key = part.replace("~1", "/").replace("~0", "~");
        match value {
            Value::Object(map) => {
                let Some((index, (_, next))) = map.iter().enumerate().find(|(_, (k, _))| *k == &key) else { break; };
                path.push_str(&format!("/@{index}"));
                value = next;
            }
            Value::Array(array) => {
                let Some((index, next)) = key.parse::<usize>().ok().and_then(|i| array.get(i).map(|v| (i, v))) else { break; };
                path.push_str(&format!("/{index}"));
                value = next;
            }
            _ => break,
        }
    }
    path
}

struct Scanner<'a, 'b> {
    engine: &'a RuleEngine, canaries: &'a Canaries, source: &'a Source,
    ctx: Option<&'a ToolContext<'a>>, outcome: &'b mut CheckOutcome, remaining: usize,
    budget: crate::rules::ScanBudget,
}

impl Scanner<'_, '_> {
    fn bounded(&self) -> Result<()> {
        if self.outcome.canary.len() + self.outcome.residual.len() > MAX_HITS {
            return Err(RedactionError::config("model-bound check exceeds hit limit"));
        }
        Ok(())
    }

    fn text(&mut self, text: &str, path: &str, numeric: bool) -> Result<()> {
        let spans = token_spans(text);
        self.outcome.tokens += spans.len();
        for hit in self.engine.all_text_matches_checked(text, self.source, &mut self.budget)? {
            if spans.iter().any(|(start, end)| hit.span.start < *end && *start < hit.span.end) {
                continue;
            }
            self.outcome.residual.push(ResidualHit {
                rule_id: hit.rule.id().into(), category: hit.rule.category().into(), path: path.into(),
            });
            self.bounded()?;
        }
        let surfaces: Vec<_> = if self.canaries.values.is_empty() { Vec::new() } else {
            CATEGORIES.iter().map(|category| normalized_surface(category, text)).collect()
        };
        for (index, value) in self.canaries.values.iter().enumerate() {
            let hit = text.contains(value) || CATEGORIES.iter().zip(&surfaces).any(|(category, haystack)| {
                let needle = crate::normalize(category, value);
                (!needle.is_empty() && haystack.contains(&needle))
                    || (numeric && needle.parse::<u64>().ok().zip(text.parse::<u64>().ok())
                        .is_some_and(|(a, b)| a == b))
            });
            if hit {
                self.outcome.canary.push(CanaryHit { index, path: path.into() });
                self.bounded()?;
            }
        }
        Ok(())
    }

    fn selected(&mut self, value: &Value, rule_id: &str, category: &str, path: &str) -> Result<()> {
        match value {
            Value::String(s) if !s.is_empty() && crate::token::Token::parse(s).is_none() => {
                self.outcome.residual.push(ResidualHit { rule_id: rule_id.into(), category: category.into(), path: path.into() });
            }
            Value::Number(_) | Value::Bool(_) => {
                self.outcome.residual.push(ResidualHit { rule_id: rule_id.into(), category: category.into(), path: path.into() });
            }
            Value::Array(a) => for (i, v) in a.iter().enumerate() { self.selected(v, rule_id, category, &format!("{path}/{i}"))?; },
            Value::Object(o) => for (i, v) in o.values().enumerate() { self.selected(v, rule_id, category, &format!("{path}/@{i}"))?; },
            _ => {}
        }
        self.bounded()
    }

    fn walk(&mut self, value: &Value, path: &str, depth: usize, record_root: bool) -> Result<()> {
        if depth >= crate::rules::json_path::MAX_PATH_DEPTH {
            return Err(RedactionError::config("model-bound check exceeds depth limit"));
        }
        self.remaining = self.remaining.checked_sub(16 + value.as_str().map_or(0, str::len))
            .ok_or_else(|| RedactionError::config("model-bound check exceeds size limit"))?;
        if record_root && let Some(ctx) = self.ctx {
            for hit in self.engine.apply_structured(value, ctx, &SourceSetting::from(crate::SourceMode::On)) {
                if let Some(selected) = value.pointer(&hit.pointer) {
                    // Never copy the pointer, since it contains untrusted keys.
                    let location = structural_pointer(value, &hit.pointer);
                    self.selected(selected, hit.rule.id(), hit.rule.category(), &format!("{path}{location}"))?;
                }
            }
        }
        match value {
            Value::String(s) => {
                if let Ok(inner) = serde_json::from_str::<Value>(s)
                    && (inner.is_array() || inner.is_object())
                {
                    validate_structured_value(&inner)?;
                    self.walk(&inner, &format!("{path}#"), depth + 1, true)?;
                } else {
                    self.text(s, path, false)?;
                }
            }
            Value::Number(n) => self.text(&n.to_string(), path, true)?,
            Value::Array(a) => for (i, v) in a.iter().enumerate() { self.walk(v, &format!("{path}/{i}"), depth + 1, false)?; },
            Value::Object(o) => for (i, (key, v)) in o.iter().enumerate() {
                let child_path = format!("{path}/@{i}");
                self.remaining = self.remaining.checked_sub(key.len())
                    .ok_or_else(|| RedactionError::config("model-bound check exceeds size limit"))?;
                self.text(key, &format!("{child_path}/@key"), false)?;
                self.walk(v, &child_path, depth + 1, key == "structuredContent")?;
            },
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ManagerPaths, RedactionConfig, RedactionManager, SourceMode};
    use serde_json::json;

    fn manager(home: &Path, config: RedactionConfig) -> RedactionManager {
        RedactionManager::open(config, ManagerPaths::under_home(home)).unwrap()
    }

    #[test]
    fn canary_metadata_never_returns_values_or_prefixes() {
        let canaries = Canaries { values: vec!["PRIVATE-CANARY-VALUE".into()] };
        let metadata = canaries.metadata();
        assert_eq!(metadata["count"], 1);
        assert_eq!(metadata["ids"][0].as_str().unwrap().len(), 64);
        assert!(metadata.get("values").is_none());
        assert!(!metadata.to_string().contains("PRIVATE"));
    }

    #[test]
    fn only_tool_results_create_global_canary_incidents() {
        for source in [Source::UserChannelInput { channel_id: "webchat".into(), authority: None },
            Source::SubAgentReply { agent_id: "child".into() },
            Source::OutboundNotice { agent_id: "child".into() },
            Source::SystemPrompt { component: "test".into() }, Source::CronContext,
            Source::ToolResult { tool_name: "test".into() }]
        {
            let tmp = tempfile::tempdir().unwrap();
            let m = manager(tmp.path(), RedactionConfig::default());
            std::fs::write(tmp.path().join("redaction/canaries.toml"), "values=['PRIVATE-CANARY']").unwrap();
            let out = m.check_model_bound(&json!("PRIVATE-CANARY"), &source, None, "a", None).unwrap();
            assert_eq!(out.action, ModelBoundAction::Withhold);
            assert_eq!(tmp.path().join("redaction/canary-alert.json").exists(), matches!(source, Source::ToolResult { .. }));
            let audit = std::fs::read_to_string(tmp.path().join("redaction/audit.jsonl")).unwrap();
            assert!(audit.contains("model_bound_check"));
            assert!(audit.contains("canary_leak"));
            assert!(!audit.contains("PRIVATE-CANARY"));
        }
    }

    #[test]
    fn scan_budget_is_shared_across_payload_leaves_and_fails_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = RedactionConfig::default();
        config.profiles.clear();
        let spec = toml::from_str("type='regex'\ncategory='X'\npattern='a'").unwrap();
        config.rules.insert("dense".into(), spec);
        let m = manager(tmp.path(), config);
        let source = Source::ToolResult { tool_name: "test".into() };
        let mut value = json!(["a".repeat(2100), "a".repeat(2100)]);
        assert!(m.check_model_bound(&value, &source, None, "a", None).is_err());
        let pipeline = m.pipeline("a", Some("s".into())).unwrap();
        value = json!("a".repeat(4097));
        assert!(pipeline.redact_value(&mut value, &ToolContext::new("test")).is_err());
    }

    #[test]
    fn model_bound_canary_withholds_whole_payload_and_other_sources_locally() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("redaction")).unwrap();
        std::fs::write(tmp.path().join("redaction/canaries.toml"),
            "values=['0904000123', 'canary.hr@mail.invalid']").unwrap();
        let m = manager(tmp.path(), RedactionConfig::default());
        let value = json!({"content":[{"text":"safe"}],"structuredContent":{"phone":904000123,"email":"CANARY.HR@MAIL.INVALID"}});
        let out = m.check_model_bound(&value, &Source::ToolResult { tool_name:"db_select".into() },
            Some(&ToolContext::new("db_select")), "a", Some("s")).unwrap();
        assert_eq!(out.action, ModelBoundAction::Withhold);
        assert!(out.canary.iter().any(|h| h.index == 0));
        assert!(out.canary.iter().any(|h| h.index == 1));
        assert_eq!(out.bytes, serde_json::to_vec(&value).unwrap().len());
        assert_eq!(out.sha256.len(), 64);
        let stopped = m.check_model_bound(&json!("0904000123"), &Source::CronContext, None, "a", None).unwrap();
        assert_eq!(stopped.action, ModelBoundAction::Withhold);
        let audit = std::fs::read_to_string(tmp.path().join("redaction/audit.jsonl")).unwrap();
        for secret in ["0904000123", "904000123", "CANARY.HR", "phone", "email", "safe"] {
            assert!(!audit.contains(secret), "audit must not contain payload: {secret}");
        }
        assert!(audit.contains("canary_leak"));
        assert!(audit.contains("model_bound_check"));
    }

    #[test]
    fn model_bound_residuals_only_audit_with_redaction_off_and_exclude_tokens() {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = RedactionConfig::default();
        config.profiles = vec!["taiwan_strict".into(), "field_names_tw".into()];
        config.sources.tool_results.mode = SourceMode::Off;
        let m = manager(tmp.path(), config);
        let source = Source::ToolResult { tool_name: "db_select".into() };
        let token = "<REDACT:EMAIL:abcdef01abcdef01abcdef01abcdef01>";
        let value = json!({"structuredContent":{"email":"alice@acme.com", "phone":904000123},
            "content":[{"text": "{\"email\":\"bob@acme.com\"}"}],"token": token});
        let out = m.check_model_bound(&value, &source, Some(&ToolContext::new("db_select")), "a", Some("s")).unwrap();
        assert_eq!(out.action, ModelBoundAction::Audit);
        assert!(!out.residual.is_empty());
        assert!(out.residual.iter().any(|h| h.category == "TW_MOBILE" && h.rule_id == "field_names_tw_mobile"));
        assert_eq!(out.tokens, 1);
        let audit = std::fs::read_to_string(tmp.path().join("redaction/audit.jsonl")).unwrap();
        assert!(audit.contains("unredacted_tool_result"));
        assert!(!audit.contains("alice@"));
        assert!(!audit.contains("bob@"));
        let clean = m.check_model_bound(&json!({"email":token}), &source,
            Some(&ToolContext::new("db_select")), "a", None).unwrap();
        assert!(clean.residual.is_empty());
        let embedded = m.check_model_bound(&json!({"text":json!({"email":token}).to_string()}),
            &source, Some(&ToolContext::new("db_select")), "a", None).unwrap();
        assert_eq!(embedded.tokens, 1);
        assert!(embedded.residual.is_empty());
    }

    #[test]
    fn model_bound_actions_are_strict_and_configurable() {
        let defaults: RedactionConfig = toml::from_str("").unwrap();
        assert_eq!(defaults.residual_action, CheckAction::Audit);
        assert_eq!(defaults.canary_action, CheckAction::Withhold);
        for invalid in ["canary_action='stop'", "residual_action='allow'", "canary_action=true"] {
            assert!(toml::from_str::<RedactionConfig>(invalid).is_err());
        }
        let config: RedactionConfig = toml::from_str("residual_action='withhold'\ncanary_action='audit'").unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let mut config = config;
        config.profiles = vec!["taiwan_strict".into()];
        let m = manager(tmp.path(), config);
        let out = m.check_model_bound(&json!("alice@acme.com"), &Source::CronContext, None, "a", None).unwrap();
        assert_eq!(out.action, ModelBoundAction::Stop);
        let engine = RuleEngine::from_specs(Vec::new()).unwrap();
        let canaries = Canaries { values: vec!["only-canary".into()] };
        let out = check(&json!("only-canary"), &Source::CronContext, None, &engine, &canaries).unwrap();
        assert_eq!(out.action_for(&Source::CronContext, CheckAction::Withhold, CheckAction::Audit), ModelBoundAction::Withhold);
    }

    #[test]
    fn model_bound_canary_file_limits_and_poison_on_invalid_updates() {
        let tmp = tempfile::tempdir().unwrap();
        let m = manager(tmp.path(), RedactionConfig::default());
        let path = tmp.path().join("redaction/canaries.toml");
        for bad in ["values=['abc']", "values=['sensitive'", "values=true", "extra=[]"] {
            std::fs::write(&path, bad).unwrap();
            assert!(RedactionManager::open(RedactionConfig::default(), ManagerPaths::under_home(tmp.path())).is_err());
            let error = m.check_model_bound(&json!("safe"), &Source::CronContext, None, "a", None).unwrap_err();
            assert!(!error.to_string().contains("sensitive"));
        }
        assert!(Canaries { values: vec!["test".into(); 51] }.validate().is_err());
        assert!(Canaries { values: vec!["字".repeat(128)] }.validate().is_ok());
        assert!(Canaries { values: vec!["字".repeat(129)] }.validate().is_err());
        std::fs::write(&path, "x".repeat(MAX_CANARY_FILE_BYTES as usize + 1)).unwrap();
        assert!(Canaries::load(&path).is_err());
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(Canaries::load(&path).is_err());
    }

    #[test]
    fn model_bound_bounds_untrusted_inputs_and_never_logs_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let m = manager(tmp.path(), RedactionConfig::default());
        let large = json!("x".repeat(crate::pipeline::MAX_EMBEDDED_JSON_BYTES));
        assert!(m.check_model_bound(&large, &Source::CronContext, None, "a", None).is_err());
        let mut deep = json!("value");
        for _ in 0..crate::rules::json_path::MAX_PATH_DEPTH { deep = json!([deep]); }
        assert!(m.check_model_bound(&deep, &Source::CronContext, None, "a", None).is_err());
        std::fs::write(tmp.path().join("redaction/canaries.toml"), "values=['private-key']").unwrap();
        let out = m.check_model_bound(&json!({"private-key":"safe"}), &Source::CronContext, None, "a", None).unwrap();
        assert_eq!(out.action, ModelBoundAction::Withhold);
        let audit = std::fs::read_to_string(tmp.path().join("redaction/audit.jsonl")).unwrap();
        assert!(!audit.contains("private-key"));
        assert!(!audit.contains("safe"));
    }
}

#[cfg(test)]
mod normalization_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn model_bound_normalized_canaries_in_prose() {
        let engine = RuleEngine::from_specs(Vec::new()).unwrap();
        let canaries = Canaries { values: vec!["0904000123".into(), "canary.hr@mail.invalid".into()] };
        for text in ["請撥 0904-000-123 聯絡", "call +886904000123 now", "請撥 ０９０４０００１２３", "信箱 CANARY.HR@MAIL.INVALID"] {
            let out = check(&json!(text), &Source::CronContext, None, &engine, &canaries).unwrap();
            assert!(!out.canary.is_empty(), "normalised canary not detected");
        }

    }
}
