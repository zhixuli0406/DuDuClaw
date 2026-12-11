//! Company remote lifecycle and explicit administrator probes.
use super::*;
use crate::remote_mcp::{company_connect as flow, company_store::{self, CompanySecrets, CompanyServerRecord},
    connect, member_store, store::{AuthKind, ConnStatus}, url_policy};
use zeroize::Zeroizing;

pub(super) async fn enable(handler: &MethodHandler, params: &Value, ctx: &UserContext, personal: bool) -> WsFrame {
    let result: Result<Value, String> = async {
        let home = &handler.home_dir;
        let server = server_param(params)?;
        if params.get("state").is_some() || params.get("url").is_some() {
            let db = handler.user_db.read().await.clone().ok_or(flow::REFUSED)?;
            let session = super::super::me_tools_rpc::signed_in(&db, ctx, params)?;
            let state = if let Some(url) = params["url"].as_str() {
                flow::receive_paste(home, &ctx.user_id, &session, server, AuthMode::Company, url)?
            } else { params["state"].as_str().ok_or(flow::REFUSED)?.into() };
            let (db, who, sid) = (db.clone(), ctx.clone(), session.clone());
            return flow::finish(home, &ctx.user_id, &session, server, AuthMode::Company, &state, move || {
                super::super::me_tools_rpc::validate_session(&db, &who, &sid)?;
                if db.get_user(&who.user_id).map_err(registry_error)?.is_none_or(|u| u.role != UserRole::Admin) { return Err(flow::REFUSED.into()); }
                Ok(())
            }, async { Ok(()) }).await;
        }
        let existing = registry(home)?.source(server).map_err(registry_error)?;
        if existing.as_ref().is_some_and(|s| s.kind != SourceKind::Remote) { return Err(REGISTRY_ERROR.into()); }
        // A plain enable does not replace or re-register a company's DCR client.
        if params.get("definition").is_none() {
            mutate_async(home, "company_tools.enable", params, ctx, personal).await?;
        } else {
            if existing.as_ref().is_some_and(|s| s.enabled) {
                return Err("請先停用工具再更新公司連線設定。".into());
            }
            let configured = std::fs::read_to_string(home.join("config.toml")).ok().and_then(|raw| raw.parse::<toml::Value>().ok())
                .is_some_and(|c| c.get("company_tools").and_then(|c| c.get("default_remote_auth")).and_then(toml::Value::as_str) == Some("company"));
            let fallback = if personal || configured { AuthMode::Company } else { AuthMode::Member };
            let mut mode = requested_auth(params, personal, existing.as_ref().map(|s| s.auth_mode).unwrap_or(fallback))?;
            if params["definition"]["auth"] == "none" { mode = AuthMode::None; }
            if !personal { shared_risk(existing.as_ref().map(|s| s.auth_mode), mode, params)?; }
            let display = params.get("display_name").map(|v| v.as_str().filter(|s| super::super::config_commit::is_plain_text(s, 200))
                .map(str::to_owned).ok_or("顯示名稱無效。")).transpose()?;
            let (record, secrets) = flow::prepare(home, server, mode, &params["definition"],
                params["redirect_origin"].as_str().unwrap_or(""), &crate::server::allowed_origins_snapshot()).await?;
            let at = chrono::Utc::now().to_rfc3339();
            let before_auth = existing.as_ref().map(|s| s.auth_mode);
            let (write_home, write_server, who) = (home.to_path_buf(), server.to_owned(), ctx.clone());
            tokio::task::spawn_blocking(move || company_tools::store::write(&write_home, |writer| {
                let (home, server, ctx) = (write_home.as_path(), write_server.as_str(), &who);
                let current = writer.source(server)?;
                if current.as_ref().map(|s| (&s.updated_at, s.enabled)) != existing.as_ref().map(|s| (&s.updated_at, s.enabled)) {
                    return Err(Unreadable(REGISTRY_ERROR.into()));
                }
                if mode == AuthMode::Company && !personal && existing.as_ref().map(|s| s.auth_mode) != Some(AuthMode::Company) {
                    duduclaw_security::audit::try_append_audit_event(home, &duduclaw_security::audit::AuditEvent::new(
                        "company_tool_shared_risk_acknowledged", "system", duduclaw_security::audit::Severity::Info,
                        json!({"actor":ctx.user_id,"server":server,"acknowledge_shared_risk":true}))).map_err(|_| Unreadable(REGISTRY_ERROR.into()))?;
                }
                // Replacing a definition invalidates every old grant and pending callback.
                if existing.is_some() {
                    if member_store::load_all(home).map_err(Unreadable)?.iter().any(|r| r.server == server) {
                        return Err(Unreadable("請先移除既有會員連線再更新公司定義。".into()));
                    }
                    flow::cancel(home, None, server);
                    for agent in registry(home).map_err(Unreadable)?.assigned_agents(server)? { writer.unassign(server, &agent)?; }
                }
                company_store::upsert(home, record, &secrets).map_err(Unreadable)?;
                writer.upsert_source(&ToolSource { server:server.into(),kind:SourceKind::Remote,display_name:display,
                    enabled:true,auth_mode:mode,default_policy:existing.as_ref().map(|s| s.default_policy).unwrap_or_else(|| crate::company_tools_install::new_server_policy(home)),
                    origin:Origin::Remote,added_at:existing.as_ref().map(|s| s.added_at.clone()).unwrap_or(at.clone()),
                    added_by:existing.as_ref().map(|s| s.added_by.clone()).unwrap_or(ctx.user_id.clone()),updated_at:at.clone(),updated_by:ctx.user_id.clone() })
            })).await.map_err(registry_error)?.map_err(registry_error)?;
            audit(home, "company_tool_enabled", &ctx.user_id, server, None, json!({"kind":"remote"}));
            if before_auth.is_some_and(|before| before != mode) {
                audit(home, "company_tool_auth_mode_changed", &ctx.user_id, server, None,
                    json!({"before":before_auth,"after":mode,"acknowledge_shared_risk":params["acknowledge_shared_risk"].as_bool() == Some(true)}));
            }
        }
        let source = source(home, server)?;
        let record = company_store::get(home, server).map_err(registry_error)?.ok_or(REMOTE_PENDING)?;
        if source.auth_mode == AuthMode::Company && record.auth == AuthKind::Oauth && record.status != ConnStatus::Connected {
            let db = handler.user_db.read().await.clone().ok_or(flow::REFUSED)?;
            let session = super::super::me_tools_rpc::signed_in(&db, ctx, params)?;
            return flow::start(home, &ctx.user_id, &session, server, AuthMode::Company,
                params["redirect_origin"].as_str().ok_or(flow::REFUSED)?, &crate::server::allowed_origins_snapshot()).await;
        }
        Ok(json!({"success":true,"auth_mode":source.auth_mode}))
    }.await;
    match result { Ok(value) => WsFrame::ok_response("", value), Err(e) => WsFrame::error_response("", &e) }
}

pub(super) fn switch_mode(home: &Path, server: &str, mode: AuthMode) -> Result<(), String> {
    let record = company_store::get(home, server).map_err(registry_error)?;
    let (mut record, mut secrets) = if let Some(record) = record {
        // The definition reader always strips shared headers and tokens. Changing
        // account mode requires a fresh company connection, not an old token.
        let definition = company_store::load_definition(home, server).map_err(registry_error)?;
        (record, CompanySecrets { definition, ..Default::default() })
    } else {
        let records: Vec<_> = crate::remote_mcp::store::load_all(home).map_err(registry_error)?.into_iter().filter(|r| r.server == server).collect();
        let mut definitions = Vec::new();
        for record in records {
            let old = crate::remote_mcp::store::open(home, &record).map_err(registry_error)?;
            let oauth = old.oauth.ok_or(REMOTE_PENDING)?;
            definitions.push(crate::remote_mcp::company_store::CompanyDefinition {
                url: Zeroizing::new(old.url), headers:Vec::new(), oauth:Some(crate::remote_mcp::company_store::OAuthClientDefinition {
                    issuer:Zeroizing::new(oauth.issuer),token_endpoint:Zeroizing::new(oauth.token_endpoint),
                    client_id:Zeroizing::new(oauth.client_id),client_secret:oauth.client_secret.map(Zeroizing::new),
                    token_endpoint_auth:oauth.token_endpoint_auth,resource:Zeroizing::new(oauth.resource),scope:oauth.scope.map(Zeroizing::new),
                    revocation_endpoint:oauth.revocation_endpoint.map(Zeroizing::new),redirect_uri:None,
                }),
            });
        }
        let definition = definitions.first().cloned().ok_or(REMOTE_PENDING)?;
        let first = serde_json::to_value(&definition).map_err(registry_error)?;
        if definitions.iter().any(|d| serde_json::to_value(d).ok().as_ref() != Some(&first)) { return Err(REMOTE_PENDING.into()); }
        (CompanyServerRecord::new(server, mode, AuthKind::Oauth), CompanySecrets { definition, ..Default::default() })
    };
    if mode == AuthMode::Member && record.auth != AuthKind::Oauth { return Err(REMOTE_PENDING.into()); }
    if mode == AuthMode::None && record.auth != AuthKind::None { return Err(REMOTE_PENDING.into()); }
    record.auth_mode = mode;
    record.status = if record.auth == AuthKind::None { ConnStatus::Connected } else { ConnStatus::NotConnected };
    record.access_expires_at = None;
    record.updated_at = crate::remote_mcp::store::now_rfc3339();
    secrets.bearer = None; secrets.oauth_tokens = None;
    company_store::upsert(home, record, &secrets).map_err(registry_error)
}

pub(super) fn revocation_targets(home: &Path, params: &Value) -> Result<Vec<connect::RevocationTarget>, String> {
    let server = server_param(params)?;
    let mut targets = Vec::new();
    for record in member_store::load_all(home).map_err(registry_error)?.into_iter().filter(|r| r.server == server) {
        if let Ok(Some(target)) = connect::member_revocation_target(home, &record.user_id, server) { targets.push(target); }
    }
    Ok(targets)
}

pub(super) fn connected_count(home: &Path, server: &str) -> Result<usize, String> {
    let mut count = 0;
    for row in member_store::load_all(home).map_err(registry_error)?.into_iter().filter(|r| r.server == server) {
        member_store::open(home, &row).map_err(registry_error)?;
        if row.status == ConnStatus::Connected && (row.access_expires_at.is_none_or(|t| t > chrono::Utc::now().timestamp()) || row.has_refresh_token) { count += 1; }
    }
    Ok(count)
}

pub(super) fn platform_supported(_home: &Path, source: &ToolSource, _agents: &[String]) -> bool {
    // Transport support, not a claim that an arbitrary vendor binary is installed.
    cfg!(any(target_os = "linux", target_os = "macos", target_os = "windows"))
        && !(source.auth_mode == AuthMode::Member && duduclaw_core::execution_gate::isolation_required())
}

pub(super) async fn probe(handler: &MethodHandler, agent: &str, server: &str, ctx: &UserContext) -> Result<Value, String> {
    let home = &handler.home_dir;
    let source = source(home, server)?;
    if source.kind == SourceKind::Stdio {
        let status = crate::mcp_start::probe(home, agent, server).await;
        return Ok(json!(crate::mcp_start::ProbeResult::from(&status)));
    }
    let fp = current_fingerprint(home, agent, server, source.kind)?;
    let lease = registry(home)?.lease_for_source(server, agent, &fp).map_err(registry_error)?;
    let timeout = std::time::Duration::from_secs(12);
    let result = tokio::time::timeout(timeout, async {
        let mut client = if source.kind == SourceKind::External {
            let ext = crate::mcp_external::load_external_mcp_servers_resolved(&home.join("agents").join(agent), home).await
                .into_iter().find(|s| s.name == server).ok_or(REGISTRY_ERROR)?;
            if crate::company_tools_gate::external_fingerprint(home, agent, &ext).as_deref() != Some(&fp) { return Err(REGISTRY_ERROR.to_owned()); }
            if ext.google_closed.is_some() { return Err("Google 工具請使用 Google 連線頁取得工具清單。".into()); }
            if let Some(url) = &ext.url {
                http_client(url, &ext.http_headers(), timeout).await?
            } else {
                let cwd = company_tools::fingerprint::spawn_cwd(home, agent, &ext.registration_definition).map_err(registry_error)?;
                let binding = duduclaw_core::run_credential::SpawnBinding::pending(
                    std::time::Instant::now() + std::time::Duration::from_secs(15));
                duduclaw_llm::McpClient::connect_with_binding_in(&ext.command, &ext.args, &ext.env, timeout, binding, cwd.as_ref())
                    .await.map_err(registry_error)?
            }
        } else if company_store::get(home, server).map_err(registry_error)?.is_none() {
            if source.auth_mode == AuthMode::Member { return Err(flow::REFUSED.into()); }
            let upstream = connect::upstream_auth(home, agent, server, false, None).await.map_err(registry_error)?;
            let mut headers = upstream.headers;
            if source.auth_mode == AuthMode::Company {
                if let Some(auth) = upstream.authorization { headers.push(("Authorization".into(), auth)); }
            } else { headers.clear(); }
            http_client(upstream.url.as_str(), &headers, timeout).await?
        } else {
            let definition = company_store::load_definition(home, server).map_err(registry_error)?;
            let mut headers = Vec::new();
            match source.auth_mode {
                AuthMode::Member => {
                    let db = handler.user_db.read().await.clone().ok_or(flow::REFUSED)?;
                    super::super::me_tools_rpc::signed_in(&db, ctx, &json!({}))?;
                    let (record, tokens) = member_store::load_connected(home, &ctx.user_id, server)
                        .map_err(|_| "請先到「我的連線 → 工具帳號」連線。")?;
                    if record.access_expires_at.is_some_and(|t| t <= chrono::Utc::now().timestamp()) { return Err("工具授權已到期，請重新連線。".into()); }
                    headers.push(("Authorization".into(), format!("Bearer {}", tokens.access_token.as_str())));
                }
                AuthMode::Company => {
                    let secrets = company_store::load_company_credentials(home, server, AuthMode::Company).map_err(registry_error)?;
                    headers.extend(secrets.definition.headers.iter().map(|(k,v)| (k.clone(),v.to_string())));
                    if let Some(token) = secrets.bearer.as_ref().or(secrets.oauth_tokens.as_ref().map(|t| &t.access_token)) {
                        headers.push(("Authorization".into(), format!("Bearer {}", token.as_str())));
                    }
                }
                AuthMode::None => {}
            }
            http_client(&definition.url, &headers, timeout).await?
        };
        let tools = client.list_tools().await.map_err(registry_error)?;
        if tools.len() > 500 { return Err(REGISTRY_ERROR.into()); }
        Ok::<Value, String>(json!(tools.into_iter().map(|tool| json!({"name":tool.name,"description":tool.description,"annotations":tool.annotations})).collect::<Vec<_>>()))
    }).await.map_err(|_| "取得工具清單逾時，請稍後重試。")??;
    drop(lease);
    let (write_home, write_agent, write_server, tools) = (home.to_path_buf(), agent.to_owned(), server.to_owned(), result.clone());
    tokio::task::spawn_blocking(move || company_tools::store::write(&write_home, |writer| {
        let (home, agent, server) = (write_home.as_path(), write_agent.as_str(), write_server.as_str());
        let current = writer.source(server)?.ok_or_else(|| Unreadable(REGISTRY_ERROR.into()))?;
        if !current.enabled || current.updated_at != source.updated_at
            || current_fingerprint(home, agent, server, source.kind).map_err(Unreadable)? != fp
            || !registry(home).map_err(Unreadable)?.assigned_agents(server)?.iter().any(|a| a == agent) {
            return Err(Unreadable(REGISTRY_ERROR.into()));
        }
        writer.set_snapshot(server, &chrono::Utc::now().to_rfc3339(), agent, &tools)
    })).await.map_err(registry_error)?.map_err(registry_error)?;
    Ok(json!({"ok":true,"tool_count":result.as_array().map_or(0, Vec::len)}))
}
async fn http_client(url: &str, headers: &[(String, String)], timeout: std::time::Duration) -> Result<duduclaw_llm::McpClient, String> {
    let url = url_policy::validate_remote_url(url).map_err(registry_error)?;
    let http = url_policy::pinned_client(&url, url_policy::OutboundPolicy::for_mcp_url(&url), timeout).await.map_err(registry_error)?;
    duduclaw_llm::McpClient::connect_http_with_client(url.as_str(), headers, timeout, http).await.map_err(registry_error)
}

pub(super) async fn set_member_mode(handler: &MethodHandler, params: &Value, ctx: &UserContext, personal: bool) -> WsFrame {
    let result: Result<Value, String> = async {
        if personal { return Err("個人版的遠端工具使用公司共用授權。".into()); }
        let home = &handler.home_dir;
        let server = server_param(params)?;
        let before = source(home, server)?;
        if before.kind != SourceKind::Remote { return Err("只有遠端工具可以切換授權方式。".into()); }
        if before.auth_mode == AuthMode::Member { return Ok(json!({"success":true})); }
        let stored = company_store::get(home, server).map_err(registry_error)?;
        if stored.as_ref().is_some_and(|r| r.auth == AuthKind::Oauth)
            && company_store::load_definition(home, server).map_err(registry_error)?.oauth.as_ref().is_some_and(|c| c.redirect_uri.is_some()) {
            return mutate_async(home, "company_tools.set_auth_mode", params, ctx, false).await;
        }
        // Legacy clients were registered for the old callback path and cannot
        // be reused for a member callback. Register a company DCR client once.
        let url = if stored.is_some() {
            company_store::load_definition(home, server).map_err(registry_error)?.url.to_string()
        } else {
            let mut urls = Vec::new();
            for row in crate::remote_mcp::store::load_all(home).map_err(registry_error)?.into_iter().filter(|r| r.server == server) {
                urls.push(crate::remote_mcp::store::open(home, &row).map_err(registry_error)?.url);
            }
            urls.sort(); urls.dedup();
            if urls.len() != 1 { return Err("同名遠端工具的網址不同，請先分開登記。".into()); }
            urls.remove(0)
        };
        let (record, secrets) = flow::prepare(home, server, AuthMode::Member, &json!({"url":url,"auth":"oauth"}),
            params["redirect_origin"].as_str().ok_or("請提供目前控制台的網址。")?, &crate::server::allowed_origins_snapshot()).await?;
        let (write_home, write_server, who, expected) = (home.to_path_buf(), server.to_owned(), ctx.clone(), before.clone());
        tokio::task::spawn_blocking(move || company_tools::store::write(&write_home, |writer| {
            let (home, server, ctx, before) = (write_home.as_path(), write_server.as_str(), &who, &expected);
            let mut current = writer.source(server)?.ok_or_else(|| Unreadable(REGISTRY_ERROR.into()))?;
            if current.updated_at != before.updated_at || current.auth_mode != before.auth_mode
                || company_store::get(home, server).map_err(Unreadable)?.map(|r| r.secret_enc) != stored.map(|r| r.secret_enc) {
                return Err(Unreadable(REGISTRY_ERROR.into()));
            }
            flow::cancel(home, None, server);
            company_store::upsert(home, record, &secrets).map_err(Unreadable)?;
            writer.clear_server_consents(server)?;
            current.auth_mode = AuthMode::Member;
            current.updated_at = chrono::Utc::now().to_rfc3339(); current.updated_by = ctx.user_id.clone();
            writer.upsert_source(&current)
        })).await.map_err(registry_error)?.map_err(registry_error)?;
        audit(home, "company_tool_auth_mode_changed", &ctx.user_id, server, None,
            json!({"before":before.auth_mode,"after":"member","acknowledge_shared_risk":false}));
        Ok(json!({"success":true}))
    }.await;
    match result { Ok(value) => WsFrame::ok_response("", value), Err(e) => WsFrame::error_response("", &e) }
}

async fn mutate_async(home: &Path, method: &str, params: &Value, ctx: &UserContext, personal: bool) -> Result<Value, String> {
    let (home, method, params, ctx) = (home.to_path_buf(), method.to_owned(), params.clone(), ctx.clone());
    tokio::task::spawn_blocking(move || mutate(&home, &method, &params, &ctx, personal)).await.map_err(registry_error)?
}
