//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

use super::*;

impl MethodHandler {
    pub(crate) async fn dispatch_knowledge(
        &self,
        method: &str,
        params: Value,
        ctx: &UserContext,
        conn: crate::power_local::RpcConnInfo,
    ) -> WsFrame {
        // Credentials and login sessions are security-sensitive. The WebSocket
        // handshake context can outlive a role change or account deletion, so
        // resolve these methods against the current authority on every call.
        let live_ctx = if method.starts_with("accounts.") || method.starts_with("auth.cli_login.") {
            if ctx.user_id == "system" && conn.legacy_admin_authenticated {
                Some(ctx.clone())
            } else {
                match crate::review_evidence::audience::trusted_dashboard_principal(
                    &self.home_dir,
                    &ctx.user_id,
                ) {
                    Ok(live) => Some(live),
                    Err(_) => return WsFrame::error_response("", "permission denied"),
                }
            }
        } else {
            None
        };
        let ctx = live_ctx.as_ref().unwrap_or(ctx);
        // ── ACL macros ───────────────────────────────────────
        // Helper: require minimum role, return error frame on failure.
        macro_rules! require_admin {
            () => {
                if let Err(e) = acl::require_role(ctx, UserRole::Admin) {
                    return WsFrame::error_response("", &e);
                }
            };
        }
        macro_rules! require_manager {
            () => {
                if let Err(e) = acl::require_role(ctx, UserRole::Manager) {
                    return WsFrame::error_response("", &e);
                }
            };
        }
        // Helper: check agent access from params, return error frame on failure.
        macro_rules! check_agent {
            ($min_level:expr) => {
                match acl::extract_and_check_agent(ctx, &params, $min_level) {
                    Ok(id) => id,
                    Err(e) => return WsFrame::error_response("", &e),
                }
            };
        }
        // Helper for list/filter RPCs that accept an OPTIONAL `agent_id` filter.
        // Admins may list across all agents; non-admins must scope the query to
        // an agent they are bound to (otherwise they could enumerate other
        // teams' tasks/activity). Mirrors the agent-binding intent of memory.*.
        macro_rules! check_agent_filter {
            ($min_level:expr) => {
                // v1.81 P1g: an Admin naming another person's Personal
                // employee is refused too (the ACL no longer lets the role
                // through); an unscoped Admin listing drops those rows.
                if ctx.is_admin()
                    && params.get("agent_id").and_then(|v| v.as_str()).is_some_and(|id| !id.is_empty() && ctx.hides_agent(id))
                {
                    return WsFrame::error_response("", "permission denied");
                }
                if !ctx.is_admin() {
                    match params.get("agent_id").and_then(|v| v.as_str()) {
                        Some(id) if !id.is_empty() => {
                            if let Err(e) = acl::require_agent_access(ctx, id, $min_level) {
                                return WsFrame::error_response("", &e);
                            }
                        }
                        _ => {
                            return WsFrame::error_response("", "agent_id parameter is required");
                        }
                    }
                }
            };
        }

        match method {
            // CLI-store credentials (grok/codex/gemini) — presence-only view
            // of each CLI's own credential file, so subscription logins that
            // never become rotator accounts still show on the accounts page.
            "accounts.cli_credentials" => {
                require_manager!();
                boxed_frame(|| self.handle_accounts_cli_credentials()).await
            }
            "accounts.rotate" => {
                require_admin!();
                boxed_frame(|| self.handle_accounts_rotate(params)).await
            }
            "accounts.health" => {
                require_admin!();
                boxed_frame(|| self.handle_accounts_health()).await
            }
            "accounts.add" => {
                require_admin!();
                // Subscription-risk gate: an `oauth` account is a consumer-
                // subscription token DuDuClaw would store. API keys pass.
                if params.get("type").and_then(|v| v.as_str()) == Some("oauth") {
                    let provider = params
                        .get("provider")
                        .and_then(|v| v.as_str())
                        .unwrap_or("anthropic");
                    let account_id = params.get("id").and_then(|v| v.as_str());
                    if let Err(frame) = crate::subscription_risk_gate::require_acceptance(
                        &self.home_dir,
                        &params,
                        ctx,
                        crate::subscription_risk_gate::Surface::AccountsAddOauth,
                        provider,
                        account_id,
                    ) {
                        return frame;
                    }
                }
                boxed_frame(|| self.handle_accounts_add_authorized(params, ctx, conn)).await
            }
            "accounts.update_budget" => {
                require_admin!();
                boxed_frame(|| self.handle_accounts_update_budget_authorized(params, ctx, conn)).await
            }
            "accounts.update" => {
                require_admin!();
                boxed_frame(|| self.handle_accounts_update_authorized(params, ctx, conn)).await
            }
            "accounts.remove" => {
                require_admin!();
                boxed_frame(|| self.handle_accounts_remove_authorized(params, ctx, conn)).await
            }
            // Interactive CLI login ("Dashboard 一鍵登入") — drives the CLI's
            // native login in a PTY and streams it to the dashboard.
            "auth.cli_login.start" => {
                require_admin!();
                // Subscription-risk gate: every runtime with a scriptable
                // login signs in a consumer account. Unknown runtimes and
                // runtimes without a login fall through to the handler's own
                // refusal. See `subscription_risk_gate`.
                let runtime = params
                    .get("runtime")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let has_login = duduclaw_core::types::RuntimeType::parse(&runtime)
                    .and_then(crate::cli_auth::spec_for)
                    .is_some();
                if has_login
                    && let Err(frame) = crate::subscription_risk_gate::require_acceptance(
                        &self.home_dir,
                        &params,
                        ctx,
                        crate::subscription_risk_gate::Surface::CliLoginStart,
                        &runtime,
                        None,
                    )
                {
                    return frame;
                }
                boxed_frame(|| self.handle_cli_login_start(params, ctx, conn)).await
            }
            "auth.cli_login.input" => {
                require_admin!();
                boxed_frame(|| self.handle_cli_login_input(params, ctx, conn)).await
            }
            "auth.cli_login.status" => {
                require_admin!();
                boxed_frame(|| self.handle_cli_login_status(params, ctx)).await
            }
            "auth.cli_login.cancel" => {
                require_admin!();
                boxed_frame(|| self.handle_cli_login_cancel(params, ctx)).await
            }
            "auth.cli_login.finalize" => {
                require_admin!();
                boxed_frame(|| self.handle_cli_login_finalize(params, ctx, conn)).await
            }
            // WP-D: "訂閱帳號" device-code-style setup wizard — a guided,
            // single-flight, pre-validated specialization of the generic
            // `auth.cli_login.*` flow above, scoped to Claude subscription
            // accounts on headless boxes. No appliance gate: useful on
            // desktop too. See `setup_token_wizard.rs`.
            "accounts.setup_token_start" => {
                require_admin!();
                // Subscription-risk gate: this wizard captures a Claude
                // subscription token. See `subscription_risk_gate`.
                if let Err(frame) = crate::subscription_risk_gate::require_acceptance(
                    &self.home_dir,
                    &params,
                    ctx,
                    crate::subscription_risk_gate::Surface::SetupTokenStart,
                    "anthropic",
                    None,
                ) {
                    return frame;
                }
                boxed_frame(|| self.handle_accounts_setup_token_start(ctx, conn)).await
            }
            "accounts.setup_token_submit" => {
                require_admin!();
                boxed_frame(|| self.handle_accounts_setup_token_submit(params, ctx, conn)).await
            }
            "accounts.setup_token_status" => {
                require_admin!();
                boxed_frame(|| self.handle_accounts_setup_token_status(params, ctx)).await
            }
            "accounts.setup_token_cancel" => {
                require_admin!();
                boxed_frame(|| self.handle_accounts_setup_token_cancel(params, ctx)).await
            }

            // ── Memory (agent-scoped, H2 fix) ────────────────
            "memory.forget_batch_retry" => {
                if crate::approval::operator_cli_gate::require_admin_decider(&self.home_dir, ctx).is_err() {
                    return WsFrame::error_response("", "permission denied");
                }
                let Some(id) = params.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                    return WsFrame::error_response("", "id is required");
                };
                match crate::disconnect_forget::retry(&self.home_dir, id) {
                    Ok(value) => WsFrame::ok_response("", value),
                    Err(error) => WsFrame::error_response("", &error),
                }
            }
            "memory.forget_receipts_list" | "memory.forget_receipts_get" => {
                if crate::approval::operator_cli_gate::require_admin_decider(&self.home_dir, ctx).is_err() {
                    return WsFrame::error_response("", "permission denied");
                }
                let id = if method.ends_with("_get") {
                    match params.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        Some(id) => Some(id),
                        None => return WsFrame::error_response("", "id is required"),
                    }
                } else { None };
                match crate::disconnect_forget::receipts(&self.home_dir, id) {
                    Ok(value) => WsFrame::ok_response("", value),
                    Err(error) => WsFrame::error_response("", &error),
                }
            }
            "memory.search" => {
                let agent = check_agent!(AccessLevel::Viewer);
                if let Err(frame) = self.member_key_memory_gate(ctx, &agent).await { return frame; }
                boxed_frame(|| self.handle_memory_search(params)).await
            }
            "memory.browse" => {
                let agent = check_agent!(AccessLevel::Viewer);
                if let Err(frame) = self.member_key_memory_gate(ctx, &agent).await { return frame; }
                boxed_frame(|| self.handle_memory_browse(params)).await
            }
            "memory.key_facts" => {
                let agent = check_agent!(AccessLevel::Viewer);
                if let Err(frame) = self.member_key_memory_gate(ctx, &agent).await { return frame; }
                boxed_frame(|| self.handle_memory_key_facts(params)).await
            }
            // Freshness histogram + top-N + accumulation trend for the memory
            // page's decay visualisation. Read-only aggregate over the same
            // rows `memory.browse` lists.
            "memory.decay_overview" => {
                let _ = check_agent!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_memory_decay_overview(params)).await
            }
            // F1 Temporal Memory (v1.19.0): supersession chain + point-in-time.
            "memory.history" => {
                let agent = check_agent!(AccessLevel::Viewer);
                if let Err(frame) = self.member_key_memory_gate(ctx, &agent).await { return frame; }
                boxed_frame(|| self.handle_memory_history(params)).await
            }
            "memory.at" => {
                let _ = check_agent!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_memory_at(params)).await
            }
            // D6 alias — the D1 point-in-time lookup is also exposed under the
            // engine method name so the curation UI reads consistently.
            "memory.get_at" => {
                let _ = check_agent!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_memory_at(params)).await
            }
            // D6 HITL knowledge-graph curation (2026-07): SPO graph export for
            // the force-directed viewer + a destructive by-origin rollback.
            "memory.graph" => {
                let _ = check_agent!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_memory_graph(params)).await
            }
            // Destructive: expire every currently-valid fact from one source.
            // Owner access to the agent + Manager role (dashboard-local only).
            "memory.invalidate_origin" => {
                require_manager!();
                let _ = check_agent!(AccessLevel::Owner);
                boxed_frame(|| self.handle_memory_invalidate_origin(params)).await
            }
            // Destructive but recoverable: forget one entry (archived, not
            // dropped). Owner access mirrors `memory.invalidate_origin`; the
            // role bar is Employee-and-up because forgetting a single wrong
            // memory is routine hygiene for whoever owns the AI staff member,
            // not an admin-only rollback.
            "memory.forget" => {
                let _ = check_agent!(AccessLevel::Owner);
                boxed_frame(|| self.handle_memory_forget(params)).await
            }

            // ── Wiki (agent-scoped — HS4 fix, mirrors memory.*) ───────
            // Each arm reads `agent_id` from params; an Employee bound only to
            // agent A must not be able to read agent B's private wiki/SOPs.
            "wiki.pages" => {
                let _ = check_agent!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_wiki_pages(params)).await
            }
            "wiki.read" => {
                let _ = check_agent!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_wiki_read(params)).await
            }
            // WP5c curation station — the auto-filing audit surface.
            // Listing is read-only (Viewer); the three state-changing actions
            // need Owner access to the agent, mirroring `memory.forget`:
            // promoting / removing / sharing an AI staff member's knowledge is
            // routine hygiene for whoever owns them, not an admin-only lever.
            "wiki.auto_pages" => {
                let _ = check_agent!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_wiki_auto_pages(params)).await
            }
            "wiki.promote" => {
                require_manager!();
                let _ = check_agent!(AccessLevel::Owner);
                boxed_frame(|| self.handle_wiki_promote(params)).await
            }
            "wiki.archive" => {
                let _ = check_agent!(AccessLevel::Owner);
                boxed_frame(|| self.handle_wiki_archive(params)).await
            }
            // v1.84.0 (review H2): sharing publishes a page to every AI
            // staff member, so it needs the same Manager + Owner bar as the
            // promotion it requires (`handle_wiki_share` shares promoted
            // pages only).
            "wiki.share" => {
                require_manager!();
                let _ = check_agent!(AccessLevel::Owner);
                boxed_frame(|| self.handle_wiki_share(params)).await
            }
            "wiki.search" => {
                let _ = check_agent!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_wiki_search(params)).await
            }
            "wiki.lint" => {
                let _ = check_agent!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_wiki_lint(params)).await
            }
            "wiki.stats" => {
                let _ = check_agent!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_wiki_stats(params)).await
            }
            // Phase 4: trust feedback inspection + manual override.
            // Trust state exposes per-conversation citation history that
            // can correlate with user activity → manager+ only (review H1).
            "wiki.trust_audit" => {
                require_manager!();
                boxed_frame(|| self.handle_wiki_trust_audit(params)).await
            }
            "wiki.trust_override" => {
                require_admin!();
                boxed_frame(|| self.handle_wiki_trust_override(params)).await
            }
            "wiki.trust_history" => {
                require_manager!();
                boxed_frame(|| self.handle_wiki_trust_history(params)).await
            }

            // ── Shared Wiki ─────────────────────────────────
            "shared_wiki.pages" => boxed_frame(|| self.handle_shared_wiki_pages(ctx)).await,
            "shared_wiki.read" => boxed_frame(|| self.handle_shared_wiki_read(params, ctx)).await,
            "shared_wiki.search" => boxed_frame(|| self.handle_shared_wiki_search(params, ctx)).await,
            "shared_wiki.stats" => boxed_frame(|| self.handle_shared_wiki_stats(ctx)).await,

            // ── I-5: cross-source content search (⌘K backend) ──
            // Aggregates conversations / artifacts / memory / wiki behind one
            // bounded query. Admins may search across every agent;
            // non-admins must scope to a bound agent (mirrors
            // `chat.sessions.list` / `memory.*` — no enumerating other
            // teams' conversations or knowledge).
            "search.query" => {
                check_agent_filter!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_search_query(params, ctx)).await
            }

            // ── Skills (open to all) ─────────────────────────
            // B8: filtered to the employees the caller may view (read live).
            // Per-account history, with live Viewer access and callable-skill filtering.
            "skills.recent" => boxed_frame(|| self.handle_skills_recent(params, ctx)).await,
            "skills.list" => boxed_frame(|| self.handle_skills_list(params, ctx)).await,
            // B8: per-employee switches and removal — Owner of each named
            // employee (or admin), checked live inside the handlers.
            "skills.set_enabled" => boxed_frame(|| self.handle_skills_set_enabled(params, ctx)).await,
            "skills.remove" => boxed_frame(|| self.handle_skills_remove(params, ctx)).await,
            "skills.archived" => boxed_frame(|| self.handle_skills_archived(params, ctx)).await,
            "skills.restore" => boxed_frame(|| self.handle_skills_restore(params, ctx)).await,
            "skills.search" => boxed_frame(|| self.handle_skills_search(params, ctx)).await,
            "skills.content" => {
                use crate::dept_grants::{department_grant_allows, DeptGrantView, GrantAction, GrantGroup};
                // Match extract_and_check_agent's extraction and original denial.
                let agent_id = match params.get("agent_id").and_then(|v| v.as_str()) {
                    Some(id) => id,
                    None => return WsFrame::error_response("", "missing agent_id parameter"),
                };
                let view = DeptGrantView::load(self, ctx).await;
                if let Err(e) = acl::require_agent_access(ctx, agent_id, AccessLevel::Viewer) {
                    if !department_grant_allows(&view, agent_id, GrantGroup::Skills, GrantAction::Read) {
                        return WsFrame::error_response("", &e);
                    }
                }
                boxed_frame(|| self.handle_skills_content(params)).await
            }
            // Read-only preview (fetch + security scan, no mutation): any
            // authenticated user may scan a skill before requesting install.
            "skills.vet" => boxed_frame(|| self.handle_skills_vet(params)).await,
            "skills.install" => {
                use crate::dept_grants::{department_grant_allows, record_grant_use, DeptGrantView, GrantAction, GrantGroup};
                let scope = params.get("scope").and_then(Value::as_str).unwrap_or("").to_owned();
                let delegated = ctx.role != UserRole::Admin;
                if delegated {
                    let view = DeptGrantView::load(self, ctx).await;
                    if !department_grant_allows(&view, &scope, GrantGroup::SkillsInstall, GrantAction::Create) {
                        return WsFrame::error_response("", "需要管理員或目標部門的直接安裝技能授權。");
                    }
                }
                let result = boxed_frame(|| self.handle_skills_install(params)).await;
                if delegated && matches!(&result, WsFrame::Response { ok: true, .. }) {
                    record_grant_use(self, ctx, &scope, GrantGroup::SkillsInstall, GrantAction::Create, "skills.install").await;
                }
                result
            }
            "skills.install_request" => boxed_frame(|| self.handle_skills_install_request(params, ctx)).await,

            // ── Expert packs (專家包, admin only) ────────────────
            "experts.list" => {
                require_admin!();
                boxed_frame(|| self.handle_experts_list()).await
            }
            // SR2 1c: pack installs write new `agents/<id>` directories (or
            // replace one); in native Linux protected mode employees exist
            // only through the Employee proposal path.
            "experts.install" | "experts.install_builtin" | "experts.install_draft"
                if crate::runtime_readiness::isolation_active() => {
                require_admin!();
                WsFrame::error_response("", super::isolation_employee_rpc::DIRECT_CREATE_REFUSED)
            }
            "experts.install" => {
                require_admin!();
                boxed_frame(|| self.handle_experts_install(params)).await
            }
            "experts.remove" => {
                require_admin!();
                boxed_frame(|| self.handle_experts_remove(params)).await
            }
            "experts.hooks_apply" => {
                require_admin!();
                boxed_frame(|| self.handle_experts_hooks_apply(params)).await
            }
            "experts.skills_apply" => {
                require_admin!();
                boxed_frame(|| self.handle_experts_skills_apply(params)).await
            }
            "experts.catalog" => {
                require_admin!();
                boxed_frame(|| self.handle_experts_catalog()).await
            }
            "experts.install_builtin" => {
                require_admin!();
                boxed_frame(|| self.handle_experts_install_builtin(params)).await
            }
            "experts.generate" => {
                require_admin!();
                boxed_frame(|| self.handle_experts_generate(params)).await
            }
            "experts.generate_revise" => {
                require_admin!();
                boxed_frame(|| self.handle_experts_generate_revise(params)).await
            }
            "experts.generate_status" => {
                require_admin!();
                boxed_frame(|| self.handle_experts_generate_status(params)).await
            }
            "experts.generate_cancel" => {
                require_admin!();
                boxed_frame(|| self.handle_experts_generate_cancel(params)).await
            }
            "experts.install_draft" => {
                require_admin!();
                boxed_frame(|| self.handle_experts_install_draft(params)).await
            }

            // ── Inspiration gallery (P2-b, curated-only, admin only —
            //    mirrors experts.catalog's license/premium-tree gate) ──
            "gallery.list" => {
                require_admin!();
                boxed_frame(|| self.handle_gallery_list()).await
            }

            "reminders.list" | "reminders.cancel" => {
                boxed_frame(|| self.handle_dashboard_reminders(params, ctx, method == "reminders.cancel")).await
            }

            // Record authorization lives in the scoped handler; Admin retains the full API.
            "cron.list" | "cron.add" | "cron.update" | "cron.pause" | "cron.resume"
            | "cron.remove" | "cron.run_now" | "cron.templates"
            | "cron.queue_status" | "cron.cancel_queued" => {
                boxed_frame(|| self.handle_scoped_cron(method, params, ctx)).await
            }

            // ── System (admin only for config changes) ───────
            // Every role may read it; per-employee isolation readiness labels
            // (F3) only for the same Admin check `require_admin!` applies.
            "system.outage_status" => {
                require_admin!();
                boxed_frame(|| self.handle_outage_status(ctx)).await
            }
            "system.status" => {
                let admin = acl::require_role(ctx, UserRole::Admin).is_ok();
                boxed_frame(|| self.handle_system_status(admin)).await
            }
            "system.doctor" => {
                require_admin!();
                boxed_frame(|| self.handle_system_doctor()).await
            }
            "system.doctor_repair" => {
                require_admin!();
                boxed_frame(|| self.handle_system_doctor_repair()).await
            }
            "models.list" => boxed_frame(|| self.handle_models_list()).await,
            "models.refresh" => {
                require_manager!();
                boxed_frame(|| self.handle_models_refresh()).await
            },

            // ── Local-model marketplace (design doc: DESIGN-local-model-
            //    marketplace-2026-08-13). Reads for any logged-in user;
            //    mutations (install/cancel/remove) manager+. ──
            "localmodels.search" => {
                let intent = params.get("intent").and_then(|v| v.as_str()).unwrap_or("chat");
                match boxed_frame(|| crate::local_models::search(intent, &self.home_dir)).await {
                    Ok(v) => WsFrame::ok_response("", v),
                    Err(e) => WsFrame::error_response("", &e),
                }
            }
            "localmodels.quants" => {
                let repo = params.get("repo").and_then(|v| v.as_str()).unwrap_or("");
                match boxed_frame(|| crate::local_models::quants(repo, &self.home_dir)).await {
                    Ok(v) => WsFrame::ok_response("", v),
                    Err(e) => WsFrame::error_response("", &e),
                }
            }
            "localmodels.installed" => {
                WsFrame::ok_response("", boxed_frame(|| crate::local_models::installed(&self.home_dir)).await)
            }
            "localmodels.install_status" => {
                WsFrame::ok_response("", crate::local_models::install_status())
            }
            "localmodels.install" => {
                require_manager!();
                let repo = params.get("repo").and_then(|v| v.as_str()).unwrap_or("");
                let filename = params.get("filename").and_then(|v| v.as_str()).unwrap_or("");
                let shards: Vec<String> = params
                    .get("shards")
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                let total = params.get("total_bytes").and_then(|v| v.as_u64()).unwrap_or(0);
                if filename.is_empty() {
                    WsFrame::error_response("", "filename is required")
                } else {
                    match boxed_frame(|| crate::local_models::install(
                        repo, filename, shards, total, &self.home_dir,
                    ))
                    .await
                    {
                        Ok(id) => WsFrame::ok_response("", json!({ "job_id": id })),
                        Err(e) => WsFrame::error_response("", &e),
                    }
                }
            }
            "localmodels.cancel" => {
                require_manager!();
                let id = params.get("job_id").and_then(|v| v.as_u64()).unwrap_or(0);
                match crate::local_models::cancel(id) {
                    Ok(()) => WsFrame::ok_response("", json!({ "cancelled": true })),
                    Err(e) => WsFrame::error_response("", &e),
                }
            }
            "localmodels.remove" => {
                require_manager!();
                let filename = params.get("filename").and_then(|v| v.as_str()).unwrap_or("");
                match boxed_frame(|| crate::local_models::remove(filename, &self.home_dir)).await {
                    Ok(()) => WsFrame::ok_response("", json!({ "removed": true })),
                    Err(e) => WsFrame::error_response("", &e),
                }
            }
            // ── Fine-tuning / post-training (WP-E, TODO-ai-runtimes-2026-09
            //    decision 4C). Admin-only across the board: dataset building
            //    reads every stored conversation, task result and approval on
            //    the box, and job creation can ship that corpus to a third
            //    party. That is an owner-level decision, not a manager one.
            //
            //    Nothing here trains locally — the appliance's iGPU cannot.
            //    See `finetune/mod.rs` for the "curate here, train elsewhere,
            //    deploy here" framing and the privacy gate. ──
            "finetune.datasets.list" => {
                require_admin!();
                finetune_frame(
                    crate::finetune::dataset::list(&self.home_dir)
                        .map(|d| json!({ "datasets": d })),
                )
            }
            "finetune.datasets.create" => {
                require_admin!();
                let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let format = params.get("format").and_then(|v| v.as_str()).unwrap_or("sharegpt");
                finetune_frame(
                    crate::finetune::dataset::create(&self.home_dir, name, format)
                        .map(|d| json!({ "dataset": d })),
                )
            }

            _ => boxed_frame(|| self.dispatch_system(method, params, ctx, conn)).await,
        }
    }
}
