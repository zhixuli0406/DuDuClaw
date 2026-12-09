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

API-key accounts send their own key to a fixed official endpoint. OAuth/subscription accounts use CLI help or the existing CLI catalogue. Native CLI logins and inherited environment keys appear as read-only `cli:<runtime>` and `env:<vendor>` entries when detected. `[account_loading] inherit_host_credentials = false` disables this inherited discovery.

`accounts.list` includes `vendor`, `probe_models`, `models` and `probe`. Sources are `account_api`, `cli_help`, `cli_probe`, `cli_catalog`, `cli_bundled`, `fallback` and `price_table`. On failure, previous models retain their source and `fetched_at`; `attempted_at`, `error` and `http_status` describe the failed attempt. Without previous models, discovery falls back to a static catalogue or the vendor's pricing table. A 401 or 403 produces `error: "auth"` without changing credential health or account availability.

HTTP discovery has a 10-second timeout, a 2 MiB response limit and at most four concurrent account probes. Only HTTP 200 JSON responses are accepted. Redirects and environment proxies are disabled; keys are sent in headers, never query strings. Unsupported providers and accounts with `base_url` do not send requests through this path.

The private `account_models.json` cache contains model metadata, source, timestamps and sanitized errors. It is replaced atomically, with mode 0600 on Unix. It stores neither credentials nor endpoint URLs. The existing runtime catalogue cache remains separate.

## Model pickers

Model pickers in employee forms, templates and personal AI settings show cloud models with an available account by default. Local models remain visible. Select **Show all** to include the remaining models; the browser remembers this preference separately for each signed-in viewer. If browser storage is unavailable, the toggle still works for the current picker.

A saved model without an available account stays at the top as **Current setting (no available account)**. Opening the picker never clears that setting. When no models have an account, use Show all or ask an administrator to add an AI account. Administrators can follow the account-page link.

The catalogue merges engine discovery with current accounts' model results. Each cloud row carries `vendor`, `has_account`, `account_count`, `source` and `fetched_at`; account identifiers are never included. Codex and Grok count host CLI logins, inherited environment credentials and managed API accounts enabled for CLI use. An API account without CLI use does not make a Codex or Grok model available. The latest model discovery supplies the source label.
