# Personal messaging conversations

The conversation RPCs support verified personal messaging history for directly bound Viewers and Operators in Filtered mode, and channel metadata for Admin and directly bound Owner readers in Full mode. The dashboard shows source badges, continuation controls, conversation-derived memory, and a binding notice on the Members page. Admins can turn personal channel history off in Settings → General; it is on by default.

## Full-mode access and metadata

Admin and directly bound Owner readers keep the same conversation list and full transcript access. Stored messaging-channel conversations are marked read-only, including other people's private messages and group conversations. Full reads retain messages from before account linking and keep the original titles. WebChat list rows retain their existing response shape. Continued WebChat history includes the source link described below.

## Vault tokens on read surfaces

Conversation search matches display text after replacing vault tokens with category
labels such as `〔已遮蔽·EMAIL〕`; token hashes cannot be used to find a stored
conversation. Run previews, session titles, hidden-message search, conversation
exports in every privacy mode, and conversation-derived memory/wiki previews use
the same non-restoring display masker. Fine-tuning conversation exports also mask
tokens. Stored conversation text and model continuation context are preserved.
Only the owner-authorized `chat.sessions.history` path may restore original values.
Redaction audit writes retain a SHA-256 token digest, category and count instead
of a replayable token. Recent audit reads also mask tokens in legacy rows.

## Full-mode API fields

`chat.sessions.list` adds these fields to rows whose stored origin is `channel`, in both live and archived lists:

| Field | Meaning |
|---|---|
| `channel` | Messaging platform name, such as `telegram`; `null` when the stored channel row has an inconsistent ID. No recipient ID is added. |
| `read_only` | Always `true` for a stored channel conversation. |
| `own_channel` | Whether the active reader has a verified private-message binding proven by the current account data and settings. |
| `continue_available` | Matches `own_channel`; this is metadata for the separate continuation flow, not permission to write to the channel session. |

`chat.sessions.history` returns the same fields plus `privacy_mode: "full_channel"`. The existing Full transcript and attachment authorization still applies. These fields do not change archive restoration authorization. Unknown, internal, unstamped and WebChat origins are not attributed from ID shape alone.

`[people] own_channel_history` defaults on. Admins can change it in Settings → General through the audited configuration commit path. Turning it off, invalid configuration, unreadable binding data or an unprovable binding makes the ownership and continuation flags false; it does not remove an existing Full reader's transcript access. A failure to read the stored session origin rejects the request. Member self-linking defaults off and is a separate setting.

## Filtered mode: identity and visible period

The reader must have an active account, no pending password change and current access to the AI employee. A verified chat-account binding is required, whether entered by an administrator or linked by the member. The stored session origin must be `channel`. Groups and Discord DMs are never attributed to a member; a matching-looking session ID alone grants no access.

Only messages at or after verification are returned. Legacy bindings without a verification timestamp use their creation time. Google Chat uses the later of the identity and verified DM-space timestamps, including valid thread variants. Filtering occurs in SQL before message limits. Filtered lists always withhold stored channel titles and use a generic channel conversation title. Turn counts cover only the visible period.

Bindings are loaded on every request and checked again before disclosure. Removal, reassignment or a changed cutoff during a read refuses the response with `history authority changed; refresh`. Subsequent reads use the current classification: a former personal channel can remain accessible only through the existing masked external view. Unreadable binding data never enables full-text access.

## Filtered-mode RPC contract

Personal channel list rows always use a generic channel title, including when all messages are after binding. Turn counts and timestamps remain available; content-derived titles are not disclosed by the list.

- `chat.sessions.list`: personal channel rows use opaque `session_id` handles and include `channel`, `own_channel: true`, `read_only: true`, `continue_available: true` and `history_from` (RFC 3339). Other restricted rows have `own_channel: false` and `continue_available: false`.
- `chat.sessions.history`: returns `privacy_mode: "own_channel"`, `read_only: true`, `channel`, `history_from`, `continue_available: true` and messages from the visible period without external-content masking. Notice rows preserve `notice_kind` and display text. The continuation flag describes eligibility; the RPC is described below; use **Continue on the web** in the dashboard.
- Each successful personal-channel transcript read requires a durable `own_channel_history_viewed` audit event with viewer, agent, channel and a session digest, without message text. Audit failure refuses the transcript. Reads are not deduplicated.
- `chat.sessions.restore` refuses personal channels with `session not found`. This change grants no attachment-download authority.

## Filtered-mode setting and unchanged boundaries

`[people] own_channel_history` defaults to `true` only when a regular, readable config parses successfully and the key is absent. A missing, unreadable or non-regular file, malformed TOML or a non-boolean value disables the upgrade. Set it to `false` to retain the existing masked external view; stored messages are not changed.

Member API keys cannot list or read personal channels. Manager team views keep their existing masking and time windows. Full-mode access, search, runs and exports are unchanged by this backend change. See [direct-binding privacy](68-manager-team-history.md) and [identity resolution](25-identity-resolution.md).

## Member threads (v1.88)

In conversation history, open your verified Telegram, LINE, Slack or Google Chat one-to-one conversation and choose **Continue in the workbench**. One member and one AI employee share one thread. The thread view combines that thread's workbench messages with eligible private-channel messages and shows where each message came from. Other WebChat conversations remain separate.

Write in the workbench to receive the reply there. Write in the messaging app to receive the reply in that app. Both sides use the thread's available context; workbench messages are never posted into the messaging app. Channel messages are read-only in the thread view; existing edit/hide controls apply only to workbench messages. While connected, the view refreshes when linked conversations change; after disconnecting, reopen it to load current history.

Only your own currently verified private-message bindings qualify. Messages before verification, hidden or undone rows, group conversations and background tasks are excluded. Discord and WhatsApp DMs are not supported by this feature. Bindings and their effective times are rechecked on each read and context merge; removing or reassigning a binding invalidates its link. Admins and managers have no exception for another member's thread. Member API keys cannot list, open, read or receive live updates for threads. Opening a thread also requires permission to chat with the employee. If identity, ownership, configuration or required audit cannot be confirmed, access is refused.

`[people] member_threads` is a boolean, default `true` in a valid readable configuration. Admins can set it through the audited settings update or advanced configuration editor. `false`, an unreadable/missing/non-regular configuration file, malformed TOML, an invalid value or `own_channel_history=false` disables threads and their live updates. An absent key in a valid configuration uses the default. Changes apply at the next operation without restarting. Turning off threads does not turn off the separate one-time continuation feature while personal channel history is enabled. See [settings](../guides/dashboard-settings.md#member-threads-v188).

For API clients:

| Method | Request | Result |
|---|---|---|
| `chat.threads.list` | `{}` | The caller's threads: `thread_id`, `agent_id`, `surfaces: [{channel, history_from}]`, `last_active` |
| `chat.threads.open` | `{agent_id}` | Own thread ID, workbench `session_id`, and surfaces |
| `chat.threads.history` | `{thread_id, before?, limit?}` | Merged `messages`, surfaces and `next_before`; default/maximum limit 50 |

Each message includes `surface`, `read_only` and `notice_kind`. Pass `next_before` as `before` to load earlier messages. Owner-addressed sockets receive `thread.updated {thread_id}` invalidations and fetch history again; ownership is checked before delivery. Successful open/history reads require `member_thread_opened` / `member_thread_viewed` audit writes. The shared model context retains recent whole turns within the existing 48 KiB budget, so it may not contain the entire visible history.

## Continue in a new WebChat

In the dashboard, choose **Key summary** (default) or **Message by message** when continuing in a new conversation. API clients may pass `carry: "summary"` or `carry: "transcript"` (`"verbatim"` is also accepted); when `carry` is omitted, the handler copies messages one by one, so API clients that want a summary must pass `carry: "summary"`. The source is first redacted, then summarized with the employee's utility model, with a 30-second timeout and a 4,000-character output limit. The result is redacted again and stored as `<continued_context ... kind="summary">`. Empty output, timeout or failure returns `summary unavailable; retry with carry=verbatim`; the dialog lets you explicitly choose message-by-message instead. No transcript is substituted automatically. Unknown carry values are rejected. This creates a separate conversation with copied context; use the member thread for ongoing shared context.



`chat.sessions.continue` accepts `{session_id}` using a source handle or raw ID. Only the active, verified owner of that private channel conversation may call it, including Admin and Owner readers. The caller must also pass the employee's WebChat resume authorization and personal-employee ownership gate. Groups, other people's conversations, member API keys, disabled personal history and unavailable authority are refused with `session not found`. Binding changes during the request return `history authority changed; refresh`.

The response is `{session_id, agent_id, continued_from: {session_id, channel}}`. The outer ID is a fresh resumable WebChat; the nested ID is an opaque source handle, never a raw messaging-session ID. Each call opens a distinct conversation and shares the personal-history read quota: 20 calls per minute and 120 per hour, including those history reads. A quota refusal returns `history rate limited`.

The new conversation belongs to the caller and starts with one visible `continued_from` notice. With message-by-message carry, it contains the last 20 visible user/AI rows at or after the binding cutoff, even for Full readers. Each row passes through the outbound-notice redaction policy in the new conversation's scope, then the shared encoder trims and frames it as `<continued_context>` data. Redaction failure stores a fixed withheld-content notice instead of the original text. Hidden/deleted conversation rows, tools and earlier content are excluded; the display reader's failure notices remain data. No message is written to the messaging conversation, and subsequent WebChat replies do not appear there.

Creating the session, recording its server-only `continued_from` source ID and inserting the first notice are one transaction. Source changes, revoked authority or a failed mandatory `own_channel_continued` audit prevent commit. Audit records contain viewer, employee and source/new-session digests, without transcript text. Reading the new WebChat reissues its source handle while the reader still owns the verified source; revoked or unavailable source ownership does not grant source access. The dashboard provides **Continue on the web**, with context and a source-conversation link in the new conversation.

## Memory from personal messaging conversations

`me.memory.from_conversations` accepts `{cursor?, limit?}` (default 20, maximum 50) and returns `{facts: [{id, content, agent_id, channel, observed_at}], next_cursor}`. It is available to signed-in dashboard users at the same role floor as `me.memory.list`. It is read-only; there is no corresponding forget method. The existing subject-based `me.memory.list` and `me.memory.forget` are unchanged. View these memories in **My memory**.

Only verified personal channel sessions are eligible, with current Viewer-or-higher employee access and the personal-employee ownership gate. WebChat sources, other members' DMs, groups, Discord DMs, unknown origins and user-cleared sessions are excluded, including for Admin and Owner callers. The server scans at most 10,000 channel sessions; exceeding the cap refuses the request rather than returning a partial authorization set. Retention-archived sessions remain eligible if their ownership is still provable.

The existing `memory_origins` index selects current `memories` and `key_facts` in SQL using both employee and session. Every recorded source must belong to the authorized set and have `source_observed_at` at or after its binding cutoff; mixed, unknown and pre-binding lineage is excluded. Quarantined, superseded, expired and future memory versions are excluded. The memory database is opened read-only without migrations or schema changes. Missing memory storage yields an empty page; unreadable or incompatible storage refuses the read.

Fact IDs and cursors are opaque and bound to the caller. Cursors expire with the history-handle cache; invalid, expired, cross-user or other-RPC cursors are rejected. Every page recomputes source authority and shares the history-read quota. Bindings, account state, employee access and session stamps are rechecked before and after the mandatory `own_channel_memory_listed` audit (viewer and count only, including empty pages). Audit failure or changed authority withholds the response. Disabled or unreadable `own_channel_history` settings refuse this RPC. Member API keys are always refused, even with conversation content enabled; manager team views are unchanged.
## LINE and WhatsApp quoted messages

| Channel | Available quoted text | Missing local receipt |
|---|---|---|
| LINE | Locally recorded bot replies, scheduled notices, and earlier user messages | A fixed message says the earlier quoted content is unavailable. Quoting a decision card with an approval verb retains the existing decision flow. |
| WhatsApp | Locally recorded bot replies, scheduled notices, and earlier user messages; the platform supplies only a message ID | Retains the existing annotation that WhatsApp omitted the quoted body. Forward annotations and chat commands keep their existing behavior. |

Lookup requires an exact message key within the same channel account and base conversation. Hidden, undone, pending, cleared, or unmapped messages are unavailable. Group messages that do not address the bot are not newly recorded. The shared encoder strips notice envelopes, masks link codes and verification codes, and frames excerpts as data with one escaping pass and a 2000-byte limit. Quoted text never gains trusted-notice provenance.

Legacy receipts without an account scope are not backfilled. LINE scopes keys with an irreversible digest of the channel token, so token rotation makes earlier receipts unavailable. WhatsApp scopes keys by receiving phone-number ID. Targeted tests and live platform acceptance remain unverified.
## Google Chat quoted messages

| Source | Resolution and limits |
|---|---|
| `message.quotedMessageMetadata.name` | Validated snapshot → local receipt → one `spaces.messages.get` with the receiving app's credentials. The full `spaces/<id>/messages/<id>` name, space, thread and routed session must match. |

Local receipts bind the exact service-account email and resource name to a visible, delivered session row. Hidden, undone, pending, cleared and legacy unscoped receipts do not expose content through the API fallback. Snapshots and API responses without a local receipt require an exact message name and thread, a canonical human sender, and `createTime` at or after the current session's creation. Bot messages require a local receipt proving the sending app; another app's bot message is unavailable. A missing configuration or changed service-account identity blocks remote lookup.

Quotes are prompt-only data, passed once through the shared untrusted quote encoder (2,000-byte escaped body cap), with notice envelopes removed and linking codes and verification codes hidden. They never become trusted notices or extra stored user messages. Lookup failure uses `〔使用者引用了一則較早的訊息，內容無法取得〕`. Requests have a five-second total timeout, a 256 KiB response cap and no redirects. Snapshot field availability and quoting through a real Google Chat account have not yet been verified.
## Feishu and Slack thread references

| Channel | Reference content | Unavailable content |
|---|---|---|
| Feishu | Fetches the exact `parent_id` with the tenant token; verifies tenant, chat, root and thread. Text messages supply text; other types supply a non-text placeholder. | A fixed message says the earlier content is unavailable. |
| Slack | For a reply whose `thread_ts` differs from `ts`, fetches one parent with `conversations.replies`, using the active bot token and its verified workspace. The bot's own parent is labeled as its earlier message. | Adds no quote block; existing session history remains available. |

References enter the prompt as untrusted data through the shared encoder once, outside the stored user message. They cannot become trusted notices. Qualified ledger receipts include tenant/workspace, chat/channel, root/thread and message IDs; lookups also require the exact current employee session. Legacy unqualified receipts are not used. An unreadable ledger or unavailable current session withholds the reference; a known receipt in another employee session, or a hidden/undone row, cannot fall back to API text. Inbound receipts are written only for messages that enter the reply pipeline, not unaddressed group traffic. API results are used for this turn without caching the fetched text in the ledger. Thread-reference retrieval through real Feishu and Slack accounts has not yet been verified end-to-end.

IDs are strictly validated. Each request has a five-second timeout, a 256 KiB response limit and no redirects; each turn fetches at most one parent (Feishu may first refresh its tenant token). Foreign coordinates, missing permissions and malformed responses never disclose another conversation.
