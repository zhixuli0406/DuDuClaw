//! `[cron]` configuration for RM-256 persistent cron queueing and concurrency.
//!
//! Resolution precedence:
//! `DUDUCLAW_CRON_*` environment variables > `config.toml [cron]` > safe defaults.
//! Every resolved numeric field is clamped to its safe operating range.

use std::path::Path;

use serde::{Deserialize, Serialize};
use tracing::warn;

/// Default maximum number of concurrently executing cron tasks.
pub const DEFAULT_MAX_CONCURRENT: usize = 4;
/// Minimum allowed concurrent cron tasks.
pub const MIN_MAX_CONCURRENT: usize = 1;
/// Maximum allowed concurrent cron tasks.
pub const MAX_MAX_CONCURRENT: usize = 64;

/// Default maximum time a queued cron run may wait before timing out (30 min).
pub const DEFAULT_MAX_QUEUE_WAIT_SECS: u64 = 1800;
/// Minimum allowed queue wait deadline (1 min).
pub const MIN_MAX_QUEUE_WAIT_SECS: u64 = 60;
/// Maximum allowed queue wait deadline (24 hours).
pub const MAX_MAX_QUEUE_WAIT_SECS: u64 = 86_400;

/// Default maximum number of pending `queued` rows in `cron_run_queue`.
pub const DEFAULT_MAX_QUEUE_DEPTH: usize = 200;
/// Minimum allowed queue depth cap.
pub const MIN_MAX_QUEUE_DEPTH: usize = 10;
/// Maximum allowed queue depth cap.
pub const MAX_MAX_QUEUE_DEPTH: usize = 2000;

/// Default interactive priority switch (enabled).
pub const DEFAULT_INTERACTIVE_PRIORITY: bool = true;

/// Default cron concurrency allowed while interactive human turns are active.
pub const DEFAULT_INTERACTIVE_CRON_CONCURRENCY: usize = 0;

/// Default anti-starvation ceiling for deferring a queued cron run (5 min).
pub const DEFAULT_MAX_DEFER_SECS: u64 = 300;
/// Minimum allowed anti-starvation deferral ceiling (30 s).
pub const MIN_MAX_DEFER_SECS: u64 = 30;
/// Maximum allowed anti-starvation deferral ceiling (1 hour).
pub const MAX_MAX_DEFER_SECS: u64 = 3600;

/// Default cooldown after the last interactive human turn ends before resuming
/// full background cron dispatch (5 s).
pub const DEFAULT_INTERACTIVE_COOLDOWN_SECS: u64 = 5;
/// Maximum allowed interactive cooldown (60 s).
pub const MAX_INTERACTIVE_COOLDOWN_SECS: u64 = 60;

pub const ENV_CRON_MAX_CONCURRENT: &str = "DUDUCLAW_CRON_MAX_CONCURRENT";
pub const ENV_CRON_MAX_QUEUE_WAIT_SECS: &str = "DUDUCLAW_CRON_MAX_QUEUE_WAIT_SECS";
pub const ENV_CRON_MAX_QUEUE_DEPTH: &str = "DUDUCLAW_CRON_MAX_QUEUE_DEPTH";
pub const ENV_CRON_INTERACTIVE_PRIORITY: &str = "DUDUCLAW_CRON_INTERACTIVE_PRIORITY";
pub const ENV_CRON_INTERACTIVE_CONCURRENCY: &str = "DUDUCLAW_CRON_INTERACTIVE_CONCURRENCY";
pub const ENV_CRON_MAX_DEFER_SECS: &str = "DUDUCLAW_CRON_MAX_DEFER_SECS";
pub const ENV_CRON_INTERACTIVE_COOLDOWN_SECS: &str = "DUDUCLAW_CRON_INTERACTIVE_COOLDOWN_SECS";

/// Resolved `[cron]` scheduler and persistent queue settings.
///
/// Uses `#[serde(default)]` so legacy `config.toml` files without a `[cron]`
/// section or with only a subset of keys remain 100% compatible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CronConfig {
    pub max_concurrent: usize,
    pub max_queue_wait_secs: u64,
    pub max_queue_depth: usize,
    pub interactive_priority: bool,
    pub interactive_cron_concurrency: usize,
    pub max_defer_secs: u64,
    pub interactive_cooldown_secs: u64,
}

impl Default for CronConfig {
    fn default() -> Self {
        Self {
            max_concurrent: DEFAULT_MAX_CONCURRENT,
            max_queue_wait_secs: DEFAULT_MAX_QUEUE_WAIT_SECS,
            max_queue_depth: DEFAULT_MAX_QUEUE_DEPTH,
            interactive_priority: DEFAULT_INTERACTIVE_PRIORITY,
            interactive_cron_concurrency: DEFAULT_INTERACTIVE_CRON_CONCURRENCY,
            max_defer_secs: DEFAULT_MAX_DEFER_SECS,
            interactive_cooldown_secs: DEFAULT_INTERACTIVE_COOLDOWN_SECS,
        }
    }
}

impl CronConfig {
    /// Load `[cron]` from `<home>/config.toml`, apply `DUDUCLAW_CRON_*`
    /// environment overrides, and clamp every field into its safe range.
    ///
    /// Missing or malformed `config.toml` falls back to safe defaults (with
    /// env overrides still respected).
    pub fn from_home(home_dir: &Path) -> Self {
        let path = home_dir.join("config.toml");
        let content = std::fs::read_to_string(&path).unwrap_or_default();
        Self::from_toml_str(&content)
    }

    /// Parse a full `config.toml` body, apply process environment overrides,
    /// and clamp all fields.
    pub fn from_toml_str(content: &str) -> Self {
        Self::from_toml_str_with_env(content, |key| std::env::var(key).ok())
    }

    /// Parse a full `config.toml` body with an injected environment lookup
    /// closure (used by deterministic unit tests without mutating process env).
    pub fn from_toml_str_with_env<F>(content: &str, env_lookup: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let mut cfg = Self::parse_toml_section(content);
        cfg.apply_env_overrides(&env_lookup);
        cfg.clamped()
    }

    /// Return a copy with every field clamped to its documented safety bounds,
    /// including cross-field invariants:
    /// - `interactive_cron_concurrency <= max_concurrent`
    /// - `max_defer_secs <= max_queue_wait_secs`
    pub fn clamped(mut self) -> Self {
        self.max_concurrent = self
            .max_concurrent
            .clamp(MIN_MAX_CONCURRENT, MAX_MAX_CONCURRENT);
        self.max_queue_wait_secs = self
            .max_queue_wait_secs
            .clamp(MIN_MAX_QUEUE_WAIT_SECS, MAX_MAX_QUEUE_WAIT_SECS);
        self.max_queue_depth = self
            .max_queue_depth
            .clamp(MIN_MAX_QUEUE_DEPTH, MAX_MAX_QUEUE_DEPTH);
        self.interactive_cron_concurrency =
            self.interactive_cron_concurrency.min(self.max_concurrent);
        self.max_defer_secs = self
            .max_defer_secs
            .clamp(MIN_MAX_DEFER_SECS, MAX_MAX_DEFER_SECS)
            .min(self.max_queue_wait_secs);
        self.interactive_cooldown_secs = self
            .interactive_cooldown_secs
            .min(MAX_INTERACTIVE_COOLDOWN_SECS);
        self
    }

    fn parse_toml_section(content: &str) -> Self {
        if content.trim().is_empty() {
            return Self::default();
        }
        let table = match content.parse::<toml::Table>() {
            Ok(table) => table,
            Err(err) => {
                warn!("malformed config.toml while loading [cron], using defaults: {err}");
                return Self::default();
            }
        };
        let Some(section) = table.get("cron").and_then(|v| v.as_table()) else {
            return Self::default();
        };

        let mut cfg = Self::default();
        if let Some(val) = section
            .get("max_concurrent")
            .or_else(|| section.get("max_concurrent_cron"))
        {
            match parse_toml_usize(val) {
                Some(n) => cfg.max_concurrent = n,
                None => warn!("invalid [cron].max_concurrent value, using default"),
            }
        }
        if let Some(val) = section.get("max_queue_wait_secs") {
            match parse_toml_u64(val) {
                Some(n) => cfg.max_queue_wait_secs = n,
                None => warn!("invalid [cron].max_queue_wait_secs value, using default"),
            }
        }
        if let Some(val) = section.get("max_queue_depth") {
            match parse_toml_usize(val) {
                Some(n) => cfg.max_queue_depth = n,
                None => warn!("invalid [cron].max_queue_depth value, using default"),
            }
        }
        if let Some(val) = section.get("interactive_priority") {
            match val.as_bool() {
                Some(b) => cfg.interactive_priority = b,
                None => warn!("invalid [cron].interactive_priority value, using default"),
            }
        }
        if let Some(val) = section.get("interactive_cron_concurrency") {
            match parse_toml_usize(val) {
                Some(n) => cfg.interactive_cron_concurrency = n,
                None => warn!("invalid [cron].interactive_cron_concurrency value, using default"),
            }
        }
        if let Some(val) = section.get("max_defer_secs") {
            match parse_toml_u64(val) {
                Some(n) => cfg.max_defer_secs = n,
                None => warn!("invalid [cron].max_defer_secs value, using default"),
            }
        }
        if let Some(val) = section.get("interactive_cooldown_secs") {
            match parse_toml_u64(val) {
                Some(n) => cfg.interactive_cooldown_secs = n,
                None => warn!("invalid [cron].interactive_cooldown_secs value, using default"),
            }
        }
        cfg
    }

    fn apply_env_overrides<F>(&mut self, env_lookup: &F)
    where
        F: Fn(&str) -> Option<String>,
    {
        if let Some(raw) = env_lookup(ENV_CRON_MAX_CONCURRENT) {
            match parse_env_usize(&raw) {
                Some(n) => self.max_concurrent = n,
                None => warn!(env = ENV_CRON_MAX_CONCURRENT, "ignoring invalid integer env override"),
            }
        }
        if let Some(raw) = env_lookup(ENV_CRON_MAX_QUEUE_WAIT_SECS) {
            match parse_env_u64(&raw) {
                Some(n) => self.max_queue_wait_secs = n,
                None => warn!(env = ENV_CRON_MAX_QUEUE_WAIT_SECS, "ignoring invalid integer env override"),
            }
        }
        if let Some(raw) = env_lookup(ENV_CRON_MAX_QUEUE_DEPTH) {
            match parse_env_usize(&raw) {
                Some(n) => self.max_queue_depth = n,
                None => warn!(env = ENV_CRON_MAX_QUEUE_DEPTH, "ignoring invalid integer env override"),
            }
        }
        if let Some(raw) = env_lookup(ENV_CRON_INTERACTIVE_PRIORITY) {
            match parse_env_bool(&raw) {
                Some(b) => self.interactive_priority = b,
                None => warn!(env = ENV_CRON_INTERACTIVE_PRIORITY, "ignoring invalid bool env override"),
            }
        }
        if let Some(raw) = env_lookup(ENV_CRON_INTERACTIVE_CONCURRENCY) {
            match parse_env_usize(&raw) {
                Some(n) => self.interactive_cron_concurrency = n,
                None => warn!(env = ENV_CRON_INTERACTIVE_CONCURRENCY, "ignoring invalid integer env override"),
            }
        }
        if let Some(raw) = env_lookup(ENV_CRON_MAX_DEFER_SECS) {
            match parse_env_u64(&raw) {
                Some(n) => self.max_defer_secs = n,
                None => warn!(env = ENV_CRON_MAX_DEFER_SECS, "ignoring invalid integer env override"),
            }
        }
        if let Some(raw) = env_lookup(ENV_CRON_INTERACTIVE_COOLDOWN_SECS) {
            match parse_env_u64(&raw) {
                Some(n) => self.interactive_cooldown_secs = n,
                None => warn!(env = ENV_CRON_INTERACTIVE_COOLDOWN_SECS, "ignoring invalid integer env override"),
            }
        }
    }
}

fn parse_toml_u64(val: &toml::Value) -> Option<u64> {
    val.as_integer().map(|n| if n <= 0 { 0 } else { n as u64 })
}

fn parse_toml_usize(val: &toml::Value) -> Option<usize> {
    parse_toml_u64(val).map(|n| usize::try_from(n).unwrap_or(usize::MAX))
}

fn parse_env_u64(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(signed) = trimmed.parse::<i64>() {
        return Some(if signed <= 0 { 0 } else { signed as u64 });
    }
    trimmed.parse::<u64>().ok()
}

fn parse_env_usize(raw: &str) -> Option<usize> {
    parse_env_u64(raw).map(|n| usize::try_from(n).unwrap_or(usize::MAX))
}

fn parse_env_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn parse_with_env(toml_str: &str, vars: &[(&str, &str)]) -> CronConfig {
        let map: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        CronConfig::from_toml_str_with_env(toml_str, |k| map.get(k).cloned())
    }

    #[test]
    fn absent_or_empty_config_returns_defaults() {
        assert_eq!(parse_with_env("", &[]), CronConfig::default());
        assert_eq!(
            parse_with_env("[general]\nlog_level = \"info\"\n", &[]),
            CronConfig::default()
        );
        let d = CronConfig::default();
        assert_eq!(d.max_concurrent, 4);
        assert_eq!(d.max_queue_wait_secs, 1800);
        assert_eq!(d.max_queue_depth, 200);
        assert!(d.interactive_priority);
        assert_eq!(d.interactive_cron_concurrency, 0);
        assert_eq!(d.max_defer_secs, 300);
        assert_eq!(d.interactive_cooldown_secs, 5);
    }

    #[test]
    fn serde_default_deserializes_partial_and_empty_tables() {
        let empty: CronConfig = toml::from_str("").unwrap();
        assert_eq!(empty, CronConfig::default());

        let partial: CronConfig = toml::from_str("max_concurrent = 12\ninteractive_priority = false\n").unwrap();
        assert_eq!(partial.max_concurrent, 12);
        assert!(!partial.interactive_priority);
        assert_eq!(partial.max_queue_wait_secs, DEFAULT_MAX_QUEUE_WAIT_SECS);
        assert_eq!(partial.max_defer_secs, DEFAULT_MAX_DEFER_SECS);
    }

    #[test]
    fn toml_values_are_clamped_to_safety_bounds() {
        let low = parse_with_env(
            r#"
[cron]
max_concurrent = 0
max_queue_wait_secs = 5
max_queue_depth = 1
interactive_priority = false
interactive_cron_concurrency = 10
max_defer_secs = 1
interactive_cooldown_secs = 0
"#,
            &[],
        );
        assert_eq!(low.max_concurrent, 1);
        assert_eq!(low.max_queue_wait_secs, 60);
        assert_eq!(low.max_queue_depth, 10);
        assert!(!low.interactive_priority);
        // Clamped to max_concurrent (1)
        assert_eq!(low.interactive_cron_concurrency, 1);
        assert_eq!(low.max_defer_secs, 30);
        assert_eq!(low.interactive_cooldown_secs, 0);

        let high = parse_with_env(
            r#"
[cron]
max_concurrent = 999
max_queue_wait_secs = 999999
max_queue_depth = 99999
interactive_cron_concurrency = 500
max_defer_secs = 99999
interactive_cooldown_secs = 999
"#,
            &[],
        );
        assert_eq!(high.max_concurrent, 64);
        assert_eq!(high.max_queue_wait_secs, 86_400);
        assert_eq!(high.max_queue_depth, 2000);
        assert_eq!(high.interactive_cron_concurrency, 64);
        assert_eq!(high.max_defer_secs, 3600);
        assert_eq!(high.interactive_cooldown_secs, 60);
    }

    #[test]
    fn max_defer_secs_is_capped_by_max_queue_wait_secs() {
        let cfg = parse_with_env(
            r#"
[cron]
max_queue_wait_secs = 120
max_defer_secs = 600
"#,
            &[],
        );
        assert_eq!(cfg.max_queue_wait_secs, 120);
        assert_eq!(cfg.max_defer_secs, 120);
    }

    #[test]
    fn env_overrides_take_precedence_over_toml_and_clamp() {
        let toml_body = r#"
[cron]
max_concurrent = 8
max_queue_wait_secs = 900
max_queue_depth = 100
interactive_priority = true
interactive_cron_concurrency = 2
max_defer_secs = 240
interactive_cooldown_secs = 10
"#;
        let cfg = parse_with_env(
            toml_body,
            &[
                (ENV_CRON_MAX_CONCURRENT, "16"),
                (ENV_CRON_MAX_QUEUE_WAIT_SECS, "180"),
                (ENV_CRON_MAX_QUEUE_DEPTH, "500"),
                (ENV_CRON_INTERACTIVE_PRIORITY, "false"),
                (ENV_CRON_INTERACTIVE_CONCURRENCY, "20"),
                (ENV_CRON_MAX_DEFER_SECS, "300"),
                (ENV_CRON_INTERACTIVE_COOLDOWN_SECS, "90"),
            ],
        );
        assert_eq!(cfg.max_concurrent, 16);
        assert_eq!(cfg.max_queue_wait_secs, 180);
        assert_eq!(cfg.max_queue_depth, 500);
        assert!(!cfg.interactive_priority);
        // 20 clamped down to max_concurrent (16)
        assert_eq!(cfg.interactive_cron_concurrency, 16);
        // 300 clamped down to max_queue_wait_secs (180)
        assert_eq!(cfg.max_defer_secs, 180);
        // 90 clamped down to 60
        assert_eq!(cfg.interactive_cooldown_secs, 60);
    }

    #[test]
    fn invalid_env_and_toml_fields_fall_back_safely_without_clobbering_siblings() {
        let toml_body = r#"
[cron]
max_concurrent = "not_a_number"
max_queue_depth = 42
max_defer_secs = -50
"#;
        let cfg = parse_with_env(
            toml_body,
            &[
                (ENV_CRON_MAX_CONCURRENT, "bogus"),
                (ENV_CRON_INTERACTIVE_PRIORITY, "maybe"),
            ],
        );
        assert_eq!(cfg.max_concurrent, DEFAULT_MAX_CONCURRENT);
        assert_eq!(cfg.max_queue_depth, 42);
        // Negative integer clamps to MIN_MAX_DEFER_SECS (30)
        assert_eq!(cfg.max_defer_secs, 30);
        assert!(cfg.interactive_priority);
    }

    #[test]
    fn malformed_toml_still_allows_env_overrides() {
        let cfg = parse_with_env(
            "this is not = valid [toml",
            &[(ENV_CRON_MAX_CONCURRENT, "10")],
        );
        assert_eq!(cfg.max_concurrent, 10);
        assert_eq!(cfg.max_queue_wait_secs, DEFAULT_MAX_QUEUE_WAIT_SECS);
    }
}
