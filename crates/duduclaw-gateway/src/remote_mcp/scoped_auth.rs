//! Refresh primitives shared by company and member grants. No identity fallback.
use std::path::Path;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;
use super::{company_store::CompanyDefinition, member_store::MemberSecrets, oauth, url_policy};

pub(super) fn authorization(tokens: &MemberSecrets) -> Zeroizing<String> {
    Zeroizing::new(format!("Bearer {}", tokens.access_token.as_str()))
}
pub(super) fn digest(value: &str) -> String { format!("{:x}", Sha256::digest(value.as_bytes())) }
pub(super) fn expiring(expiry: Option<i64>) -> bool {
    expiry.is_some_and(|e| e.saturating_sub(60) <= chrono::Utc::now().timestamp())
}

/// Hash a structured tuple; member ids may contain separators. try_lock avoids
/// leaving a blocking worker waiting after an IPC request has been cancelled.
pub(super) async fn refresh_lock(home: &Path, mode: &str, owner: &str, server: &str)
    -> Result<duduclaw_core::owner_lock::OwnerLock, String>
{
    let key = serde_json::to_string(&(mode, owner, server)).map_err(|_| "refresh key unavailable")?;
    let dir = super::store::lock_dir(home);
    let path = dir.join(format!("scoped-{}.lock", digest(&key)));
    let file = tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&dir).map_err(|_| "refresh directory unavailable")?;
        let mut options = std::fs::OpenOptions::new();
        options.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        { use std::os::unix::fs::OpenOptionsExt; options.mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC); }
        options.open(path).map_err(|_| "refresh lock unavailable")
    }).await.map_err(|_| "refresh lock unavailable")??;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match fs2::FileExt::try_lock_exclusive(&file) {
            Ok(()) => return Ok(duduclaw_core::owner_lock::OwnerLock::new(file)),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
                || e.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
                if tokio::time::Instant::now() >= deadline { return Err("refresh lock busy".into()); }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            Err(_) => return Err("refresh lock unavailable".into()),
        }
    }
}

pub(super) async fn refresh(definition: &CompanyDefinition, tokens: &MemberSecrets)
    -> Result<(MemberSecrets, Option<i64>), oauth::TokenError>
{
    let invalid = || oauth::TokenError::InvalidGrant("remote MCP sign-in unavailable".into());
    let client = definition.oauth.as_ref().ok_or_else(invalid)?;
    let token = tokens.refresh_token.as_ref().ok_or_else(invalid)?;
    let url = url_policy::validate_remote_url(&definition.url).map_err(|_| invalid())?;
    let endpoint = url::Url::parse(&client.token_endpoint).map_err(|_| invalid())?;
    let scope = tokens.scope.as_ref().map(|s| s.as_str()).or_else(|| client.scope.as_ref().map(|s| s.as_str()));
    if !oauth::resource_matches(&url, &client.resource)
        || crate::google_oauth_policy::is_google_oauth_route("remote_mcp", &client.issuer,
            &definition.url, endpoint.as_str(), scope.unwrap_or("").split_whitespace()) {
        return Err(invalid());
    }
    let creds = oauth::ClientCredentials { client_id: client.client_id.to_string(),
        client_secret: client.client_secret.as_ref().map(|s| s.to_string()),
        token_endpoint_auth: client.token_endpoint_auth.clone() };
    let fresh = oauth::refresh(&endpoint, url_policy::OutboundPolicy::for_mcp_url(&url), &creds,
        token, &client.resource, scope).await?;
    let mut next = tokens.clone();
    next.access_token = Zeroizing::new(fresh.access_token);
    if let Some(token) = fresh.refresh_token { next.refresh_token = Some(Zeroizing::new(token)); }
    if let Some(scope) = fresh.scope { next.scope = Some(Zeroizing::new(scope)); }
    if crate::google_oauth_policy::is_google_oauth_route("remote_mcp", &client.issuer,
        &definition.url, endpoint.as_str(), next.scope.as_ref().map(|s| s.as_str()).unwrap_or("").split_whitespace()) {
        return Err(invalid());
    }
    Ok((next, fresh.expires_at))
}
