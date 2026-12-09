//! License privacy settings, read afresh for each refresh or rebind request.

use std::path::Path;
use duduclaw_license::MigrationProof;

/// Missing keys in readable, valid TOML default on. Missing/unreadable files,
/// malformed TOML and wrong types never authorize sending hardware identifiers.
pub fn auto_binding_update(home: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(home.join("config.toml")) else { return false; };
    let Ok(config) = raw.parse::<toml::Table>() else { return false; };
    match config.get("license") {
        None => true,
        Some(toml::Value::Table(license)) => match license.get("auto_binding_update") {
            None => true,
            Some(toml::Value::Boolean(enabled)) => *enabled,
            Some(_) => false,
        },
        Some(_) => false,
    }
}

/// Only local evidence for the installed binding may accompany its proposal.
pub fn binding_proof(home: &Path, installed: &str, proposed: &str) -> Option<MigrationProof> {
    binding_proof_with(home, installed, proposed, duduclaw_license::migration_proof)
}

pub(crate) fn binding_proof_with(home: &Path, installed: &str, proposed: &str,
    lookup: impl FnOnce(&str) -> Option<MigrationProof>) -> Option<MigrationProof> {
    if !auto_binding_update(home) || installed == proposed { return None; }
    lookup(installed).filter(|proof| proof.matches_proposal(proposed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_key_true_bad_type_false() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("config.toml");
        assert!(!auto_binding_update(home.path()));
        for raw in ["", "[license]", "[license]\nauto_binding_update = true", "[license]\nother = 1"] {
            std::fs::write(&path, raw).unwrap();
            assert!(auto_binding_update(home.path()));
        }
        for raw in ["[license]\nauto_binding_update = false", "[license]\nauto_binding_update = 'true'",
            "[license]\nauto_binding_update = 1", "license = false", "license = []", "[broken"] {
            std::fs::write(&path, raw).unwrap();
            assert!(!auto_binding_update(home.path()));
            assert!(binding_proof_with(home.path(), "old", "new", |_| panic!("must not collect proof")).is_none());
        }
        std::fs::write(&path, [0xff]).unwrap();
        assert!(!auto_binding_update(home.path()));
        let directory = home.path().join("unreadable");
        std::fs::create_dir_all(directory.join("config.toml")).unwrap();
        assert!(!auto_binding_update(&directory));
    }
}
