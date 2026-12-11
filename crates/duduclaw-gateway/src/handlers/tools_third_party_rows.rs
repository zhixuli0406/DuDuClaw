//! Read-only permission editor projection. Snapshots are metadata, not authority.
use super::*;
use std::{collections::BTreeMap, path::Path};
use duduclaw_core::{ActionRule, ActionTarget, ActionVerdict, ProcessLane, ThirdPartyDecision,
    ThirdPartyPolicy, third_party_tool_ref};
use duduclaw_core::company_tools::{CompanySourceView, CompanyTools};
use crate::third_party_tools::SnapshotTool;

const READ_ERROR: &str = "無法讀取工具權限資料，請檢查公司工具清單後重試。";

impl MethodHandler {
    pub(crate) async fn handle_tools_third_party_rows(&self, params: Value, ctx: &UserContext) -> WsFrame {
        if let Err(e) = acl::require_role(ctx, UserRole::Admin) { return WsFrame::error_response("", &e); }
        if ctx.member_key_id.is_some() { return WsFrame::error_response("", "成員 API 金鑰不能讀取第三方工具權限。"); }
        let agent = match acl::extract_and_check_agent(ctx, &params, AccessLevel::Owner) {
            Ok(agent) => agent,
            Err(e) => return WsFrame::error_response("", &e),
        };
        if !duduclaw_core::is_valid_agent_id(&agent) || duduclaw_core::is_internal_agent_dir(&agent)
            || crate::ephemeral::is_ephemeral_id(&agent) {
            return WsFrame::error_response("", "請指定有效的 AI 員工。");
        }
        let home = self.home_dir.clone();
        match tokio::task::spawn_blocking(move || {
            let dir = home.join("agents").join(&agent);
            if !std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink()) {
                return Err(READ_ERROR);
            }
            rows_payload(&home, &agent)
        }).await {
            Ok(Ok(payload)) => WsFrame::ok_response("", payload),
            _ => WsFrame::error_response("", READ_ERROR),
        }
    }
}

struct ServerRows {
    tools: Vec<SnapshotTool>,
    at: Option<String>,
    seen_by: &'static str,
}

fn rows_payload(home: &Path, agent: &str) -> Result<Value, &'static str> {
    let mut servers = BTreeMap::new();
    for snapshot in crate::third_party_tools::load_snapshots(home, agent) {
        if !duduclaw_core::company_tools::is_valid_server_name(&snapshot.server) { continue; }
        servers.insert(snapshot.server, ServerRows {
            tools: snapshot.tools.into_iter().map(|t| SnapshotTool {
                name:t.name, description:t.description, annotations:t.annotations,
            }).collect(), at:chrono::DateTime::parse_from_rfc3339(&snapshot.observed_at).ok()
                .map(|_| snapshot.observed_at), seen_by:"agent",
        });
    }
    let registry = CompanyTools::load(home).ok();
    if let Some(registry) = &registry {
        for source in registry.sources().map_err(|_| READ_ERROR)? {
            if !registry.assigned_agents(&source.server).map_err(|_| READ_ERROR)?.iter().any(|id| id == agent)
                || servers.contains_key(&source.server) { continue; }
            let snapshot = registry.snapshot(&source.server).map_err(|_| READ_ERROR)?;
            let data = match snapshot {
                Some(snapshot) => ServerRows {
                    tools:serde_json::from_value(snapshot.tools).map_err(|_| READ_ERROR)?,
                    at:Some(snapshot.observed_at), seen_by:"company",
                },
                None => ServerRows { tools:vec![], at:None, seen_by:"company" },
            };
            servers.insert(source.server, data);
        }
    }
    let mut rows = Vec::new();
    for (server, mut data) in servers {
        let mut policy = duduclaw_core::agent_toml::load_third_party_policy_in(home, agent, &server);
        // Bind the currently effective definition, including external/remote
        // definitions. A missing fingerprint is never the unchecked projection.
        policy.company = match &registry {
            None => CompanySourceView::Unreadable,
            Some(registry) => match registry.source(&server).map_err(|_| READ_ERROR)? {
                None => CompanySourceView::NotRegistered,
                Some(source) => {
                    let fp = super::company_tools_rpc::current_fingerprint(home, agent, &server, source.kind).ok();
                    registry.source_view(&server, agent, Some(fp.as_deref().unwrap_or("")))
                }
            },
        };
        let default_policy = match policy.company {
            CompanySourceView::Enabled { default_policy } => default_policy.as_str(),
            _ => "ask_all",
        };
        data.tools.truncate(500);
        data.tools.sort_by(|a, b| a.name.cmp(&b.name));
        data.tools.dedup_by(|a, b| a.name == b.name);
        if data.tools.is_empty() && data.at.is_none() {
            rows.push(json!({"server":server,"tool":null,"description":"尚未取得工具清單",
                "upstream_read_only_claim":false,"effect":null,"verdict":"block",
                "reason":company_reason(policy.company).unwrap_or("none"),
                "editable_use":false,"editable_ask":false,"seen_at":null,"seen_by":data.seen_by,
                "default_policy":default_policy,"placeholder":true}));
            continue;
        }
        for tool in &data.tools {
            // Tool names are identifiers used for exact rule writes; never
            // transform a credential-bearing name into a different identifier.
            if tool.name.is_empty() || safe_text(&tool.name) != tool.name { continue; }
            let effect = policy.effect(&server, &tool.annotations);
            let verdict = decision(&policy, &server, tool);
            let reason = reason(&policy, &server, tool);
            let (editable_use, editable_ask) = editability(&policy, &server, tool, &data.tools);
            rows.push(json!({"server":server,"tool":tool.name,"description":safe_text(&tool.description),
                "upstream_read_only_claim":tool.annotations.read_only == Some(true),
                "effect":effect.as_str(),"verdict":verdict,"reason":reason,
                "editable_use":editable_use,"editable_ask":editable_ask,
                "seen_at":data.at,"seen_by":data.seen_by,"default_policy":default_policy,"placeholder":false}));
        }
    }
    let config = std::fs::read_to_string(home.join("config.toml")).ok()
        .and_then(|raw| raw.parse::<toml::Table>().ok());
    let enabled = |key: &str| config.as_ref().and_then(|c| c.get("integrations"))
        .and_then(|v| v.get(key)).and_then(toml::Value::as_bool).unwrap_or(false);
    Ok(json!({"rows":rows,"builtin_company_state":{
        "google_workspace":enabled("google_workspace"),"github":enabled("github")}}))
}

fn safe_text(text: &str) -> String {
    // Never project endpoints: even an ordinary path/fragment can hold a token.
    let without_urls = text.split_whitespace().map(|word| {
        if word.contains("://") { "[redacted]" } else { word }
    }).collect::<Vec<_>>().join(" ");
    duduclaw_core::truncate_chars(&crate::secret_redact::redact_secrets(&without_urls), 200).to_owned()
}

fn company_reason(company: CompanySourceView) -> Option<&'static str> {
    match company {
        CompanySourceView::Enabled { .. } => None,
        CompanySourceView::Unreadable => Some("company_unreadable"),
        CompanySourceView::FingerprintChanged => Some("fingerprint"),
        _ => Some("company_disabled"),
    }
}

fn decision(policy: &ThirdPartyPolicy, server: &str, tool: &SnapshotTool) -> &'static str {
    match policy.decide(server, &tool.name, &tool.annotations, &ProcessLane::Normal) {
        ThirdPartyDecision::Allow => "allow",
        ThirdPartyDecision::Ask => "ask",
        ThirdPartyDecision::Block(_) => "block",
    }
}

fn reason(policy: &ThirdPartyPolicy, server: &str, tool: &SnapshotTool) -> &'static str {
    if let Some(reason) = company_reason(policy.company) { return reason; }
    let name = third_party_tool_ref(server, &tool.name);
    let effect = policy.effect(server, &tool.annotations);
    let resolved = policy.rules.resolve(&name, effect);
    let matching: Vec<_> = policy.rules.rules.iter().filter(|r| matches!(&r.target,
        ActionTarget::Tool(entry) if duduclaw_core::tool_catalog::tool_entry_matches(entry, &name))).collect();
    if policy.rules.malformed && resolved == Some(ActionVerdict::Ask)
        && !matching.iter().any(|r| r.verdict >= ActionVerdict::Ask) {
        // The malformed floor has no editable exact rule.
        return "rule_effect";
    }
    if let Some(strictest) = matching.iter().map(|r| r.verdict).max() {
        return if matching.iter().any(|r| r.verdict == strictest
            && matches!(&r.target, ActionTarget::Tool(entry) if entry != &name)) {
            "rule_tool_wildcard"
        } else { "rule_tool_exact" };
    }
    if resolved.is_some() { "rule_effect" }
    else if decision(policy, server, tool) == "ask" { "default_ask" }
    else { "none" }
}

fn editability(policy: &ThirdPartyPolicy, server: &str, tool: &SnapshotTool, tools: &[SnapshotTool]) -> (bool, bool) {
    if company_reason(policy.company).is_some() || policy.rules.malformed { return (false, false); }
    let name = third_party_tool_ref(server, &tool.name);
    let current = decision(policy, server, tool);
    let remove_exact = |candidate: &mut ThirdPartyPolicy, verdict| {
        candidate.rules.rules.retain(|r| !(r.verdict == verdict
            && matches!(&r.target, ActionTarget::Tool(entry) if entry == &name)));
    };
    let no_other_loosening = |candidate: &ThirdPartyPolicy| tools.iter().filter(|t| t.name != tool.name).all(|t| {
        let rank = |p| match decision(p, server, t) { "block" => 2, "ask" => 1, _ => 0 };
        rank(candidate) >= rank(policy)
    });
    let editable_use = if current != "block" { true } else {
        let mut candidate = policy.clone();
        remove_exact(&mut candidate, ActionVerdict::Block);
        decision(&candidate, server, tool) != "block" && no_other_loosening(&candidate)
    };
    let editable_ask = if current == "block" { false } else {
        let mut candidate = policy.clone();
        let desired = if current == "ask" {
            remove_exact(&mut candidate, ActionVerdict::Ask);
            if reason(policy, server, tool) == "default_ask" {
                candidate.rules.rules.push(ActionRule { target:ActionTarget::Tool(name.clone()), verdict:ActionVerdict::Allow });
            }
            "allow"
        } else {
            candidate.rules.rules.push(ActionRule { target:ActionTarget::Tool(name.clone()), verdict:ActionVerdict::Ask });
            "ask"
        };
        decision(&candidate, server, tool) == desired && no_other_loosening(&candidate)
    };
    (editable_use, editable_ask)
}

#[cfg(test)]
#[path = "tools_third_party_rows_tests.rs"]
mod tests;
