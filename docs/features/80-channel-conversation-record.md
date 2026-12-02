# Personal messaging conversations

The conversation RPCs let directly bound Viewers and Operators read their own verified one-to-one Telegram, LINE, Slack and Google Chat conversations. This is the backend contract; dashboard source badges, continuation controls and conversation-derived memory UI are not delivered by this change.

## Identity and visible period

The reader must have an active account, no pending password change and current access to the AI employee. A verified chat-account binding is required, whether entered by an administrator or linked by the member. The stored session origin must be `channel`. Groups and Discord DMs are never attributed to a member; a matching-looking session ID alone grants no access.

Only messages at or after verification are returned. Legacy bindings without a verification timestamp use their creation time. Google Chat uses the later of the identity and verified DM-space timestamps, including valid thread variants. Filtering occurs in SQL before message limits. A stored title is withheld if any message predates the binding; the list uses a generic channel conversation title instead. Turn counts cover only the visible period.

Bindings are loaded on every request and checked again before disclosure. Removal, reassignment or a changed cutoff during a read refuses the response with `history authority changed; refresh`. Subsequent reads use the current classification: a former personal channel can remain accessible only through the existing masked external view. Unreadable binding data never enables full-text access.

## RPC contract

- `chat.sessions.list`: personal channel rows use opaque `session_id` handles and include `channel`, `own_channel: true`, `read_only: true`, `continue_available: true` and `history_from` (RFC 3339). Other restricted rows have `own_channel: false` and `continue_available: false`.
- `chat.sessions.history`: returns `privacy_mode: "own_channel"`, `read_only: true`, `channel`, `history_from`, `continue_available: true` and messages from the visible period without external-content masking. Notice rows preserve `notice_kind` and display text. The continuation flag describes eligibility; the continuation RPC and dashboard control are separate work.
- Each successful personal-channel transcript read requires a durable `own_channel_history_viewed` audit event with viewer, agent, channel and a session digest, without message text. Audit failure refuses the transcript. Reads are not deduplicated.
- `chat.sessions.restore` refuses personal channels with `session not found`. This change grants no attachment-download authority.

## Setting and unchanged boundaries

`[people] own_channel_history` defaults to `true` when the file or key is absent. An unreadable file, malformed TOML or a non-boolean value disables the upgrade. Set it to `false` to retain the existing masked external view; stored messages are not changed.

Member API keys cannot list or read personal channels. Manager team views keep their existing masking and time windows. Full-mode access, search, runs and exports are unchanged by this backend change. See [direct-binding privacy](68-manager-team-history.md) and [identity resolution](25-identity-resolution.md).
