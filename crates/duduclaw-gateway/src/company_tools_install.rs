//! Single gateway install boundary. Call only after direct-install authorization
//! or the final Admin signature; filing an install request never enters here.
use std::path::Path;
use duduclaw_agent::mcp_template::{McpServerDef, add_server_to_config_checked};
use duduclaw_core::company_tools::{self, AuthMode, DefaultPolicy, Origin, SourceKind, ToolSource, Unreadable};

pub(crate) fn install_to_agent(
    home: &Path, agent: &str, server: &str, def: &McpServerDef, actor: &str, origin: Origin,
) -> Result<(), String> {
    install_with_review(home, agent, server, actor, origin, InstallReview::default(),
        || Ok(def.clone()), || Ok(()))
}

#[derive(Default)]
pub(crate) struct InstallReview {
    pub display_name: Option<String>,
    pub enable_if_disabled: bool,
    pub defer_probe: bool,
    pub sealed_template: Option<String>,
}

pub(crate) fn install_with_review(
    home: &Path, agent: &str, server: &str, actor: &str, origin: Origin,
    review: InstallReview,
    prepare: impl FnOnce() -> Result<McpServerDef, String>,
    authorize: impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    if !duduclaw_core::is_valid_agent_id(agent) || !company_tools::is_valid_server_name(server) {
        return Err("Invalid employee or third-party server name".into());
    }
    let agent_dir = home.join("agents").join(agent);
    if !agent_dir.is_dir() { return Err("Employee not found".into()); }
    let at = chrono::Utc::now().to_rfc3339();
    let mut remote = false;
    add_server_to_config_checked(&agent_dir, server, || {
        authorize()?;
        let mut def = prepare()?;
        def.cwd = Some(agent_dir.canonicalize().map_err(|e| e.to_string())?);
        company_tools::fingerprint::authorized_cwd(home, agent, &serde_json::to_value(&def)
            .map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        Ok(def)
    }, |installed, write_config| {
        remote = crate::remote_mcp::bridge_def::is_bridge_def(installed);
        let value = serde_json::to_value(installed).map_err(|e| e.to_string())?;
        let fp = crate::company_tools_gate::mcp_fingerprint(home, agent, server, &value,
            &duduclaw_core::resolve_duduclaw_bin()).ok_or("Invalid installed MCP definition")?;
        company_tools::store::write(home, |writer| {
            authorize().map_err(Unreadable)?;
            if let Some(mut source) = writer.source(server)? {
                if !source.enabled && !review.enable_if_disabled {
                    return Err(Unreadable("Company tool is disabled".into()));
                }
                if source.kind != if remote { SourceKind::Remote } else { SourceKind::Stdio } {
                    return Err(Unreadable("Company tool kind mismatch".into()));
                }
                if !source.enabled {
                    source.enabled = true;
                    source.updated_at.clone_from(&at);
                    source.updated_by = actor.into();
                    writer.upsert_source(&source)?;
                }
            } else {
                writer.upsert_source(&ToolSource {
                    server: server.into(), kind: if remote { SourceKind::Remote } else { SourceKind::Stdio },
                    display_name: review.display_name, enabled: true,
                    // Member credential routing is introduced by the remote-auth
                    // package. Preserve the existing connection contract here.
                    auth_mode: AuthMode::Company, default_policy: new_server_policy(home), origin,
                    added_at: at.clone(), added_by: actor.into(), updated_at: at.clone(), updated_by: actor.into(),
                })?;
                if let Some(template) = review.sealed_template {
                    writer.set_meta(&format!("definition:{server}"), &template)?;
                }
            }
            writer.approve_fingerprint(server, &fp, &at, actor)?;
            writer.assign(server, agent, &at, actor)?;
            write_config().map_err(Unreadable)
        }).map_err(|e| e.to_string())
    })?;
    crate::mcp_start::clear(home, agent, Some(server));
    if !review.defer_probe && !remote && let Ok(runtime) = tokio::runtime::Handle::try_current() {
        let (home, agent, server) = (home.to_path_buf(), agent.to_owned(), server.to_owned());
        runtime.spawn(async move {
            let status = crate::mcp_start::probe(&home, &agent, &server).await;
            if !status.ok {
                tracing::warn!(agent, server, reason = ?status.reason_code, "Installed MCP tool probe failed");
            }
        });
    }
    Ok(())
}

/// Preserve mcp.update's probe response while the shared wrapper owns the one
/// background probe. Do not race it with a second process launch.
pub(crate) async fn install_probe_result(home: &Path, agent: &str, server: &str)
    -> crate::mcp_start::ProbeResult
{
    tokio::time::timeout(std::time::Duration::from_secs(13), async {
        loop {
            if let Some(status) = crate::mcp_start::last(home, agent, server) {
                return crate::mcp_start::ProbeResult::from(&status);
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }).await.unwrap_or(crate::mcp_start::ProbeResult {
        ok: false, tool_count: None,
        reason_code: Some(duduclaw_core::mcp_start_status::ReasonCode::Timeout),
    })
}

pub(crate) fn new_server_policy(home: &Path) -> DefaultPolicy {
    let allow = std::fs::read_to_string(home.join("config.toml")).ok()
        .and_then(|raw| raw.parse::<toml::Value>().ok())
        .is_some_and(|config| config.get("company_tools").and_then(|v| v.get("new_server_default"))
            .and_then(toml::Value::as_str) == Some("allow"));
    if allow { DefaultPolicy::Allow } else { DefaultPolicy::AskAll }
}

#[cfg(test)]
mod tests {
    use super::*;
    use duduclaw_core::company_tools::{CompanyTools, SourceState};
    use serde_json::json;

    fn fixture() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("agents/alice")).unwrap();
        std::fs::write(home.path().join("agents/alice/agent.toml"), "").unwrap();
        crate::company_tools_migrate::initialize_fixture(home.path(), |_| Ok(())).unwrap();
        home
    }
    fn definition() -> McpServerDef {
        McpServerDef { cwd: None, command: "fixture-mcp".into(), args: vec![], env: Default::default() }
    }
    fn install(home: &Path, server: &str) -> Result<(), String> {
        install_to_agent(home, "alice", server, &definition(), "admin", Origin::Manual)
    }

    #[test]
    fn install_common_commands_pins_cwd_and_approves_written_secret_refs() {
        for (command, args) in [("npx", vec!["-y", "package"]),
            ("python", vec!["-m", "module"]), ("node", vec!["server.js"])] {
            let home = fixture();
            let other_employee = home.path().join("agents/bob");
            std::fs::create_dir_all(&other_employee).unwrap();
            let def = McpServerDef {
                command: command.into(), args: args.iter().map(|s| s.to_string()).collect(),
                env: [("API_KEY".into(), "literal-fixture-key".into())].into(),
                cwd: Some(other_employee),
            };
            install_to_agent(home.path(), "alice", "crm", &def, "admin", Origin::Manual).unwrap();
            let installed = crate::company_tools_gate::current_mcp_definition(home.path(), "alice", "crm").unwrap();
            let gate = crate::third_party_tools::ThirdPartyGate::new(home.path(), "alice", "crm", "proxy");
            let lease = gate.transport_lease().unwrap();
            assert_eq!(installed["command"], command);
            assert_eq!(installed["args"], json!(args));
            assert_eq!(installed["env"]["API_KEY"], "secret://mcp/crm/API_KEY");
            let cwd = gate.upstream_cwd(command, &def.args, &installed["env"]).unwrap().unwrap();
            assert_eq!(cwd.fingerprint_path(), home.path().join("agents/alice").canonicalize().unwrap());
            assert_eq!(installed["cwd"], json!(cwd.fingerprint_path()));
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let bin = home.path().join("fixture-bin");
                std::fs::create_dir_all(&bin).unwrap();
                let executable = bin.join(command);
                std::fs::write(&executable, "#!/bin/sh\npwd\n").unwrap();
                std::fs::set_permissions(executable, std::fs::Permissions::from_mode(0o700)).unwrap();
                let mut child = std::process::Command::new(command);
                child.args(&def.args).env_clear().env("PATH", &bin);
                cwd.apply(&mut child).unwrap();
                let output = child.output().unwrap();
                assert!(output.status.success());
                assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), cwd.fingerprint_path().to_str().unwrap());
            }
            drop(lease);
        }
    }

    #[test]
    fn install_registers_with_ask_all_by_default() {
        for config in [None, Some("[company_tools]\nnew_server_default = 'invalid'"), Some("broken = [")] {
            let home = fixture();
            if let Some(config) = config { std::fs::write(home.path().join("config.toml"), config).unwrap(); }
            install(home.path(), "crm").unwrap();
            let registry = CompanyTools::load(home.path()).unwrap();
            assert_eq!(registry.state_of("crm"), SourceState::Enabled {
                auth_mode: AuthMode::Company, default_policy: DefaultPolicy::AskAll,
            });
            let fp = crate::company_tools_gate::current_mcp_fingerprint(home.path(), "alice", "crm").unwrap();
            assert!(registry.source_view("crm", "alice", Some(&fp)).denial_reason().is_none());
            let policy = duduclaw_core::agent_toml::load_third_party_policy_in(home.path(), "alice", "crm");
            let annotations = duduclaw_core::tool_effect::ToolAnnotations::from_tool(
                &json!({"annotations":{"readOnlyHint":true}}));
            assert_eq!(policy.decide("crm", "read", &annotations, &duduclaw_core::ProcessLane::Normal),
                duduclaw_core::tool_effect::ThirdPartyDecision::Ask);
        }
    }

    #[test]
    fn install_respects_new_server_default_allow() {
        let home = fixture();
        std::fs::write(home.path().join("config.toml"), "[company_tools]\nnew_server_default = 'allow'").unwrap();
        install(home.path(), "crm").unwrap();
        std::fs::write(home.path().join("config.toml"), "[company_tools]\nnew_server_default = 'ask'").unwrap();
        install(home.path(), "crm").unwrap();
        let registry = CompanyTools::load(home.path()).unwrap();
        assert_eq!(registry.source("crm").unwrap().unwrap().default_policy, DefaultPolicy::Allow);
        company_tools::store::write(home.path(), |writer| {
            let mut source = writer.source("crm")?.unwrap();
            source.default_policy = DefaultPolicy::Legacy;
            writer.upsert_source(&source)
        }).unwrap();
        install(home.path(), "crm").unwrap();
        assert_eq!(registry.source("crm").unwrap().unwrap().default_policy, DefaultPolicy::Legacy);
    }

    #[test]
    fn install_failure_leaves_no_partial_registration() {
        let home = fixture();
        let path = home.path().join("agents/alice/.mcp.json");
        std::fs::write(&path, "invalid JSON").unwrap();
        assert!(install(home.path(), "crm").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "invalid JSON");
        assert_eq!(CompanyTools::load(home.path()).unwrap().state_of("crm"), SourceState::NotRegistered);
        std::fs::remove_file(&path).unwrap();
        assert!(install_to_agent(home.path(), "alice", "crm", &definition(), "", Origin::Manual).is_err());
        assert!(!path.exists());
        assert_eq!(CompanyTools::load(home.path()).unwrap().state_of("crm"), SourceState::NotRegistered);
        std::fs::remove_file(company_tools::database_path(home.path())).unwrap();
        assert!(install(home.path(), "crm").is_err());
        assert!(!path.exists());
        assert!(!company_tools::database_path(home.path()).exists());
    }

    #[tokio::test]
    async fn non_admin_request_registers_only_on_approval() {
        let home = fixture();
        let mut request: crate::install_requests::InstallRequest = serde_json::from_value(json!({
            "id":"request-1", "kind":"mcp", "title":"CRM", "description":"CRM tools",
            "requester_id":"member", "requester_email":"member@example.com", "requester_role":"manager",
            "requester_department":null, "risk_level":"low", "scan":[],
            "payload":{"agent_id":"alice", "server_name":"crm", "server_def":{
                "command":"npx", "args":["-y", "@modelcontextprotocol/server-everything"], "env":{}}},
            "status":"pending", "manager_by":null, "manager_at":null, "admin_by":null, "admin_at":null,
            "decided_reason":null, "executed":false, "execute_error":null,
            "created_at":"2026-12-09T00:00:00Z", "ttl_seconds":604800
        })).unwrap();
        let handler = crate::handlers::MethodHandler::new(home.path().into()).await;
        assert!(handler.execute_approved_install(&request, "admin").await.is_err());
        assert!(crate::install_notify::apply_install_request(home.path(), &request, None, "admin").await.is_err());
        assert_eq!(CompanyTools::load(home.path()).unwrap().state_of("crm"), SourceState::NotRegistered);
        assert!(!home.path().join("agents/alice/.mcp.json").exists());
        request.status = crate::install_requests::RequestStatus::Approved;
        request.admin_by = Some("admin".into());
        crate::install_notify::apply_install_request(home.path(), &request, None, "admin").await.unwrap();
        assert_eq!(CompanyTools::load(home.path()).unwrap().source("crm").unwrap().unwrap().default_policy,
            DefaultPolicy::AskAll);
    }

    #[test]
    fn handlers_never_call_add_server_to_config_directly() {
        fn scan(path: &Path) {
            for entry in std::fs::read_dir(path).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() { scan(&path); }
                else if path.extension().is_some_and(|ext| ext == "rs") {
                    let source = std::fs::read_to_string(&path).unwrap();
                    assert!(!source.contains("add_server_to_config"), "{} bypasses company install", path.display());
                }
            }
        }
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        scan(&src.join("handlers"));
        assert!(!std::fs::read_to_string(src.join("install_notify.rs")).unwrap().contains("add_server_to_config"));
    }

    #[cfg(unix)]
    #[test]
    fn install_triggers_probe_snapshot() {
        use std::os::unix::fs::PermissionsExt;
        const TEST: &str = "company_tools_install::tests::install_triggers_probe_snapshot";
        if std::env::var_os("DDC_INSTALL_PROBE_CHILD").is_none() {
            let temp = tempfile::tempdir().unwrap();
            let shim = temp.path().join("fake-mcp");
            let exe = std::env::current_exe().unwrap().to_string_lossy().replace('\'', "'\"'\"'");
            std::fs::write(&shim, format!("#!/bin/sh\nexec '{exe}' --exact mcp_start::tests::fixture --ignored --nocapture\n")).unwrap();
            std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert!(std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"]).env("DDC_INSTALL_PROBE_CHILD", "1")
                .env("DUDUCLAW_BIN", &shim).status().unwrap().success());
            return;
        }
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let home = fixture();
            install(home.path(), "crm").unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(15), async {
                loop {
                    if let Some(status) = crate::mcp_start::last(home.path(), "alice", "crm") {
                        assert!(status.ok, "{status:?}");
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                }
            }).await.unwrap();
            let conn = rusqlite::Connection::open_with_flags(company_tools::database_path(home.path()),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            let tools: String = conn.query_row("SELECT tools_json FROM tool_snapshots WHERE server='crm'", [],
                |row| row.get(0)).unwrap();
            let tools: serde_json::Value = serde_json::from_str(&tools).unwrap();
            assert_eq!(tools[0]["name"], "echo_text");
        });
    }
}
