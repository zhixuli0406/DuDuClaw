//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

use super::*;

#[cfg(test)]
mod tests {
    use super::*;

    async fn employee_fixture() -> (tempfile::TempDir, MethodHandler, UserContext) {
        let home = tempfile::tempdir().unwrap();
        let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
        let user = db.create_user(
            "employee@example.test", "Employee", "password-test", UserRole::Employee,
        ).unwrap();
        let ctx = db.live_user_context(&user.id).unwrap().unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        handler.set_user_db(
            db,
            Arc::new(JwtConfig::new(b"test-secret-at-least-32-bytes-long!!")),
        ).await;
        (home, handler, ctx)
    }

    async fn read_payload(handler: &MethodHandler, ctx: &UserContext, params: Value) -> Value {
        match handler.handle("system.company_timezone", params, ctx).await {
            WsFrame::Response { ok: true, payload: Some(payload), .. } => payload,
            frame => panic!("expected successful timezone response, got {frame:?}"),
        }
    }

    #[tokio::test]
    async fn background_failures_rpc_requires_live_admin_and_is_read_only() {
        let (home, handler, employee) = employee_fixture().await;
        std::fs::write(home.path().join("config.toml"), "[account_loading]\ninherit_host_credentials=false\n").unwrap();
        for role in [UserRole::Employee, UserRole::Manager, UserRole::Admin] {
            let mut context = employee.clone();
            context.role = role; // A forged/stale Admin claim still has an employee live identity.
            assert!(matches!(handler.handle("system.background_failures", json!({}), &context).await,
                WsFrame::Response { ok: false, .. }));
        }
        let db = handler.user_db.read().await.clone().unwrap();
        let admin = db.create_user("admin@example.test", "Admin", "password-test", UserRole::Admin).unwrap();
        let context = db.live_user_context(&admin.id).unwrap().unwrap();
        crate::session_summarizer::summary_attempt_finished_for_agent_async(
            home.path(), "session", "async", "worker", Some(crate::session_summarizer::SummaryFailure::UtilityReason(
                crate::session_summarizer::UtilityFailure::NotLoggedIn))).await;
        let path = home.path().join("session_summary_retry.json");
        let before = std::fs::read(&path).unwrap();
        match handler.handle("system.background_failures", json!({"clear": true}), &context).await {
            WsFrame::Response { ok: true, payload: Some(payload), .. } => {
                assert_eq!(payload["failures"][0]["reason"], "not_logged_in");
                assert_eq!(payload["failures"][0]["count"], 1);
                assert!(!payload.to_string().contains("session_summary_retry"));
            }
            frame => panic!("expected Admin status, got {frame:?}"),
        }
        assert_eq!(std::fs::read(&path).unwrap(), before);
        *handler.user_db.write().await = None;
        assert!(matches!(handler.handle("system.background_failures", json!({}), &context).await,
            WsFrame::Response { ok: false, .. }));
    }

    #[tokio::test]
    async fn company_timezone_rpc_returns_only_name_and_status() {
        let (home, handler, ctx) = employee_fixture().await;
        assert_eq!(ctx.role, UserRole::Employee);
        assert_eq!(read_payload(&handler, &ctx, json!({})).await,
            json!({"timezone": null, "status": "unset", "source": null}));

        for (config, timezone, status) in [
            ("[general]\ncompany_timezone = 'Asia/Taipei'\n", Some("Asia/Taipei"), "set"),
            ("[general]\n", None, "unset"),
            ("[general]\ncompany_timezone = ''\n", None, "unset"),
            ("[general]\ncompany_timezone = 'Not/AZone'\n", None, "invalid"),
            ("[general]\ncompany_timezone = 42\n", None, "invalid"),
            ("invalid toml [", None, "invalid"),
        ] {
            std::fs::write(home.path().join("config.toml"), config).unwrap();
            let payload = read_payload(&handler, &ctx, json!({})).await;
            assert_eq!(payload,
                json!({"timezone": timezone, "status": status, "source": null}));
            assert!(!payload.to_string().contains("Not/AZone"));
        }
    }

    #[tokio::test]
    async fn company_timezone_rpc_is_read_only() {
        let (home, handler, ctx) = employee_fixture().await;
        let path = home.path().join("config.toml");
        let config = b"# Preserve these bytes\n[general]\ncompany_timezone = 'Asia/Taipei'\n";
        std::fs::write(&path, config).unwrap();
        assert_eq!(read_payload(&handler, &ctx, json!({"timezone": "Asia/Tokyo"})).await,
            json!({"timezone": "Asia/Taipei", "status": "set", "source": null}));
        assert_eq!(std::fs::read(&path).unwrap(), config);
        assert!(matches!(
            handler.handle("system.update_config", json!({"company_timezone": "Asia/Tokyo"}), &ctx).await,
            WsFrame::Response { ok: false, .. }
        ));
        assert_eq!(std::fs::read(&path).unwrap(), config);
    }

    #[tokio::test]
    async fn company_timezone_rpc_source_requires_exact_value() {
        let (home, handler, ctx) = employee_fixture().await;
        for (raw_source, source) in [
            ("'detected_at_upgrade'", Some("detected_at_upgrade")),
            ("'detected_at_upgrade '", None),
            ("'DETECTED_AT_UPGRADE'", None),
            ("'private-config-value'", None),
            ("42", None),
        ] {
            std::fs::write(home.path().join("config.toml"), format!(
                "[general]\ncompany_timezone = 'Asia/Taipei'\ncompany_timezone_source = {raw_source}\n",
            )).unwrap();
            assert_eq!(read_payload(&handler, &ctx, json!({})).await,
                json!({"timezone": "Asia/Taipei", "status": "set", "source": source}));
        }
    }
}

impl MethodHandler {
    pub(crate) async fn dispatch_system(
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

        match method {
            "compliance.generate" => {
                require_admin!();
                boxed_frame(|| self.handle_compliance_generate(params, ctx)).await
            }
            "credentials.audit_list" | "credentials.audit_get" | "credentials.audit_update" => {
                require_admin!();
                boxed_frame(|| self.handle_credentials_audit(method, params)).await
            }
            "data_exports.create" => boxed_frame(|| self.handle_data_exports_create(params, ctx)).await,
            "data_exports.get" => boxed_frame(|| self.handle_data_exports_get(params, ctx)).await,
            "data_exports.cancel" => boxed_frame(|| self.handle_data_exports_cancel(params, ctx)).await,
            "system.product_profile" => match crate::product_policy::payload(&self.home_dir) {
                Ok(payload) => WsFrame::ok_response("", payload),
                Err(error) => WsFrame::error_response("", &error),
            },
            "system.background_failures" => {
                require_admin!();
                // Recheck live role; an absent identity database also denies.
                if self.mfa_require_current_admin(ctx).await.is_err() {
                    return WsFrame::error_response("", "Admin access required");
                }
                let home = self.home_dir.clone();
                match tokio::task::spawn_blocking(move || crate::session_summarizer::background_failures(&home)).await {
                    Ok(Ok(mut payload)) => {
                        let registry = self.registry.read().await;
                        if let Some(rows) = payload["failures"].as_array_mut() {
                            for row in rows {
                                let name = row["agent_id"].as_str().and_then(|id| registry.get(id))
                                    .map(|agent| if agent.config.agent.display_name.is_empty() { agent.config.agent.name.clone() } else { agent.config.agent.display_name.clone() });
                                row["agent_name"] = serde_json::to_value(name).unwrap_or(Value::Null);
                            }
                        }
                        WsFrame::ok_response("", payload)
                    }
                    _ => WsFrame::error_response("", "Background job status unavailable"),
                }
            }
            "system.company_timezone" => {
                use duduclaw_core::company_timezone::{self, CompanyZone};

                let (timezone, status) = match company_timezone::read(&self.home_dir) {
                    CompanyZone::Set(zone) => (Some(zone.name()), "set"),
                    CompanyZone::Unset => (None, "unset"),
                    CompanyZone::Invalid => (None, "invalid"),
                };
                let source = company_timezone::read_source(&self.home_dir)
                    .filter(|source| source == "detected_at_upgrade");
                WsFrame::ok_response("", json!({
                    "timezone": timezone,
                    "status": status,
                    "source": source,
                }))
            }
            "finetune.datasets.delete" => {
                require_admin!();
                let id = params.get("dataset_id").and_then(|v| v.as_str()).unwrap_or("");
                finetune_frame(
                    crate::finetune::dataset::delete(&self.home_dir, id)
                        .map(|()| json!({ "deleted": true })),
                )
            }
            "finetune.datasets.build" => {
                require_admin!();
                if let Err(e) = crate::finetune::require_generalized_training_lineage() {
                    return finetune_error_frame(&e);
                }
                let id = params.get("dataset_id").and_then(|v| v.as_str()).unwrap_or("");
                let format = params.get("format").and_then(|v| v.as_str()).unwrap_or("sharegpt");
                let prefs = params
                    .get("preference_pairs")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let sources: crate::finetune::dataset::DatasetSources = params
                    .get("sources")
                    .cloned()
                    .map(serde_json::from_value)
                    .transpose()
                    .unwrap_or_default()
                    .unwrap_or_default();
                finetune_frame(
                    crate::finetune::dataset::build(&self.home_dir, id, sources, format, prefs)
                        .map(|d| json!({ "dataset": d })),
                )
            }
            "finetune.datasets.preview" => {
                require_admin!();
                let id = params.get("dataset_id").and_then(|v| v.as_str()).unwrap_or("");
                let n = params.get("n").and_then(|v| v.as_u64()).unwrap_or(5) as usize;
                finetune_frame(crate::finetune::dataset::preview(&self.home_dir, id, n))
            }
            // Privacy gate: naming the on-disk path is the first step of
            // moving curated customer data off this machine, so the caller
            // must acknowledge that explicitly. Absent field = refusal.
            "finetune.datasets.export" => {
                require_admin!();
                if let Err(e) = crate::finetune::require_generalized_training_lineage() {
                    return finetune_error_frame(&e);
                }
                let id = params.get("dataset_id").and_then(|v| v.as_str()).unwrap_or("");
                let ack = params
                    .get("acknowledged_data_leaves_device")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                finetune_frame(crate::finetune::dataset::export(&self.home_dir, id, ack))
            }
            "finetune.jobs.list" => {
                require_admin!();
                finetune_frame(
                    crate::finetune::jobs::list(&self.home_dir).map(|j| json!({ "jobs": j })),
                )
            }
            "finetune.jobs.create" => {
                require_admin!();
                if let Err(e) = crate::finetune::require_generalized_training_lineage() {
                    return finetune_error_frame(&e);
                }
                let ack = params
                    .get("acknowledged_data_leaves_device")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                match crate::finetune::jobs::config_from_params(&params) {
                    Ok(cfg) => finetune_frame(
                        boxed_frame(|| crate::finetune::jobs::create(&self.home_dir, cfg, ack))
                            .await
                            .map(|j| json!({ "job": j })),
                    ),
                    Err(e) => finetune_error_frame(&e),
                }
            }
            "finetune.jobs.status" => {
                require_admin!();
                let id = params.get("job_id").and_then(|v| v.as_str()).unwrap_or("");
                finetune_frame(
                    boxed_frame(|| crate::finetune::jobs::status(&self.home_dir, id))
                        .await
                        .map(|j| json!({ "job": j })),
                )
            }
            "finetune.jobs.cancel" => {
                require_admin!();
                let id = params.get("job_id").and_then(|v| v.as_str()).unwrap_or("");
                finetune_frame(
                    boxed_frame(|| crate::finetune::jobs::cancel(&self.home_dir, id))
                        .await
                        .map(|j| json!({ "job": j })),
                )
            }
            // Import moves data ONTO the box, so it is not gated.
            "finetune.import" => {
                require_admin!();
                let src = params
                    .get("path_or_url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                finetune_frame(boxed_frame(|| crate::finetune::import::import(&self.home_dir, src)).await)
            }

            "runtime.detect" => boxed_frame(|| self.handle_runtime_detect()).await,
            // ── WP2 / D16: onboarding one-click CLI install ──────────────
            // Admin-only. The only accepted parameter is a provider NAME,
            // matched against a hard-coded whitelist in `runtime_install.rs`;
            // the command that runs is a compile-time constant. See that
            // module's header for the full security model.
            "runtime.install" => {
                require_admin!();
                boxed_frame(|| self.handle_runtime_install(params, ctx)).await
            }
            "system.config" => {
                require_admin!();
                boxed_frame(|| self.handle_system_config()).await
            }
            "system.update_config" => {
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
                boxed_frame(|| self.handle_system_update_config(params, ctx)).await
            }
            // ── v1.68: raw config editor (admin; masked read, validated +
            //    backed-up + audited write) ──
            "config.raw.get" => {
                require_admin!();
                boxed_frame(|| self.handle_config_raw_get(params)).await
            }
            "config.raw.set" => {
                require_admin!();
                boxed_frame(|| self.handle_config_raw_set(params, ctx)).await
            }
            // ── WP21 §2.8: delegation permissions (owner/admin only) ─────
            // Who may hand work to whom, org-wide. Admin-gated like every
            // other config-writing RPC; the write takes effect on the next
            // delegation decision (enforcement re-reads config.toml).
            "admin_ai.get" => {
                require_admin!();
                boxed_frame(|| self.handle_admin_ai_get(ctx)).await
            }
            "admin_ai.set" => {
                require_admin!();
                boxed_frame(|| self.handle_admin_ai_set(params, ctx)).await
            }
            "delegation.get" => {
                require_admin!();
                boxed_frame(|| self.handle_delegation_get()).await
            }
            "delegation.set" => {
                require_admin!();
                boxed_frame(|| self.handle_delegation_set(params, ctx)).await
            }
            // RM-137: read-only effective delegation for one employee (the
            // employee page). Same gate as `agents.export_profile`: Manager
            // and up, with view access to that employee, re-read from
            // users.db (Admin passes both).
            "delegation.effective" => {
                require_manager!();
                let agent_id = check_agent!(AccessLevel::Viewer);
                // RM-137 L1: the live (re-read) context also decides which
                // allow-pair peers the payload may name.
                let viewer = match crate::agent_files::flow::require_live_agent_access(
                    &self.home_dir,
                    ctx,
                    &agent_id,
                    AccessLevel::Viewer,
                ) {
                    Ok(fresh) => fresh,
                    Err(e) => return WsFrame::error_response("", &e),
                };
                boxed_frame(|| self.handle_delegation_effective(&agent_id, &viewer)).await
            }
            // ── v1.54: 校準式 forward model + held-out 學習閘 全域開關 ─────
            // Global `[task_forward_model]` toggles. Admin-gated like every
            // other config-writing RPC. `calibration_enabled` /
            // `held_out_gate_enabled` are re-read per task settle/consolidate,
            // so they take effect on the next task with no restart; the
            // `enabled` master switch also gates a forward-model predict hook
            // constructed once at gateway startup, so flipping it fully takes
            // effect after a restart (see `handle_task_forward_model_set`).
            "task_forward_model.get" => {
                require_admin!();
                boxed_frame(|| self.handle_task_forward_model_get()).await
            }
            "task_forward_model.set" => {
                require_admin!();
                boxed_frame(|| self.handle_task_forward_model_set(params, ctx)).await
            }
            "system.autostart.status" => {
                require_admin!();
                boxed_frame(|| self.handle_system_autostart_status()).await
            }
            // RM-166 round 2: bounded manual identity-token grace. Start also
            // needs a fresh password step-up (in the handler); both audited.
            "system.identity_grace_start" => {
                require_admin!();
                boxed_frame(|| self.handle_identity_grace_start(params, ctx)).await
            }
            "system.identity_grace_end" => {
                require_admin!();
                boxed_frame(|| self.handle_identity_grace_end(ctx)).await
            }
            "system.autostart.set" => {
                require_admin!();
                boxed_frame(|| self.handle_system_autostart_set(params)).await
            }
            "system.version" => boxed_frame(|| self.handle_system_version()).await,
            "system.check_update" => {
                require_admin!();
                boxed_frame(|| self.handle_system_check_update()).await
            }
            "system.apply_update" => {
                require_admin!();
                boxed_frame(|| self.handle_system_apply_update(params)).await
            }
            "system.protected_update_status" => {
                require_admin!();
                boxed_frame(|| self.handle_protected_update_status(params)).await
            }
            "system.restart_pending_update" => {
                require_admin!();
                boxed_frame(|| self.handle_system_restart_pending_update()).await
            }
            // RM-155: bare macOS install → DuDuClaw Gateway.app (admin).
            "system.migrate_bundle" => {
                require_admin!();
                boxed_frame(|| self.handle_system_migrate_bundle()).await
            }

            // ── Logs (manager+) ──────────────────────────────
            "logs.subscribe" => {
                require_manager!();
                // v1.81 P1g (a*): the raw log tail is unstructured and can
                // carry another person's Personal employee's names and
                // previews; it bypasses the per-subscriber push filter, so in
                // protected mode it is refused to anyone who has such an
                // employee hidden (fail closed, no step-up path).
                if let Err(frame) = self.p1g_log_tail_allowed(ctx).await {
                    return frame;
                }
                self.handle_logs_subscribe(params)
            }
            "logs.unsubscribe" => self.handle_logs_unsubscribe(params),

            // ── Security (admin only) ────────────────────────
            "security.audit_log" => {
                require_admin!();
                boxed_frame(|| self.handle_security_audit_log(params)).await
            }
            // RM-026: one employee's permission-change history (reads the
            // global audit log, so it is Admin-only like `security.audit_log`).
            "agents.permission_history" => {
                require_admin!();
                boxed_frame(|| self.handle_agents_permission_history(params)).await
            }
            "audit.unified_log" => {
                require_admin!();
                boxed_frame(|| self.handle_audit_unified_log(params)).await
            }
            "audit.resolve_session_digest" => {
                require_admin!();
                boxed_frame(|| self.handle_history_resolve_digest(params)).await
            }
            "audit.evolution_query" => {
                require_admin!();
                boxed_frame(|| self.handle_audit_evolution_query(params)).await
            }
            "audit.reliability_summary" => {
                require_admin!();
                boxed_frame(|| self.handle_audit_reliability_summary(params)).await
            }
            "security.egress_shadow_report" => {
                require_admin!();
                boxed_frame(|| self.handle_security_egress_shadow_report(params)).await
            }
            "security.audit_verify" => {
                require_admin!();
                boxed_frame(|| self.handle_security_audit_verify()).await
            }
            "security.status" => {
                require_admin!();
                boxed_frame(|| self.handle_security_status()).await
            }
            // WP-K: dashboard "credential hygiene" friendly cleanup surface —
            // detect plaintext credentials in config.toml (paths only, never
            // values) and remove ONLY the ones with a confirmed `_enc` twin.
            "security.credential_hygiene" => {
                require_admin!();
                boxed_frame(|| self.handle_security_credential_hygiene()).await
            }
            // WP-H1 P1: the structured credential list — every field's
            // `describe()` verdict (source / writable / residue), no values.
            "security.credential_inventory" => {
                require_admin!();
                boxed_frame(|| self.handle_security_credential_inventory()).await
            }
            "security.credential_cleanup" => {
                require_admin!();
                boxed_frame(|| self.handle_security_credential_cleanup(ctx)).await
            }
            // B2c: the protected key in the OS credential store (person
            // identities). Admin only; never returns key material.
            "security.credential_protection" => {
                require_admin!();
                boxed_frame(|| self.handle_security_credential_protection()).await
            }
            "security.credential_protection_enable" => {
                require_admin!();
                boxed_frame(|| self.handle_security_credential_protection_enable(params, ctx)).await
            }
            "security.credential_protection_disable" => {
                require_admin!();
                boxed_frame(|| self.handle_security_credential_protection_disable(params, ctx)).await
            }

            // ── Security Audit (secaudit dashboard, DESIGN-code-security-
            // audit-2026-08 §3.1, manager+) — reads/reviews reports written
            // by `duduclaw secaudit --save`. Read RPCs and the human-review
            // write RPC are all manager+ (same bar as `analytics.*` below,
            // not the admin-only `security.*` credential surfaces above).
            "secaudit.reports" => {
                require_manager!();
                boxed_frame(|| self.handle_secaudit_reports()).await
            }
            "secaudit.report" => {
                require_manager!();
                boxed_frame(|| self.handle_secaudit_report(params)).await
            }
            "secaudit.finding_status" => {
                require_manager!();
                boxed_frame(|| self.handle_secaudit_finding_status(params, ctx)).await
            }

            // ── Analytics (manager+) ────────────────────────
            "analytics.summary" => {
                require_manager!();
                boxed_frame(|| self.handle_analytics_summary(params)).await
            }
            "analytics.conversations" => {
                require_manager!();
                boxed_frame(|| self.handle_analytics_conversations()).await
            }
            "analytics.cost_savings" => {
                require_manager!();
                boxed_frame(|| self.handle_analytics_cost_savings()).await
            }

            // ── Heartbeat (manager+) ─────────────────────────
            "heartbeat.status" => {
                require_manager!();
                boxed_frame(|| self.handle_heartbeat_status()).await
            }
            "heartbeat.trigger" => {
                require_manager!();
                boxed_frame(|| self.handle_heartbeat_trigger(params, ctx)).await
            }

            // ── Evolution (manager+, H3 fix) ─────────────────
            "evolution.status" => {
                require_manager!();
                boxed_frame(|| self.handle_evolution_status()).await
            }
            // Evolution v3 dashboard convergence (WP: TODO-evolution-v3-2026-08.md
            // §"dashboard 統一收斂"). Same access bar as the rest of the
            // `evolution.*` family — manager+ only, optional `agent_id` scopes to
            // one agent server-side without an extra ACL round-trip.
            "evolution.stagnation" => {
                require_manager!();
                boxed_frame(|| self.handle_evolution_stagnation(params)).await
            }
            "evolution.telemetry" => {
                require_manager!();
                boxed_frame(|| self.handle_evolution_telemetry(params)).await
            }
            // ── Forward model / calibration views (manager+) — the v1.53/54
            //    predict-act-verify layer's first dashboard surface. Generic:
            //    reads only the platform store (prediction.db), any agent. ──
            "forward.summary" => {
                require_manager!();
                boxed_frame(|| self.handle_forward_summary(params)).await
            }
            "forward.recent" => {
                require_manager!();
                boxed_frame(|| self.handle_forward_recent(params, ctx)).await
            }
            "forward.chain" => {
                require_manager!();
                boxed_frame(|| self.handle_forward_chain(params, ctx)).await
            }
            "forward.calibration" => {
                require_manager!();
                boxed_frame(|| self.handle_forward_calibration(params)).await
            }
            "forward.states" => {
                require_manager!();
                boxed_frame(|| self.handle_forward_states(params)).await
            }

            // ── Belief Loop (WP4, design-market-belief-loop-2026-08)
            //    — external-world belief bookkeeping, parallel to
            //    the task forward model above. Same access bar / fail-open
            //    shape as forward.*: manager+ only, reads prediction.db. ──
            "belief.recent" => {
                require_manager!();
                boxed_frame(|| self.handle_belief_recent(params)).await
            }
            "belief.summary" => {
                require_manager!();
                boxed_frame(|| self.handle_belief_summary(params)).await
            }

            // ── Playbook (agent-scoped gene-shaped experience entries) ──
            // Read surfaces mirror the `memory.*` H2-fix ACL shape (Viewer);
            // `retire` is a destructive-but-recoverable per-entry mutation, so
            // it takes the same Owner bar as `memory.forget`.
            "playbook.list" => {
                let _ = check_agent!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_playbook_list(params)).await
            }
            "playbook.export" => {
                let _ = check_agent!(AccessLevel::Viewer);
                boxed_frame(|| self.handle_playbook_export(params)).await
            }
            "playbook.retire" => {
                let _ = check_agent!(AccessLevel::Owner);
                boxed_frame(|| self.handle_playbook_retire(params)).await
            }

            // ── Cost / cache-efficiency telemetry ──
            "cost.summary" => {
                require_admin!();
                boxed_frame(|| self.handle_cost_summary(params)).await
            }
            "cost.agents" => {
                require_admin!();
                boxed_frame(|| self.handle_cost_agents(params)).await
            }
            "cost.recent" => {
                require_admin!();
                boxed_frame(|| self.handle_cost_recent(params)).await
            }
            "cost.department_summary" => {
                boxed_frame(|| self.handle_cost_department_summary(params, ctx)).await
            }
            "cost.department_recent" => {
                boxed_frame(|| self.handle_cost_department_recent(params, ctx)).await
            }
            "cost.by_model" => {
                if !ctx.is_admin() {
                    use crate::dept_grants::{department_grant_allows, DeptGrantView, GrantAction, GrantGroup};
                    let view = DeptGrantView::load(self, ctx).await;
                    let allowed = params.get("agent_id").and_then(Value::as_str)
                        .is_some_and(|id| department_grant_allows(&view, id, GrantGroup::Cost, GrantAction::Read));
                    if !allowed { return WsFrame::error_response("", "permission denied"); }
                }
                boxed_frame(|| self.handle_cost_by_model(params)).await
            }
            "cost.by_role" => {
                require_admin!();
                boxed_frame(|| self.handle_cost_by_role(params)).await
            }

            // ── Read-only SQL data sources (admin only, §13.7 WP-D) ──────────
            // One arm, exact method names (never a `starts_with` prefix — see
            // coding convention 2). Everything else lives in `db_sources_rpc`.
            "db_sources.list"
            | "db_sources.test"
            | "db_sources.upsert"
            | "db_sources.remove"
            | "db_sources.tables" => {
                require_admin!();
                boxed_frame(|| crate::db_sources_rpc::dispatch(&self.registry, &self.home_dir, method, params))
                    .await
            }
            // WP-A: per-agent `[capabilities] db_sources` grants. Same family,
            // same admin gate — implemented in `db_source_grants`. v1.81 P1h
            // (N5): another person's Personal employees are left out of the
            // list and kept out of the `set` diff (their grants merged back,
            // never named in the reply or the activity row).
            "db_sources.grants.list" | "db_sources.grants.set" => {
                require_admin!();
                let hidden = match self.personal_hidden_agents(ctx).await {
                    Ok(hidden) => hidden,
                    Err(message) => return WsFrame::error_response("", message),
                };
                if method == "db_sources.grants.list" {
                    boxed_frame(|| crate::db_source_grants::list_hiding(&self.home_dir, &hidden)).await
                } else {
                    boxed_frame(|| crate::db_source_grants::set_hiding(&self.registry, &self.home_dir, params, &hidden))
                        .await
                }
            }

            // ── Odoo (admin only) ────────────────────────────
            "odoo.access_get" | "odoo.access_set" | "odoo.agent_access_set" => {
                if acl::require_role(ctx, UserRole::Admin).is_err() {
                    return super::odoo_access_rpc::browser_admin_required();
                }
                if method == "odoo.agent_access_set" {
                    boxed_frame(|| self.handle_odoo_agent_access_set(params, ctx)).await
                } else {
                    boxed_frame(|| self.handle_odoo_access_rpc(method, params, ctx)).await
                }
            }
            "odoo.status" => {
                require_admin!();
                boxed_frame(|| self.handle_odoo_status()).await
            }
            "odoo.config" => {
                require_admin!();
                boxed_frame(|| self.handle_odoo_config()).await
            }
            "odoo.permission_options" => {
                require_admin!();
                boxed_frame(|| self.handle_odoo_permission_options()).await
            }
            "odoo.configure" => {
                require_admin!();
                boxed_frame(|| self.handle_odoo_configure(params)).await
            }
            "odoo.test" => {
                require_admin!();
                boxed_frame(|| self.handle_odoo_test(params)).await
            }
            "odoo.schema_scan" => {
                require_admin!();
                boxed_frame(|| self.handle_odoo_schema_scan()).await
            }
            // Schema introspection — enumerate models/fields + write to wiki.
            "odoo.discover_schema" => {
                require_admin!();
                boxed_frame(|| self.handle_odoo_discover_schema(params)).await
            }
            // RFC-21 §2: per-agent Odoo credential isolation.
            "odoo.agent_config_get" => {
                require_admin!();
                boxed_frame(|| self.handle_odoo_agent_config_get(params)).await
            }
            "odoo.agent_config_set" => {
                require_admin!();
                boxed_frame(|| self.handle_odoo_agent_config_set(params)).await
            }
            "odoo.agent_test" => {
                require_admin!();
                boxed_frame(|| self.handle_odoo_agent_test(params)).await
            }
            // Odoo website Live Chat bridge (crate::odoo_livechat).
            "odoo.livechat.get" => {
                require_admin!();
                boxed_frame(|| self.handle_odoo_livechat_get()).await
            }
            "odoo.livechat.status" => {
                require_admin!();
                boxed_frame(|| self.handle_odoo_livechat_status()).await
            }
            "odoo.livechat.set" => {
                require_admin!();
                boxed_frame(|| self.handle_odoo_livechat_set(params, ctx)).await
            }
            "odoo.livechat.test" => {
                require_admin!();
                boxed_frame(|| self.handle_odoo_livechat_test(params)).await
            }
            "odoo.livechat.resume" => {
                require_admin!();
                boxed_frame(|| self.handle_odoo_livechat_resume(params, ctx)).await
            }

            // ── User management (admin only) ─────────────────
            // ── Personal dashboard (WP15) — per-user, no extra gate ──
            "dashboard.widgets.catalog" => boxed_frame(|| self.handle_dashboard_widgets_catalog(ctx)).await,
            "dashboard.layout.get" => boxed_frame(|| self.handle_dashboard_layout_get(ctx)).await,
            "dashboard.layout.set" => boxed_frame(|| self.handle_dashboard_layout_set(params, ctx)).await,

            _ => boxed_frame(|| self.dispatch_org(method, params, ctx, conn)).await,
        }
    }
}
