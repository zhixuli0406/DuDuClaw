//! CLI scope parsing and argument-aware scope selection.
//! The shared vocabulary and tool table live in duduclaw-core.

use std::collections::HashSet;

use super::AuthError;
pub use duduclaw_core::mcp_tool_scope::{tool_requires_scope, Scope};

/// Map a single canonical scope wire string to its `Scope` variant. The
/// reverse of `Scope`'s `Display` impl above — kept immediately next to
/// `parse_scopes` so the two stay easy to eyeball together, and locked
/// bidirectionally against `duduclaw_core::mcp_scopes::MCP_SCOPE_STRINGS` (the
/// shared canonical list the gateway also reads) by the
/// `scope_enum_matches_canonical_list` test below.
fn scope_from_str(s: &str) -> Option<Scope> {
    Some(match s {
        "memory:read" => Scope::MemoryRead,
        "memory:write" => Scope::MemoryWrite,
        "wiki:read" => Scope::WikiRead,
        "wiki:write" => Scope::WikiWrite,
        "messaging:send" => Scope::MessagingSend,
        "messaging:read" => Scope::MessagingRead,
        "identity:read" => Scope::IdentityRead,
        "odoo:read" => Scope::OdooRead,
        "odoo:write" => Scope::OdooWrite,
        "odoo:execute" => Scope::OdooExecute,
        "google:read" => Scope::GoogleRead,
        "google:write" => Scope::GoogleWrite,
        "notion:read" => Scope::NotionRead,
        "notion:write" => Scope::NotionWrite,
        "github:read" => Scope::GithubRead,
        "github:write" => Scope::GithubWrite,
        "fork:execute" => Scope::ForkExecute,
        "os:native" => Scope::OsNative,
        "skill:execute" => Scope::SkillExecute,
        "mail:read" => Scope::MailRead,
        "mail:send" => Scope::MailSend,
        "db:read" => Scope::DbRead,
        "files:read" => Scope::FilesRead,
        "team:handoff" => Scope::TeamHandoff,
        "recording" => Scope::Recording,
        "discovery:execute" => Scope::DiscoveryExecute,
        "knowledge:read" => Scope::KnowledgeRead,
        "knowledge:write" => Scope::KnowledgeWrite,
        "tasks:read" => Scope::TasksRead,
        "agents:status" => Scope::AgentsStatus,
        "admin" => Scope::Admin,
        _ => return None,
    })
}

/// Parse a comma-separated scope string into a HashSet<Scope>.
/// e.g. "memory:read,wiki:write" → {MemoryRead, WikiWrite}
pub fn parse_scopes(s: &str) -> Result<HashSet<Scope>, AuthError> {
    if s.trim().is_empty() {
        return Ok(HashSet::new());
    }

    let mut result = HashSet::new();
    for part in s.split(',') {
        let part = part.trim();
        match scope_from_str(part) {
            Some(scope) => {
                result.insert(scope);
            }
            None => return Err(AuthError::InvalidScope(part.to_string())),
        }
    }
    Ok(result)
}

/// Argument-aware create scope; ordinary tasks retain their Admin contract.
pub fn tool_requires_scope_for_args(tool: &str, args: &serde_json::Value) -> Option<Scope> {
    if tool == "tasks_create"
        && args
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("discovery"))
    {
        Some(Scope::DiscoveryExecute)
    } else {
        tool_requires_scope(tool)
    }
}
