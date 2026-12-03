import { afterEach, describe, expect, it } from 'vitest';
import { cleanup, screen } from '@testing-library/react';
import '@/test/mocks';
import { mockWsClient } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { useSystemStore } from '@/stores/system-store';
import { useAuthStore } from '@/stores/auth-store';
import { AssignedTaskCard } from './AssignedTaskCard';

afterEach(cleanup);

describe('legacy assigned task card', () => {
  it.each([false, undefined])('hidden mode has no link or status: %s', taskEntries => {
    useSystemStore.setState({ status: { task_entries: taskEntries } as never });
    renderWithProviders(<AssignedTaskCard task={{ id: 'task/123', agent: 'nova' }} />);
    expect(screen.getByText('Assigned, no. task/123')).toBeInTheDocument();
    expect(screen.queryByRole('link')).not.toBeInTheDocument();
  });

  it('reads the task before showing its detail link', async () => {
    useAuthStore.setState({ user: { id: 'owner', role: 'admin' } as never });
    useSystemStore.setState({ status: { task_entries: true } as never });
    mockWsClient.call.mockResolvedValue({ tasks: [{ id: 'task/123', title: 'Quotation', status: 'done', assigned_to: 'nova' }] });
    renderWithProviders(<AssignedTaskCard task={{ id: 'task/123', agent: 'nova' }} />);
    expect(await screen.findByRole('link')).toHaveAttribute('href', '/tasks/task%2F123');
  });
});
