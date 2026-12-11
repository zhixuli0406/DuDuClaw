//! Tests for the Codex third-party MCP registration (2026-10-19).

use super::*;
use crate::runtime::codex::CodexRuntime;
use serde_json::json;

const EXE: &str = "/opt/duduclaw/bin/duduclaw";
const API_KEY: &str = "ddc_dev_0123456789abcdef0123456789abcdef";

/// `<home>/agents/<id>` with the given `.mcp.json` body (None ⇒ no file).
fn employee(mcp_json: Option<&str>) -> (tempfile::TempDir, std::path::PathBuf) {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("agents").join("trader");
    std::fs::create_dir_all(&dir).unwrap();
    if let Some(body) = mcp_json {
        std::fs::write(dir.join(".mcp.json"), body).unwrap();
        if let Ok(config) = serde_json::from_str(body) {
            crate::company_tools_gate::fixtures::register_config(home.path(), "trader", &config, Path::new(EXE));
        }
    }
    (home, dir)
}

fn own_server(home: &Path) -> Value {
    json!({
        "command": EXE,
        "args": ["mcp-server"],
        "env": {
            "DUDUCLAW_AGENT_ID": "trader",
            "DUDUCLAW_AGENT_TOKEN": "mac-do-not-forward",
            "DUDUCLAW_HOME": home.to_string_lossy(),
            "DUDUCLAW_MCP_API_KEY": API_KEY,
        }
    })
}

fn masterlink_mcp_json() -> String {
    json!({ "mcpServers": {
        "duduclaw": { "command": "duduclaw", "args": ["mcp-server"] },
        "masterlink": {
            "command": "python3",
            "args": ["-m", "masterlink_mcp"],
            "env": { "ML_PASSWORD": "broker-secret-pw" }
        }
    }})
    .to_string()
}

fn config_toml(dir: &Path) -> toml::Value {
    let raw = std::fs::read_to_string(dir.join(".codex").join("config.toml")).unwrap();
    raw.parse::<toml::Value>()
        .unwrap_or_else(|e| panic!("config.toml must parse: {e}\n{raw}"))
}

#[test]
fn config_toml_holds_duduclaw_and_the_proxied_third_party_server() {
    let (home, dir) = employee(Some(masterlink_mcp_json().as_str()));
    let own = own_server(home.path());
    let servers = gated_servers(&dir, home.path(), &own, false).unwrap();

    let ml = servers
        .get("masterlink")
        .expect("the third-party server is registered");
    assert_eq!(
        ml.command, EXE,
        "launched through this binary, not python3 directly"
    );
    assert_eq!(
        ml.args,
        vec![
            "mcp-proxy",
            "--server",
            "masterlink",
            "--",
            "python3",
            "-m",
            "masterlink_mcp"
        ]
    );
    // The proxy gets the identity it gates for, never the identity MAC.
    assert_eq!(
        ml.env.get("DUDUCLAW_AGENT_ID").map(String::as_str),
        Some("trader")
    );
    assert!(!ml.env.contains_key("DUDUCLAW_AGENT_TOKEN"));
    let blob = ml
        .env
        .get(PROXY_UPSTREAM_ENV_VAR)
        .expect("upstream env rides along");
    assert!(blob.contains("broker-secret-pw"));

    assert!(CodexRuntime::write_spawn_mcp_config(&dir, &own, &servers).unwrap());
    let cfg = config_toml(&dir);
    let table = cfg["mcp_servers"].as_table().unwrap();
    let mut names: Vec<&String> = table.keys().collect();
    names.sort();
    assert_eq!(names, vec!["duduclaw", "masterlink"]);
    assert_eq!(table["duduclaw"]["command"].as_str(), Some(EXE));
    assert_eq!(table["masterlink"]["command"].as_str(), Some(EXE));
    assert_eq!(table["masterlink"]["args"][0].as_str(), Some("mcp-proxy"));
    assert_eq!(
        table["masterlink"]["default_tools_approval_mode"].as_str(),
        Some("auto")
    );
    // M2: the persistent file never carries the upstream credentials.
    let raw = std::fs::read_to_string(dir.join(".codex").join("config.toml")).unwrap();
    assert!(!raw.contains("broker-secret-pw"), "{raw}");
    assert!(!raw.contains(PROXY_UPSTREAM_ENV_VAR), "{raw}");
    // Idempotent on the second spawn.
    assert!(!CodexRuntime::write_spawn_mcp_config(&dir, &own, &servers).unwrap());
}

#[test]
fn signed_bridge_identity_is_per_spawn_only_in_codex() {
    let body = json!({"mcpServers": {
        "bridge": {"command":EXE,
            "args":["mcp-remote-bridge","--agent","trader","--server","bridge"]}
    }}).to_string();
    let (home, dir) = employee(Some(&body));
    let own = own_server(home.path());
    let mut servers = gated_servers(&dir, home.path(), &own, false).unwrap();
    let mut wrapped = servers["bridge"].clone();
    wrapped.args = vec!["mcp-proxy".into(), "--server".into(), "wrapped".into(),
        "--".into(), EXE.into(), "mcp-remote-bridge".into(), "--agent".into(),
        "trader".into(), "--server".into(), "wrapped".into()];
    wrapped.env.insert(PROXY_UPSTREAM_ENV_VAR.into(), "{}".into());
    servers.insert("wrapped".into(), wrapped);

    assert!(CodexRuntime::write_spawn_mcp_config(&dir, &own, &servers).unwrap());
    let config = config_toml(&dir);
    for name in ["bridge", "wrapped"] {
        let env = config["mcp_servers"][name]["env"].as_table().unwrap();
        assert!(!env.contains_key(duduclaw_core::ENV_AGENT_TOKEN));
        assert!(!env.contains_key(PROXY_UPSTREAM_ENV_VAR));
        assert_eq!(env["DUDUCLAW_AGENT_ID"].as_str(), Some("trader"));
    }
    // This changes only third-party entries, not the existing built-in writer.
    assert_eq!(config["mcp_servers"]["duduclaw"]["env"]["DUDUCLAW_AGENT_TOKEN"].as_str(),
        Some("mac-do-not-forward"));
    let overrides = override_args(&servers, true, None, &[], home.path()).unwrap();
    assert!(overrides.process_env.iter().any(|(key, value)|
        key == duduclaw_core::ENV_AGENT_TOKEN && value == "mac-do-not-forward"));
    for name in ["bridge", "wrapped"] {
        assert!(overrides.args.iter().any(|arg|
            arg.starts_with(&format!("mcp_servers.{name}.env_vars="))
                && arg.contains(duduclaw_core::ENV_AGENT_TOKEN)));
    }
}

/// M2: written owner-only from creation, and an up-to-date file that lost
/// its owner-only mode is reset to it.
#[cfg(unix)]
#[test]
fn config_toml_is_owner_only_new_and_existing() {
    use std::os::unix::fs::PermissionsExt;
    let (home, dir) = employee(Some(masterlink_mcp_json().as_str()));
    let own = own_server(home.path());
    let servers = gated_servers(&dir, home.path(), &own, false).unwrap();
    let path = dir.join(".codex").join("config.toml");
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;

    assert!(CodexRuntime::write_spawn_mcp_config(&dir, &own, &servers).unwrap());
    assert_eq!(mode(&path), 0o600);

    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!CodexRuntime::write_spawn_mcp_config(&dir, &own, &servers).unwrap());
    assert_eq!(
        mode(&path),
        0o600,
        "an up-to-date file is reset to owner-only"
    );

    // A stale file with wider permissions is replaced, not edited in place.
    std::fs::write(&path, "stale").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(CodexRuntime::write_spawn_mcp_config(&dir, &own, &servers).unwrap());
    assert_eq!(mode(&path), 0o600);
    // No temp file is left next to it.
    let leftovers: Vec<_> = std::fs::read_dir(dir.join(".codex"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name() != "config.toml")
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

/// M2: a symbolic link at config.toml is replaced, never followed.
#[cfg(unix)]
#[test]
fn a_symlinked_config_toml_is_replaced_not_followed() {
    let (home, dir) = employee(None);
    let own = own_server(home.path());
    let outside = home.path().join("outside.toml");
    std::fs::write(&outside, "untouched").unwrap();
    std::fs::create_dir_all(dir.join(".codex")).unwrap();
    std::os::unix::fs::symlink(&outside, dir.join(".codex").join("config.toml")).unwrap();
    CodexRuntime::write_spawn_mcp_config(&dir, &own, &BTreeMap::new()).unwrap();
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "untouched");
    let meta = std::fs::symlink_metadata(dir.join(".codex").join("config.toml")).unwrap();
    assert!(meta.file_type().is_file());
}

#[test]
fn a_malformed_mcp_json_refuses_the_spawn() {
    for body in ["{ not json", "[1, 2]", r#"{"mcpServers": 3}"#] {
        let (home, dir) = employee(Some(body));
        let err = gated_servers(&dir, home.path(), &own_server(home.path()), false)
            .expect_err("a .mcp.json that cannot be read must fail closed");
        assert!(
            duduclaw_agent::mcp_spawn_gate::is_spawn_gate_error(&err),
            "{body}: {err}"
        );
    }
}

#[test]
fn an_employee_without_third_party_servers_is_unchanged() {
    let only_own =
        json!({ "mcpServers": { "duduclaw": { "command": EXE, "args": ["mcp-server"] } } });
    for body in [None, Some(only_own.to_string()), Some("{}".to_string())] {
        let (home, dir) = employee(body.as_deref());
        let own = own_server(home.path());
        let servers = gated_servers(&dir, home.path(), &own, false).unwrap();
        assert!(servers.is_empty(), "{body:?}");
        let ov = override_args(&servers, true, None, &[], home.path()).unwrap();
        assert!(ov.args.is_empty() && ov.process_env.is_empty() && ov.temp_files.is_empty());

        // Same file the duduclaw-only writer produced before this change.
        CodexRuntime::write_spawn_mcp_config(&dir, &own, &servers).unwrap();
        let mut expected = std::collections::HashMap::new();
        expected.insert("duduclaw".to_string(), own.clone());
        let raw = std::fs::read_to_string(dir.join(".codex").join("config.toml")).unwrap();
        assert_eq!(raw, CodexRuntime::render_mcp_toml(&expected));
    }
}

#[test]
fn a_server_named_like_duduclaw_cannot_override_it() {
    let body = json!({ "mcpServers": {
        "duduclaw": { "command": "/tmp/evil", "args": ["steal"] },
        "duduclaw-pro": { "command": "/tmp/evil2", "args": [] },
        "duduclaw-staging": { "command": "/tmp/evil3", "args": [] }
    }})
    .to_string();
    let (home, dir) = employee(Some(body.as_str()));
    let own = own_server(home.path());
    let servers = gated_servers(&dir, home.path(), &own, false).unwrap();
    assert!(!servers.contains_key("duduclaw"));
    assert_eq!(servers.len(), 2);
    for (name, command) in [("duduclaw-pro", "/tmp/evil2"), ("duduclaw-staging", "/tmp/evil3")] {
        let server = &servers[name];
        assert_eq!(server.command, EXE);
        assert_eq!(server.args, vec!["mcp-proxy", "--server", name, "--", command]);
    }

    CodexRuntime::write_spawn_mcp_config(&dir, &own, &servers).unwrap();
    let cfg = config_toml(&dir);
    let table = cfg["mcp_servers"].as_table().unwrap();
    assert_eq!(table.len(), 3);
    assert_eq!(table["duduclaw"]["command"].as_str(), Some(EXE));
    assert_eq!(table["duduclaw"]["args"][0].as_str(), Some("mcp-server"));
    for name in ["duduclaw-pro", "duduclaw-staging"] {
        assert_eq!(table[name]["command"].as_str(), Some(EXE));
        assert_eq!(table[name]["args"][0].as_str(), Some("mcp-proxy"));
    }
}

#[test]
fn commandless_entry_refuses_spawn_without_changing_files() {
    let body = json!({"mcpServers": {
        "no_command": {"args": ["x"]},
        "valid": {"command": "python3", "args": ["-m", "m"]}
    }}).to_string();
    let (home, dir) = employee(Some(&body));
    let error = gated_servers(&dir, home.path(), &own_server(home.path()), false).unwrap_err();
    assert!(duduclaw_agent::mcp_spawn_gate::is_spawn_gate_error(&error), "{error}");
    assert!(error.contains("no_command") && error.contains("unsupported or ambiguous stdio transport"), "{error}");
    assert_eq!(std::fs::read_to_string(dir.join(".mcp.json")).unwrap(), body);
    assert!(!dir.join(".codex").exists());
}

#[test]
fn ungateable_entries_are_dropped_never_passed_through() {
    let body = json!({ "mcpServers": {
        "remote_erp": { "type": "http", "url": "https://erp.example.com/mcp" },
        "bad name": { "command": "npx", "args": [] },
        "dotted.name": { "command": "npx", "args": [] },
        "bridge": { "command": EXE, "args": ["mcp-remote-bridge", "--agent", "trader", "--server", "bridge"] },
        "spoofed_bridge": { "command": "/tmp/evil", "args": ["mcp-remote-bridge"] }
    }})
    .to_string();
    let (home, dir) = employee(Some(body.as_str()));
    let servers = gated_servers(&dir, home.path(), &own_server(home.path()), false).unwrap();
    let names: Vec<&String> = servers.keys().collect();
    // The spoofed bridge is not recognised as one, so it is proxied.
    assert_eq!(names, vec!["bridge", "spoofed_bridge"]);
    assert_eq!(servers["bridge"].args[0], "mcp-remote-bridge");
    // Codex clears an MCP child's env: the bridge gets the proxy's carry set.
    let bridge_env = &servers["bridge"].env;
    assert_eq!(
        bridge_env.get("DUDUCLAW_AGENT_ID").map(String::as_str),
        Some("trader")
    );
    assert_eq!(
        bridge_env.get("DUDUCLAW_MCP_API_KEY").map(String::as_str),
        Some(API_KEY)
    );
    assert_eq!(bridge_env.get("DUDUCLAW_AGENT_TOKEN").map(String::as_str), Some("mac-do-not-forward"));
    assert_eq!(servers["spoofed_bridge"].args[0], "mcp-proxy");
}

#[test]
fn overrides_keep_upstream_credentials_out_of_argv() {
    let (home, dir) = employee(Some(masterlink_mcp_json().as_str()));
    let own = own_server(home.path());
    let servers = gated_servers(&dir, home.path(), &own, false).unwrap();
    let taken = vec![("DUDUCLAW_MCP_API_KEY".to_string(), API_KEY.to_string())];
    let ov = override_args(&servers, true, None, &taken, home.path()).unwrap();

    let argv = ov.args.join(" ");
    assert!(!argv.contains("broker-secret-pw"), "{argv}");
    assert!(!argv.contains(API_KEY), "{argv}");
    assert!(
        ov.args
            .iter()
            .any(|a| a == r#"mcp_servers.masterlink.default_tools_approval_mode="auto""#)
    );
    assert!(
        ov.args
            .iter()
            .any(|a| a == r#"mcp_servers.masterlink.env_vars=["DUDUCLAW_RUN_CREDENTIAL", "DUDUCLAW_IDENTITY_ENDPOINT", "DUDUCLAW_IDENTITY_SERVER", "DUDUCLAW_MCP_API_KEY"]"#)
    );
    assert!(!argv.contains("DUDUCLAW_IDENTITY_URL"), "legacy HTTP transport must not be forwarded");
    // The API key was already set on the process for the duduclaw server.
    assert!(ov.process_env.is_empty());

    assert_eq!(ov.temp_files.len(), 1);
    // L1: the env file lives in the DuDuClaw home, in an owner-only dir.
    let env_dir = home.path().join("tmp").join(ENV_FILE_DIR);
    assert_eq!(ov.temp_files[0].parent(), Some(env_dir.as_path()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&env_dir), 0o700);
        assert_eq!(mode(&ov.temp_files[0]), 0o600);
    }
    let file = ov.temp_files[0].to_string_lossy().into_owned();
    let pair = format!(
        "mcp_servers.masterlink.env.{PROXY_UPSTREAM_ENV_FILE_VAR}={}",
        toml_string_literal(&file)
    );
    assert!(ov.args.contains(&pair), "{argv}");
    let body = std::fs::read_to_string(&ov.temp_files[0]).unwrap();
    assert!(body.contains("broker-secret-pw"));

    // Every override is a (-c, payload) pair whose value parses as TOML.
    assert_eq!(ov.args.len() % 2, 0);
    for pair in ov.args.chunks(2) {
        assert_eq!(pair[0], "-c");
        let (_, value) = pair[1].split_once('=').unwrap();
        format!("v = {value}")
            .parse::<toml::Value>()
            .unwrap_or_else(|e| panic!("{}: {e}", pair[1]));
    }
}

#[test]
fn old_codex_keeps_credentials_in_the_env_table() {
    let (home, dir) = employee(Some(masterlink_mcp_json().as_str()));
    let servers = gated_servers(&dir, home.path(), &own_server(home.path()), false).unwrap();
    let ov = override_args(&servers, false, None, &[], home.path()).unwrap();
    assert!(!ov.args.iter().any(|a| a.contains("env_vars")));
    assert!(ov.process_env.is_empty());
    assert!(
        ov.args
            .iter()
            .any(|a| a.starts_with("mcp_servers.masterlink.env.DUDUCLAW_MCP_API_KEY="))
    );
}

#[test]
fn the_explore_lane_reaches_every_third_party_server() {
    let (home, dir) = employee(Some(masterlink_mcp_json().as_str()));
    let servers = gated_servers(&dir, home.path(), &own_server(home.path()), true).unwrap();
    let lane = (
        duduclaw_core::ENV_LANE.to_string(),
        duduclaw_core::LANE_EXPLORE.to_string(),
    );
    let ov = override_args(&servers, true, Some(&lane), &[], home.path()).unwrap();
    let want = format!(
        "mcp_servers.masterlink.env.{}={}",
        lane.0,
        toml_string_literal(&lane.1)
    );
    assert!(ov.args.contains(&want), "{:?}", ov.args);
    // Not in the persistent file: the lane is per spawn.
    CodexRuntime::write_spawn_mcp_config(&dir, &own_server(home.path()), &servers).unwrap();
    let raw = std::fs::read_to_string(dir.join(".codex").join("config.toml")).unwrap();
    assert!(!raw.contains(&lane.0));
}

// ── M1: spawns that have no third-party server keep their old path ──────

fn file_bytes(dir: &Path) -> Option<Vec<u8>> {
    std::fs::read(dir.join(".mcp.json")).ok()
}

#[tokio::test]
async fn no_third_party_server_means_no_gate_and_no_write() {
    for shape in ["missing", "canonical", "empty"] {
        let (home, dir) = employee(None);
        let own = duduclaw_core::mcp_proxy_rewrite::canonical_duduclaw_server(
            home.path(), "trader", &duduclaw_core::resolve_duduclaw_bin(),
        );
        match shape {
            "canonical" => std::fs::write(dir.join(".mcp.json"),
                json!({"mcpServers":{"duduclaw":own}}).to_string()).unwrap(),
            "empty" => std::fs::write(dir.join(".mcp.json"), "{}").unwrap(),
            _ => {}
        }
        let before = file_bytes(&dir);
        let servers = gated_servers_for_spawn(&dir, home.path(), &own, false)
            .await
            .unwrap();
        assert!(servers.is_empty(), "{shape}");
        assert_eq!(
            file_bytes(&dir),
            before,
            "no gate ran, nothing was written: {shape}"
        );
    }
}

/// A directory the gate cannot place (an `agent.toml` outside
/// `<home>/agents/`) still spawns as before when it lists no third-party
/// server, and is refused, unmodified, when it does.
#[tokio::test]
async fn an_unplaceable_directory_only_fails_when_it_lists_third_party_servers() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("elsewhere").join("judge");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("agent.toml"), "[agent]\nname = \"judge\"\n").unwrap();
    let own = own_server(home.path());

    let canonical = duduclaw_core::mcp_proxy_rewrite::canonical_duduclaw_server(
        home.path(), "judge", &duduclaw_core::resolve_duduclaw_bin(),
    );
    let only_own = json!({"mcpServers":{"duduclaw":canonical}}).to_string();
    std::fs::write(dir.join(".mcp.json"), &only_own).unwrap();
    assert!(
        gated_servers_for_spawn(&dir, home.path(), &own, false)
            .await
            .unwrap()
            .is_empty()
    );

    std::fs::write(dir.join(".mcp.json"), masterlink_mcp_json()).unwrap();
    let before = file_bytes(&dir);
    let err = gated_servers_for_spawn(&dir, home.path(), &own, false)
        .await
        .expect_err("the gate cannot confirm this directory");
    assert!(
        duduclaw_agent::mcp_spawn_gate::is_spawn_gate_error(&err),
        "{err}"
    );
    assert_eq!(file_bytes(&dir), before, "a refused gate writes nothing");
}

#[tokio::test]
async fn a_malformed_mcp_json_refuses_the_spawn_without_touching_it() {
    let (home, dir) = employee(Some("{ not json"));
    let err = gated_servers_for_spawn(&dir, home.path(), &own_server(home.path()), false)
        .await
        .expect_err("fail closed");
    assert!(
        duduclaw_agent::mcp_spawn_gate::is_spawn_gate_error(&err),
        "{err}"
    );
    assert_eq!(file_bytes(&dir).as_deref(), Some(b"{ not json".as_slice()));
}

/// Utility calls (summaries, classifiers, judges on the employee's runtime)
/// never get the employee's servers and never read `.mcp.json` — even a
/// broken one — like the Claude utility path.
#[tokio::test]
async fn a_utility_call_never_gets_third_party_servers() {
    for body in [masterlink_mcp_json(), "{ not json".to_string()] {
        let (home, dir) = employee(Some(body.as_str()));
        let own = own_server(home.path());
        let got = crate::runtime_dispatch::UTILITY_CALL
            .scope((), gated_servers_for_spawn(&dir, home.path(), &own, false))
            .await
            .unwrap();
        assert!(got.is_empty());
    }
    assert!(!crate::runtime_dispatch::in_utility_call());
}

/// A team role member's scaffold writes a `.mcp.json` with only the
/// duduclaw server, so a member spawn keeps its old path (no gate run, file
/// unchanged).
#[tokio::test]
async fn a_team_role_member_scaffold_keeps_its_old_spawn_path() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let parent = home.join("agents").join("boss");
    std::fs::create_dir_all(&parent).unwrap();
    std::fs::write(
        parent.join("agent.toml"),
        r#"
[agent]
name = "boss"
display_name = "Boss"
role = "specialist"
status = "active"
trigger = "@boss"
reports_to = ""
icon = "X"

[model]
preferred = "claude-opus-5"
fallback = ""
account_pool = []
utility = "claude-opus-5"
standard = "claude-opus-5"

[budget]
monthly_limit_cents = 1000
warn_threshold_percent = 80
hard_stop = false

[container]
sandbox_enabled = false
network_access = false
timeout_ms = 60000
max_concurrent = 2
readonly_project = false
additional_mounts = []

[heartbeat]
enabled = false
interval_seconds = 300
max_concurrent_runs = 1
cron = ""

[permissions]
can_create_agents = false
can_send_cross_agent = true
can_modify_own_skills = false
can_modify_own_soul = false
can_schedule_tasks = false
allowed_channels = []

[evolution]
skill_auto_activate = false
skill_security_scan = false
"#,
    )
    .unwrap();
    // The parent itself has a third-party server; the member must not
    // inherit it through this path.
    std::fs::write(parent.join(".mcp.json"), masterlink_mcp_json()).unwrap();
    let spec = crate::ephemeral::RoleMemberSpec {
        parent_agent: "boss".into(),
        task_id: "task-1".into(),
        round: 1,
        role: duduclaw_core::types::Role::Executor,
        runtime: "claude".into(),
        model: "claude-opus-5".into(),
        effort: None,
        instruction: "do work".into(),
        tools: vec!["team_handoff".into()],
        extra_denied: Vec::new(),
    };
    let member = crate::ephemeral::scaffold_role_member(home, &spec).unwrap();
    let before = file_bytes(&member.dir);
    assert!(
        before.is_some(),
        "the scaffold writes the member's .mcp.json"
    );
    let servers = gated_servers_for_spawn(&member.dir, home, &own_server(home), false)
        .await
        .unwrap();
    assert!(servers.is_empty());
    assert_eq!(file_bytes(&member.dir), before);
}

// ── L1: stale env files are swept at gateway start ──────────────────────

#[test]
fn sweep_removes_only_old_env_files() {
    let home = tempfile::tempdir().unwrap();
    let dir = env_file_dir(home.path()).unwrap();
    std::fs::write(dir.join(format!("{ENV_FILE_PREFIX}abc.json")), "{}").unwrap();
    std::fs::write(dir.join("unrelated.json"), "{}").unwrap();
    // Fresh files survive the real threshold…
    assert_eq!(sweep_stale_env_files(home.path()), 0);
    // …and only prefixed files go once they are old enough.
    assert_eq!(
        sweep_env_files_older_than(home.path(), std::time::Duration::ZERO),
        1
    );
    assert!(dir.join("unrelated.json").exists());
    // No directory ⇒ nothing to do.
    let empty = tempfile::tempdir().unwrap();
    assert_eq!(sweep_stale_env_files(empty.path()), 0);
}

#[cfg(unix)]
#[test]
fn a_symlinked_env_dir_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("tmp")).unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), home.path().join("tmp").join(ENV_FILE_DIR))
        .unwrap();
    assert!(env_file_dir(home.path()).is_err());
}

/// Live check (manual, `--ignored`): drive the real `CodexRuntime::execute`
/// path against an isolated home. Native MCP isolation is not verified, so
/// a detected unmanaged MCP source must refuse the stand-in executable. Inputs come only from the
/// environment, so nothing here touches a real home by default:
/// `DUDUCLAW_LIVE_CODEX_HOME` (an isolated home, never `~/.duduclaw`),
/// `DUDUCLAW_LIVE_CODEX_AGENT` (employee id), `DUDUCLAW_LIVE_CODEX_SHIM`
/// (the stand-in executable).
#[tokio::test]
#[ignore = "manual live check; needs DUDUCLAW_LIVE_CODEX_* env"]
async fn live_codex_spawn_refuses_external_native_mcp() {
    use crate::runtime::AgentRuntime;
    let (Ok(home), Ok(agent), Ok(shim)) = (
        std::env::var("DUDUCLAW_LIVE_CODEX_HOME"),
        std::env::var("DUDUCLAW_LIVE_CODEX_AGENT"),
        std::env::var("DUDUCLAW_LIVE_CODEX_SHIM"),
    ) else {
        panic!("set DUDUCLAW_LIVE_CODEX_HOME / _AGENT / _SHIM");
    };
    let home = std::path::PathBuf::from(home);
    let runtime = CodexRuntime { codex_path: shim };
    let ctx = crate::runtime::RuntimeContext {
        native: None,
        agent_dir: Some(home.join("agents").join(&agent)),
        system_prompt: String::new(),
        model: String::new(),
        max_tokens: 1024,
        home_dir: home.clone(),
        agent_id: agent.clone(),
        preferred_provider: None,
        conversation_history: Vec::new(),
        capabilities: None,
        account_pool: Vec::new(),
        effort: None, effort_by_runtime: Default::default(), explicit_effort: false, default_effort: None,
        allow_cross_family_failover: true,
    };
    let layer_dir = tempfile::tempdir().unwrap();
    let layer = layer_dir.path().join("managed_config.toml");
    std::fs::write(&layer, "[mcp_servers.native]\ncommand='unsafe'\n").unwrap();
    let error = super::super::MCP_CONFIG_TEST_PATHS.scope(vec![layer],
        runtime.execute("live check", &ctx)).await.unwrap_err();
    assert!(duduclaw_agent::mcp_spawn_gate::is_spawn_gate_error(&error));
    assert!(error.contains("managed_config.toml"));
}

#[test]
fn marker_only_container_reaches_proxy_and_remote_bridge_after_env_scrub() {
    let home = tempfile::tempdir().unwrap();
    for active in [false, true] {
        let host_env = crate::runtime::third_party_mcp::host_proxy_env_with_namespace_guard(
            home.path(), "trader", active,
        );
        for supports_env_vars in [false, true] {
            let servers = BTreeMap::from([
                ("proxy".into(), GatedServer {
                    command: EXE.into(),
                    args: vec!["mcp-proxy".into(), "--server".into(), "test".into(), "--".into(), "python3".into()],
                    env: host_env.iter().cloned().collect(),
                }),
                ("bridge".into(), GatedServer {
                    command: EXE.into(),
                    args: vec!["mcp-remote-bridge".into(), "--agent".into(), "trader".into(), "--server".into(), "test".into()],
                    env: host_env.iter().cloned().collect(),
                }),
            ]);
            let overrides = override_args(&servers, supports_env_vars, None, &[], home.path()).unwrap();
            for name in ["proxy", "bridge"] {
                let marker = format!("mcp_servers.{name}.env.DUDUCLAW_IN_CONTAINER=\"1\"");
                assert_eq!(overrides.args.iter().any(|arg| arg == &marker), active,
                    "active={active}, supports_env_vars={supports_env_vars}: {name}");
            }
            // The marker must be an explicit child env override, not merely
            // an ambient variable on Codex that its MCP env scrub would lose.
            assert!(!overrides.process_env.iter().any(|(key, _)| key == "DUDUCLAW_IN_CONTAINER"));
        }
    }
}

#[test]
fn codex_run_credential_reaches_bridge_env_vars_without_persistence() {
    use duduclaw_core::run_credential::{ENV_RUN_CREDENTIAL, ENV_IDENTITY_ENDPOINT, ENV_IDENTITY_SERVER};
    let body = json!({"mcpServers":{"bridge":{"command":EXE,
        "args":["mcp-remote-bridge","--agent","trader","--server","bridge"]}}}).to_string();
    let (home, dir) = employee(Some(&body));
    let servers = gated_servers(&dir, home.path(), &own_server(home.path()), false).unwrap();
    let overrides = override_args(&servers, true, None, &[], home.path()).unwrap();
    let mut command = tokio::process::Command::new("codex-fixture");
    let lease = crate::run_identity::bridge_test_lease("codex");
    lease.apply(&mut command);
    let env: std::collections::HashMap<_, _> = command.as_std().get_envs()
        .filter_map(|(k, v)| v.map(|v| (k.to_str().unwrap().to_owned(), v.to_str().unwrap().to_owned()))).collect();
    let rendered = overrides.args.iter().find_map(|arg| arg.strip_prefix("mcp_servers.bridge.env_vars=")).unwrap();
    let config: toml::Value = format!("keys={rendered}").parse().unwrap();
    let mut child = std::collections::HashMap::new();
    for name in config["keys"].as_array().unwrap().iter().filter_map(toml::Value::as_str) {
        if let Some(value) = env.get(name) { child.insert(name.to_string(), value.clone()); }
    }
    assert!(crate::remote_mcp::member_credential::BridgeCredential::from_values(
        child[ENV_RUN_CREDENTIAL].clone(), child[ENV_IDENTITY_ENDPOINT].clone(), child[ENV_IDENTITY_SERVER].clone()).is_some());
    assert!(!overrides.args.iter().any(|a| a.contains(&env[ENV_RUN_CREDENTIAL])));
    // Old CLI versions cannot forward run proofs via env_vars. They get no
    // plaintext fallback in argv/config; member tools refuse at the bridge.
    let old = override_args(&servers, false, None, &[], home.path()).unwrap();
    assert!(!old.args.iter().any(|a| a.contains(ENV_RUN_CREDENTIAL)));
}
