//! P7 (2026-10-08) — single-use, payload-bound approvals for employee tool
//! calls (`ActionGrant`).
//!
//! The operator command-line gate binds an approval to action + target +
//! request digest and consumes it once. This module applies the same idea to
//! one employee tool call that a person must approve:
//!
//! * the request stores a binding (`payload.action_grant`): employee, tool,
//!   effect class, a SHA-256 digest over `(agent, tool, canonical arguments)`
//!   and a short human-readable summary built from argument keys and safe
//!   scalar values (secret-looking keys and values masked with the same
//!   helpers `tool_calls.jsonl` uses; nested values shown only as counts);
//! * on approval the stored binding must match the call that is about to
//!   run (same employee, tool and digest), and the approval is consumed
//!   (`approved → invalidated`, reason `consumed:action_grant:<uuid>`) before
//!   the call proceeds. A second use, a changed row or a lost claim refuses.
//!
//! Which calls are bound ([`binding_applies`]): tools whose effect class is
//! `send`, `publish`, `purchase` or `delete`, and every call that reached human approval because
//! an `[capabilities] action_rules` rule said `ask`. Everything else keeps
//! the previous behaviour (a fresh request per call, not consumed).

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::{ApprovalBroker, ApprovalId, ApprovalStatus};

/// Payload key the binding is stored under.
pub const ACTION_GRANT_KEY: &str = "action_grant";
/// Audit / invalidation reason prefix of a consumed grant.
pub const CONSUMED_PREFIX: &str = "consumed:action_grant:";

const MAX_SUMMARY_KEYS: usize = 8;
const MAX_VALUE_CHARS: usize = 60;
const MAX_KEY_CHARS: usize = 40;

/// The binding one approval covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionGrant {
    pub agent_id: String,
    pub tool: String,
    pub effect: duduclaw_core::ToolEffect,
    pub args_digest: String,
    /// `key = value` lines, already masked and capped.
    pub args_summary: Vec<String>,
}

/// Whether a call that needs a person's approval must carry a binding.
pub fn binding_applies(tool: &str, routed_by_action_rule_ask: bool) -> bool {
    use duduclaw_core::ToolEffect;
    duduclaw_redaction::egress::USER_SUPPLIED_RESTORE_TOOLS.contains(&tool)
        || routed_by_action_rule_ask
        || matches!(
            duduclaw_core::effect_of(tool),
            ToolEffect::Send | ToolEffect::Publish | ToolEffect::Purchase | ToolEffect::Delete
        )
}

/// Egress requests bind even tools ordinarily classified as read or draft.
pub fn binding_applies_for_request(
    tool: &str,
    routed_by_action_rule_ask: bool,
    routed_by_egress_guard: bool,
) -> bool {
    routed_by_egress_guard || binding_applies(tool, routed_by_action_rule_ask)
}

/// Canonical JSON: object keys sorted at every depth, no whitespace.
pub fn canonical_json(v: &Value) -> String {
    fn canon(v: &Value) -> Value {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                let mut out = Map::with_capacity(m.len());
                for k in keys {
                    out.insert(k.clone(), canon(&m[k]));
                }
                Value::Object(out)
            }
            Value::Array(a) => Value::Array(a.iter().map(canon).collect()),
            other => other.clone(),
        }
    }
    // `serde_json::Map` preserves insertion order only with the
    // `preserve_order` feature; without it the map is a BTreeMap and already
    // sorted. Either way the rebuilt value serializes in sorted order.
    canon(v).to_string()
}

/// Digest over `(agent, tool, canonical arguments)`.
pub fn args_digest(agent_id: &str, tool: &str, args: &Value) -> String {
    let body = serde_json::json!([agent_id, tool, canonical_json(args)]).to_string();
    hex::encode(Sha256::digest(body.as_bytes()))
}

fn key_shaped(k: &str) -> bool {
    !k.is_empty()
        && k.chars().count() <= MAX_KEY_CHARS
        && k.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn render_value(key: &str, v: &Value) -> String {
    // Key-based masking first (api_key, token, password, …).
    let mut probe = serde_json::json!({ key: v });
    duduclaw_redaction::token::mask_json_tokens_for_display(&mut probe);
    let masked = duduclaw_security::audit::mask_sensitive_json(&probe);
    let v = masked.get(key).unwrap_or(&Value::Null);
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => {
            let flat: String = s
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            let masked = duduclaw_security::audit::mask_sensitive_text(&flat);
            let n = masked.chars().count();
            let cut = duduclaw_core::truncate_chars(&masked, MAX_VALUE_CHARS);
            if n > MAX_VALUE_CHARS {
                format!("\"{cut}…\" ({n} chars)")
            } else {
                format!("\"{cut}\"")
            }
        }
        Value::Array(a) => format!("[{} items]", a.len()),
        Value::Object(o) => format!("{{{} fields}}", o.len()),
    }
}

/// Human-readable argument summary (never raw secrets; nested values as
/// counts; at most [`MAX_SUMMARY_KEYS`] lines plus a "+N more" line).
pub fn summarize_args(args: &Value) -> Vec<String> {
    let Some(obj) = args.as_object() else {
        return if args.is_null() {
            Vec::new()
        } else {
            vec!["(non-object arguments)".into()]
        };
    };
    let mut keys: Vec<&String> = obj.keys().collect();
    keys.sort();
    let mut out = Vec::new();
    let mut hidden = 0usize;
    for k in keys {
        if !key_shaped(k) || out.len() >= MAX_SUMMARY_KEYS {
            hidden += 1;
            continue;
        }
        out.push(format!("{k} = {}", render_value(k, &obj[k])));
    }
    if hidden > 0 {
        out.push(format!("(+{hidden} more)"));
    }
    out
}

impl ActionGrant {
    /// Build the binding for one call. `payload` is the MCP `tools/call`
    /// params (`{name, arguments}`); bare arguments are accepted too.
    pub fn build(agent_id: &str, tool: &str, payload: &Value) -> Self {
        let args = payload.get("arguments").unwrap_or(&Value::Null);
        Self {
            agent_id: agent_id.to_string(),
            tool: tool.to_string(),
            effect: duduclaw_core::tool_effect::effect_of_call(tool, args),
            args_digest: args_digest(agent_id, tool, args),
            args_summary: if duduclaw_redaction::egress::USER_SUPPLIED_RESTORE_TOOLS.contains(&tool) {
                vec![duduclaw_redaction::egress::argument_structure(args).to_string()]
            } else {
                summarize_args(args)
            },
        }
    }

    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "agent_id": self.agent_id,
            "tool": self.tool,
            "effect": self.effect.as_str(),
            "args_digest": self.args_digest,
            "args_summary": self.args_summary,
            "single_use": true,
        })
    }

    /// Card text: what exactly this approval covers.
    pub fn card_text(&self) -> String {
        let mut s = format!(
            "此核准只涵蓋這一次呼叫（用過即失效）：\n工具：{}（{} 類動作）\n",
            self.tool,
            self.effect.as_str()
        );
        if self.args_summary.is_empty() {
            s.push_str("參數：（無）");
        } else {
            s.push_str("參數：\n");
            for line in &self.args_summary {
                s.push_str("  ");
                s.push_str(line);
                s.push('\n');
            }
        }
        s.push_str(&format!("\n參數指紋：{}", duduclaw_core::truncate_chars(&self.args_digest, 16)));
        duduclaw_redaction::token::mask_tokens_for_display(&s)
    }

    /// Whether a stored binding is exactly this one.
    pub fn matches_stored(&self, stored: &Value) -> bool {
        stored.get("agent_id").and_then(Value::as_str) == Some(self.agent_id.as_str())
            && stored.get("tool").and_then(Value::as_str) == Some(self.tool.as_str())
            && stored.get("args_digest").and_then(Value::as_str) == Some(self.args_digest.as_str())
    }
}

/// Why an approved request could not be used for this call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantRefusal {
    /// The row is gone, unreadable, or not approved any more.
    NotApproved,
    /// The stored binding is missing or covers a different call.
    Mismatch,
    /// Someone else consumed it first (or it was used already).
    AlreadyUsed,
    Store(String),
}

/// Read the original message approval for review only. Sending still requires
/// the live transport gates and the normal atomic consumption transaction.
pub(crate) async fn message_approval_for_review(
    broker: &ApprovalBroker, id: &ApprovalId, grant: &ActionGrant,
    origin: Option<(&str, &str)>, requester: Option<&str>,
) -> Result<super::ApprovalRecord, GrantRefusal> {
    let mut conn = broker.store.conn.lock().await;
    let tx = conn.transaction().map_err(|e| GrantRefusal::Store(e.to_string()))?;
    let record = super::store::record_in_connection(&tx, id).map_err(GrantRefusal::Store)?
        .ok_or(GrantRefusal::NotApproved)?;
    if record.status != ApprovalStatus::Approved
        || !record.expires_at().is_some_and(|expiry| chrono::Utc::now() < expiry)
        || !record.decided_by.as_deref().is_some_and(|by| !by.is_empty())
    {
        return Err(GrantRefusal::NotApproved);
    }
    if grant.tool != "send_message" || record.action_kind != "mcp_call"
        || record.payload["name"] != "send_message" || record.agent_id != grant.agent_id
        || record.on_behalf_of.as_deref() != requester
        || !record.payload.get(ACTION_GRANT_KEY).is_some_and(|stored| grant.matches_stored(stored))
    {
        return Err(GrantRefusal::Mismatch);
    }
    if let Some(binding) = &record.binding {
        binding.validate(&record.payload).map_err(GrantRefusal::Store)?;
    }
    let (session, turn) = origin.unzip();
    let incarnation: Option<i64> = rusqlite::OptionalExtension::optional(tx.query_row(
        &format!(
            "SELECT employee_incarnation FROM approvals WHERE id=?1 AND {live_origin}
             AND ((?2 IS NULL AND origin_session_id IS NULL AND origin_turn_id IS NULL)
               OR (origin_session_id=?2 AND origin_turn_id=?3
                 AND EXISTS (SELECT 1 FROM approval_authorized_turn_origins o
                   WHERE o.approval_id=approvals.id AND o.session_id=?2 AND o.turn_id=?3
                   AND NOT EXISTS (SELECT 1 FROM cancelled_approval_turns c
                     WHERE c.session_id=o.session_id AND c.turn_id=o.turn_id))))",
            live_origin = super::turn_origin::LIVE_ORIGIN_SQL,
        ),
        rusqlite::params![id.as_str(), session, turn],
        |row| row.get(0),
    )).map_err(|e| GrantRefusal::Store(e.to_string()))?.ok_or(GrantRefusal::Mismatch)?;
    let home = broker.store.db_path.as_deref().and_then(duduclaw_core::private_sqlite::database_home);
    super::store::card_consumable(home, &record.agent_id, incarnation)
        .map_err(|(_, refusal)| GrantRefusal::Store(refusal))?;
    Ok(record)
}

/// Check that approval `id` covers exactly `grant`, then consume it once.
pub async fn verify_and_consume(
    broker: &ApprovalBroker,
    id: &ApprovalId,
    grant: &ActionGrant,
) -> Result<(), GrantRefusal> {
    consume(broker, id, grant, None, |_| Ok(())).await
}

/// Consume the exact reviewed Odoo request once, with the host snapshot bound.
pub async fn verify_and_consume_odoo_review(
    broker: &ApprovalBroker,
    id: &ApprovalId,
    grant: &ActionGrant,
    digest: &str,
) -> Result<(), GrantRefusal> {
    let rec = broker.get(id).await.map_err(GrantRefusal::Store)?.ok_or(GrantRefusal::NotApproved)?;
    if rec.payload["odoo_reviewed_state"].as_str() != Some(digest) {
        return Err(GrantRefusal::Mismatch);
    }
    consume(broker, id, grant, Some(&rec), |_| Ok(())).await
}

/// A routed ledger claim must retain the reviewed row and validate
/// the original turn in the existing one-use transaction.
pub(crate) async fn consume_routed_message(
    broker: &ApprovalBroker,
    reviewed: &super::ApprovalRecord,
    grant: &ActionGrant,
    check: impl FnOnce(&rusqlite::Transaction<'_>) -> rusqlite::Result<()>,
) -> Result<(), GrantRefusal> {
    if grant.tool != "send_message" {
        return Err(GrantRefusal::Mismatch);
    }
    consume(broker, &reviewed.id, grant, Some(reviewed), check).await
}

async fn consume(
    broker: &ApprovalBroker,
    id: &ApprovalId,
    grant: &ActionGrant,
    reviewed: Option<&super::ApprovalRecord>,
    check: impl FnOnce(&rusqlite::Transaction<'_>) -> rusqlite::Result<()>,
) -> Result<(), GrantRefusal> {
    let rec = broker
        .get(id)
        .await
        .map_err(GrantRefusal::Store)?
        .ok_or(GrantRefusal::NotApproved)?;
    if rec.status != ApprovalStatus::Approved {
        return Err(GrantRefusal::NotApproved);
    }
    if rec.agent_id != grant.agent_id {
        return Err(GrantRefusal::Mismatch);
    }
    let stored = rec
        .payload
        .get(ACTION_GRANT_KEY)
        .ok_or(GrantRefusal::Mismatch)?;
    if !grant.matches_stored(stored) {
        return Err(GrantRefusal::Mismatch);
    }
    let owner = rec.decided_by.as_deref().is_some_and(|by| by.split(':').next() == Some("owner"));
    let standing = super::standing_send::matcher::is_standing(&rec);
    let bound_mail = rec.payload["name"] == "mail_send" && rec.payload.get("egress_guard").is_some();
    // Bound mail and owner decisions retain the execution snapshot through the
    // single-use claim. The owner marker only selects these additional gates;
    // owner authority must still be accepted inside the transaction below.
    let consume_binding = (bound_mail || owner || standing)
        .then_some(rec.binding.as_ref()).flatten().filter(|binding|
            matches!(binding.run_origin_kind.as_str(), "ingress" | "scheduled") && binding.resume_handler == "live_only_v1");
    if let Some(binding) = consume_binding {
        broker.validate_task_snapshot(binding).await.map_err(GrantRefusal::Store)?;
    }
    let reason = format!("{CONSUMED_PREFIX}{}", uuid::Uuid::new_v4());
    let mut conn = broker.store.conn.lock().await;
    if let Some(binding) = consume_binding {
        broker.attach_tasks(&conn, binding).map_err(GrantRefusal::Store)?;
    }
    // Live-I/O authority is re-verified around the IMMEDIATE transaction.
    let tx = super::begin_live_write(&mut conn).map_err(GrantRefusal::Store)?;
    // Re-read after acquiring the write lock. No decision or binding field
    // from the preflight snapshot may authorize a row edited while waiting.
    let current = super::store::record_in_connection(&tx, id).map_err(GrantRefusal::Store)?
        .ok_or(GrantRefusal::NotApproved)?;
    if current.status != ApprovalStatus::Approved { return Err(GrantRefusal::AlreadyUsed); }
    if super::decision_digest(&current) != super::decision_digest(&rec)
        || current.payload != rec.payload || current.action_kind != rec.action_kind
        || current.on_behalf_of != rec.on_behalf_of || current.decided_by != rec.decided_by
        || current.decided_at != rec.decided_at {
        return Err(GrantRefusal::Mismatch);
    }
    if reviewed.is_some_and(|reviewed| {
        current.payload != reviewed.payload || current.agent_id != reviewed.agent_id
            || current.action_kind != reviewed.action_kind
            || current.on_behalf_of != reviewed.on_behalf_of
            || current.decided_by != reviewed.decided_by || current.decided_at != reviewed.decided_at
            || current.created_at != reviewed.created_at || current.ttl_seconds != reviewed.ttl_seconds
            || current.binding != reviewed.binding
    }) {
        return Err(GrantRefusal::Mismatch);
    }
    // An owner marker never falls through to legacy requester authority,
    // including for non-mail tools and malformed owner markers.
    let owner_accepted = owner && super::owner_confirm::accepts(&tx, &rec);
    if owner && !owner_accepted { return Err(GrantRefusal::Mismatch); }
    let standing_accepted = standing && super::standing_send::accepts(&tx, &current);
    if standing && !standing_accepted { return Err(GrantRefusal::Mismatch); }
    if crate::google_identity::member_card::is_member_card(&rec) {
        let home = broker.home_dir().ok_or(GrantRefusal::Mismatch)?;
        if !crate::google_identity::member_card::decided_by_member(&home, &tx, &rec) {
            return Err(GrantRefusal::Mismatch);
        }
    }
    if rec.action_kind == crate::admin_ai::card::ACTION_KIND {
        let home = broker.home_dir().ok_or(GrantRefusal::Mismatch)?;
        if !crate::admin_ai::decided_by_admin(&home, &rec, &tx) { return Err(GrantRefusal::Mismatch); }
    }
    if let Some(home) = broker.home_dir()
        && super::owner_confirm::category(&home, &rec) == Some(super::owner_confirm::Category::OdooAccounting)
    {
        let by = rec.decided_by.as_deref().ok_or(GrantRefusal::Mismatch)?;
        let chat = by.parse::<super::chat_admin::ledger::DecidedBy>().ok();
        let uid = if let Some(uid) = by.strip_prefix("dashboard:") { uid }
            else if let Some(chat) = &chat {
                if !super::chat_admin::ledger::accepts(&tx, &rec) { return Err(GrantRefusal::Mismatch); }
                chat.user_id()
            } else { return Err(GrantRefusal::Mismatch); };
        let principal = duduclaw_core::HumanPrincipal::user(uid).ok_or(GrantRefusal::Mismatch)?.to_string();
        let db = crate::decision_notify::open_user_db_read_only(&home)
            .map_err(GrantRefusal::Store)?.ok_or(GrantRefusal::Mismatch)?;
        let live = db.live_user_context(uid).map_err(GrantRefusal::Store)?.ok_or(GrantRefusal::Mismatch)?;
        if rec.on_behalf_of.as_deref() == Some(principal.as_str()) || live.must_change_password
            || duduclaw_auth::acl::require_role(&live, duduclaw_auth::UserRole::Manager).is_err()
            || !ActionGrant::build(&rec.agent_id, &grant.tool, &rec.payload).matches_stored(stored)
        {
            return Err(GrantRefusal::Mismatch);
        }
    }
    if rec.payload["drive_write_admin_confirmation"] == true {
        let home = broker.home_dir().ok_or(GrantRefusal::Mismatch)?;
        let by = rec.decided_by.as_deref().ok_or(GrantRefusal::Mismatch)?;
        let chat = by.parse::<super::chat_admin::ledger::DecidedBy>().ok();
        let uid = if let Some(uid) = by.strip_prefix("dashboard:") { uid }
            else if let Some(chat) = &chat {
                if !super::chat_admin::ledger::accepts(&tx, &rec) { return Err(GrantRefusal::Mismatch); }
                chat.user_id()
            } else { return Err(GrantRefusal::Mismatch); };
        let db = crate::decision_notify::open_user_db_read_only(&home)
            .map_err(GrantRefusal::Store)?.ok_or(GrantRefusal::Mismatch)?;
        let user = db.get_user(uid).map_err(GrantRefusal::Store)?.ok_or(GrantRefusal::Mismatch)?;
        let principal = duduclaw_core::HumanPrincipal::user(uid).ok_or(GrantRefusal::Mismatch)?.to_string();
        if rec.action_kind != "mcp_call" || rec.payload.get("egress_guard").is_none()
            || user.status != duduclaw_auth::UserStatus::Active || user.role != duduclaw_auth::UserRole::Admin
            || crate::on_behalf_of::self_approval::refuses(&home, rec.on_behalf_of.as_deref(), Some(&principal), true)
            || !ActionGrant::build(&rec.agent_id, &grant.tool, &rec.payload).matches_stored(stored) {
            return Err(GrantRefusal::Mismatch);
        }
    }
    if let Some(binding) = consume_binding {
        ApprovalBroker::check_task(&tx, binding).map_err(GrantRefusal::Store)?;
    }
    // The environment hash belongs to the tool's snapshot format. Google
    // member cards revalidate their own versions above; only mail uses this
    // policy/environment/host-file gate.
    if let Some(binding) = consume_binding.filter(|_| bound_mail) {
        let home = broker.home_dir().ok_or_else(|| GrantRefusal::Store("missing policy home".into()))?;
        binding.validate(&rec.payload).map_err(GrantRefusal::Store)?;
        binding.validate_host_files().map_err(GrantRefusal::Store)?;
        if super::policy_revision(&home, &rec.agent_id).map_err(GrantRefusal::Store)? != binding.policy_revision
            || super::mail_requester::environment_hash(&home, &rec.agent_id, &binding.run_id)
                .map_err(GrantRefusal::Store)? != binding.environment_hash {
            return Err(GrantRefusal::Store("policy changed; request a new approval".into()));
        }
        if bound_mail
            && !rec.decided_by.as_deref().is_some_and(|who| who.strip_prefix("dashboard:").is_some())
            && !super::chat_admin::ledger::accepts(&tx, &rec)
            && !owner_accepted
            && !standing_accepted
            && !(rec.decided_by.as_deref() == Some(format!("requester:{}:{}",
                binding.decision_context.channel, binding.decision_context.principal_id).as_str())
                && super::mail_requester::eligible(&home, &rec))
        {
            return Err(GrantRefusal::Store("mail requester authority changed".into()));
        }
    }
    if !rec.expires_at().is_some_and(|expiry| chrono::Utc::now() < expiry) {
        return Err(GrantRefusal::NotApproved);
    }
    // SR5 round 3 N1/N2: the card's employee incarnation, inside this
    // IMMEDIATE transaction (same rule as `consume_approved`). A card of
    // another incarnation, or a NULL card of a protected employee, is
    // invalidated and refused.
    let stored: Option<Option<i64>> = rusqlite::OptionalExtension::optional(tx.query_row(
        "SELECT employee_incarnation FROM approvals WHERE id=?1 AND status='approved'",
        rusqlite::params![id.as_str()], |row| row.get(0),
    )).map_err(|e| GrantRefusal::Store(e.to_string()))?;
    let Some(stored) = stored else { return Err(GrantRefusal::AlreadyUsed) };
    let home = broker.store.db_path.as_deref().and_then(duduclaw_core::private_sqlite::database_home);
    if let Err((reason, refusal)) = super::store::card_consumable(home, &rec.agent_id, stored) {
        tx.execute(
            "UPDATE approvals SET status='invalidated', invalidated_reason=?1 WHERE id=?2 AND status='approved'",
            rusqlite::params![reason, id.as_str()],
        ).map_err(|e| GrantRefusal::Store(e.to_string()))?;
        super::commit_live_write(tx).map_err(GrantRefusal::Store)?;
        return Err(GrantRefusal::Store(refusal));
    }
    // Bind consumption to the row just verified, including its deadline.
    // Check the deadline in the UPDATE too, after any SQLite lock wait.
    let consumed = tx.execute(
        &format!("UPDATE approvals SET status='invalidated', invalidated_reason=?1
         WHERE id=?2 AND status='approved' AND agent_id=?3
           AND payload=?4 AND created_at=?5 AND ttl_seconds=?6
           AND binding_json IS ?7 AND decided_by IS ?8 AND {live_origin}
           AND (binding_json IS NULL OR julianday(json_extract(binding_json,'$.expires_at')) > julianday('now'))
           AND julianday(created_at) + ttl_seconds / 86400.0 > julianday('now')",
            live_origin = super::turn_origin::LIVE_ORIGIN_SQL),
        rusqlite::params![reason, id.as_str(), rec.agent_id, rec.payload.to_string(), rec.created_at, rec.ttl_seconds,
            rec.binding.as_ref().map(|binding| serde_json::to_string(binding).expect("serializable binding")),
            rec.decided_by],
    ).map_err(|e| GrantRefusal::Store(e.to_string()))?;
    match consumed {
        1 => {
            check(&tx).map_err(|error| GrantRefusal::Store(error.to_string()))?;
            super::commit_live_write(tx).map_err(GrantRefusal::Store)
        }
        _ => Err(GrantRefusal::AlreadyUsed),
    }
}

#[cfg(test)]
mod action_grant_tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn vault_token_approval_stores_shape_and_binds_exact_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let broker = ApprovalBroker::open(dir.path()).unwrap();
        let token = "<REDACT:EMAIL:a3f9b2c10123abcd0123abcda3f9b2c1>";
        let args = json!({"query": token, "nested": [{"private_key_name": "private-value"}]});
        let payload = json!({"name": "db_query", "arguments": args});
        let grant = ActionGrant::build("alice", "db_query", &payload);
        assert!(binding_applies("db_query", false));
        assert_eq!(grant.args_summary, vec![duduclaw_redaction::egress::argument_structure(&args).to_string()]);
        assert!(!grant.card_text().contains("private-value"));
        assert!(!grant.card_text().contains(token));
        // Exercise both broker persistence paths, without trusting a supplied digest.
        for simulated in [false, true] {
            let id = if simulated {
                broker.request_with_simulation("alice", "mcp_call", token, payload.clone(), 300,
                    json!({"world_state_change":token})).await.unwrap()
            } else {
                broker.request("alice", "mcp_call", token, payload.clone(), 300).await.unwrap()
            };
            let stored = broker.get(&id).await.unwrap().unwrap();
            assert_eq!(stored.payload["arguments"], duduclaw_redaction::egress::argument_structure(&args));
            assert!(grant.matches_stored(&stored.payload[ACTION_GRANT_KEY]));
            let raw: String = broker.connection_for_tests().lock().await.query_row(
                "SELECT summary || payload || coalesce(simulation, '') FROM approvals WHERE id=?1",
                [id.as_str()], |r| r.get(0)).unwrap();
            assert!(!raw.contains(token));
            assert!(!raw.contains("private-value"));
            broker.decide(&id, true, "dashboard:test").await.unwrap();
            for changed in [json!({"query": "<REDACT:EMAIL:b3f9b2c10123abcd0123abcda3f9b2c1>",
                    "nested": [{"private_key_name": "private-value"}]}),
                json!({"query": token, "nested": [{"private_key_name": "changed"}]})] {
                let other = ActionGrant::build("alice", "db_query", &json!({"arguments": changed}));
                assert_eq!(verify_and_consume(&broker, &id, &other).await, Err(GrantRefusal::Mismatch));
            }
            assert_eq!(verify_and_consume(&broker, &id, &grant).await, Ok(()));
            assert_eq!(verify_and_consume(&broker, &id, &grant).await, Err(GrantRefusal::NotApproved));
        }
    }

    #[test]
    fn digest_is_canonical_and_payload_bound() {
        let a = json!({"to": "a@x", "amount": 3, "meta": {"b": 1, "a": 2}});
        let b = json!({"meta": {"a": 2, "b": 1}, "amount": 3, "to": "a@x"});
        assert_eq!(
            args_digest("e", "mail_send", &a),
            args_digest("e", "mail_send", &b)
        );
        assert_ne!(
            args_digest("e", "mail_send", &a),
            args_digest(
                "e",
                "mail_send",
                &json!({"to": "b@x", "amount": 3, "meta": {"a": 2, "b": 1}})
            )
        );
        assert_ne!(
            args_digest("e", "mail_send", &a),
            args_digest("f", "mail_send", &a)
        );
        assert_ne!(
            args_digest("e", "mail_send", &a),
            args_digest("e", "odoo_sale_confirm", &a)
        );
    }

    #[test]
    fn summary_masks_secrets_and_counts_nested_values() {
        let s = summarize_args(&json!({
            "to": "alice@example.com",
            "api_key": "sk-ant-abcdefghijklmnop",
            "note": "token sk-ant-zzzzzzzzzzzzzzzzzzzz inside",
            "lines": [1, 2, 3],
            "order": {"id": 7},
            "qty": 2,
            "bad key!": "x",
        }));
        let joined = s.join("\n");
        assert!(joined.contains("to = \"alice@example.com\""), "{joined}");
        assert!(joined.contains("api_key = \"***\""), "{joined}");
        assert!(!joined.contains("abcdefghijklmnop"), "{joined}");
        assert!(!joined.contains("zzzzzzzzzzzzzzzzzzzz"), "{joined}");
        assert!(joined.contains("lines = [3 items]"), "{joined}");
        assert!(joined.contains("order = {1 fields}"), "{joined}");
        assert!(joined.contains("qty = 2"), "{joined}");
        assert!(joined.contains("(+1 more)"), "{joined}");
    }

    #[test]
    fn sends_publications_purchases_rules_and_egress_requests_are_bound() {
        assert!(binding_applies("mail_send", false));
        assert!(binding_applies("calendar_delete_event", false));
        assert!(binding_applies("gmail_send_draft", false));
        assert!(binding_applies("wiki_share", false));
        assert!(binding_applies_for_request("web_extract", false, true));
        assert!(!binding_applies_for_request("web_extract", false, false));
        assert!(binding_applies("odoo_sale_confirm", false));
        assert!(!binding_applies("memory_search", false));
        assert!(binding_applies("memory_search", true));
    }

    #[tokio::test]
    async fn approved_but_expired_or_malformed_deadline_cannot_be_consumed() {
        let dir = tempfile::tempdir().unwrap();
        let broker = ApprovalBroker::open(dir.path()).unwrap();
        for created_at in ["2000-01-01T00:00:00Z", "not-a-date"] {
            let mut payload = json!({"arguments":{"url":"https://example.invalid/private"}});
            let grant = ActionGrant::build("alice", "web_extract", &payload);
            payload[ACTION_GRANT_KEY] = grant.to_json();
            let id = broker.request("alice", "mcp_call", "egress", payload, 60).await.unwrap();
            broker.decide(&id, true, "dashboard:test").await.unwrap();
            broker.store.conn.lock().await.execute(
                "UPDATE approvals SET created_at=?1 WHERE id=?2",
                rusqlite::params![created_at, id.as_str()],
            ).unwrap();
            assert_eq!(verify_and_consume(&broker, &id, &grant).await, Err(GrantRefusal::NotApproved));
        }
    }

    #[tokio::test]
    async fn an_approval_covers_exactly_one_matching_call() {
        let dir = tempfile::tempdir().unwrap();
        let broker = ApprovalBroker::open(dir.path()).unwrap();
        let payload = json!({"name": "mail_send", "arguments": {"to": "a@x", "body": "hi"}});
        let grant = ActionGrant::build("alice", "mail_send", &payload);
        let mut stored = payload.clone();
        stored[ACTION_GRANT_KEY] = grant.to_json();
        let id = broker
            .request("alice", "mcp_call", "s", stored, 60)
            .await
            .unwrap();
        // Pending ⇒ not usable.
        assert_eq!(
            verify_and_consume(&broker, &id, &grant).await,
            Err(GrantRefusal::NotApproved)
        );
        broker.decide(&id, true, "dashboard:test").await.unwrap();
        // A different payload does not match the stored binding.
        let other = ActionGrant::build(
            "alice",
            "mail_send",
            &json!({"arguments": {"to": "b@x", "body": "hi"}}),
        );
        assert_eq!(
            verify_and_consume(&broker, &id, &other).await,
            Err(GrantRefusal::Mismatch)
        );
        // The matching call consumes it; a second use is refused.
        assert_eq!(verify_and_consume(&broker, &id, &grant).await, Ok(()));
        assert_eq!(
            verify_and_consume(&broker, &id, &grant).await,
            Err(GrantRefusal::NotApproved)
        );
        let rec = broker.get(&id).await.unwrap().unwrap();
        assert_eq!(rec.status, ApprovalStatus::Invalidated);
    }
}

#[cfg(test)]
#[path = "action_grant_chat_admin_tests.rs"]
mod chat_admin_tests;

#[cfg(test)]
#[path = "action_grant_owner_tests.rs"]
mod owner_tests;

#[cfg(test)]
#[tokio::test]
async fn google_delete_grant_refuses_changed_version_account_and_replay() {
    use serde_json::json;
    let home = tempfile::tempdir().unwrap();
    let broker = ApprovalBroker::open(home.path()).unwrap();
    let mut payload = json!({"name":"calendar_delete_event","arguments":{
        "account":"sender@example.com","calendar":"primary","event_id":"e1","etag":"v1","operation":"calendar_delete_event"}});
    let grant = ActionGrant::build("alice", "calendar_delete_event", &payload);
    payload[ACTION_GRANT_KEY] = grant.to_json();
    let id = broker.request("alice", "mcp_call", "Delete snapshot", payload.clone(), 60).await.unwrap();
    broker.decide(&id, true, "dashboard:admin").await.unwrap();
    for (key, value) in [("etag", "v2"), ("account", "other@example.com")] {
        let mut changed = payload.clone();
        changed["arguments"][key] = json!(value);
        let changed = ActionGrant::build("alice", "calendar_delete_event", &changed);
        assert_eq!(verify_and_consume(&broker, &id, &changed).await, Err(GrantRefusal::Mismatch));
    }
    verify_and_consume(&broker, &id, &grant).await.unwrap();
    assert_eq!(verify_and_consume(&broker, &id, &grant).await, Err(GrantRefusal::NotApproved));
}
