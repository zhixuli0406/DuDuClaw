//! Definition fingerprints cover the resolved upstream definition that will
//! execute, before proxy/host credential injection. Never fingerprint a proxy.
//! Hash declared values/references, never host-injected runtime credentials.

use std::path::Path;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use hmac::{Hmac, Mac};
use zeroize::Zeroizing;
use super::{is_valid_server_name, nonempty, unreadable, Unreadable};

pub fn is_valid(fingerprint: &str) -> bool {
    fingerprint.len() == 64 && fingerprint.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn hash(value: Value) -> Result<String, Unreadable> {
    let digest = Sha256::digest(serde_json::to_vec(&value).map_err(unreadable)?);
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn optional_string<'a>(definition: &'a Value, key: &str) -> Result<Option<&'a str>, Unreadable> {
    definition.get(key).map(|value| value.as_str().filter(|s| nonempty(s))
        .ok_or_else(|| unreadable("invalid definition field"))).transpose()
}

fn args(definition: &Value) -> Result<Vec<String>, Unreadable> {
    match definition.get("args") {
        None => Ok(Vec::new()),
        Some(Value::Array(values)) => values.iter().map(|value| value.as_str()
            .filter(|s| !s.contains('\0')).map(str::to_owned)
            .ok_or_else(|| unreadable("invalid definition argument"))).collect(),
        Some(_) => Err(unreadable("invalid definition arguments")),
    }
}

fn value_identity(home: &Path, key: &mut Option<Zeroizing<Vec<u8>>>, value: &str) -> Result<Value, Unreadable> {
    if value.split_once("://").is_some_and(|(scheme, _)| matches!(scheme, "secret" | "env" | "oauth")) {
        return Ok(json!({"reference":value}));
    }
    // Treat every literal as potentially secret. Domain separation prevents
    // these tags from being reused as employee identity tokens.
    if key.is_none() {
        *key = Some(crate::identity_token::load_key(home).map(Zeroizing::new)
            .ok_or_else(|| unreadable("fingerprint key unavailable"))?);
    }
    let key = key.as_ref().ok_or_else(|| unreadable("fingerprint key unavailable"))?;
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_slice()).map_err(unreadable)?;
    mac.update(b"company-tools-literal-v1\0");
    mac.update(value.as_bytes());
    let tag: String = mac.finalize().into_bytes().iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(json!({"literal_hmac":tag}))
}

fn values(home: &Path, identity_key: &mut Option<Zeroizing<Vec<u8>>>, definition: &Value, field: &str) -> Result<std::collections::BTreeMap<String, Value>, Unreadable> {
    let mut values = std::collections::BTreeMap::new();
    if let Some(map) = definition.get(field) {
        for (key, value) in map.as_object().ok_or_else(|| unreadable("invalid definition map"))? {
            let value = value.as_str().filter(|v| !v.contains('\0'))
                .ok_or_else(|| unreadable("invalid definition value"))?;
            if !nonempty(key) || key.contains('=') { return Err(unreadable("invalid definition key")); }
            let key = if field == "headers" { key.to_ascii_lowercase() } else { key.clone() };
            if values.insert(key, value_identity(home, identity_key, value)?).is_some() {
                return Err(unreadable("duplicate definition header"));
            }
        }
    }
    Ok(values)
}

fn filter(definition: &Value, field: &str) -> Result<Vec<String>, Unreadable> {
    let mut list: Vec<String> = match definition.get(field) {
        None => Vec::new(),
        Some(Value::Array(items)) => items.iter().map(|v| v.as_str().filter(|s| nonempty(s))
            .map(str::to_owned).ok_or_else(|| unreadable("invalid tool filter"))).collect::<Result<_, _>>()?,
        Some(_) => return Err(unreadable("invalid tool filter")),
    };
    list.sort();
    list.dedup();
    Ok(list)
}

/// Resolve once at admission, fingerprint this canonical path, and pass the
/// same path to Command::current_dir. Relative cwd depends on the caller and
/// is never a valid pin.
pub fn canonical_cwd(definition: &Value) -> Result<Option<std::path::PathBuf>, Unreadable> {
    optional_string(definition, "cwd")?.map(|cwd| {
        let path = Path::new(cwd);
        if !path.is_absolute() { return Err(unreadable("cwd must be absolute")); }
        let path = path.canonicalize().map_err(unreadable)?;
        if !path.is_dir() { return Err(unreadable("cwd must be a directory")); }
        Ok(path)
    }).transpose()
}

/// Closed reason persisted by migration; never include a configured path.
pub const CWD_NEEDS_ADMIN_REVIEW: &str = "cwd_needs_admin_review";

/// A third-party cwd may access its owner's directory or a directory wholly
/// outside home. Path::starts_with compares components, after resolving links.
pub fn authorized_cwd(home: &Path, agent: &str, definition: &Value)
    -> Result<Option<std::path::PathBuf>, Unreadable>
{
    if !crate::is_valid_agent_id(agent) { return Err(unreadable(CWD_NEEDS_ADMIN_REVIEW)); }
    let cwd = canonical_cwd(definition).map_err(|_| unreadable(CWD_NEEDS_ADMIN_REVIEW))?;
    let Some(path) = &cwd else { return Ok(None); };
    let home = home.canonicalize().map_err(|_| unreadable(CWD_NEEDS_ADMIN_REVIEW))?;
    let owner = home.join("agents").join(agent);
    // Do not let a symlinked employee directory redefine ownership as Bob.
    if path.starts_with(&home) && (!path.starts_with(&owner)
        || owner.canonicalize().map_err(|_| unreadable(CWD_NEEDS_ADMIN_REVIEW))? != owner) {
        return Err(unreadable(CWD_NEEDS_ADMIN_REVIEW));
    }
    Ok(cwd)
}

/// Bare executable names use PATH. Only relative executable paths require a
/// cwd pin; arguments are opaque argv, not necessarily filesystem paths.
pub fn spawn_cwd(home: &Path, agent: &str, definition: &Value) -> Result<Option<std::path::PathBuf>, Unreadable> {
    let cwd = authorized_cwd(home, agent, definition)?;
    if cwd.is_some() { return Ok(cwd); }
    let command = optional_string(definition, "command")?.ok_or_else(|| unreadable("missing command"))?;
    let path = Path::new(command);
    let bare_name = matches!(path.components().next(), Some(std::path::Component::Normal(_)))
        && path.components().count() == 1 && !command.contains('/') && !command.contains('\\');
    if !path.is_absolute() && !bare_name {
        return Err(unreadable("relative command requires registered cwd"));
    }
    args(definition)?;
    Ok(None)
}

/// `self_exe` is trusted host context, never a value copied from the definition.
/// A bridge requires its actual stored endpoint as `remote_url`; this binds URL
/// changes as well as command changes. Full URLs are hashed, never returned or
/// logged (host-only hashing would miss port/path/query changes).
pub fn of_mcp(home: &Path, server: &str, definition: &Value, self_exe: &Path, remote_url: Option<&str>)
    -> Result<String, Unreadable>
{
    if !is_valid_server_name(server) || !definition.is_object() || definition.get("url").is_some()
        || definition.get("type").is_some_and(|v| v.as_str() != Some("stdio"))
    { return Err(unreadable("invalid MCP definition")); }
    let command = optional_string(definition, "command")?.ok_or_else(|| unreadable("missing command"))?;
    let args = args(definition)?;
    let mut identity_key = None;
    let env = values(home, &mut identity_key, definition, "env")?;
    let cwd = canonical_cwd(definition)?;
    if crate::mcp_proxy_rewrite::is_remote_bridge_invocation(command, &args, self_exe) {
        // Match the host-generated argv exactly. Only --agent differs between
        // employees; extra flags or a different --server must not disappear.
        if args.len() != 5 || args[1] != "--agent" || !crate::is_valid_agent_id(&args[2])
            || args[3] != "--server" || args[4] != server
        { return Err(unreadable("invalid remote bridge arguments")); }
        let url = remote_url.filter(|s| nonempty(s)).ok_or_else(|| unreadable("missing bridge endpoint"))?;
        return hash(json!({"kind":"remote", "command":format!("remote-bridge:{server}"),
            "args":[], "env":env, "cwd":cwd, "url":url}));
    }
    if remote_url.is_some() || args.first().is_some_and(|a| a == "mcp-proxy") {
        return Err(unreadable("expected upstream definition"));
    }
    hash(json!({"kind":"stdio", "command":command, "args":args, "env":env, "cwd":cwd}))
}

/// Accept the resolved external entry (presets must already have been expanded).
/// Exactly one of command/url identifies the transport. Hash the full endpoint
/// and ordered argv; JSON object/env insertion order is irrelevant.
pub fn of_external(home: &Path, server: &str, definition: &Value) -> Result<String, Unreadable> {
    let mut identity_key = None;
    if !is_valid_server_name(server) || !definition.is_object() || definition.get("preset").is_some() {
        return Err(unreadable("expected resolved external definition"));
    }
    let command = optional_string(definition, "command")?;
    let url = optional_string(definition, "url")?;
    let transport = match (command, url) {
        (Some(_), None) => "stdio",
        (None, Some(_)) => "http",
        _ => return Err(unreadable("ambiguous external transport")),
    };
    hash(json!({"kind":"external", "transport":transport, "command":command,
        "url":url, "args":args(definition)?, "env":values(home, &mut identity_key, definition, "env")?,
        "headers":values(home, &mut identity_key, definition, "headers")?,
        "bearer_token":optional_string(definition, "bearer_token")?.map(|v| value_identity(home, &mut identity_key, v)).transpose()?,
        "allowed_tools":filter(definition, "allowed_tools")?,
        "denied_tools":filter(definition, "denied_tools")?,
        "cwd":canonical_cwd(definition)?}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_identity_reuses_zeroizing_key_until_computation_ends() {
        let home = tempfile::tempdir().unwrap();
        crate::identity_token::ensure_key(home.path()).unwrap();
        let mut key = None;
        let first = value_identity(home.path(), &mut key, "literal").unwrap();
        std::fs::remove_file(crate::identity_token::identity_key_path(home.path())).unwrap();
        assert_eq!(value_identity(home.path(), &mut key, "literal").unwrap(), first);
        drop(key);
        assert!(value_identity(home.path(), &mut None, "literal").is_err());
    }
}
