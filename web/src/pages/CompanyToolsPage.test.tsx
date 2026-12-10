import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { IntlProvider } from 'react-intl';
import { MemoryRouter } from 'react-router';
import en from '@/i18n/en.json';
import { mockWsClient } from '@/test/mocks';
import { useAuthStore } from '@/stores/auth-store';
import { useSystemStore } from '@/stores/system-store';
import type { CompanyToolsList, CompanyToolSource } from '@/lib/api';
import { CompanyToolsPage } from './CompanyToolsPage';

vi.mock('@/components/mcp/McpRegistryTab', () => ({ McpRegistryTab: () => <div>Registry search</div> }));
vi.mock('./McpPage', () => ({ ImportFromUrlDialog: () => <div role="dialog">Import URL</div> }));

const baseSource: CompanyToolSource = {
  server: 'notes', display_name: 'Notes', kind: 'stdio', enabled: true, auth_mode: 'company',
  default_policy: 'ask_all', origin: 'manual', assigned_agents: [], fingerprint_mismatch_agents: [],
  tools_seen_at: null, tool_count: null, platform_supported: true,
};
let data: CompanyToolsList;
function mount() {
  return render(<IntlProvider locale="en" messages={en}><MemoryRouter><CompanyToolsPage /></MemoryRouter></IntlProvider>);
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

  it('does not fetch admin data for other roles', () => {
    useAuthStore.setState({ user: null }); mount();
    expect(screen.getByRole('alert')).toHaveTextContent('Only administrators');
    expect(called('company_tools.list')).toHaveLength(0);
  });
});
