//! Strict model-tier parsing and one-time price-table defaults.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use duduclaw_llm::ModelRegistry;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TierLevel {
    pub id: String,
    pub label: String,
}

/// Constructed only by validated parsing or seeding; ranks are zero-based.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelTierConfig {
    levels: Vec<TierLevel>,
    assign: BTreeMap<String, String>,
    #[serde(skip)]
    seeded: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredConfig {
    levels: Vec<TierLevel>,
    assign: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TierConfigUnreadable;

impl std::fmt::Display for TierConfigUnreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("model_tier_config_unreadable")
    }
}
impl std::error::Error for TierConfigUnreadable {}

impl ModelTierConfig {
    pub fn new(levels: Vec<TierLevel>, assign: BTreeMap<String, String>) -> Result<Self, TierConfigUnreadable> {
        let mut ids = BTreeSet::new();
        if !(1..=6).contains(&levels.len()) || levels.iter().any(|level| {
            level.id.is_empty() || level.id.len() > 32
                || !level.id.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-')
                || !ids.insert(level.id.as_str())
                || level.label.trim().is_empty() || level.label.chars().any(char::is_control)
        }) {
            return Err(TierConfigUnreadable);
        }
        if assign.iter().any(|(model, level)| model.trim().is_empty()
            || model != model.trim() || model.chars().any(char::is_control) || !ids.contains(level.as_str())) {
            return Err(TierConfigUnreadable);
        }
        Ok(Self { levels, assign, seeded: false })
    }

    pub fn levels(&self) -> &[TierLevel] { &self.levels }
    pub fn assignments(&self) -> &BTreeMap<String, String> { &self.assign }
    pub fn seeded(&self) -> bool { self.seeded }
    pub fn level_index(&self, id: &str) -> Option<usize> {
        self.levels.iter().position(|level| level.id == id)
    }

    pub fn effective_level(&self, model: &str) -> usize {
        // Only an actual local runtime id is exempt; provider/local:* is not local.
        if model.strip_prefix("local:").is_some() { return 0; }
        let unwrapped = model.strip_prefix("compat:").unwrap_or(model);
        let bare = unwrapped.split_once('/').map_or(unwrapped, |(_, id)| id);
        // An explicit qualified assignment takes precedence over the bare fallback.
        [model, unwrapped, bare].into_iter()
            .find_map(|id| self.assign.get(id))
            .and_then(|id| self.level_index(id))
            .unwrap_or(self.levels.len() - 1)
    }

    pub fn read(home: &Path) -> Result<Self, TierConfigUnreadable> {
        let raw = std::fs::read_to_string(home.join("config.toml")).map_err(|_| TierConfigUnreadable)?;
        Self::from_config_text(home, &raw)
    }

    pub fn from_config_text(home: &Path, raw: &str) -> Result<Self, TierConfigUnreadable> {
        let table: toml::Table = raw.parse().map_err(|_| TierConfigUnreadable)?;
        match table.get("model_tiers") {
            Some(section) => Self::from_section(section),
            None => Self::seed(home),
        }
    }

    pub fn from_section(section: &toml::Value) -> Result<Self, TierConfigUnreadable> {
        let stored: StoredConfig = section.clone().try_into().map_err(|_| TierConfigUnreadable)?;
        Self::new(stored.levels, stored.assign)
    }

    fn seed(home: &Path) -> Result<Self, TierConfigUnreadable> {
        let mut registry = ModelRegistry::vendored();
        // Do not use load_override's exists() shortcut: inaccessible files must fail closed.
        match std::fs::read_to_string(home.join("models.toml")) {
            Ok(raw) => { registry.merge_toml_str(&raw).map_err(|_| TierConfigUnreadable)?; }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(TierConfigUnreadable),
        }
        Self::seed_from_registry(&registry)
    }

    fn seed_from_registry(registry: &ModelRegistry) -> Result<Self, TierConfigUnreadable> {
        let mut assign = BTreeMap::new();
        for model in registry.models() {
            let tier = match model.output_mc {
                0..=500_000 => "basic",
                500_001..=2_000_000 => "standard",
                _ => "advanced",
            };
            assign.insert(model.qualified_id(), tier.to_owned());
            // Match the registry's first-provider-wins bare-id lookup.
            assign.entry(model.id.clone()).or_insert_with(|| tier.to_owned());
        }
        if assign.is_empty() { return Err(TierConfigUnreadable); }
        let levels = [("basic", "基本"), ("standard", "標準"), ("advanced", "進階")]
            .into_iter().map(|(id, label)| TierLevel { id: id.into(), label: label.into() }).collect();
        let mut config = Self::new(levels, assign)?;
        config.seeded = true;
        Ok(config)
    }

    pub fn to_section(&self) -> Result<toml::Value, TierConfigUnreadable> {
        toml::Value::try_from(self).map_err(|_| TierConfigUnreadable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults() -> ModelTierConfig {
        ModelTierConfig::seed_from_registry(&ModelRegistry::vendored()).unwrap()
    }

    #[test]
    fn seed_uses_output_price_thresholds() {
        let mut registry = ModelRegistry::empty();
        for (id, price) in [("zero", 0), ("basic", 500_000), ("standard_low", 500_001),
            ("standard", 2_000_000), ("advanced", 2_000_001)] {
            registry.merge_toml_str(&format!("[[models]]\nid='{id}'\nprovider='test'\ncontext_window=1\nmax_output_tokens=1\ninput_mc=99999999\noutput_mc={price}\n")).unwrap();
        }
        let config = ModelTierConfig::seed_from_registry(&registry).unwrap();
        for (id, rank) in [("zero", 0), ("basic", 0), ("standard_low", 1), ("standard", 1), ("advanced", 2)] {
            assert_eq!(config.effective_level(id), rank, "{id}");
        }
    }

    #[test]
    fn unknown_model_is_highest() {
        assert_eq!(defaults().effective_level("new-vendor/new-model"), 2);
    }

    #[test]
    fn local_model_is_lowest() {
        let mut config = defaults();
        config.assign.insert("local:large".into(), "advanced".into());
        assert_eq!(config.effective_level("local:large"), 0);
        assert_eq!(config.effective_level("provider/local:large"), 2);
    }

    #[test]
    fn prefix_stripped_lookup() {
        let mut config = defaults();
        config.assign = BTreeMap::from([("custom".into(), "basic".into()),
            ("other/custom".into(), "advanced".into())]);
        for id in ["custom", "vendor/custom", "compat:custom", "compat:vendor/custom"] {
            assert_eq!(config.effective_level(id), 0, "{id}");
        }
        assert_eq!(config.effective_level("compat:other/custom"), 2);
    }

    #[test]
    fn set_rejects_duplicate_ids() {
        let config = defaults();
        assert!(ModelTierConfig::new(vec![config.levels[0].clone(); 2], BTreeMap::new()).is_err());
    }

    #[test]
    fn set_rejects_dangling_assign() {
        assert!(ModelTierConfig::new(defaults().levels, BTreeMap::from([("m".into(), "missing".into())])).is_err());
    }

    #[test]
    fn malformed_section_is_unreadable() {
        let home = tempfile::tempdir().unwrap();
        for raw in ["[", "model_tiers = false", "[model_tiers]", "[model_tiers]\nlevels=[]\nassign={}",
            "[model_tiers]\nlevels=[{id='basic',label='基本'}]\nassign={m='unknown'}",
            "[model_tiers]\nlevels=[{id='basic',label='基本'}]\nassign={}\ntypo=true"] {
            assert_eq!(ModelTierConfig::from_config_text(home.path(), raw), Err(TierConfigUnreadable), "{raw}");
        }
        assert_eq!(ModelTierConfig::read(home.path()), Err(TierConfigUnreadable));
    }

    #[test]
    fn seed_override_and_saved_config_are_independent() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("models.toml"), "[[models]]\nid='claude-haiku-4-5'\nprovider='anthropic'\ncontext_window=1\nmax_output_tokens=1\ninput_mc=0\noutput_mc=3000000").unwrap();
        let seeded = ModelTierConfig::from_config_text(home.path(), "").unwrap();
        assert_eq!(seeded.effective_level("claude-haiku-4-5"), 2);
        let saved = toml::Table::from_iter([("model_tiers".into(), seeded.to_section().unwrap())]);
        std::fs::write(home.path().join("models.toml"), "broken [").unwrap();
        assert!(ModelTierConfig::from_config_text(home.path(), "").is_err());
        let saved = ModelTierConfig::from_config_text(home.path(), &toml::to_string(&saved).unwrap()).unwrap();
        assert!(!saved.seeded());
        assert_eq!(saved.effective_level("claude-haiku-4-5"), 2);
    }
}
