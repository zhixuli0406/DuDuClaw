import { beforeEach, expect, it, vi } from 'vitest';
import { fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { mockWsClient } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { useAuthStore } from '@/stores/auth-store';
import { useSystemStore } from '@/stores/system-store';
import { UsersPage } from './UsersPage';
import { DepartmentsPage } from './DepartmentsPage';

const levels = [{ id: 'basic', label: 'Basic' }, { id: 'standard', label: 'Standard' }, { id: 'advanced', label: 'Advanced' }];
const member = { id: 'member', display_name: 'Member', email: 'm@example.com', department: 'Sales', role: 'employee', status: 'active', bindings: [] };
let caps: { scope: string; subject: string; level_id: string }[];
let refuseSave: boolean;
beforeEach(() => {
  vi.clearAllMocks();
  caps = [{ scope: 'department', subject: 'Sales', level_id: 'standard' }];
  refuseSave = false;
  useAuthStore.setState({ user: { id: 'admin', role: 'admin' } } as never);
  useSystemStore.setState({ status: { edition_profile: 'enterprise' } } as never);
  mockWsClient.call.mockImplementation(async (method: string, args: unknown) => {
    if (method === 'model_tiers.get') return { levels };
    if (method === 'model_tiers.caps.list') return { caps };
    if (method === 'model_tiers.caps.set') {
      if (refuseSave) throw new Error('refused');
      const cap = args as typeof caps[number];
      caps = [...caps.filter(c => !(c.scope === cap.scope && c.subject === cap.subject)), cap];
      return { success: true };
    }
    if (method === 'templates.self_create.get') return { settings: { valid: false, enabled: false }, usage: [] };
    if (method === 'users.list') return { users: [member] };
    if (method === 'mfa.overview') return { enforced: false, policy: { degraded: false }, users: [] };
    if (method === 'departments.list') return { departments: [{ name: 'Sales', agent_count: 0, members: [], wiki_pages: 0, skills: 0 }] };
    return { users: [], departments: [], agents: [], identities: [], conflicts: [], statuses: {} };
  });
});
it('UsersPage saves a personal cap and previews the stricter department cap', async () => {
  renderWithProviders(<UsersPage />);
  await userEvent.click(await screen.findByRole('button', { name: 'Adjust model cap for Member' }));
  const dialog = within(screen.getByRole('dialog'));
  fireEvent.change(dialog.getByRole('combobox', { name: 'Model cap' }), { target: { value: 'advanced' } });
  expect(dialog.getByText('Effective cap: Standard')).toBeInTheDocument();
  await userEvent.click(dialog.getByRole('button', { name: 'Save' }));
  await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('model_tiers.caps.set', { scope: 'user', subject: 'member', level_id: 'advanced' }));
  await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
});
it('DepartmentsPage saves and clears a department cap, and explains why deletion is blocked', async () => {
  renderWithProviders(<DepartmentsPage />);
  await userEvent.click(await screen.findByRole('button', { name: 'Adjust model cap for Sales' }));
  fireEvent.change(screen.getByRole('combobox', { name: 'Model cap' }), { target: { value: 'basic' } });
  await userEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Save' }));
  await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
  expect(mockWsClient.call).toHaveBeenCalledWith('model_tiers.caps.set', { scope: 'department', subject: 'Sales', level_id: 'basic' });
  await screen.findByRole('button', { name: 'Adjust model cap for Sales' });
  await userEvent.click(screen.getByRole('button', { name: 'More' }));
  const remove = await screen.findByRole('menuitem', { name: 'Remove department' });
  expect(remove).toHaveAttribute('aria-disabled', 'true');
  expect(remove).toHaveAttribute('title', expect.stringContaining('Unlimited'));
  await userEvent.keyboard('{Escape}');
  await userEvent.click(screen.getByRole('button', { name: 'Adjust model cap for Sales' }));
  fireEvent.change(screen.getByRole('combobox'), { target: { value: '' } });
  await userEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Save' }));
  await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('model_tiers.caps.set', { scope: 'department', subject: 'Sales', level_id: null }));
});
it('UsersPage keeps a failed cap save open with a notice', async () => {
  refuseSave = true;
  renderWithProviders(<UsersPage />);
  await userEvent.click(await screen.findByRole('button', { name: 'Adjust model cap for Member' }));
  await userEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Save' }));
  expect(await screen.findByText('Could not save the cap. Please try again.')).toBeInTheDocument();
  expect(screen.getByRole('dialog')).toBeInTheDocument();
});
it('UsersPage hides administrative model caps from members', async () => {
  useAuthStore.setState({ user: { id: 'member', role: 'employee' } } as never);
  renderWithProviders(<UsersPage />);
  await screen.findByText('m@example.com');
  expect(screen.queryByRole('button', { name: 'Adjust model cap for Member' })).not.toBeInTheDocument();
  expect(mockWsClient.call).not.toHaveBeenCalledWith('model_tiers.caps.list');
});
