//! Account catalogue → CLI bundled catalogue → static catalogue.

use super::{fallback_for, looks_like_model_id, now_rfc3339, run_probe_with_env,
    DiscoverySource, ProviderModels, RuntimeModel};
use crate::runtime::codex::owned_home::{self, OwnedCallDir, PROBE_PREFIX};
use std::path::Path;
use std::time::Duration;

const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;

/// Parse only the documented JSON envelope; never treat help or stderr as models.
fn parse_codex_catalog(output: &str) -> Vec<RuntimeModel> {
    #[derive(serde::Deserialize)]
    struct Catalog { models: Vec<serde_json::Value> }

    if output.len() > MAX_OUTPUT_BYTES { return Vec::new(); }
    let Ok(catalog) = serde_json::from_str::<Catalog>(output) else { return Vec::new(); };
    let mut models = Vec::new();
    for entry in catalog.models {
        if entry.get("visibility").and_then(|v| v.as_str()) != Some("list") { continue; }
        let Some(slug) = entry.get("slug").and_then(|v| v.as_str()) else { continue; };
        if !looks_like_model_id(slug) { continue; }
        let mut model = super::m(slug, entry.get("display_name")
            .and_then(|v| v.as_str()).unwrap_or(slug), "codex");
        model.label = duduclaw_core::truncate_chars(&model.label, 80);
        model.priority = entry.get("priority").and_then(|v| v.as_u64())
            .and_then(|n| u32::try_from(n).ok());
        if let Some(levels) = entry.get("supported_reasoning_levels").and_then(|v| v.as_array()) {
            for level in levels {
                if let Some(effort) = level.get("effort").and_then(|v| v.as_str()).and_then(known_effort) {
                    if !model.reasoning_levels.contains(&effort) { model.reasoning_levels.push(effort); }
                }
            }
        }
        model.default_reasoning_level = entry.get("default_reasoning_level")
            .and_then(|v| v.as_str()).and_then(known_effort);
        models.push(model);
    }
    models.sort_by_key(|m| m.priority.unwrap_or(u32::MAX));
    models
}

fn known_effort(value: &str) -> Option<String> {
    value.parse::<duduclaw_core::effort::Effort>().ok().map(|e| e.as_str().to_string())
}

/// Missing setting uses the documented default. An unreadable or malformed
/// configuration never opts an operator into a network probe.
async fn live_catalog_enabled(home: &Path) -> bool {
    match tokio::fs::read_to_string(home.join("config.toml")).await {
        Ok(text) => match text.parse::<toml::Table>() {
            Ok(config) => match config.get("models") {
                None => true,
                Some(models) if models.is_table() => models.get("codex_live_catalog")
                    .map(|v| v.as_bool().unwrap_or(false)).unwrap_or(true),
                _ => false,
            },
            Err(_) => false,
        },
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

pub(super) async fn discover_codex(home: &Path, bin: &str) -> ProviderModels {
    let live = live_catalog_enabled(home).await;
    let host = if live { owned_home::host_codex_home() } else { None };
    let api_key = std::env::var_os("OPENAI_API_KEY");
    discover_with_auth(home, bin, live, host.as_deref(), api_key.as_deref()).await
}

// Explicit credential source keeps tests independent of the real user's home.
async fn discover_with_auth(home: &Path, bin: &str, live: bool, host: Option<&Path>, api_key: Option<&std::ffi::OsStr>) -> ProviderModels {
    let fetched_at = now_rfc3339();
    let result = async {
        let probe = OwnedCallDir::create(home, PROBE_PREFIX).ok()?;
        let codex_home = owned_home::prepare_owned_codex_home_with_auth(
            probe.path(), if live { host } else { None }).ok()?;
        let mut env = vec![("CODEX_HOME", codex_home.as_os_str())];
        if let Some(key) = api_key { env.push(("OPENAI_API_KEY", key)); }
        for (args, timeout, source) in [
            (["debug", "models"].as_slice(), Duration::from_secs(20), DiscoverySource::CliCatalog),
            (["debug", "models", "--bundled"].as_slice(), Duration::from_secs(10), DiscoverySource::CliBundled),
        ] {
            if !live && source == DiscoverySource::CliCatalog { continue; }
            if let Some(output) = run_probe_with_env(bin, args, &env, timeout, MAX_OUTPUT_BYTES).await {
                let models = parse_codex_catalog(&output);
                if !models.is_empty() { return Some((models, source)); }
            }
        }
        None
    }.await;
    let (models, source) = result.unwrap_or_else(|| (fallback_for("codex"), DiscoverySource::Fallback));
    ProviderModels { models, source, fetched_at }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry(slug: &str, visibility: &str, priority: u32) -> serde_json::Value {
        json!({"slug": slug, "display_name": slug, "visibility": visibility, "priority": priority})
    }

    fn parse(entries: Vec<serde_json::Value>) -> Vec<RuntimeModel> {
        parse_codex_catalog(&json!({"models": entries}).to_string())
    }

    #[test]
    fn parse_codex_catalog_keeps_only_list_visibility() {
        let models = parse(vec![entry("gpt-6.2-sol", "list", 1), entry("gpt-6-hidden", "hide", 0),
            json!({"slug":"gpt-6-missing"}), entry("gpt-6-other", "other", 0)]);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "gpt-6.2-sol");
        for bad in ["{}", "[]", "not JSON", "{\"models\":[]}", "{\"models\":[]} trailing"] {
            assert!(parse_codex_catalog(bad).is_empty());
        }
    }

    #[test]
    fn parse_codex_catalog_sorts_by_priority_ascending() {
        let models = parse(vec![entry("gpt-5.5", "list", 13), entry("gpt-6.2-sol", "list", 1),
            entry("gpt-6.1-sol", "list", 4)]);
        assert_eq!(models.iter().map(|m| m.priority.unwrap()).collect::<Vec<_>>(), vec![1, 4, 13]);
    }

    #[test]
    fn parse_codex_catalog_rejects_oversize_output() {
        let output = json!({"models":[entry("gpt-6.2-sol", "list", 1)]}).to_string();
        let at_limit = format!("{output}{}", " ".repeat(MAX_OUTPUT_BYTES - output.len()));
        assert_eq!(parse_codex_catalog(&at_limit).len(), 1);
        assert!(parse_codex_catalog(&(at_limit + " ")).is_empty());
    }

    #[test]
    fn parse_codex_catalog_rejects_bad_slug() {
        for slug in ["", "../gpt-6", "gpt-6;echo", "gpt-6\n", "模型-6", "--gpt-6", "gpt", "gpt-6/path"] {
            assert!(parse(vec![entry(slug, "list", 1)]).is_empty(), "{slug:?}");
        }
    }

    #[test]
    fn parse_codex_catalog_reads_reasoning_effort_objects() {
        let mut item = entry("gpt-6.2-sol", "list", 1);
        item["display_name"] = json!("模🦀".repeat(80));
        item["supported_reasoning_levels"] = json!([
            {"effort":"low", "description":"ignored"}, {"effort":"xhigh"},
            {"effort":"ultra"}, "high", {"effort":"low"}]);
        item["default_reasoning_level"] = json!("low");
        let models = parse(vec![item]);
        assert_eq!(models[0].reasoning_levels, vec!["low", "xhigh"]);
        assert_eq!(models[0].default_reasoning_level.as_deref(), Some("low"));
        assert_eq!(models[0].label.chars().count(), 80);
    }

    #[tokio::test]
    async fn old_cache_without_catalog_fields_stays_readable() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join(super::super::CACHE_FILE), json!({
            "providers":{"codex":{"models":[{"id":"gpt-5.5", "label":"GPT-5.5", "provider":"codex"}],
                "source":"fallback", "fetched_at":"old"}}, "fetched_at":"old"
        }).to_string()).unwrap();
        let cache = super::super::load_cache(home.path()).await.unwrap();
        let model = &cache.providers["codex"].models[0];
        assert_eq!(model.priority, None);
        assert!(model.reasoning_levels.is_empty());
        assert_eq!(model.default_reasoning_level, None);
    }

    #[cfg(unix)]
    fn fake_cli(dir: &Path, body: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("fake-codex");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path.to_str().unwrap().to_string()
    }

    #[cfg(unix)]
    fn probe_script() -> &'static str {
        r#"test "$1" = debug && test "$2" = models || exit 9
printf '%s\n' "$CODEX_HOME" >> "$CODEX_HOME/../../../calls"
printf '%s\n' "$*" >> "$CODEX_HOME/../../../args"
printf '{}' > "$CODEX_HOME/models_cache.json"
if test "$3" = --bundled; then
  printf '%s\n' '{"models":[{"slug":"gpt-6-bundled","visibility":"list","priority":2}]}'
else
  exit 1
fi"#
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn discover_codex_falls_back_to_bundled_then_static() {
        let home = tempfile::tempdir().unwrap();
        let bin = fake_cli(home.path(), probe_script());
        let result = discover_with_auth(home.path(), &bin, true, None, None).await;
        assert_eq!(result.source, DiscoverySource::CliBundled);
        assert_eq!(result.models[0].id, "gpt-6-bundled");
        let calls = std::fs::read_to_string(home.path().join("run/calls")).unwrap();
        let paths: Vec<_> = calls.lines().collect();
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0], paths[1], "both attempts use the same private home");
        for response in ["printf '{}'", "printf '%s' '{\"models\":[]}'", "printf 'invalid JSON'"] {
            let body = format!("if test \"$3\" != --bundled; then {response}; exit 0; fi\n{}", probe_script());
            let bin = fake_cli(home.path(), &body);
            let result = discover_with_auth(home.path(), &bin, true, None, None).await;
            assert_eq!(result.source, DiscoverySource::CliBundled);
        }
        let bin = fake_cli(home.path(), "exit 1");
        let result = discover_with_auth(home.path(), &bin, true, None, None).await;
        assert_eq!(result.source, DiscoverySource::Fallback);
        assert_eq!(result.models, fallback_for("codex"));
        assert_eq!(result.models[0].id, "gpt-6.2-sol");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_dir_removed_after_run() {
        let home = tempfile::tempdir().unwrap();
        let host = tempfile::tempdir().unwrap();
        std::fs::write(host.path().join("auth.json"), "test-auth").unwrap();
        std::fs::write(host.path().join("config.toml"), "host config must not be copied").unwrap();
        let bin = fake_cli(home.path(), r#"test -f "$CODEX_HOME/auth.json" || exit 2
test ! -e "$CODEX_HOME/config.toml" || exit 2
printf '%s' '{"models":[{"slug":"gpt-6-live","visibility":"list"}]}'"#);
        let result = discover_with_auth(home.path(), &bin, true, Some(host.path()), None).await;
        assert_eq!(result.source, DiscoverySource::CliCatalog);
        for body in [probe_script(), "printf '{}' > \"$CODEX_HOME/models_cache.json\"; exit 1"] {
            let bin = fake_cli(home.path(), body);
            discover_with_auth(home.path(), &bin, true, Some(host.path()), None).await;
            assert_eq!(std::fs::read_dir(home.path().join("run/codex")).unwrap().count(), 0);
            assert_eq!(std::fs::read_to_string(host.path().join("auth.json")).unwrap(), "test-auth");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn codex_live_catalog_false_skips_network() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.toml"), "[models]\ncodex_live_catalog = false\n").unwrap();
        let bin = fake_cli(home.path(), probe_script());
        let result = discover_codex(home.path(), &bin).await;
        assert_eq!(result.source, DiscoverySource::CliBundled);
        assert_eq!(std::fs::read_to_string(home.path().join("run/args")).unwrap(), "debug models --bundled\n");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn discover_codex_live_catalog_wins() {
        let home = tempfile::tempdir().unwrap();
        let bin = fake_cli(home.path(), r#"test -z "$3" || exit 1
printf '%s' '{"models":[{"slug":"gpt-6-live","visibility":"list","priority":1}]}'"#);
        let result = discover_with_auth(home.path(), &bin, true, None, None).await;
        assert_eq!(result.source, DiscoverySource::CliCatalog);
        assert_eq!(result.models[0].id, "gpt-6-live");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn catalog_probe_enforces_output_limit_and_timeout() {
        let home = tempfile::tempdir().unwrap();
        let bin = fake_cli(home.path(), "printf '123456789'");
        assert!(run_probe_with_env(&bin, &[], &[], Duration::from_secs(1), 8).await.is_none());
        let bin = fake_cli(home.path(), "printf '123456789' >&2");
        assert!(run_probe_with_env(&bin, &[], &[], Duration::from_secs(1), 8).await.is_none());
        let bin = fake_cli(home.path(), "while :; do :; done");
        assert!(run_probe_with_env(&bin, &[], &[], Duration::from_millis(100), 8).await.is_none());
    }

    #[tokio::test]
    async fn invalid_config_does_not_enable_live_catalog() {
        let home = tempfile::tempdir().unwrap();
        assert!(live_catalog_enabled(home.path()).await);
        for config in ["[models]\ncodex_live_catalog = 'bad'", "broken = [", "models = false"] {
            std::fs::write(home.path().join("config.toml"), config).unwrap();
            assert!(!live_catalog_enabled(home.path()).await);
        }
    }
}
