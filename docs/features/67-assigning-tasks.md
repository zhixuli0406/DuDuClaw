# Assigning tasks from a chat

Type `/交辦 @employee what to do` (or `/assign`, or the full-width `／交辦`) in a LINE, Telegram, Discord, Slack or dashboard WebChat conversation and the gateway creates a goal task for that AI employee on your behalf. Progress and the result come back to the same conversation. Since v1.76.0.

Calling an employee with `@name task` is still an ordinary conversation turn ([Calling AI staff with `@`](62-calling-ai-staff.md)). Only the command creates a task.

## Task cards in WebChat

A WebChat assignment adds a task card below the reply. The card remains after reloading the conversation, including assignments created with `/assign`. When Task features (`[dashboard] task_entries`) is off, it shows only “Assigned, no. …” with no status or link.

When enabled, the card shows the task number, AI employee and current state: in progress, needs your decision, needs your answer, completed, failed or cancelled. It refreshes every 30 seconds; select the row to open `/tasks/:id`. Only transitions to a state needing your decision or answer are announced to screen readers.

Task content is read again with your current permissions. Restricted tasks show a neutral permission notice; references that are no longer readable may be omitted from history. A failed read offers Retry. Titles are plain text, without HTML or Markdown links. Older replies carrying the legacy task field use the same card and permission checks.

Task result write-back is controlled separately by `task_webchat_writeback` (see below). The task-navigation switch does not change it.

## The command

| You send | What happens |
|---|---|
| `/交辦 @業務專員 整理報價單` | A goal task for that employee. The reply gives the task number. |
| `/交辦 @業務專員 整理報價單 \|\| 含三家比價 \|\| 時限:24h` | The same `\|\|` segments as `/goal`: acceptance criteria, `時限:` / `duration:` (1 to 720 hours, `24h`, `3天`), `邊界:` / `risk:` (what the employee must not do; only an Admin may set it, anyone else's is dropped with a note and the deployment baseline applies), `想一想` / `plan` (a plan comes first and waits for your approval in the dashboard). Without explicit criteria the task text is the acceptance basis. |
| `/交辦` | The employees you may assign to. On LINE they come as quick-reply buttons; tapping one sends `/交辦 @name`. |
| `/交辦 @業務專員` | The bot asks what the task is. **Only your next message** in that conversation becomes the task, within 10 minutes. The message after it is ordinary conversation again. A message that calls someone with `@` instead cancels the wait. |
| `/交辦 狀態` (`/assign status`) | Your unfinished assigned tasks (at most 20), newest first, with employee, status and title. |
| `/交辦 @部分名字 …` | When the name is partial or ambiguous you get the matching employees you may assign to. |

On Telegram, `/assign@YourBot …` works in groups. In a Slack slash command use `/duduclaw assign …`; the answer there is only visible to you.

The confirmation looks like this:

```
📌 已交辦給【業務專員】，任務 #1a2b3c4d
內容：整理報價單
（依組織關係交辦：王小明的 AI 員工）
進度和結果會回到這個對話。輸入「/交辦 狀態」查看你交辦的任務。
```

The bracketed line appears only when the right to assign comes from your reporting line. Messaging-channel wording follows `[general] default_language` (zh-TW, English or Japanese).

## Who may assign to whom

| Sender | May assign to |
|---|---|
| Dashboard Admin | every active employee |
| A dashboard account (signed in to WebChat, or a messaging-app sender linked to one through a verified channel identity) | employees bound to the account at Owner or Operator, and, for a Manager, team employees whose rights through the report reach Operator |
| The same account, for an employee bound at Viewer, the conversation's default employee or an employee opened to outside contacts | nobody: you may talk to them, and the bot says you have no permission to assign them tasks |
| Anyone else (a LINE friend, a Telegram user, a website widget visitor) | nobody: the bot asks you to link your messaging account in the dashboard first (**Profile → Channel identities**), whatever name you typed, so the answer says nothing about which employees exist |

A dashboard account that names an employee it may not reach at all gets the same refusal as a forbidden `@` call. On LINE and Telegram a refusal goes out at most once every 10 seconds per sender in a conversation; repeats inside that window get no answer. Your rights are read live for every command, and checked again when the message an armed `/交辦 @name` was waiting for arrives: a binding or manager change takes effect immediately.

The gateway writes the task itself, with no AI model in between. The Personal edition has no other accounts: the owner (Admin) can use `/交辦` as usual.

## What the task records

| Field | Value |
|---|---|
| `assigned_to` | the employee |
| `on_behalf_of` | `user:<your dashboard account id>`, taken from your verified identity, never from the message |
| `created_via` | the channel (`line`, `telegram`, `webchat`, …) |
| `created_by` | `assign:<channel>` |
| `source_channel`, `source_chat_id` | the conversation, so goal-loop progress (started, rounds, needs your decision, done) is pushed back there |
| `kind` | `goal` |

Older tasks have no `on_behalf_of`; nothing is backfilled. Tasks created in the dashboard (`tasks.create`, goal create) also record you, with `created_via = dashboard`, and a `/goal` typed by a linked account records the account too (its permissions do not change).

When the employee works the task, its work prompt names the person who assigned it, by display name and department only (for example `交辦人: 王小明（業務部）`), never by account id.

The task id is derived from the incoming message where the platform gives it a stable id: the webhook event id on LINE, the message id on Telegram, and a per-send client id in WebChat. A redelivered webhook or update, a message the LINE durable ingress runs again, or the same WebChat frame sent twice never creates a second task. Discord, Slack and the webhook channels have no such id yet.

The hidden dashboard goal form restricts its risk-boundary field to Admins, and `tasks.goal_create` still refuses a non-blank `risk_boundary` from anyone else: a task's own boundary replaces `[goal_defaults] baseline_boundary`.

## Following up

- In a messaging app, progress comes back to the conversation and `/交辦 狀態` lists your unfinished tasks.
- In WebChat the reply carries a task card. For a signed-in conversation with a valid gateway origin proof, completion, failure and requests for a human decision are saved to that same conversation. Reload it to see the message; there is no live socket push.
- **Goals → Assigned by me** (`tasks.list_page` with `on_behalf_of: "me"`) lists every task you handed over, across employees. You see each task's content (description, criteria, result) even when you reach the employee only through a report. The server takes "me" from your signed-in identity; another account's id in that field is ignored. The task detail page still needs a direct binding to the employee.

## How many

From chats, each person can assign at most 10 tasks every 10 minutes and keep at most 30 of them unfinished; beyond that the reply says so and nothing is created (a plan-first task counts like any other). Tasks created in the dashboard are not counted. Change the caps in `config.toml`:

```toml
[goal_defaults]
chat_assign_per_window = 10   # per 10 minutes, 0..1000; 0 turns chat assigning off
chat_assign_max_open = 30     # unfinished tasks assigned from chats, 0..1000
```

A missing or out-of-range value uses the default.

## Dashboard entry points

The sidebar’s **New chat** button and the mobile centre ＋ start a new conversation. Other former assignment entry points also open `/chat`, with any prefilled text saved as an unsent draft. `/assign` redirects there. Task board and Goals are hidden from navigation for every role; existing task cards, notifications and direct URLs to `/tasks`, `/tasks/:id` and `/goals` remain usable under their existing permissions.

The assignment page remains in the source code, but its Standard and Complex task forms are not exposed by the dashboard route. Task data, assignment schedules and RPCs, including `tasks.skill_assign`, `tasks.create` and `tasks.goal_create`, are unchanged. Chat assignment commands described on this page still work. In WebChat, non-Admins cannot assign to the main-role or gateway-default employee, even with a binding.

## Scheduling an assignment

Work can be handed over for later or on a repeat. Nothing is created when you set it up; at each due time the gateway creates the task (or goal) on your behalf, exactly as if you had assigned it then.

**From a chat**, add a `時間:` or `排程:` segment (also `schedule:`, `at:`, `when:`):

| You send | Schedule |
|---|---|
| `/交辦 @業務專員 寫週報 \|\| 時間:每週一 9:00` | every Monday 09:00 |
| `… \|\| 排程:平日 早上9點` | Monday to Friday 09:00 |
| `… \|\| 排程:每週一、三、五 下午2點半` | Mon, Wed, Fri 14:30 |
| `… \|\| 排程:每天 18:00` / `daily 18:00` | every day |
| `… \|\| 排程:每小時` / `hourly` | every hour on the hour |
| `… \|\| 時間:明天 15:00` / `10/25 14:00` / `2026-10-25 14:00` / `tomorrow 15:00` | once |
| `… \|\| 排程:cron 0 9 * * 1` | a cron expression (Admins only) |

A repeat without a time means 09:00, and a date without a year that has already passed this year means next year. Chat times use the company time zone; if it is unset or invalid, they use UTC and the confirmation states the zone. The confirmation also shows what was understood and the next run. The other `||` segments (criteria, `時限:`, `想一想`) apply to every run.

- `/交辦 排程` (`/assign schedules`) lists your schedules with their number, employee, timing and state.
- `/交辦 排程 暫停 <number>`, `恢復 <number>`, `刪除 <number>` (`pause`, `resume`, `remove`) control one of yours. The number is the 8-character `#…` from the list.

**In the dashboard**, open `/goals` directly and use **Assigned by me**. It shows a **Scheduled** section with the next and last run and **Pause / Resume / Remove**; an Admin can switch it to everyone's schedules. Over RPC, `tasks.goal_create` and `tasks.create` accept `schedule` (`{kind:"once", at}`, `{kind:"daily"|"weekdays", time}`, `{kind:"weekly", days:[1..7], time}`, `{kind:"hourly", minute}`, `{kind:"cron", expr}`, or a phrase such as `"每週一 9:00"`) and `schedule_timezone` (IANA). New schedules use the company time zone by default (UTC when it is unset or invalid), confirmations identify the zone, and schedule screens show it; `assign_schedules.list` (`scope: "mine" | "all"`), `.pause`, `.resume` and `.remove` (`id`) manage them.

**Your right is checked again at every run.** Creating a schedule needs the same right as assigning now. Before each run the gateway re-reads your account: if it was suspended or offboarded, the binding was removed, or the report you reached the employee through moved out of your team (or an Admin who set a cron schedule or a risk boundary is no longer Admin), the run is skipped, the schedule is paused with the reason, and you get a message on your linked channels. An employee that is disabled or deleted pauses the schedule the same way. Resume re-checks the creator's right (an Admin resuming someone else's schedule does not lend it their own rights). Only the creator and Admins can see or control a schedule; other people's numbers read as not found.

Each run records `on_behalf_of = user:<you>`, `created_via` (`dashboard` or the chat channel) and, for chat schedules, the conversation, so progress goes back there. Goals have `created_by = goal:schedule`; board tasks keep your account id in `created_by`.

Lists show at most 200 entries, with active/paused schedules first and recently completed history after them, so history cannot hide ongoing schedules' controls.

Limits:

- At most 20 active or paused schedules per person.
- Without Admin rights a schedule may run at most once an hour; Admins at most every 5 minutes.
- Raising the minimum interval also applies to existing schedules on their next run or resume. A restricted schedule pauses; create a new schedule with a longer interval.
- A pause or removal committed before the run's task is stored prevents that task. Stop an already stored task separately on its task page.
- If the previous run of the same schedule is still unfinished, that slot is skipped (`previous_open`), so runs never pile up.
- A run missed by more than 24 hours (the gateway was down) is skipped, not replayed; a shorter outage runs the missed slot once.
- A one-time schedule must be at least a minute ahead and within a year.
- Scheduled runs do not count toward the chat caps above; they appear under **Assigned by me** and in `/交辦 狀態` like any other task you assigned.

```toml
[goal_defaults]
assign_schedule_max_active = 20            # per person, 0..200
assign_schedule_min_interval_minutes = 60  # non-Admins; can only be raised (60..10080)
```

An existing unreadable or malformed configuration, or a wrongly typed scheduling limit, never falls back to looser defaults: create and resume are refused, and due schedules wait for the settings to be repaired. Listing, pausing and removing remain available; the dashboard asks for an administrator's attention.

Schedules are evaluated on the cron scheduler's 30-second tick, only in the gateway that holds the data directory's lock. Each slot's task id is derived from the schedule and the slot, so a restart or a retry never creates the same run twice.

Audit events: `assign_schedule_created`, `assign_schedule_paused` / `_resumed` / `_removed` (by a person), `assign_schedule_fired` (with the task id), `assign_schedule_skipped` (with the reason: `access_lost`, `agent_unavailable`, `schedule_restricted`, `previous_open`, `missed`, `create_failed`) and `assign_schedule_auto_paused`.

## Group chats

Assigning works in groups, but only for linked accounts, and **everyone in the group sees the command, the confirmation (with the task text), every progress notice and the titles `/交辦 狀態` lists** (a task whose audience does not include the channel shows its number only). In a LINE group with **mention only** on, `/交辦` and `/assign` count as addressing the bot (other commands still need a mention), and so does the one message an armed `/交辦 @name` is waiting for.

## Audit

- `human_assign` (Info): each created task, with the channel, the sender (`user:<account id>`), the task id and where the right came from (`via`: `binding`, `team:<report account id>:<levels>`, `admin`).
- `human_assign_refused` (Warning): each refusal with its reason (`needs_identity`, `call_only`, `denied`, `rate_limited`); an unlinked sender is recorded as an HMAC of the platform id. Repeats from the same sender for the same employee and reason are written once a minute.
- The task's `goal_loop.created` activity row carries `on_behalf_of`, `created_via` and `via` in its metadata.

## Limits

- The wait after `/交辦 @name` is kept in memory; a gateway restart forgets it. On LINE, if the gateway restarts between accepting your next message and handling it, that message goes to the default employee as conversation (on any channel, a message handled again after a restart is treated as conversation).
- A failure is answered with a fixed sentence; the cause goes to the gateway log only.
- WebChat write-back requires the original owner, conversation generation and AI employee to remain valid. Visitors and tasks without a proof receive no write-back; a refused web destination is never redirected elsewhere.
- Discord, Slack and the webhook channels (WhatsApp, Feishu, Teams, WeCom, Google Chat, DingTalk) answer with text only; only LINE and WebChat were tested end to end.
- A manager who reaches an employee only through a report sees the task's content in the **Assigned by me** list and in `/交辦 狀態`, but not on the task detail page.

### Notification destination for MCP schedules and reminders

When an employee creates a recurring schedule (`tasks_create` with a cron `schedule`), a one-time schedule, or a reminder (`create_reminder`) from a supported channel conversation, omitting both destination fields returns the result to **the conversation this was created from**. This applies only when the scheduled executor is that same employee and the person in the conversation is a linked account that the gateway verifies for that live turn. The gateway resolves and records the conversation from the live turn, and the MCP tools give the employee no parameter to choose it, so an employee without Bash cannot direct a schedule's default notifications to another conversation. An employee granted Bash runs as the same OS user as the gateway and can read and write the gateway's local databases; for that employee this is a speed bump, not containment. Mitigations today are not granting Bash to employees that should not have it, the task sandbox, or native Linux employee isolation (not available yet); see [What these guards do not cover](05-security-defense.md#what-these-guards-do-not-cover). Supported destinations are Google Chat, Telegram, LINE, Discord, Slack, WhatsApp, Feishu, Microsoft Teams, WeCom and DingTalk. WebChat continues to receive results in its conversation history; reopen the conversation to read them.

An explicit pair (`notify_channel` / `notify_chat_id` for schedules, `channel` / `chat_id` for reminders) takes priority. Without a verified conversation destination, recurring jobs keep results in their run records; reminders and one-time schedules still require a destination. Goals created with `tasks_create kind=goal` also return progress and requests for human input to their source conversation under the same conditions; a goal created without one uses the employee's notification settings.

Delivery to the creating conversation is re-checked at send time, before every notification (and again when a notification held back by quiet hours or a human takeover is finally delivered): the creator's account must still be active and allowed to use the employee, their channel identity must still be linked, and the conversation must not have been cleared or recreated. If any check fails or cannot be read, the notification is not sent and is never redirected to another conversation; a goal keeps only its Activity Feed entry. Public visitor conversations (website widget, Live Chat) never receive these notifications. Schedules and reminders created in WebChat before the upgrade continue returning to their original conversation after the upgrade. The gateway confirms each one once, at the first start after the upgrade that completes this check (a start that cannot complete it is not recorded as done, and the next start retries)—that the creator's account is still active and allowed to use the AI employee, and that the conversation is still owned by the creator and has not been cleared—and then re-checks it before every send like a new one; anything it cannot confirm is refused with `origin_unproven` and is never redirected elsewhere. A held-back goal request whose goal was deleted is dropped.

Google Chat notifications can use the employee's own Chat app, the app recorded for that space, or the shared app, following the existing app selection order. The selected app must still have access to the space. Recipient protection remains active: a stored, verified source conversation is allowed as a source; choosing another destination does not gain that exemption. An unlinked channel sender does not gain a verified-source exemption merely by creating a schedule.

Cron lists and details report execution and notification separately: `last_status` describes the work; `last_delivery_status` is `delivered`, `delivery_failed`, `delivery_refused` (the send-time check above refused it), or empty when no delivery was attempted. `last_delivery_reason` contains the fixed code `notification_delivery_failed` on delivery failure, or on refusal one of `origin_unproven`, `origin_proof_invalid`, `origin_public_visitor`, `origin_state_unreadable`, `origin_account_inactive`, `origin_access_revoked`, `origin_identity_unbound` or `origin_conversation_changed`. These fields describe the latest run. Reminder lists retain `delivered` / `failed` status and include `error` when available (a refused reminder is `failed` with the same code). A failed send is never recorded as a delivered notification.

### WebChat task write-back setting

`[dashboard] task_webchat_writeback` controls these saved task notices independently of task navigation. It defaults to `true` when `config.toml` is readable and the key is absent. An unreadable or invalid file, a non-table dashboard section, or a non-boolean value disables write-back. Admins can change it through `system.update_config` using `dashboard.task_webchat_writeback`; `system.status.task_webchat_writeback` reports the effective value. Admins can adjust this in **Settings → General → Write tasks back to WebChat**.

The gateway checks the same user's active account, employee access, session ownership and generation, origin proof and task audience again before writing. It stores an assistant data notice and a task card reference, never model-generated card metadata. Proof creation failure leaves the task in place without web delivery. Existing tasks without web proofs are not backfilled. A task assigned to an employee other than the conversation's employee cannot acquire this proof.
Completion, failure and needs-human notices use the shared conversation ledger. The gateway redacts the raw result and encodes it once inside a data envelope; `trusted_notice` records the host envelope's provenance and gives no instruction authority to its contents. The notice and task card reference commit with a durable receipt, so repeating a completion notification does not append another message. A completed task uses its completion timestamp (or one legacy completion receipt if absent); needs-human and observer notices use the task revision. These web deliveries use the dashboard setting independently of `channels.record_outbound_notices`. There is no live push: reload the originating conversation to see a newly saved message.

## Questions during a task

The goal backend supports an employee asking a question during its own active
round with `goal_ask`. The task pauses as `awaiting_reply`; the default answer
window is one day, capped at the task deadline. An authorized human's answer
is escaped and carried into the next round as data, without changing tool
permissions or bypassing approvals. Expired questions return to the existing
human-decision flow. The original web conversation displays the question, up to
five option buttons and a free answer field (up to 2,000 characters). Answers
require the displayed task revision and can only be used once. Supported channel
cards offer option buttons and authenticated replies to the delivered message;
button-less channels direct you to the web conversation. A delayed notice during
human takeover does not accept replies. See [the MCP tool reference](../guides/mcp-tools.md#goal_ask--ask-a-human-during-a-goal-round).

### Decide and reply on conversation task cards

With Task features enabled, a task waiting for a decision offers Retry, Mark complete and Abandon. Enter up to 2000 characters and choose Reply and retry to provide reference data for the next round. A reply grants no additional authority. Failed submissions preserve your text; reload the task before trying again. Every decision rechecks Operator access and the task audience, and rejects changed or spent card revisions.

Channels supporting buttons and quoted replies also offer Reply: quote the original task card with your response. A verified linked identity, Operator access, the existing button decision eligibility and the task audience are all required. Google Chat requires verified HTTP events. Ordinary chat and quotes of unrelated messages do not retry tasks. Old channel cards without revision receipts are refused after upgrading; use the dashboard instead.
