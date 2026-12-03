import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import {
  buildUserMessageFrame,
  frameBelongsToConversation,
  newClientMessageId,
  historyToMessages,
  isResumeNotFound,
  parseAssignedTask,
  parseChatArtifact,
  sessionIdAfterHello,
  useChatStore,
} from './chat-store';

describe('client message ids', () => {
  it('are plain tokens, unique per send, and travel as msg_id', () => {
    const a = newClientMessageId();
    const b = newClientMessageId();
    expect(a).not.toBe(b);
    expect(a).toMatch(/^[A-Za-z0-9_-]{1,64}$/);
    const frame = buildUserMessageFrame({
      content: '/交辦 @sales 整理',
      sessionId: 'webchat:x',
      agentId: null,
      attachments: [],
      msgId: a,
    });
    expect(frame.msg_id).toBe(a);
  });
});

describe('buildUserMessageFrame (L1 per-agent routing)', () => {
  it('omits the agent key when no partner is selected (byte-compatible)', () => {
    const frame = buildUserMessageFrame({
      content: 'hello',
      sessionId: 'webchat:x',
      agentId: null,
      attachments: [],
    });
    expect(frame).toEqual({
      type: 'user_message',
      content: 'hello',
      session_id: 'webchat:x',
      attachments: [],
    });
    expect('agent' in frame).toBe(false);
  });

  it('includes the agent id when a partner is selected', () => {
    const frame = buildUserMessageFrame({
      content: 'hi',
      sessionId: 'webchat:x',
      agentId: 'sales-bot',
      attachments: [],
    });
    expect(frame.agent).toBe('sales-bot');
    expect(frame.type).toBe('user_message');
  });

  it('includes the conv nonce when set, omits it when null', () => {
    const withConv = buildUserMessageFrame({
      content: 'hi',
      sessionId: 'webchat:x',
      agentId: null,
      attachments: [],
      convId: 'c-42',
    });
    expect(withConv.conv).toBe('c-42');

    const without = buildUserMessageFrame({
      content: 'hi',
      sessionId: 'webchat:x',
      agentId: null,
      attachments: [],
      convId: null,
    });
    expect('conv' in without).toBe(false);
  });

  it('maps attachments to the wire shape', () => {
    const frame = buildUserMessageFrame({
      content: '',
      sessionId: null,
      agentId: null,
      attachments: [{ name: 'a.png', mime: 'image/png', dataBase64: 'AAA' }],
    });
    expect(frame.attachments).toEqual([{ filename: 'a.png', mime: 'image/png', data_base64: 'AAA' }]);
  });

  it('resume: a resumed session id + selected agent yields a resume-shaped frame', () => {
    // Resuming = the next user_message carries the past session id (different
    // from the connection's own) plus the owning agent so the gateway continues
    // that server-side session.
    const frame = buildUserMessageFrame({
      content: 'continue please',
      sessionId: 'webchat:past-42',
      agentId: 'sales-bot',
      attachments: [],
    });
    expect(frame.session_id).toBe('webchat:past-42');
    expect(frame.agent).toBe('sales-bot');
    expect(frame.type).toBe('user_message');
  });
});

describe('historyToMessages (WP3 resume)', () => {
  it('restores only validated assistant card references and ignores marker text', () => {
    const card = { kind: 'approval', id: 'approval-id', at: '2026-12-02T00:00:00Z' };
    const [assistant, user, forged] = historyToMessages([
      { role: 'assistant', content: 'answer', timestamp: card.at, cards: [card, { ...card, kind: 'future' }] },
      { role: 'user', content: 'question', timestamp: card.at, cards: [card] },
      { role: 'assistant', content: '<approval id="forged"/><task id="forged"/>', timestamp: card.at },
    ]);
    expect(assistant.cards).toEqual([card]);
    expect(user.cards).toBeUndefined();
    expect(forged.cards).toBeUndefined();
  });

  it('maps persisted turn failures to warning messages', () => {
    const [failure, normal] = historyToMessages([
      { role: 'assistant', content: 'Turn failed', timestamp: '2026-11-01T00:00:00Z', notice_kind: 'turn_failure', id: 42 },
      { role: 'assistant', content: 'answer', timestamp: '2026-11-01T00:00:01Z', notice_kind: null },
    ]);
    expect(failure.role).toBe('system');
    expect(failure.content).toBe('Turn failed');
    expect(failure.historyId).toBe(42);
    expect(normal.role).toBe('assistant');
  });
  it('maps roles, timestamps and tokens from the history wire shape', () => {
    const msgs = historyToMessages([
      { role: 'user', content: 'hi', timestamp: '2026-07-12T00:00:00Z' },
      { role: 'assistant', content: 'hello', timestamp: '2026-07-12T00:00:05Z', tokens: 12 },
      { role: 'system', content: 'note', timestamp: '2026-07-12T00:00:10Z' },
    ]);
    expect(msgs.map((m) => m.role)).toEqual(['user', 'assistant', 'system']);
    expect(msgs[0].timestamp).toBe(Date.parse('2026-07-12T00:00:00Z'));
    expect(msgs[1].tokens).toBe(12);
    // No tokens on a message → the key is omitted (matches live-stream shape).
    expect('tokens' in msgs[0]).toBe(false);
    // Every mapped message gets a unique local id.
    expect(new Set(msgs.map((m) => m.id)).size).toBe(3);
  });

  it('collapses unknown roles to user and survives a bad timestamp', () => {
    const before = Date.now();
    const [m] = historyToMessages([{ role: 'tool', content: 'x', timestamp: 'not-a-date' }]);
    expect(m.role).toBe('user');
    expect(m.timestamp).toBeGreaterThanOrEqual(before);
  });

  // Task B: the gateway's `chat_history_row_content_and_artifact` (handlers.rs)
  // replays the same O-4 marker strip+map on resume that the live socket path
  // applies, so a resumed conversation reconstructs its confirmation card
  // instead of losing it. These cases mirror that backend contract on the
  // wire-decoding side.
  it('reconstructs a ChatMessage.artifact from a valid history artifact field', () => {
    const [m] = historyToMessages([
      {
        role: 'assistant',
        content: '「重新開機」會變更這台機器的狀態，請先確認：要執行嗎？',
        timestamp: '2026-08-18T00:00:00Z',
        artifact: { type: 'confirm_action', payload: { action: 'restart' } },
      },
    ]);
    expect(m.artifact).toEqual({ type: 'confirm_action', payload: { action: 'restart' } });
  });

  it('omits artifact when the history row carries none', () => {
    const [m] = historyToMessages([
      { role: 'assistant', content: '訂單已出貨', timestamp: '2026-08-18T00:00:00Z' },
    ]);
    expect('artifact' in m).toBe(false);
  });

  it('drops a malformed/unknown artifact via parseChatArtifact instead of rendering garbage', () => {
    const [unknownType, missingPayload, notAnObject] = historyToMessages([
      {
        role: 'assistant',
        content: 'a',
        timestamp: '2026-08-18T00:00:00Z',
        artifact: { type: 'something_new', payload: {} },
      },
      { role: 'assistant', content: 'b', timestamp: '2026-08-18T00:00:00Z', artifact: { type: 'confirm_action' } },
      { role: 'assistant', content: 'c', timestamp: '2026-08-18T00:00:00Z', artifact: 'confirm_action' },
    ]);
    expect('artifact' in unknownType).toBe(false);
    expect('artifact' in missingPayload).toBe(false);
    expect('artifact' in notAnObject).toBe(false);
  });

  it('never attaches an artifact to a non-assistant row, even if the wire carries one', () => {
    // Defence in depth: the backend only ever emits `artifact` on assistant
    // rows, but the frontend guard must not trust that blindly.
    const [m] = historyToMessages([
      {
        role: 'user',
        content: '使用者訊息',
        timestamp: '2026-08-18T00:00:00Z',
        artifact: { type: 'confirm_action', payload: { action: 'restart' } },
      },
    ]);
    expect('artifact' in m).toBe(false);
  });
});

describe('isResumeNotFound (WP3 resume miss)', () => {
  it('matches the gateway resume-miss error, case-insensitively', () => {
    expect(isResumeNotFound('conversation not found')).toBe(true);
    expect(isResumeNotFound('Conversation not found')).toBe(true);
    expect(isResumeNotFound('error: conversation not found for id x')).toBe(true);
  });

  it('does not match unrelated errors or empty input', () => {
    expect(isResumeNotFound('rate limited')).toBe(false);
    expect(isResumeNotFound('')).toBe(false);
    expect(isResumeNotFound(null)).toBe(false);
    expect(isResumeNotFound(undefined)).toBe(false);
  });
});

describe('frameBelongsToConversation (misrouted-reply attribution guard)', () => {
  it('accepts a frame whose conv matches the current conversation', () => {
    expect(frameBelongsToConversation('c-1', 'c-1')).toBe(true);
  });

  it('drops a frame whose conv belongs to a different conversation', () => {
    // The reported bug: conversation A's reply (conv c-1) arriving while the user
    // has opened conversation B (c-2) must NOT render into B.
    expect(frameBelongsToConversation('c-1', 'c-2')).toBe(false);
  });

  it('accepts untagged frames (legacy gateway / connection-level)', () => {
    expect(frameBelongsToConversation(undefined, 'c-2')).toBe(true);
    expect(frameBelongsToConversation(null, 'c-2')).toBe(true);
    expect(frameBelongsToConversation('', 'c-2')).toBe(true);
    expect(frameBelongsToConversation(123, 'c-2')).toBe(true);
  });
});

describe('parseChatArtifact (O-4→O-3 wire validation)', () => {
  it('accepts a well-formed confirm_action payload (the real O-4 producer today)', () => {
    const artifact = parseChatArtifact({ type: 'confirm_action', payload: { action: 'restart' } });
    expect(artifact).toEqual({ type: 'confirm_action', payload: { action: 'restart' } });
  });

  it('accepts every other known artifact type with a minimal object payload', () => {
    for (const type of [
      'device_status',
      'update_status',
      'backup_result',
      'network_info',
      'update_confirm',
      'approval_request',
    ]) {
      expect(parseChatArtifact({ type, payload: {} })).toEqual({ type, payload: {} });
    }
  });

  it('rejects an unknown type without throwing', () => {
    expect(parseChatArtifact({ type: 'something_new', payload: { action: 'restart' } })).toBeUndefined();
  });

  it('rejects a missing/null/non-object payload without throwing', () => {
    expect(parseChatArtifact({ type: 'confirm_action' })).toBeUndefined();
    expect(parseChatArtifact({ type: 'confirm_action', payload: null })).toBeUndefined();
    expect(parseChatArtifact({ type: 'confirm_action', payload: 'restart' })).toBeUndefined();
  });

  it('rejects non-object / primitive / null input without throwing', () => {
    expect(parseChatArtifact(undefined)).toBeUndefined();
    expect(parseChatArtifact(null)).toBeUndefined();
    expect(parseChatArtifact('confirm_action')).toBeUndefined();
    expect(parseChatArtifact(42)).toBeUndefined();
    expect(parseChatArtifact([])).toBeUndefined();
  });

  it('rejects a payload with a non-string type field', () => {
    expect(parseChatArtifact({ type: 123, payload: {} })).toBeUndefined();
  });
});

describe('conversation nonce lifecycle (misrouted-reply fix)', () => {
  it('reset() (New conversation) mints a new conv nonce and does not delete the old', () => {
    useChatStore.setState({
      ownSessionId: 'webchat:conn-own',
      sessionId: 'webchat:conn-own',
      selectedAgentId: null,
      convId: 'c-old',
    });
    useChatStore.getState().reset();
    const st = useChatStore.getState();
    expect(st.convId).not.toBe('c-old');
    expect(st.sessionId).toBe('webchat:conn-own');
    expect(st.messages).toEqual([]);
  });

  it('selectAgent() and resumeSession() each bump the conv nonce', () => {
    useChatStore.setState({
      ownSessionId: 'webchat:conn-own',
      sessionId: 'webchat:conn-own',
      selectedAgentId: null,
      convId: 'c-base',
    });
    useChatStore.getState().selectAgent('sales-bot');
    const afterSelect = useChatStore.getState().convId;
    expect(afterSelect).not.toBe('c-base');

    useChatStore.getState().resumeSession('webchat:past-42', []);
    expect(useChatStore.getState().convId).not.toBe(afterSelect);
  });
});

describe('G1 — leaving a resumed session restores the connection own session', () => {
  // reset() / selectAgent() only mutate store state here (no live socket in the
  // test env). We seed `ownSessionId` directly — it is normally set from the
  // first `session_info` frame over the wire.
  it('reset() after a resume points sessionId back at ownSessionId', () => {
    useChatStore.setState({
      ownSessionId: 'webchat:conn-own',
      sessionId: 'webchat:conn-own',
      selectedAgentId: null,
    });
    useChatStore.getState().resumeSession('webchat:past-42', []);
    expect(useChatStore.getState().sessionId).toBe('webchat:past-42');

    useChatStore.getState().reset();
    expect(useChatStore.getState().sessionId).toBe('webchat:conn-own');
  });

  it('selectAgent() after a resume points sessionId back at ownSessionId', () => {
    useChatStore.setState({
      ownSessionId: 'webchat:conn-own',
      sessionId: 'webchat:conn-own',
      selectedAgentId: null,
    });
    useChatStore.getState().resumeSession('webchat:past-42', []);
    expect(useChatStore.getState().sessionId).toBe('webchat:past-42');

    useChatStore.getState().selectAgent('sales-bot');
    expect(useChatStore.getState().sessionId).toBe('webchat:conn-own');
    expect(useChatStore.getState().selectedAgentId).toBe('sales-bot');
  });
});

// Resuming from the sidebar 對話紀錄 (2026-07-30) happens while the chat socket
// may still be disconnected: the page then mounts, connects, and the server's
// `session_info` hello arrives AFTER the resume. Adopting the hello id there
// would leave the resumed transcript on screen while the next send silently
// opened a brand-new thread — the failure this guard exists to prevent.
describe('sessionIdAfterHello (resume-before-connect guard)', () => {
  it('keeps an explicitly resumed session id when the hello lands afterwards', () => {
    expect(sessionIdAfterHello('webchat:past-42', true, 'webchat:conn-own')).toBe('webchat:past-42');
  });

  it('adopts the connection id for a normal (non-resumed) connect', () => {
    expect(sessionIdAfterHello(null, false, 'webchat:conn-own')).toBe('webchat:conn-own');
    expect(sessionIdAfterHello('webchat:stale', false, 'webchat:conn-own')).toBe('webchat:conn-own');
  });

  it('falls back to the connection id when the flag is set but nothing is resumed', () => {
    expect(sessionIdAfterHello(null, true, 'webchat:conn-own')).toBe('webchat:conn-own');
  });

  it('resumeSession arms the flag; reset and selectAgent disarm it', () => {
    useChatStore.setState({
      ownSessionId: 'webchat:conn-own',
      sessionId: 'webchat:conn-own',
      selectedAgentId: null,
      resumedExplicitly: false,
    });
    useChatStore.getState().resumeSession('webchat:past-42', []);
    expect(useChatStore.getState().resumedExplicitly).toBe(true);

    useChatStore.getState().reset();
    expect(useChatStore.getState().resumedExplicitly).toBe(false);

    useChatStore.getState().resumeSession('webchat:past-42', []);
    useChatStore.getState().selectAgent('sales-bot');
    expect(useChatStore.getState().resumedExplicitly).toBe(false);
  });
});

describe('parseAssignedTask (/交辦 task card)', () => {
  it('keeps a well-formed task and drops anything else', () => {
    expect(parseAssignedTask({ id: 't-1', agent: 'sales-rep' })).toEqual({ id: 't-1', agent: 'sales-rep' });
    expect(parseAssignedTask(null)).toBeUndefined();
    expect(parseAssignedTask({ id: '', agent: 'x' })).toBeUndefined();
    expect(parseAssignedTask({ id: 't', agent: 3 })).toBeUndefined();
    expect(parseAssignedTask('t-1')).toBeUndefined();
  });
});

describe('history process restoration', () => {
  it('uses the reconciliation parser for assistant rows only', () => {
    const process = { version: 1, agent: 'sales', truncated: false, items: [
      { seq: 2, kind: 'narration', id: 'n0', started_ts: 10, text: 'Inspecting', withheld: false },
      { seq: 1, kind: 'todo', id: 'todo', started_ts: 5, text: 'Tasks' },
      { seq: 3, kind: 'future', id: 'x', started_ts: 10 },
    ] };
    const rows = historyToMessages([
      { role: 'assistant', content: 'done', timestamp: '', process },
      { role: 'user', content: 'question', timestamp: '', process },
      { role: 'assistant', content: 'old', timestamp: '', process: { version: 99, items: [] } },
      { role: 'assistant', content: 'bad', timestamp: '', process: null },
    ]);
    expect(rows[0].process?.items.map(i => i.kind)).toEqual(['todo', 'narration']);
    expect(rows[0].process?.agent).toBe('sales');
    expect(rows.slice(1).every(m => m.process === undefined)).toBe(true);
  });
});

class TimelineSocket {
  static OPEN = 1;
  static last: TimelineSocket;
  readyState = 1;
  onopen: (() => void) | null = null;
  onmessage: ((event: { data: string }) => void) | null = null;
  onclose: (() => void) | null = null;
  onerror: (() => void) | null = null;
  constructor() { TimelineSocket.last = this; }
  send() {}
  close() {}
}

describe('live process timeline dispatch', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.stubGlobal('WebSocket', TimelineSocket);
    useChatStore.getState().disconnect();
    useChatStore.getState().reset();
    // reset preserves the partner selection; earlier lifecycle tests select sales-bot.
    useChatStore.setState({ selectedAgentId: null });
    useChatStore.getState().connect();
  });
  afterEach(() => {
    useChatStore.getState().disconnect();
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });
  const deliver = (frame: Record<string, unknown>) => TimelineSocket.last.onmessage?.({ data: JSON.stringify({
    conv: useChatStore.getState().convId, ...frame,
  }) });

  it('keeps interleaved @ turns isolated and replaces the completed turn with process', () => {
    expect(useChatStore.getState().send('@sales first')).toBe(true);
    const a = useChatStore.getState().activeMessageId!;
    expect(useChatStore.getState().send('@support second')).toBe(true);
    const b = useChatStore.getState().messages.findLast(m => m.role === 'user')!.turnId!;
    deliver({ type: 'narration', msg_id: a, seq: 1, id: 'n0', ts: 10, text: 'A', withheld: false });
    deliver({ type: 'narration', msg_id: b, seq: 1, id: 'n0', ts: 11, text: 'B', withheld: false });
    expect(useChatStore.getState().timeline.items[0].text).toBe('B');
    const process = { version: 1, agent: 'sales', truncated: false, items: [
      { seq: 2, kind: 'todo', id: 'todo', started_ts: 12, text: 'A complete' },
    ] };
    deliver({ type: 'assistant_done', msg_id: a, content: 'answer A', tokens_used: 1, process });
    const state = useChatStore.getState();
    expect(state.messages.find(m => m.role === 'assistant' && m.turnId === a)?.process).toEqual(process);
    expect(state.activeMessageId).toBe(b);
    expect(state.timeline.items.map(i => i.text)).toEqual(['B']);
    deliver({ type: 'assistant_done', msg_id: b, content: 'answer B', tokens_used: 1 });
    expect(useChatStore.getState().messages.find(m => m.role === 'assistant' && m.turnId === b)?.process?.items[0].text).toBe('B');
    expect(useChatStore.getState().timeline.items).toEqual([]);
  });

  it('dispatches step, thinking and todo and ignores other conversation narration', () => {
    expect(useChatStore.getState().send('hello')).toBe(true);
    deliver({ type: 'narration', conv: 'other', seq: 1, id: 'n0', ts: 10, text: 'other', withheld: false });
    deliver({ type: 'step', seq: 2, phase: 'start', tool: 'Read', depth: 0, ts: 20 });
    deliver({ type: 'thinking', seq: 3, phase: 'update', block: 't0', kind: 'summary', text: 'thinking' });
    deliver({ type: 'progress', kind: 'todo', content: 'Tasks' });
    expect(useChatStore.getState().timeline.items.map(i => i.kind)).toEqual(['step', 'thinking', 'todo']);
    deliver({ type: 'assistant_done', content: 'answer', tokens_used: 1, process: { version: 1, items: [] } });
    expect(useChatStore.getState().messages.findLast(m => m.role === 'assistant')?.process?.items).toEqual([]);
    deliver({ type: 'narration', seq: 5, id: 'late', ts: 50, text: 'late', withheld: false });
    expect(useChatStore.getState().timeline.items).toEqual([]);
  });
});
