//! Isolated, operator-only evidence from actual model-bound WebChat requests.

pub(crate) mod fake_model;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use duduclaw_core::error::{DuDuClawError, Result};
use duduclaw_redaction::{ManagerPaths, RedactionConfig, RedactionManager, Source, ToolContext};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

const PLANTED_VALUES: &[&str] = &["0912345678", "leak-test@example.invalid"];
const LIMIT: u64 = 16 * 1024 * 1024;

// Never surface parser, runtime or I/O diagnostics: they can quote originals,
// user arguments, connection strings or credentials.
#[track_caller]
fn failure() -> DuDuClawError {
    failure_reason("operation rejected or failed")
}

// Only code-owned descriptions and source locations may enter errors. Never
// attach an external error's Display/Debug output, even in test builds.
#[track_caller]
fn failure_reason(reason: &'static str) -> DuDuClawError {
    let location = std::panic::Location::caller();
    DuDuClawError::Config(format!(
        "redaction leak-test failed at {}:{}: {}; inspect the assertion report if available",
        location.file(), location.line(), reason,
    ))
}

pub(crate) fn parse_arg(raw: &str) -> std::result::Result<String, String> {
    match raw.split_once('=') {
        Some((key, _)) if !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') => Ok(raw.into()),
        _ => Err("expected KEY=VALUE".into()),
    }
}

fn arguments(raw: &[String]) -> Result<Value> {
    let mut result = serde_json::Map::new();
    for item in raw {
        parse_arg(item).map_err(|_| failure())?;
        let (key, value) = item.split_once('=').ok_or_else(|| failure())?;
        if result.contains_key(key) { return Err(failure()); }
        result.insert(key.into(), serde_json::from_str(value).unwrap_or_else(|_| json!(value)));
    }
    Ok(Value::Object(result))
}

fn read_private_source(path: &Path) -> Result<String> {
    let meta = std::fs::symlink_metadata(path).map_err(|_| failure())?;
    if !meta.is_file() || meta.len() > LIMIT { return Err(failure()); }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path).map_err(|_| failure())?;
    if !file.metadata().map_err(|_| failure())?.is_file() { return Err(failure()); }
    let mut text = String::new();
    file.take(LIMIT + 1).read_to_string(&mut text).map_err(|_| failure())?;
    if text.len() as u64 > LIMIT { return Err(failure()); }
    Ok(text)
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|_| failure())?;
    file.write_all(bytes).map_err(|_| failure())
}

fn temporary_home() -> Result<tempfile::TempDir> {
    // Resolve only the system temporary root (e.g. macOS /var -> /private/var),
    // never a caller-supplied source or output that must still reject symlinks.
    let root = std::env::temp_dir().canonicalize()
        .map_err(|_| failure_reason("cannot resolve temporary root"))?;
    let mut builder = tempfile::Builder::new();
    builder.prefix("duduclaw-redaction-leak-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // tempfile defaults to 0777 & !umask for directories. Request 0700
        // atomically, before any deployment secrets can be copied.
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let home = builder.tempdir_in(root)
        .map_err(|_| failure_reason("cannot create private temporary home"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::symlink_metadata(home.path())
            .map_err(|_| failure_reason("cannot inspect private temporary home"))?
            .permissions().mode() & 0o777 != 0o700 {
            return Err(failure_reason("temporary home permissions must be 0700"));
        }
    }
    Ok(home)
}

// Secret references can escape HOME (OS keychain or an absolute file URI).
// Encrypted DSNs need the deployment key, which must never be copied. Refuse
// both rather than asking the spawned gateway to resolve real credentials.
fn requires_deployment_secret(value: &toml::Value) -> bool {
    match value {
        toml::Value::String(s) => s.trim().starts_with("secret://"),
        toml::Value::Array(a) => a.iter().any(requires_deployment_secret),
        toml::Value::Table(t) => t.iter().any(|(k, v)|
            (k == "url_enc" && v.as_str().is_some_and(|s| !s.is_empty())) || requires_deployment_secret(v)),
        _ => false,
    }
}

fn prepare_home(source: &Path, home: &Path, agent: &str, base_url: &str, port: u16) -> Result<RedactionConfig> {
    if !duduclaw_core::is_valid_agent_id(agent) { return Err(failure()); }
    let original: toml::Table = toml::from_str(&read_private_source(&source.join("config.toml"))?)
        .map_err(|_| failure())?;
    let mut config: toml::Table = toml::from_str(&format!(r#"
[gateway]
bind = "127.0.0.1"
port = {port}
[runtime]
utility_provider = "openai_compat"
utility_model = "leak-test-fixture"
[dashboard]
local_auto_login = true
[dispatch]
enabled = false
[tick]
enabled = false
[proactive]
enabled = false
[responsibilities]
enabled = false
[[accounts]]
provider = "openai"
api_key = "local-leak-test-fixture"
base_url = "{base_url}"
"#)).map_err(|_| failure())?;
    for name in ["redaction", "db_sources", "files"] {
        if let Some(value) = original.get(name) { config.insert(name.into(), value.clone()); }
    }
    if requires_deployment_secret(&toml::Value::Table(config.clone())) { return Err(failure()); }
    let redaction: RedactionConfig = config.get("redaction").cloned().ok_or_else(|| failure())?
        .try_into().map_err(|_| failure())?;
    // Missing rule resources fail closed; no downloads, real identity records,
    // vaults or keys are copied as a fallback.
    let profiles = home.join("redaction/profiles");
    std::fs::create_dir_all(&profiles).map_err(|_| failure())?;
    for profile in &redaction.profiles {
        if !duduclaw_gateway::redaction_custom_rules::is_valid_profile_slug(profile) { return Err(failure()); }
        if duduclaw_redaction::profiles::load_builtin(profile).map_err(|_| failure())?.is_none() {
            let file = format!("{profile}.toml");
            write_private(&profiles.join(&file), read_private_source(&source.join("redaction/profiles").join(file))?.as_bytes())?;
        }
    }
    let canary = source.join("redaction/canaries.toml");
    match std::fs::symlink_metadata(&canary) {
        Ok(_) => write_private(&home.join("redaction/canaries.toml"), read_private_source(&canary)?.as_bytes())?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
        Err(_) => return Err(failure()),
    }
    let original_agent: toml::Table = toml::from_str(&read_private_source(&source.join("agents").join(agent).join("agent.toml"))?)
        .map_err(|_| failure())?;
    // Preserve data grants and tool gates. Do not inherit channels, account
    // pools, mounts, fallback runtimes, hooks or other credential-bearing data.
    let mut copied: toml::Table = toml::from_str(r#"
[model]
preferred = "leak-test-fixture"
fallback = "leak-test-fixture"
account_pool = []
utility = "leak-test-fixture"
[runtime]
provider = "openai_compat"
utility_provider = "openai_compat"
timeout_secs = 90
[container]
timeout_ms = 90000
max_concurrent = 1
readonly_project = true
additional_mounts = []
[heartbeat]
enabled = false
interval_seconds = 3600
max_concurrent_runs = 1
cron = ""
[evolution]
enabled = false
gvu_enabled = false
strategy = "balanced"
max_silence_hours = 12.0
"#).map_err(|_| failure())?;
    for name in ["agent", "permissions", "capabilities", "budget", "guardrails", "redaction"] {
        if let Some(value) = original_agent.get(name) { copied.insert(name.into(), value.clone()); }
    }
    if requires_deployment_secret(&toml::Value::Table(copied.clone())) { return Err(failure()); }
    let agent_text = toml::to_string(&copied).map_err(|_| failure())?;
    // The registry requires these typed sections. Reject here rather than
    // booting a gateway that silently omits an invalid employee.
    toml::from_str::<duduclaw_core::types::AgentConfig>(&agent_text).map_err(|_| failure())?;
    let dir = home.join("agents").join(agent);
    std::fs::create_dir_all(&dir).map_err(|_| failure())?;
    write_private(&dir.join("agent.toml"), agent_text.as_bytes())?;
    write_private(&dir.join("SOUL.md"), b"Run only the scripted read-only data tool, then echo its tokens.")?;
    write_private(&home.join("config.toml"), toml::to_string(&config).map_err(|_| failure())?.as_bytes())?;
    Ok(redaction)
}

struct Gateway(Child);
impl Drop for Gateway {
    fn drop(&mut self) {
        // Stop the whole temporary process group, including stdio MCP children,
        // before removing their home. Windows falls back to the direct child.
        #[cfg(unix)]
        {
            unsafe { libc::kill(-(self.0.id() as i32), libc::SIGKILL); }
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn gateway_command(home: &Path, port: u16) -> Result<Command> {
    let mut command = Command::new(std::env::current_exe().map_err(|_| failure())?);
    command.arg("run").arg("--yes").env_clear()
        .env("HOME", home).env("DUDUCLAW_HOME", home)
        .env("USERPROFILE", home).env("APPDATA", home.join(".config")).env("LOCALAPPDATA", home.join(".local"))
        .env("DUDUCLAW_BIND", "127.0.0.1").env("DUDUCLAW_PORT", port.to_string())
        .env("NO_PROXY", "127.0.0.1,localhost,::1").env("no_proxy", "127.0.0.1,localhost,::1")
        .env("PATH", "/usr/bin:/bin").env("LANG", "C").env("LC_ALL", "C")
        .current_dir(home).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", &root).env("PATH", Path::new(&root).join("System32"));
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    Ok(command)
}

async fn webchat(home: &Path, gateway: &mut Gateway, port: u16, agent: &str, text: &str) -> Result<String> {
    let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(2)).build().map_err(|_| failure())?;
    let url = format!("http://127.0.0.1:{port}/api/session/local");
    let token = loop {
        if gateway.0.try_wait().map_err(|_| failure())?.is_some() { return Err(failure()); }
        if let Ok(response) = client.post(&url).header("x-duduclaw-local", "1").json(&json!({})).send().await {
            if response.status().is_success() {
                let body: Value = response.json().await.map_err(|_| failure())?;
                if let Some(token) = body["access_token"].as_str() { break token.to_owned(); }
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    // A port chosen before exec can race another local listener. Authenticate
    // the returned token against THIS temporary gateway's freshly generated
    // secret before sending any user data, even if that listener answered first.
    let secret = std::fs::read(home.join("jwt_secret")).map_err(|_| failure())?;
    duduclaw_auth::JwtConfig::new(&secret).verify_access_token(&token).map_err(|_| failure())?;
    if gateway.0.try_wait().map_err(|_| failure())?.is_some() { return Err(failure()); }
    let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}/ws/chat"))
        .await.map_err(|_| failure())?;
    socket.send(Message::Text(json!({"type":"auth", "token":token}).to_string().into()))
        .await.map_err(|_| failure())?;
    let mut sent = false;
    while let Some(frame) = socket.next().await {
        let frame = frame.map_err(|_| failure())?;
        let Message::Text(frame) = frame else { continue; };
        let frame: Value = serde_json::from_str(&frame).map_err(|_| failure())?;
        match frame["type"].as_str() {
            Some("session_info") if !sent => {
                socket.send(Message::Text(json!({"type":"user_message", "agent":agent,
                    "content":text, "conv":"redaction-leak-test",
                    "msg_id":"redaction-leak-test"}).to_string().into())).await.map_err(|_| failure())?;
                sent = true;
            }
            Some("assistant_done") if sent => {
                return frame["content"].as_str().map(str::to_owned).ok_or_else(|| failure());
            }
            Some("error" | "cancelled" | "no_reply" | "turn_consumed") => return Err(failure()),
            _ => {},
        }
    }
    Err(failure())
}

#[derive(Default)]
struct Assertions {
    requests: usize,
    mappings: usize,
    canaries_absent: bool,
    originals_absent: bool,
    residuals_absent: bool,
    reply_restored: bool,
}
impl Assertions {
    fn passed(&self) -> bool {
        self.requests >= 2 && self.mappings > 0 && self.canaries_absent && self.originals_absent
            && self.residuals_absent && self.reply_restored
    }
    fn report(&self) -> String {
        let status = |ok| if ok { "PASS" } else { "FAIL" };
        // No untrusted strings, identifiers, paths, originals, tokens or error
        // messages enter this report. Counts give stronger privacy than masking.
        format!("# Redaction leak-test\n\nResult: {}\n\nValidated requests: {}\nChecked vault mappings: {}\n\n\
| Assertion | Result |\n| --- | --- |\n\
| Canaries absent from every request | {} |\n\
| Temporary vault originals and planted values absent | {} |\n\
| No enabled-rule residual outside tokens | {} |\n\
| User reply restored from tool tokens | {} |\n\n\
Scope: one WebChat turn, openai-compat with a local fake model and copied deployed rules/data grants. \
Does not verify Claude CLI built-in tools or external channels. No original values are included.\n",
            status(self.passed()), self.requests, self.mappings, status(self.canaries_absent),
            status(self.originals_absent), status(self.residuals_absent), status(self.reply_restored))
    }
}

fn contains_original(value: &Value, original: &str) -> bool {
    if original.is_empty() { return false; }
    match value {
        Value::String(s) => s.contains(original) || serde_json::from_str::<Value>(s).ok()
            .filter(|v| v.is_array() || v.is_object()).is_some_and(|v| contains_original(&v, original)),
        Value::Array(a) => a.iter().any(|v| contains_original(v, original)),
        Value::Object(o) => o.iter().any(|(k, v)| k.contains(original) || contains_original(v, original)),
        Value::Number(n) => n.to_string().contains(original),
        _ => false,
    }
}

// Match the fake model's wire-text order. Parsing embedded JSON first can
// reorder object keys and make a correctly restored reply appear to fail.
fn echoed_tokens(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.extend(duduclaw_redaction::scan_tokens(text)),
        Value::Array(values) => values.iter().for_each(|v| echoed_tokens(v, out)),
        Value::Object(values) => values.values().for_each(|v| echoed_tokens(v, out)),
        _ => {},
    }
}

fn evaluate(home: &Path, config: RedactionConfig, capture: &str, reply: &str, tool: &str, args: &Value) -> Result<Assertions> {
    let requests: Vec<Value> = capture.lines().map(|s| serde_json::from_str::<Value>(s)
        .map_err(|_| failure()).and_then(|v| v.get("body").filter(|b| b.is_object()).cloned().ok_or_else(|| failure())))
        .collect::<Result<_>>()?;
    if requests.is_empty() { return Err(failure()); }
    let manager = RedactionManager::open(config, ManagerPaths::under_home(home)).map_err(|_| failure())?;
    let db = rusqlite::Connection::open_with_flags(home.join("redaction/vault.db"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| failure())?;
    let mut query = db.prepare("SELECT token, agent_id, session_id FROM redaction_mappings").map_err(|_| failure())?;
    let rows = query.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
        .map_err(|_| failure())?;
    let mut originals = BTreeMap::new();
    for row in rows {
        let (token, agent, session) = row.map_err(|_| failure())?;
        let entry = manager.vault().lookup_mapping(&token, &agent, Some(&session)).map_err(|_| failure())?
            .and_then(|v| v.original).ok_or_else(|| failure())?;
        originals.insert(token, entry);
    }
    let canaries = duduclaw_redaction::model_bound::Canaries::load(&home.join("redaction/canaries.toml"))
        .map_err(|_| failure())?;
    let mut result = Assertions { requests: requests.len(), mappings: originals.len(),
        canaries_absent: true, originals_absent: true, residuals_absent: true, reply_restored: false };
    let ctx = ToolContext { tool_name: tool, args: Some(args) };
    let mut echoed = Vec::new();
    for request in &requests {
        // Full request scan catches payload metadata, tool schemas, argument
        // strings and embedded JSON, not just message content.
        let check = duduclaw_redaction::model_bound::check(request,
            &Source::ToolResult { tool_name: tool.into() }, Some(&ctx), manager.engine(), &canaries)
            .map_err(|_| failure())?;
        result.canaries_absent &= check.canary.is_empty();
        result.residuals_absent &= check.residual.is_empty();
        result.originals_absent &= originals.values().map(String::as_str).chain(PLANTED_VALUES.iter().copied())
            .all(|v| !contains_original(request, v));
        for message in request["messages"].as_array().ok_or_else(|| failure())? {
            let source = match message["role"].as_str() {
                Some("system") => Source::SystemPrompt { component: "leak-test".into() },
                Some("user") => Source::UserChannelInput { channel_id: "webchat".into(), authority: None },
                _ => Source::ToolResult { tool_name: tool.into() },
            };
            let check = duduclaw_redaction::model_bound::check(&message["content"], &source,
                Some(&ctx), manager.engine(), &canaries).map_err(|_| failure())?;
            result.residuals_absent &= check.residual.is_empty();
            if message["role"] == "tool" {
                echoed_tokens(&message["content"], &mut echoed);
            }
        }
    }
    // The fake model echoes only current-turn tool tokens. Check the exact
    // owner-visible restoration, and fail a vacuous/tool-error/withheld run.
    if !echoed.is_empty() {
        let expected = echoed.iter().map(|t| originals.get(t).cloned().ok_or_else(|| failure()))
            .collect::<Result<Vec<_>>>()?;
        result.reply_restored = reply == format!("ECHO:{}", expected.join(" "));
    }
    Ok(result)
}

pub(crate) async fn run(agent: String, tool: String, raw_args: Vec<String>, user_text: Option<String>, out: Option<PathBuf>, keep: bool) -> Result<()> {
    crate::ai_session_guard::refuse_redaction_leak_test()?;
    run_in_home(&duduclaw_core::duduclaw_home(), agent, tool, raw_args, user_text, out, keep).await
}

async fn run_in_home(source_home: &Path, agent: String, tool: String, raw_args: Vec<String>, user_text: Option<String>, out: Option<PathBuf>, keep: bool) -> Result<()> {
    crate::ai_session_guard::refuse_redaction_leak_test()?;
    // Only the explicitly read-only built-ins; never accept an arbitrary MCP
    // function, Bash, mutation tool or a prefix/suffix lookalike.
    if !matches!(tool.as_str(), "db_select" | "db_query" | "csv_read" | "xlsx_read") || (keep && out.is_none()) {
        return Err(failure());
    }
    let args = arguments(&raw_args)?;
    let source_home = source_home.canonicalize().map_err(|_| failure())?;
    let cwd = std::env::current_dir().map_err(|_| failure())?;
    let request = approval_request(&source_home, &cwd, &agent, &tool, &raw_args, &user_text, &out, keep)?;
    // Before deployment reads, temporary homes, model listeners or reports.
    // Only fixed gate messages are printed; remote diagnostics never escape.
    if let Err(message) = duduclaw_gateway::redaction_leak_approval::require_approval(&source_home, &request).await {
        eprintln!("{message}");
        eprintln!("redaction leak-test 參數摘要：{}", request.arguments_digest);
        return Err(failure_reason("dashboard approval required"));
    }
    let out = out.map(|path| cwd.join(path));
    // Keep the report boundary outside the trial: setup, capture and cleanup
    // failures must also produce a fixed, value-free FAIL report.
    let outcome = trial(&source_home, &agent, &tool, &args, user_text).await;
    write_reports(&outcome, out.as_deref(), keep)?;
    let assertions = outcome?;
    if assertions.passed() { Ok(()) } else { Err(failure()) }
}

// Bind raw arguments (including order and spelling), optional values, the
// deployment home and working directory. Paths must be lossless UTF-8; never
// let lossy conversion make distinct paths share an approval.
fn approval_request(home: &Path, cwd: &Path, agent: &str, tool: &str, raw_args: &[String], user_text: &Option<String>, out: &Option<PathBuf>, keep: bool) -> Result<duduclaw_gateway::redaction_leak_approval::Request> {
    let exact = serde_json::to_string(&(home, cwd, agent, tool, raw_args, user_text, out, keep)).map_err(|_| failure())?;
    Ok(duduclaw_gateway::redaction_leak_approval::Request {
        agent: agent.into(), tool: tool.into(), keep,
        arguments_digest: duduclaw_gateway::approval::operator_cli_gate::digest(&["redaction-leak-test-v1", &exact]),
    })
}

// Persist only typed counts and booleans, including setup/evaluation failures.
// This boundary deliberately cannot receive a request, argument or user text.
fn write_reports(outcome: &Result<Assertions>, out: Option<&Path>, keep: bool) -> Result<()> {
    let fallback = Assertions::default();
    let checks = outcome.as_ref().unwrap_or(&fallback);
    let report = checks.report();
    if keep {
        let mut destination = out.ok_or_else(|| failure())?.as_os_str().to_owned();
        destination.push(".summary.json");
        let summary = json!({"schema_version": 1, "passed": checks.passed(),
            "requests": checks.requests, "mappings": checks.mappings,
            "checks": {"canaries_absent": checks.canaries_absent,
                "originals_absent": checks.originals_absent, "residuals_absent": checks.residuals_absent,
                "reply_restored": checks.reply_restored}});
        write_private(Path::new(&destination), &serde_json::to_vec(&summary).map_err(|_| failure())?)?;
    }
    if let Some(path) = out { write_private(path, report.as_bytes())?; } else { print!("{report}"); }
    Ok(())
}

async fn trial(source_home: &Path, agent: &str, tool: &str, args: &Value, user_text: Option<String>) -> Result<Assertions> {
    // Install signal handlers before a directory containing deployment secrets
    // exists. Signals received during synchronous setup stay pending until the
    // cancellable turn, where RAII tears down children and the home.
    #[cfg(unix)]
    let mut signals = (
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).map_err(|_| failure())?,
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).map_err(|_| failure())?,
    );
    #[cfg(not(unix))]
    let mut signals = ();
    let home = temporary_home()?;
    let capture_path = home.path().join("requests.jsonl");
    let model = fake_model::FakeModel::start(vec![
        fake_model::Step::ToolCall { tool_suffix: tool.into(), arguments: args.clone() },
        fake_model::Step::EchoTokens,
    ], &capture_path).await.map_err(|_| failure())?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|_| failure())?;
    let port = listener.local_addr().map_err(|_| failure())?.port();
    let config = prepare_home(source_home, home.path(), agent, &model.base_url(), port)?;
    let text = format!("{}\n{}", user_text.unwrap_or_else(|| "Run the selected read-only data tool once.".into()), PLANTED_VALUES.join(" "));
    drop(listener);
    let mut gateway = Gateway(gateway_command(home.path(), port)?.spawn().map_err(|_| failure())?);
    let turn = tokio::select! {
        turn = tokio::time::timeout(Duration::from_secs(120), webchat(home.path(), &mut gateway, port, agent, &text)) => turn.map_err(|_| failure()).and_then(|v| v),
        _ = wait_for_shutdown(&mut signals) => Err(failure()),
    };
    drop(gateway);
    model.shutdown().await.map_err(|_| failure())?;
    let capture = read_private_source(&capture_path)?;
    let evaluation = turn.and_then(|reply| evaluate(home.path(), config, &capture, &reply, tool, args));
    home.close().map_err(|_| failure())?;
    evaluation
}

#[cfg(unix)]
async fn wait_for_shutdown(
    signals: &mut (
        tokio::signal::unix::Signal,
        tokio::signal::unix::Signal,
    ),
) {
    tokio::select! {
        _ = signals.0.recv() => {},
        _ = signals.1.recv() => {},
    }
}

#[cfg(not(unix))]
async fn wait_for_shutdown(_: &mut ()) {
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn redaction_leak_argument_parsing() {
        crate::test_support::run_on_big_stack(redaction_leak_argument_parsing_body);
    }

    fn redaction_leak_argument_parsing_body() {
        let cli = crate::Cli::try_parse_from(["duduclaw", "redaction", "leak-test",
            "--agent", "hr-a", "--tool", "db_select", "--arg", "table=candidates",
            "--arg", "limit=2", "--user-text", "test", "--out", "report.md", "--keep"]).unwrap();
        let crate::Commands::Ops(crate::OpsCommands::Redaction {
            command: crate::RedactionCommands::LeakTest { agent, tool, args, user_text, out, keep },
        }) = cli.command else { panic!("wrong command"); };
        assert_eq!(agent, "hr-a");
        assert_eq!(tool, "db_select");
        assert_eq!(arguments(&args).unwrap(), json!({"table":"candidates", "limit":2}));
        assert_eq!(user_text.as_deref(), Some("test"));
        assert_eq!(out, Some(PathBuf::from("report.md")));
        assert!(keep);
        for tail in [vec!["--keep"], vec!["--arg", "broken"], vec!["--arg", "=value"]] {
            let mut argv = vec!["duduclaw", "redaction", "leak-test", "--agent", "hr-a", "--tool", "db_select"];
            argv.extend(tail);
            assert!(crate::Cli::try_parse_from(argv).is_err());
        }
        assert!(arguments(&["table=a".into(), "table=b".into()]).is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn redaction_leak_refuses_every_ai_session_marker_before_io() {
        for marker in crate::ai_session_guard::AI_SESSION_ENV_VARS {
            let _session = crate::ai_session_guard::test_session(&[(*marker, "")]);
            let error = run("../invalid".into(), "mutation".into(), vec![], None, None, false)
                .await.unwrap_err().to_string();
            assert!(error.contains("AI session"));
        }
    }

    #[test]
    fn redaction_leak_approval_binds_every_effective_argument() {
        let home = Path::new("/deployment");
        let cwd = Path::new("/reports");
        let raw = vec!["table=candidates".into(), "limit=2".into()];
        let text = Some("test".into());
        let out = Some(PathBuf::from("report.md"));
        let baseline = approval_request(home, cwd, "hr-a", "db_select", &raw, &text, &out, true).unwrap();
        let changed = [
            approval_request(Path::new("/other"), cwd, "hr-a", "db_select", &raw, &text, &out, true),
            approval_request(home, Path::new("/other"), "hr-a", "db_select", &raw, &text, &out, true),
            approval_request(home, cwd, "hr-b", "db_select", &raw, &text, &out, true),
            approval_request(home, cwd, "hr-a", "db_query", &raw, &text, &out, true),
            approval_request(home, cwd, "hr-a", "db_select", &["table=other".into()], &text, &out, true),
            approval_request(home, cwd, "hr-a", "db_select", &[raw[1].clone(), raw[0].clone()], &text, &out, true),
            approval_request(home, cwd, "hr-a", "db_select", &raw, &None, &out, true),
            approval_request(home, cwd, "hr-a", "db_select", &raw, &Some("changed".into()), &out, true),
            approval_request(home, cwd, "hr-a", "db_select", &raw, &text, &Some(PathBuf::from("other.md")), true),
            approval_request(home, cwd, "hr-a", "db_select", &raw, &text, &None, false),
            approval_request(home, cwd, "hr-a", "db_select", &raw, &text, &out, false),
        ];
        for request in changed {
            assert_ne!(baseline.arguments_digest, request.unwrap().arguments_digest);
        }
        let card = serde_json::to_string(&baseline).unwrap();
        for private in ["candidates", "report.md", "/deployment", "/reports"] {
            assert!(!card.contains(private));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn redaction_leak_unreachable_gateway_refuses_before_trial_or_report() {
        let home = temporary_home().unwrap();
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
        duduclaw_core::ensure_identity_key(home.path()).unwrap();
        std::fs::write(home.path().join("config.toml"), format!("[gateway]\nport = {port}\n")).unwrap();
        let out = home.path().join("must-not-exist.md");
        let result = run_in_home(home.path(), "hr-a".into(), "db_select".into(),
            vec!["table=candidates".into()], None, Some(out.clone()), true).await;
        assert!(result.unwrap_err().to_string().contains("dashboard approval required"));
        assert!(!out.exists());
        assert!(!home.path().join("must-not-exist.md.summary.json").exists());
        assert!(!home.path().join("approvals.db").exists(), "CLI must not file or consume approvals locally");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn redaction_leak_missing_approval_files_request_without_running_trial() {
        let home = temporary_home().unwrap();
        duduclaw_core::ensure_identity_key(home.path()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        std::fs::write(home.path().join("config.toml"), format!("[gateway]\nport = {port}\n")).unwrap();
        let app = duduclaw_gateway::redaction_leak_approval::router(home.path().to_owned());
        let server = tokio::spawn(async move {
            axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
        });
        let out = home.path().join("must-not-exist.md");
        assert!(run_in_home(home.path(), "hr-a".into(), "db_select".into(),
            vec!["table=candidates".into()], None, Some(out.clone()), true).await.is_err());
        let broker = duduclaw_gateway::approval::ApprovalBroker::open(home.path()).unwrap();
        let cards = broker.list_by_kind(duduclaw_gateway::redaction_leak_approval::ACTION_KIND).await.unwrap();
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].status, duduclaw_gateway::approval::ApprovalStatus::Pending);
        assert!(!out.exists());
        assert!(!home.path().join("must-not-exist.md.summary.json").exists());
        server.abort();
    }

    #[test]
    fn redaction_leak_temp_permissions_and_cleanup_on_success_error_and_panic() {
        for outcome in [0, 1, 2] {
            let mut path = PathBuf::new();
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<()> {
                let home = temporary_home()?;
                path = home.path().to_owned();
                assert_eq!(path.parent().unwrap(), std::env::temp_dir().canonicalize().unwrap());
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o700);
                }
                write_private(&path.join("secret"), b"temporary DB connection string")?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    assert_eq!(std::fs::metadata(path.join("secret")).unwrap().permissions().mode() & 0o777, 0o600);
                }
                if outcome == 1 { return Err(failure()); }
                if outcome == 2 { panic!("exercise unwinding"); }
                home.close().map_err(|_| failure())
            }));
            assert!(!path.exists());
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn redaction_leak_cancellation_removes_private_home() {
        let mut path = PathBuf::new();
        let mut turn = Box::pin(async {
            let home = temporary_home().unwrap();
            path = home.path().to_owned();
            write_private(&path.join("secret"), b"temporary connection settings").unwrap();
            std::future::pending::<()>().await;
            drop(home);
        });
        assert!(futures_util::poll!(turn.as_mut()).is_pending());
        // This is also how select! cancels the turn on a handled signal.
        drop(turn);
        assert!(!path.as_os_str().is_empty());
        assert!(!path.exists());
    }

    #[test]
    fn redaction_leak_gateway_environment_is_isolated_and_loopback_only() {
        let home = temporary_home().unwrap();
        let command = gateway_command(home.path(), 12345).unwrap();
        let env: BTreeMap<_, _> = command.get_envs().map(|(k, v)| (k.to_string_lossy().into_owned(), v.unwrap().to_owned())).collect();
        assert_eq!(env["HOME"], home.path().as_os_str());
        assert_eq!(env["DUDUCLAW_HOME"], home.path().as_os_str());
        assert_eq!(env["DUDUCLAW_BIND"], "127.0.0.1");
        assert!(!env.contains_key("OPENAI_API_KEY"));
        assert!(!env.contains_key("HTTPS_PROXY"));
        assert_eq!(command.get_current_dir(), Some(home.path()));
    }

    #[test]
    fn redaction_leak_refuses_external_secret_references_without_resolving_them() {
        for raw in [
            "[db_sources.crm]\nurl = 'secret://keychain/real-account/dsn'",
            "[db_sources.crm]\nurl = 'secret://file/absolute/credential'",
            "[db_sources.crm]\nurl_enc = 'encrypted-deployment-secret'",
        ] {
            let parsed: toml::Value = toml::from_str(raw).unwrap();
            assert!(requires_deployment_secret(&parsed));
        }
        let parsed: toml::Value = toml::from_str("[db_sources.crm]\nurl = '/tmp/test.db'").unwrap();
        assert!(!requires_deployment_secret(&parsed));
    }

    #[test]
    fn redaction_leak_copies_only_needed_configuration_and_no_keys() {
        let source = tempfile::tempdir().unwrap();
        let home = temporary_home().unwrap();
        std::fs::create_dir_all(source.path().join("agents/hr-a")).unwrap();
        std::fs::write(source.path().join("config.toml"), r#"
[redaction]
enabled = true
profiles = ["general"]
[db_sources.test]
driver = "sqlite"
url = "/tmp/leak-fixture.db"
[[accounts]]
provider = "openai"
api_key = "REAL-SECRET-MUST-NOT-COPY"
[secret_manager]
token = "REAL-SECRET-MUST-NOT-COPY"
"#).unwrap();
        std::fs::write(source.path().join("agents/hr-a/agent.toml"), r#"
[agent]
name = "hr-a"
display_name = "Leak fixture"
role = "worker"
status = "active"
trigger = ""
reports_to = ""
icon = ""
[budget]
monthly_limit_cents = 100
warn_threshold_percent = 80
hard_stop = true
[permissions]
can_create_agents = false
can_send_cross_agent = false
can_modify_own_skills = false
can_modify_own_soul = false
can_schedule_tasks = false
allowed_channels = []
[model]
account_pool = ["REAL-SECRET-MUST-NOT-COPY"]
[runtime]
provider = "claude"
fallback = "codex"
[channels]
token = "REAL-SECRET-MUST-NOT-COPY"
[capabilities]
db_sources = ["test"]
"#).unwrap();
        prepare_home(source.path(), home.path(), "hr-a", "http://127.0.0.1:1234/v1", 12345).unwrap();
        let config = read_private_source(&home.path().join("config.toml")).unwrap();
        let agent = read_private_source(&home.path().join("agents/hr-a/agent.toml")).unwrap();
        assert!(!config.contains("REAL-SECRET"));
        assert!(!agent.contains("REAL-SECRET"));
        assert!(!agent.contains("codex"));
        assert!(agent.contains("openai_compat"));
        assert!(agent.contains("db_sources"));
        assert!(!home.path().join("redaction/keys").exists());
        assert!(!home.path().join("redaction/vault.db").exists());
        let parsed: toml::Table = toml::from_str(&config).unwrap();
        assert_eq!(parsed["gateway"]["bind"].as_str(), Some("127.0.0.1"));
        assert_eq!(parsed["accounts"][0]["base_url"].as_str(), Some("http://127.0.0.1:1234/v1"));
        assert_eq!(parsed["runtime"]["utility_provider"].as_str(), Some("openai_compat"));
        let parsed: duduclaw_core::types::AgentConfig = toml::from_str(&agent).unwrap();
        assert!(!parsed.evolution.enabled);
        assert!(!parsed.heartbeat.enabled);
        assert_eq!(parsed.runtime.provider.as_deref(), Some("openai_compat"));
    }

    #[test]
    fn redaction_leak_reports_never_render_originals_or_diagnostics() {
        let report = Assertions { requests: 2, mappings: 3, canaries_absent: true,
            originals_absent: true, residuals_absent: true, reply_restored: true }.report();
        assert!(report.contains("Result: PASS"));
        for original in ["王小明", "0912345678", "leak-test@example.invalid", "postgres://secret"] {
            assert!(!report.contains(original));
        }
        assert!(!Assertions::default().passed());
        assert!(Assertions::default().report().contains("Result: FAIL"));
        let home = temporary_home().unwrap();
        let out = home.path().join("report.md");
        write_private(&out, report.as_bytes()).unwrap();
        assert!(write_private(&out, b"overwrite").is_err());
        assert_eq!(std::fs::read_to_string(out).unwrap(), report);
    }

    #[test]
    fn redaction_leak_errors_identify_failure_sites_without_input_or_diagnostics() {
        let invalid = arguments(&[format!("invalid-{}", PLANTED_VALUES[1])]).unwrap_err();
        let home = temporary_home().unwrap();
        let missing = read_private_source(&home.path().join(PLANTED_VALUES[0])).unwrap_err();
        assert_ne!(invalid.to_string(), missing.to_string());
        for error in [invalid, missing, failure_reason("temporary home permissions must be 0700")] {
            for rendered in [error.to_string(), format!("{error:?}")] {
                assert!(rendered.contains("redaction_leak_test/mod.rs:"));
                assert!(!rendered.contains(&home.path().display().to_string()));
                for original in PLANTED_VALUES {
                    assert!(!rendered.contains(original));
                }
                assert!(!rendered.contains("No such file"));
            }
        }
    }

    #[test]
    fn redaction_leak_four_assertions_detect_each_failure_without_a_gateway() {
        let home = temporary_home().unwrap();
        let mut config = RedactionConfig::default();
        config.enabled = true;
        config.profiles = vec!["general".into()];
        let manager = RedactionManager::open(config.clone(), ManagerPaths::under_home(home.path())).unwrap();
        let pipeline = manager.pipeline("hr-a", Some("test-session".into())).unwrap();
        let original = "private-person@example.invalid";
        let redacted = pipeline.redact(original, &Source::ToolResult { tool_name: "db_select".into() }).unwrap();
        assert!(!redacted.tokens_written.is_empty());
        let token = redacted.redacted_text;
        let first = json!({"messages":[{"role":"user", "content":"Read once"}]});
        let second = json!({"messages":[{"role":"user", "content":"Read once"},
            {"role":"tool", "content":token}]});
        let capture = |second: Value| format!("{}\n{}\n", json!({"body": first}), json!({"body":second}));
        write_private(&home.path().join("redaction/canaries.toml"), b"values = [\"CANARY-LEAK-195\"]").unwrap();
        let args = json!({"table":"candidates"});
        let reply = format!("ECHO:{original}");
        let normal = evaluate(home.path(), config.clone(), &capture(second.clone()), &reply, "db_select", &args).unwrap();
        assert!(normal.passed());
        assert!(!normal.report().contains(original));
        let mut leaked = second.clone();
        leaked["metadata"] = json!({"opaque": "CANARY-LEAK-195"});
        let result = evaluate(home.path(), config.clone(), &capture(leaked), &reply, "db_select", &args).unwrap();
        assert!(!result.canaries_absent);
        assert!(!result.passed());
        let mut leaked = second.clone();
        leaked["metadata"] = json!({"opaque": original});
        let result = evaluate(home.path(), config.clone(), &capture(leaked), &reply, "db_select", &args).unwrap();
        assert!(!result.originals_absent);
        assert!(!result.residuals_absent);
        let output = tempfile::tempdir().unwrap();
        let mut user_leak = second.clone();
        user_leak["messages"][0]["content"] = json!("PRIVATE-USER-TEXT");
        user_leak["metadata"] = json!({"original": original, "arg": "PRIVATE-ARG-TEXT"});
        let forced = evaluate(home.path(), config.clone(), &capture(user_leak), &reply, "db_select", &args);
        assert!(!forced.as_ref().unwrap().passed());
        write_reports(&forced, Some(&output.path().join("report.md")), true).unwrap();
        write_reports(&Err(failure()), Some(&output.path().join("failed.md")), true).unwrap();
        for file in std::fs::read_dir(output.path()).unwrap() {
            let path = file.unwrap().path();
            assert!(!path.to_string_lossy().ends_with("requests.jsonl"));
            let body = std::fs::read_to_string(path).unwrap();
            for private in [original, "PRIVATE-USER-TEXT", "PRIVATE-ARG-TEXT", token.as_str()] {
                assert!(!body.contains(private));
            }
        }
        assert_eq!(std::fs::read_dir(output.path()).unwrap().count(), 4);
        let mut planted_leak = second.clone();
        planted_leak["metadata"] = json!({"opaque": PLANTED_VALUES[0]});
        let result = evaluate(home.path(), config.clone(), &capture(planted_leak), &reply, "db_select", &args).unwrap();
        assert!(!result.originals_absent);
        assert!(!result.passed());
        let mut residual = second.clone();
        residual["metadata"] = json!({"opaque": "unmapped-person@example.invalid"});
        let result = evaluate(home.path(), config.clone(), &capture(residual), &reply, "db_select", &args).unwrap();
        assert!(result.originals_absent);
        assert!(!result.residuals_absent);
        let result = evaluate(home.path(), config.clone(), &capture(second.clone()), &format!("ECHO:{token}"), "db_select", &args).unwrap();
        assert!(!result.reply_restored);
        assert!(!result.passed());
        let mut no_tool_tokens = second;
        no_tool_tokens["messages"][1]["content"] = json!("tool refused");
        assert!(!evaluate(home.path(), config, &capture(no_tool_tokens), "ECHO:", "db_select", &args).unwrap().passed());
    }

    #[cfg(unix)]
    #[test]
    fn redaction_leak_refuses_symlink_sources_and_output() {
        let home = temporary_home().unwrap();
        let target = home.path().join("target");
        let link = home.path().join("link");
        write_private(&target, b"private-value").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(read_private_source(&link).is_err());
        assert!(write_private(&link, b"overwrite").is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "private-value");
    }

    #[test]
    fn redaction_leak_detects_escaped_originals_in_requests() {
        assert!(contains_original(&json!({"content": "王小明"}), "王小明"));
        assert!(contains_original(&json!({"content": r#"{"name":"\u738b\u5c0f\u660e"}"#}), "王小明"));
        assert!(contains_original(&json!({"phone": 912345678}), "912345678"));
        assert!(!contains_original(&json!({"content": "token"}), "王小明"));
    }

    #[test]
    fn redaction_leak_echo_preserves_wire_order_inside_embedded_json() {
        let first = "<REDACT:EMAIL:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa>";
        let second = "<REDACT:EMAIL:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb>";
        let content = json!([{"text": format!(r#"{{"z":"{first}","a":"{second}"}}"#)}, second]);
        let mut tokens = Vec::new();
        echoed_tokens(&content, &mut tokens);
        assert_eq!(tokens, vec![first, second, second]);
    }
}
