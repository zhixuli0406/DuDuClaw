import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { parseCardRef, parseCardRefs, shouldRenderFrame } from './chat-frames';
import { useChatStore } from './chat-store';

const card = { kind: 'approval', id: 'approval-1', at: '2026-12-02T08:00:00Z' } as const;

describe('parseCardRef', () => {
  it.each(['approval', 'task'])('accepts %s references without retaining card content', kind => {
    expect(parseCardRef({ ...card, kind, content: 'private', status: 'approved', payload: {} }))
      .toEqual({ ...card, kind });
  });
  it.each([
    null, undefined, [], 'approval-1', 1,
    {}, { id: card.id, at: card.at }, { kind: card.kind, at: card.at },
    { kind: card.kind, id: card.id },
    { ...card, kind: 'unknown' }, { ...card, kind: 'Approval' },
    { ...card, id: '' }, { ...card, id: ' ' }, { ...card, id: 1 },
    { ...card, id: 'x'.repeat(129) },
    { ...card, at: null }, { ...card, at: 'yesterday' },
    { ...card, at: '2026-12-02' }, { ...card, at: '2026-12-02T08:00:00' },
    { ...card, at: '2026-99-02T08:00:00Z' },
  ])('drops malformed reference %j', raw => {
    expect(parseCardRef(raw)).toBeUndefined();
  });
  it('accepts the ID limit and RFC3339 offsets/fractions', () => {
    const raw = { ...card, id: 'x'.repeat(128), at: '2026-12-02T16:00:00.123+08:00' };
    expect(parseCardRef(raw)).toEqual(raw);
  });
  it('reads optional lists, dropping unknown entries independently', () => {
    expect(parseCardRefs(undefined)).toEqual([]);
    expect(parseCardRefs({ card })).toEqual([]);
    expect(parseCardRefs([null, { ...card, kind: 'future' }, card])).toEqual([card]);
  });
  it('attributes card frames to their conversation', () => {
    expect(shouldRenderFrame('card', 'other', 'current')).toBe(false);
    expect(shouldRenderFrame('card', 'current', 'current')).toBe(true);
  });
});

class Socket {
  static OPEN = 1;
  static last: Socket;
  readyState = 1;
  onmessage: ((e: { data: string }) => void) | null = null;
  constructor() { Socket.last = this; }
  send() {}
  close() {}
}
const deliver = (frame: Record<string, unknown>) => Socket.last.onmessage?.({ data: JSON.stringify(frame) });
const reply = () => useChatStore.getState().messages.at(-1);
const conv = () => useChatStore.getState().convId;

describe('card wire frames in the chat store', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.stubGlobal('WebSocket', Socket);
    useChatStore.getState().disconnect();
    useChatStore.getState().connect();
    useChatStore.setState({ messages: [], isStreaming: false, activeMessageId: null });
    useChatStore.getState().send('prepare a draft');
  });
  afterEach(() => {
    useChatStore.getState().disconnect();
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });
  it('preserves live cards through chunks and a legacy completion with no cards', () => {
    deliver({ type: 'card', conv: conv(), card });
    expect(reply()).toMatchObject({ role: 'assistant', content: '', cards: [card] });
    deliver({ type: 'assistant_chunk', conv: conv(), content: 'Draft' });
    deliver({ type: 'assistant_done', conv: conv(), content: 'Done', tokens_used: 1 });
    expect(reply()).toMatchObject({ content: 'Done', cards: [card] });
  });
  it('deduplicates repeated live and final references by kind and ID', () => {
    deliver({ type: 'card', conv: conv(), card });
    deliver({ type: 'card', conv: conv(), card });
    const task = { ...card, kind: 'task' };
    deliver({ type: 'assistant_done', conv: conv(), content: 'Done', tokens_used: 1,
      cards: [card, task, { ...card, kind: 'future' }] });
    expect(reply()?.cards).toEqual([card, task]);
  });
  it('reads final references and retains the legacy task in the same frame', () => {
    const task = { id: 'task-1', agent: 'finance' };
    deliver({ type: 'assistant_done', conv: conv(), content: 'Done', tokens_used: 1,
      cards: [card], task });
    expect(reply()).toMatchObject({ cards: [card], task });
  });
  it('keeps legacy task-only replies working', () => {
    const task = { id: 'task-1', agent: 'finance' };
    deliver({ type: 'assistant_done', content: 'Done', tokens_used: 1, task });
    expect(reply()?.task).toEqual(task);
    expect(reply()?.cards).toBeUndefined();
  });
  it('drops invalid, unattributed, other-conversation and completed-turn live cards', () => {
    deliver({ type: 'card', conv: 'other', card });
    deliver({ type: 'card', card });
    deliver({ type: 'card', conv: conv(), card: { ...card, kind: 'future' } });
    deliver({ type: 'card', conv: conv(), card: { ...card, id: 'x'.repeat(129) } });
    deliver({ type: 'assistant_done', conv: conv(), content: 'Done', tokens_used: 1 });
    deliver({ type: 'card', conv: conv(), card });
    expect(useChatStore.getState().messages.every(message => !message.cards)).toBe(true);
  });
  it('does not read references from model text or another conversation completion', () => {
    deliver({ type: 'assistant_done', conv: 'other', content: 'Done', tokens_used: 1, cards: [card] });
    const content = `<approval>${JSON.stringify(card)}</approval>`;
    deliver({ type: 'assistant_done', conv: conv(), content, tokens_used: 1 });
    expect(reply()?.content).toBe(content);
    expect(reply()?.cards).toBeUndefined();
  });
});

it('attributes answer stream resets to their conversation, including legacy untagged frames', () => {
  expect(shouldRenderFrame('assistant_stream_reset', 'other', 'current')).toBe(false);
  expect(shouldRenderFrame('assistant_stream_reset', 'current', 'current')).toBe(true);
  expect(shouldRenderFrame('assistant_stream_reset', undefined, 'current')).toBe(true);
});
