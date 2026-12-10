use super::*;

async fn fixture() -> AccountRotator {
    let home = tempfile::tempdir().unwrap();
    let config: toml::Table = r#"
        [account_loading]
        inherit_host_credentials = false
        [account_budget]
        timezone = "Asia/Taipei"
        [[accounts]]
        id = "limited@example.test"
        provider = "openai"
        api_key = "test-key"
        monthly_budget_cents = 100
        [[accounts]]
        id = "unlimited"
        provider = "xai"
        api_key = "test-key"
        [[accounts]]
        id = "subscription"
        type = "oauth"
        provider = "openai"
    "#.parse().unwrap();
    let r = AccountRotator::new(RotationStrategy::Priority, 120);
    r.load_from_config_table_using(home.path(), &config, || None).await.unwrap();
    // Foreign subscriptions do not require Claude's credentials directory.
    r.accounts.write().await.iter_mut().find(|a| a.id == "subscription").unwrap().is_healthy = true;
    r
}

#[tokio::test]
async fn backfill_sets_spent_from_ledger() {
    let r = fixture().await;
    r.backfill_month(Ok(HashMap::from([(account_log_id("limited@example.test"), 100),
        (account_log_id("subscription"), 999)]))).await;
    let status = r.status().await;
    let limited = status.iter().find(|a| a.id == "limited@example.test").unwrap();
    assert_eq!(limited.spent_this_month, 100);
    assert!(!limited.is_available);
    assert_eq!(status.iter().find(|a| a.id == "subscription").unwrap().spent_this_month, 0);
    assert_eq!(status.iter().find(|a| a.id == "unlimited").unwrap().spent_this_month, 0);
    assert!(r.budget_refused("openai").await);
}

#[tokio::test]
async fn month_rollover_resets_spend() {
    let r = fixture().await;
    r.backfill_month(Ok(HashMap::from([(account_log_id("limited@example.test"), 100)]))).await;
    let now = Utc::now();
    r.month.lock().await.window = BudgetMonth::at(now - chrono::Duration::days(62), Some(chrono_tz::Asia::Taipei));
    r.on_success("limited@example.test", 7).await;
    let status = r.status().await;
    assert_eq!(status[0].spent_this_month, 7);
    assert!(status[0].is_available);
    r.refresh_month().await;
    assert_eq!(r.status().await[0].spent_this_month, 7, "same-month checks do not reset");
}

#[test]
fn timezone_boundary_uses_configured_zone() {
    let instant: DateTime<Utc> = "2026-11-30T16:00:00Z".parse().unwrap();
    let taipei = BudgetMonth::at(instant, Some(chrono_tz::Asia::Taipei));
    let utc = BudgetMonth::at(instant, Some(chrono_tz::UTC));
    assert_eq!(taipei.month_key, "2026-12");
    assert_eq!(utc.month_key, "2026-11");
    assert_eq!(taipei.start, instant);
    assert_eq!(taipei.end, "2026-12-31T16:00:00Z".parse::<DateTime<Utc>>().unwrap());
    let dst = BudgetMonth::at("2026-03-15T12:00:00Z".parse().unwrap(), Some(chrono_tz::America::New_York));
    assert_eq!((dst.end - dst.start).num_hours(), 31 * 24 - 1);
    let local = now_local_month();
    assert_eq!(BudgetMonth::at(Utc::now(), None).month_key, local);
}

fn now_local_month() -> String { chrono::Local::now().format("%Y-%m").to_string() }

#[tokio::test]
async fn ledger_unreadable_makes_metered_unavailable() {
    let r = fixture().await;
    r.backfill_month(Ok(HashMap::from([(account_log_id("limited@example.test"), 25)]))).await;
    r.backfill_month(Err("unreadable".into())).await;
    let status = r.status().await;
    assert!(!status[0].is_available);
    assert_eq!(status[0].spent_this_month, 25, "read error must retain known spend");
    assert!(status[0].budget_detail.is_some());
    assert!(r.select_for_provider("xai").await.is_some(), "unset budgets stay unlimited");
    assert!(r.budget_refused("openai").await);
    r.backfill_month(Ok(HashMap::from([(account_log_id("limited@example.test"), 25)]))).await;
    assert!(r.status().await[0].is_available);
}

#[tokio::test]
async fn oauth_unaffected_by_ledger_failure() {
    let r = fixture().await;
    r.set_spend_reader(Arc::new(|_| Box::pin(async { Err("unreadable".into()) }))).await;
    let selected = r.select_for_provider("openai").await.unwrap();
    assert_eq!(selected.id, "subscription");
    r.on_success("subscription", 999).await;
    let status = r.status().await;
    let seat = status.iter().find(|a| a.id == "subscription").unwrap();
    assert!(seat.is_available);
    assert!(seat.budget_detail.is_none());
    assert_eq!(seat.spent_this_month, 0);
    assert_eq!(seat.total_requests, 1);
}

#[tokio::test]
async fn bad_timezone_keeps_previous_config() {
    let r = fixture().await;
    r.on_success("limited@example.test", 12).await;
    let before = r.credential_fingerprint();
    let home = tempfile::tempdir().unwrap();
    let bad: toml::Table = "[account_budget]\ntimezone = 'Mars/Olympus'".parse().unwrap();
    assert!(r.load_from_config_table_using(home.path(), &bad, || panic!("must not detect")).await.is_err());
    assert_eq!(r.status().await[0].spent_this_month, 12);
    assert_eq!(r.count().await, 3);
    assert_eq!(r.credential_fingerprint(), before);
    assert_eq!(r.month.lock().await.timezone, Some(chrono_tz::Asia::Taipei));
    tokio::fs::write(home.path().join("config.toml"), "[account_budget]\ntimezone = 42").await.unwrap();
    assert!(r.load_from_config_using(home.path(), || None).await.is_err());
    assert_eq!(r.credential_fingerprint(), before);
}

#[tokio::test]
async fn refresh_preserves_pending_charges_and_retries_ledger() {
    let r = fixture().await;
    let healthy = Arc::new(AtomicBool::new(false));
    let flag = healthy.clone();
    r.set_spend_reader(Arc::new(move |_| {
        let flag = flag.clone();
        Box::pin(async move {
            if flag.load(Ordering::Relaxed) { Ok(HashMap::from([(account_log_id("limited@example.test"), 20)])) }
            else { Err("unreadable".into()) }
        })
    })).await;
    assert!(!r.status().await[0].is_available);
    healthy.store(true, Ordering::Relaxed);
    r.refresh_month().await;
    assert_eq!(r.status().await[0].spent_this_month, 20);
    r.on_success("limited@example.test", 5).await;
    r.refresh_month().await;
    assert_eq!(r.status().await[0].spent_this_month, 25);
}

#[test]
fn account_budget_timezone_preserves_accounts_array() {
    let settings: toml::Table = "[account_budget]\ntimezone = 'Asia/Taipei'\n[[accounts]]\nid = 'existing'".parse().unwrap();
    assert_eq!(configured_timezone(&settings).unwrap(), Some(chrono_tz::Asia::Taipei));
    let roundtrip: toml::Table = toml::to_string(&settings).unwrap().parse().unwrap();
    assert!(roundtrip["accounts"].is_array());
    assert_eq!(roundtrip["accounts"][0]["id"].as_str(), Some("existing"));
    assert_eq!(configured_timezone(&toml::Table::new()).unwrap(), None);
    assert!(configured_timezone(&"account_budget = 42".parse().unwrap()).is_err());
}

#[tokio::test]
async fn accounts_table_shape_is_rejected() {
    for text in ["[accounts]", "[[accounts.entries]]\nid = 'unsupported'"] {
        let r = fixture().await;
        let home = tempfile::tempdir().unwrap();
        let config = text.parse().unwrap();
        assert!(r.load_from_config_table_using(home.path(), &config, || panic!("must not detect")).await.is_err());
    }
}

#[tokio::test]
async fn unset_account_budget_is_unlimited_and_explicit_budget_is_preserved() {
    let r = fixture().await;
    r.backfill_month(Ok(HashMap::from([(account_log_id("unlimited"), 999_999)]))).await;
    let status = r.status().await;
    let unlimited = status.iter().find(|a| a.id == "unlimited").unwrap();
    assert_eq!(unlimited.monthly_budget_cents, u64::MAX);
    assert!(unlimited.is_available);
    assert_eq!(status.iter().find(|a| a.id == "limited@example.test").unwrap().monthly_budget_cents, 100);
}
