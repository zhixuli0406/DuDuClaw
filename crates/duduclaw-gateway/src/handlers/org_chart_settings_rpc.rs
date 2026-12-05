//! RM-215 member visibility policy. Reading a broken policy never widens access.
use super::*;
use super::config_commit::{content_hash, render_preserving};

pub(super) const SETTINGS_ONLY: &str = "請到組織圖設定變更成員可見範圍，並確認風險。";

pub(super) fn refuse_scope_change(before: &toml::Table, after: &toml::Table) -> Result<(), String> {
    // A malformed section must not become a default or permissive scope.
    let value = |table: &toml::Table| -> Result<Option<toml::Value>, String> {
        match table.get("org_chart") {
            None => Ok(None),
            Some(toml::Value::Table(section)) => Ok(section.get("member_scope").cloned()),
            Some(_) => Err(SETTINGS_ONLY.into()),
        }
    };
    if value(before)? != value(after)? { return Err(SETTINGS_ONLY.into()); }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    Own,
    Department,
    Company,
}

impl Scope {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Own => "own",
            Self::Department => "department",
            Self::Company => "company",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "own" => Some(Self::Own),
            "department" => Some(Self::Department),
            "company" => Some(Self::Company),
            _ => None,
        }
    }
}

fn scope_from_table(table: &toml::Table) -> (Scope, bool) {
    let Some(section) = table.get("org_chart") else { return (Scope::Own, false); };
    let Some(section) = section.as_table() else { return (Scope::Own, false); };
    match section.get("member_scope") {
        None => (Scope::Own, false),
        Some(value) => value.as_str().and_then(Scope::parse)
            .map(|scope| (scope, true)).unwrap_or((Scope::Own, false)),
    }
}

/// Missing/unreadable files and malformed values fail closed; a readable
/// config without an explicit valid setting uses own with valid=false.
pub(crate) fn org_chart_scope(home: &Path) -> (Scope, bool) {
    std::fs::read_to_string(home.join("config.toml")).ok()
        .and_then(|text| text.parse::<toml::Table>().ok())
        .map(|table| scope_from_table(&table)).unwrap_or((Scope::Own, false))
}

fn settings_payload(home: &Path) -> Value {
    // Scope and hash must describe the same snapshot.
    let text = std::fs::read_to_string(home.join("config.toml")).ok();
    let (scope, valid) = text.as_ref().and_then(|text| text.parse::<toml::Table>().ok())
        .map(|table| scope_from_table(&table)).unwrap_or((Scope::Own, false));
    json!({"member_scope": scope.as_str(), "valid": valid,
        "hash": text.as_ref().map(|text| content_hash(text))})
}

async fn set_settings(home: &Path, db: Arc<UserDb>, ctx: &UserContext, params: &Value) -> Result<Value, String> {
    set_settings_with_audit(home, db, ctx, params, crate::security_autopilot::try_audit_and_emit).await
}

async fn set_settings_with_audit(
    home: &Path, db: Arc<UserDb>, ctx: &UserContext, params: &Value,
    mut audit: impl FnMut(&Path, &duduclaw_security::audit::AuditEvent) -> Result<(), String>,
) -> Result<Value, String> {
    acl::require_role(ctx, UserRole::Admin)?;
    crate::mfa::require_admin(&db, &ctx.user_id)?;
    let scope = params.get("member_scope").and_then(Value::as_str).and_then(Scope::parse)
        .ok_or("請選擇有效的組織圖可見範圍。")?;
    // Q16: choosing company requires explicit acknowledgement, including a
    // repeat save. Only a literal boolean true counts as acknowledgement.
    if scope == Scope::Company && params.get("acknowledge_risk").and_then(Value::as_bool) != Some(true) {
        return Err("請先確認風險：全公司成員將看得到其他成員的名稱、角色與部門。".into());
    }
    let expected = params.get("expected_hash").and_then(Value::as_str).ok_or("請重新讀取設定。")?;
    let path = home.join("config.toml");
    let original = std::fs::read_to_string(&path).map_err(|_| "設定讀不到，這次沒有變更。")?;
    if content_hash(&original) != expected { return Err("設定已被其他人變更，請重新整理後再儲存。".into()); }
    let mut table: toml::Table = original.parse().map_err(|_| "設定格式錯誤，這次沒有變更。")?;
    let (before, before_valid) = scope_from_table(&table);
    if table.get("org_chart").is_some_and(|value| !value.is_table()) {
        return Err("組織圖設定區段格式錯誤，請先修正設定檔。".into());
    }
    let section = table.entry("org_chart").or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut().ok_or("組織圖設定區段格式錯誤。")?;
    section.insert("member_scope".into(), toml::Value::String(scope.as_str().into()));
    let hash = content_hash(&render_preserving(&original, &table)?);
    let mut details = json!({"actor_user_id": ctx.user_id,
        "before": {"member_scope": before.as_str(), "valid": before_valid},
        "after": {"member_scope": scope.as_str(), "valid": true}});
    if scope == Scope::Company {
        details["acknowledged_by"] = json!(ctx.user_id);
        details["acknowledged_at"] = json!(chrono::Utc::now().to_rfc3339());
    }
    let change_id = uuid::Uuid::new_v4().to_string();
    details["change_id"] = json!(change_id);
    audit(home,
        &duduclaw_security::audit::AuditEvent::new("org_chart_settings_change_intent", "dashboard",
            duduclaw_security::audit::Severity::Warning, details.clone()))
        .map_err(|_| "無法寫入變更意圖稽核，這次沒有變更。")?;
    let actor = ctx.user_id.clone();
    let result = super::config_commit::commit_org_chart_scope_table(home, expected.to_owned(), &table,
        move || crate::mfa::require_admin(&db, &actor)).await;
    details["committed"] = json!(result.is_ok());
    let audit_result = audit(home,
        &duduclaw_security::audit::AuditEvent::new(
            if result.is_ok() { "org_chart_settings_changed" } else { "org_chart_settings_change_failed" },
            "dashboard", duduclaw_security::audit::Severity::Warning, details));
    result?;
    Ok(settings_result(scope, hash, audit_result))
}

fn settings_result(scope: Scope, hash: String, audit_result: Result<(), String>) -> Value {
    let mut result = json!({"member_scope": scope.as_str(), "hash": hash,
        "audit_recorded": audit_result.is_ok()});
    if audit_result.is_err() {
        result["warning_code"] = json!("org_chart_audit_failed");
        result["warning"] = json!("設定已儲存，但結果稽核寫入失敗，請通知管理員確認。");
    }
    result
}

impl MethodHandler {
    pub(crate) async fn handle_org_chart_settings(&self, method: &str, params: Value, ctx: &UserContext) -> WsFrame {
        if !matches!(method, "org.chart_settings.get" | "org.chart_settings.set") || !ctx.is_admin() {
            return WsFrame::error_response("", "需要管理員權限。");
        }
        if self.resolve_edition_profile().await.is_personal() {
            return super::gates::enterprise_only_reject_frame();
        }
        let Some(db) = self.user_db.read().await.clone() else {
            return WsFrame::error_response("", "無法讀取成員資料。");
        };
        if let Err(error) = crate::mfa::require_admin(&db, &ctx.user_id) {
            return WsFrame::error_response("", &error);
        }
        if method == "org.chart_settings.get" {
            return WsFrame::ok_response("", settings_payload(&self.home_dir));
        }
        match set_settings(&self.home_dir, db, ctx, &params).await {
            Ok(value) => WsFrame::ok_response("", value),
            Err(error) => WsFrame::error_response("", &error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn org_chart_settings_defaults_and_fail_closed() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("config.toml");
        assert_eq!(org_chart_scope(home.path()), (Scope::Own, false));
        assert_eq!(settings_payload(home.path()), json!({"member_scope": "own", "valid": false, "hash": null}));
        for text in ["", "[gateway]\nport=18789\n", "[org_chart]\n"] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(org_chart_scope(home.path()), (Scope::Own, false));
            assert_eq!(settings_payload(home.path())["hash"], content_hash(text));
        }
        for (value, scope) in [("own", Scope::Own), ("department", Scope::Department), ("company", Scope::Company)] {
            std::fs::write(&path, format!("[org_chart]\nmember_scope='{value}'\n")).unwrap();
            assert_eq!(org_chart_scope(home.path()), (scope, true));
        }
        for text in ["[broken", "org_chart=false", "[[org_chart]]", "[org_chart]\nmember_scope=3",
            "[org_chart]\nmember_scope='COMPANY'", "[org_chart]\nmember_scope='unknown'"] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(org_chart_scope(home.path()), (Scope::Own, false));
            assert_eq!(settings_payload(home.path())["valid"], false);
        }
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_eq!(org_chart_scope(home.path()), (Scope::Own, false));
    }

    async fn fixture() -> (tempfile::TempDir, Arc<UserDb>, UserContext, MethodHandler) {
        let home = crate::fs_safe::private_test_home().unwrap();
        std::fs::write(home.path().join("config.toml"), "# keep\n[org_chart]\nmember_scope='department' # scope\nother='kept'\n").unwrap();
        let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
        let user = db.create_user("admin@company.test", "Admin", "password123", UserRole::Admin).unwrap();
        let ctx = db.live_user_context(&user.id).unwrap().unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        handler.set_user_db(db.clone(), Arc::new(duduclaw_auth::JwtConfig::new(b"org-chart-settings-test-secret-32-bytes"))).await;
        handler.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
        (home, db, ctx, handler)
    }

    fn payload(frame: WsFrame) -> Value {
        match frame {
            WsFrame::Response { ok: true, payload: Some(value), .. } => value,
            other => panic!("expected success: {other:?}"),
        }
    }

    #[tokio::test]
    async fn system_update_config_refuses_org_chart_scope_aliases() {
        let home = tempfile::tempdir().unwrap();
        let original = "[org_chart]\nmember_scope='department'\n";
        std::fs::write(home.path().join("config.toml"), original).unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        for params in [json!({"org_chart":{"member_scope":"company"}}),
            json!({"org_chart.member_scope":"company"}), json!({"member_scope":"company"}),
            json!({"org_chart":null}), json!({"org_chart.member_scope":null})] {
            let frame = handler.handle_system_update_config(params, &UserContext::admin_fallback()).await;
            assert!(matches!(frame, WsFrame::Response { ok: false, .. }));
            assert_eq!(std::fs::read_to_string(home.path().join("config.toml")).unwrap(), original);
        }
    }

    #[tokio::test]
    async fn org_chart_settings_hash_ack_and_audit() {
        let (home, db, ctx, handler) = fixture().await;
        let original = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
        let get = payload(handler.handle_org_chart_settings("org.chart_settings.get", json!({}), &ctx).await);
        let mut params = json!({"member_scope": "company", "expected_hash": get["hash"]});
        for ack in [Value::Null, json!(false), json!("true")] {
            params["acknowledge_risk"] = ack;
            assert!(set_settings(home.path(), db.clone(), &ctx, &params).await.is_err());
            assert_eq!(std::fs::read_to_string(home.path().join("config.toml")).unwrap(), original);
        }
        params["acknowledge_risk"] = json!(true);
        let result = payload(handler.handle_org_chart_settings("org.chart_settings.set", params.clone(), &ctx).await);
        let written = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
        assert!(written.contains("# keep") && written.contains("# scope") && written.contains("other='kept'"));
        assert_eq!(result["hash"], content_hash(&written));
        assert_eq!(org_chart_scope(home.path()), (Scope::Company, true));
        assert!(set_settings(home.path(), db.clone(), &ctx, &params).await.is_err());
        assert_eq!(std::fs::read_to_string(home.path().join("config.toml")).unwrap(), written);
        let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
        let event: Value = audit.lines().map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|event| event["event_type"] == "org_chart_settings_changed").unwrap();
        assert_eq!(result["audit_recorded"], true);
        let intent: Value = audit.lines().map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|event| event["event_type"] == "org_chart_settings_change_intent").unwrap();
        assert_eq!(intent["details"]["change_id"], event["details"]["change_id"]);
        assert_eq!(event["details"]["committed"], true);
        assert_eq!(event["details"]["actor_user_id"], ctx.user_id);
        assert_eq!(event["details"]["acknowledged_by"], ctx.user_id);
        assert!(event["details"]["acknowledged_at"].as_str().is_some());
        assert_eq!(event["details"]["before"]["member_scope"], "department");
        assert_eq!(event["details"]["after"]["member_scope"], "company");
        // Narrowing does not need acknowledgement.
        let narrowed = set_settings(home.path(), db, &ctx, &json!({"member_scope": "own", "expected_hash": result["hash"]})).await.unwrap();
        assert_eq!(narrowed["member_scope"], "own");
    }

    #[tokio::test]
    async fn org_chart_settings_intent_audit_failure_refuses_commit() {
        let (home, db, ctx, _) = fixture().await;
        let path = home.path().join("config.toml");
        let original = std::fs::read_to_string(&path).unwrap();
        let audit_path = home.path().join("security_audit.jsonl");
        if audit_path.exists() { std::fs::remove_file(&audit_path).unwrap(); }
        std::fs::create_dir(audit_path).unwrap();
        let result = set_settings(home.path(), db, &ctx,
            &json!({"member_scope": "own", "expected_hash": content_hash(&original)})).await;
        assert!(result.unwrap_err().contains("這次沒有變更"));
        assert_eq!(std::fs::read_to_string(path).unwrap(), original);
    }

    #[tokio::test]
    async fn org_chart_settings_post_commit_audit_failure_is_explicit() {
        let (home, db, ctx, _) = fixture().await;
        let original = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
        let mut calls = 0;
        let result = set_settings_with_audit(home.path(), db, &ctx,
            &json!({"member_scope": "own", "expected_hash": content_hash(&original)}),
            |home, event| {
                calls += 1;
                if calls == 1 {
                    assert_eq!(org_chart_scope(home), (Scope::Department, true));
                    assert_eq!(event.event_type, "org_chart_settings_change_intent");
                    crate::security_autopilot::try_audit_and_emit(home, event)
                } else {
                    assert_eq!(org_chart_scope(home), (Scope::Own, true));
                    assert_eq!(event.event_type, "org_chart_settings_changed");
                    Err("injected result audit failure".into())
                }
            }).await.unwrap();
        assert_eq!(calls, 2);
        assert_eq!(result["member_scope"], "own");
        assert_eq!(result["audit_recorded"], false);
        assert_eq!(result["warning_code"], "org_chart_audit_failed");
        assert!(result["warning"].as_str().unwrap().contains("設定已儲存"));
    }

    #[tokio::test]
    async fn org_chart_settings_admin_and_enterprise_only() {
        let (home, db, ctx, handler) = fixture().await;
        let original = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
        for role in [UserRole::Employee, UserRole::Manager] {
            let mut other = ctx.clone();
            other.role = role;
            for method in ["org.chart_settings.get", "org.chart_settings.set"] {
                assert!(matches!(handler.handle_org_chart_settings(method, json!({}), &other).await,
                    WsFrame::Response { ok: false, .. }));
            }
        }
        for method in ["org.chart_settings.get", "org.chart_settings.set"] {
            assert!(super::super::gates::is_enterprise_only_method(method));
            assert_eq!(super::super::dashboard_scope::minimum_role(method), Some(UserRole::Admin));
        }
        handler.set_test_edition(Some(duduclaw_core::EditionProfile::Personal)).await;
        for method in ["org.chart_settings.get", "org.chart_settings.set"] {
            match handler.handle_org_chart_settings(method, json!({}), &ctx).await {
                WsFrame::Response { ok: false, error: Some(error), .. } => assert_eq!(error["code"], "enterprise_edition_required"),
                _ => panic!("personal edition must be rejected"),
            }
        }
        handler.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
        db.update_user(&ctx.user_id, None, Some(UserRole::Employee), None).unwrap();
        for method in ["org.chart_settings.get", "org.chart_settings.set"] {
            assert!(matches!(handler.handle_org_chart_settings(method, json!({}), &ctx).await,
                WsFrame::Response { ok: false, .. }));
        }
        assert_eq!(std::fs::read_to_string(home.path().join("config.toml")).unwrap(), original);
    }

    #[tokio::test]
    async fn org_chart_settings_invalid_config_and_requests_do_not_write() {
        let (home, db, ctx, _) = fixture().await;
        let path = home.path().join("config.toml");
        for text in ["[broken", "org_chart=false", "[[org_chart]]"] {
            std::fs::write(&path, text).unwrap();
            let params = json!({"member_scope": "own", "expected_hash": content_hash(text)});
            assert!(set_settings(home.path(), db.clone(), &ctx, &params).await.is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
        std::fs::write(&path, "").unwrap();
        for scope in [Value::Null, json!(true), json!("unknown"), json!("company.evil")] {
            assert!(set_settings(home.path(), db.clone(), &ctx,
                &json!({"member_scope": scope, "expected_hash": content_hash("")})).await.is_err());
        }
        assert!(set_settings(home.path(), db, &ctx, &json!({"member_scope": "own"})).await.is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
    }
}
