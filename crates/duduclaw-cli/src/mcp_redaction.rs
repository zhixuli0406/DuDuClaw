//! MCP-layer integration of the RFC-23 redaction pipeline.
//!
//! Two concerns:
//!
//! 1. **Outgoing (tool result → LLM)**: the whole tool result `Value` goes
//!    through [`RedactionPipeline::redact_value`] with the call's
//!    `(tool_name, arguments)` as context. That runs the structured field
//!    rules (which see JSON *keys*, so a customer name with no recognisable
//!    pattern still gets masked) and then the text-pattern rules over every
//!    string leaf. The vault stores `(agent_id, session_id, token)` keyed on
//!    the values so the gateway's channel-reply layer can later restore them.
//!
//! 2. **Incoming (tool args restoration)**: before a tool is executed,
//!    arguments that contain `<REDACT:...>` tokens are decided by
//!    [`EgressEvaluator`]. Whitelisted tools get real values; non-whitelisted
//!    tools (or args containing hallucinated tokens) are denied.
//!
//! Both paths key off two env vars set by the gateway when it spawns the
//! Claude CLI subprocess: `DUDUCLAW_AGENT_ID` and `DUDUCLAW_SESSION_ID`.
//! If either is missing the integration falls back to a sensible default
//! (default agent / "mcp-session") but cross-layer restoration may not
//! work end-to-end in that case.

use std::sync::Arc;

use duduclaw_redaction::{EgressDecision, RedactionConfig, RedactionManager, RestoreScope};
use serde_json::Value;

/// Per-MCP-server-process redaction state.
///
/// Built once at server startup from `config.toml [redaction]`. `None` ⇒
/// pipeline disabled at this layer (zero overhead path).
pub struct McpRedactionLayer {
    pub manager: Arc<RedactionManager>,
    pub agent_id: String,
    pub session_id: String,
}

impl McpRedactionLayer {
    /// Try to build the layer. Returns `Ok(None)` when redaction is not
    /// enabled in `config.toml` — that's the normal "off" path and not
    /// an error. Returns `Err` only if the config explicitly enabled the
    /// pipeline but it failed to initialise — in which case the caller
    /// should fail-closed (refuse to start the MCP server) or log loudly.
    pub fn try_init(
        home_dir: &std::path::Path,
        default_agent: &str,
    ) -> Result<Option<Self>, duduclaw_redaction::RedactionError> {
        let agent = std::env::var(duduclaw_core::ENV_AGENT_ID).ok()
            .filter(|value| !value.trim().is_empty()).unwrap_or_else(|| default_agent.to_owned());
        let session = std::env::var(duduclaw_core::ENV_TRUST_SESSION_ID).ok()
            .filter(|value| !value.trim().is_empty()).unwrap_or_else(|| "mcp-session".to_owned());
        Self::try_init_for_identity(home_dir, &agent, &session)
    }

    /// Gateway-side transport: identity and session are host-owned, never env-derived.
    pub(crate) fn try_init_for_identity(
        home_dir: &std::path::Path,
        agent: &str,
        session: &str,
    ) -> Result<Option<Self>, duduclaw_redaction::RedactionError> {
        let cfg_path = home_dir.join("config.toml");
        // Fail-closed on a config we cannot read the truth out of. A malformed
        // `[redaction]` block used to collapse (via `.ok()`) into "no config" →
        // "not enabled" → `Ok(None)`, so the server came up serving tool
        // results unredacted while the operator's config said `enabled = true`.
        // Only two things may yield `Ok(None)`: no config.toml at all, and a
        // config that parses and says `enabled = false`.
        let raw = match std::fs::read_to_string(&cfg_path) {
            Ok(s) => Some(s),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(duduclaw_redaction::RedactionError::config(format!(
                    "cannot read {}: {e}",
                    cfg_path.display()
                )));
            }
        };
        let Some(raw) = raw else {
            return Ok(None);
        };

        #[derive(serde::Deserialize)]
        struct Wrap {
            #[serde(default)]
            redaction: RedactionConfig,
        }
        let rcfg = toml::from_str::<Wrap>(&raw)
            .map_err(|e| {
                duduclaw_redaction::RedactionError::config(format!(
                    "{} has a malformed [redaction] block: {e}",
                    cfg_path.display()
                ))
            })?
            .redaction;

        if !rcfg.enabled {
            return Ok(None);
        }

        let paths = duduclaw_redaction::ManagerPaths::under_home(home_dir);
        let manager = Arc::new(RedactionManager::open(rcfg, paths)?);

        Ok(Some(Self {
            manager,
            agent_id: agent.to_owned(),
            session_id: session.to_owned(),
        }))
    }

    /// Apply redaction to a tool-call result Value.
    ///
    /// `args` is the call's `arguments` object; structured field rules use it
    /// to decide which model a generic tool like `odoo_search` just returned.
    /// Tokens hit the shared vault keyed on `(self.agent_id, self.session_id)`
    /// so the channel-reply layer can restore them when this turn's final text
    /// reaches the user.
    ///
    /// Thin wrapper over the free function [`redact_tool_result_with`] with
    /// this layer's env-derived agent / session — the stdio serve loop path.
    /// `McpDispatcher` calls the free function directly with the authenticated
    /// `principal.client_id`, so both transports share one implementation
    /// (P2-4: egress pushed to a single choke point, no logic fork).
    pub fn redact_tool_result(&self, tool_name: &str, value: &mut Value, args: Option<&Value>) {
        redact_tool_result_with(
            &self.manager,
            tool_name,
            value,
            &self.agent_id,
            &self.session_id,
            args,
        );
    }

    /// Decide what to do with a tool call whose arguments may contain
    /// `<REDACT:...>` tokens.
    ///
    /// Thin wrapper over the free function [`decide_tool_args_with`] with this
    /// layer's env-derived agent / session (see [`Self::redact_tool_result`]
    /// for why the two paths share one implementation).
    pub fn decide_tool_args(&self, tool_name: &str, args: &Value) -> EgressDecision {
        decide_tool_args_with(
            &self.manager,
            tool_name,
            args,
            &self.agent_id,
            &self.session_id,
            None, // No request-local host authority in this convenience wrapper.
        )
    }

    /// Quick scan: does any string in this Value contain a token-shaped
    /// substring? Used as a hot-path optimisation so we only invoke
    /// `decide_tool_args` when there's actually something to restore.
    pub fn args_contain_tokens(args: &Value) -> bool {
        match args {
            Value::String(s) => s.contains(duduclaw_redaction::token::TOKEN_PREFIX),
            Value::Array(arr) => arr.iter().any(Self::args_contain_tokens),
            Value::Object(map) => map.values().any(Self::args_contain_tokens),
            _ => false,
        }
    }
}

/// Read the operator-granted redaction scopes from the environment.
///
/// `DUDUCLAW_REDACTION_SCOPES` is comma-separated (e.g. `FinanceRead,CrmRead`).
/// Empty / unset ⇒ no extra scopes. `RedactionAdmin` bypasses every per-token
/// `RestoreScope`. Kept as env (not per-call) because it is an operator policy
/// knob, identical whether the call arrives over stdio or HTTP/SSE.
fn redaction_scopes_from_env() -> Vec<String> {
    std::env::var("DUDUCLAW_REDACTION_SCOPES")
        .ok()
        .map(|raw| {
            raw.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Private-call binding only; the ordinary evaluator still reads its caller
/// scopes at the existing egress boundary. No values are restored here.
pub(crate) fn redaction_scopes_snapshot() -> Vec<String> {
    let mut scopes = redaction_scopes_from_env();
    scopes.sort();
    scopes.dedup();
    scopes
}

/// Egress decision for a tool call whose arguments may carry `<REDACT:...>`
/// tokens — the pure form that takes an explicit `(manager, agent_id,
/// session_id)` instead of reading them off a [`McpRedactionLayer`].
///
/// Shared by the stdio serve loop (via [`McpRedactionLayer::decide_tool_args`],
/// which passes its env-derived identity) and by `McpDispatcher` (which passes
/// the authenticated `principal.client_id` — more accurate than the env var).
/// Fail-closed (I5): a redaction error resolves to `Deny`, never a silent
/// passthrough.
///
/// The caller stays an agent. Only UserSupplied permits Owner-scoped tokens,
/// after all native-tool, conversation, provenance and audit checks.
/// Only the verified live gateway turn may supply `authority`.
pub fn decide_tool_args_with(
    manager: &RedactionManager,
    tool_name: &str,
    args: &Value,
    agent_id: &str,
    session_id: &str,
    authority: Option<&duduclaw_redaction::UserInputAuthority>,
) -> EgressDecision {
    let caller =
        duduclaw_redaction::Caller::agent(agent_id.to_string(), redaction_scopes_from_env());
    manager
        .decide_tool_call_with_context(tool_name, args, agent_id, Some(session_id), &caller, authority)
        .unwrap_or_else(|e| {
            tracing::error!(
                target: "duduclaw_cli::mcp_redaction",
                error = %e,
                "decide_tool_args failed; denying"
            );
            EgressDecision::Deny {
                reason: format!("redaction error: {e}"),
                tokens_seen: 0,
            }
        })
}

/// Placeholder substituted for a tool result the pipeline could not redact.
pub const REDACTION_FAILED_PLACEHOLDER: &str = duduclaw_redaction::model_bound::WITHHELD_PLACEHOLDER;

/// Redact a tool-call result — the pure form taking an explicit
/// `(manager, agent_id, session_id)`.
///
/// Shared by the stdio serve loop (via [`McpRedactionLayer::redact_tool_result`])
/// and `McpDispatcher`. Vault writes are keyed on `(agent_id, session_id)` so
/// the channel-reply layer can restore the same tokens later.
///
/// `args` carries the call's `arguments` object so structured field rules can
/// resolve which model the result belongs to (`match_args`). Passing `None`
/// only disables rules that declare an argument gate; everything else, the
/// text rules included, is unaffected.
///
/// Fail-closed (spec §10.2): every failure on this path — the pipeline failing
/// to build (unreadable key directory, unusable agent key) as much as a
/// vault-write abort mid-redaction — replaces the whole value with a
/// placeholder. Both used to differ: a build failure warned and let the raw
/// result through untouched, which is precisely the leak redaction exists to
/// prevent, and it was invisible to the operator because the tool still
/// "worked".
pub fn redact_tool_result_with(
    manager: &RedactionManager,
    tool_name: &str,
    value: &mut Value,
    agent_id: &str,
    session_id: &str,
    args: Option<&Value>,
) {
    let pipeline = match manager.pipeline(agent_id, Some(session_id.to_string())) {
        Ok(p) => p,
        Err(e) => {
            tracing::error!(
                target: "duduclaw_cli::mcp_redaction",
                error = %e,
                agent = %agent_id,
                tool = %tool_name,
                "redact_tool_result: pipeline build failed; withholding the whole result"
            );
            *value = Value::String(REDACTION_FAILED_PLACEHOLDER.to_string());
            return;
        }
    };

    let ctx = duduclaw_redaction::ToolContext { tool_name, args };
    // MCP image blocks carry base64 pixels, not text: a text rule matching
    // inside the base64 (a digit run, say) would corrupt the PNG. They are
    // set aside for the text pass and put back afterwards; screenshots are
    // masked at capture time instead.
    let images = take_image_data(value);
    if let Err(e) = pipeline.redact_value(value, &ctx) {
        tracing::error!(
            target: "duduclaw_cli::mcp_redaction",
            error = %e,
            agent = %agent_id,
            tool = %tool_name,
            "redact_tool_result: redact failed; withholding the whole result"
        );
        *value = Value::String(REDACTION_FAILED_PLACEHOLDER.to_string());
        return;
    }
    restore_image_data(value, images);
    let source = duduclaw_redaction::Source::ToolResult { tool_name: tool_name.into() };
    match manager.check_model_bound(value, &source, Some(&ctx), agent_id, Some(session_id)) {
        Ok(out) if out.action == duduclaw_redaction::model_bound::ModelBoundAction::Audit => {}
        _ => *value = Value::String(REDACTION_FAILED_PLACEHOLDER.into()),
    }
}

/// Remove the `data` of every `{"type":"image"}` block in a tool result's
/// `content`, returning `(index, data)` pairs for [`restore_image_data`].
fn take_image_data(value: &mut Value) -> Vec<(usize, Value)> {
    let Some(blocks) = value.get_mut("content").and_then(Value::as_array_mut) else {
        return Vec::new();
    };
    let mut taken = Vec::new();
    for (i, block) in blocks.iter_mut().enumerate() {
        if block.get("type").and_then(Value::as_str) == Some("image") {
            if let Some(data) = block.get_mut("data") {
                taken.push((i, std::mem::replace(data, Value::String(String::new()))));
            }
        }
    }
    taken
}

/// Put back what [`take_image_data`] removed (only into blocks that are
/// still image blocks at the same index).
fn restore_image_data(value: &mut Value, taken: Vec<(usize, Value)>) {
    let Some(blocks) = value.get_mut("content").and_then(Value::as_array_mut) else {
        return;
    };
    for (i, data) in taken {
        if let Some(block) = blocks.get_mut(i)
            && block.get("type").and_then(Value::as_str) == Some("image")
        {
            block["data"] = data;
        }
    }
}

/// Convenience: produce a JSON-RPC error for a denied tool call.
pub fn egress_deny_response(id: &Value, tool: &str, reason: &str, tokens_seen: usize) -> Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": -32007,
            "message": format!(
                "egress denied for '{tool}': {reason} (tokens_seen={tokens_seen})"
            ),
            "data": {
                "kind": "redaction_egress_deny",
                "tool": tool,
                "tokens_seen": tokens_seen,
            }
        }
    })
}

// silence unused-import warning when RestoreScope is referenced only in tests
#[allow(dead_code)]
fn _scope_marker(_s: &RestoreScope) {}

/// Resolve the request-local human and session generation from the live host.
/// The environment carries selectors, never authority; the response to the
/// signed loopback request must agree with this request's verified human.
pub(crate) async fn input_authority(
    home: &std::path::Path, agent: &str, session: &str, human: Option<&str>,
) -> Option<duduclaw_redaction::UserInputAuthority> {
    let human = human?;
    #[cfg(test)]
    if let Ok((expected_home, expected_agent, expected_session, authority)) = TEST_INPUT_AUTHORITY.try_with(Clone::clone) {
        return (home == expected_home.as_path() && agent == expected_agent && session == expected_session
            && human == authority.principal_id && authority.is_valid()).then_some(authority);
    }
    let turn = crate::mcp_isolation_identity::var(duduclaw_core::ENV_TRUST_TURN_ID).ok()?;
    if crate::mcp_isolation_identity::var(duduclaw_core::ENV_TRUST_SESSION_ID).ok()?.as_str() != session {
        return None;
    }
    let key = crate::mcp_isolation_identity::var(duduclaw_core::ENV_MCP_API_KEY).ok()?;
    let token = crate::mcp_isolation_identity::var(duduclaw_core::ENV_AGENT_TOKEN).ok()?;
    let body = serde_json::to_vec(&serde_json::json!({"turn":turn,"session":session})).ok()?;
    let (port, _) = duduclaw_core::gateway_port_for_home(home);
    let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(10)).build().ok()?;
    let timestamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    let nonce: [u8; 16] = rand::random();
    let mut request = client.post(format!("http://127.0.0.1:{port}{}",
        duduclaw_gateway::on_behalf_of::route::REDACTION_AUTHORITY_ROUTE))
        .header("Content-Type", "application/json");
    for (name, value) in crate::mcp::signed_loopback_headers(&key, agent, &token, timestamp, &nonce, &body) {
        request = request.header(name, value);
    }
    let mut response = request.body(body).send().await.ok()?;
    if response.status() != reqwest::StatusCode::OK { return None; }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > 4096 { return None; }
        bytes.extend_from_slice(&chunk);
    }
    let authority: duduclaw_redaction::UserInputAuthority = serde_json::from_slice(&bytes).ok()?;
    (authority.is_valid() && authority.principal_id == human).then_some(authority)
}

/// Only encrypted identities and masked arguments survive an approval wait.
#[derive(Clone)]
pub(crate) struct DeferredQueryRestore {
    args: Value,
    receipt: duduclaw_redaction::vault::MappingReceipt,
    authority: Option<duduclaw_redaction::UserInputAuthority>,
}
impl DeferredQueryRestore {
    pub(crate) fn pin(layer: &McpRedactionLayer, agent: &str, args: &Value,
        authority: Option<duduclaw_redaction::UserInputAuthority>) -> Result<Self, &'static str> {
        let receipt = layer.manager.vault().mapping_receipt(args, agent, Some(&layer.session_id))
            .map_err(|_| "query redaction mapping unavailable")?;
        Ok(Self { args: args.clone(), receipt, authority })
    }

    pub(crate) fn restore(&self, layer: &McpRedactionLayer, tool: &str, agent: &str, args: &Value,
        authority: Option<&duduclaw_redaction::UserInputAuthority>) -> Result<Value, &'static str> {
        if args != &self.args || authority != self.authority.as_ref() {
            return Err("query redaction authority changed");
        }
        let receipt = layer.manager.vault().mapping_receipt(args, agent, Some(&layer.session_id))
            .map_err(|_| "query redaction mapping unavailable")?;
        if receipt != self.receipt { return Err("query redaction mapping changed"); }
        match decide_tool_args_with(&layer.manager, tool, args, agent, &layer.session_id, authority) {
            EgressDecision::Allow { args, .. } | EgressDecision::Passthrough(args) => Ok(args),
            EgressDecision::Deny { .. } => Err("query redaction refused"),
        }
    }
}

#[cfg(test)]
tokio::task_local! {
    // Test-only replacement for the signed host response, never model input.
    pub(crate) static TEST_INPUT_AUTHORITY: (std::path::PathBuf, String, String, duduclaw_redaction::UserInputAuthority);
}

/// Carries only tokens across handler-side resource/connector policy checks.
#[derive(Clone)]
pub(crate) struct PreparedQueryRestore {
    pub(crate) home: std::path::PathBuf,
    pub(crate) agent: String,
    pub(crate) tool: String,
    pub(crate) session: String,
    pub(crate) human: Option<String>,
    pub(crate) binding: DeferredQueryRestore,
}
tokio::task_local! {
    pub(crate) static QUERY_RESTORE: Option<PreparedQueryRestore>;
}

/// Called at the native handler boundary, after resource/account authorization.
/// No plaintext is written back to the accepted call, audit inputs or approvals.
pub(crate) async fn execution_arguments(tool: &str, args: &Value) -> Result<Option<Value>, &'static str> {
    let Some(call) = QUERY_RESTORE.try_with(Clone::clone).ok().flatten() else { return Ok(None); };
    if tool != call.tool { return Err("query redaction tool changed"); }
    let authority = input_authority(&call.home, &call.agent, &call.session, call.human.as_deref()).await;
    let layer = McpRedactionLayer::try_init_for_identity(&call.home, &call.agent, &call.session)
        .map_err(|_| "query redaction policy unavailable")?
        .ok_or("query redaction policy unavailable")?;
    call.binding.restore(&layer, tool, &call.agent, args, authority.as_ref()).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_supplied_requires_native_real_session_and_user_input() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut cfg = RedactionConfig::default();
        cfg.enabled = true;
        cfg.profiles = vec!["general".into()];
        cfg.sources.user_input.mode = duduclaw_redaction::SourceMode::On;
        cfg.tool_egress.insert("db_select".into(), duduclaw_redaction::ToolEgressRule {
            restore_args: duduclaw_redaction::RestoreArgsMode::UserSupplied,
            restore_form: Default::default(), audit_reveal: false,
        });
        let manager = RedactionManager::open(cfg, duduclaw_redaction::ManagerPaths::under_home(tmp.path())).unwrap();
        let authority = duduclaw_redaction::UserInputAuthority {
            principal_id: "user:alice".into(), conversation_incarnation: "generation-1".into(),
        };
        let pipe = manager.pipeline("agnes", Some("s1".into())).unwrap();
        let user_token = pipe.redact("alice@acme.com", &duduclaw_redaction::Source::UserChannelInput {
            channel_id: "webchat".into(), authority: Some(authority.clone())
        }).unwrap().redacted_text;
        let args = serde_json::json!({"q": user_token});
        assert!(matches!(decide_tool_args_with(&manager, "db_select", &args, "agnes", "s1", Some(&authority)),
            EgressDecision::Allow { .. }));
        for (tool, session, real) in [
            ("db_select", "s1", false), ("db_select", "mcp-session", true),
            ("db_select", "", true), ("db_select", "s2", true),
            ("third_party.db_select", "s1", true),
        ] {
            assert!(matches!(decide_tool_args_with(&manager, tool, &args, "agnes", session, real.then_some(&authority)),
                EgressDecision::Deny { .. }), "{tool} {session} {real}");
        }
        let db_token = pipe.redact("bob@acme.com", &duduclaw_redaction::Source::ToolResult {
            tool_name: "db_select".into(),
        }).unwrap().redacted_text;
        assert!(matches!(decide_tool_args_with(&manager, "db_select", &serde_json::json!({"q":db_token}),
            "agnes", "s1", Some(&authority)), EgressDecision::Deny { .. }));
    }

    /// Build a manager with one `db_field` rule over `res.partner.name`.
    fn db_field_manager(home: &std::path::Path) -> RedactionManager {
        let mut cfg = RedactionConfig::default();
        cfg.enabled = true;
        cfg.rules.insert(
            "customer_master".to_string(),
            duduclaw_redaction::RuleSpec {
                id: "customer_master".into(),
                category: "DB_FIELD".into(),
                restore_scope: RestoreScope::Owner,
                priority: 70,
                cross_session_stable: false,
                apply_to_system_prompt: false,
                enabled: true,
                boundary: Default::default(),
                checksum: Default::default(),
                kind: duduclaw_redaction::RuleKind::DbField {
                    source: Some("odoo".into()),
                    connector: None,
                    fields: vec!["res.partner.name".into()],
                },
            },
        );
        RedactionManager::open(cfg, duduclaw_redaction::ManagerPaths::under_home(home)).unwrap()
    }

    #[test]
    fn tool_args_reach_the_structured_match_args_gate() {
        let tmp = tempfile::TempDir::new().unwrap();
        let manager = db_field_manager(tmp.path());

        let rows = serde_json::json!([{"id": 7, "name": "王小明"}]);
        let right = serde_json::json!({"model": "res.partner", "limit": "20"});
        let wrong = serde_json::json!({"model": "crm.lead"});

        // Matching model ⇒ the field rule fires and the name is tokenised.
        let mut value = rows.clone();
        redact_tool_result_with(
            &manager,
            "odoo_search",
            &mut value,
            "agnes",
            "s1",
            Some(&right),
        );
        assert!(
            value[0]["name"]
                .as_str()
                .unwrap()
                .starts_with("<REDACT:DB_FIELD:"),
            "args must reach match_args: {value}"
        );
        assert_eq!(value[0]["id"], serde_json::json!(7));

        // Different model ⇒ the gate blocks it.
        let mut value = rows.clone();
        redact_tool_result_with(
            &manager,
            "odoo_search",
            &mut value,
            "agnes",
            "s1",
            Some(&wrong),
        );
        assert_eq!(value[0]["name"], serde_json::json!("王小明"));

        // No args at all ⇒ the gate is unsatisfiable, same outcome.
        let mut value = rows;
        redact_tool_result_with(&manager, "odoo_search", &mut value, "agnes", "s1", None);
        assert_eq!(value[0]["name"], serde_json::json!("王小明"));
    }

    #[test]
    fn structured_rule_reaches_into_json_in_text_results() {
        // The shape the odoo_* tools actually return: records pretty-printed
        // into `content[0].text`.
        let tmp = tempfile::TempDir::new().unwrap();
        let manager = db_field_manager(tmp.path());

        let rows = serde_json::json!([{"id": 7, "name": "王小明"}]);
        let mut value = serde_json::json!({
            "content": [{"type": "text", "text": serde_json::to_string_pretty(&rows).unwrap()}]
        });
        let args = serde_json::json!({"model": "res.partner"});
        redact_tool_result_with(
            &manager,
            "odoo_search",
            &mut value,
            "agnes",
            "s1",
            Some(&args),
        );
        let text = value["content"][0]["text"].as_str().unwrap();
        assert!(!text.contains("王小明"), "{text}");
        assert!(text.contains("<REDACT:DB_FIELD:"), "{text}");
    }

    #[test]
    fn oversized_or_deep_tool_result_is_withheld() {
        let tmp = tempfile::TempDir::new().unwrap();
        let manager = db_field_manager(tmp.path());
        let oversized = serde_json::json!({"secret": "x".repeat(duduclaw_redaction::pipeline::MAX_EMBEDDED_JSON_BYTES)});
        let mut deep = serde_json::json!("private@example.com");
        for _ in 0..64 { deep = serde_json::json!([deep]); }
        for mut value in [oversized, deep] {
            redact_tool_result_with(&manager, "odoo_search", &mut value, "agnes", "s1", None);
            assert_eq!(value, Value::String(REDACTION_FAILED_PLACEHOLDER.into()));
        }
    }

    #[test]
    fn pipeline_build_failure_withholds_the_whole_result() {
        // §10.2: a pipeline that cannot be built must never degrade to
        // passthrough. Force the failure by replacing the key directory (which
        // `RedactionManager::open` created) with a regular file, so the next
        // uncached agent's `load_or_generate` cannot `create_dir_all` it.
        let tmp = tempfile::TempDir::new().unwrap();
        let manager = db_field_manager(tmp.path());

        let key_dir = tmp.path().join("redaction").join("keys");
        std::fs::remove_dir_all(&key_dir).unwrap();
        std::fs::write(&key_dir, b"not a directory").unwrap();

        let mut value = serde_json::json!([{"id": 7, "name": "王小明"}]);
        let args = serde_json::json!({"model": "res.partner"});
        redact_tool_result_with(
            &manager,
            "odoo_search",
            &mut value,
            // An agent whose key has never been cached, so the build really runs.
            "never-seen-agent",
            "s1",
            Some(&args),
        );

        assert_eq!(
            value,
            Value::String(REDACTION_FAILED_PLACEHOLDER.to_string()),
            "a failed pipeline build must withhold the result, not pass it through"
        );
    }

    /// Write a `config.toml` into `home` and run `try_init` against it.
    fn try_init_with_config(
        home: &std::path::Path,
        body: &str,
    ) -> Result<Option<McpRedactionLayer>, duduclaw_redaction::RedactionError> {
        std::fs::write(home.join("config.toml"), body).unwrap();
        McpRedactionLayer::try_init(home, "agnes")
    }

    #[test]
    fn malformed_redaction_config_is_an_error_not_a_silent_disable() {
        // The live defect: a `[redaction]` block that fails to deserialise used
        // to collapse into `Ok(None)` — "redaction not enabled" — and the MCP
        // server came up serving tool results in the clear.
        let tmp = tempfile::TempDir::new().unwrap();
        let err = try_init_with_config(
            tmp.path(),
            r#"
[redaction]
enabled = true

[redaction.rules.known_people]
type = "identity"
category = "PERSON"
priority = "not-a-number"
"#,
        )
        .err()
        .expect("a malformed [redaction] block must fail, never disable silently");
        assert!(
            err.to_string().contains("malformed [redaction] block"),
            "{err}"
        );
    }

    #[test]
    fn disabled_redaction_config_still_returns_ok_none() {
        let tmp = tempfile::TempDir::new().unwrap();
        let got = try_init_with_config(
            tmp.path(),
            "[redaction]
enabled = false
",
        )
        .expect("a well-formed disabled config is not an error");
        assert!(got.is_none(), "disabled ⇒ the zero-overhead path");
    }

    #[test]
    fn missing_config_file_still_returns_ok_none() {
        let tmp = tempfile::TempDir::new().unwrap();
        let got = McpRedactionLayer::try_init(tmp.path(), "agnes")
            .expect("no config.toml is the fresh-install case, not an error");
        assert!(got.is_none());
    }

    #[test]
    fn ai_pii_profile_without_the_model_refuses_to_serve() {
        // §13.4 fail-closed. The MCP server resolves the model under
        // `DUDUCLAW_HOME`; with no model installed the `ner` rule must fail to
        // compile, which surfaces here as `try_init` erroring — and the caller
        // (mcp.rs) then refuses to start rather than serving unredacted tool
        // results under a rule set the operator believes is protecting them.
        let tmp = tempfile::TempDir::new().unwrap();
        let err = try_init_with_config(
            tmp.path(),
            r#"
[redaction]
enabled = true
profiles = ["ai_pii"]
"#,
        )
        .err()
        .expect("an uninstalled NER model must fail the layer, never disable it silently");
        let msg = err.to_string();
        assert!(
            msg.contains("ai_pii") || msg.contains("模型"),
            "the error must name the model problem: {msg}"
        );
    }

    #[test]
    fn ai_pii_model_dir_is_resolved_under_duduclaw_home() {
        // Not a behaviour test of the model — a wiring test: whichever home
        // the MCP server was given is the home the model is looked for in.
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = duduclaw_redaction::ManagerPaths::under_home(tmp.path());
        let dirs = paths.ner_dirs.expect("under_home must set the model dirs");
        assert_eq!(
            dirs.model_dir,
            tmp.path().join("models").join("privacy-filter")
        );
        assert_eq!(
            dirs.ort_lib_root,
            tmp.path().join("lib").join("onnxruntime")
        );
    }

    #[test]
    fn bare_identity_rule_now_parses_and_initialises() {
        // End-to-end of the two fixes: `source` may be omitted, and the block
        // parses instead of vanishing. With a real people directory the layer
        // comes up enabled.
        let tmp = tempfile::TempDir::new().unwrap();
        let people = tmp.path().join("shared/wiki/identity/people");
        std::fs::create_dir_all(&people).unwrap();
        std::fs::write(
            people.join("ruby.md"),
            "---\nperson_id: p1\ndisplay_name: Ruby Lin\n---\n",
        )
        .unwrap();

        let layer = try_init_with_config(
            tmp.path(),
            r#"
[redaction]
enabled = true

[redaction.rules.known_people]
type = "identity"
category = "PERSON"
"#,
        )
        .expect("bare identity rule must initialise")
        .expect("enabled ⇒ Some(layer)");
        assert_eq!(layer.manager.engine().rule_count(), 1);
    }

    #[test]
    fn args_contain_tokens_detects_at_depth() {
        let no = serde_json::json!({"a": "plain", "b": ["x"]});
        let yes = serde_json::json!({"a": "plain", "b": ["<REDACT:E:abcdef01>"]});
        assert!(!McpRedactionLayer::args_contain_tokens(&no));
        assert!(McpRedactionLayer::args_contain_tokens(&yes));
    }

    #[test]
    fn deny_response_has_expected_shape() {
        let r = egress_deny_response(&serde_json::json!(7), "web_fetch", "not whitelisted", 2);
        assert_eq!(r["error"]["code"], -32007);
        assert_eq!(r["error"]["data"]["tool"], "web_fetch");
        assert_eq!(r["error"]["data"]["tokens_seen"], 2);
    }
}
#[cfg(test)]
mod image_block_tests {
    use super::*;

    #[test]
    fn image_data_is_set_aside_and_restored() {
        let mut v = serde_json::json!({"content": [
            {"type": "image", "data": "iVBORw0KGgo0912345678", "mimeType": "image/png"},
            {"type": "text", "text": "已用 1/50 個動作"}
        ]});
        let taken = take_image_data(&mut v);
        assert_eq!(taken.len(), 1);
        assert_eq!(v["content"][0]["data"], "");
        v["content"][1]["text"] = Value::String("redacted".into());
        restore_image_data(&mut v, taken);
        assert_eq!(v["content"][0]["data"], "iVBORw0KGgo0912345678");
        assert_eq!(v["content"][1]["text"], "redacted");
        // A result replaced by the failure placeholder gets nothing back.
        let mut failed = Value::String(REDACTION_FAILED_PLACEHOLDER.into());
        restore_image_data(&mut failed, vec![(0, Value::String("x".into()))]);
        assert_eq!(failed, Value::String(REDACTION_FAILED_PLACEHOLDER.into()));
    }
}
