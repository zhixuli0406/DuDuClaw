//! Admin company-tool lifecycle. Only safe projections cross the RPC boundary.
use super::*;
use std::path::{Path, PathBuf};
use duduclaw_agent::mcp_template::{self, McpServerDef};
use duduclaw_core::company_tools::{self, AuthMode, CompanyTools, Origin, SourceKind, ToolSource, Unreadable};

pub(super) const METHODS: &[&str] = &[
    "company_tools.list", "company_tools.enable", "company_tools.disable",
    "company_tools.assign", "company_tools.unassign", "company_tools.reconfirm",
    "company_tools.approve_cwd", "company_tools.set_auth_mode", "company_tools.refresh_tools",
    "company_tools.rebuild", "company_tools.remove",
    "company_tools.scan_unmanaged", "company_tools.adopt_batch",
];

const REGISTRY_ERROR: &str = "無法更新公司工具清單，請檢查清單與員工設定後重試。";
const REMOTE_PENDING: &str = "請先設定遠端公司工具的 OAuth 定義。";
#[path = "company_tools_remote.rs"]
mod remote;
#[path = "company_tools_external.rs"]
mod external;
#[path = "company_tools_unmanaged.rs"]
pub(super) mod unmanaged;
const CWD_REVIEW: &str = "工作目錄仍不符合員工目錄所有權規則，請先修正目錄或設定，再確認目前的設定。";

fn registry_error(_: impl std::fmt::Display) -> String { REGISTRY_ERROR.into() }
fn registry(home: &Path) -> Result<CompanyTools, String> { CompanyTools::load(home).map_err(registry_error) }
fn source(home: &Path, server: &str) -> Result<ToolSource, String> {
    registry(home)?.source(server).map_err(registry_error)?.ok_or_else(|| "尚未加入這個工具。".into())
}
fn server_param(params: &Value) -> Result<&str, String> {
    let server = params.get("server").and_then(Value::as_str).filter(|s| !s.trim().is_empty())
        .ok_or("Specify a tool name (server).")?;
    if !company_tools::is_valid_server_name(server) || matches!(server, "." | "..")
        || duduclaw_core::mcp_proxy_rewrite::is_builtin_slot_name(server)
    {
        return Err("Tool names must use 1-64 letters, digits, dots, underscores or hyphens and cannot be reserved.".into());
    }
    Ok(server)
}
fn agent_param<'a>(home: &Path, params: &'a Value, ctx: &UserContext) -> Result<&'a str, String> {
    let agent = params.get("agent_id").and_then(Value::as_str)
        .filter(|s| duduclaw_core::is_valid_agent_id(s) && !duduclaw_core::is_internal_agent_dir(s)
            && !crate::ephemeral::is_ephemeral_id(s)).ok_or("請指定有效的 AI 員工。")?;
    if ctx.hides_agent(agent) { return Err("permission denied".into()); }
    if !unmanaged::employee_dir(home, agent).is_ok_and(|dir| dir.is_some()) {
        return Err("找不到 AI 員工。".into());
    }
    Ok(agent)
}
fn audit(home: &Path, event: &str, actor: &str, server: &str, agent: Option<&str>, mut details: Value) {
    details["actor"] = json!(actor);
    details["server"] = json!(server);
    details["agent"] = json!(agent);
    if details.get("kind").is_none() {
        details["kind"] = source(home, server).ok().map(|s| json!(s.kind)).unwrap_or(Value::Null);
    }
    duduclaw_security::audit::append_audit_event(home,
        &duduclaw_security::audit::AuditEvent::new(event, agent.unwrap_or("system"),
            duduclaw_security::audit::Severity::Info, details));
}

fn requested_auth(params: &Value, personal: bool, fallback: AuthMode) -> Result<AuthMode, String> {
    let mode = match params.get("auth_mode") {
        None => fallback,
        Some(value) => serde_json::from_value(value.clone()).map_err(|_| "授權方式無效。")?,
    };
    if personal && mode == AuthMode::Member { return Err("個人版的遠端工具使用公司共用授權。".into()); }
    Ok(mode)
}
fn shared_risk(before: Option<AuthMode>, after: AuthMode, params: &Value) -> Result<(), String> {
    if after == AuthMode::Company && before != Some(AuthMode::Company)
        && params.get("acknowledge_shared_risk").and_then(Value::as_bool) != Some(true) {
        return Err("請先確認：所有同仁透過 AI 員工使用此工具時，都會使用同一個帳號的權限。".into());
    }
    Ok(())
}

impl MethodHandler {
    pub(crate) async fn handle_company_tools_rpc(&self, method: &str, params: Value, ctx: &UserContext) -> WsFrame {
        if let Err(e) = acl::require_role(ctx, UserRole::Admin) { return WsFrame::error_response("", &e); }
        if !METHODS.contains(&method) { return WsFrame::error_response("", "不支援此公司工具操作。"); }
        if super::system_update_config::require_live_admin_at_commit(&self.home_dir, ctx).is_err() {
            return WsFrame::error_response("", "admin_required");
        }
        let personal = self.resolve_edition_profile().await.is_personal();
        if method == "company_tools.refresh_tools" {
            return self.refresh_company_tools(&params, ctx).await;
        }
        if method == "company_tools.enable" && (params["kind"] == "remote"
            || params.get("state").is_some() || params.get("url").is_some()
            || (params.get("definition").is_some() && params["server"].as_str()
                .is_some_and(|s| source(&self.home_dir, s).is_ok_and(|s| s.kind == SourceKind::Remote)))) {
            return remote::enable(self, &params, ctx, personal).await;
        }
        if method == "company_tools.set_auth_mode" && params["auth_mode"] == "member" {
            return remote::set_member_mode(self, &params, ctx, personal).await;
        }
        let probe_target = if method == "company_tools.assign" {
            Some((params["agent_id"].as_str().unwrap_or("").to_owned(), params["server"].as_str().unwrap_or("").to_owned()))
        } else { None };
        let catalog = if method == "company_tools.list" {
            self.full_marketplace_catalog().await.into_iter().map(|item| {
                // Never serialize default_def or remote hints: even user catalog
                // argv, URL paths, queries and fragments may contain credentials.
                json!({"id":item.id,"name":item.name,"description":item.description,
                    "category":item.category,"requires_oauth":item.requires_oauth,
                    "required_env":item.required_env,"remote":item.remote.is_some()})
            }).collect()
        } else { Vec::<Value>::new() };
        let caller = ctx.clone();
        let home = self.home_dir.clone();
        let ctx = ctx.clone();
        let method = method.to_owned();
        let result = tokio::task::spawn_blocking(move || -> Result<(Value, Vec<crate::remote_mcp::connect::RevocationTarget>), String> {
            let mut revocations = Vec::new();
            let value = match method.as_str() {
                "company_tools.list" => list(&home, personal, catalog, &ctx),
                "company_tools.scan_unmanaged" => unmanaged::scan(&home, &params, &ctx),
                "company_tools.adopt_batch" => unmanaged::adopt(&home, &params, &ctx),
                "company_tools.rebuild" => {
                    if params.get("confirmed").and_then(Value::as_bool) != Some(true) {
                        return Err("重新建立可能重新啟用既有工具，請再次確認。".into());
                    }
                    // Discard is an additional explicit confirmation, never an
                    // automatic fallback when the normal upgrade retry fails.
                    let report = match params.get("discard_old_registry") {
                        None | Some(Value::Bool(false)) => crate::company_tools_migrate::rebuild(&home, &ctx, true),
                        Some(Value::Bool(true)) => {
                            if params.get("discard_confirmed").and_then(Value::as_bool) != Some(true) {
                                return Err("Confirm discarding the old company tools registry separately.".into());
                            }
                            crate::company_tools_migrate::discard_and_rebuild(&home, &ctx, true, true)
                        }
                        _ => return Err("放棄舊清單的選項無效。".into()),
                    }.map_err(registry_error)?;
                    Ok(json!({"success":true,"report":report}))
                }
                _ => {
                    super::system_update_config::require_live_admin_at_commit(&home, &ctx)
                        .map_err(|_| "admin_required")?;
                    mutate_with_revocations(&home, &method, &params, &ctx, personal, &mut revocations, true)
                },
            }?;
            Ok((value, revocations))
        }).await;
        match result {
            Ok(Ok((mut value, revocations))) => {
                let mut outcomes = Vec::new();
                for target in revocations { outcomes.push(crate::remote_mcp::company_connect::revoke(Some(target)).await); }
                if !outcomes.is_empty() { value["member_provider_revocations"] = json!(outcomes); }
                if let Some((agent, server)) = probe_target {
                    if source(&self.home_dir, &server).is_ok_and(|s| s.kind != SourceKind::Stdio) {
                        let probe = remote::probe(self, &agent, &server, &caller).await;
                        value["probe"] = probe.unwrap_or_else(|_| json!({"ok":false,"reason":"請確認連線及員工設定後重試。"}));
                    }
                }
                WsFrame::ok_response("", value)
            },
            Ok(Err(error)) => WsFrame::error_response("", &error),
            Err(_) => WsFrame::error_response("", REGISTRY_ERROR),
        }
    }

    async fn refresh_company_tools(&self, params: &Value, ctx: &UserContext) -> WsFrame {
        let target = (|| {
            let server = server_param(params)?;
            let agent = agent_param(&self.home_dir, params, ctx)?;
            let source = source(&self.home_dir, server)?;
            let fp = current_fingerprint(&self.home_dir, agent, server, source.kind)?;
            if registry(&self.home_dir)?.source_view(server, agent, Some(&fp)).denial_reason().is_some() {
                return Err("工具尚未啟用、指派或確認目前的設定。".into());
            }
            Ok::<_, String>((agent.to_owned(), server.to_owned()))
        })();
        match target {
            Err(error) => WsFrame::error_response("", &error),
            Ok((agent, server)) => {
                match remote::probe(self, &agent, &server, ctx).await {
                    Ok(value) => WsFrame::ok_response("", value),
                    Err(error) => WsFrame::error_response("", &error),
                }
            }
        }
    }
}

pub(super) fn current_fingerprint(home: &Path, agent: &str, server: &str, kind: SourceKind) -> Result<String, String> {
    if kind == SourceKind::External {
        let dir = home.join("agents").join(agent);
        let raw = duduclaw_core::agent_toml::read_effective_text(&dir).map_err(registry_error)?;
        // Validate the source spelling before the runtime parser can discard an
        // invalid cwd. Match the materialized preset artifact used at runtime.
        let doc: toml::Table = raw.parse().map_err(registry_error)?;
        if let Some(entries) = doc.get("mcp").and_then(|v| v.get("external")).and_then(toml::Value::as_array) {
            for entry in entries.iter().filter(|v| v.get("name").and_then(toml::Value::as_str) == Some(server)) {
                let def = serde_json::to_value(entry).map_err(registry_error)?;
                company_tools::fingerprint::authorized_cwd(home, agent, &def).map_err(|_| CWD_REVIEW)?;
            }
        }
        let entries = crate::mcp_external::parse_external_servers(&duduclaw_core::agent_toml::parse(&raw));
        let mut matching = entries.iter().filter(|ext| ext.name == server);
        let ext = matching.next().ok_or("找不到目前生效的工具定義。")?;
        if matching.next().is_some() { return Err("工具定義重複，請先修正。".into()); }
        company_tools::fingerprint::authorized_cwd(home, agent, &ext.registration_definition).map_err(|_| CWD_REVIEW)?;
        crate::company_tools_gate::external_fingerprint(home, agent, ext).ok_or_else(|| REGISTRY_ERROR.into())
    } else {
        let def = crate::company_tools_gate::current_mcp_definition(home, agent, server)
            .ok_or("找不到目前生效的工具定義。")?;
        company_tools::fingerprint::authorized_cwd(home, agent, &def).map_err(|_| CWD_REVIEW)?;
        if kind == SourceKind::Remote
            && crate::remote_mcp::bridge_def::installed_target(&def).as_ref() != Some(&(agent.into(), server.into())) {
            return Err("遠端工具的員工或伺服器不符。".into());
        }
        crate::company_tools_gate::mcp_fingerprint(home, agent, server, &def,
            &duduclaw_core::resolve_duduclaw_bin()).ok_or_else(|| REGISTRY_ERROR.into())
    }
}

fn list(home: &Path, personal: bool, catalog: Vec<Value>, ctx: &UserContext) -> Result<Value, String> {
    let status = crate::company_tools_migrate::registry_status(home);
    let mut sources = Vec::new();
    if status.registry_state == crate::company_tools_migrate::RegistryState::Ok {
        let registry = registry(home)?;
        for source in registry.sources().map_err(registry_error)? {
            let agents = registry.assigned_agents(&source.server).map_err(registry_error)?;
            let mut mismatch = Vec::new();
            let mut review = Vec::new();
            let mut fingerprints = serde_json::Map::new();
            for agent in &agents {
                if ctx.hides_agent(agent) { continue; }
                match current_fingerprint(home, agent, &source.server, source.kind) {
                    Ok(fp) => {
                        if !registry.fingerprint_approved(&source.server, &fp).map_err(registry_error)? { mismatch.push(agent.clone()); }
                        fingerprints.insert(agent.clone(), json!(fp));
                    }
                    Err(error) => {
                        mismatch.push(agent.clone());
                        if error == CWD_REVIEW { review.push(agent.clone()); }
                    }
                }
            }
            let snapshot = registry.snapshot_summary(&source.server).map_err(registry_error)?;
            let visible: Vec<_> = agents.into_iter().filter(|a| !ctx.hides_agent(a)).collect();
            let mut row = json!({"server":source.server,"display_name":source.display_name,
                "kind":source.kind,"enabled":source.enabled,"auth_mode":source.auth_mode,
                "default_policy":source.default_policy,"origin":source.origin,
                "assigned_agents":visible,"fingerprint_mismatch_agents":mismatch,
                "cwd_needs_admin_review":review,"current_fingerprints":fingerprints,
                "tools_seen_at":snapshot.as_ref().map(|s| &s.0),"tool_count":snapshot.as_ref().map(|s| s.1),
                "platform_supported":remote::platform_supported(home, &source, &visible),
                "definition":{"url":"reference","headers":"reference","bearer_token":"reference"}});
            if !personal { row["member_connected_count"] = json!(remote::connected_count(home, &source.server)?); }
            sources.push(row);
        }
    }
    let config = std::fs::read_to_string(home.join("config.toml")).ok().and_then(|s| s.parse::<toml::Table>().ok());
    let builtin: Vec<_> = ["google", "github", "odoo"].into_iter().map(|name| {
        let key = if name == "google" { "google_workspace" } else { name };
        let enabled = config.as_ref().and_then(|c| c.get("integrations")).and_then(|c| c.get(key))
            .and_then(toml::Value::as_bool).unwrap_or(false);
        json!({"name":name,"enabled":enabled})
    }).collect();
    // Migration/recovery diagnostics may originate in a TOML parser and include
    // source lines. Expose only fixed state messages, never the stored error.
    let admin_error = match status.registry_state {
        crate::company_tools_migrate::RegistryState::Ok => None,
        crate::company_tools_migrate::RegistryState::Missing => Some("公司工具清單遺失，請還原備份或確認後重新建立。"),
        crate::company_tools_migrate::RegistryState::Unreadable => Some("公司工具清單無法讀取，請還原備份或確認後重新建立。"),
        crate::company_tools_migrate::RegistryState::MigrationFailed => Some("公司工具清單建立失敗，請檢查設定後重試。"),
    };
    Ok(json!({"builtin":builtin,"sources":sources,"catalog":catalog,
        "registry_state":status.registry_state,"admin_error":admin_error,
        "unmanaged_blocked_summary":unmanaged::summary(home, ctx)?}))
}

fn mutate(home: &Path, method: &str, params: &Value, ctx: &UserContext, personal: bool) -> Result<Value, String> {
    mutate_with_revocations(home, method, params, ctx, personal, &mut Vec::new(), false)
}

fn mutate_with_revocations(home: &Path, method: &str, params: &Value, ctx: &UserContext, personal: bool,
    revocations: &mut Vec<crate::remote_mcp::connect::RevocationTarget>, live: bool) -> Result<Value, String> {
    let server = server_param(params)?;
    let authorize = || -> Result<(), String> {
        if live {
            super::system_update_config::require_live_admin_at_commit(home, ctx)
                .map_err(|_| "admin_required")?;
        }
        Ok(())
    };
    if live {
        use duduclaw_security::audit::{AuditEvent, Severity, try_append_audit_event};
        try_append_audit_event(home, &AuditEvent::new("company_tool_mutation_requested", "system",
            Severity::Info, json!({"actor":ctx.user_id,"server":server,"method":method})))
            .map_err(|_| "Company tools audit unavailable")?;
    }
    let actor = &ctx.user_id;
    let now = chrono::Utc::now().to_rfc3339();
    match method {
        "company_tools.enable" => {
            company_tools::store::write(home, |writer| {
                authorize().map_err(Unreadable)?;
                let mut source = match writer.source(server)? {
                    Some(source) => source,
                    None => {
                        let kind: SourceKind = serde_json::from_value(params["kind"].clone())
                            .map_err(|_| Unreadable("請指定工具類型。".into()))?;
                        if kind == SourceKind::Remote { return Err(Unreadable(REMOTE_PENDING.into())); }
                        if kind == SourceKind::External {
                            return external::register(home, writer, server, params, actor, &now);
                        }
                        let mut def: McpServerDef = serde_json::from_value(params["definition"].clone())
                            .map_err(|_| Unreadable("工具定義無效。".into()))?;
                        if crate::remote_mcp::bridge_def::is_bridge_def(&def) { return Err(Unreadable(REMOTE_PENDING.into())); }
                        if def.cwd.is_some() {
                            return Err(Unreadable(unmanaged::UNSAFE_DEFINITION.into()));
                        }
                        unmanaged::normalize_command(server, &mut def)
                            .map_err(|_| Unreadable(unmanaged::UNSAFE_DEFINITION.into()))?;
                        company_tools::fingerprint::of_mcp(home, server, &params["definition"],
                            &duduclaw_core::resolve_duduclaw_bin(), None)?;
                        let auth = requested_auth(params, personal, AuthMode::Company).map_err(Unreadable)?;
                        if auth == AuthMode::Member { return Err(Unreadable("本機工具不支援每人授權。".into())); }
                        let display_name = params.get("display_name").map(|v| v.as_str()
                            .filter(|s| super::config_commit::is_plain_text(s, 200))
                            .map(str::to_owned).ok_or_else(|| Unreadable("顯示名稱無效。".into()))).transpose()?;
                        // Keep an unassigned stdio template encrypted; list never
                        // returns it. The install wrapper protects env on assign.
                        let sealed = crate::company_tool_definition::seal(home, server, SourceKind::Stdio, &serde_json::to_string(&def)
                            .map_err(|_| Unreadable(REGISTRY_ERROR.into()))?)
                            .map_err(|_| Unreadable(REGISTRY_ERROR.into()))?;
                        writer.set_meta(&format!("definition:{server}"), &sealed)?;
                        ToolSource { server:server.into(), kind, display_name, enabled:true, auth_mode:auth,
                            default_policy:crate::company_tools_install::new_server_policy(home), origin:Origin::Manual,
                            added_at:now.clone(),added_by:actor.clone(),updated_at:now.clone(),updated_by:actor.clone() }
                    }
                };
                // Enabling is separate from approving changed definitions. It
                // never creates a fingerprint or clears a cwd review.
                source.enabled = true;
                source.updated_at = now.clone(); source.updated_by = actor.clone();
                writer.upsert_source(&source)
            }).map_err(|e| safe_mutation_error(&e))?;
            audit(home, "company_tool_enabled", actor, server, None, json!({}));
        }
        "company_tools.disable" | "company_tools.set_auth_mode" => {
            let changed_auth = company_tools::store::write(home, |writer| {
                let mut source = writer.source(server)?.ok_or_else(|| Unreadable(REGISTRY_ERROR.into()))?;
                if method == "company_tools.disable" { source.enabled = false; }
                else {
                    let after = requested_auth(params, personal, source.auth_mode).map_err(Unreadable)?;
                    if params.get("auth_mode").is_none() { return Err(Unreadable("請指定授權方式。".into())); }
                    if source.kind != SourceKind::Remote { return Err(Unreadable("只有遠端工具可以切換授權方式。".into())); }
                    shared_risk(Some(source.auth_mode), after, params).map_err(Unreadable)?;
                    let before = source.auth_mode;
                    if before != AuthMode::Company && after == AuthMode::Company {
                        // Durably record the acknowledgement before publishing
                        // shared authority. A failed DB commit leaves an honest
                        // acknowledgement event, not a claimed mode change.
                        duduclaw_security::audit::try_append_audit_event(home,
                            &duduclaw_security::audit::AuditEvent::new("company_tool_shared_risk_acknowledged", "system",
                                duduclaw_security::audit::Severity::Info,
                                json!({"actor":actor,"server":server,"kind":source.kind,
                                    "before":before,"after":after,"acknowledge_shared_risk":true})))
                            .map_err(|_| Unreadable(REGISTRY_ERROR.into()))?;
                    }
                    if before != after {
                        remote::switch_mode(home, server, after).map_err(Unreadable)?;
                        writer.clear_server_consents(server)?;
                        crate::remote_mcp::company_connect::cancel(home, None, server);
                    }
                    source.auth_mode = after;
                    source.updated_at = now.clone(); source.updated_by = actor.clone();
                    writer.upsert_source(&source)?;
                    return Ok(Some((before, after)));
                }
                source.updated_at = now.clone(); source.updated_by = actor.clone();
                writer.upsert_source(&source)?;
                Ok(None)
            }).map_err(|e| safe_mutation_error(&e))?;
            if let Some((before, after)) = changed_auth {
                audit(home, "company_tool_auth_mode_changed", actor, server, None,
                    json!({"before":before,"after":after,"acknowledge_shared_risk":params.get("acknowledge_shared_risk").and_then(Value::as_bool) == Some(true)}));
            }
            if method == "company_tools.disable" { audit(home, "company_tool_disabled", actor, server, None, json!({})); }
        }
        "company_tools.assign" => {
            let agent = agent_param(home, params, ctx)?;
            let source = source(home, server)?;
            if !source.enabled { return Err("請先啟用此工具。".into()); }
            if source.kind == SourceKind::External {
                external::assign(home, agent, server, params, actor)?;
                audit(home, "company_tool_assigned", actor, server, Some(agent), json!({"kind":source.kind}));
                return Ok(json!({"success":true}));
            }
            if source.kind == SourceKind::Remote {
                crate::remote_mcp::company_store::load_definition(home, server).map_err(registry_error)?;
                let def = crate::remote_mcp::bridge_def::installed_def(home, agent, server).map_err(registry_error)?;
                crate::company_tools_install::install_to_agent(home, agent, server, &def, actor, Origin::Remote).map_err(registry_error)?;
                audit(home, "company_tool_assigned", actor, server, Some(agent), json!({"kind":source.kind}));
                return Ok(json!({"success":true}));
            }
            let raw = registry(home)?.meta(&format!("definition:{server}")).map_err(registry_error)?
                .map(|s| crate::company_tool_definition::open(home, server, SourceKind::Stdio, &s).map_err(|_| REGISTRY_ERROR))
                .transpose()?;
            let mut def: McpServerDef = match raw {
                Some(raw) => serde_json::from_str(&raw).map_err(registry_error)?,
                None => {
                    // Migrated sources have no company template. Require an
                    // explicit definition, rather than choosing another agent's.
                    serde_json::from_value(params["definition"].clone()).map_err(|_| "請提供要指派的工具定義。")?
                }
            };
            if crate::remote_mcp::bridge_def::is_bridge_def(&def) { return Err(REMOTE_PENDING.into()); }
            def.cwd = None;
            unmanaged::normalize_command(server, &mut def).map_err(|_| unmanaged::UNSAFE_DEFINITION)?;
            crate::company_tools_install::install_with_review(home, agent, server, actor, Origin::Manual,
                Default::default(), || Ok(def), authorize)
                .map_err(|error| if error == "admin_required" { error } else { registry_error(error) })?;
            audit(home, "company_tool_assigned", actor, server, Some(agent), json!({"kind":source.kind}));
        }
        "company_tools.reconfirm" | "company_tools.approve_cwd" => {
            let agent = agent_param(home, params, ctx)?;
            let path = home.join("agents").join(agent).join(".mcp.json");
            mcp_template::with_mcp_config_lock(&path, || {
                company_tools::store::write(home, |writer| {
                    let source = writer.source(server)?.ok_or_else(|| Unreadable(REGISTRY_ERROR.into()))?;
                    if !registry(home).map_err(Unreadable)?.assigned_agents(server)?.iter().any(|id| id == agent) {
                        return Err(Unreadable("請先指派此工具給員工。".into()));
                    }
                    let fp = current_fingerprint(home, agent, server, source.kind).map_err(Unreadable)?;
                    if params.get("fingerprint").and_then(Value::as_str) != Some(fp.as_str()) {
                        return Err(Unreadable("工具定義已變更，請重新載入並確認目前的指紋。".into()));
                    }
                    writer.approve_fingerprint(server, &fp, &now, actor)
                }).map_err(|e| safe_mutation_error(&e))
            })?;
            audit(home, "company_tool_reconfirmed", actor, server, Some(agent), json!({"cwd_review":method == "company_tools.approve_cwd"}));
        }
        "company_tools.unassign" | "company_tools.remove" => {
            let remove = method == "company_tools.remove";
            if remove && params.get("confirmed").and_then(Value::as_bool) != Some(true) {
                return Err("移除會刪除所有員工的指派與連線，請再次確認。".into());
            }
            let kind = source(home, server)?.kind;
            let agents = if remove { employee_ids(home, true)? } else { vec![agent_param(home, params, ctx)?.into()] };
            if remove && agents.iter().any(|agent| ctx.hides_agent(agent)) {
                return Err("請先取得所有受影響員工的管理權限。".into());
            }
            with_employee_locks(home, &agents, || {
                company_tools::store::write(home, |writer| {
                    writer.source(server)?.ok_or_else(|| Unreadable(REGISTRY_ERROR.into()))?;
                    for agent in &agents {
                        remove_definition(home, agent, server).map_err(Unreadable)?;
                        writer.unassign(server, agent)?;
                        if remove {
                            crate::remote_mcp::connect::disconnect(home, agent, server, true).map_err(|_| Unreadable(REGISTRY_ERROR.into()))?;
                        }
                    }
                    if remove {
                        revocations.extend(remote::revocation_targets(home, params).map_err(Unreadable)?);
                        crate::remote_mcp::company_connect::cancel(home, None, server);
                        crate::remote_mcp::connect::disconnect_members_for_server(home, server).map_err(Unreadable)?;
                        crate::remote_mcp::company_store::remove(home, server).map_err(Unreadable)?;
                        // Include saved records that no longer have an employee directory.
                        let records = crate::remote_mcp::store::load_all(home).map_err(|_| Unreadable(REGISTRY_ERROR.into()))?;
                        for record in records.into_iter().filter(|r| r.server == server) {
                            crate::remote_mcp::connect::disconnect(home, &record.agent_id, server, true)
                                .map_err(|_| Unreadable(REGISTRY_ERROR.into()))?;
                        }
                        writer.remove_source(server)?;
                    }
                    Ok(())
                }).map_err(registry_error)
            })?;
            for agent in &agents { crate::mcp_start::clear(home, agent, Some(server)); }
            audit(home, if remove { "company_tool_removed" } else { "company_tool_unassigned" }, actor, server,
                if remove { None } else { agents.first().map(String::as_str) },
                json!({"kind":kind,"provider_revocation":"local_only_unknown_grant"}));
            return Ok(json!({"success":true,"provider_revocation":"local_only_unknown_grant"}));
        }
        _ => return Err("不支援此公司工具操作。".into()),
    }
    Ok(json!({"success":true}))
}

fn safe_mutation_error(error: &Unreadable) -> String {
    // Only host-authored UI messages cross the boundary, never SQLite/parser,
    // endpoint or definition errors (which can contain credentials).
    if error.0 == unmanaged::UNSAFE_DEFINITION || error.0 == "admin_required" { return error.0.clone(); }
    for message in [REMOTE_PENDING, CWD_REVIEW, "請指定工具類型。", "工具定義無效。", "本機工具不支援每人授權。",
        "顯示名稱無效。", "授權方式無效。", "個人版的遠端工具使用公司共用授權。", "請指定授權方式。",
        "只有遠端工具可以切換授權方式。", "請先指派此工具給員工。", "工具定義已變更，請重新載入並確認目前的指紋。",
        "請先確認：所有同仁透過 AI 員工使用此工具時，都會使用同一個帳號的權限。"] {
        if error.0 == message { return message.into(); }
    }
    REGISTRY_ERROR.into()
}

fn employee_ids(home: &Path, refuse_links: bool) -> Result<Vec<String>, String> {
    let mut agents = Vec::new();
    let root = home.join("agents");
    match std::fs::symlink_metadata(&root) {
        Ok(meta) if meta.is_dir() && !duduclaw_core::fs_safety::is_link_metadata(&meta) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(agents),
        _ => return Err(REGISTRY_ERROR.into()),
    }
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(agents),
        Err(e) => return Err(registry_error(e)),
    };
    for entry in entries {
        let entry = entry.map_err(registry_error)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !duduclaw_core::is_valid_agent_id(&name) || duduclaw_core::is_internal_agent_dir(&name)
            || crate::ephemeral::is_ephemeral_id(&name) { continue; }
        let kind = entry.file_type().map_err(registry_error)?;
        if kind.is_symlink() && refuse_links { return Err(REGISTRY_ERROR.into()); }
        if kind.is_dir() || kind.is_symlink() { agents.push(name); }
    }
    agents.sort();
    Ok(agents)
}

fn with_employee_locks<T>(home: &Path, agents: &[String], f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    // Same order as install: MCP config lock, then registry writer lease.
    // Hold all employee locks until the deletion transaction finishes.
    if let Some((agent, rest)) = agents.split_first() {
        mcp_template::with_mcp_config_lock(&home.join("agents").join(agent).join(".mcp.json"),
            || with_employee_locks(home, rest, f))
    } else { f() }
}

fn regular_text(path: &Path) -> Result<Option<String>, String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() <= 4 * 1024 * 1024 => std::fs::read_to_string(path).map(Some).map_err(registry_error),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => Err(REGISTRY_ERROR.into()),
    }
}

fn remove_definition(home: &Path, agent: &str, server: &str) -> Result<(), String> {
    let dir = home.join("agents").join(agent);
    let path = dir.join(".mcp.json");
    if let Some(raw) = regular_text(&path)? {
        let mut doc: Value = serde_json::from_str(&raw).map_err(registry_error)?;
        if let Some(servers) = doc.get_mut("mcpServers") {
            let servers = servers.as_object_mut().ok_or(REGISTRY_ERROR)?;
            if servers.remove(server).is_some() {
                super::config_commit::commit_text_locked(&path, &super::config_commit::content_hash(&raw),
                    &serde_json::to_string_pretty(&doc).map_err(registry_error)?).map_err(registry_error)?;
            }
        } else if !doc.is_object() { return Err(REGISTRY_ERROR.into()); }
    }
    for path in [dir.join("agent.toml"), duduclaw_core::preset::agent_resolved_path(home, agent)] {
        remove_external(&path, server)?;
    }
    duduclaw_security::mcp_secret_store::remove_server(home, agent, server).map_err(registry_error)
}

fn remove_external(path: &PathBuf, server: &str) -> Result<(), String> {
    let Some(raw) = regular_text(path)? else { return Ok(()); };
    let mut doc: toml_edit::DocumentMut = raw.parse().map_err(registry_error)?;
    let Some(entries) = doc.get_mut("mcp").and_then(|m| m.get_mut("external"))
        .and_then(toml_edit::Item::as_array_of_tables_mut) else { return Ok(()); };
    let before = entries.len();
    let mut comments = String::new();
    for entry in entries.iter_mut() {
        let name = entry.get("name").and_then(toml_edit::Item::as_str);
        let preset_name = entry.get("preset").and_then(toml_edit::Item::as_str).map(str::trim);
        if name.or(preset_name) == Some(server) {
            if let Some(prefix) = entry.decor().prefix().and_then(|raw| raw.as_str()) {
                comments.push_str(prefix);
            }
        } else if !comments.is_empty() {
            let prefix = entry.decor().prefix().and_then(|raw| raw.as_str()).unwrap_or("");
            let prefix = format!("{comments}{prefix}");
            entry.decor_mut().set_prefix(prefix);
            comments.clear();
        }
    }
    entries.retain(|entry| {
        let name = entry.get("name").and_then(toml_edit::Item::as_str);
        let preset_name = entry.get("preset").and_then(toml_edit::Item::as_str).map(str::trim);
        name.or(preset_name) != Some(server)
    });
    let changed = entries.len() != before;
    if !comments.is_empty() {
        doc.set_trailing(format!("{comments}{}", doc.trailing().as_str().unwrap_or("")));
    }
    if changed {
        super::config_commit::commit_text_locked(path, &super::config_commit::content_hash(&raw), &doc.to_string()).map_err(registry_error)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "company_tools_rpc_tests.rs"]
mod tests;
