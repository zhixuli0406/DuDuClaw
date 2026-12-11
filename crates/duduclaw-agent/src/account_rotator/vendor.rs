//! Vendor caps share the account budget's calendar and lock order.
use super::*;
use std::{collections::BTreeMap, future::Future, pin::Pin};

pub fn vendor_id(provider: &str) -> &str {
    match provider {
        "google" => "gemini",
        "github" => "copilot",
        // A catalog vendor name stays itself. Runtime aliases (openai → compat)
        // apply only when the string is not already a vendor.
        other if duduclaw_core::runtime_catalog::runtimes_for_vendor(other).next().is_some() => other,
        other => duduclaw_core::runtime_catalog::vendor_for_runtime(other).unwrap_or(other),
    }
}

pub fn valid_vendor(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
        && vendor_id(id) == id
}

/// Strictly validate the entire section: malformed siblings must not remove caps.
pub fn configured_caps(config: &toml::Table) -> Result<BTreeMap<String, u64>, String> {
    let mut caps = BTreeMap::new();
    let Some(section) = config.get("vendor_budgets") else { return Ok(caps); };
    for (vendor, value) in section.as_table().ok_or("Invalid vendor budgets")? {
        if !valid_vendor(vendor) { return Err("Invalid vendor id".into()); }
        let row = value.as_table().ok_or("Invalid vendor budget")?;
        if row.len() != 1 { return Err("Invalid vendor budget fields".into()); }
        let cents = row.get("monthly_cents").and_then(|v| v.as_integer())
            .filter(|n| *n >= 0).ok_or("Invalid vendor monthly_cents")?;
        caps.insert(vendor.clone(), cents as u64);
    }
    Ok(caps)
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct VendorSpend {
    pub spent_cents: u64,
    pub subscription_tokens: u64,
}
pub type VendorSpendReader = Arc<dyn Fn(BudgetMonth) -> Pin<Box<dyn Future<Output = Result<BTreeMap<String, VendorSpend>, String>> + Send>> + Send + Sync>;

pub(super) struct VendorState {
    pub caps: Result<BTreeMap<String, u64>, String>,
    pub spend: BTreeMap<String, VendorSpend>,
    pub reader: Option<VendorSpendReader>,
    pub readable: bool,
}
impl Default for VendorState {
    fn default() -> Self {
        Self { caps: Ok(BTreeMap::new()), spend: BTreeMap::new(), reader: None, readable: true }
    }
}
impl VendorState {
    pub fn allows(&self, provider: &str) -> bool {
        let Ok(caps) = &self.caps else { return false; };
        let vendor = vendor_id(provider);
        caps.get(vendor).is_none_or(|cap| self.readable
            && self.spend.get(vendor).map_or(0, |s| s.spent_cents) < *cap)
    }
}

impl AccountRotator {
    pub async fn set_vendor_spend_reader(&self, reader: VendorSpendReader) {
        let mut month = self.month.lock().await;
        month.vendor.reader = Some(reader);
        month.vendor.readable = false;
        self.read_vendor_locked(&mut month, false).await;
    }

    pub(super) async fn read_vendor_locked(&self, month: &mut month::MonthState, preserve: bool) {
        if let Some(reader) = month.vendor.reader.clone() {
            match reader(month.window.clone()).await {
                Ok(mut spend) => {
                    if preserve {
                        for (vendor, previous) in &month.vendor.spend {
                            let current = spend.entry(vendor.clone()).or_default();
                            current.spent_cents = current.spent_cents.max(previous.spent_cents);
                        }
                    }
                    month.vendor.spend = spend;
                    month.vendor.readable = true;
                }
                Err(_) => month.vendor.readable = false,
            }
        }
        self.apply_vendor_locked(month).await;
    }

    pub(super) async fn apply_vendor_locked(&self, month: &month::MonthState) {
        for account in self.accounts.write().await.iter_mut() {
            account.vendor_budget_blocked = account.auth_method == AuthMethod::ApiKey && !month.vendor.allows(&account.provider);
        }
    }

    /// Dispatch can observe ledger spend from other processes or ambient keys.
    /// Publish only an exhausted cap, never reseed a healthy live counter while
    /// another request may still be between its ledger write and on_success.
    pub async fn note_vendor_cap_reached(&self, provider: &str, cap: u64) {
        let mut month = self.checked_month(Utc::now()).await;
        let spend = month.vendor.spend.entry(vendor_id(provider).into()).or_default();
        spend.spent_cents = spend.spent_cents.max(cap);
        self.apply_vendor_locked(&month).await;
    }

    pub async fn note_vendor_ledger_unavailable(&self) {
        let mut month = self.checked_month(Utc::now()).await;
        month.vendor.readable = false;
        self.apply_vendor_locked(&month).await;
    }

    pub async fn vendor_budget_refused(&self, provider: &str) -> bool {
        !self.checked_month(Utc::now()).await.vendor.allows(provider)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn fixture(section: &str) -> (tempfile::TempDir, AccountRotator) {
        let home = tempfile::tempdir().unwrap();
        let config: toml::Table = format!("{section}\n[account_loading]\ninherit_host_credentials = false\n\
            [[accounts]]\nid = 'a'\nprovider = 'openai'\napi_key = 'test-key'\n\
            [[accounts]]\nid = 'b'\nprovider = 'openai'\napi_key = 'test-key-b'\n").parse().unwrap();
        let rotator = AccountRotator::new(RotationStrategy::Priority, 60);
        rotator.load_from_config_table(home.path(), &config).await.unwrap();
        (home, rotator)
    }

    #[tokio::test]
    async fn vendor_cap_blocks_metered_accounts() {
        let (_home, rotator) = fixture("[vendor_budgets.openai]\nmonthly_cents = 10").await;
        rotator.on_success("a", 6).await;
        rotator.on_success("b", 4).await;
        assert!(rotator.status().await.iter().all(|a| !a.is_available));
        assert!(rotator.select_for_provider("openai").await.is_none());
        rotator.set_vendor_spend_reader(Arc::new(|_| Box::pin(async {
            Ok(BTreeMap::from([("openai".into(), VendorSpend { spent_cents: 10, subscription_tokens: 999 })]))
        }))).await;
        rotator.backfill_month(Ok(HashMap::new())).await;
        assert!(rotator.vendor_budget_refused("openai").await);
    }

    #[tokio::test]
    async fn vendor_cap_ignores_subscription() {
        let (_home, rotator) = fixture("[vendor_budgets.openai]\nmonthly_cents = 0").await;
        {
            let mut accounts = rotator.accounts.write().await;
            accounts[0].auth_method = AuthMethod::OAuth;
            accounts[0].oauth_token = Some("subscription-token".into());
        }
        rotator.on_success("a", 100).await;
        let status = rotator.status().await;
        assert!(status[0].is_available);
        assert!(!status[1].is_available);
        assert_eq!(rotator.month.lock().await.vendor.spend.get("openai").map_or(0, |s| s.spent_cents), 0);
    }

    #[tokio::test]
    async fn vendor_cap_external_spend_preserves_subscription() {
        let (_home, rotator) = fixture("[vendor_budgets.openai]\nmonthly_cents = 10").await;
        {
            let mut accounts = rotator.accounts.write().await;
            accounts[0].auth_method = AuthMethod::OAuth;
            accounts[0].oauth_token = Some("subscription-token".into());
        }
        rotator.note_vendor_cap_reached("openai", 10).await;
        let status = rotator.status().await;
        assert!(status[0].is_available);
        assert!(status[0].budget_detail.is_none());
        assert!(!status[1].is_available);
        rotator.on_success("a", 100).await;
        assert!(!rotator.status().await[1].is_available);
        rotator.note_vendor_ledger_unavailable().await;
        assert!(rotator.status().await[0].is_available);
    }

    #[tokio::test]
    async fn vendor_budget_unreadable_blocks_metered() {
        let (_home, rotator) = fixture("vendor_budgets = 42").await;
        assert!(rotator.status().await.iter().all(|a| !a.is_available));
        assert!(rotator.vendor_budget_refused("openai").await);
    }

    #[tokio::test]
    async fn no_section_means_no_cap() {
        let (_home, rotator) = fixture("").await;
        rotator.on_success("a", 1_000_000).await;
        assert!(rotator.status().await.iter().all(|a| a.is_available));
        assert!(!rotator.vendor_budget_refused("openai").await);
    }
}
