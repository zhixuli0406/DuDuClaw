//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

#[allow(unused_imports)]
use super::*;

impl MethodHandler {
    // ── Expert packs (專家包) — dashboard admin surface ─────────────────────
    //
    // Shared on-disk contracts + remove/hooks semantics live in
    // `crate::expert_admin` (also consumed by the `duduclaw expert` CLI).
    // Install reuses the FULL CLI pipeline (format detection, safe_zip
    // zip-slip fence + 50 MB cap, prompt-injection / skill-security scanning,
    // hook quarantine) by spawning `duduclaw pack install <path>` — the
    // installer is entangled with cli-only agent scaffolding, so a subprocess
    // is the zero-drift reuse path (same pattern as doctor_probes → mcp-server).

    pub(crate) async fn handle_experts_list(&self) -> WsFrame {
        let packs: Vec<Value> = crate::expert_admin::list_records(&self.home_dir)
            .into_iter()
            .map(|r| {
                let hooks = crate::expert_admin::read_hooks_state(&self.home_dir, &r.slug);
                let skills = crate::expert_skills::read_skills_state(&self.home_dir, &r.slug);
                json!({
                    "slug": r.slug,
                    "kind": r.kind.label(),
                    "display_name": if r.display_name.is_empty() { r.slug.clone() } else { r.display_name.clone() },
                    "version": r.version,
                    "description": r.description,
                    "agents": r.agents,
                    "skills_count": r.skills_count(),
                    "wiki_count": r.wiki_files.len(),
                    "installed_at": r.installed_at,
                    // null ⇒ the pack ships no managed hooks.
                    "hooks_status": hooks.as_ref().map(|h| h.status.as_str()),
                    "hooks_files": hooks.map(|h| h.files.len()).unwrap_or(0),
                    // null ⇒ no imported skill is waiting for approval.
                    "skills_status": skills.as_ref().map(|s| s.status.as_str()),
                    "skills_disabled": skills.map(|s| s.skills.len()).unwrap_or(0),
                    "source_format": r.source_format,
                })
            })
            .collect();
        WsFrame::ok_response("", json!({ "packs": packs }))
    }

    // `experts.install` (upload → plan → install, structured failures)
    // lives in `experts_import_rpc.rs`.

    /// `experts.skills_apply` — apply the approval-center decision for an
    /// import's disabled skills (approve → enable; deny / expire → stay off).
    pub(crate) async fn handle_experts_skills_apply(&self, params: Value) -> WsFrame {
        let Some(slug) = params.get("slug").and_then(|v| v.as_str()) else {
            return WsFrame::error_response("", "slug parameter is required");
        };
        if !duduclaw_core::is_valid_agent_id(slug) {
            return WsFrame::error_response("", "slug 不合法");
        }
        use crate::expert_skills::SkillsApplyOutcome as O;
        match crate::expert_skills::apply_skills_decision(&self.home_dir, slug).await {
            Ok(O::Enabled { count, not_enabled }) => WsFrame::ok_response(
                "",
                json!({ "status": "enabled", "count": count, "not_enabled": not_enabled }),
            ),
            Ok(O::Disabled) => WsFrame::ok_response("", json!({ "status": "disabled" })),
            Ok(O::StillPending { approval_id }) => WsFrame::ok_response(
                "",
                json!({ "status": "pending_approval", "approval_id": approval_id }),
            ),
            Ok(O::DeniedOrExpired { status }) => WsFrame::ok_response("", json!({ "status": status })),
            Err(e) => WsFrame::error_response("", &e),
        }
    }

    /// WP-ORG: optional `attach_under` param → `--attach-under <id>` CLI args.
    /// The id shape is fenced here (fail-closed error, never silently dropped)
    /// so an arbitrary string can never become a stray flag; the CLI then
    /// validates the target actually exists before installing.
    pub(crate) fn attach_under_args(params: &Value) -> Result<Vec<std::ffi::OsString>, WsFrame> {
        match params
            .get("attach_under")
            .and_then(|v| v.as_str())
            .map(str::trim)
        {
            None | Some("") => Ok(Vec::new()),
            Some(id) if crate::premium_templates::is_safe_slug(id) => {
                Ok(vec!["--attach-under".into(), id.into()])
            }
            Some(id) => Err(WsFrame::error_response(
                "",
                &format!("attach_under '{}' 非合法 agent id", id.escape_debug()),
            )),
        }
    }

    /// Spawn our own binary's `duduclaw expert <args…>` sub-command against
    /// the gateway home — the zero-drift reuse path for the CLI install /
    /// convert pipelines (same pattern as `doctor_probes` → `mcp-server`).
    /// Returns the CJK-safe-truncated stdout tail on success.
    pub(crate) async fn spawn_expert_cli(
        &self,
        args: &[std::ffi::OsString],
        timeout_secs: u64,
    ) -> Result<String, String> {
        self.spawn_cli_group("expert", args, timeout_secs).await
    }

    /// Built-in packs are trusted artifacts, and installing a generated
    /// draft is the dashboard operator's confirmation. Both still use the
    /// full installer: its preview binds all written files and placement to
    /// the digest checked again during the real install. The CLI retains
    /// its AI-session refusal on both runs.
    #[cfg(test)]
    pub(crate) async fn spawn_confirmed_pack_cli_with_bin(
        &self,
        bin: &std::path::Path,
        args: &[std::ffi::OsString],
        timeout_secs: u64,
    ) -> Result<String, String> {
        self.spawn_confirmed_pack_cli_reporting(bin, args, timeout_secs, None).await
    }

    async fn spawn_confirmed_pack_cli_reporting(
        &self, bin: &std::path::Path, args: &[std::ffi::OsString], timeout_secs: u64,
        result_report: Option<&std::path::Path>,
    ) -> Result<String, String> {
        let report_path = crate::expert_admin::upload_dir(&self.home_dir)
            .join(format!("preview-{}.json", uuid::Uuid::new_v4()));
        let mut preview_args = args.to_vec();
        preview_args.extend(["--dry-run".into(), "--report-json".into(),
            report_path.as_os_str().to_os_string()]);
        let preview = self.spawn_cli_group_with_bin(bin, "pack", &preview_args, timeout_secs).await;
        let report = std::fs::read(&report_path)
            .ok().and_then(|raw| serde_json::from_slice::<Value>(&raw).ok());
        let _ = std::fs::remove_file(&report_path);
        preview?;
        let digest = report.as_ref()
            .and_then(|r| r["details"]["profile_confirmation"].as_str())
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| "無法取得這份專家包的安裝預覽，未安裝".to_string())?;
        let mut install_args = args.to_vec();
        install_args.extend(["--confirm-profile".into(), digest.into()]);
        if let Some(path) = result_report {
            install_args.extend(["--report-json".into(), path.as_os_str().to_os_string()]);
        }
        self.spawn_cli_group_with_bin(bin, "pack", &install_args, timeout_secs).await
    }

    pub(crate) async fn confirmed_pack_result(
        &self, bin: &std::path::Path, args: &[std::ffi::OsString], timeout_secs: u64,
    ) -> Value {
        let path = crate::expert_admin::upload_dir(&self.home_dir)
            .join(format!("result-{}.json", uuid::Uuid::new_v4()));
        let outcome = self.spawn_confirmed_pack_cli_reporting(bin, args, timeout_secs, Some(&path)).await;
        let report = std::fs::read(&path).ok()
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok());
        let _ = std::fs::remove_file(&path);
        match outcome {
            Ok(output) => json!({"success":true,"output":output,"report":report}),
            Err(error) => json!({"success":false,"error":error,
                "error_code":report.as_ref().and_then(|r| r["error"]["code"].as_str()).unwrap_or("import.unknown"),
                "report":report}),
        }
    }

    async fn spawn_cli_group(
        &self,
        group: &str,
        args: &[std::ffi::OsString],
        timeout_secs: u64,
    ) -> Result<String, String> {
        let bin = duduclaw_core::resolve_duduclaw_bin();
        self.spawn_cli_group_with_bin(&bin, group, args, timeout_secs).await
    }

    /// [`Self::spawn_cli_group`] with the binary given, so tests can observe
    /// the argv without touching the process-wide `DUDUCLAW_BIN`. The error
    /// is plain text: the CLI's own failure message when it gave one (never
    /// the machine-readable marker line), else the output tail.
    pub(crate) async fn spawn_cli_group_with_bin(
        &self,
        bin: &std::path::Path,
        group: &str,
        args: &[std::ffi::OsString],
        timeout_secs: u64,
    ) -> Result<String, String> {
        self.spawn_cli_group_detailed(bin, group, args, timeout_secs)
            .await
            .map_err(|f| f.text)
    }

    pub(crate) async fn handle_experts_remove(&self, params: Value) -> WsFrame {
        let Some(slug) = params.get("slug").and_then(|v| v.as_str()) else {
            return WsFrame::error_response("", "slug parameter is required");
        };
        match crate::expert_admin::remove_pack(&self.home_dir, slug).await {
            Ok(items) => WsFrame::ok_response(
                "",
                json!({
                    "success": true,
                    "items": serde_json::to_value(&items).unwrap_or(Value::Null),
                }),
            ),
            Err(e) => WsFrame::error_response("", &e),
        }
    }

    pub(crate) async fn handle_experts_hooks_apply(&self, params: Value) -> WsFrame {
        let Some(slug) = params.get("slug").and_then(|v| v.as_str()) else {
            return WsFrame::error_response("", "slug parameter is required");
        };
        use crate::expert_admin::HooksApplyOutcome as O;
        match crate::expert_admin::apply_hooks_decision(&self.home_dir, slug).await {
            Ok(O::Enabled { files }) => {
                WsFrame::ok_response("", json!({ "status": "enabled", "files": files }))
            }
            Ok(O::Disabled) => WsFrame::ok_response("", json!({ "status": "disabled" })),
            Ok(O::StillPending { approval_id }) => WsFrame::ok_response(
                "",
                json!({ "status": "pending_approval", "approval_id": approval_id }),
            ),
            Ok(O::DeniedOrExpired { status }) => {
                WsFrame::ok_response("", json!({ "status": status }))
            }
            Err(e) => WsFrame::error_response("", &e),
        }
    }

    // ── Built-in expert-pack catalog (22 industry teams → one-click install) ──

    /// `experts.catalog` — built-in industry packs available for one-click
    /// install. Fail-safe: absent premium tree ⇒ `deployed: false`, never an
    /// error. Locked license ⇒ list withheld with the upsell flag (same
    /// convention as `templates.industries`).
    pub(crate) async fn handle_experts_catalog(&self) -> WsFrame {
        let unlocked = self.premium_templates_unlocked().await;
        let dir = crate::premium_templates::find_premium_templates_dir();
        let records = crate::expert_admin::list_records(&self.home_dir);
        let catalog = crate::expert_generate::builtin_catalog(dir.as_deref(), &records);
        let deployed = catalog["deployed"].as_bool().unwrap_or(false);
        WsFrame::ok_response(
            "",
            json!({
                "deployed": deployed,
                "unlocked": unlocked,
                "present_but_locked": deployed && !unlocked,
                "packs": if unlocked { catalog["packs"].clone() } else { json!([]) },
            }),
        )
    }

    // ── Inspiration gallery (P2-b "一鍵做同款", curated-only MVP) ──

    /// `gallery.list` — read-only fan-out of the same `team.toml` task
    /// examples `experts.catalog` already reads (`expert_generate::
    /// gallery_cards`), reformatted as one showcase card per example instead
    /// of grouped under its team. No new storage: this assembles straight
    /// from the builtin catalog's source data on every call. Same
    /// license/deployment gating as `experts.catalog` (same underlying
    /// premium tree) — `present_but_locked` lets the dashboard show an
    /// upsell instead of an empty grid.
    ///
    /// Deliberately NOT included in this MVP wave (tracked in the P2-b design
    /// doc): user-submitted "我的" gallery entries from real completed goal
    /// runs — that depends on artifact objectification (I-2b), which has not
    /// shipped yet.
    pub(crate) async fn handle_gallery_list(&self) -> WsFrame {
        let unlocked = self.premium_templates_unlocked().await;
        let dir = crate::premium_templates::find_premium_templates_dir();
        let records = crate::expert_admin::list_records(&self.home_dir);
        let gallery = crate::expert_generate::gallery_cards(dir.as_deref(), &records);
        let deployed = gallery["deployed"].as_bool().unwrap_or(false);
        WsFrame::ok_response(
            "",
            json!({
                "deployed": deployed,
                "unlocked": unlocked,
                "present_but_locked": deployed && !unlocked,
                "cards": if unlocked { gallery["cards"].clone() } else { json!([]) },
            }),
        )
    }

    /// `experts.install_builtin` — convert (cached, idempotent) + install one
    /// built-in industry pack. Both steps reuse the CLI pipelines via
    /// subprocess: `expert convert-teams` then `pack install` (full
    /// security scanning, hooks fail-closed).
    pub(crate) async fn handle_experts_install_builtin(&self, params: Value) -> WsFrame {
        use crate::expert_generate as eg;
        let attach_args = match Self::attach_under_args(&params) {
            Ok(a) => a,
            Err(frame) => return frame,
        };

        // WP-ORG: `slug` (no `industry`) selects a standalone pack shipped
        // under `<premium>/experts/<slug>/` — installed straight from the
        // premium tree, no conversion step.
        let industry = params
            .get("industry")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if industry.is_empty() {
            let slug = params.get("slug").and_then(|v| v.as_str()).unwrap_or("");
            if !crate::premium_templates::is_safe_slug(slug) || slug.ends_with("-team") {
                return WsFrame::error_response("", "找不到此內建專家包");
            }
            let premium_dir = match self.premium_dir_unlocked().await {
                Ok(d) => d,
                Err(frame) => return frame,
            };
            let pack_dir = premium_dir.join("experts").join(slug);
            if !pack_dir.join("expert.toml").is_file() {
                return WsFrame::error_response("", "找不到此內建專家包");
            }
            let mut args = vec!["install".into(), pack_dir.into_os_string()];
            args.extend(attach_args);
            args.extend(self.agent_cap_args().await);
            // The dashboard adds its own "安裝失敗" prefix: send the reason only.
            let bin = duduclaw_core::resolve_duduclaw_bin();
            let mut result = self.confirmed_pack_result(&bin, &args, 300).await;
            result["slug"] = json!(slug);
            return WsFrame::ok_response("", result);
        }

        // Slug fence FIRST — traversal is rejected before license checks or
        // any subprocess (deterministic fail-closed ordering).
        let cache_pack = match eg::builtin_pack_cache_dir(&self.home_dir, industry) {
            Ok(d) => d,
            Err(e) => return WsFrame::error_response("", &e),
        };
        let premium_dir = match self.premium_dir_unlocked().await {
            Ok(d) => d,
            Err(frame) => return frame,
        };
        if let Err(e) = crate::premium_templates::load_team_manifest(&premium_dir, industry) {
            warn!(industry, error = %e, "install_builtin: unknown/invalid team manifest");
            return WsFrame::error_response("", "找不到此產業的內建專家包");
        }

        // Ensure the converted cache. `convert-teams` has no per-industry
        // filter, so the whole tree is converted once (idempotent,
        // byte-deterministic) and reused afterwards.
        if !cache_pack.join("expert.toml").is_file() {
            let out_dir = eg::builtin_cache_dir(&self.home_dir);
            if let Err(e) = tokio::fs::create_dir_all(&out_dir).await {
                return WsFrame::error_response("", &format!("建立快取目錄失敗: {e}"));
            }
            let convert = self
                .spawn_expert_cli(
                    &[
                        "convert-teams".into(),
                        premium_dir.join("teams").into_os_string(),
                        "--out".into(),
                        out_dir.into_os_string(),
                    ],
                    120,
                )
                .await;
            if let Err(e) = convert {
                // The batch errs when ANY team fails; THIS industry may still
                // have converted fine — proceed only when its pack exists.
                if !cache_pack.join("expert.toml").is_file() {
                    return WsFrame::error_response("", &format!("內建包轉換失敗：{e}"));
                }
                warn!(industry, error = %e, "convert-teams reported failures; target pack present — proceeding");
            }
        }

        let mut args = vec!["install".into(), cache_pack.into_os_string()];
        args.extend(attach_args);
        args.extend(self.agent_cap_args().await);
        let bin = duduclaw_core::resolve_duduclaw_bin();
        let mut result = self.confirmed_pack_result(&bin, &args, 300).await;
        result["slug"] = json!(eg::builtin_pack_slug(industry));
        WsFrame::ok_response("", result)
    }

    // LLM-guided authoring (experts.generate*, experts.install_draft) lives
    // in `experts_generate_rpc.rs`.
}
