//! Monthly vendor-wide caps. Only metered usage participates in the money gate.
use std::{collections::BTreeMap, path::Path};
use duduclaw_agent::account_rotator::{BudgetMonth, configured_timezone};
use duduclaw_agent::account_rotator::vendor::{configured_caps, vendor_id, VendorSpend};
use crate::runtime::{RuntimeContext, RuntimeType};

pub const REFUSAL: &str = "vendor_budget_refused: 廠商本月預算已用完，或無法確認預算與花費。";
pub fn is_refusal(error: &str) -> bool { error == REFUSAL }

fn settings(home: &Path) -> Result<toml::Table, String> {
    let path = home.join("config.toml");
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(toml::Table::new()),
        Err(_) => return Err(REFUSAL.into()),
        Ok(_) => {}
    }
    std::fs::read_to_string(path).map_err(|_| REFUSAL.to_owned())?
        .parse().map_err(|_| REFUSAL.to_owned())
}

/// Read the caller's home, never a process-global ledger belonging to another home.
/// A missing ledger is zero spend; a broken existing ledger is unavailable.
pub(crate) async fn read_spend(home: &Path, month: BudgetMonth) -> Result<BTreeMap<String, VendorSpend>, String> {
    let path = home.join("cost_telemetry.db");
    tokio::task::spawn_blocking(move || {
        match std::fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(_) => return Err(REFUSAL.to_owned()),
            Ok(_) => {}
        }
        let conn = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(|_| REFUSAL.to_owned())?;
        let mut stmt = conn.prepare("SELECT vendor, billing, SUM(cost_millicents),
            SUM(input_tokens + output_tokens + cache_read_tokens + cache_creation_tokens),
            MIN(cost_millicents), MIN(input_tokens), MIN(output_tokens), MIN(cache_read_tokens), MIN(cache_creation_tokens)
            FROM token_usage WHERE vendor IS NOT NULL AND billing IN ('metered', 'subscription')
            AND julianday(created_at) >= julianday(?1) AND julianday(created_at) < julianday(?2)
            GROUP BY vendor, billing").map_err(|_| REFUSAL.to_owned())?;
        let rows = stmt.query_map(rusqlite::params![month.start.to_rfc3339(), month.end.to_rfc3339()], |row| {
            let vendor: String = row.get(0)?;
            let billing: String = row.get(1)?;
            let cents: i64 = row.get(2)?;
            let tokens: i64 = row.get(3)?;
            let minima = (4..=8).map(|i| row.get::<_, i64>(i)).collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((vendor, billing, cents, tokens, minima))
        }).map_err(|_| REFUSAL.to_owned())?;
        let mut spend: BTreeMap<String, VendorSpend> = BTreeMap::new();
        for row in rows {
            let (vendor, billing, cents, tokens, minima) = row.map_err(|_| REFUSAL.to_owned())?;
            if cents < 0 || tokens < 0 || minima.iter().any(|n| *n < 0) { return Err(REFUSAL.into()); }
            let value = spend.entry(vendor_id(&vendor).into()).or_default();
            if billing == "metered" { value.spent_cents = value.spent_cents.saturating_add(cents as u64); }
            else { value.subscription_tokens = value.subscription_tokens.saturating_add(tokens as u64); }
        }
        Ok(spend)
    }).await.map_err(|_| REFUSAL.to_owned())?
}

fn configured_limit(home: &Path, vendor: &str) -> Result<Option<(Option<chrono_tz::Tz>, u64)>, String> {
    let config = settings(home)?;
    let caps = configured_caps(&config).map_err(|_| REFUSAL.to_owned())?;
    let Some(cap) = caps.get(vendor_id(vendor)) else { return Ok(None); };
    let timezone = configured_timezone(&config).map_err(|_| REFUSAL.to_owned())?;
    Ok(Some((timezone, *cap)))
}

pub(crate) fn current_limit(
    home: &Path, vendor: &str, now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<(BudgetMonth, u64)>, String> {
    Ok(configured_limit(home, vendor)?.map(|(timezone, cap)| (BudgetMonth::at(now, timezone), cap)))
}

/// The final account's billing kind is authoritative. Subscription paths never
/// need to read vendor caps or the money ledger.
pub async fn gate(home: &Path, vendor: &str, metered: bool) -> Result<(), String> {
    if !metered { return Ok(()); }
    let vendor = vendor_id(vendor);
    let Some((timezone, cap)) = configured_limit(home, vendor)? else { return Ok(()); };
    let rotator = crate::claude_runner::get_rotator_cached(home).await.map_err(|_| REFUSAL.to_owned())?;
    let period = BudgetMonth::at(chrono::Utc::now(), timezone);
    let spend = match read_spend(home, period.clone()).await {
        Ok(spend) => spend,
        Err(error) => { rotator.note_vendor_ledger_unavailable().await; return Err(error); }
    };
    let metered_spend = spend.get(vendor).map_or(0, |s| s.spent_cents);
    if duduclaw_core::gateway_instance::held(home) {
        let (home, vendor) = (home.to_path_buf(), vendor.to_owned());
        let result = tokio::task::spawn_blocking(move ||
            crate::autopilot_store::budget_events::observe(&home, &vendor, &period, cap, metered_spend)).await;
        if !matches!(result, Ok(Ok(()))) {
            tracing::warn!("autopilot: could not persist vendor budget observation");
        }
    }
    if metered_spend >= cap {
        rotator.note_vendor_cap_reached(vendor, cap).await;
        return Err(REFUSAL.into());
    }
    // Live charges may precede their detached ledger write.
    if rotator.vendor_budget_refused(vendor).await { return Err(REFUSAL.into()); }
    Ok(())
}

/// Primary dispatch and every failover hop use the same credential-aware gate.
/// Compatible APIs bind and check their actual vendor during account resolution.
pub(crate) async fn gate_runtime(runtime: RuntimeType, context: &RuntimeContext) -> Result<(), String> {
    if runtime == RuntimeType::OpenAiCompat {
        return match context.preferred_provider.as_deref() {
            Some(provider) => Box::pin(gate(&context.home_dir, provider, true)).await,
            None => Ok(()),
        };
    }
    let Some(vendor) = duduclaw_core::runtime_catalog::vendor_for_runtime(runtime.as_str()) else { return Ok(()); };
    if runtime == RuntimeType::Claude {
        if settings(&context.home_dir).and_then(|table| configured_caps(&table)).is_ok_and(|caps| caps.is_empty()) { return Ok(()); }
        let rotator = Box::pin(crate::claude_runner::get_rotator_cached(&context.home_dir)).await.map_err(|_| REFUSAL.to_owned())?;
        let metered = Box::pin(gate(&context.home_dir, vendor, true)).await;
        let accounts = Box::pin(rotator.status()).await;
        if accounts.iter().any(|a| a.provider == vendor && a.auth_method == "oauth" && a.is_available
            && (context.account_pool.is_empty() || context.account_pool.iter().any(|p|
                p.trim().eq_ignore_ascii_case(&a.id) || p.trim().eq_ignore_ascii_case(&a.label)))) { return Ok(()); }
        return metered;
    }
    Box::pin(gate(&context.home_dir, vendor, duduclaw_core::provider_env::resolve_env_key(vendor).is_some())).await
}

pub(crate) struct AccountBudgetSummary {
    pub vendors: serde_json::Value,
    pub tokens_by_account: BTreeMap<String, u64>,
    pub budget_timezone: String,
    pub month_key: String,
}

pub(crate) async fn summary(home: &Path, accounts: &[duduclaw_agent::account_rotator::AccountStatus]) -> Result<AccountBudgetSummary, String> {
    let config = settings(home)?;
    let caps = configured_caps(&config).map_err(|_| REFUSAL.to_owned())?;
    let timezone = configured_timezone(&config).map_err(|_| REFUSAL.to_owned())?;
    let month = BudgetMonth::at(chrono::Utc::now(), timezone);
    let tokens_by_account = crate::cost_telemetry::account_tokens_for_month(home, month.clone()).await?;
    let mut spend = read_spend(home, month.clone()).await?;
    for vendor in caps.keys() { spend.entry(vendor.clone()).or_default(); }
    for account in accounts { spend.entry(vendor_id(&account.provider).into()).or_default(); }
    let vendors = serde_json::Value::Array(spend.into_iter().map(|(vendor, spend)| {
        let mut row = serde_json::json!({"vendor": vendor, "spent_cents": spend.spent_cents,
            "metered_accounts": accounts.iter().filter(|a| vendor_id(&a.provider) == vendor && a.auth_method == "apikey").count(),
            "subscription_tokens": spend.subscription_tokens});
        if let Some(cap) = caps.get(&vendor) { row["budget_cents"] = (*cap).into(); }
        row
    }).collect());
    Ok(AccountBudgetSummary { vendors, tokens_by_account, month_key: month.month_key,
        budget_timezone: timezone.map(|tz| tz.to_string())
            .unwrap_or_else(|| format!("UTC{}", chrono::Local::now().offset())),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::WsFrame;

    fn config(home: &Path, text: &str) { std::fs::write(home.join("config.toml"), text).unwrap(); }

    fn insert(home: &Path, vendor: &str, billing: &str, cost: u64, time: &str) {
        let _telemetry = crate::cost_telemetry::CostTelemetry::new(&home.join("cost_telemetry.db")).unwrap();
        let conn = rusqlite::Connection::open(home.join("cost_telemetry.db")).unwrap();
        conn.execute("INSERT INTO token_usage (agent_id, request_type, vendor, billing, cost_millicents,
            input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens, created_at)
            VALUES ('worker', 'chat', ?1, ?2, ?3, 10, 20, 3, 4, ?4)",
            rusqlite::params![vendor, billing, cost, time]).unwrap();
    }

    fn context(home: &Path) -> RuntimeContext {
        RuntimeContext {
            native: None, agent_dir: None, home_dir: home.into(), agent_id: String::new(),
            system_prompt: String::new(), model: "gpt-4o".into(), max_tokens: 16,
            preferred_provider: Some("openai".into()), conversation_history: vec![],
            capabilities: None, account_pool: vec![], effort: None, default_effort: None,
            effort_by_runtime: BTreeMap::new(), explicit_effort: false, allow_cross_family_failover: true,
        }
    }

    struct AmbientApiRuntime;
    #[async_trait::async_trait]
    impl crate::runtime::AgentRuntime for AmbientApiRuntime {
        fn name(&self) -> &str { "openai_compat" }
        async fn is_available(&self) -> bool { true }
        async fn execute_prepared(&self, _: &crate::session_notice::PreparedPrompt, _: &RuntimeContext)
            -> Result<crate::runtime::RuntimeResponse, String> {
            panic!("vendor gate must run before the env-key runtime executes")
        }
    }

    #[tokio::test]
    async fn env_key_path_checked_at_dispatch() {
        let home = tempfile::tempdir().unwrap();
        // No managed accounts: the dispatch guard does not depend on key lookup.
        config(home.path(), "[account_loading]\ninherit_host_credentials = false\n[vendor_budgets.openai]\nmonthly_cents = 0");
        let error = crate::runtime_dispatch::execute_runtime_attempt(&AmbientApiRuntime,
            &crate::session_notice::PreparedPrompt::data("hi"), &context(home.path()), false).await.unwrap_err();
        assert!(is_refusal(&error));
    }

    #[tokio::test]
    async fn vendor_cap_blocks_metered_accounts() {
        let home = tempfile::tempdir().unwrap();
        config(home.path(), "[account_loading]\ninherit_host_credentials = false\n[vendor_budgets.openai]\nmonthly_cents = 10");
        let now = chrono::Utc::now().to_rfc3339();
        insert(home.path(), "openai", "metered", 6, &now);
        insert(home.path(), "openai", "metered", 4, &now);
        insert(home.path(), "xai", "metered", 100, &now);
        assert!(gate(home.path(), "openai", true).await.is_err());
        assert!(gate(home.path(), "xai", true).await.is_ok());
    }

    #[tokio::test]
    async fn vendor_cap_ignores_subscription() {
        let home = tempfile::tempdir().unwrap();
        config(home.path(), "[vendor_budgets.openai]\nmonthly_cents = 0");
        assert!(gate(home.path(), "openai", false).await.is_ok());
        config(home.path(), "broken = [");
        assert!(gate(home.path(), "openai", false).await.is_ok());
    }

    #[tokio::test]
    async fn vendor_budget_unreadable_blocks_metered() {
        let home = tempfile::tempdir().unwrap();
        for text in ["broken = [", "vendor_budgets = 42", "[vendor_budgets.openai]\nmonthly_cents = -1"] {
            config(home.path(), text);
            assert!(gate(home.path(), "openai", true).await.is_err());
        }
        config(home.path(), "[vendor_budgets.openai]\nmonthly_cents = 10");
        std::fs::write(home.path().join("cost_telemetry.db"), "corrupt").unwrap();
        assert!(gate(home.path(), "openai", true).await.is_err());
    }

    #[tokio::test]
    async fn no_section_means_no_cap() {
        let home = tempfile::tempdir().unwrap();
        assert!(gate(home.path(), "openai", true).await.is_ok());
        config(home.path(), "[account_loading]\ninherit_host_credentials = false\n[vendor_budgets.openai]\nmonthly_cents = 10");
        assert!(gate(home.path(), "openai", true).await.is_ok(), "missing ledger means zero spend");
    }

    #[tokio::test]
    async fn vendor_budget_calendar_bounds_and_subscription_tokens() {
        let home = tempfile::tempdir().unwrap();
        for (time, billing, cost) in [
            ("2026-11-30T15:59:59Z", "metered", 900),
            ("2026-11-30T16:00:00Z", "metered", 6),
            ("2026-12-31T15:59:59Z", "metered", 4),
            ("2026-12-31T16:00:00Z", "metered", 900),
            ("2026-12-10T00:00:00Z", "subscription", 999),
            ("2026-12-10T00:00:00Z", "unknown", 999),
        ] { insert(home.path(), "openai", billing, cost, time); }
        let month = BudgetMonth::at("2026-12-10T00:00:00Z".parse().unwrap(), Some(chrono_tz::Asia::Taipei));
        let spend = read_spend(home.path(), month).await.unwrap();
        assert_eq!(spend["openai"].spent_cents, 10);
        assert_eq!(spend["openai"].subscription_tokens, 37);
    }

    #[tokio::test]
    async fn budget_summary_lists_vendors() {
        let home = tempfile::tempdir().unwrap();
        config(home.path(), "[account_loading]\ninherit_host_credentials = false\n\
            [vendor_budgets.openai]\nmonthly_cents = 100\n\
            [vendor_budgets.compat]\nmonthly_cents = 200\n\
            [[accounts]]\nid = 'key'\nprovider = 'openai'\napi_key = 'test-key'");
        let now = chrono::Utc::now().to_rfc3339();
        insert(home.path(), "openai", "metered", 7, &now);
        insert(home.path(), "openai", "subscription", 999, &now);
        insert(home.path(), "xai", "metered", 3, &now);
        let handler = crate::handlers::MethodHandler::new(home.path().to_path_buf()).await;
        let WsFrame::Response { ok: true, payload: Some(payload), .. } = handler.handle_budget_summary().await
            else { panic!("budget summary should succeed"); };
        let vendors = payload["vendors"].as_array().unwrap();
        let openai = vendors.iter().find(|v| v["vendor"] == "openai").unwrap();
        assert_eq!(openai["spent_cents"], 7);
        assert_eq!(openai["budget_cents"], 100);
        assert_eq!(openai["metered_accounts"], 1);
        assert_eq!(openai["subscription_tokens"], 37);
        assert_eq!(vendors.iter().find(|v| v["vendor"] == "compat").unwrap()["spent_cents"], 0);
        assert!(vendors.iter().find(|v| v["vendor"] == "xai").unwrap().get("budget_cents").is_none());
    }
}
