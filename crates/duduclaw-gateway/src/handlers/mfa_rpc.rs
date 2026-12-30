//! Account MFA self-service. Every method is enumerated in dispatch_org.
use super::*;
/// Explicit authorization registry; unknown methods never reach an extension.
pub(super) fn minimum_role(method: &str) -> Option<UserRole> {
    match method {
        "mfa.status"
        | "mfa.enroll_begin"
        | "mfa.enroll_confirm"
        | "mfa.email_begin"
        | "mfa.email_confirm"
        | "mfa.email_remove"
        | "mfa.recovery_regenerate"
        | "mfa.disable" => Some(UserRole::Employee),
        "mfa.overview" | "users.mfa_reset" | "users.mfa_enrollment_code" => Some(UserRole::Admin),
        _ => None,
    }
}
impl MethodHandler {
    pub(crate) async fn handle_mfa_rpc(
        &self,
        method: &str,
        params: Value,
        ctx: &UserContext,
    ) -> WsFrame {
        // RM-136: every gate of an Admin reset (users.db, policy store,
        // session, rate limit) runs under its single audit guard.
        if method == "users.mfa_reset" {
            return self.handle_mfa_reset_rpc(params, ctx).await;
        }
        let Some(db) = self.user_db.read().await.clone() else {
            return WsFrame::error_response("", "無法讀取帳號資料。");
        };
        let personal = self.resolve_edition_profile().await.is_personal();
        let required = match crate::mfa::enforced(&self.home_dir, personal) {
            Ok(v) => v,
            Err(_) if method == "mfa.overview" => false,
            Err(e) => return WsFrame::error_response("", &e),
        };
        let session = if matches!(method, "mfa.enroll_begin" | "mfa.enroll_confirm" | "mfa.email_begin" | "mfa.email_confirm" | "mfa.email_remove") {
            match crate::google_personal::session_for(&ctx.user_id) {
                Ok(s) => Some(s), Err(_) => return WsFrame::error_response("", "請重新使用帳號登入後再註冊雙因素驗證。"),
            }
        } else { None };
        let disable_session = if method == "mfa.disable" {
            match db.has_local_password(&ctx.user_id) {
                Ok(false) => Some(crate::google_personal::session_for(&ctx.user_id)),
                Ok(true) => None,
                Err(e) => return WsFrame::error_response("", &e),
            }
        } else { None };
        if matches!(method, "mfa.enroll_begin" | "mfa.disable" | "mfa.email_begin" | "mfa.email_confirm" | "mfa.email_remove") && !crate::server::check_login_rate_limit(
            std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED), &ctx.email) {
            return WsFrame::error_response("", "嘗試次數過多，請稍後再試。");
        }
        let jwt = self.jwt_config.read().await.clone();
        let previous_epoch = ctx.credential_epoch;
        let home = self.home_dir.clone();
        let id = ctx.user_id.clone();
        let notification = match method {
            "mfa.enroll_confirm" => Some((id.clone(), "新增驗證器")),
            "mfa.disable" => Some((id.clone(), "移除驗證器")),
            "mfa.email_confirm" => Some((id.clone(), "新增 Email 驗證碼")),
            "mfa.email_remove" => Some((id.clone(), "移除 Email 驗證碼")),
            _ => None,
        };
        let notify_db = db.clone();
        let ctx_member_key = ctx.member_key_id.is_some();
        let method = method.to_owned();
        let result=tokio::task::spawn_blocking(move || -> Result<Value,String> {
            let user=db.get_user(&id)?.filter(|u|u.status==duduclaw_auth::UserStatus::Active).ok_or("無法讀取帳號資料。")?;
            if !db.has_local_password(&id)? && (user.credential_epoch != previous_epoch || ctx_member_key) {
                return Err("登入憑證已失效，請重新登入。".into());
            }
            let now=chrono::Utc::now().timestamp();
            let cipher=crate::mfa::Cipher(&home);
            match method.as_str() {
                "mfa.status"=> {
                    let mut value=db.mfa_factors(&id)?;
                    value["enabled"]=json!(db.mfa_active(&id)?);
                    value["enforced"]=json!(required);
                    let reason=crate::mfa_email::unavailable_reason(&home);
                    value["email_available"]=json!(reason.is_none());
                    value["email_unavailable_reason"]=json!(reason);
                    value["email_hint"]=json!(reason.map(|_|crate::mfa_email::UNAVAILABLE));
                    // Admin-only: the SAS the owner compares in the license console.
                    // A public-key digest, never key material; not sent to login screens.
                    if user.role==UserRole::Admin && matches!(reason,Some("relay_key_unbound"|"relay_key_mismatch")) {
                        if let Some(sas)=crate::installation_identity::fingerprint(&home) {
                            value["relay_key_fingerprint"]=json!(sas);
                        }
                    }
                    Ok(value)
                },
                "mfa.email_begin"=> {
                    if !crate::mfa_email::available(&home) {return Err(crate::mfa_email::UNAVAILABLE.into());}
                    let password=params.get("password").and_then(Value::as_str).ok_or("請輸入目前密碼。")?;
                    let token=if let Some(token)=params.get("enrollment_token").and_then(Value::as_str) {
                        db.verify_password(&user.email,password)?;
                        db.mfa_check_session(token,&id,session.as_deref().unwrap(),now)?;
                        token.to_owned()
                    } else {
                        let token=db.mfa_password_challenge(&id,password,session.as_deref().unwrap(),now)?;
                        let delivery=db.mfa_prepare_enrollment(&token,required,now)?;
                        if required && !db.mfa_active(&id)? {
                            return Ok(json!({"enrollment_token":token,"challenge_ref":duduclaw_auth::mfa::enrollment_challenge_ref(&token),"proof_required":true,"_delivery":delivery.map(|o|json!({"channel":o.channel,"target":o.channel_user_id,"code":o.code}))}));
                        }
                        token
                    };
                    db.mfa_prove_enrollment(&token,params.get("proof_code").and_then(Value::as_str).unwrap_or(""),now)?;
                    let (email,code)=db.mfa_email_send(&token,true,now)?;
                    Ok(json!({"enrollment_token":token,"sent":true,"expires_in":600,"_email":{"email":email,"code":code,"token":token}}))
                },
                "mfa.email_confirm"=> {
                    if !crate::mfa_email::available(&home) {return Err(crate::mfa_email::UNAVAILABLE.into());}
                    let token=params.get("enrollment_token").and_then(Value::as_str).ok_or("缺少註冊憑證。")?;
                    db.mfa_check_session(token,&id,session.as_deref().unwrap(),now)?;
                    let code=params.get("code").and_then(Value::as_str).unwrap_or("");
                    db.mfa_prove_enrollment(token,params.get("proof_code").and_then(Value::as_str).unwrap_or(""),now)?;
                    let jwt=jwt.as_ref().ok_or("login service unavailable")?;
                    let policy = crate::auth_config::load_from_home(&home);
                    let (tokens, codes) = db.mfa_email_verify_and_issue_api(
                        token,
                        code,
                        true,
                        now,
                        duduclaw_auth::api_refresh::ApiSessionMeta {
                            label: "Dashboard MFA",
                            ip: None,
                            now,
                        },
                        &policy,
                        |user, access, sid| {
                            crate::auth_config::issue_access_with_policy(
                                jwt, &policy, user, access, sid, now, None,
                            )
                        },
                    )?;
                    let updated = db.get_user(&id)?.ok_or("account not found")?;
                    crate::mfa::replacement_session_from_tokens(&tokens, &updated, previous_epoch, codes, true)
                },
                "mfa.email_remove"=> {
                    let password=if db.has_local_password(&id)? {
                        params.get("password").and_then(Value::as_str).ok_or("請輸入目前密碼。")?
                    } else { params.get("password").and_then(Value::as_str).unwrap_or("") };
                    let session=session.as_deref().unwrap();
                    let token=crate::google_signin::routes::me::challenge(&home,&db,&id,session,previous_epoch,password,now,true)?;
                    let jwt=jwt.as_ref().ok_or("login service unavailable")?;
                    let policy = crate::auth_config::load_from_home(&home);
                    let tokens = db.mfa_email_remove_and_issue_api(
                        &id,
                        &token,
                        session,
                        now,
                        personal,
                        duduclaw_auth::api_refresh::ApiSessionMeta {
                            label: "Dashboard MFA",
                            ip: None,
                            now,
                        },
                        &policy,
                        |user, access, sid| {
                            crate::auth_config::issue_access_with_policy(
                                jwt, &policy, user, access, sid, now, None,
                            )
                        },
                    )?;
                    let updated = db.get_user(&id)?.ok_or("account not found")?;
                    crate::mfa::replacement_session_from_tokens(&tokens, &updated, previous_epoch, Vec::new(), false)
                },
                "mfa.enroll_begin"=> {
                    let password=if db.has_local_password(&id)? {
                        params.get("password").and_then(Value::as_str).ok_or("請輸入目前密碼。")?
                    } else { params.get("password").and_then(Value::as_str).unwrap_or("") };
                    let token=if let Some(token)=params.get("enrollment_token").and_then(Value::as_str) {
                        crate::google_signin::routes::me::retry(&home,&db,&id,session.as_deref().unwrap(),previous_epoch,password,token,now)?;
                        token.to_owned()
                    } else {
                        let token=crate::google_signin::routes::me::challenge(&home,&db,&id,session.as_deref().unwrap(),previous_epoch,password,now,false)?;
                        let delivery=db.mfa_prepare_enrollment(&token,required,now)?;
                        if required && !db.mfa_active(&id)? {
                            // The code travels only through the private blocking result, never the RPC response.
                            return Ok(json!({"enrollment_token":token,"challenge_ref":duduclaw_auth::mfa::enrollment_challenge_ref(&token),"proof_required":true,"_delivery":delivery.map(|o|json!({"channel":o.channel,"target":o.channel_user_id,"code":o.code}))}));
                        }
                        token
                    };
                    db.mfa_prove_enrollment(&token,params.get("proof_code").and_then(Value::as_str).unwrap_or(""),now)?;
                    if required { db.mfa_require_independent_proof(&token,now)?; }
                    let mut payload=crate::mfa::enrollment_payload(db.mfa_begin(&id,Some(&token),&cipher,now)?,&user.email);
                    payload["enrollment_token"]=json!(token);
                    Ok(payload)
                },
                "mfa.enroll_confirm"=> {
                    let code=params.get("code").and_then(Value::as_str).unwrap_or("");
                    let token=params.get("enrollment_token").and_then(Value::as_str).ok_or("缺少註冊憑證。");
                    let token=token?;
                    db.mfa_check_session(token,&id,session.as_deref().unwrap(),now)?;
                    let jwt = jwt.as_ref().ok_or("login service unavailable")?;
                    let policy = crate::auth_config::load_from_home(&home);
                    let (tokens, codes) = db.mfa_confirm_and_issue_api(
                        &id,
                        Some(token),
                        code,
                        &cipher,
                        now,
                        duduclaw_auth::api_refresh::ApiSessionMeta {
                            label: "Dashboard MFA",
                            ip: None,
                            now,
                        },
                        &policy,
                        |user, access, sid| {
                            crate::auth_config::issue_access_with_policy(
                                jwt, &policy, user, access, sid, now, None,
                            )
                        },
                    )?;
                    let updated = db.get_user(&id)?.ok_or("account not found")?;
                    crate::mfa::replacement_session_from_tokens(&tokens, &updated, previous_epoch, codes, true)
                }
                "mfa.disable" | "mfa.recovery_regenerate" => {
                    let code=params.get("code").and_then(Value::as_str).unwrap_or("");
                    if method == "mfa.disable" {
                        if db.has_local_password(&id)? {
                            let password = params.get("password").and_then(Value::as_str)
                                .filter(|p| !p.is_empty() && p.len() <= 4096).ok_or("請輸入目前密碼。")?;
                            let verified = db.verify_password(&user.email, password)?;
                            if verified.id != id || verified.credential_epoch != previous_epoch {
                                return Err("登入憑證已失效，請重新登入。".into());
                            }
                        } else {
                            let session = disable_session.as_ref().and_then(|s| s.as_ref().ok())
                                .ok_or("請先用公司 Google 帳號重新驗證身分；無法驗證時，請管理員重設兩步驟驗證。")?;
                            crate::google_signin::routes::me::consume_grant(&home,&db,&id,session,previous_epoch)?;
                        }
                        let jwt = jwt.as_ref().ok_or("login service unavailable")?;
                        let policy = crate::auth_config::load_from_home(&home);
                        let (tokens, codes) = db.mfa_change_and_issue_api(
                            &id,
                            code,
                            true,
                            &cipher,
                            now,
                            duduclaw_auth::api_refresh::ApiSessionMeta {
                                label: "Dashboard MFA",
                                ip: None,
                                now,
                            },
                            &policy,
                            |user, access, sid| {
                                crate::auth_config::issue_access_with_policy(
                                    jwt, &policy, user, access, sid, now, None,
                                )
                            },
                        )?;
                        let updated = db.get_user(&id)?.ok_or("account not found")?;
                        crate::mfa::replacement_session_from_tokens(&tokens, &updated, previous_epoch, codes, false)
                    } else {
                        Ok(json!({"recovery_codes": db.mfa_change(&id, code, false, &cipher, now)?}))
                    }
                }
                "users.mfa_enrollment_code"=> {
                    let target=params.get("user_id").and_then(Value::as_str).ok_or("請指定帳號。")?;
                    Ok(json!({"enrollment_code":db.mfa_issue_enrollment_code(Some(&id),target,params.get("challenge_ref").and_then(Value::as_str).ok_or("請提供註冊識別碼。")?,now)?,"expires_in":duduclaw_auth::mfa::TTL}))
                }
                "mfa.overview"=> {
                    crate::mfa::require_admin(&db,&id)?;
                    let rows=db.list_users()?.into_iter().map(|u| {
                        Ok(json!({"user_id":u.id,"email":u.email,"admin":u.role==UserRole::Admin,"enabled":db.mfa_active(&u.id)?,"channel_bindings":db.mfa_channel_binding_times(&u.id)?}))
                    }).collect::<Result<Vec<Value>,String>>()?;
                    // RM-136: resets whose notice reached nobody (Admin-visible notice).
                    let notices=crate::mfa_email::recent_reset_notice_failures(&db)?;
                    Ok(json!({"users":rows,"enforced":crate::mfa::enforced(&home,personal).ok(),"policy":crate::mfa::policy_status(&home),
                        "reset_notice_failures":notices}))
                }
                _=>Err("不允許此操作。".into()),
            }
        }).await;
        match result {
            Ok(Ok(mut value)) => {
                if let Some(delivery)=value.as_object_mut().and_then(|v|v.remove("_email")) {
                    if let Err(error)=crate::mfa_email::send_code(&self.home_dir,&notify_db,
                        delivery["token"].as_str().unwrap_or(""),delivery["email"].as_str().unwrap_or(""),delivery["code"].as_str().unwrap_or("")).await {
                        return WsFrame::error_response("",&error);
                    }
                }
                if let Some(delivery)=value.as_object_mut().and_then(|v|v.remove("_delivery")).filter(|v|!v.is_null()) {
                    use crate::otp_delivery::OtpDeliverer;
                    let sender=crate::otp_delivery::ConfigOtpDeliverer::new(self.home_dir.clone(),reqwest::Client::new());
                    if sender.deliver(delivery["channel"].as_str().unwrap_or(""),delivery["target"].as_str().unwrap_or(""),
                        &format!("DuDuClaw 雙因素註冊驗證碼：{}（5 分鐘內有效）",delivery["code"].as_str().unwrap_or(""))).await.is_err() {
                        return WsFrame::error_response("", "註冊驗證碼無法送達，請稍後再試。");
                    }
                }
                if let Some((user,action))=notification {
                    crate::mfa_email::notify_change(&self.home_dir,&notify_db,&user,action);
                }
                WsFrame::ok_response("", value)
            },
            Ok(Err(e)) => WsFrame::error_response("", &e),
            Err(_) => WsFrame::error_response("", "雙因素驗證服務無法使用。"),
        }
    }
    pub(crate) async fn mfa_require_current_admin(&self, ctx: &UserContext) -> Result<(), String> {
        let db = self
            .user_db
            .read()
            .await
            .clone()
            .ok_or("無法讀取帳號資料。")?;
        crate::mfa::require_admin(&db, &ctx.user_id)
    }
}

#[cfg(test)]
mod authorization_tests {
    use super::*;
    #[test]
    fn mfa_authorization_registry_is_explicit_and_unknown_denied() {
        for name in [
            "mfa.status",
            "mfa.enroll_begin",
            "mfa.enroll_confirm",
            "mfa.recovery_regenerate",
            "mfa.disable",
        ] {
            assert_eq!(minimum_role(name), Some(UserRole::Employee));
        }
        for name in ["mfa.overview", "users.mfa_reset"] {
            assert_eq!(minimum_role(name), Some(UserRole::Admin));
        }
        for name in [
            "mfa",
            "mfa.unknown",
            "mfa.disable_all",
            "users.mfa_reset_all",
        ] {
            assert_eq!(minimum_role(name), None);
        }
    }
}
