# AI accounts and model catalogues

An account's model catalogue records which models its credential can discover. Discovery is independent of rotation, credential health and monthly spend.

## Refresh and opt-out

The gateway refreshes at startup and every 12 hours. After `accounts.add` or `accounts.update` succeeds, only the changed account is queued. Administrators can call `accounts.refresh_models { "account_id": "work" }`; omit `account_id` to refresh all accounts.

To disable discovery, add this field to an existing `[[accounts]]` entry:

```toml
probe_models = false
```

Omitting the field enables discovery. `accounts.add` and `accounts.update` also accept this boolean. Disabled accounts use models from their vendor's pricing table, including loaded pricing overrides. The `[[accounts]]` array and `[account_budget] timezone` keep their existing format.

## Sources and errors

API-key accounts send their own key to an official endpoint or their validated custom service URL. OAuth/subscription accounts use CLI help or the existing CLI catalogue. Native CLI logins and inherited environment keys appear as read-only `cli:<runtime>` and `env:<vendor>` entries when detected. `[account_loading] inherit_host_credentials = false` disables this inherited discovery.

`accounts.list` includes `vendor`, `probe_models`, `models` and `probe`. Sources are `account_api`, `cli_help`, `cli_probe`, `cli_catalog`, `cli_bundled`, `fallback` and `price_table`. On failure, previous models retain their source and `fetched_at`; `attempted_at`, `error` and `http_status` describe the failed attempt. Without previous models, discovery falls back to a static catalogue or the vendor's pricing table. A 401 or 403 produces `error: "auth"` without changing credential health or account availability.

HTTP discovery has a 10-second timeout, a 2 MiB response limit and at most four concurrent account probes. Only HTTP 200 JSON responses are accepted. Redirects and environment proxies are disabled; keys are sent in headers, never query strings. Unsupported providers do not send requests through this path.

The private `account_models.json` cache contains model metadata, source, timestamps and sanitized errors. It is replaced atomically, with mode 0600 on Unix. It stores neither credentials nor endpoint URLs. The existing runtime catalogue cache remains separate.

## Self-hosted and other compatible services

Administrators can add an API-key account with `provider = "compat"`, a nonempty `label`, and `base_url`. The dashboard also accepts an optional service URL for OpenAI-compatible presets (OpenAI, xAI, DeepSeek, MiniMax, Groq, Together, Mistral, OpenRouter and Qwen). OAuth and other protocols do not accept custom endpoints.

Public endpoints require HTTPS. Loopback and private LAN endpoints require explicit administrator acknowledgement (`allow_private_network = true`); HTTP is permitted only for those addresses and transmits keys and content without encryption. Link-local, cloud metadata, multicast and reserved service addresses remain blocked. URLs cannot contain user credentials, query strings or fragments. Saving requires successful DNS validation, so the service hostname must resolve at that time.

```toml
[[accounts]]
id = "local-ai"
provider = "compat"
label = "Office inference"
base_url = "http://127.0.0.1:8080/v1"
allow_private_network = true
api_key = "secret://env/OFFICE_AI_KEY"
```

The model probe and OpenAI-compatible runtime use the same endpoint policy. Every request checks all DNS answers and pins its connection to checked addresses while preserving TLS hostname verification. Redirects and environment proxies are disabled. Model lists, completions and streamed responses are limited to 2 MiB each. Keys are sent only to the validated origin. Changing `base_url` through `accounts.update` requires a newly supplied `key`; audit records contain only old and new hostnames.

The runtime selects an available managed account matching the employee's `preferred_provider` first, including `compat`, and attributes usage and cost to that account. Configured pools with exhausted budgets or unavailable credentials cannot bypass their restrictions through an environment key. Custom endpoint keys are excluded from callers that only support official endpoints. Set the employee's runtime to `openai_compat`, provider to `compat`, and model to the service's model ID. Protected execution workers retain their existing endpoint support; custom endpoint credentials are not handed to those workers.

## Model pickers

Model pickers in employee forms, templates and personal AI settings show cloud models with an available account by default. Local models remain visible within the applicable tier cap. Select **Show all** to include models without an available account; the browser remembers this preference separately for each signed-in viewer. If browser storage is unavailable, the toggle still works for the current picker.

A saved model within the tier cap but without an available account stays at the top as **Current setting (no available account)**. Opening the picker never clears that setting. When no models have an account, use Show all or ask an administrator to add an AI account. Administrators can follow the account-page link.

Tier caps are authorization limits. Both the default view and **Show all** exclude models with `within_cap: false`, including saved models; the toggle only lifts the account filter. Entries may carry `tier` (`{id, label}` or `null`) and `within_cap` alongside the account fields.

The catalogue merges engine discovery with current accounts' model results. Each cloud row carries `vendor`, `has_account`, `account_count`, `source` and `fetched_at`; account identifiers are never included. Codex and Grok count host CLI logins, inherited environment credentials and managed API accounts enabled for CLI use. An API account without CLI use does not make a Codex or Grok model available. The latest model discovery supplies the source label.

## Monthly vendor budgets

Administrators can set a monthly cap for each vendor, shared by all its metered accounts, including environment API keys. For example, `[vendor_budgets.openai] monthly_cents = 20000` caps OpenAI metered spending at US$200. The cap uses the same calendar month as `[account_budget] timezone` (the host timezone when omitted). Unset vendor caps and unset individual API-key budgets mean unlimited spending; an explicit zero cap blocks metered requests.

`accounts.vendor_budget.set` accepts `{ "vendor": "openai", "monthly_cents": 20000 }`; use `null` to clear that vendor's cap. The administrator's role is checked again during the locked config commit. `accounts.budget_summary` includes `vendors`, with `vendor`, `spent_cents`, optional `budget_cents`, `metered_accounts` and `subscription_tokens` for each vendor.

Only ledger rows billed as `metered` count toward the cap. Subscription token usage is reported separately and never consumes the money budget. At the cap, the vendor's metered accounts become unavailable and runtime failover tries the next configured hop. Employee-wide budget refusals still stop the entire chain. Missing ledgers mean zero spend; an unreadable existing ledger blocks capped metered requests. An unreadable vendor-budget configuration blocks metered accounts. Subscription accounts remain usable.
