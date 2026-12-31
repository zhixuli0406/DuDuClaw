use std::collections::HashMap;
mod team_history_rpc;
mod team_visibility;
mod my_history_views_rpc;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use chrono::{DateTime, Datelike, Duration as ChronoDuration, Utc};
use duduclaw_agent::registry::AgentRegistry;
use duduclaw_auth::acl;
use duduclaw_auth::models::{AccessLevel, UserRole};
use duduclaw_auth::{self, JwtConfig, UserContext, UserDb};
use duduclaw_core::traits::MemoryEngine;
use duduclaw_core::truncate_bytes;
use duduclaw_memory::{SqliteMemoryEngine, is_system_signal};
use rusqlite::params;
use serde_json::{Value, json};
use tokio::sync::RwLock;
use tracing::{info, warn};

use crate::autopilot_store::{AutopilotRuleRow, AutopilotStore};
use crate::cron_scheduler::CronScheduler;
use crate::cron_store::{CronStore, CronTaskRow};
use crate::distributor_store::{
    DistributorInput, DistributorPatch, DistributorStore, IssuedLicense,
};
use crate::extension::GatewayExtension;
use crate::gvu::stagnation::{GvuStagnationConfig, stagnation_snapshot};
use crate::gvu::telemetry::telemetry_summary;
use crate::gvu::version_store::VersionStore;
use crate::playbook;
use crate::protocol::WsFrame;
use crate::secaudit_reports;
use crate::task_store::{
    ActivityRow, CommentRow, PlanRow, PlanStepRow, TaskIterationRow, TaskRow, TaskStore,
};

mod util_agent;
mod agent_toml_util;
mod mcp_keys_util;
mod capabilities_apply;
mod os_watch_apply;
mod gates;
mod doctor_util;
mod grok_leftovers_rpc;
mod autopilot_util;
mod runtime_apply;
mod wiki_scope_util;
mod odoo_config;
mod inference_wire;
mod identity_config;
mod inference_apply;
mod contract_config;
mod redaction_config;
mod redaction_sources;
mod redaction_wire;
mod memory_util;
mod skill_synthesis_config;
mod killswitch_config;
mod config_util;
mod lifecycle;
mod handshake_license;
mod tools_catalog;
mod agents_basic;
mod agents_health;
mod agents_create;
mod templates_util;
mod templates_rpc;
mod templates_create;
mod templates_library;
mod self_create_admin_rpc;
mod self_create_member_rpc;
mod agents_ops;
mod main_agent_access;
mod autonomy_rpc;
pub(crate) mod agents_update;
mod contract_rpc;
mod redaction_rpc;
mod redaction_consistency_rpc;
mod redaction_keys_rpc;
mod redaction_leak_test_rpc;
mod identity_rpc;
mod inference_rpc;
mod mcp_keys_rpc;
mod killswitch_rpc;
mod wiki_scope_rpc;
mod agents_archive;
mod agents_avatar;
mod agents_callable_rpc;
mod assign_schedules_rpc;
mod agents_inspect;
mod agents_tool_pruning;
mod channels_status;
mod channels_add;
mod channels_test;
mod channels_bind;
mod channels_config;
pub(crate) mod channel_route_upgrade;
mod channels_group_context;
mod channels_discord_choices;
mod channels_hot;
mod accounts_basic;
mod memory_rpc;
mod memory_history_rpc;
pub(crate) mod my_memory_rpc;
mod my_memory_conversations;
mod chat_link_rpc;
mod owner_approvals_rpc;
mod standing_send_rpc;
pub(crate) mod receipt_audit_rpc;
mod chat_admin_settings_rpc;
mod confirm_policy_rpc;
mod wiki_rpc;
mod shared_wiki_rpc;
pub(crate) use shared_wiki_rpc::SharedWikiReader;
mod search_rpc;
mod skills_rpc;
mod skills_list_rpc;
mod skills_recent_rpc;
mod skills_manage_rpc;
mod skills_install_request;
// SR5 item 1: where a skill / MCP install may write (live employee, Personal
// owner authorization of an approved request).
pub(crate) mod skills_install_target;
mod skills_custom;
mod cron_rpc;
mod cron_scoped_rpc;
mod dashboard_scope;
pub mod member_contract;
mod about_rpc;
mod data_exports_rpc;
mod compliance_rpc;
mod distributor_rpc;
mod cli_login_rpc;
mod setup_token_rpc;
#[path = "outage_status_rpc.rs"]
mod outage_status;
mod system_status;
// RM-166 round 2: manual identity-token grace (Admin + step-up + audit).
mod identity_grace_rpc;
mod experts_generate_rpc;
mod experts_rpc;
mod experts_import_rpc;
mod system_config_rpc;
mod protected_update_rpc;
mod audit_rpc;
mod security_rpc;
mod credential_audit_rpc;
pub(crate) mod credential_protection_rpc;
mod website_credentials_rpc;
mod status_tokens_rpc;
mod member_keys_rpc;
mod member_keys_policy_rpc;
mod skill_trust_rpc;
mod odoo_member_rpc;
mod odoo_access_rpc;
mod member_key_activity;
mod transcription_credentials_rpc;
mod analytics_rpc;
mod evolution_rpc;
mod playbook_rpc;
mod channel_util;
mod runtime_models_rpc;
mod model_tiers_rpc;
mod system_update_config;
mod delegation_rpc;
mod org_chart_rpc;
pub(crate) mod org_chart_settings_rpc;
mod admin_ai_rpc;
mod task_forward_rpc;
mod accounts_add_rpc;
mod config_io;
mod cost_rpc;
mod odoo_util;
mod odoo_configure;
mod odoo_schema;
mod odoo_agent_rpc;
mod odoo_agent_access_rpc;
mod odoo_livechat_rpc;
mod agents_list_rpc;
mod dashboard_layout;
mod widgets_custom;
mod departments_rpc;
mod org_change_rpc;
mod users_rpc;
mod dept_grants_rpc;
mod main_access_rpc;
mod user_invites_rpc;
mod google_signin_rpc;
mod google_signin_me_rpc;
pub(crate) mod company_rpc;
mod members_rpc;
mod onboarding_rpc;
mod users_org;
mod team_rpc;
pub(crate) mod live_context;
mod marketplace_rpc;
mod mcp_manifest;
mod mcp_import;
mod mcp_rpc;
mod company_tools_rpc;
mod tools_third_party_rows;
mod me_tools_rpc;
mod mcp_oauth;
mod mcp_ecosystem_rpc;
pub use mcp_ecosystem_rpc::{finish_remote_sign_in, install_remote_entry_for_callback};
mod google_rpc;
mod google_onboarding_rpc;
mod google_drive_write_rpc;
mod google_identity_rpc;
// v1.81 F5 UI-RPC: protected-mode Google tenant-source settings (Admin + step-up).
mod google_tenant_settings_rpc;
// v1.81 SR4 item 1: Admin attestation of a Google delegate subject (Admin + step-up).
mod google_delegate_attestation_rpc;
mod google_personal_rpc;
mod accounts_util;
mod tasks_rpc;
mod discovery_rpc;
mod tasks_detail_rpc;
pub(crate) mod task_attachments;
mod tasks_skill_assign_rpc;
pub(crate) mod task_privacy;
mod push_filter;
mod artifact_evidence;
mod workflow_errors;
#[cfg(test)]
mod task_privacy_tests;
#[cfg(test)]
mod chat_history_cards_tests;
#[cfg(test)]
mod task_a2a_privacy_tests;
#[cfg(test)]
mod f5_privacy_tests;
#[cfg(test)]
mod workflow_review_tests;
mod responsibilities_rpc;
mod digest_rpc;
mod workflow_review_rpc;
mod workflow_drafts_rpc;
mod workflow_runs_rpc;
mod plans_rpc;
mod activity_timeline_rpc;
mod runs_rpc;
mod runs_live;
mod chat_sessions_rpc;
mod chat_threads_rpc;
pub(crate) mod member_notifications_rpc;
mod owner_asks_rpc;
mod bound_history_rpc;
mod bound_runs_rpc;
mod bound_search_rpc;
mod fork_migrate_rpc;
mod approvals_topology_rpc;
pub(crate) mod approval_visibility;
mod mail_rpc;
mod approvals_decide;
pub(crate) mod approval_decider;
mod growth_rpc;
mod autopilot_rpc;
mod drive_watch_rpc;
mod autopilot_department_rpc;
mod autopilot_affecting_rpc;
mod ticks_rpc;
mod os_rpc;
mod redaction_status_rpc;
mod skills_share_rpc;
mod task_json;
mod timeline_util;
mod chat_history_util;
mod runs_util;
mod canvas_rpc;
mod device_rpc;
mod device_timedate_rpc;
mod maintenance_rpc;
mod device_backup;
mod agent_channels_gchat_rpc;
mod agent_channels_rpc;
mod boxed_frame;
use boxed_frame::boxed_frame;
mod dispatch_core;
mod dispatch_kb;
mod dispatch_kb_agent;
mod dispatch_knowledge;
mod dispatch_system;
mod dispatch_org;
mod dispatch_ops;
pub mod config_commit;
mod config_schema;
mod system_update_config_v168;
mod tick_sources_rpc;
mod channel_ingress_rpc;
mod computer_workspaces_rpc;
mod isolation_recording_rpc;
mod isolation_connectors_rpc;
mod isolation_employee_rpc;
// F6g: the v2 employee-dir digest and marker rules for the adoption engine.
pub(crate) use isolation_employee_rpc::employee_dirs;
mod personal_data_gate;
mod personal_decide_gate;
mod personal_delegation_gate;
mod personal_p1d_gate;
mod personal_p1g_gate;
mod personal_push;
mod computer_sessions_rpc;
mod computer_team_rpc;
mod computer_watch_links_rpc;
mod config_raw_rpc;
mod agents_update_v168;
mod agent_authority;
mod agent_files_rpc;
#[cfg(test)]
mod tests;

pub(crate) use util_agent::*;
pub(crate) use agent_toml_util::*;
pub(crate) use mcp_keys_util::*;
pub(crate) use capabilities_apply::*;
pub(crate) use os_watch_apply::*;
pub use gates::*;
pub use doctor_util::*;
pub(crate) use autopilot_util::*;
pub(crate) use runtime_apply::*;
pub(crate) use wiki_scope_util::*;
pub(crate) use odoo_config::*;
pub(crate) use inference_wire::*;
pub(crate) use identity_config::*;
pub(crate) use inference_apply::*;
pub(crate) use contract_config::*;
pub use redaction_config::*;
pub(crate) use redaction_sources::*;
pub(crate) use redaction_wire::*;
pub(crate) use memory_util::*;
pub(crate) use skill_synthesis_config::*;
pub(crate) use killswitch_config::*;
pub(crate) use config_util::*;
pub(crate) use channel_util::*;
pub(crate) use accounts_util::*;
pub(crate) use task_json::*;
pub(crate) use task_privacy::*;
pub(crate) use push_filter::PreparedPush;
pub use push_filter::{PUSH_CACHE_SECS, PushGate, filter_push_event};
pub(crate) use timeline_util::*;
pub(crate) use chat_history_util::*;
pub(crate) use runs_util::*;
pub use device_backup::*;

/// Dispatches incoming RPC methods to the appropriate handler.
pub struct MethodHandler {
    workflow_store: tokio::sync::OnceCell<Arc<crate::workflow::WorkflowStore>>,
    workflow_service: tokio::sync::OnceCell<Arc<crate::workflow::WorkflowService>>,
    registry: Arc<RwLock<AgentRegistry>>,
    home_dir: PathBuf,
    start_time: Instant,
    channel_status: Arc<RwLock<std::collections::HashMap<String, ChannelState>>>,
    heartbeat: RwLock<Option<Arc<duduclaw_agent::HeartbeatScheduler>>>,
    /// Reply context for hot-starting channels after config changes.
    reply_ctx: RwLock<Option<Arc<crate::channel_reply::ReplyContext>>>,
    /// Handles for running channel bot tasks (for hot-stop on remove).
    channel_handles:
        tokio::sync::Mutex<std::collections::HashMap<String, tokio::task::JoinHandle<()>>>,
    /// [M2] Server-side cached pending update (set by check_update, consumed by apply_update).
    pending_update: RwLock<Option<PendingUpdate>>,
    /// User database for multi-user auth (injected after gateway start).
    user_db: RwLock<Option<Arc<UserDb>>>,
    /// License service captured for this handler; standalone callers may inject an owned runtime.
    license_runtime: Option<crate::license_runtime::LicenseRuntime>,
    /// JWT configuration for token issuance (injected after gateway start).
    jwt_config: RwLock<Option<Arc<JwtConfig>>>,
    /// Plugin extension point (NullExtension by default).
    extension: Arc<dyn GatewayExtension>,
    /// Product form-factor restriction injected after gateway start. Both this
    /// value and `DUDUCLAW_EDITION` are always capped by the license.
    edition_override: RwLock<Option<duduclaw_core::EditionProfile>>,
    #[cfg(test)]
    edition_fixture_runtime: RwLock<Option<crate::license_runtime::LicenseRuntime>>,
    /// Test seam: the agent cap `effective_agent_cap` returns (RM-149 tests).
    #[cfg(test)]
    agent_cap_fixture: RwLock<Option<usize>>,
    /// Isolated cost ledger for RPC tests; production keeps the singleton.
    #[cfg(test)]
    cost_telemetry_fixture: std::sync::OnceLock<crate::cost_telemetry::CostTelemetry>,
    /// Active interactive CLI-login sessions ("Dashboard 一鍵登入"), keyed by
    /// session id. Each drives a CLI's native login command in a PTY.
    cli_auth_sessions: RwLock<std::collections::HashMap<String, (String, Arc<crate::cli_auth::AuthSession>)>>,
    /// WP-D: single global "訂閱帳號" setup-token wizard slot. Unlike
    /// `cli_auth_sessions` (many concurrent sessions, one per runtime login),
    /// this wizard is deliberately single-flight — a second `start` cancels
    /// whatever is currently in progress. See `setup_token_wizard.rs`.
    setup_token_session: RwLock<Option<crate::setup_token_wizard::SetupTokenSlot>>,
    /// SQLite-backed cron task store. Injected after gateway starts.
    cron_store: RwLock<Option<Arc<CronStore>>>,
    /// Handle to the running cron scheduler — used to trigger hot reload
    /// after mutating `cron_store`. Injected after gateway starts.
    cron_scheduler: RwLock<Option<Arc<CronScheduler>>>,
    /// Pending OAuth flows awaiting callback (keyed by state nonce).
    mcp_oauth_pending: RwLock<std::collections::HashMap<String, crate::mcp_oauth::PendingOAuth>>,
    /// SQLite-backed task board store. Injected after gateway starts.
    task_store: RwLock<Option<Arc<TaskStore>>>,
    /// SQLite-backed autopilot rule store. Injected after gateway starts.
    autopilot_store: RwLock<Option<Arc<AutopilotStore>>>,
    autopilot_breakers: RwLock<Option<crate::autopilot_engine::BreakerReader>>,
    /// Event broadcast sender for real-time task/activity events.
    event_tx: RwLock<Option<tokio::sync::broadcast::Sender<String>>>,
    /// Typed event broadcast sender consumed by `AutopilotEngine`.
    autopilot_event_tx:
        RwLock<Option<tokio::sync::broadcast::Sender<crate::autopilot_engine::AutopilotEvent>>>,
    /// RFC-23 redaction manager. `None` ⇒ pipeline disabled at this layer.
    redaction_manager: RwLock<Option<Arc<duduclaw_redaction::RedactionManager>>>,
    /// RFC-23 poison state — set when redaction was *requested* but could not
    /// be resolved (unparseable `[redaction]`, manager that refuses to open).
    /// Distinct from `redaction_manager: None`, which is the legitimate
    /// "not configured" state. See DESIGN-redaction-field-rules-2026-09 §12.
    redaction_poison: RwLock<Option<RedactionPoison>>,
    /// Vault GC task paired with the live redaction manager — restarted on
    /// every hot swap so exactly one sweeper runs against the active vault.
    redaction_gc: tokio::sync::Mutex<Option<duduclaw_redaction::GcTask>>,
    /// M1/M60: long-lived SQLite-backed audit/reliability index, lazily opened
    /// once and synced by a background task — so audit/reliability RPCs and the
    /// `/api/reliability/summary` HTTP endpoint reuse one connection instead of
    /// opening a fresh DB + running a full `sync_from_files` on every request.
    audit_index: tokio::sync::OnceCell<Arc<crate::evolution_events::query::AuditEventIndex>>,
    /// SQLite message queue shared with the goal-loop driver (injected after
    /// gateway start). Needed to rebuild the driver on a hot config reload.
    message_queue: RwLock<Option<Arc<crate::message_queue::MessageQueue>>>,
    /// Handles for the long-lived background drivers whose config is read once
    /// at startup (`goal_loop`, `topology_evolution`). Keyed by a stable
    /// `&'static str`. Hot config reload aborts the old handle and re-spawns
    /// with fresh config (same abort+respawn pattern as `channel_handles`).
    driver_handles:
        tokio::sync::Mutex<std::collections::HashMap<&'static str, tokio::task::JoinHandle<()>>>,
    /// Shared registry of per-agent OS filesystem watchers. Lets `agents.update`
    /// hot stop/start one agent's `[os_watch]` watcher without a gateway restart.
    os_watchers: Arc<crate::os_events::OsWatcherRegistry>,
    /// Shared registry of per-agent frontmost (foreground app/window) poll
    /// tasks (P4-3). Symmetric with `os_watchers` — `agents.update` /
    /// `os.settings.update` hot stop/start one agent's polling after a
    /// `frontmost_poll_secs` / `os_native` edit.
    os_frontmost: Arc<crate::os_frontmost::OsFrontmostRegistry>,
    /// Handler-held digital-footprint aggregation tracker (P4-3). Membership is
    /// interior-mutable so `os.settings.update` can hot enable/disable an
    /// agent's `[os_watch] footprint` without a gateway restart. Background
    /// ingest + distill tasks are spawned once in `server.rs`.
    footprint: Arc<crate::footprint_distill::FootprintTracker>,
    /// WP-A9: A3 task-forward-model, shared between the `DispatchEngine`
    /// settle hook (constructed in `server.rs`) and the `GoalLoopDriver`
    /// predict hook (built in `respawn_goal_loop_driver` below) so both
    /// hooks read/write the SAME in-memory statistical-bucket cache instead
    /// of two independently-loaded, never-reconciled copies. `None` unless
    /// `[task_forward_model] enabled = true` at gateway startup (design
    /// §7.3 — this field is never constructed at all when disabled, not
    /// merely inert).
    forward_model: RwLock<Option<Arc<crate::prediction::task_forward_store::TaskForwardModel>>>,
    /// Resident sensing (WP4): shared tick-observation state — the SAME
    /// `Arc<TickHub>` the `tick_source` poll tasks and `AutopilotEngine`
    /// write into (`server.rs` injects it via `set_tick_hub` once, right
    /// after constructing it). `None` until injected, and permanently
    /// `None` when the autopilot engine block never ran (no task/autopilot
    /// store) — `ticks.sources`/`ticks.recent` treat that identically to
    /// "feature never started": zero counts, empty records, never an error.
    tick_hub: RwLock<Option<Arc<crate::tick_source::TickHub>>>,
    /// v1.68: what is needed to respawn the `[[tick.sources]]` poll tasks
    /// after a dashboard edit (bus sender, events store, hub, live handles).
    /// `None` when the autopilot engine block never ran — then a `[tick]`
    /// edit reports `restart_required` instead.
    tick_runtime: tokio::sync::Mutex<Option<tick_sources_rpc::TickRuntime>>,
    /// Live identity cache keyed by `(user_id, acl_generation)`; see
    /// `live_context.rs`.
    live_ctx_cache: Arc<live_context::LiveContextCache>,
}

/// Cached update info from the last `system.check_update` call. [M2][R2:NM1]
#[derive(Clone)]
struct PendingUpdate {
    download_url: String,
    checksum_url: String,
    version: String,
    /// The full check result, kept ONLY when an extension-supplied
    /// [`crate::updater::UpdateProvider`] produced it: that path resolves its
    /// asset at apply time (short-TTL signed URLs), so there is no URL pair to
    /// cache and `apply` needs the whole descriptor back. `None` on the CE
    /// GitHub path, which stays exactly as it was.
    info: Option<crate::updater::UpdateInfo>,
    /// [R2:NM1] TTL — expires after 5 minutes to prevent stale URL replay
    cached_at: Instant,
}

impl PendingUpdate {
    const TTL_SECS: u64 = 300; // 5 minutes

    fn is_expired(&self) -> bool {
        self.cached_at.elapsed().as_secs() > Self::TTL_SECS
    }
}

/// Runtime state for a connected channel.
#[derive(Clone)]
pub struct ChannelState {
    pub connected: bool,
    pub last_event: Option<chrono::DateTime<chrono::Utc>>,
    pub error: Option<String>,
}

impl MethodHandler {
    /// Route `method` to the correct handler and return a [`WsFrame`] response.
    ///
    /// `request_id` is carried through so that all response frames are correctly
    /// correlated with the originating client request.
    ///
    /// In-process entry point: carries no transport facts, so it dispatches
    /// with [`RpcConnInfo::internal`] — `peer: None` (which reads as **not**
    /// loopback, fail-closed) and `pre_auth: false`. Callers that DO own a
    /// socket (`server.rs::handle_socket`) use [`Self::handle_conn`].
    pub async fn handle(&self, method: &str, params: Value, ctx: &UserContext) -> WsFrame {
        self.handle_conn(
            method,
            params,
            ctx,
            crate::power_local::RpcConnInfo::internal(),
        )
        .await
    }

    /// Route `method` with the originating connection's transport facts
    /// attached (peer address + whether the WS handshake carried any
    /// credential). Only `server.rs::handle_socket` has that information;
    /// everything else goes through [`Self::handle`].
    pub async fn handle_conn(
        &self,
        method: &str,
        params: Value,
        ctx: &UserContext,
        conn: crate::power_local::RpcConnInfo,
    ) -> WsFrame {
        // Keep the shared dispatcher off the caller's async state. At -O0
        // its ~21 KiB future is otherwise copied through each outer poll
        // frame and repeated calls can exhaust a default worker stack.
        // v1.81 P1g: one break-glass scope per request — an audited Admin
        // step-up admits that employee to the ACL for this request only —
        // and every successful reply drops other people's Personal
        // employees (unscoped listings hide them).
        let pre_auth = conn.pre_auth;
        Box::pin(crate::personal_visibility::with_break_glass_scope(async move {
            let frame = if pre_auth {
                self.dispatch(method, params, ctx, conn).await
            } else {
                let agent = params.get("agent_id").and_then(Value::as_str).map(str::to_owned);
                crate::model_tier::disclosure::scope(&self.home_dir, ctx, agent.as_deref(),
                    self.dispatch(method, params, ctx, conn)).await
            };
            let frame = if pre_auth { frame } else { self.personal_hide_rows(method, ctx, frame).await };
            if method == "drive_watch.list" {
                if drive_watch_rpc::audit_list_response(&self.home_dir, ctx, &frame).is_err() {
                    return WsFrame::error_response("", "audit unavailable");
                }
            }
            frame
        }))
        .await
    }

    /// Internal dispatch — returns a WsFrame with placeholder id (overwritten by caller).
    async fn dispatch(
        &self,
        method: &str,
        params: Value,
        ctx: &UserContext,
        conn: crate::power_local::RpcConnInfo,
    ) -> WsFrame {
        // Move the credential into a zeroizing owner before any early-return
        // gate. Secret-bearing requests never reach the extension clone.
        let mut params = params;
        if matches!(method.split('.').next(), Some("wiki" | "shared_wiki"))
            && duduclaw_memory::wiki_path::canonicalize_wiki_arguments(&mut params).is_err()
        {
            return WsFrame::error_response("", "Invalid wiki page id");
        }
        let credential_request = if method.split('.').next() == Some("transcription_credentials") {
            Some(transcription_credentials_rpc::Request::take(method, params.take()))
        } else { None };
        if method == "system.update_config"
            && transcription_credentials_rpc::reject_generic_credentials(&mut params) {
            return WsFrame::error_response("", "請使用專用的會議轉錄憑證設定操作。");
        }

        // ── Pre-auth connection gate (appliance lock screen) ─────────────
        // Runs before EVERY other gate, including the forced-password-change
        // and edition gates below: those two answer "may this identity do
        // that?", and a pre-auth connection has no identity at all. A WS
        // connection that completed the handshake with no credential
        // (`server.rs::handle_socket`, which only grants that on an appliance
        // over loopback) may reach exactly ONE method — see
        // `power_local::PRE_AUTH_ALLOWED_METHOD` and that module's header for
        // why a login-free power control is the right call on a lock screen.
        if conn.pre_auth && !crate::power_local::is_pre_auth_allowlisted(method) {
            return login_required_reject_frame();
        }

        // Bootstrap and legacy token connections share user_id "system".
        // Interactive login can print a long-lived provider token, so real
        // WebSocket sessions need an individually identified Dashboard user.
        if ctx.user_id == "system" && conn.peer.is_some()
            && (method.starts_with("auth.cli_login.")
                || method.starts_with("accounts.setup_token_"))
        {
            return WsFrame::error_response("", "請使用 Dashboard 帳號登入後再連接 CLI。");
        }

        if ctx.user_id == "system" && conn.peer.is_some() && !conn.pre_auth {
            let personal=self.resolve_edition_profile().await.is_personal();
            if !matches!(crate::mfa::enforced(&self.home_dir,personal),Ok(false)) {
                return WsFrame::error_response("", "已要求雙因素驗證，請使用帳號重新登入。");
            }
        }

        // ── Live identity ───────────────────────────────────────────────
        // The JWT proves who the caller is; what they may do is read from
        // users.db now (`live_context.rs`), so an unbinding, a demotion or a
        // suspension reaches an open connection on its very next call.
        // Pre-auth connections have no identity to refresh.
        let odoo_browser_admin = matches!(method, "odoo.access_get" | "odoo.access_set" | "odoo.agent_access_set");
        let live_ctx;
        let ctx = if conn.pre_auth {
            ctx
        } else {
            match self.live_context(ctx).await {
                Ok(live) => {
                    live_ctx = live;
                    &live_ctx
                }
                Err(_) if odoo_browser_admin => return odoo_access_rpc::browser_admin_required(),
                Err(frame) => return frame,
            }
        };

        if let Err(frame) = self.member_key_gate(method, &params, ctx).await {
            return if odoo_browser_admin { odoo_access_rpc::browser_admin_required() } else { frame };
        }

        // ── Forced password-change gate ─────────────────────────────────
        // Runs FIRST — before the edition gate, before the plugin extension
        // dispatch, before the method match. Which features exist has no
        // bearing on whether this account may use them yet: a caller flagged
        // `must_change_password` gets exactly the self-service allowlist in
        // `is_password_change_allowlisted`, full stop. See that function's
        // doc comment for why the WS handshake itself no longer refuses these
        // callers (TODO-bootstrap-admin-ws-deadlock.md).
        if ctx.requires_password_change() && !is_password_change_allowlisted(method) {
            return must_change_password_reject_frame();
        }

        // ── Edition gate (G2) ────────────────────────────────
        // The single server-side chokepoint for the Enterprise-only RPC
        // surface. It runs BEFORE the extension dispatch and before the method
        // match, so no plugin, legacy route alias or hand-written WebSocket
        // client can reach a multi-person management surface from a Personal
        // install. `is_enterprise_only_method` carries the list + rationale;
        // the (cheap, allocation-free) string test comes first so the ordinary
        // RPC path never pays for edition resolution.
        if is_enterprise_only_method(method) && self.resolve_edition_profile().await.is_personal() {
            return enterprise_only_reject_frame();
        }

        // ── Personal employee private data (v1.81 P1) ───────────────────
        // Protected mode only: a Personal employee's conversations, memory,
        // agent files and wiki are readable by its owner; an Admin needs a
        // fresh step-up and is audited; team grants never reach them. Runs
        // before any handler or extension sees the call. P1b adds the work
        // record (tasks, activity, timeline, decisions, canvas), gated on
        // `agent_id` or on the employee of `task_id`.
        if let Err(frame) = self.personal_gates_for_params(method, &mut params, ctx).await {
            return frame;
        }
        // v1.81 P1g: default deny — after the gates above (whose audited
        // step-ups admit their employee for this request), any request that
        // still names another person's Personal employee is refused unless
        // the method is on the explicit metadata / management allowlist.
        if let Err(frame) = self.personal_default_deny(method, &params, ctx).await {
            return frame;
        }

        if method.split('.').next() == Some("owner_asks") {
            return boxed_frame(|| self.handle_owner_asks(method, params, ctx)).await;
        }

        if method.split('.').next() == Some("member_notifications") {
            return boxed_frame(|| self.handle_member_notifications(method, params, ctx)).await;
        }

        // Migration review is gateway-owned; plugins cannot replace its gates.
        if method.split('.').take(2).eq(["migration", "confirmations"]) {
            if let Err(error) = acl::require_role(ctx, UserRole::Admin) {
                return WsFrame::error_response("", &error);
            }
            return boxed_frame(|| self.handle_migration_confirmations(method, params, ctx)).await;
        }

        // Recording lifecycle is host authority and must stay available under
        // D8. Extensions cannot replace its fresh dashboard-role checks.
        if matches!(method, "isolation.recording_status" | "isolation.recording_stop") {
            return boxed_frame(|| self.handle_isolation_recording(method, params, ctx)).await;
        }
        // Connector routes are isolation authority; no extension sees the namespace.
        if isolation_connectors_rpc::owns(method) {
            if let Err(error) = acl::require_role(ctx, UserRole::Admin) {
                return WsFrame::error_response("", &error);
            }
            return boxed_frame(|| self.handle_isolation_connectors(method, params, ctx)).await;
        }
        // Protected employee proposals are isolation authority too: the
        // handler applies the per-method role (self-service or Admin + step-up).
        if isolation_employee_rpc::owns(method) {
            return boxed_frame(|| self.handle_isolation_employee(method, params, ctx)).await;
        }

        // Tier policy is gateway-owned; unregistered methods never reach extensions.
        if method.split('.').next() == Some("model_tiers") || method == "me.model_cap" {
            return boxed_frame(|| self.handle_model_tiers_rpc(method, params, ctx)).await;
        }

        // Session administration cannot be replaced by an extension. The
        // handler rechecks the explicit Admin role in the DB transaction so
        // denied requests are audited together with their target.
        if method.starts_with("sessions.") || method == "users.revoke_sessions" {
            if session_policy_rpc::minimum_role(method) != Some(UserRole::Admin) {
                return WsFrame::error_response("", "不允許此操作。");
            }
            return boxed_frame(|| self.handle_session_policy_rpc(method, params, ctx)).await;
        }

        // MFA is a gateway-owned authentication namespace, never delegated to
        // plugins. Every allowed method has an explicit authorization entry.
        if method.split('.').next() == Some("mfa") || matches!(method, "users.mfa_reset" | "users.mfa_enrollment_code") {
            let Some(role) = mfa_rpc::minimum_role(method) else {
                return WsFrame::error_response("", "不允許此操作。");
            };
            if let Err(e) = acl::require_role(ctx, role) {
                if method == "users.mfa_reset" {
                    // RM-136: a refused reset is recorded like an allowed one
                    // (outbox row or direct audit, via the attempt guard).
                    let db = self.user_db.read().await.clone();
                    let attempt = mfa_reset_rpc::ResetAttempt::begin(&self.home_dir, db, ctx, &params);
                    drop(attempt.refuse(duduclaw_auth::mfa::AdminResetRefusal::ActorNotAdmin));
                }
                return WsFrame::error_response("", &e);
            }
            return boxed_frame(|| self.dispatch_org(method, params, ctx, conn)).await;
        }

        // Company tool definitions can contain credentials. Reserve the whole
        // namespace before extension dispatch, including unknown methods.
        if method.split('.').next() == Some("company_tools") || method.split('.').take(2).eq(["me", "tools"]) {
            return boxed_frame(|| self.dispatch_org(method, params, ctx, conn)).await;
        }

        // Customer identity is gateway-owned; extensions never intercept uploads.
        if method.split('.').next() == Some("company") {
            let Some(role) = company_rpc::minimum_role(method) else {
                return WsFrame::error_response("", "不支援此公司資訊操作。");
            };
            if let Err(e) = acl::require_role(ctx, role) {
                company_rpc::audit(&self.home_dir, &ctx.user_id, method, "refused");
                return WsFrame::error_response("", &e);
            }
            return boxed_frame(|| self.handle_company(method, params, ctx)).await;
        }

        // Receipt access is gateway-owned and cannot be delegated to extensions.
        if method.split('.').next() == Some("conversation_receipts") {
            return boxed_frame(|| self.handle_receipt_audit(method, params, ctx)).await;
        }

        if standing_send_rpc::owns(method) {
            if let Err(e) = acl::require_role(ctx, standing_send_rpc::minimum_role(method)) {
                return WsFrame::error_response("", &e);
            }
            return boxed_frame(|| self.handle_standing_send_rpc(method, params, ctx)).await;
        }

        if method.split('.').take(2).eq(["me", "approvals"]) {
            if !matches!(method, "me.approvals.list" | "me.approvals.get" | "me.approvals.decide") {
                return WsFrame::error_response("", "unknown owner confirmation method");
            }
            if let Err(e) = acl::require_role(ctx, UserRole::Employee) {
                return WsFrame::error_response("", &e);
            }
            return boxed_frame(|| self.handle_owner_approvals_rpc(method, params, ctx)).await;
        }

        // RM-143 is available in both editions. Reserve the entire namespace
        // before extensions; no unknown member may bypass the JWT session gate.
        if method.split('.').take(2).eq(["me", "chat_link"]) {
            let Some(role) = chat_link_rpc::minimum_role(method) else {
                return WsFrame::error_response("", "不支援此聊天連結操作。");
            };
            if let Err(e) = acl::require_role(ctx, role) {
                return WsFrame::error_response("", &e);
            }
            return boxed_frame(|| self.handle_chat_link_rpc(method, params, ctx)).await;
        }

        if method.split('.').take(2).eq(["approvals", "confirm_policy"]) {
            let Some(role) = confirm_policy_rpc::minimum_role(method) else {
                return WsFrame::error_response("", "不支援此確認方式操作。");
            };
            if ctx.role != role {
                return WsFrame::error_response("", "只有管理員可以設定確認方式。");
            }
            return boxed_frame(|| self.handle_confirm_policy_rpc(method, params, ctx)).await;
        }

        if method.split('.').take(2).eq(["approvals", "chat_admin"]) {
            let Some(role) = chat_admin_settings_rpc::minimum_role(method) else {
                return WsFrame::error_response("", "不支援此聊天核准操作。");
            };
            if ctx.role != role {
                return WsFrame::error_response("", "只有管理員可以設定聊天核准。");
            }
            return boxed_frame(|| self.handle_chat_admin_settings_rpc(method, params, ctx)).await;
        }

        // RM-039 "my memory" is gateway-owned self-service: an extension must
        // never answer it, and every method has an explicit role entry. The
        // handler scopes reads/deletes to own subjects or verified conversations.
        if method.starts_with("me.memory.") {
            let Some(role) = my_memory_rpc::minimum_role(method) else {
                return WsFrame::error_response("", "不支援此操作。");
            };
            if let Err(e) = acl::require_role(ctx, role) {
                return WsFrame::error_response("", &e);
            }
            return boxed_frame(|| self.handle_my_memory_rpc(method, params, ctx)).await;
        }

        // Google sign-in administration must never reach extension handlers.
        // The role floor also covers unknown operations in reserved namespaces.
        if let Some(role) = gates::google_signin_minimum_role(method) {
            if acl::require_role(ctx, role).is_err() {
                return google_signin_rpc::signin_error("signin_admin_required");
            }
            return boxed_frame(|| self.dispatch_org(method, params, ctx, conn)).await;
        }

        // Google onboarding, client JSON import, and Personal multi-account
        // management are gateway-owned; secret-bearing payloads never reach
        // extension handlers, and unknown namespace members fail closed.
        if google_onboarding_rpc::owns(method) {
            return boxed_frame(|| self.handle_google_onboarding_rpc(method, params, ctx)).await;
        }

        // Invitations are gateway-owned authentication methods. An extension
        // must never replace their Admin checks or inspect a returned link.
        // Reserved namespace fallbacks are Admin-only and stay in core dispatch,
        // which rejects unknown methods before any extension can claim them.
        if let Some(role) = user_invites_rpc::minimum_role(method)
            .or_else(|| members_rpc::minimum_role(method))
            .or_else(|| onboarding_rpc::minimum_role(method)) {
            if let Err(e) = acl::require_role(ctx, role) {
                return WsFrame::error_response("", &e);
            }
            return boxed_frame(|| self.dispatch_org(method, params, ctx, conn)).await;
        }

        if method == "users.create" && params.get("invite").and_then(Value::as_bool) == Some(true) {
            return boxed_frame(|| self.dispatch_org(method, params, ctx, conn)).await;
        }

        // Watches are gateway-owned; extensions cannot replace the role gate.
        if method.split('.').next() == Some("drive_watch") {
            return boxed_frame(|| self.handle_drive_watch_rpc(method, params, ctx)).await;
        }

        // Website passwords belong only to the gateway. Route before plugin
        // dispatch so no extension receives a clone of credential values.
        if method.split('.').next() == Some("website_credentials") {
            if let Err(e) = acl::require_role(ctx, UserRole::Admin) {
                website_credentials_rpc::audit(&self.home_dir, method, &ctx.user_id, None, "refused");
                return WsFrame::error_response("", &e);
            }
            return boxed_frame(|| self.handle_website_credentials(method, params, ctx)).await;
        }

        // RM-134 dashboard MCP API keys are gateway-owned bearer secrets too.
        // The whole namespace is Admin-only; a refused mutation is audited,
        // and an unknown member is refused by the handler. The gate, the
        // refusal audit and the handler run in ONE boxed frame so nothing of
        // this branch is embedded in the shared dispatcher future.
        if method.split('.').next() == Some("mcp_keys") {
            return boxed_frame(|| self.route_mcp_keys_rpc(method, params, ctx)).await;
        }

        // Personal Odoo secrets never pass through extension dispatch.
        if odoo_member_rpc::owns(method) {
            return boxed_frame(|| self.dispatch_org(method, params, ctx, conn)).await;
        }

        // RM-064 status credentials are gateway-owned bearer secrets. Route
        // before extension dispatch so no plugin sees a freshly issued one.
        // Pin parameters contain fresh credentials; never pass them to extensions.
        if method.split('.').next() == Some("skill_trust") {
            return boxed_frame(|| self.dispatch_ops(method, params, ctx, conn)).await;
        }
        if matches!(method, "member_keys.policy_get" | "member_keys.policy_set") {
            return boxed_frame(|| self.handle_member_keys_policy_rpc(method, params, ctx)).await;
        }
        if member_keys_rpc::owns(method) {
            return boxed_frame(|| self.handle_member_keys_rpc(method, params, ctx, conn)).await;
        }
        if let Some(role) = status_tokens_rpc::minimum_role(method) {
            if let Err(e) = acl::require_role(ctx, role) {
                return WsFrame::error_response("", &e);
            }
            return boxed_frame(|| self.handle_status_tokens_rpc(method, params, ctx)).await;
        }

        // Compliance exports are gateway-owned. An extension must never
        // replace their Admin checks or receive report parameters.
        if method == "compliance.generate" {
            if let Err(e) = acl::require_role(ctx, UserRole::Admin) {
                return WsFrame::error_response("", &e);
            }
            return boxed_frame(|| self.dispatch_system(method, params, ctx, conn)).await;
        }

        // Apply the employee-dashboard namespace floor before an extension
        // can handle a method. Unregistered methods in these namespaces are
        // Admin-only; the normal handlers retain all record-level checks.
        if let Some(role) = dashboard_scope::minimum_role(method) {
            if let Err(e) = acl::require_role(ctx, role) {
                return WsFrame::error_response("", &e);
            }
        }

        // Thread ownership and binding checks are gateway-owned; extensions
        // cannot intercept either registered methods or future namespace members.
        if method.split('.').take(2).eq(["chat", "threads"]) {
            return boxed_frame(|| self.dispatch_org(method, params, ctx, conn)).await;
        }

        // Cleanup is gateway-owned, including unknown namespace members.
        if grok_leftovers_rpc::owns(method) {
            return boxed_frame(|| self.handle_grok_leftovers(method, params, ctx)).await;
        }

        // Diagnostic inputs stay in core dispatch, never in extension hooks.
        if redaction_leak_test_rpc::owns(method) {
            return boxed_frame(|| self.handle_redaction_leak_test(method, params, ctx)).await;
        }

        // Key operations are gateway-owned: extensions cannot bypass step-up.
        if redaction_keys_rpc::owns(method) {
            return boxed_frame(|| self.handle_redaction_keys(method, params, ctx)).await;
        }

        // Gateway-owned member creation: unknown methods cannot fall through
        // to an extension, even for an Admin. Only explicitly registered RPCs run.
        if self_create_member_rpc::owns(method) {
            return boxed_frame(|| self.handle_self_create_member(method, params, ctx)).await;
        }

        if let Some(request) = credential_request {
            if let Err(e) = acl::require_role(ctx, UserRole::Admin) {
                request.audit(&self.home_dir, &ctx.user_id, "refused");
                return WsFrame::error_response("", &e);
            }
            return boxed_frame(|| self.handle_transcription_credentials(request, ctx)).await;
        }

        // Raw TOML submissions may contain rejected credential values too.
        // Keep validation and the Admin gate ahead of extension dispatch.
        if method == "config.raw.set" {
            if let Err(e) = acl::require_role(ctx, UserRole::Admin) {
                return WsFrame::error_response("", &e);
            }
            return boxed_frame(|| self.handle_config_raw_set(params, ctx)).await;
        }

        // A2A is gateway-owned and uses the live identity/password gates above.
        if let Some(operation) = method.strip_prefix("a2a.") {
            // Only the authenticated HTTP adapter supplies this internal call;
            // dashboard sockets must not bypass version/body/signature rules.
            if conn.peer.is_some() {
                return WsFrame::error_response("", "A2A requires the HTTP endpoint");
            }
            return boxed_frame(|| self.handle_a2a_rpc(operation, params, ctx)).await;
        }

        // Core dispatch always runs first. Only the terminal unknown-method
        // arm may consult the registered extension, without cloning secrets.
        if let Some(frame) = boxed_frame(|| self.dispatch_kb(method, &params, ctx)).await {
            return frame;
        }
        if let Some(frame) = boxed_frame(|| self.dispatch_agent_channels(method, &params, ctx)).await {
            return frame;
        }
        // Each dispatch layer must own only its handlers, not the futures of
        // every later layer. Even an approvals call otherwise reserves the
        // stack used by unrelated runtime/spawn handlers along the fallthrough.
        boxed_frame(|| self.dispatch_core(method, params, ctx, conn)).await
    }
}

mod mfa_rpc;
// RM-136: `users.mfa_reset` rules adapter (second factor, 7 days, audit).
mod mfa_reset_rpc;
pub(crate) use mfa_reset_rpc::drain_reset_audit_outbox;
#[cfg(test)]
pub(crate) use mfa_reset_rpc::{RESET_AUDIT_EVENT as RESET_AUDIT_EVENT_FOR_TESTS, test_support::pending as reset_outbox_pending_for_tests};
mod migration_confirmations_rpc;
mod migration_authority;
pub(crate) use migration_authority::employee::resolve_confirmed_employee;
#[cfg(any(test, feature = "test-support"))]
pub(crate) use migration_authority::employee::{save_confirmed_receipt, save_confirmed_receipt_gated};
#[cfg(test)]
pub(crate) use migration_authority::{GatewayAuthority, MigrationAuthorityBackend, employee::EmployeeCommit};
pub(crate) use migration_authority::stage_import_proposals;
mod session_policy_rpc;
mod a2a_rpc;
