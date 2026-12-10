# AI asks you when it is unsure

> New in v1.88.0 · [繁體中文](zh-TW/84-owner-ask.md) · [日本語](ja-JP/84-owner-ask.md)

When an AI employee is unsure how to continue, it can stop and ask you a question with a few options instead of guessing. You pick an option or write your own answer, and the AI carries on with the same piece of work: no new conversation, no starting over.

Answering a question never grants extra permission. Actions that need approval still raise their own approval card.

## When the AI asks

The AI is told to pause and ask when:

- the instructions are unclear;
- information it needs cannot be found;
- there are two or more reasonable ways to do the job;
- the work turns out to be much bigger than expected;
- the decision needs your personal judgement.

Otherwise it keeps working with the instructions it has. Writing data, sending messages, spending money and other outside actions still go through the normal approvals; a question is never a substitute for one.

It works in three kinds of work:

| Work | Who is asked | Where the question appears |
|---|---|---|
| A conversation | The person talking to the AI | In that conversation |
| A goal task | The task's owner | The owner's most recently active private conversation with that AI employee, otherwise the conversation the task came from |
| A schedule | The schedule's owner | The owner's most recently active private conversation with that AI employee, otherwise the schedule's notification channel |

Group chats cannot use questions, because it is not clear who the owner is. In a group the AI simply asks in its reply, without option buttons.

## The question card

Each question has 2 to 4 options, and the AI must mark one as **Default**. In web chat and the operator console the card shows:

- the title **{name} has a question for you**;
- the options, with the default marked;
- **Other answer**, for writing your own reply (up to 2000 characters);
- a countdown: **Default will be taken in {minutes} min**, **Work will pause in {minutes} min**, or **Answer within {minutes} min**.

You can choose an option with the mouse or keyboard, or write a free answer. While a question is waiting, anything you type in the normal chat box is also sent as your answer.

In messaging apps (Telegram, LINE, Slack, Discord and Google Chat), the question arrives as a message with option buttons where the app supports them. You can tap an option, reply with the option's number, or type an answer. The card's fixed text follows the company's default language (Traditional Chinese, English or Japanese).

Seeing a card does not by itself let you answer it. DuDuClaw checks again who you are and whether this is your conversation. For goal tasks and schedules, the owner or an administrator who manages that AI employee can answer.

## After you answer

The card collapses to **You chose: {option}** or **You replied with text**, and the AI continues:

- in a conversation, in the same conversation, with the reply staying where you asked;
- in a goal task, in the next round of the same task, which now sees the question, the options and your choice;
- in a schedule, by running the same schedule again with what it had done so far and your answer. Before rerunning, DuDuClaw checks the schedule's permissions again; if the schedule was turned off or deleted, the question is cancelled.

If you answered somewhere else first, the card shows **Answered on another channel** (or **Answered in {channel}**) and no longer offers buttons.

## If nobody answers in time

How long the AI waits comes from the administrator's settings (30 minutes by default). The AI can ask for a different wait within the allowed range, and a goal task's own deadline always wins.

When time runs out, one of two things happens, depending on the setting:

- **Continue with the default option**: DuDuClaw itself first posts **Timed out. Adopted default: {option}**, then the AI continues with that option and says so in its reply.
- **Pause for a human decision**: DuDuClaw posts **Timed out. The AI has paused this work.** A paused goal task waits for a decision; use **Open task** to handle it.

The browser does not decide the outcome. When the countdown reaches zero, the card shows **Time is up. Checking the outcome…** until DuDuClaw confirms what happened.

If the conversation is cleared, the task is stopped or deleted, or the schedule is deleted while a question is waiting, the question is cancelled and no timeout message is sent.

Taking the default never replaces an approval. If the work then reaches an action that needs approval, the approval card appears as usual, and an approval card that expires is still treated as denied.

## Settings for administrators

Open **Settings → Advanced → AI questions**. Both editions have it.

| Field | Default |
|---|---|
| Let AI employees ask questions | On |
| Default wait (minutes) | 30 |
| Minimum wait (minutes) | 5 |
| Maximum wait (minutes) | 1440 |
| When time runs out | Continue with the default option |

Enter positive whole minutes with minimum ≤ default ≤ maximum. Changing **When time runs out** from pausing to continuing with the default asks you to read the note and tick **I understand**. Turning off **Let AI employees ask questions** hides the tool from AI employees and hides the home page card.

## Statistics on the home page

The **AI questions** card on the home page shows the past 7 or 30 days. Administrators and managers see the AI employees they can view; members do not see the card. Personal edition owners see their own AI employees. Employees are sorted by number of questions; the top five are shown and **Show all {count}** expands the list.

| Number | How it is counted |
|---|---|
| Questions | Questions asked in the period, including ones still waiting or cancelled |
| Answer rate | Answers given by a person, divided by questions that were answered or timed out. Free-text answers count as answered by a person. Waiting and cancelled questions are left out. |
| AI suggestion chosen | When a person picked an option, the share that matched the AI's default. Free-text answers and timeout defaults are left out. |
| Default on timeout | How many times nobody answered in time and the default was used |

Totals are calculated from the counts of all visible employees, not by averaging each employee's percentage. A dash (—) means there is nothing to divide by. If the card fails to load, **Retry** reloads only this card.

## The old `goal_ask` tool

`ask_owner` replaces the older `goal_ask`, which only worked in goal tasks and only on some setups. `goal_ask` is deprecated since v1.88.0 and may be removed from v1.90.0. Until then it is still listed and callable; calls with 2 to 4 options are forwarded to `ask_owner` with the first option as default, and calls with 0 or 1 option keep the old behavior. See [Deprecations](../guides/deprecations.md#owner-question-mcp-tool).

## Technical notes

- Settings live in `config.toml` under `[owner_ask]`: `enabled`, `default_wait_mins`, `min_wait_mins`, `max_wait_mins`, `timeout_action` (`"default"` or `"pause"`). An unreadable configuration or an invalid `timeout_action` behaves as `"pause"`. An employee's `agent.toml [owner_ask] timeout_action = "pause"` can make that employee stricter; it cannot loosen a company-wide pause. See [Dashboard settings map](../guides/dashboard-settings.md#ai-owner-questions).
- Tool details for integrators: [`ask_owner` in MCP tools](../guides/mcp-tools.md#ask_owner--pause-a-turn-to-ask-its-owner). Options, answers and timeout defaults are data, never authorization, and a call that carries an approval ID is refused. After a successful call the AI must end its turn; further tool calls in that turn are refused.
- Statistics RPC `owner_asks.stats` accepts `{"range":"7d"}` or `{"range":"30d"}` and is open only to signed-in dashboard administrators and managers (member API keys are refused). It returns `enabled` and `agents`; each employee carries the counts and rates above plus `answered`, `option_answers`, `picked_default`, `timeout_paused` and `timeout_default_rate`. Rates are 0–1, or `null` with no denominator. `median_answer_ms` and `median_answer_samples` give the median time until a person answered, excluding timeouts.
- Daily counts are grouped by the UTC day the question was asked; a later answer still counts toward that day. Clearing a conversation removes its question records (and their answer-time samples) but keeps the daily counts.
