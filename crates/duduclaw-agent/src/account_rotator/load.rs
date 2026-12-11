//! Free helpers behind the load path: cooldown maths, OAuth-session
//! detection, secret resolution, the provider env table and the
//! `account_pool` narrowing. Moved verbatim out of `account_rotator.rs`.

use super::*;

/// Next cooldown deadline after a probe confirms the credential is dead:
/// double whatever is left, capped at 6 h.
///
/// An expired / absent cooldown has nothing to double, so it restarts at the
/// [`AUTH_DEAD_BASE_MINUTES`] base — doubling zero would hand the account
/// straight back to the next tick, which is the loop this whole change exists
/// to break.
pub(super) fn doubled_cooldown(current: Option<DateTime<Utc>>) -> DateTime<Utc> {
    let now = Utc::now();
    let next = match current
        .map(|cd| cd - now)
        .filter(|d| *d > chrono::Duration::zero())
    {
        Some(remaining) => remaining
            .checked_mul(2)
            .unwrap_or_else(|| chrono::Duration::minutes(AUTH_DEAD_CAP_MINUTES)),
        None => chrono::Duration::minutes(AUTH_DEAD_BASE_MINUTES),
    };
    now + next.min(chrono::Duration::minutes(AUTH_DEAD_CAP_MINUTES))
}

// ── OAuth helpers ───────────────────────────────────────────

/// Whether the Anthropic host-login auto-detect should still run for the
/// loaded pool: yes unless an **Anthropic** OAuth account is already
/// configured. Foreign-provider OAuth seats (copilot / qwen / codex from
/// `duduclaw auth device`) do not count — they serve a different provider
/// pool and must never mask the missing Anthropic session (pure, testable).
pub(super) fn should_autodetect_anthropic_oauth(loaded: &[Account]) -> bool {
    !loaded
        .iter()
        .any(|a| a.auth_method == AuthMethod::OAuth && a.provider == "anthropic")
}

/// Detect the default OAuth session via `claude auth status`.
///
/// Works with all Claude Code versions — does not depend on `.credentials.json`
/// which no longer exists in recent versions. The `claude` CLI manages its own
/// auth state (OS keychain / internal storage).
///
/// ## Two different sessions look identical to `claude auth status`
///
/// `loggedIn: true` is reported both when the CLI found a keychain session
/// **and** when it merely read `CLAUDE_CODE_OAUTH_TOKEN` out of the ambient
/// environment (the `setup-token` flow every container deployment uses).
///
/// Before the P3 env scrub those two were interchangeable here, because a
/// spawned child inherited the gateway's environment and found the token by
/// itself. Since v1.61.0 the spawn environment is an allowlist that
/// deliberately drops `*_TOKEN`, so an account carrying neither `oauth_token`
/// nor a usable keychain leaves the child with no credential at all —
/// every dispatch dies as `authentication_failed`, while a manual
/// `claude -p` in the same container still works (it *does* inherit the env).
///
/// So: when the session came from the env var, capture that token on the
/// account. `build_env_for` then injects it explicitly, which is exactly what
/// the scrub intends — credentials travel as data, not as ambient state.
pub(super) fn detect_default_oauth_session() -> Option<Account> {
    let claude = duduclaw_core::which_claude()?;
    let host_config_dir = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty());
    let claude_dir = host_config_dir.as_ref().map(|dir| PathBuf::from(dir.as_os_str()))
        .or_else(|| dirs::home_dir().map(|home| home.join(".claude")))?;
    // Captured before the probe so a token-derived session is never mistaken
    // for a keychain one.
    let env_token = std::env::var("CLAUDE_CODE_OAUTH_TOKEN")
        .ok()
        .filter(|t| !t.trim().is_empty());

    let mut cmd = oauth_status_command(&claude);
    if let Some(dir) = &host_config_dir { cmd.env("CLAUDE_CONFIG_DIR", dir); }
    if let Some(token) = &env_token {
        cmd.env("CLAUDE_CODE_OAUTH_TOKEN", token);
    }
    let output = cmd
        .args(["auth", "status"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let json: serde_json::Value = serde_json::from_str(&stdout).ok()?;

    let logged_in = json.get("loggedIn").and_then(|v| v.as_bool()).unwrap_or(false);
    if !logged_in {
        return None;
    }

    let subscription = json
        .get("subscriptionType")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");
    let email = json
        .get("email")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    info!(provider = "anthropic", method = "OAuth", "OAuth session detected via `claude auth status`");

    Some(Account {
        id: "oauth-default".to_string(),
        auth_method: AuthMethod::OAuth,
        provider: "anthropic".to_string(),
        base_url: None,
        allow_private_network: false,
        cli_use: false,
        priority: 1, // OAuth preferred over API key
        monthly_budget_cents: 0,
        tags: Vec::new(),
        profile: "default".to_string(),
        email: email.to_string(),
        subscription: subscription.to_string(),
        label: if env_token.is_some() {
            "setup-token".to_string()
        } else {
            "本機登入".to_string()
        },
        expires_at: None, // OS keychain manages token lifecycle
        api_key: String::new(),
        // `Some` ⇒ inject explicitly (setup-token deployments); `None` ⇒ let the
        // CLI read its own keychain via `credentials_dir`.
        oauth_token: env_token,
        credentials_dir: Some(claude_dir),
        is_healthy: true,
        consecutive_errors: 0,
        spent_this_month: 0,
        vendor_budget_blocked: false,
        cooldown_until: None,
        last_used: None,
        total_requests: 0,
        // `claude auth status` said `loggedIn: true` — which, per this
        // function's own doc comment, proves only that *some* session exists.
        // Unverified until a real request (or a real probe) succeeds.
        credential_state: CredentialState::Unverified,
        auth_dead_strikes: 0,
        next_probe_at: None,
        probe_failures: 0,
    })
}

/// Start from the shared allowlist; callers add only the selected account's auth.
pub(super) fn oauth_status_command(binary: &str) -> std::process::Command {
    let mut cmd = duduclaw_core::platform::command_for(binary);
    duduclaw_core::spawn_env::apply_agent_cli_env_allowlist_std(&mut cmd);
    cmd
}

#[cfg(test)]
mod oauth_status_env_tests {
    use super::*;

    #[test]
    fn status_probe_scrubs_ambient_secrets_and_keeps_explicit_account_auth() {
        let mut cmd = duduclaw_core::platform::command_for("fixture-never-spawned");
        cmd.env("CLAUDE_CODE_MESSAGING_TOKEN", "fixture-messaging");
        cmd.env("ANTHROPIC_API_KEY", "fixture-unrelated-key");
        duduclaw_core::spawn_env::apply_agent_cli_env_allowlist_std(&mut cmd);
        cmd.env("CLAUDE_CODE_OAUTH_TOKEN", "fixture-selected-token");
        cmd.env("CLAUDE_CONFIG_DIR", "/fixture/selected-profile");
        let env: std::collections::HashMap<_, _> = cmd.get_envs().collect();
        assert!(!env.contains_key(std::ffi::OsStr::new("CLAUDE_CODE_MESSAGING_TOKEN")));
        assert!(!env.contains_key(std::ffi::OsStr::new("ANTHROPIC_API_KEY")));
        assert_eq!(env[std::ffi::OsStr::new("CLAUDE_CODE_OAUTH_TOKEN")], Some(std::ffi::OsStr::new("fixture-selected-token")));
        assert_eq!(env[std::ffi::OsStr::new("CLAUDE_CONFIG_DIR")], Some(std::ffi::OsStr::new("/fixture/selected-profile")));
    }
}

/// Resolve OAuth credentials directory for a named profile.
///
/// Modern Claude CLI versions no longer use `.credentials.json` — auth is
/// managed via OS keychain / internal storage. We check for the directory
/// itself (which still exists) and fall back to `.credentials.json` for
/// older versions.
pub(super) fn resolve_oauth_credentials(profile: &str) -> Option<PathBuf> {
    let claude_dir = dirs::home_dir()?.join(".claude");

    let dir = if profile == "default" || profile.is_empty() {
        claude_dir.clone()
    } else {
        claude_dir.join("profiles").join(profile)
    };

    if !dir.exists() {
        return None;
    }

    // Accept if directory exists — modern CLI manages auth internally.
    // Legacy check (.credentials.json) is subsumed: if the file exists,
    // the directory also exists.
    Some(dir)
}

// ── API Key helpers ─────────────────────────────────────────

/// Load the `[secret_manager]` config from a top-level config table.
///
/// `table` here is a sub-table (e.g. `[api]` or an `[[accounts]]` entry), so we
/// cannot read `[secret_manager]` from it directly. The rotator only has the
/// per-account table at the call sites, not the full config, so we re-read the
/// top-level config to recover `[secret_manager]`. Absent / malformed →
/// `Default` (backend `local`), matching the gateway's fail-safe behavior.
async fn load_secret_manager_config(home_dir: &Path) -> SecretManagerConfig {
    let config_path = home_dir.join("config.toml");
    let content = match tokio::fs::read_to_string(&config_path).await {
        Ok(c) => c,
        Err(_) => return SecretManagerConfig::default(),
    };
    content
        .parse::<toml::Table>()
        .ok()
        .and_then(|t| {
            t.get("secret_manager")
                .cloned()
                .and_then(|v| v.try_into().ok())
        })
        .unwrap_or_default()
}

#[cfg(test)]
pub(super) const API_KEY_ENC_FIELDS: &[&str] = &["anthropic_api_key_enc", "api_key_enc"];

/// Encrypted-field name an `[[accounts]] type = "oauth"` entry may carry.
pub(super) const OAUTH_TOKEN_ENC_FIELDS: &[&str] = &["oauth_token_enc"];

/// Whether the entry declares at least one of `fields` with a non-empty value.
///
/// The D4 detector's precondition: "the operator stored a credential here".
/// A field that is absent (or present but blank) is *not* a broken credential
/// — an OAuth entry with no `oauth_token_enc` legitimately relies on the OS
/// keychain, and must keep behaving exactly as before.
pub(super) fn has_nonempty_field(table: &toml::Table, fields: &[&str]) -> bool {
    fields.iter().any(|name| {
        table
            .get(*name)
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty())
    })
}

/// Resolve an `[[accounts]]` entry's OAuth token from a TOML table.
///
/// WP-8A: goes through the shared [`SecretRef`] resolver instead of a
/// hand-rolled "decrypt keyfile, else resolve secret:// reference" pair that
/// duplicated `SecretRef`'s own logic.
///
/// Precedence:
/// 1. inline `oauth_token_enc` (decrypted via the per-machine keyfile)
/// 2. `oauth_token` plaintext that is a `secret://` reference
///
/// A non-reference plaintext `oauth_token` is intentionally NOT consumed
/// (preserving prior behavior, which only ever read `oauth_token_enc`) — the
/// plaintext candidate passed to [`SecretRef::classify`] is pre-filtered to
/// `None` unless it is itself a `secret://` reference, so a bare plaintext
/// token can never be picked up through this path.
pub(super) async fn resolve_oauth_token(home_dir: &Path, table: &toml::Table) -> Option<String> {
    let enc = table.get("oauth_token_enc").and_then(|v| v.as_str());
    let plain = table
        .get("oauth_token")
        .and_then(|v| v.as_str())
        .filter(|s| s.starts_with("secret://"));
    if enc.is_none() && plain.is_none() {
        return None;
    }
    let sm_cfg = load_secret_manager_config(home_dir).await;
    SecretRef::classify(enc, plain)
        .resolve(&sm_cfg, home_dir)
        .await
        .map(|s| s.expose_owned())
}

/// Resolve API key from a TOML table.
///
/// WP-8A: goes through the shared [`SecretRef`] resolver (credentials
/// doctrine) instead of a hand-rolled "decrypt keyfile, else resolve
/// secret:// reference, else use literally" chain — this was the last of the
/// account_rotator dialects listed in `DESIGN-credentials-doctrine-2026-08.md`
/// §1.1 as reading `secret://` itself rather than sharing the canonical
/// classifier.
///
/// Resolution precedence (unchanged from before this consolidation, since
/// `anthropic_api_key_enc` / `api_key_enc` are two *alternative field names*
/// for the same slot, not an enc/plain pair — encrypted always wins over
/// plaintext regardless of which name holds it):
/// 1. Inline `*_enc` (decrypted via the per-machine keyfile) — tries
///    `anthropic_api_key_enc` then `api_key_enc`.
/// 2. A plaintext field that is a `secret://<backend>/<name>` reference →
///    resolved through the configured secret backend — tries
///    `anthropic_api_key` then `api_key`.
/// 3. A plaintext field used as-is (legacy / dev) — same two names.
pub async fn resolve_api_key(home_dir: &Path, table: &toml::Table) -> String {
    let sm_cfg = load_secret_manager_config(home_dir).await;

    for key_name in &["anthropic_api_key_enc", "api_key_enc"] {
        let enc = table.get(*key_name).and_then(|v| v.as_str());
        if let Some(secret) = SecretRef::classify(enc, None)
            .resolve(&sm_cfg, home_dir)
            .await
        {
            return secret.expose_owned();
        }
    }
    for key_name in &["anthropic_api_key", "api_key"] {
        let plain = table.get(*key_name).and_then(|v| v.as_str());
        if let Some(p) = plain
            && !p.is_empty()
            && !p.starts_with("secret://")
        {
            warn!("Using plaintext API key — run `duduclaw onboard` to encrypt");
        }
        if let Some(secret) = SecretRef::classify(None, plain)
            .resolve(&sm_cfg, home_dir)
            .await
        {
            return secret.expose_owned();
        }
        // A `secret://` reference that failed to resolve falls through to
        // the next key name (treated as unset), matching prior behavior.
    }
    String::new()
}

// ── Provider env-var map ────────────────────────────────────

/// Standard environment-variable name(s) for a provider's API key.
///
/// Thin delegate to `duduclaw_core::provider_env::provider_env_key_names`, the
/// single source of truth for this table (WP-8B, `commercial/docs/specs/DESIGN-credentials-doctrine-2026-08.md`
/// §3 P3). `duduclaw-agent` already depends on `duduclaw-core` (see
/// `Cargo.toml`), so there is no new dependency edge — this used to be a third
/// hand-copied table that had already drifted in comments from the canonical
/// one; behavior (match arms) was verified byte-identical before collapsing.
/// The FIRST name is the canonical one emitted onto a subprocess; the
/// remaining names are accepted aliases when *reading* an env-var fallback
/// value. Unknown providers → empty slice.
pub(super) fn provider_env_key_names(provider: &str) -> &'static [&'static str] {
    duduclaw_core::provider_env::provider_env_key_names(provider)
}

/// Human-facing catalogue of consumer subscription sources the rotator can
/// carry as OAuth pool members (`provider` id → display label).
///
/// Descriptive metadata for status / validation surfaces only — it does NOT
/// gate rotation (any `provider` string is accepted on an account). Codex
/// (`openai`) is live through the Codex runtime's host-login inheritance; the
/// remaining entries are PENDING-LIVE on provider-specific device-code flows.
pub fn known_subscription_providers() -> &'static [(&'static str, &'static str)] {
    &[
        ("anthropic", "Claude Pro/Max"),
        ("openai", "ChatGPT (Codex)"),
        ("github", "GitHub Copilot"),
        ("qwen", "Qwen Portal"),
    ]
}

// ── Account-pool matching (agent.toml [model] account_pool) ─────────

/// Whether an `account_pool` declaration carries at least one usable entry.
///
/// Blank / whitespace-only entries are ignored so a config like
/// `account_pool = ["", "  "]` behaves as "unset" rather than as a pool that
/// matches nothing (which would fail-open anyway, but with a misleading warn).
pub(crate) fn has_pool_entries(pool: &[String]) -> bool {
    pool.iter().any(|p| !p.trim().is_empty())
}

/// Result of narrowing a candidate set by an agent's `account_pool`.
///
/// Split out as a pure decision so the fail-open rule is unit-testable without
/// a rotator, a config file, or a tracing subscriber.
#[derive(Debug)]
pub(crate) enum PoolNarrowing<'a> {
    /// No pool declared (or only blank entries) — candidate set untouched.
    NotRequested,
    /// The pool matched at least one available account; rotate over these.
    Applied(Vec<&'a Account>),
    /// The pool matched no available account. The caller MUST keep the full
    /// candidate set (a stale pool must never brick an agent) and log a warn.
    FailedOpen,
}

/// Narrow `available` to the accounts named by `pool` (see [`PoolNarrowing`]).
///
/// Pure: no I/O, no logging, no rotator state. Applied *before* the rotation
/// strategy runs, so Priority / LeastCost / Failover / RoundRobin keep their
/// exact semantics over the narrowed set.
pub(crate) fn narrow_by_pool<'a>(available: &[&'a Account], pool: &[String]) -> PoolNarrowing<'a> {
    if available.is_empty() || !has_pool_entries(pool) {
        return PoolNarrowing::NotRequested;
    }
    let filtered: Vec<&Account> = available
        .iter()
        .copied()
        .filter(|a| account_in_pool(a, pool))
        .collect();
    if filtered.is_empty() {
        PoolNarrowing::FailedOpen
    } else {
        PoolNarrowing::Applied(filtered)
    }
}

/// `[[accounts]] tags` (dashboard 帳號 → 標籤). Non-string and blank entries
/// are dropped; at most 32 tags of ≤64 chars are kept.
pub(crate) fn parse_account_tags(acc_table: &toml::Table) -> Vec<String> {
    acc_table
        .get("tags")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .map(str::trim)
                .filter(|t| !t.is_empty() && t.chars().count() <= 64)
                .take(32)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Whether `account` is named by the agent's `account_pool`.
///
/// Matching is **exact** (after trimming, ASCII-case-insensitive) against the
/// account `id`, the user-visible `label` and the account's `tags` — operators reference any of them,
/// since the dashboard picker shows the label. Deliberately NOT a substring
/// test (project convention 2: no unanchored `contains` for routing decisions);
/// `word_contains_ci`-style fuzziness would let a pool entry `main` capture an
/// unrelated `main-backup` account.
pub(crate) fn account_in_pool(account: &Account, pool: &[String]) -> bool {
    pool.iter().any(|entry| {
        let entry = entry.trim();
        if entry.is_empty() {
            return false;
        }
        if entry.eq_ignore_ascii_case(account.id.trim()) {
            return true;
        }
        let label = account.label.trim();
        if !label.is_empty() && entry.eq_ignore_ascii_case(label) {
            return true;
        }
        // v1.68.0: a pool entry may also name a tag shared by several
        // accounts (exact, same rules as id / label).
        account
            .tags
            .iter()
            .any(|t| !t.trim().is_empty() && entry.eq_ignore_ascii_case(t.trim()))
    })
}

/// Build the subprocess env vars + direct-API metadata for a selected account.
///
/// Anthropic emission is unchanged from the original inline logic (API key vs.
/// OAuth token vs. keychain `CLAUDE_CONFIG_DIR`). Non-Anthropic providers emit
/// the provider's canonical key env var instead, and every API-key account
/// additionally exposes its raw key on `AccountEnv.raw_key`.
pub(super) fn build_account_env(a: &Account) -> AccountEnv {
    let mut env_vars = HashMap::new();
    let mut raw_key = None;
    let mut seat_token = None;

    if a.provider == "anthropic" {
        match a.auth_method {
            AuthMethod::ApiKey => {
                env_vars.insert("ANTHROPIC_API_KEY".to_string(), a.api_key.clone());
                if !a.api_key.is_empty() {
                    raw_key = Some(a.api_key.clone());
                }
            }
            AuthMethod::OAuth => {
                if let Some(ref token) = a.oauth_token {
                    // setup-token account: inject token via env var
                    env_vars.insert("CLAUDE_CODE_OAUTH_TOKEN".to_string(), token.clone());
                } else if let Some(dir) = &a.credentials_dir {
                    // OS keychain account: only set CLAUDE_CONFIG_DIR when it differs
                    // from the default `~/.claude`.
                    //
                    // CRITICAL: setting `CLAUDE_CONFIG_DIR=~/.claude` explicitly —
                    // even with the SAME value as the default — makes `claude` CLI
                    // stop looking at the OS keychain for credentials, producing
                    // "Not logged in · Please run /login" for every call. The CLI
                    // only uses the keychain when no `CLAUDE_CONFIG_DIR` is set.
                    //
                    // Leave the env var unset for the default session so claude
                    // CLI picks up keychain auth normally. Non-default profile
                    // directories (e.g. `~/.claude/profiles/work`) still get the
                    // env var because they need explicit pointing.
                    // The rotated spawn path (duduclaw_core::spawn_env::apply_claude_account_env)
                    // removes every Claude credential selector first, so leaving
                    // CLAUDE_CONFIG_DIR unset for the default profile means it is
                    // ABSENT in the child (keychain default), never inherited
                    // from an ambient tenant.
                    let is_default_home = dirs::home_dir()
                        .map(|h| h.join(".claude"))
                        .is_some_and(|default_dir| default_dir == *dir);
                    if !is_default_home {
                        env_vars.insert(
                            "CLAUDE_CONFIG_DIR".to_string(),
                            dir.to_string_lossy().to_string(),
                        );
                    }
                }
                // Ensure API key doesn't override OAuth
                env_vars.insert("ANTHROPIC_API_KEY".to_string(), String::new());
            }
        }
    } else {
        // Non-Anthropic provider.
        match a.auth_method {
            AuthMethod::ApiKey => {
                // Emit the provider's canonical env var so a subprocess sees the
                // right variable, and expose the raw key for direct-API callers.
                if let Some(name) = provider_env_key_names(&a.provider).first() {
                    env_vars.insert((*name).to_string(), a.api_key.clone());
                }
                if !a.api_key.is_empty() {
                    raw_key = Some(a.api_key.clone());
                }
            }
            AuthMethod::OAuth => {
                // Subscription OAuth for a non-Anthropic provider (ChatGPT Codex
                // / GitHub Copilot / Qwen Portal). Token acquisition + injection
                // is runtime-specific:
                //   - Codex (openai): inherits the host ChatGPT login — nothing
                //     to inject here (the runtime already sees it).
                //   - Copilot / Qwen: PENDING-LIVE (device-code flows need
                //     provider-specific credentials we do not fabricate).
                // We deliberately do NOT invent env-var names for tokens we
                // cannot verify, and do NOT expose the seat token as `raw_key`
                // (it is a subscription seat, not an API key — a direct-API
                // caller must not treat it as one). The account remains a
                // first-class rotation member: `provider` is carried below.
                //
                // When a persisted seat credential IS present (e.g. a GitHub
                // OAuth token minted by `duduclaw auth device --provider
                // copilot`, decrypted from `oauth_token_enc` at load time), it
                // is surfaced on `seat_token` so `duduclaw proxy` can exchange
                // it for a short-lived upstream token and forward the seat.
                if let Some(ref token) = a.oauth_token {
                    if !token.is_empty() {
                        seat_token = Some(token.clone());
                    }
                }
            }
        }
    }

    AccountEnv {
        id: a.id.clone(),
        auth_method: a.auth_method.clone(),
        provider: a.provider.clone(),
        base_url: a.base_url.clone(),
        allow_private_network: a.allow_private_network,
        raw_key,
        seat_token,
        env_vars,
    }
}

/// Synthesize a single ephemeral API-key selection from a provider's standard
/// env var, used when the config declares no accounts for that provider.
///
/// Returns `None` when the provider is unknown or its env var is unset/empty.
/// The ephemeral id (`<provider>-env`) intentionally does not correspond to any
/// stored account, so `on_success`/`on_error` for it are harmless no-ops — the
/// single ephemeral account has no persistent budget/cooldown state to track.
pub(super) fn env_fallback_account_env(provider: &str) -> Option<AccountEnv> {
    let names = provider_env_key_names(provider);
    let emit_name = *names.first()?;
    let key = names
        .iter()
        .filter_map(|n| std::env::var(n).ok())
        .find(|v| !v.is_empty())?;

    let mut env_vars = HashMap::new();
    env_vars.insert(emit_name.to_string(), key.clone());
    info!(
        provider,
        "No configured accounts for provider — using ephemeral env-var account"
    );
    Some(AccountEnv {
        id: format!("{provider}-env"),
        auth_method: AuthMethod::ApiKey,
        provider: provider.to_string(),
        base_url: None,
        allow_private_network: false,
        raw_key: Some(key),
        seat_token: None,
        env_vars,
    })
}

/// Create a rotator from config.toml rotation settings.
pub fn create_from_config(config: &toml::Table) -> AccountRotator {
    let rotation = config.get("rotation").and_then(|v| v.as_table());
    let strategy_str = rotation.and_then(|r| r.get("strategy")).and_then(|v| v.as_str()).unwrap_or("priority");
    let cooldown = rotation.and_then(|r| r.get("cooldown_after_rate_limit_seconds")).and_then(|v| v.as_integer()).unwrap_or(120) as u64;
    let rotator = AccountRotator::new(RotationStrategy::from_str(strategy_str), cooldown);
    let inherit = host_credentials_policy(config).unwrap_or_else(|error| {
        warn!(error, "Invalid account loading policy — ambient credentials disabled");
        false
    });
    rotator.inherit_host_credentials.store(inherit, Ordering::Relaxed);
    rotator
}

/// Missing settings preserve host inheritance; malformed settings must never
/// turn an intended opt-out back into automatic credential discovery.
pub fn host_credentials_policy(config: &toml::Table) -> Result<bool, String> {
    let Some(section) = config.get("account_loading") else { return Ok(true); };
    let table = section.as_table()
        .ok_or_else(|| "account_loading must be a table".to_string())?;
    match table.get("inherit_host_credentials") {
        None => Ok(true),
        Some(value) => value.as_bool()
            .ok_or_else(|| "account_loading.inherit_host_credentials must be a boolean".to_string()),
    }
}

/// Validate account shapes before resolving secrets or discovering host login.
/// Diagnostics deliberately exclude TOML source and account identifiers.
pub fn validate_account_config(config: &toml::Table) -> Result<(), String> {
    let invalid = || "Invalid account configuration".to_owned();
    if let Some(section) = config.get("secret_manager") {
        let _: SecretManagerConfig = section.clone().try_into().map_err(|_| invalid())?;
    }
    if let Some(section) = config.get("api") {
        let table = section.as_table().ok_or_else(invalid)?;
        for key in ["anthropic_api_key", "anthropic_api_key_enc", "api_key", "api_key_enc",
            "oauth_token", "oauth_token_enc"] {
            if table.get(key).is_some_and(|value| !value.is_str()) { return Err(invalid()); }
        }
    }
    let Some(section) = config.get("accounts") else { return Ok(()); };
    for account in section.as_array().ok_or_else(invalid)? {
        let table = account.as_table().ok_or_else(invalid)?;
        validate_cli_use_config(table)?;
        duduclaw_core::base_url_policy::validate_account_endpoint(table).map_err(str::to_owned)?;
        for key in ["id", "type", "provider", "profile", "email", "subscription", "label", "expires_at",
            "anthropic_api_key", "anthropic_api_key_enc", "api_key", "api_key_enc", "oauth_token", "oauth_token_enc"] {
            if table.get(key).is_some_and(|value| !value.is_str()) { return Err(invalid()); }
        }
        if table.get("type").and_then(|value| value.as_str())
            .is_some_and(|value| !matches!(value, "api_key" | "oauth")) { return Err(invalid()); }
        for key in ["priority", "monthly_budget_cents"] {
            if table.get(key).is_some_and(|value| value.as_integer().is_none_or(|n| n < 0)) {
                return Err(invalid());
            }
        }
        if table.get("tags").is_some_and(|value| value.as_array()
            .is_none_or(|tags| tags.iter().any(|tag| !tag.is_str()))) { return Err(invalid()); }
    }
    Ok(())
}

pub(super) fn has_secret_reference(table: &toml::Table) -> bool {
    ["anthropic_api_key", "api_key", "oauth_token"].iter().any(|name|
        table.get(*name).and_then(|value| value.as_str()).is_some_and(|s| s.starts_with("secret://")))
}

/// Hash only resolved material and policy, never configuration reference strings.
/// Length prefixes prevent ambiguous concatenation. Mutable health/usage is excluded.
pub(super) fn resolved_credential_fingerprint(
    config: &toml::Table, accounts: &[Account], inherit: bool,
) -> Option<[u8; 32]> {
    if accounts.iter().any(|a| a.credential_state == CredentialState::Broken) { return None; }
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    fn feed(hash: &mut ring::digest::Context, bytes: &[u8]) {
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }
    feed(&mut hash, b"duduclaw/resolved-account-credentials/v1");
    feed(&mut hash, &[u8::from(inherit)]);
    for key in ["account_loading", "rotation"] {
        feed(&mut hash, config.get(key).map(ToString::to_string).unwrap_or_default().as_bytes());
    }
    for account in accounts {
        for field in [account.id.as_str(), account.provider.as_str(), account.profile.as_str(), account.label.as_str(),
            account.api_key.as_str(), account.oauth_token.as_deref().unwrap_or(""),
            account.base_url.as_deref().unwrap_or("")] {
            feed(&mut hash, field.as_bytes());
        }
        feed(&mut hash, match account.auth_method { AuthMethod::ApiKey => b"api_key", AuthMethod::OAuth => b"oauth" });
        feed(&mut hash, &[u8::from(account.allow_private_network), u8::from(account.cli_use)]);
        feed(&mut hash, &account.priority.to_le_bytes());
        feed(&mut hash, &account.monthly_budget_cents.to_le_bytes());
        feed(&mut hash, account.expires_at.as_deref().unwrap_or("").as_bytes());
        feed(&mut hash, &serde_json::to_vec(&account.tags).ok()?);
        feed(&mut hash, account.credentials_dir.as_deref().map(Path::as_os_str)
            .map(|path| path.as_encoded_bytes()).unwrap_or_default());
    }
    hash.finish().as_ref().try_into().ok()
}

/// Validate the opt-in before credentials are resolved or persisted.
pub fn validate_cli_use_config(table: &toml::Table) -> Result<(), String> {
    let enabled = match table.get("cli_use") {
        None => false,
        Some(value) => value.as_bool().ok_or("cli_use must be a boolean")?,
    };
    if enabled && (!matches!(table.get("provider").and_then(|v| v.as_str()), Some("openai" | "xai"))
        || table.get("type").and_then(|v| v.as_str()).unwrap_or("api_key") != "api_key"
        || table.contains_key("base_url")) {
        return Err("cli_use requires an openai/xai API key with the official endpoint".into());
    }
    Ok(())
}
