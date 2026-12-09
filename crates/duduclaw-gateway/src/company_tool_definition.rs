//! Versioned company templates; ordinary reads never accept the legacy domain.
use std::path::Path;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use duduclaw_core::company_tools::{self, SourceKind, Unreadable};
use zeroize::Zeroizing;

const PREFIX: &str = "company-definition:v1:";
const MIGRATION: &str = "company_definition_aad_v1";
fn aad(server: &str, kind: SourceKind) -> Result<Vec<u8>, String> {
    if !company_tools::is_valid_server_name(server) || kind == SourceKind::Remote {
        return Err("invalid company template identity".into());
    }
    serde_json::to_vec(&("duduclaw/company-tool-definition", 1u32, server, kind.as_str()))
        .map_err(|_| "invalid company template identity".into())
}

pub(crate) fn seal(home: &Path, server: &str, kind: SourceKind, plain: &str) -> Result<String, String> {
    let cipher = crate::config_crypto::remote_mcp_crypto(home, true)?
        .encrypt_with_aad(plain.as_bytes(), &aad(server, kind)?).map_err(|_| "cannot encrypt company template")?;
    Ok(format!("{PREFIX}{}", STANDARD.encode(cipher)))
}

pub(crate) fn open(home: &Path, server: &str, kind: SourceKind, sealed: &str) -> Result<Zeroizing<String>, String> {
    let cipher = STANDARD.decode(sealed.strip_prefix(PREFIX).ok_or("company template migration required")?)
        .map_err(|_| "invalid company template ciphertext")?;
    let plain = crate::config_crypto::remote_mcp_crypto(home, false)?
        .decrypt_with_aad(&cipher, &aad(server, kind)?).map_err(|_| "company template authentication failed")?;
    String::from_utf8(plain).map(Zeroizing::new).map_err(|_| "invalid company template plaintext".into())
}

/// One explicit, transactional boot migration. Once marked, legacy ciphertext
/// is never upgraded again, including after an attempted on-disk downgrade.
pub(crate) fn migrate(home: &Path) -> Result<(), String> {
    company_tools::store::write(home, |writer| {
        let migrated = writer.meta(MIGRATION)?.is_some();
        for (server, kind, sealed) in writer.definition_templates()? {
            if sealed.starts_with(PREFIX) {
                open(home, &server, kind, &sealed).map_err(Unreadable)?;
                continue;
            }
            if migrated { return Err(Unreadable("legacy company template after migration".into())); }
            let plain = Zeroizing::new(crate::config_crypto::decrypt_value(&sealed, home)
                .ok_or_else(|| Unreadable("cannot migrate company template".into()))?);
            // Reject malformed old data before granting it the new domain.
            let value: serde_json::Value = serde_json::from_str(&plain)
                .map_err(|_| Unreadable("invalid legacy company template".into()))?;
            match kind {
                SourceKind::Stdio => {
                    serde_json::from_value::<duduclaw_agent::mcp_template::McpServerDef>(value)
                        .map_err(|_| Unreadable("invalid legacy stdio template".into()))?;
                },
                SourceKind::External if value.get("name").and_then(serde_json::Value::as_str) == Some(server.as_str()) => {},
                _ => return Err(Unreadable("invalid legacy company template kind".into())),
            }
            let sealed = seal(home, &server, kind, &plain).map_err(Unreadable)?;
            writer.set_meta(&format!("definition:{server}"), &sealed)?;
        }
        writer.set_meta(MIGRATION, "1")
    }).map_err(|_| "公司工具定義加密格式遷移失敗。".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn template_aad_rejects_server_kind_domain_and_version_changes() {
        let home = tempfile::tempdir().unwrap();
        let sealed = seal(home.path(), "one", SourceKind::Stdio, "secret").unwrap();
        assert_eq!(open(home.path(), "one", SourceKind::Stdio, &sealed).unwrap().as_str(), "secret");
        assert!(open(home.path(), "two", SourceKind::Stdio, &sealed).is_err());
        assert!(open(home.path(), "one", SourceKind::External, &sealed).is_err());
        assert!(open(home.path(), "one", SourceKind::Stdio, &sealed.replacen(":v1:", ":v2:", 1)).is_err());
        let old = crate::config_crypto::encrypt_value("secret", home.path()).unwrap();
        assert!(open(home.path(), "one", SourceKind::Stdio, &old).is_err());
        assert!(open(home.path(), "one", SourceKind::Stdio, &format!("{PREFIX}{old}")).is_err());
    }

    #[test]
    fn legacy_migration_is_atomic_idempotent_and_rejects_downgrades() {
        use company_tools::{ToolSource, AuthMode, DefaultPolicy, Origin, CompanyTools};
        let home = tempfile::tempdir().unwrap();
        let plain = r#"{"command":"vendor","args":[],"env":{"KEY":"secret"}}"#;
        let old = crate::config_crypto::encrypt_value(plain, home.path()).unwrap();
        company_tools::store::initialize(home.path(), |w| {
            for server in ["one", "two"] {
                w.upsert_source(&ToolSource { server:server.into(),kind:SourceKind::Stdio,display_name:None,
                    enabled:true,auth_mode:AuthMode::Company,default_policy:DefaultPolicy::AskAll,origin:Origin::Manual,
                    added_at:"2026-12-09T00:00:00Z".into(),updated_at:"2026-12-09T00:00:00Z".into(),
                    added_by:"admin".into(),updated_by:"admin".into() })?;
                w.set_meta(&format!("definition:{server}"), if server == "one" { &old } else { "corrupt" })?;
            }
            Ok(())
        }).unwrap();
        assert!(migrate(home.path()).is_err());
        assert_eq!(CompanyTools::load(home.path()).unwrap().meta("definition:one").unwrap().unwrap(), old);
        company_tools::store::write(home.path(), |w| w.set_meta("definition:two", &old)).unwrap();
        migrate(home.path()).unwrap();
        migrate(home.path()).unwrap();
        let registry = CompanyTools::load(home.path()).unwrap();
        let sealed = registry.meta("definition:one").unwrap().unwrap();
        assert_eq!(open(home.path(), "one", SourceKind::Stdio, &sealed).unwrap().as_str(), plain);
        assert!(open(home.path(), "two", SourceKind::Stdio, &sealed).is_err());
        drop(registry);
        company_tools::store::write(home.path(), |w| w.set_meta("definition:one", &old)).unwrap();
        assert!(migrate(home.path()).is_err());
    }
}
