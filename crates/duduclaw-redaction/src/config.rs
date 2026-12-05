//! Configuration types for the redaction pipeline.
//!
//! Two layers:
//! - [`RedactionConfig`] — top-level (used as both global `config.toml`
//!   block and agent-level `agent.toml` block).
//! - [`Profile`] — a reusable rule bundle loaded from a profile file
//!   (built-in or `~/.duduclaw/redaction_profiles/custom/`).

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::data_source::DataSourceDef;
use crate::ner::NerConfig;
use crate::error::{RedactionError, Result};
use crate::rules::RuleSpec;

/// Default vault TTL in hours (7 days).
pub const DEFAULT_VAULT_TTL_HOURS: i64 = 168;

/// Default purge-after-expire window in days.
pub const DEFAULT_PURGE_AFTER_EXPIRE_DAYS: u32 = 30;

/// Top-level redaction config.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RedactionConfig {
    /// Master switch for this config layer (config.toml or agent.toml).
    pub enabled: bool,

    /// TTL applied to new vault entries.
    pub vault_ttl_hours: i64,

    /// How long to keep expired tokens before permanent purge.
    pub purge_after_expire_days: u32,

    /// `closed` (default — fail-closed) or `open`. MVP only accepts
    /// `closed`; setting `open` raises a config error.
    pub fail_mode: String,

    /// Profile names to combine. Order matters — later overrides
    /// earlier on rule-id collision.
    pub profiles: Vec<String>,

    /// Source-policy overrides.
    pub sources: SourcePolicy,

    /// Tool egress whitelist (default deny). Keys can use `*` wildcard
    /// suffix, e.g. `"odoo.*"`.
    pub tool_egress: HashMap<String, ToolEgressRule>,

    /// Inline rule definitions (override + supplement profile rules).
    pub rules: HashMap<String, RuleSpec>,

    /// Operator-defined data sources (`[redaction.data_sources.<name>]`) —
    /// which tools return records of which table, and where those records
    /// sit in the tool result. `db_field` rules name one of these (or one of
    /// the built-ins) in `source`.
    ///
    /// Deliberately distinct from [`Self::sources`], which is the *input
    /// source* policy (user_input / tool_results / …); the two words collide
    /// in English but never in the TOML.
    pub data_sources: HashMap<String, DataSourceDef>,

    /// `[redaction.ner]` — settings for the local NER model ("AI 智慧偵測").
    /// Inert unless a `type = "ner"` rule is active, so the default costs
    /// nothing; see [`crate::ner`].
    pub ner: NerConfig,

    /// Admin-controlled cross-conversation token policy.
    pub consistency: ConsistencyConfig,

    pub residual_action: crate::model_bound::CheckAction,
    pub canary_action: crate::model_bound::CheckAction,
}

impl Default for RedactionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            vault_ttl_hours: DEFAULT_VAULT_TTL_HOURS,
            purge_after_expire_days: DEFAULT_PURGE_AFTER_EXPIRE_DAYS,
            fail_mode: "closed".into(),
            profiles: Vec::new(),
            sources: SourcePolicy::default(),
            tool_egress: HashMap::new(),
            rules: HashMap::new(),
            data_sources: HashMap::new(),
            ner: NerConfig::default(),
            consistency: ConsistencyConfig::default(),
            residual_action: crate::model_bound::CheckAction::Audit,
            canary_action: crate::model_bound::CheckAction::Withhold,
        }
    }
}

impl RedactionConfig {
    /// Validate config invariants. Called after loading.
    pub fn validate(&self) -> Result<()> {
        self.consistency.validate()?;
        for (tool, rule) in &self.tool_egress {
            if rule.restore_args == RestoreArgsMode::UserSupplied
                && !crate::egress::USER_SUPPLIED_RESTORE_TOOLS.contains(&tool.as_str())
            {
                return Err(RedactionError::config(format!(
                    "user_supplied restore is not permitted for tool '{tool}'"
                )));
            }
        }
        if self.fail_mode != "closed" {
            return Err(RedactionError::config(format!(
                "fail_mode must be 'closed' in MVP, got '{}'",
                self.fail_mode
            )));
        }
        if self.vault_ttl_hours <= 0 {
            return Err(RedactionError::config(format!(
                "vault_ttl_hours must be positive, got {}",
                self.vault_ttl_hours
            )));
        }
        Ok(())
    }
}

/// Requested stable-token domain. Missing or malformed consent only narrows it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsistencyScope {
    #[default]
    Employee,
    Organization,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrganizationAck {
    pub by: String,
    pub at: String,
}

impl OrganizationAck {
    pub fn is_valid(&self) -> bool {
        !self.by.trim().is_empty() && self.by.len() <= 256
            && !self.by.chars().any(char::is_control)
            && chrono::DateTime::parse_from_rfc3339(&self.at).is_ok()
    }
}

/// Invalid acknowledgments are deliberately treated as absent, not consent.
fn deserialize_ack<'de, D: serde::Deserializer<'de>>(d: D)
    -> std::result::Result<Option<OrganizationAck>, D::Error>
{
    let value = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value::<OrganizationAck>(value).ok().filter(OrganizationAck::is_valid))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ConsistencyConfig {
    #[serde(deserialize_with = "deserialize_consistency_categories")]
    pub categories: Vec<String>,
    pub scope: ConsistencyScope,
    #[serde(deserialize_with = "deserialize_ack", skip_serializing_if = "Option::is_none")]
    pub organization_ack: Option<OrganizationAck>,
}

fn deserialize_consistency_categories<'de, D: serde::Deserializer<'de>>(d: D)
    -> std::result::Result<Vec<String>, D::Error>
{
    let categories = Vec::<String>::deserialize(d)?;
    if categories.len() > 32 || categories.iter().any(|c| !crate::custom_rules::is_valid_category(c)) {
        return Err(serde::de::Error::custom("invalid consistency categories"));
    }
    Ok(categories)
}

impl ConsistencyConfig {
    pub fn validate(&self) -> Result<()> {
        if self.categories.len() > 32
            || self.categories.iter().any(|c| !crate::custom_rules::is_valid_category(c))
        {
            return Err(RedactionError::config("consistency.categories requires at most 32 category IDs (A-Z0-9_, 1-32 characters)"));
        }
        Ok(())
    }

    pub fn effective_scope(&self) -> ConsistencyScope {
        if self.scope == ConsistencyScope::Organization
            && self.organization_ack.as_ref().is_some_and(OrganizationAck::is_valid)
        {
            ConsistencyScope::Organization
        } else {
            ConsistencyScope::Employee
        }
    }

    pub fn stable(&self, category: &str, rule_stable: bool) -> bool {
        rule_stable || self.categories.iter().any(|c| c == category)
    }
}

/// Per-source policy ("on" / "off" / "selective" / "inherit"), optionally
/// narrowed to specific PII categories per source.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SourcePolicy {
    pub user_input: SourceSetting,
    pub tool_results: SourceSetting,
    pub system_prompt: SourceSetting,
    pub sub_agent: SourceSetting,
    pub cron_context: SourceSetting,
    pub outbound_notice: SourceSetting,
}

impl Default for SourcePolicy {
    fn default() -> Self {
        Self {
            user_input: SourceMode::Off.into(),
            tool_results: SourceMode::On.into(),
            system_prompt: SourceMode::Selective.into(),
            sub_agent: SourceMode::Inherit.into(),
            cron_context: SourceMode::On.into(),
            outbound_notice: SourceMode::On.into(),
        }
    }
}

/// One source's redaction setting: a mode plus an optional category filter
/// so operators can pick WHICH fields get de-identified per source.
///
/// TOML accepts both the legacy bare-string form and the detailed table form:
///
/// ```toml
/// [redaction.sources]
/// user_input = "off"                        # legacy — mode only
///
/// [redaction.sources.tool_results]          # detailed — mode + field filter
/// mode = "on"
/// only_categories = ["TW_ID", "CREDIT_CARD"]
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceSetting {
    pub mode: SourceMode,
    /// When non-empty, ONLY these categories are redacted for this source.
    pub only_categories: Vec<String>,
    /// Categories never redacted for this source. Applied after
    /// `only_categories` — exclusion always wins on overlap.
    pub exclude_categories: Vec<String>,
}

impl SourceSetting {
    /// Whether a rule with `category` may fire for this source. The mode
    /// gate (on/off/selective/inherit) is evaluated separately by the
    /// pipeline; this only answers the category-filter question.
    pub fn allows_category(&self, category: &str) -> bool {
        if self.exclude_categories.iter().any(|c| c == category) {
            return false;
        }
        if !self.only_categories.is_empty() {
            return self.only_categories.iter().any(|c| c == category);
        }
        true
    }

    /// True when no category filter is set (pure legacy mode semantics).
    pub fn is_mode_only(&self) -> bool {
        self.only_categories.is_empty() && self.exclude_categories.is_empty()
    }
}

impl From<SourceMode> for SourceSetting {
    fn from(mode: SourceMode) -> Self {
        Self {
            mode,
            only_categories: Vec::new(),
            exclude_categories: Vec::new(),
        }
    }
}

// Legacy configs say `user_input = "off"`; detailed configs use a table.
impl<'de> serde::Deserialize<'de> for SourceSetting {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Mode(SourceMode),
            Detail {
                mode: SourceMode,
                #[serde(default)]
                only_categories: Vec<String>,
                #[serde(default)]
                exclude_categories: Vec<String>,
            },
        }
        Ok(match Raw::deserialize(deserializer)? {
            Raw::Mode(mode) => mode.into(),
            Raw::Detail { mode, only_categories, exclude_categories } => Self {
                mode,
                only_categories,
                exclude_categories,
            },
        })
    }
}

// Serialize back to the shortest form that round-trips: a bare mode string
// when no filter is set, the detail table otherwise.
impl Serialize for SourceSetting {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        if self.is_mode_only() {
            return self.mode.serialize(serializer);
        }
        use serde::ser::SerializeStruct;
        let mut s = serializer.serialize_struct("SourceSetting", 3)?;
        s.serialize_field("mode", &self.mode)?;
        s.serialize_field("only_categories", &self.only_categories)?;
        s.serialize_field("exclude_categories", &self.exclude_categories)?;
        s.end()
    }
}

/// How a given source class is handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceMode {
    /// Always redact.
    On,
    /// Never redact (pass through).
    Off,
    /// Only rules with `apply_to_system_prompt = true` fire.
    Selective,
    /// Defer to caller (sub-agent: inherit means trust upstream).
    Inherit,
}

/// Per-tool egress rule.
#[derive(Debug, Clone, Serialize)]
pub struct ToolEgressRule {
    /// `true` = restore token args before executing the tool.
    /// `false` = pass tokens through verbatim (the tool doesn't need real
    ///   values — e.g. an internal log_event tool).
    /// `"deny"` = refuse to execute when args contain tokens.
    #[serde(default)]
    pub restore_args: RestoreArgsMode,

    /// Representation used by user-supplied query restoration.
    #[serde(default)]
    pub restore_form: RestoreForm,

    /// If true, log a separate `egress_allow` audit each time real
    /// values are revealed to this tool.
    #[serde(default)]
    pub audit_reveal: bool,
}

/// How tool args containing tokens are treated.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestoreArgsMode {
    /// Restore tokens to real values before executing the tool.
    Restore,
    /// Restore only values supplied by this conversation's user to fixed read tools.
    UserSupplied,
    /// Pass tokens through unchanged (tool doesn't need the real value).
    Passthrough,
    /// Refuse to execute the tool when any token-shaped arg is present.
    #[default]
    Deny,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestoreForm {
    #[default]
    Original,
    Normalized,
}

// Allow operators to write `restore_args = true` / `false` / `"deny"`
// in toml — accept all three forms.
impl<'de> serde::Deserialize<'de> for ToolEgressRule {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            #[serde(default)]
            restore_args: Option<RawRestoreArgs>,
            #[serde(default)]
            restore_form: RestoreForm,
            #[serde(default)]
            audit_reveal: bool,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum RawRestoreArgs {
            Bool(bool),
            Str(String),
        }
        let raw = Raw::deserialize(deserializer)?;
        let mode = match raw.restore_args {
            None => RestoreArgsMode::default(),
            Some(RawRestoreArgs::Bool(true)) => RestoreArgsMode::Restore,
            Some(RawRestoreArgs::Bool(false)) => RestoreArgsMode::Passthrough,
            Some(RawRestoreArgs::Str(s)) => match s.as_str() {
                "restore" | "true" => RestoreArgsMode::Restore,
                "passthrough" | "false" => RestoreArgsMode::Passthrough,
                "deny" => RestoreArgsMode::Deny,
                "user_supplied" => RestoreArgsMode::UserSupplied,
                other => {
                    return Err(serde::de::Error::custom(format!(
                        "unknown restore_args value: {other}"
                    )));
                }
            },
        };
        Ok(ToolEgressRule {
            restore_args: mode,
            restore_form: raw.restore_form,
            audit_reveal: raw.audit_reveal,
        })
    }
}

/// Reusable rule bundle loaded from a profile file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    pub meta: ProfileMeta,
    #[serde(default)]
    pub rules: HashMap<String, RuleSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileMeta {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub version: String,

    /// `[meta.labels]` — category id → the name a human sees for it
    /// (`CUSTOM_EMPLOYEE_ID = "員工編號"`). Category ids are machine-shaped by
    /// construction (`[A-Z0-9_]{1,32}`, see [`crate::token`]), so a profile
    /// that invents its own categories needs somewhere to say what they mean;
    /// the dashboard merges this map across every loaded profile.
    ///
    /// Empty by default — every pre-2026-09 profile parses unchanged.
    #[serde(default)]
    pub labels: HashMap<String, String>,
}

impl Profile {
    /// Parse a profile from a toml string.
    pub fn from_toml_str(s: &str) -> Result<Self> {
        Ok(toml::from_str(s)?)
    }

    /// Read and parse a profile from disk.
    pub fn from_path<P: AsRef<Path>>(p: P) -> Result<Self> {
        let body = std::fs::read_to_string(p)?;
        Self::from_toml_str(&body)
    }

    /// Merge `other` into self — `other` wins on rule-id collision.
    pub fn merge_in(&mut self, other: Profile) {
        for (id, mut spec) in other.rules {
            spec.id = id.clone();
            self.rules.insert(id, spec);
        }
    }

    /// Every PII category this profile can actually produce, sorted and
    /// deduplicated.
    ///
    /// Not simply `rules.values().map(|r| r.category)`: a `type = "ner"` rule
    /// declares one placeholder category but emits one category **per label**
    /// it was asked for. Reading the declared field would tell the dashboard
    /// that `ai_pii` redacts a category called `PII`, which does not exist.
    pub fn categories(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for spec in self.rules.values() {
            match &spec.kind {
                crate::rules::RuleKind::Ner { labels, .. } => {
                    match crate::ner::labels::resolve_labels(labels) {
                        Ok(resolved) => {
                            out.extend(resolved.iter().map(|l| l.category.to_string()))
                        }
                        // A bad label list will fail the load anyway; showing
                        // the declared category is better than showing nothing.
                        Err(_) => out.push(spec.category.clone()),
                    }
                }
                _ => out.push(spec.category.clone()),
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// Does this profile need the NER model downloaded before it can be
    /// used?
    ///
    /// True when any rule is `type = "ner"`. The dashboard uses this to show
    /// the download button on exactly the profiles that need one, instead of
    /// hard-coding the name `ai_pii` in the UI — an imported rule pack with a
    /// `ner` rule gets the same treatment.
    pub fn requires_model(&self) -> bool {
        self.rules
            .values()
            .any(|r| matches!(r.kind, crate::rules::RuleKind::Ner { .. }))
    }

    /// Flatten the profile's rules into a Vec, ensuring each spec's `id`
    /// matches its map key.
    pub fn into_specs(self) -> Vec<RuleSpec> {
        self.rules
            .into_iter()
            .map(|(id, mut spec)| {
                spec.id = id;
                spec
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consistency_config_defaults_and_strict_values() {
        let c: RedactionConfig = toml::from_str("").unwrap();
        assert_eq!(c.consistency.effective_scope(), ConsistencyScope::Employee);
        assert!(c.consistency.categories.is_empty());
        for body in ["scope='tenant'", "scope=true", "categories='EMAIL'",
            "categories=['email']", "categories=['']", "categories=['身分證']",
            "categories=['EMAIL-X']", "extra=true"] {
            assert!(toml::from_str::<RedactionConfig>(&format!("[consistency]\n{body}")).is_err(), "{body}");
        }
        let categories = vec!["EMAIL"; 33];
        assert!(serde_json::from_value::<ConsistencyConfig>(serde_json::json!({"categories":categories})).is_err());
        assert!(serde_json::from_value::<ConsistencyConfig>(serde_json::json!({"categories":["A".repeat(33)]})).is_err());
        let cfg: RedactionConfig = toml::from_str("[consistency]\ncategories=['EMAIL','TW_MOBILE']").unwrap();
        assert!(cfg.consistency.stable("EMAIL", false));
        assert!(!cfg.consistency.stable("TW_ID", false));
        assert!(cfg.consistency.stable("CUSTOM", true));
    }

    #[test]
    fn consistency_config_ack_malformed_narrows_and_round_trips() {
        for ack in ["", "organization_ack='yes'", "organization_ack=true",
            "organization_ack={by='admin'}", "organization_ack={by='',at='2026-12-02T00:00:00Z'}",
            "organization_ack={by='admin',at='yesterday'}",
            "organization_ack={by='admin',at='2026-12-02T00:00:00Z',extra=true}"] {
            let c: RedactionConfig = toml::from_str(&format!("[consistency]\nscope='organization'\n{ack}")).unwrap();
            assert_eq!(c.consistency.effective_scope(), ConsistencyScope::Employee, "{ack}");
        }
        let c: RedactionConfig = toml::from_str("[consistency]\nscope='organization'\ncategories=['EMAIL']\norganization_ack={by='admin',at='2026-12-02T00:00:00+08:00'}").unwrap();
        let round: RedactionConfig = toml::from_str(&toml::to_string(&c).unwrap()).unwrap();
        assert_eq!(round.consistency.effective_scope(), ConsistencyScope::Organization);
        assert_eq!(round.consistency.organization_ack, c.consistency.organization_ack);
    }

    #[test]
    fn default_config_is_disabled_with_safe_defaults() {
        let c = RedactionConfig::default();
        assert!(!c.enabled);
        assert_eq!(c.vault_ttl_hours, DEFAULT_VAULT_TTL_HOURS);
        assert_eq!(c.fail_mode, "closed");
        assert!(c.validate().is_ok());
    }

    #[test]
    fn fail_mode_open_rejected() {
        let mut c = RedactionConfig::default();
        c.fail_mode = "open".into();
        assert!(c.validate().is_err());
    }

    #[test]
    fn source_policy_defaults_make_sense() {
        let p = SourcePolicy::default();
        assert_eq!(p.user_input.mode, SourceMode::Off);
        assert_eq!(p.tool_results.mode, SourceMode::On);
        assert_eq!(p.system_prompt.mode, SourceMode::Selective);
        assert_eq!(p.outbound_notice.mode, SourceMode::On);
        assert!(p.tool_results.is_mode_only());
    }

    #[test]
    fn outbound_notice_config_defaults_and_modes() {
        let cfg: RedactionConfig = toml::from_str("").unwrap();
        assert_eq!(cfg.sources.outbound_notice.mode, SourceMode::On);
        for (name, mode) in [
            ("on", SourceMode::On), ("off", SourceMode::Off),
            ("selective", SourceMode::Selective), ("inherit", SourceMode::Inherit),
        ] {
            let cfg: RedactionConfig = toml::from_str(&format!(
                "[sources]\noutbound_notice = \"{name}\""
            )).unwrap();
            assert_eq!(cfg.sources.outbound_notice.mode, mode);
            let encoded = toml::to_string(&cfg).unwrap();
            let decoded: RedactionConfig = toml::from_str(&encoded).unwrap();
            assert_eq!(decoded.sources.outbound_notice.mode, mode);
        }
        for value in ["\"unknown\"", "true", "{ mode = \"unknown\" }"] {
            assert!(toml::from_str::<RedactionConfig>(&format!(
                "[sources]\noutbound_notice = {value}"
            )).is_err());
        }
        let cfg: RedactionConfig = toml::from_str(
            "[sources.outbound_notice]\nmode = \"on\"\nonly_categories = [\"EMAIL\"]"
        ).unwrap();
        assert!(cfg.sources.outbound_notice.allows_category("EMAIL"));
        assert!(!cfg.sources.outbound_notice.allows_category("TW_ID"));
    }

    #[test]
    fn source_setting_accepts_both_toml_forms() {
        let toml_str = r#"
[redaction.sources]
user_input = "off"

[redaction.sources.tool_results]
mode = "on"
only_categories = ["TW_ID", "CREDIT_CARD"]

[redaction.sources.cron_context]
mode = "on"
exclude_categories = ["EMAIL"]
"#;
        #[derive(Deserialize)]
        struct W {
            redaction: RedactionConfig,
        }
        let w: W = toml::from_str(toml_str).unwrap();
        let s = &w.redaction.sources;
        assert_eq!(s.user_input.mode, SourceMode::Off);
        assert!(s.user_input.is_mode_only());
        assert_eq!(s.tool_results.mode, SourceMode::On);
        assert_eq!(s.tool_results.only_categories, ["TW_ID", "CREDIT_CARD"]);
        assert_eq!(s.cron_context.exclude_categories, ["EMAIL"]);
        // Unspecified sources keep their defaults.
        assert_eq!(s.system_prompt.mode, SourceMode::Selective);
    }

    #[test]
    fn source_setting_category_filter_semantics() {
        let only = SourceSetting {
            mode: SourceMode::On,
            only_categories: vec!["TW_ID".into()],
            exclude_categories: vec![],
        };
        assert!(only.allows_category("TW_ID"));
        assert!(!only.allows_category("EMAIL"));

        let exclude = SourceSetting {
            mode: SourceMode::On,
            only_categories: vec![],
            exclude_categories: vec!["EMAIL".into()],
        };
        assert!(!exclude.allows_category("EMAIL"));
        assert!(exclude.allows_category("TW_ID"));

        // Exclusion wins on overlap.
        let both = SourceSetting {
            mode: SourceMode::On,
            only_categories: vec!["EMAIL".into()],
            exclude_categories: vec!["EMAIL".into()],
        };
        assert!(!both.allows_category("EMAIL"));
    }

    #[test]
    fn source_setting_serializes_shortest_form() {
        let plain: SourceSetting = SourceMode::On.into();
        assert_eq!(toml::Value::try_from(&plain).unwrap(), toml::Value::String("on".into()));

        let detailed = SourceSetting {
            mode: SourceMode::On,
            only_categories: vec!["TW_ID".into()],
            exclude_categories: vec![],
        };
        let v = toml::Value::try_from(&detailed).unwrap();
        assert_eq!(v.get("mode").and_then(|m| m.as_str()), Some("on"));
    }

    #[test]
    fn tool_egress_default_is_deny() {
        let toml_str = r#"
[redaction.tool_egress.web_fetch]
audit_reveal = false
"#;
        #[derive(Deserialize)]
        struct W {
            redaction: RedactionConfig,
        }
        let w: W = toml::from_str(toml_str).unwrap();
        let r = w.redaction.tool_egress.get("web_fetch").unwrap();
        assert_eq!(r.restore_args, RestoreArgsMode::Deny);
    }

    #[test]
    fn tool_egress_accepts_bool_form() {
        let toml_str = r#"
[redaction.tool_egress.send_email]
restore_args = true
audit_reveal = true
"#;
        #[derive(Deserialize)]
        struct W {
            redaction: RedactionConfig,
        }
        let w: W = toml::from_str(toml_str).unwrap();
        let r = w.redaction.tool_egress.get("send_email").unwrap();
        assert_eq!(r.restore_args, RestoreArgsMode::Restore);
        assert!(r.audit_reveal);
    }

    #[test]
    fn tool_egress_accepts_deny_string() {
        let toml_str = r#"
[redaction.tool_egress.web_fetch]
restore_args = "deny"
"#;
        #[derive(Deserialize)]
        struct W {
            redaction: RedactionConfig,
        }
        let w: W = toml::from_str(toml_str).unwrap();
        assert_eq!(
            w.redaction.tool_egress.get("web_fetch").unwrap().restore_args,
            RestoreArgsMode::Deny
        );
    }

    #[test]
    fn profile_meta_labels_round_trip() {
        let src = r#"
[meta]
name = "我的規則"
description = "在儀表板建立的自訂規則"
version = "1"

[meta.labels]
CUSTOM_EMPLOYEE_ID = "員工編號"
CUSTOM_01 = "內部專案代號"

[rules.employee_id]
type = "regex"
pattern = 'EMP-\d{4}-\d{4}'
category = "CUSTOM_EMPLOYEE_ID"
priority = 60
enabled = true
"#;
        let p = Profile::from_toml_str(src).expect("profile with [meta.labels] parses");
        assert_eq!(p.meta.labels.len(), 2);
        assert_eq!(p.meta.labels["CUSTOM_EMPLOYEE_ID"], "員工編號");
        assert_eq!(p.meta.labels["CUSTOM_01"], "內部專案代號");

        // Round-trips through serialization without losing the map.
        let out = toml::to_string(&p).expect("profile serialises");
        let again = Profile::from_toml_str(&out).expect("re-parses");
        assert_eq!(again.meta.labels, p.meta.labels);
        assert_eq!(
            again.rules["employee_id"].category,
            "CUSTOM_EMPLOYEE_ID"
        );
        assert!(again.rules["employee_id"].enabled);
    }

    #[test]
    fn profile_meta_labels_default_to_empty() {
        // Every pre-2026-09 profile has no `[meta.labels]` and must still parse.
        let p = Profile::from_toml_str(
            "[meta]\nname = \"A\"\n\n[rules.x]\ntype = \"regex\"\npattern = 'a'\ncategory = \"X\"\n",
        )
        .unwrap();
        assert!(p.meta.labels.is_empty());
    }

    #[test]
    fn profile_parse_and_merge() {
        let a = r#"
[meta]
name = "A"

[rules.email]
type = "regex"
pattern = '''[\w.+-]+@[\w-]+\.[\w.-]+'''
category = "EMAIL"
"#;
        let b = r#"
[meta]
name = "B"

[rules.email]
type = "regex"
pattern = '''[\w]+@[\w]+\.[\w]+'''
category = "EMAIL_STRICT"
priority = 100
"#;
        let mut pa = Profile::from_toml_str(a).unwrap();
        let pb = Profile::from_toml_str(b).unwrap();
        pa.merge_in(pb);
        let spec = pa.rules.get("email").unwrap();
        assert_eq!(spec.category, "EMAIL_STRICT");
        assert_eq!(spec.priority, 100);
    }
}
