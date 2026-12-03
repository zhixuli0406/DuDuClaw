import { describe, expect, it } from 'vitest';
import { act, screen } from '@testing-library/react';
import '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { useSystemStore } from '@/stores/system-store';
import { AssignedTaskCard } from './AssignedTaskCard';

describe('AssignedTaskCard task entries', () => {
  it.each([true, false, undefined])('uses the task switch for its destination: %s', taskEntries => {
    useSystemStore.setState({ status: { task_entries: taskEntries } as never });
    renderWithProviders(<AssignedTaskCard task={{ id: 'task/123', agent: 'nova' }} />);
    expect(screen.getByRole('link')).toHaveAttribute('href', taskEntries ? '/goals?assigned=me' : '/tasks/task%2F123');
    act(() => useSystemStore.setState({ status: { task_entries: !taskEntries } as never }));
    expect(screen.getByRole('link')).toHaveAttribute('href', !taskEntries ? '/goals?assigned=me' : '/tasks/task%2F123');
  });
});
