import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useChatStore } from './chat-store';

class Socket {
  static OPEN = 1;
  static last: Socket;
  readyState = 1;
  sent: string[] = [];
  onmessage: ((event: { data: string }) => void) | null = null;
  constructor() { Socket.last = this; }
  send(frame: string) { this.sent.push(frame); }
  close() {}
}
const deliver = (frame: Record<string, unknown>) => Socket.last.onmessage?.({ data: JSON.stringify({ conv: useChatStore.getState().convId, ...frame }) });
const chunk = (content: string, block = 0, epoch = 0, seq?: number) => deliver({ type: 'assistant_chunk', content, block, epoch, seq });
const reply = () => useChatStore.getState().messages.findLast(message => message.role === 'assistant');

beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal('WebSocket', Socket);
  useChatStore.getState().disconnect();
  useChatStore.getState().reset();
  useChatStore.getState().connect();
  useChatStore.getState().send('hello');
});
afterEach(() => {
  useChatStore.getState().disconnect();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe('answer stream frames shared by dashboard and operator console', () => {
  it('appends legacy chunks and replaces them with the final answer', () => {
    deliver({ type: 'assistant_chunk', content: 'old ' });
    deliver({ type: 'assistant_chunk', content: 'format' });
    expect(reply()?.content).toBe('old format');
    deliver({ type: 'assistant_done', content: 'final', tokens_used: 1 });
    expect(reply()?.content).toBe('final');
    expect(reply()?.answerStream).toBeUndefined();
  });
  it('moves a prior block into the working process and starts a fresh answer', () => {
    chunk('checking', 0, 0, 1);
    chunk('answer', 1, 0, 3);
    expect(reply()?.content).toBe('answer');
    expect(useChatStore.getState().timeline.items).toEqual([expect.objectContaining({ kind: 'narration', text: 'checking' })]);
    deliver({ type: 'narration', id: 'real', text: 'checking', withheld: false, ts: 100, seq: 2 });
    expect(useChatStore.getState().timeline.items).toHaveLength(1);
    expect(useChatStore.getState().timeline.items[0].id).toBe('real');
  });
  it('does not duplicate an already received narration', () => {
    chunk('checking', 0, 0, 1);
    deliver({ type: 'narration', id: 'real', text: 'checking', withheld: false, ts: 100, seq: 2 });
    chunk('answer', 1, 0, 3);
    expect(useChatStore.getState().timeline.items).toHaveLength(1);
  });
  it('drops prior-epoch text without moving it into the process and ignores stale frames', () => {
    chunk('old', 0, 0, 1);
    chunk('new', 0, 1, 2);
    chunk('stale', 1, 0, 3);
    chunk('duplicate', 0, 1, 2);
    expect(reply()?.content).toBe('new');
    expect(useChatStore.getState().timeline.items).toHaveLength(0);
  });
  it.each(['fallback', 'withheld', 'overflow', 'failed'])('clears partial text on %s reset and waits for completion', reason => {
    chunk('partial');
    deliver({ type: 'assistant_stream_reset', reason });
    expect(reply()?.content).toBe('');
    expect(useChatStore.getState()).toMatchObject({ phase: 'thinking', isStreaming: true });
    chunk('late');
    expect(reply()?.content).toBe('');
    deliver({ type: 'assistant_done', content: 'final', tokens_used: 1 });
    expect(reply()?.content).toBe('final');
  });
  it('clears partial text on error even without a preceding reset', () => {
    chunk('partial');
    deliver({ type: 'error', message: 'failed' });
    expect(reply()?.content).toBe('');
    expect(useChatStore.getState().messages.at(-1)?.content).toBe('failed');
    expect(useChatStore.getState().isStreaming).toBe(false);
    chunk('late');
    expect(reply()?.content).toBe('');
  });
  it('retains a reset before the first chunk so delayed chunks stay hidden', () => {
    deliver({ type: 'assistant_stream_reset', reason: 'withheld' });
    chunk('late');
    expect(reply()?.content).toBe('');
  });
  it('does not clear the open reply for another conversation reset', () => {
    chunk('mine');
    deliver({ type: 'assistant_stream_reset', conv: 'other' });
    expect(reply()?.content).toBe('mine');
  });
  it('keeps concurrent turns and their resets independent', () => {
    const first = useChatStore.getState().activeMessageId;
    chunk('first');
    useChatStore.getState().send('second');
    const second = useChatStore.getState().messages.findLast(message => message.role === 'user')?.turnId;
    deliver({ type: 'assistant_chunk', msg_id: second, content: 'second', block: 0, epoch: 0 });
    deliver({ type: 'assistant_stream_reset', msg_id: first });
    expect(useChatStore.getState().messages.find(message => message.role === 'assistant' && message.turnId === second)?.content).toBe('second');
  });
});
