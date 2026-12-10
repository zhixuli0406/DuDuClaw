import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { IntlProvider } from 'react-intl';
import { MemoryRouter, useSearchParams } from 'react-router';
import en from '@/i18n/en.json';
import { mockWsClient } from '@/test/mocks';
import { useAuthStore } from '@/stores/auth-store';
import { useSystemStore } from '@/stores/system-store';
import type { CompanyToolsList, CompanyToolSource } from '@/lib/api';
import { CompanyToolsPage, companyToolsTab } from './CompanyToolsPage';

vi.mock('@/components/mcp/McpRegistryTab', () => ({ McpRegistryTab: () => <div>Registry search</div> }));
vi.mock('./McpPage', () => ({ ImportFromUrlDialog: () => <div role="dialog">Import URL</div> }));

vi.mock('./GoogleIntegrationPage', () => ({ GoogleIntegrationPage: () => <div>Google settings content</div> }));
vi.mock('./OdooPage', () => ({ OdooPage: () => <div>Odoo settings content</div> }));
vi.mock('./McpKeysPage', () => ({ McpKeysPage: () => <div>Keys settings content</div> }));
vi.mock('./IdentityPage', () => ({ IdentityPage: () => <div>Identity settings content</div> }));

const baseSource: CompanyToolSource = {
  server: 'notes', display_name: 'Notes', kind: 'stdio', enabled: true, auth_mode: 'company',
  default_policy: 'ask_all', origin: 'manual', assigned_agents: [], fingerprint_mismatch_agents: [],
  tools_seen_at: null, tool_count: null, platform_supported: true,
};
let data: CompanyToolsList;
function LocationProbe() {
  const [params] = useSearchParams();
  return <output data-testid="query">{params.toString()}</output>;
}
function mount(entry = '/manage/tools') {
  return render(<IntlProvider locale="en" messages={en}><MemoryRouter initialEntries={[entry]}><CompanyToolsPage /><LocationProbe /></MemoryRouter></IntlProvider>);
}
const called = (method: string) => mockWsClient.call.mock.calls.filter(([m]) => m === method);

beforeEach(() => {
  vi.clearAllMocks();
  useAuthStore.setState({ user: { id: 'admin', email: 'admin@example.test', display_name: 'Admin', role: 'admin', status: 'active' } });
  useSystemStore.setState({ status: null });
  data = { builtin: [{ name: 'google', enabled: true }, { name: 'github', enabled: false }, { name: 'odoo', enabled: true }], sources: [{ ...baseSource, assigned_agents: [] }], catalog: [], registry_state: 'ok' };
  mockWsClient.call.mockImplementation(async (method: string, params?: Record<string, unknown>) => {
    if (method === 'company_tools.list') return structuredClone(data);
    if (method === 'agents.list') return { agents: [{ name: 'sam', display_name: 'Sam' }, { name: 'lee', display_name: 'Lee' }] };
    if (method === 'company_tools.set_auth_mode') { data.sources[0].auth_mode = params?.auth_mode as CompanyToolSource['auth_mode']; return { success: true }; }
    if (method === 'company_tools.reconfirm') { data.sources[0].fingerprint_mismatch_agents = []; return { success: true }; }
    if (method === 'company_tools.disable') { data.sources[0].enabled = false; return { success: true }; }
    if (method === 'company_tools.enable') { data.sources[0].enabled = true; return { success: true }; }
    if (method === 'company_tools.assign') { data.sources[0].assigned_agents.push(String(params?.agent_id)); return { success: true }; }
    if (method === 'company_tools.unassign') { data.sources[0].assigned_agents = []; return { success: true }; }
    return { success: true };
  });
});

describe('CompanyToolsPage', () => {
  it('renders three list sections and built-in integrations', async () => {
    mount();
    expect(await screen.findByRole('heading', { name: 'Built-in integrations' })).toBeInTheDocument();
    expect(screen.getByRole('heading', { name: /Added tools/ })).toBeInTheDocument();
    expect(screen.getByRole('heading', { name: 'Available tools' })).toBeInTheDocument();
    expect(screen.getByText('Google Workspace')).toBeInTheDocument();
    expect(screen.getByText('GitHub')).toBeInTheDocument();
    expect(screen.getByText('Registry search')).toBeInTheDocument();
  });

  it('sorts changed settings first and keeps unsupported tools visible', async () => {
    data.sources.push({ ...baseSource, server: 'changed', display_name: 'Changed tool', fingerprint_mismatch_agents: ['sam'] }, { ...baseSource, server: 'unix', display_name: 'Unix tool', platform_supported: false });
    mount();
    const table = await screen.findByRole('table');
    expect(within(table).getAllByRole('row')[1]).toHaveTextContent('Changed tool');
    expect(within(table).getByText('Unsupported platform')).toBeInTheDocument();
  });

  it('disables and enables a source from its drawer', async () => {
    const user = userEvent.setup(); mount();
    await user.click((await screen.findAllByRole('button', { name: 'Notes' }))[0]);
    const toggle = await screen.findByRole('switch', { name: 'Enable this tool' });
    await user.click(toggle);
    await waitFor(() => expect(toggle).toHaveAttribute('aria-checked', 'false'));
    expect(called('company_tools.disable')[0][1]).toEqual({ server: 'notes' });
    await user.click(toggle);
    await waitFor(() => expect(toggle).toHaveAttribute('aria-checked', 'true'));
    expect(called('company_tools.enable')[0][1]).toEqual({ server: 'notes' });
  });

  it('assigns selected employees and can unassign them', async () => {
    const user = userEvent.setup(); mount();
    await user.click((await screen.findAllByRole('button', { name: 'Notes' }))[0]);
    await user.click(await screen.findByRole('button', { name: 'Assign AI employees' }));
    await user.click(await screen.findByRole('checkbox', { name: 'Sam' }));
    await user.click(screen.getByRole('button', { name: 'Assign AI employees 1' }));
    await screen.findByText(/Successfully assigned:/);
    expect(called('company_tools.assign')[0][1]).toEqual({ server: 'notes', agent_id: 'sam' });
    const dialog = screen.getByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: 'Close' }));
    await user.click(await screen.findByRole('button', { name: 'Unassign Sam' }));
    await waitFor(() => expect(called('company_tools.unassign')).toHaveLength(1));
  });

  it('keeps partial assignments and retries only failed employees', async () => {
    const original = mockWsClient.call.getMockImplementation()!;
    let fail = true;
    mockWsClient.call.mockImplementation(async (method: string, params?: Record<string, unknown>) => {
      if (method === 'company_tools.assign' && params?.agent_id === 'lee' && fail) throw new Error('Unavailable');
      return original(method, params);
    });
    const user = userEvent.setup(); mount();
    await user.click((await screen.findAllByRole('button', { name: 'Notes' }))[0]);
    await user.click(await screen.findByRole('button', { name: 'Assign AI employees' }));
    await user.click(await screen.findByRole('checkbox', { name: 'Sam' }));
    await user.click(screen.getByRole('checkbox', { name: 'Lee' }));
    await user.click(screen.getByRole('button', { name: 'Assign AI employees 2' }));
    await screen.findByRole('alert');
    expect(screen.getByText(/Successfully assigned:/)).toBeInTheDocument();
    fail = false;
    await user.click(screen.getByRole('button', { name: 'Assign AI employees 1' }));
    await waitFor(() => expect(called('company_tools.assign')).toHaveLength(3));
    expect(called('company_tools.assign').filter(([, p]) => (p as { agent_id: string }).agent_id === 'sam')).toHaveLength(1);
  });

  it('shows empty and filtered empty states', async () => {
    data.sources = []; mount();
    expect(await screen.findByText('No tools added yet')).toBeInTheDocument();
    expect(screen.getByText(/No recommendations available/)).toBeInTheDocument();
    await userEvent.type(screen.getByRole('searchbox', { name: 'Search added tools' }), 'unknown');
    expect(screen.getByText('No matching tools')).toBeInTheDocument();
  });

  it.each(['missing', 'unreadable', 'migration_failed'] as const)('shows the %s registry banner and blocks adding tools', async state => {
    data.registry_state = state; data.sources = []; mount();
    expect(await screen.findByRole('alert')).toHaveTextContent('All third-party tools are paused.');
    expect(screen.getByRole('button', { name: 'Add a tool' })).toBeDisabled();
    expect(screen.queryByText('Registry search')).not.toBeInTheDocument();
    expect(screen.getByText('Google Workspace')).toBeInTheDocument();
  });

  it('requires explicit confirmation before rebuilding a missing registry', async () => {
    data.registry_state = 'missing'; data.sources = [];
    const user = userEvent.setup(); mount();
    await user.click(await screen.findByRole('button', { name: 'Rebuild list' }));
    const dialog = await screen.findByRole('dialog');
    const rebuild = within(dialog).getByRole('button', { name: 'Rebuild list' });
    expect(rebuild).toBeDisabled();
    await user.click(within(dialog).getByRole('checkbox'));
    await user.click(rebuild);
    await waitFor(() => expect(called('company_tools.rebuild')[0][1]).toEqual({ confirmed: true }));
  });

  it('shows a retryable load error', async () => {
    mockWsClient.call.mockRejectedValueOnce(new Error('Unavailable'));
    const user = userEvent.setup(); mount();
    await screen.findByRole('alert');
    await user.click(screen.getByRole('button', { name: 'Retry' }));
    expect(await screen.findByRole('heading', { name: 'Built-in integrations' })).toBeInTheDocument();
  });

  it('shows mutation failures without changing the enabled switch', async () => {
    const original = mockWsClient.call.getMockImplementation()!;
    mockWsClient.call.mockImplementation(async (method: string, params?: unknown) => {
      if (method === 'company_tools.disable') throw new Error('Unavailable');
      return original(method, params);
    });
    const user = userEvent.setup(); mount();
    await user.click((await screen.findAllByRole('button', { name: 'Notes' }))[0]);
    await user.click(await screen.findByRole('switch'));
    await screen.findByRole('alert');
    expect(screen.getByRole('switch')).toHaveAttribute('aria-checked', 'true');
  });

  it('enables a catalog tool before optional assignment', async () => {
    data.catalog = [{ id: 'notes', name: 'Notes', description: 'Take notes', category: 'data', remote: false, required_env: ['API_KEY'], requires_oauth: false }];
    data.sources = [];
    const original = mockWsClient.call.getMockImplementation()!;
    mockWsClient.call.mockImplementation(async (method: string, params?: unknown) => {
      if (method === 'mcp.list') return { agents: [], catalog: [{ ...data.catalog[0], default_def: { command: 'notes', args: [], env: { API_KEY: 'not_set' } } }] };
      if (method === 'company_tools.enable') { data.sources = [{ ...baseSource }]; return { success: true }; }
      return original(method, params);
    });
    const user = userEvent.setup(); mount();
    await user.click(await screen.findByRole('button', { name: 'Add Notes' }));
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByRole('button', { name: 'Enable' })).toBeDisabled();
    expect(within(dialog).getByLabelText('API_KEY')).toHaveAttribute('type', 'password');
    await user.type(within(dialog).getByLabelText('API_KEY'), 'typed-secret');
    await user.click(within(dialog).getByRole('button', { name: 'Enable' }));
    await screen.findByRole('checkbox', { name: 'Sam' });
    expect(called('company_tools.enable')[0][1]).toMatchObject({ server: 'notes', kind: 'stdio', definition: { env: { API_KEY: 'typed-secret' } } });
    expect(called('company_tools.assign')).toHaveLength(0);
  });

  it('hides member columns in personal edition', async () => {
    useSystemStore.setState({ status: { edition_profile: 'personal' } as NonNullable<ReturnType<typeof useSystemStore.getState>['status']> });
    mount();
    await screen.findByRole('table');
    expect(screen.getByRole('heading', { name: 'Tools' })).toBeInTheDocument();
    expect(screen.queryByRole('columnheader', { name: 'Members connected' })).not.toBeInTheDocument();
    expect(screen.queryByRole('columnheader', { name: 'Account access' })).not.toBeInTheDocument();
  });

  it('accepts an explicit definition for migrated local assignments and rejects masked secrets', async () => {
    data.sources[0].origin = 'migrated';
    const user = userEvent.setup(); mount();
    await user.click((await screen.findAllByRole('button', { name: 'Notes' }))[0]);
    await user.click(await screen.findByRole('button', { name: 'Assign AI employees' }));
    await user.click(await screen.findByRole('checkbox', { name: 'Sam' }));
    await user.click(screen.getByText('Local tool launch settings'));
    const input = screen.getByRole('textbox', { name: 'Local tool launch settings' });
    const definition = { command: 'notes', args: [], env: { API_KEY: 'reference' } };
    // Paste JSON as a single value; userEvent.type interprets braces as key syntax.
    await user.click(input);
    await user.paste(JSON.stringify(definition));
    await user.click(screen.getByRole('button', { name: 'Assign AI employees 1' }));
    await screen.findByRole('alert');
    expect(called('company_tools.assign')).toHaveLength(0);
    await user.clear(input);
    await user.click(input);
    definition.env.API_KEY = 'fresh-secret';
    await user.paste(JSON.stringify(definition));
    await user.click(screen.getByRole('button', { name: 'Assign AI employees 1' }));
    await waitFor(() => expect(called('company_tools.assign')[0][1]).toEqual({ server: 'notes', agent_id: 'sam', definition }));
  });

  it('requires shared-risk acknowledgement before switching to company auth', async () => {
    data.sources[0] = { ...baseSource, kind: 'remote', auth_mode: 'member' };
    const user = userEvent.setup(); mount();
    await user.click((await screen.findAllByRole('button', { name: 'Notes' }))[0]);
    await user.click(screen.getByRole('radio', { name: 'Company account' }));
    const save = screen.getByRole('button', { name: 'Save and sign in' });
    expect(save).toBeDisabled();
    expect(called('company_tools.set_auth_mode')).toHaveLength(0);
    await user.click(screen.getByRole('checkbox', { name: /I understand that everyone/ }));
    await user.click(save);
    await waitFor(() => expect(called('company_tools.set_auth_mode')[0][1]).toEqual({ server: 'notes', auth_mode: 'company', acknowledge_shared_risk: true }));
    expect(await screen.findByRole('heading', { name: 'Connect remote MCP server' })).toBeInTheDocument();
  });

  it('switches back to member auth without shared-risk acknowledgement', async () => {
    data.sources[0].kind = 'remote';
    const user = userEvent.setup(); mount();
    await user.click((await screen.findAllByRole('button', { name: 'Notes' }))[0]);
    await user.click(screen.getByRole('radio', { name: 'Each member' }));
    await user.click(screen.getByRole('button', { name: 'Save account access' }));
    await waitFor(() => expect(called('company_tools.set_auth_mode')[0][1]).toEqual({ server: 'notes', auth_mode: 'member', acknowledge_shared_risk: false }));
    expect((await screen.findAllByRole('link', { name: 'My connections' }))[0]).toBeInTheDocument();
  });

  it('hides member options and identity in personal edition, including remote setup', async () => {
    useSystemStore.setState({ status: { edition_profile: 'personal' } as NonNullable<ReturnType<typeof useSystemStore.getState>['status']> });
    data.sources[0].kind = 'remote';
    const user = userEvent.setup(); mount();
    await user.click((await screen.findAllByRole('button', { name: 'Notes' }))[0]);
    expect(screen.queryByRole('radio', { name: 'Each member' })).not.toBeInTheDocument();
    expect(screen.queryByRole('tab', { name: 'Identity' })).not.toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Close' }));
    await user.click(screen.getByRole('button', { name: 'Connect a server' }));
    expect(screen.queryByRole('radio', { name: 'Each member' })).not.toBeInTheDocument();
    expect(screen.queryByText('Target employee')).not.toBeInTheDocument();
  });

  it('connects a remote tool at company level without choosing an employee', async () => {
    const user = userEvent.setup(); mount();
    await user.click(await screen.findByRole('button', { name: 'Connect a server' }));
    const dialog = screen.getByRole('dialog');
    await user.type(within(dialog).getByLabelText('Server Name'), 'remote-notes');
    await user.type(within(dialog).getByLabelText('Server URL'), 'https://example.test/mcp');
    await user.click(within(dialog).getByRole('button', { name: 'Sign in' }));
    await waitFor(() => expect(called('company_tools.enable')[0][1]).toMatchObject({ server: 'remote-notes', kind: 'remote', auth_mode: 'member', definition: { url: 'https://example.test/mcp', auth: 'oauth' } }));
    expect(called('company_tools.enable')[0][1]).not.toHaveProperty('agent_id');
    expect(called('mcp.remote_connect')).toHaveLength(0);
  });

  it('reconfirms the reviewed fingerprint for the affected employee only', async () => {
    data.sources[0] = { ...baseSource, assigned_agents: ['sam', 'lee'], fingerprint_mismatch_agents: ['sam'], current_fingerprints: { sam: 'reviewed-fingerprint' } };
    const user = userEvent.setup(); mount();
    await user.click((await screen.findAllByRole('button', { name: 'Notes' }))[0]);
    await user.click(screen.getByRole('button', { name: 'Review current settings' }));
    expect(screen.getByRole('button', { name: 'Confirm current settings' })).toBeDisabled();
    await user.click(screen.getByRole('checkbox', { name: 'I have reviewed and approve the current tool settings' }));
    await user.click(screen.getByRole('button', { name: 'Confirm current settings' }));
    await waitFor(() => expect(called('company_tools.reconfirm')[0][1]).toEqual({ server: 'notes', agent_id: 'sam', fingerprint: 'reviewed-fingerprint' }));
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Review current settings' })).not.toBeInTheDocument());
  });

  it('keeps fingerprint mismatch blocked when reconfirmation fails', async () => {
    data.sources[0] = { ...baseSource, assigned_agents: ['sam'], fingerprint_mismatch_agents: ['sam'], current_fingerprints: { sam: 'old-fingerprint' } };
    const original = mockWsClient.call.getMockImplementation()!;
    mockWsClient.call.mockImplementation(async (method: string, params?: Record<string, unknown>) => {
      if (method === 'company_tools.reconfirm') throw new Error('Definition changed again');
      return original(method, params);
    });
    const user = userEvent.setup(); mount();
    await user.click((await screen.findAllByRole('button', { name: 'Notes' }))[0]);
    await user.click(screen.getByRole('button', { name: 'Review current settings' }));
    await user.click(screen.getByRole('checkbox', { name: 'I have reviewed and approve the current tool settings' }));
    await user.click(screen.getByRole('button', { name: 'Confirm current settings' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Definition changed again');
    expect(screen.getByRole('button', { name: 'Fetch tool list' })).toBeDisabled();
  });

  it('does not offer reconfirmation without a readable current fingerprint', async () => {
    data.sources[0].fingerprint_mismatch_agents = ['sam']; mount();
    await userEvent.click((await screen.findAllByRole('button', { name: 'Notes' }))[0]);
    expect(screen.getByRole('button', { name: 'Review current settings' })).toBeDisabled();
  });

  it.each([['google', 'Google settings content'], ['odoo', 'Odoo settings content'], ['keys', 'Keys settings content'], ['identity', 'Identity settings content']])('maps ?tab=%s to its existing content', async (tab, content) => {
    mount(`/manage/tools?tab=${tab}`);
    expect(await screen.findByText(content)).toBeInTheDocument();
    expect(screen.queryByText('Registry search')).not.toBeInTheDocument();
  });

  it.each(['tools', 'mcp', 'github', 'notion', 'unknown'])('maps %s to the tools tab', async tab => {
    mount(`/manage/tools?tab=${tab}`);
    expect(await screen.findByText('Registry search')).toBeInTheDocument();
    expect(companyToolsTab(tab, false)).toBe('tools');
  });

  it('falls back to tools for personal identity links and preserves URL state when changing tabs', async () => {
    useSystemStore.setState({ status: { edition_profile: 'personal' } as NonNullable<ReturnType<typeof useSystemStore.getState>['status']> });
    const user = userEvent.setup(); mount('/manage/tools?tab=identity&view=catalog');
    await screen.findByText('Registry search');
    await user.click(screen.getByRole('tab', { name: 'Google' }));
    expect(await screen.findByText('Google settings content')).toBeInTheDocument();
    expect(screen.getByTestId('query')).toHaveTextContent('tab=google&view=catalog');
  });

  it('does not fetch admin data for other roles', () => {
    useAuthStore.setState({ user: null }); mount();
    expect(screen.getByRole('alert')).toHaveTextContent('Only administrators');
    expect(called('company_tools.list')).toHaveLength(0);
  });
});
