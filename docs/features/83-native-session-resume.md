# Native conversation resume for Codex and Grok

> New in v1.88.0 · [繁體中文](zh-TW/83-native-session-resume.md) · [日本語](ja-JP/83-native-session-resume.md)

Normally DuDuClaw starts every AI reply from scratch: it sends the AI service the employee's instructions plus the recent conversation, every turn. With **Resume native conversations** turned on, a Codex or Grok employee keeps the conversation inside the AI service's own session instead. From the second turn on, DuDuClaw sends only the new message and the parts of the instructions that change from turn to turn, and the service continues where it left off. That means fewer repeated tokens, and the service keeps its own working context (for example, files it already read).

Claude employees and other engines still start fresh each turn.

## Who can use it

- Only AI employees whose engine is **Codex** or **Grok**.
- Only employees that run in a sandbox. Employees with full access to the computer cannot turn it on.
- Only chat turns: signed-in web chat and messaging-app conversations. Goal tasks, schedules, delegated work, team roles and read-only explore runs always send the full context.
- Not in native Linux protected mode.
- Only administrators can change the setting. Others see its current state and **Only an administrator can change this setting.**

## Turning it on

1. Open the AI employee's edit page and go to **Brain & engine**.
2. Turn on **Resume native conversations**.
3. Read the notice, tick **I understand**, and select **Enable and save**.

It is off by default. When the switch is unavailable, the description says why, for example **This engine starts fresh each turn and does not support native conversation resume.**, **This employee has full access. Native conversation resume requires a sandbox.** or **Native conversation resume is not available in protected mode.**

Below the switch, the page shows the last 7 days: the share of turns that resumed (**Last 7 days: {rate} resumed ({resumed} of {turns} turns).**) and up to three common reasons for sending the full context again.

## Risk to know before enabling

Saved native conversations are encrypted on this computer, and the key exists only in DuDuClaw's memory. While the AI service is answering, though, the conversation is unpacked as plain text into that call's private folder. During that time, other programs running under the same operating-system account, including other AI employees' tools, may be able to read it. The text is packed up again and the folder removed when the call ends, whether it succeeded, failed, timed out or was cancelled. If DuDuClaw itself crashes mid-call, the plain text stays until the next cleanup of stale calls.

Enable it only for sandboxed employees and only where that short exposure is acceptable.

## When the full context is sent again

DuDuClaw resumes only when nothing that matters has changed since the last reply. Otherwise it starts a new native conversation, sends the full context as usual, and continues from there. The page lists these reasons:

| Reason shown | What happened |
|---|---|
| First turn of a conversation | No saved native conversation yet |
| Service restarted | DuDuClaw restarted; the in-memory key is new, so old saved conversations cannot be opened |
| AI service changed | This or the previous turn switched to a backup engine or another account |
| Conversation changed | A message was edited, hidden or withdrawn, a notice was inserted, or new messages arrived from another place in the same member thread |
| Retry after an unsuccessful reply | The previous reply failed |
| Earlier messages were summarized | Older messages were condensed into a summary |
| Instructions updated | The employee's base instructions changed |
| Permissions changed | Sandbox, permission or tool settings changed |
| Model changed | A different model or reasoning setting |
| Service settings changed | The work folder or the AI service's program version changed |

Two more cases: if the AI service reports that the saved session is gone before it has produced any output, DuDuClaw retries the same turn once with the full context. Saved conversations larger than 64 MiB are not kept, so the next turn starts fresh.

## When saved conversations are deleted

Native conversation records follow the DuDuClaw conversation they belong to. They are deleted when:

- you clear or delete the conversation, or it reaches its retention limit;
- you forget memories by source and that source is the conversation;
- the AI employee is deleted;
- the setting is turned off, or the employee's engine changes away from Codex or Grok;
- an administrator rotates the redaction (masking) keys, which removes all of them;
- a conversation has not been used for 14 days (adjustable), checked at startup and every hour;
- DuDuClaw restarts, since the old records can no longer be opened.

## Grok changes that apply to every Grok employee

These apply whether or not resume is on:

- Grok employees no longer use Grok's own cross-conversation memory. Long-term memory is handled by DuDuClaw's memory system.
- Each Grok call uses its own session, and DuDuClaw removes that session from Grok's folder when the call ends. Your own Grok sessions are never touched.

Earlier versions left employee sessions and workspace memory in Grok's folders. DuDuClaw does not delete them automatically. An administrator can open **Settings → Advanced → Health Diagnostics** and use **Old Grok data**:

1. Select **Scan old Grok data**. The scan shows counts and sizes per employee, never file contents.
2. Select **Clear old Grok data** and confirm. An administrator with no second sign-in factor enters only the current password. An administrator with an authenticator app enters the password and an authenticator code. Administrators whose only second factor is an email code or a passkey cannot clear old Grok data in this version.

The password-only confirmation shares the dashboard's step-up attempt limit: 5 attempts per account every 15 minutes, successful attempts included, counted separately from sign-in. A wrong password, too many attempts and a temporary failure all show the same message.

Only folders that match DuDuClaw employees are deleted. Your own Grok chats are not included. Folders containing links or shared files, and workspace memory that cannot be matched to an employee, are left in place and the result says so.

## Limits

- Codex and Grok only. Claude, OpenAI-compatible and other engines start each turn fresh.
- The plain-text window during a call, described above, is accepted by design.
- After every restart or upgrade, the first turn of each conversation sends the full context again.
- On Windows, conversations are sent in full each turn; native resume relies on protections verified on macOS and Linux.

## For administrators: settings

| Key | Where | Default | When unreadable or invalid |
|---|---|---|---|
| `[runtime] native_resume` | employee `agent.toml` | `false` | off |
| `[native_sessions] enabled` | `config.toml` | `true` | `false`: every employee sends the full context |
| `[native_sessions] idle_days` | `config.toml` | `14` (1–90) | `14`; values outside the range are clamped |

- `[runtime] native_resume` is an administrator-only employee field. Saving `true` is refused when the employee would run without a sandbox.
- `[native_sessions] enabled = false` is a company-wide off switch.
- Codex usage now counts cached input tokens, whether or not resume is on.
- More detail: [Dashboard settings map](../guides/dashboard-settings.md#native-conversation-resume-v1880).
