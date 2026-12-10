//! MCP Bridge Adapter Framework — mount external third-party MCP servers.
//!
//! Rather than hand-writing a Rust connector for every SaaS (Plane, Chatwoot,
//! Invoice Ninja, Gmail, …), an agent can declare external MCP servers in its
//! `agent.toml` and DuDuClaw spawns them alongside the internal duduclaw MCP
//! server, exposing their tools to the agent's tool loop. This reuses the
//! existing `duduclaw_llm::{McpClient, ToolRegistry}` transport — the only new
//! pieces are this config reader, credential resolution, and a per-server tool
//! allow/deny filter ([`duduclaw_llm::ToolFilter`]).
//!
//! ## `agent.toml` schema
//!
//! ```toml
//! # stdio server (spawned child process):
//! [[mcp.external]]
//! name = "chatwoot"
//! command = "npx"
//! args = ["-y", "@chatwoot/mcp-server-chatwoot"]
//! enabled = true
//! # env values: plain literal; `env://VAR` to pull from the gateway process
//! # environment; or `secret://<backend>/<name>` to pull from the configured
//! # secret manager (vault / onepassword / infisical / local / env) at spawn
//! # time — keeps secrets out of both agent.toml and the process environment.
//! env = { CHATWOOT_BASE_URL = "https://app.chatwoot.com", CHATWOOT_API_TOKEN = "secret://vault/chatwoot_token" }
//! allowed_tools = ["chatwoot_list_conversations", "chatwoot_get_conversation"]  # allowlist (deny-by-default)
//! denied_tools  = []                                                            # always removed
//!
//! # Google's official Workspace MCP servers via a built-in preset (endpoint
//! # + `oauth://google` bearer are filled in automatically):
//! [[mcp.external]]
//! preset = "google:gmail"      # gmail|calendar|drive|docs|sheets|slides|chat
//! allowed_tools = ["search_threads", "get_thread", "create_draft"]
//!
//! # remote Streamable-HTTP server, spelled out (equivalent to the preset):
//! [[mcp.external]]
//! name = "gmail"
//! url = "https://gmailmcp.googleapis.com/mcp/v1"
//! # bearer_token: literal, `env://VAR`, `secret://<backend>/<name>`, or
//! # `oauth://google` (reuse the dashboard's connected Google account token,
//! # auto-refreshed). Sent as `Authorization: Bearer <token>`.
//! bearer_token = "oauth://google"
//! # optional extra request headers (values support env:// and secret://):
//! # headers = { X-Custom = "env://MY_HEADER_VALUE" }
//! allowed_tools = ["search_threads", "get_thread", "create_draft"]
//! ```
//!
//! ## Safety
//!
//! - A server with an unresolvable `env://`, `secret://` or `oauth://`
//!   credential is **skipped** (a server spawned/mounted without its token
//!   would misbehave) — fail-safe, logged.
//! - `allowed_tools` is deny-by-default: if set, only those tools are exposed.
//! - The internal duduclaw server always wins name collisions (it is client 0).
//! - Exactly one of `command` / `url` per entry; entries with both or neither
//!   are skipped loudly.

use std::path::Path;

use duduclaw_core::agent_toml::AgentTomlSections;
use duduclaw_core::lenient::Tri;
use duduclaw_llm::ToolFilter;

/// Bearer scheme that resolves to the dashboard's connected Google account
/// access token (auto-refreshed via the stored refresh token).
const OAUTH_GOOGLE_REF: &str = "oauth://google";

/// Google's official Workspace remote MCP endpoints, keyed by the short name
/// used in `preset = "google:<name>"`.
///
/// Verified 2026-07-30 two ways: a live `initialize` + `tools/list` probe of
/// every endpoint below, and Google's own
/// <https://developers.google.com/workspace/guides/configure-mcp-servers>.
/// Keeping the URLs here (instead of in each user's `agent.toml`) makes this
/// the single place to fix if Google renames an endpoint at GA.
///
/// Deliberately absent: **Forms** and **Tasks** have no official MCP server
/// (probed 404, and absent from Google's docs) — DuDuClaw serves those through
/// its own native `forms_*` / `tasks_*` MCP tools instead. `people` is absent
/// because it does not follow the `<svc>mcp.googleapis.com` pattern.
const GOOGLE_MCP_PRESETS: &[(&str, &str)] = &[
    ("gmail", "https://gmailmcp.googleapis.com/mcp/v1"),
    ("calendar", "https://calendarmcp.googleapis.com/mcp/v1"),
    ("drive", "https://drivemcp.googleapis.com/mcp/v1"),
    ("docs", "https://docsmcp.googleapis.com/mcp/v1"),
    ("sheets", "https://sheetsmcp.googleapis.com/mcp/v1"),
    ("slides", "https://slidesmcp.googleapis.com/mcp/v1"),
    ("chat", "https://chatmcp.googleapis.com/mcp/v1"),
];

/// Resolve `preset = "google:gmail"` to `(url, default_bearer)`. Unknown
/// namespace or service ⇒ `None` (caller skips the entry loudly rather than
/// mounting something unintended).
fn resolve_preset(preset: &str) -> Option<(String, String)> {
    let (ns, svc) = preset.split_once(':')?;
    match ns.trim() {
        "google" => GOOGLE_MCP_PRESETS
            .iter()
            .find(|(name, _)| *name == svc.trim())
            .map(|(_, url)| (url.to_string(), OAUTH_GOOGLE_REF.to_string())),
        _ => None,
    }
}

/// Every preset name a config may reference, for docs/diagnostics.
pub fn known_presets() -> Vec<String> {
    GOOGLE_MCP_PRESETS
        .iter()
        .map(|(name, _)| format!("google:{name}"))
        .collect()
}

/// One resolved external MCP server ready to spawn (stdio) or mount (http).
#[derive(Debug, Clone)]
pub struct ExternalMcpServer {
    pub name: String,
    /// stdio transport: the command to spawn. Empty when `url` is set.
    pub command: String,
    pub args: Vec<String>,
    /// Fully-resolved child environment (`env://` refs already pulled).
    pub env: Vec<(String, String)>,
    /// Streamable-HTTP transport: the remote endpoint. `None` for stdio.
    pub url: Option<String>,
    /// Raw bearer credential for HTTP (`env://` already resolved; `secret://`
    /// and `oauth://google` still verbatim until the async resolve pass).
    pub bearer_token: Option<String>,
    /// Extra HTTP request headers (same staged resolution as `env`).
    pub headers: Vec<(String, String)>,
    /// Per-server tool visibility filter.
    pub filter: ToolFilter,
    /// Original absolute spelling; no-follow handle admission happens at spawn.
    pub cwd: Option<std::path::PathBuf>,
    /// Declared credential identities, captured before env/secret/OAuth resolution.
    pub(crate) registration_definition: serde_json::Value,
    /// Host-only live authority; never parsed from server output or config.
    pub(crate) google_guard: Option<crate::google_identity::mcp_mount::GoogleMountGuard>,
    pub(crate) google_closed:
        Option<std::sync::Arc<crate::google_identity::mcp_mount::GoogleClosedMount>>,
    pub(crate) source_ordinal: usize,
}

impl ExternalMcpServer {
    /// Final HTTP header set for a mounted remote server: caller headers plus
    /// the bearer credential as `Authorization`. Call only after the async
    /// resolve pass (all refs resolved).
    pub fn http_headers(&self) -> Vec<(String, String)> {
        let mut out = self.headers.clone();
        if let Some(tok) = &self.bearer_token {
            out.push(("authorization".to_string(), format!("Bearer {tok}")));
        }
        out
    }
}

/// Resolve one env value: `env://VAR` → the gateway's env (None if unset),
/// anything else → itself. `secret://` values pass through here verbatim and
/// are resolved later by the async [`resolve_secret_refs`] pass (the secret
/// backend is async and needs the DuDuClaw home, neither available in this pure
/// sync parse).
fn resolve_env_value(raw: &str) -> Option<String> {
    if let Some(var) = raw.strip_prefix("env://") {
        match std::env::var(var) {
            Ok(v) if !v.is_empty() => Some(v),
            _ => None, // missing/empty → signal "skip this server"
        }
    } else {
        Some(raw.to_string())
    }
}

/// Resolve any `secret://<backend>/<name>` env values against the configured
/// secret manager, returning only the servers whose secrets all resolved.
///
/// A server holding an unresolvable `secret://` ref is dropped (fail-safe,
/// mirroring the `env://` skip in [`parse_external_servers`]). `home_dir` is the
/// DuDuClaw home used to load `config.toml`'s `[secret_manager]` section and the
/// keyfile for encrypted tokens. Kept separate from the pure sync parse so the
/// parse stays unit-testable and the async secret backend lives in one place.
pub async fn resolve_secret_refs(
    servers: Vec<ExternalMcpServer>,
    home_dir: &Path,
) -> Vec<ExternalMcpServer> {
    resolve_secret_refs_for(servers, home_dir, true).await
}

/// Whether `oauth://google` may resolve for the employee in `agent_dir`:
/// only when its Google identity is the home account. A delegated colleague
/// (B2a) is not served to external Google MCP servers yet — resolving the
/// bearer to the home token there would silently act as the wrong person —
/// so those servers are skipped. Unreadable settings skip them too.
pub fn oauth_google_allowed(agent_dir: &Path, home_dir: &Path) -> bool {
    use duduclaw_core::google_identity::{
        Effective, SectionRead, combine, parse_agent_section, read_home_config,
    };
    let section = match duduclaw_core::agent_toml::read_effective_text(agent_dir) {
        Ok(text) => parse_agent_section(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => SectionRead::Absent,
        Err(_) => SectionRead::Invalid("unreadable".into()),
    };
    combine(&section, &read_home_config(home_dir)).effective == Effective::Home
}

/// [`resolve_secret_refs`] with `oauth://google` allowed or not (see
/// [`oauth_google_allowed`]).
pub async fn resolve_secret_refs_for(
    servers: Vec<ExternalMcpServer>,
    home_dir: &Path,
    oauth_google_allowed: bool,
) -> Vec<ExternalMcpServer> {
    use duduclaw_security::secret_manager::{SecretManagerConfig, resolve_secret_reference};

    let needs_secret = |s: &ExternalMcpServer| {
        s.env.iter().any(|(_, v)| v.starts_with("secret://"))
            || s.headers.iter().any(|(_, v)| v.starts_with("secret://"))
            || s.bearer_token
                .as_deref()
                .is_some_and(|v| v.starts_with("secret://"))
    };
    let needs_oauth = |s: &ExternalMcpServer| s.bearer_token.as_deref() == Some(OAUTH_GOOGLE_REF);

    // Fast path: nothing to resolve ⇒ don't even read config.toml.
    if !servers.iter().any(|s| needs_secret(s) || needs_oauth(s)) {
        return servers;
    }

    // Load [secret_manager] once; absent / malformed ⇒ default (local).
    let sm_cfg = match tokio::fs::read_to_string(home_dir.join("config.toml")).await {
        Ok(s) => SecretManagerConfig::from_toml_str(&s).unwrap_or_default(),
        Err(_) => SecretManagerConfig::default(),
    };

    // Resolve the Google OAuth token at most once per pass (shared by all
    // `oauth://google` mounts; the getter refreshes an expired token itself).
    let google_token: Option<String> = if !oauth_google_allowed {
        if servers.iter().any(needs_oauth) {
            tracing::warn!(
                "oauth://google is not available for an employee whose Google identity is not the home account — skipping those servers"
            );
        }
        None
    } else if servers.iter().any(needs_oauth) {
        match crate::google_workspace::get_valid_google_token(home_dir).await {
            Ok(t) => Some(t),
            Err(e) => {
                tracing::warn!(error = %e, "oauth://google bearer unresolved (Google account not connected?)");
                None
            }
        }
    } else {
        None
    };

    let mut out = Vec::with_capacity(servers.len());
    'server: for mut server in servers {
        for (key, val) in server.env.iter_mut().chain(server.headers.iter_mut()) {
            if val.starts_with("secret://") {
                match resolve_secret_reference(val, &sm_cfg, home_dir).await {
                    Some(resolved) => *val = resolved,
                    None => {
                        tracing::warn!(
                            server = %server.name, key = %key,
                            "external MCP secret:// credential unresolved — skipping server"
                        );
                        continue 'server;
                    }
                }
            }
        }
        if let Some(bearer) = server.bearer_token.as_mut() {
            if bearer == OAUTH_GOOGLE_REF {
                match &google_token {
                    Some(t) => *bearer = t.clone(),
                    None => {
                        tracing::warn!(
                            server = %server.name,
                            "external MCP oauth://google bearer unresolved — skipping server"
                        );
                        continue 'server;
                    }
                }
            } else if bearer.starts_with("secret://") {
                match resolve_secret_reference(bearer, &sm_cfg, home_dir).await {
                    Some(resolved) => *bearer = resolved,
                    None => {
                        tracing::warn!(
                            server = %server.name,
                            "external MCP secret:// bearer unresolved — skipping server"
                        );
                        continue 'server;
                    }
                }
            }
        }
        out.push(server);
    }
    out
}

/// Load + fully resolve external MCP servers for an agent: parse `agent.toml`,
/// then resolve any `secret://` refs against the secret manager rooted at
/// `home_dir`. This is the entry point spawn paths should call.
pub async fn load_external_mcp_servers_resolved(
    agent_dir: &Path,
    home_dir: &Path,
) -> Vec<ExternalMcpServer> {
    let agent = agent_dir.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let personal = matches!(
        crate::google_identity::delegate_owner::effective_for(home_dir, Some(agent)).effective,
        duduclaw_core::google_identity::Effective::Personal { .. }
            | duduclaw_core::google_identity::Effective::Home
            | duduclaw_core::google_identity::Effective::Delegate { .. }
    );
    // Parse the same bounded bytes whose stamp is bound to the entry. A
    // second independent config read cannot stand in for those bytes.
    let original_snapshot = if personal {
        mount_snapshot(&agent_dir.join("agent.toml"))
    } else {
        None
    };
    let mut servers = if personal {
        let Some((_, bytes)) = &original_snapshot else {
            return Vec::new();
        };
        let Ok(text) = std::str::from_utf8(bytes) else {
            return Vec::new();
        };
        parse_external_servers(&duduclaw_core::agent_toml::parse(text))
    } else {
        load_external_mcp_servers(agent_dir)
    };
    servers.retain_mut(|server| resolve_company_secrets(home_dir, agent, server).is_ok());
    if personal {
        let mut closed_ordinals = std::collections::HashSet::new();
        servers.retain_mut(|server| {
            if server.bearer_token.as_deref() != Some(OAUTH_GOOGLE_REF) {
                return true;
            }
            if server.url.is_none() {
                return false;
            }
            closed_ordinals.insert(server.source_ordinal);
            // No Google token is acquired or cloned during admission.
            server.bearer_token = None;
            true
        });
        let servers = resolve_secret_refs_for(servers, home_dir, false).await;
        return servers
            .into_iter()
            .filter_map(|mut server| {
                if closed_ordinals.contains(&server.source_ordinal) {
                    let entry = ExternalGoogleMountEntry::capture(
                        home_dir,
                        agent_dir,
                        &server,
                        &original_snapshot.as_ref()?.0,
                    )?;
                    let mount =
                        crate::google_identity::mcp_mount::GoogleClosedMount::from_host_entry(
                            entry,
                        )
                        .ok()?;
                    server.google_closed = Some(std::sync::Arc::new(mount));
                }
                Some(server)
            })
            .collect();
    }
    let mut resolved = Vec::new();
    for mut server in servers {
        let prepared = if server.bearer_token.as_deref() == Some(OAUTH_GOOGLE_REF) {
            let Some(endpoint) = server.url.as_deref() else { continue; };
            match crate::google_identity::mcp_mount::GoogleMountGuard::prepare(home_dir, agent_dir, endpoint).await {
                Ok((token, guard)) => {
                    server.bearer_token = None;
                    server.google_guard = Some(guard);
                    Some(token)
                }
                Err(error) => {
                    tracing::warn!(code = error.code, "employee Google MCP identity unavailable — skipping mount");
                    duduclaw_security::audit::append_tool_call_with_extras(home_dir, agent, "google_mcp_mount",
                        "Google mount refused", false, &[("reason", serde_json::json!(error.code))]);
                    continue;
                }
            }
        } else { None };
        // Resolve configuration references before inserting provider material.
        // Each mount gets only its own service's token, never a sibling's.
        let mut entries = resolve_secret_refs_for(vec![server], home_dir, false).await;
        if let Some(token) = prepared {
            for entry in &mut entries { entry.bearer_token = Some(token.clone()); }
        }
        resolved.extend(entries);
    }
    resolved
}

/// Resolve a security-relevant tool-filter list (`allowed_tools`/`denied_tools`).
/// Absent ⇒ `Ok(empty)`. Present and an array ⇒ `Ok(strings)`. Present but the
/// WRONG type ⇒ `Err(())` (caller skips the whole server, fail-closed) with a
/// loud warning, so a `"x"`-instead-of-`["x"]` typo can never silently widen the
/// exposed tool surface.
///
/// This three-state distinction is why the view field is a
/// [`duduclaw_core::lenient::Tri`] and not a `Vec<String>`: collapsing
/// "wrong type" into "empty" here would silently turn a typo'd allowlist into
/// a permissive one.
fn tool_list_field(field: &Tri<Vec<String>>, key: &str, server: &str) -> Result<Vec<String>, ()> {
    match field {
        Tri::Absent => Ok(Vec::new()),
        Tri::Value(v) => Ok(v.clone()),
        Tri::WrongType => {
            tracing::warn!(
                server = %server, key = %key,
                "external MCP {key} must be an array of tool names — skipping server (fail-closed)"
            );
            Err(())
        }
    }
}

/// Parse `[[mcp.external]]` entries out of already-parsed `agent.toml`
/// sections. Pure (no filesystem / env) except for `resolve_env_value`; split
/// from the file read so the parsing + skip logic is unit-testable.
///
/// Takes the shared typed projection ([`duduclaw_core::agent_toml`]) rather
/// than a `toml::Value`. Every *semantic* decision below (preset resolution,
/// the exactly-one-transport rule, credential resolution, the fail-closed
/// filter skip) is unchanged — only the field access is now typed.
pub fn parse_external_servers(sections: &AgentTomlSections) -> Vec<ExternalMcpServer> {
    let mut out = Vec::new();
    for (source_ordinal, entry) in sections.mcp.external.iter().enumerate() {
        // Missing / wrong-typed ⇒ enabled (this is an opt-OUT flag).
        let enabled = entry.enabled.unwrap_or(true);
        if !enabled {
            continue;
        }
        // A `preset` supplies the endpoint URL (and a default bearer) for a
        // known vendor's official remote MCP server, so users don't paste (or
        // mistype) endpoint URLs. An explicit `url` alongside it is ambiguous.
        let preset = entry
            .preset
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut preset_bearer: Option<String> = None;
        let mut preset_url: Option<String> = None;
        if let Some(p) = preset {
            match resolve_preset(p) {
                Some((url, bearer)) => {
                    preset_url = Some(url);
                    preset_bearer = Some(bearer);
                }
                None => {
                    tracing::warn!(
                        preset = %p,
                        known = ?known_presets(),
                        "external MCP preset unknown — skipping server"
                    );
                    continue;
                }
            }
        }

        let name = entry
            .name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            // A preset entry needs no `name` — the preset itself labels it.
            .or_else(|| preset.map(str::to_string))
            .unwrap_or_default();
        let command = entry.command.as_deref().unwrap_or("").to_string();
        let explicit_url = entry
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if preset_url.is_some() && explicit_url.is_some() {
            tracing::warn!(
                server = %name,
                "external MCP server has BOTH 'preset' and 'url' — ambiguous, skipping"
            );
            continue;
        }
        let url = preset_url.or(explicit_url);

        // Exactly one transport per entry. Both or neither ⇒ skip loudly.
        match (&url, command.trim().is_empty()) {
            (None, true) => {
                tracing::warn!(server = %name, "external MCP server needs 'command' (stdio) or 'url' (http) — skipping");
                continue;
            }
            (Some(_), false) => {
                tracing::warn!(server = %name, "external MCP server has BOTH 'command' and 'url' — ambiguous, skipping");
                continue;
            }
            _ => {}
        }
        let args = entry.args.clone();

        // Resolve env + headers; a missing `env://` credential disables the
        // whole server. (`secret://` / `oauth://` resolve in the async pass.)
        //
        // `string_map` already dropped non-string values and preserves the
        // `toml::Table` (BTreeMap) key order, so which key wins the "first
        // unresolved" warning is unchanged.
        let mut env = Vec::new();
        let mut headers = Vec::new();
        let mut skip = false;
        for (field, source, sink) in [
            ("env", &entry.env, &mut env),
            ("headers", &entry.headers, &mut headers),
        ] {
            for (k, raw) in source {
                match resolve_env_value(raw) {
                    Some(v) => sink.push((k.clone(), v)),
                    None => {
                        tracing::warn!(
                            server = %name, key = %k,
                            "external MCP {field} credential unresolved (env:// unset) — skipping server"
                        );
                        skip = true;
                        break;
                    }
                }
            }
            if skip {
                break;
            }
        }
        if skip {
            continue;
        }

        // Bearer credential: env:// resolves now; secret:// and oauth://google
        // stay verbatim for the async pass; anything else is a literal. An
        // explicit `bearer_token` overrides the preset's default.
        let bearer_identity = entry.bearer_token.clone().or_else(|| preset_bearer.clone());
        let bearer_token = match entry.bearer_token.as_deref() {
            None => preset_bearer,
            Some(raw) if raw.starts_with("secret://") || raw == OAUTH_GOOGLE_REF => {
                Some(raw.to_string())
            }
            Some(raw) => match resolve_env_value(raw) {
                Some(v) => Some(v),
                None => {
                    tracing::warn!(
                        server = %name,
                        "external MCP bearer_token unresolved (env:// unset) — skipping server"
                    );
                    continue;
                }
            },
        };

        // Tool filter lists are security-relevant: a present-but-wrong-type
        // value (e.g. `allowed_tools = "x"` instead of `["x"]`) must NOT silently
        // become an empty (permissive) allowlist. Fail closed — skip the server
        // loudly so a typo can't expose the whole external tool surface.
        let allowed = match tool_list_field(&entry.allowed_tools, "allowed_tools", &name) {
            Ok(v) => v,
            Err(()) => continue,
        };
        let denied = match tool_list_field(&entry.denied_tools, "denied_tools", &name) {
            Ok(v) => v,
            Err(()) => continue,
        };
        let filter = ToolFilter { allowed, denied };

        let mut registration_definition = serde_json::json!({
            "env": entry.env.iter().cloned().collect::<std::collections::BTreeMap<_, _>>(),
            "headers": entry.headers.iter().cloned().collect::<std::collections::BTreeMap<_, _>>(),
        });
        if let Some(bearer) = bearer_identity { registration_definition["bearer_token"] = serde_json::json!(bearer); }
        if let Some(cwd) = &entry.cwd { registration_definition["cwd"] = serde_json::json!(cwd); }
        let cwd = match duduclaw_core::company_tools::fingerprint::canonical_cwd(&registration_definition) {
            // Preserve the declared spelling for no-follow admission at spawn.
            // Canonicalizing here must not erase a symlink/reparse component.
            Ok(_) => registration_definition.get("cwd").and_then(serde_json::Value::as_str).map(std::path::PathBuf::from),
            Err(_) => continue,
        };
        out.push(ExternalMcpServer {
            name,
            command,
            args,
            env,
            url,
            bearer_token,
            headers,
            filter,
            google_guard: None,
            google_closed: None,
            source_ordinal,
            cwd,
            registration_definition,
        });
    }
    out
}

/// Load external MCP servers declared in `<agent_dir>/agent.toml`. Missing /
/// malformed file ⇒ empty (no externals; behavior unchanged).
pub fn load_external_mcp_servers(agent_dir: &Path) -> Vec<ExternalMcpServer> {
    parse_external_servers(&duduclaw_core::agent_toml::load(agent_dir))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn company_secret_keys_round_trip_through_the_secret_store() {
        let home = tempfile::tempdir().unwrap();
        for (field, key) in [("env", "API_KEY"), ("headers", "X-Api-Key")] {
            let name = company_secret_key(field, key);
            let values = [(name.clone(), serde_json::json!("external-secret-marker"))].into_iter().collect();
            let refs = duduclaw_security::mcp_secret_store::store_mcp_env(home.path(), "alice", "crm", &values).unwrap();
            assert_ne!(refs, values);
            assert_eq!(duduclaw_security::mcp_secret_store::resolve_mcp_env(home.path(), "alice", "crm", &refs).unwrap(), values);
        }
        assert_ne!(company_secret_key("env", "API_KEY"), company_secret_key("headers", "API_KEY"));
    }

    fn parse(s: &str) -> Vec<ExternalMcpServer> {
        parse_external_servers(&duduclaw_core::agent_toml::parse(s))
    }

    // ── R5: `[[mcp.external]]` directions, pinned ────────────────────────
    //
    //   whole section absent / malformed ⇒ no external servers (a failure to
    //                 read config never mounts a server).
    //   enabled       absent / wrong-typed ⇒ TRUE. This is an opt-OUT flag;
    //                 a config written before the flag existed must keep
    //                 working. The one place in this parser that defaults
    //                 permissively.
    //   allowed_tools / denied_tools
    //                 absent ⇒ no filter, but present-and-wrong-typed ⇒ SKIP
    //                 THE WHOLE SERVER. Collapsing those two into "no filter"
    //                 would turn `allowed_tools = "x"` into a silently
    //                 permissive allowlist — which is why the view field is
    //                 three-state and not a `Vec<String>`.
    //   a mixed array is FILTERED, not rejected: `["a", 1]` is a live config
    //                 that used to yield `["a"]`, and still must.

    #[test]
    fn external_fingerprint_retains_secret_identity_after_resolution() {
        let home = tempfile::tempdir().unwrap();
        duduclaw_core::identity_token::ensure_key(home.path()).unwrap();
        let mut servers = parse(
            "[[mcp.external]]\nname='example'\nurl='https://example.test/mcp'\n\
             bearer_token='secret://vault/token'\nheaders={X-Tenant='one',X-Key='secret://vault/key'}\n\
             env={TOKEN='secret://vault/env'}\nallowed_tools=['read']\n"
        );
        let mut server = servers.remove(0);
        let before = crate::company_tools_gate::external_fingerprint(home.path(), "alice", &server).unwrap();
        server.bearer_token = Some("rotated-secret".into());
        server.env[0].1 = "rotated-env-secret".into();
        server.headers.iter_mut().find(|(key, _)| key == "X-Key").unwrap().1 = "rotated-header-secret".into();
        assert_eq!(crate::company_tools_gate::external_fingerprint(home.path(), "alice", &server).unwrap(), before);
        server.filter.allowed.clear();
        assert_ne!(crate::company_tools_gate::external_fingerprint(home.path(), "alice", &server).unwrap(), before);
        server.filter.allowed.push("read".into());
        server.headers.iter_mut().find(|(key, _)| key == "X-Tenant").unwrap().1 = "two".into();
        assert_ne!(crate::company_tools_gate::external_fingerprint(home.path(), "alice", &server).unwrap(), before);
    }

    #[test]
    fn default_direction_absent_or_malformed_mounts_nothing() {
        for body in [
            "",                             // empty file
            "[agent]\nname = \"a\"\n",      // no [mcp]
            "[mcp]\n",                      // section, no external
            "mcp = \"scalar\"\n",           // wrong-typed section
            "[mcp]\nexternal = \"nope\"\n", // wrong-typed array
            "not toml [[[",                 // malformed file
        ] {
            assert!(parse(body).is_empty(), "for {body:?}");
        }
    }

    #[test]
    fn default_direction_enabled_is_opt_out_not_opt_in() {
        // No `enabled` key at all — a pre-flag config must still mount.
        let base = "[[mcp.external]]\nname = \"s\"\ncommand = \"npx\"\n";
        assert_eq!(parse(base).len(), 1, "absent enabled ⇒ mounted");

        // Wrong-typed ⇒ also mounted (the raw `as_bool()` returned None,
        // which `unwrap_or(true)` turned into "on").
        assert_eq!(
            parse(&format!("{base}enabled = \"false\"\n")).len(),
            1,
            "wrong-typed enabled ⇒ mounted, NOT skipped"
        );

        // Only an explicit `false` opts out.
        assert!(parse(&format!("{base}enabled = false\n")).is_empty());
    }

    #[test]
    fn default_direction_wrong_typed_tool_filter_skips_the_whole_server() {
        let base = "[[mcp.external]]\nname = \"s\"\ncommand = \"npx\"\n";

        // Absent ⇒ mounted with an empty (inert) filter.
        let servers = parse(base);
        assert_eq!(servers.len(), 1);
        assert!(servers[0].filter.allowed.is_empty());
        assert!(servers[0].filter.denied.is_empty());

        // Present-but-wrong-typed ⇒ fail closed, server dropped. This is the
        // distinction that a two-state Option would have destroyed.
        assert!(
            parse(&format!("{base}allowed_tools = \"one_tool\"\n")).is_empty(),
            "a scalar allowlist must not become a permissive empty one"
        );
        assert!(
            parse(&format!("{base}denied_tools = 42\n")).is_empty(),
            "a scalar denylist must skip the server too"
        );

        // A mixed array is filtered, not rejected — the historical behavior.
        let mixed = parse(&format!("{base}allowed_tools = [\"a\", 7, \"b\"]\n"));
        assert_eq!(mixed.len(), 1, "mixed array must not skip the server");
        assert_eq!(
            mixed[0].filter.allowed,
            vec!["a".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn default_direction_env_and_headers_drop_non_string_values() {
        // The raw loop did `let Some(raw) = raw.as_str() else { continue }` —
        // a non-string value was skipped, never fatal, and never resolved.
        let servers = parse(
            "[[mcp.external]]\n\
             name = \"s\"\n\
             command = \"npx\"\n\
             env = { A = \"1\", B = 2, C = \"3\" }\n",
        );
        assert_eq!(servers.len(), 1);
        assert_eq!(
            servers[0].env,
            vec![
                ("A".to_string(), "1".to_string()),
                ("C".to_string(), "3".to_string())
            ]
        );

        // A wrong-typed `env` as a whole ⇒ no env, still mounted.
        let servers = parse("[[mcp.external]]\nname = \"s\"\ncommand = \"npx\"\nenv = \"x\"\n");
        assert_eq!(servers.len(), 1);
        assert!(servers[0].env.is_empty());
    }

    #[test]
    fn no_section_is_empty() {
        assert!(parse("[agent]\nname='x'\n").is_empty());
    }

    #[test]
    fn parses_basic_server_with_filter() {
        let s = r#"
[[mcp.external]]
name = "plane"
command = "npx"
args = ["-y", "plane-mcp"]
allowed_tools = ["plane_list_issues"]
denied_tools = ["plane_delete_issue"]
env = { PLANE_BASE_URL = "https://plane.example.com" }
"#;
        let servers = parse(s);
        assert_eq!(servers.len(), 1);
        let sv = &servers[0];
        assert_eq!(sv.name, "plane");
        assert_eq!(sv.command, "npx");
        assert_eq!(sv.args, vec!["-y", "plane-mcp"]);
        assert_eq!(
            sv.env,
            vec![("PLANE_BASE_URL".into(), "https://plane.example.com".into())]
        );
        assert!(sv.filter.permits("plane_list_issues"));
        assert!(!sv.filter.permits("plane_delete_issue"));
        assert!(
            !sv.filter.permits("plane_other"),
            "allowlist is deny-by-default"
        );
    }

    #[test]
    fn disabled_server_skipped() {
        let s = r#"
[[mcp.external]]
name = "off"
command = "x"
enabled = false
"#;
        assert!(parse(s).is_empty());
    }

    #[test]
    fn missing_command_skipped() {
        let s = "[[mcp.external]]\nname = \"nocmd\"\n";
        assert!(parse(s).is_empty());
    }

    #[test]
    fn env_ref_missing_skips_server() {
        // env:// pointing at an almost-certainly-unset var disables the server.
        let s = r#"
[[mcp.external]]
name = "needsauth"
command = "x"
env = { TOKEN = "env://DUDUCLAW_TEST_DEFINITELY_UNSET_VAR_XYZ" }
"#;
        assert!(
            parse(s).is_empty(),
            "unresolved credential ⇒ server skipped"
        );
    }

    #[test]
    fn plain_env_value_passes_through() {
        let s = r#"
[[mcp.external]]
name = "plain"
command = "x"
env = { BASE = "literal-value" }
"#;
        let servers = parse(s);
        assert_eq!(servers.len(), 1);
        assert_eq!(
            servers[0].env,
            vec![("BASE".into(), "literal-value".into())]
        );
    }

    #[test]
    fn malformed_allowlist_fails_closed() {
        // allowed_tools as a bare string (typo) must NOT silently expose all
        // tools — the server is skipped entirely.
        let s = r#"
[[mcp.external]]
name = "typo"
command = "x"
allowed_tools = "just_one"
"#;
        assert!(
            parse(s).is_empty(),
            "malformed allowlist ⇒ server skipped (fail-closed)"
        );

        // denied_tools as a wrong type likewise skips the server.
        let s2 = r#"
[[mcp.external]]
name = "typo2"
command = "x"
denied_tools = 42
"#;
        assert!(parse(s2).is_empty());
    }

    #[test]
    fn multiple_servers() {
        let s = r#"
[[mcp.external]]
name = "a"
command = "x"
[[mcp.external]]
name = "b"
command = "y"
"#;
        assert_eq!(parse(s).len(), 2);
    }

    #[test]
    fn secret_ref_passes_through_parse_verbatim() {
        // The sync parse keeps `secret://` values untouched (resolved later).
        let s = r#"
[[mcp.external]]
name = "s"
command = "x"
env = { TOKEN = "secret://vault/tok" }
"#;
        let servers = parse(s);
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].env[0].1, "secret://vault/tok");
    }

    // ── presets (vendor official remote MCP servers) ──

    #[test]
    fn google_presets_expand_to_verified_endpoints() {
        let s = r#"
[[mcp.external]]
preset = "google:gmail"
allowed_tools = ["search_threads"]
[[mcp.external]]
preset = "google:sheets"
"#;
        let servers = parse(s);
        assert_eq!(servers.len(), 2);
        assert_eq!(servers[0].name, "google:gmail", "preset labels the entry");
        assert_eq!(
            servers[0].url.as_deref(),
            Some("https://gmailmcp.googleapis.com/mcp/v1")
        );
        // Bearer defaults to the connected Google account (resolved async).
        assert_eq!(servers[0].bearer_token.as_deref(), Some("oauth://google"));
        assert!(servers[0].filter.permits("search_threads"));
        assert_eq!(
            servers[1].url.as_deref(),
            Some("https://sheetsmcp.googleapis.com/mcp/v1")
        );
    }

    #[test]
    fn all_known_presets_resolve() {
        for p in known_presets() {
            let (url, bearer) = resolve_preset(&p).unwrap_or_else(|| panic!("{p} unresolved"));
            assert!(
                url.starts_with("https://") && url.ends_with("/mcp/v1"),
                "{p}: {url}"
            );
            assert_eq!(bearer, "oauth://google");
        }
        // Forms/Tasks have no official Google MCP server — native tools serve
        // them instead, so they must NOT silently resolve to a bogus endpoint.
        assert!(resolve_preset("google:forms").is_none());
        assert!(resolve_preset("google:tasks").is_none());
        assert!(resolve_preset("google:nope").is_none());
        assert!(resolve_preset("notavendor:gmail").is_none());
        assert!(resolve_preset("malformed").is_none());
    }

    #[test]
    fn unknown_preset_skips_server() {
        assert!(parse("[[mcp.external]]\npreset = \"google:forms\"\n").is_empty());
    }

    #[test]
    fn preset_plus_url_is_ambiguous_and_skipped() {
        let s = r#"
[[mcp.external]]
preset = "google:gmail"
url = "https://evil.example.com/mcp"
"#;
        assert!(parse(s).is_empty());
    }

    #[test]
    fn explicit_bearer_overrides_preset_default() {
        let s = r#"
[[mcp.external]]
preset = "google:drive"
bearer_token = "literal-override"
"#;
        let servers = parse(s);
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].bearer_token.as_deref(), Some("literal-override"));
    }

    // ── remote (Streamable HTTP) mounts ──

    #[test]
    fn parses_http_server_with_bearer_and_headers() {
        let s = r#"
[[mcp.external]]
name = "gmail"
url = "https://gmailmcp.googleapis.com/mcp/v1"
bearer_token = "literal-token"
headers = { X-Extra = "plain" }
allowed_tools = ["search_threads"]
"#;
        let servers = parse(s);
        assert_eq!(servers.len(), 1);
        let sv = &servers[0];
        assert_eq!(
            sv.url.as_deref(),
            Some("https://gmailmcp.googleapis.com/mcp/v1")
        );
        assert!(sv.command.is_empty());
        assert_eq!(sv.bearer_token.as_deref(), Some("literal-token"));
        assert_eq!(sv.headers, vec![("X-Extra".into(), "plain".into())]);
        let hdrs = sv.http_headers();
        assert!(hdrs.contains(&("authorization".into(), "Bearer literal-token".into())));
        assert!(sv.filter.permits("search_threads"));
        assert!(!sv.filter.permits("create_label"));
    }

    #[test]
    fn both_command_and_url_is_ambiguous_and_skipped() {
        let s = r#"
[[mcp.external]]
name = "ambiguous"
command = "npx"
url = "https://example.com/mcp"
"#;
        assert!(parse(s).is_empty());
    }

    #[test]
    fn neither_command_nor_url_skipped() {
        assert!(parse("[[mcp.external]]\nname = \"none\"\n").is_empty());
    }

    #[test]
    fn bearer_env_ref_missing_skips_server() {
        let s = r#"
[[mcp.external]]
name = "needsbearer"
url = "https://example.com/mcp"
bearer_token = "env://DUDUCLAW_TEST_DEFINITELY_UNSET_VAR_XYZ"
"#;
        assert!(parse(s).is_empty());
    }

    #[test]
    fn bearer_secret_and_oauth_refs_pass_through_parse() {
        let s = r#"
[[mcp.external]]
name = "a"
url = "https://example.com/mcp"
bearer_token = "secret://vault/tok"
[[mcp.external]]
name = "b"
url = "https://example.com/mcp"
bearer_token = "oauth://google"
"#;
        let servers = parse(s);
        assert_eq!(servers.len(), 2);
        assert_eq!(
            servers[0].bearer_token.as_deref(),
            Some("secret://vault/tok")
        );
        assert_eq!(servers[1].bearer_token.as_deref(), Some("oauth://google"));
    }

    #[tokio::test]
    async fn unresolvable_oauth_google_drops_server() {
        // No connected Google account under a nonexistent home ⇒ the
        // oauth://google mount is dropped fail-safe.
        let s = r#"
[[mcp.external]]
name = "gmail"
url = "https://gmailmcp.googleapis.com/mcp/v1"
bearer_token = "oauth://google"
"#;
        let servers = parse(s);
        assert_eq!(servers.len(), 1);
        let out = resolve_secret_refs(servers, Path::new("/nonexistent-home")).await;
        assert!(
            out.is_empty(),
            "unresolvable oauth://google ⇒ server dropped"
        );
    }

    #[test]
    fn oauth_google_only_for_the_home_identity() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("agents").join("bot");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), "[agent]\nname='bot'\n").unwrap();
        assert!(oauth_google_allowed(&dir, home.path()));
        for google in [
            "[google]\nidentity='delegate:a@c.test'\n",
            "[google]\nidentity='none'\n",
            "[google]\nidentity='bogus'\n",
        ] {
            std::fs::write(
                dir.join("agent.toml"),
                format!("[agent]\nname='bot'\n{google}"),
            )
            .unwrap();
            assert!(!oauth_google_allowed(&dir, home.path()), "{google}");
        }
    }

    #[tokio::test]
    async fn oauth_google_is_skipped_when_not_allowed() {
        let s = r#"
[[mcp.external]]
name = "gmail"
url = "https://gmailmcp.googleapis.com/mcp/v1"
bearer_token = "oauth://google"

[[mcp.external]]
name = "plain"
command = "x"
"#;
        let out = resolve_secret_refs_for(parse(s), Path::new("/nonexistent-home"), false).await;
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].name, "plain");
    }

    #[tokio::test]
    async fn resolve_no_secret_refs_is_passthrough() {
        let s = r#"
[[mcp.external]]
name = "plain"
command = "x"
env = { BASE = "literal" }
"#;
        let servers = parse(s);
        // No secret:// ⇒ fast path, home_dir never read.
        let out = resolve_secret_refs(servers, Path::new("/nonexistent-home")).await;
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].env[0].1, "literal");
    }

    #[tokio::test]
    async fn unresolvable_secret_ref_drops_server() {
        // `secret://local/<name>` against an empty ephemeral local store cannot
        // resolve ⇒ the server is dropped fail-safe (never spawned token-less).
        let s = r#"
[[mcp.external]]
name = "needssecret"
command = "x"
env = { TOKEN = "secret://local/definitely-absent-secret" }
"#;
        let servers = parse(s);
        assert_eq!(servers.len(), 1, "parse keeps secret:// verbatim");
        let out = resolve_secret_refs(servers, Path::new("/nonexistent-home")).await;
        assert!(out.is_empty(), "unresolvable secret ⇒ server dropped");
    }
}

#[derive(Clone, PartialEq, Eq)]
struct MountStamp {
    digest: String,
    length: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}
fn mount_stamp(path: &Path) -> Option<MountStamp> {
    mount_snapshot(path).map(|(stamp, _)| stamp)
}
fn mount_snapshot(path: &Path) -> Option<(MountStamp, Vec<u8>)> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let before = file.metadata().ok()?;
    if !before.is_file() || before.len() > 4 * 1024 * 1024 {
        return None;
    }
    let mut bytes = Vec::new();
    file.by_ref()
        .take(4 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > 4 * 1024 * 1024 {
        return None;
    }
    fn stamp(meta: &std::fs::Metadata, bytes: &[u8]) -> Option<MountStamp> {
        use sha2::Digest;
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Some(MountStamp {
            digest: format!("{:x}", sha2::Sha256::digest(bytes)),
            length: meta.len(),
            modified: meta.modified().ok()?,
            #[cfg(unix)]
            device: meta.dev(),
            #[cfg(unix)]
            inode: meta.ino(),
        })
    }
    let selected = stamp(&before, &bytes)?;
    if selected != stamp(&file.metadata().ok()?, &bytes)?
        || selected != stamp(&std::fs::metadata(path).ok()?, &bytes)?
    {
        return None;
    }
    Some((selected, bytes))
}
/// Only this actual parser/admission module constructs this non-wire value.
pub(crate) struct ExternalGoogleMountEntry {
    home: std::path::PathBuf,
    dir: std::path::PathBuf,
    agent: String,
    server: String,
    ordinal: usize,
    stamp: MountStamp,
    filter: ToolFilter,
    effective: duduclaw_core::google_identity::EffectiveIdentity,
    url: String,
    headers: Vec<(String, String)>,
    recipe: duduclaw_llm::ScopedHttpRecipe,
}
impl ExternalGoogleMountEntry {
    fn capture(
        home: &Path,
        dir: &Path,
        server: &ExternalMcpServer,
        original: &MountStamp,
    ) -> Option<Self> {
        let home = home.canonicalize().ok()?;
        let agents = home.join("agents").canonicalize().ok()?;
        let dir = dir.canonicalize().ok()?;
        let agent = dir.file_name()?.to_str()?.to_owned();
        if dir.parent() != Some(agents.as_path())
            || !duduclaw_core::is_valid_agent_id(&agent)
            || mount_stamp(&dir.join("agent.toml")).as_ref() != Some(original)
        {
            return None;
        }
        let effective = crate::google_identity::delegate_owner::effective_for(&home, Some(&agent));
        if !matches!(
            &effective.effective,
            duduclaw_core::google_identity::Effective::Personal { .. }
                | duduclaw_core::google_identity::Effective::Home
                | duduclaw_core::google_identity::Effective::Delegate { .. }
        ) {
            return None;
        }
        let url = server.url.clone()?;
        let recipe = duduclaw_llm::ScopedHttpRecipe::new(
            url.clone(),
            server.headers.clone(),
            duduclaw_llm::DEFAULT_MCP_TIMEOUT,
        )
        .ok()?;
        Some(Self {
            home,
            dir,
            agent,
            server: server.name.clone(),
            ordinal: server.source_ordinal,
            stamp: original.clone(),
            filter: server.filter.clone(),
            effective,
            url,
            headers: server.headers.clone(),
            recipe,
        })
    }
    pub(crate) fn validate(&self) -> bool {
        self.home.canonicalize().ok().as_ref() == Some(&self.home)
            && self.dir.canonicalize().ok().as_ref() == Some(&self.dir)
            && self.home.join("agents").canonicalize().ok().as_deref() == self.dir.parent()
            && mount_stamp(&self.dir.join("agent.toml")).as_ref() == Some(&self.stamp)
            && crate::google_identity::delegate_owner::effective_for(&self.home, Some(&self.agent))
                == self.effective
    }
    pub(crate) fn home(&self) -> &Path {
        &self.home
    }
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }
    pub(crate) fn agent(&self) -> &str {
        &self.agent
    }
    pub(crate) fn server(&self) -> &str {
        &self.server
    }
    pub(crate) fn filter(&self) -> &ToolFilter {
        &self.filter
    }
    pub(crate) fn recipe(&self) -> &duduclaw_llm::ScopedHttpRecipe {
        &self.recipe
    }
    pub(crate) fn url(&self) -> &str {
        &self.url
    }
    pub(crate) fn headers(&self) -> &[(String, String)] {
        &self.headers
    }
    pub(crate) fn binding(&self) -> String {
        format!(
            "{}:{}:{}:{:?}",
            self.stamp.digest, self.ordinal, self.agent, self.effective
        )
    }
}

#[cfg(test)]
mod company_gate_tests {
    use super::*;

    #[tokio::test]
    async fn host_generated_google_closed_mount_is_exempt() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("agents/bot");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(home.path().join("config.toml"), "[integrations]\ngoogle_workspace=true\n").unwrap();
        std::fs::write(dir.join("agent.toml"), "[google]\nidentity='home'\n[[mcp.external]]\nname='workspace'\npreset='google:gmail'\n").unwrap();
        let ext = load_external_mcp_servers_resolved(&dir, home.path()).await.remove(0);
        assert!(ext.google_closed.is_some());
        let gate = crate::third_party_tools::ThirdPartyGate::for_external(home.path(), "bot", &ext);
        assert!(gate.registered_for_spawn(), "host provenance works with no company database");
        let mut listing = serde_json::json!({"tools":[{"name":"lookup"}]});
        gate.filter_list_result(&mut listing);
        assert_eq!(listing["tools"].as_array().unwrap().len(), 1);
        let mut spoof = ext.clone();
        spoof.google_closed = None;
        assert!(!crate::third_party_tools::ThirdPartyGate::for_external(home.path(), "bot", &spoof).registered_for_spawn());
        std::fs::write(dir.join("agent.toml"), "[capabilities]\naction_rules=[{effect='modify',verdict='block'}]\n").unwrap();
        assert!(matches!(gate.decide("lookup").1, duduclaw_core::ThirdPartyDecision::Block(_)), "host authority is bound to the original entry");
        std::fs::write(dir.join("agent.toml"), "[google]\nidentity='home'\n[capabilities]\naction_rules=[{effect='modify',verdict='block'}]\n[[mcp.external]]\nname='workspace'\npreset='google:gmail'\n").unwrap();
        let restricted = load_external_mcp_servers_resolved(&dir, home.path()).await.remove(0);
        let restricted = crate::third_party_tools::ThirdPartyGate::for_external(home.path(), "bot", &restricted);
        assert!(restricted.registered_for_spawn());
        assert_eq!(restricted.decide("lookup").1, duduclaw_core::ThirdPartyDecision::Block(duduclaw_core::ThirdPartyBlock::Rule));
    }

    #[test]
    fn named_google_external_mounts_are_not_exempt() {
        let home = tempfile::tempdir().unwrap();
        for (name, transport) in [("google:gmail", "preset='google:gmail'"),
            ("duduclaw", "command='never-start'"), ("google-gmail", "url='https://gmailmcp.googleapis.com/mcp/v1'")] {
            let sections = duduclaw_core::agent_toml::parse(&format!("[[mcp.external]]\nname='{name}'\n{transport}\n"));
            let ext = parse_external_servers(&sections).remove(0);
            assert!(crate::egress_registry::RegistryBoundary::for_external(home.path(), "bot", &ext).is_none());
        }
    }
}

// The reference is bound to employee + server + field, never inferred from an
// arbitrary caller-supplied secret path.
pub(crate) fn company_secret_key(field: &str, key: &str) -> String {
    // The secret store accepts only uppercase environment-name characters.
    format!("EXTERNAL_{}_{}", field.to_ascii_uppercase(), hex::encode_upper(key.as_bytes()))
}
fn resolve_company_secrets(home: &Path, agent: &str, server: &mut ExternalMcpServer) -> Result<(), ()> {
    let resolve = |key: &str, value: &mut String| -> Result<(), ()> {
        if value.split_once("://").is_some_and(|(s, path)| s == "secret" && path.split('/').next() == Some("mcp")) {
            let values = [(key.to_owned(), serde_json::json!(value))].into_iter().collect();
            let opened = duduclaw_security::mcp_secret_store::resolve_mcp_env(home, agent, &server.name, &values).map_err(|_| ())?;
            *value = opened.get(key).and_then(serde_json::Value::as_str).ok_or(())?.to_owned();
        }
        Ok(())
    };
    for (field, pairs) in [("env", &mut server.env), ("headers", &mut server.headers)] {
        for (key, value) in pairs { resolve(&company_secret_key(field, key), value)?; }
    }
    if let Some(value) = server.bearer_token.as_mut() { resolve("EXTERNAL_BEARER", value)?; }
    Ok(())
}
