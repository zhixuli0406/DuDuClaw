import { afterEach, expect, it } from 'vitest';
import { fireEvent, screen } from '@testing-library/react';
import { renderWithProviders } from '@/test/render';
import { WorldRoster } from './WorldRoster';
import { useAgentActivityStore } from '@/stores/agent-activity-store';
import { petMood, presenceOf } from '@/lib/staff-presence';
import { WorldStageStatic } from '@/components/home/WorldStageStatic';

const staff = [
  { name: 'sales/a', display_name: '安安', status: 'active', department: '行銷' },
  { name: 'ops', display_name: 'Bea', status: 'active' },
  { name: 'sleep', display_name: 'Lee', status: 'paused' },
  { name: 'archived', display_name: 'Hidden', status: 'active', archived: true },
] as const;
const live = {
  'sales/a': { state: 'replying', expiresAt: Infinity },
  ops: { state: 'awaiting_approval', expiresAt: Infinity },
  sleep: { state: 'tool_running', expiresAt: Infinity },
  elsewhere: { state: 'awaiting_approval', expiresAt: Infinity },
} as const;
afterEach(() => useAgentActivityStore.setState({ live: {} }));

it('filters the scoped roster by activity and department, preserving encoded navigation', () => {
  useAgentActivityStore.setState({ live });
  renderWithProviders(<WorldRoster agents={staff} />);
  expect(screen.getAllByRole('link')).toHaveLength(3);
  expect(screen.queryByText('Hidden')).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: /Awaiting approval/ }));
  expect(screen.getAllByRole('link')).toHaveLength(1);
  expect(screen.getByText('Bea')).toBeTruthy();
  const search = screen.getByRole('textbox');
  fireEvent.change(search, { target: { value: '行銷' } });
  expect(screen.getByRole('status')).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: /Working/ }));
  expect(screen.getByRole('link')).toHaveAttribute('href', '/agents/sales%2Fa');
  fireEvent.keyDown(search, { key: 'Escape' });
  expect(search).toHaveValue('');
});

it('does not mark an idle employee as working in the static office', () => {
  const { container } = renderWithProviders(<WorldStageStatic agents={staff.slice(0, 1)} />);
  expect(container.querySelector('.bg-emerald-500')).toBeNull();
});

it('uses only visible, fresh activity and gives attention priority', () => {
  expect(petMood([staff[0]], live, 0, 11)).toBe('working');
  expect(petMood(staff, live, 0, 11)).toBe('notify');
  expect(petMood([staff[2], staff[3]], live, 0, 11)).toBe('idle');
  expect(petMood([], live, 2, 11)).toBe('notify');
  expect(presenceOf(staff[1], { ops: { state: 'replying', expiresAt: 11 } }, 11)).toBe('idle');
});
