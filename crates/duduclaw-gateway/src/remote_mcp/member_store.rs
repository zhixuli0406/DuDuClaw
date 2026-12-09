//! Per-person OAuth grants, keyed by (dashboard user id, server), never agent.
//! Gateway-only storage API: callers must establish identity/consent before
//! reading. This module has no company-token or legacy-store fallback/cache.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;
use super::{scoped_store, store::{ConnStatus, now_rfc3339}};

pub const STORE_FILE: &str = "member_servers.json";

/// Token buffers (including partially deserialized fields) wipe on drop.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemberSecrets {
    pub access_token: Zeroizing<String>,
    pub refresh_token: Option<Zeroizing<String>>,
    pub scope: Option<Zeroizing<String>>,
}

impl std::fmt::Debug for MemberSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MemberSecrets { <redacted> }")
    }
}

impl MemberSecrets {
    pub(super) fn validate(&self) -> Result<(), String> {
        if self.access_token.trim().is_empty()
            || self.refresh_token.as_ref().is_some_and(|s| s.trim().is_empty()) {
            return Err("empty remote MCP OAuth token".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemberServerRecord {
    pub user_id: String,
    pub server: String,
    pub status: ConnStatus,
    pub created_at: String,
    pub updated_at: String,
    pub access_expires_at: Option<i64>,
    pub has_refresh_token: bool,
    pub secret_enc: String,
}

impl MemberServerRecord {
    /// A connected record; `upsert` derives the refresh-token flag and seals it.
    pub fn new(user_id: &str, server: &str, access_expires_at: Option<i64>) -> Self {
        Self {
            user_id: user_id.into(), server: server.into(), status: ConnStatus::Connected,
            created_at: now_rfc3339(), updated_at: now_rfc3339(), access_expires_at,
            has_refresh_token: false, secret_enc: String::new(),
        }
    }

    fn validate(&self) -> Result<(), String> {
        validate_ids(&self.user_id, &self.server)?;
        scoped_store::validate_time(&self.created_at)?;
        scoped_store::validate_time(&self.updated_at)
    }

    fn aad(&self) -> Result<Vec<u8>, String> {
        // JSON tuple boundaries are unambiguous even when ids contain separators.
        // Status/expiry are authenticated too: editing metadata cannot reactivate
        // a revoked/expired credential. No AAD-less ciphertext is accepted.
        serde_json::to_vec(&(
            "duduclaw/remote-mcp/member/v1", &self.user_id, &self.server,
            self.status, &self.created_at, &self.updated_at,
            self.access_expires_at, self.has_refresh_token,
        )).map_err(|_| "cannot bind remote MCP member record".into())
    }
}

pub fn validate_ids(user_id: &str, server: &str) -> Result<(), String> {
    if duduclaw_core::human_principal::HumanPrincipal::user(user_id).is_none() {
        return Err("invalid remote MCP member id".into());
    }
    scoped_store::validate_server(server)
}

pub fn store_path(home: &Path) -> PathBuf { scoped_store::path(home, STORE_FILE) }

fn validate_records(records: &[MemberServerRecord]) -> Result<(), String> {
    let mut keys = BTreeSet::new();
    for record in records {
        record.validate()?;
        if record.secret_enc.is_empty() || !keys.insert((&record.user_id, &record.server)) {
            return Err("invalid or duplicate remote MCP member record".into());
        }
    }
    Ok(())
}

pub fn load_all(home: &Path) -> Result<Vec<MemberServerRecord>, String> {
    let records = scoped_store::read(home, STORE_FILE)?;
    validate_records(&records)?;
    Ok(records)
}

pub fn get(home: &Path, user_id: &str, server: &str) -> Result<Option<MemberServerRecord>, String> {
    validate_ids(user_id, server)?;
    Ok(load_all(home)?.into_iter().find(|r| r.user_id == user_id && r.server == server))
}

/// Insert on explicit connect, or replace on reconnect. Refresh callers must
/// use `update` so a concurrent disconnect cannot resurrect a removed record.
pub fn upsert(home: &Path, mut record: MemberServerRecord, secrets: &MemberSecrets) -> Result<(), String> {
    record.validate()?;
    secrets.validate()?;
    scoped_store::modify(home, STORE_FILE, |list: &mut Vec<MemberServerRecord>| {
        validate_records(list)?;
        super::member_credential::invalidate(home, Some(&record.user_id), &record.server);
        record.has_refresh_token = secrets.refresh_token.is_some();
        record.secret_enc = scoped_store::seal(home, &record.aad()?, secrets)?;
        list.retain(|r| !(r.user_id == record.user_id && r.server == record.server));
        list.push(record);
        list.sort_by(|a, b| (&a.user_id, &a.server).cmp(&(&b.user_id, &b.server)));
        Ok((true, ()))
    })
}

/// Authenticate the record, including its key. This low-level read also opens
/// needs_reauth records for local revocation; credential consumers use `load_connected`.
pub fn open(home: &Path, record: &MemberServerRecord) -> Result<MemberSecrets, String> {
    record.validate()?;
    let secrets: MemberSecrets = scoped_store::open(home, &record.aad()?, &record.secret_enc)?;
    secrets.validate()?;
    if record.has_refresh_token != secrets.refresh_token.is_some() {
        return Err("inconsistent remote MCP member record".into());
    }
    Ok(secrets)
}

pub fn load_connected(home: &Path, user_id: &str, server: &str) -> Result<(MemberServerRecord, MemberSecrets), String> {
    let record = get(home, user_id, server)?.ok_or("member has not connected this remote MCP server")?;
    if record.status != ConnStatus::Connected { return Err("member remote MCP connection requires sign-in".into()); }
    let secrets = open(home, &record)?;
    Ok((record, secrets))
}

/// Mutate and reseal the current row under the store lock. Identity is immutable.
/// P9 takes its separate refresh lock across the provider request and uses this
/// API to commit refreshed tokens only if the connection still exists.
/// Its closure must also compare the current token with the one refreshed,
/// so a disconnect followed by a new sign-in cannot accept an old refresh.
pub fn update(
    home: &Path, user_id: &str, server: &str,
    f: impl FnOnce(&mut MemberServerRecord, &mut MemberSecrets) -> Result<bool, String>,
) -> Result<bool, String> {
    validate_ids(user_id, server)?;
    scoped_store::modify(home, STORE_FILE, |list: &mut Vec<MemberServerRecord>| {
        validate_records(list)?;
        let Some(record) = list.iter_mut().find(|r| r.user_id == user_id && r.server == server) else {
            return Ok((false, false));
        };
        let mut secrets = open(home, record)?;
        if !f(record, &mut secrets)? { return Ok((false, false)); }
        if record.user_id != user_id || record.server != server {
            return Err("cannot change remote MCP member identity".into());
        }
        super::member_credential::invalidate(home, Some(user_id), server);
        record.updated_at = now_rfc3339();
        record.has_refresh_token = secrets.refresh_token.is_some();
        record.validate()?;
        secrets.validate()?;
        record.secret_enc = scoped_store::seal(home, &record.aad()?, &secrets)?;
        Ok((true, true))
    })
}

pub fn remove(home: &Path, user_id: &str, server: &str) -> Result<bool, String> {
    validate_ids(user_id, server)?;
    scoped_store::modify(home, STORE_FILE, |list: &mut Vec<MemberServerRecord>| {
        validate_records(list)?;
        super::member_credential::invalidate(home, Some(user_id), server);
        let before = list.len();
        list.retain(|r| !(r.user_id == user_id && r.server == server));
        let changed = list.len() != before;
        Ok((changed, changed))
    })
}

/// Delete all local grants for a company server, including needs_reauth rows.
/// Returned sealed rows may be used to prepare best-effort provider revocation.
pub fn remove_server(home: &Path, server: &str) -> Result<Vec<MemberServerRecord>, String> {
    scoped_store::validate_server(server)?;
    scoped_store::modify(home, STORE_FILE, |list: &mut Vec<MemberServerRecord>| {
        validate_records(list)?;
        super::member_credential::invalidate(home, None, server);
        let mut removed = Vec::new();
        list.retain(|r| {
            if r.server == server { removed.push(r.clone()); false } else { true }
        });
        Ok((!removed.is_empty(), removed))
    })
}

#[cfg(test)]
#[path = "member_store_tests.rs"]
mod tests;
