# AI accounts, model lists and model tiers

> Updated in v1.88.0 · [繁體中文](zh-TW/81-ai-accounts-and-model-tiers.md) · [日本語](ja-JP/81-ai-accounts-and-model-tiers.md)

Every AI account you add now shows which models it can use, how much it used this month and how much budget is left. You can cap each vendor's monthly spending, let Codex use a company API key instead of the host's ChatGPT login, and keep model pickers short by listing only models your accounts can run. In the Enterprise edition, administrators can also group models into tiers and limit the highest tier each member or department may use.

## The accounts page

Administrators open **Manage → Accounts & sign-in**. The page (**Accounts & Budget**) groups accounts by AI vendor. Vendors without an account are hidden; choose **Add Account** to connect another vendor or a self-hosted service. Self-hosted services have their own group.

Each vendor group shows:

- the vendor's metered spend this month and, if set, its monthly budget with the share used;
- subscription usage in tokens (subscriptions have no monetary budget);
- the month and time zone used for budgets, for example **This month (2026-12; Asia/Taipei)**.

Each account row shows:

| Item | Meaning |
|---|---|
| Type | **API key**, **Subscription**, **CLI login** (signed in on this computer, read-only) or **Environment variable** (configured by the host, read-only) |
| Status | **Available**, **Currently unavailable** or **Paused** (budget reached, or spending records cannot be read) |
| This month | Metered accounts: spend / budget, or **No budget set**. Subscriptions: tokens used this month |
| Available models | The models this account can use, where the list came from and when it was fetched. **Refresh models** fetches the list again |

If spending records or budget settings cannot be read, the page says so. Metered accounts pause until the records are readable again; subscriptions stay available.

## Budgets

**Account budget.** Edit an API-key account and enter **Monthly Budget (USD)**. Leave it blank for no limit; clearing an existing amount removes the limit. Subscription accounts have no money budget.

**Vendor budget.** Select **Vendor budget** in a vendor group to set a monthly cap shared by all that vendor's metered accounts, including an API key set in the host environment. Leave it blank or choose **Clear (unlimited)** for no cap. Only metered use counts; subscriptions are unaffected. If this month's spending has already reached the new amount, the page warns that saving pauses the vendor's metered accounts until next month.

When a vendor reaches its cap, its metered accounts pause and the AI employee's fallback service takes over. Subscription accounts of the same vendor keep working. An AI employee's own budget is separate: when that runs out, the whole reply stops, with no fallback.

Budgets reset on the first day of each calendar month in the budget time zone (the host's time zone unless an administrator sets another one). Spending is kept across restarts.

## Codex and Grok with company API keys

**Codex.** Edit an OpenAI API-key account and turn on **Use for Codex engine**. Read the notice and tick **I understand that billing will be metered**. From then on Codex uses this key with metered billing, counted against this account's and OpenAI's budgets, instead of the ChatGPT subscription on this computer. When every such key is out of budget or unavailable, Codex does **not** switch back to the host login: the AI employee's fallback service takes over, and without a fallback the reply fails. If neither the key nor OpenAI has a budget, the page warns that spending is unlimited.

Only OpenAI API keys that use the official endpoint can be enabled for Codex. Self-hosted URLs cannot.

**Grok.** Managed API keys are not supported for Grok yet, so **Use for Grok engine** is not available. If an AI employee's account pool contains an xAI account enabled for CLI use (for example, set in the configuration file), that Grok employee refuses to start and shows `managed accounts are not supported for Grok yet`. It does not fall back to the host login. Grok employees whose pool has no such account keep using the host login as before, which requires host credential inheritance.

In native Linux protected mode, managed CLI accounts are not supported and the run is refused.

## Model pickers

Model pickers in employee forms, templates and personal AI settings show cloud models with an available account by default. Local models remain visible. Select **Show all** to include models without an available account; the browser remembers this choice separately for each signed-in person. If browser storage is unavailable, the toggle still works for the current picker.

A saved model without an available account stays at the top as **Current setting (no available account)**. Opening the picker never clears it. When no model has an account, use **Show all** or ask an administrator to add an AI account; administrators see a link to the accounts page.

Codex and Grok count host CLI logins, inherited environment credentials and managed API accounts enabled for CLI use. An API account without CLI use does not make a Codex or Grok model available. The Codex model list follows the models the accounts can actually use.

## Model tiers and member caps (Enterprise)

Tiers let administrators decide which models members may pick for the AI employees they own.

**Set up tiers.** Open **Manage → Advanced → Model tiers** (administrators, Enterprise edition). Tiers go from lowest to highest, with up to six. Before the first save the page suggests three tiers based on output price per million tokens: up to US$5 is Basic, up to US$20 is Standard, the rest is Advanced. Adjust tier names and model assignments, then **Save**. After saving, the assignments stay fixed; later price-table updates do not change them.

- Unclassified models, including new ones, count as the highest tier.
- Local models are always the lowest tier.
- A tier still used by member or department caps cannot be deleted. Adjust those caps first. Deleting a tier makes its models unclassified.

**Set caps.** In **Manage → Advanced → Members** or **Departments**, open **Model cap** and choose a tier or **Unlimited**. When a member has both a personal and a department cap, the stricter one applies. A department with a cap cannot be deleted until the cap is cleared.

**Who is limited.** The cap applies to AI employees owned by active members who are not administrators. With several such owners, the strictest cap applies. Administrators are not capped. Company AI employees without a member owner are set by administrators and have no cap.

**What members see.** Models above the cap stay in the picker but cannot be selected, marked **Above your allowed tier (cap: …)**. **Show all** only removes the account filter; it never makes a model above the cap selectable, and custom model IDs are disabled while a cap applies. Saving a model above the cap is refused for everyone, administrators included.

**When replies run.** If an AI employee's model is above its owner's cap, the reply is refused with a message naming the cap and the model's tier. A fallback service whose model is above the cap is skipped and the next one is tried. If tier settings cannot be read, replies of AI employees with a capped owner pause and administrators see **Model tier settings cannot be read**; members without caps are unaffected.

## For administrators: configuration and details

### Refresh and opt-out

Each account's model list records which models its credential can discover. Discovery is independent of rotation, credential health and monthly spend.

The gateway refreshes at startup and every 12 hours. After `accounts.add` or `accounts.update` succeeds, only the changed account is queued. Administrators can call `accounts.refresh_models { "account_id": "work" }`; omit `account_id` to refresh all accounts.

To disable discovery, add this field to an existing `[[accounts]]` entry:

```toml
probe_models = false
```

Omitting the field enables discovery. `accounts.add` and `accounts.update` also accept this boolean. Disabled accounts use models from their vendor's pricing table, including loaded pricing overrides.

### Sources and errors

API-key accounts send their own key to an official endpoint or their validated custom service URL. OAuth/subscription accounts use CLI help or the existing CLI catalogue. Native CLI logins and inherited environment keys appear as read-only `cli:<runtime>` and `env:<vendor>` entries when detected. `[account_loading] inherit_host_credentials = false` disables this inherited discovery.

`accounts.list` includes `vendor`, `probe_models`, `models` and `probe`. Sources are `account_api`, `cli_help`, `cli_probe`, `cli_catalog`, `cli_bundled`, `fallback` and `price_table`. On failure, previous models retain their source and `fetched_at`; `attempted_at`, `error` and `http_status` describe the failed attempt. Without previous models, discovery falls back to a static catalogue or the vendor's pricing table. A 401 or 403 produces `error: "auth"` without changing credential health or account availability.

HTTP discovery has a 10-second timeout, a 2 MiB response limit and at most four concurrent account probes. Only HTTP 200 JSON responses are accepted. Redirects and environment proxies are disabled; keys are sent in headers, never query strings. Unsupported providers do not send requests through this path.

The private `account_models.json` cache contains model metadata, source, timestamps and sanitized errors. It is replaced atomically, with mode 0600 on Unix. It stores neither credentials nor endpoint URLs. The existing runtime catalogue cache remains separate.

The model catalogue merges engine discovery with current accounts' model results. Each cloud row carries `vendor`, `has_account`, `account_count`, `source` and `fetched_at`; account identifiers are never included. Rows may also carry `tier` (`{id, label}` or `null`) and `within_cap`.

### Self-hosted and other compatible services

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

### Account budgets, CLI use and time zone

| Key | Where | Default | Notes |
|---|---|---|---|
| `monthly_budget_cents` | `[[accounts]]` entry | not set = unlimited | API-key accounts only. `accounts.update` with `monthly_budget_cents: null` removes it |
| `cli_use` | `[[accounts]]` entry | `false` | Only `openai` or `xai` API keys on the official endpoint. Codex uses enabled OpenAI keys; Grok refuses to start while an enabled xAI key is in the pool |
| `[account_budget] timezone` | `config.toml` | host time zone | IANA name, such as `Asia/Taipei`. An invalid value keeps the previous valid account configuration |

The `[[accounts]]` array keeps its existing format. Metered spend is recorded in a ledger that survives restarts. A missing ledger means zero spend; an unreadable existing ledger pauses accounts that have a spending cap, while subscription accounts and accounts without a cap stay usable.

### Monthly vendor budgets

`[vendor_budgets.openai] monthly_cents = 20000` caps OpenAI metered spending at US$200, shared by all its metered accounts, including environment API keys. The cap uses the same calendar month as `[account_budget] timezone`. Unset vendor caps mean unlimited spending; an explicit zero cap blocks metered requests.

`accounts.vendor_budget.set` accepts `{ "vendor": "openai", "monthly_cents": 20000 }`; use `null` to clear that vendor's cap. The administrator's role is checked again during the locked config commit. `accounts.budget_summary` includes `vendors`, with `vendor`, `spent_cents`, optional `budget_cents`, `metered_accounts` and `subscription_tokens` for each vendor.

Only ledger rows billed as `metered` count toward the cap. Subscription token usage is reported separately and never consumes the money budget. At the cap, the vendor's metered accounts become unavailable and runtime failover tries the next configured hop. Employee-wide budget refusals still stop the entire chain. An unreadable existing ledger blocks capped metered requests. An unreadable vendor-budget configuration blocks metered accounts. Subscription accounts remain usable.

### Model tiers

```toml
[model_tiers]
levels = [
  { id = "basic", label = "基本" },
  { id = "standard", label = "標準" },
  { id = "advanced", label = "進階" },
]

[model_tiers.assign]
"claude-haiku-4-5" = "basic"
```

- `levels` runs from lowest to highest, 1 to 6 entries; each `id` uses `a-z`, `0-9`, `_` and `-` (up to 32 characters). Every `assign` value must name an existing level. Without a `[model_tiers]` section the price-based suggestion applies until an administrator saves.
- Model IDs are matched with and without `compat:` and `provider/` prefixes; unmatched models are the highest tier, `local:*` models the lowest.
- Member and department caps are stored in the account database, not in `config.toml`. Changes are audited (`model_tier_cap_set`, `model_tier_cap_cleared`).
- If `config.toml`, `[model_tiers]` or the account database cannot be read, AI employees with a capped owner are refused. For an AI employee whose owners have no cap, tier settings are not read, so a broken tier configuration does not block it.
- See also: [Dashboard settings map](../guides/dashboard-settings.md#model-tiers-and-member-caps-enterprise-v1880).
