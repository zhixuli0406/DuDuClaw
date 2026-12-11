//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

#[allow(unused_imports)]
use super::*;
use crate::google_signin::avatar::AvatarCreation;

impl MethodHandler {
    /// Test entry point without a caller identity. Production goes through
    /// [`Self::handle_agents_create_as`] so every audit row names the caller.
    #[cfg(test)]
    pub(crate) async fn handle_agents_create(&self, params: Value) -> WsFrame {
        self.handle_agents_create_as(params, None).await
    }

    /// `agents.create`. `caller` is the authenticated dashboard user; it is
    /// recorded on the `runtime_provider_deprecated` audit row (R1, 2026-10).
    ///
    /// Native Linux protected mode (v1.81, A4): a protected employee exists
    /// only through an approved Employee proposal and its root allocation, so
    /// direct creation is refused here. Admins use `isolation.employee_propose`
    /// (step-up, then the approval card); staff request a Personal employee
    /// with `me.isolation.request_personal_employee`. Only where the isolation
    /// architecture is installed: a protected single-binary host creates
    /// employees directly, as in v1.80.
    pub(crate) async fn handle_agents_create_as(
        &self,
        params: Value,
        caller: Option<&UserContext>,
    ) -> WsFrame {
        if crate::runtime_readiness::isolation_active() {
            return WsFrame::error_response("", super::isolation_employee_rpc::DIRECT_CREATE_REFUSED);
        }
        self.create_agent_files(params, caller).await
    }

    /// The product writer behind `agents.create`: agent directory, agent.toml,
    /// SOUL.md, hook settings, registry rescan. Callers own authorization; in
    /// protected mode only the admin Employee proposal path may call it, and
    /// the result is inert until its proposal is approved and allocated.
    pub(crate) async fn create_agent_files(
        &self,
        params: Value,
        caller: Option<&UserContext>,
    ) -> WsFrame {
        let avatar_member = match params.get("avatar_for_user") {
            None => None,
            Some(Value::String(id)) if !id.trim().is_empty() => Some(id.as_str()),
            _ => return WsFrame::error_response("", "avatar_for_user 必須是成員 ID。"),
        };
        let avatar_db = if avatar_member.is_some() {
            let Some(db) = self.user_db.read().await.clone() else {
                return WsFrame::error_response("", "無法讀取成員資料，未建立分身。");
            };
            if !caller.is_some_and(|ctx| super::user_invites_rpc::live_admin(&db, ctx)) {
                return WsFrame::error_response("", "只有管理員可以為成員建立 AI 分身。");
            }
            if params.get("role").and_then(Value::as_str).unwrap_or("specialist") != "specialist" {
                return WsFrame::error_response("", "AI 分身必須使用 specialist 角色。");
            }
            Some(db)
        } else { None };
        let avatar = match (avatar_member, caller) {
            (Some(member), Some(ctx)) => AvatarCreation::Admin { member, ctx },
            _ => AvatarCreation::None,
        };
        drop(avatar_db);
        self.create_agent_files_inner(&params, caller, avatar).await
    }

    /// Internal authority is a Rust argument, never a field in RPC params.
    pub(crate) async fn create_agent_files_inner(
        &self, params: &Value, caller: Option<&UserContext>, avatar: AvatarCreation<'_>,
    ) -> WsFrame {
        // Member creation is template-only and must consume a verified artifact.
        if avatar.is_self_create() {
            return WsFrame::error_response("", "self_create_policy_violation");
        }
        let avatar_member = avatar.member();
        let avatar_db = if avatar_member.is_some() {
            let Some(db) = self.user_db.read().await.clone() else {
                return WsFrame::error_response("", "無法讀取成員資料，未建立分身。");
            };
            Some(db)
        } else { None };
        let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let display_name = params
            .get("display_name")
            .and_then(|v| v.as_str())
            .unwrap_or(name);
        let role = params
            .get("role")
            .and_then(|v| v.as_str())
            .unwrap_or("specialist");
        let trigger = params.get("trigger").and_then(|v| v.as_str()).unwrap_or("");
        let trigger = if trigger.is_empty() {
            format!("@{display_name}")
        } else {
            trigger.to_string()
        };
        // Preferred model is now chosen by the user in the create form. The
        // hardcoded `claude-sonnet-4-6` remains ONLY as a last-resort fallback
        // for programmatic callers (MCP / API) that don't pass one — the
        // dashboard always sends the operator's explicit choice.
        let preferred_model = params
            .get("model_preferred")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("claude-sonnet-4-6")
            .to_string();

        if name.is_empty() {
            return WsFrame::error_response("", "Agent name is required");
        }
        if !is_valid_agent_id(name) {
            return WsFrame::error_response(
                "",
                "Agent name must be lowercase alphanumeric with hyphens, max 64 chars",
            );
        }
        // WP21 欠帳④ — the delegation system-sender ids (`cron`, `dashboard`,
        // …) are *not agents* (design doc §2.3). An agent that claimed one
        // would clear every delegation choke point unconditionally. MCP
        // `create_agent` already rejects these (mcp.rs); this dashboard path
        // creates agents too and must apply the same fail-closed check.
        if duduclaw_core::is_reserved_agent_id(name) {
            return WsFrame::error_response(
                "",
                &format!(
                    "「{name}」是系統保留名稱,不能用來建立 AI 員工。\
                     保留名稱包含 dashboard / webhook / cron / heartbeat / autopilot / \
                     goal-loop-driver / a2a-client / default 以及任何以 __ 或 standalone- 開頭的名稱,\
                     請換一個名稱。"
                ),
            );
        }

        // WP22 T4 — reject a name collision against any *other* existing
        // agent's directory name or `[agent] name` field. The directory-claim
        // `create_dir` below only catches an exact directory-name match; it
        // misses an existing agent whose `[agent] name` equals `name` while
        // living under a differently-named directory — that gap is exactly
        // what lets the registry's `name → LoadedAgent` map (last-wins) or the
        // delegation `name → dir` resolver silently pick the wrong one.
        // Rescan first (bounded) so a just-created sibling agent is visible.
        if let Ok(mut reg) =
            tokio::time::timeout(std::time::Duration::from_millis(500), self.registry.write()).await
        {
            let _ = reg.scan().await;
        }
        let name_collides = self.registry.read().await.list().iter().any(|a| {
            a.config.agent.name == name || a.dir.file_name().and_then(|n| n.to_str()) == Some(name)
        });
        if name_collides {
            return WsFrame::error_response(
                "",
                &format!("已有同名的 AI 員工({name}),請換一個名稱"),
            );
        }

        // Optional org placement, validated BEFORE any filesystem effect.
        // `reports_to` must name an existing agent (the supervisor hierarchy
        // drives team rosters + channel-token cascade); `department` follows
        // the WP7 allowlist. Empty = none, matching the field defaults.
        let reports_to = params
            .get("reports_to")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if !reports_to.is_empty() {
            if reports_to == name {
                return WsFrame::error_response("", "上級不能是自己");
            }
            let exists = self
                .registry
                .read()
                .await
                .list()
                .iter()
                .any(|a| a.config.agent.name == reports_to);
            if !exists {
                return WsFrame::error_response("", &format!("上級 AI 員工「{reports_to}」不存在"));
            }
        }
        let department = params
            .get("department")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if !department.is_empty() && !duduclaw_core::is_valid_department(&department) {
            return WsFrame::error_response("", "部門名稱只能使用英數字、'-'、'_'（1–64 字元）");
        }

        // RM-146: the persona. `soul_md` is canonical, `soul` an alias; it is
        // validated and scanned before anything is written, and a supplied
        // persona is never replaced by the stock sentence.
        let persona = match crate::agent_persona::requested_persona(&params, PERSONA_MAX_CHARS) {
            Ok(p) => p,
            Err(e) => return WsFrame::error_response("", &e),
        };
        let soul = match &persona {
            Some(p) => {
                let content = persona_soul_md(display_name, p);
                // The same scan `templates.create_agent` runs on an edited
                // SOUL.md (soul_scanner + input filter), over the file as it
                // will be written. Findings are not logged (they may quote
                // secrets); the refusal names only the reason categories.
                if let Err(refused) = crate::agent_persona::scan_persona(&content) {
                    warn!(agent = name, "agents.create refused: persona failed the SOUL.md scan");
                    return WsFrame::error_response("", &refused);
                }
                content
            }
            None => format!("# {display_name}\n\nI am {display_name}, a specialist AI agent.\n"),
        };
        // Unknown request fields are not rejected in this version; they are
        // reported back (bounded and sanitised) so a caller sees what had no
        // effect.
        let ignored = crate::agent_persona::ignored_fields(&params, AGENTS_CREATE_FIELDS);
        if !ignored.is_empty() {
            warn!(agent = name, fields = %ignored.summary(), "agents.create: unknown request fields ignored");
        }

        // Licence seats (RM-149): counted on disk by the shared rule —
        // deleted employees free their seat, archived ones keep it — under
        // the cross-process seat admission lock, which is held until the
        // directory is published below (lock order: seat admission, then
        // the org lock, then agent.toml locks).
        let seat_admission = match self.admit_agent_seats(usize::from(avatar_member.is_none()), None).await {
            Ok(admission) => admission,
            Err(refusal) => return super::agents_basic::seat_refusal_frame(refusal),
        };

        let seat_cap = self.effective_agent_cap().await;

        // Create agent directory and files. Own the agents-dir path and release
        // the read guard immediately — the post-create registry rescan below
        // needs a write guard, and holding this read guard across it deadlocks.
        let agents_dir = self.registry.read().await.agents_dir().to_path_buf();
        let agent_dir = agents_dir.join(name);

        // RM-027 round 4: the global org lock is taken at the START of the
        // creation and held to its publish. The directory is built off to
        // the side (`StagedAgentDir`, a dot-prefixed sibling nobody scans)
        // and only renamed into place after its authority row committed —
        // so while this waits for the lock nothing is visible, and an
        // authority refusal (corrupt store, cycle) fails the whole create
        // instead of leaving an employee governed by its own mirror.
        let org = match super::org_change_rpc::lock_org(&self.home_dir).await {
            Ok(org) => org,
            Err(e) => return WsFrame::error_response("", &e),
        };
        if let Err(e) = tokio::fs::create_dir_all(&agents_dir).await {
            return WsFrame::error_response("", &format!("Failed to create directory: {e}"));
        }
        // The name check runs under the org lock, so two concurrent creates
        // cannot both pass it; `publish` re-checks right before the rename.
        let staged = match duduclaw_core::org_store::StagedAgentDir::create(&org, &agent_dir, name) {
            Ok(staged) => staged,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return WsFrame::error_response("", &format!("Agent '{name}' already exists"));
            }
            Err(e) => return WsFrame::error_response("", &format!("Failed to create directory: {e}")),
        };
        // Every early return below drops `staged`, which removes the
        // staging directory: an aborted create leaves no trace.
        let stage_dir = staged.path().to_path_buf();
        let publication = match avatar.publication(&stage_dir, &agent_dir) {
            Ok(proof) => proof,
            Err(e) => return WsFrame::error_response("", &format!("Failed to create directory: {e}")),
        };

        let skills_dir = stage_dir.join("SKILLS");
        if let Err(e) = tokio::fs::create_dir_all(&skills_dir).await {
            return WsFrame::error_response("", &format!("Failed to create directory: {e}"));
        }
        Self::seed_builtin_skills(&self.home_dir);

        // WP22 T1 — kept for the authority commit in `publish` below; the
        // `toml!` macro consumes these by value.
        let org_entry = duduclaw_core::OrgEntry::new(&reports_to, &department);
        // v1.81 (S2): only `main` may create employees by default.
        let can_create_agents = duduclaw_core::agent_toml::default_can_create_agents(Some(role));

        let mut agent_config = toml::toml! {
            [agent]
            name = name
            display_name = display_name
            role = role
            status = "active"
            trigger = trigger
            reports_to = reports_to
            department = department
            icon = "🤖"

            [model]
            preferred = preferred_model
            fallback = "claude-haiku-4-5"
            account_pool = []

            [container]
            timeout_ms = 1800000

            [heartbeat]
            enabled = false
            interval_seconds = 3600
            max_concurrent_runs = 1
            cron = ""

            [budget]
            monthly_limit_cents = 5000
            warn_threshold_percent = 80
            hard_stop = true

            // v1.68: the four flags are enforced at the MCP gate; scaffold
            // them on (the marker tells the boot migration to leave this
            // file alone, so a later `false` from the dashboard sticks).
            // v1.81 (S2): `can_create_agents` by role — `true` only for main.
            [permissions]
            can_create_agents = can_create_agents
            can_send_cross_agent = true
            can_modify_own_skills = true
            can_modify_own_soul = false
            can_schedule_tasks = true
            allowed_channels = []
            permissions_enforced_since = "1.68.0"

            // v1.68: the `*_reflection`, `skill_auto_activate` and
            // `skill_security_scan` keys had no reader and are no longer
            // scaffolded (nor are `[container] max_concurrent /
            // readonly_project / additional_mounts`).
            [evolution]
            enabled = true
            gvu_enabled = true
        };

        // Optional `[runtime]` (provider/fallback) from the create params — lets
        // the dashboard onboarding pick a non-Claude backend at create time
        // instead of a follow-up update. No `runtime` key ⇒ no-op (existing
        // callers unaffected). Invalid provider ⇒ fail and clean up the dir.
        let runtime_outcome = match super::runtime_apply::apply_runtime_with_limits(&mut agent_config, &params, crate::runtime_config::TimeoutPolicy::load(&self.home_dir).max_secs, duduclaw_core::turn_limits::TurnPolicy::load(&self.home_dir).limit) {
            Ok(o) => o,
            Err(e) => return WsFrame::error_response("", &e),
        };

        let alignment = match crate::runtime_config::align_model_runtime(&mut agent_config) {
            Ok(value) => value,
            Err(error) => return WsFrame::error_response("", &error),
        };

        if let Err(e) = crate::product_policy::load(&self.home_dir)
            .and_then(|policy| crate::product_policy::validate_table(policy, &agent_config)) {
            return WsFrame::error_response("", &e);
        }
        let agent_toml = toml::to_string_pretty(&agent_config).unwrap_or_default();

        if let Err(error) = crate::model_tier::save::check_create(&self.home_dir, name, avatar_member, &agent_toml) {
            return WsFrame::error_response("", &error.encode());
        }

        // Built inside the (invisible) staging directory; the directory
        // rename below is the single commit point.
        if let Err(e) = tokio::fs::write(stage_dir.join("agent.toml"), &agent_toml).await {
            return WsFrame::error_response("", &format!("Failed to write agent.toml: {e}"));
        }

        // RM-146: SOUL.md (the persona validated above, or the stock one-liner
        // when none was supplied). A failed write fails the create; dropping
        // `staged` removes the half-built directory.
        #[cfg(test)]
        let injected = soul_write_seam::should_fail(name);
        #[cfg(not(test))]
        let injected = false;
        let soul_write = if injected {
            Err(std::io::Error::other("injected SOUL.md write failure"))
        } else {
            tokio::fs::write(stage_dir.join("SOUL.md"), &soul).await
        };
        if let Err(e) = soul_write {
            warn!(agent = name, error = %e, "agents.create refused: SOUL.md not written");
            return WsFrame::error_response("", &format!("Failed to write SOUL.md: {e}"));
        }

        // A previous employee with this id (folder removed by hand) left its
        // profile file history behind: this new employee must not inherit it.
        if let Err(e) = crate::agent_files::history::retire_before_creation(&org, name) {
            warn!(agent = name, error = %e, "old profile file history could not be moved aside");
        }

        // If creating as main, demote the current main agent — only after
        // every validation passed and right before the publish, so a doomed
        // create can no longer demote the live main as a side effect. Taken
        // under the org lock (lock order: org lock, then agent.toml locks;
        // the agent.toml lock wait is bounded).
        let demotion = if role == "main" {
            match self.demote_current_main(name).await {
                Ok(d) => d,
                Err(e) => return WsFrame::error_response("", &e),
            }
        } else {
            None
        };

        // WP22 T1 / RM-027 round 4 — inside the org lock: validate and commit
        // the authoritative org placement in `<home>/org.toml`, then publish
        // the directory. The `[agent] reports_to` / `department` keys above
        // are a display mirror; delegation reads the store. Any authority
        // failure (corrupt / newer store, a cycle) refuses the whole create:
        // the staging directory is removed and nothing appears.
        // Short synchronous file operations (as the upsert always was).
        let prior_org = duduclaw_core::org_store::load(&self.home_dir).get(name).cloned();
        // Commit the org policy fence before the avatar's users transaction.
        // Publishing below repeats the same upsert under this org lock, so it
        // is a no-op and cannot open a second SQLite writer inside that tx.
        let mut prepared_org = false;
        let prepare = if avatar_db.is_some() && avatar_member.is_some() {
            duduclaw_core::org_store::upsert(&org, name, org_entry.clone())
                .map(|_| { prepared_org = true; }).map_err(|e| e.to_string())
        } else { Ok(()) };
        let mut published = false;
        let result = prepare.and_then(|()| {
            let publish = |users: Option<&rusqlite::Connection>| {
                let final_toml = crate::model_tier::save::staged_text(&stage_dir.join("agent.toml"), &agent_toml)
                    .map_err(|error| error.encode())?;
                match users {
                    Some(conn) => crate::model_tier::save::check_create_in(&self.home_dir, conn, name, avatar_member, &final_toml),
                    None => crate::model_tier::save::check_create(&self.home_dir, name, None, &final_toml),
                }.map_err(|error| error.encode())?;
                let result = match users {
                    Some(conn) => staged.publish_in_users_transaction(&org, org_entry, conn),
                    None => staged.publish(&org, org_entry),
                };
                // A nonce failure can happen after rename, while an authority
                // refusal happens before it. Only compensate a published tree.
                published = match &publication {
                    Some(proof) => proof.published(),
                    None => match std::fs::symlink_metadata(&agent_dir) {
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                        _ => true,
                    },
                };
                result.map(|_| ()).map_err(|e| e.to_string())
            };
            match (avatar_db.as_ref(), avatar_member, avatar.actor()) {
                (Some(db), Some(member), Some(actor)) => db.publish_new_avatar_under_as(
                    actor, member, name, &seat_admission, seat_cap, |conn| publish(Some(conn)),
                ),
                _ => publish(None).and_then(|()| seat_admission.recount(seat_cap)),
            }
        });
        if let Err(mut e) = result {
            if published || prepared_org {
                // These artifacts were created by this request while admission
                // and org locks are held. Never touch a pre-existing agent.
                let cleanup = if published { std::fs::remove_dir_all(&agent_dir) } else { Ok(()) };
                let authority = match prior_org {
                    Some(entry) => duduclaw_core::org_store::upsert(&org, name, entry).map(|_| ()),
                    None => duduclaw_core::org_store::remove(&org, name).map(|_| ()),
                };
                if cleanup.as_ref().is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound) || authority.is_err() {
                    // Even when compensation fails, still restore a demoted main.
                    e.push_str("；AI 建立失敗，清理未完成，請管理員檢查 AI 資料。未取得名額豁免。");
                }
            }
            warn!(agent = %name, error = %e, "agents.create refused: org authority not committed");
            // RM-027 round 5: the create did not happen, so the main it
            // demoted is put back (still under the org lock).
            let restore = match demotion {
                Some(d) => self.restore_demoted_main(d).await.err(),
                None => None,
            };
            drop(org);
            drop(seat_admission);
            return WsFrame::error_response("", &create_failed_text(&e.to_string(), restore.as_deref()));
        }
        drop(publication);
        drop(org);
        // Published: the new employee is on disk, so the next admission
        // counts it.
        drop(seat_admission);

        // R1 (2026-10): a deprecated runtime is still written, but the write
        // is audited with the caller so the migration is traceable.
        audit_deprecated_runtime_writes(
            &self.home_dir,
            name,
            "agents.create",
            caller.map(|c| c.user_id.as_str()).unwrap_or("unknown"),
            &runtime_outcome.deprecated,
        );

        alignment.audit(&self.home_dir, name, "agents.create", caller.map(|c|c.user_id.as_str()).unwrap_or("unknown"));

        // Install the agent-file-guard PreToolUse hook so this newly-created
        // agent immediately gets protected against out-of-tree Write/Edit.
        let bin = crate::agent_hook_installer::resolve_duduclaw_bin();
        if let Err(e) =
            crate::agent_hook_installer::ensure_agent_hook_settings(&agent_dir, &bin).await
        {
            tracing::warn!(
                agent = %name,
                error = %e,
                "Failed to install agent-file-guard hook on agents.create"
            );
        }

        // Refresh the in-memory registry from disk so subsequent RPCs can see
        // the just-created agent. Previously create only wrote files and left
        // `self.registry` stale, so the onboarding wizard's immediate
        // `agents.update` (and any other same-session lookup) failed with
        // "Agent not found: <id>". Best-effort: a rescan failure is logged but
        // does not fail the create (the files are already committed on disk).
        {
            let mut reg = self.registry.write().await;
            if let Err(e) = reg.scan().await {
                tracing::warn!(name, error = %e, "agent created but registry rescan failed");
            }
        }

        info!(name, "Agent created");
        WsFrame::ok_response(
            "",
            json!({
                "success": true,
                "runtime_provider_auto_aligned": alignment.aligned_provider().map(|p|p.as_str().to_owned()),
                "runtime_provider_align_skipped": alignment.skipped_reason(),
                "agent": { "name": name, "display_name": display_name, "role": role, "status": "active" },
                "persona_supplied": persona.is_some(),
                "ignored_fields": ignored.shown,
                "ignored_fields_more": ignored.more,
            }),
        )
    }
}

/// Top-level `agents.create` fields this handler reads. Anything else is
/// reported in `ignored_fields` (RM-146). `step_up_csrf` is added by the
/// dashboard client on a step-up retry and is transport, not data.
pub(crate) const AGENTS_CREATE_FIELDS: &[&str] = &[
    "name",
    "avatar_for_user",
    "display_name",
    "role",
    "trigger",
    "model_preferred",
    "reports_to",
    "department",
    "runtime",
    "soul_md",
    "soul",
    "step_up_csrf",
];

/// Longest persona `agents.create` accepts (characters). Longer text used to
/// be cut silently; it is now refused (RM-146).
pub(crate) const PERSONA_MAX_CHARS: usize = 8000;

/// The SOUL.md written for a supplied persona.
pub(crate) fn persona_soul_md(display_name: &str, persona: &str) -> String {
    format!("# {display_name}\n\n{persona}\n")
}

/// Test seam: make the SOUL.md write of `agents.create` fail for one name.
#[cfg(test)]
pub(crate) mod soul_write_seam {
    use std::sync::Mutex;

    static FAIL_FOR: Mutex<Vec<String>> = Mutex::new(Vec::new());

    pub(crate) fn fail_for(name: &str) {
        FAIL_FOR.lock().unwrap_or_else(|p| p.into_inner()).push(name.to_string());
    }

    pub(crate) fn should_fail(name: &str) -> bool {
        FAIL_FOR.lock().unwrap_or_else(|p| p.into_inner()).iter().any(|n| n == name)
    }
}

/// The refusal of a create whose publish failed after the old main was
/// demoted; says so when putting the old main back failed too.
pub(crate) fn create_failed_text(error: &str, restore_error: Option<&str>) -> String {
    if restore_error.is_none() && crate::model_tier::save::SaveRefusal::decode(error).is_some() {
        return error.to_owned();
    }
    match restore_error {
        None => format!("AI 員工沒有建立：{error}"),
        Some(re) => format!(
            "AI 員工沒有建立：{error}（另外，原本的主代理沒有成功恢復為主代理：{}；請管理員在 AI 員工設定把它改回主代理）",
            duduclaw_core::truncate_chars(re, 300)
        ),
    }
}
