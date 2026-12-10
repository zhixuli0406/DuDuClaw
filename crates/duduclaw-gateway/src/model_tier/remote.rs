//! The stdio MCP process asks the live gateway for the exact selected model.
//! No request-supplied employee, cap or site can widen the authenticated caller.
use std::{path::{Path, PathBuf}, sync::Arc, net::SocketAddr, time::{Duration, Instant}};
use axum::{body::Bytes, extract::{ConnectInfo, DefaultBodyLimit, State}, http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response}, routing::post, Json, Router};
use serde::{Deserialize, Serialize};
use super::{TierPermit, TierRefusal, TierSite};
use crate::computer_use_sessions::auth::{authenticate, check_peer, RateLimiter, ReplayGuard};

pub const ROUTE: &str = "/api/internal/model-tier";
struct Credentials { agent: String, key: String, token: String }
tokio::task_local! { static CALLER: Credentials; }

/// Called by the CLI host, never by model-provided arguments. Protected MCP
/// utilities already execute in the gateway's connection-bound host scope.
pub fn scope<F: std::future::Future>(agent: String, key: String, token: String, future: F)
    -> impl std::future::Future<Output = F::Output> {
    CALLER.scope(Credentials { agent, key, token }, Box::pin(future))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request { model: String }
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    agent: String,
    model: String,
    incarnation: Option<String>,
    counter: Option<u64>,
    refusal: Option<TierRefusal>,
}

pub(crate) struct RouteState { home: PathBuf, replay: ReplayGuard, rate: RateLimiter }
pub(crate) fn router(home: PathBuf) -> Router {
    Router::new().route(ROUTE, post(handle)).layer(DefaultBodyLimit::max(8192))
        .with_state(Arc::new(RouteState { home, replay: ReplayGuard::default(), rate: RateLimiter::default() }))
}
async fn handle(State(state): State<Arc<RouteState>>, ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap, body: Bytes) -> Response {
    if check_peer(peer).is_err() { return StatusCode::UNAUTHORIZED.into_response(); }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let Ok(caller) = authenticate(&state.home, peer, &headers, &body, now) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if duduclaw_core::is_reserved_agent_id(&caller.agent_id) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if !state.rate.allow(&caller.agent_id, Instant::now()) { return StatusCode::TOO_MANY_REQUESTS.into_response(); }
    if !state.replay.record(&caller.nonce, Instant::now()) { return StatusCode::UNAUTHORIZED.into_response(); }
    let Ok(request) = serde_json::from_slice::<Request>(&body) else { return StatusCode::BAD_REQUEST.into_response(); };
    let result = crate::model_tier::require(&state.home, Some(&caller.agent_id), &request.model, TierSite::Utility)
        .and_then(|permit| { permit.revalidate()?; Ok(permit) });
    let (epoch, refusal) = match result {
        Ok(permit) => (permit.epoch().cloned(), None), Err(error) => (None, Some(error)),
    };
    Json(Answer { agent: caller.agent_id, model: request.model,
        incarnation: epoch.as_ref().map(|e| e.incarnation.clone()), counter: epoch.map(|e| e.counter), refusal }).into_response()
}

/// A transport error is a refusal, never permission to decide only in MCP.
/// Match the persisted epoch before retaining a local delivery permit: any
/// change since the gateway decision closes this call, including restart/reset.
pub(crate) async fn authorize(home: &Path, model: &str) -> Result<Option<TierPermit>, TierRefusal> {
    let caller = CALLER.try_with(|c| (c.agent.clone(), c.key.clone(), c.token.clone())).ok();
    let Some((agent, key, token)) = caller else { return Ok(None); };
    if key.is_empty() || token.is_empty() || !duduclaw_core::is_valid_agent_id(&agent) {
        return Err(TierRefusal::CapsUnreadable);
    }
    let body = serde_json::to_vec(&Request { model: model.into() }).map_err(|_| TierRefusal::CapsUnreadable)?;
    let timestamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| TierRefusal::CapsUnreadable)?.as_secs().to_string();
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let signature = duduclaw_core::internal_request_signature(key.as_bytes(), &agent, &token, &timestamp, &nonce, &body);
    let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10)).build().map_err(|_| TierRefusal::CapsUnreadable)?;
    let (port, _) = duduclaw_core::gateway_port_for_home(home);
    let mut response = client.post(format!("http://127.0.0.1:{port}{ROUTE}"))
        .header("Content-Type", "application/json").header("X-Duduclaw-Agent-Id", &agent)
        .header("X-Duduclaw-Timestamp", timestamp).header("X-Duduclaw-Nonce", nonce)
        .header("X-Duduclaw-Signature", signature).body(body).send().await.map_err(|_| TierRefusal::CapsUnreadable)?;
    if response.status() != reqwest::StatusCode::OK { return Err(TierRefusal::CapsUnreadable); }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| TierRefusal::CapsUnreadable)? {
        if chunk.len() > 8192usize.saturating_sub(bytes.len()) { return Err(TierRefusal::CapsUnreadable); }
        bytes.extend_from_slice(&chunk);
    }
    let answer: Answer = serde_json::from_slice(&bytes).map_err(|_| TierRefusal::CapsUnreadable)?;
    accept_answer(home, &agent, model, answer).map(Some)
}

fn accept_answer(home: &Path, agent: &str, model: &str, answer: Answer) -> Result<TierPermit, TierRefusal> {
    if answer.agent != agent || answer.model != model { return Err(TierRefusal::CapsUnreadable); }
    if let Some(error) = answer.refusal { return Err(error); }
    let permit = crate::model_tier::require(home, Some(agent), model, TierSite::Utility)?;
    let epoch = permit.epoch();
    if answer.incarnation.as_deref() != epoch.map(|e| e.incarnation.as_str())
        || answer.counter != epoch.map(|e| e.counter) {
        return Err(TierRefusal::CapsUnreadable);
    }
    permit.revalidate()?;
    Ok(permit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::parity_tests::Fixture;
    use crate::computer_use_sessions::auth as headers;

    const KEY: &str = "ddc_prod_0123456789abcdef0123456789abcdef";

    fn state(f: &Fixture) -> Arc<RouteState> {
        state_at(f.path())
    }

    fn state_at(home: &Path) -> Arc<RouteState> {
        duduclaw_core::ensure_identity_key(home).unwrap();
        let path = home.join("config.toml");
        let config = std::fs::read_to_string(&path).unwrap();
        std::fs::write(path, format!("{config}\n[mcp_keys.\"{KEY}\"]\nclient_id='gateway-internal'\nis_external=false\ncreated_at='{}'\nscopes=['admin']\n", chrono::Utc::now().to_rfc3339())).unwrap();
        Arc::new(RouteState { home: home.into(), replay: ReplayGuard::default(), rate: RateLimiter::default() })
    }

    fn signed_headers(home: &Path, body: &[u8], nonce: &str) -> HeaderMap {
        let identity = duduclaw_core::load_identity_key(home).unwrap();
        let token = duduclaw_core::current_agent_token(home, &identity, "worker").unwrap();
        let timestamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs().to_string();
        let signature = duduclaw_core::internal_request_signature(KEY.as_bytes(), "worker", &token, &timestamp, nonce, body);
        let mut result = HeaderMap::new();
        for (key, value) in [(headers::AGENT_ID_HEADER, "worker"), (headers::TIMESTAMP_HEADER, timestamp.as_str()),
            (headers::NONCE_HEADER, nonce), (headers::SIGNATURE_HEADER, signature.as_str())] {
            result.insert(key, value.parse().unwrap());
        }
        result
    }

    async fn answer(response: Response) -> Answer {
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 8192).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn signed_mcp_allows_missing_users_db_and_refuses_corruption() {
        let home = crate::fs_safe::private_test_home().unwrap();
        std::fs::write(home.path().join("config.toml"), "").unwrap();
        let dir = home.path().join("agents/worker");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), "[agent]\nname='worker'\nstatus='active'\n").unwrap();
        let state = state_at(home.path());
        for corrupt in [false, true] {
            if corrupt { std::fs::write(home.path().join("users.db"), "not a database").unwrap(); }
            let body = serde_json::to_vec(&Request { model: "unknown".into() }).unwrap();
            let headers = signed_headers(home.path(), &body, &uuid::Uuid::new_v4().simple().to_string());
            let remote = answer(handle(State(state.clone()), ConnectInfo("127.0.0.1:1234".parse().unwrap()),
                headers, body.into()).await).await;
            assert!(remote.incarnation.is_none());
            assert!(remote.counter.is_none());
            assert_eq!(remote.refusal.is_some(), corrupt);
            let local = accept_answer(home.path(), "worker", "unknown", remote);
            assert_eq!(local.is_err(), corrupt);
            if !corrupt {
                local.unwrap().revalidate().unwrap();
                assert!(!home.path().join("users.db").exists());
            }
        }
    }

    #[test]
    fn mcp_absent_authority_answer_must_match_local_absence() {
        let home = tempfile::tempdir().unwrap();
        let make = || Answer { agent: "worker".into(), model: "unknown".into(),
            incarnation: None, counter: None, refusal: None };
        accept_answer(home.path(), "worker", "unknown", make()).unwrap();
        let mut wrong = make(); wrong.counter = Some(0);
        assert!(accept_answer(home.path(), "worker", "unknown", wrong).is_err());
        let mut wrong = make(); wrong.incarnation = Some("a".repeat(32));
        assert!(accept_answer(home.path(), "worker", "unknown", wrong).is_err());
        let mut wrong = make(); wrong.agent = "other".into();
        assert!(accept_answer(home.path(), "worker", "unknown", wrong).is_err());
        let mut wrong = make(); wrong.model = "other".into();
        assert!(accept_answer(home.path(), "worker", "unknown", wrong).is_err());
        assert!(!home.path().join("users.db").exists());
        duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        assert!(accept_answer(home.path(), "worker", "unknown", make()).is_err());
    }

    #[tokio::test]
    async fn signed_mcp_and_gateway_decisions_match_and_replay_is_denied() {
        let f = Fixture::new();
        let state = state(&f);
        for model in ["cheap", "expensive"] {
            let body = serde_json::to_vec(&Request { model: model.into() }).unwrap();
            let headers = signed_headers(f.path(), &body, &uuid::Uuid::new_v4().simple().to_string());
            let peer = ConnectInfo("127.0.0.1:1234".parse().unwrap());
            let remote = answer(handle(State(state.clone()), peer, headers.clone(), body.clone().into()).await).await;
            let local = crate::model_tier::require(f.path(), Some("worker"), model, TierSite::Utility);
            match local {
                Ok(permit) => {
                    assert!(remote.refusal.is_none());
                    assert_eq!(remote.counter, permit.epoch().map(|e| e.counter));
                    accept_answer(f.path(), "worker", model, remote).unwrap();
                }
                Err(error) => {
                    // The signed employee response uses the disclosure-safe wire form.
                    let wire: TierRefusal = serde_json::from_value(serde_json::to_value(&error).unwrap()).unwrap();
                    assert_eq!(remote.refusal, Some(wire));
                }
            }
            assert_eq!(handle(State(state.clone()), peer, headers, body.into()).await.status(), StatusCode::UNAUTHORIZED);
        }
    }

    #[tokio::test]
    async fn signed_mcp_route_cannot_select_another_principal_or_skip_authentication() {
        let f = Fixture::new();
        let state = state(&f);
        let body = br#"{"model":"cheap","agent":"other"}"#.to_vec();
        let headers = signed_headers(f.path(), &body, &uuid::Uuid::new_v4().simple().to_string());
        assert_eq!(handle(State(state.clone()), ConnectInfo("127.0.0.1:1234".parse().unwrap()), headers.clone(), body.clone().into()).await.status(), StatusCode::BAD_REQUEST);
        assert_eq!(handle(State(state.clone()), ConnectInfo("192.0.2.1:1234".parse().unwrap()), headers, body.clone().into()).await.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(handle(State(state), ConnectInfo("127.0.0.1:1234".parse().unwrap()), HeaderMap::new(), body.into()).await.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn mcp_response_must_match_identity_model_and_current_authority_epoch() {
        let f = Fixture::new();
        let permit = crate::model_tier::require(f.path(), Some("worker"), "cheap", TierSite::Utility).unwrap();
        let epoch = permit.epoch().unwrap();
        let make = || Answer { agent: "worker".into(), model: "cheap".into(),
            incarnation: Some(epoch.incarnation.clone()), counter: Some(epoch.counter), refusal: None };
        let mut wrong = make(); wrong.agent = "other".into();
        assert!(accept_answer(f.path(), "worker", "cheap", wrong).is_err());
        let mut wrong = make(); wrong.model = "expensive".into();
        assert!(accept_answer(f.path(), "worker", "cheap", wrong).is_err());
        let mut wrong = make(); wrong.incarnation = None;
        assert!(accept_answer(f.path(), "worker", "cheap", wrong).is_err());
        duduclaw_auth::UserDb::new(&f.path().join("users.db")).unwrap().clear_model_tier_cap(
            &duduclaw_auth::UserContext::admin_fallback(), duduclaw_auth::model_tier_caps::CapScope::User, "member").unwrap();
        assert!(accept_answer(f.path(), "worker", "cheap", make()).is_err());
    }

    #[tokio::test]
    async fn mcp_scope_without_host_credentials_fails_closed() {
        let f = Fixture::new();
        assert!(scope("worker".into(), String::new(), String::new(), authorize(f.path(), "cheap")).await.is_err());
    }
}
