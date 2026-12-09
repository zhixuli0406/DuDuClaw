//! Company registration for the actual upstream, before credentials or proxies
//! are injected. No name, annotation or caller-provided flag grants an exemption.
use std::path::Path;
use duduclaw_core::company_tools::{CompanySourceView, CompanyTools, fingerprint};
use serde_json::{json, Value};

pub(crate) fn view(home: &Path, agent: &str, server: &str, fp: Option<&str>) -> CompanySourceView {
    let Ok(registry) = CompanyTools::load(home) else { return CompanySourceView::Unreadable; };
    // An invalid definition must never turn into the no-fingerprint projection.
    registry.source_view(server, agent, Some(fp.unwrap_or("")))
}

pub(crate) fn mcp_fingerprint(
    home: &Path, agent: &str, server: &str, def: &Value, exe: &Path,
) -> Option<String> {
    fingerprint::authorized_cwd(home, agent, def).ok()?;
    let command = def.get("command")?.as_str()?;
    let args: Vec<String> = match def.get("args") {
        None => Vec::new(),
        Some(args) => args.as_array()?.iter().map(|v| v.as_str().map(str::to_owned)).collect::<Option<_>>()?,
    };
    let remote = if duduclaw_core::mcp_proxy_rewrite::is_remote_bridge_invocation(command, &args, exe) {
        if crate::remote_mcp::company_store::get(home, server).ok()?.is_some() {
            Some(crate::remote_mcp::company_store::load_definition(home, server).ok()?.url.to_string())
        } else {
            let record = crate::remote_mcp::store::get(home, agent, server).ok()??;
            Some(crate::remote_mcp::store::open(home, &record).ok()?.url)
        }
    } else { None };
    fingerprint::of_mcp(home, server, def, exe, remote.as_deref()).ok()
}

pub(crate) fn current_mcp_definition(home: &Path, agent: &str, server: &str) -> Option<Value> {
    if !duduclaw_core::is_valid_agent_id(agent) { return None; }
    let raw = std::fs::read(home.join("agents").join(agent).join(".mcp.json")).ok()?;
    let config: Value = serde_json::from_slice(&raw).ok()?;
    config.get("mcpServers")?.as_object()?.get(server).cloned()
}

pub(crate) fn current_mcp_fingerprint(home: &Path, agent: &str, server: &str) -> Option<String> {
    let def = current_mcp_definition(home, agent, server)?;
    mcp_fingerprint(home, agent, server, &def, &duduclaw_core::resolve_duduclaw_bin())
}

pub(crate) fn external_fingerprint(home: &Path, agent: &str, ext: &crate::mcp_external::ExternalMcpServer) -> Option<String> {
    let mut def = ext.registration_definition.clone();
    // Only references retain their pre-resolution identity. Literal values and
    // the final key set always come from the transport that will take effect.
    let identity = |declared: Option<&Value>, actual: &str| -> String {
        declared.and_then(Value::as_str).filter(|value|
            value.split_once("://").is_some_and(|(scheme, _)| matches!(scheme, "secret" | "env" | "oauth")))
            .unwrap_or(actual).to_owned()
    };
    for (field, actual) in [("env", &ext.env), ("headers", &ext.headers)] {
        let values: serde_json::Map<String, Value> = actual.iter().map(|(key, value)| {
            (key.clone(), json!(identity(def.get(field).and_then(|map| map.get(key)), value)))
        }).collect();
        def[field] = json!(values);
    }
    if let Some(bearer) = &ext.bearer_token {
        def["bearer_token"] = json!(identity(def.get("bearer_token"), bearer));
    } else { def.as_object_mut()?.remove("bearer_token"); }
    def["args"] = json!(ext.args);
    def["allowed_tools"] = json!(ext.filter.allowed);
    def["denied_tools"] = json!(ext.filter.denied);
    if let Some(cwd) = &ext.cwd { def["cwd"] = json!(cwd); }
    else { def.as_object_mut()?.remove("cwd"); }
    if let Some(url) = &ext.url {
        def["url"] = json!(url);
        def.as_object_mut()?.remove("command");
    } else {
        def["command"] = json!(ext.command);
        def.as_object_mut()?.remove("url");
    }
    fingerprint::authorized_cwd(home, agent, &def).ok()?;
    fingerprint::of_external(home, &ext.name, &def).ok()
}

pub(crate) fn audit_drop(home: &Path, agent: &str, server: &str, state: CompanySourceView) {
    if let Some(reason) = state.denial_reason() {
        duduclaw_security::audit::append_audit_event(home,
            &duduclaw_security::audit::AuditEvent::new("company_tool_dropped", agent,
                duduclaw_security::audit::Severity::Warning,
                json!({"agent":agent,"server":server,"reason":reason})));
    }
}

/// Built-in slots are subsequently replaced/validated by the existing rewrite.
/// All other definitions, including names resembling Google, require approval.
pub(crate) fn strip_mcp_config(home: &Path, agent: &str, parsed: &Value, exe: &Path) -> Value {
    let mut filtered = parsed.clone();
    if let Some(servers) = filtered.get_mut("mcpServers").and_then(Value::as_object_mut) {
        servers.retain(|server, def| {
            if duduclaw_core::mcp_proxy_rewrite::is_builtin_slot_name(server) { return true; }
            let fp = mcp_fingerprint(home, agent, server, def, exe);
            let state = view(home, agent, server, fp.as_deref());
            audit_drop(home, agent, server, state);
            state.denial_reason().is_none()
        });
    }
    filtered
}

/// Apply the company restriction only after the existing rewrite has validated
/// the original artifact. A denied registration must not mask a malformed config.
pub(crate) fn filter_rewritten(home: &Path, agent: &str, parsed: &Value, rewritten: &mut Value, exe: &Path) {
    let allowed = strip_mcp_config(home, agent, parsed, exe);
    if let Some(servers) = rewritten.get_mut("mcpServers").and_then(Value::as_object_mut) {
        servers.retain(|name, _| duduclaw_core::mcp_proxy_rewrite::is_builtin_slot_name(name)
            || allowed.get("mcpServers").and_then(|s| s.get(name)).is_some());
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    use super::*;
    use duduclaw_core::company_tools::*;
    const AT: &str = "2026-12-09T00:00:00Z";

    pub(crate) fn register(home: &Path, agent: &str, server: &str, fp: &str, kind: SourceKind, policy: DefaultPolicy) {
        crate::company_tools_migrate::initialize_fixture(home, |writer| {
            writer.upsert_source(&ToolSource {
                server: server.into(), kind, display_name: None, enabled: true,
                auth_mode: AuthMode::Company, default_policy: policy, origin: Origin::Migrated,
                added_at: AT.into(), added_by: "fixture".into(), updated_at: AT.into(), updated_by: "fixture".into(),
            })?;
            writer.approve_fingerprint(server, fp, AT, "fixture")?;
            writer.assign(server, agent, AT, "fixture")
        }).unwrap();
    }

    pub(crate) fn mcp(home: &Path, agent: &str, server: &str) {
        let dir = home.join("agents").join(agent);
        std::fs::create_dir_all(&dir).unwrap();
        let def = json!({"command":"fixture-mcp", "args":[]});
        let path = dir.join(".mcp.json");
        let mut config: Value = std::fs::read(&path).ok().and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_else(|| json!({"mcpServers":{}}));
        config["mcpServers"][server] = def;
        std::fs::write(path, config.to_string()).unwrap();
        register_config(home, agent, &config, &duduclaw_core::resolve_duduclaw_bin());
    }

    pub(crate) fn register_config(home: &Path, agent: &str, config: &Value, exe: &Path) {
        duduclaw_core::identity_token::ensure_key(home).unwrap();
        let Some(servers) = config.get("mcpServers").and_then(Value::as_object) else { return; };
        for (server, def) in servers {
            if !is_valid_server_name(server) || duduclaw_core::mcp_proxy_rewrite::is_builtin_slot_name(server) { continue; }
            let bridge = def.get("args").and_then(Value::as_array).and_then(|a| a.first())
                .and_then(Value::as_str) == Some("mcp-remote-bridge");
            if bridge && crate::remote_mcp::store::get(home, agent, server).unwrap().is_none() {
                use crate::remote_mcp::store as remote;
                let secrets = remote::RemoteSecrets { url: "https://example.test/mcp".into(), ..Default::default() };
                remote::upsert(home, remote::RemoteServerRecord {
                    agent_id: agent.into(), server: server.into(), auth: remote::AuthKind::None,
                    host: "example.test".into(), status: remote::ConnStatus::Connected,
                    created_at: AT.into(), updated_at: AT.into(), access_expires_at: None,
                    has_refresh_token: false, server_stream: false, header_names: vec![],
                    secret_enc: remote::seal(home, &secrets).unwrap(),
                }).unwrap();
            }
            if let Some(fp) = mcp_fingerprint(home, agent, server, def, exe) {
                register(home, agent, server, &fp, if bridge { SourceKind::Remote } else { SourceKind::Stdio }, DefaultPolicy::Legacy);
            }
        }
    }
}
