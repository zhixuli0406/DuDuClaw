//! RFC-21 §2: per-agent Odoo configuration overrides.
//!
//! Layers `agent.toml [odoo]` on top of the global `config.toml [odoo]` so
//! every agent can connect to Odoo as its own service account at its own
//! permission level. Cross-project data isolation must be enforced by Odoo's
//! ACL, not by SOUL.md self-restraint.
//!
//! ## `agent.toml` schema (all fields optional)
//!
//! ```toml
//! [odoo]
//! profile         = "alpha"            # arbitrary label; appears in audit log
//! url             = "https://erp.example.com"  # own Odoo server (admin-only, SSRF-checked)
//! db              = "alpha_prod"       # database on that server
//! username        = "agent_alpha_pm"   # service account
//! api_key_enc     = "<encrypted>"      # AES-256-GCM via duduclaw-security
//! allowed_models  = ["crm.lead", "sale.order"]
//! allowed_actions = ["read", "search", "write:crm.lead"]
//! # RM-120 opt-in for the generic odoo_create / odoo_write tools (default off):
//! # allowed_actions += ["generic_create:crm.lead", "generic_write:crm.lead"]
//! # RM-141 engine-mode opt-ins for dedicated tools (always model-qualified):
//! # allowed_actions += ["activity:crm.lead", "note:crm.lead", "message:crm.lead", "attach:crm.lead"]
//! permission_override = "inherit"  # inherit | engine | read_only; unknown => read_only
//! act_as_requester = false         # use the verified requester's personal identity
//! company_ids     = [1, 2]
//! ```
//!
//! The four dedicated tokens grant only their named model, never a wildcard.
//! An empty action list grants none of them. `activity` schedules an activity,
//! `note` posts an internal note, `message` notifies followers, and `attach`
//! adds a file through the dedicated attachment tool.
//!
//! Without an `[odoo]` block in `agent.toml`, the agent falls back to the
//! global `config.toml [odoo]` exactly as before — no regression.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::OdooConfig;

/// Error text when an agent's `[odoo]` settings cannot be read.
pub const ODOO_UNREADABLE: &str =
    "這位員工的 Odoo 設定讀不到，請管理員檢查 agent.toml 的 [odoo] 區塊";

/// Per-agent override block parsed from `agent.toml [odoo]`.
///
/// Every field is optional — present fields override the global default;
/// absent fields inherit. `profile` defaults to `"default"` so deployments
/// without overrides work unchanged.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentOdooConfig {
    /// Audit-log label for this connection. Falls back to `"default"` so
    /// agents without explicit `[odoo].profile` still produce a stable
    /// pool key.
    pub profile: Option<String>,
    /// Odoo server URL. When set, replaces `OdooConfig::url`. Validated by
    /// [`crate::url_guard::check_url`] in [`Self::apply_to`]; a URL
    /// that fails the check refuses the connection (fail closed) instead of
    /// falling back to the global server.
    pub url: Option<String>,
    /// Odoo database name. When set, replaces `OdooConfig::db`.
    pub db: Option<String>,
    /// Service-account username. When set, replaces `OdooConfig::username`.
    pub username: Option<String>,
    /// Explicit legacy credential slot. Absent selects the sole configured
    /// slot or inherits the company auth method when both slots are present.
    pub auth_method: Option<String>,
    /// Encrypted API key. When set, replaces `OdooConfig::api_key_enc`.
    #[serde(skip_serializing)]
    pub api_key_enc: Option<String>,
    /// Encrypted password. When set, replaces `OdooConfig::password_enc`.
    #[serde(skip_serializing)]
    pub password_enc: Option<String>,
    /// Whitelist of Odoo models this agent may touch via *any* MCP tool.
    /// Empty / absent ⇒ no model restriction (defer to Odoo ACL).
    pub allowed_models: Vec<String>,
    /// Whitelist of action verbs this agent may perform.
    ///
    /// Granular forms: `"read"`, `"search"`, `"create"`, `"write"`,
    /// `"unlink"`, `"action"`, `"execute"`. Per-model qualification: `"write:crm.lead"` allows
    /// only `write` on `crm.lead`. Empty / absent ⇒ no action restriction.
    ///
    /// RM-120 also stores the per-table generic-write opt-in here as
    /// `"generic_create:<model>"` / `"generic_write:<model>"` (always
    /// qualified); see [`Self::generic_opt_in`].
    pub allowed_actions: Vec<String>,
    /// RM-141 mode narrowing only. Unknown strings become read-only when
    /// interpreted by [`Self::permission_override_mode`].
    pub permission_override: Option<String>,
    /// Use a verified human requester's personal Odoo identity when available.
    /// This does not itself grant any action or enable account-following mode.
    pub act_as_requester: bool,
    /// Multi-company scope. When non-empty, queries are narrowed to these
    /// `res.company` ids. Empty ⇒ inherit Odoo user's default companies.
    pub company_ids: Vec<i32>,
    /// Opt-out list for the built-in security block list. Default-blocked
    /// models named here (e.g. `res.partner`) become reachable via the generic
    /// `odoo_search` / `odoo_execute` tools — still subject to `allowed_models`
    /// / `allowed_actions` and, for system metadata tables, read-only
    /// enforcement. None inherits global settings; Some([]) explicitly blocks all defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unblock_models: Option<Vec<String>>,
}

#[cfg(test)]
mod unblock_regression_tests {
    use super::*;

    #[test]
    fn toml_preserves_absent_empty_and_explicit_unblocks() {
        for (raw, expected) in [
            ("[odoo]\nusername = 'own'", None),
            ("[odoo]\nunblock_models = []", Some(vec![])),
            ("[odoo]\nunblock_models = ['hr.employee']", Some(vec!["hr.employee".to_string()])),
        ] {
            let cfg = AgentOdooConfig::parse_agent_toml(raw).unwrap().unwrap();
            assert_eq!(cfg.unblock_models, expected);
            let roundtrip: AgentOdooConfig = toml::from_str(&toml::to_string(&cfg).unwrap()).unwrap();
            assert_eq!(roundtrip.unblock_models, expected);
            let mut global = OdooConfig { unblock_models: vec!["res.partner".into()], ..Default::default() };
            cfg.apply_to(&mut global).unwrap();
            assert_eq!(global.unblock_models, expected.unwrap_or_else(|| vec!["res.partner".into()]));
        }
    }
}

impl AgentOdooConfig {
    /// Stable pool key for this configuration: `profile` if set, else
    /// `"default"`. Used by [`OdooConfigResolver::pool_key_for`] and the
    /// connector pool in `duduclaw-cli`.
    pub fn profile_or_default(&self) -> &str {
        self.profile.as_deref().unwrap_or("default")
    }

    /// Whether this override is meaningfully populated (vs. an empty/all-
    /// default block from `#[serde(default)]`).
    pub fn is_empty(&self) -> bool {
        self.profile.is_none()
            && self.url.is_none()
            && self.db.is_none()
            && self.username.is_none()
            && self.auth_method.is_none()
            && self.api_key_enc.is_none()
            && self.password_enc.is_none()
            && self.allowed_models.is_empty()
            && self.allowed_actions.is_empty()
            && self.permission_override.is_none()
            && !self.act_as_requester
            && self.company_ids.is_empty()
            && self.unblock_models.is_none()
    }

    /// Parse from raw `agent.toml` text — looks for the `[odoo]` section.
    /// Returns `None` when the file is unparseable or the section is absent
    /// (the common case), and also when the block is present but malformed:
    /// the gateway logs the failure and falls back to the global config.
    ///
    /// **Why this is not `duduclaw_core::agent_toml::AgentTomlSections`.**
    /// That is the workspace's single typed `agent.toml` parse point, and
    /// `[odoo]` belongs on it — but `duduclaw-odoo` *depends on*
    /// `duduclaw-core`, so putting [`AgentOdooConfig`] there would invert the
    /// dependency. What is portable is the discipline: this is a total,
    /// section-isolated serde parse (a wrong-typed unrelated section cannot
    /// make it fail), not a hand-rolled `toml::Value` walk, and it reads the
    /// text rather than requiring the caller to hand over a parsed table.
    pub fn from_agent_toml(raw: &str) -> Option<Self> {
        /// Section-isolating wrapper: only `[odoo]` is described, and it is
        /// `Option` so an absent **or** malformed block yields `None` without
        /// disturbing anything else in the file.
        #[derive(Deserialize)]
        struct Wrap {
            #[serde(default)]
            odoo: Option<AgentOdooConfig>,
        }

        // `toml::from_str` on the wrapper would still fail if `[odoo]` itself
        // is malformed, so parse the block through a two-step: the whole file
        // first (any valid TOML), then the section.
        let wrap: Wrap = match toml::from_str::<Wrap>(raw) {
            Ok(w) => w,
            // Either the file is not valid TOML at all, or `[odoo]` is
            // malformed — both were `None` before.
            Err(_) => return None,
        };
        let cfg = wrap.odoo?;
        if cfg.is_empty() { None } else { Some(cfg) }
    }

    /// Strict parse of an already-parsed `agent.toml` table, for every path
    /// that connects to Odoo (fail closed).
    ///
    /// * no `[odoo]` block, or a vacuous one ⇒ `Ok(None)` (use the global config);
    /// * a block that does not parse ⇒ `Err` (refuse to connect — a half-read
    ///   override must not silently send the agent to the global server).
    pub fn from_table(table: &toml::Table) -> Result<Option<Self>, String> {
        let Some(section) = table.get("odoo") else {
            return Ok(None);
        };
        if let Some(protocol) = section.get("protocol")
            && protocol.as_str().and_then(|value| value.parse::<crate::rpc::Protocol>().ok())
                != Some(crate::rpc::Protocol::JsonRpc)
        {
            return Err("Odoo agent credentials require legacy JSON-RPC".into());
        }
        let cfg: Self = section.clone().try_into().map_err(|_| ODOO_UNREADABLE.to_string())?;
        Ok(if cfg.is_empty() { None } else { Some(cfg) })
    }

    /// Strict parse from raw `agent.toml` text; see [`Self::from_table`]. A
    /// file that is not valid TOML is also an `Err`, because it is then
    /// unknowable whether an `[odoo]` override was meant to apply.
    pub fn parse_agent_toml(raw: &str) -> Result<Option<Self>, String> {
        let table: toml::Table = raw.parse().map_err(|_| ODOO_UNREADABLE.to_string())?;
        Self::from_table(&table)
    }

    /// The single merge of this override over the global `[odoo]` block.
    ///
    /// Every Agent connection uses the same endpoint and selected auth method.
    /// Empty `url` / `db` count as unset. Invalid overrides refuse the connection.
    pub fn apply_to(&self, config: &mut OdooConfig) -> Result<(), String> {
        self.apply_to_with_legacy_plaintext(config, None)
    }

    /// Older gateway-managed integrations may read their explicit plaintext
    /// slots. Normal and protected MCP registrations still require own stored refs.
    pub fn apply_to_with_legacy_plaintext(&self, config: &mut OdooConfig, section: Option<&toml::Value>)
        -> Result<(), String>
    {
        fn set(v: &Option<String>) -> Option<&str> {
            v.as_deref().map(str::trim).filter(|s| !s.is_empty())
        }
        let plain = |field: &str| section.and_then(|section| section.get(field)).and_then(toml::Value::as_str)
            .is_some_and(|value| !value.trim().is_empty());
        let has_api_key = set(&self.api_key_enc).is_some() || plain("api_key");
        let has_password = set(&self.password_enc).is_some() || plain("password");
        if config.uses_json2() {
            if set(&self.username).is_some() && (has_api_key || has_password) {
                // Existing per-agent accounts remain on legacy. Never carry the
                // company JSON-2 key into an agent's endpoint or legacy call.
                config.protocol = "jsonrpc".into();
                config.api_key_enc.clear();
                config.password_enc.clear();
            } else if set(&self.url).is_some() || set(&self.db).is_some() || self.username.is_some()
                || self.api_key_enc.is_some() || self.password_enc.is_some() || has_api_key || has_password
                || self.auth_method.as_ref().is_some_and(|method| method != &config.auth_method)
            {
                return Err("Odoo JSON-2 company credentials cannot be used with a partial agent connection override".into());
            }
        }
        config.auth_method = self.auth_method.as_deref().unwrap_or(match (has_api_key, has_password) {
            (true, false) => "api_key",
            (false, true) => "password",
            _ => &config.auth_method,
        }).to_owned();
        config.credential_fields()?;
        if let Some(url) = set(&self.url) {
            // Per-agent urls follow the single global admin switch
            // (`config.allow_private_network`); an agent cannot opt itself in.
            crate::url_guard::check_url(url, config.allow_private_network)?;
            config.url = url.to_string();
        }
        if let Some(db) = set(&self.db) {
            if !crate::url_guard::is_valid_odoo_db(db) {
                return Err("agent [odoo].db must be at most 63 characters of [a-zA-Z0-9_-]".into());
            }
            config.db = db.to_string();
        }
        // Credentials keep their historical "present ⇒ replace" semantics.
        if let Some(u) = &self.username {
            config.username = u.clone();
        }
        if let Some(k) = &self.api_key_enc {
            config.api_key_enc = k.clone();
        }
        if let Some(p) = &self.password_enc {
            config.password_enc = p.clone();
        }
        if let Some(models) = &self.unblock_models {
            config.unblock_models = models.clone();
        }
        Ok(())
    }

    pub fn own_connection(&self, global: &OdooConfig) -> Result<OdooConfig, String> {
        let mut config = global.clone();
        config.username.clear();
        config.api_key_enc.clear();
        config.password_enc.clear();
        self.apply_to(&mut config)?;
        if config.transport()? != crate::rpc::Protocol::JsonRpc || config.username.trim().is_empty() {
            return Err("Odoo agent credentials require a legacy JSON-RPC login".into());
        }
        if config.encrypted_credential()?.trim().is_empty() {
            return Err("no Odoo credential configured for the selected authentication method".into());
        }
        Ok(config)
    }

    /// Verb part of an action token (`"write:crm.lead"` → `"write"`).
    fn verb_of(action: &str) -> &str {
        action.split(':').next().unwrap_or(action)
    }

    /// Model qualifier of an action token (`"write:crm.lead"` → `Some("crm.lead")`,
    /// `"read"` → `None`).
    fn model_of(action: &str) -> Option<&str> {
        action.split_once(':').map(|(_, m)| m)
    }

    /// Check whether `(action, model)` is permitted by `allowed_actions`.
    /// An empty `allowed_actions` is permissive — see field doc.
    pub fn permits(&self, action: &str, model: &str) -> bool {
        if self.allowed_actions.is_empty() {
            return true;
        }
        self.allowed_actions.iter().any(|tok| {
            let verb = Self::verb_of(tok);
            if verb != action {
                return false;
            }
            match Self::model_of(tok) {
                None => true,           // bare verb → all models
                Some(m) => m == model,  // qualified verb → specific model
            }
        })
    }

    /// Check whether `model` is permitted by `allowed_models`.
    pub fn permits_model(&self, model: &str) -> bool {
        self.allowed_models.is_empty() || self.allowed_models.iter().any(|m| m == model)
    }

    /// RM-120: explicit grant for the generic `odoo_create` / `odoo_write`
    /// tools. Unlike [`Self::permits`] / [`Self::permits_model`], an empty
    /// list grants nothing: `allowed_models` must name `model` exactly (no
    /// wildcard) and `allowed_actions` must hold the bare `verb` or the
    /// qualified `verb:model` token, compared exactly.
    pub fn grants_explicitly(&self, verb: &str, model: &str) -> bool {
        // A name the dispatch gate would refuse as invalid never grants, so
        // `grants_explicitly_any` cannot list a tool through e.g. `"*"`.
        crate::schema::valid_model_name(model)
            && self.allowed_models.iter().any(|m| m == model)
            && self.allowed_actions.iter().any(|tok| {
                tok == verb || tok.split_once(':').is_some_and(|(v, m)| v == verb && m == model)
            })
    }

    /// Whether [`Self::grants_explicitly`] holds for at least one model in
    /// `allowed_models`.
    pub fn grants_explicitly_any(&self, verb: &str) -> bool {
        self.allowed_models.iter().any(|m| self.grants_explicitly(verb, m))
    }

    /// RM-120 separate opt-in (owner decision 2026-11-08): the per-table
    /// `allowed_actions` token `generic_create:<model>` / `generic_write:<model>`
    /// (dashboard toggle 允許通用新增／修改). Default off: existing settings
    /// hold no such token, so they never gain the generic tools. Compared
    /// exactly — there is no bare (all-tables) form and no wildcard. The
    /// token grants nothing on its own; [`Self::grants_explicitly`] must hold
    /// as well. Existing tools ignore it ([`Self::permits`] matches the verb
    /// part, and `generic_create` / `generic_write` are not ORM verbs).
    pub fn generic_opt_in(&self, verb: &str, model: &str) -> bool {
        let Some(token) = generic_opt_in_verb(verb) else { return false };
        crate::schema::valid_model_name(model)
            && self
                .allowed_actions
                .iter()
                .any(|tok| tok.split_once(':').is_some_and(|(v, m)| v == token && m == model))
    }

    /// RM-141 explicit opt-in for a dedicated tool on exactly one model.
    /// Bare tokens, wildcards, unknown actions and empty lists grant nothing.
    /// The caller must also enforce [`Self::permits_model`].
    pub fn dedicated_opt_in(&self, action: &str, model: &str) -> bool {
        DEDICATED_TOOL_TOKENS.contains(&action)
            && crate::access_policy::valid_policy_model(model)
            && self.allowed_actions.iter().any(|token| {
                token.split_once(':').is_some_and(|(verb, target)| verb == action && target == model)
            })
    }

    /// Interpret the optional override without allowing an unknown value to
    /// widen the company policy.
    pub fn permission_override_mode(&self) -> crate::access_policy::PermissionOverride {
        crate::access_policy::PermissionOverride::from_config(self.permission_override.as_deref())
    }
}

/// The `allowed_actions` verb of the generic-write opt-in for `verb`.
pub fn generic_opt_in_verb(verb: &str) -> Option<&'static str> {
    match verb {
        "create" => Some(GENERIC_CREATE_TOKEN),
        "write" => Some(GENERIC_WRITE_TOKEN),
        _ => None,
    }
}

/// Model-qualified `allowed_actions` verbs for the dedicated tools.
pub const DEDICATED_TOOL_TOKENS: &[&str] = &["activity", "note", "message", "attach"];

/// `allowed_actions` verb of the per-table opt-in for generic `odoo_create`.
pub const GENERIC_CREATE_TOKEN: &str = "generic_create";
/// `allowed_actions` verb of the per-table opt-in for generic `odoo_write`.
pub const GENERIC_WRITE_TOKEN: &str = "generic_write";

#[cfg(test)]
mod explicit_grant_tests {
    use super::*;

    #[test]
    fn empty_lists_grant_nothing() {
        let cfg = AgentOdooConfig::default();
        assert!(!cfg.grants_explicitly("create", "crm.lead"));
        assert!(!cfg.grants_explicitly_any("create"));
        let models_only = AgentOdooConfig { allowed_models: vec!["crm.lead".into()], ..Default::default() };
        assert!(!models_only.grants_explicitly("create", "crm.lead"));
        let actions_only = AgentOdooConfig { allowed_actions: vec!["create".into()], ..Default::default() };
        assert!(!actions_only.grants_explicitly("create", "crm.lead"));
        assert!(!actions_only.grants_explicitly_any("create"));
    }

    #[test]
    fn exact_model_and_verb_required() {
        let cfg = AgentOdooConfig {
            allowed_models: vec!["crm.lead".into(), "*".into()],
            allowed_actions: vec!["create".into(), "write:sale.order".into(), "write:*".into()],
            ..Default::default()
        };
        assert!(cfg.grants_explicitly("create", "crm.lead"));
        assert!(!cfg.grants_explicitly("create", "sale.order"), "'*' is not a wildcard");
        assert!(!cfg.grants_explicitly("write", "crm.lead"), "qualified write names another model");
        assert!(cfg.grants_explicitly_any("create"));
        assert!(!cfg.grants_explicitly_any("write"));
        let qualified = AgentOdooConfig {
            allowed_models: vec!["sale.order".into()],
            allowed_actions: vec!["write:sale.order".into()],
            ..Default::default()
        };
        assert!(qualified.grants_explicitly("write", "sale.order"));
        assert!(!qualified.grants_explicitly("create", "sale.order"));
    }

    #[test]
    fn generic_opt_in_is_separate_exact_and_default_off() {
        // An existing full grant holds no opt-in token: nothing changes.
        let existing = AgentOdooConfig {
            allowed_models: vec!["crm.lead".into()],
            allowed_actions: vec!["read".into(), "create".into(), "write".into()],
            ..Default::default()
        };
        assert!(existing.grants_explicitly("create", "crm.lead"));
        assert!(!existing.generic_opt_in("create", "crm.lead"));
        assert!(!existing.generic_opt_in("write", "crm.lead"));

        let opted = AgentOdooConfig {
            allowed_models: vec!["crm.lead".into()],
            allowed_actions: vec![
                "create".into(),
                "generic_create:crm.lead".into(),
                "generic_write:sale.order".into(),
                "generic_write".into(),
                "generic_write:*".into(),
            ],
            ..Default::default()
        };
        assert!(opted.generic_opt_in("create", "crm.lead"));
        assert!(!opted.generic_opt_in("write", "crm.lead"), "bare and '*' tokens are not all-tables forms");
        assert!(opted.generic_opt_in("write", "sale.order"));
        assert!(!opted.generic_opt_in("create", "sale.order"));
        assert!(!opted.generic_opt_in("unlink", "crm.lead"));
        assert!(!opted.generic_opt_in("write", "*"));

        // The opt-in token is invisible to the existing (permissive) rules.
        let token_only = AgentOdooConfig {
            allowed_actions: vec!["generic_write:crm.lead".into()],
            ..Default::default()
        };
        assert!(!token_only.permits("write", "crm.lead"));
        assert!(!token_only.grants_explicitly("write", "crm.lead"));

        // It survives the agent.toml round trip unchanged.
        let raw = "[odoo]\nallowed_models = ['crm.lead']\nallowed_actions = ['write', 'generic_write:crm.lead']\n";
        let cfg = AgentOdooConfig::parse_agent_toml(raw).unwrap().unwrap();
        assert!(cfg.generic_opt_in("write", "crm.lead"));
        let back: AgentOdooConfig = toml::from_str(&toml::to_string(&cfg).unwrap()).unwrap();
        assert!(back.generic_opt_in("write", "crm.lead"));
    }
}

/// Resolves `(global, per-agent)` into the right configuration to hand to
/// the connector pool.
///
/// This intentionally does **not** rebuild a fully-merged `OdooConfig`
/// because the encrypted credentials live in the global config and are
/// decrypted lazily; the resolver only carries the bits the pool needs to
/// look up the right slot.
#[derive(Debug, Default)]
pub struct OdooConfigResolver {
    global: OdooConfig,
    per_agent: HashMap<String, AgentOdooConfig>,
}

impl OdooConfigResolver {
    pub fn new(global: OdooConfig) -> Self {
        Self { global, per_agent: HashMap::new() }
    }

    /// Register an `agent.toml [odoo]` override for `agent_id`.
    pub fn upsert_agent(&mut self, agent_id: impl Into<String>, cfg: AgentOdooConfig) {
        self.per_agent.insert(agent_id.into(), cfg);
    }

    /// Forget the override for `agent_id` (its `agent.toml [odoo]` was removed).
    pub fn remove_agent(&mut self, agent_id: &str) {
        self.per_agent.remove(agent_id);
    }

    pub fn global(&self) -> &OdooConfig {
        &self.global
    }

    /// Replace the global `[odoo]` block. Does **not** clear per-agent
    /// overrides — operators that hot-reload `config.toml` typically want
    /// existing `agent.toml [odoo]` overrides preserved.
    pub fn set_global(&mut self, global: OdooConfig) {
        self.global = global;
    }

    /// Returns the per-agent override if present, else `None` (caller
    /// should fall back to global).
    pub fn for_agent(&self, agent_id: &str) -> Option<&AgentOdooConfig> {
        self.per_agent.get(agent_id)
    }

    /// Stable `(agent_id, profile)` pool key used by the connector pool.
    /// Agents without an override share the `"default"` profile; agents
    /// with an override but no explicit `profile` field also use `"default"`
    /// — they're isolated from each other by `agent_id` alone.
    pub fn pool_key_for(&self, agent_id: &str) -> (String, String) {
        let profile = self
            .per_agent
            .get(agent_id)
            .map(|c| c.profile_or_default())
            .unwrap_or("default")
            .to_string();
        (agent_id.to_string(), profile)
    }
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_block_is_detected() {
        assert!(AgentOdooConfig::default().is_empty());
        assert!(!AgentOdooConfig {
            profile: Some("a".into()),
            ..Default::default()
        }
        .is_empty());
    }

    #[test]
    fn profile_or_default_falls_back() {
        let bare = AgentOdooConfig::default();
        assert_eq!(bare.profile_or_default(), "default");
        let named = AgentOdooConfig { profile: Some("alpha".into()), ..Default::default() };
        assert_eq!(named.profile_or_default(), "alpha");
    }

    #[test]
    fn permits_with_empty_allowed_actions_is_permissive() {
        let cfg = AgentOdooConfig::default();
        assert!(cfg.permits("read", "any.model"));
        assert!(cfg.permits("execute", "sale.order"));
    }

    #[test]
    fn permits_recognises_bare_verb_as_global() {
        let cfg = AgentOdooConfig {
            allowed_actions: vec!["read".into(), "search".into()],
            ..Default::default()
        };
        assert!(cfg.permits("read", "crm.lead"));
        assert!(cfg.permits("search", "sale.order"));
        assert!(!cfg.permits("write", "crm.lead"));
        assert!(!cfg.permits("execute", "sale.order"));
    }

    #[test]
    fn permits_recognises_qualified_verb() {
        let cfg = AgentOdooConfig {
            allowed_actions: vec!["read".into(), "write:crm.lead".into()],
            ..Default::default()
        };
        // bare `read` → all models
        assert!(cfg.permits("read", "crm.lead"));
        assert!(cfg.permits("read", "sale.order"));
        // qualified `write` → only crm.lead
        assert!(cfg.permits("write", "crm.lead"));
        assert!(!cfg.permits("write", "sale.order"));
    }

    #[test]
    fn permits_model_with_empty_list_is_permissive() {
        let cfg = AgentOdooConfig::default();
        assert!(cfg.permits_model("anything"));
    }

    #[test]
    fn permits_model_filters_when_listed() {
        let cfg = AgentOdooConfig {
            allowed_models: vec!["crm.lead".into(), "sale.order".into()],
            ..Default::default()
        };
        assert!(cfg.permits_model("crm.lead"));
        assert!(cfg.permits_model("sale.order"));
        assert!(!cfg.permits_model("res.partner"));
    }

    // ── R5: `[odoo]` direction, pinned ───────────────────────────────────
    //
    // absent file text / malformed TOML / absent `[odoo]` / malformed
    // `[odoo]` / an all-default (vacuous) block ⇒ None ⇒ the agent inherits
    // the GLOBAL `config.toml [odoo]`. Never a partially-applied override:
    // half-applied ERP credentials are worse than none, because the agent
    // would connect as the wrong service account rather than failing loudly.

    #[test]
    fn default_direction_odoo_block_falls_back_to_global_on_anything_unusable() {
        for raw in [
            "",                                   // empty file
            "[agent]\nname = \"foo\"\n",          // no [odoo]
            "[odoo]\n",                           // vacuous block
            "odoo = 1\n",                         // wrong-typed section
            "[odoo]\nallowed_models = 42\n",      // malformed block
            "[odoo]\ncompany_ids = [\"one\"]\n",  // wrong element type
            "not toml [[[",                       // malformed file
        ] {
            assert!(
                AgentOdooConfig::from_agent_toml(raw).is_none(),
                "must fall back to global for {raw:?}"
            );
        }
    }

    #[test]
    fn default_direction_unrelated_sections_never_affect_the_odoo_block() {
        // The parse is section-isolated: unknown sections are ignored, so an
        // unrelated key (even a wrong-typed one, as long as the file is valid
        // TOML) cannot take the override down.
        let raw = "[agent]\nname = 42\n[whatever]\nx = [1, \"two\"]\n\
                   [odoo]\nprofile = \"alpha\"\n";
        let cfg = AgentOdooConfig::from_agent_toml(raw).expect("override survives");
        assert_eq!(cfg.profile.as_deref(), Some("alpha"));
    }

    #[test]
    fn from_agent_toml_returns_none_when_no_block() {
        let raw = "[agent]\nname = \"foo\"\n";
        assert!(AgentOdooConfig::from_agent_toml(raw).is_none());
    }

    #[test]
    fn from_agent_toml_parses_minimal_block() {
        let raw = "\
            [odoo]\n\
            profile = \"alpha\"\n\
            username = \"alpha_user\"\n\
        ";
        let cfg = AgentOdooConfig::from_agent_toml(raw).expect("present");
        assert_eq!(cfg.profile.as_deref(), Some("alpha"));
        assert_eq!(cfg.username.as_deref(), Some("alpha_user"));
        assert!(cfg.allowed_models.is_empty());
    }

    #[test]
    fn from_agent_toml_parses_full_block() {
        let raw = "\
            [odoo]\n\
            profile = \"alpha\"\n\
            username = \"alpha_user\"\n\
            allowed_models = [\"crm.lead\", \"sale.order\"]\n\
            allowed_actions = [\"read\", \"write:crm.lead\"]\n\
            company_ids = [1, 2]\n\
        ";
        let cfg = AgentOdooConfig::from_agent_toml(raw).expect("present");
        assert_eq!(cfg.allowed_models.len(), 2);
        assert_eq!(cfg.allowed_actions.len(), 2);
        assert_eq!(cfg.company_ids, vec![1, 2]);
    }

    #[test]
    fn from_agent_toml_returns_none_for_empty_block() {
        // Operator wrote `[odoo]` then nothing — should be treated as absent
        // so we don't pin a vacuous override.
        let raw = "[odoo]\n";
        assert!(AgentOdooConfig::from_agent_toml(raw).is_none());
    }

    #[test]
    fn from_agent_toml_returns_none_for_malformed_block() {
        // `allowed_models` should be a list of strings.
        let raw = "[odoo]\nallowed_models = 42\n";
        assert!(AgentOdooConfig::from_agent_toml(raw).is_none());
    }

    // ── url / db override (B1) ───────────────────────────────────────────

    fn global_cfg() -> OdooConfig {
        OdooConfig {
            url: "https://global.example.com".into(),
            db: "global_db".into(),
            username: "global_user".into(),
            ..OdooConfig::default()
        }
    }

    #[test]
    fn apply_to_overrides_url_and_db_over_global() {
        let over = AgentOdooConfig {
            url: Some("https://alpha.example.com".into()),
            db: Some("alpha_db".into()),
            ..Default::default()
        };
        let mut cfg = global_cfg();
        over.apply_to(&mut cfg).expect("valid override");
        assert_eq!(cfg.url, "https://alpha.example.com");
        assert_eq!(cfg.db, "alpha_db");
        assert_eq!(cfg.username, "global_user", "unset fields inherit");
    }

    #[test]
    fn apply_to_without_url_db_inherits_global() {
        let over = AgentOdooConfig { username: Some("u".into()), ..Default::default() };
        let mut cfg = global_cfg();
        over.apply_to(&mut cfg).unwrap();
        assert_eq!(cfg.url, "https://global.example.com");
        assert_eq!(cfg.db, "global_db");
        assert_eq!(cfg.username, "u");
    }

    #[test]
    fn apply_to_refuses_unsafe_url_and_leaves_config_untouched_on_url() {
        for bad in [
            "http://erp.example.com",
            "https://169.254.169.254/",
            "https://10.0.0.5",
            "https://user@erp.example.com",
            "file:///etc/passwd",
        ] {
            let over = AgentOdooConfig { url: Some(bad.into()), ..Default::default() };
            let mut cfg = global_cfg();
            assert!(over.apply_to(&mut cfg).is_err(), "{bad} must be refused");
            assert_eq!(cfg.url, "https://global.example.com");
        }
    }

    #[test]
    fn apply_to_refuses_bad_db_name() {
        let over = AgentOdooConfig { db: Some("a;drop".into()), ..Default::default() };
        assert!(over.apply_to(&mut global_cfg()).is_err());
    }

    #[test]
    fn url_db_alone_make_a_non_empty_override_and_parse() {
        let raw = "[odoo]\nurl = \"https://alpha.example.com\"\ndb = \"alpha_db\"\n";
        let cfg = AgentOdooConfig::from_agent_toml(raw).expect("url/db-only override survives");
        assert_eq!(cfg.url.as_deref(), Some("https://alpha.example.com"));
        assert_eq!(cfg.db.as_deref(), Some("alpha_db"));
    }

    #[test]
    fn from_table_matches_from_agent_toml() {
        // Test-vs-runtime parity: the RPC path parses a table, the runtime
        // parses text; both must yield the same merged config.
        let raw = "[odoo]\nurl = \"https://alpha.example.com\"\ndb = \"alpha_db\"\nusername = \"a\"\n";
        let table: toml::Table = raw.parse().unwrap();
        let (mut a, mut b) = (global_cfg(), global_cfg());
        AgentOdooConfig::from_table(&table).unwrap().unwrap().apply_to(&mut a).unwrap();
        AgentOdooConfig::parse_agent_toml(raw).unwrap().unwrap().apply_to(&mut b).unwrap();
        assert_eq!((a.url, a.db, a.username), (b.url, b.db, b.username));
    }

    #[test]
    fn strict_parse_absent_block_means_global() {
        for raw in ["", "[agent]\nname = \"x\"\n", "[odoo]\n"] {
            assert!(AgentOdooConfig::parse_agent_toml(raw).unwrap().is_none(), "{raw:?}");
        }
    }

    #[test]
    fn strict_parse_unreadable_block_is_refused_not_global() {
        for raw in [
            "[odoo]\nallowed_models = 42\n",
            "[odoo]\nurl = 5\n",
            "odoo = 1\n",
            "not toml [[[",
        ] {
            let err = AgentOdooConfig::parse_agent_toml(raw).unwrap_err();
            assert!(err.contains("Odoo 設定讀不到"), "{raw:?}: {err}");
        }
    }

    #[test]
    fn resolver_returns_none_for_unregistered_agent() {
        let resolver = OdooConfigResolver::new(OdooConfig::default());
        assert!(resolver.for_agent("ghost").is_none());
    }

    #[test]
    fn resolver_pool_key_uses_default_profile_when_unregistered() {
        let resolver = OdooConfigResolver::new(OdooConfig::default());
        assert_eq!(
            resolver.pool_key_for("agnes"),
            ("agnes".to_string(), "default".to_string())
        );
    }

    #[test]
    fn resolver_pool_key_uses_explicit_profile_when_set() {
        let mut resolver = OdooConfigResolver::new(OdooConfig::default());
        resolver.upsert_agent(
            "alpha-pm",
            AgentOdooConfig { profile: Some("alpha".into()), ..Default::default() },
        );
        resolver.upsert_agent(
            "beta-pm",
            AgentOdooConfig::default(), // override but no profile
        );
        assert_eq!(
            resolver.pool_key_for("alpha-pm"),
            ("alpha-pm".to_string(), "alpha".to_string())
        );
        assert_eq!(
            resolver.pool_key_for("beta-pm"),
            ("beta-pm".to_string(), "default".to_string())
        );
    }
}
