//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

use super::*;

impl MethodHandler {
    pub(crate) async fn dispatch_core(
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
        // Helper: check agent access from params, return error frame on failure.
        macro_rules! check_agent {
            ($min_level:expr) => {
                match acl::extract_and_check_agent(ctx, &params, $min_level) {
                    Ok(id) => id,
                    Err(e) => return WsFrame::error_response("", &e),
                }
            };
        }
        // v1.81 P1g: the explicit Admin management allowlist (name / status
        // metadata, pause / resume). `check_agent!` refuses another person's
        // Personal employee for every role; this keeps the Admin shortcut.
        macro_rules! check_agent_mgmt {
            ($min_level:expr) => {
                match acl::extract_and_check_management(ctx, &params, $min_level) {
                    Ok(id) => id,
                    Err(e) => return WsFrame::error_response("", &e),
                }
            };
        }

        match method {
            "connect.challenge" => self.handle_connect_challenge(params),
            "connect" => self.handle_connect(params),
            "ping" => WsFrame::ok_response("", json!({ "pong": true })),
            "hello-ok" => self.handle_hello_ok(params),
            "tools.catalog" => self.handle_tools_catalog(params),
            "tools.third_party_rows" => {
                require_admin!();
                boxed_frame(|| self.handle_tools_third_party_rows(params, ctx)).await
            }
            "tools.builtin_catalog" => {
                // Non-sensitive static catalog for the capability editor picker;
                // any authenticated user (same tier as `agents.list`) may read it.
                if let Err(e) = acl::require_role(ctx, UserRole::Employee) {
                    return WsFrame::error_response("", &e);
                }
                self.handle_tools_builtin_catalog()
            }

            // ── Agent methods (filtered by binding) ──────────
            "agents.list" => boxed_frame(|| self.handle_agents_list_filtered(ctx, params)).await,
            "agents.org_chart" => {
                if let Err(e) = acl::require_role(ctx, UserRole::Employee) {
                    return WsFrame::error_response("", &e);
                }
                boxed_frame(|| self.handle_agents_org_chart(ctx)).await
            }
            // The WebChat `@` list / staff picker: what the caller may call,
            // including a Manager's team (`agents_callable_rpc.rs`). Any
            // signed-in account, both editions.
            "agents.callable" => boxed_frame(|| self.handle_agents_callable(ctx, params)).await,
            "agents.health" => {
                require_manager!();
                boxed_frame(|| self.handle_agents_health(ctx, params)).await
            }
            "agents.status" => {
                // P1g allowlist: runtime status metadata (audited for an
                // Admin on another person's Personal employee).
                let agent_id = check_agent_mgmt!(AccessLevel::Viewer);
                self.personal_metadata_audit(ctx, method, &agent_id).await;
                boxed_frame(|| self.handle_agents_status(params)).await
            }
            // ── WP-6F P1: agent presets ("職務組合"), read-only —────────
            // no switching UI in P1 (design §9); binding is CLI-only via
            // `duduclaw preset bind`.
            "presets.list" => {
                require_manager!();
                boxed_frame(|| self.handle_presets_list()).await
            }
            "presets.status" => {
                // P1g allowlist: the bound preset's name only.
                let agent_id = check_agent_mgmt!(AccessLevel::Viewer);
                self.personal_metadata_audit(ctx, method, &agent_id).await;
                boxed_frame(|| self.handle_presets_status(params)).await
            }
            "agents.export_profile" => {
                require_manager!();
                let _ = check_agent!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_agents_export_profile(params, ctx)).await
            }
            "agents.create" => {
                require_admin!();
                boxed_frame(|| self.handle_agents_create_as(params, Some(ctx))).await
            }
            "agents.delegate" => {
                // H1 fix: delegate is high-risk — requires operator-level access
                let _ = check_agent!(AccessLevel::Operator);
                boxed_frame(|| self.handle_agents_delegate(params, ctx)).await
            }
            "autonomy.pause" | "autonomy.resume" | "autonomy.status" => {
                boxed_frame(|| self.handle_autonomy_rpc(method, params, ctx)).await
            }
            "agents.pause" => {
                require_manager!();
                // P1g allowlist: operational control (audited below).
                let agent_id = check_agent_mgmt!(AccessLevel::Operator);
                match crate::agent_files::flow::require_live_management_access(&self.home_dir, ctx, &agent_id, AccessLevel::Operator) {
                    Ok(live) => {
                        if let Err(e) = acl::require_role(&live, UserRole::Manager) {
                            return WsFrame::error_response("", &e);
                        }
                    }
                    Err(e) => return WsFrame::error_response("", &e),
                }
                // v1.81 P1e: pausing another person's Personal employee is audited.
                if let Err(e) = self.personal_control_audit(ctx, method, &agent_id).await {
                    return WsFrame::error_response("", e);
                }
                boxed_frame(|| self.handle_agents_pause(params, ctx)).await
            }
            "agents.resume" => {
                require_manager!();
                // P1g allowlist: operational control (audited below).
                let agent_id = check_agent_mgmt!(AccessLevel::Operator);
                match crate::agent_files::flow::require_live_management_access(&self.home_dir, ctx, &agent_id, AccessLevel::Operator) {
                    Ok(live) => {
                        if let Err(e) = acl::require_role(&live, UserRole::Manager) {
                            return WsFrame::error_response("", &e);
                        }
                    }
                    Err(e) => return WsFrame::error_response("", &e),
                }
                // v1.81 P1e: resuming another person's Personal employee is audited.
                if let Err(e) = self.personal_control_audit(ctx, method, &agent_id).await {
                    return WsFrame::error_response("", e);
                }
                boxed_frame(|| self.handle_agents_resume(params, ctx)).await
            }
            "agents.update" => {
                // First a quick check against the session; then (D7) the
                // binding is re-read from users.db for the write itself.
                // v1.81 P1e: on another person's Personal employee the
                // dispatch gate (`personal_data_gate::write_scoped`) already
                // required the owner or an audited Admin step-up.
                let agent_id = check_agent!(AccessLevel::Owner);
                match crate::agent_files::flow::require_live_agent_access(&self.home_dir, ctx, &agent_id, AccessLevel::Owner) {
                    Ok(live) => boxed_frame(|| self.handle_agents_update_live(params, &live, ctx)).await,
                    Err(e) => WsFrame::error_response("", &e),
                }
            }
            "agents.remove" => {
                require_admin!();
                boxed_frame(|| self.handle_agents_remove_as(params, ctx)).await
            }
            // ── WP4 off-boarding lifecycle (all admin-gated) ──
            "agents.archive" => {
                require_admin!();
                boxed_frame(|| self.handle_agents_archive(params)).await
            }
            "agents.unarchive" => {
                require_admin!();
                boxed_frame(|| self.handle_agents_unarchive(params)).await
            }
            "agents.handoff" => {
                require_admin!();
                boxed_frame(|| self.handle_agents_handoff(params)).await
            }
            "agents.set_avatar" => {
                require_admin!();
                boxed_frame(|| self.handle_agents_set_avatar(params)).await
            }
            "agents.set_outfit" => {
                require_admin!();
                boxed_frame(|| self.handle_agents_set_outfit(params)).await
            }
            "agents.clear_avatar" => {
                require_admin!();
                boxed_frame(|| self.handle_agents_clear_avatar(params)).await
            }
            "agents.tool_pruning_status" | "agents.tool_pruning_restore" => {
                require_admin!();
                boxed_frame(|| self.handle_agents_tool_pruning(params, method == "agents.tool_pruning_restore")).await
            }
            "agents.inspect" => {
                let _ = check_agent!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_agents_inspect(params)).await
            }
            // E1: cheap avatar-only read (no telemetry / config serialization).
            "agents.avatar" => {
                // P1g allowlist: the avatar image (also in every listing).
                let agent_id = check_agent_mgmt!(AccessLevel::Viewer);
                self.personal_metadata_audit(ctx, method, &agent_id).await;
                boxed_frame(|| self.handle_agents_avatar(params)).await
            }

            // ── Premium team templates (dashboard onboarding staging flow) ──
            "templates.self_create.get" | "templates.self_create.set_settings"
            | "templates.self_create.preview" | "templates.self_create.open" | "templates.self_create.close" => {
                require_admin!();
                boxed_frame(|| self.handle_self_create_admin(method, params, ctx)).await
            }
            "templates.catalog" | "templates.get" | "templates.copy" | "templates.save" | "templates.apply" => {
                require_admin!();
                boxed_frame(|| self.handle_template_library(method, params, ctx)).await
            }
            "templates.industries" => {
                require_admin!();
                boxed_frame(|| self.handle_templates_industries()).await
            }
            "templates.stage" => {
                require_admin!();
                boxed_frame(|| self.handle_templates_stage(params)).await
            }
            "templates.roster" => {
                require_admin!();
                boxed_frame(|| self.handle_templates_roster(params)).await
            }
            "templates.role" => {
                require_admin!();
                boxed_frame(|| self.handle_templates_role(params)).await
            }
            "templates.create_agent" => {
                require_admin!();
                boxed_frame(|| self.handle_templates_create_agent(params, ctx)).await
            }

            // ── Behavioral contract (per-agent CONTRACT.toml, CON.1–CON.3) ──
            "contract.get" => {
                let agent_id = check_agent!(AccessLevel::Viewer);
                if let Err(e) = crate::agent_files::flow::require_live_agent_access(&self.home_dir, ctx, &agent_id, AccessLevel::Viewer) {
                    return WsFrame::error_response("", &e);
                }
                boxed_frame(|| self.handle_contract_get(params)).await
            }
            // The employee's Owner or an admin; the whole strict check runs
            // (loosening a boundary needs an admin's approval).
            "contract.update" => {
                let _ = check_agent!(AccessLevel::Owner);
                boxed_frame(|| self.handle_contract_update_live(params, ctx)).await
            }

            // ── Profile files (SOUL / IDENTITY / INSTRUCTIONS / CONTRACT,
            //    agent.toml read-only). Every handler re-reads the caller
            //    from users.db; the session check here is the quick first
            //    filter only. ──
            "agent_files.list" => {
                let _ = check_agent!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_agent_files_list(params, ctx)).await
            }
            "agent_files.get" => {
                let _ = check_agent!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_agent_files_get(params, ctx)).await
            }
            "agent_files.runtime_files" => {
                let _ = check_agent!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_agent_files_runtime_files(params, ctx)).await
            }
            "agent_files.diff" => {
                let _ = check_agent!(AccessLevel::Operator);
                boxed_frame(|| self.handle_agent_files_diff(params, ctx)).await
            }
            "agent_files.history" => {
                let _ = check_agent!(AccessLevel::Operator);
                boxed_frame(|| self.handle_agent_files_history(params, ctx)).await
            }
            "agent_files.save" => {
                let _ = check_agent!(AccessLevel::Owner);
                boxed_frame(|| self.handle_agent_files_save(params, ctx)).await
            }
            "agent_files.rollback" => {
                let _ = check_agent!(AccessLevel::Owner);
                boxed_frame(|| self.handle_agent_files_rollback(params, ctx)).await
            }
            "agent_files.withdraw" => boxed_frame(|| self.handle_agent_files_withdraw(params, ctx)).await,
            "agent_files.pending_get" => {
                require_admin!();
                boxed_frame(|| self.handle_agent_files_pending_get(params, ctx)).await
            }

            // ── Redaction / privacy (global config.toml [redaction], RED.1–RED.4) ──
            "redaction.leak_test.run" => {
                require_admin!();
                boxed_frame(|| self.handle_redaction_leak_test(method, params, ctx)).await
            }
            "redaction.keys.rotate" => {
                require_admin!();
                boxed_frame(|| self.handle_redaction_keys(method, params, ctx)).await
            }
            "redaction.get" => {
                require_admin!();
                boxed_frame(|| self.handle_redaction_get()).await
            }
            "redaction.canaries.list" | "redaction.canaries.set"
            | "redaction.model_checks.summary" | "redaction.canaries.acknowledge" => {
                require_admin!();
                boxed_frame(|| self.handle_redaction_model_checks(method, params, ctx)).await
            }
            "redaction.consistency.get" | "redaction.consistency.set" => {
                require_admin!();
                boxed_frame(|| self.handle_redaction_consistency(method, params, ctx)).await
            }
            "redaction.update" => {
                require_admin!();
                boxed_frame(|| self.handle_redaction_update(params)).await
            }
            // Same gating as `redaction.update`: a dry run writes vault rows
            // and reads the live rule set, so it is an operator action.
            "redaction.dry_run" => {
                require_admin!();
                boxed_frame(|| self.handle_redaction_dry_run(params)).await
            }

            // §13.2 「我的規則」 — same operator gate as the rest of
            // `redaction.*`: every one of these writes the rule set that
            // decides what leaves the deployment.
            "redaction.custom_rules.list" => {
                require_admin!();
                boxed_frame(|| self.handle_redaction_custom_rules_list()).await
            }
            "redaction.custom_rules.upsert" => {
                require_admin!();
                boxed_frame(|| self.handle_redaction_custom_rules_upsert(params)).await
            }
            "redaction.custom_rules.remove" => {
                require_admin!();
                boxed_frame(|| self.handle_redaction_custom_rules_remove(params)).await
            }
            "redaction.custom_rules.set_enabled" => {
                require_admin!();
                boxed_frame(|| self.handle_redaction_custom_rules_set_enabled(params)).await
            }
            "redaction.suggest_pattern" => {
                require_admin!();
                boxed_frame(|| self.handle_redaction_suggest_pattern(params, &ctx.user_id))
                    .await
            }
            "redaction.profiles.import" => {
                require_admin!();
                boxed_frame(|| self.handle_redaction_profiles_import(params)).await
            }
            "redaction.profiles.remove" => {
                require_admin!();
                boxed_frame(|| self.handle_redaction_profiles_remove(params)).await
            }

            // §13.4 「AI 智慧偵測」 model lifecycle. Same operator gate as the
            // rest of `redaction.*`: installing a 945 MB artefact and changing
            // what the detector can see are both operator actions.
            "voice.kokoro_status" => {
                require_admin!();
                WsFrame::ok_response("", crate::tts_kokoro::install::status(&self.home_dir))
            }
            "voice.kokoro_install" => {
                require_admin!();
                match crate::tts_kokoro::install::install_start(&self.home_dir) {
                    Ok(v) => WsFrame::ok_response("", v),
                    Err(e) => WsFrame::error_response("", &e),
                }
            }
            "redaction.model.status" => {
                require_admin!();
                boxed_frame(|| self.handle_redaction_model_status()).await
            }
            "redaction.model.install" => {
                require_admin!();
                boxed_frame(|| self.handle_redaction_model_install()).await
            }
            "redaction.model.cancel" => {
                require_admin!();
                boxed_frame(|| self.handle_redaction_model_cancel()).await
            }
            "redaction.model.remove" => {
                require_admin!();
                boxed_frame(|| self.handle_redaction_model_remove()).await
            }

            // IDR: identity resolution (RFC-21 §1 dashboard surface)
            "identity.config_get" => {
                require_admin!();
                boxed_frame(|| self.handle_identity_config_get()).await
            }
            "identity.config_set" => {
                require_admin!();
                boxed_frame(|| self.handle_identity_config_set(params)).await
            }
            "identity.resolve" => {
                require_admin!();
                boxed_frame(|| self.handle_identity_resolve(params)).await
            }

            // ── Skill synthesis auto-run (global config.toml [skill_synthesis], W19-P1) ──
            "skill_synthesis.get" => {
                require_admin!();
                boxed_frame(|| self.handle_skill_synthesis_get()).await
            }
            "skill_synthesis.update" => {
                require_admin!();
                boxed_frame(|| self.handle_skill_synthesis_update(params)).await
            }

            // ── Inference (global ~/.duduclaw/inference.toml, INF.1–INF.5) ──
            "inference.get" => {
                require_admin!();
                boxed_frame(|| self.handle_inference_get()).await
            }
            "inference.update" => {
                require_admin!();
                boxed_frame(|| self.handle_inference_update(params, ctx)).await
            }

            // ── WP-D: appliance local model (llama.cpp server on loopback).
            //    Reads are admin-only like the rest of the `inference.*`
            //    family — this surface exposes the machine's memory profile
            //    and the state root's layout. Every response is computed
            //    from a live scan/probe; nothing is asserted from config
            //    alone. See `inference_local.rs`. ──
            "inference.local.catalog" => {
                require_admin!();
                WsFrame::ok_response("", boxed_frame(|| crate::inference_local::catalog(&self.home_dir)).await)
            }
            "inference.local.status" => {
                require_admin!();
                WsFrame::ok_response("", boxed_frame(|| crate::inference_local::status(&self.home_dir)).await)
            }
            "inference.local.download" => {
                require_admin!();
                let id = params.get("id").and_then(|v| v.as_str()).unwrap_or("");
                if id.is_empty() {
                    WsFrame::error_response("", "id is required")
                } else {
                    match boxed_frame(|| crate::inference_local::download(id, &self.home_dir)).await {
                        Ok(v) => WsFrame::ok_response("", v),
                        Err(e) => WsFrame::error_response("", &e),
                    }
                }
            }
            "inference.local.serve" => {
                require_admin!();
                let file = params.get("model_file").and_then(|v| v.as_str()).unwrap_or("");
                let ctx = params
                    .get("ctx")
                    .and_then(|v| v.as_u64())
                    .and_then(|n| u32::try_from(n).ok());
                if file.is_empty() {
                    WsFrame::error_response("", "model_file is required")
                } else {
                    match boxed_frame(|| crate::inference_local::serve(file, ctx, &self.home_dir)).await {
                        Ok(v) => WsFrame::ok_response("", v),
                        Err(e) => WsFrame::error_response("", &e),
                    }
                }
            }
            "inference.local.stop" => {
                require_admin!();
                WsFrame::ok_response("", boxed_frame(|| crate::inference_local::stop()).await)
            }

            // ── MCP API keys (hashed store mcp_keys.db, RM-134; OAuth grants) ──
            "mcp_oauth_grants.list" => {
                require_admin!();
                boxed_frame(|| self.handle_mcp_oauth_grants_list()).await
            }
            "mcp_oauth_grants.revoke" => {
                if let Err(e) = acl::require_role(ctx, UserRole::Admin) {
                    let id = params.get("id").and_then(Value::as_str)
                        .and_then(|id| uuid::Uuid::parse_str(id).ok()).map(|id| id.to_string());
                    self.audit_mcp_oauth_revoke(ctx, id.as_deref(), "denied", None).await;
                    return WsFrame::error_response("", &e);
                }
                boxed_frame(|| self.handle_mcp_oauth_grants_revoke(params, ctx)).await
            }
            // `mcp_keys.*` (RM-134) is routed in `MethodHandler::dispatch`
            // before any extension, like the other bearer-secret namespaces.

            // ── Kill switch (global ~/.duduclaw/KILLSWITCH.toml, KS.1–KS.2) ──
            "killswitch.get" => {
                require_admin!();
                boxed_frame(|| self.handle_killswitch_get()).await
            }
            "killswitch.update" => {
                require_admin!();
                boxed_frame(|| self.handle_killswitch_update(params)).await
            }

            // ── Wiki namespace scope (.scope.toml, SCP.1) ──
            "wiki_scope.get" => {
                require_admin!();
                boxed_frame(|| self.handle_wiki_scope_get()).await
            }
            "wiki_scope.update" => {
                require_admin!();
                boxed_frame(|| self.handle_wiki_scope_update(params)).await
            }

            // ── Channel methods (admin only) ─────────────────
            "channels.status" => {
                require_admin!();
                boxed_frame(|| self.handle_channels_status()).await
            }
            "channels.add" => {
                require_admin!();
                boxed_frame(|| self.handle_channels_add(params)).await
            }
            "channels.test" => {
                require_admin!();
                boxed_frame(|| self.handle_channels_test(params)).await
            }
            "channels.remove" => {
                require_admin!();
                boxed_frame(|| self.handle_channels_remove(params)).await
            }
            // WP9: mint a one-time Telegram deep-link/QR bind token for a
            // specific AI employee (shared-bot onboarding). Admin only.
            "channels.telegram_bind_token" => {
                require_admin!();
                boxed_frame(|| self.handle_telegram_bind_token(params)).await
            }
            // WP1.1 (ecosystem): LINE OA add-friend link for the QR onboarding
            // card / printable poster. Admin only, same gate as its siblings.
            "channels.line_add_friend" => {
                require_admin!();
                boxed_frame(|| self.handle_line_add_friend()).await
            }

            // ── W2-2 (E1/E2, D-C1): behavior settings + access control ──
            // Read/write the same `ChannelSettingsManager`/`AccessController`
            // the `channel_config`/`pairing_manage` MCP tools use — one access
            // layer, two front doors. Admin-only, matching every other
            // `channels.*` method (these are security-relevant settings:
            // `admin_users` decides who can press `!STOP` in-channel).
            "channels.group_context_list" => {
                require_admin!();
                boxed_frame(|| self.handle_channels_group_context_list(params)).await
            }
            "channels.group_context_set" => {
                require_admin!();
                boxed_frame(|| self.handle_channels_group_context_set(params, ctx)).await
            }
            "channels.group_context_remove" => {
                require_admin!();
                boxed_frame(|| self.handle_channels_group_context_remove(params, ctx)).await
            }
            "channels.discord_agent_choices_get" => {
                require_admin!();
                boxed_frame(|| self.handle_channels_discord_agent_choices_get(params)).await
            }
            "channels.discord_agent_choices_set" => {
                require_admin!();
                boxed_frame(|| self.handle_channels_discord_agent_choices_set(params, ctx)).await
            }
            "channels.config_get" => {
                require_admin!();
                boxed_frame(|| self.handle_channels_config_get(params)).await
            }
            "channels.route_upgrade_preview" => {
                require_admin!();
                boxed_frame(|| self.handle_route_upgrade_preview()).await
            }
            "channels.config_set" => {
                require_admin!();
                boxed_frame(|| self.handle_channels_config_set(params, ctx)).await
            }
            "channels.access_get" => {
                require_admin!();
                boxed_frame(|| self.handle_channels_access_get(params)).await
            }
            "channels.access_set" => {
                require_admin!();
                boxed_frame(|| self.handle_channels_access_set(params, ctx)).await
            }
            "channels.pairing_list" => {
                require_admin!();
                boxed_frame(|| self.handle_channels_pairing_list()).await
            }
            "channels.pairing_revoke" => {
                require_admin!();
                boxed_frame(|| self.handle_channels_pairing_revoke(params, ctx)).await
            }

            // ── Account methods (admin only) ─────────────────
            // ── License (read-only snapshot of the gateway LicenseRuntime) ──
            //
            // `license.status` lets the dashboard render tier + expiry +
            // grace-period warnings without parsing ~/.duduclaw/license.json
            // directly. Manager-level access — the snapshot intentionally
            // omits the raw signature and customer email, so it is safe to
            // show to anyone who can already see operational metrics.
            "license.status" => {
                require_manager!();
                boxed_frame(|| self.handle_license_status(ctx.is_admin())).await
            }
            // Dashboard upgrade flow — install/redeem a commercial license
            // without touching the CLI. Admin-only: this changes what the
            // whole install is allowed to do.
            "license.fingerprint" => {
                require_admin!();
                boxed_frame(|| self.handle_license_fingerprint()).await
            }
            "license.activate" => {
                require_admin!();
                boxed_frame(|| self.handle_license_activate(params)).await
            }
            // RM-175: refresh from the control plane now (rate-limited,
            // single-flight). Admin-only like activation: it can change what
            // the whole install is allowed to do.
            "license.sync" => {
                require_admin!();
                boxed_frame(|| self.handle_license_sync()).await
            }

            "accounts.refresh_models" => {
                require_admin!();
                boxed_frame(|| self.handle_accounts_refresh_models(params)).await
            }
            "accounts.list" => {
                require_admin!();
                boxed_frame(|| self.handle_accounts_list()).await
            }
            "accounts.vendor_budget.set" => {
                require_admin!();
                boxed_frame(|| self.handle_vendor_budget_set(params, ctx, conn)).await
            }
            "accounts.budget_summary" => {
                require_manager!();
                boxed_frame(|| self.handle_budget_summary()).await
            }

            _ => boxed_frame(|| self.dispatch_knowledge(method, params, ctx, conn)).await,
        }
    }
}
