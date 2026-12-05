import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { IntlProvider } from 'react-intl';
import { MemoryRouter, Route, Routes, useLocation } from 'react-router';
import en from '@/i18n/en.json';
import { api, type TaskInfo } from '@/lib/api';
import { useSystemStore } from '@/stores/system-store';
import { useAuthStore } from '@/stores/auth-store';
import { useConnectionStore } from '@/stores/connection-store';
import { useConversationsStore } from '@/stores/conversations-store';
import { MyTasksPage } from './MyTasksPage';

vi.mock('@/lib/api', () => ({ api: { tasks: { listPage: vi.fn() } } }));
vi.mock('@/components/mds', async importOriginal => ({
  ...await importOriginal<typeof import('@/components/mds')>(),
  PageHeader: ({ children }: { children: React.ReactNode }) => <header>{children}</header>,
}));

const list = vi.mocked(api.tasks.listPage);
const task = (id: string, status: TaskInfo['status'] = 'in_progress', extra: Partial<TaskInfo> = {}): TaskInfo => ({
  id, title: `Task ${id}`, status, description: '', assigned_to: 'helper', created_by: 'owner',
  priority: 'medium', created_at: '2026-12-03T00:00:00Z', updated_at: '2026-12-03T00:00:00Z',
  tags: [], goal_mode: true, on_behalf_of: 'user:owner', ...extra,
});
const page = (tasks: TaskInfo[], total = tasks.length) => ({ tasks, total, limit: 200, offset: 0 });
function ChatDestination() {
  const location = useLocation();
  return <p>Chat destination {location.state?.focusTaskId}</p>;
}
function show() {
  return render(<IntlProvider locale="en" messages={en}><MemoryRouter initialEntries={['/my-tasks']}><Routes>
    <Route path="/my-tasks" element={<MyTasksPage />} />
    <Route path="/chat" element={<ChatDestination />} />
    <Route path="/tasks/:id" element={<p>Task detail</p>} />
  </Routes></MemoryRouter></IntlProvider>);
}
function selectTab(name: string) { fireEvent.click(screen.getByRole('tab', { name: new RegExp(name) })); }

beforeEach(() => {
  vi.clearAllMocks();
  useAuthStore.setState({ user: { id: 'owner', role: 'employee' } as never });
  useSystemStore.setState({ status: { task_entries: true } as never });
  useConnectionStore.setState({ state: 'authenticated' });
  list.mockResolvedValue(page([]));
});

describe('MyTasksPage', () => {
  it.each([false, undefined])('redirects without fetching when task_entries=%s', async enabled => {
    useSystemStore.setState({ status: { task_entries: enabled, employee_tasks: true } as never });
    show();
    expect(await screen.findByText('Chat destination')).toBeInTheDocument();
    expect(list).not.toHaveBeenCalled();
  });

  it('shows loading and a distinct empty state in each tab', async () => {
    let resolve!: (value: ReturnType<typeof page>) => void;
    list.mockReturnValue(new Promise(done => { resolve = done; }));
    show();
    expect(screen.getByRole('status')).toHaveTextContent('Loading tasks');
    resolve(page([]));
    expect(await screen.findByText('No tasks in progress')).toBeInTheDocument();
    selectTab('Needs my attention');
    expect(screen.getByText('No tasks need your attention')).toBeInTheDocument();
    selectTab('Finished');
    expect(screen.getByText('No finished tasks yet')).toBeInTheDocument();
  });

  it('requests the server-enforced own-principal filter and groups states', async () => {
    list.mockResolvedValue(page([
      task('running'), task('answer', 'needs_human', { pause_reason: 'awaiting_reply' as never }),
      task('decision', 'needs_human'), task('approval', 'pending_approval'), task('done', 'done'),
      task('failed', 'failed'), task('cancelled', 'cancelled'), task('blocked', 'blocked'),
      task('discovery', 'in_progress', { kind: 'discovery' }),
    ]));
    show();
    expect(await screen.findByRole('link', { name: 'Task running' })).toHaveAttribute('href', '/tasks/running');
    expect(list).toHaveBeenCalledWith({ on_behalf_of: 'me', goal_mode: true, archived: false, limit: 200, offset: 0 });
    expect(screen.queryByText('Task discovery')).not.toBeInTheDocument();
    expect(screen.queryByText('Task answer')).not.toBeInTheDocument();
    selectTab('Needs my attention, 3 tasks');
    expect(screen.getByText('Waiting for your answer')).toBeInTheDocument();
    expect(screen.getAllByText('Waiting for your decision')).toHaveLength(2);
    expect(screen.queryByRole('button', { name: 'Open conversation' })).not.toBeInTheDocument();
    selectTab('Finished, 4 tasks');
    expect(screen.getByText('Completed')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('link', { name: 'Task done' }));
    expect(await screen.findByText('Task detail')).toBeInTheDocument();
  });

  it('retries a failed read without displaying raw RPC errors', async () => {
    list.mockRejectedValueOnce(new Error('internal_rpc_secret')).mockResolvedValue(page([]));
    show();
    expect(await screen.findByRole('alert')).toHaveTextContent('The task list could not be loaded.');
    expect(screen.queryByText('internal_rpc_secret')).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    expect(await screen.findByText('No tasks in progress')).toBeInTheDocument();
  });

  it('reads later server pages and offers more rows without dropping older waiting tasks', async () => {
    const first = Array.from({ length: 21 }, (_, n) => task(String(n)));
    list.mockResolvedValueOnce(page(first, 22)).mockResolvedValueOnce(page([task('old', 'needs_human')], 22));
    show();
    expect(await screen.findByRole('link', { name: 'Task 0' })).toBeInTheDocument();
    expect(list).toHaveBeenNthCalledWith(2, expect.objectContaining({ offset: 21, on_behalf_of: 'me' }));
    expect(screen.queryByRole('link', { name: 'Task 20' })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Show more' }));
    expect(screen.getByRole('link', { name: 'Task 20' })).toBeInTheDocument();
    selectTab('Needs my attention, 1 task');
    expect(screen.getByRole('link', { name: 'Task old' })).toBeInTheDocument();
  });

  it('rechecks and resumes a verified source before opening the task card in chat', async () => {
    const resume = vi.fn().mockResolvedValue(true);
    useConversationsStore.setState({ resume });
    list.mockResolvedValue(page([task('reply', 'needs_human', { source_chat_session: 'verified-session' })]));
    show();
    await screen.findByText('No tasks in progress');
    selectTab('Needs my attention');
    fireEvent.click(screen.getByRole('button', { name: 'Open conversation' }));
    expect(await screen.findByText('Chat destination reply')).toBeInTheDocument();
    expect(resume).toHaveBeenCalledWith(expect.objectContaining({ session_id: 'verified-session', agent_id: 'helper' }));
  });

  it('keeps the list with a recoverable error if the source can no longer be opened', async () => {
    useConversationsStore.setState({ resume: vi.fn().mockResolvedValue(false) });
    list.mockResolvedValue(page([task('reply', 'needs_human', { source_chat_session: 'gone-session' })]));
    show();
    await screen.findByText('No tasks in progress');
    selectTab('Needs my attention');
    fireEvent.click(screen.getByRole('button', { name: 'Open conversation' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('The conversation could not be opened');
    expect(screen.getByRole('button', { name: 'Open conversation' })).toBeEnabled();
  });

  it('discards an in-flight result when the task feature is turned off', async () => {
    let resolve!: (value: ReturnType<typeof page>) => void;
    list.mockReturnValue(new Promise(done => { resolve = done; }));
    show();
    useSystemStore.setState({ status: { task_entries: false } as never });
    await screen.findByText('Chat destination');
    resolve(page([task('late')]));
    await waitFor(() => expect(screen.queryByText('Task late')).not.toBeInTheDocument());
  });
});
