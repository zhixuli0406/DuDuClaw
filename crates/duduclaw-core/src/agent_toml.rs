//! The single typed parse point for `agent.toml` sections that used to be read
//! with hand-rolled `toml::Value` accessors.
//!
//! # Why
//!
//! `agent.toml` carried two mutually invisible schemas: the typed
//! [`crate::types::AgentConfig`] (loaded once by `AgentRegistry`) and a
//! scattered set of raw-TOML "shadow readers" that re-read the file on every
//! call. The shadow readers were the problem: they read the **file**, so any
//! future assembly layer that resolves configuration before handing it
//! downstream (preset / kit overlays) would be silently bypassed by every one
//! of them — a config where half the gates see the resolved values and half
//! see the raw file is the hardest class of bug to diagnose.
//!
//! This module collapses those readers onto one typed projection,
//! [`AgentTomlSections`], which shares its section structs with `AgentConfig`.
//! One schema, two entry points:
//!
//! | | [`AgentConfig`] | [`AgentTomlSections`] |
//! |---|---|---|
//! | used by | `AgentRegistry::load_agent`, dashboard round-trip | the migrated per-call readers |
//! | strictness | strict (a missing `[agent]` is a hard error) | total (always parses) |
//! | shares section types | ✔ | ✔ |
//!
//! # Two invariants this migration must not break
//!
//! **No cache.** The shadow readers re-read the file on every call, so a live
//! `agent.toml` edit took effect immediately without a registry rescan. This
//! module deliberately keeps that: it reads on every call. The registry's own
//! `AgentConfig` cache has no mtime invalidation (there is no file watcher and
//! no periodic rescan — only an explicit `update_agent_toml_with` triggers
//! one), so routing these readers through it would have converted an immediate
//! read into a stale one. Preserving read-per-call keeps the change purely
//! structural, and costs exactly what it cost before.
//!
//! **No default-direction drift.** Every accessor reproduces its predecessor's
//! missing-key behavior exactly, including the directions that contradict each
//! other. See the `default_direction_*` tests here and in the migrated modules.

use std::path::Path;

use serde::Deserialize;

use crate::lenient::{TomlFlag, TomlNumber, Tri};
use crate::types::{
    CapabilitiesConfig, ForkSection, GuardrailsSection, MemoryConfig, NoiseBandSection,
    OsWatchSection, RuntimeSection, TeamConfig,
};
#[cfg(test)]
use crate::types::PolicyEffect;

/// Tolerate a malformed timeout without discarding the rest of the agent.
/// Repeated typed/lightweight reads share one wrong-type warning per process.
pub(crate) fn deserialize_timeout_secs<'de, D>(d: D) -> Result<Option<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value: Tri<i64> = crate::lenient::tri(d)?;
    if value.is_wrong_type() {
        static WRONG_TYPE_WARNING: std::sync::Once = std::sync::Once::new();
        WRONG_TYPE_WARNING.call_once(|| {
            tracing::warn!("[runtime] timeout_secs must be integer seconds; using the runtime default for wrong-typed settings");
        });
    }
    Ok(value.value())
}

pub(crate) fn deserialize_max_turns<'de, D>(d: D) -> Result<Option<i64>, D::Error>
where D: serde::Deserializer<'de> {
    let value: Tri<i64> = crate::lenient::tri(d)?;
    // The runtime resolver reports the effective fallback with employee context.
    Ok(value.value())
}

/// The `[model]` keys the former shadow readers consumed.
///
/// A deliberately narrow projection rather than [`crate::types::ModelConfig`]:
/// `ModelConfig` has three required fields (`preferred` / `fallback` /
/// `account_pool`), so it cannot participate in a total ("always parses")
/// deserialization. Giving those fields serde defaults would instead loosen
/// `AgentConfig` itself — a `[model]` table missing `preferred` would start
/// loading with an empty model string rather than being rejected — which is a
/// behavior change well outside this refactor's remit.
///
/// The keys below are the same ones typed on `ModelConfig`;
/// `model_view_matches_typed_model_config` locks the two against drift.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct ModelSectionView {
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub preferred: Option<String>,
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub fallback: Option<String>,
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub utility: Option<String>,
    #[serde(deserialize_with = "crate::lenient::string_vec")]
    pub fallbacks: Vec<String>,
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub standard: Option<String>,
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub delegation_routing: Option<bool>,
}

/// The `[container]` key the team gate reads: whether this employee's tasks
/// must run inside the task sandbox.
///
/// A narrow projection of [`crate::types::ContainerConfig`] (whose
/// `timeout_ms` / `max_concurrent` / `readonly_project` are required). Read
/// through [`load`] so a preset-resolved `agent.resolved.toml` is honored the
/// same way the registry honors it. Absent or wrong-typed ⇒ `None` ⇒ off,
/// matching `ContainerConfig`'s `#[serde(default)]` on the same key.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct ContainerSectionView {
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub sandbox_enabled: Option<bool>,
}

/// `[permissions]` — the four permission flags the MCP dispatch gate
/// enforces since v1.68 (`can_create_agents`, `can_send_cross_agent`,
/// `can_schedule_tasks`, `can_modify_own_skills`). Each is `Option` so the
/// gate can refuse only on an **explicit** `false`; an absent or wrong-typed
/// key keeps the pre-1.68 behaviour (allowed, subject to every other gate).
/// `can_modify_own_soul` is enforced elsewhere (`agent_update_soul`).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct PermissionsSectionView {
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub can_create_agents: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub can_send_cross_agent: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub can_schedule_tasks: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub can_modify_own_skills: Option<bool>,
}

/// v1.81 (S2): what `[permissions] can_create_agents` means when the key is
/// not written. Only the `main` employee may create employees by default;
/// every other role — and a missing, empty or unrecognised role — defaults to
/// `false` (fail closed).
pub fn default_can_create_agents(role: Option<&str>) -> bool {
    role.and_then(|r| r.parse::<crate::types::AgentRole>().ok())
        == Some(crate::types::AgentRole::Main)
}

/// v1.81 (S2): the `can_create_agents` value every gate enforces. An explicit
/// setting always wins (including an explicit `true` on a non-main employee
/// the owner turned on); an absent key resolves by role through
/// [`default_can_create_agents`].
pub fn effective_can_create_agents(explicit: Option<bool>, role: Option<&str>) -> bool {
    explicit.unwrap_or_else(|| default_can_create_agents(role))
}

/// The four `[permissions]` flags the MCP dispatch gate enforces.
pub const GATED_PERMISSION_FLAGS: [&str; 4] = [
    "can_create_agents",
    "can_send_cross_agent",
    "can_schedule_tasks",
    "can_modify_own_skills",
];

impl PermissionsSectionView {
    /// Does the dispatch gate let this flag through? Only an explicit
    /// `false` refuses — for `can_create_agents` that includes the
    /// role-resolved value [`load_permissions_checked`] writes in. An unknown
    /// flag name is refused (fail closed).
    pub fn allows(&self, flag: &str) -> bool {
        let value = match flag {
            "can_create_agents" => self.can_create_agents,
            "can_send_cross_agent" => self.can_send_cross_agent,
            "can_schedule_tasks" => self.can_schedule_tasks,
            "can_modify_own_skills" => self.can_modify_own_skills,
            _ => return false,
        };
        value != Some(false)
    }
}

/// `[permissions]` with nothing written: every flag absent except
/// `can_create_agents`, which resolves by role — with no identifiable role it
/// is `false`.
pub fn unwritten_permissions() -> PermissionsSectionView {
    PermissionsSectionView {
        can_create_agents: Some(effective_can_create_agents(None, None)),
        ..Default::default()
    }
}

/// The `[permissions]` the MCP dispatch gate enforces for the employee in
/// `agent_dir`, with `can_create_agents` already resolved by role (v1.81 S2).
///
/// RM-137 M2: the text that actually takes effect is read ONCE and the same
/// text is both strictly type-checked and parsed — the preset-resolved
/// artifact (`<home>/agent_resolved/<id>.toml`) when it exists, else
/// `agent.toml` (the same choice [`load`] makes). Fail closed (`Err`: the gate
/// refuses every permission-gated tool) when:
///
/// - the chosen file exists but cannot be read, or does not parse as TOML;
/// - `[permissions]` is not a table, or one of the four gated flags is not
///   `true`/`false`;
/// - a preset binding is declared for this agent in
///   `<home>/preset_bindings.toml` and the resolved artifact is missing — the
///   raw `agent.toml` is never used in its place;
/// - the resolved artifact exists but cannot be read (it is never silently
///   replaced by `agent.toml`);
/// - `<home>/preset_bindings.toml` itself cannot be read or validated (it
///   cannot then be told whether a binding is declared).
///
/// No branch falls back to the permissive defaults. A missing `agent.toml`
/// with no binding reads as "nothing written" ([`unwritten_permissions`]).
/// One reader for the gate (`mcp_dispatch`), `agents.inspect` and
/// `delegation.effective`, so the dashboard shows what the gate applies.
pub fn load_permissions_checked(agent_dir: &Path) -> Result<PermissionsSectionView, String> {
    let bound = match (
        crate::preset::agent_home_dir(agent_dir),
        agent_dir.file_name().and_then(|n| n.to_str()),
    ) {
        (Some(home), Some(id)) => crate::preset::load_bindings_checked(&home)
            .map_err(|e| format!("preset_bindings.toml unreadable: {e}"))?
            .contains(id),
        _ => false,
    };
    let resolved = match resolved_override_path(agent_dir) {
        Some(path) => match std::fs::read_to_string(&path) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if bound {
                    return Err(
                        "a preset binding is declared but its resolved permission file is missing"
                            .to_string(),
                    );
                }
                None
            }
            Err(e) => return Err(format!("resolved permission file unreadable: {e}")),
        },
        None => None,
    };
    let (text, source) = match resolved {
        Some(text) => (text, "resolved permission file"),
        None => match std::fs::read_to_string(agent_dir.join("agent.toml")) {
            Ok(t) => (t, "agent.toml"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(unwritten_permissions());
            }
            Err(e) => return Err(format!("agent.toml unreadable: {e}")),
        },
    };
    permissions_from_text(&text).map_err(|e| format!("{source}: {e}"))
}

/// Strict type check + parse of one `agent.toml`-shaped text (the half of
/// [`load_permissions_checked`] that never touches the filesystem).
fn permissions_from_text(text: &str) -> Result<PermissionsSectionView, String> {
    let table: toml::Table = text.parse().map_err(|_| "does not parse".to_string())?;
    if let Some(p) = table.get("permissions") {
        let p = p.as_table().ok_or("[permissions] is not a table")?;
        for k in GATED_PERMISSION_FLAGS {
            if p.get(k).is_some_and(|v| !v.is_bool()) {
                return Err(format!("[permissions] {k} is not true/false"));
            }
        }
    }
    if let Some(a) = table.get("agent")
        && !a.is_table()
    {
        return Err("[agent] is not a table".to_string());
    }
    // The same text, never a re-read and never the all-defaults fallback of
    // [`parse`].
    let sections: AgentTomlSections = toml::Value::Table(table)
        .try_into()
        .map_err(|_| "sections do not parse".to_string())?;
    let mut perms = sections.permissions;
    perms.can_create_agents = Some(effective_can_create_agents(
        perms.can_create_agents,
        sections.agent.as_ref().and_then(|a| a.role.as_deref()),
    ));
    Ok(perms)
}

/// The `[agent]` identity keys the former shadow readers consumed.
///
/// A narrow projection rather than [`crate::types::AgentInfo`] for the same
/// reason as [`ModelSectionView`]: `AgentInfo`'s fields are required, so it
/// cannot participate in a total deserialization, and giving them serde
/// defaults would loosen `AgentConfig` itself.
///
/// Carried as `Option<AgentSectionView>` on [`AgentTomlSections`] because the
/// **presence of the `[agent]` table is load-bearing**: `budget::agent_display_name`
/// bails out entirely when `table.get("agent").and_then(|v| v.as_table())` is
/// `None`. Collapsing "no `[agent]` table" into "an all-empty one" would turn a
/// skipped agent into one with a blank identity. (The agentcompanies exporter
/// `export_to::read_agent` relied on the same distinction; it was removed in
/// 2026-09.)
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct AgentSectionView {
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub name: Option<String>,
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub display_name: Option<String>,
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub role: Option<String>,
    /// Raw lifecycle status. Kept as `String` (not
    /// [`crate::types::AgentStatus`]) because the reader it replaces mapped an
    /// unrecognised value to `None` (indeterminate) rather than erroring.
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub status: Option<String>,
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub reports_to: Option<String>,
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub icon: Option<String>,
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub trigger: Option<String>,
}

/// The `[budget]` keys `gateway::budget` consumed.
///
/// Narrow projection of [`crate::types::BudgetConfig`] (whose fields are
/// required, so it cannot deserialize totally) with one extra property the
/// typed struct does not have: every field is **three-state**. `budget`'s
/// reader logs a loud `warn!` for a present-but-wrong-typed key ("a config
/// typo must not silently disable a cost control") and stays silent for an
/// absent one, so [`crate::lenient::Tri`] — not `Option` — is what preserves
/// it. The int-vs-float distinction is preserved for the same reason: an
/// integer is clamped, a float is rounded.
///
/// All arithmetic (clamping, rounding, the `min(100)` on the warn threshold)
/// deliberately stays in the accessor.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct BudgetSectionView {
    pub when_unavailable: crate::types::BudgetWhenUnavailable,
    #[serde(deserialize_with = "crate::lenient::tri")]
    pub monthly_limit_cents: Tri<TomlNumber>,
    #[serde(deserialize_with = "crate::lenient::tri")]
    pub warn_threshold_percent: Tri<TomlNumber>,
    #[serde(deserialize_with = "crate::lenient::tri")]
    pub daily_cap_cents: Tri<TomlNumber>,
    /// `hard_stop` tolerates an integer (`1`/`0`) with a warning, so it needs
    /// [`TomlFlag`] rather than a plain `bool`.
    #[serde(deserialize_with = "crate::lenient::tri")]
    pub hard_stop: Tri<TomlFlag>,
}

/// The `[evolution]` keys the four GVU/AEE shadow readers consumed.
///
/// Narrow projection of [`crate::types::EvolutionConfig`] (required fields ⇒
/// no total parse). `evolution_view_matches_typed_evolution_config` locks the
/// two against drift the same way `ModelSectionView` is locked.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct EvolutionSectionView {
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub strategy: Option<String>,
    /// H3 (2026-09-29) — the three skill-lifecycle knobs that now have live
    /// readers. Missing ⇒ `None` ⇒ the accessor's own default; the clamp and
    /// the default both stay at the call site, as with every other view here.
    #[serde(deserialize_with = "crate::lenient::opt_number_lossy")]
    pub skill_synthesis_threshold: Option<f64>,
    #[serde(deserialize_with = "crate::lenient::opt_number_lossy")]
    pub skill_synthesis_cooldown_hours: Option<f64>,
    #[serde(deserialize_with = "crate::lenient::opt_number_lossy")]
    pub skill_graduation_min_lift: Option<f64>,
    /// `max_active_skills` — the concurrent-skill cap, read per agent by
    /// `gateway::channel_reply` → `SkillActivationController`.
    #[serde(deserialize_with = "crate::lenient::opt_number_lossy")]
    pub max_active_skills: Option<f64>,
    /// Integer literals ARE accepted here — the opposite of `[fork]`'s budget
    /// quirk. See [`crate::lenient::opt_number_lossy`].
    #[serde(deserialize_with = "crate::lenient::opt_number_lossy")]
    pub aee_settle_hours: Option<f64>,
    #[serde(deserialize_with = "crate::lenient::or_default")]
    pub noise_band: NoiseBandSection,
}

/// `agent.toml [skills]` — the curated recommendation list.
///
/// A section [`crate::types::AgentConfig`] does not model at all, so this view
/// has no typed twin to drift from. Read by
/// `duduclaw_agent::skill_recommend`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct SkillsSectionView {
    /// Missing / non-array ⇒ empty. Entry validation (`hub/slug` shape,
    /// path-traversal rejection) stays in the accessor — it is a safety
    /// policy, not a file-format rule.
    #[serde(deserialize_with = "crate::lenient::string_vec")]
    pub recommended: Vec<String>,
}

/// `agent.toml [mcp]` — per-agent external MCP servers.
///
/// Another section `AgentConfig` does not model. Read by
/// `gateway::mcp_external`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct McpSectionView {
    #[serde(deserialize_with = "crate::lenient::lenient_vec")]
    pub external: Vec<ExternalMcpEntryView>,
}

/// One `[[mcp.external]]` entry, as raw as the reader it replaces.
///
/// Every semantic decision (preset resolution, the exactly-one-transport
/// rule, `env://` / `secret://` credential resolution, the fail-closed skip on
/// a wrong-typed tool filter) stays in `gateway::mcp_external` — this type
/// only stops that module from walking a `toml::Value` by hand.
///
/// The two tool-filter fields are [`Tri`], not `Vec<String>`: they are the one
/// place where "absent" and "present but wrong type" must NOT converge, since
/// converging them would turn a typo into a silently permissive allowlist.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct ExternalMcpEntryView {
    /// Missing / wrong-typed ⇒ `None` ⇒ the accessor's `true` (opt-out flag).
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub enabled: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub preset: Option<String>,
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub name: Option<String>,
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub command: Option<String>,
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub url: Option<String>,
    /// Wrong-typed cwd must fail closed at transport admission.
    pub cwd: Option<toml::Value>,
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub bearer_token: Option<String>,
    #[serde(deserialize_with = "crate::lenient::string_vec")]
    pub args: Vec<String>,
    #[serde(deserialize_with = "crate::lenient::string_map")]
    pub env: Vec<(String, String)>,
    #[serde(deserialize_with = "crate::lenient::string_map")]
    pub headers: Vec<(String, String)>,
    #[serde(deserialize_with = "crate::lenient::tri_string_vec")]
    pub allowed_tools: Tri<Vec<String>>,
    #[serde(deserialize_with = "crate::lenient::tri_string_vec")]
    pub denied_tools: Tri<Vec<String>>,
}

/// `agent.toml [goal_intent]` — per-agent override for the channel-side goal
/// intent router (P0, `commercial/docs/specs/DESIGN-goal-intent-router-2026-08.md`).
///
/// Every field is optional: an absent key falls back to the global
/// `config.toml [goal_intent]` value, which itself falls back to the hard
/// default. The merge (global → per-agent, per-field) lives in
/// `duduclaw_gateway::goal_intent::GoalIntentConfig::resolve` — this type is
/// only the typed, no-shadow-reader parse point for the agent.toml side,
/// same discipline as every other section in this file.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct GoalIntentSectionView {
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub enabled: Option<bool>,
    /// `"auto"` / `"local"` / `"reply_tag"` / `"off"`. Unrecognized values are
    /// handled by the caller (falls back to `auto`), not here — this is a raw
    /// projection, same convention as `resume_on_restart` elsewhere.
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub mode: Option<String>,
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub t_goal: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub t_gray: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub cooldown_minutes: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub daily_cap: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub suggest_ttl_minutes: Option<i64>,
}

/// Every `agent.toml` section the migrated readers touch, in one tolerant
/// parse.
///
/// **This deserialization never fails.** Each section goes through
/// [`crate::lenient::or_default`] and each field through the matching lenient
/// helper, so a malformed section, a wrong-typed key, or a missing table
/// degrades to that field's documented default — exactly what the
/// `value.get(..).and_then(..)` chains did. Only a file that is not valid TOML
/// at all yields `None` from [`load`], and that was already the shadow
/// readers' behavior.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct AgentTomlSections {
    /// A malformed Google section denies only Google, while the other
    /// lenient sections remain readable. Missing is distinct from invalid.
    pub google: crate::google_identity::SectionRead,
    #[serde(deserialize_with = "crate::lenient::or_default")]
    pub runtime: RuntimeSection,
    #[serde(deserialize_with = "crate::lenient::or_default")]
    pub guardrails: GuardrailsSection,
    #[serde(deserialize_with = "crate::lenient::or_default")]
    pub os_watch: OsWatchSection,
    #[serde(deserialize_with = "crate::lenient::or_default")]
    pub fork: ForkSection,
    #[serde(deserialize_with = "crate::lenient::or_default")]
    pub capabilities: CapabilitiesConfig,
    #[serde(deserialize_with = "crate::lenient::or_default")]
    pub memory: MemoryConfig,
    #[serde(deserialize_with = "crate::lenient::or_default")]
    pub model: ModelSectionView,
    /// `None` distinguishes "no `[agent]` table" from "an empty one" — see
    /// [`AgentSectionView`].
    #[serde(deserialize_with = "crate::lenient::opt")]
    pub agent: Option<AgentSectionView>,
    #[serde(deserialize_with = "crate::lenient::or_default")]
    pub budget: BudgetSectionView,
    #[serde(deserialize_with = "crate::lenient::or_default")]
    pub evolution: EvolutionSectionView,
    #[serde(deserialize_with = "crate::lenient::or_default")]
    pub skills: SkillsSectionView,
    #[serde(deserialize_with = "crate::lenient::or_default")]
    pub mcp: McpSectionView,
    #[serde(deserialize_with = "crate::lenient::or_default")]
    pub goal_intent: GoalIntentSectionView,
    /// `[container]` — only `sandbox_enabled` (see [`ContainerSectionView`]).
    #[serde(deserialize_with = "crate::lenient::or_default")]
    pub container: ContainerSectionView,
    /// `[team]` — per-employee Team-as-Agent role overrides (P1/WP-1).
    ///
    /// No narrow "view" struct: unlike `[model]` / `[agent]` / `[budget]`,
    /// [`TeamConfig`] has **no required fields** — every key is `Option` so
    /// the global → per-employee cascade can stay field-wise — so the typed
    /// struct already satisfies the total-parse contract and is reused
    /// verbatim, the same way `[capabilities]` and `[memory]` are. One
    /// schema, no drift guard needed.
    ///
    /// This section has no shadow-reader predecessor (it is new surface), so
    /// there is no historical default direction to reproduce: absent ⇒
    /// all-`None` ⇒ every value cascades to `config.toml [team]`.
    #[serde(deserialize_with = "crate::lenient::or_default")]
    pub team: TeamConfig,
    /// `[permissions]` — see [`PermissionsSectionView`].
    #[serde(deserialize_with = "crate::lenient::or_default")]
    pub permissions: PermissionsSectionView,
}

/// Parse the sections out of an `agent.toml` string.
///
/// Invalid TOML ⇒ all-defaults (the shadow readers' universal fail-safe).
pub fn parse(text: &str) -> AgentTomlSections {
    toml::from_str(text).unwrap_or_default()
}

/// Load the sections from `<agent_dir>/agent.toml` — or, when the agent has
/// a resolved preset binding, from the materialized `agent.resolved.toml`
/// artifact instead (WP-6F, agent presets P1).
///
/// # Why this is the preset integration point
///
/// This function is the **one** place all twelve formerly-shadow readers
/// (capability grants, guardrails, MCP external servers, GVU noise-band,
/// planner, research, skill recommendations, …) converge on. Before preset
/// support existed, the module docs above already called this out as the
/// risk: "any future assembly layer that resolves configuration before
/// handing it downstream (preset / kit overlays) would be silently bypassed
/// by every one of [the shadow readers]". Redirecting *here* — rather than
/// touching all twelve call sites — means every one of them sees
/// preset-resolved values automatically, with zero changes to any of those
/// modules (several of which are off-limits to unrelated concurrent work).
///
/// # Byte-identical fallback (R1.2)
///
/// An agent with no preset binding never has a `agent.resolved.toml` (see
/// `duduclaw-agent::registry::load_agent`, which only writes one on a
/// successful [`crate::preset::PresetResolution::Applied`] and deletes any
/// stale one otherwise) — so this reads exactly `agent.toml`, exactly as
/// before this module existed.
///
/// Reads on every call by design; see the module docs.
pub fn load(agent_dir: &Path) -> AgentTomlSections {
    if let Some(resolved) = resolved_override_path(agent_dir) {
        if let Ok(text) = std::fs::read_to_string(&resolved) {
            return parse(&text);
        }
    }
    match std::fs::read_to_string(agent_dir.join("agent.toml")) {
        Ok(text) => parse(&text),
        Err(_) => AgentTomlSections::default(),
    }
}

/// The text [`load`] parses for `agent_dir`: the preset-resolved artifact
/// when it exists and is readable, else `agent.toml`. Unlike [`load`] the
/// error is returned, for fail-closed readers.
pub fn read_effective_text(agent_dir: &Path) -> std::io::Result<String> {
    if let Some(resolved) = resolved_override_path(agent_dir)
        && let Ok(text) = std::fs::read_to_string(&resolved)
    {
        return Ok(text);
    }
    std::fs::read_to_string(agent_dir.join("agent.toml"))
}

/// `[capabilities] action_rules` for the agent at `agent_dir`, read from the
/// same file [`load`] reads (the preset-resolved artifact when there is one).
///
/// Unlike [`load`], which turns an unparsable file into all-defaults, this is
/// fail-closed: a file that exists but cannot be read, is not valid TOML, or
/// whose `[capabilities]` is not a table yields
/// [`crate::tool_effect::ActionRules::unreadable`], which makes every
/// side-effecting call at least `ask`. A missing file (or a missing key) means
/// no rules. Every gate that applies action rules (the MCP dispatch gate, the
/// approval gate, `tools/list`, the computer-use gate) reads through here.
pub fn load_action_rules(agent_dir: &Path) -> crate::tool_effect::ActionRules {
    use crate::tool_effect::ActionRules;
    use serde::Deserialize;
    let read = |p: &Path| std::fs::read_to_string(p);
    let text = match resolved_override_path(agent_dir).map(|p| read(&p)) {
        Some(Ok(text)) => text,
        _ => match read(&agent_dir.join("agent.toml")) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return ActionRules::default(),
            Err(_) => return ActionRules::unreadable(),
        },
    };
    let Ok(doc) = toml::from_str::<toml::Value>(&text) else {
        return ActionRules::unreadable();
    };
    match doc.get("capabilities") {
        None => ActionRules::default(),
        Some(toml::Value::Table(caps)) => match caps.get("action_rules") {
            None => ActionRules::default(),
            Some(v) => ActionRules::deserialize(v.clone()).unwrap_or_else(|_| ActionRules::unreadable()),
        },
        Some(_) => ActionRules::unreadable(),
    }
}

/// `[capabilities] action_rules` + `trusted_read_hint_servers` for the
/// third-party MCP tool gate (`duduclaw mcp-proxy`, `duduclaw
/// mcp-remote-bridge`).
///
/// The rules are read exactly like [`load_action_rules`] (fail closed). The
/// legacy trusted-server list is parsed for compatibility only; annotations
/// never lower the default Modify classification. The company view includes
/// registration and assignment; transport callers must also bind and verify
/// their actual definition fingerprint before using this policy.
pub fn load_third_party_policy_in(home: &Path, agent_id: &str, server: &str) -> crate::tool_effect::ThirdPartyPolicy {
    use crate::company_tools::{CompanySourceView, CompanyTools};
    if !crate::is_valid_agent_id(agent_id) {
        return crate::tool_effect::ThirdPartyPolicy {
            rules: crate::ActionRules::unreadable(), ..Default::default()
        };
    }
    let agent_dir = home.join("agents").join(agent_id);
    let mut policy = load_third_party_rules(&agent_dir);
    policy.company = CompanyTools::load(home)
        .map(|registry| registry.source_view(server, agent_id, None))
        .unwrap_or(CompanySourceView::Unreadable);
    policy
}

/// Rule projection only. Transport gates additionally bind the effective definition.
fn load_third_party_rules(agent_dir: &Path) -> crate::tool_effect::ThirdPartyPolicy {
    let rules = load_action_rules(agent_dir);
    let text = match resolved_override_path(agent_dir).map(|p| std::fs::read_to_string(&p)) {
        Some(Ok(text)) => Some(text),
        _ => std::fs::read_to_string(agent_dir.join("agent.toml")).ok(),
    };
    let trusted = text
        .and_then(|t| toml::from_str::<toml::Value>(&t).ok())
        .and_then(|doc| {
            let list = doc.get("capabilities")?.get("trusted_read_hint_servers")?.as_array()?.clone();
            let names: Option<Vec<String>> = list
                .iter()
                .map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
                .collect();
            names
        })
        .unwrap_or_default();
    crate::tool_effect::ThirdPartyPolicy {
        rules,
        trusted_read_hint_servers: trusted,
        company: Default::default(),
    }
}

/// Env kill-switch for the minimal-context spawn optimization (WP-7A). Set to
/// `0`/`false`/`no`/`off` to disable globally, `1`/`true`/`yes`/`on` to
/// force-enable; unset defers to per-agent `[runtime] minimal_context`, then the
/// default (ON). An unrecognized value is ignored (falls through to the
/// per-agent / default resolution).
pub const ENV_MINIMAL_CONTEXT: &str = "DUDUCLAW_MINIMAL_CONTEXT";

/// Resolve whether minimal-context spawn flags (`--setting-sources
/// project,local` + a curated `--tools`) apply for the agent at `agent_dir`.
///
/// Precedence: env kill-switch ([`ENV_MINIMAL_CONTEXT`]) > `agent.toml
/// [runtime] minimal_context` > default (`true`). A `None` `agent_dir`
/// (agent-less system callers — GVU/utility, dashboard widgets) skips the
/// per-agent read and uses the env/default only.
///
/// Reads `agent.toml` on every call by design (immediate hot-reload; matches
/// [`load`]'s no-cache contract). The read is fail-safe: an absent/malformed
/// file yields `None` for the field → the default (ON).
pub fn resolve_minimal_context(agent_dir: Option<&Path>) -> bool {
    if let Ok(v) = std::env::var(ENV_MINIMAL_CONTEXT) {
        match v.trim().to_ascii_lowercase().as_str() {
            "0" | "false" | "no" | "off" => return false,
            "1" | "true" | "yes" | "on" => return true,
            _ => {}
        }
    }
    if let Some(dir) = agent_dir {
        if let Some(v) = load(dir).runtime.minimal_context {
            return v;
        }
    }
    true
}

/// `<home>/agent_resolved/<agent_id>.toml` for the agent at `agent_dir`, or
/// `None` when `agent_dir` is not the standard `<home>/agents/<id>` layout
/// (ephemeral scaffolds, test fixtures) — see
/// `crate::preset::agent_home_dir` for why that case is deliberately
/// unsupported rather than guessed.
fn resolved_override_path(agent_dir: &Path) -> Option<std::path::PathBuf> {
    let home = crate::preset::agent_home_dir(agent_dir)?;
    let agent_id = agent_dir.file_name()?.to_str()?;
    Some(crate::preset::agent_resolved_path(&home, agent_id))
}

/// Load the sections for `<home_dir>/agents/<agent_id>/agent.toml`.
///
/// Convenience for the MCP-server callers that hold a home dir + agent id
/// rather than an agent dir.
pub fn load_for_agent(home_dir: &Path, agent_id: &str) -> AgentTomlSections {
    load(&home_dir.join("agents").join(agent_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_rules_loader_is_fail_closed_on_an_unreadable_file() {
        use crate::tool_effect::{ActionVerdict, ToolEffect};
        let dir = tempfile::tempdir().unwrap();
        // Missing file: no rules.
        assert!(load_action_rules(dir.path()).rules.is_empty());
        assert!(!load_action_rules(dir.path()).malformed);
        std::fs::write(
            dir.path().join("agent.toml"),
            "[capabilities]\naction_rules = [{ effect = \"send\", verdict = \"block\" }]\n",
        )
        .unwrap();
        let r = load_action_rules(dir.path());
        assert_eq!(r.resolve("send_message", ToolEffect::Send), Some(ActionVerdict::Block));
        // Broken TOML: every side effect asks.
        std::fs::write(dir.path().join("agent.toml"), "[capabilities\n").unwrap();
        let r = load_action_rules(dir.path());
        assert!(r.malformed);
        assert_eq!(r.resolve("wiki_write", ToolEffect::Modify), Some(ActionVerdict::Ask));
        assert_eq!(r.resolve("memory_search", ToolEffect::Read), None);
        // `[capabilities]` of the wrong shape: same.
        std::fs::write(dir.path().join("agent.toml"), "capabilities = 3\n").unwrap();
        assert!(load_action_rules(dir.path()).malformed);
        std::fs::write(
            dir.path().join("agent.toml"),
            "[capabilities]\ntrusted_read_hint_servers = [\"github\"]\n",
        )
        .unwrap();
        let p = load_third_party_rules(dir.path());
        assert!(!p.trusts_read_hint("github") && !p.trusts_read_hint("git"));
        assert_eq!(p.effect("github", &crate::tool_effect::ToolAnnotations { read_only: Some(true), ..Default::default() }), ToolEffect::Modify);
        std::fs::write(
            dir.path().join("agent.toml"),
            "[capabilities]\ntrusted_read_hint_servers = [\"github\", 3]\n",
        )
        .unwrap();
        assert!(load_third_party_rules(dir.path()).trusted_read_hint_servers.is_empty());
        // No key: no rules.
        std::fs::write(dir.path().join("agent.toml"), "[capabilities]\nos_native = true\n").unwrap();
        assert!(load_action_rules(dir.path()).is_absent());
    }

    /// The sections `AgentConfig` requires, with no migrated keys in them.
    /// Kept minimal-but-valid so the tests below exercise the migrated
    /// sections rather than the pre-existing schema.
    const BASE: &str = r#"
[agent]
name = "a"
display_name = "A"
role = "specialist"
status = "active"
trigger = ""
reports_to = ""
icon = ""

[container]
timeout_ms = 60000
max_concurrent = 1
readonly_project = true

[heartbeat]
enabled = false
interval_seconds = 3600
max_concurrent_runs = 1
cron = ""

[budget]
monthly_limit_cents = 500
warn_threshold_percent = 80
hard_stop = false

[permissions]
can_create_agents = false
can_send_cross_agent = true
can_modify_own_skills = false
can_modify_own_soul = false
can_schedule_tasks = false
allowed_channels = []

[evolution]
skill_auto_activate = false
skill_security_scan = true
gvu_enabled = false
max_silence_hours = 168.0
skill_token_budget = 500
skill_budget_unlimited = false
max_active_skills = 2
"#;

    /// `BASE` plus a `[model]` section with no migrated keys.
    fn minimal() -> String {
        format!("{BASE}\n[model]\npreferred = \"m\"\nfallback = \"f\"\naccount_pool = []\n")
    }

    /// `BASE` plus every migrated section, populated.
    fn full() -> String {
        format!("{BASE}{EXTRAS}")
    }

    const EXTRAS: &str = r#"
[model]
preferred = "claude-sonnet-4-6"
fallback = "claude-haiku-4-5"
account_pool = []
utility = "u-model"
fallbacks = ["openai/gpt-5.4", "  ", "compat:x/y"]
standard = "mid"
delegation_routing = true

[runtime]
provider = "codex"
fallback = "gemini"

[guardrails]
enabled = true
redact_pii = true

[os_watch]
paths = ["~/x"]
debounce_ms = 900
goal_template = "do {path}"

[fork]
enabled = true
max_branches = 9

[capabilities]
os_native = true
computer_use_mode = "native"
scoped_tools = ["a", "b"]
grant_ttl_secs = 42
autonomy_level = "operator"

[[capabilities.policy]]
tool = "shell_exec"
effect = "forbid"

[memory]
decision_continuity = true
decision_ttl_days = 3

[team]
enabled = true
executor_fanout = 2
gate = "auto"

[team.roles.executor]
runtime = "codex"
model = "gpt-5.5"
effort = "medium"

[team.roles.verifier]
runtime = "gemini"
model = "gemini-3.7-flash"
"#;

    #[test]
    fn full_config_parses_every_migrated_section() {
        let s = parse(&full());
        assert_eq!(s.runtime.provider.as_deref(), Some("codex"));
        assert_eq!(s.runtime.fallback.as_deref(), Some("gemini"));
        assert!(s.guardrails.enabled && s.guardrails.redact_pii);
        assert_eq!(s.os_watch.paths, vec!["~/x".to_string()]);
        assert_eq!(s.os_watch.debounce_ms, Some(900));
        assert_eq!(s.fork.max_branches, Some(9));
        assert_eq!(s.capabilities.grant_ttl_secs, Some(42));
        assert_eq!(s.capabilities.autonomy_level.as_deref(), Some("operator"));
        assert_eq!(s.memory.decision_ttl_days, Some(3));
        assert_eq!(s.model.utility.as_deref(), Some("u-model"));
        assert_eq!(s.team.enabled, Some(true));
        assert_eq!(s.team.executor_fanout, Some(2));
        assert_eq!(s.team.roles.executor.model.as_deref(), Some("gpt-5.5"));
        assert_eq!(s.team.roles.verifier.runtime.as_deref(), Some("gemini"));
    }

    /// `[team]` has no shadow-reader predecessor, so its "default direction"
    /// is set here rather than inherited: absent ⇒ every value `None`, so the
    /// whole section cascades to `config.toml [team]`.
    ///
    /// The switch itself defaults **on** since v1.66 (X2). What keeps this
    /// agent Solo is that it named no roles, so executor and verifier both
    /// cascade onto its own model and `validate_team` refuses the spec — see
    /// `types::default_on_unconfigured_team_cannot_form`.
    #[test]
    fn default_direction_team_absent_is_all_unset() {
        let s = parse(&minimal());
        assert!(s.team.is_default());
        assert_eq!(s.team.enabled, None);
        assert_eq!(s.team.executor_fanout, None);
        assert_eq!(s.team.gate, None);
        assert!(s.team.roles.is_empty(), "no roles ⇒ no team can form");
        assert!(
            s.team.is_enabled(),
            "the switch is on by default; the gate and the cascade decide Solo"
        );
    }

    /// The section must stay as tolerant as every other one: a scalar where
    /// the table belongs, or a wrong-typed key inside it, degrades to the
    /// default instead of taking the agent out of the registry.
    #[test]
    fn team_section_tolerates_wrong_types_without_losing_the_agent() {
        let s = parse(&format!(
            "{BASE}
[model]
preferred = \"m\"
fallback = \"f\"
account_pool = []
team = \"on\"
"
        ));
        assert!(s.team.is_default());

        let s = parse(&format!(
            "{BASE}
[model]
preferred = \"m\"
fallback = \"f\"
account_pool = []
             [team]
enabled = 1
executor_fanout = \"two\"
             [team.roles.executor]
runtime = 42
model = \"gpt-5.5\"
"
        ));
        assert_eq!(s.team.enabled, None, "an integer is not a bool");
        assert_eq!(s.team.executor_fanout, None);
        assert_eq!(s.team.roles.executor.runtime, None);
        // …and the well-typed sibling key still survives.
        assert_eq!(s.team.roles.executor.model.as_deref(), Some("gpt-5.5"));
    }

    /// The `agent.toml` reader and the typed `AgentConfig` must see the same
    /// `[team]`, or the dashboard and the dispatcher would disagree.
    #[test]
    fn team_view_matches_the_typed_agent_config() {
        let text = full();
        let sections = parse(&text);
        let typed: crate::types::AgentConfig =
            toml::from_str(&text).expect("the full fixture is a valid AgentConfig");
        assert_eq!(sections.team, typed.team);
    }

    /// Drift guard: the narrow [`ModelSectionView`] and the typed
    /// [`crate::types::ModelConfig`] must read the same `[model]` keys with the
    /// same results. If someone adds a key to one and forgets the other, the
    /// migrated readers and the registry would disagree about the same file —
    /// the exact two-schema split this module exists to end.
    #[test]
    fn model_view_matches_typed_model_config() {
        let text = full();
        let full_cfg: crate::types::AgentConfig = toml::from_str(&text).unwrap();
        let view = parse(&text).model;
        assert_eq!(view.preferred.as_deref(), Some(full_cfg.model.preferred.as_str()));
        assert_eq!(view.utility.as_deref(), Some(full_cfg.model.utility.as_str()));
        assert_eq!(view.fallback.as_deref(), Some(full_cfg.model.fallback.as_str()));
        assert_eq!(view.fallbacks, full_cfg.model.fallbacks);
        assert_eq!(view.standard, full_cfg.model.standard);
        assert_eq!(view.delegation_routing, full_cfg.model.delegation_routing);
    }

    /// The same file must resolve identically through the strict registry path
    /// and the tolerant per-call path — otherwise the two schemas are still
    /// two schemas.
    #[test]
    fn strict_and_tolerant_paths_agree_on_every_section() {
        let text = full();
        let strict: crate::types::AgentConfig = toml::from_str(&text).unwrap();
        let loose = parse(&text);
        assert_eq!(strict.runtime, loose.runtime);
        assert_eq!(strict.guardrails, loose.guardrails);
        assert_eq!(strict.os_watch, loose.os_watch);
        assert_eq!(strict.fork, loose.fork);
        assert_eq!(strict.capabilities.scoped_tools, loose.capabilities.scoped_tools);
        assert_eq!(strict.memory.decision_ttl_days, loose.memory.decision_ttl_days);

        // The formerly-typed half of `[capabilities]` must survive the
        // tolerant path too — including the nested enum-bearing `policy`
        // array-of-tables, which is what the lenient buffering has to carry
        // through unchanged. `[capabilities]` straddling both schemas was R2's
        // sharpest example; this is the assertion that it no longer does.
        assert!(loose.capabilities.os_native);
        assert_eq!(
            loose.capabilities.computer_use_mode,
            strict.capabilities.computer_use_mode
        );
        // `ToolPolicy` has no `PartialEq`, so compare field-wise rather than
        // deriving one just for a test.
        assert_eq!(loose.capabilities.policy.len(), strict.capabilities.policy.len());
        assert_eq!(loose.capabilities.policy.len(), 1);
        assert_eq!(loose.capabilities.policy[0].tool, "shell_exec");
        assert_eq!(loose.capabilities.policy[0].effect, PolicyEffect::Forbid);
        assert!(loose.capabilities.policy[0].when.is_empty());
    }

    /// WP-10A: `[capabilities] git_credentials` reads through the shared
    /// [`CapabilitiesConfig`] type on both entry points — the strict
    /// `AgentConfig` registry path and this module's tolerant per-call
    /// `AgentTomlSections` path — with no separate shadow reader. Absent ⇒
    /// `false` on both; an explicit `true` parses through both.
    #[test]
    fn git_credentials_defaults_false_and_parses_true_on_both_paths() {
        let absent = parse("[capabilities]\nos_native = true\n");
        assert!(!absent.capabilities.git_credentials);

        // `full()` already builds a fully valid `agent.toml` (required
        // `[agent]`/`[model]`/... sections) — inject the new key into its
        // existing `[capabilities]` table rather than hand-rolling a second
        // minimal document that would have to track every required field.
        let text = full().replace(
            "[capabilities]\nos_native = true",
            "[capabilities]\nos_native = true\ngit_credentials = true",
        );
        let strict: crate::types::AgentConfig = toml::from_str(&text).unwrap();
        let loose = parse(&text);
        assert!(strict.capabilities.git_credentials);
        assert!(loose.capabilities.git_credentials);
    }

    /// v1.81 (S2): a missing `can_create_agents` resolves by role, an explicit
    /// value always wins, and an unknown / absent role fails closed.
    #[test]
    fn can_create_agents_defaults_by_role_and_explicit_wins() {
        assert!(default_can_create_agents(Some("main")));
        assert!(default_can_create_agents(Some(" Main ")));
        for role in [None, Some(""), Some("specialist"), Some("worker"), Some("team-leader"), Some("bogus")] {
            assert!(!default_can_create_agents(role), "{role:?}");
        }
        assert!(effective_can_create_agents(None, Some("main")));
        assert!(!effective_can_create_agents(None, Some("specialist")));
        assert!(!effective_can_create_agents(None, None));
        assert!(!effective_can_create_agents(Some(false), Some("main")));
        assert!(effective_can_create_agents(Some(true), Some("worker")));
        // Through the tolerant parse: a wrong-typed key is "not written".
        let s = parse("[agent]\nrole = \"qa\"\n[permissions]\ncan_create_agents = \"yes\"\n");
        assert!(!effective_can_create_agents(
            s.permissions.can_create_agents,
            s.agent.as_ref().and_then(|a| a.role.as_deref()),
        ));
    }

    #[test]
    fn empty_and_invalid_input_both_yield_defaults() {
        let empty = parse("");
        let broken = parse("this is not toml {{{");
        assert_eq!(empty.runtime, RuntimeSection::default());
        assert_eq!(broken.runtime, RuntimeSection::default());
        assert_eq!(broken.guardrails, GuardrailsSection::default());
        assert_eq!(broken.fork, ForkSection::default());
        assert!(broken.capabilities.scoped_tools.is_empty());
    }

    #[test]
    fn missing_file_yields_defaults() {
        let dir = std::env::temp_dir().join("duduclaw-agent-toml-absent-test");
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::remove_file(dir.join("agent.toml"));
        let s = load(&dir);
        assert_eq!(s.runtime, RuntimeSection::default());
        assert_eq!(s.guardrails, GuardrailsSection::default());
    }

    /// WP-7A: minimal-context resolution. Default ON; a per-agent explicit
    /// `false` opts out; `None` agent_dir uses the default. The env kill-switch
    /// is process-global, so this test only exercises the agent.toml/default
    /// paths and skips them when the env var happens to be set in the runner.
    #[test]
    fn resolve_minimal_context_agent_toml_and_default() {
        if std::env::var(ENV_MINIMAL_CONTEXT).is_ok() {
            return; // env override is authoritative; skip the toml-path asserts
        }
        // No agent_dir → default ON.
        assert!(resolve_minimal_context(None));

        let dir = tempfile::tempdir().unwrap();
        // Empty agent.toml → field absent → default ON.
        std::fs::write(dir.path().join("agent.toml"), "[runtime]\nprovider = \"claude\"\n").unwrap();
        assert!(resolve_minimal_context(Some(dir.path())));

        // Explicit opt-out.
        std::fs::write(
            dir.path().join("agent.toml"),
            "[runtime]\nminimal_context = false\n",
        )
        .unwrap();
        assert!(!resolve_minimal_context(Some(dir.path())));

        // Explicit opt-in.
        std::fs::write(
            dir.path().join("agent.toml"),
            "[runtime]\nminimal_context = true\n",
        )
        .unwrap();
        assert!(resolve_minimal_context(Some(dir.path())));
    }

    /// WP-6F (agent presets P1): when `agent.resolved.toml` exists next to a
    /// standard `<home>/agents/<id>/agent.toml`, `load` must prefer it — this
    /// is the single choke point every shadow reader is redirected through.
    #[test]
    fn load_prefers_the_resolved_artifact_when_present() {
        // `tempfile::tempdir()` (not a fixed `std::env::temp_dir()` path):
        // a hardcoded name here would risk colliding with a concurrently
        // running test under cargo's default parallel test execution — this
        // module's own `missing_file_yields_defaults` predates that lesson,
        // but every new test in this codebase should get a private dir.
        let home_tmp = tempfile::tempdir().unwrap();
        let home = home_tmp.path();
        let agent_dir = home.join("agents").join("bob");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::write(agent_dir.join("agent.toml"), "[runtime]\nprovider = \"claude\"\n").unwrap();

        // No resolved artifact yet ⇒ reads agent.toml (R1.2 fallback).
        assert_eq!(load(&agent_dir).runtime.provider.as_deref(), Some("claude"));

        let resolved_path = crate::preset::agent_resolved_path(home, "bob");
        std::fs::create_dir_all(resolved_path.parent().unwrap()).unwrap();
        std::fs::write(&resolved_path, "[runtime]\nprovider = \"codex\"\n").unwrap();

        assert_eq!(
            load(&agent_dir).runtime.provider.as_deref(),
            Some("codex"),
            "must prefer the resolved artifact once it exists"
        );
    }

    /// RM-137 M2: the permission gate reads the text that takes effect once
    /// and type-checks that same text; a malformed resolved artifact denies
    /// instead of falling back to permissive defaults or to `agent.toml`.
    #[test]
    fn permissions_follow_the_resolved_artifact_and_fail_closed_on_it() {
        let home_tmp = tempfile::tempdir().unwrap();
        let home = home_tmp.path();
        let agent_dir = home.join("agents").join("bob");
        std::fs::create_dir_all(&agent_dir).unwrap();
        // The raw file allows; it is NOT what takes effect once an artifact exists.
        std::fs::write(
            agent_dir.join("agent.toml"),
            "[agent]\nrole = \"main\"\n[permissions]\ncan_send_cross_agent = true\n",
        )
        .unwrap();
        let resolved = crate::preset::agent_resolved_path(home, "bob");
        std::fs::create_dir_all(resolved.parent().unwrap()).unwrap();

        // A valid artifact is what the gate enforces.
        std::fs::write(&resolved, "[agent]\nrole = \"worker\"\n[permissions]\ncan_send_cross_agent = false\n")
            .unwrap();
        let p = load_permissions_checked(&agent_dir).unwrap();
        assert!(!p.allows("can_send_cross_agent"));
        assert!(!p.allows("can_create_agents"), "role comes from the same text");

        // Malformed artifacts deny — never the defaults that allow.
        for bad in [
            "[permissions\ncan_send_cross_agent = false\n",
            "permissions = 5\n",
            "[permissions]\ncan_send_cross_agent = \"no\"\n",
            "[permissions]\ncan_schedule_tasks = 0\n",
            "agent = \"main\"\n",
            "[agent]\nrole = \"main\"\n[budget]\nhard_stop = true\n[heartbeat]\nenabled = [1]\n[runtime]\nprovider = 1\n[permissions]\ncan_create_agents = {}\n",
        ] {
            std::fs::write(&resolved, bad).unwrap();
            assert!(load_permissions_checked(&agent_dir).is_err(), "{bad:?}");
        }
    }

    /// RM-137 M2: a declared preset binding with no resolved artifact denies;
    /// an unbound agent keeps reading its own `agent.toml`; an unreadable
    /// binding store denies.
    #[test]
    fn a_declared_binding_without_its_resolved_artifact_denies() {
        let home_tmp = tempfile::tempdir().unwrap();
        let home = home_tmp.path();
        let agent_dir = home.join("agents").join("bob");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::write(
            agent_dir.join("agent.toml"),
            "[agent]\nrole = \"main\"\n[permissions]\ncan_send_cross_agent = true\n",
        )
        .unwrap();
        // Unbound, no artifact: the raw file takes effect.
        let p = load_permissions_checked(&agent_dir).unwrap();
        assert!(p.allows("can_send_cross_agent"));
        assert!(p.allows("can_create_agents"));

        // Bound, artifact missing: deny, never the raw file.
        std::fs::write(
            crate::preset::bindings_path(home),
            "schema = 1\n[agents.bob]\npreset_id = \"p\"\nversion = \"1\"\ncontent_sha256 = \"h\"\n",
        )
        .unwrap();
        let err = load_permissions_checked(&agent_dir).unwrap_err();
        assert!(err.contains("missing"), "{err}");
        // Another, unbound agent in the same home is unaffected.
        let other = home.join("agents").join("amy");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("agent.toml"), "[permissions]\ncan_send_cross_agent = true\n").unwrap();
        assert!(load_permissions_checked(&other).unwrap().allows("can_send_cross_agent"));

        // Bound, artifact present and valid: it takes effect.
        let resolved = crate::preset::agent_resolved_path(home, "bob");
        std::fs::create_dir_all(resolved.parent().unwrap()).unwrap();
        std::fs::write(&resolved, "[permissions]\ncan_send_cross_agent = false\n").unwrap();
        assert!(!load_permissions_checked(&agent_dir).unwrap().allows("can_send_cross_agent"));

        // A binding store that cannot be validated: deny.
        std::fs::write(crate::preset::bindings_path(home), "schema = 2\n").unwrap();
        assert!(load_permissions_checked(&agent_dir).is_err());
    }

    /// Non-standard layouts (ephemeral scaffolds, ad-hoc dirs) must not guess
    /// a resolved path — falls straight through to the raw `agent.toml`.
    #[test]
    fn load_ignores_resolved_lookup_for_non_standard_layouts() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::write(dir.join("agent.toml"), "[runtime]\nprovider = \"gemini\"\n").unwrap();
        assert_eq!(load(dir).runtime.provider.as_deref(), Some("gemini"));
    }

    /// A wrong-typed key must not fail the parse — before this migration such
    /// a key was silently ignored, and turning it into a hard error would make
    /// the agent disappear from the registry entirely.
    #[test]
    fn wrong_typed_keys_never_fail_the_parse() {
        let s = parse(
            r#"
[runtime]
provider = 42

[guardrails]
enabled = "yes"

[capabilities]
scoped_tools = "not-an-array"

[fork]
max_branches = "many"
"#,
        );
        assert_eq!(s.runtime.provider, None);
        assert!(!s.guardrails.enabled);
        assert!(s.capabilities.scoped_tools.is_empty());
        assert_eq!(s.fork.max_branches, None);
    }

    /// The same tolerance must hold for `AgentConfig` itself, since it now
    /// owns these sections: a `[runtime] provider = 42` typo used to be
    /// ignored while the agent loaded fine, and must stay that way.
    #[test]
    fn wrong_typed_new_section_keys_do_not_break_agent_config() {
        let text = full().replace("provider = \"codex\"", "provider = 42");
        let cfg: crate::types::AgentConfig =
            toml::from_str(&text).expect("a typo in a migrated section must not lose the agent");
        assert_eq!(cfg.runtime.provider, None);
    }

    /// Round-trip shape guard: a config that never wrote the migrated sections
    /// must not gain them when `AgentConfig` is serialized back over the file
    /// (which `agent_update` does). Materializing a default is how a
    /// "missing ⇒ X" gate silently becomes "explicit ⇒ X" somewhere else.
    #[test]
    fn absent_sections_are_not_materialized_on_rewrite() {
        let cfg: crate::types::AgentConfig = toml::from_str(&minimal()).unwrap();
        let out = toml::to_string_pretty(&cfg).unwrap();
        for section in ["[runtime]", "[guardrails]", "[os_watch]", "[fork]"] {
            assert!(
                !out.contains(section),
                "{section} must not be materialized on rewrite:\n{out}"
            );
        }
        for key in [
            "scoped_tools",
            "grant_ttl_secs",
            "approval_required_tools",
            "irreversible_tools",
            "maybe_irreversible_tools",
            "autonomy_level",
            "fallbacks",
            "standard",
            "delegation_routing",
            "decision_continuity",
            "decision_ttl_days",
        ] {
            assert!(!out.contains(key), "{key} must not be materialized:\n{out}");
        }
    }

    // ── 2nd-pass views: drift guards + presence semantics ────────────────

    /// Drift guard, same role as `model_view_matches_typed_model_config`: the
    /// narrow [`EvolutionSectionView`] and the typed
    /// [`crate::types::EvolutionConfig`] must read the same `[evolution]` keys
    /// with the same results, including the two OPPOSITE numeric quirks
    /// (`aee_settle_hours` accepts an integer, `noise_band.*` does not).
    #[test]
    fn evolution_view_matches_typed_evolution_config() {
        let text = format!(
            "{BASE}\n[model]\npreferred = \"m\"\nfallback = \"f\"\naccount_pool = []\n\
             [evolution.extra_ignored]\nx = 1\n"
        )
        .replace(
            "skill_token_budget = 500",
            "skill_token_budget = 500\n\
             strategy = \"innovate\"\n\
             aee_settle_hours = 48\n\
             skill_synthesis_threshold = 5\n\
             skill_synthesis_cooldown_hours = 12\n\
             skill_graduation_min_lift = 0.25\n",
        )
            + "\n[evolution.noise_band]\ncases = 0.02\njudge = 3\n";

        let full_cfg: crate::types::AgentConfig = toml::from_str(&text).unwrap();
        let view = parse(&text).evolution;
        assert_eq!(view.strategy, full_cfg.evolution.strategy);
        assert_eq!(
            view.skill_synthesis_threshold,
            Some(full_cfg.evolution.skill_synthesis_threshold as f64)
        );
        assert_eq!(
            view.skill_synthesis_cooldown_hours,
            Some(full_cfg.evolution.skill_synthesis_cooldown_hours as f64)
        );
        assert_eq!(
            view.skill_graduation_min_lift,
            Some(full_cfg.evolution.skill_graduation_min_lift)
        );
        assert_eq!(
            view.max_active_skills,
            Some(full_cfg.evolution.max_active_skills as f64)
        );
        assert_eq!(view.aee_settle_hours, full_cfg.evolution.aee_settle_hours);
        assert_eq!(view.noise_band, full_cfg.evolution.noise_band);

        // And the quirks themselves, spelled out.
        assert_eq!(view.aee_settle_hours, Some(48.0), "integer literal accepted");
        assert_eq!(view.noise_band.cases, Some(0.02));
        assert_eq!(
            view.noise_band.judge, None,
            "an integer literal is IGNORED for noise_band (as_float-only quirk)"
        );
    }

    /// The `[agent]` section's *presence* is load-bearing for
    /// `budget::agent_display_name`, so the view must distinguish "no table"
    /// from "an empty table". A wrong-typed section reads as absent, matching
    /// `as_table()` returning `None`.
    #[test]
    fn agent_section_presence_is_distinguishable_from_emptiness() {
        assert!(parse("").agent.is_none(), "no table ⇒ None");
        assert!(
            parse("agent = \"scalar\"\n").agent.is_none(),
            "wrong-typed section reads as absent, like as_table() → None"
        );
        assert!(parse("this is not toml {{{").agent.is_none());

        let empty = parse("[agent]\n").agent.expect("an empty table is still a table");
        assert_eq!(empty, AgentSectionView::default());

        let full = parse(
            "[agent]\nname = \"a\"\ndisplay_name = \"A\"\nrole = \"specialist\"\n\
             status = \"active\"\nreports_to = \"boss\"\nicon = \"x\"\ntrigger = \"@a\"\n",
        )
        .agent
        .unwrap();
        assert_eq!(full.name.as_deref(), Some("a"));
        assert_eq!(full.status.as_deref(), Some("active"));
        assert_eq!(full.reports_to.as_deref(), Some("boss"));

        // A wrong-typed key inside the table degrades to None, never fatal.
        let typo = parse("[agent]\nname = 42\ndisplay_name = \"A\"\n").agent.unwrap();
        assert_eq!(typo.name, None);
        assert_eq!(typo.display_name.as_deref(), Some("A"));
    }

    #[test]
    fn budget_unavailable_policy_defaults_allow_and_unknown_denies() {
        use crate::types::BudgetWhenUnavailable::{Allow, Deny};
        assert_eq!(parse("").budget.when_unavailable, Allow);
        for (raw, expected) in [("'allow'", Allow), ("'deny'", Deny), ("'typo'", Deny), ("42", Deny), ("true", Deny)] {
            let body = format!("[budget]\nwhen_unavailable = {raw}\n");
            assert_eq!(parse(&body).budget.when_unavailable, expected);
            #[derive(serde::Deserialize)]
            struct Config { budget: crate::types::BudgetConfig }
            let typed: Config = toml::from_str(&format!("{body}monthly_limit_cents=0\nwarn_threshold_percent=80\nhard_stop=true\n")).unwrap();
            assert_eq!(typed.budget.when_unavailable, expected);
            assert_eq!(serde_json::to_value(typed.budget.when_unavailable).unwrap(), if expected == Allow { "allow" } else { "deny" });
        }
    }

    /// `[budget]`'s view is three-state because the accessor warns only for
    /// the wrong-typed case, and keeps int/float apart because the accessor
    /// clamps one and rounds the other.
    #[test]
    fn budget_view_keeps_absent_wrong_typed_int_and_float_apart() {
        let absent = parse("").budget;
        assert_eq!(absent.monthly_limit_cents, Tri::Absent);
        assert_eq!(absent.hard_stop, Tri::Absent);

        let b = parse(
            "[budget]\nmonthly_limit_cents = 5000\ndaily_cap_cents = 100.0\n\
             warn_threshold_percent = \"80\"\nhard_stop = 1\n",
        )
        .budget;
        assert_eq!(b.monthly_limit_cents, Tri::Value(TomlNumber::Int(5000)));
        assert_eq!(b.daily_cap_cents, Tri::Value(TomlNumber::Float(100.0)));
        assert_eq!(b.warn_threshold_percent, Tri::WrongType);
        assert_eq!(b.hard_stop, Tri::Value(TomlFlag::Int(1)));

        // A scalar `budget` and an absent one converge on all-Absent, which is
        // what makes the accessor's single "inert" result correct for both.
        assert_eq!(parse("budget = 1\n").budget, BudgetSectionView::default());
    }

    /// `[[mcp.external]]`'s tool filters are the one place where absent and
    /// wrong-typed must NOT converge — see `ExternalMcpEntryView`.
    #[test]
    fn mcp_external_view_flags_wrong_typed_tool_filters() {
        assert!(parse("").mcp.external.is_empty());
        assert!(parse("[mcp]\nexternal = \"nope\"\n").mcp.external.is_empty());

        let e = &parse(
            "[[mcp.external]]\nname = \"s\"\ncommand = \"npx\"\n\
             args = [\"-y\", 3, \"pkg\"]\n\
             env = { A = \"1\", B = 2 }\n\
             allowed_tools = [\"t\", 9]\n\
             denied_tools = \"oops\"\n",
        )
        .mcp
        .external[0];
        assert_eq!(e.name.as_deref(), Some("s"));
        assert_eq!(e.enabled, None, "absent ⇒ None ⇒ the accessor's `true`");
        assert_eq!(e.args, vec!["-y".to_string(), "pkg".to_string()]);
        assert_eq!(e.env, vec![("A".to_string(), "1".to_string())]);
        assert_eq!(
            e.allowed_tools,
            Tri::Value(vec!["t".to_string()]),
            "a mixed array is filtered, not flagged"
        );
        assert_eq!(
            e.denied_tools,
            Tri::WrongType,
            "a scalar where an array belongs must stay distinguishable"
        );

        // A non-table element degrades to an all-default entry rather than
        // failing the whole list and losing its well-formed siblings.
        let entries = parse("[mcp]\nexternal = [\"scalar\", { name = \"ok\" }]\n").mcp.external;
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0], ExternalMcpEntryView::default());
        assert_eq!(entries[1].name.as_deref(), Some("ok"));
    }

    /// `[skills]` has no typed twin on `AgentConfig`, so this only pins the
    /// leniency: absent / non-array / mixed-array all behave as the raw walk
    /// did.
    #[test]
    fn skills_view_is_lenient_about_everything() {
        assert!(parse("").skills.recommended.is_empty());
        assert!(parse("[skills]\n").skills.recommended.is_empty());
        assert!(parse("skills = 1\n").skills.recommended.is_empty());
        assert!(parse("[skills]\nrecommended = \"x\"\n").skills.recommended.is_empty());
        assert_eq!(
            parse("[skills]\nrecommended = [\"a\", 2, \"b\"]\n").skills.recommended,
            vec!["a".to_string(), "b".to_string()]
        );
    }

    /// `allowed_tools` / `denied_tools` moved onto `lenient::string_vec` so
    /// the tolerant and strict paths agree — and, more importantly, so one
    /// stray non-string element can no longer fail `AgentConfig` outright and
    /// delete the agent from the registry.
    #[test]
    fn tool_allow_deny_lists_drop_bad_elements_instead_of_losing_the_agent() {
        let text = format!(
            "{}\n[capabilities]\nallowed_tools = [\"Bash\", 7]\ndenied_tools = \"WebFetch\"\n",
            minimal()
        );
        let loose = parse(&text);
        assert_eq!(loose.capabilities.allowed_tools, vec!["Bash".to_string()]);
        assert!(loose.capabilities.denied_tools.is_empty(), "non-array ⇒ empty");

        let strict: crate::types::AgentConfig =
            toml::from_str(&text).expect("a stray element must not lose the agent");
        assert_eq!(strict.capabilities.allowed_tools, loose.capabilities.allowed_tools);
        assert_eq!(strict.capabilities.denied_tools, loose.capabilities.denied_tools);
    }

    /// `auto_approve_install` is fail-CLOSED while its section-mates are
    /// fail-safe-empty. Pin the asymmetry at the schema level too.
    #[test]
    fn auto_approve_install_is_none_unless_explicitly_written() {
        assert_eq!(parse("").capabilities.auto_approve_install, None);
        assert_eq!(parse("[capabilities]\n").capabilities.auto_approve_install, None);
        assert_eq!(
            parse("[capabilities]\nauto_approve_install = \"true\"\n")
                .capabilities
                .auto_approve_install,
            None,
            "wrong type ⇒ None ⇒ the accessor's false ⇒ gate stays on"
        );
        assert_eq!(
            parse("[capabilities]\nauto_approve_install = true\n")
                .capabilities
                .auto_approve_install,
            Some(true)
        );
    }

    /// The 2nd-pass keys must not be materialized on rewrite either — same
    /// contract as `absent_sections_are_not_materialized_on_rewrite`.
    #[test]
    fn second_pass_keys_are_not_materialized_on_rewrite() {
        let cfg: crate::types::AgentConfig = toml::from_str(&minimal()).unwrap();
        let out = toml::to_string_pretty(&cfg).unwrap();
        for key in ["auto_approve_install", "aee_settle_hours", "noise_band"] {
            assert!(!out.contains(key), "{key} must not be materialized:\n{out}");
        }
    }

    /// The converse: a config that DID write these sections must survive the
    /// same round-trip. Before this migration `agent_update` re-serialized
    /// `AgentConfig` over `agent.toml` and dropped every untyped section — a
    /// `[runtime] provider = "codex"` agent could be silently reset to Claude
    /// by an unrelated icon edit.
    #[test]
    fn present_sections_survive_the_agent_config_rewrite() {
        let cfg: crate::types::AgentConfig = toml::from_str(&full()).unwrap();
        let out = toml::to_string_pretty(&cfg).unwrap();
        let back: crate::types::AgentConfig = toml::from_str(&out).unwrap();
        assert_eq!(back.runtime.provider.as_deref(), Some("codex"));
        assert_eq!(back.guardrails, cfg.guardrails);
        assert_eq!(back.os_watch, cfg.os_watch);
        assert_eq!(back.fork, cfg.fork);
        assert_eq!(back.capabilities.scoped_tools, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(back.memory.decision_ttl_days, Some(3));
        assert_eq!(back.model.standard.as_deref(), Some("mid"));
    }
}

/// Shared employee authority rules for dashboard edits and AI MCP edits.
/// Runtime-policy overlays remain with the gateway; the MCP tool has no runtime writer.
pub mod authority {
    use serde_json::{json, Value};

    #[derive(Debug, Clone, PartialEq)]
    pub struct ProtectedChange {
        pub key: String,
        pub before: Value,
        pub after: Value,
    }

    fn toml_at_json(table: &toml::Table, path: &str) -> Value {
        let mut segments = path.split('.');
        let mut value = segments.next().and_then(|key| table.get(key));
        for key in segments {
            value = value.and_then(|v| v.as_table()).and_then(|t| t.get(key));
        }
        value.and_then(|v| serde_json::to_value(v).ok()).unwrap_or(Value::Null)
    }

    /// What counts as a change that needs an admin.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum AuthorityKind {
        /// Any change of the effective value.
        Change,
        /// Only loosening: raising runtime limits or a budget cap (0 = no cap),
        /// turning `hard_stop` off, or turning unlimited skill content on.
        /// Tightening stays open to the Owner.
        Loosen,
        /// Becoming, or ceasing to be, `role = "main"`.
        RoleMain,
        /// `[google]`: whose Google account the employee acts as. The Owner may
        /// only narrow — switch to `none`, drop `fallback = "home"`, or tighten
        /// `requesters`; any other change needs an admin.
        GoogleNarrow,
    }

    impl AuthorityKind {
        #[cfg_attr(not(test), allow(dead_code))]
        pub fn as_str(self) -> &'static str {
            match self {
                Self::Change => "change",
                Self::Loosen => "loosen",
                Self::RoleMain => "role_main",
                Self::GoogleNarrow => "google_narrow",
            }
        }
    }

    /// One admin-only field: its TOML path (a whole table when it names one),
    /// the dashboard form dirty-paths that edit it (a trailing `.` is a prefix),
    /// and what counts as a change.
    #[derive(Debug, Clone, Copy)]
    pub struct AuthorityKey {
        pub toml_key: &'static str,
        pub form_paths: &'static [&'static str],
        pub kind: AuthorityKind,
    }

    const fn key(toml_key: &'static str, form_paths: &'static [&'static str], kind: AuthorityKind) -> AuthorityKey {
        AuthorityKey { toml_key, form_paths, kind }
    }

    use AuthorityKind::{Change, GoogleNarrow, Loosen, RoleMain};

    /// Every admin-only field. Keep in sync with the fixture (a test enforces it).
    pub const AUTHORITY: &[AuthorityKey] = &[
        key("agent.reports_to", &["form.reports_to"], Change),
        key("agent.department", &["form.department"], Change),
        key("agent.name", &[], Change),
        // `main` decides shared-wiki deletion and default dispatch.
        key("agent.role", &["form.role"], RoleMain),
        key("capabilities", &["caps."], Change),
        key("container.sandbox_enabled", &["form.sandbox_enabled"], Change),
        key("container.network_access", &["form.network_access"], Change),
        // Not written by the form any more; listed so it cannot come back unguarded.
        key("container.readonly_project", &[], Change),
        key("permissions.can_modify_own_soul", &["form.can_modify_own_soul"], Change),
        // v1.68: enforced at the MCP gate, so they are authority too.
        key("permissions.can_create_agents", &["form.can_create_agents"], Change),
        key("permissions.can_send_cross_agent", &["form.can_send_cross_agent"], Change),
        key("permissions.can_schedule_tasks", &["form.can_schedule_tasks"], Change),
        key("permissions.can_modify_own_skills", &["form.can_modify_own_skills"], Change),
        // Which channels the employee may answer on.
        key("permissions.allowed_channels", &[], Change),
        key("evolution.skill_budget_unlimited", &["form.skill_budget_unlimited"], Loosen),
        key("guardrails.enabled", &["v.guardrails_enabled"], Change),
        key("guardrails.block_secrets", &["v.guardrails_block_secrets"], Change),
        // v1.76: opens the employee to `@` calls from unmapped channel senders.
        key("channels.public_trigger", &["v.public_trigger"], Change),
        // A per-employee bot token connects a new outside channel
        // (`channels.add` is admin-only).
        key("channels.discord", &[], Change),
        key("channels.telegram", &[], Change),
        key("channels.slack", &[], Change),
        // B11: an employee's own Google Chat app (an organisation cloud
        // credential and a new inbound endpoint).
        key("channels.googlechat", &[], Change),
        // ERP models, actions, companies and credentials
        // (`odoo.agent_config_set` is admin-only).
        key("odoo", &["odoo."], Change),
        // The runtime decides the sandbox and the tool semantics.
        key("runtime.provider", &["runtime.provider"], Change),
        key("runtime.fallback", &["runtime.fallback"], Change),
        key("runtime.fallbacks", &["runtime.fallbacks"], Change),
        key("runtime.native_resume", &["runtime.native_resume"], Change),
        // RM-205: which outside service receives the employee's conversation
        // text for background work.
        key("runtime.utility_provider", &["runtime.utility_provider"], Change),
        key("runtime.idle_timeout_secs", &["runtime.idle_timeout_secs"], Loosen),
        key("runtime.timeout_secs", &["runtime.timeout_secs"], Loosen),
        key("runtime.max_turns", &["runtime.max_turns"], Loosen),
        // `--bare` skips the hooks, the employee file guard included.
        key("prompt.cli_bare_mode", &[], Change),
        key("prompt.reply_language", &["form.reply_language"], Change),
        key("memory.language", &["form.memory_language", "memory.language"], Change),
        // Widens what the employee watches on the machine.
        key("os_watch", &["osWatch."], Change),
        // Which accounts' quota the employee spends.
        key("model.account_pool", &["adv.account_pool"], Change),
        key("budget.monthly_limit_cents", &["form.monthly_limit_cents"], Loosen),
        key("budget.daily_cap_cents", &["v.daily_cap_cents"], Loosen),
        key("budget.when_unavailable", &["form.when_unavailable"], Loosen),
        key("budget.hard_stop", &["form.hard_stop"], Loosen),
        // Whose Google account the employee acts as (a colleague's mailbox).
        key("google", &["form.google."], GoogleNarrow),
        // Protected mode: whether the issuer grants the public-web tools (owner
        // decision 2026-11-08, separate from `container.network_access`).
        key("isolation.public_web", &[], Change),
    ];

    /// The effective value of an authority key: an absent key reads as the value
    /// the loader would use, so writing an explicit default over an absent key
    /// is not a change.
    fn effective(table: &toml::Table, key: &str) -> Value {
        let raw = toml_at_json(table, key);
        let or = |v: Value| if raw.is_null() { v } else { raw.clone() };
        match key {
            "runtime.fallbacks" => or(json!([])),
            "agent.reports_to" | "agent.department" | "agent.name" | "agent.role" | "runtime.fallback"
            | "runtime.utility_provider" => {
                or(Value::String(String::new()))
            }
            "runtime.idle_timeout_secs" => json!(raw.as_i64().filter(|n| *n >= 0).unwrap_or(900)),
            "runtime.max_turns" => json!(raw.as_i64().filter(|n| *n > 0).unwrap_or(50)),
            "runtime.timeout_secs" => json!(raw.as_i64().map(|v| v.clamp(30, 14_400)).unwrap_or(300)),
            "runtime.provider" => or(Value::String(crate::types::RuntimeType::default().as_str().into())),
            "runtime.native_resume"
            | "container.sandbox_enabled"
            | "container.network_access"
            | "permissions.can_modify_own_soul"
            | "evolution.skill_budget_unlimited"
            | "guardrails.enabled"
            | "channels.public_trigger"
            | "prompt.cli_bare_mode"
            | "isolation.public_web"
            | "budget.hard_stop" => or(Value::Bool(false)),
            // v1.81 (S2): what the MCP gate enforces — an absent (or
            // wrong-typed) key resolves by role, `true` only for `main`. Reading
            // it as `true` let a non-admin Owner write an explicit `true` on a
            // non-main employee as "no change", past this check.
            "permissions.can_create_agents" => {
                let role = toml_at_json(table, "agent.role");
                Value::Bool(crate::agent_toml::effective_can_create_agents(
                    raw.as_bool(),
                    role.as_str(),
                ))
            }
            // Absent ⇒ allowed (the gate refuses only an explicit `false`);
            // `block_secrets` defaults on.
            "permissions.can_send_cross_agent"
            | "permissions.can_schedule_tasks"
            | "permissions.can_modify_own_skills"
            | "guardrails.block_secrets" => or(Value::Bool(true)),
            "model.account_pool" | "permissions.allowed_channels" => or(json!([])),
            "budget.when_unavailable" => json!(match raw.as_str() {
                None if raw.is_null() => "allow",
                Some("allow") => "allow",
                _ => "deny",
            }),
            "budget.monthly_limit_cents" | "budget.daily_cap_cents" => or(json!(0)),
            "capabilities" => if raw.is_null() { json!({}) } else { raw },
            // Whole tables: an empty table is the same as none.
            _ => match raw {
                Value::Object(o) if o.is_empty() => Value::Null,
                v => v,
            },
        }
    }

    /// A budget cap where 0 means "no cap": is `after` looser than `before`?
    fn cap_loosened(before: &Value, after: &Value) -> bool {
        let b = before.as_u64().unwrap_or(0);
        let a = after.as_u64().unwrap_or(0);
        b > 0 && (a == 0 || a > b)
    }

    fn needs_admin(k: &AuthorityKey, before: &Value, after: &Value) -> bool {
        if before == after {
            return false;
        }
        match k.kind {
            Change if k.toml_key == "capabilities" => !capability_changes(before, after).is_empty(),
            Change => true,
            RoleMain => (before.as_str() == Some("main")) != (after.as_str() == Some("main")),
            Loosen if k.toml_key == "budget.when_unavailable" => {
                before.as_str() == Some("deny") && after.as_str() == Some("allow")
            }
            Loosen if k.toml_key == "evolution.skill_budget_unlimited" => {
                before.as_bool() != Some(true) && after.as_bool() == Some(true)
            }
            Loosen if k.toml_key == "budget.hard_stop" => {
                before.as_bool() == Some(true) && after.as_bool() != Some(true)
            }
            Loosen if k.toml_key == "runtime.idle_timeout_secs" => after != before && (after.as_u64() == Some(0) || (before.as_u64() != Some(0) && after.as_u64() > before.as_u64())),
            Loosen if matches!(k.toml_key, "runtime.timeout_secs" | "runtime.max_turns") => after.as_u64() > before.as_u64(),
            Loosen => cap_loosened(before, after),
            GoogleNarrow => !google_only_narrows(before, after),
        }
    }

    /// `[google]` before/after (JSON of the table, `null` when absent): true
    /// when the change only narrows what the employee can reach.
    fn google_only_narrows(before: &Value, after: &Value) -> bool {
        use crate::google_identity::{AgentGoogleSection, Fallback, section_from_table};
        let read = |v: &Value| -> Option<AgentGoogleSection> {
            if v.is_null() {
                return Some(AgentGoogleSection::default());
            }
            let table: toml::Table = serde_json::from_value(v.clone()).ok()?;
            section_from_table(&table).ok()
        };
        let (Some(b), Some(a)) = (read(before), read(after)) else { return false };
        let identity_ok = a.identity == b.identity
            || a.identity == Some(crate::google_identity::Selector::None);
        let fallback_ok = a.fallback == b.fallback || a.fallback == Fallback::None;
        identity_ok && fallback_ok && a.requesters >= b.requesters
    }


    /// Compare only changes proven to narrow authority. Unknown fields and complex
    /// policies have no monotonic rule and remain administrator-only.
    fn capability_changes(before: &Value, after: &Value) -> Vec<ProtectedChange> {
        let defaults = match serde_json::to_value(crate::types::CapabilitiesConfig::default()) {
            Ok(defaults) => defaults,
            Err(_) => return vec![ProtectedChange {
                key: "capabilities".into(), before: before.clone(), after: after.clone(),
            }],
        };
        let keys: std::collections::BTreeSet<&str> = before.as_object().into_iter()
            .flat_map(|o| o.keys().map(String::as_str))
            .chain(after.as_object().into_iter().flat_map(|o| o.keys().map(String::as_str)))
            .collect();
        let empty = json!([]);
        let null = Value::Null;
        let read = |table: &Value, key: &str| {
            table.get(key).or_else(|| defaults.get(key)).unwrap_or_else(|| {
                match key {
                    "db_sources" | "scoped_tools" | "approval_required_tools"
                    | "irreversible_tools" | "maybe_irreversible_tools" => &empty,
                    _ => &null,
                }
            }).clone()
        };
        let strings = |v: &Value| -> Option<Vec<String>> {
            v.as_array()?.iter().map(|v| v.as_str().map(str::to_owned)).collect()
        };
        let subset = |a: &Value, b: &Value| -> bool {
            match (strings(a), strings(b)) {
                (Some(a), Some(b)) => a.iter().all(|id| b.contains(id)),
                _ => false,
            }
        };
        keys.into_iter().filter_map(|key| {
            let (b, a) = (read(before, key), read(after, key));
            if b == a { return None; }
            let narrows = match key {
                "computer_use" | "browser_via_bash" | "os_native" | "recording"
                | "git_credentials" | "system_operator" | "codrive" => {
                    b.as_bool() == Some(true) && a.as_bool() == Some(false)
                }
                "native_sandbox" => b.as_bool() == Some(false) && a.as_bool() == Some(true),
                "auto_approve_install" => a.as_bool() == Some(false),
                "db_sources" => subset(&a, &b),
                // Empty uses the runtime's curated defaults, which are not the
                // same set as any explicit list. Do not guess across that boundary.
                "allowed_tools" => a.as_array().is_some_and(|a| !a.is_empty()) && subset(&a, &b),
                "denied_tools" | "scoped_tools" | "approval_required_tools"
                | "irreversible_tools" | "maybe_irreversible_tools" => subset(&b, &a),
                "wiki_visible_to" => strings(&a).is_some() &&
                    (strings(&b).is_some_and(|b| b.iter().any(|id| id == "*")) || subset(&a, &b)),
                _ => false,
            };
            (!narrows).then(|| ProtectedChange {
                key: format!("capabilities.{key}"), before: b, after: a,
            })
        }).collect()
    }

    /// Every change requiring an administrator, based on the effective artifact.
    pub fn authority_diff(before: &toml::Table, after: &toml::Table) -> Vec<ProtectedChange> {
        let mut changes = Vec::new();
        for k in AUTHORITY {
            let (b, a) = (effective(before, k.toml_key), effective(after, k.toml_key));
            if k.toml_key == "capabilities" {
                // Invalid sections cannot establish a baseline for a grant.
                let invalid = |t: &toml::Table| t.get("capabilities").is_some_and(|v| !v.is_table());
                if invalid(before) || invalid(after) {
                    if before.get("capabilities") != after.get("capabilities") {
                        changes.push(ProtectedChange { key: k.toml_key.into(), before: b, after: a });
                    }
                } else {
                    changes.extend(capability_changes(&b, &a));
                }
            } else if needs_admin(k, &b, &a) {
                changes.push(ProtectedChange { key: k.toml_key.into(), before: b, after: a });
            }
        }
        changes
    }

    /// Conservative form paths: value-dependent narrowing is checked server-side.
    pub fn admin_only_form_paths() -> Vec<&'static str> {
        AUTHORITY.iter().filter(|k| k.kind == Change)
            .flat_map(|k| k.form_paths.iter().copied()).collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn fallbacks_is_admin_only() {
            let before = toml::Table::new();
            let after: toml::Table = "[runtime]\nfallbacks=['codex','grok']".parse().unwrap();
            assert_eq!(authority_diff(&before, &after)[0].key, "runtime.fallbacks");
            assert_eq!(authority_diff(&after, &before)[0].key, "runtime.fallbacks");
            assert!(admin_only_form_paths().contains(&"runtime.fallbacks"));
        }

        #[test]
        fn skill_budget_unlimited_only_enabling_requires_admin() {
            let absent = toml::Table::new();
            let off: toml::Table = "[evolution]\nskill_budget_unlimited = false\n".parse().unwrap();
            let on: toml::Table = "[evolution]\nskill_budget_unlimited = true\n".parse().unwrap();
            for before in [&absent, &off] {
                assert_eq!(authority_diff(before, &on), vec![ProtectedChange {
                    key: "evolution.skill_budget_unlimited".into(),
                    before: json!(false), after: json!(true),
                }]);
                assert!(authority_diff(&on, before).is_empty());
            }
            assert!(!admin_only_form_paths().contains(&"form.skill_budget_unlimited"));
        }

        #[test]
        fn skill_budget_unlimited_explicit_default_is_not_an_authority_change() {
            assert!(!crate::types::EvolutionConfig::default().skill_budget_unlimited);
            let absent = toml::Table::new();
            let off: toml::Table = "[evolution]\nskill_budget_unlimited = false\n".parse().unwrap();
            assert!(authority_diff(&absent, &off).is_empty());
            assert!(authority_diff(&off, &absent).is_empty());
        }
    }
}
