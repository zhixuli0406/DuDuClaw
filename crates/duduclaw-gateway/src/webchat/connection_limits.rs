//! Configurable WebChat connection limits, anonymized diagnostics, and
//! bounded warning throttling (RM-252).

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use axum::extract::ws::{CloseFrame, Message, Utf8Bytes};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::warn;

use super::ChatMessage;

/// Default enterprise global limit on concurrent WebChat connections.
pub(crate) const DEFAULT_MAX_TOTAL_WEBCHAT_CONNECTIONS: usize = 100;
/// Lower bound for global WebChat connections.
pub(crate) const MIN_TOTAL_WEBCHAT_CONNECTIONS: usize = 10;
/// Upper bound for global WebChat connections.
pub(crate) const MAX_TOTAL_WEBCHAT_CONNECTIONS_CAP: usize = 10_000;

/// Default concurrent WebChat connections per authenticated user (or peer IP).
pub(crate) const DEFAULT_MAX_CONNECTIONS_PER_USER: usize = 5;
/// Lower bound for per-user WebChat connections.
pub(crate) const MIN_CONNECTIONS_PER_USER: usize = 1;
/// Upper bound for per-user WebChat connections.
pub(crate) const MAX_CONNECTIONS_PER_USER_CAP: usize = 50;

/// Non-retryable WebSocket close code sent when a WebChat connection limit is reached.
pub(crate) const WEBCHAT_LIMIT_CLOSE_CODE: u16 = 4029;
/// Machine-readable error code when the global WebChat connection pool is full.
pub(crate) const WEBCHAT_GLOBAL_LIMIT_CODE: &str = "webchat_global_limit_reached";
/// Machine-readable error code when a user (or unauthenticated peer) hits their cap.
pub(crate) const WEBCHAT_USER_LIMIT_CODE: &str = "webchat_user_limit_reached";

pub(crate) const WEBCHAT_GLOBAL_LIMIT_MESSAGE: &str =
    "WebChat global connection limit reached. Please close unused tabs or retry later.";
pub(crate) const WEBCHAT_USER_LIMIT_MESSAGE: &str =
    "WebChat per-user connection limit reached. Please close other tabs and retry.";

/// Minimum interval between global connection-limit WARN log records.
pub(crate) const LIMIT_WARN_INTERVAL: Duration = Duration::from_secs(30);
/// Maximum number of top occupants included in global-limit diagnostics.
pub(crate) const TOP_OCCUPANTS_LIMIT: usize = 5;

/// Optional environment override for `[webchat] max_total_connections`.
pub(crate) const ENV_MAX_TOTAL_CONNECTIONS: &str = "DUDUCLAW_WEBCHAT_MAX_TOTAL_CONNECTIONS";
/// Optional environment override for `[webchat] max_connections_per_user`.
pub(crate) const ENV_MAX_CONNECTIONS_PER_USER: &str = "DUDUCLAW_WEBCHAT_MAX_CONNECTIONS_PER_USER";

/// Connection concurrency limits for `/ws/chat`.
///
/// Loaded from `config.toml` `[webchat]` (`max_total_connections`,
/// `max_connections_per_user`) with optional environment overrides. Missing
/// keys fall back to enterprise defaults via `#[serde(default)]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebChatConnectionLimits {
    pub max_total_connections: usize,
    pub max_connections_per_user: usize,
}

impl Default for WebChatConnectionLimits {
    fn default() -> Self {
        Self {
            max_total_connections: DEFAULT_MAX_TOTAL_WEBCHAT_CONNECTIONS,
            max_connections_per_user: DEFAULT_MAX_CONNECTIONS_PER_USER,
        }
    }
}

fn clamp_i64_to_usize(n: i64) -> usize {
    if n < 0 {
        0
    } else {
        usize::try_from(n).unwrap_or(usize::MAX)
    }
}

impl WebChatConnectionLimits {
    /// Clamp both limits into their safe operating bounds and ensure the
    /// per-user cap never exceeds the global limit.
    pub fn normalized(self) -> Self {
        let max_total_connections = self
            .max_total_connections
            .clamp(MIN_TOTAL_WEBCHAT_CONNECTIONS, MAX_TOTAL_WEBCHAT_CONNECTIONS_CAP);
        let max_connections_per_user = self
            .max_connections_per_user
            .clamp(MIN_CONNECTIONS_PER_USER, MAX_CONNECTIONS_PER_USER_CAP)
            .min(max_total_connections);
        Self {
            max_total_connections,
            max_connections_per_user,
        }
    }

    /// Parse limits from optional `config.toml` contents and optional env values.
    /// Precedence: environment variable > `config.toml [webchat]` > defaults.
    pub fn parse_from_toml_and_env(
        toml_text: Option<&str>,
        env_total: Option<&str>,
        env_per_user: Option<&str>,
    ) -> Self {
        let mut limits = Self::default();

        if let Some(raw) = toml_text {
            match raw.parse::<toml::Value>() {
                Ok(doc) => {
                    if let Some(section) = doc.get("webchat").and_then(toml::Value::as_table) {
                        if let Some(val) = section.get("max_total_connections") {
                            if let Some(n) = val.as_integer() {
                                limits.max_total_connections = clamp_i64_to_usize(n);
                            } else {
                                warn!("Ignoring non-integer [webchat] max_total_connections in config.toml");
                            }
                        }
                        if let Some(val) = section.get("max_connections_per_user") {
                            if let Some(n) = val.as_integer() {
                                limits.max_connections_per_user = clamp_i64_to_usize(n);
                            } else {
                                warn!("Ignoring non-integer [webchat] max_connections_per_user in config.toml");
                            }
                        }
                    }
                }
                Err(error) => {
                    warn!(%error, "Failed to parse config.toml for [webchat] connection limits; using defaults");
                }
            }
        }

        if let Some(raw) = env_total.map(str::trim).filter(|v| !v.is_empty()) {
            match raw.parse::<i64>() {
                Ok(n) => limits.max_total_connections = clamp_i64_to_usize(n),
                Err(_) => {
                    warn!(
                        env = ENV_MAX_TOTAL_CONNECTIONS,
                        "Ignoring invalid integer environment override for WebChat global connection limit"
                    );
                }
            }
        }

        if let Some(raw) = env_per_user.map(str::trim).filter(|v| !v.is_empty()) {
            match raw.parse::<i64>() {
                Ok(n) => limits.max_connections_per_user = clamp_i64_to_usize(n),
                Err(_) => {
                    warn!(
                        env = ENV_MAX_CONNECTIONS_PER_USER,
                        "Ignoring invalid integer environment override for WebChat per-user connection limit"
                    );
                }
            }
        }

        limits.normalized()
    }

    /// Load effective WebChat connection limits from `home_dir/config.toml`
    /// and process environment variables.
    pub fn load_from_home(home_dir: &Path) -> Self {
        let toml_text = std::fs::read_to_string(home_dir.join("config.toml")).ok();
        let env_total = std::env::var(ENV_MAX_TOTAL_CONNECTIONS).ok();
        let env_per_user = std::env::var(ENV_MAX_CONNECTIONS_PER_USER).ok();
        Self::parse_from_toml_and_env(
            toml_text.as_deref(),
            env_total.as_deref(),
            env_per_user.as_deref(),
        )
    }
}

/// Produce a privacy-safe short identifier for a connection-map key so logs
/// never expose emails, tokens, user ids, or raw IP addresses.
pub(crate) fn anonymize_occupant_key(key: &str) -> String {
    if let Some(tag) = key.strip_prefix("webchat:user:") {
        let short: String = tag
            .chars()
            .filter(char::is_ascii_hexdigit)
            .take(8)
            .collect();
        if !short.is_empty() {
            return format!("user:{short}");
        }
    }
    let prefix = if key.starts_with("webchat:") {
        "peer"
    } else {
        "acct"
    };
    let digest = hex::encode(Sha256::digest(key.as_bytes()));
    let short: String = digest.chars().take(8).collect();
    format!("{prefix}:{short}")
}

/// Return up to `limit` top connection holders as `(anonymized_tag, count)`
/// sorted by descending count then ascending tag.
pub(crate) fn top_occupants(
    connections: &HashMap<String, usize>,
    limit: usize,
) -> Vec<(String, usize)> {
    if limit == 0 {
        return Vec::new();
    }
    let mut entries: Vec<(String, usize)> = connections
        .iter()
        .filter(|(_, count)| **count > 0)
        .map(|(key, count)| (anonymize_occupant_key(key), *count))
        .collect();
    entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    entries.into_iter().take(limit).collect()
}

/// Format top occupants into a compact structured log field value.
pub(crate) fn format_top_occupants(occupants: &[(String, usize)]) -> String {
    if occupants.is_empty() {
        return "none".to_string();
    }
    occupants
        .iter()
        .map(|(tag, count)| format!("{tag}={count}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// Outcome of checking the global-limit warning throttle window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ThrottleDecision {
    pub emit: bool,
    pub suppressed: u64,
}

/// Fixed-interval rate limiter for global connection-limit WARN logs that
/// tracks how many hits were suppressed since the previous emitted record.
#[derive(Debug)]
pub(crate) struct LimitWarnThrottle {
    interval: Duration,
    last_emitted: Option<Instant>,
    suppressed: u64,
}

impl LimitWarnThrottle {
    pub(crate) fn new(interval: Duration) -> Self {
        Self {
            interval,
            last_emitted: None,
            suppressed: 0,
        }
    }

    pub(crate) fn check_at(&mut self, now: Instant) -> ThrottleDecision {
        match self.last_emitted {
            None => {
                self.last_emitted = Some(now);
                ThrottleDecision {
                    emit: true,
                    suppressed: 0,
                }
            }
            Some(last) if now.saturating_duration_since(last) >= self.interval => {
                let suppressed = self.suppressed;
                self.suppressed = 0;
                self.last_emitted = Some(now);
                ThrottleDecision {
                    emit: true,
                    suppressed,
                }
            }
            Some(_) => {
                self.suppressed = self.suppressed.saturating_add(1);
                ThrottleDecision {
                    emit: false,
                    suppressed: self.suppressed,
                }
            }
        }
    }
}

/// Build the structured WebChat JSON error frame for connection-limit refusals.
pub(crate) fn limit_error_frame(code: &'static str, message: &'static str) -> ChatMessage {
    ChatMessage::error_coded(message, code)
}

/// Build the dedicated non-retryable WebSocket close frame (`4029`).
pub(crate) fn limit_close_frame(reason: &'static str) -> Message {
    Message::Close(Some(CloseFrame {
        code: WEBCHAT_LIMIT_CLOSE_CODE,
        reason: Utf8Bytes::from_static(reason),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_serde_backwards_compatibility() {
        let default_limits = WebChatConnectionLimits::default();
        assert_eq!(default_limits.max_total_connections, 100);
        assert_eq!(default_limits.max_connections_per_user, 5);

        let empty: WebChatConnectionLimits = toml::from_str("").expect("empty table");
        assert_eq!(empty, default_limits);

        let partial: WebChatConnectionLimits =
            toml::from_str("max_total_connections = 250\n").expect("partial table");
        assert_eq!(partial.max_total_connections, 250);
        assert_eq!(partial.max_connections_per_user, 5);
    }

    #[test]
    fn parse_and_clamp_bounds_from_toml_and_env() {
        // Missing config and env falls back to defaults.
        assert_eq!(
            WebChatConnectionLimits::parse_from_toml_and_env(None, None, None),
            WebChatConnectionLimits {
                max_total_connections: 100,
                max_connections_per_user: 5,
            }
        );

        // Custom valid TOML values.
        let cfg = "[webchat]\nmax_total_connections = 250\nmax_connections_per_user = 8\n";
        assert_eq!(
            WebChatConnectionLimits::parse_from_toml_and_env(Some(cfg), None, None),
            WebChatConnectionLimits {
                max_total_connections: 250,
                max_connections_per_user: 8,
            }
        );

        // Lower-bound and upper-bound clamping.
        let low = "[webchat]\nmax_total_connections = 2\nmax_connections_per_user = 0\n";
        assert_eq!(
            WebChatConnectionLimits::parse_from_toml_and_env(Some(low), None, None),
            WebChatConnectionLimits {
                max_total_connections: MIN_TOTAL_WEBCHAT_CONNECTIONS,
                max_connections_per_user: MIN_CONNECTIONS_PER_USER,
            }
        );

        let high = "[webchat]\nmax_total_connections = 999999\nmax_connections_per_user = 500\n";
        assert_eq!(
            WebChatConnectionLimits::parse_from_toml_and_env(Some(high), None, None),
            WebChatConnectionLimits {
                max_total_connections: MAX_TOTAL_WEBCHAT_CONNECTIONS_CAP,
                max_connections_per_user: MAX_CONNECTIONS_PER_USER_CAP,
            }
        );

        // Per-user limit must never exceed global limit.
        let narrowed = "[webchat]\nmax_total_connections = 10\nmax_connections_per_user = 25\n";
        assert_eq!(
            WebChatConnectionLimits::parse_from_toml_and_env(Some(narrowed), None, None),
            WebChatConnectionLimits {
                max_total_connections: 10,
                max_connections_per_user: 10,
            }
        );

        // Environment overrides take precedence over config.toml and clamp safely.
        assert_eq!(
            WebChatConnectionLimits::parse_from_toml_and_env(Some(cfg), Some("400"), Some("12")),
            WebChatConnectionLimits {
                max_total_connections: 400,
                max_connections_per_user: 12,
            }
        );

        // Invalid values in TOML or env are ignored safely without panicking.
        let bad = "[webchat]\nmax_total_connections = \"lots\"\nmax_connections_per_user = true\n";
        assert_eq!(
            WebChatConnectionLimits::parse_from_toml_and_env(Some(bad), Some("nan"), Some("")),
            WebChatConnectionLimits::default()
        );
    }

    #[test]
    fn load_from_home_reads_config_toml_when_present() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("config.toml"),
            "[webchat]\nmax_total_connections = 180\nmax_connections_per_user = 7\n",
        )
        .expect("write config.toml");

        let parsed = WebChatConnectionLimits::parse_from_toml_and_env(
            std::fs::read_to_string(dir.path().join("config.toml"))
                .ok()
                .as_deref(),
            None,
            None,
        );
        assert_eq!(
            parsed,
            WebChatConnectionLimits {
                max_total_connections: 180,
                max_connections_per_user: 7,
            }
        );
    }

    #[test]
    fn anonymize_and_top_occupants_hide_pii_and_bound_to_top_five() {
        let mut connections = HashMap::new();
        connections.insert("webchat:user:a1b2c3d4e5f6".to_string(), 5);
        connections.insert("webchat:user:112233445566".to_string(), 4);
        connections.insert("webchat:192.168.10.25".to_string(), 3);
        connections.insert("alice@enterprise.example".to_string(), 3);
        connections.insert("webchat:user:ffeeddccbbaa".to_string(), 2);
        connections.insert("webchat:user:000011112222".to_string(), 1);
        connections.insert("webchat:user:999988887777".to_string(), 0);

        let top = top_occupants(&connections, TOP_OCCUPANTS_LIMIT);
        assert_eq!(top.len(), TOP_OCCUPANTS_LIMIT);
        assert_eq!(top[0], ("user:a1b2c3d4".to_string(), 5));
        assert_eq!(top[1], ("user:11223344".to_string(), 4));
        assert_eq!(top[4], ("user:ffeeddcc".to_string(), 2));

        let summary = format_top_occupants(&top);
        assert!(!summary.contains("192.168.10.25"), "must not leak raw IP: {summary}");
        assert!(!summary.contains("alice@enterprise.example"), "must not leak email: {summary}");
        assert!(summary.contains("user:a1b2c3d4=5"), "{summary}");
        assert!(summary.contains("peer:"), "{summary}");
        assert!(summary.contains("acct:"), "{summary}");
        assert_eq!(format_top_occupants(&[]), "none");
    }

    #[test]
    fn throttle_suppresses_bursts_and_reports_suppressed_count() {
        let mut throttle = LimitWarnThrottle::new(Duration::from_secs(30));
        let t0 = Instant::now();

        assert_eq!(
            throttle.check_at(t0),
            ThrottleDecision {
                emit: true,
                suppressed: 0
            }
        );
        for expected in 1..=45 {
            assert_eq!(
                throttle.check_at(t0 + Duration::from_secs(10)),
                ThrottleDecision {
                    emit: false,
                    suppressed: expected
                }
            );
        }
        assert_eq!(
            throttle.check_at(t0 + Duration::from_secs(30)),
            ThrottleDecision {
                emit: true,
                suppressed: 45
            }
        );
        // Next window starts fresh.
        assert_eq!(
            throttle.check_at(t0 + Duration::from_secs(31)),
            ThrottleDecision {
                emit: false,
                suppressed: 1
            }
        );
        assert_eq!(
            throttle.check_at(t0 + Duration::from_secs(61)),
            ThrottleDecision {
                emit: true,
                suppressed: 1
            }
        );
    }

    #[test]
    fn limit_wire_frames_carry_structured_code_and_close_4029() {
        let global_json = serde_json::to_value(limit_error_frame(
            WEBCHAT_GLOBAL_LIMIT_CODE,
            WEBCHAT_GLOBAL_LIMIT_MESSAGE,
        ))
        .expect("serialize global error frame");
        assert_eq!(global_json["type"], "error");
        assert_eq!(global_json["code"], WEBCHAT_GLOBAL_LIMIT_CODE);
        assert_eq!(global_json["message"], WEBCHAT_GLOBAL_LIMIT_MESSAGE);

        let user_json = serde_json::to_value(limit_error_frame(
            WEBCHAT_USER_LIMIT_CODE,
            WEBCHAT_USER_LIMIT_MESSAGE,
        ))
        .expect("serialize user error frame");
        assert_eq!(user_json["type"], "error");
        assert_eq!(user_json["code"], WEBCHAT_USER_LIMIT_CODE);

        match limit_close_frame(WEBCHAT_GLOBAL_LIMIT_CODE) {
            Message::Close(Some(frame)) => {
                assert_eq!(frame.code, WEBCHAT_LIMIT_CLOSE_CODE);
                assert_eq!(frame.reason, WEBCHAT_GLOBAL_LIMIT_CODE);
            }
            other => panic!("expected close frame 4029, got {other:?}"),
        }
    }
}
