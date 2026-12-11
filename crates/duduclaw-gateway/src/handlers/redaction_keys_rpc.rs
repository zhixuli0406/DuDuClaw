//! Admin-only key rotation with the dashboard's session-bound step-up proof.
use super::*;
use duduclaw_auth::mfa::MigrationConfirmationSession;

const METHOD: &str = "redaction.keys.rotate";
const STEP_UP_REQUIRED: &str = "請先以密碼與雙因素驗證確認身分。";

pub(super) fn owns(method: &str) -> bool {
    method.split('.').take(2).eq(["redaction", "keys"])
}

pub(super) fn authorize_rotation(
    ctx: &UserContext,
    proof: Option<&MigrationConfirmationSession>,
    params: &Value,
    now: i64,
) -> Result<(), &'static str> {
    if !ctx.is_admin() { return Err("需要管理員權限。"); }
    let csrf = super::personal_data_gate::peek_step_up(params).ok_or(STEP_UP_REQUIRED)?;
    super::isolation_connectors_rpc::authorize_step_up(proof, &ctx.user_id, &csrf, now)
}

impl MethodHandler {
    pub(crate) async fn handle_redaction_keys(&self, method: &str, params: Value, ctx: &UserContext) -> WsFrame {
        if !ctx.is_admin() { return WsFrame::error_response("", "需要管理員權限。"); }
        if method != METHOD { return WsFrame::error_response("", "不允許此金鑰操作。"); }
        if super::personal_data_gate::peek_step_up(&params).is_none() {
            return WsFrame::error_response("", STEP_UP_REQUIRED);
        }
        let Some(db) = self.user_db.read().await.clone() else {
            return WsFrame::error_response("", "無法讀取管理員資料。");
        };
        let session = match crate::google_personal::session_for(&ctx.user_id) {
            Ok(session) => session,
            Err(_) => return WsFrame::error_response("", STEP_UP_REQUIRED),
        };
        let (home, ctx) = (self.home_dir.clone(), ctx.clone());
        let result = tokio::task::spawn_blocking(move || -> Result<Value, String> {
            super::system_update_config::require_live_admin_at_commit(&home, &ctx)?;
            let now = chrono::Utc::now().timestamp();
            let proof = db.migration_confirmation_session(&ctx.user_id, &session, ctx.credential_epoch, now)
                .map_err(|_| STEP_UP_REQUIRED)?.ok_or(STEP_UP_REQUIRED)?;
            authorize_rotation(&ctx, Some(&proof), &params, now)?;
            let subject = params.get("subject").and_then(Value::as_str).ok_or("請指定要輪替的金鑰。").map(str::to_owned)?;
            let paths = duduclaw_redaction::ManagerPaths::under_home(&home);
            duduclaw_redaction::vault::key::subject_path(&subject, &paths.key_dir)
                .map_err(|_| "金鑰對象無效。")?;
            let mut rotation_authorized = false;
            let rotated = duduclaw_redaction::VaultStore::open(&paths.vault_db, &paths.key_dir)
                .and_then(|vault| vault.rotate_key_authorized(&subject, || {
                    use duduclaw_redaction::error::RedactionError;
                    let refused = || RedactionError::config("rotation authorization unavailable");
                    super::system_update_config::require_live_admin_at_commit(&home, &ctx)
                        .map_err(|_| refused())?;
                    let now = chrono::Utc::now().timestamp();
                    let proof = db.migration_confirmation_session(&ctx.user_id, &session, ctx.credential_epoch, now)
                        .map_err(|_| refused())?.ok_or_else(refused)?;
                    authorize_rotation(&ctx, Some(&proof), &params, now).map_err(|_| refused())?;
                    // Audit acceptance before touching keys. Never record roots,
                    // ciphertext or the CSRF proof, including in error responses.
                    db.log_action(Some(&ctx.user_id), "redaction.keys.rotate_requested", Some(&subject), None, None)
                        .map_err(|_| refused())?;
                    rotation_authorized = true;
                    crate::native_sessions::sweep::wipe_all(&home).map_err(|_| refused())?;
                    Ok(())
                }));
            // Fence calls admitted during the key transaction too, including
            // recovery from a partially completed rotation.
            if rotation_authorized {
                crate::native_sessions::sweep::wipe_all(&home)
                    .map_err(|_| "原生對話紀錄清理尚未完成，請確認狀態後再操作。")?;
            }
            match rotated {
                Ok(generation) => {
                    db.log_action(Some(&ctx.user_id), METHOD, Some(&subject),
                        Some(&json!({"generation": generation}).to_string()), None)
                        .map_err(|_| "金鑰已輪替，但結果稽核寫入失敗；請勿直接重試。")?;
                    Ok(json!({"ok": true, "subject": subject, "generation": generation}))
                }
                Err(_) => {
                    let _ = db.log_action(Some(&ctx.user_id), "redaction.keys.rotate_failed", Some(&subject), None, None);
                    Err("金鑰輪替未正常完成；系統會依保管庫紀錄復原，請確認狀態後再操作。".into())
                }
            }
        }).await;
        match result {
            Ok(Ok(value)) => WsFrame::ok_response("", value),
            Ok(Err(message)) => WsFrame::error_response("", &message),
            Err(_) => WsFrame::error_response("", "無法完成金鑰輪替，請確認狀態。"),
        }
    }
}

#[cfg(test)]
mod redaction_keys {
    use super::*;

    fn context() -> UserContext {
        let mut ctx = UserContext::admin_fallback();
        ctx.user_id = "00000000-0000-4000-8000-000000000001".into();
        ctx
    }

    #[test]
    fn non_admin_refused() {
        let mut ctx = context();
        ctx.role = UserRole::Employee;
        let proof = MigrationConfirmationSession { verified_at: 1000, csrf: [7; 32] };
        assert!(authorize_rotation(&ctx, Some(&proof), &json!({"step_up_csrf": ([7u8; 32].to_vec())}), 1000).is_err());
    }

    #[test]
    fn strengthened_confirmation_required() {
        let ctx = context();
        let proof = MigrationConfirmationSession { verified_at: 1000, csrf: [7; 32] };
        assert!(authorize_rotation(&ctx, Some(&proof), &json!({}), 1000).is_err());
        assert!(authorize_rotation(&ctx, Some(&proof), &json!({"step_up_csrf": true}), 1000).is_err());
        let params = json!({"step_up_csrf": ([7u8; 32].to_vec())});
        assert!(authorize_rotation(&ctx, None, &params, 1000).is_err());
        assert!(authorize_rotation(&ctx, Some(&proof), &params, 1301).is_err());
        assert!(authorize_rotation(&ctx, Some(&proof), &json!({"step_up_csrf": ([8u8; 32].to_vec())}), 1000).is_err());
        assert!(authorize_rotation(&ctx, Some(&proof), &params, 1000).is_ok());
    }

    #[test]
    fn unknown_key_methods_require_admin() {
        for method in [METHOD, "redaction.keys", "redaction.keys.future", "redaction.keys.rotate.future"] {
            assert!(owns(method));
            assert_eq!(super::super::dashboard_scope::minimum_role(method), Some(UserRole::Admin));
        }
        assert!(!owns("redaction.keys_extra.rotate"));
    }
}
