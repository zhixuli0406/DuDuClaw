//! MCP (Model Context Protocol) server implementation.
//!
//! Communicates via stdin/stdout using JSON-RPC 2.0.
//! Exposes DuDuClaw tools for Claude Code integration.

use std::path::Path;

use duduclaw_core::error::{DuDuClawError, Result};
use duduclaw_core::truncate_bytes;
use duduclaw_memory::SqliteMemoryEngine;
use duduclaw_security::secret_ref::{Secret, SecretRef};
use rusqlite::OptionalExtension;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tracing::{info, warn};

// ── Tool definitions ─────────────────────────────────────────

pub(crate) use duduclaw_core::mcp_tool_defs::{ParamDef, ToolDef};

/// Outcome of an install-class approval gate.
///
/// `pub(crate)`: also reused (unchanged) by `mcp_os_ops::require_factory_reset_approval`
/// (O-0) so the `os_factory_reset` MCP tool's ApprovalBroker gate shares the
/// exact same fail-closed polling semantics instead of re-deriving them.
pub(crate) enum InstallApprovalOutcome {
    /// Admin caller, no gate, or an explicit approval was granted.
    Proceed,
    /// Denied / expired / broker-unavailable — carries a zh-TW user message.
    Denied(String),
}

/// Outcome of one ActionGuard judge run, already collapsed to a two-way verdict
/// with a flag distinguishing a real "risky" ruling from a fail-closed error.
pub(crate) struct ActionGuardOutcome {
    verdict: duduclaw_gateway::approval::JudgeVerdict,
    /// True when the verdict is `Risky` because the judge call/parse failed
    /// (fail-closed), not because the model ruled it irreversible.
    errored: bool,
    /// D1 (WebDreamer arXiv:2411.06559): the judge's structured "what will
    /// the world look like after this call runs" simulation. Empty
    /// ([`duduclaw_gateway::approval::SimulationNarrative::is_empty`]) when
    /// the judge call/parse failed, or the reply simply omitted it — the
    /// verdict decision above never depends on this field.
    narrative: duduclaw_gateway::approval::SimulationNarrative,
    /// H21: the closed-enumeration findings the judge prompt was actually
    /// built from (see `duduclaw_gateway::approval` module docs, "H21"
    /// section). Always populated — computed deterministically before the
    /// judge call, so it survives a judge error/timeout too, and rides along
    /// to the dispatch-layer audit record regardless of verdict.
    findings: Vec<duduclaw_gateway::approval::ActionGuardFinding>,
}

/// Verified host delegation metadata; tests may inject a context directly.
#[derive(Debug, Clone)]
pub(crate) struct DelegationContext {
    depth: u8,
    origin: Option<String>,
}

impl DelegationContext {
    /// An unsigned/expired context has no delegation headroom. Ordinary tools
    /// still run as the verified worker, but cannot start a new delegation.
    fn from_env(home: &Path, worker: &str) -> Self {
        // MERGE-NOTE: origin/main requires a signed DUDUCLAW_DELEGATION_CONTEXT
        // from the process env; native Linux isolated calls have no process
        // env and instead carry host-registered run metadata (the ISO side
        // read depth/origin through `mcp_isolation_identity::var`). Inside an
        // isolated call the connection-bound host mapping is authoritative; a
        // home/worker mismatch or missing mapping leaves no headroom.
        if let Some(call) = crate::mcp_isolation::current() {
            if call.home.as_path() != home || call.agent != worker {
                return Self { depth: duduclaw_core::MAX_DELEGATION_DEPTH, origin: None };
            }
            let depth = crate::mcp_isolation_identity::var(duduclaw_core::ENV_DELEGATION_DEPTH)
                .ok()
                .and_then(|v| v.parse::<u8>().ok())
                .unwrap_or(duduclaw_core::MAX_DELEGATION_DEPTH);
            let origin = crate::mcp_isolation_identity::var(duduclaw_core::ENV_DELEGATION_ORIGIN)
                .ok()
                .filter(|s| !s.is_empty())
                .map(|origin| if duduclaw_core::identity_token::is_system_delegation_origin(&origin) {
                    worker.to_string()
                } else { origin });
            return Self { depth, origin };
        }
        match verified_delegation_context(home, worker) {
            Some(context) => Self {
                depth: context.depth,
                // The signed root records its host source. Queue origin must
                // remain the employee chain root for pause and lease fencing.
                origin: Some(if duduclaw_core::identity_token::is_system_delegation_origin(&context.origin) {
                    worker.to_string()
                } else { context.origin }),
            },
            None => Self { depth: duduclaw_core::MAX_DELEGATION_DEPTH, origin: None },
        }
    }
}

// RFC-21 §2: per-agent connector pool replaces the v1.10.1 global singleton.
// Defined in `crate::odoo_pool::OdooConnectorPool`.
pub(crate) type OdooState = std::sync::Arc<crate::odoo_pool::OdooConnectorPool>;

/// Per-channel session aggregates computed from sessions.db.
#[derive(Default, serde::Serialize)]
pub(crate) struct ChannelSessionStats {
    total_sessions: u64,
    /// Sessions whose last_active is within the past 24 hours.
    active_24h: u64,
    /// Thread/topic-scoped sessions (Discord threads, Telegram forum topics).
    thread_sessions: u64,
}

/// WP7 precomputed department-visibility context for a single shared-wiki tool
/// call. Built once per call (resolves the caller's department) and then reused
/// as a cheap per-page predicate — the single READ-isolation decision point
/// behind `wiki_ls/read/search/stats/lint` with `scope="shared"`.
///
/// F4: department **read** isolation is ALWAYS in force and is orthogonal to
/// the `.scope.toml` **write** policy. Declaring the `departments` namespace in
/// `.scope.toml` tightens who may *write*; it must never open cross-department
/// *reads* (the previous `explicit_override` short-circuit did exactly the
/// wrong thing — it disabled read isolation entirely). An agent may only ever
/// read its own department's pages plus the open company layer.
pub(crate) struct DeptVisibility {
    caller_department: Option<String>,
    /// WP2.3 — the `.scope.toml` `visible_to_departments` read filter. Combined
    /// (AND) with the built-in `departments/<dept>/` isolation in [`Self::allows`]
    /// so a namespace declared `visible_to_departments = [...]` is invisible to
    /// agents outside those departments (fail-closed). Empty policy = no extra
    /// restriction (behaviour identical to pre-WP2.3).
    vis_policy: duduclaw_core::DepartmentVisibilityPolicy,
}

impl DeptVisibility {
    fn for_agent(home_dir: &Path, caller_agent: &str) -> Self {
        Self {
            caller_department: resolve_agent_department(home_dir, caller_agent),
            vis_policy: duduclaw_core::DepartmentVisibilityPolicy::load_for_home(home_dir),
        }
    }

    /// Whether the caller may see/touch `page_path` (department dimension only;
    /// `.scope.toml` write policy is checked separately on write/delete).
    /// Combines the built-in `departments/<dept>/` isolation with the
    /// `visible_to_departments` namespace read filter — both must permit.
    fn allows(&self, page_path: &str) -> bool {
        self.vis_policy
            .page_visible(page_path, self.caller_department.as_deref())
    }
}

/// Who the caller is inside its team.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TeamMemberIdentity {
    role: duduclaw_core::types::Role,
    /// The goal task the scaffold pinned this member to, when it did.
    task_id: Option<String>,
    /// The goal-loop round the scaffold pinned, when it did.
    round: Option<u32>,
}

/// Typed projection of the `[team_member]` table WP-2's ephemeral scaffold
/// writes into a role member's `agent.toml`.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
pub(crate) struct TeamMemberSection {
    role: Option<String>,
    task_id: Option<String>,
    round: Option<u32>,
}

// ── Submodules (P10a: mcp.rs was split by tool family) ──────
mod action_guard;
pub(crate) mod admin_ai_client;
mod agent_admin;
mod agent_update;
mod agents;
pub(crate) mod approval;
mod audit_reliability;
mod autopilot_skills;
mod belief;
mod bus_tasks;
mod channels;
mod codrive_mail;
mod computer_use_client;
pub(crate) mod egress_client;
mod config_read;
mod cost;
mod cron_tasks;
mod decision_tools;
mod delegation;
pub(crate) mod delegation_roles;
mod discovery;
mod group_history;

pub(crate) async fn handle_bound_group_history(args: &serde_json::Value, home: &std::path::Path, employee: &str) -> serde_json::Value {
    group_history::handle_for_employee(args, home, employee).await
}

mod dispatch;
mod evolution;
mod exec;
mod google;
pub(crate) mod google_execute_client;
#[cfg(test)]
pub(crate) use google_execute_client::test_transport as google_execute_test_transport;
mod google_identity_client;
pub(crate) mod google_selection_client;
mod identity;
mod inference;
mod jsonrpc;
mod knowledge_client;
mod media_tools;
mod meeting_tools;
mod memory_tools;
mod messaging;
mod notion_github;
mod odoo;
mod odoo_accounting;
mod odoo_access;
pub(crate) use odoo_access::{high_risk_action as odoo_high_risk_action, odoo_bound_preconnect};
mod odoo_actor;
#[cfg(test)]
mod odoo_access_tests;
pub(crate) mod odoo_identity_client;
mod odoo_generic_write;
mod odoo_attachment;
pub(crate) use odoo_attachment::{validate_attachment, ValidatedAttachment};
mod odoo_writeback;
pub(crate) use odoo_writeback::odoo_writeback_precheck;
mod on_behalf_of;
pub(crate) mod main_principal_gate;
mod os_tools;
mod personal_target;
mod personal_wildcard;
mod record_authz;
mod reminders;
mod responsibilities;
mod credential_declare;
mod server;
mod skills;
mod skills_lifecycle;
mod spawn;
mod tasks;
mod tasks_goals;
pub(crate) mod ask_owner;
pub(crate) mod goal_ask;
mod team_handoff;
mod tools_def;
mod tools_list;
mod util;
mod web;
mod wiki_agent;
mod wiki_maint;
mod wiki_shared;
mod wiki_shared_ops;
mod wiki_util;
pub(crate) mod workflow_operation;
mod working_state;

pub(crate) use action_guard::*;
pub(crate) use agent_admin::*;
pub(crate) use agent_update::*;
pub(crate) use agents::*;
pub(crate) use approval::*;
pub(crate) use audit_reliability::*;
pub(crate) use autopilot_skills::*;
pub(crate) use belief::*;
pub(crate) use bus_tasks::*;
pub(crate) use channels::*;
pub(crate) use codrive_mail::*;
pub(crate) use computer_use_client::handle_computer_use_tool;
pub(crate) use computer_use_client::signed_headers as signed_loopback_headers;
pub use config_read::*;
pub(crate) use cost::*;
pub(crate) use cron_tasks::*;
pub(crate) use decision_tools::*;
pub(crate) use delegation::*;
pub(crate) use discovery::*;
pub(crate) use dispatch::*;
pub(crate) use evolution::*;
pub(crate) use exec::*;
pub(crate) use google::*;
pub(crate) use identity::*;
pub(crate) use inference::*;
pub(crate) use jsonrpc::*;
pub(crate) use knowledge_client::{KNOWLEDGE_TOOLS, handle_knowledge_tool};
pub(crate) use media_tools::*;
pub(crate) use meeting_tools::*;
pub(crate) use memory_tools::*;
pub(crate) use messaging::*;
pub(crate) use notion_github::*;
pub(crate) use odoo::*;
pub(crate) use odoo_generic_write::*;
pub(crate) use on_behalf_of::*;
pub(crate) use os_tools::*;
pub(crate) use record_authz::*;
pub(crate) use reminders::*;
pub(crate) use responsibilities::*;
pub use server::*;
pub(crate) use skills::*;
pub(crate) use skills_lifecycle::*;
pub(crate) use spawn::*;
pub(crate) use tasks::*;
pub(crate) use tasks_goals::*;
pub(crate) use team_handoff::*;
pub(crate) use tools_def::*;
pub(crate) use tools_list::*;
pub(crate) use util::*;
pub(crate) use web::*;
pub(crate) use wiki_agent::*;
pub(crate) use wiki_maint::*;
pub(crate) use wiki_shared::*;
pub(crate) use wiki_shared_ops::*;
pub(crate) use wiki_util::*;
pub(crate) use working_state::*;

/// 2026-10: tool effect classes, action rules and the explore lane.
#[cfg(test)]
mod action_rules_tests;
#[cfg(test)]
mod agent_identity_tests;
/// R5: `agent.toml` reader directions inside this module, pinned.
///
/// Three readers here moved onto the shared typed parse point
/// (`duduclaw_core::agent_toml`). Their missing-key directions differ on
/// purpose and the differences are the point:
///
/// * `collect_existing_agent_identifiers` — an unreadable `[agent] name`
///   contributes NOTHING to the reserved-id set. Fail-open: a broken config
///   must not permanently block an id from ever being claimed.
/// * `agent_status_of` — absent / unrecognised ⇒ `None` (indeterminate), which
///   `spawn` deliberately treats as operational for pre-WP4 configs. The value
///   stays a raw `String` on the view so an unknown status is indeterminate
///   here rather than a fatal `AgentConfig` parse error.
/// * the `computer_use` capability gate — absent / wrong-typed ⇒ DENY
///   (fail-closed), the opposite of the two above.
#[cfg(test)]
mod agent_toml_reader_direction_tests;
#[cfg(test)]
mod audit_input_tests;
#[cfg(test)]
mod ephemeral_caller_dir_tests;
#[cfg(test)]
mod mail_tool_tests;
#[cfg(test)]
mod mcp_scope_dispatch_tests;
#[cfg(test)]
mod odoo_pool_dispatch_tests;
/// v1.82 (RM-134): per-agent keys on the HTTP transport vs process-agent tools.
#[cfg(test)]
mod per_agent_bearer_tests;
/// RM-120: explicit-grant generic `odoo_create` / `odoo_write`.
#[cfg(test)]
mod odoo_generic_write_tests;
#[cfg(test)]
mod office_script_tests;
#[cfg(test)]
mod skill_description_parser_tests;
/// Standalone profile: `tools/list` for scoped non-employee callers.
#[cfg(test)]
mod standalone_listing_tests;
#[cfg(test)]
mod task_board_tests;
#[cfg(test)]
mod team_handoff_mcp_tests;
#[cfg(test)]
mod tests;
/// O7: the `tools/list` fixed-cost budget (golden bytes + description caps).
#[cfg(test)]
mod tools_list_budget_tests;
#[cfg(test)]
mod wiki_namespace_tests;
#[cfg(test)]
mod wiki_schema_tests;
#[cfg(test)]
mod working_state_mcp_tests;
#[cfg(test)]
mod wp5_install_approval_tests;
// ── T5 merged-entry-point regression tests (O3 / O4 / O13) ─────────────────
#[cfg(test)]
mod merged_entry_tests;
// Caller ↔ record relationship checks (tasks / cron / reminders / agent_update).
#[cfg(test)]
mod record_authz_tests;
// P2-A: employee responsibility tools.
#[cfg(test)]
mod responsibilities_tests;
// P2-A round 4: host-decided parent for tasks created during a round.
/// Pre-`RecordActor` handler signatures for the existing tests.
#[cfg(test)]
mod caller_shims;
#[cfg(test)]
mod round_parent_tests;
// Task audience (U6) in `tasks_list` / `activity_list`.
#[cfg(test)]
mod task_audience_mcp_tests;

pub(crate) mod egress_gate;
pub(crate) mod recipient_gate;

#[cfg(test)]
mod tool_pruning_tests;

pub(crate) mod google_owner_client;

pub(crate) mod person_key_client;
pub(crate) mod person_tools;
