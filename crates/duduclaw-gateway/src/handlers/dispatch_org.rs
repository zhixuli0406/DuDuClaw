//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

use super::*;

impl MethodHandler {
    pub(crate) async fn dispatch_org(
        &self,
        method: &str,
        params: Value,
        ctx: &UserContext,
        conn: crate::power_local::RpcConnInfo,
    ) -> WsFrame {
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
        // Helper: check access to a specifically-named agent (used when the
        // binding key is not the literal `agent_id` param — e.g. `assigned_to`).
        macro_rules! check_agent_named {
            ($agent:expr, $min_level:expr) => {
                if let Err(e) = acl::require_agent_access(ctx, $agent, $min_level) {
                    return WsFrame::error_response("", &e);
                }
            };
        }
        // Task board listing (`tasks.list`, `tasks.list_page`): like
        // `check_agent_filter!(Viewer)`, and a Manager may also list an
        // employee they may hand work to through a report
        // (`UserContext::can_assign_to`). Rows they may not read come back as
        // board cards (`TaskReader`).
        macro_rules! check_task_board_filter {
            () => {
                // v1.81 P1g: see `check_agent_filter!`.
                if ctx.is_admin()
                    && params.get("agent_id").and_then(|v| v.as_str()).is_some_and(|id| !id.is_empty() && ctx.hides_agent(id))
                {
                    return WsFrame::error_response("", "permission denied");
                }
                if !ctx.is_admin() {
                    match params.get("agent_id").and_then(|v| v.as_str()) {
                        Some(id) if !id.is_empty() => {
                            if !ctx.has_agent_access(id, AccessLevel::Viewer)
                                && !ctx.can_assign_to(id)
                            {
                                return WsFrame::error_response("", "permission denied");
                            }
                        }
                        _ => {
                            return WsFrame::error_response("", "agent_id parameter is required");
                        }
                    }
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
                // employee is refused too, unless this request's audited
                // step-up admitted it (dispatch gate); unscoped Admin
                // listings drop those rows in their handlers.
                if ctx.is_admin()
                    && params.get("agent_id").and_then(|v| v.as_str()).is_some_and(|id| !id.is_empty() && ctx.hides_agent(id))
                {
                    return WsFrame::error_response("", "permission denied");
                }
                if !ctx.is_admin() {
                    match params.get("agent_id").and_then(|v| v.as_str()) {
                        Some(id) if !id.is_empty() => {
                            if let Err(e) = acl::require_agent_access(ctx, id, $min_level) {
                                // Only these read methods admit a live team grant.
                                // All mutations and every other filtered RPC stay direct-only.
                                if !matches!(method, "timeline.list" | "runs.list")
                                    || $min_level != AccessLevel::Viewer
                                    || !team_visibility::may_monitor(ctx, id)
                                {
                                    return WsFrame::error_response("", &e);
                                }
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
            "google.drive_write.get" | "google.drive_write.set"
            | "google.drive_write.consent_home_start" | "google.drive_write.consent_home_disconnect"
            | "google.drive_write.consent_home_finish" | "google.drive_write.consent_home_paste" => {
                require_admin!();
                boxed_frame(|| self.handle_google_drive_write_rpc(method, params, ctx)).await
            }
            "mfa.status" | "mfa.enroll_begin" | "mfa.enroll_confirm"
            | "mfa.email_begin" | "mfa.email_confirm" | "mfa.email_remove"
            | "mfa.recovery_regenerate" | "mfa.disable" => {
                self.handle_mfa_rpc(method, params, ctx).await
            }
            // RM-136: the role check runs under the reset attempt's audit guard.
            "users.mfa_reset" => self.handle_mfa_rpc(method, params, ctx).await,
            "mfa.overview" | "users.mfa_enrollment_code" => {
                require_admin!();
                self.handle_mfa_rpc(method, params, ctx).await
            }
            method if super::odoo_member_rpc::owns(method) => {
                boxed_frame(|| self.handle_odoo_member_rpc(method, params, ctx)).await
            }
            method if super::standing_send_rpc::owns(method) => {
                boxed_frame(|| self.handle_standing_send_rpc(method, params, ctx)).await
            }
            "me.approvals.list" | "me.approvals.get" | "me.approvals.decide" => {
                boxed_frame(|| self.handle_owner_approvals_rpc(method, params, ctx)).await
            }
            "me.google.write_confirmations" | "me.google.write_confirm"
            | "me.google.chat_confirmations" | "me.google.chat_confirm" | "me.google.status"
            | "me.google.write_connect_start"
            | "me.google.write_disconnect"
            | "me.google.connect_start"
            | "me.google.connect_finish"
            | "me.google.connect_paste"
            | "me.google.disconnect"
            | "me.google.consents.set"
            | "users.google_disconnect"
            | "agents.primary_owner_set" => {
                boxed_frame(|| self.handle_personal_google_rpc(method, params, ctx)).await
            }
            "agents.main_access.get" => {
                require_admin!();
                boxed_frame(|| self.handle_main_access_get()).await
            }
            "agents.main_access.set" => {
                require_admin!();
                boxed_frame(|| self.handle_main_access_set(params, ctx)).await
            }
            "users.my_history_views" => boxed_frame(|| self.handle_my_history_views(params, ctx)).await,
            "users.team_history.list" => boxed_frame(|| self.handle_team_history_list(params, ctx)).await,
            "users.team_history.get" => boxed_frame(|| self.handle_team_history_get(params, ctx)).await,
            // RM-173: Admin, or a manager who can read the session through
            // `users.team_history.get` right now (same authorization).
            "users.team_history.restore" => boxed_frame(|| self.handle_team_history_restore(params, ctx)).await,
            "users.org_settings.get" | "users.org_settings.update" => {
                require_admin!();
                boxed_frame(|| self.handle_org_history_settings(params, ctx, method.ends_with(".update")))
                    .await
            }
            "discovery.catalog" | "discovery.list" | "discovery.tree" | "discovery.artifact"
            | "discovery.cancel" => boxed_frame(|| self.handle_discovery_rpc(method, params, ctx)).await,
            "dashboard.layout.view" => {
                require_manager!();
                boxed_frame(|| self.handle_dashboard_layout_view(params, ctx)).await
            }
            // ── Custom widgets (sandboxed-iframe HTML cards; 2026-07-16) ──
            "widgets.custom.list" => boxed_frame(|| self.handle_widgets_custom_list(ctx)).await,
            "widgets.custom.get" => boxed_frame(|| self.handle_widgets_custom_get(params, ctx)).await,
            "widgets.custom.create" => boxed_frame(|| self.handle_widgets_custom_create(params, ctx)).await,
            "widgets.custom.update" => boxed_frame(|| self.handle_widgets_custom_update(params, ctx)).await,
            "widgets.custom.remove" => boxed_frame(|| self.handle_widgets_custom_remove(params, ctx)).await,
            "widgets.custom.share" => boxed_frame(|| self.handle_widgets_custom_share(params, ctx)).await,
            "widgets.custom.generate" => {
                require_manager!();
                boxed_frame(|| self.handle_widgets_custom_generate(params)).await
            },
            "users.subordinates" => {
                require_manager!();
                boxed_frame(|| self.handle_users_subordinates(ctx)).await
            }
            // 我的團隊: the caller's reporting tree and the employees they may
            // call through it. Enterprise-only through the `users` family gate.
            "users.my_team" => {
                require_manager!();
                boxed_frame(|| self.handle_users_my_team(ctx)).await
            }
            // ── Departments (org structure for agent create/edit) ──
            "departments.list" => {
                require_manager!();
                boxed_frame(|| self.handle_departments_list()).await
            }
            "departments.create" => {
                require_admin!();
                boxed_frame(|| self.handle_departments_create(params)).await
            }
            "departments.remove" => {
                require_admin!();
                boxed_frame(|| self.handle_departments_remove(params)).await
            }
            "org.chart" => boxed_frame(|| self.handle_org_chart(ctx)).await,
            "org.chart_settings.get" | "org.chart_settings.set" => {
                require_admin!();
                boxed_frame(|| self.handle_org_chart_settings(method, params, ctx)).await
            }
            // ── Org chart editing (RM-027) ──
            // A Manager proposes (an Admin approves in the approval centre);
            // an Admin applies directly after the before/after confirmation.
            // Each handler re-reads the role from users.db and applies the
            // per-employee ACL itself.
            "org.propose_change" => {
                require_manager!();
                boxed_frame(|| self.handle_org_propose_change(params, ctx)).await
            }
            "org.pending_changes" => {
                require_manager!();
                boxed_frame(|| self.handle_org_pending_changes(params, ctx)).await
            }
            "org.placement" => {
                require_manager!();
                boxed_frame(|| self.handle_org_placement(params, ctx)).await
            }
            "org.apply_change" => {
                require_admin!();
                boxed_frame(|| self.handle_org_apply_change(params, ctx)).await
            }
            "users.list" => {
                require_admin!();
                boxed_frame(|| self.handle_users_list(ctx)).await
            }
            "users.dept_grants.list" => {
                require_admin!();
                boxed_frame(|| self.handle_dept_grants_list()).await
            }
            "users.dept_grants.set" => {
                require_admin!();
                boxed_frame(|| self.handle_dept_grants_set(params, ctx)).await
            }
            "users.dept_grants.options" => {
                require_admin!();
                boxed_frame(|| self.handle_dept_grants_options()).await
            }
            "users.dept_grants.mine" => boxed_frame(|| self.handle_dept_grants_mine(params, ctx)).await,
            "me.google_signin.status" | "me.google_signin.link_start" | "me.google_signin.link_complete"
            | "me.google_signin.unlink" | "me.google_signin.reauth_start" | "me.google_signin.reauth_complete" => {
                boxed_frame(|| self.handle_google_signin_me_rpc(method, params, ctx)).await
            }
            "google.signin.get" | "google.signin.set"
            | "users.signin_requests.list" | "users.signin_requests.approve" | "users.signin_requests.reject"
            | "users.google_signin.attest" | "users.google_signin.unlink"
            | "users.signin_onboarding.retry_avatar" => {
                boxed_frame(|| self.handle_google_signin_rpc(method, params, ctx)).await
            }
            "users.dept_grants.reach_preview" => {
                require_admin!();
                boxed_frame(|| self.handle_dept_grants_reach_preview(params)).await
            }
            "users.invite" | "users.invite_status" => {
                require_admin!();
                boxed_frame(|| self.handle_user_invites(method, params, ctx)).await
            }
            "users.create_members" => {
                require_admin!();
                boxed_frame(|| self.handle_users_create_members(params, ctx)).await
            }
            "invitation.get" | "invitation.update" | "invitation.preview" => {
                require_admin!();
                boxed_frame(|| self.handle_invitation_content(method, params, ctx)).await
            }
            "onboarding.get" | "onboarding.update" => boxed_frame(|| self.handle_onboarding(method, params, ctx)).await,
            "users.create" => {
                require_admin!();
                boxed_frame(|| self.handle_users_create(params, ctx)).await
            }
            "users.manager_change_preview" => {
                require_admin!();
                boxed_frame(|| self.handle_users_manager_change_preview(params, ctx)).await
            }
            "users.update" => {
                require_admin!();
                boxed_frame(|| self.handle_users_update(params, ctx)).await
            }
            "users.remove" => {
                require_admin!();
                boxed_frame(|| self.handle_users_remove(params, ctx)).await
            }
            "users.bind_agent" => {
                require_admin!();
                boxed_frame(|| self.handle_users_bind_agent(params, ctx)).await
            }
            "users.unbind_agent" => {
                require_admin!();
                boxed_frame(|| self.handle_users_unbind_agent(params, ctx)).await
            }
            "users.offboard" => {
                require_admin!();
                boxed_frame(|| self.handle_users_offboard(params, ctx)).await
            }
            "users.repair_primary_agents" => {
                require_admin!();
                boxed_frame(|| self.handle_users_repair_primary_agents(params, ctx)).await
            }
            "users.set_avatar" => {
                require_admin!();
                boxed_frame(|| self.handle_users_set_avatar(params, ctx)).await
            }
            "users.avatar_conflicts" => {
                require_admin!();
                boxed_frame(|| self.handle_users_avatar_conflicts(ctx)).await
            }
            "users.set_primary_agent" => boxed_frame(|| self.handle_users_set_primary_agent(params, ctx)).await,
            "users.me" => boxed_frame(|| self.handle_users_me(ctx)).await,
            // Self-service: any logged-in user changes their OWN password. Not
            // admin-gated on purpose — it only ever mutates the caller's account,
            // and it's the sole password path in the single-owner edition (the
            // multi-user Users page is hidden there).
            "users.change_password" => boxed_frame(|| self.handle_users_change_password(params, ctx)).await,
            // Self-service, same reasoning as `users.change_password`: it only
            // changes the caller's own login email.
            "users.change_email" => boxed_frame(|| self.handle_users_change_email(params, ctx)).await,
            "users.audit_log" => {
                require_admin!();
                boxed_frame(|| self.handle_users_audit_log(params)).await
            }

            method if method.split('.').next() == Some("company_tools") => {
                require_admin!();
                boxed_frame(|| self.handle_company_tools_rpc(method, params, ctx)).await
            }
            method if method.split('.').take(2).eq(["me", "tools"]) => {
                boxed_frame(|| self.handle_me_tools_rpc(method, params, ctx)).await
            }
            "mcp.list" => {
                require_admin!();
                boxed_frame(|| self.handle_mcp_list()).await
            }
            "mcp.probe" => {
                require_admin!();
                boxed_frame(|| self.handle_mcp_probe(&params)).await
            }
            "mcp.update" => {
                require_admin!();
                boxed_frame(|| self.handle_mcp_update(&params)).await
            }
            // Read-only preview (fetch + scan): any authenticated user may
            // browse and scan candidates before requesting install.
            "mcp.import.fetch" => boxed_frame(|| self.handle_mcp_import_fetch(params)).await,
            // Direct install stays admin-only; non-admins file an install request.
            "mcp.import.install" => {
                require_admin!();
                boxed_frame(|| self.handle_mcp_import_install(params)).await
            }
            "mcp.install_request" => boxed_frame(|| self.handle_mcp_install_request(params, ctx)).await,
            // MCP Registry: search is read-only (like mcp.import.fetch);
            // install routes Admins to the direct install and everyone else
            // to an install request inside the handler.
            "mcp.registry_search" => boxed_frame(|| self.handle_mcp_registry_search(params)).await,
            "mcp.registry_install" => boxed_frame(|| self.handle_mcp_registry_install(params, ctx)).await,
            // Native remote MCP connections hold credentials: Admin only.
            "mcp.remote_connect" => {
                require_admin!();
                boxed_frame(|| self.handle_mcp_remote_connect(params, ctx)).await
            }
            "mcp.remote_complete" => {
                require_admin!();
                boxed_frame(|| self.handle_mcp_remote_complete(params, ctx)).await
            }
            "mcp.remote_status" => {
                require_admin!();
                boxed_frame(|| self.handle_mcp_remote_status(params)).await
            }
            "mcp.remote_disconnect" => {
                require_admin!();
                boxed_frame(|| self.handle_mcp_remote_disconnect(params, ctx)).await
            }
            // Third-party tools with their derived effect class (2026-10-08).
            "mcp.tool_effects" => {
                require_admin!();
                boxed_frame(|| self.handle_mcp_tool_effects(params)).await
            }
            // MCP Events subscriptions hold signing secrets: Admin only.
            "mcp.events_subscribe" => {
                require_admin!();
                boxed_frame(|| self.handle_mcp_events_subscribe(params)).await
            }
            "mcp.events_discover" => {
                require_admin!();
                boxed_frame(|| self.handle_mcp_events_discover(params)).await
            }
            "mcp.events_list" => {
                require_admin!();
                boxed_frame(|| self.handle_mcp_events_list(params)).await
            }
            "mcp.events_unsubscribe" => {
                require_admin!();
                boxed_frame(|| self.handle_mcp_events_unsubscribe(params)).await
            }
            "mcp.events_rotate" => {
                require_admin!();
                boxed_frame(|| self.handle_mcp_events_rotate(params)).await
            }

            // ── MCP OAuth (admin only) ──────────────────────────
            "mcp.oauth.providers" => {
                require_admin!();
                boxed_frame(|| self.handle_mcp_oauth_providers()).await
            }
            "mcp.oauth.start" => {
                require_admin!();
                boxed_frame(|| self.handle_mcp_oauth_start(params, ctx)).await
            }
            "mcp.oauth.status" => {
                require_admin!();
                boxed_frame(|| self.handle_mcp_oauth_status(params)).await
            }
            "mcp.oauth.revoke" => {
                require_admin!();
                boxed_frame(|| self.handle_mcp_oauth_revoke(params)).await
            }

            // ── Google credential paths (admin only) ────────────
            // Service-account delegation / Apps Script bridge configuration.
            // Admin-gated like every other credential surface; `get` never
            // returns the stored bridge secret.
            "google.credentials.get" => {
                require_admin!();
                boxed_frame(|| self.handle_google_credentials_get()).await
            }
            "google.credentials.set" => {
                require_admin!();
                boxed_frame(|| self.handle_google_credentials_set(params)).await
            }
            "google.credentials.test" => {
                require_admin!();
                boxed_frame(|| self.handle_google_credentials_test()).await
            }
            // G6 (2026-09 feature audit): the master gate as a first-class
            // control. The page used to be unconditionally visible while
            // `[integrations] google_workspace` defaulted to false, so an
            // operator could open it, follow every step, and still have every
            // agent's Google tool call refused. Now the page reads the flag
            // and offers this switch instead.
            "google.integration.set" => {
                require_admin!();
                if let Err(error) = config_raw_rpc::refuse_drive_write_params(&params) {
                    return WsFrame::error_response("", &error);
                }
                if let Err(error) = config_raw_rpc::refuse_odoo_widening_params(&self.home_dir, &params) {
                    return WsFrame::error_response("", &error);
                }
                if let Err(error) = config_raw_rpc::refuse_member_key_widening_params(&self.home_dir, &params) {
                    return WsFrame::error_response("", &error);
                }
                boxed_frame(|| self.handle_google_integration_set(params, ctx)).await
            }
            // ── Per-employee Google identity (B2a) ──────────────
            // Who each AI employee acts as. Writing an identity, the sealed
            // delegation key and the domain list are admin-only; reading an
            // employee's own identity needs Viewer access to that employee.
            "google.delegation.get" => {
                require_admin!();
                boxed_frame(|| self.handle_google_delegation_get(ctx)).await
            }
            "google.delegation.import_key" => {
                require_admin!();
                boxed_frame(|| self.handle_google_delegation_import_key(params, ctx)).await
            }
            "google.delegation.remove_key" => {
                require_admin!();
                boxed_frame(|| self.handle_google_delegation_remove_key(params, ctx)).await
            }
            "google.delegation.settings_set" => {
                require_admin!();
                boxed_frame(|| self.handle_google_delegation_settings_set(params, ctx))
                    .await
            }
            // v1.81 F5 UI-RPC: protected-mode tenant-source subjects and
            // scopes (D-5). Admin here; the handler re-reads Admin, refuses
            // `system` and needs the isolation step-up + CSRF token.
            "google.delegation.tenant_settings_set" => {
                require_admin!();
                boxed_frame(|| self.handle_google_tenant_settings_set(params, ctx)).await
            }
            // v1.81 SR4 item 1: Admin attestation that a Shared employee's
            // delegate subject belongs to one users.db account (D-5 (b)).
            // Admin here; the handler re-reads Admin, refuses `system` and
            // needs the isolation step-up + CSRF token.
            "google.delegation.attest_subject" => {
                require_admin!();
                boxed_frame(|| self.handle_google_delegation_attest_subject(params, ctx)).await
            }
            "google.delegation.revoke_attestation" => {
                require_admin!();
                boxed_frame(|| self.handle_google_delegation_revoke_attestation(params, ctx)).await
            }
            "google.identity.test" => {
                require_admin!();
                boxed_frame(|| self.handle_google_identity_test(params, ctx)).await
            }
            "agents.google_identity_get" => {
                let agent_id = params
                    .get("agent_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                check_agent_named!(&agent_id, AccessLevel::Viewer);
                boxed_frame(|| self.handle_agents_google_identity_get(&agent_id)).await
            }
            "agents.google_identity_set" => {
                // v1.81 P1e: gated first as an Identity write
                // (`personal_data_gate::write_scoped`): owner, or Admin + step-up + audit.
                let agent_id = params.get("agent_id").and_then(Value::as_str).unwrap_or("");
                check_agent_named!(agent_id, AccessLevel::Owner);
                boxed_frame(|| self.handle_agents_google_identity_set(params, ctx)).await
            }

            // P9 employee digest + feedback on finished work (per-call ACL
            // inside: Viewer to read, Operator + task audience to rate).
            "digest.latest" | "digest.feedback" => {
                boxed_frame(|| self.handle_digest_rpc(method, params, ctx)).await
            }

            // ── Task Board (agent-scoped — HS4 fix) ────
            "responsibilities.create"
            | "responsibilities.status"
            | "responsibilities.list"
            | "responsibilities.get"
            | "responsibilities.occurrences"
            | "responsibilities.fires"
            | "responsibilities.update_contract"
            | "responsibilities.pause"
            | "responsibilities.resume"
            | "responsibilities.disable"
            | "responsibilities.enable"
            | "responsibilities.clear_failures"
            | "tasks.steer"
            | "tasks.steering"
            | "tasks.stop"
            | "tasks.stop_status" => boxed_frame(|| self.handle_responsibilities_rpc(method, params, ctx)).await,
            "tasks.review_snapshot" => super::workflow_errors::with_workflow_error_code(
                method,
                boxed_frame(|| self.handle_tasks_review_snapshot(params, ctx)).await,
            ),
            "tasks.review_accept" => super::workflow_errors::with_workflow_error_code(
                method,
                boxed_frame(|| self.handle_tasks_review_accept(params, ctx)).await,
            ),
            "workflow_drafts.create" => super::workflow_errors::with_workflow_error_code(
                method,
                boxed_frame(|| self.handle_workflow_drafts_create(params, ctx)).await,
            ),
            "workflow_drafts.get" => super::workflow_errors::with_workflow_error_code(
                method,
                boxed_frame(|| self.handle_workflow_drafts_get(params, ctx)).await,
            ),
            "workflow_drafts.list" => super::workflow_errors::with_workflow_error_code(
                method,
                boxed_frame(|| self.handle_workflow_drafts_list(params, ctx)).await,
            ),
            "workflow_drafts.run_fixture" => super::workflow_errors::with_workflow_error_code(
                method,
                boxed_frame(|| self.handle_workflow_drafts_run_fixture(params, ctx)).await,
            ),
            "workflow_drafts.request_activation" => {
                super::workflow_errors::with_workflow_error_code(
                    method,
                    boxed_frame(|| self.handle_workflow_drafts_request_activation(params, ctx))
                        .await,
                )
            }
            "workflow_drafts.commit_activation" => {
                super::workflow_errors::with_workflow_error_code(
                    method,
                    boxed_frame(|| self.handle_workflow_drafts_commit_activation(params, ctx))
                        .await,
                )
            }
            "workflow_drafts.revoke_activation" => {
                super::workflow_errors::with_workflow_error_code(
                    method,
                    boxed_frame(|| self.handle_workflow_drafts_revoke_activation(params, ctx))
                        .await,
                )
            }
            "workflow_runs.get" => super::workflow_errors::with_workflow_error_code(
                method,
                boxed_frame(|| self.handle_workflow_runs_get(params, ctx)).await,
            ),
            "workflow_runs.list" => super::workflow_errors::with_workflow_error_code(
                method,
                boxed_frame(|| self.handle_workflow_runs_list(params, ctx)).await,
            ),
            "workflow_runs.cancel" => super::workflow_errors::with_workflow_error_code(
                method,
                boxed_frame(|| self.handle_workflow_runs_cancel(params, ctx)).await,
            ),
            "workflow_runs.reset_failures" => super::workflow_errors::with_workflow_error_code(
                method,
                boxed_frame(|| self.handle_workflow_runs_reset_failures(params, ctx)).await,
            ),
            "tasks.list" => {
                // Non-admins must scope the listing to an agent they are
                // bound to or may assign to.
                check_task_board_filter!();
                boxed_frame(|| self.handle_tasks_list(params, ctx)).await
            }
            "tasks.create" => {
                // The target agent is `assigned_to`; creating work for an agent
                // is a side-effecting operation → Operator level.
                let assigned_to = params
                    .get("assigned_to")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if assigned_to.is_empty() {
                    return WsFrame::error_response("", "assigned_to is required");
                }
                // Assigning work: a direct Operator/Owner binding, Admin, or
                // a team grant that derived Operator (a Manager handing work
                // to a report's employee). Never wider than that.
                let ordinary = params.get("schedule").is_none_or(|v| v.is_null())
                    && params.get("kind").and_then(Value::as_str)
                        .is_none_or(|kind| matches!(kind.trim().to_ascii_lowercase().as_str(), "" | "task" | "goal"));
                if ordinary {
                    if let Err(frame) = self.deny_main_unless_admitted(ctx, assigned_to,
                        crate::on_behalf_of::access::MainUse::Assign).await { return frame; }
                }
                if !ctx.can_assign_to(assigned_to)
                    && !(ordinary && self.main_assignment_admitted(ctx, assigned_to).await) {
                    return WsFrame::error_response("", "permission denied");
                }
                boxed_frame(|| self.handle_tasks_create(params, ctx)).await
            }
            "tasks.update" => boxed_frame(|| self.handle_tasks_update(params, ctx)).await,
            "tasks.remove" => boxed_frame(|| self.handle_tasks_remove(params, ctx)).await,
            "tasks.assign" => boxed_frame(|| self.handle_tasks_assign(params, ctx)).await,
            // I-3b task list operations (dashboard-ux-workbuddy 2026-08):
            // archive/pin/rename, thin wrappers over `handle_tasks_update`
            // (same delegation pattern as `tasks.assign` above) so HS4
            // agent-binding authorization is enforced exactly once.
            "tasks.archive" => boxed_frame(|| self.handle_tasks_archive(params, ctx)).await,
            "tasks.unarchive" => boxed_frame(|| self.handle_tasks_unarchive(params, ctx)).await,
            "tasks.pin" => boxed_frame(|| self.handle_tasks_pin(params, ctx)).await,
            "tasks.unpin" => boxed_frame(|| self.handle_tasks_unpin(params, ctx)).await,
            "tasks.rename" => boxed_frame(|| self.handle_tasks_rename(params, ctx)).await,
            // I-3b: paginated task listing (with total count) — replaces the
            // client-side `.slice(0, 20)` hard cut the `/goals` page used to
            // apply to finished tasks. Same Viewer/agent-filter gate as
            // `tasks.list`.
            "tasks.list_page" => {
                // `on_behalf_of: "me"` lists only the caller's own handed-over
                // tasks (the principal comes from the live identity), so no
                // employee scope is needed for it.
                if !super::tasks_rpc::assigned_by_me(&params) {
                    check_task_board_filter!();
                }
                boxed_frame(|| self.handle_tasks_list_page(params, ctx)).await
            }
            // L2: task comments. Access is gated inside the handler by the
            // task's owning agent (Viewer) — anyone who can see the task may
            // read/post; unknown task fails closed for non-admins.
            "tasks.comment" => boxed_frame(|| self.handle_tasks_comment(params, ctx)).await,
            "tasks.comments" => boxed_frame(|| self.handle_tasks_comments(params, ctx)).await,
            // Iterative Kanban: per-task revision timeline + per-agent flow
            // metrics. Both are read-only board analytics (Viewer). The
            // per-task call gates on the task's owning agent inside the handler
            // (like tasks.comments); the aggregate forces non-admins to scope to
            // a bound agent (check_agent_filter) and filters the result to it.
            "tasks.iterations" => boxed_frame(|| self.handle_tasks_iterations(params, ctx)).await,
            "tasks.timeline" => boxed_frame(|| self.handle_tasks_timeline(params, ctx)).await,
            // WP-F (P2-c): per-task file-change evidence for the needs_human
            // 「變更」tab. Same read-only, task-scoped gate as tasks.comments.
            "tasks.changes" => boxed_frame(|| self.handle_tasks_changes(params, ctx)).await,
            "tasks.artifacts" => boxed_frame(|| self.handle_tasks_artifacts(params, ctx)).await,
            "tasks.role_turns" => boxed_frame(|| self.handle_tasks_role_turns(params, ctx)).await,
            "tasks.goal_decide" => boxed_frame(|| self.handle_tasks_goal_decide(params, ctx)).await,
            "tasks.goal_create" => boxed_frame(|| self.handle_tasks_goal_create(params, ctx)).await,
            // 交辦任務 page 「一般」 tab: a skill handed to the employee that last
            // ran it. Same right as goal_create, checked on the server-picked
            // runner inside (`tasks_skill_assign_rpc`).
            "tasks.skill_assign" => boxed_frame(|| self.handle_tasks_skill_assign(params, ctx)).await,
            // Scheduled assignments: the caller's own (an Admin: everyone's).
            // Ownership is decided inside (`assign_schedule::manage`).
            "assign_schedules.list" => boxed_frame(|| self.handle_assign_schedules_list(params, ctx)).await,
            "assign_schedules.pause" => {
                boxed_frame(|| self.handle_assign_schedules_manage(
                    params,
                    ctx,
                    crate::assign_schedule::ManageAction::Pause,
                ))
                .await
            }
            "assign_schedules.resume" => {
                boxed_frame(|| self.handle_assign_schedules_manage(
                    params,
                    ctx,
                    crate::assign_schedule::ManageAction::Resume,
                ))
                .await
            }
            "assign_schedules.remove" => {
                boxed_frame(|| self.handle_assign_schedules_manage(
                    params,
                    ctx,
                    crate::assign_schedule::ManageAction::Remove,
                ))
                .await
            }
            "tasks.flow_metrics" => {
                check_agent_filter!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_tasks_flow_metrics(params, ctx)).await
            }

            // ── Co-edited plans (U4, Cocoa arXiv:2412.10999) ──
            // Same gate pattern as tasks.*: listing takes the optional
            // agent-filter gate (Viewer); per-plan methods resolve the plan's
            // owning agent inside the handler and fail closed (HS4).
            "plans.list" => {
                check_agent_filter!(AccessLevel::Viewer);
                // v1.81 P1d: other people's Personal employees are left out.
                let hidden = match self.p1d_list_hidden(ctx, method, crate::personal_visibility::DataCategory::Work, &params).await {
                    Ok(hidden) => hidden,
                    Err(frame) => return frame,
                };
                boxed_frame(|| self.handle_plans_list(params, hidden)).await
            }
            "plans.get" => boxed_frame(|| self.handle_plans_get(params, ctx)).await,
            "plans.create" => {
                // The owning agent is `agent_id`; creating a shared plan for
                // an agent is side-effecting → Operator binding required.
                let agent_id = params
                    .get("agent_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if agent_id.is_empty() {
                    return WsFrame::error_response("", "agent_id is required");
                }
                check_agent_named!(agent_id, AccessLevel::Operator);
                boxed_frame(|| self.handle_plans_create(params, ctx)).await
            }
            "plans.update" => boxed_frame(|| self.handle_plans_update(params, ctx)).await,
            "plans.remove" => boxed_frame(|| self.handle_plans_remove(params, ctx)).await,
            "plans.add_step" => boxed_frame(|| self.handle_plans_add_step(params, ctx)).await,
            "plans.update_step" => boxed_frame(|| self.handle_plans_update_step(params, ctx)).await,
            "plans.remove_step" => boxed_frame(|| self.handle_plans_remove_step(params, ctx)).await,

            // ── Activity Feed (agent-scoped — HS4 fix) ───
            "activity.list" => {
                check_agent_filter!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_activity_list(params, ctx)).await
            }
            // This RPC records no subscription filter; it is a client-intent /
            // future-compat hook. BroadcastLayer fans out activity events internally,
            // but server.rs::handle_socket filters each connection before delivery
            // via handlers/push_filter.rs::PushGate::filter_prepared: activity.new
            // follows the task visibility gate, or employee access when taskless.
            "activity.subscribe" => WsFrame::ok_response(
                "",
                json!({
                    "subscribed": true,
                    "broadcast_mode": "all_events",
                    "note": "All authenticated WS clients receive activity events automatically; no per-client filter is in effect.",
                }),
            ),

            // ── Work Timeline (G11) — company Gantt view. Same gate
            //    as activity.list: viewing is read-only, agent-scoped.
            "timeline.list" => {
                check_agent_filter!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_timeline_list(params, ctx)).await
            }

            // ── Run inspector (G12) — per-run transcript derived from
            //    sessions.db turns + the MCP tool audit trail. Same gate as
            //    activity.list: read-only, agent-scoped, fail-closed.
            "runs.list" => {
                check_agent_filter!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_runs_list(params, ctx)).await
            }
            // Gated inside the handler by the run's owning agent (Viewer) —
            // the agent id is only known after resolving the run's session;
            // unknown run fails closed for non-admins.
            "runs.get" => boxed_frame(|| self.handle_runs_get(params, ctx)).await,
            "runs.subscribe" | "runs.unsubscribe" => boxed_frame(|| self.handle_runs_subscription(params, ctx)).await,

            // ── WebChat session history + resume (WP3) ──────
            // Same gate as runs.list: read-only, agent-scoped, fail-closed.
            // Admins may list across all agents (agent_id optional); non-admins
            // MUST scope to a bound agent so they cannot enumerate other teams'
            // conversations.
            "chat.sessions.list" => {
                check_agent_filter!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_chat_sessions_list(params, ctx)).await
            }
            // Gated inside the handler by the session's owning agent (Viewer) —
            // the agent id is resolved from the session; an unknown session id
            // fails closed ("session not found") before any turns are exposed.
            "chat.sessions.history" => boxed_frame(|| self.handle_chat_sessions_history(params, ctx)).await,
            "chat.sessions.continue" => boxed_frame(|| self.handle_chat_sessions_continue(params, ctx)).await,
            // Ownership is resolved from the authenticated member, even for Admin.
            "chat.threads.list" | "chat.threads.open" | "chat.threads.history" =>
                boxed_frame(|| self.handle_chat_threads(method, params, ctx)).await,
            // RM-173: restore one of the caller's own archived conversations.
            // Same session-resolved gate as `chat.sessions.history`, plus
            // write-scope (own conversation only in the filtered mode).
            "chat.sessions.restore" => boxed_frame(|| self.handle_chat_sessions_restore(params, ctx)).await,

            // ── Decision Continuity (RFC-24, agent-scoped) ──
            "decisions.list" => {
                check_agent_filter!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_decisions_list(params)).await
            }
            "decisions.dismiss" => {
                // Marking a captured decision as a false positive mutates state.
                check_agent_filter!(AccessLevel::Operator);
                boxed_frame(|| self.handle_decisions_dismiss(params)).await
            }

            // ── Live Canvas (G15) — agent-pushed HTML workspace. Same gate
            //    as activity.list: viewing is read-only, agent-scoped,
            //    fail-closed (non-admins must name an agent they can view).
            //    Mutations happen only via the `canvas_push` / `canvas_clear`
            //    MCP tools; content is ammonia-sanitized at write time and the
            //    dashboard renders it inside `<iframe sandbox="">`.
            "canvas.get" => {
                check_agent_filter!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_canvas_get(params)).await
            }

            // ── Notification governance (W2-4) ──────────────
            // Read-only telemetry about the notification system itself: how
            // many of each type went out, and how many led a person to
            // actually decide something (P4-5 / C12). Manager+ because it
            // aggregates across every agent in the deployment.
            "notify.stats" => {
                require_manager!();
                self.handle_notify_stats(params)
            }

            // ── Live Run Forking (RFC-26) ───────────────────
            // F5-D: branch outputs are an employee's work; Manager role plus a
            // live binding on the fork's employee (checked in the handler).
            "fork.list" => {
                require_manager!();
                self.handle_fork_list(params, ctx)
            }
            "fork.inspect" => {
                require_manager!();
                self.handle_fork_inspect(params, ctx)
            }
            // Resolving a fork promotes a winner's workspace → side-effecting.
            "fork.resolve" => {
                require_manager!();
                self.handle_fork_resolve(params, &ctx.user_id)
            }

            // ── Migrate-from (spawns the CLI's `migrate from --json`) ──
            // scan = dry-run plan; apply = actual writes. Both shell out to
            // this same binary (`current_exe`) so the gateway never has to
            // depend on the duduclaw-cli crate.
            "migrate.scan" => {
                require_manager!();
                boxed_frame(|| self.handle_migrate_scan(params)).await
            }
            "migrate.apply" => {
                require_manager!();
                boxed_frame(|| self.handle_migrate_apply(params)).await
            }

            // ── Approvals (WP14-T14.7 approval center) ──────
            "approvals.operations" => {
                require_admin!();
                boxed_frame(|| self.handle_approval_operations(params, ctx, false)).await
            }
            "approvals.resolve_uncertain" => {
                require_admin!();
                boxed_frame(|| self.handle_approval_operations(params, ctx, true)).await
            }
            "approvals.list" | "approvals.get" => {
                if method == "approvals.get" {
                    if let Err(e) = acl::require_role(ctx, UserRole::Manager) {
                        return super::owner_approvals_rpc::coded_error("permission_denied", &e);
                    }
                } else { require_manager!(); }
                if method == "approvals.get"
                    && params.get("id").and_then(Value::as_str).is_none_or(|id| id.is_empty())
                {
                    return WsFrame::error_response("", "id is required");
                }
                if method == "approvals.get" {
                    boxed_frame(|| self.handle_approvals_get(params, ctx)).await
                } else {
                    boxed_frame(|| self.handle_approvals_list(params, ctx)).await
                }
            }
            "approvals.decide" => {
                require_manager!();
                // Keep the approval future out of every outer dispatch frame on Windows.
                boxed_frame(|| self.handle_approvals_decide(params, ctx)).await
            }

            // ── Agent Mail (P2-d) — 信箱 ────────────────────
            // Same gate as the approval centre: mail is real customer
            // correspondence and confirming a send is a real-world act.
            "mail.status" => {
                require_manager!();
                boxed_frame(|| self.handle_mail_status()).await
            }
            "mail.list" => {
                let reader = match boxed_frame(|| self.mailbox_reader_gate(ctx)).await {
                    Ok(reader) => reader,
                    Err(e) => return WsFrame::error_response("", &e),
                };
                // v1.81 P1d: other people's Personal employees are left out.
                let hidden = match self.p1d_list_hidden(ctx, method, crate::personal_visibility::DataCategory::Mail, &params).await {
                    Ok(hidden) => hidden,
                    Err(frame) => return frame,
                };
                boxed_frame(|| self.handle_mail_list(params, reader, hidden)).await
            }
            "mail.read" => {
                if let Err(e) = boxed_frame(|| self.mailbox_reader_gate(ctx)).await {
                    return WsFrame::error_response("", &e);
                }
                boxed_frame(|| self.handle_mail_read(params, ctx)).await
            }
            "mail.archive" => {
                require_manager!();
                if let Err(e) = boxed_frame(|| self.mailbox_viewer_gate(ctx)).await {
                    return WsFrame::error_response("", &e);
                }
                boxed_frame(|| self.handle_mail_archive(params, ctx)).await
            }
            "mail.outbox" => {
                require_manager!();
                if let Err(e) = boxed_frame(|| self.mailbox_viewer_gate(ctx)).await {
                    return WsFrame::error_response("", &e);
                }
                let hidden = match self.p1d_list_hidden(ctx, method, crate::personal_visibility::DataCategory::Mail, &params).await {
                    Ok(hidden) => hidden,
                    Err(frame) => return frame,
                };
                boxed_frame(|| self.handle_mail_outbox(params, hidden)).await
            }
            "mail.decide" => {
                require_manager!();
                if let Err(e) = boxed_frame(|| self.mailbox_viewer_gate(ctx)).await {
                    return WsFrame::error_response("", &e);
                }
                boxed_frame(|| self.handle_mail_decide(params, ctx)).await
            }

            // ── D5 topology evolution: routing overrides + pending reroute proposals ──
            "topology.list" => {
                require_manager!();
                boxed_frame(|| self.handle_topology_list()).await
            }

            // ── W3-1 human takeover: READ-ONLY surface ──────
            // Deliberately the only takeover RPC. Starting / extending /
            // ending a takeover is a channel-side act (speaking, or
            // `/takeover` in the conversation) — mirroring it as a dashboard
            // write would create a second authorization model for the same
            // state and let somebody "take over" a conversation they are not
            // actually in. The dashboard's job here is to show that a human
            // is on it; a UI consumer is a follow-up.
            "takeover.list" => {
                require_manager!();
                self.handle_takeover_list()
            }

            // Install approval requests (Skill / MCP two-stage signature chain)
            "install_requests.list" => {
                require_manager!();
                boxed_frame(|| self.handle_install_requests_list(ctx)).await
            }
            "install_requests.mine" => boxed_frame(|| self.handle_install_requests_mine(ctx)).await,
            "install_requests.decide" => {
                require_manager!();
                boxed_frame(|| self.handle_install_requests_decide(params, ctx)).await
            }

            // ── Budget incidents (WP14-T14.6) ───────────────
            "budget.incidents" => {
                require_manager!();
                boxed_frame(|| self.handle_budget_incidents(params, ctx)).await
            }

            // ── Autopilot (department-scoped rules; admin-only breakers) ──────────────────────
            "autopilot.breakers" => {
                require_admin!();
                boxed_frame(|| self.handle_autopilot_breakers()).await
            }
            "autopilot.list" => {
                boxed_frame(|| self.handle_department_autopilot(method, params, ctx)).await
            }

            _ => boxed_frame(|| self.dispatch_ops(method, params, ctx, conn)).await,
        }
    }
}
