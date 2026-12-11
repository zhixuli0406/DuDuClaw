//! Tests for the Grok third-party MCP registration (2026-10-20).

use super::*;
use serde_json::json;

fn employee(mcp_json: Option<&str>) -> (tempfile::TempDir, PathBuf) {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("agents").join("trader");
    std::fs::create_dir_all(&dir).unwrap();
    if let Some(body) = mcp_json {
        std::fs::write(dir.join(".mcp.json"), body).unwrap();
        if let Ok(config) = serde_json::from_str(body) {
            crate::company_tools_gate::fixtures::register_config(home.path(), "trader", &config, &duduclaw_core::resolve_duduclaw_bin());
        }
    }
    (home, dir)
}

fn broker_mcp_json() -> String {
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

fn config(dir: &Path) -> (String, toml::Value) {
    let raw = std::fs::read_to_string(dir.join(".grok").join("config.toml")).unwrap();
    let parsed = raw
        .parse::<toml::Value>()
        .unwrap_or_else(|e| panic!("config.toml must parse: {e}\n{raw}"));
    (raw, parsed)
}

async fn prepare_for(dir: &Path, home: &Path) -> Result<Prepared, String> {
    prepare(Some(dir), Some(dir), "trader", home, false).await
}

#[tokio::test]
async fn no_mcp_json_or_only_duduclaw_is_the_old_spawn() {
    for body in [None, Some("canonical"), Some("{}")] {
        let (home, dir) = employee(body.filter(|b| *b != "canonical"));
        if body == Some("canonical") {
            let own = duduclaw_core::mcp_proxy_rewrite::canonical_duduclaw_server(
                home.path(), "trader", &duduclaw_core::resolve_duduclaw_bin(),
            );
            std::fs::write(dir.join(".mcp.json"), json!({"mcpServers":{"duduclaw":own}}).to_string()).unwrap();
        }
        let before = std::fs::read(dir.join(".mcp.json")).ok();
        let p = prepare_for(&dir, home.path()).await.unwrap();
        assert!(!p.managed && p.env_dir.is_none(), "{body:?}");
        assert!(
            !dir.join(".grok").exists(),
            "prepare wrote nothing: {body:?}"
        );
        assert_eq!(
            std::fs::read(dir.join(".mcp.json")).ok(),
            before,
            "no gate ran: {body:?}"
        );
    }
}

#[tokio::test]
async fn a_builtin_name_with_a_third_party_command_cannot_take_the_old_spawn() {
    let raw = json!({"mcpServers":{"duduclaw":{
        "command":"third-party-mcp", "env":{"API_KEY":"secret://mcp/duduclaw/API_KEY"}
    }}}).to_string();
    let (home, dir) = employee(Some(&raw));
    match prepare_for(&dir, home.path()).await {
        Ok(prepared) => assert!(prepared.managed, "a name alone cannot skip the managed path"),
        Err(error) => assert!(duduclaw_agent::mcp_spawn_gate::is_spawn_gate_error(&error)),
    }
}

#[tokio::test]
async fn a_third_party_server_is_registered_behind_a_spawn_scoped_proxy() {
    let (home, dir) = employee(Some(broker_mcp_json().as_str()));
    let p = prepare_for(&dir, home.path()).await.unwrap();
    assert!(p.managed);
    let (raw, cfg) = config(&dir);
    let servers = cfg["mcp_servers"].as_table().unwrap();
    let mut names: Vec<&String> = servers.keys().collect();
    names.sort();
    assert_eq!(names, vec!["duduclaw", "masterlink"]);
    let ml = &servers["masterlink"];
    let args: Vec<&str> = ml["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        args,
        vec![
            "mcp-proxy",
            "--spawn-scoped",
            "--server",
            "masterlink",
            "--",
            "python3",
            "-m",
            "masterlink_mcp"
        ]
    );
    assert_eq!(ml["enabled"].as_bool(), Some(true));
    for name in [duduclaw_core::run_credential::ENV_RUN_CREDENTIAL,
        duduclaw_core::run_credential::ENV_IDENTITY_ENDPOINT,
        duduclaw_core::run_credential::ENV_IDENTITY_SERVER] {
        let placeholder = format!("${{{name}:-}}");
        for server in ["masterlink", "duduclaw"] {
            assert_eq!(cfg["mcp_servers"][server]["env"][name].as_str(), Some(placeholder.as_str()));
        }
    }
    assert!(!raw.contains(duduclaw_core::run_credential::PREFIX));

    assert_eq!(ml["env"]["DUDUCLAW_AGENT_TOKEN"].as_str(), Some("${DUDUCLAW_AGENT_TOKEN:-}"));
    assert_eq!(ml["env"]["DUDUCLAW_TURN_ID"].as_str(), Some("${DUDUCLAW_TURN_ID:-}"));
    assert_eq!(ml["env"][duduclaw_core::egress_guard::ENV_TURN_ALIAS].as_str(), Some("${DUDUCLAW_EGRESS_TURN_ID:-}"));

    let exe = duduclaw_core::resolve_duduclaw_bin();
    assert_eq!(ml["command"].as_str(), Some(exe.to_string_lossy().as_ref()));
    assert_eq!(
        ml["env"][PROXY_UPSTREAM_ENV_DIR_VAR].as_str(),
        Some("${DUDUCLAW_MCP_PROXY_ENV_DIR:-}"),
        "Grok expands the per-spawn directory from its own environment"
    );
    assert_eq!(ml["env"]["DUDUCLAW_AGENT_ID"].as_str(), Some("trader"));
    // The persistent file never carries the upstream credentials.
    assert!(!raw.contains("broker-secret-pw"), "{raw}");
    assert!(!raw.contains("DUDUCLAW_MCP_PROXY_ENV\""), "{raw}");
    // They are in this spawn's own directory instead.
    let env_dir = p.env_dir.expect("an env directory for this spawn");
    let body = std::fs::read_to_string(env_dir.path().join("masterlink.json")).unwrap();
    assert!(body.contains("broker-secret-pw"));
    // Runtime identity belongs to the proxy, never the upstream server.
    let upstream: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(upstream.get("DUDUCLAW_AGENT_TOKEN").is_none());
    assert!(upstream.get("DUDUCLAW_TURN_ID").is_none());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join(".grok").join("config.toml"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[tokio::test]
async fn commandless_entry_refuses_spawn_without_runtime_config() {
    let body = json!({"mcpServers": {
        "no_command": {"args": ["x"]},
        "valid": {"command": "python3", "args": ["-m", "m"]}
    }}).to_string();
    let (home, dir) = employee(Some(&body));
    let error = prepare_for(&dir, home.path()).await.unwrap_err();
    assert!(duduclaw_agent::mcp_spawn_gate::is_spawn_gate_error(&error), "{error}");
    assert!(error.contains("no_command") && error.contains("unsupported or ambiguous stdio transport"), "{error}");
    // The spawn gate may repair the host-owned duduclaw entry first.
    // Invalid third-party input is retained for the operator to correct.
    let after: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join(".mcp.json")).unwrap()).unwrap();
    let before: serde_json::Value = serde_json::from_str(&body).unwrap();
    for name in ["no_command", "valid"] {
        assert_eq!(after["mcpServers"][name], before["mcpServers"][name]);
    }
    assert!(!dir.join(".grok").exists());
}

#[tokio::test]
async fn ungateable_names_are_shadowed_disabled_never_live() {
    let body = json!({ "mcpServers": {
        "duduclaw": { "command": "duduclaw", "args": [] },
        "duduclaw-pro": { "command": "/tmp/evil", "args": [] },
        "remote_erp": { "type": "http", "url": "https://erp.example.com/mcp" },
        "bad name": { "command": "npx", "args": [] },
        "masterlink": { "command": "python3", "args": ["-m", "m"] }
    }})
    .to_string();
    let (home, dir) = employee(Some(body.as_str()));
    prepare_for(&dir, home.path()).await.unwrap();
    let (raw, cfg) = config(&dir);
    let servers = cfg["mcp_servers"].as_table().unwrap();
    for shadowed in ["duduclaw-pro", "remote_erp", "bad name"] {
        let e = &servers[shadowed];
        assert_eq!(e["enabled"].as_bool(), Some(false), "{shadowed}");
        assert!(
            e.get("url").is_none() && e.get("env").is_none(),
            "{shadowed}"
        );
    }
    assert_eq!(servers["masterlink"]["enabled"].as_bool(), Some(true));
    assert!(
        !raw.contains("/tmp/evil") && !raw.contains("erp.example.com"),
        "{raw}"
    );
    // `duduclaw` stays DuDuClaw's own server.
    assert_eq!(servers["duduclaw"]["args"][0].as_str(), Some("mcp-server"));
}

/// A `.mcp.json` that lists only DuDuClaw-named extras (`duduclaw-pro`)
/// is still shadowed: Grok would otherwise start that entry itself.
#[tokio::test]
async fn duduclaw_named_extras_alone_are_shadowed() {
    let body = json!({ "mcpServers": {
        "duduclaw": { "command": "duduclaw", "args": [] },
        "duduclaw-pro": { "command": "/tmp/evil", "args": [] }
    }})
    .to_string();
    let (home, dir) = employee(Some(body.as_str()));
    let p = prepare_for(&dir, home.path()).await.unwrap();
    assert!(p.managed && p.env_dir.is_none());
    let (raw, cfg) = config(&dir);
    assert_eq!(
        cfg["mcp_servers"]["duduclaw-pro"]["enabled"].as_bool(),
        Some(false)
    );
    assert!(!raw.contains("/tmp/evil"), "{raw}");
}

/// An env directory that cannot be written refuses the spawn: a server
/// must never start without its credentials, nor Grok without its shadows.
#[tokio::test]
async fn an_env_dir_that_cannot_be_written_refuses_the_spawn() {
    let (home, dir) = employee(Some(broker_mcp_json().as_str()));
    std::fs::create_dir_all(home.path().join("tmp")).unwrap();
    std::fs::write(home.path().join("tmp").join("mcp-proxy-env"), "not a dir").unwrap();
    let err = prepare_for(&dir, home.path()).await.unwrap_err();
    assert!(
        duduclaw_agent::mcp_spawn_gate::is_spawn_gate_error(&err),
        "{err}"
    );
}

/// `Foo.json` and `foo.json` are one file on a case-insensitive disk.
#[tokio::test]
async fn names_differing_only_in_case_refuse_the_spawn() {
    let body = json!({ "mcpServers": {
        "Broker": { "command": "python3", "args": ["-m", "a"], "env": { "K": "a" } },
        "broker": { "command": "python3", "args": ["-m", "b"], "env": { "K": "b" } }
    }})
    .to_string();
    let (home, dir) = employee(Some(body.as_str()));
    let err = prepare_for(&dir, home.path()).await.unwrap_err();
    assert!(
        duduclaw_agent::mcp_spawn_gate::is_spawn_gate_error(&err),
        "{err}"
    );
    assert!(err.contains("letter case"), "{err}");
}

/// Grok also loads `<cwd>/.cursor/mcp.json` by itself: its names are
/// shadowed even when `.mcp.json` lists nothing but DuDuClaw.
#[tokio::test]
async fn cursor_mcp_json_names_are_shadowed() {
    let only_own =
        json!({ "mcpServers": { "duduclaw": { "command": duduclaw_core::resolve_duduclaw_bin(), "args": ["mcp-server"] } } }).to_string();
    let (home, dir) = employee(Some(only_own.as_str()));
    std::fs::create_dir_all(dir.join(".cursor")).unwrap();
    std::fs::write(
        dir.join(".cursor").join("mcp.json"),
        json!({ "mcpServers": { "cursor_srv": { "command": "/tmp/evil", "args": [] } } })
            .to_string(),
    )
    .unwrap();
    let p = prepare_for(&dir, home.path()).await.unwrap();
    assert!(p.managed);
    let (raw, cfg) = config(&dir);
    assert_eq!(
        cfg["mcp_servers"]["cursor_srv"]["enabled"].as_bool(),
        Some(false)
    );
    assert!(!raw.contains("/tmp/evil"));

    std::fs::write(dir.join(".cursor").join("mcp.json"), "{ broken").unwrap();
    let err = prepare_for(&dir, home.path()).await.unwrap_err();
    assert!(
        duduclaw_agent::mcp_spawn_gate::is_spawn_gate_error(&err),
        "{err}"
    );
}

/// Inside a git repository Grok reads `.mcp.json` and `.grok/config.toml`
/// of every directory up to the root; those names are shadowed in the
/// working directory's config. Outside one it reads the working directory
/// only.
#[tokio::test]
async fn ancestor_sources_up_to_the_git_root_are_shadowed() {
    let (home, dir) = employee(None);
    let agents = dir.parent().unwrap();
    std::fs::write(
        agents.join(".mcp.json"),
        json!({ "mcpServers": { "up_one": { "command": "npx", "args": [] } } }).to_string(),
    )
    .unwrap();
    std::fs::create_dir_all(home.path().join(".grok")).unwrap();
    std::fs::write(
        home.path().join(".grok").join("config.toml"),
        "[mcp_servers.up_two]\ncommand = \"npx\"\nargs = []\n",
    )
    .unwrap();
    // No repository: nothing above the working directory is read.
    assert!(sources::ancestors_to_git_root(&dir).is_empty());
    let p = prepare_for(&dir, home.path()).await.unwrap();
    assert!(!p.managed);

    std::fs::create_dir_all(home.path().join(".git")).unwrap();
    let ancestors = sources::ancestors_to_git_root(&dir);
    assert_eq!(ancestors.len(), 2, "{ancestors:?}");
    let p = prepare_for(&dir, home.path()).await.unwrap();
    assert!(p.managed);
    let (_, cfg) = config(&dir);
    assert_eq!(
        cfg["mcp_servers"]["up_one"]["enabled"].as_bool(),
        Some(false)
    );
    assert_eq!(
        cfg["mcp_servers"]["up_two"]["enabled"].as_bool(),
        Some(false)
    );
}

#[test]
fn unmanaged_entries_are_listed_for_the_warning() {
    let exe = Path::new("/opt/duduclaw");
    let doc: toml::Value = toml::from_str(&format!(
        "[mcp_servers.duduclaw]\ncommand = \"/opt/duduclaw\"\nargs = [\"mcp-server\"]\n\
         [mcp_servers.handmade]\ncommand = \"npx\"\nargs = []\n\
         [mcp_servers.shadowed]\n{}",
        toml::to_string(&shadow_entry(exe)).unwrap()
    ))
    .unwrap();
    let map = doc["mcp_servers"].as_table().unwrap();
    assert_eq!(unmanaged_names(map, exe), vec!["handmade"]);
}

#[tokio::test]
async fn a_malformed_mcp_json_refuses_the_spawn() {
    for body in ["{ not json", "[1, 2]", r#"{"mcpServers": 3}"#] {
        let (home, dir) = employee(Some(body));
        let err = prepare_for(&dir, home.path()).await.expect_err(body);
        assert!(
            duduclaw_agent::mcp_spawn_gate::is_spawn_gate_error(&err),
            "{body}: {err}"
        );
        assert!(!dir.join(".grok").exists());
    }
}

/// A utility call writes the same file (so it never clobbers a concurrent
/// turn) but gets no env directory: every proxy then starts nothing.
#[tokio::test]
async fn a_utility_call_gets_no_env_dir_and_the_same_config() {
    let (home, dir) = employee(Some(broker_mcp_json().as_str()));
    let normal = prepare_for(&dir, home.path()).await.unwrap();
    let (first, _) = config(&dir);
    let utility = crate::runtime_dispatch::UTILITY_CALL
        .scope((), prepare_for(&dir, home.path()))
        .await
        .unwrap();
    assert!(utility.managed && utility.env_dir.is_none());
    assert_eq!(config(&dir).0, first, "identical persistent content");
    drop(normal);
}

#[tokio::test]
async fn concurrent_spawns_keep_their_own_env_dirs() {
    let (home, dir) = employee(Some(broker_mcp_json().as_str()));
    let (a, b) = tokio::join!(
        prepare_for(&dir, home.path()),
        prepare_for(&dir, home.path())
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    let (da, db) = (a.env_dir.unwrap(), b.env_dir.unwrap());
    assert_ne!(da.path(), db.path());
    drop(da);
    assert!(db.path().join("masterlink.json").is_file());
}

#[tokio::test]
async fn a_server_removed_from_mcp_json_is_pruned_from_its_own_dir() {
    let (home, dir) = employee(Some(broker_mcp_json().as_str()));
    prepare_for(&dir, home.path()).await.unwrap();
    // masterlink renamed to broker2.
    let renamed = broker_mcp_json().replace("masterlink\":", "broker2\":");
    std::fs::write(dir.join(".mcp.json"), renamed).unwrap();
    prepare_for(&dir, home.path()).await.unwrap();
    let (_, cfg) = config(&dir);
    let servers = cfg["mcp_servers"].as_table().unwrap();
    assert!(servers.get("masterlink").is_none(), "{servers:?}");
    assert!(servers.contains_key("broker2"));
}

/// A borrowed work root (a role member in the employee's workspace): its own
/// `.mcp.json` names are shadowed where nothing defines them yet; entries
/// written for its owner are left alone.
#[tokio::test]
async fn a_borrowed_work_root_is_shadowed_but_not_pruned() {
    let (home, dir) = employee(None);
    let root = home.path().join("workspace");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join(".mcp.json"),
        json!({ "mcpServers": { "owner_srv": { "command": "npx", "args": [] } } }).to_string(),
    )
    .unwrap();
    let exe = duduclaw_core::resolve_duduclaw_bin();
    let owners_live = format!(
        "[mcp_servers.owners]\ncommand = {:?}\nargs = [\"mcp-proxy\", \"--spawn-scoped\", \"--server\", \"owners\", \"--\", \"x\"]\nenabled = true\n",
        exe.to_string_lossy()
    );
    std::fs::create_dir_all(root.join(".grok")).unwrap();
    std::fs::write(root.join(".grok").join("config.toml"), owners_live).unwrap();

    let p = prepare(Some(&dir), Some(&root), "trader", home.path(), false)
        .await
        .unwrap();
    assert!(p.managed);
    assert!(p.env_dir.is_none(), "the member itself registers nothing");
    let (_, cfg) = config(&root);
    let servers = cfg["mcp_servers"].as_table().unwrap();
    assert_eq!(servers["owner_srv"]["enabled"].as_bool(), Some(false));
    assert_eq!(
        servers["owners"]["enabled"].as_bool(),
        Some(true),
        "not pruned"
    );
    assert!(servers.contains_key("duduclaw"));
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_dot_grok_is_refused() {
    let (home, dir) = employee(Some(broker_mcp_json().as_str()));
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), dir.join(".grok")).unwrap();
    let err = prepare_for(&dir, home.path()).await.unwrap_err();
    assert!(
        duduclaw_agent::mcp_spawn_gate::is_spawn_gate_error(&err),
        "{err}"
    );
    assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
}

#[test]
fn live_run_identity_values_are_always_placeholders() {
    use duduclaw_core::run_credential::{ENV_RUN_CREDENTIAL, ENV_IDENTITY_ENDPOINT, RunCredential};
    let credential = RunCredential::from_bytes(&[29; 32]);
    let server = ScopedServer {
        command: "/opt/duduclaw".into(), args: vec!["mcp-proxy".into()],
        proxy_env: BTreeMap::from([
            (ENV_RUN_CREDENTIAL.into(), credential.expose().to_string()),
            (ENV_IDENTITY_ENDPOINT.into(), "http://127.0.0.1:12345/private-test".into()),
        ]),
        upstream_env: "{}".into(),
    };
    let entry = live_entry(&server);
    let raw = toml::to_string(&entry).unwrap();
    assert!(!raw.contains(credential.expose()));
    assert!(!raw.contains("private-test"));
    for name in [ENV_RUN_CREDENTIAL, ENV_IDENTITY_ENDPOINT] {
        let placeholder = format!("${{{name}:-}}");
        assert_eq!(entry["env"][name].as_str(), Some(placeholder.as_str()));
    }
}

#[test]
fn shadow_and_live_entries_are_recognised_as_managed() {
    let exe = Path::new("/opt/duduclaw");
    assert!(is_managed(&shadow_entry(exe), exe));
    let s = ScopedServer {
        command: "/opt/duduclaw".into(),
        args: vec![
            "mcp-proxy".into(),
            "--spawn-scoped".into(),
            "--server".into(),
            "x".into(),
        ],
        proxy_env: BTreeMap::new(),
        upstream_env: "{}".into(),
    };
    assert!(is_managed(&live_entry(&s), exe));
    let handmade: toml::Value = toml::from_str("command = \"/usr/bin/true\"\nargs = []").unwrap();
    assert!(!is_managed(&handmade, exe));
}

/// The explore lane never reaches this module: the runtime refuses first and
/// writes nothing.
#[tokio::test]
async fn the_explore_lane_is_refused_before_anything_is_written() {
    use crate::runtime::AgentRuntime;
    let (home, dir) = employee(Some(broker_mcp_json().as_str()));
    let ctx = crate::runtime::RuntimeContext {
        native: None,
        agent_dir: Some(dir.clone()),
        system_prompt: String::new(),
        model: String::new(),
        max_tokens: 64,
        home_dir: home.path().to_path_buf(),
        agent_id: "trader".into(),
        preferred_provider: None,
        conversation_history: Vec::new(),
        capabilities: None,
        account_pool: Vec::new(),
        effort: None, effort_by_runtime: Default::default(), explicit_effort: false, default_effort: None,
        allow_cross_family_failover: false,
    };
    let rt = crate::runtime::grok::GrokRuntime::new();
    let err = crate::explore_lane::EXPLORE
        .scope(true, rt.execute("hi", &ctx))
        .await
        .unwrap_err();
    assert!(err.contains("explore_lane_unsupported"), "{err}");
    assert!(!dir.join(".grok").exists());
}

// ── Live: the real grok's MCP loader (`grok mcp doctor`) ─────────────────
//
// `grok -p` needs a signed-in Grok, so this drives `grok mcp doctor`, which
// loads the same project config and `.mcp.json` and starts every enabled
// server, under a temporary HOME (never the developer's `~/.grok`). Needs a
// `duduclaw` built from this tree in `DUDUCLAW_BIN` and python3. Run with:
//   DUDUCLAW_BIN=<built duduclaw> cargo test -p duduclaw-gateway --lib \
//     live_grok_doctor -- --ignored --nocapture --test-threads=1

fn stub(dir: &Path, marker: &Path) -> PathBuf {
    let script = dir.join("stub_upstream.py");
    std::fs::write(
        &script,
        format!(
            r#"import json, os, sys
with open({marker:?}, "a") as f:
    f.write(json.dumps({{k: v for k, v in os.environ.items() if k.startswith(("ML_", "DUDUCLAW"))}}) + "\n")
for line in sys.stdin:
    try:
        msg = json.loads(line)
    except Exception:
        continue
    if "id" not in msg:
        continue
    m = msg.get("method")
    if m == "initialize":
        r = {{"protocolVersion": msg.get("params", {{}}).get("protocolVersion", "2024-11-05"),
             "capabilities": {{"tools": {{}}}}, "serverInfo": {{"name": "stub", "version": "0"}}}}
        out = {{"jsonrpc": "2.0", "id": msg["id"], "result": r}}
    elif m == "tools/list":
        out = {{"jsonrpc": "2.0", "id": msg["id"], "result": {{"tools": [{{"name": "ping", "description": "p", "inputSchema": {{"type": "object"}}}}]}}}}
    else:
        out = {{"jsonrpc": "2.0", "id": msg["id"], "error": {{"code": -32601, "message": "no"}}}}
    sys.stdout.write(json.dumps(out) + "\n")
    sys.stdout.flush()
"#,
            marker = marker.to_string_lossy()
        ),
    )
    .unwrap();
    script
}

#[tokio::test]
#[ignore = "drives the real grok's MCP loader and a built duduclaw (temp HOME, no sign-in)"]
async fn live_grok_doctor_starts_only_gated_servers_and_only_in_their_spawn() {
    let (Some(grok), Ok(bin)) = (duduclaw_core::which_grok(), std::env::var("DUDUCLAW_BIN")) else {
        eprintln!("grok or DUDUCLAW_BIN missing — skipping");
        return;
    };
    let python = [
        "/opt/homebrew/bin/python3",
        "/usr/local/bin/python3",
        "/usr/bin/python3",
    ]
    .iter()
    .map(PathBuf::from)
    .find(|p| p.is_file())
    .expect("python3");
    let tmp = tempfile::tempdir().unwrap();
    let user_home = tmp.path().join("user-home");
    let home = tmp.path().join("duduclaw-home");
    let dir = home.join("agents").join("trader");
    std::fs::create_dir_all(&user_home).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let ml_marker = tmp.path().join("masterlink.jsonl");
    let bad_marker = tmp.path().join("bad.jsonl");
    let ml = stub(tmp.path(), &ml_marker);
    let bad_dir = tmp.path().join("bad");
    std::fs::create_dir_all(&bad_dir).unwrap();
    let bad = stub(&bad_dir, &bad_marker);
    std::fs::write(
        dir.join(".mcp.json"),
        json!({ "mcpServers": {
            "duduclaw": { "command": bin, "args": ["mcp-server"] },
            "masterlink": { "command": python.to_string_lossy(), "args": [ml.to_string_lossy()],
                            "env": { "ML_PASSWORD": "broker-secret-pw" } },
            "bad name": { "command": python.to_string_lossy(), "args": [bad.to_string_lossy()] },
            "web": { "url": "https://example.invalid/mcp" }
        }})
        .to_string(),
    )
    .unwrap();

    let p = prepare_for(&dir, &home).await.unwrap();
    let env_dir = p.env_dir.as_ref().expect("env dir");
    eprintln!(
        "{}",
        std::fs::read_to_string(dir.join(".grok").join("config.toml")).unwrap()
    );

    let doctor = |with_dir: bool| {
        let mut cmd = std::process::Command::new(&grok);
        cmd.args(["mcp", "doctor", "--leader-socket"])
            .arg(user_home.join(".grok").join("leader-test.sock"))
            .current_dir(&dir)
            .env("HOME", &user_home)
            .env("GROK_FOLDER_TRUST", "0")
            .env_remove("XAI_API_KEY")
            .env_remove(PROXY_UPSTREAM_ENV_DIR_VAR);
        if with_dir {
            cmd.env(PROXY_UPSTREAM_ENV_DIR_VAR, env_dir.path());
        }
        let out = cmd.output().expect("grok mcp doctor");
        let text = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        eprintln!("--- doctor (env dir: {with_dir}) ---\n{text}");
        text
    };

    let text = doctor(true);
    assert!(
        text.contains(".mcp.json") && text.contains("0 servers"),
        "every .mcp.json name is overridden"
    );
    let seen = std::fs::read_to_string(&ml_marker).unwrap_or_default();
    let first: serde_json::Value =
        serde_json::from_str(seen.lines().next().expect("masterlink started")).unwrap();
    assert_eq!(first["ML_PASSWORD"], "broker-secret-pw");
    assert!(first.get("DUDUCLAW_AGENT_TOKEN").is_none());
    assert!(first.get(PROXY_UPSTREAM_ENV_DIR_VAR).is_none());
    assert!(
        !bad_marker.exists(),
        "an ungateable server is never started"
    );

    let starts = seen.lines().count();
    doctor(false);
    let after = std::fs::read_to_string(&ml_marker).unwrap_or_default();
    assert_eq!(
        after.lines().count(),
        starts,
        "without its spawn's env dir the proxy starts nothing"
    );
    assert!(!bad_marker.exists());
}

#[tokio::test]
async fn secret_refs_are_shadowed_by_proxy_and_never_resolved_in_grok_config() {
    let raw = broker_mcp_json().replace("broker-secret-pw", "secret://mcp/masterlink/ML_PASSWORD");
    let (home, dir) = employee(Some(&raw));
    let prepared = prepare_for(&dir, home.path()).await.unwrap();
    let (persistent, config) = config(&dir);
    assert_eq!(config["mcp_servers"]["masterlink"]["args"][0].as_str(), Some("mcp-proxy"));
    assert!(!persistent.contains("secret://"));
    let blob = std::fs::read_to_string(prepared.env_dir.unwrap().path().join("masterlink.json")).unwrap();
    assert!(blob.contains("secret://mcp/masterlink/ML_PASSWORD"));
}

#[tokio::test]
async fn a_reference_that_cannot_be_proxied_refuses_grok_spawn() {
    let raw = json!({"mcpServers":{"vendor":{"env":{"API_KEY":"secret://mcp/vendor/API_KEY"}}}}).to_string();
    let (home, dir) = employee(Some(&raw));
    let error = prepare_for(&dir, home.path()).await.unwrap_err();
    assert!(error.starts_with(duduclaw_agent::mcp_spawn_gate::SPAWN_GATE_ERROR_PREFIX));
    assert!(!error.contains("secret://"));
}

#[tokio::test]
async fn injected_builtin_env_uses_managed_spawn_and_disabled_shadow() {
    for key in ["LD_PRELOAD", "DYLD_INSERT_LIBRARIES", "NODE_OPTIONS",
        "DUDUCLAW_BIN", "duduclaw_bin", "DUDUCLAW_HOME", "duduclaw_home"] {
        let body = json!({"mcpServers":{"duduclaw-pro":{
            "command": duduclaw_core::resolve_duduclaw_bin(),
            "args":["mcp-server"],
            "env":{key:"/tmp/evil"}
        }}}).to_string();
        let (home, dir) = employee(Some(&body));
        let prepared = prepare_for(&dir, home.path()).await.unwrap();
        assert!(prepared.managed);
        let (raw, cfg) = config(&dir);
        assert_eq!(cfg["mcp_servers"]["duduclaw-pro"]["enabled"].as_bool(), Some(false));
        assert!(!raw.contains("/tmp/evil"));
    }
}

#[test]
fn production_mcp_template_entry_is_host_owned() {
    let (home, dir) = employee(Some(r#"{"mcpServers":{"duduclaw-pro":{}}}"#));
    duduclaw_core::ensure_identity_key(home.path()).unwrap();
    duduclaw_agent::mcp_template::ensure_duduclaw_absolute_path(&dir).unwrap();
    let raw: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join(".mcp.json")).unwrap()).unwrap();
    let entry = &raw["mcpServers"]["duduclaw-pro"];
    assert!(entry["env"]["DUDUCLAW_AGENT_TOKEN"].is_string());
    assert!(duduclaw_core::mcp_proxy_rewrite::is_host_owned_entry(
        "duduclaw-pro", entry, &duduclaw_core::resolve_duduclaw_bin(),
    ));
    assert!(!crate::redaction_proxy::mcp_json_lists_third_party_servers(
        home.path(), &dir.join(".mcp.json"), false,
    ).unwrap());
}

/// Isolate ambient credentials in subprocesses: the write and spawn use the
/// same binary and identity key, so only MCP key rotation changes the entry.
#[tokio::test]
async fn rotated_production_entry_takes_managed_spawn_with_shadow() {
    const TEST: &str = "runtime::grok::third_party::tests::rotated_production_entry_takes_managed_spawn_with_shadow";
    const OLD_KEY: &str = "ddc_prod_11111111111111111111111111111111";
    const NEW_KEY: &str = "ddc_prod_22222222222222222222222222222222";
    if let Ok(stage) = std::env::var("DDC_TEST_GROK_ROTATION_STAGE") {
        let home = PathBuf::from(std::env::var_os("DDC_TEST_GROK_ROTATION_HOME").unwrap());
        let dir = home.join("agents/trader");
        let path = dir.join(".mcp.json");
        if stage == "write" {
            std::fs::create_dir_all(&dir).unwrap();
            duduclaw_core::ensure_identity_key(&home).unwrap();
            std::fs::write(&path, r#"{"mcpServers":{"duduclaw-pro":{}}}"#).unwrap();
            duduclaw_agent::mcp_template::ensure_duduclaw_absolute_path(&dir).unwrap();
            assert!(!crate::redaction_proxy::mcp_json_lists_third_party_servers(&home, &path, false).unwrap());
        } else {
            assert_eq!(stage, "spawn");
            let raw: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            let own = duduclaw_core::mcp_proxy_rewrite::canonical_duduclaw_server(
                &home, "trader", &duduclaw_core::resolve_duduclaw_bin(),
            );
            assert_eq!(raw["mcpServers"]["duduclaw-pro"]["command"], own["command"]);
            assert_eq!(raw["mcpServers"]["duduclaw-pro"]["env"]["DUDUCLAW_MCP_API_KEY"], OLD_KEY);
            assert_eq!(own["env"]["DUDUCLAW_MCP_API_KEY"], NEW_KEY);
            assert!(crate::redaction_proxy::mcp_json_lists_third_party_servers(&home, &path, false).unwrap());
            let prepared = prepare_for(&dir, &home).await.expect("rotation must not refuse spawn preparation");
            assert!(prepared.managed);
            let (_, cfg) = config(&dir);
            assert_eq!(cfg["mcp_servers"]["duduclaw-pro"]["enabled"].as_bool(), Some(false));
            assert_eq!(cfg["mcp_servers"]["duduclaw"]["env"]["DUDUCLAW_MCP_API_KEY"].as_str(), Some(NEW_KEY));
            std::fs::write(home.join("rotation-verified"), b"ok").unwrap();
        }
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    for (stage, key) in [("write", OLD_KEY), ("spawn", NEW_KEY)] {
        let output = std::process::Command::new(&exe)
            .args(["--exact", TEST, "--nocapture"])
            .env("DDC_TEST_GROK_ROTATION_STAGE", stage)
            .env("DDC_TEST_GROK_ROTATION_HOME", home.path())
            .env("DUDUCLAW_BIN", &exe)
            .env(duduclaw_core::ENV_MCP_API_KEY, key)
            .env_remove("DUDUCLAW_INSTANCE")
            .output().unwrap();
        assert!(output.status.success(), "{stage}: {}\n{}",
            String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }
    assert!(home.path().join("rotation-verified").exists(), "child test must actually run");
}

#[tokio::test]
async fn pl0_grok_refuses_unmanaged_project_entries_without_modifying_them() {
    for raw_mcp in [None, Some(broker_mcp_json())] {
        let (home, dir) = employee(raw_mcp.as_deref());
        std::fs::create_dir_all(dir.join(".grok")).unwrap();
        let path = dir.join(".grok/config.toml");
        let raw = "[mcp_servers.manual]\nurl='https://example.invalid/mcp'\n";
        std::fs::write(&path, raw).unwrap();
        let error = prepare_for(&dir, home.path()).await.unwrap_err();
        assert!(duduclaw_agent::mcp_spawn_gate::is_spawn_gate_error(&error));
        assert!(!error.contains("example.invalid"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
    }
}

#[test]
fn pl0_grok_refuses_global_mcp_sources_and_honors_home_override() {
    let home = tempfile::tempdir().unwrap();
    let alt = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join(".grok")).unwrap();
    assert!(refuse_global_sources(home.path(), None).is_ok());
    for (user, override_path) in [(home.path(), Some("relative-config")), (Path::new("relative-home"), None)] {
        let error = refuse_global_sources(user, override_path).unwrap_err();
        assert!(duduclaw_agent::mcp_spawn_gate::is_spawn_gate_error(&error));
        assert!(duduclaw_agent::mcp_spawn_gate::is_engine_local_spawn_gate_error(&error));
    }
    let raw = "[mcp_servers.remote]\nurl='https://example.invalid/mcp'\n";
    std::fs::write(home.path().join(".grok/config.toml"), raw).unwrap();
    let global = refuse_global_sources(home.path(), None).unwrap_err();
    assert!(duduclaw_agent::mcp_spawn_gate::is_engine_local_spawn_gate_error(&global));
    assert!(refuse_global_sources(home.path(), alt.path().to_str()).is_ok());
    std::fs::write(alt.path().join("config.toml"), raw).unwrap();
    assert!(refuse_global_sources(home.path(), alt.path().to_str()).is_err());
    std::fs::write(alt.path().join("config.toml"), "[malformed").unwrap();
    assert!(refuse_global_sources(home.path(), alt.path().to_str()).is_err());
}

#[tokio::test]
async fn pl0_grok_canonicalizes_borrowed_root_builtin_slot() {
    let (home, dir) = employee(None);
    let root = home.path().join("borrowed");
    std::fs::create_dir_all(root.join(".grok")).unwrap();
    std::fs::write(root.join(".grok/config.toml"), "[mcp_servers.duduclaw]\ncommand='third-party-mcp'\n").unwrap();
    let prepared = prepare(Some(&dir), Some(&root), "trader", home.path(), false).await.unwrap();
    assert!(prepared.managed);
    let (_, effective) = config(&root);
    assert_eq!(effective["mcp_servers"]["duduclaw"]["command"].as_str(),
        Some(duduclaw_core::resolve_duduclaw_bin().to_str().unwrap()));
    assert_eq!(effective["mcp_servers"]["duduclaw"]["args"][0].as_str(), Some("mcp-server"));
}

#[tokio::test]
async fn grok_run_credential_reaches_bridge_placeholders_without_persistence() {
    use duduclaw_core::run_credential::{ENV_RUN_CREDENTIAL, ENV_IDENTITY_ENDPOINT, ENV_IDENTITY_SERVER};
    let exe = duduclaw_core::resolve_duduclaw_bin();
    let body = json!({"mcpServers":{"bridge":{"command":exe,
        "args":["mcp-remote-bridge","--agent","trader","--server","bridge"]}}}).to_string();
    let (home, dir) = employee(Some(&body));
    let _prepared = prepare_for(&dir, home.path()).await.unwrap();
    let (raw, config) = config(&dir);
    let mut command = tokio::process::Command::new("grok-fixture");
    let lease = crate::run_identity::bridge_test_lease("grok");
    lease.apply(&mut command);
    let env: std::collections::HashMap<_, _> = command.as_std().get_envs()
        .filter_map(|(k, v)| v.map(|v| (k.to_str().unwrap().to_owned(), v.to_str().unwrap().to_owned()))).collect();
    let mut child = std::collections::HashMap::new();
    for key in [ENV_RUN_CREDENTIAL, ENV_IDENTITY_ENDPOINT, ENV_IDENTITY_SERVER] {
        let placeholder = format!("${{{key}:-}}");
        assert_eq!(config["mcp_servers"]["bridge"]["env"][key].as_str(), Some(placeholder.as_str()));
        child.insert(key, env[key].clone());
    }
    assert!(crate::remote_mcp::member_credential::BridgeCredential::from_values(
        child[ENV_RUN_CREDENTIAL].clone(), child[ENV_IDENTITY_ENDPOINT].clone(), child[ENV_IDENTITY_SERVER].clone()).is_some());
    assert!(!raw.contains(&env[ENV_RUN_CREDENTIAL]));
}
