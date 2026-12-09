//! Preset binding publication authorization. Core holds the binding file lock
//! and authority coordinator; this permit holds SQLite authority until rename.
use std::{collections::BTreeSet, io, path::Path};
use duduclaw_core::preset::{BindingSavePermit, PresetBindingStore};
use super::{SavePermit, SaveRefusal, TierRefusal};

pub struct BindingPermit {
    permit: SavePermit,
    connection: rusqlite::Connection,
    epoch: duduclaw_auth::model_tier_epoch::AuthorityEpoch,
}
impl Drop for BindingPermit {
    fn drop(&mut self) { let _ = self.connection.execute_batch("ROLLBACK"); }
}
impl BindingSavePermit for BindingPermit {
    fn revalidate(&self) -> io::Result<()> {
        self.permit.revalidate().map_err(io::Error::other)?;
        let epoch = duduclaw_auth::model_tier_epoch::read(&self.connection)
            .map_err(|_| io::Error::other(SaveRefusal::new("preset", TierRefusal::AuthorityRecoveryRequired)))?;
        if epoch != self.epoch {
            return Err(io::Error::other(SaveRefusal::new("preset", TierRefusal::CapsUnreadable)));
        }
        Ok(())
    }
}

/// Called only under core's binding-file lock, before any publication. Check
/// each changed directory against the prospective store, including removals.
pub fn check(home: &Path, before: &PresetBindingStore, after: &PresetBindingStore) -> io::Result<BindingPermit> {
    let check = || -> Result<BindingPermit, SaveRefusal> {
        let connection = rusqlite::Connection::open_with_flags(home.join("users.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX)
            .map_err(|_| super::malformed("preset"))?;
        connection.execute_batch("BEGIN IMMEDIATE").map_err(|_| super::malformed("preset"))?;
        let epoch = duduclaw_auth::model_tier_epoch::read(&connection)
            .map_err(|_| SaveRefusal::new("preset", TierRefusal::AuthorityRecoveryRequired))?;
        let mut permit = BindingPermit { permit: SavePermit(Vec::new()), connection, epoch };
        let global = super::global_text(home)?;
        let agents: BTreeSet<_> = before.iter().chain(after.iter()).map(|(id, _)| id.as_str()).collect();
        for agent in agents {
            if before.get(agent) == after.get(agent) { continue; }
            if !duduclaw_core::is_valid_agent_id(agent) { return Err(super::malformed("preset")); }
            let text = std::fs::read_to_string(home.join("agents").join(agent).join("agent.toml"))
                .map_err(|_| super::malformed("preset"))?;
            let old = super::with_global_team(&super::effective_text_with_bindings(home, agent, &text, before)?, &global)?;
            let new = super::with_global_team(&super::effective_text_with_bindings(home, agent, &text, after)?, &global)?;
            let changed = super::changed_models(home, &old, &new)?;
            let borrowed: Vec<_> = changed.iter().map(|(field, model)| (field.as_str(), model.as_str())).collect();
            permit.permit.0.extend(super::check_save(home, agent, &borrowed)?.0);
        }
        Ok(permit)
    };
    let permit = check().map_err(io::Error::other)?;
    permit.revalidate()?;
    Ok(permit)
}
