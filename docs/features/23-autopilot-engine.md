# Autopilot Rule Engine

Open **Settings → Advanced → Autopilot** for up to five steps (delegate, notify, run skill or wait), an execution window, skill parameters with **Insert event field**, per-step run history and cancellation. Older rules carry **Created before upgrade**. On **Automation** (`/routines`), granted Managers use **Department automation rules**; members use the read-only **Rules affecting my AI employees** tab. Schedules show **Creator no longer has access** when applicable.

Company administrators can add **Create email draft**. Choose an employee, CoDrive or Gmail, one exact sender mailbox and one recipient. Only the subject and body accept event fields. Review each rendered message in the Dashboard Inbox. Approval saves one draft and never grants permission to send.

CoDrive uses the configured email sender, recipient policy and employee mail permission. Saved drafts have status `draft` and stay outside the send queue. Gmail requires a direct, verifiable account with permission to read its profile and create drafts. A changed identity, missing permission or unverifiable mailbox blocks creation. If the result is uncertain, check the mailbox before starting a new operation. The rule will not retry the write.

> Event-driven automation — when *this* happens, do *that*, with a breaker panel that trips when a rule runs away.

---

## The Metaphor: A Smart Home with a Breaker Panel

A smart home runs on simple rules: *when the front door opens after sunset, turn on the hallway light.* *When the temperature drops below 18°C, start the heater.* You don't supervise these — they fire on their own, reacting to events as they occur.

But a naive rules engine has a failure mode: a rule that triggers an event that triggers the same rule. The light turns on, which trips a motion sensor, which turns the light on, forever. A well-designed home has a **breaker panel** — if a circuit draws too much current too fast, the breaker trips and isolates it, leaving the rest of the house running.

DuDuClaw's Autopilot Rule Engine is that smart home for your agent fleet. Rules listen for events (a task is created, a channel message arrives, an agent goes idle), check conditions, and dispatch actions (delegate work, send a notification, run a skill). And every rule has its own three-state circuit breaker so a self-reinforcing loop trips *that rule* without taking down the engine.

---

## How It Works

The engine is built on a `tokio::broadcast` event bus. Producers (WebSocket handlers, the cron scheduler, channel listeners) publish `AutopilotEvent`s onto the bus; the `AutopilotEngine` is the single consumer that evaluates every rule against each event:

```
Event producers                  Event bus              Rule evaluation         Action dispatch
─────────────────                ──────────             ───────────────         ───────────────
WebSocket handler ──┐
Cron scheduler     ─┼──> broadcast::channel(8192) ──>  AutopilotEngine ──> ┌─ delegate
Channel listener   ─┤         (AutopilotEvent)          for each rule:     ├─ notify
MCP bridge         ─┘                                   1. event matches?  └─ run_skill
                                                        2. conditions pass?
                                                        3. breaker closed?
                                                        4. → dispatch action
                                                        5. → append history
```

The bus has a capacity of 8,192 — enough to absorb a burst of events without a slow database write back-pressuring producers. If the consumer ever lags far enough to drop events, the engine logs the lag count so operators can investigate a slow DB or raise the capacity.

---

## The Event Types

A rule can subscribe to these kinds of `AutopilotEvent`. Each carries a payload that is flattened into a field map the conditions can match against:

| Event | `event_name` | Fired when | Key fields |
|-------|--------------|------------|------------|
| **TaskCreated** | `task_created` | A new task lands on the Task Board | task object (id, title, priority, ...) |
| **TaskUpdated** | `task_updated` | A task's fields are updated | task object |
| **TaskStatusChanged** | `task_status_changed` | A task moves between statuses | `task_id`, `from`, `to`, task object |
| **ActivityNew** | `activity_new` | A new Activity Feed entry is posted | activity object |
| **ChannelMessage** | `channel_message` | A message arrives on a channel | `channel`, `agent_id`, `text` |
| **AgentIdle** | `agent_idle` | An agent has been idle | `agent_id`, `idle_minutes` |
| **CronTick** | `cron_tick` | Never: the variant exists but no producer sends it. Since v1.67.1 a new rule cannot use it (see below) | `now` |
| **RunAtRisk** | `run_at_risk` | Foresight predicts that a running task is heading for failure | `agent_id`, `session_id`, `score`, `level`, `reasons` |
| **OsFileEvent** | `os_file` | The agent's `[os_watch]` watcher sees a file change | `agent_id`, `path`, `kind` (created / modified / removed / renamed), `file_name`, `extension` |
| **OsFrontmostEvent** | `os_frontmost` | The frontmost app or window title changes | `agent_id`, `app`, `window_title`, `prev_app` |
| **Tick** | `tick` | A resident-sensing source (`[[tick.sources]]`, editable since v1.68.0 under Settings → Advanced → Automation → Live data feeds) produces an observation | `source`, `ts`, the extracted fields and their `prev_` / `delta_` / `pct_` companions |
| **SecurityEvent** | `security_event` | A warning- or critical-level audit event, or a security posture change (emitted inside the gateway only; see "Gateway-only events") | `severity`, `event_type`, `agent_id`, `source` |
| **OdooEvent** | `odoo_event` | The Odoo poller or `POST /webhook/odoo` reports an ERP change | `event_type`, `model`, `record_id`, `record` (its top-level scalar keys are also flattened) |
| **Odoo 18/19 salesperson assignment** | `odoo_assignee` | Enterprise requires personal Odoo connections and polling or a webhook. Create a company rule or use a department Automation grant. Target `$odoo_assignee` with up to five wait, delegate and skill steps, optional screening and step approvals. Both accounts must be allowed to read the CRM lead, opportunity or sales order in the actual company. Filter draft, sent, sale or cancel using `kind`. Only one active member may match. An empty primary permits the member’s own avatar. A denied primary stops delivery. After a match, review the rule in Assignment permissions under your Odoo connection and allow future events or revoke access. Personal employees require owner consent and company scope. Access and skills are checked again before dispatch. | `model`, `record_id`, `kind`, `company_id`, `write_date` |
| **DriveFileEvent** | `drive_file` | A watched company Google Drive folder gains, changes or loses a file (v1.88.0; see "Google Drive folder watch" below) | `watch_id`, `file_id`, `name`, `mime_type`, `kind` (created / modified / removed), `modified_time`, `web_link` |
| **ApprovalLifecycle** | `approval_created` | The broker commits a new pending approval | `event_id`, `approval_id`, `agent_id`, `status` |
| **ApprovalLifecycle** | `approval_resolved` | The broker records an approval decision | `event_id`, `approval_id`, `agent_id`, `status` |
| **Vendor budget** | `vendor_budget_reached` | Confirmed crossing of a metered vendor’s monthly cap | `event_id`, `vendor`, `month_key` |

A rule declares which `trigger_event` it cares about, so a `channel_message` rule never sees a `task_created`. `autopilot.create` accepts the listed triggers other than `cron_tick`; `autopilot.update` accepts `cron_tick` only when the stored rule already has it, so such a rule can still be saved; changing another rule to `cron_tick` is refused with the same message as on create. Work that should run on a schedule belongs to the cron scheduler (the 例行工作 / Routines page, or `tasks_create` with `schedule`). Every name except `odoo_assignee`, `drive_file`, `approval_created`, `approval_resolved`, and `vendor_budget_reached` is a legal `first` / `then` event of a `sequence` rule. The engine also carries an internal `cep_trigger` event that the sequence matcher emits to fire a matched rule; it is not a valid `trigger_event`.

### Odoo assignment delivery and retries

Keep sending ordinary events to POST `/webhook/odoo`. Its 200 and `delivered` describe ordinary handling and broadcast only. Enable `member_credentials` and the rule, then enable polling or configure a separate HTTPS POST to `/webhook/odoo/assignee`. An existing ordinary webhook alone cannot trigger assignments. For webhooks enable `webhook_enabled` and supply the shared secret securely at the sender. Use the UTC `write_date` of the `crm.lead` or `sale.order` record.

```json
{"event":"odoo_assignee","model":"sale.order","record_id":42,"data":{"write_date":"2026-12-17 10:00:00"},"secret":"<shared-secret>"}
```

Keep a separate durable copy of the assignment request at the sender. On 503 or an unknown outcome, back off and retry only that exact request. Never resend the ordinary event as part of this retry. Check the format on 400 and enabled rules on 409. A 202 acknowledges receipt. Before dispatch, both company and member accounts must pass the record, version and access checks. Polling maintains its own cursor with an initial five-minute lookback. When owner consent is required, the first match only creates a request. It never runs. Consent applies only to new events and revocation stops work awaiting dispatch.

Assignment polling and webhooks share one receipt per database, model, record and version. After seven days, a later intake can remove completed receipt details. A one-way digest and the original consent serial ceiling remain to prevent repeat dispatch, even after a lost 202 or renewed consent. New versions use the rules and permissions in force when they arrive.

When upgrading an earlier assignment installation, even an empty inbox may have lost history. The first version the company account reads from Odoo for each record after upgrade establishes a baseline only. It triggers neither dispatch nor a consent request, including for newly created records. Only a strictly later `write_date` for that database, model and record can proceed through reread and access checks. Polling and webhooks share the baseline without manual confirmation. A record digest and baseline time persist across key rotations, company changes and rule edits. Fresh installations retain the original behavior.

### Approval lifecycle (v1.89.0)

Use **Approval created** or **Approval resolved** with delegate, run-skill, and wait steps. Filter `status` to `pending` on creation or `approved`, `denied`, `expired`, or `cancelled` on resolution. `cancelled` covers WebChat cancellation that withdraws a pending approval after its last active turn ends. A generic withdrawal is recorded as `denied`.

The gateway processes receipts for approvals filed after the upgrade. It checks the rule author's current approval visibility and target access. Department rules also require the source and targets to be in scope. Rules start with events observed after the rule revision, and each event can start at most one run per rule. When the last active turn withdraws an approval, any unclaimed creation work loses authority and the cancellation event stays eligible. Circuit and run-capacity refusals defer admission. An enqueued step waits for a dispatcher result before advancing. A confirmed failure is recorded as `delivery_failed`. A claim without a confirmed result after restart is recorded as `handoff_unknown` and is never replayed.

### Metered vendor budget (unreleased)

Company administrators can trigger a rule when the gateway first observes metered spend below a positive vendor cap and later verifies that the ledger reached it in the same configured month. The existing spending checks still apply. The rule event carries the vendor, month, and a receipt ID. It is kept once for that vendor and period across restarts. Subscription use, an unreadable ledger or budget configuration, and usage visible only in memory cannot produce a receipt.

A first observation already at the cap, a zero cap, and a cap or calendar change during an observed period do not establish a crossing. The gateway checks the current budget and the rule editor’s administrator and target access before dispatch. Use delegate, run-skill, or wait steps. A delivery-failure trigger requires a managed flow that can prove a definite terminal delivery result.

### Google Drive folder watch (v1.88.0)

Administrators add watches in **Settings → Advanced → Autopilot**, card **Watched Google Drive folders**, by pasting a folder link or ID. A watch uses the company Google connection and sees only files directly in the folder, not in subfolders. A service account can reach only its own Drive or folders shared with it. There can be at most 20 watches. Only administrators can add, resume or remove them.

A `drive_file` rule names exactly one watch (`watch_id` with `eq`), a non-empty list of kinds (`kind` with `in`: `created`, `modified`, `removed`) and optionally one MIME type prefix (`mime_type` with `starts_with`, for example `image/`). Department rules and event sequences cannot use `drive_file`. File names and other Drive metadata are treated as untrusted data.

`config.toml [autopilot] drive_poll_secs` sets how often each watch is checked: default 60 seconds, values below 30 are raised to 30. There is no dashboard field for it. The value is read every round, so a change needs no restart; an unreadable config or a value that is not a non-negative integer stops Drive polling until it is fixed. Temporary errors are retried; from the fifth error in a row the wait doubles each time, up to 30 minutes. Lost access, a changed company Google connection, a target that is no longer a folder or a full file record (10,000 files) pauses the watch, and the card shows the reason. Only the gateway that holds the gateway lock polls.

---

## Conditions

A rule's conditions are a small JSON tree. The top level can be an `all` (every child must pass) or `any` (at least one child must pass) group, and each leaf compares one field against an expected value with an operator:

```
{ "all": [ <condition>, <condition>, ... ] }   ← every child must be true
{ "any": [ <condition>, <condition>, ... ] }   ← at least one child true
```

A leaf condition looks up a field by path and applies an operator:

| Operator | Meaning |
|----------|---------|
| `eq` | field equals expected |
| `neq` | field does not equal expected |
| `in` | field is one of an array of values |
| `not_in` | field is none of an array of values |
| `gt` / `gte` | field is numerically greater (or equal) |
| `lt` / `lte` | field is numerically less (or equal) |
| `contains` | string contains substring, or array contains value |

A field that is **absent** never satisfies any comparison — including `eq null`. This is deliberate: allowing an absent field to match `eq null` once caused a rule to mass-fire against every event. Missing means no match, full stop.

### No conditions

A rule with no conditions fires on every event of its trigger. "No conditions" is any of: `conditions` absent from the create call, `null`, `{}` or `{ "all": [] }`. `{ "any": [] }` is accepted but never matches.

**Behaviour change in v1.67.1.** `autopilot.create` stores an absent `conditions` as `{}`, and before v1.67.1 the engine treated `{}` as a leaf with an empty field, so such a rule never fired. From v1.67.1 those rules fire on every event of their trigger. `null` and `{ "all": [] }` already matched everything before. To find enabled rules that will start firing, run this on the gateway host and disable or edit any you did not intend:

```bash
sqlite3 ~/.duduclaw/autopilot.db \
  "SELECT id, name, trigger_event FROM autopilot_rules
   WHERE enabled = 1 AND sequence IS NULL AND trim(conditions) = '{}';"
```

In the dashboard, opening such a rule with the edit button shows "No conditions: the rule runs every time the trigger happens."

### Write-time validation

`autopilot.create` and `autopilot.update` (and enabling an induced rule) validate the condition tree before saving. Each node must be an object: an `all` / `any` group whose value is an array of conditions, or a leaf with a non-empty string `field` and an optional `op` from the table above (`eq` when omitted). Nesting is capped at 16 levels. A refusal names the path of the bad node, for example `conditions.all[1]: a condition needs a non-empty "field" (or use an "all"/"any" group)`. Before v1.67.1 such a leaf was stored and never matched.

---

## Actions and workflow steps

When a rule's event matches, its conditions pass, and its breaker is closed, the engine runs the selected action or workflow:

| Action | What it does | Required fields |
|--------|--------------|-----------------|
| **delegate** | Enqueue a bus task for a target agent | `target_agent`, `prompt` |
| **notify** | Send a message to a channel | `channel`, `chat_id`, `text` |
| **run_skill** | Invoke a skill as a target agent | `target_agent`, `skill_name` |
| **create_task** | Create and assign a task from a saved workflow step | `target_agent`, `title`; optional `description` |
| **draft_mail** | Save one email draft after individual approval | `target_agent`, `provider`, `mailbox`, `to`, `subject`, `body`, `require_approval=true` |
| **webhook** | POST selected JSON fields to a registered HTTPS endpoint | `destination`, `revision`, `fields` |

### Managed webhook steps (unreleased)

A gateway operator registers one exact destination for one administrator and one event. As that signed-in administrator, open **Settings → Advanced → Autopilot**, choose the matching company trigger, then **Add step → Managed webhook**. Select a destination, check its read-only revision, and select the fields. The option appears only with a matching registration. Re-select a changed destination and its fields before saving. This requires a gateway-originated `task_created`, `task_updated`, `task_status_changed`, `drive_file` or `security_event`. Department rules, sequences, induced rules and per-send approval flags are excluded.

1. Use the fixed `managed-webhooks/` directory directly under the gateway home. On Unix the gateway user must own the directory (0700) and file (0600). macOS also rejects extended ACLs. Windows requires protected private DACLs. Symlinks, reparse points and extra hard links fail closed. Each `<destination>.json` file is a regular file of at most 64 KiB. Use a lowercase ASCII identifier of up to 64 letters, digits or underscores.
2. Specify `destination`, a fresh random 32-byte `nonce` encoded in lowercase hex, the editor's account ID in `admin`, the `event`, a canonical `url`, `network`, and an array of `fields`. Each field contains a unique output `name`, an event `path` such as `task.status`, and a `kind` of `Text`, `Number` or `Boolean`. Inline secrets are refused. For Bearer authentication set `use_bearer` to true and store the token under OS keychain service `duduclaw.managed-webhook`, account equal to the file digest in step 4. Release binaries and desktop sidecars enable `managed-webhook-keychain` for Windows Credential Manager, macOS Keychain and Linux Secret Service. A build without the backend hides these registrations. A missing or locked credential stops delivery. The webhook feature leaves the existing `.keyfile` and encrypted data in place. Only the separate legacy `keychain` feature gives the OS master key priority. Use HTTPS with a DNS hostname and a simple absolute path. Omit user information, query strings and fragments.
3. For public HTTPS, set `network.scope` to `public` and list the full approved DNS answer set in `network.addresses`. Private access requires explicit `private` scope, a single `network.address` in RFC 1918 or fd00::/8, and the lowercase SHA-256 digest of the DER leaf certificate in `network.leaf_sha256`. Optional `network.ca_der_hex` replaces public roots for that registration only. Certificate chain and hostname checks still apply.
4. Pin the SHA-256 of the exact file bytes as `DUDUCLAW_WEBHOOK_SHA256_<UPPERCASE_ID>` in the gateway service environment and restart the gateway. Use the same lowercase digest as the step's `revision`. A step contains only `type` set to `webhook`, the destination ID in `destination`, `revision` and an array of 1–32 approved output names in `fields`. The JSON body is capped at 16 KiB.
5. Remove the file to stop new sends. Rotating the endpoint, field permissions, DNS addresses or credentials requires a fresh registration, pin and rule revision. Revoke the old pin as well. Disabling, editing or removing the rule before HTTP enqueue blocks that send, including a running step preparing to send. Once enqueued the request cannot be recalled.

Linux services and the server image can use a private mount without a desktop session. Set `use_bearer=true` and `bearer_source="service_file"` in the registration before hashing it. Mount the token as `/run/secrets/duduclaw.managed-webhook.<revision>`, owned by the gateway UID with mode 0400 or 0600. Both directories must belong to root or that UID and deny group and other writes. Use a single regular file without links. The default source is `keychain`. Neither source falls back to the other or to anonymous delivery. Never put a token in the rule, registration or environment.

Run details record `webhook_accepted_http_<status>` for HTTP 2xx, `webhook_not_sent` for a confirmed pre-send failure, and `webhook_unknown` with an optional HTTP status for an uncertain outcome. Acceptance does not establish downstream processing. Redirects are never followed. Check the receiver before taking manual action after an uncertain result. The gateway never automatically repeats a dispatched webhook.

### Skill validation

The engine validates both the agent and skill name from rule configuration.

```
run_skill action:
     |
     v
target_agent must be alphanumeric (allowlist) ─── reject if not
     |
     v
skill_name must be a safe file stem (allowlist) ── reject "../passwd", "skill/subdir"
     |
     v
canonicalize(skills_dir/skill_name)
     |
     v
canonical path MUST start_with canonicalize(skills_dir) ── reject if it escapes
     |
     v
invoke
```

The path-containment check (`canonicalize()` + `starts_with`) means even a skill name that slips past the charset allowlist can't reference a file outside the agent's skills directory.

Text fields (`prompt`, `text`) are templates: `{task.title}` is replaced with the event's field. Since v1.82 the double form `{{task.title}}` is the same placeholder; before, it left a stray `}` in the text. Task events expose the task under `task`, so the title is `task.title`, not `title`. An unknown field renders as an empty string.

---

### Create a task from a rule (unreleased)

In Settings → Advanced → Autopilot, create a rule with a trigger and a condition that match the intended source tasks. Add a **Create task** step, select an action agent, and enter a title and an optional description. Remove the default delegate step if the rule only needs to create a task. Select **Require approval before running** to send the frozen task details to the Inbox for review.

Approval and vendor budget triggers allow only delegation, running skills and waiting. They disallow creating tasks, notifications and additional approval requests.

The rule runs under the last editor’s account, or the creator’s account if it was never edited. A new editor cannot take over a pending task or approval. Recovery checks the original receipt before attempting a new write. The design prevents recreating a removed task. Cross-process recovery and permission changes still need verification.

## Waiting for Human Approval (`require_approval`)

Eligible actions on ordinary rules can carry `"require_approval": true`. Such a rule never runs its action when it fires. **Behaviour change in v1.82:** up to v1.81 the flag had no effect in a running gateway — the action ran at once and history said `success`. After upgrading, rules that already have `require_approval: true` start waiting for approval.

```
rule fires ─> render the action exactly as it would run
          ─> file ONE approval card (kind autopilot_action) that freezes:
               rule id + rule revision hash, the triggering event,
               the rendered action (target + prompt / skill / message text)
          ─> history: awaiting_approval            (nothing runs)

Admin approves on the dashboard ─> within 15 minutes of the decision?   ── no ─> expired
                                   rule still exists, is enabled and has the
                                   frozen revision?                       ── no ─> stale_after_approval
                                   rule's circuit breaker closed?          ── no ─> blocked_breaker_open
                                         │ yes (checked while rule edits wait)
                                         v
                                   card consumed (single use) ─> the frozen
                                   action runs once ─> success / failure
Admin denies, or 1 hour passes ───> denied / expired (nothing runs)
```

- **Who decides.** Only a current Admin, on the dashboard (inbox / approvals). Channels receive a notice without buttons and without the action's content: only that an automation action is waiting for an administrator to review it in the dashboard, the deadline and the card number (in the language set by `[general] default_language`).
- **The Admin sees everything that will run.** The inbox has a dedicated view for these cards. It always shows the complete frozen action — the full prompt (for `run_skill` including the skill body) or the full message and its channel and chat, the target AI employee, the queue lane, the employee whose event triggered the rule, the triggering event reference, the rule name and full revision digest, the decision deadline and the latest execution time. Nothing is cut short; long content scrolls. Bidi controls, control characters and zero-width / invisible characters are shown as visible codes such as `\u{202E}`. A frozen action larger than 64 KiB is never filed (`approval_error`, nothing runs).
- **What is approved is what runs.** The card holds the rendered prompt or message; after approval exactly that copy runs, once. Approve stays disabled until the full content has been shown, and the decision must carry the digest of the card that was shown (`expected_digest`): the gateway refuses to approve this kind without it, or with a digest that does not match the stored card, from any client. Denying needs no digest. A card whose content no longer matches what was frozen is refused (`approval_error`).
- **Edited rules do not run old approvals.** If the rule is edited (trigger, conditions, action), disabled or removed before the approval is used, the approved action does not run (`stale_after_approval`). The final check and the use of the approval happen while rule edits wait (in this gateway and in any other process), so an edit cannot slip in between. Renaming a rule does not count as an edit.
- **A loop still stops it.** If the rule's circuit breaker is open when the approved action is due, it does not run (`blocked_breaker_open`); the card is used up and the Admins are notified. The autonomy pause is checked again at that point too (`skipped`).
- **Approvals are short-lived.** An approved action runs only within **15 minutes** after the decision (a fixed limit). Outside that window — including a decision time in the future — it is recorded as `expired`, the card is used up, and the Admins are notified.
- **Fail closed.** If the card cannot be filed — no approval service attached, the approval store refuses it (for example the rendered text contains an API key), the frozen action is over 64 KiB, any store error — the action does not run. History records `blocked_no_approval_service` or `approval_error`, and Admins get a notice (Activity Feed, dashboard, and the Admins' verified channels), at most once per rule per hour. (When the card itself could not be filed after the fire was recorded in `autopilot.db`, that fire still gets its own Activity Feed entry; only its chat notice is limited.)
- **Every outcome is announced, even across a crash.** Every gated fire that ends (ran, failed, denied, expired, stale, blocked, outcome unknown) gets exactly one history row and one Activity Feed entry. The outcome, its history row and the record of what still has to be announced are saved together; if the gateway stops before the Activity entry or the chat notice is out, the gateway that holds the data-directory lock sends them after it starts again, and keeps checking every few seconds while it runs. A chat notice counts as done only once it was sent, or queued for after quiet hours; a failed send is retried with growing delays (30 s, 2 min, 8 min, …, up to 6 attempts), and the Activity entry stays either way. The dashboard live event is best effort.
- **Outcomes that must be heard are never muted.** `execution_uncertain`, `stale_after_approval` and `blocked_breaker_open` are always pushed to the Admins' chats (once per gated fire), not limited per rule per hour; the other notice outcomes are pushed at most once per rule per hour. The `execution_uncertain` notice says what to do: check the target employee's recent activity (or the target chat) and re-trigger the rule by hand if the action did not run.
- **One gateway runs rules.** Only the gateway process that holds the data-directory lock reads `events.db` into the autopilot bus, runs the sequence matcher and runs rules. A second gateway on the same data directory runs none of them. In addition, one triggering event files at most one card per rule revision (a durable key in the ledger), so the same event can never produce two approvals.
- **Restarts.** Approved actions are executed by the gateway that holds the data-directory lock, within a few seconds of the decision. An approval granted while the gateway was down runs after it starts again only if it was decided less than 15 minutes earlier (otherwise `expired` and a notice). A restart in the middle of an execution never runs the action twice: an action that had not started is checked again and runs at most once; one that may have run is recorded as `execution_uncertain`, the Admins are notified, and it is not repeated.
- **The value must be a boolean.** `autopilot.create` / `autopilot.update` refuse a `require_approval` that is not `true` or `false`. A stored rule with any other value (written before v1.82 or by hand) is treated as requiring approval and logged at startup.
- **The state is durable and private.** Each gated fire is a row in `autopilot.db` (`autopilot_approval_dispatch`: the frozen action, its digest, the event key, the approval id and the outcome). `autopilot.db` is opened like `approvals.db`: owner-only (`0600`, also its WAL/SHM files) and never through a symlink; if it cannot be opened that way the autopilot engine does not start and no rule runs. `duduclaw-import` accepts this v1.82 `autopilot.db` (catalog `autopilot-v182.sql`) and never reads the table.

**Known limitations.**

- `[approval] forbid_self_approval` does not cover the person who wrote the rule: cards are filed by the background `autopilot` sender, so the Admin who wrote a rule can approve its actions. Recording a department rule's creator does not change this approval rule.
- If the gateway stops in the moment after a chat notice was sent but before that was recorded, the notice is sent again after the restart (the Activity Feed entry is never duplicated).
- Approval integrity relies on AI employees not having write access to the gateway's data files (`approvals.db`, `autopilot.db`) — the same as for every approval — and the native Linux isolation mode provides that boundary.

History results for gated rules: `awaiting_approval`, `success` / `failure` (ran after approval), `denied`, `expired`, `stale_after_approval`, `blocked_breaker_open`, `blocked_no_approval_service`, `approval_error`, `execution_uncertain`, `skipped` (an autonomy pause at execution time, or the same event already filed a card for this rule).

---

## The Circuit Breaker

Every rule has its own three-state circuit breaker. This is the engine's defense against self-reinforcing loops — a rule whose action produces an event that re-triggers the same rule (`task_created → delegate → agent creates task → task_created → ...`).

```
            ┌──────────────────────────────────────────────┐
            │                                              │
            v                                              │
      ┌──────────┐   >= 10 fires within 60s    ┌────────┐  │
      │  CLOSED  │ ─────────────────────────>  │  OPEN  │  │
      │ (normal) │                             │(blocked)│  │
      └──────────┘ <───────────────────────┐  └────────┘  │
            ^      quiet probe window       │       │      │
            │      (no re-trip)             │       │ after 60s cooldown
            │                               │       v      │
            │                          ┌──────────────┐    │
            └──────────────────────────│   HALF-OPEN  │    │
                                       │ (1 probe ok) │────┘
                                       └──────────────┘
                                          re-fire within
                                          probe window → OPEN
```

- **Closed** — normal operation. Fires are counted in a 60-second sliding window. Ten fires within that window trip the breaker to **Open**.
- **Open** — all of this rule's fires are blocked for a 60-second cooldown. The rest of the engine keeps running.
- **HalfOpen** — after the cooldown, one probe fire is allowed. If another fire arrives within the probe window (a sign the loop is still live), the breaker re-trips to Open. A quiet probe window returns it to Closed.

State transitions are logged to `autopilot_history` and surfaced on the Activity Feed, so an operator can see exactly when and why a rule was throttled.

---

## A Rule Definition

A rule is persisted in SQLite with a name, an enabled flag, a `trigger_event`, a `conditions` tree, and an `action`. Here is a rule that delegates urgent new tasks to an on-call agent:

```json
{
  "name": "urgent task → on-call",
  "enabled": true,
  "trigger_event": "task_created",
  "conditions": {
    "all": [
      { "field": "task.priority", "op": "eq", "value": "urgent" },
      { "field": "task.title", "op": "contains", "value": "incident" }
    ]
  },
  "action": {
    "type": "delegate",
    "target_agent": "oncall",
    "prompt": "An urgent incident task was just created. Triage it."
  }
}
```

A `notify` rule that pings a channel when an agent goes idle too long:

```json
{
  "name": "idle agent alert",
  "enabled": true,
  "trigger_event": "agent_idle",
  "conditions": {
    "all": [ { "field": "idle_minutes", "op": "gt", "value": 30 } ]
  },
  "action": {
    "type": "notify",
    "channel": "telegram",
    "chat_id": "12345",
    "text": "An agent has been idle for over 30 minutes."
  }
}
```

---

## Department rules and member visibility (v1.86.0)

In Enterprise, an Admin may grant a Manager automation controls for named departments. From a signed-in dashboard session, the Manager can list, create, edit, enable, disable and remove those department rules and read their history. Company-wide rules, circuit breakers and monitoring tick sources remain Admin-only. The Manager cannot change a rule's department.

Department rules accept only three triggers: task created, task updated and task status changed. Only task changes made through the dashboard can trigger them; events reported by AI employees themselves cannot. New activity, channel messages, employee idle and run-at-risk events are unavailable. Event sequences and automatically induced rules are unavailable. Work and skill actions must target the same department, excluding the main and personal employees. Notifications must go to the rule owner's verified direct message or a department employee's notification target. Actions requiring approval still need an Admin.

Department scope is checked when a rule triggers, before conditions, screening, approval or actions, and again before each action and after approval. Events from other departments are ignored silently. If a target or notification destination has left the department, the rule is skipped with “部門範圍不符，已略過” (department scope mismatch, skipped). Queued work is checked again before routing and immediately before execution, including whether the rule is still enabled for that department. The owner’s verified direct message qualifies only while the owner is an active Admin or an active Manager with the automation grant for that department; losing that eligibility removes the destination. Rule and recipient eligibility are also re-checked before run and approval notifications. Revoking a Manager’s grant does not automatically disable saved rules.

Signed-in dashboard members also have a read-only view of company-wide and department rules that assign work or run skills on employees they can view. It includes conditions, visible targets, prompt templates or skill names, approval requirements and the last 20 trigger times and results. It omits notification destinations and text, other employees and detailed history. In protected mode, a rule naming another person's personal employee is hidden entirely. Personal API keys cannot use this view.

These views are on **Automation** (`/routines`). See [Department managers](79-department-managers.md) for grants and limitations.

## Rule CRUD: Dashboard RPC + MCP

The following is the Admin rule-management interface. Signed-in dashboard Managers with department grants use the restricted department path described above; the MCP interface still requires Admin scope. Missing authority denies access:

```
Dashboard (web UI)                         Agent (MCP)
──────────────────                         ───────────
autopilot.list    ── list all rules        autopilot_list ── read-only view
autopilot.create  ── add a rule                              of the rule set
autopilot.update  ── edit a rule
autopilot.remove  ── delete a rule
autopilot.history ── execution log
```

Every `create` / `update` validates the `trigger_event`, the `conditions` tree and the `action` structure **at write time** — a malformed rule is rejected immediately rather than failing silently later in `autopilot_history`. Every execution (success, error, or breaker transition) appends a row with status and error context.

### The dashboard rule form

Settings → Advanced → Autopilot creates and edits rules. Before v1.67.1 its form sent an action with `agent_id` and `prompt_template` where the server requires `target_agent` and `prompt`, offered a `schedule` trigger that does not exist, and wrote conditions such as `from_status` / `idle_minutes` / `cron` that are not field/op/value leaves. The server refused every save, so no rule could be created from the dashboard. Since v1.67.1:

- The trigger list includes the events `autopilot.create` accepts, including `tick` ("A monitoring source reports new data"), `odoo_event` ("An Odoo record changes") and `drive_file` (v1.88.0; choose a watched folder, event kinds and an optional file type prefix). A stored rule whose trigger the form does not offer (for example `cron_tick`) keeps it and shows it.
- Conditions are a list of field / operator / value rows joined by "all" or "any" matching. Field names are suggested per trigger; any name can be typed. For `tick` and `odoo_event` the field names come from your source or Odoo records, and the form says so. Values for `gt` / `gte` / `lt` / `lte` must be numbers; `in` / `not_in` take a comma-separated list. With no rows the form saves `{ "all": [] }`, which fires on every event.
- Steps (at most five) are `delegate`, `notify`, `run_skill`, `create_task`, `draft_mail`, `webhook` and `wait`, with the required fields from the table above. `notify` offers telegram, line, discord, slack, whatsapp, feishu, googlechat, teams, wecom and dingtalk.
- A workflow containing a webhook cannot resume automatically after a pause. Approving an email draft grants no webhook access.
- Each rule has an edit button. Editing sends only the fields that changed. Conditions the form cannot show as a flat list, event-sequence rules and actions other than these step types are shown as locked and kept exactly as stored. The approval checkbox sets `require_approval` for an action step. Other keys the form does not own (`screen`, `context_ticks`, …) are kept as stored; the form cannot add them to a new rule, so set those through `autopilot.create` / `autopilot.update`.
- A refused save shows the server's message inside the dialog.

---

## The MCP → events.db Bridge

The engine's in-process producers can `send()` directly onto the broadcast bus. But events that originate from a *separate process* — the MCP server, Python adapters — can't reach an in-memory channel. The bridge is a SQLite event bus at `<home>/events.db`:

```
MCP server (separate process)          Gateway process
─────────────────────────────         ────────────────
emit "task.created" ──> events.db ──> background reader
                        ┌──────────┐   fetch_since(last_id)
                        │ id (PK,  │        |
                        │  AUTOINC)│        v
                        │ ts       │   re-emit onto the
                        │ type     │   broadcast bus as
                        │ payload  │   AutopilotEvent
                        └──────────┘
```

This SQLite bus replaced a legacy `events.jsonl` file bus. The columns and guarantees that make it safe:

- **WAL mode + busy_timeout** — multiple processes can write concurrently without corrupting lines (no `events.jsonl` rotation race, no partial-line hazard).
- **Monotonic `id INTEGER PRIMARY KEY AUTOINCREMENT`** — the reader just polls `fetch_since(last_id)`; no cursor file, no re-reading.
- **Built-in retention** — a background prune deletes rows older than the 7-day cutoff, so the table never grows unbounded.

**Gateway-only events.** `events.db` can be written by every AI employee's MCP process, so a row there is not proof that something happened. Since v1.82, `security_event` is *gateway-only*: only events emitted inside the gateway process (audit mirroring, security posture changes) carry the gateway origin, and a `security_event` row read from `events.db` is ignored and logged instead of firing rules. The same applies to sequence (`sequence`) rules. Future gateway-internal events (for example approval events) will be added to the same list.

---

## Why This Matters

### Agents That React, Not Just Respond

Without autopilot, an agent only acts when a human messages it. With rules, the fleet reacts to its own operational events — a new task auto-routes to the right specialist, an idle agent gets nudged, an incident triggers a notification — all without a human in the loop.

### Loops Can't Take Down the Engine

The single most dangerous failure in any event-driven system is the self-reinforcing loop. The per-rule circuit breaker isolates the runaway rule to a 60-second timeout while every other rule keeps working. A bad rule degrades to "throttled," never "engine down."

### Safe by Construction

`run_skill` validates the agent and skill name against an allowlist *and* confirms the resolved path stays inside the skills directory. `eq null` can't match absent fields. CRUD validates structure at write time. Each gate fails closed.

### Cross-Process Without the File-Bus Hazards

The `events.db` bridge gives a separate MCP process a way to feed the engine without the rotation races, partial-line corruption, or permission quirks of a shared JSONL file. WAL handles concurrency; the monotonic id handles ordering; the prune handles growth.

---

## The Takeaway

A smart home reacts to events automatically, and a breaker panel keeps a runaway circuit from burning the place down. DuDuClaw's Autopilot Rule Engine brings both to your agent fleet: a broadcast event bus, declarative rules with `all`/`any` conditions, validated actions and workflow steps, and a three-state circuit breaker per rule. Producers in-process publish directly; producers out-of-process feed through a WAL-backed `events.db` bridge. Automation you can trust to run unsupervised — because the breaker trips before a loop ever does damage.
