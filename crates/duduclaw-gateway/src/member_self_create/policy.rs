//! Pure policy for a projected company template and the exact staged TOML.
//!
//! Callers must pin the template revision and resolve the current personal
//! avatar inside the creation transaction. The policy functions do no I/O and
//! grant no authority; the private `staging` child owns verified writes. In particular,
//! `verify_final` must receive the serialized bytes about to be written, after
//! all assembly/overlays; do not verify a proposal and then write another value.

use std::collections::BTreeSet;

use duduclaw_core::mcp_tool_scope::{tool_requires_scope, Scope, PERMISSION_GATED_TOOLS};
use duduclaw_core::org_field_guard::{AGENT_ORG_FIELDS, AGENT_SECURITY_KEYS};
use sha2::{Digest, Sha256};
use toml::{Table, Value};

use crate::company_templates::{CompanyTemplate, MAX_TEXT};

pub(crate) mod staging;
pub(crate) mod update;

/// G2/G4: authority grants forced off in assessment, application and verification.
/// Restrictions such as native_sandbox and scoped_tools must survive unchanged.
const BASELINE_FORCED_OFF: &[(&str, &str)] = &[
    ("permissions", "can_create_agents"),
    ("capabilities", "system_operator"),
    ("capabilities", "os_native"),
    ("capabilities", "codrive"),
    ("capabilities", "recording"),
    ("capabilities", "computer_use"),
    ("capabilities", "browser_via_bash"),
    ("capabilities", "git_credentials"),
];

/// Derive coverage from the guard's authority lists, including future keys in
/// any section. Unknown keys are rejected when present, never copied verbatim.
fn authority_fields() -> impl Iterator<Item = (&'static str, &'static str)> {
    AGENT_SECURITY_KEYS.iter().flat_map(|(section, keys)| {
        keys.iter().map(move |key| (*section, *key))
    }).chain(AGENT_ORG_FIELDS.iter().map(|key| ("agent", *key)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AuthorityPolicy { Off, Name, Role, Status, ReportsTo, Department, AccountPool, Reject }

fn authority_policy(section: &str, key: &str) -> AuthorityPolicy {
    match (section, key) {
        ("prompt", "cli_bare_mode") => AuthorityPolicy::Off,
        ("agent", "name") => AuthorityPolicy::Name,
        ("agent", "role") => AuthorityPolicy::Role,
        ("agent", "status") => AuthorityPolicy::Status,
        ("agent", "reports_to") => AuthorityPolicy::ReportsTo,
        ("agent", "department") => AuthorityPolicy::Department,
        ("model", "account_pool") => AuthorityPolicy::AccountPool,
        _ => AuthorityPolicy::Reject,
    }
}

fn forced_off_fields() -> Vec<(&'static str, &'static str)> {
    BASELINE_FORCED_OFF.iter().copied().chain(authority_fields()
        .filter(|(section, key)| authority_policy(section, key) == AuthorityPolicy::Off))
        .collect()
}

fn reject_unsupported_authority(table: &Table) -> Result<()> {
    for (name, key) in authority_fields() {
        if authority_policy(name, key) == AuthorityPolicy::Reject
            && section(table, name)?.is_some_and(|table| table.contains_key(key))
        { return Err(PolicyViolation::InvalidPolicy); }
    }
    Ok(())
}

fn force_authority_fields(table: &mut Table, ctx: &PolicyContext<'_>) -> Result<()> {
    reject_unsupported_authority(table)?;
    for (section, key) in authority_fields() {
        let value = match authority_policy(section, key) {
            AuthorityPolicy::Off => false.into(),
            AuthorityPolicy::Name => ctx.agent_name.into(),
            AuthorityPolicy::Role => "specialist".into(),
            AuthorityPolicy::Status => "active".into(),
            AuthorityPolicy::ReportsTo => ctx.reports_to.unwrap_or("").into(),
            AuthorityPolicy::Department => "".into(),
            AuthorityPolicy::AccountPool => strings(ctx.account_pool.to_vec()),
            AuthorityPolicy::Reject => continue,
        };
        section_mut(table, section)?.insert(key.into(), value);
    }
    Ok(())
}

pub const KEEPABLE_PERMISSIONS: &[&str] = &[
    "can_send_cross_agent", "can_schedule_tasks",
    "can_modify_own_skills", "can_modify_own_soul",
];

pub const DEFAULT_MONTHLY_LIMIT_CENTS: u64 = 1000;
const FORBIDDEN_SECTIONS: &[&str] = &["channels", "odoo", "google", "isolation"];

/// Stable, non-sensitive errors: never carry template text or parser diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PolicyViolation {
    #[error("self_create_template_unavailable")]
    TemplateUnavailable,
    #[error("self_create_tools_unbounded")]
    ToolsUnbounded,
    #[error("self_create_policy_violation")]
    InvalidPolicy,
}

type Result<T> = std::result::Result<T, PolicyViolation>;

/// Preview/open use the same validation as creation. Metadata is required:
/// premium/team provenance cannot be inferred from projected agent.toml.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assessment {
    pub eligible: bool,
    pub refusals: Vec<PolicyViolation>,
    pub forced_off: Vec<String>,
    pub forced_denied_tools_count: usize,
    pub kept_permissions: Vec<String>,
    pub budget_monthly_limit_cents: Option<u64>,
}

/// Trusted, transaction-resolved inputs. `kept_permissions` comes from the
/// revision-pinned opening, never from member input. The account pool is the
/// administrator's preference, not a hard isolation boundary.
pub struct PolicyContext<'a> {
    pub template: &'a CompanyTemplate,
    /// Positive revision of the transaction-resolved template opening.
    pub opening_revision: i64,
    pub kept_permissions: &'a [String],
    pub agent_name: &'a str,
    pub display_name: &'a str,
    pub reports_to: Option<&'a str>,
    pub account_pool: &'a [String],
    /// Zero adds no cap. Use DEFAULT_MONTHLY_LIMIT_CENTS for an absent setting.
    pub monthly_limit_cents: u64,
}

/// The owned, exact artifact accepted by `verify_final`, with SHA-256 digests
/// of its bytes and trusted context. Only verification can construct this type.
///
/// Staging writers MUST accept only this type, write `content()` verbatim under
/// the same template/opening/context revision lock used for verification, then
/// atomically rename the staged file. No overlay may be applied after verification.
/// A digest is a binding, not authorization or a replacement for that lock.
///
/// A raw serialized proposal cannot satisfy the staging writer's artifact type
/// (the writer's exact function signature is also asserted in publish tests).
/// ```compile_fail
/// use duduclaw_gateway::member_self_create::policy::VerifiedAgentToml;
/// fn consume_for_staging(_: VerifiedAgentToml) {}
/// consume_for_staging(String::from("[agent]\nname='sc-raw'"));
/// ```
#[must_use]
pub struct VerifiedAgentToml {
    content: String,
    digest: String,
    template_id: String,
    template_revision: u64,
    opening_revision: i64,
    context_digest: String,
}

impl VerifiedAgentToml {
    pub fn content(&self) -> &str { &self.content }
    pub fn digest(&self) -> &str { &self.digest }
    pub fn template_id(&self) -> &str { &self.template_id }
    pub fn template_revision(&self) -> u64 { self.template_revision }
    pub fn opening_revision(&self) -> i64 { self.opening_revision }
    pub fn context_digest(&self) -> &str { &self.context_digest }
}

pub fn assess(template: &CompanyTemplate, kept: &[String]) -> Assessment {
    assess_with_monthly_limit(template, kept, DEFAULT_MONTHLY_LIMIT_CENTS)
}

/// Preview the administrator's configured cap with the same rules as apply.
pub fn assess_with_monthly_limit(
    template: &CompanyTemplate, kept: &[String], monthly_limit_cents: u64,
) -> Assessment {
    let result = template_table(template, kept).and_then(|table| {
        let limit = monthly_limit(&table, monthly_limit_cents)?;
        let permissions = narrowed_permissions(&table, kept)?;
        Ok((limit, forced_denied_tools(&permissions)))
    });
    match result {
        Ok((limit, denied)) => Assessment {
            eligible: true,
            refusals: vec![],
            forced_off: forced_off_fields().iter().map(|(s, k)| format!("{s}.{k}"))
                .chain(["capabilities.auto_approve_install".to_owned()])
                .chain(KEEPABLE_PERMISSIONS.iter().filter(|k| !kept.iter().any(|v| v.as_str() == **k))
                    .map(|k| format!("permissions.{k}")))
                .collect(),
            forced_denied_tools_count: denied.len(),
            kept_permissions: kept.iter().cloned().collect::<BTreeSet<_>>().into_iter().collect(),
            budget_monthly_limit_cents: Some(limit),
        },
        Err(error) => Assessment {
            eligible: false, refusals: vec![error], forced_off: vec![],
            forced_denied_tools_count: 0, kept_permissions: vec![],
            budget_monthly_limit_cents: None,
        },
    }
}

/// Narrow a projected template table. Refuse pre-applied edits: otherwise a
/// caller could pass a wider allowlist or remove a template's policy rules.
/// All employee identity fields are supplied through the trusted context.
pub fn apply(table: Table, ctx: &PolicyContext<'_>) -> Result<Table> {
    let baseline = template_table(ctx.template, ctx.kept_permissions)?;
    if table != baseline { return Err(PolicyViolation::InvalidPolicy); }
    narrow(baseline, ctx)
}

/// Reparse and compare the *entire* artifact with the trusted template after
/// narrowing. This also preserves restrictions outside G1-G9 (approval rules,
/// container limits, etc.), and refuses injected sections and future overlays.
/// Exact equality is intentional: callers must not mutate policy after apply.
pub fn verify_final(staged_toml: String, ctx: &PolicyContext<'_>) -> Result<VerifiedAgentToml> {
    if staged_toml.len() > MAX_TEXT { return Err(PolicyViolation::InvalidPolicy); }
    let staged: Table = staged_toml.parse().map_err(|_| PolicyViolation::InvalidPolicy)?;
    let expected = narrow(template_table(ctx.template, ctx.kept_permissions)?, ctx)?;
    if staged != expected { return Err(PolicyViolation::InvalidPolicy); }
    validate_config(&staged)?;
    // Structured encoding binds all context inputs without concatenation ambiguity.
    let context = serde_json::to_vec(&(
        "member-self-create-policy-v1", ctx.template, ctx.opening_revision,
        ctx.kept_permissions, ctx.agent_name, ctx.display_name, ctx.reports_to,
        ctx.account_pool, ctx.monthly_limit_cents,
    )).map_err(|_| PolicyViolation::InvalidPolicy)?;
    Ok(VerifiedAgentToml {
        digest: format!("{:x}", Sha256::digest(staged_toml.as_bytes())),
        content: staged_toml,
        template_id: ctx.template.id.clone(), template_revision: ctx.template.revision,
        opening_revision: ctx.opening_revision,
        context_digest: format!("{:x}", Sha256::digest(&context)),
    })
}

fn template_table(template: &CompanyTemplate, kept: &[String]) -> Result<Table> {
    if template.premium || !template.members.is_empty() || template.parent_index.is_some()
        || template.schema_version != 1 || template.revision == 0
    {
        return Err(PolicyViolation::TemplateUnavailable);
    }
    if template.agent_toml.len() > MAX_TEXT { return Err(PolicyViolation::InvalidPolicy); }
    if kept.iter().any(|key| !KEEPABLE_PERMISSIONS.iter().any(|allowed| key.as_str() == *allowed)) {
        return Err(PolicyViolation::InvalidPolicy);
    }
    let table: Table = template.agent_toml.parse().map_err(|_| PolicyViolation::InvalidPolicy)?;
    reject_unsupported_authority(&table)?;
    if FORBIDDEN_SECTIONS.iter().any(|key| table.contains_key(*key)) {
        return Err(PolicyViolation::InvalidPolicy);
    }
    // Missing is as unbounded as []; mixed arrays must not be leniently parsed.
    if string_list(section(&table, "capabilities")?, "allowed_tools")?.is_empty() {
        return Err(PolicyViolation::ToolsUnbounded);
    }
    validate_config(&table)?;
    Ok(table)
}

fn narrow(mut table: Table, ctx: &PolicyContext<'_>) -> Result<Table> {
    let display_name = ctx.display_name.trim();
    if ctx.opening_revision <= 0 || !crate::company_templates::identifier(ctx.agent_name)
        || display_name.is_empty() || display_name.chars().count() > 64
        || display_name.chars().any(char::is_control)
        || ctx.reports_to.is_some_and(|name| !crate::company_templates::identifier(name)
            || name == ctx.agent_name)
        || ctx.account_pool.iter().any(|id| id.trim().is_empty() || id.chars().any(char::is_control))
    {
        return Err(PolicyViolation::InvalidPolicy);
    }
    let limit = monthly_limit(&table, ctx.monthly_limit_cents)?;
    let permissions = narrowed_permissions(&table, ctx.kept_permissions)?;
    let denied = denied_tools(&table, &permissions)?;
    table.insert("permissions".into(), Value::Table(permissions));
    for (section, key) in &forced_off_fields() {
        section_mut(&mut table, section)?.insert((*key).into(), false.into());
    }
    force_authority_fields(&mut table, ctx)?;
    let agent = section_mut(&mut table, "agent")?;
    agent.insert("display_name".into(), display_name.into());
    agent.insert("trigger".into(), format!("@{display_name}").into());
    let caps = section_mut(&mut table, "capabilities")?;
    caps.remove("auto_approve_install");
    // native_sandbox and scoped_tools restrict execution; clearing either widens it.
    // Preserve them for the exact-artifact comparison in verify_final.
    for key in ["db_sources", "recipients"] {
        caps.insert(key.into(), Value::Array(vec![]));
    }
    caps.insert("recipient_guard".into(), "ask".into());
    caps.insert("denied_tools".into(), strings(denied));
    section_mut(&mut table, "budget")?.insert("monthly_limit_cents".into(),
        Value::Integer(i64::try_from(limit).map_err(|_| PolicyViolation::InvalidPolicy)?));
    // Fill only absent fields. Existing warning/hard-stop/daily settings survive.
    fill_defaults(&mut table)?;
    validate_config(&table)?;
    Ok(table)
}

fn narrowed_permissions(table: &Table, kept: &[String]) -> Result<Table> {
    let original = section(table, "permissions")?;
    let mut result = Table::new();
    result.insert("can_create_agents".into(), false.into());
    result.insert("allowed_channels".into(), Value::Array(vec![]));
    for key in KEEPABLE_PERMISSIONS {
        // An absent flag never becomes enabled through the legacy allow default.
        let value = match original.and_then(|t| t.get(*key)) {
            Some(value) => value.as_bool().ok_or(PolicyViolation::InvalidPolicy)?,
            None => false,
        };
        result.insert((*key).into(), (value && kept.iter().any(|v| v.as_str() == *key)).into());
    }
    Ok(result)
}

fn denied_tools(table: &Table, permissions: &Table) -> Result<Vec<String>> {
    let mut denied: BTreeSet<String> = string_list(section(table, "capabilities")?, "denied_tools")?
        .into_iter().collect();
    denied.extend(forced_denied_tools(permissions));
    Ok(denied.into_iter().collect())
}

fn forced_denied_tools(permissions: &Table) -> BTreeSet<String> {
    let mut denied = BTreeSet::new();
    for tool in duduclaw_core::mcp_tool_defs::tools() {
        // Unknown scope classifications are refused too; no permissive fallback.
        if matches!(tool_requires_scope(tool.name), Some(Scope::Admin) | None) {
            denied.insert(format!("mcp__duduclaw__{}", tool.name));
        }
    }
    for (tool, flag) in PERMISSION_GATED_TOOLS {
        if permissions.get(*flag).and_then(Value::as_bool) != Some(true) {
            denied.insert(format!("mcp__duduclaw__{tool}"));
        }
    }
    denied
}

fn monthly_limit(table: &Table, configured: u64) -> Result<u64> {
    if configured > i64::MAX as u64 { return Err(PolicyViolation::InvalidPolicy); }
    let template = match section(table, "budget")?.and_then(|t| t.get("monthly_limit_cents")) {
        None => 0,
        Some(value) => value.as_integer().filter(|v| *v >= 0)
            .ok_or(PolicyViolation::InvalidPolicy)? as u64,
    };
    Ok(match (template, configured) {
        (0, limit) | (limit, 0) => limit,
        (a, b) => a.min(b),
    })
}

fn strings(values: Vec<String>) -> Value {
    Value::Array(values.into_iter().map(Value::String).collect())
}

fn section<'a>(table: &'a Table, key: &str) -> Result<Option<&'a Table>> {
    table.get(key).map(|v| v.as_table().ok_or(PolicyViolation::InvalidPolicy)).transpose()
}

fn section_mut<'a>(table: &'a mut Table, key: &str) -> Result<&'a mut Table> {
    table.entry(key.to_owned()).or_insert_with(|| Value::Table(Table::new()))
        .as_table_mut().ok_or(PolicyViolation::InvalidPolicy)
}

fn string_list(table: Option<&Table>, key: &str) -> Result<Vec<String>> {
    match table.and_then(|t| t.get(key)) {
        None => Ok(vec![]),
        Some(value) => value.as_array().ok_or(PolicyViolation::InvalidPolicy)?.iter()
            .map(|item| item.as_str().map(str::to_owned).ok_or(PolicyViolation::InvalidPolicy))
            .collect(),
    }
}

fn fill_defaults(table: &mut Table) -> Result<()> {
    let permissions = section_mut(table, "permissions")?;
    for key in KEEPABLE_PERMISSIONS.iter().copied().chain(["can_create_agents"]) {
        permissions.entry(key.to_owned()).or_insert(false.into());
    }
    permissions.entry("allowed_channels".to_owned()).or_insert(Value::Array(vec![]));
    let budget = section_mut(table, "budget")?;
    for (key, value) in [
        ("monthly_limit_cents", Value::Integer(0)),
        ("warn_threshold_percent", Value::Integer(80)), ("hard_stop", Value::Boolean(true)),
    ] {
        budget.entry(key.to_owned()).or_insert(value);
    }
    Ok(())
}

/// AgentConfig has deliberately lenient legacy readers. Require every supplied
/// value to survive its typed round trip, rather than accepting discarded input.
/// Only empty collections omitted by serde's skip rules are exempted.
fn preserves_input(input: &Value, typed: &Value) -> bool {
    match (input, typed) {
        (Value::Table(a), Value::Table(b)) => a.iter().all(|(key, value)| match b.get(key) {
            Some(other) => preserves_input(value, other),
            None => matches!(key.as_str(), "db_sources" | "scoped_tools"
                | "approval_required_tools" | "irreversible_tools" | "maybe_irreversible_tools"
                | "trusted_read_hint_servers") && matches!(value, Value::Array(v) if v.is_empty()),
        }),
        (Value::Array(a), Value::Array(b)) => a.len() == b.len()
            && a.iter().zip(b).all(|(a, b)| preserves_input(a, b)),
        _ => input == typed,
    }
}

fn validate_config(table: &Table) -> Result<()> {
    // Only portable projected sections belong in a member-created employee.
    if table.keys().any(|key| !matches!(key.as_str(),
        "agent" | "model" | "runtime" | "permissions" | "capabilities" | "container"
        | "budget" | "guardrails" | "knowledge" | "prompt" | "team" | "heartbeat" | "evolution"))
    { return Err(PolicyViolation::InvalidPolicy); }
    // Reject unknown authority flags even when their values are empty.
    if let Some(perms) = section(table, "permissions")? {
        if perms.keys().any(|k| k != "can_create_agents" && k != "allowed_channels"
            && !KEEPABLE_PERMISSIONS.iter().any(|known| k.as_str() == *known))
        { return Err(PolicyViolation::InvalidPolicy); }
    }
    if let Some(caps) = section(table, "capabilities")? {
        const KNOWN: &[&str] = &[
            "tool_pruning", "computer_use", "computer_use_mode", "computer_use_config",
            "browser_via_bash", "allowed_tools", "denied_tools", "wiki_visible_to", "policy",
            "native_sandbox", "os_native", "recording", "git_credentials", "system_operator",
            "codrive", "db_sources", "scoped_tools", "grant_ttl_secs", "approval_required_tools",
            "irreversible_tools", "maybe_irreversible_tools", "autonomy_level",
            "auto_approve_install", "action_rules", "egress_guard", "recipient_guard",
            "recipients", "trusted_read_hint_servers",
        ];
        if caps.keys().any(|k| !KNOWN.iter().any(|known| k.as_str() == *known)) {
            return Err(PolicyViolation::InvalidPolicy);
        }
        for key in ["recipient_guard", "egress_guard"] {
            if let Some(value) = caps.get(key) {
                let valid = match (key, value.as_str()) {
                    ("recipient_guard", Some("off" | "shadow" | "ask")) => true,
                    ("egress_guard", Some(v)) => duduclaw_core::egress_guard::Mode::parse(v).is_some(),
                    _ => false,
                };
                if !valid { return Err(PolicyViolation::InvalidPolicy); }
            }
        }
        string_list(Some(caps), "recipients")?;
    }
    let mut filled = table.clone();
    fill_defaults(&mut filled)?;
    let input = Value::Table(filled);
    let config: duduclaw_core::AgentConfig = input.clone().try_into()
        .map_err(|_| PolicyViolation::InvalidPolicy)?;
    if config.capabilities.action_rules.malformed { return Err(PolicyViolation::InvalidPolicy); }
    let mut typed = Value::try_from(&config).map_err(|_| PolicyViolation::InvalidPolicy)?;
    // Serialize these sections directly so valid explicit defaults are not
    // mistaken for values discarded by a lenient reader.
    for (key, value) in [
        ("runtime", Value::try_from(&config.runtime)),
        ("guardrails", Value::try_from(&config.guardrails)),
        ("team", Value::try_from(&config.team)),
    ] {
        typed.as_table_mut().ok_or(PolicyViolation::InvalidPolicy)?
            .insert(key.into(), value.map_err(|_| PolicyViolation::InvalidPolicy)?);
    }
    if !preserves_input(&input, &typed) { return Err(PolicyViolation::InvalidPolicy); }
    Ok(())
}

#[cfg(test)]
mod tests;
