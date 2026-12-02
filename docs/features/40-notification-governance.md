# Notification governance

This change introduces the shared history format for scheduled results, reminders, proactive notices, employee notices, AI messages, and continued conversations. WebChat schedule delivery and eligible outbound channel notifications use it; approval/decision cards, security/health notices and login/verification codes are excluded from that recording scope.

> Every push gets a severity level, quiet hours defer what can wait, one digest a day covers the rest, and action-rate metrics expose the notification types nobody responds to.

---

## The problem: one pipe for everything

DuDuClaw's AI employees reach out on their own: a task is stuck, the budget ran out, a high-risk action needs your sign-off, an evolution loop stalled, a channel cannot deliver. Each of these messages is reasonable on its own, but before v1.54 they shared one flaw — **no severity tiers**. A 3 AM "evolution event" and a 3 AM "task stuck, waiting on your decision" went out the same pipe, lit up the same screen, made the same sound.

Notification governance is the layer standing in front of every push outlet. It does four things: labels each notification with a level, defers the non-urgent ones during quiet hours, rolls up one digest per day, and measures whether anyone actually acts on each notification type.

Outbound-data approval notices go to active Admins and department managers granted **EgressReview** for the requesting employee's department. Manager authority is checked immediately before each send, including reminders: a queued destination does not retain access after a grant is revoked. Personal employees are excluded from every department grant, even when the manager owns the employee; their existing Owner bindings still govern owner management. Managers follow the notice to the dashboard; chat decisions retain the existing Admin verification and step-up rules.

Approval lists redact outbound payloads and use a fixed, content-free summary for every reader. Opening a card through `approvals.get` reveals its full parameters and summary only to an Admin or its designated department reviewer. Department review requires a signed-in dashboard session, is checked again when deciding, and cannot be used on a request made on that manager's own behalf. Each non-Admin opening must synchronously persist `outbound_card_opened` before content is returned; a failed audit returns an error with a redacted card. Decisions record `outbound_decided` with the reviewer type. These events contain identifiers and the decision, not the outbound content.

---

## How it works

Every notification travels this path from creation to delivery (or deferral):

```
Notification created (NotifyLevel required, no default)
        |
        v
   Is it L3? --yes--> deliver immediately (quiet hours never block L3)
        |
        no
        |
        v
  Quiet hours active? --no--> deliver now
        |
       yes
        |
        v
  Append to ~/.duduclaw/notify_queue.jsonl (file-locked)
        |
        v
  When the window ends, a background scheduler delivers:
    - L1 items for the same destination merged into one message
    - L2 decision cards delivered individually
    - caps: 500 entries max, older than 36 hours dropped (warn log)
```

### Implementation: one push entry

There are four kinds of decision card — a goal parked `needs_human`, a pending approval, an install sign-off, a tripped autopilot breaker — and each has its own module that knows how to word it and where it belongs. Everything *after* that is now one function, `notify_push::push(card, dest)`:

```
goal_notify   ─┐
approval_notify ┤
install_notify  ├──> notify_push::push(card, dest)
autopilot_notify┘            |
                             v
                   resolve the bot token for dest
                             |
                             v
                   decision_notify::deliver_outcome  (levels + quiet hours, above)
                             |
                             v
                   channel_sender::send_with_markup / send_plain_text
```

`dest` picks the token dialect, which is the part that used to be copied wrong: a card addressed to an **agent** uses that agent's own `[channels.<ch>]` token with the `reports_to` cascade behind it, while a card addressed to a **linked dashboard user** uses the deployment's DM bot tokens and tries each until one reaches the person.

Two things deliberately stayed with the four modules rather than moving into the shared entry: **what the card says** (the domain knows that), and **who may press its buttons** (`decision_notify::authorize_press` plus each module's own delivery record). A push is an outbound side effect and must never be able to widen who can decide.

### The four-level escalation ladder

Every push point must declare its level (`NotifyLevel`) in code, and there is no default — adding a new push outlet forces you to answer "is this worth waking someone up for?"

| Level | Criterion | During quiet hours | DuDuClaw examples |
|---|---|---|---|
| **L0** | No state change | Never enters this layer | Heartbeats, uneventful patrols |
| **L1 FYI** | It happened, no human needed | Deferred, merged after the window ends | Evolution events, SOUL consolidation, skill-gap summaries, daily digest, budget recovery |
| **L2 Needs confirmation** | A human should know and click once | Deferred, delivered individually after the window ends | Dispatch approval (task not yet started), autopilot rule circuit-breaker pause |
| **L3 Act now** | Urgent, important, actionable, and real | **Delivered regardless** | Autonomous task waiting on your decision, high-risk approvals, install sign-off, budget stop, channel failure |

The criteria borrow Google SRE's three-way alert split (Page / Ticket / Report). The practical dividing line is what waiting until morning costs: a dispatch approval that waits until morning starts eight hours late; a task stuck mid-run waiting on your decision means the whole autonomous loop is stalled.

L3 is never affected by quiet hours, and that is deliberate — an urgent notification that a setting can switch off is not an urgent notification.

---

## Quiet hours

### Configuration

```toml
# ~/.duduclaw/agents/<agent>/agent.toml
[proactive]
quiet_hours = "22:00-08:00"   # optional; unset = disabled
timezone    = "Asia/Taipei"   # optional; host system timezone when unparseable
```

```toml
# ~/.duduclaw/config.toml — global fallback
[notify]
quiet_hours = "22:00-08:00"
```

The employee's own setting wins; the global value applies only when it is absent. Ranges that cross midnight (`22:00-08:00`) work as expected. The range is half-open on the right, so an end of `08:00` means delivery resumes at exactly 08:00.

### Parse failure always means "disabled"

A malformed value, an empty string, and `start == end` (for example `00:00-00:00`) are all treated as "no quiet hours", and a `warn` log records which value was ignored. The reasoning is plain: a parser bug must never leave a deployment unable to receive notifications all night. The cost of a misconfigured value is that notifications arrive as usual — never that everything goes silent without a trace.

### Legacy fields never take over

Under `[proactive]` there is an older pair, `quiet_hours_start` / `quiet_hours_end` (numeric hours), whose default is 23–8 — and **every employee has it**. The governance layer deliberately does not read it; otherwise every existing installation would suddenly be muted all night without anyone asking for it. That pair keeps its original, narrower job: scheduling when `[proactive]` proactive checks run.

### Deferred, never dropped silently

Blocked notifications are written to `~/.duduclaw/notify_queue.jsonl` (under a file lock) and delivered by a background scheduler once the window ends:

- **L1 notifications for the same destination merge into one message** (`🌙 勿擾時段收到 3 則通知：` followed by a numbered list) rather than three separate messages.
- **Decision cards are delivered individually**, because each card carries its own buttons.
- The queue has two hard caps: 500 entries at most, and anything older than 36 hours is dropped ("the task finished" from a day and a half ago is no longer news). **Every drop writes a `warn` log** — nothing disappears silently.

Known limitation: a decision resolved from the dashboard during quiet hours still delivers a stale card in the morning. Pressing it is rejected by that decision's storage layer as "already handled" (fail-closed), so the cost is one redundant card, never a duplicate execution.

### The dashboard must say so

The `proactive` block of the `agent.get` RPC returns two extra fields:

- `quiet_hours` — the active range string (`"22:00-08:00"`), `null` when no quiet hours apply
- `quiet_hours_note` — a ready-to-render zh-TW sentence spelling out what gets deferred and what still comes through

Whatever will be silenced must be laid out where the user can see it. That is a hard requirement, not a bonus.

---

## Daily digest

```toml
# ~/.duduclaw/config.toml
[notify]
daily_digest    = false     # off by default, must be enabled explicitly
daily_digest_at = "09:00"   # local time
```

One message per day, pushed to the `[proactive]` destination of `[general] default_agent`, summarizing the past 24 hours:

- tasks completed
- items waiting on you (approvals + install requests + tasks stuck in `needs_human`)
- learning events (`gvu_*` / `playbook_*` / `soul_*` / `evolution_*` activity-feed events)
- spend
- channel failure alert count
- notification types with a low action rate (see the next section)

### No news, no message

On a day where every number is zero, **nothing is sent** — there is no "nothing happened today" note. A digest you can skip every day trains you to skip it on the one day you shouldn't.

The one-per-day cap is hard: a state file records the last local date a digest went out, so a restart never sends a second one. But if the gateway is down at 09:00 and comes back at 11:00, that day's digest still goes out once.

---

## Employee digest ("while you were away")

Added 2026-10-08 (v1.72.0), separate from the deployment-wide `[notify] daily_digest` above.

```toml
# ~/.duduclaw/config.toml
[digest]
enabled = true             # on by default; false turns it off
hour = 8                   # local hour (0–23)
timezone = "Asia/Taipei"   # IANA zone, default UTC
exclude_agents = []        # employees left out
```

Once a day, after `hour` in `timezone`, the gateway holding the instance lock (`duduclaw_core::gateway_instance`) assembles a per-employee summary without any model call (`duduclaw-gateway/src/digest.rs`): tasks and goals finished since the last digest (at most 7 days back), Activity Feed rows, pending approvals, settled responsibility runs and spend. Employees with nothing to report are left out. The digest is saved to `<home>/digest/<date>.json`, shown on the dashboard home page (RPC `digest.latest`, cut to the employees and tasks the viewer may read) and sent to every active Admin's verified linked channels. `<home>/digest/state.json` claims each local date under a file lock before anything is sent, so restarts and a second gateway never send twice (a crash between the claim and the send skips that day). On by default (owner decision 2026-10-08): with no `[digest]` section it runs at 08:00 UTC. `enabled = false` turns it off, and so does a `config.toml` that exists but cannot be parsed or a wrong value anywhere in `[digest]`.

Each finished item on the home page has 👍 / 👎 / "needs changes" (with an optional note). RPC `digest.feedback` needs Operator on the employee and passes the task's audience gate; only a `done` task takes feedback. The row is appended to `<home>/feedback.jsonl`, the store the evolution reflection's user-feedback signal already reads, as `type` `positive` / `negative` / `correction` with `source = "deliverable"`, `item_kind`, `item_id`, `verdict`, `user_id` and `note`. The proactive-message dismissal probe ignores these rows.

**Files.** Each employee's section also lists the files it handed over in the window (outbound rows of the `artifacts.jsonl` ledger, newest five), and each takes the same feedback: `digest.feedback { artifact: { agent_id, archived_name }, verdict, note? }`. A file tied to a task is authorized like that task (without the `done` rule); one without a task needs Operator on the employee. The row's `item_kind` is `artifact` and its `item_id` `artifact:<employee>/<archived name>`. An unknown file and a refusal give the same answer.

**Buttons in channels.** The channel message numbers the items it shows (`[1]`, `[2]`, …; up to three finished items and three files per employee) and, on Telegram, Discord, Slack and LINE, carries 👍 / 👎 / ✏️ buttons for the first four (Discord allows five button rows per message, LINE thirteen quick replies). A press is authorized like `digest.feedback`: the presser's channel identity must map to a verified, active dashboard account, re-read at the press, which holds Operator on the employee; the task's audience must admit both that account and the channel; a task must be `done`. On Telegram, Discord and Slack the press also passes the channel's own access settings first. A button cannot carry a note, so "needs changes" from a channel is recorded without one; the reply points to the dashboard. In the channel text, a task whose audience does not name that channel is listed without its title (`channel_may_read_task`).

**Quiet hours.** Channel delivery is an L1 notice under the deployment's `[notify] quiet_hours` (a digest belongs to no single employee). Inside the window it is queued in `notify_queue.jsonl` as kind `digest`, re-rendered from the saved digest when the window ends and never merged with other notices; every push counts under `digest.daily` in the action-rate stats. Not verified with real channels.

## Interim status while a reply is slow

Added 2026-10-08 (v1.72.0), on by default (owner decision 2026-10-08).

```toml
[channel_reply]
interim_status = true             # one status line per slow turn; false turns it off
interim_status_secs = 8           # 0 = off (max 600)
interim_status_show_task = false  # name the employee's running task
```

When a reply on an external channel (Telegram, Discord, Slack, LINE, WhatsApp, Feishu, Google Chat, Teams, WeCom, DingTalk; never WebChat or internal sessions) has shown nothing after `interim_status_secs`, the reply's own progress callback gets one line built without a model: how long it has waited and, if the employee also holds a claimed task-board run, how long that run has been going. The task title is included only with `interim_status_show_task = true` and when the task's audience lets that channel read it, because a channel user can be an outside customer. Once per turn; nothing when the channel passed no progress callback. Edit-in-place channels show it as the first state of the progress message the answer later replaces; others post it as a message (on LINE and WhatsApp that uses push quota). Since most CLI replies take longer than 8 seconds, those channels get an extra message on nearly every turn; set `interim_status = false` (or raise `interim_status_secs`) where that costs quota. A `config.toml` that cannot be parsed or a wrong type turns it off (`duduclaw-gateway/src/channel_reply/interim.rs`).

When the employee's model has reported that it is thinking during the turn, the same single line says so instead: `💭 已收到，正在思考（已 N 秒）。`. Thinking content never goes to a channel; a channel only learns that thinking happened. Runtimes start reporting thinking in a later release, so until then the line always reads `⏳ 已收到，正在處理…`. Every channel forwards progress through one allowlist (tool activity, task board, keepalive, this status line; WhatsApp forwards only the task board, as before); dashboard-only events such as tool-step boundaries, the actual model name and thinking never reach a channel.

## Action-rate measurement

One record is written every time a notification goes out, and another every time someone actually resolves a decision. Both land in `~/.duduclaw/notify_events.jsonl`.

```
duduclaw dashboard → notify.stats RPC
{
  "days": 30,
  "broken_threshold": 0.5,
  "min_sample": 10,
  "types": [
    { "type": "decision.install", "pushed": 12, "actionable": 12, "acted": 5, "action_rate": 0.42, "broken": true },
    { "type": "decision.goal",    "pushed": 12, "actionable": 12, "acted": 12, "action_rate": 1.0,  "broken": false }
  ]
}
```

`broken` applies Google SRE's rule directly: **an alert with accuracy below 50% is a broken alert**. The conditions: at least 10 actionable pushes, and an action rate below 50%.

Some deliberate choices:

- **Pressing the same card twice counts as one action** (matched by decision id rather than counted), so the action rate can never exceed 100%.
- **A rejected press is not an action** — pressed but blocked by permissions or state is a failed interaction, and no evidence that the notification was useful.
- Pure FYI types (nothing to press) report `actionable: 0` and are **never marked broken**. "The action rate of an FYI is 0%" is a tautology, not a finding.

The dashboard chart is implemented; its location is listed in the dashboard section below.

---

## Channel failure record schema

`channel_failures.jsonl` received two adjustments:

1. **The `channel` field is now widespread**: every write point that can derive the platform from the session id (`channel_reply_silent` / `channel_reply_fallback` / `runtime_fallback_substitution` / `trajectory_anomaly` / `foresight_alarm`) fills in `channel`, so the unified dashboard log can answer "which platform did this failure happen on". Writers that cannot derive a platform (internal sessions such as cron / bus / heartbeat, and the PTY fallback that only knows a working directory) write `null` or omit the field — attribution is never fabricated.

2. **Recovery events**: when a channel returns from an alerting state to normal, one record is written:
   ```json
   {"event":"channel_recovered","channel":"telegram","reason":"recovered","resolved":true,"resolves":"telegram_send_failed","timestamp":"…"}
   ```
   Old failure lines are **never rewritten** (append-only audit file); consumers decide whether a failure is still relevant by checking for a later `channel_recovered` on the same channel.

⚠️ A behavioral fix rides along: the channel-failure alert condition changed from "has a `channel` field" to "`event` is in the send-failure allowlist **and** has a `channel` field". Without that step, point 1 would turn every LLM timeout and every trajectory anomaly into a channel-outage alert. The allowlist currently holds only `telegram_send_failed`; to add an entry, the event must genuinely mean "this channel cannot deliver messages".

---

## Dashboard entry points

All of these settings and readouts have RPCs, but the entry points are spread across pages:

| Setting / readout | Location | Notes |
|---|---|---|
| Quiet hours (the employee's own `quiet_hours`, full context) | AI employees list → pick an employee → edit (`/agents/:id/edit`) → the「自動化」(automation) tab | The advanced block has an `HH:MM-HH:MM` input that flags format errors inline; below it, the sentence currently in effect for this employee (`quiet_hours_note`) renders live. |
| Quiet hours (quick switching across employees) | Settings → the「主動行為」(proactive behavior) tab | The same `[proactive] quiet_hours`, with an employee dropdown at the top of the page. If the new-format field is empty but the legacy numeric `quiet_hours_start`/`quiet_hours_end` were changed away from their defaults (meaning the operator set quiet hours through this page in the past), a conversion prompt appears and pre-fills the new format; it only takes effect after saving — avoiding the silent trap of "I thought I changed quiet hours, but the governance layer never saw it" (W2-9). |
| Daily digest switch (`[notify] daily_digest` / `daily_digest_at`) | Settings → the「系統」(system) tab | Switch + time field; one global digest, never per employee. |
| Notification effectiveness (`notify.stats` action rates) | Reports page → the「通知成效」(notification effectiveness) card | Lists pushes / action rate per notification type against the SRE 50% rule from the action-rate section; low-action-rate types get a red bar plus a text hint (never color alone, for color-blind readers and black-and-white printing); pure FYI types (nothing to press) are never marked broken. |

The same `[proactive] quiet_hours` has two editing entry points: the「自動化」tab of the employee edit form is the full context (next to notification destinations and check-in scheduling); the「主動行為」tab in Settings is the shortcut for operators who want to view or switch several employees' quiet hours without opening each employee's details. Both write the same `agent.toml` field; a save in one place shows up in the other immediately.

---

## Related

- Code: `crates/duduclaw-gateway/src/notify_governance.rs`, `notify_stats.rs`, `notify_digest.rs`
- Frontend: `web/src/pages/agent-form/EditAgentPage.tsx` (automation tab), `web/src/components/settings/sections/ProactiveTab.tsx`, `SystemTab.tsx`, `web/src/pages/ReportPage.tsx`
- Related features: [34-goal-loop.md](34-goal-loop.md) (needs_human decision cards), [23-autopilot-engine.md](23-autopilot-engine.md) (rule circuit-breaker notifications)

## Scheduled delivery and Telegram formatting

Telegram cron results, reminder callbacks and formatted notifications render Markdown as escaped HTML. Text is split within the message limit while keeping HTML entities and tags valid. Command replies retain their existing Markdown format. If Telegram rejects a chunk with an entity parse error, that chunk is retried as plain text. Calls explicitly sending plain text preserve `_` and `*` literally.

Final Telegram text failures are recorded in `channel_failures.jsonl` with the operation kind, reference id, HTTP status and a sanitized Telegram error description; message bodies are excluded. If a cron result still fails for a content reason, the same chat receives one short plain-text notice directing the user to the dashboard. Authentication failures and blocked bots (401/403) do not trigger that notice, and public website visitors never receive it. The notice follows `[general] default_language` for English/Japanese, otherwise Traditional Chinese.

External cron results are chunked to the channel limit (including Discord's 2000-character limit) rather than truncated to 3500 characters. WebChat retains its bounded conversation-history policy. The dashboard's Automations list shows the last delivery status and a short failure reason separately from execution status.

## Which notifications enter history

Successful scheduled results, reminders, heartbeat checks and employee work notices are recorded after delivery. Deferred work notices are recorded only when actually sent, and are batched separately from notices excluded from history. Approval and decision cards, security and health alerts, login codes and verification codes are excluded. Employee work types currently eligible are responsibility notices, skill-gap digests and evolution-stagnation notices; unknown types are excluded. Autopilot `notify` and approved `proactive_notify` actions are recorded as employee notices. MCP `send_message` is recorded as an AI message when its destination differs from the current conversation; sends back to the current conversation do not add a duplicate notice.

Recording is best effort: an unresolved landing, cleared conversation or storage failure does not change delivery status or retry the send. Telegram partial delivery records only accepted body chunks. The recording switch and re-redaction settings are described in [Dashboard settings](../guides/dashboard-settings.md#outbound-notice-recording).
