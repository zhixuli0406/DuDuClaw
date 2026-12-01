//! Canonical MCP scope wire strings and grantable subsets shared by CLI and gateway.
//! The scope enum and tool table live in [`crate::mcp_tool_scope`]; CLI's
//! `scope_enum_matches_canonical_list` test pins the enum, Display and parser
//! bidirectionally against this list.

/// All valid MCP scope wire strings, in the same order as the `Scope` enum
/// variants they mirror.
pub const MCP_SCOPE_STRINGS: &[&str] = &[
    "memory:read",
    "memory:write",
    "wiki:read",
    "wiki:write",
    "messaging:send",
    "messaging:read",
    "identity:read",
    "odoo:read",
    "odoo:write",
    "odoo:execute",
    "google:read",
    "google:write",
    "notion:read",
    "notion:write",
    "github:read",
    "github:write",
    "fork:execute",
    "os:native",
    "skill:execute",
    "recording",
    "mail:read",
    "mail:send",
    "db:read",
    "files:read",
    "team:handoff",
    "discovery:execute",
    "knowledge:read",
    "knowledge:write",
    "tasks:read",
    "agents:status",
    "admin",
];

/// The scopes an operator may grant to an EXTERNAL MCP key — the backend's
/// single source for them (RM-157). `duduclaw-cli`'s
/// `mcp_auth::EXTERNALLY_GRANTABLE_SCOPES` is derived from this list (its
/// `externally_grantable_scopes_derive_from_core` test pins the two), the
/// dashboard's `mcp_keys.list` returns it as `effective_scopes`, and
/// `mcp_keys.create` refuses any scope outside it. Credential-adjacent
/// connector scopes, execution-class scopes, the person registry and `admin`
/// are deliberately absent: external surfaces never reach them regardless of
/// what a key claims.
pub const EXTERNALLY_GRANTABLE_SCOPE_STRINGS: [&str; 5] =
    ["memory:read", "memory:write", "wiki:read", "wiki:write", "messaging:send"];

/// The scopes the v1.76 dedicated-employee Google lane honours on an
/// EXTERNAL key whose client is an AI employee
/// (`duduclaw-cli::mcp_auth::dedicated_google_tool_allowed`): on such a key
/// they take effect although they are not externally grantable.
pub const EMPLOYEE_GOOGLE_KEY_SCOPES: [&str; 2] = ["google:read", "google:write"];

/// The scopes a dashboard-issued per-agent key (an internal key whose client
/// id is one AI employee — RFC-21's per-agent keys and the v1.76 dedicated
/// Google key) may carry: exactly the scopes the v1.81 key picker offered,
/// minus `admin`. Nothing is added; the internal-only scopes the picker never
/// offered (`messaging:read`, `team:handoff`, `discovery:execute`,
/// `knowledge:*`) stay out, as does `admin` (RM-134 H3: a per-agent key acts
/// as that employee; it never carries the all-tools scope).
pub const EMPLOYEE_KEY_SCOPE_STRINGS: [&str; 23] = [
    "memory:read",
    "memory:write",
    "wiki:read",
    "wiki:write",
    "messaging:send",
    "identity:read",
    "odoo:read",
    "odoo:write",
    "odoo:execute",
    "google:read",
    "google:write",
    "notion:read",
    "notion:write",
    "github:read",
    "github:write",
    "fork:execute",
    "os:native",
    "skill:execute",
    "recording",
    "mail:read",
    "mail:send",
    "db:read",
    "files:read",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grantable_lists_are_known_scopes() {
        for s in EXTERNALLY_GRANTABLE_SCOPE_STRINGS
            .iter()
            .chain(EMPLOYEE_GOOGLE_KEY_SCOPES.iter())
            .chain(EMPLOYEE_KEY_SCOPE_STRINGS.iter())
        {
            assert!(MCP_SCOPE_STRINGS.contains(s), "{s}");
        }
        assert!(!EXTERNALLY_GRANTABLE_SCOPE_STRINGS.contains(&"admin"));
        assert!(!EMPLOYEE_KEY_SCOPE_STRINGS.contains(&"admin"));
        for s in EXTERNALLY_GRANTABLE_SCOPE_STRINGS.iter().chain(EMPLOYEE_GOOGLE_KEY_SCOPES.iter()) {
            assert!(EMPLOYEE_KEY_SCOPE_STRINGS.contains(s), "{s}");
        }
    }

    #[test]
    fn scope_list_has_no_duplicates() {
        let mut seen = std::collections::HashSet::new();
        for s in MCP_SCOPE_STRINGS {
            assert!(seen.insert(*s), "duplicate scope string: {s}");
        }
    }

    /// Pinned count. A deliberate scope addition/removal must update this
    /// alongside the bidirectional test in `duduclaw-cli/src/mcp_auth/tests/scope_table.rs` —
    /// two independent trip-wires on the same drift.
    #[test]
    fn scope_list_has_31_entries() {
        assert_eq!(MCP_SCOPE_STRINGS.len(), 31);
    }

    #[test]
    fn every_entry_is_lowercase_ascii_and_non_empty() {
        for s in MCP_SCOPE_STRINGS {
            assert!(!s.is_empty());
            assert!(
                s.chars().all(|c| c.is_ascii_lowercase() || c == ':'),
                "unexpected char in scope string: {s}"
            );
        }
    }
}

/// Scopes available to credentials bound to a member, never to unbound external keys.
pub const PERSON_KEY_MCP_SCOPE_STRINGS: &[&str] = &[
    "tasks:read", "agents:status", "odoo:read", "odoo:write",
];
