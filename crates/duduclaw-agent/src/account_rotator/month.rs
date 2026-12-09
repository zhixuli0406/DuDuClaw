//! Calendar-month accounting. The gateway supplies the persistent ledger reader.
use super::*;
use chrono::{Datelike, NaiveDate, TimeZone};
use std::{future::Future, pin::Pin};

pub type SpendReader = Arc<dyn Fn(BudgetMonth) -> Pin<Box<dyn Future<Output = Result<HashMap<String, u64>, String>> + Send>> + Send + Sync>;

/// Half-open UTC interval for one month in the configured (or host) timezone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetMonth {
    pub month_key: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

impl BudgetMonth {
    pub fn at(now: DateTime<Utc>, timezone: Option<chrono_tz::Tz>) -> Self {
        match timezone {
            Some(tz) => Self::in_zone(now, tz),
            None => Self::in_zone(now, chrono::Local),
        }
    }

    fn in_zone<T: TimeZone>(now: DateTime<Utc>, tz: T) -> Self {
        let local = now.with_timezone(&tz);
        let (year, month) = (local.year(), local.month());
        let next = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
        // Some zones change offset at midnight. Choose the first representable
        // instant of the date, and the earlier instant when midnight repeats.
        let boundary = |year, month| {
            let date = NaiveDate::from_ymd_opt(year, month, 1).unwrap();
            let midnight = date.and_hms_opt(0, 0, 0).unwrap();
            (0..=1440).find_map(|minute| tz.from_local_datetime(
                &(midnight + chrono::Duration::minutes(minute))).earliest())
                .expect("calendar month has a representable boundary").with_timezone(&Utc)
        };
        Self { month_key: format!("{year:04}-{month:02}"),
            start: boundary(year, month), end: boundary(next.0, next.1) }
    }
}

pub(super) struct MonthState {
    pub timezone: Option<chrono_tz::Tz>,
    pub window: BudgetMonth,
    pub reader: Option<SpendReader>,
    pub readable: bool,
}
impl Default for MonthState {
    fn default() -> Self {
        Self { timezone: None, window: BudgetMonth::at(Utc::now(), None), reader: None, readable: true }
    }
}
impl MonthState {
    pub fn allows(&self, account: &Account) -> bool {
        self.readable || account.auth_method == AuthMethod::OAuth || account.monthly_budget_cents == u64::MAX
    }
}

/// Legacy `[[accounts]]` remains supported. `[accounts] budget_timezone` uses
/// `[[accounts.entries]]`, because TOML cannot make `accounts` both array and table.
pub fn account_entries(config: &toml::Table) -> Option<&Vec<toml::Value>> {
    let value = config.get("accounts")?;
    value.as_array().or_else(|| value.get("entries")?.as_array())
}

pub fn account_entries_mut(config: &mut toml::Table) -> Option<&mut Vec<toml::Value>> {
    let value = config.entry("accounts").or_insert_with(|| toml::Value::Array(Vec::new()));
    if value.is_table() {
        value.as_table_mut()?.entry("entries").or_insert_with(|| toml::Value::Array(Vec::new())).as_array_mut()
    } else { value.as_array_mut() }
}

pub fn configured_timezone(config: &toml::Table) -> Result<Option<chrono_tz::Tz>, String> {
    let Some(value) = config.get("accounts").and_then(|v| v.as_table()).and_then(|v| v.get("budget_timezone")) else { return Ok(None); };
    value.as_str().and_then(|name| name.parse().ok()).map(Some)
        .ok_or_else(|| "Invalid accounts.budget_timezone (expected IANA timezone); previous configuration retained".into())
}

impl AccountRotator {
    /// A rejected capped pool cannot be bypassed through an ambient API key.
    pub async fn budget_refused(&self, provider: &str) -> bool {
        let month = self.checked_month(Utc::now()).await;
        let accounts = self.accounts.read().await;
        let api: Vec<_> = accounts.iter().filter(|a| a.provider == provider && a.auth_method == AuthMethod::ApiKey).collect();
        api.iter().any(|a| a.monthly_budget_cents != u64::MAX
            && (!month.allows(a) || a.spent_this_month >= a.monthly_budget_cents))
            && !api.iter().any(|a| a.is_available() && month.allows(a))
    }

    /// Install before publishing the rotator. Unreadable spend never becomes zero.
    pub async fn set_spend_reader(&self, reader: SpendReader) {
        let mut month = self.month.lock().await;
        month.reader = Some(reader);
        month.readable = false;
        self.read_month_locked(&mut month, false).await;
    }

    /// Check the month boundary and retry failed reads from the gateway lock
    /// holder's hourly task. A healthy live counter must not be reseeded while
    /// a completed request is between its ledger write and on_success charge.
    pub async fn refresh_month(&self) {
        let mut month = self.checked_month(Utc::now()).await;
        if !month.readable { self.read_month_locked(&mut month, true).await; }
    }

    pub(super) async fn read_month_locked(&self, month: &mut MonthState, preserve: bool) {
        let Some(reader) = month.reader.clone() else { return; };
        let result = reader(month.window.clone()).await;
        if result.is_err() { warn!("Account spend ledger unavailable; capped API accounts suspended"); }
        self.apply_backfill_locked(month, result, preserve).await;
    }

    /// Map irreversible ledger account log ids back to configured account ids.
    pub async fn backfill_month(&self, spend: Result<HashMap<String, u64>, String>) {
        let mut month = self.checked_month(Utc::now()).await;
        self.apply_backfill_locked(&mut month, spend, false).await;
    }

    async fn apply_backfill_locked(&self, month: &mut MonthState,
        spend: Result<HashMap<String, u64>, String>, preserve: bool) {
        month.readable = spend.is_ok();
        let Ok(spend) = spend else { return; };
        for account in self.accounts.write().await.iter_mut() {
            let cents = if account.auth_method == AuthMethod::ApiKey {
                spend.get(&account_log_id(&account.id)).copied().unwrap_or(0)
            } else { 0 };
            account.spent_this_month = if preserve { account.spent_this_month.max(cents) } else { cents };
        }
    }

    pub(super) async fn checked_month(&self, now: DateTime<Utc>) -> tokio::sync::MutexGuard<'_, MonthState> {
        let mut month = self.month.lock().await;
        let window = BudgetMonth::at(now, month.timezone);
        if month.window != window {
            for account in self.accounts.write().await.iter_mut() { account.spent_this_month = 0; }
            month.window = window;
            // A calendar change is not evidence that an unreadable ledger healed.
        }
        month
    }
}
