import { it, expect, vi, afterEach } from 'vitest';
import { fireEvent, screen } from '@testing-library/react';
import { renderWithProviders } from '@/test/render';
import type { TaskInfo } from '@/lib/api';
import { Office } from './Office';
import { planOffice, taskMap, walkPath, type Staff } from './office-plan';
import { speciesFor } from '@/components/character/OutfitLayers';

const staff: Staff[] = Array.from({ length: 6 }, (_, i) => ({
  name: 'a' + i,
  display_name: 'Guest ' + i,
  department: i < 4 ? 'Design' : 'Product',
  status: i === 4 ? 'paused' : 'active',
  archived: i === 5,
}));
const tasks = [
  { id: 'parent', assigned_to: 'a0', title: 'Brief', status: 'done' },
  { id: 'child', assigned_to: 'a1', parent_task_id: 'parent', title: 'Mockups', status: 'in_progress' },
  { id: 'hidden', assigned_to: 'a0', title: 'Private', restricted: true },
  { id: 'out', assigned_to: 'a5', title: 'Outside', parent_task_id: 'child' },
] as TaskInfo[];
afterEach(() => vi.unstubAllGlobals());

it('retains each visible employee once when departments wrap', () => {
  for (const width of [320, 390, 768, 1240, 1800]) {
    const plan = planOffice(staff, width, 'Studio');
    expect(plan.zones.map((z) => z.members.length)).toEqual([3, 1, 1]);
    expect(plan.seats.size).toBe(5);
    expect(new Set([...plan.seats.values()].map((s) => s.x + ',' + s.y)).size).toBe(5);
  }
});
it('uses only the aisle and side passage between rows, including after interruption', () => {
  expect(walkPath({ x: 110, y: 165 }, { x: 440, y: 449 })).toEqual([
    { x: 110, y: 242 },
    { x: 39, y: 242 },
    { x: 39, y: 526 },
    { x: 440, y: 526 },
    { x: 440, y: 449 },
  ]);
  expect(walkPath({ x: 39, y: 310 }, { x: 440, y: 242 })).toEqual([
    { x: 39, y: 242 },
    { x: 440, y: 242 },
  ]);
});
it('shows links only between two visible, unrestricted task cards', () => {
  const plan = planOffice(staff, 400, 'Studio');
  const result = taskMap(tasks, plan.seats);
  expect(result.visible.map((t) => t.id)).toEqual(['parent', 'child']);
  expect(result.edges.map((e) => e.from + '>' + e.to)).toEqual(['a0>a1']);
  expect(taskMap(tasks.slice(1), plan.seats).edges).toHaveLength(0);
});
it('keeps task and management surfaces closed by default', () => {
  renderWithProviders(<Office agents={staff} tasks={tasks} />);
  expect(screen.queryByText('Guest 5')).toBeNull();
  fireEvent.click(screen.getByText('Guest 1'));
  expect(screen.queryByText('Mockups')).toBeNull();
  expect(document.querySelector('a[href^="/manage/"]')).toBeNull();
  expect(document.querySelector('a[href^="/tasks"]')).toBeNull();
});
it('moves, waves and returns a visitor in reduced motion without changing assignments', () => {
  vi.stubGlobal('matchMedia', () => ({
    matches: true,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  }));
  const { container } = renderWithProviders(<Office agents={staff} tasks={tasks} taskEntries />);
  fireEvent.click(screen.getByText('Guest 1'));
  expect(screen.getByText('Mockups').closest('a')).toHaveAttribute('href', '/tasks/child');
  fireEvent.click(screen.getByText('Wave'));
  expect(screen.getByText('Hello!')).toBeTruthy();
  fireEvent.click(screen.getByText('Come over'));
  fireEvent.click(screen.getByText('Guest 1'));
  fireEvent.click(screen.getByText('Return to desk'));
  fireEvent.keyDown(container.querySelector('.office-scroll')!, { key: 'ArrowDown' });
  expect(container.querySelector('.office-me')!.parentElement!.style.transform).toContain('526px');
  expect(tasks[1].assigned_to).toBe('a1');
});
it('keeps species stable independently of clothing', () => {
  expect(speciesFor('staff')).toBe(speciesFor('staff'));
  expect(new Set(Array.from({ length: 8 }, (_, i) => speciesFor('animal-' + i))).size).toBe(8);
});
