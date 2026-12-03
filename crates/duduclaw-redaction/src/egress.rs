//! Tool egress policy — whitelist-only restoration with default deny.
//!
//! When the LLM emits a tool call whose arguments contain `<REDACT:...>`
//! tokens, we MUST decide:
//!
//! 1. **Restore** — the tool needs real values to function (send_email,
//!    odoo.write). Replace tokens with real values, then execute.
//! 2. **Passthrough** — the tool doesn't need real values (e.g. an
//!    internal `log_event` tool that should never see plaintext PII).
//! 3. **Deny** — the tool is external or otherwise untrusted; refuse to
//!    execute. This is the default for any tool not present in the
//!    whitelist.
//!
//! Hallucinated tokens (well-formed but not in vault) also trigger Deny,
//! to prevent the LLM from constructing a poisoned tool call that smuggles
//! arbitrary `<REDACT:...>` text through an authorised channel.

use std::collections::HashMap;

use serde_json::Value;

use crate::audit::{AuditEvent, AuditSink};
use crate::config::{RestoreArgsMode, RestoreForm, ToolEgressRule};
use crate::error::Result;
use crate::source::Caller;
use crate::token::Token;
use crate::vault::VaultStore;

/// Fixed native read-only query tools. Never accept aliases, prefixes or globs.
pub const USER_SUPPLIED_RESTORE_TOOLS: &[&str] = &[
    "db_select", "db_query", "odoo_search", "odoo_partner_search",
    "odoo_crm_leads", "odoo_sale_orders", "odoo_invoice_list",
];

pub fn is_real_conversation(session_id: Option<&str>) -> bool {
    session_id.is_some_and(|id| !id.trim().is_empty() && id != "mcp-session")
}

/// Outcome of an egress decision.
#[derive(Debug, Clone)]
pub enum EgressDecision {
    /// Tool may run. `args` has had its tokens replaced with real values.
    Allow {
        args: Value,
        tokens_restored: usize,
    },
    /// Tool may run with the original args (tokens left as placeholders).
    Passthrough(Value),
    /// Tool must not run.
    Deny {
        reason: String,
        tokens_seen: usize,
    },
}

/// Decides what to do with a tool call. Owns the rule table; the caller
/// owns the vault + audit sink.
pub struct EgressEvaluator {
    rules: HashMap<String, ToolEgressRule>,
}

impl EgressEvaluator {
    /// Build the evaluator from the resolved `tool_egress` table.
    ///
    /// This is the single construction point every config-load path goes
    /// through (`RedactionManager::open`, plus the dashboard's dry-compile),
    /// so a legacy-key alias fixed up here applies everywhere without a
    /// second copy of the logic.
    ///
    /// **Legacy alias**: the dashboard's Odoo egress preset (and older
    /// docs) wrote the key as `odoo.*` — a prefix-glob (see [`find_rule`])
    /// that never matches the built-in Odoo MCP tool names, which are all
    /// `odoo_search` / `odoo_partner_search` / … (underscore-joined, not
    /// dot-joined). An operator who enabled "需要時還原真實值" for Odoo in
    /// the dashboard therefore silently stayed on default-deny. External
    /// servers routed through `duduclaw mcp-proxy` are genuinely named
    /// `<server>.<tool>` (e.g. `crm_pg.*`), so this alias is intentionally
    /// scoped to the one legacy key — it must NOT generalise `.` → `_` for
    /// other keys.
    ///
    /// [`find_rule`]: Self::find_rule
    pub fn new(mut rules: HashMap<String, ToolEgressRule>) -> Self {
        if let Some(legacy) = rules.get("odoo.*").cloned()
            && !rules.contains_key("odoo_*")
        {
            tracing::warn!(
                "redaction: tool_egress key `odoo.*` never matched the built-in Odoo tools \
                 (`odoo_*`); treating it as `odoo_*` — please rename it"
            );
            rules.insert("odoo_*".to_string(), legacy);
        }
        Self { rules }
    }

    /// Locate the matching egress rule for a tool name. Exact match wins
    /// over wildcard; among wildcards the longest prefix wins.
    fn find_rule(&self, tool_name: &str) -> Option<&ToolEgressRule> {
        if let Some(r) = self.rules.get(tool_name) {
            return Some(r);
        }
        let mut best: Option<(&str, &ToolEgressRule)> = None;
        for (pattern, rule) in &self.rules {
            // This mode is exact-only even if config validation was bypassed.
            if rule.restore_args == RestoreArgsMode::UserSupplied { continue; }
            if let Some(prefix) = pattern.strip_suffix('*')
                && tool_name.starts_with(prefix)
            {
                match best {
                    Some((cur, _)) if cur.len() >= prefix.len() => {}
                    _ => best = Some((prefix, rule)),
                }
            }
        }
        best.map(|(_, r)| r)
    }

    /// Make a decision for `(tool_name, args)`. `agent_id` and
    /// `session_id` are used for vault lookup (must match the redaction
    /// scope rules).
    pub fn decide(
        &self,
        tool_name: &str,
        args: &Value,
        agent_id: &str,
        session_id: Option<&str>,
        caller: &Caller,
        vault: &VaultStore,
        audit: &dyn AuditSink,
    ) -> Result<EgressDecision> {
        self.decide_with_context(tool_name, args, agent_id, session_id, caller, vault, audit, None)
    }

    /// Only native dispatch with a real conversation may opt into user restoration.
    #[allow(clippy::too_many_arguments)]
    pub fn decide_with_context(
        &self,
        tool_name: &str,
        args: &Value,
        agent_id: &str,
        session_id: Option<&str>,
        caller: &Caller,
        vault: &VaultStore,
        audit: &dyn AuditSink,
        user_supplied_context: Option<&crate::UserInputAuthority>,
    ) -> Result<EgressDecision> {
        let tokens = collect_tokens(args);

        // Tool has no tokens: trivially allow (don't audit — quiet path).
        if tokens.is_empty() {
            return Ok(EgressDecision::Passthrough(args.clone()));
        }

        let Some(rule) = self.find_rule(tool_name) else {
            audit.emit(AuditEvent::EgressDeny {
                agent_id: agent_id.into(),
                tool: tool_name.into(),
                reason: "tool not in egress whitelist".into(),
                tokens_seen: tokens.len(),
            });
            return Ok(EgressDecision::Deny {
                reason: format!("tool '{tool_name}' is not on the egress whitelist"),
                tokens_seen: tokens.len(),
            });
        };

        match rule.restore_args {
            RestoreArgsMode::UserSupplied => self.restore_user_supplied(
                tool_name, args, agent_id, session_id, caller, vault, audit,
                rule.restore_form, user_supplied_context, &tokens,
            ),
            RestoreArgsMode::Deny => {
                audit.emit(AuditEvent::EgressDeny {
                    agent_id: agent_id.into(),
                    tool: tool_name.into(),
                    reason: "tool egress rule is 'deny'".into(),
                    tokens_seen: tokens.len(),
                });
                Ok(EgressDecision::Deny {
                    reason: format!("tool '{tool_name}' egress is 'deny'"),
                    tokens_seen: tokens.len(),
                })
            }
            RestoreArgsMode::Passthrough => Ok(EgressDecision::Passthrough(args.clone())),
            RestoreArgsMode::Restore => {
                let mut restored = args.clone();
                let mut count: usize = 0;
                let mut hallucinated = false;
                let mut scope_denied = false;
                substitute_tokens(&mut restored, &mut |tok| {
                    match vault.lookup_mapping(tok.as_str(), agent_id, session_id) {
                        Ok(Some(entry)) => {
                            // C3 fix: enforce the per-token RestoreScope on the
                            // egress path too (the pipeline restore path already
                            // did; this one silently revealed scoped/Owner PII).
                            if !entry.restore_scope.allows(caller) {
                                scope_denied = true;
                                audit.emit(AuditEvent::RestoreDenied {
                                    agent_id: agent_id.into(),
                                    caller: caller_label(caller),
                                    target: format!("tool:{tool_name}"),
                                    token: tok.as_str().into(),
                                    required_scope: entry.restore_scope.wire(),
                                });
                                return None;
                            }
                            match entry.original {
                                Some(plain) => {
                                    count += 1;
                                    Some(plain)
                                }
                                None => {
                                    hallucinated = true;
                                    None
                                }
                            }
                        }
                        _ => {
                            hallucinated = true;
                            None
                        }
                    }
                });
                if scope_denied {
                    return Ok(EgressDecision::Deny {
                        reason: format!(
                            "tool '{tool_name}' refused: caller lacks restore scope for one or more tokens"
                        ),
                        tokens_seen: tokens.len(),
                    });
                }
                if hallucinated {
                    audit.emit(AuditEvent::EgressDeny {
                        agent_id: agent_id.into(),
                        tool: tool_name.into(),
                        reason: "args contain hallucinated or expired tokens".into(),
                        tokens_seen: tokens.len(),
                    });
                    return Ok(EgressDecision::Deny {
                        reason: format!(
                            "tool '{tool_name}' refused: args contain hallucinated or expired tokens"
                        ),
                        tokens_seen: tokens.len(),
                    });
                }
                if rule.audit_reveal {
                    audit.emit(AuditEvent::EgressAllow {
                        agent_id: agent_id.into(),
                        tool: tool_name.into(),
                        tokens_restored: count,
                    });
                }
                Ok(EgressDecision::Allow {
                    args: restored,
                    tokens_restored: count,
                })
            }
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn restore_user_supplied(
        &self,
        tool_name: &str,
        args: &Value,
        agent_id: &str,
        session_id: Option<&str>,
        caller: &Caller,
        vault: &VaultStore,
        audit: &dyn AuditSink,
        form: RestoreForm,
        user_supplied_context: Option<&crate::UserInputAuthority>,
        tokens: &[Token],
    ) -> Result<EgressDecision> {
        let deny = |reason: &str| {
            audit.emit(AuditEvent::EgressDeny {
                agent_id: agent_id.into(), tool: tool_name.into(),
                reason: reason.into(), tokens_seen: tokens.len(),
            });
            Ok(EgressDecision::Deny { reason: reason.into(), tokens_seen: tokens.len() })
        };
        if !USER_SUPPLIED_RESTORE_TOOLS.contains(&tool_name)
            || duduclaw_core::tool_effect::effect_of_call(tool_name, args)
                != duduclaw_core::tool_effect::ToolEffect::Read
        {
            return deny("user_supplied restore requires a fixed native read-only query tool");
        }
        if !user_supplied_context.is_some_and(|authority| authority.is_valid()) || !is_real_conversation(session_id) {
            return deny("user_supplied restore requires a real native conversation");
        }
        let Some(session_id) = session_id else {
            return deny("user_supplied restore requires a real native conversation");
        };
        let authority = user_supplied_context.expect("validated authority");
        let mut replacements = HashMap::new();
        let mut events = Vec::new();
        // Validate the entire call before substituting or recording allowed restores.
        for token in tokens {
            if replacements.contains_key(token.as_str()) { continue; }
            if !matches!(vault.is_user_supplied(token.as_str(), agent_id, session_id, authority), Ok(true)) {
                return deny("查詢只能使用使用者在這段對話中提供的值");
            }
            let entry = match vault.lookup_mapping(token.as_str(), agent_id, Some(session_id)) {
                Ok(Some(entry)) if !entry.expired_marker && entry.original.is_some() => entry,
                _ => return deny("查詢只能使用使用者在這段對話中提供的值"),
            };
            // Owner scope is permitted only after the exact host principal/incarnation match above.
            if entry.restore_scope != crate::rules::RestoreScope::Owner
                && !entry.restore_scope.allows(caller)
            {
                return deny("caller lacks restore scope for one or more user-supplied tokens");
            }
            let Some(original) = entry.original else {
                return deny("查詢只能使用使用者在這段對話中提供的值");
            };
            let value = match form {
                RestoreForm::Original => original,
                RestoreForm::Normalized => crate::normalize::normalize(&entry.category, &original),
            };
            replacements.insert(token.as_str().to_owned(), value);
            events.push(AuditEvent::UserSuppliedRestore {
                agent_id: agent_id.into(), session_id: session_id.into(),
                tool: tool_name.into(), category: entry.category,
                token: token.as_str().into(), form,
            });
        }
        for event in events {
            if audit.emit_required(event).is_err() {
                return deny("user_supplied restore requires a durable audit record");
            }
        }
        let mut restored = args.clone();
        substitute_tokens(&mut restored, &mut |token| replacements.get(token.as_str()).cloned());
        Ok(EgressDecision::Allow { args: restored, tokens_restored: tokens.len() })
    }
}

/// Stable audit label for a caller (mirrors the pipeline restore path).
fn caller_label(c: &Caller) -> String {
    if c.is_owner {
        format!("owner:{}", c.agent_id)
    } else if c.scopes.is_empty() {
        format!("agent:{}", c.agent_id)
    } else {
        format!("agent:{}({})", c.agent_id, c.scopes.join(","))
    }
}

pub(crate) fn collect_tokens(v: &Value) -> Vec<Token> {
    fn walk(v: &Value, out: &mut Vec<Token>) {
        match v {
            Value::String(s) => {
                for t in extract_tokens_from_str(s) {
                    out.push(t);
                }
            }
            Value::Array(arr) => arr.iter().for_each(|x| walk(x, out)),
            Value::Object(map) => map.values().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(v, &mut out);
    out
}

/// Visit every `<REDACT:...>` substring in a string and yield parsed
/// [`Token`]s. Unparseable matches are ignored.
fn extract_tokens_from_str(s: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(start) = rest.find(crate::token::TOKEN_PREFIX) {
        let from = &rest[start..];
        let Some(end_rel) = from.find(crate::token::TOKEN_SUFFIX) else {
            break;
        };
        let candidate = &from[..end_rel + crate::token::TOKEN_SUFFIX.len()];
        if let Some(tok) = Token::parse(candidate) {
            out.push(tok);
        }
        rest = &from[end_rel + crate::token::TOKEN_SUFFIX.len()..];
    }
    out
}

/// In-place substitution. `replace_fn` is called for every parseable
/// token; returning `Some(plain)` replaces the token with `plain`,
/// returning `None` leaves it in place.
fn substitute_tokens(v: &mut Value, replace_fn: &mut dyn FnMut(&Token) -> Option<String>) {
    match v {
        Value::String(s) => {
            let new_s = replace_in_str(s, replace_fn);
            if new_s != *s {
                *s = new_s;
            }
        }
        Value::Array(arr) => {
            for x in arr.iter_mut() {
                substitute_tokens(x, replace_fn);
            }
        }
        Value::Object(map) => {
            for x in map.values_mut() {
                substitute_tokens(x, replace_fn);
            }
        }
        _ => {}
    }
}

fn replace_in_str(s: &str, replace_fn: &mut dyn FnMut(&Token) -> Option<String>) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find(crate::token::TOKEN_PREFIX) {
        out.push_str(&rest[..start]);
        let from = &rest[start..];
        let Some(end_rel) = from.find(crate::token::TOKEN_SUFFIX) else {
            out.push_str(from);
            return out;
        };
        let candidate = &from[..end_rel + crate::token::TOKEN_SUFFIX.len()];
        match Token::parse(candidate) {
            Some(tok) => match replace_fn(&tok) {
                Some(plain) => out.push_str(&plain),
                None => out.push_str(candidate),
            },
            None => out.push_str(candidate),
        }
        rest = &from[end_rel + crate::token::TOKEN_SUFFIX.len()..];
    }
    out.push_str(rest);
    out
}

/// Value-free shape for query audit records, including denials before restore.
/// Object keys are untrusted too; count them instead of copying arbitrary keys.
pub fn argument_structure(args: &Value) -> Value {
    fn walk(value: &Value, counts: &mut [usize; 5]) {
        match value {
            Value::Object(fields) => { counts[0] += fields.len(); for value in fields.values() { walk(value, counts); } }
            Value::Array(items) => { counts[1] += 1; counts[2] += items.len(); for value in items { walk(value, counts); } }
            Value::String(_) => counts[3] += 1,
            _ => counts[4] += 1,
        }
    }
    let mut counts = [0; 5];
    walk(args, &mut counts);
    serde_json::json!({"field_count":counts[0],"array_count":counts[1],"item_count":counts[2],
        "string_count":counts[3],"scalar_count":counts[4],"token_count":collect_tokens(args).len()})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit::NullAuditSink;
    use crate::config::{RestoreArgsMode, ToolEgressRule};
    use crate::rules::RestoreScope;
    use serde_json::json;
    use std::path::PathBuf;
    use tempfile::TempDir;

    fn rule_restore() -> ToolEgressRule {
        ToolEgressRule { restore_args: RestoreArgsMode::Restore, restore_form: Default::default(), audit_reveal: false }
    }
    fn rule_deny() -> ToolEgressRule {
        ToolEgressRule { restore_args: RestoreArgsMode::Deny, restore_form: Default::default(), audit_reveal: false }
    }

    fn fresh_vault() -> (VaultStore, TempDir) {
        let tmp = TempDir::new().unwrap();
        let kdir: PathBuf = tmp.path().to_path_buf();
        let store = VaultStore::in_memory(kdir).unwrap();
        (store, tmp)
    }

    #[test]
    fn no_tokens_passthrough_quietly() {
        let mut rules = HashMap::new();
        rules.insert("anything".into(), rule_restore());
        let ev = EgressEvaluator::new(rules);
        let (vault, _t) = fresh_vault();
        let dec = ev
            .decide(
                "anything",
                &json!({"to": "alice@acme.com"}),
                "agnes",
                Some("s1"),
                &Caller::owner("test"),
                &vault,
                &NullAuditSink,
            )
            .unwrap();
        assert!(matches!(dec, EgressDecision::Passthrough(_)));
    }

    #[test]
    fn unknown_tool_with_tokens_denied() {
        let ev = EgressEvaluator::new(HashMap::new());
        let (vault, _t) = fresh_vault();
        vault
            .insert_mapping(
                "<REDACT:EMAIL:abcdef01abcdef01abcdef01abcdef01>",
                "alice@acme.com",
                "agnes",
                Some("s1"),
                "EMAIL",
                "email",
                &RestoreScope::Owner,
                false,
                24,
            )
            .unwrap();
        let dec = ev
            .decide(
                "web_fetch",
                &json!({"url": "<REDACT:EMAIL:abcdef01abcdef01abcdef01abcdef01>"}),
                "agnes",
                Some("s1"),
                &Caller::owner("test"),
                &vault,
                &NullAuditSink,
            )
            .unwrap();
        match dec {
            EgressDecision::Deny { tokens_seen, .. } => assert_eq!(tokens_seen, 1),
            other => panic!("expected Deny, got {other:?}"),
        }
    }

    #[test]
    fn whitelisted_tool_restores_args() {
        let mut rules = HashMap::new();
        rules.insert("send_email".into(), rule_restore());
        let ev = EgressEvaluator::new(rules);
        let (vault, _t) = fresh_vault();
        vault
            .insert_mapping(
                "<REDACT:EMAIL:abcdef01abcdef01abcdef01abcdef01>",
                "alice@acme.com",
                "agnes",
                Some("s1"),
                "EMAIL",
                "email",
                &RestoreScope::Owner,
                false,
                24,
            )
            .unwrap();
        let dec = ev
            .decide(
                "send_email",
                &json!({"to": "<REDACT:EMAIL:abcdef01abcdef01abcdef01abcdef01>", "body": "hi"}),
                "agnes",
                Some("s1"),
                &Caller::owner("test"),
                &vault,
                &NullAuditSink,
            )
            .unwrap();
        match dec {
            EgressDecision::Allow { args, tokens_restored } => {
                assert_eq!(tokens_restored, 1);
                assert_eq!(args["to"], Value::String("alice@acme.com".into()));
                assert_eq!(args["body"], Value::String("hi".into()));
            }
            other => panic!("expected Allow, got {other:?}"),
        }
    }

    #[test]
    fn wildcard_pattern_matches() {
        let mut rules = HashMap::new();
        rules.insert("odoo.*".into(), rule_restore());
        let ev = EgressEvaluator::new(rules);
        let (vault, _t) = fresh_vault();
        vault
            .insert_mapping(
                "<REDACT:E:abcdef01abcdef01abcdef01abcdef01>",
                "alice",
                "a",
                Some("s"),
                "E",
                "r",
                &RestoreScope::Owner,
                false,
                24,
            )
            .unwrap();
        let dec = ev
            .decide(
                "odoo.search_partner",
                &json!({"q": "<REDACT:E:abcdef01abcdef01abcdef01abcdef01>"}),
                "a",
                Some("s"),
                &Caller::owner("test"),
                &vault,
                &NullAuditSink,
            )
            .unwrap();
        assert!(matches!(dec, EgressDecision::Allow { .. }));
    }

    #[test]
    fn hallucinated_token_denied() {
        let mut rules = HashMap::new();
        rules.insert("send_email".into(), rule_restore());
        let ev = EgressEvaluator::new(rules);
        let (vault, _t) = fresh_vault();
        // Note: no insert — token is hallucinated.
        let dec = ev
            .decide(
                "send_email",
                &json!({"to": "<REDACT:EMAIL:11111111111111111111111111111111>"}),
                "a",
                Some("s"),
                &Caller::owner("test"),
                &vault,
                &NullAuditSink,
            )
            .unwrap();
        assert!(matches!(dec, EgressDecision::Deny { .. }));
    }

    #[test]
    fn explicit_deny_rule_blocks() {
        let mut rules = HashMap::new();
        rules.insert("web_fetch".into(), rule_deny());
        let ev = EgressEvaluator::new(rules);
        let (vault, _t) = fresh_vault();
        vault
            .insert_mapping(
                "<REDACT:E:abcdef01abcdef01abcdef01abcdef01>",
                "x",
                "a",
                Some("s"),
                "E",
                "r",
                &RestoreScope::Owner,
                false,
                24,
            )
            .unwrap();
        let dec = ev
            .decide(
                "web_fetch",
                &json!({"url": "<REDACT:E:abcdef01abcdef01abcdef01abcdef01>"}),
                "a",
                Some("s"),
                &Caller::owner("test"),
                &vault,
                &NullAuditSink,
            )
            .unwrap();
        assert!(matches!(dec, EgressDecision::Deny { .. }));
    }

    #[test]
    fn nested_json_tokens_restored() {
        let mut rules = HashMap::new();
        rules.insert("send_email".into(), rule_restore());
        let ev = EgressEvaluator::new(rules);
        let (vault, _t) = fresh_vault();
        vault
            .insert_mapping(
                "<REDACT:E:abcdef01abcdef01abcdef01abcdef01>",
                "alice@acme.com",
                "a",
                Some("s"),
                "E",
                "r",
                &RestoreScope::Owner,
                false,
                24,
            )
            .unwrap();
        let args = json!({
            "to": ["<REDACT:E:abcdef01abcdef01abcdef01abcdef01>"],
            "options": {"reply_to": "<REDACT:E:abcdef01abcdef01abcdef01abcdef01>"}
        });
        let dec = ev.decide("send_email", &args, "a", Some("s"), &Caller::owner("test"), &vault, &NullAuditSink).unwrap();
        match dec {
            EgressDecision::Allow { args, tokens_restored } => {
                assert_eq!(tokens_restored, 2);
                assert_eq!(args["to"][0], Value::String("alice@acme.com".into()));
                assert_eq!(args["options"]["reply_to"], Value::String("alice@acme.com".into()));
            }
            other => panic!("expected Allow, got {other:?}"),
        }
    }

    #[test]
    fn scoped_token_denied_for_unscoped_agent_caller() {
        // C3 regression: a FinanceRead-scoped token must NOT be restored to a
        // whitelisted tool for a non-owner agent that lacks the scope.
        let mut rules = HashMap::new();
        rules.insert("send_email".into(), rule_restore());
        let ev = EgressEvaluator::new(rules);
        let (vault, _t) = fresh_vault();
        vault
            .insert_mapping(
                "<REDACT:ACCT:abcdef01abcdef01abcdef01abcdef01>",
                "ACME-12345",
                "agnes",
                Some("s1"),
                "ACCT",
                "account",
                &RestoreScope::AnyScope { scope: "FinanceRead".into() },
                false,
                24,
            )
            .unwrap();
        let args = json!({"to": "x", "body": "<REDACT:ACCT:abcdef01abcdef01abcdef01abcdef01>"});

        // Unscoped agent → denied.
        let dec = ev
            .decide("send_email", &args, "agnes", Some("s1"),
                &Caller::agent("agnes", vec![]), &vault, &NullAuditSink)
            .unwrap();
        assert!(matches!(dec, EgressDecision::Deny { .. }), "unscoped agent must be denied");

        // Owner (channel end-user) does NOT satisfy an AnyScope requirement.
        let dec_owner = ev
            .decide("send_email", &args, "agnes", Some("s1"),
                &Caller::owner("agnes"), &vault, &NullAuditSink)
            .unwrap();
        assert!(matches!(dec_owner, EgressDecision::Deny { .. }), "owner without scope must be denied");

        // Agent granted the scope → allowed.
        let dec_ok = ev
            .decide("send_email", &args, "agnes", Some("s1"),
                &Caller::agent("agnes", vec!["FinanceRead".into()]), &vault, &NullAuditSink)
            .unwrap();
        assert!(matches!(dec_ok, EgressDecision::Allow { .. }), "scoped agent must be allowed");
    }

    #[test]
    fn extract_tokens_from_str_works() {
        let toks = extract_tokens_from_str("a <REDACT:E:abcdef01abcdef01abcdef01abcdef01> b <REDACT:F:11223344112233441122334411223344> c");
        assert_eq!(toks.len(), 2);
        let toks2 = extract_tokens_from_str("no tokens here");
        assert!(toks2.is_empty());
        let toks3 = extract_tokens_from_str("<REDACT:bad:abc> ok");
        assert!(toks3.is_empty());
    }

    // -- odoo.* → odoo_* legacy alias (2026-09 fix) --------------------

    #[test]
    fn legacy_odoo_dot_key_aliases_to_underscore_glob() {
        // The dashboard preset (and older docs) wrote the key as `odoo.*`,
        // which as a prefix-glob only ever matches tool names starting with
        // the literal `odoo.` — but the built-in Odoo MCP tools are named
        // `odoo_search`, `odoo_partner_search`, etc. (underscore-joined).
        // `EgressEvaluator::new` must alias the legacy key so the rule
        // still takes effect.
        let mut rules = HashMap::new();
        rules.insert("odoo.*".into(), rule_restore());
        let ev = EgressEvaluator::new(rules);
        let (vault, _t) = fresh_vault();
        vault
            .insert_mapping(
                "<REDACT:E:abcdef01abcdef01abcdef01abcdef01>",
                "alice",
                "a",
                Some("s"),
                "E",
                "r",
                &RestoreScope::Owner,
                false,
                24,
            )
            .unwrap();
        let dec = ev
            .decide(
                "odoo_search",
                &json!({"q": "<REDACT:E:abcdef01abcdef01abcdef01abcdef01>"}),
                "a",
                Some("s"),
                &Caller::owner("test"),
                &vault,
                &NullAuditSink,
            )
            .unwrap();
        assert!(matches!(dec, EgressDecision::Allow { .. }), "expected legacy `odoo.*` to alias to `odoo_*`, got {dec:?}");
    }

    #[test]
    fn explicit_odoo_underscore_glob_wins_over_legacy_alias() {
        // If the operator has already migrated (or the config has both an
        // old and a new key from some upgrade path), the explicit `odoo_*`
        // rule must win — the legacy key is never allowed to overwrite it.
        let mut rules = HashMap::new();
        rules.insert("odoo.*".into(), rule_deny());
        rules.insert("odoo_*".into(), rule_restore());
        let ev = EgressEvaluator::new(rules);
        let (vault, _t) = fresh_vault();
        vault
            .insert_mapping(
                "<REDACT:E:abcdef01abcdef01abcdef01abcdef01>",
                "alice",
                "a",
                Some("s"),
                "E",
                "r",
                &RestoreScope::Owner,
                false,
                24,
            )
            .unwrap();
        let dec = ev
            .decide(
                "odoo_search",
                &json!({"q": "<REDACT:E:abcdef01abcdef01abcdef01abcdef01>"}),
                "a",
                Some("s"),
                &Caller::owner("test"),
                &vault,
                &NullAuditSink,
            )
            .unwrap();
        assert!(matches!(dec, EgressDecision::Allow { .. }), "explicit `odoo_*` (restore) must win over legacy `odoo.*` (deny), got {dec:?}");
    }

    #[test]
    fn other_dotted_glob_keys_are_not_aliased() {
        // Only the exact legacy key `odoo.*` is aliased. Other dot-joined
        // presets (external MCP-proxy servers, e.g. `crm_pg.*`) legitimately
        // use `.` as the server/tool separator and must be left alone.
        let mut rules = HashMap::new();
        rules.insert("crm_pg.*".into(), rule_restore());
        let ev = EgressEvaluator::new(rules);
        let (vault, _t) = fresh_vault();
        vault
            .insert_mapping(
                "<REDACT:E:abcdef01abcdef01abcdef01abcdef01>",
                "alice",
                "a",
                Some("s"),
                "E",
                "r",
                &RestoreScope::Owner,
                false,
                24,
            )
            .unwrap();

        // The proxy-style dotted tool name still matches directly.
        let dec = ev
            .decide(
                "crm_pg.search",
                &json!({"q": "<REDACT:E:abcdef01abcdef01abcdef01abcdef01>"}),
                "a",
                Some("s"),
                &Caller::owner("test"),
                &vault,
                &NullAuditSink,
            )
            .unwrap();
        assert!(matches!(dec, EgressDecision::Allow { .. }));

        // But it was NOT generalised into an underscore glob — an unrelated
        // underscore-joined tool name must stay denied (not on any whitelist).
        let dec2 = ev
            .decide(
                "crm_pg_search",
                &json!({"q": "<REDACT:E:abcdef01abcdef01abcdef01abcdef01>"}),
                "a",
                Some("s"),
                &Caller::owner("test"),
                &vault,
                &NullAuditSink,
            )
            .unwrap();
        assert!(matches!(dec2, EgressDecision::Deny { .. }));
    }

    #[test]
    fn exact_key_beats_wildcard_after_alias() {
        // An exact match for the real tool name must still win over the
        // aliased wildcard.
        let mut rules = HashMap::new();
        rules.insert("odoo.*".into(), rule_deny());
        rules.insert("odoo_search".into(), rule_restore());
        let ev = EgressEvaluator::new(rules);
        let (vault, _t) = fresh_vault();
        vault
            .insert_mapping(
                "<REDACT:E:abcdef01abcdef01abcdef01abcdef01>",
                "alice",
                "a",
                Some("s"),
                "E",
                "r",
                &RestoreScope::Owner,
                false,
                24,
            )
            .unwrap();
        let dec = ev
            .decide(
                "odoo_search",
                &json!({"q": "<REDACT:E:abcdef01abcdef01abcdef01abcdef01>"}),
                "a",
                Some("s"),
                &Caller::owner("test"),
                &vault,
                &NullAuditSink,
            )
            .unwrap();
        assert!(matches!(dec, EgressDecision::Allow { .. }), "exact key `odoo_search` (restore) must win over glob `odoo.*`/`odoo_*` (deny), got {dec:?}");
    }
}


#[cfg(test)]
#[path = "egress_user_supplied_tests.rs"]
mod user_supplied_tests;
