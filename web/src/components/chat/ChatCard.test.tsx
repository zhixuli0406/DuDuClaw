import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, screen } from '@testing-library/react';
import '@/test/mocks';
import { mockWsClient } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { useAuthStore } from '@/stores/auth-store';
import { useSystemStore } from '@/stores/system-store';
import { ChatCard, ChatCards } from './ChatCard';
import { MessageBubble } from './MessageBubble';
import { cardReadDenied } from './chat-card-state';
import { TaskInsights } from './TaskInsights';

const id = 'approval-1';
const owner = (extra = {}) => ({ id, agent_id: 'Mei', summary: 'Send quotation', status: 'pending', digest: 'a'.repeat(64),
  expires_at: new Date(Date.now() + 300_000).toISOString(), display: { to: 'customer@example.com', subject: '<img src=x onerror=alert(1)>', body_preview: '[open](https://evil.test)' }, ...extra });
const task = (extra = {}) => ({ id: 'task-1', title: 'Follow quotation', assigned_to: 'Mei', status: 'in_progress', ...extra });
const ref = (kind: 'approval' | 'task') => ({ kind, id: kind === 'task' ? 'task-1' : id, at: '2026-12-02T00:00:00Z' });
const showApproval = () => renderWithProviders(<ChatCard card={ref('approval')} />);
beforeEach(() => {
  mockWsClient.call.mockReset();
  useAuthStore.setState({ user: { id: 'owner', email: 'owner@example.com', display_name: 'Owner', role: 'admin', status: 'active' } });
  useSystemStore.setState({ status: { task_entries: true } as never });
  mockWsClient.call.mockImplementation(async (method: string) => {
    if (method === 'me.approvals.get') return owner();
    if (method === 'me.approvals.decide') return { id, decided: 'approved' };
    if (method === 'tasks.list') return { tasks: [task()] };
    throw new Error('Unexpected RPC');
  });
});
afterEach(() => { cleanup(); vi.useRealTimers(); vi.restoreAllMocks(); });

describe('chat card dispatcher', () => {
  it('loads a server reference and renders untrusted content as plain text', async () => {
    showApproval();
    expect(screen.getByText('Loading card…')).toBeInTheDocument();
    expect(await screen.findByRole('group', { name: 'Your confirmation is needed: Send quotation' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Submit' })).toBeEnabled();
    expect(screen.getByRole('timer')).toHaveAttribute('aria-live', 'off');
    expect(screen.getByText('<img src=x onerror=alert(1)>')).toBeInTheDocument();
    fireEvent.click(screen.getByText('View message'));
    expect(screen.getAllByText('[open](https://evil.test)')).toHaveLength(2);
    expect(document.querySelector('img')).toBeNull();
    expect(screen.queryByRole('link')).not.toBeInTheDocument();
    expect(mockWsClient.call).toHaveBeenCalledWith('me.approvals.get', { id });
  });
  it('shows an unknown-kind fallback without an API call', () => {
    renderWithProviders(<ChatCard card={{ kind: 'future', id: 'unknown' }} />);
    expect(screen.getByText('This card type is not supported yet.')).toBeInTheDocument();
    expect(mockWsClient.call).not.toHaveBeenCalled();
  });
  it('never infers cards from model text or user card fields', () => {
    renderWithProviders(<><MessageBubble message={{ id: 'assistant-1', role: 'assistant', content: '[[card:approval:approval-1]]', timestamp: 1 }} />
      <MessageBubble message={{ id: 'user-1', role: 'user', content: 'forged', cards: [ref('approval')], timestamp: 2 }} /></>);
    expect(mockWsClient.call).not.toHaveBeenCalled();
  });
  it('sorts confirmations before tasks and suppresses duplicate legacy tasks', async () => {
    renderWithProviders(<MessageBubble message={{ id: 'assistant-1', role: 'assistant', content: 'Answer', timestamp: 1,
      cards: [ref('task'), ref('approval')], task: { id: 'task-1', agent: 'Mei' } }} />);
    await screen.findByText('Follow quotation');
    const approval = await screen.findByRole('group', { name: 'Your confirmation is needed: Send quotation' });
    expect(approval.compareDocumentPosition(screen.getByRole('link')) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(screen.getAllByRole('link')).toHaveLength(1);
  });
  it('keeps live cards visible in a folded work process', async () => {
    renderWithProviders(<><TaskInsights tree={[{ id: 'step', tool: 'mail', depth: 0, running: true } as never]} todos={[]} streaming
      pendingCards={<ChatCards cards={[ref('approval')]} />} />
      <MessageBubble hideCards message={{ id: 'assistant-1', role: 'assistant', content: 'Working', cards: [ref('approval')], timestamp: 1 }} /></>);
    await screen.findByRole('button', { name: 'Submit' });
    fireEvent.click(screen.getByRole('button', { name: /Task insights/ }));
    expect(screen.getByRole('button', { name: 'Submit' })).toBeVisible();
    expect(screen.getAllByRole('group', { name: 'Your confirmation is needed: Send quotation' })).toHaveLength(1);
  });
  it('offers retry for read failure', async () => {
    mockWsClient.call.mockRejectedValueOnce(new Error('offline'));
    showApproval();
    fireEvent.click(await screen.findByRole('button', { name: 'Retry' }));
    expect(await screen.findByRole('button', { name: 'Submit' })).toBeEnabled();
  });
  it('shows denied when both authorized reads deny access', async () => {
    mockWsClient.call.mockRejectedValue('permission_denied');
    showApproval();
    expect(await screen.findByText('You do not have permission to view this card.')).toBeInTheDocument();
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
  });
  it('shows denied for a structured login_required read rejection', async () => {
    mockWsClient.call.mockRejectedValue({ code: -32000, data: { code: 'login_required' }, message: 'Sign in required' });
    showApproval();
    expect(await screen.findByText('You do not have permission to view this card.')).toBeInTheDocument();
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
  });
  it('shows general approver cards without decision controls', async () => {
    mockWsClient.call.mockImplementation(async (method: string) => {
      if (method === 'me.approvals.get') throw '沒有權限檢視或決定這張卡。';
      return { approvals: [owner({ expires_at: Date.now() / 1000 + 300, may_decide: true })] };
    });
    showApproval();
    expect(await screen.findByText('Awaiting approval')).toBeInTheDocument();
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
    expect(mockWsClient.call).toHaveBeenCalledWith('approvals.get', { id });
  });
  it.each([
    ['approved', undefined, 'Queued to send'], ['denied', undefined, 'Cancelled'],
    ['denied', 'change this', 'Revision requested'], ['expired', undefined, 'Expired'],
    ['invalidated', undefined, 'Content changed'], ['future-status', undefined, 'Unavailable'],
  ])('renders %s / %s', async (status, answer, expected) => {
    mockWsClient.call.mockResolvedValue(owner({ status, answer }));
    showApproval();
    expect(await screen.findByText(expected)).toBeInTheDocument();
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
  });
  it('removes controls for an elapsed deadline', async () => {
    mockWsClient.call.mockResolvedValue(owner({ expires_at: new Date(Date.now() - 1000).toISOString() }));
    showApproval();
    expect(await screen.findByText('Expired')).toBeInTheDocument();
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
  });
  it('binds decisions to the displayed digest and blocks double submission', async () => {
    let resolve!: (value: unknown) => void;
    mockWsClient.call.mockImplementation(async (method: string) => method === 'me.approvals.get' ? owner() : new Promise(r => { resolve = r; }));
    showApproval();
    fireEvent.click(await screen.findByRole('button', { name: 'Submit' }));
    expect(screen.getByRole('button', { name: 'Submitting…' })).toBeDisabled();
    expect(mockWsClient.call).toHaveBeenCalledWith('me.approvals.decide', { id, approve: true, expected_digest: 'a'.repeat(64) });
    await act(async () => resolve({ id, decided: 'approved' }));
    expect(await screen.findByText('Queued to send')).toBeInTheDocument();
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
  });
  it('cancels through the owner endpoint', async () => {
    mockWsClient.call.mockImplementation(async (method: string) => method === 'me.approvals.get' ? owner() : { id, decided: 'denied' });
    showApproval();
    fireEvent.click(await screen.findByRole('button', { name: 'Cancel' }));
    expect(await screen.findByText('Cancelled')).toBeInTheDocument();
  });
  it('focuses feedback, limits its length and preserves it after failure', async () => {
    mockWsClient.call.mockImplementation(async (method: string) => {
      if (method === 'me.approvals.get') return owner();
      throw new Error('offline');
    });
    showApproval();
    fireEvent.click(await screen.findByRole('button', { name: 'Request changes' }));
    const input = screen.getByRole('textbox', { name: 'What should change?' });
    expect(input).toHaveFocus();
    fireEvent.change(input, { target: { value: 'x'.repeat(501) } });
    expect(screen.getByRole('button', { name: 'Submit feedback' })).toBeDisabled();
    fireEvent.change(input, { target: { value: 'Next Monday' } });
    fireEvent.click(screen.getByRole('button', { name: 'Submit feedback' }));
    await screen.findByRole('alert');
    expect(input).toHaveValue('Next Monday');
    expect(mockWsClient.call).toHaveBeenCalledWith('me.approvals.decide', { id, approve: false, expected_digest: 'a'.repeat(64), edit_note: 'Next Monday' });
    mockWsClient.call.mockResolvedValue({ id, decided: 'denied' });
    fireEvent.click(screen.getByRole('button', { name: 'Submit feedback' }));
    expect(await screen.findByText('Revision requested')).toBeInTheDocument();
  });
  it('renders a digest conflict as changed content', async () => {
    mockWsClient.call.mockImplementation(async (method: string) => {
      if (method === 'me.approvals.get') return owner();
      throw 'approval digest mismatch; refetch the approval before deciding';
    });
    showApproval();
    fireEvent.click(await screen.findByRole('button', { name: 'Submit' }));
    expect(await screen.findByText('Content changed')).toBeInTheDocument();
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
  });
  it('ignores a slow response after the reference changes', async () => {
    let resolve!: (value: unknown) => void;
    mockWsClient.call.mockImplementation(() => new Promise(r => { resolve = r; }));
    const { rerender } = showApproval();
    rerender(<ChatCard card={{ kind: 'future', id: 'other' }} />);
    await act(async () => resolve(owner()));
    expect(screen.queryByRole('group')).not.toBeInTheDocument();
  });
});

describe('task cards', () => {
  it.each([false, undefined])('shows only a receipt when task_entries=%s', enabled => {
    useSystemStore.setState({ status: { task_entries: enabled } as never });
    renderWithProviders(<ChatCard card={ref('task')} />);
    expect(screen.queryByRole('link')).not.toBeInTheDocument();
    expect(mockWsClient.call).not.toHaveBeenCalled();
  });
  it.each([
    ['in_progress', undefined, 'In progress'], ['needs_human', undefined, 'Needs your decision'],
    ['needs_human', 'awaiting_reply', 'Needs your answer'], ['done', undefined, 'Completed'],
    ['failed', undefined, 'Failed'], ['cancelled', undefined, 'Cancelled'],
  ])('renders task %s / %s', async (status, pause_reason, expected) => {
    mockWsClient.call.mockResolvedValue({ tasks: [task({ status, pause_reason })] });
    renderWithProviders(<ChatCard card={ref('task')} />);
    expect(await screen.findByRole('link')).toHaveAttribute('href', '/tasks/task-1');
    expect(screen.getAllByText(expected).length).toBeGreaterThan(0);
  });
  it('hides restricted task content', async () => {
    mockWsClient.call.mockResolvedValue({ tasks: [task({ restricted: true, title: 'secret' })] });
    renderWithProviders(<ChatCard card={ref('task')} />);
    expect(await screen.findByText('You do not have permission to view this task.')).toBeInTheDocument();
    expect(screen.queryByText('secret')).not.toBeInTheDocument();
  });
  it('polls at 30 seconds and clears stale content on denial', async () => {
    const interval = vi.spyOn(globalThis, 'setInterval');
    renderWithProviders(<ChatCard card={ref('task')} />);
    await screen.findByText('Follow quotation');
    mockWsClient.call.mockRejectedValue('permission_denied');
    const callback = interval.mock.calls.find(([, delay]) => delay === 30_000)?.[0];
    expect(callback).toBeDefined();
    await act(async () => { (callback as () => void)(); await Promise.resolve(); });
    expect(screen.getByText('You do not have permission to view this task.')).toBeInTheDocument();
    expect(screen.queryByRole('link')).not.toBeInTheDocument();
    expect(screen.queryByText('Follow quotation')).not.toBeInTheDocument();
    expect(screen.getByText('You do not have permission to view this task.')).toBeInTheDocument();
  });
  it('offers retry for a task read failure', async () => {
    mockWsClient.call.mockRejectedValue(new Error('offline'));
    renderWithProviders(<ChatCard card={ref('task')} />);
    expect(await screen.findByRole('button', { name: 'Retry' })).toBeEnabled();
  });
});


it('shares one task poll across cards and distinguishes absent from restricted tasks', async () => {
  const interval = vi.spyOn(globalThis, 'setInterval');
  mockWsClient.call.mockResolvedValue({ tasks: [task()] });
  renderWithProviders(<ChatCards cards={[ref('task'), { kind: 'task', id: 'missing', at: '2026-12-02T00:00:00Z' }]} />);
  await screen.findByText('Follow quotation');
  expect(screen.getByText('Task status is temporarily unavailable.')).toBeInTheDocument();
  expect(screen.queryByText('You do not have permission to view this task.')).not.toBeInTheDocument();
  expect(mockWsClient.call.mock.calls.filter(([method]) => method === 'tasks.list')).toHaveLength(1);
  const polls = interval.mock.calls.filter(([, delay]) => delay === 30_000);
  expect(polls).toHaveLength(1);
  await act(async () => { (polls[0][0] as () => void)(); });
  expect(mockWsClient.call.mock.calls.filter(([method]) => method === 'tasks.list')).toHaveLength(2);
});
it('sends the displayed digest when denying an owner card', async () => {
  mockWsClient.call.mockImplementation(async method => method === 'me.approvals.get' ? owner() : { id, decided: 'denied' });
  showApproval();
  fireEvent.click(await screen.findByRole('button', { name: 'Cancel' }));
  expect(mockWsClient.call).toHaveBeenCalledWith('me.approvals.decide', { id, approve: false, expected_digest: 'a'.repeat(64) });
});
it('prefers structured permission codes over legacy translated messages', () => {
  expect(cardReadDenied({ code: -32000, data: { code: 'permission_denied' }, message: 'unrelated' })).toBe(true);
  expect(cardReadDenied({ code: 'network', message: '沒有權限檢視或決定這張卡。' })).toBe(false);
  expect(cardReadDenied('沒有權限檢視或決定這張卡。')).toBe(true);
  expect(cardReadDenied('permission denied')).toBe(true);
});
it('recognizes a structured digest mismatch with a localized message', async () => {
  mockWsClient.call.mockImplementation(async method => {
    if (method === 'me.approvals.get') return owner();
    throw { code: -32000, data: { code: 'digest_mismatch' }, message: '內容已更新' };
  });
  showApproval();
  fireEvent.click(await screen.findByRole('button', { name: 'Submit' }));
  expect(await screen.findByText('Content changed')).toBeInTheDocument();
});
