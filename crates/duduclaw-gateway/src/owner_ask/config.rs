//! Asking grants no authority. Only timeout continuation is a widening policy.
use std::path::Path;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TimeoutAction { Default, Pause }

#[derive(Debug, Clone)]
pub(crate) struct Config {
    pub enabled: bool,
    pub default_wait_mins: u64,
    pub min_wait_mins: u64,
    pub max_wait_mins: u64,
    pub presence_window_mins: u64,
    pub timeout_action: TimeoutAction,
}

fn read(path: &Path) -> Option<toml::Value> {
    std::fs::read_to_string(path).ok().and_then(|raw| toml::from_str(&raw).ok())
}

impl Config {
    pub fn load(home: &Path, agent: &str) -> Self {
        let global = read(&home.join("config.toml"));
        let section = global.as_ref().and_then(|v| v.get("owner_ask"));
        let field = |name: &str| section.and_then(|v| v.get(name));
        let number = |name: &str, fallback| field(name).and_then(toml::Value::as_integer)
            .filter(|n| *n > 0).map(|n| n as u64).unwrap_or(fallback);
        let mut min = number("min_wait_mins", 5);
        let mut max = number("max_wait_mins", 1440);
        if min > max { min = 5; max = 1440; }
        // A valid file with an absent key uses the documented default. An
        // unreadable file, malformed section or invalid action never resumes.
        let mut action = match (global.as_ref(), section, field("timeout_action")) {
            (None, _, _) => TimeoutAction::Pause,
            (_, Some(s), _) if !s.is_table() => TimeoutAction::Pause,
            (_, _, None) => TimeoutAction::Default,
            (_, _, Some(v)) if v.as_str() == Some("default") => TimeoutAction::Default,
            _ => TimeoutAction::Pause,
        };
        if duduclaw_core::is_valid_agent_id(agent) {
            let local = read(&home.join("agents").join(agent).join("agent.toml"));
            // Inheritance requires a readable, valid config. Losing a local
            // restriction must never restore the global automatic default.
            let local_section = local.as_ref().and_then(|v| v.get("owner_ask"));
            let local_action = local_section.and_then(|v| v.get("timeout_action"));
            match (local.as_ref(), local_section, local_action) {
                (None, _, _) => action = TimeoutAction::Pause,
                (_, Some(s), _) if !s.is_table() => action = TimeoutAction::Pause,
                (_, _, None) => {},
                (_, _, Some(v)) if v.as_str() == Some("default") => {},
                _ => action = TimeoutAction::Pause,
            }
        } else { action = TimeoutAction::Pause; }
        Self {
            enabled: field("enabled").and_then(toml::Value::as_bool).unwrap_or(true),
            default_wait_mins: number("default_wait_mins", 30),
            min_wait_mins: min, max_wait_mins: max,
            presence_window_mins: number("presence_window_mins", 30),
            timeout_action: action,
        }
    }

    pub fn expires_at(&self, wait: Option<u64>, now: DateTime<Utc>, deadline: Option<DateTime<Utc>>)
        -> Result<DateTime<Utc>, String> {
        let mins = wait.unwrap_or(self.default_wait_mins).clamp(self.min_wait_mins, self.max_wait_mins);
        let expires = i64::try_from(mins).ok().and_then(chrono::Duration::try_minutes)
            .and_then(|d| now.checked_add_signed(d)).ok_or("invalid owner ask wait")?;
        let expires = deadline.map_or(expires, |d| expires.min(d));
        if expires <= now { return Err("owner ask deadline has passed".into()); }
        Ok(expires)
    }
}
