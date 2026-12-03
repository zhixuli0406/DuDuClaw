import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { IntlProvider } from 'react-intl';
import { MemoryRouter, Route, Routes } from 'react-router';
import en from '@/i18n/en.json';
import { client } from '@/lib/ws-client';
import type { SelfCreateStatus } from '@/lib/self-create';
import { useAuthStore } from '@/stores/auth-store';
import { useSystemStore } from '@/stores/system-store';
import { useConnectionStore } from '@/stores/connection-store';
import { SelfCreatePage } from './SelfCreatePage';

vi.mock('@/lib/ws-client', () => ({ client: { call: vi.fn(), subscribe: vi.fn(() => () => {}) } }));
vi.mock('@/components/mds', async original => ({ ...await original<typeof import('@/components/mds')>(), PageHeader: ({ children }: { children: React.ReactNode }) => <header>{children}</header> }));
const call = vi.mocked(client.call);
const status = { available: true, limit: 1, used: 0, remaining: 1, company_seats_full: false };
const template = { template_id: 'company:helper', revision: 3, name: 'Office helper', description: 'Helps with documents', skills: ['docs'], disabled: ['permissions.can_create_agents'] };
const employee = { agent_name: 'sc-helper', display_name: 'My helper', template_name: 'Office helper', created_at: '2026-12-03T00:00:00Z', status: 'active' };
let currentStatus: SelfCreateStatus = { ...status };
let employees: typeof employee[] = [];
function show() {
  return render(<IntlProvider locale="en" messages={en}><MemoryRouter initialEntries={['/me/self-create']}><Routes>
    <Route path="/me/self-create" element={<SelfCreatePage />} /><Route path="/chat" element={<p>Chat destination</p>} />
  </Routes></MemoryRouter></IntlProvider>);
}
beforeEach(() => {
  vi.clearAllMocks(); currentStatus = { ...status }; employees = [];
  useAuthStore.setState({ user: { id: 'member', role: 'employee' } as never });
  useSystemStore.setState({ status: { edition_profile: 'team' } as never });
  useConnectionStore.setState({ state: 'authenticated' });
  call.mockImplementation(async (method: string) => {
    if (method === 'me.self_create.status') return currentStatus;
    if (method === 'me.self_create.templates') return [template];
    if (method === 'me.self_create.list') return employees;
    if (method === 'me.self_create.create') return { agent_name: 'sc-new', display_name: 'New helper' };
    if (method === 'me.self_create.delete') return { deleted: true };
    return {};
  });
});
describe('SelfCreatePage', () => {
  it('shows loading, then empty own list and selectable reviewed metadata', async () => {
    show(); expect(screen.getByRole('status')).toHaveTextContent('Loading');
    expect(await screen.findByRole('radio', { name: /Office helper/ })).toBeInTheDocument();
    expect(screen.getByText('You have not created any AI employees yet.')).toBeInTheDocument();
    expect(screen.getByText('Create AI employees')).toBeInTheDocument();
  });
  it('offers the personal employee request in protected mode', async () => {
    currentStatus = { ...status, available: false, reason: 'self_create_protected_mode' };
    show(); expect(await screen.findByRole('link', { name: 'Request a personal employee' })).toHaveAttribute('href', '/me/account?tab=personal-employees');
    expect(call).not.toHaveBeenCalledWith('me.self_create.templates', {});
  });
  it('disables creation at the member limit and preserves the own list', async () => {
    currentStatus = { ...status, used: 1, remaining: 0 }; employees = [employee]; show();
    expect(await screen.findByText(/You have created 1/)).toBeInTheDocument();
    expect(screen.getByRole('radio', { name: /Office helper/ })).toBeDisabled();
    expect(screen.getByText('My helper')).toBeInTheDocument();
  });
  it('requires review before creation and opens a conversation after success', async () => {
    show(); fireEvent.click(await screen.findByRole('radio', { name: /Office helper/ }));
    fireEvent.click(screen.getByRole('button', { name: 'Next' }));
    fireEvent.change(screen.getByLabelText('Display name'), { target: { value: 'New helper' } });
    fireEvent.click(screen.getByRole('button', { name: 'Next' }));
    expect(call).not.toHaveBeenCalledWith('me.self_create.create', expect.anything());
    fireEvent.click(screen.getByRole('button', { name: 'Create AI employee' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Start chatting' }));
    expect(call).toHaveBeenCalledWith('me.self_create.create', { template_id: 'company:helper', revision: 3, display_name: 'New helper' });
    expect(await screen.findByText('Chat destination')).toBeInTheDocument();
  });
  it('requires the exact display name to delete and sends explicit confirmation', async () => {
    employees = [employee]; show(); fireEvent.click(await screen.findByRole('button', { name: 'Delete My helper' }));
    expect(screen.getByRole('dialog')).toHaveTextContent('Conversations and memories remain');
    const remove = screen.getByRole('button', { name: 'Delete permanently' });
    expect(remove).toBeDisabled();
    fireEvent.change(screen.getByLabelText('Type My helper to confirm'), { target: { value: 'my helper' } }); expect(remove).toBeDisabled();
    fireEvent.change(screen.getByLabelText('Type My helper to confirm'), { target: { value: 'My helper' } });
    fireEvent.click(remove);
    await waitFor(() => expect(call).toHaveBeenCalledWith('me.self_create.delete', { agent_name: 'sc-helper', confirm: true }));
  });
  it('keeps deletion errors in the dialog with a plain settings refusal', async () => {
    employees = [employee]; const original = call.getMockImplementation()!;
    call.mockImplementation((method, params) => method === 'me.self_create.delete' ? Promise.reject({ code: 'self_create_retry' }) : original(method, params));
    show(); fireEvent.click(await screen.findByRole('button', { name: 'Delete My helper' }));
    fireEvent.change(screen.getByLabelText('Type My helper to confirm'), { target: { value: 'My helper' } });
    fireEvent.click(screen.getByRole('button', { name: 'Delete permanently' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Deletion was refused');
    expect(screen.getByRole('dialog')).toBeInTheDocument();
  });
  it('shows company quota and disabled states', async () => {
    currentStatus = { ...status, company_seats_full: true }; show();
    expect(await screen.findByText('The company has no AI employee seats left. Contact your administrator.')).toBeInTheDocument();
    expect(screen.getByRole('radio', { name: /Office helper/ })).toBeDisabled();
  });
  it('refuses direct access for admins without calling member RPCs', async () => {
    useAuthStore.setState({ user: { id: 'admin', role: 'admin' } as never }); show();
    expect(await screen.findByText('Chat destination')).toBeInTheDocument(); expect(call).not.toHaveBeenCalled();
  });
});

describe('SelfCreatePage additional states', () => {
  it('keeps existing employees deletable when creation is disabled', async () => {
    currentStatus = { ...status, available: false }; employees = [employee]; show();
    expect(await screen.findByText('Your administrator has disabled member self-creation.')).toBeInTheDocument();
    expect(screen.queryByRole('radio')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Delete My helper' })).toBeEnabled();
  });
  it('shows no-open-template and load failure states', async () => {
    const original = call.getMockImplementation()!;
    call.mockImplementation((method, params) => method === 'me.self_create.templates' ? Promise.resolve([]) : original(method, params));
    show(); expect(await screen.findByText('Your administrator has not opened any templates yet.')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Next' })).toBeDisabled();
    call.mockRejectedValue({ code: 'self_create_retry' });
    fireEvent.click(screen.getByRole('button', { name: 'Reload' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('This action could not be completed.');
  });
  it('rejects control characters and accepts Unicode display names', async () => {
    show(); fireEvent.click(await screen.findByRole('radio', { name: /Office helper/ }));
    fireEvent.click(screen.getByRole('button', { name: 'Next' }));
    const input = screen.getByLabelText('Display name');
    fireEvent.change(input, { target: { value: 'x\u0007' } });
    expect(input).toHaveAttribute('aria-invalid', 'true'); expect(screen.getByRole('button', { name: 'Next' })).toBeDisabled();
    fireEvent.change(input, { target: { value: '嘟嘟🐱' } });
    expect(screen.getByRole('button', { name: 'Next' })).toBeEnabled();
  });
  it.each(['self_create_rate_limited', 'self_create_template_changed', 'self_create_name_invalid'])('shows a localized %s refusal', async code => {
    const original = call.getMockImplementation()!;
    call.mockImplementation((method, params) => method === 'me.self_create.create' ? Promise.reject({ code }) : original(method, params));
    show(); fireEvent.click(await screen.findByRole('radio', { name: /Office helper/ }));
    fireEvent.click(screen.getByRole('button', { name: 'Next' }));
    fireEvent.change(screen.getByLabelText('Display name'), { target: { value: 'New helper' } });
    fireEvent.click(screen.getByRole('button', { name: 'Next' })); fireEvent.click(screen.getByRole('button', { name: 'Create AI employee' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(code === 'self_create_rate_limited' ? '60 minutes' : code === 'self_create_template_changed' ? 'template just changed' : '1 to 64 characters');
    if (code === 'self_create_template_changed') {
      await waitFor(() => expect(call.mock.calls.filter(([method]) => method === 'me.self_create.templates')).toHaveLength(2));
      expect(screen.getByRole('radio', { name: /Office helper/ })).not.toBeChecked();
    }
    if (code === 'self_create_name_invalid') expect(screen.getByLabelText('Display name')).toHaveAttribute('aria-invalid', 'true');
  });
  it('closes the confirmation dialog with Escape without deleting', async () => {
    employees = [employee]; show(); fireEvent.click(await screen.findByRole('button', { name: 'Delete My helper' }));
    await waitFor(() => expect(screen.getByLabelText('Type My helper to confirm')).toHaveFocus());
    fireEvent.keyDown(screen.getByLabelText('Type My helper to confirm'), { key: 'Escape', code: 'Escape' });
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    expect(call.mock.calls.some(([method]) => method === 'me.self_create.delete')).toBe(false);
  });
  it('retains the cleanup warning after deletion', async () => {
    employees = [employee]; const original = call.getMockImplementation()!;
    call.mockImplementation((method, params) => method === 'me.self_create.delete' ? Promise.resolve({ deleted: true, warning: 'self_create_cleanup_pending' }) : original(method, params));
    show(); fireEvent.click(await screen.findByRole('button', { name: 'Delete My helper' }));
    fireEvent.change(screen.getByLabelText('Type My helper to confirm'), { target: { value: 'My helper' } });
    fireEvent.click(screen.getByRole('button', { name: 'Delete permanently' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('cleanup is pending');
  });
});
