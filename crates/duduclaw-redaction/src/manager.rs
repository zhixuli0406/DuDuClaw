//! `RedactionManager` — top-level façade for callers (gateway, channel,
//! dashboard).
//!
//! Owns the shared [`VaultStore`], the compiled [`RuleEngine`], the
//! [`AuditSink`], and per-agent key bytes. Hands out per-session
//! [`RedactionPipeline`] instances on demand. Also exposes egress
//! evaluation so tool dispatchers can call `decide_tool_call` without
//! materialising a pipeline.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;

use crate::audit::{AuditSink, InMemoryAuditSink, JsonlAuditSink, NullAuditSink};
use crate::config::{Profile, RedactionConfig, SourcePolicy};
use crate::data_source::{DataSource, registry};
use crate::egress::{EgressDecision, EgressEvaluator};
use crate::engine::{EngineOptions, RuleEngine};
use crate::ner::{InstallDirs, NerConfig};
use crate::error::{RedactionError, Result};
use crate::pipeline::RedactionPipeline;
use crate::profiles;
use crate::rules::RuleSpec;
use crate::vault::VaultStore;

/// Paths the manager needs on disk.
#[derive(Debug, Clone)]
pub struct ManagerPaths {
    /// Directory holding per-agent key files (`<agent>.key`).
    pub key_dir: PathBuf,
    /// Path to the SQLite vault file.
    pub vault_db: PathBuf,
    /// Path to the JSONL audit log file (None = required audit fails closed).
    pub audit_log: Option<PathBuf>,
    /// Path to the force-override flag file.
    pub override_flag: PathBuf,
    /// Directory holding the shared wiki's identity records
    /// (`<home>/shared/wiki/identity/people`), the name source for
    /// `type = "identity"` rules. `None` ⇒ no identity source in this context
    /// and an identity rule fails to compile (fail-closed).
    pub identity_people_dir: Option<PathBuf>,
    /// Where the NER model and the ONNX Runtime library live
    /// (`<home>/models/privacy-filter`, `<home>/lib/onnxruntime`). `None` ⇒
    /// no model directory in this context and a `type = "ner"` rule fails to
    /// compile (fail-closed).
    pub ner_dirs: Option<InstallDirs>,
}

impl ManagerPaths {
    /// Sensible defaults rooted at `<duduclaw_home>/redaction/`.
    pub fn under_home(home: &std::path::Path) -> Self {
        let base = home.join("redaction");
        Self {
            key_dir: base.join("keys"),
            vault_db: base.join("vault.db"),
            audit_log: Some(base.join("audit.jsonl")),
            override_flag: base.join("override.flag"),
            identity_people_dir: Some(
                home.join("shared").join("wiki").join("identity").join("people"),
            ),
            // Deliberately NOT under `redaction/`: the model is a shared
            // ~945 MB artefact, and `<home>/models/` is where every other
            // local model already lives.
            ner_dirs: Some(InstallDirs::under_home(home)),
        }
    }
}

/// Top-level service object.
pub struct RedactionManager {
    config: RedactionConfig,
    engine: Arc<RuleEngine>,
    vault: Arc<VaultStore>,
    audit: Arc<dyn AuditSink>,
    paths: ManagerPaths,
    canary_root: Option<PathBuf>,
    memory_canaries: crate::model_bound::Canaries,
    egress: Arc<EgressEvaluator>,
}

/// Materialise the data-source registry a config resolves to: the built-in
/// `odoo` / `duduclaw_db` / `duduclaw_files` entries plus the operator's
/// `[redaction.data_sources.*]` blocks.
///
/// Split out of [`RedactionManager::open`] for the same reason as
/// [`resolve_rule_specs`]: the dashboard dry-compiles a candidate config and
/// must resolve sources exactly the way the live manager does.
pub fn resolve_data_sources(config: &RedactionConfig) -> Result<HashMap<String, DataSource>> {
    registry(&config.data_sources)
}

/// Materialise the full rule-spec list a config resolves to: built-in and
/// custom profiles first, then the inline `[redaction.rules.*]` entries which
/// override profile rules on id collision.
///
/// Split out of [`RedactionManager::open`] so callers that need to *dry-compile*
/// a candidate config (the dashboard's `redaction.update` field-rule editor)
/// resolve exactly the same specs the live manager would — a second copy of
/// this walk would drift the moment profile resolution changes.
pub fn resolve_rule_specs(config: &RedactionConfig, paths: &ManagerPaths) -> Result<Vec<RuleSpec>> {
    let mut specs: Vec<RuleSpec> = Vec::new();
    for profile_name in &config.profiles {
        let Some(profile) = profiles::load_builtin(profile_name)? else {
            // Custom profile: try `<key_dir>/../profiles/<name>.toml`.
            let custom_path = paths
                .key_dir
                .parent()
                .unwrap_or(&paths.key_dir)
                .join("profiles")
                .join(format!("{profile_name}.toml"));
            if !custom_path.exists() {
                return Err(RedactionError::config(format!(
                    "redaction profile '{profile_name}' not found (neither built-in nor at {})",
                    custom_path.display()
                )));
            }
            let custom = Profile::from_path(custom_path)?;
            specs.extend(custom.into_specs());
            continue;
        };
        specs.extend(profile.into_specs());
    }
    // Inline rules override profile rules on id collision: walk last so
    // they end up later in the specs vec — same-id earlier specs are
    // shadowed by the engine's later compile-and-overwrite by id.
    for (id, mut spec) in config.rules.clone() {
        spec.id = id;
        // Drop any earlier spec with the same id.
        specs.retain(|s| s.id != spec.id);
        specs.push(spec);
    }
    Ok(specs)
}

/// Validate `config` and compile its rule engine exactly as
/// [`RedactionManager::open`] does, without opening the vault. For callers
/// that only need to find and mark sensitive spans (the knowledge base
/// de-identifying passages before a cloud embedding call).
pub fn build_engine(config: &RedactionConfig, paths: &ManagerPaths) -> Result<RuleEngine> {
    config.validate()?;
    // Materialise rule specs from profiles + inline rules.
    let specs = resolve_rule_specs(config, paths)?;
    RuleEngine::from_specs_with(
        specs,
        &EngineOptions {
            identity_people_dir: paths.identity_people_dir.clone(),
            data_sources: resolve_data_sources(config)?,
            ner_dirs: paths.ner_dirs.clone(),
            ner: config.ner.clone(),
        },
    )
}

impl RedactionManager {
    /// Build a manager from a [`RedactionConfig`] and on-disk paths.
    ///
    /// `extra_specs` is appended to the rules resolved from profiles +
    /// inline `[redaction.rules.*]` entries. The gateway typically loads
    /// these once at startup and shares the resulting `Arc<RedactionManager>`.
    pub fn open(config: RedactionConfig, paths: ManagerPaths) -> Result<Self> {
        let canary_root = paths.key_dir.parent()
            .ok_or_else(|| RedactionError::config("redaction key directory has no parent"))?
            .to_path_buf();
        crate::model_bound::Canaries::load(&canary_root.join("canaries.toml"))?;
        let engine = Arc::new(build_engine(&config, &paths)?);
        let vault = Arc::new(VaultStore::open(&paths.vault_db, &paths.key_dir)?);
        let audit: Arc<dyn AuditSink> = match &paths.audit_log {
            Some(p) => Arc::new(JsonlAuditSink::new(p.clone())),
            None => Arc::new(NullAuditSink),
        };
        if config.consistency.effective_scope() == crate::config::ConsistencyScope::Organization {
            vault.organization_key()?;
        }
        let egress = Arc::new(EgressEvaluator::new(config.tool_egress.clone()));

        Ok(Self {
            config,
            engine,
            vault,
            audit,
            paths,
            canary_root: Some(canary_root),
            memory_canaries: crate::model_bound::Canaries::default(),
            egress,
        })
    }

    /// Construct a diagnostic manager without filesystem resources. Custom
    /// profiles must already be parsed; identity/NER resources fail closed.
    /// Audit records are acknowledged in memory only, without tracing output.
    pub fn in_memory(config: RedactionConfig, custom: HashMap<String, Profile>,
        canaries: crate::model_bound::Canaries) -> Result<Self> {
        config.validate()?;
        canaries.validate()?;
        let mut specs = Vec::new();
        for name in &config.profiles {
            let profile = profiles::load_builtin(name)?.or_else(|| custom.get(name).cloned())
                .ok_or_else(|| RedactionError::config("missing diagnostic profile"))?;
            specs.extend(profile.into_specs());
        }
        for (id, mut spec) in config.rules.clone() {
            spec.id = id;
            specs.retain(|s| s.id != spec.id);
            specs.push(spec);
        }
        let engine = Arc::new(RuleEngine::from_specs_with(specs, &EngineOptions {
            identity_people_dir: None, ner_dirs: None, ner: config.ner.clone(),
            data_sources: resolve_data_sources(&config)?,
        })?);
        let vault = Arc::new(VaultStore::open_in_memory()?);
        if config.consistency.effective_scope() == crate::config::ConsistencyScope::Organization {
            vault.organization_key()?;
        }
        let egress = Arc::new(EgressEvaluator::new(config.tool_egress.clone()));
        Ok(Self { config, engine, vault, audit: Arc::new(InMemoryAuditSink::default()), egress,
            canary_root: None, memory_canaries: canaries,
            paths: ManagerPaths { key_dir: PathBuf::new(), vault_db: PathBuf::new(),
                audit_log: None, override_flag: PathBuf::new(), identity_people_dir: None, ner_dirs: None } })
    }

    /// Whether redaction is enabled at this manager's config layer. Multi-layer
    /// resolution lives in `toggle::compute_effective_enabled`.
    pub fn config_enabled(&self) -> bool {
        self.config.enabled
    }

    pub fn paths(&self) -> &ManagerPaths {
        &self.paths
    }

    pub fn vault(&self) -> &Arc<VaultStore> {
        &self.vault
    }

    pub fn audit_sink(&self) -> &Arc<dyn AuditSink> {
        &self.audit
    }

    pub fn engine(&self) -> &Arc<RuleEngine> {
        &self.engine
    }

    /// `[redaction.ner]` as this manager resolved it.
    pub fn ner_config(&self) -> &NerConfig {
        &self.config.ner
    }

    pub fn source_policy(&self) -> &SourcePolicy {
        &self.config.sources
    }

    pub fn vault_ttl_hours(&self) -> i64 {
        self.config.vault_ttl_hours
    }

    pub fn purge_after_expire_days(&self) -> u32 {
        self.config.purge_after_expire_days
    }

    /// Check the final payload even when its source's redaction is off.
    /// File-backed managers reload canaries on each check; diagnostics use only
    /// the canaries supplied at construction and never publish disk alerts.
    pub fn check_model_bound(
        &self, value: &Value, source: &crate::Source, ctx: Option<&crate::ToolContext<'_>>,
        agent_id: &str, session_id: Option<&str>,
    ) -> Result<crate::model_bound::CheckOutcome> {
        use crate::audit::AuditEvent;
        let loaded;
        let canaries = if let Some(root) = &self.canary_root {
            loaded = crate::model_bound::Canaries::load(&root.join("canaries.toml"))?;
            &loaded
        } else {
            &self.memory_canaries
        };
        let mut out = crate::model_bound::check(value, source, ctx, &self.engine, canaries)?;
        out.action = out.action_for(source, self.config.residual_action, self.config.canary_action);
        let tool = ctx.map(|c| c.tool_name.to_string()).or_else(|| match source {
            crate::Source::ToolResult { tool_name } => Some(tool_name.clone()), _ => None,
        });
        self.audit.emit_required(AuditEvent::ModelBoundCheck {
            agent_id: agent_id.into(), session_id: session_id.map(str::to_string),
            source: source.category().into(), tool: tool.clone(), sha256: out.sha256.clone(),
            bytes: out.bytes, tokens: out.tokens, residual: out.residual.len(), canary: out.canary.len(),
        })?;
        if !out.canary.is_empty() && matches!(source, crate::Source::ToolResult { .. }) {
            if let Some(root) = &self.canary_root {
                crate::dashboard::record_canary_alert(root)?;
            }
        }
        for hit in &out.canary {
            self.audit.emit_required(AuditEvent::CanaryLeak {
                agent_id: agent_id.into(), session_id: session_id.map(str::to_string),
                source: source.category().into(), tool: tool.clone(), canary_index: hit.index,
                path: hit.path.clone(), action: out.action,
            })?;
        }
        if matches!(source, crate::Source::ToolResult { .. })
            && matches!(self.config.sources.tool_results.mode,
                crate::SourceMode::Off | crate::SourceMode::Inherit | crate::SourceMode::Selective)
        {
            self.audit.emit_required(AuditEvent::UnredactedToolResult {
                agent_id: agent_id.into(), session_id: session_id.map(str::to_string), tool,
            })?;
        }
        Ok(out)
    }

    /// Read the current root under the cross-process rotation lock.
    pub fn agent_key(&self, agent_id: &str) -> Result<crate::vault::key::SecretKey> {
        self.vault.agent_key(agent_id)
    }

    pub fn rotate_key(&self, subject: &str) -> Result<i64> {
        self.vault.rotate_key(subject)
    }

    /// Mint a fresh [`RedactionPipeline`] for a `(agent_id, session_id)` pair.
    ///
    /// Pipelines are cheap value types (they hold `Arc`s to the shared
    /// engine / vault / audit) so callers can construct one per turn
    /// without worry.
    pub fn pipeline(
        &self,
        agent_id: &str,
        session_id: Option<String>,
    ) -> Result<RedactionPipeline> {
        let key_bytes = self.agent_key(agent_id)?;
        let organization_key = if self.config.consistency.effective_scope() == crate::config::ConsistencyScope::Organization {
            Some(self.vault.organization_key()?)
        } else { None };
        RedactionPipeline::new(
            self.engine.clone(),
            self.vault.clone(),
            self.audit.clone(),
            agent_id,
            session_id,
            &key_bytes[..],
            self.config.sources.clone(),
            self.config.vault_ttl_hours,
        ).with_live_keys().with_consistency(self.config.consistency.clone(), organization_key.as_deref())
    }

    /// One-shot egress decision — caller hands us the tool name + arg
    /// JSON, we look up the rule + restore against the vault.
    pub fn decide_tool_call(
        &self,
        tool_name: &str,
        args: &Value,
        agent_id: &str,
        session_id: Option<&str>,
        caller: &crate::source::Caller,
    ) -> Result<EgressDecision> {
        self.egress
            .decide(tool_name, args, agent_id, session_id, caller, &self.vault, &*self.audit)
    }

    /// Host-verified request authority; proxies/interceptors must pass None.
    #[allow(clippy::too_many_arguments)]
    pub fn decide_tool_call_with_context(
        &self,
        tool_name: &str,
        args: &Value,
        agent_id: &str,
        session_id: Option<&str>,
        caller: &crate::source::Caller,
        user_supplied_context: Option<&crate::UserInputAuthority>,
    ) -> Result<EgressDecision> {
        self.egress.decide_with_context(
            tool_name, args, agent_id, session_id, caller, &self.vault, &*self.audit,
            user_supplied_context,
        )
    }
}

impl std::fmt::Debug for RedactionManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RedactionManager")
            .field("enabled", &self.config.enabled)
            .field("paths", &self.paths)
            .field("rules", &self.engine.rule_count())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{RedactionConfig, ToolEgressRule, RestoreArgsMode};
    use crate::source::{Caller, RestoreTarget, Source};
    use tempfile::TempDir;

    fn paths(tmp: &TempDir) -> ManagerPaths {
        ManagerPaths::under_home(tmp.path())
    }

    fn cfg_with(profile: &str) -> RedactionConfig {
        let mut c = RedactionConfig::default();
        c.enabled = true;
        c.profiles = vec![profile.into()];
        c
    }

    #[test]
    fn opens_with_builtin_profile() {
        let tmp = TempDir::new().unwrap();
        let m = RedactionManager::open(cfg_with("general"), paths(&tmp)).unwrap();
        assert!(m.engine.rule_count() > 0);
    }

    #[test]
    fn unknown_profile_errors() {
        let tmp = TempDir::new().unwrap();
        let err = RedactionManager::open(cfg_with("does_not_exist"), paths(&tmp)).unwrap_err();
        assert!(matches!(err, RedactionError::Config(_)));
    }

    #[test]
    fn end_to_end_round_trip_through_manager() {
        let tmp = TempDir::new().unwrap();
        let m = RedactionManager::open(cfg_with("general"), paths(&tmp)).unwrap();
        let pipe = m.pipeline("agnes", Some("s1".into())).unwrap();

        let red = pipe
            .redact(
                "contact alice@acme.com",
                &Source::ToolResult { tool_name: "odoo.search".into() },
            )
            .unwrap();
        assert!(red.redacted_text.contains("<REDACT:"));

        let restored = pipe
            .restore(&red.redacted_text, &Caller::owner("agnes"), RestoreTarget::UserChannel)
            .unwrap();
        assert!(restored.contains("alice@acme.com"));
    }

    #[test]
    fn agent_key_is_persistent() {
        let tmp = TempDir::new().unwrap();
        let m = RedactionManager::open(cfg_with("general"), paths(&tmp)).unwrap();
        let k1 = m.agent_key("agnes").unwrap();
        let k2 = m.agent_key("agnes").unwrap();
        assert_eq!(k1, k2);
    }

    #[test]
    fn decide_tool_call_denies_unknown_tools() {
        let tmp = TempDir::new().unwrap();
        let cfg = cfg_with("general");
        // No tool_egress entry → default deny.
        let m = RedactionManager::open(cfg, paths(&tmp)).unwrap();
        let pipe = m.pipeline("agnes", Some("s1".into())).unwrap();
        let red = pipe
            .redact(
                "alice@acme.com",
                &Source::ToolResult { tool_name: "x".into() },
            )
            .unwrap();
        let tok = red.tokens_written[0].as_str().to_string();
        let dec = m
            .decide_tool_call(
                "web_fetch",
                &serde_json::json!({"url": tok}),
                "agnes",
                Some("s1"),
                &crate::source::Caller::owner("agnes"),
            )
            .unwrap();
        assert!(matches!(dec, EgressDecision::Deny { .. }));
    }

    #[test]
    fn decide_tool_call_allows_whitelisted_with_restore() {
        let tmp = TempDir::new().unwrap();
        let mut cfg = cfg_with("general");
        cfg.tool_egress.insert(
            "send_email".into(),
            ToolEgressRule {
                restore_args: RestoreArgsMode::Restore,
                restore_form: Default::default(),
                audit_reveal: false,
            },
        );
        let m = RedactionManager::open(cfg, paths(&tmp)).unwrap();
        let pipe = m.pipeline("agnes", Some("s1".into())).unwrap();
        let red = pipe
            .redact(
                "alice@acme.com",
                &Source::ToolResult { tool_name: "x".into() },
            )
            .unwrap();
        let tok = red.tokens_written[0].as_str().to_string();
        let dec = m
            .decide_tool_call(
                "send_email",
                &serde_json::json!({"to": tok}),
                "agnes",
                Some("s1"),
                &crate::source::Caller::owner("agnes"),
            )
            .unwrap();
        match dec {
            EgressDecision::Allow { args, .. } => {
                assert_eq!(args["to"], serde_json::Value::String("alice@acme.com".into()));
            }
            other => panic!("expected Allow, got {other:?}"),
        }
    }

    #[test]
    fn inline_rules_override_profile_rules_by_id() {
        let tmp = TempDir::new().unwrap();
        let mut cfg = cfg_with("general");
        // Override the built-in `email` rule with a stricter pattern.
        use crate::rules::{RestoreScope, RuleKind, RuleSpec};
        cfg.rules.insert(
            "email".into(),
            RuleSpec {
                id: "email".into(),
                category: "EMAIL_STRICT".into(),
                restore_scope: RestoreScope::Owner,
                priority: 80,
                cross_session_stable: false,
                apply_to_system_prompt: false,
                enabled: true,
                boundary: Default::default(),
                checksum: Default::default(),
                kind: RuleKind::Regex { pattern: r"strict@example\.com".into() },
            },
        );
        let m = RedactionManager::open(cfg, paths(&tmp)).unwrap();
        let pipe = m.pipeline("a", Some("s".into())).unwrap();
        // Non-strict email should NOT match anymore (we replaced the rule).
        let red = pipe
            .redact(
                "alice@acme.com",
                &Source::ToolResult { tool_name: "x".into() },
            )
            .unwrap();
        assert!(
            !red.redacted_text.contains("<REDACT:EMAIL"),
            "expected the original 'email' rule to be shadowed: {}",
            red.redacted_text
        );
    }
    #[test]
    fn in_memory_manager_canary_withholds_without_creating_files() {
        const CHILD: &str = "DUDUCLAW_MEMORY_CANARY_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            // Isolate relative writes without changing the test runner's cwd.
            let dir = tempfile::tempdir().unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "manager::tests::in_memory_manager_canary_withholds_without_creating_files", "--nocapture"])
                .env(CHILD, "1")
                .current_dir(dir.path())
                .output().unwrap();
            assert!(output.status.success(), "child failed: {}\nstdout:\n{}\nstderr:\n{}",
                output.status, String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr));
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
            return;
        }
        let manager = RedactionManager::in_memory(cfg_with("general"), HashMap::new(),
            crate::model_bound::Canaries { values: vec!["PRIVATE-CANARY".into()] }).unwrap();
        assert!(manager.canary_root.is_none());
        let out = manager.check_model_bound(&serde_json::json!({"value": "PRIVATE-CANARY"}),
            &crate::Source::ToolResult { tool_name: "db_select".into() }, None,
            "alice", Some("diagnostic")).unwrap();
        assert_eq!(out.action, crate::model_bound::ModelBoundAction::Withhold);
        assert_eq!(out.canary.len(), 1);
        let pipeline = manager.pipeline("alice", Some("diagnostic".into())).unwrap();
        let original = "memory-only-sentinel@example.invalid";
        let redacted = pipeline.redact(original,
            &Source::ToolResult { tool_name: "db_select".into() }).unwrap();
        assert_ne!(redacted.redacted_text, original);
        assert_eq!(pipeline.restore(&redacted.redacted_text, &Caller::owner("alice"),
            RestoreTarget::UserChannel).unwrap(), original);
        assert_eq!(std::fs::read_dir(".").unwrap().count(), 0);
    }

    #[test]
    fn in_memory_manager_sink_is_not_used_by_file_backed_managers() {
        for enabled in [false, true] {
            let dir = TempDir::new().unwrap();
            let mut paths = paths(&dir);
            let audit_path = paths.audit_log.clone().unwrap();
            if !enabled { paths.audit_log = None; }
            let manager = RedactionManager::open(cfg_with("general"), paths).unwrap();
            let pipeline = manager.pipeline("alice", Some("test".into())).unwrap();
            let original = "file-backed@example.invalid";
            let redacted = pipeline.redact(original,
                &Source::ToolResult { tool_name: "db_select".into() }).unwrap();
            assert_ne!(redacted.redacted_text, original);
            let checked = manager.check_model_bound(&serde_json::json!({"content":"safe"}),
                &Source::ToolResult { tool_name: "db_select".into() }, None,
                "alice", Some("test"));
            if enabled {
                checked.unwrap();
                assert_eq!(pipeline.restore(&redacted.redacted_text, &Caller::owner("alice"),
                    RestoreTarget::UserChannel).unwrap(), original);
                assert!(std::fs::read_to_string(audit_path).unwrap().contains("restore_ok"));
            } else {
                assert!(checked.unwrap_err().to_string().contains("required audit sink unavailable"));
                assert!(!audit_path.exists());
            }
        }
    }

    #[test]
    fn in_memory_manager_never_uses_paths_and_restores_with_ephemeral_keys() {
        let manager = RedactionManager::in_memory(cfg_with("general"), HashMap::new(),
            crate::model_bound::Canaries::default()).unwrap();
        assert!(manager.paths().key_dir.as_os_str().is_empty());
        assert!(manager.paths().vault_db.as_os_str().is_empty());
        assert!(manager.paths().audit_log.is_none());
        let pipeline = manager.pipeline("alice", Some("diagnostic".into())).unwrap();
        let source = crate::Source::ToolResult { tool_name: "db_select".into() };
        let original = "memory-only-sentinel@example.invalid";
        let result = pipeline.redact(original, &source).unwrap();
        assert_ne!(result.redacted_text, original);
        assert_eq!(pipeline.restore(&result.redacted_text, &crate::Caller::owner("alice"),
            crate::RestoreTarget::UserChannel).unwrap(), original);
        assert!(manager.vault().in_memory_originals().unwrap().values().any(|value| value == original));
        assert_eq!(manager.agent_key("alice").unwrap(), manager.agent_key("alice").unwrap());
        assert!(manager.rotate_key("agent:alice").is_err());
        manager.check_model_bound(&serde_json::json!({"content":result.redacted_text}),
            &source, None, "alice", Some("diagnostic")).unwrap();
        let other = RedactionManager::in_memory(cfg_with("general"), HashMap::new(),
            crate::model_bound::Canaries::default()).unwrap();
        assert_ne!(manager.agent_key("alice").unwrap(), other.agent_key("alice").unwrap());
    }

}
