//! Account selection: strategy application, provider filtering and the
//! seat/token accessors. Moved verbatim out of `account_rotator.rs`.

use super::*;

impl AccountRotator {
    /// Select the best available Anthropic account and return env vars for the
    /// `claude` CLI.
    ///
    /// Back-compat shim: identical to `select_for_provider("anthropic")`. Every
    /// pre-existing caller (gateway channel reply, claude_runner, agent runner,
    /// fork `RotatorProvider`) keeps working byte-for-byte.
    pub async fn select(&self) -> Option<AccountEnv> {
        self.select_for_provider("anthropic").await
    }

    /// [`select`](Self::select) restricted to an agent's configured
    /// `agent.toml [model] account_pool`.
    ///
    /// An empty `pool` is byte-identical to [`select`](Self::select).
    /// See [`select_for_provider_with_pool`](Self::select_for_provider_with_pool)
    /// for the full semantics (including the fail-open rule).
    pub async fn select_with_pool(&self, pool: &[String]) -> Option<AccountEnv> {
        self.select_for_provider_with_pool("anthropic", pool).await
    }

    /// Select the best available account *for a specific provider* and return
    /// its env vars + raw key.
    ///
    /// Only accounts whose `provider` matches are considered; health, cooldown,
    /// budget, and the rotation strategy are all applied *within* that provider
    /// pool. If the config declares no accounts for `provider`, a single
    /// ephemeral account is synthesized from the provider's standard env var
    /// (e.g. `OPENAI_API_KEY`) so a user with just that env var still rotates
    /// (trivially) through the same machinery. This fallback is disabled by
    /// `[account_loading] inherit_host_credentials = false`.
    pub async fn select_for_provider(&self, provider: &str) -> Option<AccountEnv> {
        self.select_for_provider_with_pool(provider, &[]).await
    }

    /// [`select_for_provider`](Self::select_for_provider) restricted to an
    /// agent's configured `agent.toml [model] account_pool`.
    ///
    /// The restriction is applied to the **candidate set only** — after the
    /// provider / health / cooldown / budget filters and *before* the rotation
    /// strategy runs — so Priority / LeastCost / Failover / RoundRobin keep
    /// their exact semantics, just over a narrower set.
    ///
    /// Semantics:
    /// - empty `pool` ⇒ byte-identical to [`select_for_provider`](Self::select_for_provider);
    /// - non-empty `pool` ⇒ candidates are those whose account `id` **or**
    ///   `label` equals a pool entry (trimmed, ASCII-case-insensitive — both
    ///   are user-visible in the dashboard account picker);
    /// - **fail-open**: a pool that matches no *available* account (stale ids,
    ///   renamed accounts, everything cooling down) logs a `warn` and falls
    ///   back to the full candidate set. A stale pool must never brick an
    ///   agent — availability outranks the operator's preference here, and the
    ///   warn is the signal to fix the config.
    pub async fn select_for_provider_with_pool(
        &self,
        provider: &str,
        pool: &[String],
    ) -> Option<AccountEnv> {
        self.select_for_provider_with_pool_excluding(provider, pool, &[]).await
    }

    /// [`select_with_pool`](Self::select_with_pool) that skips the account ids
    /// in `exclude` — the ones a retry loop already tried in this call.
    ///
    /// 2026-10-22 incident: the per-call retry loops ran "one attempt per
    /// account" but re-selected from scratch each time, so Priority picked the
    /// same refusing account on every attempt and a second, working account in
    /// the pool was never reached. Returns `None` once every candidate has been
    /// tried, which ends the loop.
    pub async fn select_with_pool_excluding(
        &self,
        pool: &[String],
        exclude: &[String],
    ) -> Option<AccountEnv> {
        self.select_for_provider_with_pool_excluding("anthropic", pool, exclude)
            .await
    }

    /// Provider-scoped [`select_with_pool_excluding`](Self::select_with_pool_excluding).
    pub async fn select_for_provider_with_pool_excluding(
        &self,
        provider: &str,
        pool: &[String],
        exclude: &[String],
    ) -> Option<AccountEnv> {
        self.select_pool_candidates(provider, pool, exclude, false, false).await
    }

    /// Only callers that enforce the endpoint policy may receive custom keys.
    pub async fn select_for_compat(&self, provider: &str) -> Option<AccountEnv> {
        self.select_pool_candidates(provider, &[], &[], false, true).await
    }

    /// Explicit host-credential opt-out also applies to utility fallback.
    pub fn allows_host_credentials(&self) -> bool {
        self.inherit_host_credentials.load(Ordering::Relaxed)
    }

    /// Utility jobs must never widen a configured pool, including after a
    /// failed attempt enters cooldown. Ambient fallback belongs to the caller.
    pub async fn select_with_strict_pool_excluding(
        &self, pool: &[String], exclude: &[String],
    ) -> Option<AccountEnv> {
        self.select_pool_candidates("anthropic", pool, exclude, true, false).await
    }

    async fn select_pool_candidates(
        &self, provider: &str, pool: &[String], exclude: &[String], strict: bool, custom_endpoints: bool,
    ) -> Option<AccountEnv> {
        let month = self.checked_month(Utc::now()).await;
        let accounts = self.accounts.read().await;
        let has_any_for_provider = accounts.iter().any(|a| a.provider == provider);
        let mut available: Vec<&Account> = accounts
            .iter()
            .filter(|a| a.provider == provider && a.is_available() && month.allows(a)
                && (custom_endpoints || a.base_url.is_none())
                && (!custom_endpoints || a.auth_method == AuthMethod::ApiKey))
            .collect();

        // Candidate-set narrowing by the agent's account pool (fail-open).
        match narrow_by_pool(&available, pool) {
            PoolNarrowing::NotRequested => {}
            PoolNarrowing::Applied(filtered) => available = filtered,
            PoolNarrowing::FailedOpen if strict => return None,
            PoolNarrowing::FailedOpen => {
                // Distinguish "the pool names accounts that do not exist" from
                // "they exist but are all cooling down" — the operator fix is
                // different (edit the pool vs. wait / add capacity). Computed
                // only on this cold path.
                let known = accounts
                    .iter()
                    .any(|a| a.provider == provider && account_in_pool(a, pool));
                warn!(
                    provider,
                    pool_entries = pool.len(),
                    pool_accounts_known = known,
                    "account_pool matched no available account — falling back to the full \
                     account set (fail-open). Fix `agent.toml [model] account_pool` if this \
                     is not intended."
                );
            }
        }

        // Exclusion runs AFTER pool narrowing: a pool member that was tried
        // and failed is still *available*, so it must not trigger the
        // fail-open above and hand the retry to an account outside the pool
        // (e.g. a paid API key the operator kept away from this agent).
        if !exclude.is_empty() {
            available.retain(|a| !exclude.iter().any(|id| *id == a.id));
        }

        if available.is_empty() {
            if !strict && !has_any_for_provider && month.vendor.allows(provider) && self.inherit_host_credentials.load(Ordering::Relaxed) {
                // Hold the accounts read lock through synchronous env lookup
                // so a reload cannot publish a different inheritance policy
                // between checking it and synthesizing an ambient account.
                return env_fallback_account_env(provider);
            }
            if !exclude.is_empty() {
                // A retry loop ran out of untried candidates; the caller
                // reports the last real error.
                return None;
            }
            warn!(provider, "No available accounts for rotation");
            return None;
        }

        self.select_available(&available).await
    }

    /// None means no opted-in account in this agent's pool: preserve host login.
    /// An opted-in pool that cannot serve the call is always an error, including
    /// broken credentials, exclusions, cooldowns and unreadable/exhausted budgets.
    pub async fn select_cli_account(
        &self, provider: &str, pool: &[String], exclude: &[String],
    ) -> Result<Option<AccountEnv>, String> {
        if !matches!(provider, "openai" | "xai") {
            return Err("no_usable_account: unsupported CLI provider".into());
        }
        let month = self.checked_month(Utc::now()).await;
        let accounts = self.accounts.read().await;
        let configured: Vec<_> = accounts.iter().filter(|a| a.provider == provider && a.cli_use
            && (pool.is_empty() || account_in_pool(a, pool))).collect();
        if configured.is_empty() {
            // Exclusions pin this call to managed authentication across retries,
            // even if a concurrent reload removes the last opted-in account.
            if exclude.is_empty() { return Ok(None); }
            return Err("no_usable_account: cli_use accounts exhausted".into());
        }
        let available: Vec<_> = configured.into_iter().filter(|a|
            a.auth_method == AuthMethod::ApiKey && a.base_url.is_none()
            && !a.api_key.is_empty() && a.is_available() && month.allows(a)
            && month.readable && month.vendor.allows(provider)
            && !exclude.iter().any(|id| id == &a.id)).collect();
        self.select_available(&available).await.map(Some)
            .ok_or_else(|| "no_usable_account: cli_use accounts exhausted, unhealthy, or account/vendor budget reached".into())
    }

    async fn select_available(&self, available: &[&Account]) -> Option<AccountEnv> {
        if available.is_empty() { return None; }
        let selected = match self.strategy {
            RotationStrategy::Priority | RotationStrategy::Failover => {
                available.iter().min_by_key(|a| a.priority).copied()
            }
            RotationStrategy::LeastCost => {
                // Prefer OAuth (subscription, no per-token cost), then least spent API key.
                let oauth: Vec<&&Account> = available.iter().filter(|a| a.auth_method == AuthMethod::OAuth).collect();
                if !oauth.is_empty() {
                    // Among OAuth accounts, the lowest "cost" tier is the one
                    // with the least spend. Within that equal-cost tier, rotate
                    // fairly using a least-recently-used tiebreaker instead of
                    // always picking index 0 — otherwise the first OAuth account
                    // takes every request and the others never get used.
                    let min_spent = oauth
                        .iter()
                        .map(|a| a.spent_this_month)
                        .min()
                        .unwrap_or(0);
                    oauth
                        .iter()
                        .filter(|a| a.spent_this_month == min_spent)
                        // `None` (never used) sorts before any timestamp, so
                        // unused accounts are preferred first.
                        .min_by_key(|a| a.last_used)
                        .map(|a| **a)
                } else {
                    available.iter().min_by_key(|a| a.spent_this_month).copied()
                }
            }
            RotationStrategy::RoundRobin => {
                let mut idx = self.round_robin_index.write().await;
                let selected = available[*idx % available.len()];
                *idx = (*idx + 1) % available.len();
                Some(selected)
            }
        };

        selected.map(|a| {
            info!(
                account = %account_log_id(&a.id),
                provider = %a.provider,
                method = ?a.auth_method,
                "Account selected for rotation"
            );
            build_account_env(a)
        })
    }

    /// Whether the pool currently has an *available* non-Anthropic OAuth
    /// subscription seat for `provider` that carries a stored seat credential.
    ///
    /// Read-only (no rotation side effects), so it is safe to call from the
    /// proxy's model-catalogue handler to fail-closed: no seat ⇒ no advertised
    /// models for that provider ⇒ 404/503, never a silent Anthropic fallback.
    pub async fn has_seat_for_provider(&self, provider: &str) -> bool {
        let accounts = self.accounts.read().await;
        accounts.iter().any(|a| {
            a.provider == provider
                && a.auth_method == AuthMethod::OAuth
                && a.is_available()
                && a.oauth_token.as_ref().is_some_and(|t| !t.is_empty())
        })
    }

    /// Swap the in-memory seat credential after a token refresh (Qwen seat
    /// rotation). Without this, the next request would re-read the stale
    /// in-memory bundle and try to refresh with an already-rotated (revoked)
    /// refresh token. The caller is responsible for the encrypted persist to
    /// `config.toml`; this only updates the live pool.
    pub async fn update_seat_token(&self, account_id: &str, new_token: &str) {
        let mut accounts = self.accounts.write().await;
        if let Some(acc) = accounts
            .iter_mut()
            .find(|a| a.id == account_id && a.auth_method == AuthMethod::OAuth)
        {
            acc.oauth_token = Some(new_token.to_string());
        } else {
            warn!(account = %account_log_id(account_id), "update_seat_token: no OAuth account with this id");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn fixture() -> (tempfile::TempDir, AccountRotator) {
        let home = tempfile::tempdir().unwrap();
        let config = "[account_loading]\ninherit_host_credentials=false\n\
            [[accounts]]\nid='first'\nprovider='openai'\ntype='api_key'\napi_key='fixture-first'\ncli_use=true\npriority=1\n\
            [[accounts]]\nid='second'\nprovider='openai'\ntype='api_key'\napi_key='fixture-second'\ncli_use=true\npriority=2\n\
            [[accounts]]\nid='api-only'\nprovider='openai'\ntype='api_key'\napi_key='fixture-api'\npriority=0\n";
        let rotator = AccountRotator::new(RotationStrategy::Priority, 120);
        rotator.load_from_config_table(home.path(), &config.parse().unwrap()).await.unwrap();
        (home, rotator)
    }

    #[tokio::test]
    async fn rate_limited_cli_account_rotates() {
        let (_home, rotator) = fixture().await;
        let first = rotator.select_cli_account("openai", &[], &[]).await.unwrap().unwrap();
        assert_eq!(first.id, "first");
        rotator.on_rate_limited(&first.id).await;
        let second = rotator.select_cli_account("openai", &[], &[first.id]).await.unwrap().unwrap();
        assert_eq!(second.id, "second");
        rotator.on_auth_failed(&second.id, AuthFailureKind::InvalidToken).await;
        assert!(rotator.select_cli_account("openai", &[], &[]).await.is_err());
    }

    #[tokio::test]
    async fn cli_pool_never_widens_after_cooldown() {
        let (_home, rotator) = fixture().await;
        rotator.on_rate_limited("first").await;
        assert!(rotator.select_cli_account("openai", &["first".into()], &[]).await.is_err());
        assert!(rotator.select_cli_account("openai", &["api-only".into()], &[]).await.unwrap().is_none());
        assert!(rotator.select_cli_account("xai", &[], &["previous".into()]).await.is_err());
    }

    #[tokio::test]
    async fn cli_unreadable_ledger_and_vendor_cap_fail_closed() {
        let (_home, rotator) = fixture().await;
        rotator.backfill_month(Err("unreadable".into())).await;
        assert!(rotator.select_cli_account("openai", &[], &[]).await.is_err());
        rotator.backfill_month(Ok(Default::default())).await;
        for account in rotator.accounts.write().await.iter_mut() { account.vendor_budget_blocked = true; }
        assert!(rotator.select_cli_account("openai", &[], &[]).await.is_err());
    }

    #[test]
    fn cli_use_config_rejects_wrong_types_and_providers() {
        for text in ["cli_use='true'", "cli_use=true\nprovider='anthropic'",
            "cli_use=true\nprovider='openai'\ntype='oauth'",
            "cli_use=true\nprovider='xai'\nbase_url='https://example.test'"] {
            assert!(validate_cli_use_config(&text.parse().unwrap()).is_err());
        }
        assert!(validate_cli_use_config(&"provider='openai'\ncli_use=true".parse().unwrap()).is_ok());
        assert!(validate_cli_use_config(&toml::Table::new()).is_ok());
    }
}
