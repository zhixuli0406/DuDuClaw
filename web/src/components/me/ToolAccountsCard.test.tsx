import { beforeEach, afterEach, expect, it, vi } from 'vitest';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import { IntlProvider } from 'react-intl';
import { MemoryRouter, useLocation } from 'react-router';
import { mockWsClient } from '@/test/mocks';
import { render, renderWithProviders } from '@/test/render';
import { api, type MemberToolAccount } from '@/lib/api';
import messages from '@/i18n/en.json';
import { ToolAccountsCard } from './ToolAccountsCard';

const account: MemberToolAccount = {
  server: 'notes', display_name: 'Notes', enabled: true, auth_mode: 'member',
  status: 'not_connected', connected: false, agents: [{ agent_id: 'helper', allowed: false }],
};
const connected: MemberToolAccount = { ...account, connected: true, status: 'connected' };
const started = { authorize_url: 'https://tools.example/authorize', state: 'nonce', redirect_uri: 'https://dashboard.example/auth/return', completion: 'redirect' as const };
let rows: MemberToolAccount[];
let closed: boolean;
const replace = vi.fn();
beforeEach(() => {
  vi.restoreAllMocks(); rows = [{ ...account }]; closed = false; replace.mockReset();
  mockWsClient.call.mockReset();
  mockWsClient.call.mockImplementation(async (method: string) => {
    if (method === 'me.tools.list') return { connections: rows };
    if (method === 'me.tools.connect_start') return started;
    if (method === 'me.tools.disconnect') { rows = [account]; return { disconnected: true, provider_revocation: 'accepted' }; }
    if (method === 'me.tools.connect_finish' || method === 'me.tools.connect_paste') { rows = [connected]; return { connected: true }; }
    return {};
  });
  vi.spyOn(window, 'open').mockImplementation(() => ({ get closed() { return closed; }, location: { replace }, close: vi.fn() }) as unknown as Window);
});
afterEach(() => { vi.useRealTimers(); });

it('hides the section when there are no tools', async () => {
  rows = []; renderWithProviders(<ToolAccountsCard />);
  await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('me.tools.list', {}));
  expect(screen.queryByText('Tool accounts')).not.toBeInTheDocument();
});
it('hides the section without eligible member tools', async () => {
  rows = [{ ...connected, auth_mode: 'company' }, { ...connected, server: 'unassigned', agents: [] }, { ...connected, server: 'disabled', enabled: false }];
  renderWithProviders(<ToolAccountsCard />);
  await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('me.tools.list', {}));
  expect(screen.queryByText('Tool accounts')).not.toBeInTheDocument();
});
it('connects through the member RPC and redirects the authorization window', async () => {
  renderWithProviders(<ToolAccountsCard />);
  fireEvent.click(await screen.findByRole('button', { name: 'Connect' }));
  await waitFor(() => expect(replace).toHaveBeenCalledWith(started.authorize_url));
  expect(mockWsClient.call).toHaveBeenCalledWith('me.tools.connect_start', { server: 'notes', redirect_origin: window.location.origin });
  expect(screen.getByLabelText('Address after signing in')).toBeInTheDocument();
  expect(screen.queryByRole('checkbox', { name: /helper/ })).not.toBeInTheDocument();
});
it('shows needs_reauth and offers reconnect without allowing employee consent', async () => {
  rows = [{ ...account, status: 'needs_reauth' }];
  renderWithProviders(<ToolAccountsCard />);
  fireEvent.click(await screen.findByRole('button', { name: 'Sign in again' }));
  await waitFor(() => expect(replace).toHaveBeenCalledWith(started.authorize_url));
  expect(screen.getByText(/Your sign-in has expired/)).toBeInTheDocument();
  expect(screen.queryByRole('checkbox')).not.toBeInTheDocument();
});
it('requires a confirmation tick and lists only employees scoped by the RPC', async () => {
  rows = [connected]; renderWithProviders(<ToolAccountsCard />);
  const employee = await screen.findByRole('checkbox', { name: /helper/ });
  expect(employee).toBeDisabled();
  expect(screen.queryByRole('checkbox', { name: /unassigned|private/ })).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole('checkbox', { name: /I understand/ }));
  expect(employee).toBeEnabled(); fireEvent.click(employee);
  await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('me.tools.consents.set', {
    server: 'notes', agent_id: 'helper', allowed: true, confirm_shared_access: true,
  }));
});
it('allows revoking existing consent without another confirmation tick', async () => {
  rows = [{ ...connected, agents: [{ agent_id: 'helper', allowed: true }] }]; renderWithProviders(<ToolAccountsCard />);
  fireEvent.click(await screen.findByRole('checkbox', { name: /helper/ }));
  await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('me.tools.consents.set', {
    server: 'notes', agent_id: 'helper', allowed: false, confirm_shared_access: false,
  }));
});
it('requires disconnect confirmation and refreshes the disconnected state', async () => {
  rows = [connected]; renderWithProviders(<ToolAccountsCard />);
  fireEvent.click(await screen.findByRole('button', { name: 'Disconnect' }));
  const dialog = await screen.findByRole('dialog');
  expect(mockWsClient.call).not.toHaveBeenCalledWith('me.tools.disconnect', expect.anything());
  fireEvent.click(within(dialog).getByRole('button', { name: 'Disconnect' }));
  await screen.findByRole('button', { name: 'Connect' });
  expect(mockWsClient.call).toHaveBeenCalledWith('me.tools.disconnect', { server: 'notes' });
});
it('keeps stale connections disconnectable without new consent controls', async () => {
  rows = [account, { ...connected, server: 'old', display_name: 'Old', enabled: false, agents: [] }];
  renderWithProviders(<ToolAccountsCard />);
  const old = await screen.findByRole('region', { name: 'Old' });
  expect(within(old).getByRole('button', { name: 'Disconnect' })).toBeEnabled();
  expect(within(old).queryByRole('checkbox')).not.toBeInTheDocument();
});
it('supports blocked popups and the paste callback fallback', async () => {
  vi.mocked(window.open).mockReturnValue(null); renderWithProviders(<ToolAccountsCard />);
  fireEvent.click(await screen.findByRole('button', { name: 'Connect' }));
  expect(await screen.findByRole('link', { name: 'Open authorization window' })).toHaveAttribute('href', started.authorize_url);
  const callback = 'https://dashboard.example/auth/return?state=nonce&code=code';
  fireEvent.change(screen.getByLabelText('Address after signing in'), { target: { value: callback } });
  fireEvent.click(screen.getByRole('button', { name: 'Finish connecting' }));
  await screen.findByText('Connected');
  expect(mockWsClient.call).toHaveBeenCalledWith('me.tools.connect_paste', { server: 'notes', url: callback });
});
function Location() { return <output data-testid="location">{useLocation().search}</output>; }
it('finishes OAuth on return and removes only tool callback parameters', async () => {
  render(<IntlProvider locale="en" messages={messages}><MemoryRouter initialEntries={['/me/connections?tool_state=nonce&tool_server=notes&keep=yes']}><ToolAccountsCard /><Location /></MemoryRouter></IntlProvider>);
  await screen.findByText('Connected');
  expect(mockWsClient.call).toHaveBeenCalledWith('me.tools.connect_finish', { server: 'notes', state: 'nonce' });
  expect(screen.getByTestId('location')).toHaveTextContent('?keep=yes');
});
it('reports unfinished authorization when the window closes', async () => {
  renderWithProviders(<ToolAccountsCard />);
  const button = await screen.findByRole('button', { name: 'Connect' });
  vi.useFakeTimers(); fireEvent.click(button);
  await act(async () => { await Promise.resolve(); }); closed = true;
  await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
  expect(screen.getByText('Authorization was not completed. You can try again.')).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Connect' })).toBeEnabled();
});
it('shows a retryable list error', async () => {
  vi.spyOn(api.me.tools, 'list').mockRejectedValueOnce(new Error('Unavailable'));
  renderWithProviders(<ToolAccountsCard />);
  expect(await screen.findByRole('alert')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Try again' }));
  await screen.findByRole('button', { name: 'Connect' });
});
