//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

#[allow(unused_imports)]
use super::*;

impl MethodHandler {
    /// Admin dispatch retains the existing Personal step-up gate. Self-created
    /// employees additionally require consent and a current human Admin in SQL.
    pub(crate) async fn handle_agents_remove_as(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let Some(agent) = params.get("agent_id").and_then(Value::as_str).filter(|id| is_valid_agent_id(id)) else {
            return WsFrame::error_response("", "Invalid agent_id format");
        };
        let Some(db) = self.user_db().await else { return WsFrame::error_response("", "permission denied"); };
        let admission = match self.acquire_seat_admission().await {
            Ok(guard) => guard,
            Err(error) => return super::agents_basic::seat_refusal_frame(error),
        };
        match db.is_self_created(agent) {
            Ok(true) => {
                if params.get("confirm").and_then(Value::as_bool) != Some(true) {
                    return WsFrame::error_response("", "Explicit deletion confirmation required");
                }
                self.remove_self_created_under(agent, ctx, true, &db, &admission).await
            }
            Ok(false) => self.remove_agent_under(params, &admission).await,
            Err(_) => WsFrame::error_response("", "permission denied"),
        }
    }

    /// Seat admission is already held by either the member or Admin adapter.
    pub(super) async fn remove_self_created_under(&self, agent: &str, ctx: &UserContext,
        admin: bool, db: &UserDb, admission: &duduclaw_core::agent_seats::SeatAdmission) -> WsFrame {
        use duduclaw_auth::self_create::SelfCreateDeleteActor;
        let actor = if admin { SelfCreateDeleteActor::Admin(ctx) } else { SelfCreateDeleteActor::Member(ctx) };
        if db.authorize_self_created_delete(actor, agent).is_err() {
            return WsFrame::error_response("", "self_create_ineligible");
        }
        let org = match super::org_change_rpc::lock_org(&self.home_dir).await {
            Ok(lock) => lock,
            Err(_) => return WsFrame::error_response("", "self_create_retry"),
        };
        let actor = if admin { SelfCreateDeleteActor::Admin(ctx) } else { SelfCreateDeleteActor::Member(ctx) };
        let committed = match db.authorize_self_created_delete(actor, agent) {
            Ok(committed) => committed,
            Err(_) => return WsFrame::error_response("", "self_create_ineligible"),
        };
        if let Err(error) = duduclaw_core::employee_incarnation::mark_cleanup_pending(&self.home_dir, agent) {
            warn!(agent, %error, "cannot persist employee cleanup fence");
            return WsFrame::error_response("", "self_create_retry");
        }
        let mut cleanup_errors = self.invalidate_agent_removal(agent);
        let commit = crate::agent_files::writer::Commit {
            home: &self.home_dir, agent_id: agent, key: crate::agent_files::FileKey::AgentToml,
            expected_hash: None,
            meta: crate::agent_files::writer::CommitMeta::new(&ctx.user_id, "self_create.delete"),
            baseline: crate::agent_files::writer::Baseline::Accept,
        };
        // A durable deletion is a cleanup retry, even if history IO is broken.
        // Identity and ownership above are revalidated after taking the org lock.
        let result = if committed { Ok(None) } else { crate::agent_files::writer::run_blocking(|| {
            crate::agent_files::writer::commit_locked_transactional(&commit, |current| {
                let mut table: toml::Table = current.parse().map_err(|_| "self_create_ineligible".to_owned())?;
                let section = table.get("agent").and_then(toml::Value::as_table).ok_or("self_create_ineligible")?;
                let role: duduclaw_core::types::AgentRole = section.get("role").ok_or("self_create_ineligible")?
                    .clone().try_into().map_err(|_| "self_create_ineligible".to_owned())?;
                if section.get("name").and_then(toml::Value::as_str) != Some(agent)
                    || matches!(role, duduclaw_core::types::AgentRole::Main)
                    || !matches!(section.get("status").and_then(toml::Value::as_str), Some("active" | "paused" | "terminated" | "archived" | "deleted")) {
                    return Err("self_create_ineligible".into());
                }
                // Crash recovery: the file may have landed before users.db committed.
                // The callback below revalidates Personal/Owner/identity in SQL even
                // when these bytes are unchanged.
                if section.get("status").and_then(toml::Value::as_str) == Some("deleted") {
                    return Ok(current.to_owned());
                }
                offboard_freeze_table(&mut table, "deleted")?;
                super::config_commit::render_preserving(current, &table)
            }, |path, before, after| {
                // Validate the exact serialized artifact before it takes effect.
                let final_table: toml::Table = after.parse().map_err(|_| "self_create_retry".to_owned())?;
                if final_table.get("agent").and_then(|v| v.get("status")).and_then(toml::Value::as_str) != Some("deleted")
                    || ["heartbeat", "evolution"].iter().any(|key|
                        final_table.get(*key).and_then(|v| v.get("enabled")).and_then(toml::Value::as_bool) != Some(false)) {
                    return Err("self_create_retry".into());
                }
                let actor = if admin { SelfCreateDeleteActor::Admin(ctx) } else { SelfCreateDeleteActor::Member(ctx) };
                // Fence durably before the IMMEDIATE users.db transaction.
                // Reopening a writer from its publication callback deadlocks.
                let replacement = super::config_commit::fence_replacement(path).map_err(|e| e.to_string())?;
                db.delete_self_created_under(actor, agent, admission,
                    || replacement.replace(after).map_err(|e| e.to_string()),
                    || replacement.replace(before).map_err(|e| e.to_string()))
            }, crate::org_change_approval::mirror_lock_wait(&self.home_dir)).map(Some)
        }) };
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(error) => {
                warn!(agent, error = %error.message(), "self-created employee deletion refused");
                return WsFrame::error_response("", "self_create_retry");
            }
        };
        if outcome.is_some_and(|outcome| outcome.history_warning.is_some()) {
            cleanup_errors.push("Employee deleted, but profile history finalization is pending");
        }
        let reloaded = crate::agent_files::writer::rescan_registry_after_delete(&self.registry, agent).await;
        if !reloaded {
            cleanup_errors.push("Employee deleted, but registry reload is pending");
        }
        let cleanup = self.finish_agent_removal(agent.to_owned(), cleanup_errors).await;
        // Re-creation uses this same org lock. Keep the incarnation check and
        // every name-targeted cleanup in one uninterrupted lifecycle operation.
        drop(org);
        if !matches!(cleanup, WsFrame::Response { ok: true, .. }) {
            return WsFrame::ok_response("", json!({"success": true, "agent_id": agent,
                "status": "deleted", "warning": "self_create_cleanup_pending"}));
        }
        cleanup
    }

    /// Soft-delete an agent (WP4). Marks `status = "deleted"` and halts the
    /// heartbeat/evolution kill-switch. MCP credentials are removed and every
    /// MCP key bound to the employee is permanently revoked (restoring the
    /// employee later does not bring them back); the agent
    /// directory and its `memory.db` stay on disk; the agent simply disappears
    /// from every list/route. Refuses the main agent (name kept `remove` for
    /// front-end compatibility, but the semantics are now soft, not hard).
    /// RM-149: the registry no longer loads it after the rescan this write
    /// triggers, it frees its licence seat, and `agents.unarchive` refuses it.
    pub(crate) async fn handle_agents_remove(&self, params: Value) -> WsFrame {
        let admission = match self.acquire_seat_admission().await {
            Ok(guard) => guard,
            Err(error) => return super::agents_basic::seat_refusal_frame(error),
        };
        self.remove_agent_under(params, &admission).await
    }

    pub(super) async fn remove_agent_under(&self, params: Value, admission: &duduclaw_core::agent_seats::SeatAdmission) -> WsFrame {
        self.remove_agent_under_with_fence(params, admission, false).await
    }

    /// A team rollback retains its cleanup fences until the entire journal is
    /// terminal, so a partially rolled-back id cannot be reused before recovery.
    pub(super) async fn remove_agent_under_with_fence(&self, params: Value,
        admission: &duduclaw_core::agent_seats::SeatAdmission, keep_cleanup_pending: bool) -> WsFrame {
        let agent_id = match params.get("agent_id").and_then(|v| v.as_str()) {
            Some(id) if !id.is_empty() => id.to_string(),
            _ => return WsFrame::error_response("", "Missing 'agent_id' parameter"),
        };

        if !is_valid_agent_id(&agent_id) {
            return WsFrame::error_response("", "Invalid agent_id format");
        }

        // Internal callers must not bypass the transactional self-create path.
        if let Some(db) = self.user_db().await {
            if !matches!(db.is_self_created(&agent_id), Ok(false)) {
                return WsFrame::error_response("", "Self-created employee requires authorized deletion");
            }
        }

        // Serialize ordinary Admin deletion and its cleanup retry with every
        // creation/import, just like the self-created employee path.
        let _org = match super::org_change_rpc::lock_org(&self.home_dir).await {
            Ok(lock) => lock,
            Err(error) => return WsFrame::error_response("", &error.to_string()),
        };
        let pending = match duduclaw_core::employee_incarnation::cleanup_pending(&self.home_dir, &agent_id) {
            Ok(pending) => pending,
            Err(error) => return WsFrame::error_response("", &error.to_string()),
        };
        if pending {
            let path = self.home_dir.join("agents").join(&agent_id).join("agent.toml");
            let deleted = std::fs::read_to_string(path).ok().and_then(|text| text.parse::<toml::Table>().ok())
                .is_some_and(|table| table.get("agent").is_some_and(|agent|
                    agent.get("name").and_then(toml::Value::as_str) == Some(agent_id.as_str())
                    && agent.get("role").cloned().and_then(|role| role.try_into::<duduclaw_core::types::AgentRole>().ok())
                        .is_some_and(|role| !matches!(role, duduclaw_core::types::AgentRole::Main))
                    && agent.get("status").and_then(toml::Value::as_str) == Some("deleted")));
            if deleted {
                let mut cleanup_errors = self.invalidate_agent_removal(&agent_id);
                if !crate::agent_files::writer::rescan_registry_after_delete(&self.registry, &agent_id).await {
                    cleanup_errors.push("Employee deleted, but registry reload is pending");
                }
                return self.finish_agent_removal_with_fence(agent_id, cleanup_errors, keep_cleanup_pending).await;
            }
        }

        // Refuse to remove the main / default agent — it anchors routing.
        {
            let reg = self.registry.read().await;
            match reg.get(&agent_id) {
                Some(agent) => {
                    if matches!(
                        agent.config.agent.role,
                        duduclaw_core::types::AgentRole::Main
                    ) {
                        return WsFrame::error_response("", "Cannot remove the main agent");
                    }
                }
                None => {
                    return WsFrame::error_response("", &format!("Agent not found: {agent_id}"));
                }
            }
        }

        if let Err(e) = duduclaw_core::employee_incarnation::mark_cleanup_pending(&self.home_dir, &agent_id) {
            return WsFrame::error_response("", &format!("Failed to fence employee cleanup: {e}"));
        }
        let cleanup_errors = self.invalidate_agent_removal(&agent_id);
        if let Err(e) = duduclaw_core::employee_incarnation::deleted(&self.home_dir, &agent_id) {
            return WsFrame::error_response("", &format!("Failed to retire employee identity: {e}"));
        }
        if let Err(e) = self.offboard_agent_toml_under(&agent_id, "deleted", admission).await {
            return WsFrame::error_response("", &format!("Failed to soft-delete agent: {e}"));
        }
        self.finish_agent_removal_with_fence(agent_id, cleanup_errors, keep_cleanup_pending).await
    }

    // Attempt invalidation before retiring/publishing the identity, but carry
    // failures through every cleanup step and retain the durable cleanup fence.
    fn invalidate_agent_removal(&self, agent_id: &str) -> Vec<&'static str> {
        let mut cleanup_errors = Vec::new();
        if let Err(error) = crate::approval::standing_send::lifecycle::invalidate(
            &self.home_dir, "agent", agent_id, "員工已移除",
        ) {
            warn!(agent = %agent_id, %error, "standing-send cleanup pending after deletion");
            cleanup_errors.push("Employee deleted, but standing-send authorization cleanup is pending");
        }
        cleanup_errors
    }

    async fn finish_agent_removal(&self, agent_id: String, cleanup_errors: Vec<&'static str>) -> WsFrame {
        self.finish_agent_removal_with_fence(agent_id, cleanup_errors, false).await
    }

    async fn finish_agent_removal_with_fence(&self, agent_id: String,
        mut cleanup_errors: Vec<&'static str>, keep_cleanup_pending: bool) -> WsFrame {
        if crate::native_sessions::sweep::remove_agent(&self.home_dir, &agent_id).is_err() {
            warn!(count = 1, "Native archives pending cleanup after employee deletion");
            cleanup_errors.push("Employee deleted, but native history cleanup is pending");
        }
        self.kb_own_offboard(&agent_id).await;
        if let Err(error) = crate::computer_use_sessions::workspace_admin::admin_sessions(&self.home_dir)
            .forget_login(&agent_id, "agent_removed").await {
            warn!(agent = %agent_id, %error, "browser login cleanup pending after deletion");
            cleanup_errors.push("Employee deleted, but browser login cleanup is pending");
        }
        crate::mcp_start::clear(&self.home_dir, &agent_id, None);
        // RM-134 fourth review (Medium 1): in the same operation, every MCP
        // key bound to this employee is permanently revoked (tombstoned,
        // audited), so it never works for a later employee with the same id.
        // On failure the keys stay refused (`status = "deleted"`) and the
        // gateway's key sweep tombstones them later.
        let revoked = {
            let home = self.home_dir.clone();
            let agent = agent_id.clone();
            tokio::task::spawn_blocking(move || {
                crate::mcp_keys_lifecycle::revoke_employee_keys(&home, &agent, "dashboard:agents.remove")
            })
            .await
        };
        let keys_revoked = match revoked {
            Ok(Ok(count)) => count,
            Ok(Err(error)) => {
                warn!(agent = %agent_id, %error, "MCP keys of the deleted employee not revoked yet");
                cleanup_errors.push("Employee deleted, but its MCP keys could not be revoked yet");
                0
            }
            Err(_) => {
                warn!(agent = %agent_id, "MCP key revocation for the deleted employee did not finish");
                cleanup_errors.push("Employee deleted, but its MCP keys could not be revoked yet");
                0
            }
        };
        if let Err(e) = duduclaw_security::mcp_secret_store::remove_agent(&self.home_dir, &agent_id) {
            warn!(agent = %agent_id, error = %e, "MCP credential cleanup failed after soft-delete");
            cleanup_errors.push("Employee deleted, but encrypted MCP credential cleanup failed");
        }
        // The profile file history goes to `agent_file_history/_trash/`
        // (kept, like the rest of the folder; archive keeps it in place).
        if let Err(e) = crate::agent_files::history::retire(&self.home_dir, &agent_id) {
            warn!(agent = %agent_id, error = %e, "profile file history not moved to _trash");
            cleanup_errors.push("Employee deleted, but profile history cleanup is pending");
        }

        if cleanup_errors.is_empty() && !keep_cleanup_pending {
            if let Err(error) = duduclaw_core::employee_incarnation::complete_cleanup(&self.home_dir, &agent_id) {
                warn!(agent = %agent_id, %error, "employee cleanup fence remains pending");
                cleanup_errors.push("Employee deleted, but its cleanup fence could not be cleared");
            }
        }
        if !cleanup_errors.is_empty() { return WsFrame::error_response("", &cleanup_errors.join("; ")); }

        crate::security_autopilot::audit_and_emit(
            &self.home_dir,
            &duduclaw_security::audit::AuditEvent::new(
                "agent_soft_delete",
                &agent_id,
                duduclaw_security::audit::Severity::Warning,
                json!({ "status": "deleted", "data_retained": true, "source": "dashboard",
                    "mcp_keys_revoked": keys_revoked }),
            ),
        );

        info!(
            agent_id = agent_id.as_str(),
            "Agent soft-deleted (data retained on disk)"
        );
        WsFrame::ok_response(
            "",
            json!({
                "success": true,
                "agent_id": agent_id,
                "status": "deleted",
                "data_retained": true,
                "mcp_keys_revoked": keys_revoked,
            }),
        )
    }

    /// Set `status` **and** flip the freeze kill-switch (`heartbeat.enabled` /
    /// `evolution.enabled = false`) in one atomic `agent.toml` write. Shared by
    /// archive + soft-delete so an off-boarded agent never keeps ticking.
    pub(crate) async fn offboard_agent_toml(&self, agent_id: &str, status: &str) -> Result<(), String> {
        let admission = self.acquire_seat_admission().await.map_err(|e| e.to_string())?;
        self.offboard_agent_toml_under(agent_id, status, &admission).await
    }

    async fn offboard_agent_toml_under(&self, agent_id: &str, status: &str,
        admission: &duduclaw_core::agent_seats::SeatAdmission) -> Result<(), String> {
        let cap = self.effective_agent_cap().await;
        let seat = duduclaw_core::agent_seats::resolve_agent_seat(admission.home(), agent_id)
            .map_err(|e| e.to_string())?.ok_or("找不到 AI 員工，未變更狀態。")?;
        if status == "archived" && seat.is_avatar_exempt() {
            if let Some(error) = self.seat_refusal_under(admission, 1, None).await {
                return Err(error["message"].as_str().unwrap_or(duduclaw_core::agent_seats::AVATAR_SEAT_REFUSAL).into());
            }
        }
        let before = duduclaw_core::agent_seats::seat_holders(admission.home()).map_err(|e| e.to_string())?.len();
        let original = std::sync::Arc::new(std::sync::Mutex::new(None));
        let saved = original.clone();
        let deleting = status == "deleted";
        let status = status.to_string();
        let home = admission.home().to_path_buf();
        let checked_id = agent_id.to_owned();
        self.update_agent_toml(agent_id, move |table| {
            if status == "archived" {
                if table
                    .get("agent")
                    .and_then(|agent| agent.get("role"))
                    .and_then(toml::Value::as_str)
                    == Some("main")
                {
                    return Err("Cannot archive the main agent".into());
                }
                super::channel_route_upgrade::check_archive_references(&home, &checked_id)?;
            }
            *saved.lock().unwrap() = Some(table.clone());
            offboard_freeze_table(table, &status)
        }).await?;
        // Reductions remain possible after a license downgrade. Only an
        // increase must fit, and unreadable effective state must roll back.
        let recount = duduclaw_core::agent_seats::seat_holders(admission.home())
            .map_err(|e| e.to_string()).and_then(|rows| {
                if cap != 0 && rows.len() > cap && rows.len() > before {
                    Err(duduclaw_core::agent_seats::AVATAR_SEAT_REFUSAL.into())
                } else { Ok(()) }
            });
        if let Err(error) = recount {
            let prior = original.lock().unwrap().take().ok_or("無法回復 AI 狀態。")?;
            self.update_agent_toml(agent_id, move |table| { *table = prior; Ok(()) }).await?;
            return Err(error);
        }
        // Deletion runs these independent cleanup steps in finish_agent_removal,
        // where failures retain the cleanup tombstone and can be retried.
        if deleting { return Ok(()); }
        // Its own knowledge collection (資料來源 tab) is archived with it:
        // nobody reads it through a share until the employee is restored.
        self.kb_own_offboard(agent_id).await;
        if let Err(error) =
            crate::computer_use_sessions::workspace_admin::admin_sessions(&self.home_dir)
                .forget_login(agent_id, "agent_removed")
                .await
        {
            tracing::warn!(agent = %agent_id, error = %error, "browser login cleanup pending after offboarding");
        }
        Ok(())
    }

    /// Archive an agent (WP4): recoverable off-board. `status = "archived"` +
    /// freeze kill-switch; hidden from the default roster but fully restorable
    /// via `agents.unarchive`. No data is touched.
    pub(crate) async fn handle_agents_archive(&self, params: Value) -> WsFrame {
        let agent_id = match params.get("agent_id").and_then(|v| v.as_str()) {
            Some(id) if !id.is_empty() => id.to_string(),
            _ => return WsFrame::error_response("", "Missing 'agent_id' parameter"),
        };
        if !is_valid_agent_id(&agent_id) {
            return WsFrame::error_response("", "Invalid agent_id format");
        }
        {
            let reg = self.registry.read().await;
            match reg.get(&agent_id) {
                Some(agent) => {
                    if matches!(
                        agent.config.agent.role,
                        duduclaw_core::types::AgentRole::Main
                    ) {
                        return WsFrame::error_response("", "Cannot archive the main agent");
                    }
                }
                None => {
                    return WsFrame::error_response("", &format!("Agent not found: {agent_id}"));
                }
            }
        }
        if let Err(e) = self.offboard_agent_toml(&agent_id, "archived").await {
            return WsFrame::error_response("", &format!("Failed to archive agent: {e}"));
        }
        crate::security_autopilot::audit_and_emit(
            &self.home_dir,
            &duduclaw_security::audit::AuditEvent::new(
                "agent_archive",
                &agent_id,
                duduclaw_security::audit::Severity::Warning,
                json!({ "status": "archived", "source": "dashboard" }),
            ),
        );
        info!(agent_id = agent_id.as_str(), "Agent archived (recoverable)");
        WsFrame::ok_response(
            "",
            json!({
                "success": true,
                "agent_id": agent_id,
                "status": "archived",
            }),
        )
    }

    /// Restore an **archived** agent to `active` and re-enable the
    /// heartbeat/evolution kill-switch. RM-149: a soft-deleted agent is
    /// refused (it used to be resurrected here), any other status is refused,
    /// and the licence seat limit is enforced like a create — under the seat
    /// admission lock, held until the status is rewritten (lock order: seat
    /// admission, then the `agent.toml` lock).
    pub(crate) async fn handle_agents_unarchive(&self, params: Value) -> WsFrame {
        let agent_id = match params.get("agent_id").and_then(|v| v.as_str()) {
            Some(id) if !id.is_empty() => id.to_string(),
            _ => return WsFrame::error_response("", "Missing 'agent_id' parameter"),
        };
        if !is_valid_agent_id(&agent_id) {
            return WsFrame::error_response("", "Invalid agent_id format");
        }
        let admission = match self.acquire_seat_admission().await {
            Ok(admission) => admission,
            Err(refusal) => return super::agents_basic::seat_refusal_frame(refusal),
        };
        // Status from disk, read under the admission: a soft-deleted
        // employee is not in the registry and must get its own answer rather
        // than "not found". L5: the registry id is the `[agent] name`, which
        // need not be the directory name, so the real directory is resolved
        // first (same rule as the registry).
        let seat = {
            let (home, id) = (self.home_dir.clone(), agent_id.clone());
            match tokio::task::spawn_blocking(move || duduclaw_core::agent_seats::resolve_agent_seat(&home, &id)).await {
                Ok(Ok(seat)) => seat,
                Ok(Err(e)) => {
                    warn!(agent = %agent_id, error = %e, "agents.unarchive: employee directory not resolved; refusing");
                    return WsFrame::error_response("", "無法確認這位 AI 員工的資料夾（可能有兩個資料夾使用同一個名稱），沒有解除封存。");
                }
                Err(e) => {
                    warn!(agent = %agent_id, error = %e, "agents.unarchive: resolve task failed; refusing");
                    return WsFrame::error_response("", "無法確認這位 AI 員工的資料夾，沒有解除封存。");
                }
            }
        };
        let seat = match seat {
            Some(s) if s.is_deleted() => {
                return unarchive_refusal(UNARCHIVE_DELETED_CODE, UNARCHIVE_DELETED_REFUSED);
            }
            Some(s) if !s.is_archived() => {
                return unarchive_refusal(UNARCHIVE_NOT_ARCHIVED_CODE, &not_archived_message(&s.status));
            }
            Some(s) => s,
            None => return WsFrame::error_response("", &format!("Agent not found: {agent_id}")),
        };
        // The registry must point at the same directory the status was read
        // from (the write below goes through the registry).
        {
            let reg = self.registry.read().await;
            match reg.get(&agent_id) {
                Some(a) if a.dir.file_name().and_then(|n| n.to_str()) == Some(seat.id.as_str()) => {}
                Some(_) => {
                    warn!(agent = %agent_id, "agents.unarchive: registry and disk disagree on the directory; refusing");
                    return WsFrame::error_response("", "這位 AI 員工的資料夾與目前載入的設定不一致，沒有解除封存。請重新整理後再試。");
                }
                None => return WsFrame::error_response("", &format!("Agent not found: {agent_id}")),
            }
        }
        // An archived employee already holds its seat; restoring it is
        // refused only when the others alone already fill the cap (e.g. the
        // licence was lowered while it was archived). Its own seat is matched
        // on the resolved directory.
        let adding = usize::from(!duduclaw_core::agent_seats::archived_avatar_will_exempt(admission.home(), &seat));
        if let Some(refusal) = self.seat_refusal_under(&admission, adding, Some(&seat.id)).await {
            return super::agents_basic::seat_refusal_frame(refusal);
        }
        // Written into the resolved directory (the status is re-checked on
        // the file as read under its lock).
        let edit = crate::channel_reply::AgentTomlEdit { source: "agents.update", user_id: "system", guard: || Ok(()) };
        let res = crate::channel_reply::update_agent_toml_in_dir(&self.registry, &agent_id, &seat.id, edit, |table| {
            require_archived_status(table)?;
            unarchive_restore_table(table)
        })
        .await;
        if res.is_ok() {
            // Restoring an archived avatar can only release its former seat.
            if let Err(error) = duduclaw_core::agent_seats::seat_holders(admission.home()) {
                return WsFrame::error_response("", &format!("無法確認還原後的名額：{error}"));
            }
        }
        drop(admission);
        if let Err(e) = res {
            return WsFrame::error_response("", &format!("Failed to unarchive agent: {e}"));
        }
        self.kb_own_restore(&agent_id).await;
        crate::security_autopilot::audit_and_emit(
            &self.home_dir,
            &duduclaw_security::audit::AuditEvent::new(
                "agent_unarchive",
                &agent_id,
                duduclaw_security::audit::Severity::Info,
                json!({ "status": "active", "source": "dashboard" }),
            ),
        );
        info!(
            agent_id = agent_id.as_str(),
            "Agent unarchived (restored to active)"
        );
        WsFrame::ok_response(
            "",
            json!({
                "success": true,
                "agent_id": agent_id,
                "status": "active",
            }),
        )
    }
}

/// Structured `agents.unarchive` refusal (`{code, message}`).
fn unarchive_refusal(code: &str, message: &str) -> WsFrame {
    WsFrame::Response {
        id: String::new(),
        ok: false,
        payload: None,
        error: Some(json!({ "code": code, "message": message })),
    }
}

impl MethodHandler {
    /// Hand off an off-boarding agent's work to a successor (WP4). Moves any
    /// combination of memory / wiki / open tasks (each a boolean switch, default
    /// on) from `from_agent` to `to_agent`, then archives the source unless
    /// `auto_archive = false`. Every sub-move reports its own count; a failure in
    /// one sub-move is surfaced as `status: "PARTIAL"` (never silently swallowed).
    pub(crate) async fn handle_agents_handoff(&self, params: Value) -> WsFrame {
        let from_agent = match params.get("from_agent").and_then(|v| v.as_str()) {
            Some(id) if !id.is_empty() => id.to_string(),
            _ => return WsFrame::error_response("", "Missing 'from_agent' parameter"),
        };
        let to_agent = match params.get("to_agent").and_then(|v| v.as_str()) {
            Some(id) if !id.is_empty() => id.to_string(),
            _ => return WsFrame::error_response("", "Missing 'to_agent' parameter"),
        };
        if !is_valid_agent_id(&from_agent) || !is_valid_agent_id(&to_agent) {
            return WsFrame::error_response("", "Invalid agent_id format");
        }
        if from_agent == to_agent {
            return WsFrame::error_response("", "from_agent and to_agent must differ");
        }
        {
            let reg = self.registry.read().await;
            if reg.get(&from_agent).is_none() {
                return WsFrame::error_response("", &format!("Agent not found: {from_agent}"));
            }
            if reg.get(&to_agent).is_none() {
                return WsFrame::error_response("", &format!("Agent not found: {to_agent}"));
            }
        }

        let do_memory = params
            .get("memory")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let do_wiki = params.get("wiki").and_then(|v| v.as_bool()).unwrap_or(true);
        let do_tasks = params
            .get("tasks")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let auto_archive = params
            .get("auto_archive")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        if auto_archive {
            let home = self.home_dir.clone();
            let source = from_agent.clone();
            match tokio::task::spawn_blocking(move || {
                super::channel_route_upgrade::check_archive_references(&home, &source)
            })
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(reason)) => return WsFrame::error_response("", &reason),
                Err(_) => return WsFrame::error_response("", "無法確認封存前的路由設定。"),
            }
        }

        let mut result = json!({
            "success": true,
            "from_agent": from_agent,
            "to_agent": to_agent,
        });
        let mut errors: Vec<String> = Vec::new();

        if do_memory {
            match self.handoff_memory(&from_agent, &to_agent).await {
                Ok(summary) => {
                    result["memory"] = json!({
                        "moved": summary.total(),
                        "memories": summary.memories,
                        "key_facts": summary.key_facts,
                        "archived_rows": summary.archived,
                    });
                }
                Err(e) => {
                    result["memory"] = json!({ "error": e });
                    errors.push(format!("memory: {e}"));
                }
            }
        }

        if do_wiki {
            match self.handoff_wiki(&from_agent, &to_agent).await {
                Ok(count) => result["wiki"] = json!({ "files_moved": count }),
                Err(e) => {
                    result["wiki"] = json!({ "error": e });
                    errors.push(format!("wiki: {e}"));
                }
            }
        }

        if do_tasks {
            match self.task_store().await {
                Ok(store) => {
                    let now = chrono::Utc::now().to_rfc3339();
                    match store
                        .reassign_open_tasks(&from_agent, &to_agent, &now)
                        .await
                    {
                        Ok(n) => result["tasks"] = json!({ "reassigned": n }),
                        Err(e) => {
                            result["tasks"] = json!({ "error": e });
                            errors.push(format!("tasks: {e}"));
                        }
                    }
                }
                Err(_) => {
                    result["tasks"] = json!({ "error": "task store unavailable" });
                    errors.push("tasks: store unavailable".to_string());
                }
            }
        }

        if auto_archive && errors.is_empty() {
            if let Err(e) = self.offboard_agent_toml(&from_agent, "archived").await {
                result["auto_archive"] = json!({ "error": e });
                errors.push(format!("auto_archive: {e}"));
            } else {
                result["auto_archive"] = json!({ "archived": true });
            }
        } else if auto_archive {
            result["auto_archive"] = json!({ "skipped": "handoff had errors" });
        }

        result["status"] = json!(if errors.is_empty() {
            "COMPLETE"
        } else {
            "PARTIAL"
        });
        if !errors.is_empty() {
            result["success"] = json!(false);
            result["errors"] = json!(errors);

            // F7: a PARTIAL handoff is a split-brain — some data already moved to
            // `to_agent` while `from_agent` is still live and NOT archived
            // (auto_archive was skipped above). We cannot do an atomic
            // cross-subsystem transaction (memory / wiki / tasks are three
            // independent stores), so surface the split honestly: flag the
            // source agent as needing manual reconciliation and spell out which
            // subsystems moved vs. did not, so the operator can converge it by
            // hand rather than believing the handoff finished.
            let mut moved: Vec<&str> = Vec::new();
            let mut not_moved: Vec<&str> = Vec::new();
            for (attempted, name) in [
                (do_memory, "memory"),
                (do_wiki, "wiki"),
                (do_tasks, "tasks"),
            ] {
                if !attempted {
                    continue;
                }
                if errors.iter().any(|e| e.starts_with(&format!("{name}:"))) {
                    not_moved.push(name);
                } else {
                    moved.push(name);
                }
            }
            result["manual_intervention_required"] = json!(true);
            result["moved"] = json!(moved);
            result["not_moved"] = json!(not_moved);
            result["warning"] = json!(format!(
                "PARTIAL handoff: '{from_agent}' was NOT archived and is still live \
                 while some data already moved to '{to_agent}'. Manual reconciliation \
                 required (moved: {moved:?}; not moved: {not_moved:?}). This platform \
                 cannot atomically move memory + wiki + tasks together."
            ));
        }

        crate::security_autopilot::audit_and_emit(
            &self.home_dir,
            &duduclaw_security::audit::AuditEvent::new(
                "agent_handoff",
                &from_agent,
                if errors.is_empty() {
                    duduclaw_security::audit::Severity::Warning
                } else {
                    duduclaw_security::audit::Severity::Critical
                },
                json!({
                    "to_agent": to_agent,
                    "memory": do_memory, "wiki": do_wiki, "tasks": do_tasks,
                    "auto_archive": auto_archive,
                    "status": result["status"],
                    "errors": errors,
                }),
            ),
        );

        info!(
            from_agent = from_agent.as_str(),
            to_agent = to_agent.as_str(),
            status = %result["status"],
            "agents.handoff completed"
        );
        WsFrame::ok_response("", result)
    }

    /// Move `from_agent`'s cognitive memory to `to_agent`. Routes to the in-place
    /// re-key when both agents share one DB file, else does a cross-DB move.
    pub(crate) async fn handoff_memory(
        &self,
        from_agent: &str,
        to_agent: &str,
    ) -> Result<duduclaw_memory::ReassignSummary, String> {
        let from_db = self.agent_memory_db_path(from_agent);
        if !from_db.exists() {
            return Ok(duduclaw_memory::ReassignSummary::default());
        }
        let to_db = self.agent_memory_db_path(to_agent);

        let same_file = match (from_db.canonicalize(), to_db.canonicalize()) {
            (Ok(a), Ok(b)) => a == b,
            _ => from_db == to_db,
        };

        if same_file {
            let engine =
                SqliteMemoryEngine::new(&from_db).map_err(|e| format!("open memory db: {e}"))?;
            duduclaw_memory::reassign_agent(&engine, from_agent, to_agent)
                .await
                .map_err(|e| e.to_string())
        } else {
            drop(
                SqliteMemoryEngine::new(&to_db)
                    .map_err(|e| format!("init destination memory db: {e}"))?,
            );
            let from_engine = SqliteMemoryEngine::new(&from_db)
                .map_err(|e| format!("open source memory db: {e}"))?;
            duduclaw_memory::reassign_agent_cross_db(&from_engine, &to_db, from_agent, to_agent)
                .await
                .map_err(|e| e.to_string())
        }
    }

    /// Merge `agents/<from>/wiki` into `agents/<to>/wiki`. Filename collisions
    /// get a numeric suffix (never overwrite). Returns the number of files moved.
    pub(crate) async fn handoff_wiki(&self, from_agent: &str, to_agent: &str) -> Result<u64, String> {
        let agents_dir = self.home_dir.join("agents");
        let from_wiki = agents_dir.join(from_agent).join("wiki");
        if !from_wiki.exists() {
            return Ok(0);
        }
        let to_wiki = agents_dir.join(to_agent).join("wiki");
        tokio::fs::create_dir_all(&to_wiki)
            .await
            .map_err(|e| format!("create destination wiki: {e}"))?;

        let mut moved: u64 = 0;
        let mut stack = vec![from_wiki.clone()];
        while let Some(dir) = stack.pop() {
            let mut rd = match tokio::fs::read_dir(&dir).await {
                Ok(rd) => rd,
                Err(e) => return Err(format!("read wiki dir: {e}")),
            };
            while let Ok(Some(entry)) = rd.next_entry().await {
                let path = entry.path();
                let ft = match entry.file_type().await {
                    Ok(ft) => ft,
                    Err(_) => continue,
                };
                if ft.is_dir() {
                    stack.push(path);
                    continue;
                }
                let rel = match path.strip_prefix(&from_wiki) {
                    Ok(r) => r.to_path_buf(),
                    Err(_) => continue,
                };
                let mut dest = to_wiki.join(&rel);
                if let Some(parent) = dest.parent() {
                    let _ = tokio::fs::create_dir_all(parent).await;
                }
                if dest.exists() {
                    dest = Self::dedupe_dest_path(&dest, from_agent);
                }
                if tokio::fs::rename(&path, &dest).await.is_err() {
                    tokio::fs::copy(&path, &dest)
                        .await
                        .map_err(|e| format!("copy wiki file: {e}"))?;
                    let _ = tokio::fs::remove_file(&path).await;
                }
                moved += 1;
            }
        }
        Ok(moved)
    }

    /// Produce a non-colliding destination path by inserting `-<tag>-<n>` before
    /// the file extension until a free name is found.
    pub(crate) fn dedupe_dest_path(dest: &Path, tag: &str) -> PathBuf {
        let parent = dest.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let stem = dest
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let ext = dest.extension().map(|s| s.to_string_lossy().into_owned());
        for n in 1..10_000 {
            let name = match &ext {
                Some(e) => format!("{stem}-{tag}-{n}.{e}"),
                None => format!("{stem}-{tag}-{n}"),
            };
            let candidate = parent.join(name);
            if !candidate.exists() {
                return candidate;
            }
        }
        let ts = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0);
        parent.join(match &ext {
            Some(e) => format!("{stem}-{tag}-{ts}.{e}"),
            None => format!("{stem}-{tag}-{ts}"),
        })
    }
}
