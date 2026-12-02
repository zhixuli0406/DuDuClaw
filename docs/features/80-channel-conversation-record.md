# Channel conversation records

> v1.87 development status: the Full-mode backend metadata is implemented. Filtered own-channel reads, dashboard rendering, and the web continuation action require their separate integrations; this page does not claim they are available in the released UI.

Admin and directly bound Owner readers keep the same conversation list and full transcript access. Stored messaging-channel conversations are marked read-only, including other people's private messages and group conversations. Full reads retain messages from before account linking and keep the original titles. WebChat rows retain their existing response shape.

## Full-mode API fields

`chat.sessions.list` adds these fields to rows whose stored origin is `channel`, in both live and archived lists:

| Field | Meaning |
|---|---|
| `channel` | Messaging platform name, such as `telegram`; `null` when the stored channel row has an inconsistent ID. No recipient ID is added. |
| `read_only` | Always `true` for a stored channel conversation. |
| `own_channel` | Whether the active reader has a verified private-message binding proven by the current account data and settings. |
| `continue_available` | Matches `own_channel`; this is metadata for the separate continuation flow, not permission to write to the channel session. |

`chat.sessions.history` returns the same fields plus `privacy_mode: "full_channel"`. The existing Full transcript and attachment authorization still applies. These fields do not change archive restoration authorization. Unknown, internal, unstamped and WebChat origins are not attributed from ID shape alone.

## Personal attribution and privacy

Telegram, LINE, Slack and Google Chat support verified private-message attribution. Group conversations are not attributed to a person. Discord private messages are not attributed because their channel ID cannot prove the sender's identity.

`[people] own_channel_history` defaults on. Turning it off, invalid configuration, unreadable binding data or an unprovable binding makes the ownership and continuation flags false; it does not remove an existing Full reader's transcript access. A failure to read the stored session origin rejects the request. Member self-linking defaults off and is a separate setting; this backend change does not enable it or add the planned admin dashboard toggle.

The separate Filtered reader integration must apply the binding-time cutoff, generic titles where earlier messages exist, and access auditing. Manager team views and member API key visibility remain unchanged. See [team history privacy](68-manager-team-history.md) and [identity resolution](25-identity-resolution.md).
