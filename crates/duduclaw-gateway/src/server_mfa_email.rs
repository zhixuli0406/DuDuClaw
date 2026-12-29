//! Password-completed login capabilities may request and prove an Email factor.
use super::*;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EmailBody {
    challenge_id: Option<String>,
    enrollment_token: Option<String>,
    password: Option<String>,
    code: Option<String>,
    proof_code: Option<String>,
}
impl EmailBody {
    fn capability(&self) -> Option<(&str,bool)> {
        match (self.challenge_id.as_deref(),self.enrollment_token.as_deref()) {
            (Some(token),None) if token.len()==64 => Some((token,false)),
            (None,Some(token)) if token.len()==64 => Some((token,true)),
            _=>None,
        }
    }
}
fn denied() -> axum::response::Response {
    (axum::http::StatusCode::UNAUTHORIZED,Json(serde_json::json!({"error":"兩步驟驗證失敗或已過期，請重新登入。"}))).into_response()
}
fn unavailable() -> axum::response::Response {
    (axum::http::StatusCode::SERVICE_UNAVAILABLE,Json(serde_json::json!({"error":crate::mfa_email::UNAVAILABLE}))).into_response()
}
fn response(value:serde_json::Value)->axum::response::Response {
    let mut response=Json(value).into_response();
    response.headers_mut().insert(axum::http::header::CACHE_CONTROL,axum::http::HeaderValue::from_static("no-store"));
    response
}

pub(super) async fn send(State(state):State<Arc<AppState>>,ConnectInfo(addr):ConnectInfo<SocketAddr>,Json(body):Json<EmailBody>)->axum::response::Response {
    if !check_otp_verify_rate_limit(addr.ip()) || !check_login_rate_limit(addr.ip(),"mfa") {return denied();}
    let Some((token,enrollment))=body.capability() else {return denied();};
    let token=token.to_owned();
    let check=state.clone();
    let capability=token.clone();
    let password=body.password.clone();
    let proof_code=body.proof_code.clone();
    let checked=tokio::task::spawn_blocking(move || -> Result<(),String> {
        let now=chrono::Utc::now().timestamp();
        if enrollment {
            check.user_db.mfa_http_enrollment(&capability,password.as_deref(),now)?;
            check.user_db.mfa_prove_enrollment(&capability,proof_code.as_deref().unwrap_or(""),now)?;
        }
        check.user_db.mfa_email_http_capability(&capability,enrollment,password.as_deref(),now)
    }).await;
    if !matches!(checked,Ok(Ok(()))) {return denied();}
    if !crate::mfa_email::available(&state.home_dir) {return unavailable();}
    let work=state.clone();
    let capability=token.clone();
    let result=tokio::task::spawn_blocking(move ||->Result<(String,String),String> {
        let now=chrono::Utc::now().timestamp();
        if enrollment {work.user_db.mfa_http_enrollment(&capability,body.password.as_deref(),now)?;}
        work.user_db.mfa_email_send(&capability,enrollment,now)
    }).await;
    match result {
        Ok(Ok((email,code)))=>match crate::mfa_email::send_code(&state.home_dir,&state.user_db,&token,&email,&code).await {
            Ok(())=>response(serde_json::json!({"sent":true,"expires_in":600})),
            Err(error)=>{
                let status=if error==crate::mfa_email::RATE_LIMITED {axum::http::StatusCode::TOO_MANY_REQUESTS} else {axum::http::StatusCode::SERVICE_UNAVAILABLE};
                let mut reply=(status,Json(serde_json::json!({"error":error}))).into_response();
                reply.headers_mut().insert(axum::http::header::CACHE_CONTROL,axum::http::HeaderValue::from_static("no-store"));
                reply
            },
        },
        _=>denied(),
    }
}

pub(super) async fn verify(State(state):State<Arc<AppState>>,ConnectInfo(addr):ConnectInfo<SocketAddr>,Json(body):Json<EmailBody>)->axum::response::Response {
    if !check_otp_verify_rate_limit(addr.ip()) || !check_login_rate_limit(addr.ip(),"mfa") {return denied();}
    let Some((token,enrollment))=body.capability() else {return denied();};
    let token=token.to_owned();
    let check=state.clone();
    let capability=token.clone();
    let password=body.password.clone();
    let proof_code=body.proof_code.clone();
    let checked=tokio::task::spawn_blocking(move || -> Result<(),String> {
        let now=chrono::Utc::now().timestamp();
        if enrollment {
            check.user_db.mfa_http_enrollment(&capability,password.as_deref(),now)?;
            check.user_db.mfa_prove_enrollment(&capability,proof_code.as_deref().unwrap_or(""),now)?;
        }
        check.user_db.mfa_email_http_capability(&capability,enrollment,password.as_deref(),now)
    }).await;
    if !matches!(checked,Ok(Ok(()))) {return denied();}
    let personal=state.handler.resolve_edition_profile().await.is_personal();
    if crate::mfa::enforced(&state.home_dir,personal).is_err() {return denied();}
    let work=state.clone();
    let ip_str = crate::server::login_throttle_ip(addr.ip()).to_string();
    let result=tokio::task::spawn_blocking(move ||->Result<serde_json::Value,String> {
        let now=chrono::Utc::now().timestamp();
        if enrollment {work.user_db.mfa_http_enrollment(&token,body.password.as_deref(),now)?;}
        let policy = crate::auth_config::load_from_home(&work.home_dir);
        let (tokens, codes) = work.user_db.mfa_email_verify_and_issue_api(
            &token,
            body.code.as_deref().unwrap_or(""),
            enrollment,
            now,
            duduclaw_auth::api_refresh::ApiSessionMeta {
                label: "Email MFA",
                ip: Some(&ip_str),
                now,
            },
            &policy,
            |user, access, sid| {
                crate::auth_config::issue_access_with_policy(
                    &work.jwt_config,
                    &policy,
                    user,
                    access,
                    sid,
                    now,
                    None,
                )
            },
        )?;
        let claims = work.jwt_config.verify_access_token(&tokens.access_token)?;
        let user = work.user_db.get_user(&claims.sub)?.ok_or("account not found")?;
        let mut payload = crate::auth_config::session_payload(&tokens, &user);
        payload["recovery_codes"] = serde_json::json!(codes);
        Ok(payload)
    }).await;
    match result {
        Ok(Ok(value))=> {
            reset_login_rate_limit(addr.ip(),"mfa");
            if let Some(email)=value["user"]["email"].as_str() {reset_login_rate_limit(addr.ip(),email);}
            if enrollment {
                if let Some(id)=value["user"]["id"].as_str() {
                    crate::mfa_email::notify_change(&state.home_dir,&state.user_db,id,"新增 Email 驗證碼");
                }
            }
            response(value)
        },
        _=>denied(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn email_http_accepts_independent_enrollment_proof_code() {
        let body=serde_json::from_value::<EmailBody>(serde_json::json!({
            "enrollment_token":"a".repeat(64),"proof_code":"admin-code","code":"123456"
        })).unwrap();
        assert_eq!(body.proof_code.as_deref(),Some("admin-code"));
        assert_eq!(body.capability().unwrap().1,true);
    }

    #[test]
    fn email_http_requires_exactly_one_capability() {
        let token="a".repeat(64);
        for value in [serde_json::json!({}),serde_json::json!({"challenge_id":token,"enrollment_token":token}),serde_json::json!({"challenge_id":"short"})] {
            assert!(serde_json::from_value::<EmailBody>(value).unwrap().capability().is_none());
        }
        assert!(serde_json::from_value::<EmailBody>(serde_json::json!({"challenge_id":token})).unwrap().capability().is_some());
    }
}
