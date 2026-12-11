//! In-process tool loop: no CLI, shared identity key, ambient home or approval reply.
use super::*;
use std::sync::Arc;
use duduclaw_llm::{ChatMessage, ChatRequest, ToolDef, ToolExecutor, ToolOutcome};

// Private test seam; production always uses the gateway-owned reader.
#[async_trait::async_trait]
trait DataReader: Send + Sync {
    async fn read(&self, home: &Path, config: &TrialConfig, tool: &str, args: Value) -> std::result::Result<Value, ()>;
}
struct GatewayReader;
#[async_trait::async_trait]
impl DataReader for GatewayReader {
    async fn read(&self, home: &Path, config: &TrialConfig, tool: &str, args: Value) -> std::result::Result<Value, ()> {
        super::readers::read(home, config, tool, &args).await.map_err(|_| ())
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Input {
    pub agent: String,
    pub tool: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub user_text: Option<String>,
    #[serde(default)]
    pub keep: bool,
    pub step_up_csrf: [u8; 32],
}

pub(crate) fn validate(input: &Input) -> Result<Value> {
    if !duduclaw_core::is_valid_agent_id(&input.agent)
        || !matches!(input.tool.as_str(), "db_select" | "db_query" | "csv_read" | "xlsx_read")
        || input.args.len() > 32
        || input.args.iter().map(String::len).sum::<usize>() > 64 * 1024
        || input.user_text.as_ref().is_some_and(|s| s.len() > 64 * 1024) {
        return Err(failure());
    }
    arguments(&input.args)
}

struct ReaderExecutor<'a> {
    source: &'a Path,
    config: &'a TrialConfig,
    tool: &'a str,
    reader: &'a dyn DataReader,
    authorized: &'a (dyn Fn() -> bool + Sync),
}
#[async_trait::async_trait]
impl ToolExecutor for ReaderExecutor<'_> {
    fn defs(&self) -> Vec<ToolDef> {
        vec![ToolDef { name: self.tool.into(), description: "Read the selected data source".into(),
            input_schema: json!({"type":"object"}) }]
    }
    async fn call(&self, name: &str, args: Value) -> std::result::Result<ToolOutcome, String> {
        if name != self.tool || !(self.authorized)() { return Err("read refused".into()); }
        let value = self.reader.read(self.source, self.config, name, args).await
            .map_err(|_| "read failed")?;
        if !(self.authorized)() || value["isError"] == true { return Err("read failed".into()); }
        Ok(ToolOutcome::ok(value.to_string()))
    }
    fn server_of(&self, _: &str) -> Option<String> { Some("duduclaw".into()) }
}

pub(crate) async fn run(source: &Path, input: &Input, authorized: &(dyn Fn() -> bool + Sync)) -> Result<Assertions> {
    run_with_reader(source, input, &GatewayReader, authorized).await
}

async fn run_with_reader(source: &Path, input: &Input, reader: &dyn DataReader, authorized: &(dyn Fn() -> bool + Sync)) -> Result<Assertions> {
    let args = validate(input)?;
    if !authorized() { return Err(failure()); }
    let trial = prepare_config(source, &input.agent)?;
    super::readers::validate_roots(source, &trial.config)?;
    let model = fake_model::FakeModel::start(vec![
        fake_model::Step::ToolCall { tool_suffix: input.tool.clone(), arguments: args.clone() },
        fake_model::Step::EchoTokens,
    ]).await.map_err(|_| failure())?;
    let agent = &trial.agent;
    let executor = ReaderExecutor { source, config: &trial, tool: &input.tool, reader, authorized };
    // The diagnostic cannot grant approvals or scoped capabilities. Reject
    // these policies rather than silently weakening the deployed tool gate.
    if !agent.capabilities.scoped_tools.is_empty() || !agent.capabilities.approval_required_tools.is_empty()
        || !agent.capabilities.irreversible_tools.is_empty() || !agent.capabilities.maybe_irreversible_tools.is_empty() {
        return Err(failure());
    }
    let tools = crate::claude_runner::filter_tool_defs(executor.defs(), Some(&agent.capabilities));
    if tools.len() != 1 { return Err(failure()); }
    let manager = trial.manager.clone();
    let session = "redaction-leak-test";
    let text = format!("{}\n{}", input.user_text.as_deref().unwrap_or("Run the selected read-only data tool once."), PLANTED_VALUES.join(" "));
    let text = crate::redaction_sources::redact_text(Some(&manager), &input.agent, Some(session), &text,
        &Source::UserChannelInput { channel_id: "webchat".into(), authority: None }).map_err(|_| failure())?;
    let mut request = ChatRequest::new("leak-test-fixture");
    let system = crate::redaction_sources::redact_text(Some(&manager), &input.agent, Some(session),
        "Run only the scripted read-only data tool, then echo its tokens.",
        &Source::SystemPrompt { component: "leak-test".into() }).map_err(|_| failure())?;
    request.system = vec![duduclaw_llm::SystemBlock { text: system, cache: Default::default() }];
    request.messages = vec![ChatMessage::user(text)];
    request.tools = tools;
    let provider = duduclaw_llm::providers::OpenAiCompatProvider::new("openai",
        duduclaw_llm::ApiAuth::new(model.api_key().to_string()).with_base_url(model.base_url()), model.base_url())
        .with_http_client(reqwest::Client::builder().no_proxy()
            .redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(30))
            .build().map_err(|_| failure())?)
        .with_request_timeout(Duration::from_secs(30));
    let interceptor = Arc::new(crate::redaction_proxy::RedactionToolInterceptor::new(
        manager.clone(), input.agent.clone(), session.into()).without_restore_scopes());
    let guarded = duduclaw_llm::PolicyExecutor::new(&executor, &agent.capabilities.policy, &input.agent);
    // This host diagnostic owns the scripted loopback endpoint and cannot select
    // a real provider. Retain any initiating model authority through require().
    let permit = crate::model_tier::require(source, None, "leak-test-fixture", crate::model_tier::TierSite::Utility)
        .map_err(|_| failure())?;
    let result = permit.scope(duduclaw_llm::run_tool_loop_with_provenance(&provider, request, &guarded, 2,
        duduclaw_llm::ProvenanceConfig::default(), Some(interceptor))).await.map_err(|_| failure())?;
    if !authorized() { return Err(failure()); }
    // The general tool loop feeds dispatch refusals back to the model and can
    // still return Ok. A diagnostic requires the selected read to succeed.
    if result.tool_calls.len() != 1 || !result.tool_calls[0].success {
        return Err(failure());
    }
    let reply = manager.pipeline(&input.agent, Some(session.into())).map_err(|_| failure())?
        .restore(&result.response.text(), &duduclaw_redaction::Caller::owner(&input.agent),
            duduclaw_redaction::RestoreTarget::UserChannel).map_err(|_| failure())?;
    let capture = model.shutdown().await.map_err(|_| failure())?;
    if !authorized() { return Err(failure()); }
    evaluate(&manager, &trial.canaries, &capture, &reply, &input.tool, &args)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;

    pub(crate) fn fixture() -> (tempfile::TempDir, tempfile::TempDir, Input) {
        let source = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(data.path().join("customers.csv"), "email\nfixture@example.invalid\n").unwrap();
        let db = rusqlite::Connection::open(data.path().join("customers.db")).unwrap();
        db.execute_batch("CREATE TABLE customers(email TEXT); INSERT INTO customers VALUES ('fixture@example.invalid');").unwrap();
        drop(db);
        std::fs::create_dir_all(source.path().join("agents/hr-a")).unwrap();
        std::fs::create_dir_all(source.path().join("redaction/keys")).unwrap();
        std::fs::write(source.path().join("redaction/vault.db"), "REAL-VAULT-MUST-NOT-OPEN").unwrap();
        std::fs::write(source.path().join("redaction/keys/original.key"), "REAL-KEY-MUST-NOT-READ").unwrap();
        std::fs::write(source.path().join("config.toml"), r#"
[redaction]
enabled = true
profiles = ["general", "taiwan_strict"]
[redaction.sources.user_input]
mode = "on"
[redaction.sources.tool_results]
mode = "on"
"#).unwrap();
        let mut config = std::fs::read_to_string(source.path().join("config.toml")).unwrap();
        config.push_str(&format!("\n[files]\nallowed_roots = [{}]\n[db_sources.test]\ndriver = \"sqlite\"\nurl = {}\nallowed_tables = [\"*\"]\n",
            toml::Value::String(data.path().display().to_string()),
            toml::Value::String(data.path().join("customers.db").display().to_string())));
        std::fs::write(source.path().join("config.toml"), config).unwrap();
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
[capabilities]
db_sources = ["test"]
allowed_tools = ["mcp__duduclaw__*"]
"#).unwrap();
        let input = Input { agent: "hr-a".into(), tool: "csv_read".into(),
            args: vec![format!("path={}", data.path().join("customers.csv").display())],
            user_text: Some("PRIVATE-USER-TEXT".into()), keep: false, step_up_csrf: [7; 32] };
        (source, data, input)
    }

    struct FixtureReader { homes: Mutex<Vec<PathBuf>> }
    #[async_trait::async_trait]
    impl DataReader for FixtureReader {
        async fn read(&self, home: &Path, config: &TrialConfig, tool: &str, args: Value) -> std::result::Result<Value, ()> {
            assert_eq!(tool, "csv_read");
            let path = Path::new(args.get("path").and_then(Value::as_str).ok_or(())?);
            super::super::readers::open_data_file(home, &config.config, path, true, LIMIT).map_err(|_| ())?;
            assert!(config.manager.paths().key_dir.as_os_str().is_empty());
            assert!(config.manager.paths().vault_db.as_os_str().is_empty());
            self.homes.lock().unwrap().push(home.to_owned());
            Ok(json!({"content":[{"type":"text","text":
                json!({"rows":[{"email":"fixture@example.invalid"}]}).to_string()}]}))
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn redaction_leak_harness_captures_real_requests_without_touching_live_vault() {
        let (source, _data, input) = fixture();
        let reader = FixtureReader { homes: Mutex::new(Vec::new()) };
        let checks = run_with_reader(source.path(), &input, &reader, &|| true).await.unwrap();
        assert!(checks.passed(), "{}", checks.summary());
        assert_eq!(checks.requests, 2);
        let summary = checks.summary().to_string();
        for private in ["PRIVATE-USER-TEXT", "fixture@example.invalid", "REAL-VAULT", "REAL-KEY", "customers.csv"] {
            assert!(!summary.contains(private));
        }
        let homes = reader.homes.lock().unwrap();
        assert_eq!(homes.len(), 1);
        assert_eq!(homes[0], source.path());
        assert_eq!(std::fs::read_to_string(source.path().join("redaction/vault.db")).unwrap(), "REAL-VAULT-MUST-NOT-OPEN");
        assert_eq!(std::fs::read_to_string(source.path().join("redaction/keys/original.key")).unwrap(), "REAL-KEY-MUST-NOT-READ");
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn redaction_leak_harness_reports_uncovered_planted_phone_in_user_message() {
        let (source, _data, input) = fixture();
        let config_path = source.path().join("config.toml");
        let config = std::fs::read_to_string(&config_path).unwrap()
            .replace("profiles = [\"general\", \"taiwan_strict\"]", "profiles = [\"general\"]");
        std::fs::write(config_path, config).unwrap();
        let trial = prepare_config(source.path(), &input.agent).unwrap();
        let text = format!("{}\n{}", input.user_text.as_deref().unwrap(), PLANTED_VALUES.join(" "));
        let user_message = crate::redaction_sources::redact_text(Some(&trial.manager), &input.agent,
            Some("redaction-leak-test"), &text,
            &Source::UserChannelInput { channel_id: "webchat".into(), authority: None }).unwrap();
        // General covers email, but has no Taiwan mobile rule. Keep the full
        // request assertion strict: a missing rule must remain a failed trial.
        assert!(user_message.contains(PLANTED_VALUES[0]));
        assert!(!user_message.contains(PLANTED_VALUES[1]));
        let reader = FixtureReader { homes: Mutex::new(Vec::new()) };
        let checks = run_with_reader(source.path(), &input, &reader, &|| true).await.unwrap();
        assert_eq!(checks.requests, 2);
        assert_eq!(checks.mappings, 2);
        assert!(!checks.originals_absent);
        assert!(checks.residuals_absent);
        assert!(!checks.passed());
    }

    #[tokio::test]
    async fn redaction_leak_harness_refuses_live_vault_as_a_data_source() {
        let (source, _data, mut input) = fixture();
        input.args = vec![format!("path={}", source.path().join("redaction/vault.db").display())];
        let reader = FixtureReader { homes: Mutex::new(Vec::new()) };
        assert!(run_with_reader(source.path(), &input, &reader, &|| true).await.is_err());
        assert!(reader.homes.lock().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn redaction_leak_harness_refuses_symlink_and_hardlink_aliases_of_live_vault() {
        let (source, data, _) = fixture();
        let trial = prepare_config(source.path(), "hr-a").unwrap();
        let vault = source.path().join("redaction/vault.db");
        let symlink = data.path().join("alias.csv");
        let hardlink = data.path().join("alias.db");
        std::os::unix::fs::symlink(&vault, &symlink).unwrap();
        std::fs::hard_link(&vault, &hardlink).unwrap();
        for path in [&vault, &symlink, &hardlink] {
            assert!(super::super::readers::open_data_file(source.path(), &trial.config, path, true, LIMIT).is_err());
        }
    }

    fn trial_homes() -> std::collections::BTreeSet<PathBuf> {
        std::fs::read_dir(std::env::temp_dir()).unwrap().map(|entry| entry.unwrap().path())
            .filter(|path| path.file_name().unwrap().to_string_lossy().starts_with("duduclaw-redaction-leak-"))
            .collect()
    }

    struct MemoryOnlyReader { before: std::collections::BTreeSet<PathBuf> }
    #[async_trait::async_trait]
    impl DataReader for MemoryOnlyReader {
        async fn read(&self, _: &Path, trial: &TrialConfig, _: &str, _: Value) -> std::result::Result<Value, ()> {
            assert_eq!(trial_homes(), self.before, "no temporary home during a run");
            assert!(trial.manager.paths().vault_db.as_os_str().is_empty());
            assert!(trial.manager.paths().key_dir.as_os_str().is_empty());
            assert!(trial.manager.paths().audit_log.is_none());
            assert!(trial.manager.vault().in_memory_originals().unwrap().values()
                .any(|value| value == "sentinel-memory-only@example.invalid"));
            Ok(json!({"content":[{"type":"text","text":"sentinel-tool-only@example.invalid"}]}))
        }
    }

    #[tokio::test]
    async fn redaction_leak_harness_has_no_temp_home_during_or_after_run() {
        let (home, _data, mut input) = fixture();
        input.user_text = Some("sentinel-memory-only@example.invalid".into());
        let reader = MemoryOnlyReader { before: trial_homes() };
        let result = run_with_reader(home.path(), &input, &reader, &|| true).await.unwrap();
        assert!(result.passed());
        assert!(result.reply_restored);
        assert_eq!(trial_homes(), reader.before, "no temporary home after a run");
        assert!(!home.path().join("requests.jsonl").exists());
        assert!(!home.path().join("redaction/audit.jsonl").exists());
        assert!(!home.path().join("redaction/audit.jsonl.lock").exists());
        assert_eq!(std::fs::read_dir(home.path().join("redaction/keys")).unwrap().count(), 1);
        assert_eq!(std::fs::read(home.path().join("redaction/vault.db")).unwrap(), b"REAL-VAULT-MUST-NOT-OPEN");
    }

    struct WaitingReader { home: Mutex<Option<PathBuf>>, entered: tokio::sync::Notify }
    #[async_trait::async_trait]
    impl DataReader for WaitingReader {
        async fn read(&self, home: &Path, _: &TrialConfig, _: &str, _: Value) -> std::result::Result<Value, ()> {
            *self.home.lock().unwrap() = Some(home.to_owned());
            self.entered.notify_one();
            std::future::pending().await
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn redaction_leak_harness_timeout_never_creates_trial_home() {
        let (source, _data, input) = fixture();
        let reader = WaitingReader { home: Mutex::new(None), entered: tokio::sync::Notify::new() };
        let authorized = || true;
        let mut run = Box::pin(run_with_reader(source.path(), &input, &reader, &authorized));
        tokio::select! {
            _ = reader.entered.notified() => {},
            _ = &mut run => panic!("trial ended before reaching the reader"),
            _ = tokio::time::sleep(Duration::from_secs(10)) => panic!("reader was not reached"),
        }
        assert!(tokio::time::timeout(Duration::from_millis(1), run).await.is_err());
        let home = reader.home.lock().unwrap().clone().unwrap();
        assert_eq!(home, source.path());
        assert_eq!(std::fs::read_to_string(source.path().join("redaction/vault.db")).unwrap(), "REAL-VAULT-MUST-NOT-OPEN");
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn redaction_leak_harness_rechecks_authority_before_read_and_result() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (source, _data, input) = fixture();
        for allowed_checks in [0, 1, 2] {
            let checks = AtomicUsize::new(0);
            let authorized = || checks.fetch_add(1, Ordering::SeqCst) < allowed_checks;
            let reader = FixtureReader { homes: Mutex::new(Vec::new()) };
            assert!(run_with_reader(source.path(), &input, &reader, &authorized).await.is_err());
            let homes = reader.homes.lock().unwrap();
            assert_eq!(homes.len(), usize::from(allowed_checks == 2));
            assert!(homes.iter().all(|home| home == source.path()));
        }
    }

    #[test]
    fn redaction_leak_arguments_preserve_json_and_reject_duplicates() {
        assert_eq!(arguments(&["table=customers".into(), "limit=2".into()]).unwrap(), json!({"table":"customers","limit":2}));
        assert!(arguments(&["table=a".into(), "table=b".into()]).is_err());
        for raw in ["broken", "=empty", "bad-key=value"] { assert!(parse_arg(raw).is_err()); }
    }
}
