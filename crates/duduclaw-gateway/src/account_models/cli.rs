//! Subscription accounts use CLI catalogues, never the API-key HTTP path.

use super::store::{AccountModel, AccountModels, Source};
use crate::runtime_models::{self, DiscoverySource, ProviderModels};
use std::{path::Path, time::Duration};

pub(super) async fn discover(home: &Path, runtime: &str) -> AccountModels {
    let vendor = duduclaw_core::runtime_catalog::vendor_for_runtime(runtime).unwrap_or(runtime);
    let fallback = || ProviderModels {
        models: runtime_models::fallback_for(runtime), source: DiscoverySource::Fallback,
        fetched_at: chrono::Utc::now().to_rfc3339(),
    };
    let result = if let Some(bin) = duduclaw_core::detect_runtime(runtime, home) {
        match runtime {
            "claude" => {
                // Deliberately bypass discover_claude's [api] key and PTY ladder.
                let models = runtime_models::run_probe_with_env(&bin, &["--help"], &[], Duration::from_secs(5), super::http::MAX_BYTES)
                    .await.map(|out| runtime_models::parse_claude_help_models(&out)).unwrap_or_default();
                if models.is_empty() { fallback() } else {
                    ProviderModels { models, source: DiscoverySource::HelpParse, fetched_at: chrono::Utc::now().to_rfc3339() }
                }
            }
            // Retains RM-201's owned-home isolation and catalogue fallback ladder.
            "codex" => runtime_models::codex_catalog::discover_codex(home, &bin).await,
            _ => runtime_models::discover_generic(runtime, &bin, runtime_models::fallback_for(runtime)).await,
        }
    } else { fallback() };
    convert(vendor, result)
}

fn convert(vendor: &str, result: ProviderModels) -> AccountModels {
    let source = match result.source {
        DiscoverySource::HelpParse => Source::CliHelp,
        DiscoverySource::CliProbe => Source::CliProbe,
        DiscoverySource::CliCatalog => Source::CliCatalog,
        DiscoverySource::CliBundled => Source::CliBundled,
        _ => Source::Fallback,
    };
    AccountModels {
        vendor: vendor.into(), source, fetched_at: result.fetched_at,
        attempted_at: None, error: (source == Source::Fallback).then(|| "cli".into()), http_status: None,
        models: result.models.into_iter().map(|m| AccountModel {
            id: m.id, label: duduclaw_core::truncate_chars(&m.label, 80), priority: m.priority,
            reasoning_levels: m.reasoning_levels, default_reasoning_level: m.default_reasoning_level,
        }).collect(),
    }
}
