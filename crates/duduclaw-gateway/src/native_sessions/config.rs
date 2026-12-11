use std::path::Path;

use duduclaw_core::types::{CapabilitiesConfig, RuntimeSection, RuntimeType, SandboxLevel};
use serde::{Deserialize, Serialize};

use super::{MismatchReason, NativeResumeStats};

#[derive(Default, Deserialize)]
#[serde(default)]
struct ResumeAgentConfig {
    runtime: RuntimeSection,
    capabilities: CapabilitiesConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeSessionsConfig {
    pub enabled: bool,
    pub idle_days: u8,
}

impl Default for NativeSessionsConfig {
    fn default() -> Self { Self { enabled: true, idle_days: 14 } }
}

impl NativeSessionsConfig {
    /// Absent section is the default; unreadable/malformed input disables resume.
    pub fn load(home: &Path) -> Self {
        Self::from_text(std::fs::read_to_string(home.join("config.toml")).ok().as_deref())
    }

    pub fn from_text(text: Option<&str>) -> Self {
        let Some(table) = text.and_then(|s| s.parse::<toml::Table>().ok()) else {
            return Self { enabled: false, ..Self::default() };
        };
        let Some(section) = table.get("native_sessions") else { return Self::default(); };
        let Some(section) = section.as_table() else {
            return Self { enabled: false, ..Self::default() };
        };
        Self {
            enabled: section.get("enabled").map(|v| v.as_bool().unwrap_or(false)).unwrap_or(true),
            idle_days: section.get("idle_days").and_then(toml::Value::as_integer)
                .unwrap_or(14).clamp(1, 90) as u8,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct NativeResumeStatus {
    pub enabled: bool,
    pub supported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsupported_reason: Option<MismatchReason>,
    pub last_7d: NativeResumeStats,
}

/// D4: Full host access cannot opt in. The spawn-time guard must still check
/// the actual sandbox (including per-turn overrides) in the runtime adapter.
pub fn support(runtime: Option<RuntimeType>, sandbox: SandboxLevel) -> Result<(), MismatchReason> {
    if !matches!(runtime, Some(RuntimeType::Codex | RuntimeType::Grok)) {
        return Err(MismatchReason::UnsupportedRuntime);
    }
    if sandbox == SandboxLevel::FullAccess { return Err(MismatchReason::Unguarded); }
    Ok(())
}

pub fn status(home: &Path, agent_dir: &Path) -> NativeResumeStatus {
    // Read the effective artifact, never a stale registry copy. A parse/read
    // failure must not retain a previously enabled switch.
    let cfg = duduclaw_core::agent_toml::read_effective_text(agent_dir).ok()
        .and_then(|s| toml::from_str::<ResumeAgentConfig>(&s).ok());
    let supported = cfg.as_ref().map(|c| support(
        c.runtime.provider.as_deref().map(RuntimeType::parse).unwrap_or(Some(RuntimeType::default())),
        c.capabilities.sandbox_level(),
    )).unwrap_or(Err(MismatchReason::Disabled));
    NativeResumeStatus {
        enabled: cfg.as_ref().is_some_and(|c| c.runtime.native_resume)
            && NativeSessionsConfig::load(home).enabled && supported.is_ok(),
        supported: supported.is_ok(),
        unsupported_reason: supported.err(),
        last_7d: super::store::NativeSessionStore::open(home)
            .and_then(|store| agent_dir.file_name().and_then(|v| v.to_str())
                .ok_or_else(|| "invalid agent identity".to_string()).and_then(|id| store.resume_stats(id)))
            .unwrap_or_default(),
    }
}

/// Validate the final artifact inside the shared commit lock. Unsupported
/// runtimes retain the preference but ignore it with an explicit status reason.
pub fn validate_agent(table: &toml::Table) -> Result<(), String> {
    let Some(raw) = table.get("runtime").and_then(|r| r.get("native_resume")) else { return Ok(()); };
    let enabled = raw.as_bool().ok_or("runtime.native_resume must be a boolean")?;
    if !enabled { return Ok(()); }
    let cfg: ResumeAgentConfig = table.clone().try_into().map_err(|e| format!("invalid agent.toml: {e}"))?;
    let runtime = cfg.runtime.provider.as_deref().map(RuntimeType::parse).unwrap_or(Some(RuntimeType::default()));
    if support(runtime, cfg.capabilities.sandbox_level()) == Err(MismatchReason::Unguarded) {
        return Err("Native conversation resume requires a sandbox; full-access employees cannot enable it".into());
    }
    Ok(())
}

pub fn validate_global(table: &toml::Table) -> Result<(), String> {
    let Some(section) = table.get("native_sessions") else { return Ok(()); };
    let section = section.as_table().ok_or("native_sessions must be a table")?;
    if section.get("enabled").is_some_and(|v| v.as_bool().is_none()) {
        return Err("native_sessions.enabled must be a boolean".into());
    }
    if section.get("idle_days").is_some_and(|v| v.as_integer().is_none()) {
        return Err("native_sessions.idle_days must be integer days".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(home: &Path, provider: &str, enabled: &str, full_access: bool) -> std::path::PathBuf {
        let dir = home.join("agents/test");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), format!(
            "[runtime]\nprovider='{provider}'\nnative_resume={enabled}\n[capabilities]\ncomputer_use={full_access}\n"
        )).unwrap();
        dir
    }

    #[test]
    fn native_resume_defaults_off() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.toml"), "").unwrap();
        let dir = agent(home.path(), "codex", "false", false);
        let value = status(home.path(), &dir);
        assert!(!value.enabled);
        assert!(value.supported);
        assert_eq!(NativeSessionsConfig::from_text(Some("")), NativeSessionsConfig::default());
    }

    #[test]
    fn native_resume_unreadable_is_off() {
        let home = tempfile::tempdir().unwrap();
        let dir = agent(home.path(), "codex", "true", false);
        assert!(!status(home.path(), &dir).enabled); // Missing global config.
        for text in ["[", "native_sessions=42", "[native_sessions]\nenabled='true'", "[native_sessions]\nenabled=false"] {
            std::fs::write(home.path().join("config.toml"), text).unwrap();
            assert!(!status(home.path(), &dir).enabled, "{text}");
        }
        std::fs::write(home.path().join("config.toml"), "").unwrap();
        assert!(status(home.path(), &dir).enabled);
        for text in ["[", "[runtime]\nnative_resume='true'", "[runtime]\nnative_resume=true\n[capabilities]\ncomputer_use='bad'"] {
            std::fs::write(dir.join("agent.toml"), text).unwrap();
            assert!(!status(home.path(), &dir).enabled, "{text}");
        }
        std::fs::remove_file(dir.join("agent.toml")).unwrap();
        assert!(!status(home.path(), &dir).enabled);
        std::fs::create_dir(dir.join("agent.toml")).unwrap();
        assert!(!status(home.path(), &dir).enabled); // Path exists but cannot be read as text.
    }

    #[test]
    fn native_sessions_idle_days_clamped() {
        for (days, expected) in [(-1, 1), (0, 1), (1, 1), (14, 14), (90, 90), (91, 90)] {
            let text = format!("[native_sessions]\nidle_days={days}");
            assert_eq!(NativeSessionsConfig::from_text(Some(&text)).idle_days, expected);
        }
        assert_eq!(NativeSessionsConfig::from_text(Some("[native_sessions]\nidle_days='bad'")).idle_days, 14);
    }

    #[test]
    fn native_resume_ignored_for_claude_runtime() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.toml"), "").unwrap();
        for runtime in RuntimeType::ALL {
            let dir = agent(home.path(), runtime.as_str(), "true", false);
            let value = status(home.path(), &dir);
            if matches!(runtime, RuntimeType::Codex | RuntimeType::Grok) {
                assert!(value.enabled && value.supported);
            } else {
                assert!(!value.enabled && !value.supported);
                assert_eq!(value.unsupported_reason, Some(MismatchReason::UnsupportedRuntime));
            }
        }
    }

    #[test]
    fn native_resume_requires_sandbox() {
        for runtime in [RuntimeType::Codex, RuntimeType::Grok] {
            for sandbox in [SandboxLevel::ReadOnly, SandboxLevel::WorkspaceWrite] {
                assert_eq!(support(Some(runtime), sandbox), Ok(()));
            }
            assert_eq!(support(Some(runtime), SandboxLevel::FullAccess), Err(MismatchReason::Unguarded));
            let text = format!("[runtime]\nprovider='{}'\nnative_resume=true\n[capabilities]\ncomputer_use=true", runtime.as_str());
            assert!(validate_agent(&text.parse().unwrap()).is_err());
            assert!(validate_agent(&text.replace("native_resume=true", "native_resume=false").parse().unwrap()).is_ok());
        }
        assert_eq!(support(None, SandboxLevel::ReadOnly), Err(MismatchReason::UnsupportedRuntime));
    }

    #[test]
    fn native_resume_commit_validation_rejects_wrong_types() {
        for text in ["[runtime]\nnative_resume='true'", "[runtime]\nnative_resume=1"] {
            assert!(validate_agent(&text.parse().unwrap()).is_err());
        }
        for text in ["native_sessions=1", "[native_sessions]\nenabled='true'", "[native_sessions]\nidle_days=1.5"] {
            assert!(validate_global(&text.parse().unwrap()).is_err());
        }
    }

    #[test]
    fn native_resume_status_and_shared_types_have_stable_wire_shape() {
        let decision = super::super::ResumeDecision::Restarted { reason: MismatchReason::HistoryDiverged };
        let value = serde_json::to_value(decision).unwrap();
        assert_eq!(value, serde_json::json!({"outcome":"restarted", "reason":"history_diverged"}));
        assert_eq!(serde_json::from_value::<super::super::ResumeDecision>(value).unwrap(), decision);
        let stats = NativeResumeStats::default();
        assert_eq!(serde_json::to_value(stats).unwrap(), serde_json::json!({"turns":0,"resumed":0,"top_reasons":[]}));
    }
}
