use super::*;

/// TTL for an install-class approval raised on the stdio path. Mirrors the
/// WS PolicyKernel `Ask` gate (5 min) so a human has a realistic window to
/// approve from the dashboard inbox before it auto-denies.
pub(crate) const INSTALL_APPROVAL_TTL_SECONDS: i64 = 300;

/// Poll cadence while blocking on an install-class approval decision.
pub(crate) const INSTALL_APPROVAL_POLL: std::time::Duration = std::time::Duration::from_secs(2);

/// Max chars of the (partly external) approval summary persisted + surfaced in
/// the inbox. CJK-safe via `truncate_chars` — never a raw byte slice.
pub(crate) const INSTALL_APPROVAL_SUMMARY_MAX_CHARS: usize = 300;

/// Tools that mutate the agent's tool surface by installing / attaching an
/// external capability. A non-admin caller must get admin approval before one
/// of these runs on the stdio path. `agent.toml [capabilities]
/// approval_required_tools` can add more tools explicitly.
pub(crate) fn is_install_class_tool(tool_name: &str) -> bool {
    matches!(tool_name, "skill_hub_install")
}

/// Decide whether an install-class tool call must obtain approval before it
/// runs.
///
/// F1 (WP5 dead-gate fix): the caller being an "admin" is **NOT** a bypass.
/// The default internal MCP principal always holds `Scope::Admin`, and the MCP
/// tool path is exactly the agent-autonomous (LLM-issued `tool_call`) path WP5
/// must gate — humans install via the dashboard `skills.install` route, which
/// has its own `require_admin!` gate. So `caller_is_admin` is ignored here.
///
/// Approval is required when EITHER:
///   * the tool is install-class AND the operator has not explicitly exempted
///     the agent via `[capabilities] auto_approve_install = true`, OR
///   * the agent's `agent.toml` explicitly lists the tool in
///     `approval_required_tools` (operator intent — always honoured, and it
///     overrides the `auto_approve_install` exemption).
///
/// Pure + deterministic so the branch logic is unit-testable without a broker.
pub(crate) fn install_approval_required(
    agent_dir: &Path,
    tool_name: &str,
    _caller_is_admin: bool,
) -> bool {
    // Explicit per-tool listing always forces approval (wins over any exemption).
    if duduclaw_gateway::approval::tool_requires_approval(agent_dir, tool_name) {
        return true;
    }
    // Install-class tools reached via MCP need approval unless the operator has
    // explicitly opted this agent out.
    is_install_class_tool(tool_name) && !duduclaw_gateway::approval::auto_approve_install(agent_dir)
}

/// Local policy can require approval, but only the gateway selects the
/// execution identity. Unknown policy must never waive the forced gate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum OdooApprovalMode {
    Engine,
    FollowPossible,
    Unavailable,
    Configured { follow: bool, actions: duduclaw_odoo::module_policy::OdooHighRiskActions },
}

impl OdooApprovalMode {
    pub(crate) fn for_tool(home: &Path, agent: &str, tool: &str) -> Self {
        if super::odoo_access::operation(tool, None).is_none() { return Self::Engine; }
        Self::load(home, agent)
    }

    pub(crate) fn load(home: &Path, agent: &str) -> Self {
        match super::odoo_access::ToolPolicy::load_for_approval(home, agent) {
            Ok(policy) => Self::Configured {
                follow: crate::mcp_isolation::current().is_none() && policy.approval_may_follow(),
                actions: policy.agent.high_risk_actions,
            },
            Err(_) => Self::Unavailable,
        }
    }
}

fn high_risk_policy(tool: &str, args: &Value, mode: OdooApprovalMode, amount: Option<f64>)
    -> Option<duduclaw_odoo::module_policy::HighRiskActionPolicy>
{
    let kind = super::odoo_access::high_risk_action(tool, args)?;
    let actions = match mode {
        OdooApprovalMode::Configured { actions, .. } => actions,
        _ => Default::default(),
    };
    Some(actions.decision(kind, amount))
}

pub(crate) fn reject_denied_odoo_action(home: &Path, agent: &str, tool: &str, args: &Value) -> std::result::Result<(), String> {
    use duduclaw_odoo::module_policy::HighRiskActionPolicy;
    if tool == "odoo_account_move_state" {
        super::odoo_accounting::validate(tool, args)?;
    }
    if let Some(kind) = super::odoo_access::high_risk_action(tool, args) {
        let policy = super::odoo_access::ToolPolicy::load(home, agent)?;
        if policy.agent.high_risk_actions.decision(kind, None) == HighRiskActionPolicy::Deny {
            return Err("The current Odoo policy denies this operation".into());
        }
    }
    Ok(())
}

pub(crate) fn odoo_requires_approval(tool: &str, payload: &Value, mode: OdooApprovalMode) -> bool {
    use duduclaw_odoo::module_policy::HighRiskActionPolicy;
    let args = payload.get("arguments").unwrap_or(&Value::Null);
    let Some((_, _, method)) = super::odoo_access::operation(tool, Some(args)) else { return false };
    let follow = matches!(mode, OdooApprovalMode::FollowPossible | OdooApprovalMode::Unavailable
        | OdooApprovalMode::Configured { follow: true, .. });
    let amount = ODOO_REVIEW.try_with(|cell| cell.borrow().as_ref().and_then(|review| {
        let grant = duduclaw_gateway::approval::action_grant::ActionGrant::build(&review.grant.agent_id, tool, payload);
        (review.grant == grant).then_some(review.amount).flatten()
    })).ok().flatten();
    tool == "odoo_message_send"
        || (follow && ((tool == "odoo_execute" && method.is_none_or(|m|
            duduclaw_odoo::access_policy::method_verb(m) != duduclaw_odoo::access_policy::Verb::Read))
            || method.is_some_and(|m| matches!(m.split_once('_'), Some(("action" | "button" | "toggle", _))))))
        || high_risk_policy(tool, args, mode, amount).is_some_and(|policy| policy != HighRiskActionPolicy::AllowAuto)
}

struct OdooReview {
    grant: duduclaw_gateway::approval::action_grant::ActionGrant,
    digest: String,
    amount: Option<f64>,
}

pub(crate) fn set_odoo_review(agent: &str, tool: &str, payload: &Value, digest: String, amount: Option<f64>)
    -> std::result::Result<(), String>
{
    let grant = duduclaw_gateway::approval::action_grant::ActionGrant::build(agent, tool, payload);
    ODOO_REVIEW.try_with(|cell| *cell.borrow_mut() = Some(OdooReview { grant, digest, amount }))
        .map_err(|_| "Missing Odoo approval scope".into())
}

// Host-only proof, never a JSON flag. Each dispatch starts empty; a consumed
// exact-call approval may authorize one matching execution in that call only.
// Message approvals remain pending consumption until the gateway send point.
tokio::task_local! {
    static ODOO_REVIEW: std::cell::RefCell<Option<OdooReview>>;
    static MESSAGE_APPROVAL: std::cell::RefCell<Option<String>>;
    static ODOO_APPROVAL: std::cell::RefCell<Option<duduclaw_gateway::approval::action_grant::ActionGrant>>;
}

pub(crate) async fn with_odoo_approval_call<F: std::future::Future>(future: F) -> F::Output {
    MESSAGE_APPROVAL.scope(std::cell::RefCell::new(None),
        ODOO_APPROVAL.scope(std::cell::RefCell::new(None),
            ODOO_REVIEW.scope(std::cell::RefCell::new(None), future))).await
}

/// Host dispatch metadata, never read from tool arguments.
pub(super) fn take_message_approval() -> Option<String> {
    MESSAGE_APPROVAL.try_with(|cell| cell.borrow_mut().take()).ok().flatten()
}

fn record_odoo_approval(grant: &duduclaw_gateway::approval::action_grant::ActionGrant) {
    if super::odoo_access::operation(&grant.tool, None).is_some() {
        let _ = ODOO_APPROVAL.try_with(|cell| *cell.borrow_mut() = Some(grant.clone()));
    }
}

/// Keep the broker's single-use claim and the current dispatch's execution
/// proof together. Callers must scope approval and execution together with
/// `with_odoo_approval_call`; outside that scope Odoo execution still denies.
pub(super) async fn consume_bound_approval(
    broker: &duduclaw_gateway::approval::ApprovalBroker,
    id: &duduclaw_gateway::approval::ApprovalId,
    grant: &duduclaw_gateway::approval::action_grant::ActionGrant,
) -> std::result::Result<(), duduclaw_gateway::approval::action_grant::GrantRefusal> {
    // The gateway consumes send_message's exact grant at the actual send point.
    if grant.tool == "send_message" {
        return MESSAGE_APPROVAL.try_with(|cell| *cell.borrow_mut() = Some(id.as_str().to_owned()))
            .map_err(|_| duduclaw_gateway::approval::action_grant::GrantRefusal::NotApproved);
    }
    let reviewed = ODOO_REVIEW.try_with(|cell| cell.borrow().as_ref()
        .filter(|review| review.grant == *grant).map(|review| review.digest.clone())).ok().flatten();
    if let Some(digest) = reviewed {
        duduclaw_gateway::approval::action_grant::verify_and_consume_odoo_review(broker, id, grant, &digest).await?;
    } else {
        duduclaw_gateway::approval::action_grant::verify_and_consume(broker, id, grant).await?;
    }
    record_odoo_approval(grant);
    Ok(())
}

/// Handler tests must reproduce the dispatch scope around both this helper
/// and execution. Use the broker and production consume path, never inject a
/// task-local proof directly.
#[cfg(test)]
pub(super) async fn approve_odoo_call_for_test(agent: &str, tool: &str, args: &Value) {
    use duduclaw_gateway::approval::{ApprovalBroker, ApprovalStatus, ApprovalStore};
    use duduclaw_gateway::approval::action_grant::{ActionGrant, ACTION_GRANT_KEY};
    let broker = ApprovalBroker::new(std::sync::Arc::new(ApprovalStore::open_in_memory().unwrap()));
    let mut payload = serde_json::json!({"name": tool, "arguments": args});
    let grant = ActionGrant::build(agent, tool, &payload);
    payload[ACTION_GRANT_KEY] = grant.to_json();
    let id = broker.request(agent, "mcp_call", "Odoo test approval", payload, 60).await.unwrap();
    broker.decide(&id, true, "dashboard:admin").await.unwrap();
    consume_bound_approval(&broker, &id, &grant).await.unwrap();
    assert_eq!(broker.get(&id).await.unwrap().unwrap().status, ApprovalStatus::Invalidated);
}

/// Recheck the gateway's final mode before connecting. This closes a race
/// where local policy was Engine at the approval gate but is now Follow.
pub(super) fn require_follow_execution_approval(agent: &str, tool: &str, args: &Value,
    decision: &super::odoo_identity_client::OdooIdentity) -> std::result::Result<(), String> {
    use super::odoo_identity_client::IdentityPermission;
    if decision.permission != IdentityPermission::Follow { return Ok(()); }
    let payload = serde_json::json!({"arguments":args});
    if !odoo_requires_approval(tool, &payload, OdooApprovalMode::FollowPossible) { return Ok(()); }
    let expected = duduclaw_gateway::approval::action_grant::ActionGrant::build(agent, tool, &payload);
    let approved = ODOO_APPROVAL.try_with(|cell| cell.borrow_mut().take() == Some(expected)).unwrap_or(false);
    if approved { Ok(()) } else {
        Err("這次 Odoo 操作需要重新取得人工核准，尚未執行。".into())
    }
}

pub(super) async fn approve_bound_high_risk_call(
    home: &Path, agent: &str, tool: &str, args: &Value, connector: &duduclaw_odoo::OdooConnector,
) -> std::result::Result<(), String> {
    if crate::mcp_isolation::current().is_none() {
        return Err("Missing bound Odoo authority".into());
    }
    let policy = super::odoo_access::ToolPolicy::load(home, agent)?;
    let (digest, display, amount) = tokio::time::timeout(std::time::Duration::from_secs(5),
        super::odoo::build_high_risk_review(&policy, connector, None, tool, args)).await
        .map_err(|_| "Odoo review timed out")??;
    let payload = serde_json::json!({"name":tool, "arguments":args,
        "odoo_display":display, "odoo_reviewed_state":digest});
    set_odoo_review(agent, tool, &payload, digest, amount)?;
    Box::pin(gate_tool_approval_dispatch_workflow(home, agent, tool, payload, None)).await
}

pub(super) struct VerifiedOdooExecution {
    pub digest: String,
    approved: bool,
    amount: Option<f64>,
}

pub(super) fn recheck_odoo_execution_policy(
    home: &Path, agent: &str, tool: &str, args: &Value,
    identity: Option<&super::odoo_identity_client::OdooIdentity>, connector: &duduclaw_odoo::OdooConnector,
    review: &VerifiedOdooExecution,
) -> std::result::Result<(), String> {
    if odoo_execution_requires_approval(home, agent, tool, args, identity, connector, review.amount)?
        && !review.approved
    {
        return Err("Odoo approval policy changed. Request approval again".into());
    }
    connector.verify_io()
}

fn odoo_execution_requires_approval(
    home: &Path, agent: &str, tool: &str, args: &Value,
    identity: Option<&super::odoo_identity_client::OdooIdentity>, connector: &duduclaw_odoo::OdooConnector,
    cap_amount: Option<f64>,
) -> std::result::Result<bool, String> {
    use duduclaw_core::ActionVerdict;
    use duduclaw_odoo::module_policy::HighRiskActionPolicy;
    let policy = super::odoo_access::ToolPolicy::load(home, agent)?;
    policy.check_connected_call(tool, args, identity, connector)?;
    let rules = duduclaw_core::agent_toml::load_action_rules(&caller_agent_dir(home, agent));
    let verdict = crate::mcp_dispatch::action_rule_verdict_for_call(&rules, tool, args);
    if rules.malformed || verdict == Some(ActionVerdict::Block) {
        return Err("The current action rules deny this Odoo operation".into());
    }
    let kind = super::odoo_access::high_risk_action(tool, args).ok_or("Unknown Odoo operation")?;
    let risk = policy.agent.high_risk_actions.decision(kind, cap_amount);
    if risk == HighRiskActionPolicy::Deny {
        return Err("The current Odoo policy denies this operation".into());
    }
    Ok(risk == HighRiskActionPolicy::RequireApproval || verdict == Some(ActionVerdict::Ask)
        || super::odoo_access::follows(identity))
}

pub(super) async fn require_high_risk_execution(
    home: &Path, agent: &str, tool: &str, args: &Value,
    identity: Option<&super::odoo_identity_client::OdooIdentity>, connector: &duduclaw_odoo::OdooConnector,
) -> std::result::Result<Option<VerifiedOdooExecution>, String> {
    let payload = serde_json::json!({"arguments":args});
    let grant = duduclaw_gateway::approval::action_grant::ActionGrant::build(agent, tool, &payload);
    let review = ODOO_REVIEW.try_with(|cell| cell.borrow_mut().take()).ok().flatten()
        .filter(|review| review.grant == grant);
    let approved = ODOO_APPROVAL.try_with(|cell| cell.borrow_mut().take() == Some(grant)).unwrap_or(false);
    let cap_amount = review.as_ref().and_then(|review| review.amount);
    let verify_policy = || odoo_execution_requires_approval(home, agent, tool, args, identity, connector, cap_amount);
    if verify_policy()? && (!approved || review.is_none()) {
        return Err("This Odoo operation requires a fresh reviewed approval".into());
    }
    super::odoo::high_risk_ids(tool, args)?;
    let dedicated = super::odoo_accounting::risk(tool, args).is_some();
    if dedicated && review.is_none() {
        return Err("A verified accounting snapshot is required before execution".into());
    }
    if !dedicated && let Some(review) = &review {
        let policy = super::odoo_access::ToolPolicy::load(home, agent)?;
        let snapshot = super::odoo::high_risk_snapshot(&policy, connector, identity, tool, args).await?;
        if review.digest != snapshot.digest {
            return Err("The reviewed Odoo records or connection changed. Request approval again".into());
        }
    }
    if verify_policy()? && (!approved || review.is_none()) {
        return Err("Odoo approval policy changed. Request approval again".into());
    }
    connector.verify_io()?;
    Ok(review.map(|review| VerifiedOdooExecution { digest:review.digest, approved, amount:review.amount }))
}

/// Static ActionGuard classification of one call: `(always, maybe)`.
///
/// `always` folds in the legacy `approval_required_tools` + install-class gate
/// and `irreversible_tools`; `maybe` is `maybe_irreversible_tools`. A list
/// entry written for a removed tool name (`shared_wiki_write`,
/// `schedule_task`, ...) keeps gating the call that replaced it
/// (`wiki_write` with `scope="shared"`, `tasks_create` with `schedule`): the
/// removed name only ever adds a match, so this is never looser than the
/// plain tool-name check.
///
/// `always` also folds in an `[capabilities] action_rules` verdict of `ask`
/// (or `block`, which the dispatch gate refuses earlier). Rules only ever add
/// to `always`, so an `allow` rule cannot remove an approval a name list
/// imposes (take-the-stricter).
pub(crate) fn static_gate_flags(
    agent_dir: &Path,
    tool_name: &str,
    payload: &Value,
    odoo_mode: OdooApprovalMode,
) -> (bool, bool) {
    let legacy_name = duduclaw_core::tool_catalog::removed_name_for_call(
        tool_name,
        payload.get("arguments").unwrap_or(&Value::Null),
    );
    // RM-141: notifying Odoo followers always needs a human, even when an
    // action rule allows the tool. Send classification binds/consumes its
    // exact arguments through ActionGrant below.
    let always = odoo_requires_approval(tool_name, payload, odoo_mode)
        || payload.get("egress_guard").is_some()
        || install_approval_required(agent_dir, tool_name, false)
        || duduclaw_gateway::approval::tool_is_irreversible(agent_dir, tool_name)
        || crate::mcp_dispatch::action_rule_verdict_for_call(
            &duduclaw_core::agent_toml::load_action_rules(agent_dir),
            tool_name,
            payload.get("arguments").unwrap_or(&Value::Null),
        )
        .is_some_and(|v| v >= duduclaw_core::ActionVerdict::Ask)
        || legacy_name.is_some_and(|legacy| {
            duduclaw_gateway::approval::tool_requires_approval(agent_dir, legacy)
                || duduclaw_gateway::approval::tool_is_irreversible(agent_dir, legacy)
        });
    let maybe = duduclaw_gateway::approval::tool_is_maybe_irreversible(agent_dir, tool_name)
        || legacy_name.is_some_and(|legacy| {
            duduclaw_gateway::approval::tool_is_maybe_irreversible(agent_dir, legacy)
        });
    (always, maybe)
}

/// What an approval is asked for. Decides the `action_kind` the inbox and
/// channel notifications render, and the wording the agent gets back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApprovalSubject<'a> {
    /// Installing a skill / tool (`mcp_install`, rendered 「安裝新技能／工具」).
    Install,
    /// Calling one tool (`mcp_call`, rendered 「執行高風險工具」).
    ToolCall(&'a str),
}

impl ApprovalSubject<'_> {
    /// The `approvals.db` `action_kind`.
    pub(crate) fn action_kind(&self) -> &'static str {
        match self {
            Self::Install => "mcp_install",
            Self::ToolCall(_) => "mcp_call",
        }
    }

    /// The subject for a tool going through the per-agent approval gate:
    /// install-class tools keep the install wording, every other tool is a
    /// tool call.
    pub(crate) fn for_tool(tool_name: &str) -> ApprovalSubject<'_> {
        if is_install_class_tool(tool_name) {
            ApprovalSubject::Install
        } else {
            ApprovalSubject::ToolCall(tool_name)
        }
    }

    pub(crate) fn denied_message(&self, approval_id: &str) -> String {
        match self {
            Self::Install => format!("安裝要求已被管理員拒絕（審核編號 {approval_id}）。"),
            Self::ToolCall(tool) => {
                format!("工具「{tool}」的呼叫已被管理員拒絕（審核編號 {approval_id}）。")
            }
        }
    }

    pub(crate) fn expired_message(&self, approval_id: &str) -> String {
        match self {
            Self::Install => {
                format!("安裝要求逾時未核可，已自動拒絕（fail-closed，審核編號 {approval_id}）。")
            }
            Self::ToolCall(tool) => {
                format!("工具「{tool}」的呼叫逾時未核可，已自動拒絕（審核編號 {approval_id}）。")
            }
        }
    }

    /// The request could not be filed, the status was still pending, or
    /// waiting for it failed.
    pub(crate) fn failed_message(&self, what: &str) -> String {
        match self {
            Self::Install => format!("{what}，已拒絕安裝（fail-closed）。"),
            Self::ToolCall(tool) => format!("{what}，工具「{tool}」的呼叫已拒絕。"),
        }
    }

    /// The broker could not be opened at all.
    pub(crate) fn broker_unavailable_message(&self) -> String {
        match self {
            Self::Install => {
                "審批系統暫時無法使用，已拒絕安裝（fail-closed）。請稍後再試或由管理員手動安裝。"
                    .to_string()
            }
            Self::ToolCall(tool) => format!(
                "審批系統暫時無法使用，工具「{tool}」的呼叫已拒絕。請稍後再試或由管理員手動處理。"
            ),
        }
    }
}

/// Run one approval round against a broker: request → block on decision.
/// Denial, TTL-expiry, and request failure all map to `Denied` (fail-closed).
/// `simulation` stamps a D1 narrative on the row
/// (`ApprovalBroker::request_with_simulation`) for the channel push.
pub(crate) async fn run_approval(
    broker: &duduclaw_gateway::approval::ApprovalBroker,
    agent_id: &str,
    subject: ApprovalSubject<'_>,
    summary: &str,
    payload: Value,
    ttl_seconds: i64,
    poll: std::time::Duration,
    simulation: Option<Value>,
) -> InstallApprovalOutcome {
    run_approval_bound(
        broker,
        agent_id,
        subject,
        summary,
        payload,
        ttl_seconds,
        poll,
        simulation,
        None,
    )
    .await
}

/// A host-only annotation after exact private payload equality was checked.
fn google_account_card(
    account: &duduclaw_core::google_identity::GoogleAccountApproval,
) -> std::result::Result<String, String> {
    if !account.is_well_formed() {
        return Err("Google 帳號核准的私有綁定無法確認。".into());
    }
    match account.selected_identity {
        duduclaw_core::google_identity::ApprovedGoogleIdentity::Personal=>Ok(format!("選用個人 Google 帳號：{}\n連線擁有者：{}\n發問者：專用外部連線（未驗證真人身分）\n本次未核准改用公司帳號；個人連線失效時會停止並要求重新選擇。",account.selected_google_account,account.selected_person_login)),
        duduclaw_core::google_identity::ApprovedGoogleIdentity::HomeOAuthFallback=>Ok("選用公司共用 Google OAuth 連線（Google 主體未驗證）\n原個人帳號目前不可用；本次明確核准公司共用連線。\n發問者：專用外部連線（未驗證真人身分）\n原個人或公司連線的授權改變時會停止，必須重新選擇並核准。".into()),
        duduclaw_core::google_identity::ApprovedGoogleIdentity::HomeServiceAccountFallback=>{
            let subject=match &account.home_source{Some(duduclaw_core::google_identity::GoogleHomeSourceApproval::ServiceAccount{declared_subject,..})=>declared_subject.as_deref().unwrap_or("未提供"),_=>return Err("Google 帳號核准的來源不相符。".into())};
            Ok(format!("選用公司共用 Google 服務帳號連線\n宣告主體：{subject}（未另行驗證）\n原個人帳號目前不可用；本次明確核准此服務帳號來源。\n核准等待期間若憑證過期或來源改變，必須重新選擇並核准。"))
        },
        duduclaw_core::google_identity::ApprovedGoogleIdentity::HomeAppsScriptFallback=>Ok("選用公司 Apps Script 連線（Google 主體未驗證）\n原個人帳號目前不可用；本次明確核准此 Apps Script 來源。\n僅支援 Gmail、Calendar 與 Sheets 的指定操作；來源改變時必須重新選擇。".into()),
    }
}

/// [`run_approval`] with an optional P7 [`ActionGrant`] binding: the request
/// stores the binding and its card text, and an approval is used only after
/// [`verify_and_consume`] confirmed it covers exactly this call and claimed
/// it once (a second use, a changed row or a lost claim is a denial).
///
/// [`ActionGrant`]: duduclaw_gateway::approval::action_grant::ActionGrant
/// [`verify_and_consume`]: duduclaw_gateway::approval::action_grant::verify_and_consume
#[allow(clippy::too_many_arguments)]

pub(crate) async fn run_approval_bound(
    broker: &duduclaw_gateway::approval::ApprovalBroker,
    agent_id: &str,
    subject: ApprovalSubject<'_>,
    summary: &str,
    payload: Value,
    ttl_seconds: i64,
    poll: std::time::Duration,
    simulation: Option<Value>,
    grant: Option<&duduclaw_gateway::approval::action_grant::ActionGrant>,
) -> InstallApprovalOutcome {
    use duduclaw_gateway::approval::ApprovalStatus;

    // External content (skill name/description) is truncated before it is
    // persisted or shown in the inbox (CJK-safe, no raw byte slicing).
    let summary = duduclaw_core::truncate_chars(summary, INSTALL_APPROVAL_SUMMARY_MAX_CHARS);
    // P7: the binding's card text is appended after the cut, so the person
    // always sees what exactly the approval covers.
    let summary = match grant {
        Some(g) => format!("{summary}\n\n{}", g.card_text()),
        None => summary.to_string(),
    };
    // Payload JSON is not authority. Only the private dispatcher scope may
    // label a card with a selected Google credential owner/account.
    let private_account = crate::mcp_auth::current_google_account_approval();
    let account_json = payload.get(duduclaw_core::google_identity::GOOGLE_ACCOUNT_APPROVAL_KEY);
    let summary = if let Some(account) = private_account {
        if !matches!(subject,ApprovalSubject::ToolCall(tool) if duduclaw_core::google_identity::native_google_scope(tool).is_some() && !duduclaw_core::google_identity::is_drive_write_tool(tool))
            || !account.is_well_formed()
            || account_json != serde_json::to_value(&account).ok().as_ref()
        {
            return InstallApprovalOutcome::Denied("Google 帳號核准的私有綁定無法確認。".into());
        }
        let card = match google_account_card(&account) {
            Ok(card) => card,
            Err(error) => return InstallApprovalOutcome::Denied(error),
        };
        format!("{summary}\n\n{card}")
    } else {
        if account_json.is_some()
            && matches!(subject,ApprovalSubject::ToolCall(tool) if duduclaw_core::google_identity::native_google_scope(tool).is_some() && !duduclaw_core::google_identity::is_drive_write_tool(tool))
        {
            return InstallApprovalOutcome::Denied(
                "Google 帳號核准資料不能由工具參數提供。".into(),
            );
        }
        summary
    };
    let summary = if let Some(card) = payload.get("google_owner_account").and_then(Value::as_str) {
        format!("{summary}\n\n{}", duduclaw_core::truncate_chars(card, 400))
    } else { summary };
    let summary = summary.as_str();
    let kind = subject.action_kind();
    // F5-D: a card raised inside a goal round names that round's task (set
    // by the gateway at spawn), so the inbox applies the task's audience.
    let task = match crate::mcp_isolation::current() {
        Some(call) => call.context.record().task.as_ref().map(|task| task.as_str().to_owned()),
        None => duduclaw_core::host_task_id(),
    };
    let mut payload = duduclaw_core::with_host_task_id(payload, task.as_deref());
    if let (Some(g), Some(obj)) = (grant, payload.as_object_mut()) {
        obj.insert(
            duduclaw_gateway::approval::action_grant::ACTION_GRANT_KEY.to_string(),
            g.to_json(),
        );
    }

    // Reuse the gateway's category/policy preflight, not a second tool list.
    // Only the live gateway can attest the owner and bind this exact call.
    // Missing eligibility or an unavailable route retains the approver card.
    let owner_approval = if grant.is_some()
        && matches!(subject, ApprovalSubject::ToolCall(tool)
            if payload.get("name").and_then(Value::as_str) == Some(tool)
                && super::odoo_access::high_risk_action(tool, &payload["arguments"]).is_none()
                && (tool != "mail_send" || payload["egress_guard"].is_object())
                && broker.owner_confirmation_enabled(agent_id, tool))
    {
        match broker.request_owner_confirmation(agent_id, summary, &payload, ttl_seconds, simulation.as_ref()).await {
            Ok(id) => id,
            Err(error) => {
                warn!(%error, "owner confirmation unavailable; retaining approver route");
                None
            }
        }
    } else { None };
    let requested = if let Some(id) = owner_approval { Ok(id) } else { match simulation {
        Some(sim) => {
            broker
                .request_with_simulation(agent_id, kind, &summary, payload, ttl_seconds, sim)
                .await
        }
        None => {
            broker
                .request(agent_id, kind, &summary, payload, ttl_seconds)
                .await
        }
    }};
    let approval_id = match requested {
        Ok(id) => id,
        Err(e) => {
            warn!(error = %e, "approval request failed — denying (fail-closed)");
            return InstallApprovalOutcome::Denied(
                subject.failed_message("審批系統無法建立審核請求"),
            );
        }
    };

    let pending_tool = match subject {
        ApprovalSubject::Install => Some("mcp_install"),
        ApprovalSubject::ToolCall(tool) if duduclaw_core::tool_effect::effect_of_builtin(tool)
            .is_some_and(|effect| effect != duduclaw_core::tool_effect::ToolEffect::Read) => Some(tool),
        _ => None,
    };
    if let Some(tool) = pending_tool { broker.record_tool_pending_state(agent_id, tool, &approval_id, "pending"); }
    let decision = broker.await_decision(&approval_id, poll).await;
    match &decision {
        Ok(ApprovalStatus::Approved) => { if let Some(tool) = pending_tool { broker.record_tool_pending_state(agent_id, tool, &approval_id, "completed"); } },
        Ok(ApprovalStatus::Denied | ApprovalStatus::Answered | ApprovalStatus::Invalidated | ApprovalStatus::Expired) =>
            { if let Some(tool) = pending_tool { broker.record_tool_pending_state(agent_id, tool, &approval_id, "cancelled"); } },
        _ => {},
    }
    match decision {
        Ok(ApprovalStatus::Approved) => match grant {
            None => InstallApprovalOutcome::Proceed,
            Some(g) => {
                use duduclaw_gateway::approval::action_grant::GrantRefusal;
                match consume_bound_approval(broker, &approval_id, g).await {
                    Ok(()) => InstallApprovalOutcome::Proceed,
                    Err(refusal) => {
                        warn!(approval = %approval_id, ?refusal, "bound approval not usable — denying (fail-closed)");
                        let what = match refusal {
                            GrantRefusal::Mismatch => "核准內容與這次呼叫不符",
                            GrantRefusal::AlreadyUsed | GrantRefusal::NotApproved => {
                                "這份核准已被使用或已失效"
                            }
                            GrantRefusal::Store(_) => "無法確認核准內容",
                        };
                        InstallApprovalOutcome::Denied(subject.failed_message(what))
                    }
                }
            }
        },
        Ok(ApprovalStatus::Denied) => {
            // Only ledger-attested owner edits may supply feedback. This is a
            // tool result, never a system prompt or authority to execute.
            let feedback = match broker.owner_edit_feedback(&approval_id).await {
                Ok(feedback) => feedback,
                Err(error) => {
                    warn!(%error, "owner edit feedback unavailable; retaining denial");
                    None
                }
            };
            InstallApprovalOutcome::Denied(feedback.unwrap_or_else(||
                subject.denied_message(&approval_id.to_string())))
        }
        Ok(ApprovalStatus::Answered | ApprovalStatus::Invalidated) => {
            InstallApprovalOutcome::Denied(subject.denied_message(&approval_id.to_string()))
        }
        Ok(ApprovalStatus::Expired) => {
            InstallApprovalOutcome::Denied(subject.expired_message(&approval_id.to_string()))
        }
        Ok(ApprovalStatus::Pending) => {
            InstallApprovalOutcome::Denied(subject.failed_message("審核狀態異常（仍為待審）"))
        }
        Err(e) => {
            warn!(error = %e, "await_decision failed — denying (fail-closed)");
            InstallApprovalOutcome::Denied(subject.failed_message("等待審核決定時發生錯誤"))
        }
    }
}

#[cfg(test)]
#[path = "approval_owner_tests.rs"]
mod owner_tests;

/// [`run_approval`] for an install (`mcp_install`, install wording). Split
/// out from [`gate_install_approval`] so tests can drive it with an
/// in-memory broker and a short TTL/poll. `pub(crate)`: see
/// [`InstallApprovalOutcome`]'s doc comment.
pub(crate) async fn run_install_approval(
    broker: &duduclaw_gateway::approval::ApprovalBroker,
    agent_id: &str,
    summary: &str,
    payload: Value,
    ttl_seconds: i64,
    poll: std::time::Duration,
) -> InstallApprovalOutcome {
    run_approval(
        broker,
        agent_id,
        ApprovalSubject::Install,
        summary,
        payload,
        ttl_seconds,
        poll,
        None,
    )
    .await
}

/// [`run_approval`] for one tool call (`mcp_call`, tool-call wording).
pub(crate) async fn run_tool_approval(
    broker: &duduclaw_gateway::approval::ApprovalBroker,
    agent_id: &str,
    tool_name: &str,
    summary: &str,
    payload: Value,
    ttl_seconds: i64,
    poll: std::time::Duration,
) -> InstallApprovalOutcome {
    run_approval(
        broker,
        agent_id,
        ApprovalSubject::ToolCall(tool_name),
        summary,
        payload,
        ttl_seconds,
        poll,
        None,
    )
    .await
}

/// Gate an install-class tool behind admin approval on the stdio path.
/// Returns [`InstallApprovalOutcome::Proceed`] when no gate applies (admin, or
/// tool not gated) or when a human approved; otherwise a fail-closed `Denied`.
pub(crate) async fn gate_install_approval(
    home_dir: &Path,
    agent_id: &str,
    tool_name: &str,
    summary: &str,
    payload: Value,
    caller_is_admin: bool,
) -> InstallApprovalOutcome {
    // W3-3b (a): `agent_id` is the CALLER. An `eph-*` role member's
    // `[capabilities] approval_required_tools` lives under
    // `agents/.ephemeral/<id>/agent.toml`; reading the plain registry path
    // found nothing and the gate silently opened (fail-OPEN) for every role
    // member.
    let agent_dir = caller_agent_dir(home_dir, agent_id);
    if !install_approval_required(&agent_dir, tool_name, caller_is_admin) {
        return InstallApprovalOutcome::Proceed;
    }

    // Open the on-disk broker only when a gate actually applies. Broker
    // unavailable ⇒ DENY (never fall through to install).
    let broker = match duduclaw_gateway::approval::ApprovalBroker::open(home_dir) {
        Ok(b) => b,
        Err(e) => {
            warn!(error = %e, "ApprovalBroker unavailable — denying install (fail-closed)");
            return InstallApprovalOutcome::Denied(
                "審批系統暫時無法使用，已拒絕安裝（fail-closed）。請稍後再試或由管理員手動安裝。"
                    .to_string(),
            );
        }
    };
    run_install_approval(
        &broker,
        agent_id,
        summary,
        payload,
        INSTALL_APPROVAL_TTL_SECONDS,
        INSTALL_APPROVAL_POLL,
    )
    .await
}

/// Dispatch-layer entry to the install / operator-required approval gate (WP5
/// elevation). Returns `Ok(())` to proceed or `Err(zh-TW message)` on a
/// fail-closed denial.
///
/// This is called once, at the shared `dispatch_tool_call` choke point, so that
/// `agent.toml [capabilities] approval_required_tools` is honoured for **every**
/// tool. Before the elevation the gate lived only inside `handle_skill_hub_install`,
/// so an operator who listed any *other* tool for approval was silently ignored
/// (fail-open). `skill_hub_install` is deliberately excluded here: it keeps its
/// own gate that fires **after** the security scan (so the approver sees the scan
/// result), and gating it at dispatch too would double-prompt and move approval
/// ahead of the scan. Delegates to the same fail-closed [`gate_install_approval`].
pub(crate) async fn gate_tool_approval_dispatch(
    home_dir: &Path,
    agent_id: &str,
    tool_name: &str,
    payload: Value,
) -> std::result::Result<(), String> {
    gate_tool_approval_dispatch_workflow(home_dir, agent_id, tool_name, payload, None).await
}

pub(crate) async fn gate_tool_approval_dispatch_workflow(
    home_dir: &Path,
    agent_id: &str,
    tool_name: &str,
    mut payload: Value,
    workflow: Option<&super::workflow_operation::WorkflowCall>,
) -> std::result::Result<(), String> {
    let egress_ask = payload.get("egress_guard").is_some();
    if tool_name == "skill_hub_install" && !egress_ask {
        // Keeps its own post-scan install gate (`handle_skill_hub_install`);
        // the action review (default off) only adds a refusal or a person's
        // approval in front of it.
        let agent_dir = caller_agent_dir(home_dir, agent_id);
        if run_action_review(home_dir, &agent_dir, agent_id, tool_name, &payload).await? {
            return approval_after_review(
                home_dir, &agent_dir, agent_id, tool_name, payload, workflow,
            )
            .await;
        }
        return Ok(());
    }
    // The eight `computer_*` tools are gated in the gateway, which owns the
    // session: `computer_use_sessions` runs `approval_required_tools` /
    // `irreversible_tools` / `maybe_irreversible_tools` (as always-required)
    // through the ApprovalBroker for every op, because the internal route can
    // be called without passing through this dispatcher. Gating here too
    // would ask the human twice.
    if matches!(tool_name,"meeting_transcribe"|"meeting_transcribe_status"|"meeting_transcribe_cancel"|"meeting_upload_link")
        || crate::mcp_dispatch::COMPUTER_USE_TOOLS.contains(&tool_name)
        || crate::mcp_dispatch::COMPUTER_WORKSPACE_TOOLS.contains(&tool_name)
    {
        return Ok(());
    }
    // W3-3b (a): caller-derived — `.ephemeral/` included (see
    // [`gate_install_approval`] for what the plain path used to miss).
    let agent_dir = caller_agent_dir(home_dir, agent_id);

    // ── P2b ActionGuard: three-value irreversibility gate ────────────────────
    // Workflow metadata is already host-built by the dispatcher and bound
    // into its prepare ticket; never mutate a local clone of that payload.
    if workflow.is_none() {
        let rules = duduclaw_core::agent_toml::load_action_rules(&agent_dir);
        let rule_matches = rules.approval_matches_for_call(
            tool_name,
            duduclaw_core::effect_of(tool_name),
            payload.get("arguments").unwrap_or(&Value::Null),
        );
        payload["action_rule_matches"] = serde_json::json!(rule_matches);
        if !rule_matches.is_empty() && !egress_ask {
            payload["reason"] = serde_json::json!("action_rule");
        }
    }
    // Stage 1 — static classification, take-the-stricter. `in_always` folds in
    // the legacy `approval_required_tools` + install-class gate
    // (`install_approval_required`) so pre-P2b configs behave **identically**;
    // `irreversible_tools` is the additive always-field, `maybe_irreversible_tools`
    // routes through the judge. caller_is_admin is `false` (F1: the internal MCP
    // principal always holds Admin, and this agent-autonomous path is exactly
    // what WP5 must gate).
    let odoo_mode = OdooApprovalMode::for_tool(home_dir, agent_id, tool_name);
    let args = payload.get("arguments").unwrap_or(&Value::Null);
    let high_risk = super::odoo_access::high_risk_action(tool_name, args).is_some();
    if high_risk_policy(tool_name, args, odoo_mode, None)
        == Some(duduclaw_odoo::module_policy::HighRiskActionPolicy::Deny)
    {
        return Err("The current Odoo policy denies this operation".into());
    }
    let forced_odoo = odoo_requires_approval(tool_name, &payload, odoo_mode);
    let (in_always, in_maybe) = static_gate_flags(&agent_dir, tool_name, &payload, odoo_mode);

    // ── P3-1 VeriOS situation five-classification ASK gate ───────────────────
    // OS ACTION tools (`os_open`, future L5b native desktop actions) route
    // through the situation classifier INSTEAD of the ActionGuard
    // maybe-irreversibility judge. The classifier makes exactly one utility LLM
    // call in the residual case (superseding the maybe-judge — no double LLM
    // call for `os_open`) and its outcome merges take-the-stricter with the
    // ActionGuard STATIC always-list via `in_always`. Grant-gating (§3.65) has
    // already run before this stage, so the two mechanisms are layered, not
    // parallel: grant = "may this agent use the tool this task-phase", ASK gate
    // = "is THIS invocation's situation safe to auto-run". See
    // `situation_classifier.rs` module docs.
    if duduclaw_gateway::situation_classifier::is_os_action_tool(tool_name) {
        return gate_os_situation_dispatch(
            home_dir, agent_id, &agent_dir, tool_name, payload, in_always,
        )
        .await;
    }

    // Non-OS maybe-irreversible tools stay on the ActionGuard judge path.

    use duduclaw_gateway::approval::{
        ActionGate, JudgeVerdict, SimulationNarrative, resolve_action_gate,
    };

    // Stage 2 — resolve. Consult the LLM judge only for a pure maybe-gate.
    // `narrative` carries the D1 simulation (only ever `Some` off the
    // ConsultJudge branch, and only when the judge actually produced one) —
    // it rides along to the approval request below so the human sees it.
    // `findings` (H21) carries the closed-enumeration evidence the judge was
    // actually shown — audited regardless of verdict/error so the trail
    // records exactly what the judge saw, not just what it decided.
    let (gate, audit_status, narrative, findings) =
        match resolve_action_gate(in_always, in_maybe, None) {
            ActionGate::Auto => (
                ActionGate::Auto,
                None,
                None::<SimulationNarrative>,
                Vec::new(),
            ),
            ActionGate::RequireApproval => (ActionGate::RequireApproval, None, None, Vec::new()),
            ActionGate::ConsultJudge => {
                let outcome = action_guard_judge(home_dir, &agent_dir, agent_id, tool_name, &payload).await;
                let resolved = resolve_action_gate(false, true, Some(outcome.verdict));
                let status = match (outcome.verdict, outcome.errored) {
                    (JudgeVerdict::Safe, _) => "auto_ok",
                    (JudgeVerdict::Risky, true) => "judge_error",
                    (JudgeVerdict::Risky, false) => "escalated",
                };
                let narrative = (!outcome.narrative.is_empty()).then_some(outcome.narrative);
                (resolved, Some(status), narrative, outcome.findings)
            }
        };

    // Audit the ActionGuard verdict into the existing tool_calls.jsonl trail
    // (only when the maybe-judge actually ran). `success` marks whether the
    // call was auto-passed; an escalation / judge error is NOT a pass.
    if let Some(status) = audit_status {
        let mut extras = vec![("action_guard", Value::String(status.to_string()))];
        if let Some(n) = &narrative {
            extras.push(("action_guard_simulation", n.to_json()));
        }
        // H21: record the exact closed-enumeration finding set the judge
        // prompt was built from — never the raw args (those never reached
        // the judge in the first place).
        extras.push((
            "action_guard_findings",
            Value::Array(
                findings
                    .iter()
                    .map(|f| Value::String(f.token().to_string()))
                    .collect(),
            ),
        ));
        duduclaw_security::audit::append_tool_call_with_extras(
            home_dir,
            agent_id,
            tool_name,
            &format!("ActionGuard judge → {status}"),
            matches!(gate, ActionGate::Auto),
            &extras,
        );
    }

    // ── P3 action review (2026-10, `[action_review] mode`, default off) ──
    // Only for a call every static gate resolved to auto-run AND whose
    // effect class is side-effecting. Structured input only (tool, effect,
    // argument keys, closed ActionGuard findings, CONTRACT.toml `must_not`);
    // argument values never reach the reviewer. Shadow records and never
    // changes the outcome; enforce refuses on `block` and asks a person on
    // `ask` or when no verdict came back (fail closed).
    let mut gate = gate;
    let mut asked_by_review = false;
    if gate == ActionGate::Auto
        && run_action_review(home_dir, &agent_dir, agent_id, tool_name, &payload).await?
    {
        gate = ActionGate::RequireApproval;
        asked_by_review = true;
    }

    match gate {
        ActionGate::Auto => Ok(()),
        ActionGate::RequireApproval => {
            if high_risk && (workflow.is_some() || payload["odoo_reviewed_state"].as_str().is_none()) {
                return Err("A verified Odoo review snapshot is required before approval".into());
            }
            if let Some(workflow) = workflow {
                let reason = if egress_ask {
                    "egress_guard"
                } else if asked_by_review {
                    "action_review_require_approval"
                } else {
                    "action_guard_require_approval"
                };
                workflow.require_human(reason, &payload).await?;
                if forced_odoo && !workflow.is_prepare() {
                    record_odoo_approval(&duduclaw_gateway::approval::action_grant::ActionGrant::build(
                        agent_id, tool_name, &payload));
                }
                return Ok(());
            }
            // The legacy path (approval_required_tools / install-class) keeps its
            // own summary via `install_approval_required`; but an
            // irreversible-only or judge-escalated tool is NOT covered by that
            // predicate, so run the fail-closed broker directly here with an
            // ActionGuard-flavored summary. `run_install_approval` performs the
            // request→block without re-checking membership.
            //
            // D1: when the judge produced a simulation narrative, fold its
            // full text into the human-facing summary ("模擬結果直接作為審批
            // 說明") and stamp it structurally on the approval row
            // (`request_with_simulation`) so the D2 channel push can render
            // the "若核准，接下來預計" forward-trajectory line.
            let mut summary = if egress_ask {
                super::recipient_gate::approval_summary(tool_name, &payload)
            } else if asked_by_review {
                format!(
                    "工具「{tool_name}」的呼叫經動作審查（[action_review] enforce）要求人工確認，需經管理員核可後才能執行"
                )
            } else {
                format!(
                    "工具「{tool_name}」判定為不可逆／高風險，需經管理員核可後才能執行（ActionGuard 不可逆性審批閘）"
                )
            };
            if let Some(n) = &narrative {
                let rendered = n.render();
                if !rendered.is_empty() {
                    summary.push_str("\n\n模擬結果：\n");
                    summary.push_str(&rendered);
                }
            }
            let subject = ApprovalSubject::for_tool(tool_name);
            let broker = match duduclaw_gateway::approval::ApprovalBroker::open(home_dir) {
                Ok(b) => b,
                Err(e) => {
                    warn!(error = %e, "ApprovalBroker unavailable — denying tool call (fail-closed)");
                    return Err(subject.broker_unavailable_message());
                }
            };
            // P7: a send / purchase call, or one an `action_rules` `ask`
            // routed here, gets a single-use approval bound to its exact
            // arguments.
            let ask_rule = crate::mcp_dispatch::action_rule_verdict_for_call(
                &duduclaw_core::agent_toml::load_action_rules(&agent_dir),
                tool_name,
                payload.get("arguments").unwrap_or(&Value::Null),
            )
            .is_some_and(|v| v >= duduclaw_core::ActionVerdict::Ask);
            if ask_rule && !egress_ask {
                payload["reason"] = serde_json::json!("action_rule");
            }
            let grant =
                (high_risk || odoo_requires_approval(tool_name, &payload, odoo_mode)
                    || duduclaw_gateway::approval::action_grant::binding_applies_for_request(tool_name, ask_rule, egress_ask))
                    .then(|| {
                        duduclaw_gateway::approval::action_grant::ActionGrant::build(
                            agent_id, tool_name, &payload,
                        )
                    });
            let outcome = run_approval_bound(
                &broker,
                agent_id,
                subject,
                &summary,
                payload,
                INSTALL_APPROVAL_TTL_SECONDS,
                INSTALL_APPROVAL_POLL,
                narrative.as_ref().map(|n| n.to_json()),
                grant.as_ref(),
            )
            .await;
            match outcome {
                InstallApprovalOutcome::Proceed => Ok(()),
                InstallApprovalOutcome::Denied(msg) => Err(msg),
            }
        }
        // Resolved to a concrete gate above; ConsultJudge cannot reach here.
        ActionGate::ConsultJudge => Ok(()),
    }
}

/// P3 action review (`[action_review] mode`, default off) for one call every
/// other gate let run. `Ok(false)`: run (also `off`, `shadow`, a read/draft
/// tool, or `allow` under `enforce`); `Ok(true)`: a person must approve
/// first (`ask`, or no verdict under `enforce` — fail closed); `Err`: the
/// call is refused (`block` under `enforce`). Every review writes one
/// `tool_calls.jsonl` row. Structured input only (tool, effect, argument
/// keys, closed ActionGuard findings, `CONTRACT.toml` `must_not`); argument
/// values never reach the reviewer.
pub(crate) async fn run_action_review(
    home_dir: &Path,
    agent_dir: &Path,
    agent_id: &str,
    tool_name: &str,
    payload: &Value,
) -> std::result::Result<bool, String> {
    use duduclaw_gateway::action_review::{self, ActionReviewMode, ReviewOutcome};
    if !duduclaw_core::effect_of(tool_name).is_side_effecting() {
        return Ok(false);
    }
    let mode = ActionReviewMode::from_home(home_dir);
    if mode == ActionReviewMode::Off {
        return Ok(false);
    }
    let input = action_review::ReviewInput::build(tool_name, payload, agent_dir);
    let verdict = action_review::review(home_dir, agent_dir, &input).await;
    let result = action_review::outcome(mode, verdict);
    duduclaw_security::audit::append_tool_call_with_extras(
        home_dir,
        agent_id,
        tool_name,
        &format!(
            "action review ({}) → {}",
            mode.as_str(),
            action_review::audit_value(verdict)
        ),
        result == ReviewOutcome::Run,
        &[
            (
                "action_review",
                Value::String(action_review::audit_value(verdict).to_string()),
            ),
            (
                "action_review_mode",
                Value::String(mode.as_str().to_string()),
            ),
        ],
    );
    match result {
        ReviewOutcome::Run => Ok(false),
        ReviewOutcome::Refuse => Err(format!(
            "工具「{tool_name}」的呼叫經動作審查（[action_review] enforce）判定會越過此員工的界線，已拒絕執行。"
        )),
        ReviewOutcome::AskPerson => Ok(true),
    }
}

/// A person's approval for a call the action review sent to them (`ask` or
/// no verdict under `enforce`), outside the main ActionGuard path. Bound to
/// the exact call (P7) when [`binding_applies`] says so.
///
/// [`binding_applies`]: duduclaw_gateway::approval::action_grant::binding_applies
async fn approval_after_review(
    home_dir: &Path,
    agent_dir: &Path,
    agent_id: &str,
    tool_name: &str,
    payload: Value,
    workflow: Option<&super::workflow_operation::WorkflowCall>,
) -> std::result::Result<(), String> {
    if let Some(workflow) = workflow {
        return workflow
            .require_human("action_review_require_approval", &payload)
            .await;
    }
    let subject = ApprovalSubject::for_tool(tool_name);
    let broker = match duduclaw_gateway::approval::ApprovalBroker::open(home_dir) {
        Ok(b) => b,
        Err(e) => {
            warn!(error = %e, "ApprovalBroker unavailable — denying tool call (fail-closed)");
            return Err(subject.broker_unavailable_message());
        }
    };
    let ask_rule = crate::mcp_dispatch::action_rule_verdict_for_call(
        &duduclaw_core::agent_toml::load_action_rules(agent_dir),
        tool_name,
        payload.get("arguments").unwrap_or(&Value::Null),
    )
    .is_some_and(|v| v >= duduclaw_core::ActionVerdict::Ask);
    let grant = duduclaw_gateway::approval::action_grant::binding_applies(tool_name, ask_rule)
        .then(|| {
            duduclaw_gateway::approval::action_grant::ActionGrant::build(
                agent_id, tool_name, &payload,
            )
        });
    let summary = format!(
        "工具「{tool_name}」的呼叫經動作審查（[action_review] enforce）要求人工確認，需經管理員核可後才能執行"
    );
    match run_approval_bound(
        &broker,
        agent_id,
        subject,
        &summary,
        payload,
        INSTALL_APPROVAL_TTL_SECONDS,
        INSTALL_APPROVAL_POLL,
        None,
        grant.as_ref(),
    )
    .await
    {
        InstallApprovalOutcome::Proceed => Ok(()),
        InstallApprovalOutcome::Denied(msg) => Err(msg),
    }
}

/// P3-1: the OS-action situation ASK gate (VeriOS five-classification). Called
/// from [`gate_tool_approval_dispatch`] for OS action tools instead of the
/// ActionGuard maybe-judge. Classifies the call (deterministic Layer 1 → one
/// utility LLM call in the residual case, fail-closed to `anomaly`), audits the
/// classification, then maps the class → decision merged take-the-stricter with
/// the ActionGuard static always-list (`force_approval`):
///
/// - `normal`      → `Ok(())` (proceed; a forced approval still upgrades this).
/// - `anomaly` / `sensitive` → ApprovalBroker human approval (TTL-expiry = DENY).
/// - `missing_info` / `user_choice` → `Err(追問)` — the action does NOT run; the
///   zh-TW message returns to the agent so its LLM can supply the missing target
///   / disambiguate.
///
/// Returns `Ok(())` to proceed or `Err(zh-TW message)` on a fail-closed denial /
/// ask. Fully fail-closed: an unavailable broker denies.
pub(crate) async fn gate_os_situation_dispatch(
    home_dir: &Path,
    agent_id: &str,
    agent_dir: &Path,
    tool_name: &str,
    payload: Value,
    force_approval: bool,
) -> std::result::Result<(), String> {
    use duduclaw_gateway::situation_classifier as sc;

    let args = payload.get("arguments").cloned().unwrap_or(Value::Null);

    // Two-layer classification (deterministic → residual utility LLM call).
    let cr = sc::classify_os_action(home_dir, agent_dir, tool_name, &args).await;
    let decision = sc::merge_with_force_approval(sc::decision_for(cr.class), force_approval);

    // Audit EVERY classification (VeriOS: the label is the auditable decision).
    duduclaw_security::audit::append_tool_call_with_extras(
        home_dir,
        agent_id,
        tool_name,
        &format!(
            "situation gate → {} ({}) ⇒ {}",
            cr.class.as_str(),
            cr.source.as_str(),
            decision.kind_str()
        ),
        matches!(decision, sc::SituationDecision::Proceed),
        &[
            (
                "situation_class",
                Value::String(cr.class.as_str().to_string()),
            ),
            (
                "situation_source",
                Value::String(cr.source.as_str().to_string()),
            ),
            (
                "situation_decision",
                Value::String(decision.kind_str().to_string()),
            ),
            ("force_approval", Value::Bool(force_approval)),
        ],
    );

    // P3: a call the situation gate lets run still passes the action review
    // (default off); `ask` / no verdict under `enforce` sends it to a person.
    let (decision, asked_by_review) = match decision {
        sc::SituationDecision::Proceed => {
            if run_action_review(home_dir, agent_dir, agent_id, tool_name, &payload).await? {
                (sc::SituationDecision::RequireApproval, true)
            } else {
                (sc::SituationDecision::Proceed, false)
            }
        }
        other => (other, false),
    };

    match decision {
        sc::SituationDecision::Proceed => Ok(()),
        sc::SituationDecision::Ask(msg) => Err(msg),
        sc::SituationDecision::RequireApproval => {
            let summary = if asked_by_review {
                format!(
                    "工具「{tool_name}」的呼叫經動作審查（[action_review] enforce）要求人工確認，需經管理員核可後才能執行"
                )
            } else {
                format!(
                    "工具「{tool_name}」情境判定為「{}」，需經管理員核可後才能執行（VeriOS 情境分類 ASK 閘）",
                    cr.class.as_str()
                )
            };
            let subject = ApprovalSubject::for_tool(tool_name);
            let broker = match duduclaw_gateway::approval::ApprovalBroker::open(home_dir) {
                Ok(b) => b,
                Err(e) => {
                    warn!(error = %e, "ApprovalBroker unavailable — denying OS action (fail-closed)");
                    return Err(subject.broker_unavailable_message());
                }
            };
            // P7: an OS action approval covers exactly this call
            // (employee, tool, canonical arguments) and is used once.
            let grant = duduclaw_gateway::approval::action_grant::ActionGrant::build(
                agent_id, tool_name, &payload,
            );
            match run_approval_bound(
                &broker,
                agent_id,
                subject,
                &summary,
                payload,
                sc::SITUATION_APPROVAL_TTL_SECS,
                INSTALL_APPROVAL_POLL,
                None,
                Some(&grant),
            )
            .await
            {
                InstallApprovalOutcome::Proceed => Ok(()),
                InstallApprovalOutcome::Denied(msg) => Err(msg),
            }
        }
    }
}

// ── WP3: capability_request MCP tool (task-scoped grants, PORTICO) ──────────

/// TTL (seconds) the human approval behind `capability_request` waits for a
/// decision. Expiry counts as a denial (ApprovalBroker fail-closed).
pub(crate) const CAPABILITY_REQUEST_APPROVAL_TTL_SECS: i64 = 300;
/// Poll interval while blocking on that approval.
pub(crate) const CAPABILITY_REQUEST_APPROVAL_POLL: std::time::Duration =
    std::time::Duration::from_secs(2);
/// Max chars of the (agent-authored) reason persisted / surfaced to the human
/// approver. CJK-safe via `truncate_chars` — never a raw byte slice.
pub(crate) const CAPABILITY_REQUEST_REASON_MAX_CHARS: usize = 300;

/// `capability_request { tool, reason, task_id? }` — an agent asks for a
/// task-scoped grant for a tool listed in its `scoped_tools`. Files a human
/// approval via the [`ApprovalBroker`](duduclaw_gateway::approval::ApprovalBroker)
/// and, once approved, mints a grant in the
/// [`CapabilityGrantStore`](duduclaw_gateway::capability_grants::CapabilityGrantStore).
///
/// Scope: relies on the `tool_requires_scope` Admin fall-through (unlisted
/// tools default to Admin, which the internal MCP principal always holds and no
/// external client can reach — fail-closed by construction), so no scope-table
/// entry is required.
///
/// Fail-closed throughout: a broker/store that will not open, a denied/expired
/// approval, or a grant-write failure all return an error result and mint no
/// grant.
pub(crate) async fn handle_capability_request(
    args: &Value,
    home_dir: &Path,
    agent_id: &str,
) -> Value {
    use duduclaw_gateway::approval::{ApprovalBroker, ApprovalStatus};
    use duduclaw_gateway::capability_grants::{self, CapabilityGrantStore, GRANTED_BY_REQUEST};

    let tool = args
        .get("tool")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let reason = args
        .get("reason")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let task_id: Option<String> = args
        .get("task_id")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if tool.is_empty() {
        return tool_error("capability_request 需要 tool 參數（要申請授權的工具名稱）");
    }
    if reason.is_empty() {
        return tool_error("capability_request 需要 reason 參數（向人工說明用途）");
    }
    if !capability_grants::standing_grant_allowed(tool) {
        return tool_error("購買與刪除工具不能申請常駐授權，請逐次取得核准或由動作規則允許。");
    }

    // The tool must actually be listed in scoped_tools — otherwise a grant is
    // meaningless (the tool is either freely allowed or hard-denied elsewhere).
    // W3-3b (a): caller-derived, `.ephemeral/` included.
    let agent_dir = caller_agent_dir(home_dir, agent_id);
    let scoped = capability_grants::scoped_tools(&agent_dir);
    if !capability_grants::set_contains_tool(&scoped, tool) {
        return tool_error(&format!(
            "工具「{tool}」不在此代理的 scoped_tools 清單，無需（也無法）申請階段性授權。"
        ));
    }

    // Open the broker + grant store; either unavailable ⇒ fail-closed deny.
    let broker = match ApprovalBroker::open(home_dir) {
        Ok(b) => b,
        Err(e) => {
            warn!(error = %e, "capability_request: ApprovalBroker unavailable — denying (fail-closed)");
            return tool_error("審批系統暫時無法使用，已拒絕授權申請（fail-closed）。");
        }
    };
    let store = match CapabilityGrantStore::open(home_dir) {
        Ok(s) => s,
        Err(e) => {
            warn!(error = %e, "capability_request: grant store unavailable — denying (fail-closed)");
            return tool_error("授權存放區暫時無法使用，已拒絕授權申請（fail-closed）。");
        }
    };

    let reason_trunc = duduclaw_core::truncate_chars(reason, CAPABILITY_REQUEST_REASON_MAX_CHARS);
    let summary = format!("代理 {agent_id} 申請階段性工具授權：{tool}（{reason_trunc}）");
    let payload = serde_json::json!({
        "tool": tool,
        "reason": reason_trunc,
        "task_id": task_id,
    });

    let approval_id = match broker
        .request(
            agent_id,
            "capability_grant",
            &summary,
            payload,
            CAPABILITY_REQUEST_APPROVAL_TTL_SECS,
        )
        .await
    {
        Ok(id) => id,
        Err(e) => {
            warn!(error = %e, "capability_request: approval request failed — denying (fail-closed)");
            return tool_error("無法建立授權審核請求，已拒絕（fail-closed）。");
        }
    };

    match broker
        .await_decision(&approval_id, CAPABILITY_REQUEST_APPROVAL_POLL)
        .await
    {
        Ok(ApprovalStatus::Approved) => {
            let ttl = capability_grants::grant_ttl_secs(&agent_dir);
            match store
                .grant(agent_id, task_id.as_deref(), tool, GRANTED_BY_REQUEST, ttl)
                .await
            {
                Ok(grant_id) => {
                    duduclaw_security::audit::append_tool_call_with_extras(
                        home_dir,
                        agent_id,
                        "capability_request",
                        &format!("grant {tool}"),
                        true,
                        &[
                            ("grant_id", Value::String(grant_id.clone())),
                            ("granted_tool", Value::String(tool.to_string())),
                            (
                                "task_id",
                                task_id
                                    .as_deref()
                                    .map(|t| Value::String(t.to_string()))
                                    .unwrap_or(Value::Null),
                            ),
                            ("granted_by", Value::String(GRANTED_BY_REQUEST.to_string())),
                        ],
                    );
                    tool_text(&format!(
                        "已核准：工具「{tool}」授權 {ttl} 秒（授權編號 {grant_id}）。\
                         任務階段結束或逾時後自動撤銷。"
                    ))
                }
                Err(e) => {
                    warn!(error = %e, "capability_request: grant write failed after approval");
                    tool_error(&format!(
                        "授權雖經核准，但寫入失敗，已拒絕使用（fail-closed）：{e}"
                    ))
                }
            }
        }
        Ok(ApprovalStatus::Denied | ApprovalStatus::Answered | ApprovalStatus::Invalidated) => {
            duduclaw_security::audit::append_tool_call_with_extras(
                home_dir,
                agent_id,
                "capability_request",
                &format!("deny {tool}"),
                false,
                &[("granted_tool", Value::String(tool.to_string()))],
            );
            tool_error(&format!("授權申請已被拒絕（審核編號 {approval_id}）。"))
        }
        Ok(ApprovalStatus::Expired) => tool_error(&format!(
            "授權申請逾時未核可，已自動拒絕（fail-closed，審核編號 {approval_id}）。"
        )),
        Ok(ApprovalStatus::Pending) => {
            tool_error("審核狀態異常（仍為待審），已拒絕授權申請（fail-closed）。")
        }
        Err(e) => {
            warn!(error = %e, "capability_request: await_decision failed — denying (fail-closed)");
            tool_error("等待授權決定時發生錯誤，已拒絕（fail-closed）。")
        }
    }
}

#[cfg(test)]
#[tokio::test]
async fn capability_request_refuses_purchase_and_delete_without_an_approval() {
    let home = tempfile::tempdir().unwrap();
    for tool in ["odoo_sale_confirm", "agent_remove", "MCP__DUDUCLAW__DELETE_CRON_TASK"] {
        let response = handle_capability_request(
            &serde_json::json!({"tool": tool, "reason": "test"}), home.path(), "alice",
        ).await;
        assert_eq!(response["isError"], true, "{tool}");
        assert!(response.to_string().contains("不能申請常駐授權"));
    }
    assert!(!duduclaw_core::private_sqlite::approvals_db_path(home.path()).exists());
}

#[cfg(test)]
#[tokio::test]
async fn google_account_payload_alone_never_mints_a_host_approval_annotation() {
    let home = tempfile::tempdir().unwrap();
    let broker = duduclaw_gateway::approval::ApprovalBroker::open(home.path()).unwrap();
    let outcome=run_approval_bound(&broker,"unit-agent",ApprovalSubject::ToolCall("gmail_read"),"unit",serde_json::json!({"name":"gmail_read","arguments":{},"host_google_account":{"selected_google_account":"forged@unit.test"}}),30,std::time::Duration::from_millis(1),None,None).await;
    assert!(matches!(outcome, InstallApprovalOutcome::Denied(_)));
    assert!(broker.list_pending(None).await.unwrap().is_empty());
}

#[cfg(test)]
#[test]
fn home_account_card_never_invents_a_google_subject_or_personal_owner() {
    let account: duduclaw_core::google_identity::GoogleAccountApproval=serde_json::from_value(serde_json::json!({"selected_identity":"home_oauth_fallback","selected_google_account":"","selected_credential_owner":"","selected_person_login":"","requester_kind":"unknown","configured_home_fallback":true,"home_fallback_authorized":true,"account_binding_digest":"a".repeat(64),"home_connection":{"credential_id":uuid::Uuid::new_v4().to_string(),"logical_epoch":1,"source_generation":uuid::Uuid::new_v4().to_string(),"original_selector":"owner","original_unavailable":"not_connected"}})).unwrap();
    let card = google_account_card(&account).unwrap();
    assert!(card.contains("未驗證"));
    assert!(card.contains("公司共用"));
    assert!(!card.contains("連線擁有者"));
    assert!(!card.contains("選用個人"));
}

/// Mandatory RM-194 approval, independent of action_rules and delegation policy.
/// Only canonical source names enter this payload; never connection details.
pub(crate) async fn approve_db_source_grant(
    home: &Path, caller: &str, target: &str, sources: &[String],
) -> std::result::Result<(String, String), String> {
    use duduclaw_gateway::approval::{ApprovalBroker, ApprovalStatus, action_grant::{ActionGrant, verify_and_consume}};
    const REFUSED: &str = "管理員未核准，資料庫授權沒有變更。";
    let broker = ApprovalBroker::open(home).map_err(|_| REFUSED.to_string())?;
    let mut payload = serde_json::json!({
        "name":"agent_update", "arguments":{"agent_id":target, "db_sources":sources},
        "pending_message":"新增資料庫授權需要管理員在儀表板核准；已送出核准單。"
    });
    let grant = ActionGrant::build(caller, "agent_update", &payload);
    payload["action_grant"] = grant.to_json();
    let summary = format!("AI 員工要求授權資料庫來源\n目標員工：{target}\n提出要求的員工：{caller}\n來源：{}", sources.join("、"));
    let id = broker.request(caller, "db_source_grant", &summary, payload, INSTALL_APPROVAL_TTL_SECONDS)
        .await.map_err(|_| REFUSED.to_string())?;
    broker.record_tool_pending_state(caller, "agent_update", &id, "pending");
    tracing::info!(approval_id = %id, "新增資料庫授權需要管理員在儀表板核准；已送出核准單。");
    let decision = broker.await_decision(&id, INSTALL_APPROVAL_POLL).await;
    if !matches!(decision, Ok(ApprovalStatus::Approved)) {
        broker.record_tool_pending_state(caller, "agent_update", &id, "cancelled");
        return Err(REFUSED.into());
    }
    let rec = broker.get(&id).await.map_err(|_| REFUSED.to_string())?
        .ok_or_else(|| REFUSED.to_string())?;
    let user = rec.decided_by.as_deref().and_then(|by| by.strip_prefix("dashboard:"))
        .filter(|user| !user.is_empty()).ok_or_else(|| REFUSED.to_string())?.to_string();
    verify_and_consume(&broker, &id, &grant).await.map_err(|_| REFUSED.to_string())?;
    broker.record_tool_pending_state(caller, "agent_update", &id, "completed");
    Ok((id.to_string(), user))
}
