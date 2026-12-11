//! External tool templates and assignment to the effective employee artifact.
use super::*;

fn definition(server: &str, value: &Value) -> Result<Value, String> {
    let mut value = value.clone();
    let map = value.as_object_mut().ok_or(REGISTRY_ERROR)?;
    let fields = ["name", "command", "args", "env", "url", "headers", "bearer_token", "allowed_tools", "denied_tools", "cwd", "enabled"];
    if map.keys().any(|k| !fields.contains(&k.as_str())) { return Err(REGISTRY_ERROR.into()); }
    if map.get("name").is_some_and(|v| v.as_str() != Some(server)) { return Err(REGISTRY_ERROR.into()); }
    map.insert("name".into(), json!(server));
    map.insert("enabled".into(), json!(true));
    let ext = parse(&value)?;
    if let Some(url) = &ext.url { crate::remote_mcp::url_policy::validate_remote_url(url).map_err(registry_error)?; }
    Ok(value)
}
fn parse(value: &Value) -> Result<crate::mcp_external::ExternalMcpServer, String> {
    let table: toml::Value = serde_json::from_value(json!({"mcp":{"external":[value]}})).map_err(registry_error)?;
    let raw = toml::to_string(&table).map_err(registry_error)?;
    let mut list = crate::mcp_external::parse_external_servers(&duduclaw_core::agent_toml::parse(&raw));
    if list.len() != 1 { return Err(REGISTRY_ERROR.into()); }
    Ok(list.remove(0))
}

pub(super) fn register(home: &Path, writer: &mut company_tools::store::RegistryWriter<'_>, server: &str,
    params: &Value, actor: &str, now: &str) -> Result<(), Unreadable>
{
    let definition = definition(server, &params["definition"]).map_err(Unreadable)?;
    company_tools::fingerprint::of_external(home, server, &definition)?;
    let auth = requested_auth(params, false, AuthMode::Company).map_err(Unreadable)?;
    if auth == AuthMode::Member { return Err(Unreadable("本機工具不支援每人授權。".into())); }
    let display = params.get("display_name").map(|v| v.as_str().filter(|s| super::super::config_commit::is_plain_text(s, 200))
        .map(str::to_string).ok_or_else(|| Unreadable("顯示名稱無效。".into()))).transpose()?;
    let sealed = crate::company_tool_definition::seal(home, server, SourceKind::External, &definition.to_string()).map_err(|_| Unreadable(REGISTRY_ERROR.into()))?;
    writer.set_meta(&format!("definition:{server}"), &sealed)?;
    writer.upsert_source(&ToolSource { server:server.into(), kind:SourceKind::External, display_name:display,
        enabled:true, auth_mode:auth, default_policy:crate::company_tools_install::new_server_policy(home), origin:Origin::Manual,
        added_at:now.into(), added_by:actor.into(), updated_at:now.into(), updated_by:actor.into() })
}

pub(super) fn assign(home: &Path, agent: &str, server: &str, params: &Value, actor: &str) -> Result<(), String> {
    let template = registry(home)?.meta(&format!("definition:{server}")).map_err(registry_error)?;
    let value = match template {
        Some(raw) => serde_json::from_str(&crate::company_tool_definition::open(home, server, SourceKind::External, &raw).map_err(|_| REGISTRY_ERROR)?).map_err(registry_error)?,
        None => params["definition"].clone(),
    };
    let mut value = definition(server, &value)?;
    company_tools::fingerprint::of_external(home, server, &value).map_err(registry_error)?;
    value["cwd"] = json!(home.join("agents").join(agent).canonicalize().map_err(registry_error)?);
    mcp_template::with_mcp_config_lock(&home.join("agents").join(agent).join(".mcp.json"), || {
        // Serialize actual artifact writers, just like removal. Registry write
        // prevents transport admission until every artifact and fingerprint agree.
        company_tools::store::write(home, |writer| {
            let source = writer.source(server)?.ok_or_else(|| Unreadable(REGISTRY_ERROR.into()))?;
            if !source.enabled || source.kind != SourceKind::External { return Err(Unreadable(REGISTRY_ERROR.into())); }
            protect_secrets(home, agent, server, &mut value).map_err(Unreadable)?;
            let ext = parse(&value).map_err(Unreadable)?;
            let fp = crate::company_tools_gate::external_fingerprint(home, agent, &ext).ok_or_else(|| Unreadable(REGISTRY_ERROR.into()))?;
            let at = chrono::Utc::now().to_rfc3339();
            writer.approve_fingerprint(server, &fp, &at, actor)?;
            writer.assign(server, agent, &at, actor)?;
            for path in [home.join("agents").join(agent).join("agent.toml"), duduclaw_core::preset::agent_resolved_path(home, agent)] {
                let Some(raw) = regular_text(&path).map_err(Unreadable)? else { continue; };
                let updated = insert(&raw, server, &value).map_err(Unreadable)?;
                super::super::config_commit::commit_text_locked(&path,
                    &super::super::config_commit::content_hash(&raw), &updated).map_err(|_| Unreadable(REGISTRY_ERROR.into()))?;
            }
            let actual = current_fingerprint(home, agent, server, SourceKind::External).map_err(Unreadable)?;
            if actual != fp { return Err(Unreadable(REGISTRY_ERROR.into())); }
            Ok(())
        }).map_err(registry_error)
    })
}

fn insert(raw: &str, server: &str, value: &Value) -> Result<String, String> {
    let mut doc: toml_edit::DocumentMut = raw.parse().map_err(registry_error)?;
    let table: toml::Value = serde_json::from_value(json!({"mcp":{"external":[value]}})).map_err(registry_error)?;
    let input: toml_edit::DocumentMut = toml::to_string(&table).map_err(registry_error)?.parse().map_err(registry_error)?;
    let incoming = input["mcp"]["external"].as_array_of_tables().ok_or(REGISTRY_ERROR)?.get(0).ok_or(REGISTRY_ERROR)?.clone();
    if doc.get("mcp").is_none() { doc["mcp"] = toml_edit::Item::Table(toml_edit::Table::new()); }
    let mcp = doc.get_mut("mcp").and_then(toml_edit::Item::as_table_mut).ok_or(REGISTRY_ERROR)?;
    if mcp.get("external").is_none() { mcp["external"] = toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new()); }
    let list = mcp.get_mut("external").and_then(toml_edit::Item::as_array_of_tables_mut).ok_or(REGISTRY_ERROR)?;
    list.retain(|entry| entry.get("name").and_then(toml_edit::Item::as_str) != Some(server));
    list.push(incoming);
    Ok(doc.to_string())
}

fn protect_secrets(home: &Path, agent: &str, server: &str, value: &mut Value) -> Result<(), String> {
    let mut secrets = serde_json::Map::new();
    for field in ["env", "headers"] {
        if let Some(map) = value.get(field).and_then(Value::as_object) {
            for (key, val) in map {
                let raw = val.as_str().ok_or(REGISTRY_ERROR)?;
                if !matches!(raw.split_once("://").map(|p| p.0), Some("secret" | "env" | "oauth")) {
                    secrets.insert(crate::mcp_external::company_secret_key(field, key), val.clone());
                }
            }
        }
    }
    if let Some(raw) = value["bearer_token"].as_str() {
        if !matches!(raw.split_once("://").map(|p| p.0), Some("secret" | "env" | "oauth")) {
            secrets.insert("EXTERNAL_BEARER".into(), json!(raw));
        }
    }
    let refs = duduclaw_security::mcp_secret_store::store_mcp_env(home, agent, server, &secrets).map_err(registry_error)?;
    for field in ["env", "headers"] {
        if let Some(map) = value.get_mut(field).and_then(Value::as_object_mut) {
            for (key, val) in map { if let Some(reference) = refs.get(&crate::mcp_external::company_secret_key(field, key)) { *val = reference.clone(); } }
        }
    }
    if let Some(reference) = refs.get("EXTERNAL_BEARER") { value["bearer_token"] = reference.clone(); }
    Ok(())
}
