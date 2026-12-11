# AI replies that appear as they are written

> New in v1.88.0 · [繁體中文](zh-TW/85-answer-streaming.md) · [日本語](ja-JP/85-answer-streaming.md)

Until now a reply appeared only after the AI employee had finished writing all of it. From v1.88.0, web conversations and the Console show the parts that are already written while the AI keeps going. When the AI finishes, the preview is replaced with the final reply.

## Where you see it

- Signed-in web conversations: the workbench and the AI assistant window, whether you sign in with a dashboard account or connect with a member's personal API key (for example, a chat window embedded in Odoo).
- The **Console** page (administrators).

These places keep the old behaviour and receive the reply in one piece when it is finished:

- messaging apps (LINE, Telegram, Slack, Google Chat and the rest);
- visitors of the website chat widget;
- visitors of Odoo website live chat.

## What appears on screen

- Written text shows up in the reply area with **Writing…** under it. The text updates roughly every 0.4 seconds, or when a sentence or paragraph is finished.
- Personal data codes stay masked in the preview. The original values appear only in the final reply.
- When the AI finishes, the whole preview is replaced with the final reply. The final reply can differ slightly from the preview: masked data is restored, footers or notices may be added, and wording may be normalised. The final version is the one that counts.
- The preview is temporary. It is not saved in the conversation history.

## The work process area

When the AI stops to look something up or take an action, the text it wrote before that step is shown first. Once the step starts, that text moves into **Work process** above the reply, and the reply area continues with what the AI writes next. Work process also lists the steps, the to-do list and, if your thinking display settings allow it, the thinking summary. You can expand or collapse it.

Turning thinking display off does not turn off reply streaming. The two settings are separate.

## Which AI engines stream

| Engine | How text appears |
|---|---|
| Claude | Word by word |
| Codex | One complete message at a time |
| Grok | Piece by piece, only in normal (non-protected) execution. Implemented according to Grok's official output format; not yet tested with a live account |
| OpenAI-compatible services and API-key providers | Word by word |
| Kimi, OpenCode | One complete message at a time |
| Qwen, GitHub Copilot, Kiro, Cursor, Mistral Vibe, local models | Final reply only |

Some paid API fallback paths also show only the final reply.

**Grok.** Streaming follows the format described in Grok's official source and has not been tried against a real Grok account. Messages that do not match the expected format are skipped and never shown. If a Grok reply finishes without any recognisable text or end message and nothing has been shown yet, that reply fails with a message asking you to send it again, and from then on Grok replies use plain output without streaming until the gateway restarts. Malformed output, an error message from Grok, or a missing end message or session id fails that attempt and clears the preview: the fallback service takes over, or an error is shown.

**Native Linux protected mode.** Codex, OpenAI-compatible services and the other CLI engines show only the final reply. Grok does not run in protected mode; the reply is refused. Employee isolation with spawnd is not yet available as a complete installation. On hosts that use it, Claude employee runs need a signed launch policy that allows answer streaming. A host whose signed policy has not been updated refuses Claude employee runs before they start; there is no fallback to showing only the final reply. v1.88.0 does not ship that updated policy, so Claude employees cannot run on these hosts until a complete signed generation with the updated policy is installed (see [Linux protected service](../guides/linux-protected-service.md#claude-answer-streaming-and-signed-policy-upgrades)). The single-binary protected install does not install spawnd and is not affected. Streaming in protected mode has not been verified on a real host.

## Turning it on or off

**For the whole company.** Administrators open **Settings → General** and use **Stream replies in web conversations**. It is on by default. A change applies from the next reply; no restart is needed. If the setting cannot be read, the page shows **Settings could not be loaded. Replies will not stream for now.** and replies do not stream.

**For one AI employee.** Open the employee's edit page, go to **Brain & engine** and set **Stream replies** to **Follow company setting** or **Off**. This can only turn streaming off; it cannot enable streaming when the company setting is off. When the company has turned it off, the page says **Reply streaming is currently turned off for the company.** The employee's Owner can change this setting; it does not need an administrator.

## When the AI switches to a fallback

A reply can move to another engine, account or model when the first one fails, or to another AI employee when the conversation is handed over.

- If nothing has been shown yet, the new attempt streams from the beginning.
- If part of the reply was already on screen, that text is cleared and streaming stops for the rest of this reply. The final reply appears in full when the fallback finishes.

If the reply fails, the preview is cleared and the error is shown.

## When safety rules block a part

Each part is masked and checked before it is shown, the same way the final reply is, including secrets that only appear when several parts are joined. If a part is blocked or a check cannot run, streaming stops for this reply, the shown text is cleared, and you wait for the final reply.

## Limits

- At most 24,000 characters per reply are streamed. After that the preview stops updating until the final reply arrives.
- Replies do not stream when the company setting, the employee's settings or the employee's behaviour contract (`CONTRACT.toml`) cannot be read, or when the redaction display settings do not allow in-progress text.
- Messaging apps, website widget visitors and Odoo live chat visitors do not stream.
- Grok streaming is implemented according to the official format and has not been tested on a live account.
- After one unrecognised Grok output, Grok streaming stays off until the gateway restarts.
- Protected mode streaming for Claude depends on the publisher's updated signed policy and has not been verified on a real host.

## For administrators: settings and protocol

| Key | Where | Default | When unreadable or invalid |
|---|---|---|---|
| `[webchat] stream_reply` | `config.toml` | `true` (also when the key is missing) | `false` |
| `[model] stream_reply` | employee `agent.toml` | not set = follow the company setting | off |

- Both values are read again for every reply. `[model] stream_reply = false` opts the employee out; `true` or not set follows the company setting. Only booleans are accepted when saving.
- On `/ws/chat`, `assistant_chunk` gains the optional fields `conv`, `seq`, `block` and `epoch`. A new `block` means the AI used a tool after the previous text; a new `epoch` is a new attempt after a fallback that had not shown anything yet.
- A new frame, `assistant_stream_reset`, carries `reason`: `fallback`, `withheld`, `overflow` or `failed`. Clients should drop the streamed text when they receive this frame or an `error`. `assistant_done` still replaces the preview with the final reply.
- Clients that only append `content` keep working. After a fallback reset they may still show the earlier text until `assistant_done` arrives.
- Audit events: `answer_stream_withheld` (rule names and the number of characters already shown, no content) and `answer_stream_reset` (reason and attempt number, written for fallbacks).
- See also: [Thinking display](64-thinking-display.md) and the [Dashboard settings map](../guides/dashboard-settings.md#reply-streaming-v1880).
