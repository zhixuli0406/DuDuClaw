import { beforeEach, describe, expect, it, vi } from 'vitest';
import { mockWsClient } from '@/test/mocks';
import { api, type ThreadHistory } from '@/lib/api';
import { useAuthStore } from './auth-store';
import { useSystemStore } from './system-store';
import { useChatStore } from './chat-store';
import { useConversationsStore } from './conversations-store';
vi.mock('@/lib/knowledge-citations', () => ({ fetchSessionCitations: vi.fn().mockResolvedValue([]) }));
const onThreadUpdated = mockWsClient.subscribe.mock.calls.find(([event]) => event === 'thread.updated')?.[1] as (payload: unknown) => void;
const at = '2026-12-09T00:00:00Z';
const history: ThreadHistory = {
  thread_id: 'thread-1', agent_id: 'sales', session_id: 'webchat:anchor', surfaces: [{ channel: 'telegram', history_from: at }], next_before: null,
  messages: [{ id: 10, role: 'user', content: 'External private message', timestamp: at, tokens: 0, surface: 'telegram', read_only: true, history_from: at }],
};
beforeEach(() => {
  vi.restoreAllMocks();
  useAuthStore.setState({ user: { id: 'me', role: 'admin', status: 'active' } as never, bindings: [] });
  useSystemStore.setState({ status: { edition_profile: 'enterprise' } as never });
  useChatStore.setState({ selectedAgentId: 'sales', sessionId: null, messages: [] });
  useConversationsStore.getState().leaveThread();
  mockWsClient.call.mockImplementation(async (method: string) => {
    if (method === 'chat.threads.open') return history;
    if (method === 'chat.threads.history') return history;
    if (method === 'chat.threads.list') return [{ ...history, last_active: at }];
    if (method === 'chat.sessions.history') return { session_id: history.session_id, agent_id: 'sales', channel: 'webchat', messages: [] };
    return { sessions: [] };
  });
});
describe('member thread store', () => {
  it('resumes only the web anchor and keeps foreign content outside interactive state', async () => {
    expect(await useConversationsStore.getState().openThread('sales')).toBe(true);
    expect(useChatStore.getState().sessionId).toBe('webchat:anchor');
    expect(useChatStore.getState().messages).toEqual([]);
    expect(useConversationsStore.getState().threadHistory?.messages[0].content).toBe('External private message');
  });
  it('loads a thread URL and uses the server-confirmed anchor', async () => {
    await useConversationsStore.getState().loadThread('thread-1');
    expect(useChatStore.getState().sessionId).toBe('webchat:anchor');
    expect(useConversationsStore.getState().threadStatus).toBe('ready');
  });
  it('discards delayed history after changing accounts', async () => {
    let resolve!: (value: ThreadHistory) => void;
    vi.spyOn(api.chatThreads, 'history').mockImplementation(() => new Promise(r => { resolve = r; }));
    const pending = useConversationsStore.getState().loadThread('thread-1');
    useAuthStore.setState({ user: { id: 'other', role: 'admin' } as never });
    resolve(history);
    await pending;
    expect(useConversationsStore.getState().threadHistory).toBeNull();
    expect(useConversationsStore.getState().threads).toEqual([]);
  });
  it('discards delayed open after starting a new conversation', async () => {
    let resolve!: (value: typeof history) => void;
    vi.spyOn(api.chatThreads, 'open').mockImplementation(() => new Promise(r => { resolve = r; }));
    const pending = useConversationsStore.getState().openThread('sales');
    useConversationsStore.getState().startNew();
    resolve(history);
    expect(await pending).toBe(false);
    expect(useConversationsStore.getState().activeThreadId).toBeNull();
  });
  it('clears external content after revalidation fails and identifies disabled threads', async () => {
    await useConversationsStore.getState().openThread('sales');
    vi.spyOn(api.chatThreads, 'history').mockRejectedValue(new Error('member threads disabled'));
    await useConversationsStore.getState().loadThread('thread-1');
    expect(useConversationsStore.getState().threadHistory).toBeNull();
    expect(useConversationsStore.getState().threadIssue).toBe('disabled');
  });
  it('loads earlier rows with the opaque cursor and removes duplicate IDs', async () => {
    await useConversationsStore.getState().openThread('sales');
    useConversationsStore.setState({ threadHistory: { ...history, next_before: '10' } });
    const request = vi.spyOn(api.chatThreads, 'history').mockResolvedValue({ ...history, messages: [{ ...history.messages[0], id: 9 }, history.messages[0]] });
    await useConversationsStore.getState().loadThread('thread-1', true);
    expect(request).toHaveBeenCalledWith('thread-1', '10');
    expect(useConversationsStore.getState().threadHistory?.messages.map(row => row.id)).toEqual([9, 10]);
  });
  it('hides entries when disabled or in the personal edition', async () => {
    await useConversationsStore.getState().fetchThreads();
    expect(useConversationsStore.getState().threadsAvailable).toBe(true);
    vi.spyOn(api.chatThreads, 'list').mockRejectedValue(new Error('member threads disabled'));
    await useConversationsStore.getState().fetchThreads();
    expect(useConversationsStore.getState().threadsAvailable).toBe(false);
    useSystemStore.setState({ status: { edition_profile: 'personal' } as never });
    await useConversationsStore.getState().fetchThreads();
    expect(useConversationsStore.getState().threads).toEqual([]);
  });
  it('reports summary failure without sending a transcript continuation', async () => {
    useConversationsStore.setState({ readOnlyView: { session_id: 'view:own', agent_id: 'sales', own_channel: true, privacy_mode: 'own_channel', continue_available: true, messages: [] } });
    const request = vi.spyOn(api.chatSessions, 'continue').mockRejectedValue(new Error('summary unavailable'));
    expect(await useConversationsStore.getState().continueOnWeb('summary')).toBe(false);
    expect(request).toHaveBeenCalledExactlyOnceWith('view:own', 'summary');
    expect(useConversationsStore.getState().continueError).toBe(true);
  });
});

it('refreshes the active thread when an owner-addressed update arrives', async () => {
  await useConversationsStore.getState().openThread('sales');
  const read = vi.spyOn(api.chatThreads, 'history').mockResolvedValue(history);
  onThreadUpdated({ thread_id: 'thread-1' });
  expect(read).toHaveBeenCalledWith('thread-1', undefined);
});

it('ignores a continuation response after canceling the dialog', async () => {
  let resolve!: (value: { session_id: string; agent_id: string; continued_from: { session_id: string; channel: string } }) => void;
  useConversationsStore.setState({ readOnlyView: { session_id: 'view:own', agent_id: 'sales', own_channel: true, privacy_mode: 'own_channel', continue_available: true, messages: [] } });
  vi.spyOn(api.chatSessions, 'continue').mockImplementation(() => new Promise(r => { resolve = r; }));
  const pending = useConversationsStore.getState().continueOnWeb('summary');
  useConversationsStore.getState().cancelContinue();
  resolve({ session_id: 'webchat:new', agent_id: 'sales', continued_from: { session_id: 'view:own', channel: 'telegram' } });
  expect(await pending).toBe(false);
  expect(useConversationsStore.getState().readOnlyView?.session_id).toBe('view:own');
  expect(useChatStore.getState().sessionId).not.toBe('webchat:new');
});
