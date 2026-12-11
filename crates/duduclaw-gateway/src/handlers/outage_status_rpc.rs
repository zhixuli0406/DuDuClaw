//! Administrator-only, allowlisted projection of account-pool outages.
use super::*;

fn status(home: &Path, ctx: &UserContext) -> Result<Value, String> {
    super::system_update_config::require_live_admin_at_commit(home, ctx)?;
    let mut outages = Vec::new();
    for (kind, path) in [
        ("quota", crate::auth_outage::quota_state_path(home)),
        ("auth", crate::auth_outage::state_path(home)),
    ] {
        let raw = match std::fs::read(path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err("無法讀取 AI 服務狀態。".into()),
        };
        let state: crate::auth_outage::AuthOutageState = serde_json::from_slice(&raw)
            .map_err(|_| "無法讀取 AI 服務狀態。")?;
        if !state.active { continue; }
        let since = chrono::DateTime::parse_from_rfc3339(&state.since)
            .map_err(|_| "無法讀取 AI 服務狀態。")?.to_rfc3339();
        let vendor = state.vendor.as_deref().and_then(crate::auth_outage::public_vendor);
        let count = state.affected_agent_ids.as_ref().map(|ids| ids.len());
        let retry = state.next_retry_at.as_deref()
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
            .map(|at| at.to_rfc3339());
        outages.push(json!({
            "kind": kind, "since": since, "vendor": vendor,
            "affected_agent_count": count, "next_retry_at": retry,
        }));
    }
    Ok(json!({ "outages": outages }))
}

impl MethodHandler {
    pub(crate) async fn handle_outage_status(&self, ctx: &UserContext) -> WsFrame {
        if !ctx.is_admin() { return WsFrame::error_response("", "需要管理員權限。"); }
        let (home, ctx) = (self.home_dir.clone(), ctx.clone());
        match tokio::task::spawn_blocking(move || status(&home, &ctx)).await {
            Ok(Ok(value)) => WsFrame::ok_response("", value),
            Ok(Err(message)) => WsFrame::error_response("", &message),
            Err(_) => WsFrame::error_response("", "無法讀取 AI 服務狀態。"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn admin_only() {
        let home = tempfile::tempdir().unwrap();
        let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
        let handler = MethodHandler::new(home.path().into()).await;
        handler.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"outage-test-secret-1234567890123456"))).await;
        assert_eq!(super::super::dashboard_scope::minimum_role("system.outage_status"), Some(UserRole::Admin));
        for role in [UserRole::Manager, UserRole::Employee] {
            let user = db.create_user(&format!("{role:?}@test.invalid"), "Member", "test-password-123", role).unwrap();
            let mut ctx = db.live_user_context(&user.id).unwrap().unwrap();
            assert!(matches!(handler.handle("system.outage_status", json!({}), &ctx).await, WsFrame::Response { ok: false, .. }));
            ctx.role = UserRole::Admin;
            assert!(matches!(handler.handle_outage_status(&ctx).await, WsFrame::Response { ok: false, .. }));
        }
    }

    #[tokio::test]
    async fn reports_vendor_count_and_retry() {
        let home = tempfile::tempdir().unwrap();
        let db = UserDb::new(&home.path().join("users.db")).unwrap();
        let user = db.create_user("admin@test.invalid", "Admin", "test-password-123", UserRole::Admin).unwrap();
        let ctx = db.live_user_context(&user.id).unwrap().unwrap();
        let retry = "2026-12-10T15:00:00+00:00";
        for (agent, expected) in [("private-a", crate::auth_outage::OutageTransition::EnteredOutage),
            ("private-b", crate::auth_outage::OutageTransition::StillInOutage),
            ("private-a", crate::auth_outage::OutageTransition::StillInOutage)] {
            assert_eq!(crate::auth_outage::record_outage_for_with_metadata(
                crate::auth_outage::OutageCause::Quota, home.path(), agent, "private error",
                Some("codex"), Some(retry), |_| async { crate::auth_outage::NoticeDelivery::FeedOnly },
            ).await, expected);
        }
        let value = status(home.path(), &ctx).unwrap();
        let row = &value["outages"][0];
        assert_eq!(row["vendor"], "codex");
        assert_eq!(row["affected_agent_count"], 2);
        assert_eq!(row["next_retry_at"], retry);
        assert!(!value.to_string().contains("private"));
        let state: crate::auth_outage::AuthOutageState = serde_json::from_slice(
            &std::fs::read(crate::auth_outage::quota_state_path(home.path())).unwrap()).unwrap();
        assert_eq!(state.affected_agent_ids.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn no_detail_leak() {
        let home = tempfile::tempdir().unwrap();
        let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
        let user = db.create_user("admin@test.invalid", "Admin", "test-password-123", UserRole::Admin).unwrap();
        let ctx = db.live_user_context(&user.id).unwrap().unwrap();
        std::fs::create_dir_all(home.path().join("state")).unwrap();
        for path in [crate::auth_outage::state_path(home.path()), crate::auth_outage::quota_state_path(home.path())] {
            std::fs::write(path, json!({"active":true,"since":"2026-12-09T14:20:00Z","agent_id":"private-agent","detail":"secret-token account@example.com","vendor":"secret-token"}).to_string()).unwrap();
        }
        let handler = MethodHandler::new(home.path().into()).await;
        handler.set_user_db(db, Arc::new(JwtConfig::new(b"outage-test-secret-1234567890123456"))).await;
        let value = match handler.handle("system.outage_status", json!({}), &ctx).await {
            WsFrame::Response { ok: true, payload: Some(value), .. } => value,
            other => panic!("expected outage status: {other:?}"),
        };
        assert_eq!(value["outages"].as_array().unwrap().len(), 2);
        for row in value["outages"].as_array().unwrap() {
            assert_eq!(row.as_object().unwrap().len(), 5);
            assert!(row["vendor"].is_null());
            assert!(row["affected_agent_count"].is_null());
            assert!(row["next_retry_at"].is_null());
        }
        let wire = value.to_string();
        for secret in ["secret-token", "account@example.com", "private-agent", "detail", "agent_id"] { assert!(!wire.contains(secret)); }
        for path in [crate::auth_outage::state_path(home.path()), crate::auth_outage::quota_state_path(home.path())] {
            std::fs::write(path, json!({"active":false}).to_string()).unwrap();
        }
        assert_eq!(status(home.path(), &ctx).unwrap(), json!({"outages": []}));
        std::fs::write(crate::auth_outage::state_path(home.path()), "broken").unwrap();
        assert!(status(home.path(), &ctx).is_err());
    }
}
