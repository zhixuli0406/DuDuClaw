import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, screen } from '@testing-library/react';
import '@/test/mocks';
import { mockWsClient } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { useAuthStore } from '@/stores/auth-store';
import { useSystemStore } from '@/stores/system-store';
import { ChatTaskCard } from './ChatTaskCard';

const task = (extra = {}) => ({ id: 'task-123', title: 'Quotation', assigned_to: 'Mei', status: 'in_progress', ...extra });
beforeEach(() => {
  mockWsClient.call.mockReset();
  useAuthStore.setState({ user: { id: 'owner', role: 'admin' } as never });
  useSystemStore.setState({ status: { task_entries: true } as never });
  mockWsClient.call.mockResolvedValue({ tasks: [task()] });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

describe('ChatTaskCard', () => {
  it.each([
    ['in_progress', null, 'In progress'], ['pending', null, 'In progress'],
    ['needs_human', null, 'Needs your decision'], ['pending_approval', null, 'Needs your decision'],
    ['needs_human', 'awaiting_reply', 'Needs your answer'],
    ['done', null, 'Completed'], ['failed', null, 'Failed'], ['cancelled', null, 'Cancelled'],
  ])('renders %s / %s', async (status, pause_reason, label) => {
    mockWsClient.call.mockResolvedValue({ tasks: [task({ status, pause_reason })] });
    renderWithProviders(<ChatTaskCard id="task-123" />);
    expect(await screen.findByRole('link')).toHaveAttribute('href', '/tasks/task-123');
    expect(screen.getByText('No. task-123')).toBeInTheDocument();
    expect(screen.getAllByText(label).length).toBeGreaterThan(0);
    expect(screen.getAllByText('Mei').length).toBeGreaterThan(0);
  });

  it.each([false, undefined])('hidden_mode_shows_single_line: %s', enabled => {
    useSystemStore.setState({ status: { task_entries: enabled } as never });
    const { container } = renderWithProviders(<ChatTaskCard id="任務😀甲乙丙丁戊己" />);
    expect(container.textContent).toBe('Assigned, no. 任務😀甲乙丙丁戊');
    expect(screen.queryByRole('link')).not.toBeInTheDocument();
    expect(screen.queryByRole('status')).not.toBeInTheDocument();
    expect(mockWsClient.call).not.toHaveBeenCalled();
  });

  it('no_permission_card', async () => {
    mockWsClient.call.mockResolvedValue({ tasks: [task({ restricted: true, title: 'Secret' })] });
    renderWithProviders(<ChatTaskCard id="task-123" />);
    expect(await screen.findByText('You do not have permission to view this task.')).toBeInTheDocument();
    expect(screen.queryByText('Secret')).not.toBeInTheDocument();
    expect(screen.queryByRole('link')).not.toBeInTheDocument();
  });

  it('renders task text without HTML or Markdown links', async () => {
    const title = '<img src=x onerror=alert(1)> [open](https://evil.test)';
    mockWsClient.call.mockResolvedValue({ tasks: [task({ title })] });
    const { container } = renderWithProviders(<ChatTaskCard id="task-123" />);
    expect(await screen.findByText(title)).toBeInTheDocument();
    expect(container.querySelector('img')).toBeNull();
    expect(screen.getAllByRole('link')).toHaveLength(1);
  });

  it('polls every 30 seconds, announces only human states, and clears revoked content', async () => {
    const interval = vi.spyOn(globalThis, 'setInterval');
    renderWithProviders(<ChatTaskCard id="task-123" />);
    await screen.findByRole('link');
    expect(screen.getByRole('status')).toBeEmptyDOMElement();
    const tick = interval.mock.calls.find(([, delay]) => delay === 30_000)?.[0] as () => void;
    expect(tick).toBeDefined();
    mockWsClient.call.mockResolvedValue({ tasks: [task({ status: 'needs_human' })] });
    await act(async () => { tick(); });
    expect(screen.getByRole('status')).toHaveTextContent('Needs your decision');
    mockWsClient.call.mockResolvedValue({ tasks: [task({ status: 'done' })] });
    await act(async () => { tick(); });
    expect(screen.getByRole('status')).toBeEmptyDOMElement();
    mockWsClient.call.mockRejectedValue({ data: { code: 'permission_denied' } });
    await act(async () => { tick(); });
    expect(screen.getByText('You do not have permission to view this task.')).toBeInTheDocument();
    expect(screen.queryByText('Quotation')).not.toBeInTheDocument();
  });

  it('retries a failed read without exposing backend error text', async () => {
    mockWsClient.call.mockRejectedValue(new Error('private backend detail'));
    renderWithProviders(<ChatTaskCard id="task-123" />);
    expect(await screen.findByText('Task status is temporarily unavailable.')).toBeInTheDocument();
    expect(screen.queryByText('private backend detail')).not.toBeInTheDocument();
    mockWsClient.call.mockResolvedValue({ tasks: [task()] });
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    expect(await screen.findByRole('link')).toBeInTheDocument();
  });

  it('stops polling when the task switch is disabled', async () => {
    const clear = vi.spyOn(globalThis, 'clearInterval');
    renderWithProviders(<ChatTaskCard id="task-123" />);
    await screen.findByRole('link');
    act(() => useSystemStore.setState({ status: { task_entries: false } as never }));
    expect(screen.getByText('Assigned, no. task-123')).toBeInTheDocument();
    expect(screen.queryByRole('link')).not.toBeInTheDocument();
    expect(clear).toHaveBeenCalled();
  });
});
