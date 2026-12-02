//! RM-028: company confirmation defaults with strict employee overrides.
use std::{collections::BTreeMap, path::Path};
use serde::{Deserialize, Serialize};
use super::owner_confirm::Category;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ConfirmMode { Owner, Approver }

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct CategoryPolicy {
    pub(crate) mail_external: Option<ConfirmMode>,
    pub(crate) mail_internal: Option<ConfirmMode>,
    pub(crate) chat_on_behalf: Option<ConfirmMode>,
    pub(crate) odoo_message: Option<ConfirmMode>,
    pub(crate) external_api: Option<ConfirmMode>,
    pub(crate) delete: Option<ConfirmMode>,
    pub(crate) purchase: Option<ConfirmMode>,
}

impl CategoryPolicy {
    pub(crate) fn get(&self, category: Category) -> Option<ConfirmMode> {
        match category {
            Category::MailExternal => self.mail_external,
            Category::MailInternal => self.mail_internal,
            Category::ChatOnBehalf => self.chat_on_behalf,
            Category::OdooMessage => self.odoo_message,
            Category::ExternalApi => self.external_api,
            Category::Delete => self.delete,
            Category::Purchase => self.purchase,
            Category::DriveWrite => None,
        }
    }

    fn validate(&self) -> Result<(), ConfigError> {
        if [self.external_api, self.delete, self.purchase].contains(&Some(ConfirmMode::Owner)) {
            return Err(ConfigError("fixed categories require approver"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LoosenedAck {
    pub(crate) by: String,
    pub(crate) at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConfirmPolicy {
    pub(crate) company: CategoryPolicy,
    pub(crate) agents: BTreeMap<String, CategoryPolicy>,
    pub(crate) internal_domains: Vec<String>,
    pub(crate) loosened_ack: Option<LoosenedAck>,
    pub(crate) mail_enabled: bool,
    pub(crate) forbid_self_approval: bool,
}

impl ConfirmPolicy {
    pub(crate) fn closed() -> Self {
        Self { company: CategoryPolicy::default(), agents: BTreeMap::new(),
            internal_domains: Vec::new(), loosened_ack: None, mail_enabled: false,
            forbid_self_approval: true }
    }

    pub(crate) fn mode(&self, agent: &str, category: Category) -> ConfirmMode {
        if self.forbid_self_approval || matches!(category,
            Category::ExternalApi | Category::Delete | Category::Purchase | Category::DriveWrite)
            || (!self.mail_enabled && matches!(category, Category::MailExternal | Category::MailInternal)) {
            return ConfirmMode::Approver;
        }
        self.agents.get(agent).and_then(|policy| policy.get(category))
            .or_else(|| self.company.get(category)).unwrap_or(ConfirmMode::Approver)
    }
}

#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("{0}")]
pub(crate) struct ConfigError(&'static str);

// Do not flatten: deny_unknown_fields must also apply to the company table.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawPolicy {
    mail_external: Option<ConfirmMode>,
    mail_internal: Option<ConfirmMode>,
    chat_on_behalf: Option<ConfirmMode>,
    odoo_message: Option<ConfirmMode>,
    external_api: Option<ConfirmMode>,
    delete: Option<ConfirmMode>,
    purchase: Option<ConfirmMode>,
    internal_domains: Vec<String>,
    loosened_ack: Option<LoosenedAck>,
    agents: BTreeMap<String, CategoryPolicy>,
}

/// Missing keys use factory values; invalid data anywhere rejects the whole
/// table, including otherwise unused employee overrides.
pub(crate) fn parse(table: Option<&toml::Value>) -> Result<ConfirmPolicy, ConfigError> {
    let raw: RawPolicy = match table {
        None => RawPolicy::default(),
        Some(value) => value.clone().try_into()
            .map_err(|_| ConfigError("invalid confirm_policy keys, types or values"))?,
    };
    let company = CategoryPolicy {
        mail_external: Some(raw.mail_external.unwrap_or(ConfirmMode::Owner)),
        mail_internal: Some(raw.mail_internal.unwrap_or(ConfirmMode::Owner)),
        chat_on_behalf: Some(raw.chat_on_behalf.unwrap_or(ConfirmMode::Owner)),
        odoo_message: Some(raw.odoo_message.unwrap_or(ConfirmMode::Approver)),
        external_api: raw.external_api, delete: raw.delete, purchase: raw.purchase,
    };
    company.validate()?;
    for (agent, policy) in &raw.agents {
        if !duduclaw_core::is_valid_agent_id(agent) {
            return Err(ConfigError("invalid confirm_policy agent id"));
        }
        policy.validate()?;
    }
    for domain in &raw.internal_domains {
        if domain.len() > 253 || domain.is_empty() || domain.split('.').any(|label|
            label.is_empty() || label.len() > 63 || label.starts_with('-') || label.ends_with('-')
                || !label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')) {
            return Err(ConfigError("internal_domains must contain lowercase DNS domains"));
        }
    }
    if let Some(ack) = &raw.loosened_ack {
        if ack.by.trim().is_empty() || ack.by.chars().any(char::is_control)
            || chrono::DateTime::parse_from_rfc3339(&ack.at).is_err() {
            return Err(ConfigError("invalid confirm_policy loosened_ack"));
        }
    }
    Ok(ConfirmPolicy { company, agents: raw.agents, internal_domains: raw.internal_domains,
        loosened_ack: raw.loosened_ack, mail_enabled: true, forbid_self_approval: false })
}

fn section<'a>(root: &'a toml::Table, key: &str) -> Result<Option<&'a toml::Table>, ConfigError> {
    root.get(key).map(|value| value.as_table().ok_or(ConfigError("invalid policy section"))).transpose()
}

fn boolean(table: Option<&toml::Table>, key: &str, default: bool) -> Result<bool, ConfigError> {
    table.and_then(|table| table.get(key)).map(|value|
        value.as_bool().ok_or(ConfigError("invalid policy boolean"))).unwrap_or(Ok(default))
}

fn read(home: &Path) -> Result<ConfirmPolicy, ConfigError> {
    let path = home.join("config.toml");
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        // Only a truly absent file uses factory values, never a dangling link.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
            && std::fs::symlink_metadata(&path)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) => return parse(None),
        Err(_) => return Err(ConfigError("cannot read config.toml")),
    };
    let root: toml::Table = raw.parse().map_err(|_| ConfigError("cannot parse config.toml"))?;
    parse_root(&root)
}

pub(crate) fn parse_root(root: &toml::Table) -> Result<ConfirmPolicy, ConfigError> {
    let approval = section(root, "approval")?;
    let mut cfg = parse(approval.and_then(|table| table.get("confirm_policy")))?;
    cfg.forbid_self_approval = boolean(approval, "forbid_self_approval", false)?;
    cfg.mail_enabled = boolean(section(root, "security")?, "mail_requester_approval", true)?;
    Ok(cfg)
}

/// Absence uses factory defaults. Every read/parse/validation error closes the
/// complete policy, including legacy mail_requester owner eligibility.
pub(crate) fn load(home: &Path) -> ConfirmPolicy {
    read(home).unwrap_or_else(|_| ConfirmPolicy::closed())
}

const DEDICATED: &str = "請使用專用的確認方式設定操作。";

/// Reject nested and dotted patch paths, even unchanged echoes: this table is
/// exclusively written by the dedicated risk-acknowledging RPC.
pub(crate) fn refuse_generic_change(params: &serde_json::Value) -> Result<(), String> {
    fn visit<'a>(value: &'a serde_json::Value, path: Vec<&'a str>) -> Result<(), String> {
        if path.len() >= 2 && path[0] == "approval" && path[1] == "confirm_policy" {
            return Err(DEDICATED.into());
        }
        if path.is_empty() || path == ["approval"] {
            if let Some(fields) = value.as_object() {
                for (key, value) in fields {
                    let mut child = path.clone();
                    child.extend(key.split('.'));
                    visit(value, child)?;
                }
            }
        }
        Ok(())
    }
    visit(params, Vec::new())
}

/// Final-artifact guard for raw edits and generic whole-file writers. Identical
/// tables may round-trip while unrelated settings change.
pub(crate) fn refuse_subtable_change(before: &toml::Table, after: &toml::Table) -> Result<(), String> {
    let policy = |root: &toml::Table| -> Result<Option<toml::Value>, String> {
        Ok(section(root, "approval").map_err(|error| error.to_string())?
            .and_then(|approval| approval.get("confirm_policy")).cloned())
    };
    if policy(before)? != policy(after)? { return Err(DEDICATED.into()); }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use Category::*;

    const CATEGORIES: [Category; 7] = [MailExternal, MailInternal, ChatOnBehalf,
        OdooMessage, ExternalApi, Delete, Purchase];
    const KEYS: [&str; 7] = ["mail_external", "mail_internal", "chat_on_behalf",
        "odoo_message", "external_api", "delete", "purchase"];

    fn text(raw: &str) -> Result<ConfirmPolicy, ConfigError> {
        parse(Some(&raw.parse::<toml::Value>().unwrap()))
    }

    fn all_approver(cfg: &ConfirmPolicy) {
        for category in CATEGORIES {
            assert_eq!(cfg.mode("alice", category), ConfirmMode::Approver);
        }
    }

    #[test]
    fn each_key_and_value() {
        for (key, category) in KEYS.into_iter().zip(CATEGORIES) {
            assert_eq!(text(&format!("{key}='approver'")).unwrap().mode("alice", category), ConfirmMode::Approver);
            let owner = text(&format!("{key}='owner'"));
            if matches!(category, ExternalApi | Delete | Purchase) {
                assert!(owner.is_err());
            } else {
                assert_eq!(owner.unwrap().mode("alice", category), ConfirmMode::Owner);
            }
            for value in ["'owner'", "'approver'"] {
                let result = text(&format!("[agents.alice]\n{key}={value}"));
                if value == "'owner'" && matches!(category, ExternalApi | Delete | Purchase) {
                    assert!(result.is_err());
                } else {
                    assert_eq!(result.unwrap().mode("alice", category),
                        if value == "'owner'" { ConfirmMode::Owner } else { ConfirmMode::Approver });
                }
            }
            for value in ["'unknown'", "'Owner'", "true", "1", "[]", "{}"] {
                assert!(text(&format!("{key}={value}")).is_err(), "{key}={value}");
                assert!(text(&format!("[agents.alice]\n{key}={value}")).is_err());
            }
        }
    }

    #[test]
    fn fixed_categories_cannot_be_owner() {
        let cfg = parse(None).unwrap();
        for category in [MailExternal, MailInternal, ChatOnBehalf] {
            assert_eq!(cfg.mode("alice", category), ConfirmMode::Owner);
        }
        for category in [OdooMessage, ExternalApi, Delete, Purchase, DriveWrite] {
            assert_eq!(cfg.mode("alice", category), ConfirmMode::Approver);
        }
        for key in ["external_api", "delete", "purchase"] {
            assert!(text(&format!("{key}='owner'")).is_err());
            assert!(text(&format!("[agents.alice]\n{key}='owner'")).is_err());
        }
    }

    #[test]
    fn agent_override_applies() {
        let cfg = text("mail_external='approver'\n[agents.alice]\nmail_external='owner'\nchat_on_behalf='approver'").unwrap();
        assert_eq!(cfg.mode("alice", MailExternal), ConfirmMode::Owner);
        assert_eq!(cfg.mode("bob", MailExternal), ConfirmMode::Approver);
        assert_eq!(cfg.mode("alice", ChatOnBehalf), ConfirmMode::Approver);
        assert_eq!(cfg.mode("bob", ChatOnBehalf), ConfirmMode::Owner);
        assert_eq!(cfg.mode("alice", MailInternal), ConfirmMode::Owner);
    }

    #[test]
    fn invalid_agent_id_rejected() {
        for id in ["", "../alice", "a.b", "中文", "a/b"] {
            assert!(text(&format!("[agents.\"{id}\"]\nmail_external='owner'")).is_err());
        }
        assert!(text("[agents.Agent_01]\nodoo_message='owner'").is_ok());
    }

    #[test]
    fn invalid_table_and_metadata_rejected() {
        for raw in ["unknown='owner'", "drive_write='owner'", "agents=[]",
            "[agents.alice]\nunknown='owner'", "[agents.alice]\ninternal_domains=[]",
            "internal_domains='example.com'", "internal_domains=[1]",
            "internal_domains=['EXAMPLE.com']", "internal_domains=['example.com.evil/']",
            "internal_domains=['']", "internal_domains=['.example.com']",
            "loosened_ack={by='',at='2026-12-02T00:00:00Z'}",
            "loosened_ack={by='admin',at='invalid'}", "loosened_ack={by='admin'}",
            "loosened_ack={by='admin',at='2026-12-02T00:00:00Z',extra=true}"] {
            assert!(text(raw).is_err(), "{raw}");
        }
        assert!(parse(Some(&toml::Value::Boolean(false))).is_err());
        let cfg = text("internal_domains=['example.com','mail.example.com']\nloosened_ack={by='admin',at='2026-12-02T00:00:00Z'}").unwrap();
        assert_eq!(cfg.internal_domains, ["example.com", "mail.example.com"]);
        assert_eq!(cfg.loosened_ack.unwrap().by, "admin");
    }

    #[test]
    fn unreadable_or_malformed_is_all_approver() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("config.toml");
        for raw in ["[broken", "approval=false", "security=false",
            "[approval]\nforbid_self_approval='false'",
            "[security]\nmail_requester_approval='true'",
            "[approval.confirm_policy]\nmail_external='owner'\nunknown='owner'",
            "[approval.confirm_policy]\nexternal_api='owner'",
            "[approval.confirm_policy]\n[approval.confirm_policy.agents.\"../alice\"]\nmail_internal='owner'",
            "[approval.confirm_policy]\n[approval.confirm_policy.agents.alice]\nmail_internal='wrong'"] {
            std::fs::write(&path, raw).unwrap();
            all_approver(&load(home.path()));
        }
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        all_approver(&load(home.path()));
    }

    #[test]
    fn absent_file_or_table_uses_factory_defaults() {
        let home = tempfile::tempdir().unwrap();
        for raw in [None, Some(""), Some("[approval]\nconfirm_policy={}")] {
            if let Some(raw) = raw {
                std::fs::write(home.path().join("config.toml"), raw).unwrap();
            }
            let cfg = load(home.path());
            assert!(cfg.mail_enabled);
            assert!(!cfg.forbid_self_approval);
            for category in CATEGORIES {
                let expected = if matches!(category, MailExternal | MailInternal | ChatOnBehalf) {
                    ConfirmMode::Owner
                } else { ConfirmMode::Approver };
                assert_eq!(cfg.mode("alice", category), expected, "{raw:?}/{category:?}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn dangling_config_symlink_is_all_approver() {
        let home = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(home.path().join("missing"), home.path().join("config.toml")).unwrap();
        all_approver(&load(home.path()));
    }

    #[test]
    fn legacy_mail_switch_and_self_approval_override_agents() {
        let home = tempfile::tempdir().unwrap();
        for (switch, all) in [("[security]\nmail_requester_approval=false", false),
            ("[approval]\nforbid_self_approval=true", true)] {
            std::fs::write(home.path().join("config.toml"), format!("{switch}\n[approval.confirm_policy.agents.alice]\nmail_external='owner'\nmail_internal='owner'")).unwrap();
            let cfg = load(home.path());
            assert_eq!(cfg.mode("alice", MailExternal), ConfirmMode::Approver);
            assert_eq!(cfg.mode("alice", MailInternal), ConfirmMode::Approver);
            if all { all_approver(&cfg); }
            else { assert_eq!(cfg.mode("alice", ChatOnBehalf), ConfirmMode::Owner); }
        }
    }

    #[test]
    fn generic_writers_cannot_supply_confirm_policy() {
        for params in [serde_json::json!({"approval.confirm_policy.mail_external":"owner"}),
            serde_json::json!({"approval":{"confirm_policy":{}}}),
            serde_json::json!({"approval.confirm_policy":null}),
            serde_json::json!({"approval":{"confirm_policy.agents.alice":{}}})] {
            assert!(refuse_generic_change(&params).is_err());
        }
        assert!(refuse_generic_change(&serde_json::json!({"approval":{"skill_ttl_days":8}})).is_ok());
    }
}
