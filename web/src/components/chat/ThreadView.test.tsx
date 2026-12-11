import { act, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { useConversationsStore } from '@/stores/conversations-store';
import { useAgentsStore } from '@/stores/agents-store';
import type { ThreadHistory } from '@/lib/api';
import { ContinuedConversation } from './ContinuedConversation';
import { ThreadView, ThreadViewState } from './ThreadView';
import { ContinueConversationDialog } from './ContinueConversationDialog';
const originalActions = { loadThread: useConversationsStore.getState().loadThread, continueOnWeb: useConversationsStore.getState().continueOnWeb };
const at = '2026-12-09T09:00:00Z';
const history: ThreadHistory = {
  thread_id: 'thread-1', agent_id: 'sales', session_id: 'webchat:anchor',
  surfaces: [{ channel: 'telegram', history_from: at }, { channel: 'line', history_from: at }], next_before: null,
  messages: [
    { id: 1, role: 'user', content: 'Telegram question', timestamp: at, surface: 'telegram', read_only: true, history_from: at, tokens: 0 },
    { id: 2, role: 'assistant', content: 'Web answer', timestamp: '2026-12-09T09:01:00Z', surface: 'webchat', read_only: false, history_from: at, tokens: 0 },
    { id: 3, role: 'assistant', content: 'LINE answer', timestamp: '2026-12-09T09:02:00Z', surface: 'line', read_only: true, history_from: at, tokens: 0 },
  ],
};
beforeEach(() => {
  vi.restoreAllMocks();
  useConversationsStore.setState({ ...originalActions, threadHistory: history, activeThreadId: 'thread-1', threadStatus: 'ready', threadLoadingMore: false, continuing: false, continueError: false });
  useAgentsStore.setState({ agents: [{ name: 'sales', display_name: 'An' }] as never });
});
const renderWeb = vi.fn(rows => rows.map((row: { id: string; content: string }) => <p key={row.id}>{row.content}</p>));
describe('ThreadView', () => {
  it('mixes channels chronologically and sends only web rows to interactive rendering', () => {
    renderWeb.mockClear();
    renderWithProviders(<ThreadView messages={[]} renderWeb={renderWeb} />);
    expect(screen.getByRole('log')).toHaveTextContent(/Telegram question.*Web answer.*LINE answer/);
    expect(screen.getAllByText('Read only')).toHaveLength(2);
    expect(screen.getByText('From Telegram')).toBeInTheDocument();
    expect(screen.getByText('From LINE')).toBeInTheDocument();
    expect(renderWeb.mock.calls.flatMap(([rows]) => rows).map(row => row.content)).toEqual(['Web answer']);
    expect(screen.queryByRole('button', { name: /edit|hide/i })).not.toBeInTheDocument();
  });
  it('shows the active web reply once when local state already contains it', () => {
    renderWithProviders(<ThreadView messages={[{ id: 'local', historyId: 2, role: 'assistant', content: 'Web answer', timestamp: Date.parse('2026-12-09T09:01:00Z') }]} renderWeb={renderWeb} />);
    expect(screen.getAllByText('Web answer')).toHaveLength(1);
  });
  it('announces new channel messages without moving keyboard focus', async () => {
    renderWithProviders(<><button>Keep focus</button><ThreadView messages={[]} renderWeb={renderWeb} /></>);
    screen.getByRole('button', { name: 'Keep focus' }).focus();
    act(() => useConversationsStore.setState({ threadHistory: { ...history, messages: [...history.messages, { ...history.messages[0], id: 4, timestamp: '2026-12-09T09:03:00Z', content: 'New Telegram message' }] } }));
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('1 new messages from Telegram'));
    expect(screen.getByRole('button', { name: 'Keep focus' })).toHaveFocus();
  });
  it('offers keyboard-accessible older messages and retry on errors', async () => {
    const user = userEvent.setup();
    const load = vi.spyOn(useConversationsStore.getState(), 'loadThread').mockResolvedValue();
    useConversationsStore.setState({ threadHistory: { ...history, next_before: '1' } });
    const view = renderWithProviders(<ThreadView messages={[]} renderWeb={renderWeb} />);
    await user.click(screen.getByRole('button', { name: 'Load earlier messages' }));
    expect(load).toHaveBeenCalledWith('thread-1', true);
    view.unmount();
    useConversationsStore.setState({ threadStatus: 'error', threadIssue: 'disabled' });
    renderWithProviders(<ThreadViewState threadId="thread-1" />);
    expect(screen.getByRole('alert')).toHaveTextContent('This feature is currently unavailable');
    await user.click(screen.getByRole('button', { name: /retry/i }));
    expect(load).toHaveBeenCalledWith('thread-1');
  });
  it('explains an empty thread', () => {
    useConversationsStore.setState({ threadHistory: { ...history, messages: [] } });
    renderWithProviders(<ThreadView messages={[]} renderWeb={renderWeb} />);
    expect(screen.getByRole('log')).toHaveTextContent('No messages yet');
  });
});
describe('ThreadView continue dialog', () => {
  it('defaults to summary and requires an explicit choice after summary failure', async () => {
    const user = userEvent.setup();
    const request = vi.spyOn(useConversationsStore.getState(), 'continueOnWeb').mockResolvedValue(false);
    renderWithProviders(<ContinueConversationDialog open onOpenChange={vi.fn()} />);
    expect(screen.getByRole('radio', { name: /Key points/ })).toBeChecked();
    expect(screen.getByRole('radio', { name: /Full transcript/ })).not.toBeChecked();
    await user.click(screen.getByRole('button', { name: 'Start' }));
    expect(request).toHaveBeenCalledExactlyOnceWith('summary');
    expect(screen.getByRole('alert')).toHaveTextContent('The summary could not be generated');
    await user.click(screen.getByRole('button', { name: 'Use full transcript' }));
    expect(request).toHaveBeenLastCalledWith('transcript');
  });
  it('allows choosing the transcript and closes on success', async () => {
    const user = userEvent.setup();
    const close = vi.fn();
    const request = vi.spyOn(useConversationsStore.getState(), 'continueOnWeb').mockResolvedValue(true);
    renderWithProviders(<ContinueConversationDialog open onOpenChange={close} />);
    await user.click(screen.getByRole('radio', { name: /Full transcript/ }));
    await user.click(screen.getByRole('button', { name: 'Start' }));
    expect(request).toHaveBeenCalledExactlyOnceWith('transcript');
    expect(close).toHaveBeenCalledWith(false);
  });
  it('closes with Escape', async () => {
    const user = userEvent.setup();
    const close = vi.fn();
    renderWithProviders(<ContinueConversationDialog open onOpenChange={close} />);
    await user.keyboard('{Escape}');
    expect(close).toHaveBeenCalledWith(false);
  });
});

it('ThreadView copied summary displays inert text without the summary envelope', async () => {
  const user = userEvent.setup();
  useConversationsStore.setState({ continuedFrom: null });
  renderWithProviders(<ContinuedConversation content={'<continued_context channel="telegram" from="a" to="b" kind="summary">\n&lt;script&gt;summary&lt;/script&gt;\n</continued_context>'} />);
  await user.click(screen.getByRole('button', { name: 'Continued from Telegram' }));
  expect(screen.getByRole('region')).toHaveTextContent('<script>summary</script>');
  expect(screen.getByRole('region')).not.toHaveTextContent('continued_context');
});
