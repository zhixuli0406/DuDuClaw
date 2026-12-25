use std::collections::HashMap;
use std::path::Path;

use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};

use crate::models::{AccessLevel, User};

/// Hard lower bound on access JWT TTL (5 minutes).
pub const MIN_ACCESS_TTL_SECS: u64 = 5 * 60;
/// Hard upper bound on access JWT TTL (60 minutes).
pub const MAX_ACCESS_TTL_SECS: u64 = 60 * 60;
/// Default access JWT TTL (30 minutes).
pub const DEFAULT_ACCESS_TTL_SECS: u64 = 30 * 60;

/// JWT configuration.
pub struct JwtConfig {
    encoding_key: EncodingKey,
    decoding_key: DecodingKey,
    /// Access token time-to-live in seconds (default: 30 minutes).
    /// Shortened from 8h to limit exposure window for suspended accounts (C4 fix).
    pub access_ttl_secs: u64,
    /// Refresh token time-to-live in seconds (default: 7 days).
    pub refresh_ttl_secs: u64,
}

/// Claims embedded in the JWT access token.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claims {
    #[serde(default, skip_serializing_if = "is_zero")]
    pub credential_epoch: u64,
    /// Subject (user ID).
    pub sub: String,
    /// User email.
    pub email: String,
    /// User role (admin / manager / employee).
    pub role: String,
    /// List of agent names the user is bound to.
    pub bound_agents: Vec<String>,
    /// Agent name → access level mapping.
    pub access_levels: HashMap<String, String>,
    /// Expiration time (Unix timestamp).
    pub exp: u64,
    /// Issued at (Unix timestamp).
    pub iat: u64,
    /// Token type — "access" or "refresh".
    pub token_type: String,
    /// Stable dashboard login session identity, shared with its refresh
    /// token. Missing on older tokens, which remain valid outside flows
    /// requiring a proven browser session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jti: Option<String>,
}

fn is_zero(value: &u64) -> bool { *value == 0 }

impl JwtConfig {
    /// Create a JwtConfig from a raw secret (at least 32 bytes recommended).
    pub fn new(secret: &[u8]) -> Self {
        Self {
            encoding_key: EncodingKey::from_secret(secret),
            decoding_key: DecodingKey::from_secret(secret),
            access_ttl_secs: DEFAULT_ACCESS_TTL_SECS,
            refresh_ttl_secs: 7 * 86400, // 7 days
        }
    }

    /// Configure the access token TTL in seconds, clamped to `5..=60` minutes
    /// so misconfiguration can never mint unbounded or permanent access JWTs.
    pub fn with_access_ttl_secs(mut self, secs: u64) -> Self {
        self.set_access_ttl_secs(secs);
        self
    }

    /// Update the access token TTL in seconds, clamped to `5..=60` minutes.
    pub fn set_access_ttl_secs(&mut self, secs: u64) {
        self.access_ttl_secs = secs.clamp(MIN_ACCESS_TTL_SECS, MAX_ACCESS_TTL_SECS);
    }

    /// Load JWT secret from `~/.duduclaw/jwt_secret`, generating a random
    /// 64-byte secret if the file does not exist. Uses atomic write (temp + rename)
    /// to prevent partial writes on crash (MEDIUM-4 fix).
    pub fn load_or_generate(home_dir: &Path) -> Result<Self, String> {
        let secret_path = home_dir.join("jwt_secret");

        let secret = if secret_path.exists() {
            // M15 fix: an existing secret with group/other-readable permissions
            // lets any local user read it and forge tokens. Lock it down to
            // owner-only (0o600) before trusting it. On Windows this is a no-op
            // (NTFS ACLs already restrict to the current user).
            if duduclaw_core::platform::has_loose_permissions(&secret_path) {
                match duduclaw_core::platform::set_owner_only(&secret_path) {
                    Ok(()) => tracing::warn!(
                        "jwt_secret at {} had group/other-readable permissions; \
                         tightened to owner-only (0o600)",
                        secret_path.display()
                    ),
                    Err(e) => tracing::warn!(
                        "jwt_secret at {} is group/other-readable and could NOT be \
                         secured ({e}); anyone with read access can forge tokens — \
                         fix the file permissions to 0o600 manually",
                        secret_path.display()
                    ),
                }
            }

            let bytes = std::fs::read(&secret_path)
                .map_err(|e| format!("failed to read jwt_secret: {e}"))?;
            if bytes.len() < 32 {
                return Err("jwt_secret is too short (corrupted?), delete and restart".to_string());
            }
            bytes
        } else {
            // Generate random 64-byte secret
            let mut bytes = vec![0u8; 64];
            use ring::rand::SecureRandom;
            ring::rand::SystemRandom::new()
                .fill(&mut bytes)
                .map_err(|_| "RNG failed".to_string())?;

            // Atomic write: temp file → set permissions → rename
            let tmp_path = secret_path.with_extension("tmp");
            std::fs::write(&tmp_path, &bytes)
                .map_err(|e| format!("failed to write jwt_secret.tmp: {e}"))?;

            // Set restrictive permissions BEFORE rename (R2 fix: no permission window)
            duduclaw_core::platform::set_owner_only(&tmp_path).ok();

            std::fs::rename(&tmp_path, &secret_path)
                .map_err(|e| format!("failed to rename jwt_secret: {e}"))?;

            tracing::info!("Generated new JWT secret at {}", secret_path.display());
            bytes
        };

        Ok(Self::new(&secret))
    }

    /// Strict JWT validation: locked to HS256, zero leeway (C3 fix).
    fn strict_validation() -> Validation {
        let mut v = Validation::new(Algorithm::HS256);
        v.leeway = 0;
        v
    }

    /// Issue an access token for a user.
    pub fn issue_access_token(
        &self,
        user: &User,
        agent_access: &[(String, AccessLevel)],
    ) -> Result<String, String> {
        self.issue_access_token_in_session(user, agent_access, Some(&uuid::Uuid::new_v4().to_string()))
    }

    /// Issue a new token pair for one login. A different login always gets
    /// a different identity, even for the same person.
    ///
    /// Deprecated in RM-255 WP1: callers must migrate to stateful
    /// `duduclaw_auth::api_refresh` single-transaction issuance; WP2 restricts
    /// this helper to `#[cfg(test)]`.
    #[deprecated(note = "RM-255: use api_refresh single-tx issuance; restricted to #[cfg(test)] in WP2")]
    pub fn issue_session_tokens(
        &self,
        user: &User,
        agent_access: &[(String, AccessLevel)],
    ) -> Result<(String, String), String> {
        let session = uuid::Uuid::new_v4().to_string();
        Ok((
            self.issue_access_token_in_session(user, agent_access, Some(&session))?,
            self.issue_refresh_token_in_session(&user.id, Some(&session), user.credential_epoch)?,
        ))
    }

    /// Refresh keeps the authenticated login's identity. A legacy refresh
    /// token with no identity must never mint one implicitly.
    pub fn issue_access_token_in_session(
        &self,
        user: &User,
        agent_access: &[(String, AccessLevel)],
        session: Option<&str>,
    ) -> Result<String, String> {
        let now = chrono::Utc::now().timestamp() as u64;
        let (token, _) = self.issue_access_token_in_session_at(user, agent_access, session, now)?;
        Ok(token)
    }

    /// Issue an access token at explicit Unix timestamp `now` (seconds) and
    /// return `(jwt, exp)`. The effective TTL is always clamped to `5..=60`
    /// minutes.
    pub fn issue_access_token_in_session_at(
        &self,
        user: &User,
        agent_access: &[(String, AccessLevel)],
        session: Option<&str>,
        now: u64,
    ) -> Result<(String, u64), String> {
        let ttl = self
            .access_ttl_secs
            .clamp(MIN_ACCESS_TTL_SECS, MAX_ACCESS_TTL_SECS);
        let exp = now
            .checked_add(ttl)
            .ok_or_else(|| "JWT expiration overflow".to_string())?;
        let token = self.issue_access_token_with_bounds(user, agent_access, session, now, exp)?;
        Ok((token, exp))
    }

    /// Issue an access token with explicit `(iat, exp)` Unix timestamps
    /// (seconds). Used on cache-miss grace retries to preserve the exact
    /// original `grace_access_exp` without extending access lifetime.
    /// Fails closed if `exp <= iat` or `exp - iat > MAX_ACCESS_TTL_SECS`.
    pub fn issue_access_token_with_bounds(
        &self,
        user: &User,
        agent_access: &[(String, AccessLevel)],
        session: Option<&str>,
        iat: u64,
        exp: u64,
    ) -> Result<String, String> {
        if exp <= iat || exp.saturating_sub(iat) > MAX_ACCESS_TTL_SECS {
            return Err("invalid access token TTL bounds".to_string());
        }
        let bound_agents: Vec<String> = agent_access.iter().map(|(a, _)| a.clone()).collect();
        let access_levels: HashMap<String, String> = agent_access
            .iter()
            .map(|(a, l)| (a.clone(), l.to_string()))
            .collect();

        let claims = Claims {
            credential_epoch: user.credential_epoch,
            sub: user.id.clone(),
            email: user.email.clone(),
            role: user.role.to_string(),
            bound_agents,
            access_levels,
            exp,
            iat,
            token_type: "access".to_string(),
            jti: session.map(str::to_owned),
        };

        encode(&Header::default(), &claims, &self.encoding_key)
            .map_err(|e| format!("JWT encode error: {e}"))
    }

    /// Issue a refresh token (minimal claims).
    ///
    /// Deprecated in RM-255 WP1: callers must use stateful `api_refresh`; WP2
    /// restricts this helper to `#[cfg(test)]`.
    #[deprecated(note = "RM-255: use api_refresh single-tx issuance; restricted to #[cfg(test)] in WP2")]
    pub fn issue_refresh_token(&self, user_id: &str) -> Result<String, String> {
        self.issue_refresh_token_in_session(user_id, Some(&uuid::Uuid::new_v4().to_string()), 0)
    }

    fn issue_refresh_token_in_session(&self, user_id: &str, session: Option<&str>, credential_epoch: u64) -> Result<String, String> {
        let now = chrono::Utc::now().timestamp() as u64;
        let claims = Claims {
            credential_epoch,
            sub: user_id.to_string(),
            email: String::new(),
            role: String::new(),
            bound_agents: Vec::new(),
            access_levels: HashMap::new(),
            exp: now + self.refresh_ttl_secs,
            iat: now,
            token_type: "refresh".to_string(),
            jti: session.map(str::to_owned),
        };

        encode(&Header::default(), &claims, &self.encoding_key)
            .map_err(|e| format!("JWT encode error: {e}"))
    }

    /// Internal: verify and decode a JWT token with strict validation.
    fn verify_token_inner(&self, token: &str) -> Result<Claims, String> {
        let data = decode::<Claims>(token, &self.decoding_key, &Self::strict_validation())
            .map_err(|e| format!("JWT verify error: {e}"))?;
        Ok(data.claims)
    }

    /// Verify an access token. Rejects refresh tokens.
    pub fn verify_access_token(&self, token: &str) -> Result<Claims, String> {
        let claims = self.verify_token_inner(token)?;
        if claims.token_type != "access" {
            return Err("not an access token".to_string());
        }
        Ok(claims)
    }

    /// Verify a refresh token. Rejects access tokens.
    pub fn verify_refresh_token(&self, token: &str) -> Result<Claims, String> {
        let claims = self.verify_token_inner(token)?;
        if claims.token_type != "refresh" {
            return Err("not a refresh token".to_string());
        }
        Ok(claims)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{UserRole, UserStatus};

    #[test]
    fn dashboard_session_is_shared_by_the_pair_and_survives_refresh() {
        let config = JwtConfig::new(b"a-session-test-secret-at-least-32-bytes");
        let (access, refresh) = config.issue_session_tokens(&test_user(), &[]).unwrap();
        let access = config.verify_access_token(&access).unwrap();
        let refresh = config.verify_refresh_token(&refresh).unwrap();
        assert!(access.jti.as_deref().is_some_and(|id| uuid::Uuid::parse_str(id).is_ok()));
        assert_eq!(access.jti, refresh.jti);
        let renewed = config.issue_access_token_in_session(&test_user(), &[], refresh.jti.as_deref()).unwrap();
        assert_eq!(config.verify_access_token(&renewed).unwrap().jti, access.jti);
        let (other, _) = config.issue_session_tokens(&test_user(), &[]).unwrap();
        assert_ne!(config.verify_access_token(&other).unwrap().jti, access.jti);
    }

    #[test]
    fn legacy_tokens_remain_valid_but_refresh_cannot_invent_a_session() {
        let config = JwtConfig::new(b"a-session-test-secret-at-least-32-bytes");
        let token = config.issue_access_token_in_session(&test_user(), &[], None).unwrap();
        let claims = config.verify_access_token(&token).unwrap();
        assert!(claims.jti.is_none());
        let mut legacy = serde_json::to_value(&claims).unwrap();
        legacy.as_object_mut().unwrap().remove("jti");
        let token = encode(&Header::default(), &legacy, &config.encoding_key).unwrap();
        assert!(config.verify_access_token(&token).unwrap().jti.is_none());
    }

    fn test_user() -> User {
        User {
            avatar_agent_id: None,
            credential_epoch: 0,
            id: "user-123".to_string(),
            email: "test@example.com".to_string(),
            display_name: "Test".to_string(),
            role: UserRole::Employee,
            status: UserStatus::Active,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            last_login: None,
            must_change_password: false,
            department: None,
            manager_user_id: None,
        }
    }

    #[test]
    fn access_token_roundtrip() {
        let config = JwtConfig::new(b"test-secret-at-least-32-bytes-long!!");
        let agent_access = vec![
            ("my-agent".to_string(), AccessLevel::Owner),
        ];

        let token = config.issue_access_token(&test_user(), &agent_access).unwrap();
        let claims = config.verify_access_token(&token).unwrap();

        assert_eq!(claims.sub, "user-123");
        assert_eq!(claims.email, "test@example.com");
        assert_eq!(claims.role, "employee");
        assert_eq!(claims.bound_agents, vec!["my-agent"]);
        assert_eq!(claims.token_type, "access");
    }

    #[test]
    fn refresh_token_roundtrip() {
        let config = JwtConfig::new(b"test-secret-at-least-32-bytes-long!!");
        let token = config.issue_refresh_token("user-123").unwrap();
        let claims = config.verify_refresh_token(&token).unwrap();

        assert_eq!(claims.sub, "user-123");
        assert_eq!(claims.token_type, "refresh");
    }

    #[test]
    fn access_token_rejected_as_refresh() {
        let config = JwtConfig::new(b"test-secret-at-least-32-bytes-long!!");
        let token = config.issue_access_token(&test_user(), &[]).unwrap();
        assert!(config.verify_refresh_token(&token).is_err());
    }

    #[test]
    fn refresh_token_rejected_as_access() {
        let config = JwtConfig::new(b"test-secret-at-least-32-bytes-long!!");
        let token = config.issue_refresh_token("user-123").unwrap();
        assert!(config.verify_access_token(&token).is_err());
    }

    #[test]
    fn expired_token_rejected() {
        let config = JwtConfig::new(b"test-secret-at-least-32-bytes-long!!");
        // Manually craft a token with exp in the past
        let now = chrono::Utc::now().timestamp() as u64;
        let claims = Claims {
            credential_epoch: 0,
            sub: "user-123".to_string(),
            email: "test@example.com".to_string(),
            role: "employee".to_string(),
            bound_agents: Vec::new(),
            access_levels: HashMap::new(),
            exp: now.saturating_sub(60), // 60 seconds in the past
            iat: now.saturating_sub(120),
            token_type: "access".to_string(),
            jti: None,
        };
        let token = encode(
            &Header::default(),
            &claims,
            &config.encoding_key,
        ).unwrap();

        let result = config.verify_access_token(&token);
        assert!(result.is_err(), "expired token should be rejected with zero leeway");
    }

    #[test]
    fn malformed_optional_nbf_rejected_when_validation_is_enabled() {
        let config = JwtConfig::new(b"test-secret-at-least-32-bytes-long!!");
        let claims = serde_json::json!({
            "sub": "user-123",
            "exp": chrono::Utc::now().timestamp() + 3600,
            "nbf": "99999999999"
        });
        let token = encode(&Header::default(), &claims, &config.encoding_key).unwrap();
        let mut validation = JwtConfig::strict_validation();
        validation.validate_nbf = true;
        assert!(!validation.required_spec_claims.contains("nbf"));
        assert!(decode::<serde_json::Value>(&token, &config.decoding_key, &validation).is_err());
    }

    #[test]
    fn malformed_optional_exp_rejected_when_validation_is_enabled() {
        let config = JwtConfig::new(b"test-secret-at-least-32-bytes-long!!");
        let claims = serde_json::json!({ "sub": "user-123", "exp": "never" });
        let token = encode(&Header::default(), &claims, &config.encoding_key).unwrap();
        let mut validation = JwtConfig::strict_validation();
        validation.required_spec_claims.remove("exp");
        assert!(decode::<serde_json::Value>(&token, &config.decoding_key, &validation).is_err());
    }

    #[test]
    fn missing_optional_nbf_still_accepted_when_validation_is_enabled() {
        let config = JwtConfig::new(b"test-secret-at-least-32-bytes-long!!");
        let claims = serde_json::json!({
            "sub": "user-123", "exp": chrono::Utc::now().timestamp() + 3600
        });
        let token = encode(&Header::default(), &claims, &config.encoding_key).unwrap();
        let mut validation = JwtConfig::strict_validation();
        validation.validate_nbf = true;
        assert!(decode::<serde_json::Value>(&token, &config.decoding_key, &validation).is_ok());
    }

    #[test]
    fn wrong_secret_rejected() {
        let config1 = JwtConfig::new(b"secret-one-at-least-32-bytes-long!!");
        let config2 = JwtConfig::new(b"secret-two-at-least-32-bytes-long!!");
        let token = config1.issue_access_token(&test_user(), &[]).unwrap();
        let result = config2.verify_access_token(&token);
        assert!(result.is_err());
    }
}
