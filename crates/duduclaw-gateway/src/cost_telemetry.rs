//! Cost telemetry for tracking Claude API token usage and cache efficiency.
//!
//! Collects per-request token usage from Claude CLI stream-json output,
//! persists to SQLite, and provides cache efficiency analytics.
//!
//! Key metric: `cache_efficiency = cache_read / (input + cache_read + cache_creation)`
//! - < 30%: cache severely broken, consider switching API path
//! - 30-50%: normal but optimizable
//! - > 50%: healthy
//!
//! Reference: <https://cablate.com/articles/reverse-engineer-claude-agent-sdk-hidden-token-cost/>

pub const RETENTION_DAYS: u64 = 30;

use duduclaw_llm::{ModelRegistry, NormalizedUsage};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

tokio::task_local! {
    /// Set by a producer that had to estimate a call's usage (a streamed
    /// response without a usage chunk); read by the runtime dispatcher when it
    /// records the call (`usage_estimated` column).
    pub static USAGE_ESTIMATED: std::sync::Arc<std::sync::atomic::AtomicBool>;
}

/// Flag the current runtime call's usage as estimated (no-op outside one).
pub fn mark_usage_estimated() {
    let _ = USAGE_ESTIMATED.try_with(|f| f.store(true, std::sync::atomic::Ordering::Relaxed));
}

/// Credential attribution for one charged call. Managed ids are irreversible
/// digests because configured ids can contain email addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountAttribution {
    pub account_id: Option<String>,
    pub runtime: Option<String>,
    pub vendor: Option<String>,
    pub billing: String,
}

impl Default for AccountAttribution {
    fn default() -> Self {
        Self { account_id: None, runtime: None, vendor: None, billing: "unknown".into() }
    }
}

impl AccountAttribution {
    pub fn managed(id: &str, vendor: &str, method: &duduclaw_agent::account_rotator::AuthMethod, runtime: &str) -> Self {
        Self {
            account_id: Some(duduclaw_agent::account_rotator::account_log_id(id)),
            runtime: Some(runtime.into()), vendor: Some(vendor.into()),
            billing: if *method == duduclaw_agent::account_rotator::AuthMethod::ApiKey { "metered" } else { "subscription" }.into(),
        }
    }

    pub fn host(runtime: &str, vendor: &str, metered: bool) -> Self {
        Self {
            account_id: Some(if metered { format!("env:{vendor}") } else { format!("cli:{runtime}") }),
            runtime: Some(runtime.into()), vendor: Some(vendor.into()),
            billing: if metered { "metered" } else { "subscription" }.into(),
        }
    }
}

tokio::task_local! {
    pub static USAGE_ACCOUNT: std::sync::Mutex<AccountAttribution>;
}

pub fn usage_account() -> AccountAttribution {
    USAGE_ACCOUNT.try_with(|a| a.lock().unwrap_or_else(|e| e.into_inner()).clone())
        .unwrap_or_else(|_| AccountAttribution { billing: "unknown".into(), ..Default::default() })
}

pub fn set_usage_account(account: AccountAttribution) {
    let _ = USAGE_ACCOUNT.try_with(|a| *a.lock().unwrap_or_else(|e| e.into_inner()) = account);
}

/// A prior failed leg's credential must never be attached to a fallback.
pub fn answering_account(runtime: &str) -> AccountAttribution {
    let account = usage_account();
    if account.runtime.as_deref() == Some(runtime) { return account; }
    let vendor = match runtime {
        "claude" => "anthropic", "codex" => "openai", "grok" => "xai",
        "qwen" => "qwen", "kimi" => "moonshot", "vibe" => "mistral",
        "copilot" | "cursor" | "kiro" | "opencode" => runtime,
        _ => return AccountAttribution { runtime: Some(runtime.into()), ..Default::default() },
    };
    // No matching runtime attribution was recorded; use the legacy host identity.
    let metered = matches!(runtime, "codex" | "grok")
        && duduclaw_core::provider_env::resolve_env_key(vendor).is_some();
    AccountAttribution::host(runtime, vendor, metered)
}

pub async fn with_usage_account<F: std::future::Future>(account: AccountAttribution, future: F) -> F::Output {
    USAGE_ACCOUNT.scope(std::sync::Mutex::new(account), future).await
}

/// Raw token usage extracted from Claude CLI `stream-json` result events.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub output_tokens: u64,
}

impl TokenUsage {
    /// Cache efficiency ratio: `cache_read / (input + cache_read + cache_creation)`.
    ///
    /// Returns 0.0 when no tokens were consumed.
    pub fn cache_efficiency(&self) -> f64 {
        let total = self.input_tokens + self.cache_read_tokens + self.cache_creation_tokens;
        if total == 0 {
            return 0.0;
        }
        self.cache_read_tokens as f64 / total as f64
    }

    /// Total input tokens (all categories combined).
    pub fn total_input(&self) -> u64 {
        self.input_tokens + self.cache_read_tokens + self.cache_creation_tokens
    }

    /// Estimated cost savings from prompt caching (stored cents; historical name).
    ///
    /// Without caching, all cache_read_tokens would be full-price input tokens.
    /// Savings = cache_read_tokens * (full_price - cached_price) per token.
    /// Sonnet 4.6: full=$3/M, cached=$0.30/M → savings = cache_read * $2.70/M
    pub fn cache_savings_millicents(&self) -> u64 {
        // $2.70 per million tokens saved = 270 cents per million
        // = 0.00027 cents per token
        (self.cache_read_tokens as f64 * 0.27 / 1000.0) as u64
    }

    /// Whether the total input is approaching the 200K price cliff.
    ///
    /// Anthropic doubles input pricing when input exceeds 200K tokens.
    /// We warn at 180K to allow time for compression.
    ///
    /// Legacy model-agnostic check — prefer [`near_price_cliff_for`], which
    /// derives the threshold from the model registry and only falls back to
    /// the fixed 180K for unknown models.
    pub fn is_near_price_cliff(&self) -> bool {
        self.total_input() > 180_000
    }

    /// Estimated cost for API key usage — LEGACY Sonnet-only fallback.
    ///
    /// Pricing (Sonnet 4.6 baseline):
    /// - Input: $3/M tokens ($6/M above 200K)
    /// - Cache read: $0.30/M tokens
    /// - Cache creation: $3.75/M tokens
    /// - Output: $15/M tokens ($22.50/M above 200K input)
    ///
    /// Unit note: the constants below are cents-per-MTok, so the returned
    /// value (and every stored `cost_millicents` row) has historically been
    /// in CENTS despite the name — `monthly_budget_cents` and the dashboard
    /// (÷100 → dollars) both rely on that scale. [`cost_for`] keeps registry
    /// results on the same scale for comparability.
    ///
    /// Prefer [`cost_for`], which prices known models from the registry and
    /// only routes unknown models here (behavior-compatible fallback).
    pub fn estimated_cost_millicents(&self) -> u64 {
        let above_200k = self.total_input() > 200_000;

        let input_rate = if above_200k { 600 } else { 300 }; // per M tokens, in cents
        let cache_read_rate = 30; // $0.30/M
        let cache_creation_rate = 375; // $3.75/M
        let output_rate = if above_200k { 2250 } else { 1500 }; // per M tokens

        let cost = |tokens: u64, rate: u64| -> u64 {
            (tokens * rate + 500_000) / 1_000_000 // round to nearest
        };

        cost(self.input_tokens, input_rate)
            + cost(self.cache_read_tokens, cache_read_rate)
            + cost(self.cache_creation_tokens, cache_creation_rate)
            + cost(self.output_tokens, output_rate)
    }

    /// Parse from a serde_json `usage` object in Claude CLI stream-json output.
    pub fn from_json(value: &serde_json::Value) -> Option<Self> {
        Some(Self {
            input_tokens: value.get("input_tokens")?.as_u64()?,
            cache_read_tokens: value
                .get("cache_read_input_tokens")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            cache_creation_tokens: value
                .get("cache_creation_input_tokens")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            output_tokens: value
                .get("output_tokens")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
        })
    }
}

// ---------------------------------------------------------------------------
// Model registry — per-model pricing (duduclaw-llm)
// ---------------------------------------------------------------------------

static MODEL_REGISTRY: std::sync::OnceLock<ModelRegistry> = std::sync::OnceLock::new();

/// Build the pricing registry: vendored seed + optional user override.
fn build_model_registry(override_path: Option<&Path>) -> ModelRegistry {
    let mut registry = ModelRegistry::vendored();
    if let Some(path) = override_path {
        match registry.load_override(path) {
            Ok(0) => {}
            Ok(n) => info!(merged = n, ?path, "model pricing override merged"),
            Err(e) => warn!(
                error = %e, ?path,
                "model pricing override failed to load — using vendored table"
            ),
        }
    }
    registry
}

/// Global model/pricing registry. `init_telemetry` seeds it with the
/// `~/.duduclaw/models.toml` override; if something reads pricing before
/// startup init (tests, early callers) it lazily falls back to the vendored
/// seed only.
pub(crate) fn model_registry() -> &'static ModelRegistry {
    MODEL_REGISTRY.get_or_init(|| build_model_registry(None))
}

/// Map gateway [`TokenUsage`] onto the registry's [`NormalizedUsage`].
///
/// `reasoning_tokens` is 0 by construction: `TokenUsage` has no reasoning
/// field, so multi-provider callers (claude_runner W2 path) fold provider
/// reasoning tokens into `output_tokens` BEFORE recording — reasoning bills
/// at the output rate either way, so the fold is cost-neutral.
fn to_normalized(usage: &TokenUsage) -> NormalizedUsage {
    NormalizedUsage {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_read_tokens: usage.cache_read_tokens,
        cache_write_tokens: usage.cache_creation_tokens,
        reasoning_tokens: 0,
    }
}

/// Cost of `usage` for `model`, in the legacy telemetry unit (cents —
/// see [`TokenUsage::estimated_cost_millicents`] unit note).
///
/// - Model known to the registry → duduclaw-llm cost math (per-model rates,
///   price cliffs, cache read/write pricing). The registry returns true
///   millicents ($1/MTok = 100_000), converted ÷1000 (rounded) to stay on
///   the same scale as historical rows and `monthly_budget_cents`.
/// - Unknown model → legacy hardcoded Sonnet constants, byte-for-byte the
///   pre-registry behavior (debug-logged once per model id).
pub fn cost_for(model: &str, usage: &TokenUsage) -> u64 {
    let registry = model_registry();
    match registry.get(model) {
        Some(info) => {
            let true_millicents = registry.cost_millicents(&to_normalized(usage), info);
            (true_millicents + 500) / 1000
        }
        None => {
            log_unknown_model_once(model);
            usage.estimated_cost_millicents()
        }
    }
}

/// Model-aware price-cliff proximity check.
///
/// - Registry model WITH a cliff → warn above 90% of its threshold
///   (Anthropic/Gemini 200K → 180K, matching the legacy margin).
/// - Registry model WITHOUT a cliff (e.g. DeepSeek) → never near a cliff.
/// - Unknown model → legacy fixed 180K check.
pub fn near_price_cliff_for(model: &str, usage: &TokenUsage) -> bool {
    match model_registry().get(model) {
        Some(info) => match info.price_cliff {
            Some(cliff) => {
                let warn_at = cliff.threshold_tokens - cliff.threshold_tokens / 10;
                usage.total_input() > warn_at
            }
            None => false,
        },
        None => usage.is_near_price_cliff(),
    }
}

/// Debug-log an unknown model id exactly once per process (avoids flooding
/// the log on every request for the same unregistered model).
fn log_unknown_model_once(model: &str) {
    static LOGGED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    let set = LOGGED.get_or_init(Default::default);
    if let Ok(mut guard) = set.lock() {
        if guard.insert(model.to_string()) {
            debug!(
                model,
                "model not in pricing registry — falling back to legacy Sonnet rates"
            );
        }
    }
}

/// The type of request that triggered the API call.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RequestType {
    Chat,
    Evolution,
    Cron,
    Dispatch,
}

impl RequestType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Evolution => "evolution",
            Self::Cron => "cron",
            Self::Dispatch => "dispatch",
        }
    }
}

impl std::fmt::Display for RequestType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A single cost record persisted to SQLite.
#[derive(Debug, Clone, Serialize)]
pub struct CostRecord {
    pub agent_id: String,
    pub request_type: String,
    pub model: String,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub output_tokens: u64,
    pub cache_efficiency: f64,
    pub cost_millicents: u64,
    /// Redundant with `cache_efficiency` — kept for SQLite schema compatibility.
    /// Both are computed from `TokenUsage::cache_efficiency()`.
    pub cache_hit_rate: f64,
    /// Estimated savings from prompt caching (stored cents; historical name).
    pub cache_savings_millicents: u64,
    pub created_at: String,
    /// WP5: whether the prompt-compression pipeline rewrote this request's
    /// history before sending.
    pub compressed: bool,
    /// WP5: comma-joined compression stage names that ran (empty when
    /// `compressed` is false).
    pub compression_stages: String,
    pub account_id: Option<String>,
    pub runtime: Option<String>,
    pub vendor: Option<String>,
    pub billing: String,
}

/// Aggregated cost summary for a time window.
#[derive(Debug, Clone, Default, Serialize)]
pub struct CostSummary {
    pub period: String,
    pub total_requests: u64,
    pub total_input_tokens: u64,
    pub total_cache_read_tokens: u64,
    pub total_cache_creation_tokens: u64,
    pub total_output_tokens: u64,
    pub avg_cache_efficiency: f64,
    pub total_cost_millicents: u64,
    /// Redundant with `avg_cache_efficiency` — kept for SQLite schema compatibility.
    /// Both are computed from `TokenUsage::cache_efficiency()`.
    pub avg_cache_hit_rate: f64,
    /// Total estimated savings from prompt caching (stored cents; historical name).
    pub total_cache_savings_millicents: u64,
}

/// Per-agent summary with cache health indicator.
#[derive(Debug, Clone, Serialize)]
pub struct AgentCostSummary {
    pub agent_id: String,
    pub summary: CostSummary,
    /// "healthy" (>50%), "normal" (30-50%), "degraded" (<30%)
    pub cache_health: String,
}

/// Per-user cost aggregate (WP6). `user_id` is `"(system)"` for non-attributed
/// traffic (sub-agent dispatch, evolution, utility calls).
#[derive(Debug, Clone, Serialize)]
pub struct UserCostSummary {
    pub user_id: String,
    pub total_requests: u64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_cost_millicents: u64,
}

/// One per-model cost aggregate row (WP-A2).
///
/// Answers "which model is the money going to?", which no existing rollup
/// could: every aggregation was by agent / user / day, even though
/// `token_usage` has carried a `model` column since the schema's first
/// version. Rows with an empty `model` (pre-model-column history, and CLI
/// paths that never reported one) bucket under `"(unknown)"` — never guessed.
#[derive(Debug, Clone, Serialize)]
pub struct ModelCostRow {
    pub model: String,
    pub requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    /// Summed stored per-row cost, in the legacy telemetry unit (cents — see
    /// [`TokenUsage::estimated_cost_millicents`]'s unit note). Same column and
    /// therefore the same pricing path as every sibling rollup: cost is
    /// computed ONCE per row at record time by [`cost_for`], never re-derived
    /// here.
    pub cost_millicents: u64,
    /// `cost_millicents / 100.0` — a pure unit conversion of the field above,
    /// exposed because the dashboard and MCP consumers want dollars and
    /// should not each re-implement the (misnamed) cents scale.
    pub cost_usd: f64,
    /// Unweighted mean of the per-request `cache_efficiency` column, matching
    /// [`CostSummary::avg_cache_efficiency`] and the `cache_health` thresholds
    /// derived from it. Deliberately NOT a token-weighted ratio — the sibling
    /// rollups use the plain average and a second dialect would make the two
    /// views disagree for the same window.
    pub cache_efficiency: f64,
}

/// Measured spend for one team role and answering model. Legacy rows whose
/// role was never recorded are deliberately absent from this view.
#[derive(Debug, Clone, Serialize)]
pub struct RoleCostRow {
    pub role: String,
    pub model: String,
    pub requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cost_millicents: u64,
    pub cost_usd: f64,
}

/// One per-agent per-day row of the O4 `multi_vs_single` report.
#[derive(Debug, Clone, Serialize)]
pub struct MultiVsSingleRow {
    pub agent_id: String,
    /// ISO date (YYYY-MM-DD, UTC).
    pub day: String,
    /// Cost of delegated work (`request_type = 'dispatch'`), legacy unit.
    pub dispatch_cost_millicents: u64,
    pub dispatch_requests: u64,
    /// Cost of direct replies (`request_type = 'chat'`), legacy unit.
    pub direct_cost_millicents: u64,
    pub direct_requests: u64,
}

/// O4 report: delegated-work cost vs direct-reply cost, per agent per day
/// (see [`CostTelemetry::multi_vs_single`] for the honest granularity note,
/// carried in `granularity_note` so API consumers see it too).
#[derive(Debug, Clone, Serialize)]
pub struct MultiVsSingleReport {
    pub period: String,
    pub granularity_note: String,
    pub total_dispatch_cost_millicents: u64,
    pub total_dispatch_requests: u64,
    pub total_direct_cost_millicents: u64,
    pub total_direct_requests: u64,
    pub rows: Vec<MultiVsSingleRow>,
}

/// The honest-attribution disclaimer embedded in every `multi_vs_single`
/// report (arXiv:2604.02460).
pub const MULTI_VS_SINGLE_GRANULARITY_NOTE: &str = "granularity = per-agent per-day (dispatch vs chat request_type); true per-episode \
     linkage is not derivable from token_usage rows (no message/turn id recorded). \
     Reference: arXiv:2604.02460 — at equal token budgets a single agent often beats \
     multi-agent systems; delegate only parallelizable independent work.";

/// Render the one-line zh-TW delegation-cost advisory appended to spawn tool
/// responses (O4). Pure — testable without a DB. Inputs are window totals in
/// the legacy telemetry unit (cents; see the unit note on
/// [`TokenUsage::estimated_cost_millicents`]).
pub fn render_delegation_advisory(dispatch_cost: u64, direct_cost: u64, hours: u64) -> String {
    format!(
        "📊 成本提示(近 {hours}h):委派工作 ${:.2}、直接回覆 ${:.2}。等量 token 預算下單一代理常較划算(arXiv:2604.02460),委派適用於可平行的獨立子任務。",
        dispatch_cost as f64 / 100.0,
        direct_cost as f64 / 100.0,
    )
}

// ---------------------------------------------------------------------------
// CostTelemetry — SQLite-backed analytics
// ---------------------------------------------------------------------------

/// TTL for the in-memory cost-pressure flag (#6.3, 2026-05-09).
///
/// When an agent crosses the 200 K price-cliff, we mark it as "under
/// cost pressure" so prompt builders can route the next request through
/// the LLMLingua-2 / meta-token compression path (future work — the
/// flag is the foundation observability layer for that). 1 hour gives
/// the agent a window to either self-correct or stay flagged through
/// follow-up turns; longer would risk sticking the flag past the
/// problem.
pub const COST_PRESSURE_TTL: std::time::Duration = std::time::Duration::from_secs(3600);

/// Persistent cost telemetry engine backed by SQLite.
///
/// Thread-safe via internal Mutex on the connection.
pub struct CostTelemetry {
    conn: Mutex<Connection>,
    db_path: PathBuf,
    /// Per-agent timestamp of the last 200K price-cliff trip. Used as a
    /// TTL'd "under cost pressure" flag — see `is_under_cost_pressure`.
    /// Sync `std::sync::Mutex` because every reader is fast and we want
    /// to hand the lock back to whoever asks (prompt builders are sync
    /// through their existing call sites).
    cost_pressure_flags:
        std::sync::Mutex<std::collections::HashMap<String, chrono::DateTime<chrono::Utc>>>,
}

/// Read-only account spend aggregation. Stored costs are already US cents.
fn month_spend(conn: &Connection, month: &duduclaw_agent::account_rotator::BudgetMonth)
    -> Result<std::collections::HashMap<String, u64>, String> {
    let mut statement = conn.prepare("SELECT account_id, SUM(cost_millicents), MIN(cost_millicents)
        FROM token_usage WHERE billing = 'metered' AND account_id IS NOT NULL
        AND julianday(created_at) >= julianday(?1) AND julianday(created_at) < julianday(?2)
        GROUP BY account_id").map_err(|e| format!("read account spend: {e}"))?;
    let rows = statement.query_map(params![month.start.to_rfc3339(), month.end.to_rfc3339()], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?))
    }).map_err(|e| format!("read account spend: {e}"))?;
    let mut spend = std::collections::HashMap::new();
    for row in rows {
        let (id, cents, minimum) = row.map_err(|e| format!("read account spend: {e}"))?;
        if minimum < 0 { return Err("invalid negative account spend".into()); }
        spend.insert(id, u64::try_from(cents).map_err(|_| "invalid account spend".to_string())?);
    }
    Ok(spend)
}

/// Wire every production rotator, including standalone discovery, to its own
/// home's existing ledger. Never create an empty database to hide a read error.
pub(crate) async fn seed_account_spend(rotator: &duduclaw_agent::account_rotator::AccountRotator, home: &Path) {
    let vendor_home = home.to_path_buf();
    rotator.set_vendor_spend_reader(std::sync::Arc::new(move |month| {
        let home = vendor_home.clone();
        Box::pin(async move { crate::vendor_budget::read_spend(&home, month).await })
    })).await;
    let path = home.join("cost_telemetry.db");
    rotator.set_spend_reader(std::sync::Arc::new(move |month| {
        let path = path.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                // A fresh home has no spend yet. Inspect the entry itself so a
                // dangling symlink or metadata error still fails closed.
                match std::fs::symlink_metadata(&path) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(std::collections::HashMap::new()),
                    Err(e) => return Err(format!("inspect account spend ledger: {e}")),
                    Ok(_) => {}
                }
                let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX)
                    .map_err(|e| format!("open account spend ledger: {e}"))?;
                month_spend(&conn, &month)
            }).await.map_err(|_| "account spend reader failed".to_string())?
        })
    })).await;
}

impl CostTelemetry {
    pub async fn metered_spend_by_account(&self, month: &duduclaw_agent::account_rotator::BudgetMonth)
        -> Result<std::collections::HashMap<String, u64>, String> {
        month_spend(&*self.conn.lock().await, month)
    }

    /// Open (or create) the telemetry database and initialize the schema.
    pub fn new(db_path: &Path) -> Result<Self, String> {
        let conn = Connection::open(db_path).map_err(|e| format!("open telemetry db: {e}"))?;

        Self::init_schema(&conn)?;

        info!(?db_path, "CostTelemetry initialized");
        Ok(Self {
            conn: Mutex::new(conn),
            db_path: db_path.to_path_buf(),
            cost_pressure_flags: std::sync::Mutex::new(std::collections::HashMap::new()),
        })
    }

    /// Read an existing ledger without creating it or initializing its schema.
    /// A missing database is normal for a home that has not incurred costs.
    pub(crate) async fn summary_existing(
        db_path: &Path,
        hours_ago: u64,
    ) -> Result<Option<CostSummary>, String> {
        let conn = match Connection::open_with_flags(
            db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) {
            Ok(conn) => conn,
            Err(error) => {
                if !db_path
                    .try_exists()
                    .map_err(|e| format!("inspect existing telemetry db: {e}"))?
                {
                    return Ok(None);
                }
                return Err(format!("open existing telemetry db: {error}"));
            }
        };
        let reader = Self {
            conn: Mutex::new(conn),
            db_path: db_path.to_path_buf(),
            cost_pressure_flags: std::sync::Mutex::new(std::collections::HashMap::new()),
        };
        reader.summary_global(hours_ago).await.map(Some)
    }

    /// Mark `agent_id` as currently under cost pressure. Called from
    /// [`Self::record`] when a request trips the 200 K price cliff so
    /// prompt builders know to engage compression next turn.
    fn mark_cost_pressure(&self, agent_id: &str) {
        if let Ok(mut guard) = self.cost_pressure_flags.lock() {
            guard.insert(agent_id.to_string(), chrono::Utc::now());
        }
    }

    /// `true` when `agent_id` has tripped the 200K cliff within
    /// `COST_PRESSURE_TTL`. Stale entries are pruned lazily on read so
    /// the map can't grow unbounded. Used by prompt builders (future
    /// step) to route through prompt compression.
    pub fn is_under_cost_pressure(&self, agent_id: &str) -> bool {
        let mut guard = match self.cost_pressure_flags.lock() {
            Ok(g) => g,
            Err(_) => return false,
        };
        let now = chrono::Utc::now();
        let cutoff = now - chrono::Duration::from_std(COST_PRESSURE_TTL).unwrap();
        // Lazy purge — bounded by the per-agent count, not by call rate.
        guard.retain(|_, ts| *ts >= cutoff);
        guard.contains_key(agent_id)
    }

    fn init_schema(conn: &Connection) -> Result<(), String> {
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
            PRAGMA busy_timeout=5000;

            CREATE TABLE IF NOT EXISTS token_usage (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                agent_id TEXT NOT NULL,
                request_type TEXT NOT NULL,
                model TEXT NOT NULL DEFAULT '',
                input_tokens INTEGER NOT NULL DEFAULT 0,
                cache_read_tokens INTEGER NOT NULL DEFAULT 0,
                cache_creation_tokens INTEGER NOT NULL DEFAULT 0,
                output_tokens INTEGER NOT NULL DEFAULT 0,
                cache_efficiency REAL NOT NULL DEFAULT 0.0,
                cost_millicents INTEGER NOT NULL DEFAULT 0,
                cache_hit_rate REAL NOT NULL DEFAULT 0.0,
                cache_savings_millicents INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_token_usage_agent_time
                ON token_usage(agent_id, created_at);

            CREATE INDEX IF NOT EXISTS idx_token_usage_time
                ON token_usage(created_at);",
        )
        .map_err(|e| format!("init telemetry schema: {e}"))?;

        // WP6 per-user/channel and team-stage per-role/task attribution.
        // Idempotent — an "duplicate column name" error on an already-migrated
        // DB is expected and ignored (same pattern as the memory crate).
        for stmt in [
            "ALTER TABLE token_usage ADD COLUMN user_id TEXT",
            "ALTER TABLE token_usage ADD COLUMN channel TEXT",
            "ALTER TABLE token_usage ADD COLUMN role TEXT",
            "ALTER TABLE token_usage ADD COLUMN episode_id TEXT",
        ] {
            if let Err(e) = conn.execute(stmt, []) {
                let msg = e.to_string();
                if !msg.contains("duplicate column name") {
                    return Err(format!("token_usage migration failed: {e}"));
                }
            }
        }
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_token_usage_user_time
                ON token_usage(user_id, created_at);
             CREATE INDEX IF NOT EXISTS idx_token_usage_episode_role
                ON token_usage(episode_id, role, created_at);",
        )
        .map_err(|e| format!("token_usage user index: {e}"))?;

        // WP5 additive migration (2607.12161): per-request compression
        // observability. Idempotent — same "duplicate column name" ignore
        // pattern as the WP6 migration above.
        for stmt in [
            "ALTER TABLE token_usage ADD COLUMN compressed INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE token_usage ADD COLUMN compression_stages TEXT NOT NULL DEFAULT ''",
        ] {
            if let Err(e) = conn.execute(stmt, []) {
                let msg = e.to_string();
                if !msg.contains("duplicate column name") {
                    return Err(format!("token_usage compression migration failed: {e}"));
                }
            }
        }

        // Thinking display (2026-10): a streamed openai-compat call whose
        // provider sent no usage chunk is recorded from a token estimate and
        // flagged here (1), never silently as 0. Same idempotent pattern.
        if let Err(e) = conn.execute(
            "ALTER TABLE token_usage ADD COLUMN usage_estimated INTEGER NOT NULL DEFAULT 0",
            [],
        ) {
            let msg = e.to_string();
            if !msg.contains("duplicate column name") {
                return Err(format!("token_usage usage_estimated migration failed: {e}"));
            }
        }

        // A1-3 ledger (2026-09-30): per-round cost attribution for goal-loop
        // dispatches (`crate::runtime::GOAL_ROUND_ATTRIBUTION`). Nullable,
        // additive; same "duplicate column name" ignore pattern as above.
        if let Err(e) = conn.execute("ALTER TABLE token_usage ADD COLUMN round INTEGER", []) {
            let msg = e.to_string();
            if !msg.contains("duplicate column name") {
                return Err(format!("token_usage round migration failed: {e}"));
            }
        }

        Self::token_usage_account_v188(conn)?;

        // Ephemeral-agent parent attribution (2026-07): `eph-<uuid>` scaffolds
        // record their parent here at scaffold time (see
        // `crate::ephemeral::scaffold` → [`record_ephemeral_parent`]). Raw
        // `token_usage` rows stay truthful under the eph id; reports
        // ([`CostTelemetry::all_agents_summary`],
        // [`CostTelemetry::multi_vs_single`]) JOIN this table to fold eph
        // spend into "<parent> (ephemeral)".
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS ephemeral_parents (
                eph_id TEXT PRIMARY KEY,
                parent_id TEXT NOT NULL,
                created_at TEXT NOT NULL
            );",
        )
        .map_err(|e| format!("ephemeral_parents table: {e}"))?;
        conn.execute("CREATE INDEX IF NOT EXISTS idx_ephemeral_parent ON ephemeral_parents(parent_id)", [])
            .map_err(|e| format!("ephemeral parent index: {e}"))?;
        Ok(())
    }

    /// M88-C1: additive and repeatable on both new and existing ledgers.
    fn token_usage_account_v188(conn: &Connection) -> Result<(), String> {
        for stmt in [
            "ALTER TABLE token_usage ADD COLUMN account_id TEXT",
            "ALTER TABLE token_usage ADD COLUMN runtime TEXT",
            "ALTER TABLE token_usage ADD COLUMN vendor TEXT",
            "ALTER TABLE token_usage ADD COLUMN billing TEXT NOT NULL DEFAULT 'unknown'",
        ] {
            if let Err(e) = conn.execute(stmt, []) {
                if !e.to_string().contains("duplicate column name") {
                    return Err(format!("token_usage_account_v188: {e}"));
                }
            }
        }
        conn.execute_batch("CREATE INDEX IF NOT EXISTS idx_token_usage_account_time ON token_usage(account_id, created_at);
            CREATE INDEX IF NOT EXISTS idx_token_usage_vendor_time ON token_usage(vendor, created_at);")
            .map_err(|e| format!("token_usage_account_v188 indexes: {e}"))
    }

    pub async fn record_account(&self, account: AccountAttribution, agent_id: &str,
        request_type: RequestType, model: &str, usage: &TokenUsage) {
        set_usage_account(account.clone());
        with_usage_account(account, self.record(agent_id, request_type, model, usage)).await;
    }

    /// Record a single API call's token usage (no user/channel attribution).
    /// Thin wrapper over [`Self::record_attributed`] for callers that don't have
    /// a human user (sub-agent dispatch, evolution, utility calls).
    /// [`Self::record`] or [`Self::record_team_role`] for usage that was
    /// estimated rather than reported by the provider (`usage_estimated`
    /// column = 1).
    pub async fn record_estimated(
        &self,
        agent_id: &str,
        request_type: RequestType,
        model: &str,
        usage: &TokenUsage,
        role: Option<(&str, &str)>,
    ) {
        let attribution = crate::runtime::ROLE_COST_ATTRIBUTION
            .try_with(Clone::clone)
            .ok();
        let (role, episode) = match role {
            Some((r, e)) => (Some(r), Some(e)),
            None => (
                attribution.as_ref().map(|a| a.role),
                attribution.as_ref().map(|a| a.episode_id.as_str()),
            ),
        };
        self.record_with_role(
            agent_id, request_type, model, usage, None, None, false, "", role, episode, true,
        )
        .await;
    }

    pub async fn record(
        &self,
        agent_id: &str,
        request_type: RequestType,
        model: &str,
        usage: &TokenUsage,
    ) {
        let attribution = crate::runtime::ROLE_COST_ATTRIBUTION
            .try_with(Clone::clone)
            .ok();
        self.record_with_role(
            agent_id,
            request_type,
            model,
            usage,
            None,
            None,
            false,
            "",
            attribution.as_ref().map(|a| a.role),
            attribution.as_ref().map(|a| a.episode_id.as_str()),
            false,
        )
        .await;
    }

    /// Record a provider-priced media call in the existing cost ledger.
    /// `cost_cents` uses the ledger's historical CENTS unit, despite its column
    /// name. This skips token-model fallback pricing (e.g. Whisper is billed by
    /// audio duration). Return persistence failures so the producer can report
    /// an incomplete audit trail instead of claiming successful accounting.
    #[allow(clippy::too_many_arguments)]
    pub async fn record_priced(
        &self,
        agent_id: &str,
        request_type: RequestType,
        model: &str,
        usage: &TokenUsage,
        cost_cents: u64,
        usage_estimated: bool,
        episode_id: Option<&str>,
    ) -> Result<(), String> {
        let goal_round = crate::runtime::GOAL_ROUND_ATTRIBUTION
            .try_with(Clone::clone).ok();
        let episode_id = episode_id.or(goal_round.as_ref().map(|g| g.episode_id.as_str()));
        let round = goal_round.as_ref().and_then(|g| g.round);
        let account = usage_account();
        let efficiency = usage.cache_efficiency();
        let conn = self.conn.lock().await;
        conn.execute(
            "INSERT INTO token_usage
             (agent_id, request_type, model, input_tokens, cache_read_tokens,
              cache_creation_tokens, output_tokens, cache_efficiency, cost_millicents,
              cache_hit_rate, cache_savings_millicents, created_at,
              compressed, compression_stages, episode_id, round, usage_estimated, account_id, runtime, vendor, billing)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?8, 0, ?10, 0, '', ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            params![agent_id, request_type.as_str(), model, usage.input_tokens,
                usage.cache_read_tokens, usage.cache_creation_tokens, usage.output_tokens,
                efficiency, cost_cents, chrono::Utc::now().to_rfc3339(), episode_id,
                round, usage_estimated as i64, account.account_id, account.runtime, account.vendor, account.billing],
        ).map_err(|e| format!("record priced media usage: {e}"))?;
        Ok(())
    }

    /// Record a single API call's token usage, attributing it to a specific end
    /// user and channel where known (WP6 — "which employee spent this?").
    /// `user_id` / `channel` are optional so non-channel callers keep working.
    pub async fn record_attributed(
        &self,
        agent_id: &str,
        request_type: RequestType,
        model: &str,
        usage: &TokenUsage,
        user_id: Option<&str>,
        channel: Option<&str>,
    ) {
        self.record_attributed_with_compression(
            agent_id,
            request_type,
            model,
            usage,
            user_id,
            channel,
            false,
            "",
        )
        .await;
    }

    /// Full recorder with WP5 compression observability. `compressed`
    /// marks whether the prompt-compression pipeline actually rewrote the
    /// history sent for this request; `stages` is a comma-joined list of
    /// the stage names that ran (pass `""` when `compressed` is false).
    ///
    /// [`Self::record`] / [`Self::record_attributed`] keep their original
    /// signatures and delegate here with `compressed=false` — every
    /// existing caller stays byte-identical.
    #[allow(clippy::too_many_arguments)]
    pub async fn record_attributed_with_compression(
        &self,
        agent_id: &str,
        request_type: RequestType,
        model: &str,
        usage: &TokenUsage,
        user_id: Option<&str>,
        channel: Option<&str>,
        compressed: bool,
        stages: &str,
    ) {
        self.record_with_role(
            agent_id,
            request_type,
            model,
            usage,
            user_id,
            channel,
            compressed,
            stages,
            None,
            None,
            false,
        )
        .await;
    }

    /// Record measured usage for one team stage. `episode_id` is the task id;
    /// callers must supply a canonical role and the answering model, never a
    /// configured-but-unobserved model. Legacy rows retain NULL attribution.
    pub async fn record_team_role(
        &self,
        agent_id: &str,
        request_type: RequestType,
        role: &str,
        episode_id: &str,
        model: &str,
        usage: &TokenUsage,
    ) {
        self.record_with_role(
            agent_id,
            request_type,
            model,
            usage,
            None,
            None,
            false,
            "",
            Some(role),
            Some(episode_id),
            false,
        )
        .await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn record_with_role(
        &self,
        agent_id: &str,
        request_type: RequestType,
        model: &str,
        usage: &TokenUsage,
        user_id: Option<&str>,
        channel: Option<&str>,
        compressed: bool,
        stages: &str,
        role: Option<&str>,
        episode_id: Option<&str>,
        usage_estimated: bool,
    ) {
        let account = usage_account();
        let now = chrono::Utc::now().to_rfc3339();
        // A1-3 ledger: a goal-loop dispatch carries its task id / round in a
        // task-local. An explicit `episode_id` (team role) wins; the goal
        // scope only fills what is missing. Absent scope ⇒ both stay as
        // before (NULL).
        let goal_round = crate::runtime::GOAL_ROUND_ATTRIBUTION
            .try_with(Clone::clone)
            .ok();
        let episode_id = episode_id.or(goal_round.as_ref().map(|g| g.episode_id.as_str()));
        let round: Option<i64> = goal_round.as_ref().and_then(|g| g.round);
        let efficiency = usage.cache_efficiency();
        let cost = if account.billing == "subscription" { 0 } else { cost_for(model, usage) };
        let cache_hit_rate = usage.cache_efficiency();
        let cache_savings = usage.cache_savings_millicents();

        // WP5 cache-break detection: capture the agent's most recent
        // cache_efficiency BEFORE inserting this row, so "previous" means
        // the prior request, not this one. Best-effort — a read failure
        // (e.g. brand-new agent with no rows yet) just skips the check.
        let prev_efficiency: Option<f64> = if compressed {
            let conn = self.conn.lock().await;
            conn.query_row(
                "SELECT cache_efficiency FROM token_usage
                 WHERE agent_id = ?1 ORDER BY id DESC LIMIT 1",
                params![agent_id],
                |row| row.get(0),
            )
            .ok()
        } else {
            None
        };

        let conn = self.conn.lock().await;
        let result = conn.execute(
            "INSERT INTO token_usage
             (agent_id, request_type, model, input_tokens, cache_read_tokens,
              cache_creation_tokens, output_tokens, cache_efficiency, cost_millicents,
              cache_hit_rate, cache_savings_millicents, created_at, user_id, channel,
              compressed, compression_stages, role, episode_id, round, usage_estimated, account_id, runtime, vendor, billing)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24)",
            params![
                agent_id,
                request_type.as_str(),
                model,
                usage.input_tokens,
                usage.cache_read_tokens,
                usage.cache_creation_tokens,
                usage.output_tokens,
                efficiency,
                cost,
                cache_hit_rate,
                cache_savings,
                now,
                user_id,
                channel,
                compressed as i64,
                stages,
                role,
                episode_id,
                round,
                usage_estimated as i64,
                account.account_id, account.runtime, account.vendor, account.billing,
            ],
        );
        drop(conn);

        if let Err(e) = result {
            warn!(error = %e, "Failed to record token usage");
            return;
        }

        // WP5 (2607.12161): a compressed request whose cache efficiency
        // craters right after a previously-healthy row for the same agent
        // is the cache-break signature the paper describes — compression
        // likely rewrote content inside the cached prefix, forcing a full
        // rebuild instead of the incremental cache-read it expected.
        if compressed && efficiency < 0.1 && prev_efficiency.is_some_and(|prev| prev > 0.5) {
            warn!(
                agent_id,
                stages,
                cache_efficiency = %format!("{:.1}%", efficiency * 100.0),
                prev_cache_efficiency = %format!("{:.1}%", prev_efficiency.unwrap_or(0.0) * 100.0),
                "compression likely broke cache prefix"
            );
            crate::metrics::global_metrics().prompt_compression_cache_break_suspect();
        }

        // Log warnings for anomalies
        if cache_hit_rate < 0.3 && usage.total_input() > 1000 {
            warn!(
                agent_id,
                cache_hit_rate = %format!("{:.1}%", cache_hit_rate * 100.0),
                cache_creation = usage.cache_creation_tokens,
                "Low cache hit rate — consider stabilizing system prompt prefix"
            );
        }

        if near_price_cliff_for(model, usage) {
            warn!(
                agent_id,
                model,
                total_input = usage.total_input(),
                "Approaching long-context price cliff — input pricing will increase"
            );
            // #6.3 (2026-05-09): turn the warn into an actionable event.
            // Mark the agent for compression-mode routing on the next
            // request, and persist a `cost_pressure` row to evolution.db
            // so dashboards can plot pressure history alongside silence
            // breakers / GVU triggers.
            self.mark_cost_pressure(agent_id);
            spawn_evolution_event_write(
                &self.db_path,
                agent_id.to_string(),
                usage.total_input(),
                request_type.as_str().to_string(),
            );
        }

        info!(
            agent_id,
            request_type = request_type.as_str(),
            input = usage.input_tokens,
            cache_read = usage.cache_read_tokens,
            cache_write = usage.cache_creation_tokens,
            output = usage.output_tokens,
            cache_eff = format!("{:.1}%", efficiency * 100.0),
            cost_mc = cost,
            cache_savings_mc = cache_savings,
            "Token usage recorded"
        );
    }

    /// Global cost summary for a time window.
    ///
    /// `hours_ago`: how far back to look (e.g., 1 = last hour, 24 = last day).
    pub async fn summary_global(&self, hours_ago: u64) -> Result<CostSummary, String> {
        self.summary_global_cutoff(cutoff_time(hours_ago), format!("last_{hours_ago}h")).await
    }
    /// Exact inclusive UTC boundary, using the same aggregation as hourly totals.
    pub async fn summary_global_since(&self, since: chrono::DateTime<chrono::Utc>) -> Result<CostSummary, String> {
        self.summary_global_cutoff(since.to_rfc3339(), format!("since:{}", since.to_rfc3339())).await
    }
    async fn summary_global_cutoff(&self, cutoff: String, period: String) -> Result<CostSummary, String> {
        let conn = self.conn.lock().await;

        conn.query_row(
            "SELECT
                COUNT(*),
                COALESCE(SUM(input_tokens), 0),
                COALESCE(SUM(cache_read_tokens), 0),
                COALESCE(SUM(cache_creation_tokens), 0),
                COALESCE(SUM(output_tokens), 0),
                COALESCE(AVG(cache_efficiency), 0.0),
                COALESCE(SUM(cost_millicents), 0),
                COALESCE(AVG(cache_hit_rate), 0.0),
                COALESCE(SUM(cache_savings_millicents), 0)
             FROM token_usage
             WHERE created_at >= ?1",
            params![cutoff],
            |row| {
                Ok(CostSummary {
                    period,
                    total_requests: safe_u64(row.get::<_, i64>(0)?),
                    total_input_tokens: safe_u64(row.get::<_, i64>(1)?),
                    total_cache_read_tokens: safe_u64(row.get::<_, i64>(2)?),
                    total_cache_creation_tokens: safe_u64(row.get::<_, i64>(3)?),
                    total_output_tokens: safe_u64(row.get::<_, i64>(4)?),
                    avg_cache_efficiency: row.get(5)?,
                    total_cost_millicents: safe_u64(row.get::<_, i64>(6)?),
                    avg_cache_hit_rate: row.get(7)?,
                    total_cache_savings_millicents: safe_u64(row.get::<_, i64>(8)?),
                })
            },
        )
        .map_err(|e| format!("summary_global: {e}"))
    }

    /// Spend for a budget owner and its ephemeral descendants. Starting at a
    /// child also includes its parent and siblings, so cloning a budget cannot
    /// reset the allowance. UNION makes malformed cyclic mappings terminate.
    /// Returns CENTS: `cost_millicents` is the historical column name, not its unit.
    pub async fn budget_spent_millicents(&self, agent_id: &str, hours: u64) -> Result<u64, String> {
        let conn = self.conn.lock().await;
        conn.query_row(
            "WITH RECURSIVE family(id) AS (
                SELECT ?1
                UNION
                SELECT ep.parent_id FROM ephemeral_parents ep JOIN family f ON ep.eph_id = f.id
                UNION
                SELECT ep.eph_id FROM ephemeral_parents ep JOIN family f ON ep.parent_id = f.id
             )
             SELECT COALESCE(SUM(cost_millicents), 0) FROM token_usage
             WHERE agent_id IN (SELECT id FROM family) AND created_at >= ?2",
            params![agent_id, cutoff_time(hours)],
            |row| row.get::<_, i64>(0),
        ).map(safe_u64).map_err(|e| format!("budget spend: {e}"))
    }

    /// Per-agent cost summary for a time window.
    pub async fn summary_by_agent(
        &self,
        agent_id: &str,
        hours_ago: u64,
    ) -> Result<AgentCostSummary, String> {
        let cutoff = cutoff_time(hours_ago);
        let period = format!("last_{hours_ago}h");
        let conn = self.conn.lock().await;

        let summary = conn
            .query_row(
                "SELECT
                    COUNT(*),
                    COALESCE(SUM(input_tokens), 0),
                    COALESCE(SUM(cache_read_tokens), 0),
                    COALESCE(SUM(cache_creation_tokens), 0),
                    COALESCE(SUM(output_tokens), 0),
                    COALESCE(AVG(cache_efficiency), 0.0),
                    COALESCE(SUM(cost_millicents), 0),
                    COALESCE(AVG(cache_hit_rate), 0.0),
                    COALESCE(SUM(cache_savings_millicents), 0)
                 FROM token_usage
                 WHERE agent_id = ?1 AND created_at >= ?2",
                params![agent_id, cutoff],
                |row| {
                    Ok(CostSummary {
                        period,
                        total_requests: safe_u64(row.get::<_, i64>(0)?),
                        total_input_tokens: safe_u64(row.get::<_, i64>(1)?),
                        total_cache_read_tokens: safe_u64(row.get::<_, i64>(2)?),
                        total_cache_creation_tokens: safe_u64(row.get::<_, i64>(3)?),
                        total_output_tokens: safe_u64(row.get::<_, i64>(4)?),
                        avg_cache_efficiency: row.get(5)?,
                        total_cost_millicents: safe_u64(row.get::<_, i64>(6)?),
                        avg_cache_hit_rate: row.get(7)?,
                        total_cache_savings_millicents: safe_u64(row.get::<_, i64>(8)?),
                    })
                },
            )
            .map_err(|e| format!("summary_by_agent: {e}"))?;

        let cache_health = if summary.avg_cache_efficiency > 0.5 {
            "healthy"
        } else if summary.avg_cache_efficiency > 0.3 {
            "normal"
        } else {
            "degraded"
        }
        .to_string();

        Ok(AgentCostSummary {
            agent_id: agent_id.to_string(),
            summary,
            cache_health,
        })
    }

    /// List all agents with their cost summaries, sorted by total cost descending.
    ///
    /// Ephemeral attribution (2026-07): rows recorded under an `eph-<uuid>`
    /// agent id that has a mapping in `ephemeral_parents` (written at
    /// scaffold time, see [`record_ephemeral_parent`]) are folded into a
    /// single `"<parent> (ephemeral)"` bucket instead of proliferating one
    /// meaningless row per scaffold. Unmapped eph ids stay raw (honest —
    /// never guessed). Raw `token_usage` rows are untouched.
    pub async fn all_agents_summary(
        &self,
        hours_ago: u64,
    ) -> Result<Vec<AgentCostSummary>, String> {
        let cutoff = cutoff_time(hours_ago);
        let period = format!("last_{hours_ago}h");
        let conn = self.conn.lock().await;

        let mut stmt = conn
            .prepare(
                "SELECT
                    CASE WHEN ep.parent_id IS NOT NULL
                         THEN ep.parent_id || ' (ephemeral)'
                         ELSE tu.agent_id END AS attributed_agent,
                    COUNT(*),
                    COALESCE(SUM(tu.input_tokens), 0),
                    COALESCE(SUM(tu.cache_read_tokens), 0),
                    COALESCE(SUM(tu.cache_creation_tokens), 0),
                    COALESCE(SUM(tu.output_tokens), 0),
                    COALESCE(AVG(tu.cache_efficiency), 0.0),
                    COALESCE(SUM(tu.cost_millicents), 0),
                    COALESCE(AVG(tu.cache_hit_rate), 0.0),
                    COALESCE(SUM(tu.cache_savings_millicents), 0)
                 FROM token_usage tu
                 LEFT JOIN ephemeral_parents ep ON tu.agent_id = ep.eph_id
                 WHERE tu.created_at >= ?1
                 GROUP BY attributed_agent
                 ORDER BY SUM(tu.cost_millicents) DESC",
            )
            .map_err(|e| format!("all_agents_summary prepare: {e}"))?;

        let rows = stmt
            .query_map(params![cutoff], |row| {
                let agent_id: String = row.get(0)?;
                let avg_eff: f64 = row.get(6)?;
                let cache_health = if avg_eff > 0.5 {
                    "healthy"
                } else if avg_eff > 0.3 {
                    "normal"
                } else {
                    "degraded"
                }
                .to_string();

                Ok(AgentCostSummary {
                    agent_id,
                    summary: CostSummary {
                        period: period.clone(),
                        total_requests: safe_u64(row.get::<_, i64>(1)?),
                        total_input_tokens: safe_u64(row.get::<_, i64>(2)?),
                        total_cache_read_tokens: safe_u64(row.get::<_, i64>(3)?),
                        total_cache_creation_tokens: safe_u64(row.get::<_, i64>(4)?),
                        // L10: clamp via safe_u64 like the sibling fields — a raw
                        // `as u64` cast of a negative i64 wraps to a huge value.
                        total_output_tokens: safe_u64(row.get::<_, i64>(5)?),
                        avg_cache_efficiency: avg_eff,
                        total_cost_millicents: safe_u64(row.get::<_, i64>(7)?),
                        avg_cache_hit_rate: row.get(8)?,
                        total_cache_savings_millicents: safe_u64(row.get::<_, i64>(9)?),
                    },
                    cache_health,
                })
            })
            .map_err(|e| format!("all_agents_summary query: {e}"))?;

        let mut result = Vec::new();
        for row in rows {
            result.push(row.map_err(|e| format!("all_agents_summary row: {e}"))?);
        }
        Ok(result)
    }

    /// Per-user cost summary over a time window (WP6 — the boss's "which
    /// employee is spending?" view). Rows with a NULL `user_id` (non-channel
    /// traffic: sub-agent dispatch, evolution) are bucketed under `"(system)"`.
    /// Sorted by total cost descending.
    pub async fn summary_by_user(&self, hours_ago: u64) -> Result<Vec<UserCostSummary>, String> {
        let cutoff = cutoff_time(hours_ago);
        let conn = self.conn.lock().await;
        let mut stmt = conn
            .prepare(
                "SELECT
                    COALESCE(user_id, '(system)') AS uid,
                    COUNT(*),
                    COALESCE(SUM(input_tokens + cache_read_tokens + cache_creation_tokens), 0),
                    COALESCE(SUM(output_tokens), 0),
                    COALESCE(SUM(cost_millicents), 0)
                 FROM token_usage
                 WHERE created_at >= ?1
                 GROUP BY uid
                 ORDER BY SUM(cost_millicents) DESC",
            )
            .map_err(|e| format!("summary_by_user prepare: {e}"))?;
        let rows = stmt
            .query_map(params![cutoff], |row| {
                Ok(UserCostSummary {
                    user_id: row.get(0)?,
                    total_requests: safe_u64(row.get::<_, i64>(1)?),
                    total_input_tokens: safe_u64(row.get::<_, i64>(2)?),
                    total_output_tokens: safe_u64(row.get::<_, i64>(3)?),
                    total_cost_millicents: safe_u64(row.get::<_, i64>(4)?),
                })
            })
            .map_err(|e| format!("summary_by_user query: {e}"))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| format!("summary_by_user row: {e}"))?);
        }
        Ok(out)
    }

    /// Per-model cost rollup (WP-A2) — "which model is the spend going to?".
    ///
    /// `agent_id`: `Some` narrows to one agent (raw `token_usage.agent_id`, no
    /// ephemeral folding — this view answers a model question, not an org
    /// question), `None` aggregates every agent.
    /// `since_unix`: inclusive lower bound as a Unix timestamp (seconds).
    /// Values that cannot be represented as a UTC instant are treated as the
    /// epoch, i.e. "all history", rather than silently returning nothing.
    ///
    /// Sorted by cost descending. Cost is the summed stored `cost_millicents`
    /// column, exactly like [`Self::summary_global`] / [`Self::summary_by_agent`]
    /// / [`Self::all_agents_summary`] — there is no second pricing path.
    pub async fn summary_by_model(
        &self,
        agent_id: Option<&str>,
        since_unix: i64,
    ) -> Result<Vec<ModelCostRow>, String> {
        // `created_at` is stored as RFC3339 UTC text, so the cutoff has to be
        // the same shape for the lexicographic `>=` comparison every sibling
        // query relies on.
        let cutoff = chrono::DateTime::from_timestamp(since_unix, 0)
            .unwrap_or_else(|| chrono::DateTime::<chrono::Utc>::UNIX_EPOCH)
            .to_rfc3339();
        let conn = self.conn.lock().await;

        // Two literal statements rather than a `WHERE (?2 IS NULL OR ...)`
        // trick so the `(agent_id, created_at)` index is usable in the narrowed
        // case and the SQL of each path is readable on its own.
        let sql = if agent_id.is_some() {
            "SELECT
                CASE WHEN model IS NULL OR TRIM(model) = '' THEN '(unknown)' ELSE model END AS m,
                COUNT(*),
                COALESCE(SUM(input_tokens), 0),
                COALESCE(SUM(output_tokens), 0),
                COALESCE(SUM(cache_read_tokens), 0),
                COALESCE(SUM(cache_creation_tokens), 0),
                COALESCE(SUM(cost_millicents), 0),
                COALESCE(AVG(cache_efficiency), 0.0)
             FROM token_usage
             WHERE created_at >= ?1 AND agent_id = ?2
             GROUP BY m
             ORDER BY SUM(cost_millicents) DESC, m ASC"
        } else {
            "SELECT
                CASE WHEN model IS NULL OR TRIM(model) = '' THEN '(unknown)' ELSE model END AS m,
                COUNT(*),
                COALESCE(SUM(input_tokens), 0),
                COALESCE(SUM(output_tokens), 0),
                COALESCE(SUM(cache_read_tokens), 0),
                COALESCE(SUM(cache_creation_tokens), 0),
                COALESCE(SUM(cost_millicents), 0),
                COALESCE(AVG(cache_efficiency), 0.0)
             FROM token_usage
             WHERE created_at >= ?1
             GROUP BY m
             ORDER BY SUM(cost_millicents) DESC, m ASC"
        };

        let mut stmt = conn
            .prepare(sql)
            .map_err(|e| format!("summary_by_model prepare: {e}"))?;

        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<ModelCostRow> {
            let cost_millicents = safe_u64(row.get::<_, i64>(6)?);
            Ok(ModelCostRow {
                model: row.get(0)?,
                requests: safe_u64(row.get::<_, i64>(1)?),
                input_tokens: safe_u64(row.get::<_, i64>(2)?),
                output_tokens: safe_u64(row.get::<_, i64>(3)?),
                cache_read_tokens: safe_u64(row.get::<_, i64>(4)?),
                cache_creation_tokens: safe_u64(row.get::<_, i64>(5)?),
                cost_millicents,
                cost_usd: cost_millicents as f64 / 100.0,
                cache_efficiency: row.get(7)?,
            })
        };

        let rows = match agent_id {
            Some(a) => stmt.query_map(params![cutoff, a], map_row),
            None => stmt.query_map(params![cutoff], map_row),
        }
        .map_err(|e| format!("summary_by_model query: {e}"))?;

        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| format!("summary_by_model row: {e}"))?);
        }
        Ok(out)
    }

    /// Per-role spend from measured team-stage rows. `episode_id` narrows to
    /// one task when supplied; NULL role rows are never assigned by guesswork.
    pub async fn summary_by_role(
        &self,
        episode_id: Option<&str>,
        since_unix: i64,
    ) -> Result<Vec<RoleCostRow>, String> {
        let cutoff = chrono::DateTime::from_timestamp(since_unix, 0)
            .unwrap_or_else(|| chrono::DateTime::<chrono::Utc>::UNIX_EPOCH)
            .to_rfc3339();
        let conn = self.conn.lock().await;
        let mut stmt = conn
            .prepare(
                "SELECT role, model, COUNT(*), COALESCE(SUM(input_tokens), 0),
                    COALESCE(SUM(output_tokens), 0), COALESCE(SUM(cache_read_tokens), 0),
                    COALESCE(SUM(cost_millicents), 0)
             FROM token_usage
             WHERE created_at >= ?1 AND role IS NOT NULL AND role != ''
               AND (?2 IS NULL OR episode_id = ?2)
             GROUP BY role, model
             ORDER BY SUM(cost_millicents) DESC, role, model",
            )
            .map_err(|e| format!("summary_by_role prepare: {e}"))?;
        let rows = stmt
            .query_map(params![cutoff, episode_id], |row| {
                let cost_millicents = safe_u64(row.get::<_, i64>(6)?);
                Ok(RoleCostRow {
                    role: row.get(0)?,
                    model: row.get(1)?,
                    requests: safe_u64(row.get::<_, i64>(2)?),
                    input_tokens: safe_u64(row.get::<_, i64>(3)?),
                    output_tokens: safe_u64(row.get::<_, i64>(4)?),
                    cache_read_tokens: safe_u64(row.get::<_, i64>(5)?),
                    cost_millicents,
                    cost_usd: cost_millicents as f64 / 100.0,
                })
            })
            .map_err(|e| format!("summary_by_role query: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("summary_by_role row: {e}"))
    }

    /// Recent cost records (for debugging / dashboard).
    pub async fn recent_records(&self, limit: u32) -> Result<Vec<CostRecord>, String> {
        let conn = self.conn.lock().await;

        let mut stmt = conn
            .prepare(
                "SELECT agent_id, request_type, model, input_tokens, cache_read_tokens,
                        cache_creation_tokens, output_tokens, cache_efficiency,
                        cost_millicents, cache_hit_rate, cache_savings_millicents, created_at,
                        compressed, compression_stages, account_id, runtime, vendor, billing
                 FROM token_usage
                 ORDER BY id DESC
                 LIMIT ?1",
            )
            .map_err(|e| format!("recent_records prepare: {e}"))?;

        let rows = stmt
            .query_map(params![limit], |row| {
                Ok(CostRecord {
                    agent_id: row.get(0)?,
                    request_type: row.get(1)?,
                    model: row.get(2)?,
                    input_tokens: safe_u64(row.get::<_, i64>(3)?),
                    cache_read_tokens: safe_u64(row.get::<_, i64>(4)?),
                    cache_creation_tokens: row.get::<_, i64>(5)? as u64,
                    output_tokens: safe_u64(row.get::<_, i64>(6)?),
                    cache_efficiency: row.get(7)?,
                    cost_millicents: safe_u64(row.get::<_, i64>(8)?),
                    cache_hit_rate: row.get(9)?,
                    cache_savings_millicents: safe_u64(row.get::<_, i64>(10)?),
                    created_at: row.get(11)?,
                    compressed: row.get::<_, i64>(12)? != 0,
                    compression_stages: row.get(13)?,
                    account_id: row.get(14)?, runtime: row.get(15)?,
                    vendor: row.get(16)?, billing: row.get(17)?,
                })
            })
            .map_err(|e| format!("recent_records query: {e}"))?;

        let mut result = Vec::new();
        for row in rows {
            result.push(row.map_err(|e| format!("recent_records row: {e}"))?);
        }
        Ok(result)
    }

    /// Recent records for exactly the supplied directory ids, newest first.
    /// Reject oversized sets rather than silently returning a partial department.
    pub async fn recent_records_for_agents(
        &self,
        agents: &[String],
        limit: u32,
    ) -> Result<Vec<CostRecord>, String> {
        if agents.is_empty() { return Ok(Vec::new()); }
        // Leave room for LIMIT even on SQLite builds with a 999-variable cap.
        if agents.len() > 998 {
            return Err("recent_records_for_agents: too many agents (maximum 998)".into());
        }
        let placeholders = vec!["?"; agents.len()].join(", ");
        let sql = format!(
            "SELECT agent_id, request_type, model, input_tokens, cache_read_tokens,
                    cache_creation_tokens, output_tokens, cache_efficiency,
                    cost_millicents, cache_hit_rate, cache_savings_millicents, created_at,
                    compressed, compression_stages, account_id, runtime, vendor, billing
             FROM token_usage
             WHERE agent_id IN ({placeholders})
             ORDER BY id DESC
             LIMIT ?"
        );
        let bindings = agents.iter().cloned().map(rusqlite::types::Value::Text)
            .chain(std::iter::once(rusqlite::types::Value::Integer(i64::from(limit))));
        let conn = self.conn.lock().await;
        let mut stmt = conn.prepare(&sql)
            .map_err(|e| format!("recent_records_for_agents prepare: {e}"))?;

        let rows = stmt
            .query_map(rusqlite::params_from_iter(bindings), |row| {
                Ok(CostRecord {
                    agent_id: row.get(0)?,
                    request_type: row.get(1)?,
                    model: row.get(2)?,
                    input_tokens: safe_u64(row.get::<_, i64>(3)?),
                    cache_read_tokens: safe_u64(row.get::<_, i64>(4)?),
                    cache_creation_tokens: safe_u64(row.get::<_, i64>(5)?),
                    output_tokens: safe_u64(row.get::<_, i64>(6)?),
                    cache_efficiency: row.get(7)?,
                    cost_millicents: safe_u64(row.get::<_, i64>(8)?),
                    cache_hit_rate: row.get(9)?,
                    cache_savings_millicents: safe_u64(row.get::<_, i64>(10)?),
                    created_at: row.get(11)?,
                    compressed: row.get::<_, i64>(12)? != 0,
                    compression_stages: row.get(13)?,
                    account_id: row.get(14)?, runtime: row.get(15)?,
                    vendor: row.get(16)?, billing: row.get(17)?,
                })
            })
            .map_err(|e| format!("recent_records_for_agents query: {e}"))?;

        let mut result = Vec::new();
        for row in rows {
            result.push(row.map_err(|e| format!("recent_records_for_agents row: {e}"))?);
        }
        Ok(result)
    }

    /// Per-day total spend (millicents) for `agent_id` over the last `days`
    /// days, oldest first. Days with no spend are omitted (the returned series
    /// is the set of active days); callers treating it as a baseline should use
    /// the values, not calendar positions. Used by burn-rate anomaly detection.
    pub async fn daily_cost_millicents(
        &self,
        agent_id: &str,
        days: u64,
    ) -> Result<Vec<u64>, String> {
        Ok(self
            .daily_cost_series(agent_id, days)
            .await?
            .into_iter()
            .map(|(_day, cents)| cents)
            .collect())
    }

    /// Same series as [`daily_cost_millicents`](Self::daily_cost_millicents)
    /// but **labelled** with each day's `YYYY-MM-DD` key, oldest first.
    ///
    /// The labels matter to burn-rate anomaly detection (D12): the baseline is
    /// "the days before today", and since days with no spend are omitted, the
    /// last element is only today's spend when the agent actually spent
    /// something today. Reading the last element blind would treat an old
    /// quiet day as "today" and could flag an agent that spent nothing.
    pub async fn daily_cost_series(
        &self,
        agent_id: &str,
        days: u64,
    ) -> Result<Vec<(String, u64)>, String> {
        let cutoff = (chrono::Utc::now() - chrono::Duration::days(days as i64)).to_rfc3339();
        let conn = self.conn.lock().await;
        let mut stmt = conn
            .prepare(
                "SELECT substr(created_at, 1, 10) AS day,
                        COALESCE(SUM(cost_millicents), 0)
                 FROM token_usage
                 WHERE agent_id = ?1 AND created_at >= ?2
                 GROUP BY day
                 ORDER BY day ASC",
            )
            .map_err(|e| format!("daily_cost prepare: {e}"))?;
        let rows = stmt
            .query_map(params![agent_id, cutoff], |row| {
                Ok((row.get::<_, String>(0)?, safe_u64(row.get::<_, i64>(1)?)))
            })
            .map_err(|e| format!("daily_cost query: {e}"))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("daily_cost row: {e}"))?);
        }
        Ok(out)
    }

    /// O4 — honest multi-agent vs single-agent cost accounting
    /// (arXiv:2604.02460: at equal token budgets a single agent often beats
    /// multi-agent systems; delegation only pays off for parallelizable,
    /// independent sub-work). This report makes DuDuClaw's multi-agent
    /// features carry their real price tag — "academic honesty as product
    /// trust".
    ///
    /// **Attribution granularity (honest limits):** `token_usage` rows carry
    /// `agent_id` + `request_type` + timestamp but NO bus message / turn /
    /// episode id, so a true per-"orchestration episode" rollup (one
    /// delegation/fork burst attributable to one root task) is NOT derivable
    /// from the current data. This report therefore aggregates at the best
    /// available granularity: **per-agent per-day, delegated work
    /// (`request_type = 'dispatch'`) vs direct replies (`'chat'`)** — plus
    /// window totals. That answers "how much of this agent's spend came from
    /// being delegated to vs answering users directly", not "what did episode
    /// X cost end-to-end". Rows for `evolution`/`cron` traffic are excluded
    /// from both buckets (they are neither delegation nor direct replies).
    pub async fn multi_vs_single(&self, days: u64) -> Result<MultiVsSingleReport, String> {
        let clamped = days.clamp(1, 365);
        let cutoff = (chrono::Utc::now() - chrono::Duration::days(clamped as i64)).to_rfc3339();
        let conn = self.conn.lock().await;

        // Ephemeral attribution: same `ephemeral_parents` fold as
        // `all_agents_summary` — mapped `eph-*` rows report as
        // "<parent> (ephemeral)", unmapped ones stay raw.
        let mut stmt = conn
            .prepare(
                "SELECT
                    CASE WHEN ep.parent_id IS NOT NULL
                         THEN ep.parent_id || ' (ephemeral)'
                         ELSE tu.agent_id END AS attributed_agent,
                    substr(tu.created_at, 1, 10) AS day,
                    COALESCE(SUM(CASE WHEN tu.request_type = 'dispatch' THEN tu.cost_millicents ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN tu.request_type = 'dispatch' THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN tu.request_type = 'chat' THEN tu.cost_millicents ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN tu.request_type = 'chat' THEN 1 ELSE 0 END), 0)
                 FROM token_usage tu
                 LEFT JOIN ephemeral_parents ep ON tu.agent_id = ep.eph_id
                 WHERE tu.created_at >= ?1 AND tu.request_type IN ('dispatch', 'chat')
                 GROUP BY attributed_agent, day
                 ORDER BY day ASC, attributed_agent ASC",
            )
            .map_err(|e| format!("multi_vs_single prepare: {e}"))?;

        let mapped = stmt
            .query_map(params![cutoff], |row| {
                Ok(MultiVsSingleRow {
                    agent_id: row.get(0)?,
                    day: row.get(1)?,
                    dispatch_cost_millicents: safe_u64(row.get::<_, i64>(2)?),
                    dispatch_requests: safe_u64(row.get::<_, i64>(3)?),
                    direct_cost_millicents: safe_u64(row.get::<_, i64>(4)?),
                    direct_requests: safe_u64(row.get::<_, i64>(5)?),
                })
            })
            .map_err(|e| format!("multi_vs_single query: {e}"))?;

        let mut rows = Vec::new();
        for r in mapped {
            rows.push(r.map_err(|e| format!("multi_vs_single row: {e}"))?);
        }

        let mut report = MultiVsSingleReport {
            period: format!("last_{clamped}d"),
            granularity_note: MULTI_VS_SINGLE_GRANULARITY_NOTE.to_string(),
            total_dispatch_cost_millicents: 0,
            total_dispatch_requests: 0,
            total_direct_cost_millicents: 0,
            total_direct_requests: 0,
            rows,
        };
        for r in &report.rows {
            report.total_dispatch_cost_millicents += r.dispatch_cost_millicents;
            report.total_dispatch_requests += r.dispatch_requests;
            report.total_direct_cost_millicents += r.direct_cost_millicents;
            report.total_direct_requests += r.direct_requests;
        }
        Ok(report)
    }

    /// Window totals only: (delegated `dispatch` cost, direct `chat` cost) in
    /// the legacy telemetry unit over the last `hours_ago` hours. Feeds the
    /// one-line delegation advisory in spawn tool responses (O4).
    pub async fn dispatch_vs_direct_totals(&self, hours_ago: u64) -> Result<(u64, u64), String> {
        let cutoff = cutoff_time(hours_ago);
        let conn = self.conn.lock().await;
        conn.query_row(
            "SELECT
                COALESCE(SUM(CASE WHEN request_type = 'dispatch' THEN cost_millicents ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN request_type = 'chat' THEN cost_millicents ELSE 0 END), 0)
             FROM token_usage
             WHERE created_at >= ?1",
            params![cutoff],
            |row| {
                Ok((
                    safe_u64(row.get::<_, i64>(0)?),
                    safe_u64(row.get::<_, i64>(1)?),
                ))
            },
        )
        .map_err(|e| format!("dispatch_vs_direct_totals: {e}"))
    }

    /// Clean up old records, retaining at least 32 days of metered spend so
    /// a 31-day calendar month (including timezone offsets) survives backfill.
    pub async fn cleanup_old_records(&self, days: u64) -> Result<u64, String> {
        let cutoff = (chrono::Utc::now() - chrono::Duration::days(days as i64)).to_rfc3339();
        let conn = self.conn.lock().await;

        let deleted = conn
            .execute(
                "DELETE FROM token_usage WHERE created_at < ?1
                 AND (billing != 'metered' OR julianday(created_at) < julianday(?2))",
                params![cutoff, (chrono::Utc::now() - chrono::Duration::days(32)).to_rfc3339()],
            )
            .map_err(|e| format!("cleanup: {e}"))?;

        if deleted > 0 {
            info!(deleted, days, "Cleaned up old cost telemetry records");
        }
        Ok(deleted as u64)
    }
}

// ---------------------------------------------------------------------------
// Global singleton
// ---------------------------------------------------------------------------

static TELEMETRY: std::sync::OnceLock<CostTelemetry> = std::sync::OnceLock::new();

/// Initialize the global telemetry singleton. Call once at startup.
pub fn init_telemetry(home_dir: &Path) -> Result<(), String> {
    // Seed the pricing registry with the user override while home_dir is in
    // hand. Ignore "already set" — a lazy vendored-only init may have run
    // first, and the OnceLock keeps whichever won (both share the seed).
    let _ = MODEL_REGISTRY.set(build_model_registry(Some(&home_dir.join("models.toml"))));

    let db_path = home_dir.join("cost_telemetry.db");
    let telemetry = CostTelemetry::new(&db_path)?;
    TELEMETRY
        .set(telemetry)
        .map_err(|_| "CostTelemetry already initialized".to_string())
}

/// Get the global telemetry instance (returns None if not initialized).
pub fn get_telemetry() -> Option<&'static CostTelemetry> {
    TELEMETRY.get()
}

/// Record an `eph-<uuid>` → parent mapping in `<home>/cost_telemetry.db` so
/// cost reports can attribute ephemeral-agent spend to
/// `"<parent> (ephemeral)"` instead of one meaningless per-scaffold row.
///
/// Design decision (2026-07): raw data stays truthful — `token_usage` rows
/// keep the real `eph-*` agent id; the mapping is applied at *report* time
/// via a LEFT JOIN in [`CostTelemetry::all_agents_summary`] and
/// [`CostTelemetry::multi_vs_single`]. Eph ids with no mapping (pre-mapping
/// scaffolds) stay raw rather than being guessed.
///
/// Sync + own short-lived WAL connection: the caller
/// ([`crate::ephemeral::scaffold`]) is synchronous and may run in the
/// MCP-server process where the global singleton isn't initialized.
pub fn record_ephemeral_parent(
    home_dir: &Path,
    eph_id: &str,
    parent_id: &str,
) -> Result<(), String> {
    record_ephemeral_parent_at(&home_dir.join("cost_telemetry.db"), eph_id, parent_id)
}

/// [`record_ephemeral_parent`] against an explicit db path (testable core).
pub fn record_ephemeral_parent_at(
    db_path: &Path,
    eph_id: &str,
    parent_id: &str,
) -> Result<(), String> {
    if eph_id.trim().is_empty() || parent_id.trim().is_empty() {
        return Err("eph_id and parent_id must be non-empty".to_string());
    }
    let conn = Connection::open(db_path).map_err(|e| format!("open telemetry db: {e}"))?;
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA busy_timeout=5000;
         CREATE TABLE IF NOT EXISTS ephemeral_parents (
             eph_id TEXT PRIMARY KEY,
             parent_id TEXT NOT NULL,
             created_at TEXT NOT NULL
         );",
    )
    .map_err(|e| format!("ephemeral_parents table: {e}"))?;
    conn.execute(
        "INSERT OR REPLACE INTO ephemeral_parents (eph_id, parent_id, created_at)
         VALUES (?1, ?2, ?3)",
        params![eph_id, parent_id, chrono::Utc::now().to_rfc3339()],
    )
    .map_err(|e| format!("record ephemeral parent: {e}"))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn cutoff_time(hours_ago: u64) -> String {
    let clamped = hours_ago.min(8760) as i64; // cap at 1 year
    (chrono::Utc::now() - chrono::Duration::hours(clamped)).to_rfc3339()
}

/// Resolve `prediction.db` from the telemetry db path. The two databases
/// share `~/.duduclaw/` as a parent so we just swap the file name. Pure
/// function so the test below can lock the resolution rule.
fn resolve_prediction_db_path(telemetry_db: &Path) -> PathBuf {
    telemetry_db
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("prediction.db")
}

/// Append a `cost_pressure` row to `prediction.db.evolution_events`
/// without holding the cost-telemetry mutex. Background-only so the
/// hot path stays fast even on slow disks.
///
/// Schema mirrors what `PredictionEngine::log_evolution_event` writes
/// so dashboards can union the two sources without special-casing.
fn spawn_evolution_event_write(
    telemetry_db: &Path,
    agent_id: String,
    total_input: u64,
    request_type: String,
) {
    let prediction_db = resolve_prediction_db_path(telemetry_db);
    let event_id = uuid::Uuid::new_v4().to_string();
    let ts = chrono::Utc::now().to_rfc3339();
    let trigger_ctx = format!(
        "[cost_pressure] total_input={total_input} request_type={request_type} \
         threshold=180000 (anthropic 200K cliff doubles input pricing)"
    );
    tokio::task::spawn_blocking(move || {
        let conn = match rusqlite::Connection::open(&prediction_db) {
            Ok(c) => c,
            Err(e) => {
                warn!(?prediction_db, error = %e, "cost_pressure event write skipped — open failed");
                return;
            }
        };
        // Best-effort INSERT — the table is owned by PredictionEngine and
        // already exists by the time the gateway starts taking traffic.
        if let Err(e) = conn.execute(
            "INSERT INTO evolution_events
             (event_id, agent_id, event_type, composite_error, error_category,
              trigger_context, version_id, rollback_reason, timestamp)
             VALUES (?1, ?2, 'cost_pressure', NULL, 'CostCliff', ?3, NULL, NULL, ?4)",
            params![event_id, agent_id, trigger_ctx, ts],
        ) {
            warn!(error = %e, "cost_pressure event insert failed");
        }
    });
}

/// Safely convert SQLite i64 to u64 — clamp negatives to 0.
fn safe_u64(val: i64) -> u64 {
    val.max(0) as u64
}

/// WP5 — best-effort `cache_attribution_summary` evolution-event write.
/// Mirrors [`spawn_evolution_event_write`]'s pattern (spawn_blocking, off
/// the hot path, silently skipped if `prediction.db` can't be opened).
/// `agent_id` is `"(system)"` since cache attribution scopes are
/// `agent:model` pairs, not a single owning agent.
fn spawn_cache_attribution_event_write(telemetry_db: &Path, top: Vec<(String, String, u64)>) {
    let prediction_db = resolve_prediction_db_path(telemetry_db);
    let event_id = uuid::Uuid::new_v4().to_string();
    let ts = chrono::Utc::now().to_rfc3339();
    let summary = top
        .iter()
        .take(10)
        .map(|(scope, cause, count)| format!("{scope}:{cause}={count}"))
        .collect::<Vec<_>>()
        .join(", ");
    let trigger_ctx = format!("[cache_attribution] top invalidation causes: {summary}");
    tokio::task::spawn_blocking(move || {
        let conn = match rusqlite::Connection::open(&prediction_db) {
            Ok(c) => c,
            Err(e) => {
                warn!(?prediction_db, error = %e, "cache_attribution event write skipped — open failed");
                return;
            }
        };
        if let Err(e) = conn.execute(
            "INSERT INTO evolution_events
             (event_id, agent_id, event_type, composite_error, error_category,
              trigger_context, version_id, rollback_reason, timestamp)
             VALUES (?1, '(system)', 'cache_attribution_summary', NULL, NULL, ?2, NULL, NULL, ?3)",
            params![event_id, trigger_ctx, ts],
        ) {
            warn!(error = %e, "cache_attribution event insert failed");
        }
    });
}

/// Runtime adaptive routing overrides — agents with degraded cache get prefer_local=true.
///
/// Stored in-memory (not persisted) — resets on restart. Agents with cache
/// efficiency < 30% over the last hour are automatically routed to local inference
/// when possible.
static ADAPTIVE_OVERRIDES: std::sync::OnceLock<
    tokio::sync::RwLock<std::collections::HashSet<String>>,
> = std::sync::OnceLock::new();

fn overrides_set() -> &'static tokio::sync::RwLock<std::collections::HashSet<String>> {
    ADAPTIVE_OVERRIDES.get_or_init(|| tokio::sync::RwLock::new(std::collections::HashSet::new()))
}

/// Check whether an agent has been adaptively overridden to prefer local inference.
pub async fn should_prefer_local(agent_id: &str) -> bool {
    overrides_set().read().await.contains(agent_id)
}

/// Hourly check: evaluate per-agent cache efficiency and toggle local preference.
///
/// - cache_efficiency < 30% (at least 3 requests) → override prefer_local = true
/// - cache_efficiency > 70% → remove override (cache is working fine)
pub async fn adaptive_routing_check(home_dir: &std::path::Path) {
    let telemetry = match get_telemetry() {
        Some(t) => t,
        None => {
            // Try to initialize if not yet done
            let _ = init_telemetry(home_dir);
            match get_telemetry() {
                Some(t) => t,
                None => return,
            }
        }
    };

    let agents = match telemetry.all_agents_summary(1).await {
        Ok(a) => a,
        Err(e) => {
            warn!(error = %e, "Adaptive routing check failed");
            return;
        }
    };

    let mut overrides = overrides_set().write().await;
    let mut changes = Vec::new();

    for agent in &agents {
        let eff = agent.summary.avg_cache_efficiency;
        let requests = agent.summary.total_requests;

        if requests >= 3 && eff < 0.3 {
            // Degraded cache — prefer local
            if overrides.insert(agent.agent_id.clone()) {
                changes.push(format!(
                    "{}: cache_eff={:.0}% → prefer_local ON",
                    agent.agent_id,
                    eff * 100.0
                ));
            }
        } else if eff > 0.7 {
            // Healthy cache — remove override
            if overrides.remove(&agent.agent_id) {
                changes.push(format!(
                    "{}: cache_eff={:.0}% → prefer_local OFF (cache healthy)",
                    agent.agent_id,
                    eff * 100.0
                ));
            }
        }
    }

    if !changes.is_empty() {
        info!(
            changes = ?changes,
            active_overrides = overrides.len(),
            "Adaptive routing update"
        );
    }

    // Also clean up old telemetry records (keep 30 days)
    if let Err(e) = telemetry.cleanup_old_records(RETENTION_DAYS).await {
        warn!(error = %e, "Telemetry cleanup failed");
    }

    // WP5 (2607.12161): surface which system-prompt block keeps breaking
    // the Direct API cache prefix. `cache_attribution_snapshot` has had
    // zero consumers since it was added — this hourly tick is the first
    // one. Log the top 10 causes and persist a best-effort evolution
    // event so "which block keeps breaking cache" is at least visible,
    // instead of only the aggregate cache_efficiency trend this function
    // already tracks.
    let mut attribution = crate::direct_api::cache_attribution_snapshot();
    attribution.sort_by(|a, b| b.2.cmp(&a.2)); // count desc
    for (scope, cause, count) in attribution.iter().take(10) {
        info!(
            scope,
            cause, count, "cache attribution: top invalidation cause"
        );
    }
    if !attribution.is_empty() {
        spawn_cache_attribution_event_write(&telemetry.db_path, attribution);
    }
}

/// Estimate token count for a string (CJK-aware).
///
/// Rough heuristic: CJK characters ≈ 1.5 tokens each, ASCII ≈ 0.25 tokens per char.
pub fn estimate_tokens(text: &str) -> u64 {
    let mut tokens: f64 = 0.0;
    for ch in text.chars() {
        if ch > '\u{2E80}' {
            // CJK range (approx)
            tokens += 1.5;
        } else {
            tokens += 0.25;
        }
    }
    tokens.ceil() as u64
}

/// Check whether estimated input tokens are near the 200K price cliff.
pub fn check_price_cliff(system_prompt: &str, user_prompt: &str) -> Option<u64> {
    let estimated = estimate_tokens(system_prompt) + estimate_tokens(user_prompt);
    if estimated > 180_000 {
        Some(estimated)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_adds_account_columns_idempotently() {
        let conn = Connection::open_in_memory().unwrap();
        // An actual pre-M88-C1 row must survive ALTER, retaining its row id.
        conn.execute_batch("CREATE TABLE token_usage (
            id INTEGER PRIMARY KEY AUTOINCREMENT, agent_id TEXT NOT NULL,
            request_type TEXT NOT NULL, model TEXT NOT NULL DEFAULT '',
            input_tokens INTEGER NOT NULL DEFAULT 0, cache_read_tokens INTEGER NOT NULL DEFAULT 0,
            cache_creation_tokens INTEGER NOT NULL DEFAULT 0, output_tokens INTEGER NOT NULL DEFAULT 0,
            cache_efficiency REAL NOT NULL DEFAULT 0, cost_millicents INTEGER NOT NULL DEFAULT 0,
            cache_hit_rate REAL NOT NULL DEFAULT 0, cache_savings_millicents INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL);
            INSERT INTO token_usage (agent_id, request_type, created_at) VALUES ('legacy', 'chat', '2026-12-09');").unwrap();
        CostTelemetry::init_schema(&conn).unwrap();
        CostTelemetry::init_schema(&conn).unwrap();
        let row: (i64, Option<String>, Option<String>, Option<String>, String) = conn.query_row(
            "SELECT id, account_id, runtime, vendor, billing FROM token_usage", [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).unwrap();
        assert_eq!(row, (1, None, None, None, "unknown".into()));
        let indexes: i64 = conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='index'
            AND name IN ('idx_token_usage_account_time', 'idx_token_usage_vendor_time')", [], |r| r.get(0)).unwrap();
        assert_eq!(indexes, 2);
    }

    #[tokio::test]
    async fn claude_spawn_records_account_and_billing() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("cost.db")).unwrap();
        let account = AccountAttribution::managed("alice@example.test", "anthropic",
            &duduclaw_agent::account_rotator::AuthMethod::ApiKey, "claude");
        let usage = TokenUsage { input_tokens: 1_000_000, ..Default::default() };
        // The selected credential survives the same task-local → detached write
        // boundary used by runtime_dispatch.
        let telemetry = std::sync::Arc::new(telemetry);
        let writer = telemetry.clone();
        let selected = account.clone();
        tokio::spawn(with_usage_account(selected, async move {
            writer.record("worker", RequestType::Chat, "claude-sonnet-4-6", &usage).await;
        })).await.unwrap();
        let row: (String, String, String, String, u64) = telemetry.conn.lock().await.query_row(
            "SELECT account_id, runtime, vendor, billing, cost_millicents FROM token_usage", [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).unwrap();
        assert_eq!(row.0, account.account_id.unwrap());
        assert!(!row.0.contains("alice"));
        assert_eq!((row.1.as_str(), row.2.as_str(), row.3.as_str()), ("claude", "anthropic", "metered"));
        assert!(row.4 > 0);
    }

    #[tokio::test]
    async fn subscription_marked_subscription() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("cost.db")).unwrap();
        telemetry.record_account(AccountAttribution::managed("seat", "anthropic",
            &duduclaw_agent::account_rotator::AuthMethod::OAuth, "claude"),
            "worker", RequestType::Chat, "claude-sonnet-4-6",
            &TokenUsage { input_tokens: 1_000_000, ..Default::default() }).await;
        let row: (String, u64, u64) = telemetry.conn.lock().await.query_row(
            "SELECT billing, cost_millicents, input_tokens FROM token_usage", [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!(row, ("subscription".into(), 0, 1_000_000));
    }

    #[tokio::test]
    async fn fallback_records_answering_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("cost.db")).unwrap();
        with_usage_account(AccountAttribution::managed("failed-primary", "anthropic",
            &duduclaw_agent::account_rotator::AuthMethod::ApiKey, "claude"), async {
            let account = answering_account("vibe");
            telemetry.record_account(account, "worker", RequestType::Chat, "model", &TokenUsage::default()).await;
        }).await;
        let row: (String, String, String) = telemetry.conn.lock().await.query_row(
            "SELECT account_id, runtime, vendor FROM token_usage", [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!(row, ("cli:vibe".into(), "vibe".into(), "mistral".into()));
    }

    #[tokio::test]
    async fn legacy_rows_with_null_account_remain_readable() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("cost.db")).unwrap();
        telemetry.record("legacy", RequestType::Chat, "model", &TokenUsage::default()).await;
        let rows = telemetry.recent_records_for_agents(&["legacy".into()], 1).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].account_id, None);
        assert_eq!(rows[0].billing, "unknown");
        let account: Option<String> = telemetry.conn.lock().await.query_row(
            "SELECT account_id FROM token_usage", [], |r| r.get(0)).unwrap();
        assert_eq!(account, None);
    }

    #[tokio::test]
    async fn recent_records_for_agents_scopes_and_limits() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("cost.db")).unwrap();
        assert!(telemetry.recent_records_for_agents(&[], 10).await.unwrap().is_empty());
        for agent in ["a1", "b1", "a2", "main", "a1"] {
            telemetry.record_priced(agent, RequestType::Chat, "matrix-model",
                &TokenUsage::default(), 10, false, None).await.unwrap();
        }
        let agents = vec!["a1".to_string(), "a2".to_string()];
        let rows = telemetry.recent_records_for_agents(&agents, 20).await.unwrap();
        assert_eq!(rows.iter().map(|r| r.agent_id.as_str()).collect::<Vec<_>>(), vec!["a1", "a2", "a1"]);
        let rows = telemetry.recent_records_for_agents(&agents, 2).await.unwrap();
        assert_eq!(rows.iter().map(|r| r.agent_id.as_str()).collect::<Vec<_>>(), vec!["a1", "a2"]);
        assert!(telemetry.recent_records_for_agents(&agents, 0).await.unwrap().is_empty());
        assert!(telemetry.recent_records_for_agents(&["a1') OR 1=1 --".into()], 10).await.unwrap().is_empty());
        assert!(telemetry.recent_records_for_agents(&vec!["a1".into(); 998], 1).await.is_ok());
        assert!(telemetry.recent_records_for_agents(&vec!["a1".into(); 999], 1).await.is_err());
        telemetry.conn.lock().await.execute("DROP TABLE token_usage", []).unwrap();
        // Empty sets do not even query a missing table.
        assert!(telemetry.recent_records_for_agents(&[], 10).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn transcription_priced_usage_keeps_cents_and_attribution() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("cost.db")).unwrap();
        telemetry.record_priced("meeting-agent", RequestType::Chat, "openai/whisper-1",
            &TokenUsage::default(), 18, true, Some("meeting-task")).await.unwrap();
        let summary = telemetry.summary_global(24).await.unwrap();
        assert_eq!(summary.total_requests, 1);
        assert_eq!(summary.total_cost_millicents, 18);
        let conn = telemetry.conn.lock().await;
        let values: (String, i64) = conn.query_row(
            "SELECT episode_id, usage_estimated FROM token_usage WHERE agent_id = 'meeting-agent'",
            [], |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        assert_eq!(values, ("meeting-task".into(), 1));
    }

    #[tokio::test]
    async fn transcription_priced_usage_reports_failed_persistence() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("cost.db")).unwrap();
        telemetry.conn.lock().await.execute("DROP TABLE token_usage", []).unwrap();
        assert!(telemetry.record_priced("meeting-agent", RequestType::Chat, "media",
            &TokenUsage::default(), 1, true, None).await.is_err());
    }

    #[tokio::test]
    async fn cost_since_exact_local_midnight_excludes_previous_day() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("cost.db")).unwrap();
        for agent in ["before", "at", "after"] {
            telemetry.record(agent, RequestType::Chat, "claude-sonnet-4-6", &TokenUsage { input_tokens: 100, ..Default::default() }).await;
        }
        {
            let conn = telemetry.conn.lock().await;
            for (agent, ts) in [("before", "2026-11-01T15:59:59+00:00"), ("at", "2026-11-01T16:00:00+00:00"), ("after", "2026-11-01T16:00:00.001+00:00")] {
                conn.execute("UPDATE token_usage SET created_at=?1 WHERE agent_id=?2", params![ts, agent]).unwrap();
            }
        }
        let midnight = chrono::DateTime::parse_from_rfc3339("2026-11-02T00:00:00+08:00").unwrap().with_timezone(&chrono::Utc);
        let summary = telemetry.summary_global_since(midnight).await.unwrap();
        assert_eq!(summary.total_requests, 2);
        assert_eq!(summary.total_input_tokens, 200);
        let later = telemetry.summary_global_since(midnight + chrono::Duration::milliseconds(1)).await.unwrap();
        assert_eq!(later.total_requests, 1);
    }

    #[test]
    fn test_cache_efficiency_zero_tokens() {
        let usage = TokenUsage::default();
        assert_eq!(usage.cache_efficiency(), 0.0);
    }

    /// L10: a negative i64 must clamp to 0, not wrap to a huge u64.
    #[test]
    fn test_safe_u64_clamps_negative() {
        assert_eq!(safe_u64(-1), 0);
        assert_eq!(safe_u64(i64::MIN), 0);
        assert_eq!(safe_u64(0), 0);
        assert_eq!(safe_u64(42), 42);
        assert_eq!(safe_u64(i64::MAX), i64::MAX as u64);
    }

    #[test]
    fn test_cache_efficiency_all_cache_read() {
        let usage = TokenUsage {
            input_tokens: 0,
            cache_read_tokens: 1000,
            cache_creation_tokens: 0,
            output_tokens: 500,
        };
        assert_eq!(usage.cache_efficiency(), 1.0);
    }

    #[test]
    fn test_cache_efficiency_typical_v1() {
        // V1 pattern: ~15K cached system prompt, ~45K cache write
        let usage = TokenUsage {
            input_tokens: 0,
            cache_read_tokens: 15_000,
            cache_creation_tokens: 45_000,
            output_tokens: 1_200,
        };
        assert_eq!(usage.cache_efficiency(), 0.25);
    }

    #[test]
    fn test_cache_efficiency_typical_v2() {
        // V2 pattern after 4+ messages
        let usage = TokenUsage {
            input_tokens: 0,
            cache_read_tokens: 400_000,
            cache_creation_tokens: 78_000,
            output_tokens: 2_000,
        };
        let eff = usage.cache_efficiency();
        assert!(eff > 0.83 && eff < 0.84, "expected ~0.836, got {eff}");
    }

    #[test]
    fn test_price_cliff_detection() {
        let usage = TokenUsage {
            input_tokens: 150_000,
            cache_read_tokens: 35_000,
            cache_creation_tokens: 0,
            output_tokens: 0,
        };
        assert!(usage.is_near_price_cliff());

        let usage_safe = TokenUsage {
            input_tokens: 100_000,
            cache_read_tokens: 50_000,
            cache_creation_tokens: 0,
            output_tokens: 0,
        };
        assert!(!usage_safe.is_near_price_cliff());
    }

    #[test]
    fn test_parse_from_json() {
        let json = serde_json::json!({
            "input_tokens": 15294,
            "cache_read_input_tokens": 45724,
            "cache_creation_input_tokens": 0,
            "output_tokens": 1203,
        });
        let usage = TokenUsage::from_json(&json).unwrap();
        assert_eq!(usage.input_tokens, 15294);
        assert_eq!(usage.cache_read_tokens, 45724);
        assert_eq!(usage.cache_creation_tokens, 0);
        assert_eq!(usage.output_tokens, 1203);
    }

    #[test]
    fn test_estimate_tokens_ascii() {
        let text = "Hello, world!"; // 13 chars * 0.25 = 3.25 → 4
        assert_eq!(estimate_tokens(text), 4);
    }

    #[test]
    fn test_estimate_tokens_cjk() {
        let text = "你好世界"; // 4 CJK * 1.5 = 6
        assert_eq!(estimate_tokens(text), 6);
    }

    #[test]
    fn test_check_price_cliff() {
        // Short text — no cliff
        assert!(check_price_cliff("short", "prompt").is_none());
    }

    #[tokio::test]
    async fn test_sqlite_crud() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test_telemetry.db");
        let telemetry = CostTelemetry::new(&db_path).unwrap();

        let usage = TokenUsage {
            input_tokens: 15000,
            cache_read_tokens: 45000,
            cache_creation_tokens: 0,
            output_tokens: 1200,
        };

        // Record
        telemetry
            .record(
                "agent_alpha",
                RequestType::Chat,
                "claude-sonnet-4-6",
                &usage,
            )
            .await;

        // Query global summary
        let summary = telemetry.summary_global(1).await.unwrap();
        assert_eq!(summary.total_requests, 1);
        assert_eq!(summary.total_input_tokens, 15000);
        assert_eq!(summary.total_cache_read_tokens, 45000);

        // Query per-agent
        let agent_summary = telemetry.summary_by_agent("agent_alpha", 1).await.unwrap();
        assert_eq!(agent_summary.agent_id, "agent_alpha");
        assert_eq!(agent_summary.cache_health, "healthy"); // 75% > 50%

        // Recent records
        let records = telemetry.recent_records(10).await.unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].agent_id, "agent_alpha");

        // All agents
        let all = telemetry.all_agents_summary(1).await.unwrap();
        assert_eq!(all.len(), 1);
    }

    #[tokio::test]
    async fn wp6_per_user_attribution() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("u.db")).unwrap();
        let usage = TokenUsage {
            input_tokens: 1000,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            output_tokens: 100,
        };
        // Two users on Telegram + one unattributed (system) record.
        telemetry
            .record_attributed(
                "agnes",
                RequestType::Chat,
                "claude-sonnet-4-6",
                &usage,
                Some("u-alice"),
                Some("telegram:1"),
            )
            .await;
        telemetry
            .record_attributed(
                "agnes",
                RequestType::Chat,
                "claude-sonnet-4-6",
                &usage,
                Some("u-alice"),
                Some("telegram:1"),
            )
            .await;
        telemetry
            .record_attributed(
                "agnes",
                RequestType::Chat,
                "claude-sonnet-4-6",
                &usage,
                Some("u-bob"),
                Some("telegram:2"),
            )
            .await;
        telemetry
            .record("agnes", RequestType::Evolution, "claude-sonnet-4-6", &usage) // no user
            .await;

        let by_user = telemetry.summary_by_user(1).await.unwrap();
        // Alice (2), Bob (1), (system) (1).
        let alice = by_user.iter().find(|u| u.user_id == "u-alice").unwrap();
        assert_eq!(alice.total_requests, 2);
        let bob = by_user.iter().find(|u| u.user_id == "u-bob").unwrap();
        assert_eq!(bob.total_requests, 1);
        assert!(by_user.iter().any(|u| u.user_id == "(system)"));
    }

    #[tokio::test]
    async fn wp6_migration_is_idempotent() {
        // Opening the same DB twice must not fail on the additive ALTERs.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mig.db");
        let _t1 = CostTelemetry::new(&path).unwrap();
        drop(_t1);
        let t2 = CostTelemetry::new(&path).unwrap();
        // And a plain record still works post-migration.
        let usage = TokenUsage {
            input_tokens: 10,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            output_tokens: 1,
        };
        t2.record("a", RequestType::Chat, "claude-sonnet-4-6", &usage)
            .await;
        assert_eq!(t2.summary_global(1).await.unwrap().total_requests, 1);
    }

    // ── WP5: cache-aware compression gate (2607.12161) ──────────────────────

    #[tokio::test]
    async fn wp5_migration_is_idempotent() {
        // Same guard as wp6_migration_is_idempotent, for the compressed /
        // compression_stages columns: opening the same DB twice must not
        // fail on the additive ALTERs.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wp5_mig.db");
        let _t1 = CostTelemetry::new(&path).unwrap();
        drop(_t1);
        let t2 = CostTelemetry::new(&path).unwrap();
        let usage = TokenUsage {
            input_tokens: 10,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            output_tokens: 1,
        };
        t2.record("a", RequestType::Chat, "claude-sonnet-4-6", &usage)
            .await;
        let records = t2.recent_records(1).await.unwrap();
        assert!(!records[0].compressed);
        assert_eq!(records[0].compression_stages, "");
    }

    #[tokio::test]
    async fn wp5_compression_fields_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("wp5.db")).unwrap();
        let usage = TokenUsage {
            input_tokens: 100,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            output_tokens: 10,
        };
        telemetry
            .record_attributed_with_compression(
                "agent_x",
                RequestType::Chat,
                "claude-sonnet-4-6",
                &usage,
                Some("u-1"),
                Some("telegram:1"),
                true,
                "turn_trim,drop_oldest_tool_echoes",
            )
            .await;

        let records = telemetry.recent_records(1).await.unwrap();
        assert_eq!(records.len(), 1);
        assert!(records[0].compressed);
        assert_eq!(
            records[0].compression_stages,
            "turn_trim,drop_oldest_tool_echoes"
        );
    }

    #[tokio::test]
    async fn wp5_record_attributed_defaults_to_not_compressed() {
        // The legacy `record_attributed` entry point must keep behaving
        // exactly as before — compressed=false, stages="".
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("wp5b.db")).unwrap();
        let usage = TokenUsage {
            input_tokens: 10,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            output_tokens: 1,
        };
        telemetry
            .record_attributed(
                "agent_y",
                RequestType::Chat,
                "claude-sonnet-4-6",
                &usage,
                None,
                None,
            )
            .await;
        let records = telemetry.recent_records(1).await.unwrap();
        assert!(!records[0].compressed);
        assert_eq!(records[0].compression_stages, "");
    }

    #[tokio::test]
    async fn estimated_usage_is_flagged_and_measured_usage_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("est.db")).unwrap();
        let usage = TokenUsage {
            input_tokens: 10,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            output_tokens: 3,
        };
        telemetry
            .record("agent_m", RequestType::Chat, "deepseek-v3.2", &usage)
            .await;
        telemetry
            .record_estimated("agent_e", RequestType::Chat, "deepseek-v3.2", &usage, None)
            .await;
        let conn = telemetry.conn.lock().await;
        let flags: Vec<(String, i64)> = conn
            .prepare("SELECT agent_id, usage_estimated FROM token_usage ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(flags, [("agent_m".to_string(), 0), ("agent_e".to_string(), 1)]);
    }

    // The two wp5 cache-break tests snapshot the same process-global metrics
    // counter; running them concurrently lets one increment land between the
    // other's before/after reads (flaky under parallel test load).
    static WP5_METRICS_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn wp5_cache_break_suspect_counter_fires_on_craters_after_healthy() {
        let _serialize = WP5_METRICS_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("wp5c.db")).unwrap();
        let before = crate::metrics::global_metrics()
            .prompt_compression_cache_break_suspect_total
            .load(std::sync::atomic::Ordering::Relaxed);

        // First row: healthy cache (cache_read dominates → efficiency > 0.5).
        let healthy = TokenUsage {
            input_tokens: 100,
            cache_read_tokens: 900,
            cache_creation_tokens: 0,
            output_tokens: 10,
        };
        telemetry
            .record_attributed_with_compression(
                "agent_break",
                RequestType::Chat,
                "claude-sonnet-4-6",
                &healthy,
                None,
                None,
                false,
                "",
            )
            .await;

        // Second row: compressed, and cache efficiency craters (all fresh
        // input, no cache read) — the cache-break signature.
        let cratered = TokenUsage {
            input_tokens: 1000,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            output_tokens: 10,
        };
        telemetry
            .record_attributed_with_compression(
                "agent_break",
                RequestType::Chat,
                "claude-sonnet-4-6",
                &cratered,
                None,
                None,
                true,
                "turn_trim",
            )
            .await;

        let after = crate::metrics::global_metrics()
            .prompt_compression_cache_break_suspect_total
            .load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            after,
            before + 1,
            "cache-break suspect counter should increment exactly once"
        );
    }

    #[tokio::test]
    async fn wp5_cache_break_suspect_does_not_fire_when_not_compressed() {
        let _serialize = WP5_METRICS_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("wp5d.db")).unwrap();
        let before = crate::metrics::global_metrics()
            .prompt_compression_cache_break_suspect_total
            .load(std::sync::atomic::Ordering::Relaxed);

        let healthy = TokenUsage {
            input_tokens: 100,
            cache_read_tokens: 900,
            cache_creation_tokens: 0,
            output_tokens: 10,
        };
        telemetry
            .record_attributed_with_compression(
                "agent_no_break",
                RequestType::Chat,
                "claude-sonnet-4-6",
                &healthy,
                None,
                None,
                false,
                "",
            )
            .await;
        let cratered = TokenUsage {
            input_tokens: 1000,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            output_tokens: 10,
        };
        // NOT compressed — even though the efficiency pattern matches, the
        // gate must not fire because compression didn't happen.
        telemetry
            .record_attributed_with_compression(
                "agent_no_break",
                RequestType::Chat,
                "claude-sonnet-4-6",
                &cratered,
                None,
                None,
                false,
                "",
            )
            .await;

        let after = crate::metrics::global_metrics()
            .prompt_compression_cache_break_suspect_total
            .load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(after, before, "must not fire when compressed=false");
    }

    // ── W1: registry-based per-model pricing ────────────────────────────────

    /// Known Anthropic model: registry math must land on the same value as
    /// the legacy Sonnet constants for sub-cliff usage (rates are identical;
    /// per-component vs. total rounding can differ by ≤1 on non-round token
    /// counts, so the fixture uses round numbers).
    #[test]
    fn cost_for_known_anthropic_matches_legacy_sub_cliff() {
        let usage = TokenUsage {
            input_tokens: 100_000,         // $0.30 → 30
            cache_read_tokens: 50_000,     // $0.015 → 1.5
            cache_creation_tokens: 10_000, // $0.0375 → 3.75
            output_tokens: 100_000,        // $1.50 → 150
        };
        // total_input = 160K < 200K cliff on both paths.
        let legacy = usage.estimated_cost_millicents();
        let registry = cost_for("claude-sonnet-5", &usage);
        // Legacy rounds per component: 30 + 2 + 4 + 150 = 186.
        assert_eq!(legacy, 186);
        // Registry totals in true millicents then converts: 185_250 → 185.
        assert_eq!(registry, 185);
        // Same scale, within per-component rounding slack.
        assert!(
            legacy.abs_diff(registry) <= 2,
            "legacy={legacy} registry={registry}"
        );

        // Exact equality on a fixture where per-component rounding is clean.
        let clean = TokenUsage {
            input_tokens: 100_000,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            output_tokens: 100_000,
        };
        assert_eq!(
            cost_for("claude-sonnet-5", &clean),
            clean.estimated_cost_millicents()
        );
        assert_eq!(cost_for("claude-sonnet-5", &clean), 180);
    }

    /// DeepSeek usage must bill at DeepSeek rates, not the old hardcoded
    /// Sonnet assumption (~30x cheaper at these rates).
    #[test]
    fn cost_for_deepseek_prices_at_deepseek_rates() {
        let usage = TokenUsage {
            input_tokens: 100_000, // $0.23/MTok → 2_300 true mc
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            output_tokens: 100_000, // $0.34/MTok → 3_400 true mc
        };
        let deepseek = cost_for("deepseek-v3.2", &usage);
        assert_eq!(deepseek, 6); // 5_700 true mc → 6 legacy units
        // Qualified id resolves to the same entry.
        assert_eq!(cost_for("deepseek/deepseek-v3.2", &usage), deepseek);
        // Old behavior would have charged Sonnet rates (180).
        let old_assumption = usage.estimated_cost_millicents();
        assert_eq!(old_assumption, 180);
        assert!(deepseek * 20 < old_assumption);
    }

    /// Unknown model → byte-for-byte the legacy Sonnet fallback.
    #[test]
    fn cost_for_unknown_model_falls_back_to_legacy() {
        let usage = TokenUsage {
            input_tokens: 123_456,
            cache_read_tokens: 11_111,
            cache_creation_tokens: 22_222,
            output_tokens: 7_890,
        };
        assert_eq!(
            cost_for("totally-unknown-model", &usage),
            usage.estimated_cost_millicents()
        );
        // Above-cliff legacy doubling must survive the fallback too.
        let big = TokenUsage {
            input_tokens: 300_000,
            ..Default::default()
        };
        assert_eq!(
            cost_for("totally-unknown-model", &big),
            big.estimated_cost_millicents()
        );
    }

    /// Cliff threshold derives from the registry when the model is known.
    #[test]
    fn near_price_cliff_uses_registry_threshold() {
        let big = TokenUsage {
            input_tokens: 185_000,
            ..Default::default()
        };
        let small = TokenUsage {
            input_tokens: 170_000,
            ..Default::default()
        };
        // Anthropic 200K cliff → warn above 180K.
        assert!(near_price_cliff_for("claude-sonnet-5", &big));
        assert!(!near_price_cliff_for("claude-sonnet-5", &small));
        // Gemini Pro also carries a 200K cliff.
        assert!(near_price_cliff_for("gemini-3.1-pro", &big));
        // Registry model WITHOUT a cliff never warns.
        assert!(!near_price_cliff_for("deepseek-v3.2", &big));
        // Unknown model keeps the legacy fixed 180K margin.
        assert!(near_price_cliff_for("totally-unknown-model", &big));
        assert!(!near_price_cliff_for("totally-unknown-model", &small));
    }

    // ── #6.3: cost-pressure flag + evolution_event emission ─────────────────

    #[test]
    fn resolve_prediction_db_swaps_filename_in_same_dir() {
        let p = std::path::PathBuf::from("/Users/x/.duduclaw/cost_telemetry.db");
        assert_eq!(
            resolve_prediction_db_path(&p),
            std::path::PathBuf::from("/Users/x/.duduclaw/prediction.db"),
        );
    }

    #[test]
    fn resolve_prediction_db_handles_orphan_path() {
        // Defensive: if the telemetry path has no parent (raw filename),
        // we should still return a usable path rather than panicking.
        // `Path::parent()` returns `Some("")` for a bare filename, and
        // `.join("prediction.db")` on the empty path yields just
        // "prediction.db" — equivalent to "./prediction.db" at the OS
        // level. Either form opens the file in the current directory.
        let p = std::path::PathBuf::from("cost_telemetry.db");
        let resolved = resolve_prediction_db_path(&p);
        // Pin the actual behaviour rather than the aesthetic.
        assert_eq!(resolved, std::path::PathBuf::from("prediction.db"));
        // And confirm callers can use it without panic — that's the
        // real defensive guarantee.
        assert!(resolved.file_name().is_some());
    }

    #[tokio::test]
    async fn cliff_record_marks_cost_pressure_flag() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("cost.db")).unwrap();

        // Pre-condition: nobody under pressure.
        assert!(!telemetry.is_under_cost_pressure("eng-memory"));

        // Construct a usage that trips the cliff (>180K total_input).
        let usage = TokenUsage {
            input_tokens: 200_000,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            output_tokens: 100,
        };
        telemetry
            .record("eng-memory", RequestType::Chat, "claude-sonnet-4-6", &usage)
            .await;

        // The flag must now be set.
        assert!(
            telemetry.is_under_cost_pressure("eng-memory"),
            "is_under_cost_pressure must return true after a cliff trip"
        );
        // And only for the offending agent — not a global gate.
        assert!(!telemetry.is_under_cost_pressure("other-agent"));
    }

    #[tokio::test]
    async fn cost_pressure_flag_expires_after_ttl() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("cost.db")).unwrap();

        // Manually inject a stale timestamp so we don't have to wait
        // 1h in the test. Older than TTL → should be cleared on read.
        {
            let mut g = telemetry.cost_pressure_flags.lock().unwrap();
            g.insert(
                "stale-agent".to_string(),
                chrono::Utc::now()
                    - chrono::Duration::from_std(COST_PRESSURE_TTL).unwrap()
                    - chrono::Duration::seconds(60),
            );
            g.insert("fresh-agent".to_string(), chrono::Utc::now());
        }

        // Reading the flag prunes the stale entry.
        assert!(!telemetry.is_under_cost_pressure("stale-agent"));
        assert!(telemetry.is_under_cost_pressure("fresh-agent"));
    }

    // ── O4: multi_vs_single honest cost accounting ───────────────────────

    /// Fixture usage priced deterministically through the legacy fallback
    /// (unknown model): 100K in + 100K out → 30 + 150 = 180 legacy units.
    fn o4_usage() -> TokenUsage {
        TokenUsage {
            input_tokens: 100_000,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            output_tokens: 100_000,
        }
    }

    #[tokio::test]
    async fn multi_vs_single_math_on_synthetic_rows() {
        let dir = tempfile::tempdir().unwrap();
        let t = CostTelemetry::new(&dir.path().join("o4.db")).unwrap();
        let usage = o4_usage();
        const MODEL: &str = "o4-test-unknown-model"; // legacy pricing: 180/row

        // worker: 2 delegated rows; boss: 1 direct row; 1 cron row (excluded).
        t.record("worker", RequestType::Dispatch, MODEL, &usage)
            .await;
        t.record("worker", RequestType::Dispatch, MODEL, &usage)
            .await;
        t.record("boss", RequestType::Chat, MODEL, &usage).await;
        t.record("boss", RequestType::Cron, MODEL, &usage).await;

        let report = t.multi_vs_single(7).await.unwrap();
        assert_eq!(report.total_dispatch_requests, 2);
        assert_eq!(report.total_dispatch_cost_millicents, 360);
        assert_eq!(report.total_direct_requests, 1);
        assert_eq!(report.total_direct_cost_millicents, 180);
        // Cron traffic must not leak into either bucket.
        let boss_rows: Vec<_> = report
            .rows
            .iter()
            .filter(|r| r.agent_id == "boss")
            .collect();
        assert_eq!(boss_rows.len(), 1);
        assert_eq!(boss_rows[0].direct_requests, 1);
        assert_eq!(boss_rows[0].dispatch_requests, 0);
        let worker_row = report.rows.iter().find(|r| r.agent_id == "worker").unwrap();
        assert_eq!(worker_row.dispatch_cost_millicents, 360);
        assert_eq!(worker_row.direct_cost_millicents, 0);
        // Honest-granularity note travels with the report.
        assert!(report.granularity_note.contains("2604.02460"));

        // Window totals helper agrees with the report.
        let (dispatch, direct) = t.dispatch_vs_direct_totals(24).await.unwrap();
        assert_eq!(dispatch, 360);
        assert_eq!(direct, 180);
    }

    // ── Ephemeral cost parent attribution (2026-07) ───────────────────────

    #[tokio::test]
    async fn ephemeral_rows_fold_into_parent_in_reports() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("eph.db");
        let t = CostTelemetry::new(&db).unwrap();
        let usage = o4_usage();
        const MODEL: &str = "o4-test-unknown-model"; // legacy pricing: 180/row

        // 2 mapped eph dispatch rows, 1 parent chat row, 1 unmapped eph row.
        t.record("eph-1234abcd", RequestType::Dispatch, MODEL, &usage)
            .await;
        t.record("eph-1234abcd", RequestType::Dispatch, MODEL, &usage)
            .await;
        t.record("boss", RequestType::Chat, MODEL, &usage).await;
        t.record("eph-deadbeef", RequestType::Chat, MODEL, &usage)
            .await;
        record_ephemeral_parent_at(&db, "eph-1234abcd", "boss").unwrap();
        // Re-recording the same mapping is an idempotent upsert.
        record_ephemeral_parent_at(&db, "eph-1234abcd", "boss").unwrap();

        // all_agents_summary: mapped eph rows fold into "boss (ephemeral)".
        let agents = t.all_agents_summary(24).await.unwrap();
        let by_id = |id: &str| agents.iter().find(|a| a.agent_id == id);
        let eph = by_id("boss (ephemeral)").expect("folded ephemeral bucket");
        assert_eq!(eph.summary.total_requests, 2);
        assert_eq!(eph.summary.total_cost_millicents, 360);
        let boss = by_id("boss").expect("parent's own row stays separate");
        assert_eq!(boss.summary.total_requests, 1);
        // Unmapped eph id stays raw (honest — never guessed).
        assert!(by_id("eph-deadbeef").is_some());
        // The mapped raw eph id no longer appears as its own bucket.
        assert!(by_id("eph-1234abcd").is_none());

        // multi_vs_single: same fold, and window totals are unchanged by
        // attribution (it only relabels buckets, never drops rows).
        let report = t.multi_vs_single(7).await.unwrap();
        let row = report
            .rows
            .iter()
            .find(|r| r.agent_id == "boss (ephemeral)")
            .expect("folded row in multi_vs_single");
        assert_eq!(row.dispatch_requests, 2);
        assert_eq!(row.dispatch_cost_millicents, 360);
        assert_eq!(row.direct_requests, 0);
        assert_eq!(report.total_dispatch_cost_millicents, 360);
        assert_eq!(report.total_dispatch_requests, 2);
        // boss chat (180) + unmapped eph chat (180).
        assert_eq!(report.total_direct_cost_millicents, 360);
        assert_eq!(report.total_direct_requests, 2);
    }

    #[test]
    fn record_ephemeral_parent_rejects_empty_ids() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("eph2.db");
        assert!(record_ephemeral_parent_at(&db, "", "boss").is_err());
        assert!(record_ephemeral_parent_at(&db, "eph-x", "  ").is_err());
    }

    #[tokio::test]
    async fn multi_vs_single_empty_db_is_zero_not_error() {
        let dir = tempfile::tempdir().unwrap();
        let t = CostTelemetry::new(&dir.path().join("o4e.db")).unwrap();
        let report = t.multi_vs_single(7).await.unwrap();
        assert!(report.rows.is_empty());
        assert_eq!(report.total_dispatch_cost_millicents, 0);
        assert_eq!(report.total_direct_cost_millicents, 0);
        let (d, c) = t.dispatch_vs_direct_totals(24).await.unwrap();
        assert_eq!((d, c), (0, 0));
    }

    #[test]
    fn delegation_advisory_renders_dollars_and_citation() {
        let line = render_delegation_advisory(360, 180, 24);
        // Legacy unit is cents → ÷100 = dollars, two decimals.
        assert!(line.contains("$3.60"), "got: {line}");
        assert!(line.contains("$1.80"), "got: {line}");
        assert!(line.contains("24h"), "got: {line}");
        assert!(line.contains("2604.02460"), "got: {line}");
        // One compact line — no embedded newlines.
        assert!(!line.contains('\n'));
        // Zero data still renders (spawn responses never fail on this).
        let zero = render_delegation_advisory(0, 0, 24);
        assert!(zero.contains("$0.00"));
    }

    #[tokio::test]
    async fn non_cliff_record_does_not_set_flag() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("cost.db")).unwrap();

        let usage = TokenUsage {
            input_tokens: 5_000,
            cache_read_tokens: 50_000,
            cache_creation_tokens: 0,
            output_tokens: 500,
        };
        telemetry
            .record(
                "normal-agent",
                RequestType::Chat,
                "claude-sonnet-4-6",
                &usage,
            )
            .await;

        // total_input = 55_000 → well below the 180K threshold. Flag
        // must stay clear.
        assert!(!telemetry.is_under_cost_pressure("normal-agent"));
    }

    // ── WP-A2: per-model cost rollup ────────────────────────────────────
    //
    // `token_usage` has carried a `model` column since the first schema, but
    // every rollup grouped by agent / user / day — "which model is the money
    // going to?" was unanswerable without reading raw rows.

    /// Shared fixture: two models under two agents, with deliberately
    /// different token shapes so the per-model split is observable.
    async fn model_rollup_fixture(db: &Path) -> CostTelemetry {
        let telemetry = CostTelemetry::new(db).unwrap();
        // Opus: expensive, no cache.
        telemetry
            .record(
                "alpha",
                RequestType::Chat,
                "claude-opus-4-6",
                &TokenUsage {
                    input_tokens: 10_000,
                    cache_read_tokens: 0,
                    cache_creation_tokens: 2_000,
                    output_tokens: 3_000,
                },
            )
            .await;
        // Haiku: two calls, cache-heavy, cheap.
        for _ in 0..2 {
            telemetry
                .record(
                    "alpha",
                    RequestType::Chat,
                    "claude-haiku-4-5",
                    &TokenUsage {
                        input_tokens: 1_000,
                        cache_read_tokens: 9_000,
                        cache_creation_tokens: 0,
                        output_tokens: 100,
                    },
                )
                .await;
        }
        // A different agent, so the `agent_id` filter has something to exclude.
        telemetry
            .record(
                "beta",
                RequestType::Chat,
                "claude-haiku-4-5",
                &TokenUsage {
                    input_tokens: 500,
                    cache_read_tokens: 0,
                    cache_creation_tokens: 0,
                    output_tokens: 50,
                },
            )
            .await;
        telemetry
    }

    #[tokio::test]
    async fn summary_by_model_groups_and_sorts_by_cost() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = model_rollup_fixture(&dir.path().join("bm.db")).await;

        let rows = telemetry.summary_by_model(None, 0).await.unwrap();
        assert_eq!(rows.len(), 2, "two distinct models: {rows:?}");

        // Sorted by cost DESC — opus (10k input + 3k output) outspends three
        // small haiku calls.
        assert_eq!(rows[0].model, "claude-opus-4-6");
        assert_eq!(rows[1].model, "claude-haiku-4-5");
        assert!(rows[0].cost_millicents >= rows[1].cost_millicents);

        assert_eq!(rows[0].requests, 1);
        assert_eq!(rows[0].input_tokens, 10_000);
        assert_eq!(rows[0].output_tokens, 3_000);
        assert_eq!(rows[0].cache_creation_tokens, 2_000);
        assert_eq!(rows[0].cache_read_tokens, 0);

        // Haiku: 2 alpha calls + 1 beta call summed across agents.
        assert_eq!(rows[1].requests, 3);
        assert_eq!(rows[1].input_tokens, 1_000 * 2 + 500);
        assert_eq!(rows[1].cache_read_tokens, 9_000 * 2);
        assert_eq!(rows[1].output_tokens, 100 * 2 + 50);
    }

    #[tokio::test]
    async fn team_role_spend_is_task_scoped_and_legacy_rows_stay_unattributed() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("role_cost.db")).unwrap();
        let usage = TokenUsage {
            input_tokens: 1000,
            output_tokens: 100,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
        };
        telemetry
            .record("worker", RequestType::Chat, "gpt-5.5", &usage)
            .await;
        telemetry
            .record_team_role(
                "worker",
                RequestType::Dispatch,
                "executor",
                "task-a",
                "gpt-5.5",
                &usage,
            )
            .await;
        telemetry
            .record_team_role(
                "worker",
                RequestType::Dispatch,
                "planner",
                "task-b",
                "gpt-5.5",
                &usage,
            )
            .await;
        let a = telemetry.summary_by_role(Some("task-a"), 0).await.unwrap();
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].role, "executor");
        assert_eq!(a[0].requests, 1);
        let all = telemetry.summary_by_role(None, 0).await.unwrap();
        assert_eq!(all.len(), 2, "legacy NULL-role row must not be guessed");
    }

    #[tokio::test]
    async fn goal_round_scope_stamps_episode_and_round() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("goal_round_cost.db");
        let telemetry = CostTelemetry::new(&path).unwrap();
        // Reopen: the additive `round` migration must be idempotent.
        let telemetry2 = CostTelemetry::new(&path).unwrap();
        let usage = TokenUsage {
            input_tokens: 10,
            output_tokens: 2,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
        };
        crate::runtime::GOAL_ROUND_ATTRIBUTION
            .scope(
                crate::runtime::GoalRoundAttribution {
                    episode_id: "task-g".to_string(),
                    round: Some(3),
                },
                telemetry.record("alice", RequestType::Dispatch, "claude-sonnet-4-6", &usage),
            )
            .await;
        // Outside any scope: both columns stay NULL, as before.
        telemetry2
            .record("alice", RequestType::Dispatch, "claude-sonnet-4-6", &usage)
            .await;
        let conn = telemetry.conn.lock().await;
        let rows: Vec<(Option<String>, Option<i64>, Option<String>)> = conn
            .prepare("SELECT episode_id, round, role FROM token_usage ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], (Some("task-g".to_string()), Some(3), None));
        assert_eq!(rows[1], (None, None, None));
    }

    #[tokio::test]
    async fn ordinary_record_in_composer_scope_carries_role_once() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("scope_cost.db")).unwrap();
        let usage = TokenUsage {
            input_tokens: 10,
            output_tokens: 2,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
        };
        crate::runtime::ROLE_COST_ATTRIBUTION
            .scope(
                crate::runtime::RoleCostAttribution {
                    role: "planner",
                    episode_id: "task-p".to_string(),
                },
                telemetry.record("eph-member", RequestType::Dispatch, "gpt-5.5", &usage),
            )
            .await;
        let rows = telemetry.summary_by_role(Some("task-p"), 0).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].role, "planner");
        assert_eq!(rows[0].requests, 1);
    }

    #[tokio::test]
    async fn summary_by_model_filters_by_agent() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = model_rollup_fixture(&dir.path().join("bm_agent.db")).await;

        let rows = telemetry.summary_by_model(Some("beta"), 0).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].model, "claude-haiku-4-5");
        assert_eq!(rows[0].requests, 1, "beta made exactly one call");
        assert_eq!(rows[0].input_tokens, 500);

        // An agent with no rows is an empty vec, not an error.
        assert!(
            telemetry
                .summary_by_model(Some("nobody"), 0)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn summary_by_model_cost_matches_the_single_pricing_path() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("bm_cost.db")).unwrap();
        let usage = TokenUsage {
            input_tokens: 20_000,
            cache_read_tokens: 5_000,
            cache_creation_tokens: 1_000,
            output_tokens: 4_000,
        };
        telemetry
            .record("alpha", RequestType::Chat, "claude-sonnet-4-6", &usage)
            .await;

        let rows = telemetry.summary_by_model(None, 0).await.unwrap();
        assert_eq!(rows.len(), 1);
        // No second pricing path: the rollup must equal `cost_for`, the same
        // function `record` used to write the row.
        assert_eq!(
            rows[0].cost_millicents,
            cost_for("claude-sonnet-4-6", &usage),
            "per-model rollup re-derived cost instead of summing the stored column"
        );
        // `cost_usd` is a pure unit conversion of that same number.
        assert!(
            (rows[0].cost_usd - rows[0].cost_millicents as f64 / 100.0).abs() < f64::EPSILON,
            "cost_usd drifted from cost_millicents"
        );
        // Global summary and the per-model rollup must agree for the window.
        let global = telemetry.summary_global(1).await.unwrap();
        assert_eq!(global.total_cost_millicents, rows[0].cost_millicents);
    }

    #[tokio::test]
    async fn summary_by_model_buckets_blank_model_as_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("bm_unknown.db")).unwrap();
        telemetry
            .record(
                "alpha",
                RequestType::Chat,
                "", // pre-model-column history / CLI paths that report nothing
                &TokenUsage {
                    input_tokens: 100,
                    cache_read_tokens: 0,
                    cache_creation_tokens: 0,
                    output_tokens: 10,
                },
            )
            .await;
        let rows = telemetry.summary_by_model(None, 0).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].model, "(unknown)",
            "blank model must never be guessed"
        );
    }

    #[tokio::test]
    async fn summary_by_model_honors_the_since_cutoff() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = model_rollup_fixture(&dir.path().join("bm_since.db")).await;

        // A cutoff in the future excludes everything (honest empty, not an error).
        let future = chrono::Utc::now().timestamp() + 3_600;
        assert!(
            telemetry
                .summary_by_model(None, future)
                .await
                .unwrap()
                .is_empty()
        );

        // An hour ago includes everything just recorded.
        let hour_ago = chrono::Utc::now().timestamp() - 3_600;
        assert_eq!(
            telemetry
                .summary_by_model(None, hour_ago)
                .await
                .unwrap()
                .len(),
            2
        );
    }
}

#[cfg(test)]
mod month {
    use super::*;
    use duduclaw_agent::account_rotator::{account_log_id, AccountRotator, BudgetMonth, RotationStrategy};

    fn december() -> BudgetMonth {
        BudgetMonth::at("2026-12-10T00:00:00Z".parse().unwrap(), Some(chrono_tz::Asia::Taipei))
    }

    #[tokio::test]
    async fn metered_spend_by_account_uses_calendar_bounds_and_cents() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("cost_telemetry.db")).unwrap();
        let id = account_log_id("alice@example.test");
        {
            let conn = telemetry.conn.lock().await;
            for (time, billing, account, cents) in [
                ("2026-11-30T15:59:59+00:00", "metered", Some(id.as_str()), 900),
                ("2026-11-30T16:00:00+00:00", "metered", Some(id.as_str()), 120),
                ("2026-12-20T00:00:00Z", "metered", Some(id.as_str()), 25),
                ("2026-12-31T15:59:59+00:00", "metered", Some(id.as_str()), 7),
                ("2026-12-31T16:00:00+00:00", "metered", Some(id.as_str()), 800),
                ("2026-12-20T00:00:00Z", "subscription", Some(id.as_str()), 999),
                ("2026-12-20T00:00:00Z", "unknown", Some(id.as_str()), 999),
                ("2026-12-20T00:00:00Z", "metered", None, 999),
            ] {
                conn.execute("INSERT INTO token_usage (agent_id, request_type, created_at, account_id, billing, cost_millicents)
                    VALUES ('worker', 'chat', ?1, ?2, ?3, ?4)", params![time, account, billing, cents]).unwrap();
            }
        }
        let spend = telemetry.metered_spend_by_account(&december()).await.unwrap();
        assert_eq!(spend.len(), 1);
        assert_eq!(spend[&id], 152, "historical column contains cents, never divide by 1000");
        assert_eq!(spend[&id], month_spend(&*telemetry.conn.lock().await, &december()).unwrap()[&id]);
    }

    async fn configured_rotator(home: &Path) -> AccountRotator {
        let r = AccountRotator::new(RotationStrategy::Priority, 120);
        let config: toml::Table = r#"
            [account_loading]
            inherit_host_credentials = false
            [[accounts]]
            id = "alice@example.test"
            provider = "openai"
            api_key = "test-key"
            monthly_budget_cents = 100
        "#.parse().unwrap();
        r.load_from_config_table(home, &config).await.unwrap();
        seed_account_spend(&r, home).await;
        r
    }

    #[tokio::test]
    async fn backfill_sets_spent_from_ledger_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("cost_telemetry.db")).unwrap();
        telemetry.conn.lock().await.execute("INSERT INTO token_usage
            (agent_id, request_type, created_at, account_id, billing, cost_millicents)
            VALUES ('worker', 'chat', ?1, ?2, 'metered', 123)",
            params![chrono::Utc::now().to_rfc3339(), account_log_id("alice@example.test")]).unwrap();
        let first = configured_rotator(dir.path()).await;
        assert_eq!(first.status().await[0].spent_this_month, 123);
        assert!(first.select_for_provider("openai").await.is_none());
        drop(first);
        let restarted = configured_rotator(dir.path()).await;
        assert_eq!(restarted.status().await[0].spent_this_month, 123);
        assert!(restarted.budget_refused("openai").await);
    }

    #[tokio::test]
    async fn missing_ledger_is_zero_spend_without_creating_database() {
        let dir = tempfile::tempdir().unwrap();
        let r = configured_rotator(dir.path()).await;
        assert_eq!(r.status().await[0].spent_this_month, 0);
        assert!(r.status().await[0].is_available);
        assert!(r.status().await[0].budget_detail.is_none());
        assert!(r.select_for_provider("openai").await.is_some());
        assert!(!dir.path().join("cost_telemetry.db").exists(), "reader must not manufacture an empty ledger");
    }

    #[tokio::test]
    async fn ledger_unreadable_makes_metered_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("cost_telemetry.db"), b"corrupt ledger").unwrap();
        let r = configured_rotator(dir.path()).await;
        assert!(!r.status().await[0].is_available);
        assert!(r.status().await[0].budget_detail.is_some());
        std::fs::remove_file(dir.path().join("cost_telemetry.db")).unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("cost_telemetry.db")).unwrap();
        r.refresh_month().await;
        assert!(r.status().await[0].is_available);
        telemetry.conn.lock().await.execute_batch("DROP TABLE token_usage;").unwrap();
        let reloaded = configured_rotator(dir.path()).await;
        assert!(!reloaded.status().await[0].is_available);
    }

    #[tokio::test]
    async fn cleanup_retains_full_calendar_month_spend() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("cost_telemetry.db")).unwrap();
        {
            let conn = telemetry.conn.lock().await;
            for (billing, days) in [("metered", 31), ("metered", 33), ("unknown", 31)] {
                conn.execute("INSERT INTO token_usage (agent_id, request_type, created_at, billing, cost_millicents)
                    VALUES ('worker', 'chat', ?1, ?2, 10)",
                    params![(chrono::Utc::now() - chrono::Duration::days(days)).to_rfc3339(), billing]).unwrap();
            }
        }
        assert_eq!(telemetry.cleanup_old_records(30).await.unwrap(), 2);
        let remaining: i64 = telemetry.conn.lock().await.query_row(
            "SELECT COUNT(*) FROM token_usage WHERE billing = 'metered'", [], |row| row.get(0)).unwrap();
        assert_eq!(remaining, 1);
    }

    #[tokio::test]
    async fn invalid_spend_does_not_become_zero() {
        let dir = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&dir.path().join("cost_telemetry.db")).unwrap();
        telemetry.conn.lock().await.execute("INSERT INTO token_usage
            (agent_id, request_type, created_at, account_id, billing, cost_millicents)
            VALUES ('worker', 'chat', ?1, 'id', 'metered', -1)", params![december().start.to_rfc3339()]).unwrap();
        assert!(telemetry.metered_spend_by_account(&december()).await.is_err());
    }
}

/// Account token totals use the same half-open calendar window as money caps.
/// Missing attribution stays unattributed; never infer it from the vendor.
pub(crate) async fn account_tokens_for_month(home: &Path, month: duduclaw_agent::account_rotator::BudgetMonth)
    -> Result<std::collections::BTreeMap<String, u64>, String> {
    let path = home.join("cost_telemetry.db");
    tokio::task::spawn_blocking(move || {
        match std::fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(std::collections::BTreeMap::new()),
            Err(e) => return Err(format!("inspect account token ledger: {e}")),
            Ok(_) => {}
        }
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(|e| format!("open account token ledger: {e}"))?;
        let mut stmt = conn.prepare("SELECT account_id,
            SUM(input_tokens + output_tokens + cache_read_tokens + cache_creation_tokens),
            MIN(input_tokens), MIN(output_tokens), MIN(cache_read_tokens), MIN(cache_creation_tokens)
            FROM token_usage WHERE account_id IS NOT NULL
            AND julianday(created_at) >= julianday(?1) AND julianday(created_at) < julianday(?2)
            GROUP BY account_id").map_err(|e| format!("read account tokens: {e}"))?;
        let rows = stmt.query_map(params![month.start.to_rfc3339(), month.end.to_rfc3339()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?,
                (2..=5).map(|i| row.get::<_, i64>(i)).collect::<rusqlite::Result<Vec<_>>>()?))
        }).map_err(|e| format!("read account tokens: {e}"))?;
        let mut tokens = std::collections::BTreeMap::new();
        for row in rows {
            let (id, count, minima) = row.map_err(|e| format!("read account tokens: {e}"))?;
            if count < 0 || minima.iter().any(|n| *n < 0) { return Err("invalid negative account tokens".into()); }
            tokens.insert(id, count as u64);
        }
        Ok(tokens)
    }).await.map_err(|_| "account token reader failed".to_string())?
}

#[cfg(test)]
mod account_token_tests {
    use super::*;
    use duduclaw_agent::account_rotator::{account_log_id, BudgetMonth};

    fn december() -> BudgetMonth {
        BudgetMonth::at("2026-12-10T00:00:00Z".parse().unwrap(), Some(chrono_tz::Asia::Taipei))
    }

    #[tokio::test]
    async fn account_tokens_use_timezone_bounds_and_all_token_categories() {
        let home = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&home.path().join("cost_telemetry.db")).unwrap();
        let id = account_log_id("managed");
        {
            let conn = telemetry.conn.lock().await;
            for (account, time) in [
                (Some(id.as_str()), "2026-11-30T15:59:59Z"),
                (Some(id.as_str()), "2026-11-30T16:00:00Z"),
                (Some(id.as_str()), "2026-12-31T15:59:59Z"),
                (Some(id.as_str()), "2026-12-31T16:00:00Z"),
                (Some("cli:codex"), "2026-12-10T00:00:00Z"),
                (Some("env:openai"), "2026-12-10T00:00:00Z"),
                (None, "2026-12-10T00:00:00Z"),
            ] {
                conn.execute("INSERT INTO token_usage (agent_id, request_type, account_id, created_at,
                    input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens)
                    VALUES ('worker', 'chat', ?1, ?2, 10, 20, 3, 4)", params![account, time]).unwrap();
            }
        }
        let tokens = account_tokens_for_month(home.path(), december()).await.unwrap();
        assert_eq!(tokens.len(), 3);
        assert_eq!(tokens[&id], 74);
        assert_eq!(tokens["cli:codex"], 37);
        assert_eq!(tokens["env:openai"], 37);
    }

    #[tokio::test]
    async fn account_tokens_missing_ledger_is_empty_but_corruption_is_an_error() {
        let home = tempfile::tempdir().unwrap();
        assert!(account_tokens_for_month(home.path(), december()).await.unwrap().is_empty());
        let path = home.path().join("cost_telemetry.db");
        assert!(!path.exists(), "read must not create a ledger");
        std::fs::write(path, "corrupt").unwrap();
        assert!(account_tokens_for_month(home.path(), december()).await.is_err());
    }

    #[tokio::test]
    async fn account_tokens_reject_negative_values_instead_of_reporting_zero() {
        let home = tempfile::tempdir().unwrap();
        let telemetry = CostTelemetry::new(&home.path().join("cost_telemetry.db")).unwrap();
        telemetry.conn.lock().await.execute("INSERT INTO token_usage
            (agent_id, request_type, account_id, created_at, input_tokens, output_tokens)
            VALUES ('worker', 'chat', 'cli:codex', '2026-12-10T00:00:00Z', -1, 100)", []).unwrap();
        assert!(account_tokens_for_month(home.path(), december()).await.is_err());
    }
}
