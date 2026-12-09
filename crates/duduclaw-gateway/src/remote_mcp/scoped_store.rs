//! Shared persistence for the company/member stores. No legacy/plaintext fallback.

use std::path::{Path, PathBuf};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use zeroize::Zeroizing;

const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoreFile<R> {
    version: u32,
    servers: Vec<R>,
}

pub(super) fn path(home: &Path, name: &str) -> PathBuf {
    home.join(super::store::STORE_DIR).join(name)
}

// A dangling link is an error, not an empty store. Do not traverse a linked
// store directory or replace a linked record file on the write path either.
fn check_path(path: &Path, directory: bool) -> Result<bool, String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if (directory && meta.is_dir()) || (!directory && meta.is_file()) => Ok(true),
        Ok(_) => Err("remote MCP store path is not a regular file/directory".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err("remote MCP store path is unreadable".into()),
    }
}

pub(super) fn read<R: DeserializeOwned>(home: &Path, name: &str) -> Result<Vec<R>, String> {
    let path = path(home, name);
    check_path(path.parent().ok_or("invalid store path")?, true)?;
    if !check_path(&path, false)? { return Ok(Vec::new()); }
    // Also wipe malformed files: they might contain mistakenly pasted secrets.
    let bytes = Zeroizing::new(std::fs::read(&path).map_err(|_| "cannot read remote MCP store")?);
    let file: StoreFile<R> = serde_json::from_slice(&bytes)
        .map_err(|_| "invalid remote MCP store")?;
    if file.version != VERSION { return Err("unsupported remote MCP store version".into()); }
    Ok(file.servers)
}

/// Each closure validates the entire input before changing it. Removal does
/// not require a working key, so even undecryptable credentials can be revoked.
pub(super) fn modify<R: Serialize + DeserializeOwned, T>(
    home: &Path,
    name: &str,
    f: impl FnOnce(&mut Vec<R>) -> Result<(bool, T), String>,
) -> Result<T, String> {
    let path = path(home, name);
    let dir = path.parent().ok_or("invalid store path")?;
    if !check_path(dir, true)? {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(dir).map_err(|_| "cannot create remote MCP store directory")?;
    }
    check_path(dir, true)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|_| "cannot restrict remote MCP store directory")?;
    }
    let mut out = None;
    duduclaw_core::with_file_lock(&path, || {
        out = Some((|| {
            let mut records = read(home, name)?;
            let (changed, result) = f(&mut records)?;
            if changed {
                let bytes = Zeroizing::new(serde_json::to_vec_pretty(&StoreFile { version: VERSION, servers: records })
                    .map_err(|_| "cannot serialize remote MCP store")?);
                duduclaw_agent::mcp_template::write_mcp_config_atomic(&path, &bytes)?;
            }
            Ok(result)
        })());
        Ok(())
    }).map_err(|_| "cannot lock remote MCP store")?;
    out.ok_or("remote MCP store update did not run")?
}

pub(super) fn seal<T: Serialize>(home: &Path, aad: &[u8], secret: &T) -> Result<String, String> {
    // Serialize directly into a wiping buffer, including on a serialization error.
    let mut plain = Zeroizing::new(Vec::new());
    serde_json::to_writer(&mut *plain, secret).map_err(|_| "cannot serialize remote MCP secrets")?;
    let cipher = crate::config_crypto::remote_mcp_crypto(home, true)?
        .encrypt_with_aad(&plain, aad).map_err(|_| "cannot encrypt remote MCP secrets")?;
    Ok(STANDARD.encode(cipher))
}

pub(super) fn open<T: DeserializeOwned>(home: &Path, aad: &[u8], sealed: &str) -> Result<T, String> {
    let cipher = STANDARD.decode(sealed).map_err(|_| "invalid remote MCP ciphertext")?;
    let plain = Zeroizing::new(crate::config_crypto::remote_mcp_crypto(home, false)?
        .decrypt_with_aad(&cipher, aad).map_err(|_| "remote MCP secret authentication failed")?);
    serde_json::from_slice(&plain).map_err(|_| "invalid remote MCP secrets".into())
}

pub(super) fn validate_server(server: &str) -> Result<(), String> {
    if !duduclaw_core::company_tools::is_valid_server_name(server) {
        return Err("invalid remote MCP server name".into());
    }
    Ok(())
}

pub(super) fn validate_time(value: &str) -> Result<(), String> {
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|_| ()).map_err(|_| "invalid remote MCP timestamp".into())
}
