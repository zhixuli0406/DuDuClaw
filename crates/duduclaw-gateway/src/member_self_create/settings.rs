//! Read the effective policy from disk on every use; never use a startup cache.
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub enabled: bool,
    pub per_member_limit: u8,
    pub hourly_create_limit: u8,
    pub account_pool: Vec<String>,
    #[serde(skip_deserializing)]
    pub valid: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { enabled: false, per_member_limit: 1, hourly_create_limit: 3,
            account_pool: vec![], valid: true }
    }
}

impl Settings {
    pub fn invalid() -> Self { Self { valid: false, ..Self::default() } }

    pub fn from_table(table: &toml::Table) -> Self {
        let settings = match table.get("member_self_create") {
            None => Self::default(),
            Some(value) => match value.clone().try_into::<Self>() {
                Ok(settings) => settings,
                Err(_) => return Self::invalid(),
            },
        };
        // Deserialization skips `valid`; validity is derived, never trusted from disk.
        if !(1..=20).contains(&settings.per_member_limit)
            || !(1..=20).contains(&settings.hourly_create_limit)
            || !valid_pool(table, &settings.account_pool)
        { return Self::invalid(); }
        Self { valid: true, ..settings }
    }

    pub fn read(home: &Path) -> Self {
        match std::fs::read_to_string(home.join("config.toml"))
            .ok().and_then(|text| text.parse::<toml::Table>().ok()) {
            Some(table) => Self::from_table(&table),
            None => Self::invalid(),
        }
    }
}

fn valid_pool(table: &toml::Table, pool: &[String]) -> bool {
    if pool.is_empty() { return true; }
    let Some(accounts) = duduclaw_agent::account_rotator::account_entries(table) else { return false; };
    let ids: Option<Vec<_>> = accounts.iter()
        .map(|account| account.get("id").and_then(toml::Value::as_str)).collect();
    let Some(ids) = ids else { return false; };
    pool.iter().all(|id| !id.is_empty() && !id.chars().any(char::is_control) && ids.contains(&id.as_str()))
}

pub fn widens(before: &Settings, after: &Settings) -> bool {
    (!before.enabled && after.enabled)
        || after.per_member_limit > before.per_member_limit
        || after.hourly_create_limit > before.hourly_create_limit
        || (before.account_pool != after.account_pool && !before.account_pool.is_empty()
            && (after.account_pool.is_empty() || after.account_pool.iter().any(|id| !before.account_pool.contains(id))))
}
