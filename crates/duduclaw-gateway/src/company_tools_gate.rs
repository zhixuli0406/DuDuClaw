//! Company registration for the actual upstream, before credentials or proxies
//! are injected. No name, annotation or caller-provided flag grants an exemption.
use std::path::Path;
use std::path::PathBuf;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use duduclaw_core::company_tools::{CompanySourceView, CompanyTools, fingerprint};
use serde_json::{json, Value};

pub(crate) fn view(home: &Path, agent: &str, server: &str, fp: Option<&str>) -> CompanySourceView {
    let Ok(registry) = CompanyTools::load(home) else { return CompanySourceView::Unreadable; };
    // An invalid definition must never turn into the no-fingerprint projection.
    registry.source_view(server, agent, Some(fp.unwrap_or("")))
}

/// Policy state for the same raw definition consumed by the runtime gate.
pub fn policy_denial(home: &Path, agent: &str, server: &str, def: &Value, exe: &Path)
    -> Option<&'static str>
{
    if duduclaw_core::mcp_proxy_rewrite::is_builtin_slot_name(server) { return None; }
    let fp = mcp_fingerprint(home, agent, server, def, exe);
    view(home, agent, server, fp.as_deref()).denial_reason()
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
        let agent = safe_notice_label(agent);
        let server = safe_notice_label(server);
        duduclaw_security::audit::append_audit_event(home,
            &duduclaw_security::audit::AuditEvent::new("company_tool_dropped", &agent,
                duduclaw_security::audit::Severity::Warning,
                json!({"agent":agent,"server":server,"reason":reason})));
        if first_notice(home, &agent, &server, reason) {
            tracing::warn!(agent = %agent, server = %server, reason,
                "MCP server blocked by company tools policy; approve it in Dashboard -> Company Tools");
            append_activity(home, &agent, &server, Some(reason));
        }
    }
}

fn safe_notice_label(label: &str) -> String {
    use duduclaw_core::mcp_start_status::safe_label;
    let masked = duduclaw_redaction::token::mask_tokens_for_display(label);
    safe_label(&duduclaw_security::credential_detect::mask(&masked))
}

type NoticeKey = (PathBuf, String, String, &'static str);
static NOTICES: LazyLock<Mutex<HashMap<NoticeKey, Instant>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn first_notice(home: &Path, agent: &str, server: &str, reason: &'static str) -> bool {
    let now = Instant::now();
    let key = (home.to_owned(), agent.to_owned(), server.to_owned(), reason);
    let Ok(mut notices) = NOTICES.lock() else { return false; };
    notices.retain(|_, last| now.duration_since(*last) < Duration::from_secs(300));
    if notices.len() >= 2048 || notices.contains_key(&key) { return false; }
    notices.insert(key, now);
    true
}

fn activity_summary(home: &Path, server: &str, reason: Option<&str>) -> String {
    use crate::trigger_route::texts::{Lang, lang_for};
    let lang = lang_for(home);
    let localized = reason.map(|reason| match (lang, reason) {
        (Lang::ZhTw, "registry_unreadable") => "\u{7121}\u{6cd5}\u{8b80}\u{53d6}\u{6e05}\u{55ae}",
        (Lang::Ja, "registry_unreadable") => "\u{4e00}\u{89a7}\u{3092}\u{53c2}\u{7167}\u{3067}\u{304d}\u{306a}\u{3044}",
        (Lang::ZhTw, "not_registered") => "\u{5c1a}\u{672a}\u{767b}\u{8a18}",
        (Lang::Ja, "not_registered") => "\u{672a}\u{767b}\u{9332}",
        (Lang::ZhTw, "disabled") => "\u{5df2}\u{505c}\u{7528}",
        (Lang::Ja, "disabled") => "\u{7121}\u{52b9}",
        (Lang::ZhTw, "not_assigned") => "\u{5c1a}\u{672a}\u{6307}\u{6d3e}",
        (Lang::Ja, "not_assigned") => "\u{672a}\u{5272}\u{308a}\u{5f53}\u{3066}",
        (Lang::ZhTw, "fingerprint") => "\u{5b9a}\u{7fa9}\u{5df2}\u{8b8a}\u{66f4}",
        (Lang::Ja, "fingerprint") => "\u{5b9a}\u{7fa9}\u{304c}\u{5909}\u{66f4}\u{3055}\u{308c}\u{305f}",
        _ => reason,
    });
    match (lang, localized) {
        (Lang::ZhTw, Some(reason)) => format!("\u{672c}\u{6a5f} MCP \u{5de5}\u{5177}\u{300c}{server}\u{300d}\u{56e0}\u{516c}\u{53f8}\u{5de5}\u{5177}\u{653f}\u{7b56}\u{ff08}{reason}\u{ff09}\u{672a}\u{555f}\u{52d5}\u{ff0c}\u{8acb}\u{81f3}\u{300c}\u{516c}\u{53f8}\u{5de5}\u{5177}\u{300d}\u{9801}\u{9762}\u{6aa2}\u{8996}\u{4e26}\u{6838}\u{51c6}\u{3002}"),
        (Lang::Ja, Some(reason)) => format!("\u{30ed}\u{30fc}\u{30ab}\u{30eb} MCP \u{30c4}\u{30fc}\u{30eb}\u{300c}{server}\u{300d}\u{306f}\u{4f1a}\u{793e}\u{30c4}\u{30fc}\u{30eb}\u{30dd}\u{30ea}\u{30b7}\u{30fc}\u{ff08}{reason}\u{ff09}\u{306b}\u{3088}\u{3063}\u{3066}\u{30d6}\u{30ed}\u{30c3}\u{30af}\u{3055}\u{308c}\u{307e}\u{3057}\u{305f}\u{3002}\u{4f1a}\u{793e}\u{30c4}\u{30fc}\u{30eb}\u{753b}\u{9762}\u{3067}\u{78ba}\u{8a8d}\u{3057}\u{3066}\u{304f}\u{3060}\u{3055}\u{3044}\u{3002}"),
        (_, Some(reason)) => format!("Local MCP tool {server} was blocked by company tools policy ({reason}). Review it in Company Tools."),
        (Lang::ZhTw, None) => format!("\u{5df2}\u{767b}\u{8a18}\u{4e26}\u{6307}\u{6d3e}\u{672c}\u{6a5f} MCP \u{5de5}\u{5177}\u{300c}{server}\u{300d}\u{3002}"),
        (Lang::Ja, None) => format!("\u{30ed}\u{30fc}\u{30ab}\u{30eb} MCP \u{30c4}\u{30fc}\u{30eb}\u{300c}{server}\u{300d}\u{3092}\u{767b}\u{9332}\u{3057}\u{3066}\u{5272}\u{308a}\u{5f53}\u{3066}\u{307e}\u{3057}\u{305f}\u{3002}"),
        (_, None) => format!("Registered and assigned local MCP tool {server}."),
    }
}

pub(crate) fn append_activity(home: &Path, agent: &str, server: &str, reason: Option<&'static str>) {
    static ACTIVITY_WRITES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let Ok(runtime) = tokio::runtime::Handle::try_current() else { return; };
    let (home, agent, server) = (home.to_owned(), safe_notice_label(agent), safe_notice_label(server));
    runtime.spawn(async move {
        let Ok(_permit) = ACTIVITY_WRITES.acquire().await else { return; };
        let row = crate::task_store::ActivityRow {
            id: uuid::Uuid::new_v4().to_string(),
            event_type: if reason.is_some() {"company_tool_blocked"} else {"company_tool_batch_adopted"}.into(),
            agent_id: agent,
            task_id: None,
            summary: activity_summary(&home, &server, reason),
            timestamp: chrono::Utc::now().to_rfc3339(),
            metadata: Some(json!({"server":server,"reason":reason}).to_string()),
        };
        let result = tokio::task::spawn_blocking(move || crate::task_store::TaskStore::open(&home)).await;
        if let Ok(Ok(store)) = result && store.append_activity(&row).await.is_ok() {
            return;
        }
        tracing::debug!("Could not append company tool activity");
    });
}

/// Built-in slots are subsequently replaced/validated by the existing rewrite.
/// All other definitions, including names resembling Google, require approval.
pub(crate) fn strip_mcp_config(home: &Path, agent: &str, parsed: &Value, exe: &Path) -> Value {
    strip_mcp_config_with_notice(home, agent, parsed, exe, true)
}

fn strip_mcp_config_with_notice(home: &Path, agent: &str, parsed: &Value, exe: &Path, notify: bool) -> Value {
    let mut filtered = parsed.clone();
    if let Some(servers) = filtered.get_mut("mcpServers").and_then(Value::as_object_mut) {
        servers.retain(|server, def| {
            if duduclaw_core::mcp_proxy_rewrite::is_builtin_slot_name(server) { return true; }
            let fp = mcp_fingerprint(home, agent, server, def, exe);
            let state = view(home, agent, server, fp.as_deref());
            if notify { audit_drop(home, agent, server, state); }
            state.denial_reason().is_none()
        });
    }
    filtered
}

/// Apply the company restriction only after the existing rewrite has validated
/// the original artifact. A denied registration must not mask a malformed config.
pub(crate) fn filter_rewritten(home: &Path, agent: &str, parsed: &Value, rewritten: &mut Value, exe: &Path) {
    filter_rewritten_with_notice(home, agent, parsed, rewritten, exe, true);
}

pub(crate) fn filter_rewritten_with_notice(
    home: &Path, agent: &str, parsed: &Value, rewritten: &mut Value, exe: &Path, notify: bool,
) {
    let allowed = if notify {
        strip_mcp_config(home, agent, parsed, exe)
    } else {
        strip_mcp_config_with_notice(home, agent, parsed, exe, false)
    };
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
