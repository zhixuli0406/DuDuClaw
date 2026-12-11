//! Save-time policy over the final artifact, shared by dashboard and MCP writers.
//! The actor is deliberately absent: even an Admin must honor member Owners.
use std::{collections::BTreeMap, path::Path};
pub mod bindings;
use super::{TierPermit, TierRefusal, TierSite};
use duduclaw_core::types::{Role, RuntimeType};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveRefusal {
    pub field: String,
    pub refusal: TierRefusal,
}
impl SaveRefusal {
    fn new(field: impl Into<String>, refusal: TierRefusal) -> Self { Self { field: field.into(), refusal } }
    pub fn payload(&self) -> serde_json::Value {
        let mut value = serde_json::json!({"code": self.refusal.code(), "field": self.field,
            "tier_refusal": self.encode(), "message": self.message("zh-TW"), "messages": {
                "zh-TW": self.message("zh-TW"), "en": self.message("en"), "ja-JP": self.message("ja-JP") }});
        if let TierRefusal::Exceeded { cap, level } = &self.refusal
            && super::disclosure::may_disclose(cap) {
            value["cap"] = serde_json::json!(cap);
            value["level"] = serde_json::json!(level);
        }
        if let Some(action) = self.refusal.recovery_action() { value["recovery_action"] = action.into(); }
        value
    }
    fn message(&self, language: &str) -> String {
        if matches!(&self.refusal, TierRefusal::ExceededRedacted)
            || matches!(&self.refusal, TierRefusal::Exceeded { cap, .. } if !super::disclosure::may_disclose(cap)) {
            return self.refusal.user_text(Some(language));
        }
        match (&self.refusal, language) {
            (TierRefusal::Exceeded { cap, level }, "en") => format!("Cannot save: this model exceeds the owner's permitted tier (limit: {}; model: {}). Choose an allowed model or ask an administrator to raise the owner's limit first.", cap.label, level.label),
            (TierRefusal::Exceeded { cap, level }, "ja-JP") => format!("保存できません。このモデルは所有者の利用可能な等級を超えています（上限：{}、モデル：{}）。範囲内のモデルを選ぶか、管理者に所有者の上限変更を依頼してください。", cap.label, level.label),
            (TierRefusal::Exceeded { cap, level }, _) => format!("無法儲存：模型超過擁有者可使用的等級（上限：{}，此模型：{}）。請改選範圍內的模型，或請管理員先調高擁有者的上限。", cap.label, level.label),
            (_, "en") => "Model tier authorization could not be verified. Nothing was saved. Please contact your administrator.".into(),
            (_, "ja-JP") => "モデル等級の権限を確認できないため、保存しませんでした。管理者に連絡してください。".into(),
            _ => "模型等級授權狀態無法確認，未儲存設定，請通知管理員。".into(),
        }
    }
    /// Preserve the closed refusal through existing String-based writer APIs.
    pub fn encode(&self) -> String {
        format!("model_tier_save:{}", serde_json::to_string(self).expect("serializable tier refusal"))
    }
    pub fn decode(message: &str) -> Option<Self> {
        serde_json::from_str(message.strip_prefix("model_tier_save:")?).ok()
    }
}
impl std::fmt::Display for SaveRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.encode()) }
}
impl std::error::Error for SaveRefusal {}

#[must_use = "revalidate immediately before publishing the checked artifact"]
pub struct SavePermit(Vec<(String, TierPermit)>);
impl SavePermit {
    pub fn revalidate(&self) -> Result<(), SaveRefusal> {
        for (field, permit) in &self.0 {
            permit.revalidate().map_err(|e| SaveRefusal::new(field, e))?;
        }
        Ok(())
    }
}

/// Typed publication boundary. Callers retain the checked artifact and its
/// file lock until this callback returns; a stale permit cannot publish it.
pub(crate) fn publish<T>(permit: &SavePermit, publication: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    permit.revalidate().map_err(|error| error.encode())?;
    publication()
}

/// Same gate core as dispatch, retaining the incarnation and generation until commit.
pub fn check_save(home: &Path, agent_id: &str, changed_models: &[(&str, &str)]) -> Result<SavePermit, SaveRefusal> {
    let mut permits = Vec::new();
    for (field, model) in changed_models {
        let permit = super::require(home, Some(agent_id), model, TierSite::Primary)
            .map_err(|e| SaveRefusal::new(*field, e))?;
        permits.push(((*field).to_owned(), permit));
    }
    let permit = SavePermit(permits);
    permit.revalidate()?;
    Ok(permit)
}

fn malformed(field: &str) -> SaveRefusal { SaveRefusal::new(field, TierRefusal::ConfigUnreadable) }
fn section<'a>(table: &'a toml::Table, key: &str) -> Result<Option<&'a toml::Table>, SaveRefusal> {
    table.get(key).map(|v| v.as_table().ok_or_else(|| malformed(key))).transpose()
}
fn string(table: Option<&toml::Table>, key: &str, field: &str) -> Result<Option<String>, SaveRefusal> {
    table.and_then(|t| t.get(key)).map(|v| v.as_str().map(str::trim).map(str::to_owned)
        .ok_or_else(|| malformed(field))).transpose()
}
fn strings(table: Option<&toml::Table>, key: &str, field: &str) -> Result<Vec<String>, SaveRefusal> {
    match table.and_then(|t| t.get(key)) {
        None => Ok(Vec::new()),
        Some(value) => value.as_array().ok_or_else(|| malformed(field))?.iter()
            .map(|v| v.as_str().map(str::trim).map(str::to_owned).ok_or_else(|| malformed(field))).collect(),
    }
}

/// Raw writes check explicit choices only. Defaults must be resolved after
/// preset/global inheritance, otherwise an absent raw key invents a model
/// that will never run and can incorrectly reject a permitted preset.
fn explicit_models(table: &toml::Table) -> Result<BTreeMap<String, String>, SaveRefusal> {
    let mut selected = BTreeMap::new();
    let model = section(table, "model")?;
    for key in ["preferred", "fallback", "standard", "utility"] {
        let field = format!("model.{key}");
        if let Some(value) = string(model, key, &field)?.filter(|s| !s.is_empty()) {
            selected.insert(field, value);
        }
    }
    for (i, value) in strings(model, "fallbacks", "model.fallbacks")?.into_iter().enumerate() {
        if !value.is_empty() { selected.insert(format!("model.fallbacks[{i}]"), value); }
    }
    if let Some(team) = section(table, "team")? {
        if let Some(roles) = section(team, "roles")? {
            for (role, spec) in roles {
                let field = format!("team.roles.{role}.model");
                let spec = spec.as_table().ok_or_else(|| malformed(&field))?;
                if let Some(value) = string(Some(spec), "model", &field)?.filter(|s| !s.is_empty()) {
                    selected.insert(field, value);
                }
            }
        }
    }
    Ok(selected)
}

/// Enumerate both explicit selectors and the models selected by defaults/fallbacks.
/// Do not use the lenient readers: malformed model fields are a refused save.
fn models(home: &Path, table: &toml::Table) -> Result<BTreeMap<String, String>, SaveRefusal> {
    let model = section(table, "model")?;
    let runtime = section(table, "runtime")?;
    let provider = string(runtime, "provider", "runtime.provider")?
        .map(|s| RuntimeType::parse(&s).ok_or_else(|| malformed("runtime.provider")))
        .transpose()?.unwrap_or_default();
    let preferred = string(model, "preferred", "model.preferred")?.filter(|s| !s.is_empty())
        .or_else(|| crate::runtime_config::default_preferred_model(provider)).unwrap_or_default();
    let mut result = BTreeMap::new();
    result.insert("model.preferred".into(), preferred.clone());
    let runnable = crate::runtime_config::runnable_model("save", &preferred, provider).into_owned();
    if runnable != preferred { result.insert("model.preferred.selected".into(), runnable.clone()); }
    let utility = string(model, "utility", "model.utility")?.filter(|s| !s.is_empty())
        .unwrap_or_else(|| if provider == RuntimeType::Claude {
            duduclaw_core::types::DEFAULT_UTILITY_MODEL.into()
        } else { preferred.clone() });
    let selected_utility = crate::runtime_config::runnable_model("save", &utility, provider).into_owned();
    if selected_utility != utility { result.insert("model.utility.selected".into(), selected_utility); }
    result.insert("model.utility".into(), utility);
    let mut fallback_models = Vec::new();
    for key in ["fallback", "standard"] {
        if let Some(value) = string(model, key, &format!("model.{key}"))?.filter(|s| !s.is_empty()) {
            if key == "fallback" { fallback_models.push(value.clone()); }
            result.insert(format!("model.{key}"), value);
        }
    }
    for (i, value) in strings(model, "fallbacks", "model.fallbacks")?.into_iter().enumerate() {
        if !value.is_empty() {
            fallback_models.push(value.clone());
            result.insert(format!("model.fallbacks[{i}]"), value);
        }
    }
    let mut engines = Vec::new();
    if let Some(value) = string(runtime, "fallback", "runtime.fallback")?.filter(|s| !s.is_empty()) {
        engines.push(("runtime.fallback".to_owned(), value));
    }
    for (i, value) in strings(runtime, "fallbacks", "runtime.fallbacks")?.into_iter().enumerate() {
        if !value.is_empty() { engines.push((format!("runtime.fallbacks[{i}]"), value)); }
    }
    // Save checks select the same discovered fallback models as dispatch.
    // As with load_cache(), unavailable/malformed discovery uses the catalog;
    // the selected model still passes the tier gate below.
    let discovered: Option<crate::runtime_models::RuntimeModelsCache> =
        std::fs::read_to_string(home.join("runtime_models.json")).ok()
            .and_then(|text| serde_json::from_str(&text).ok());
    for (field, engine) in engines {
        let engine = RuntimeType::parse(&engine).ok_or_else(|| malformed(&field))?;
        // Dispatch tries every matching explicit candidate, then the current/catalog model.
        for (i, raw) in fallback_models.iter().enumerate() {
            if let Some((selected, "agent_fallbacks")) = crate::failover::resolve_fallback_model(&engine, "", std::slice::from_ref(raw), discovered.as_ref()) {
                result.insert(format!("{field}.models[{i}]"), selected);
            }
        }
        if let Some((selected, _)) = crate::failover::resolve_fallback_model(&engine, &runnable, &[], discovered.as_ref()) {
            result.insert(format!("{field}.default"), selected);
        } else {
            // An opaque CLI choice is unknown, hence highest tier, never an exemption.
            result.insert(format!("{field}.default"), String::new());
        }
    }
    if let Some(team) = section(table, "team")? {
        if let Some(roles) = section(team, "roles")? {
            for (role, spec) in roles {
                let field = format!("team.roles.{role}.model");
                let spec = spec.as_table().ok_or_else(|| malformed(&field))?;
                let value = string(Some(spec), "model", &field)?.filter(|s| !s.is_empty());
                let engine = string(Some(spec), "runtime", &format!("team.roles.{role}.runtime"))?
                    .filter(|s| !s.is_empty()).map(|s| RuntimeType::parse(&s)
                        .ok_or_else(|| malformed(&field))).transpose()?;
                if let Some(value) = &value { result.insert(field.clone(), value.clone()); }
                if let Some(engine) = engine {
                    let role: Role = if role == "synthesizer" { Role::Utility }
                        else { role.parse().map_err(|_| malformed(&field))? };
                    let frozen = crate::team_composer::FrozenRole {
                        runtime: engine.as_str().into(), model: value.clone(), effort: None,
                        family: duduclaw_core::types::team_model_family(engine.spec(), value.as_deref()).into(),
                    };
                    let selected = value.or_else(|| crate::team_composer::matrix_prior_for_role(home, role, &frozen))
                        .unwrap_or_else(|| preferred.clone());
                    result.insert(format!("{field}.selected"),
                        crate::runtime_config::runnable_model("save", &selected, engine).into_owned());
                }
            }
        }
    }
    Ok(result)
}

fn changed_models(home: &Path, before: &str, after: &str) -> Result<Vec<(String, String)>, SaveRefusal> {
    let old: toml::Table = before.parse().map_err(|_| malformed("agent.toml"))?;
    let new: toml::Table = after.parse().map_err(|_| malformed("agent.toml"))?;
    // Unrelated edits must neither rewrite nor retroactively reject old model choices.
    if !before.is_empty() && ["model", "runtime", "team"].iter().all(|key| old.get(*key) == new.get(*key)) {
        return Ok(Vec::new());
    }
    let new_models = models(home, &new)?;
    let old_models = if before.is_empty() { BTreeMap::new() } else { models(home, &old)? };
    let selector = |table: &toml::Table, section: &str, key: &str| table.get(section).and_then(|v| v.get(key)).cloned();
    let reselect = ["provider", "fallback", "fallbacks"].iter()
        .any(|key| selector(&old, "runtime", key) != selector(&new, "runtime", key))
        || selector(&old, "team", "enabled") != selector(&new, "team", "enabled");
    Ok(new_models.into_iter().filter(|(field, model)| reselect || old_models.get(field) != Some(model)).collect())
}

fn effective_text(home: &Path, agent: &str, text: &str) -> Result<String, SaveRefusal> {
    let bindings = duduclaw_core::preset::load_bindings_checked(home).map_err(|_| malformed("preset"))?;
    effective_text_with_bindings(home, agent, text, &bindings)
}

fn effective_text_with_bindings(home: &Path, agent: &str, text: &str,
    bindings: &duduclaw_core::preset::PresetBindingStore) -> Result<String, SaveRefusal> {
    let table: toml::Table = text.parse().map_err(|_| malformed("agent.toml"))?;
    let (table, resolution) = duduclaw_core::preset::resolve_for_agent_with_bindings(home, agent, &table, &bindings);
    if matches!(resolution, duduclaw_core::preset::PresetResolution::Unresolved { .. }) {
        return Err(malformed("preset"));
    }
    toml::to_string(&table).map_err(|_| malformed("agent.toml"))
}

fn global_text(home: &Path) -> Result<String, SaveRefusal> {
    match std::fs::read_to_string(home.join("config.toml")) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(_) => Err(malformed("team")),
    }
}

fn with_global_team(text: &str, global: &str) -> Result<String, SaveRefusal> {
    let mut table: toml::Table = text.parse().map_err(|_| malformed("agent.toml"))?;
    let global: toml::Table = global.parse().map_err(|_| malformed("team"))?;
    if let Some(team) = section(&global, "team")? {
        let mut merged = team.clone();
        if let Some(own) = section(&table, "team")? {
            duduclaw_core::toml_merge::merge_toml(&mut merged, own);
        }
        table.insert("team".into(), toml::Value::Table(merged));
    }
    toml::to_string(&table).map_err(|_| malformed("agent.toml"))
}

pub fn check_text(home: &Path, agent_id: &str, before: &str, after: &str) -> Result<SavePermit, SaveRefusal> {
    let old: toml::Table = before.parse().map_err(|_| malformed("agent.toml"))?;
    let new: toml::Table = after.parse().map_err(|_| malformed("agent.toml"))?;
    if !before.is_empty() && ["model", "runtime", "team"].iter().all(|key| old.get(*key) == new.get(*key)) {
        return Ok(SavePermit(Vec::new()));
    }
    let explicit_old = explicit_models(&old)?;
    let mut changed: Vec<_> = explicit_models(&new)?.into_iter()
        .filter(|(field, model)| explicit_old.get(field) != Some(model)).collect();
    // A removed override can expose a different preset/global model even when
    // its raw fallback happens to equal the previous raw model.
    let global = global_text(home)?;
    let old = if before.is_empty() { String::new() }
        else { with_global_team(&effective_text(home, agent_id, before)?, &global)? };
    let new = with_global_team(&effective_text(home, agent_id, after)?, &global)?;
    changed.extend(changed_models(home, &old, &new)?);
    changed.sort();
    changed.dedup();
    let borrowed: Vec<_> = changed.iter().map(|(field, model)| (field.as_str(), model.as_str())).collect();
    check_save(home, agent_id, &borrowed)
}

/// Global team defaults can change an employee's effective model without an
/// agent.toml edit. Validate every affected employee, honoring local overrides.
pub(crate) fn check_global_text(home: &Path, before: &str, after: &str) -> Result<SavePermit, SaveRefusal> {
    let old: toml::Table = before.parse().map_err(|_| malformed("team"))?;
    let new: toml::Table = after.parse().map_err(|_| malformed("team"))?;
    if old.get("team") == new.get("team") { return Ok(SavePermit(Vec::new())); }
    let entries = match std::fs::read_dir(home.join("agents")) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(SavePermit(Vec::new())),
        Err(_) => return Err(malformed("team")),
    };
    let mut permits = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|_| malformed("team"))?;
        if !entry.file_type().map_err(|_| malformed("team"))?.is_dir() { continue; }
        let id = entry.file_name();
        let id = id.to_str().filter(|id| duduclaw_core::is_valid_agent_id(id))
            .ok_or_else(|| malformed("team"))?;
        let text = std::fs::read_to_string(entry.path().join("agent.toml")).map_err(|_| malformed("team"))?;
        let effective = effective_text(home, id, &text)?;
        let changed = changed_models(home, &with_global_team(&effective, before)?, &with_global_team(&effective, after)?)?;
        let borrowed: Vec<_> = changed.iter().map(|(field, model)| (field.as_str(), model.as_str())).collect();
        permits.extend(check_save(home, id, &borrowed)?.0);
    }
    let permit = SavePermit(permits);
    permit.revalidate()?;
    Ok(permit)
}

/// Creation checks the not-yet-bound Owner in the publication's IMMEDIATE users
/// transaction. This prevents a cap/binding change between validation and rename.
/// An administrator acting for a member gets exactly the member's ceiling.
pub(crate) fn check_create_in(home: &Path, conn: &rusqlite::Connection, agent: &str,
    owner: Option<&str>, text: &str) -> Result<(), SaveRefusal> {
    let field = "model.preferred";
    if conn.is_autocommit() || !duduclaw_core::is_valid_agent_id(agent) {
        return Err(SaveRefusal::new(field, TierRefusal::CapsUnreadable));
    }
    let epoch = duduclaw_auth::model_tier_epoch::read(conn)
        .map_err(|_| SaveRefusal::new(field, TierRefusal::AuthorityRecoveryRequired))?;
    let mut members = super::caps::read_in(conn, agent).map_err(|e| SaveRefusal::new(field, e))?.members;
    if let Some(owner) = owner {
        members.push(duduclaw_auth::model_tier_caps::member_model_caps(conn, owner)
            .map_err(|_| SaveRefusal::new(field, TierRefusal::CapsUnreadable))?);
    }
    let config = if members.iter().any(|m| m.user_cap.is_some() || m.department_cap.is_some()) {
        super::ModelTierConfig::read(home)
    } else { Err(super::TierConfigUnreadable) };
    let table: toml::Table = text.parse().map_err(|_| malformed("agent.toml"))?;
    let mut selected: Vec<_> = explicit_models(&table)?.into_iter().collect();
    let effective = with_global_team(&effective_text(home, agent, text)?, &global_text(home)?)?;
    selected.extend(changed_models(home, "", &effective)?);
    for (field, model) in selected {
        super::evaluate(Ok(&members), &model, config.as_ref().map_err(|_| super::TierConfigUnreadable))
            .map_err(|e| SaveRefusal::new(field, e))?;
    }
    if duduclaw_auth::model_tier_epoch::read(conn).ok().as_ref() != Some(&epoch) {
        return Err(SaveRefusal::new(field, TierRefusal::CapsUnreadable));
    }
    Ok(())
}

/// Ordinary creation has no pending binding but must still honor any existing Owners.
pub(crate) fn check_create(home: &Path, agent: &str, owner: Option<&str>, text: &str) -> Result<(), SaveRefusal> {
    if super::caps::database_missing(home).map_err(|e| SaveRefusal::new("model.preferred", e))? {
        // A pending Owner must still resolve to an existing member. Ordinary
        // personal-edition creation uses the same absence-aware save permits.
        if owner.is_some() || !duduclaw_core::is_valid_agent_id(agent) {
            return Err(SaveRefusal::new("model.preferred", TierRefusal::CapsUnreadable));
        }
        return check_text(home, agent, "", text)?.revalidate();
    }
    let conn = crate::review_evidence::audience::readonly_db(&home.join("users.db"))
        .map_err(|_| SaveRefusal::new("model.preferred", TierRefusal::CapsUnreadable))?;
    let tx = conn.unchecked_transaction().map_err(|_| SaveRefusal::new("model.preferred", TierRefusal::CapsUnreadable))?;
    let epoch = duduclaw_auth::model_tier_epoch::read(&tx)
        .map_err(|_| SaveRefusal::new("model.preferred", TierRefusal::AuthorityRecoveryRequired))?;
    check_create_in(home, &tx, agent, owner, text)?;
    if super::caps::epoch(home).map_err(|error| SaveRefusal::new("model.preferred", error))? != Some(epoch) {
        return Err(SaveRefusal::new("model.preferred", TierRefusal::CapsUnreadable));
    }
    Ok(())
}

/// A creation permit applies only to the exact staged artifact that will be
/// published. Re-read after awaits, before the final Owner transaction/rename.
pub(crate) fn staged_text(path: &Path, expected: &str) -> Result<String, SaveRefusal> {
    let text = std::fs::read_to_string(path).map_err(|_| malformed("agent.toml"))?;
    if text != expected { return Err(malformed("agent.toml")); }
    Ok(text)
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod parity_tests;
