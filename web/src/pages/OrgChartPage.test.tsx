import { mockWsClient } from '@/test/mocks';
import { mockCallableGrants } from '@/test/callable-grants';
import { useSystemStore } from '@/stores/system-store';
import { useOrgChartStore } from '@/stores/org-chart-store';
import type { OrgChartResult } from '@/lib/api';
import { useAgentsStore } from '@/stores/agents-store';
import type { ReactElement } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import { api } from '@/lib/api';
import { toast } from '@/lib/toast';
import { renderWithProviders } from '@/test/render';
import { useAuthStore } from '@/stores/auth-store';
import { useConnectionStore } from '@/stores/connection-store';
import type { OrgChartAgent } from '@/lib/api';
import { OrgChartPage } from './OrgChartPage';

const panel = vi.hoisted(() => ({ setPanel: vi.fn(), clearPanel: vi.fn(), setSheetOpen: vi.fn() }));
vi.mock('@/components/ui', () => ({ usePanel: () => panel }));

const chart = vi.hoisted(() => vi.fn());
vi.mock('@/components/OrgChart', () => ({
  OrgChart: (props: { agents: OrgChartAgent[]; onNodeClick?: unknown }) => {
    chart(props);
    return <div>{props.agents.map(a => <span key={a.name}>{a.display_name}</span>)}</div>;
  },
}));

const structure = [{ name: 'finance', display_name: 'Finance assistant', department: 'Finance',
  role: 'specialist', status: 'active', icon: '', reports_to: '' }] satisfies OrgChartAgent[];

beforeEach(() => {
  vi.clearAllMocks();
  localStorage.clear();
  useSystemStore.setState({ status: null });
  useOrgChartStore.getState().reset();
  vi.spyOn(api.agents, 'callable').mockResolvedValue({ agents: structure.map(a => ({ ...a, selectable: true, via: 'binding' })), default_agent: null } as never);
  useAuthStore.setState({ user: { id: 'employee-one', email: 'one@test.invalid', display_name: 'Reader',
    role: 'employee', status: 'active' }, bindings: [] });
  useConnectionStore.setState({ state: 'authenticated' });
  mockWsClient.call.mockResolvedValue({ agents: structure });
});

describe('employee organization chart', () => {
  it('uses the structural endpoint without requesting agent configuration or exposing actions', async () => {
    renderWithProviders(<OrgChartPage />);
    expect(await screen.findByText('Finance assistant')).toBeInTheDocument();
    expect(mockWsClient.call).toHaveBeenCalledWith('agents.org_chart', {});
    expect(mockWsClient.call.mock.calls.some(([method]) => ['agents.list', 'agents.inspect'].includes(String(method)))).toBe(false);
    expect(chart.mock.calls.at(-1)?.[0].onNodeClick).toBeUndefined();
    expect(screen.queryByRole('link')).not.toBeInTheDocument();
  });

  it('shows a failure instead of treating a rejected read as an empty organization', async () => {
    mockWsClient.call.mockRejectedValueOnce(new Error('Organization is unavailable'));
    renderWithProviders(<OrgChartPage />);
    expect(await screen.findByRole('alert')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Try again' })).toBeInTheDocument();
    expect(chart).not.toHaveBeenCalled();
  });

  it('drops structure on disconnect and reloads after authentication', async () => {
    renderWithProviders(<OrgChartPage />);
    await screen.findByText('Finance assistant');
    act(() => useConnectionStore.setState({ state: 'disconnected' }));
    expect(screen.queryByText('Finance assistant')).not.toBeInTheDocument();
    expect(mockWsClient.call.mock.calls.filter(([method]) => method === 'agents.org_chart')).toHaveLength(1);
    act(() => useConnectionStore.setState({ state: 'authenticated' }));
    await waitFor(() => expect(mockWsClient.call.mock.calls.filter(([method]) => method === 'agents.org_chart')).toHaveLength(2));
  });

  it('discards an old account response after switching accounts', async () => {
    let resolveOld!: (value: unknown) => void;
    mockWsClient.call.mockImplementationOnce(() => new Promise(resolve => { resolveOld = resolve; }));
    mockWsClient.call.mockResolvedValueOnce({ agents: [] });
    renderWithProviders(<OrgChartPage />);
    await waitFor(() => expect(mockWsClient.call.mock.calls.filter(([method]) => method === 'agents.org_chart')).toHaveLength(1));
    act(() => useAuthStore.setState(s => ({ user: { ...s.user!, id: 'employee-two' } })));
    await waitFor(() => expect(mockWsClient.call.mock.calls.filter(([method]) => method === 'agents.org_chart')).toHaveLength(2));
    await act(async () => resolveOld({ agents: structure }));
    expect(screen.queryByText('Finance assistant')).not.toBeInTheDocument();
  });
});

it('clears a selected manager panel and fences retained pause/resume callbacks after revocation', async () => {
  useAuthStore.setState({ user: { id: 'manager', role: 'manager', status: 'active' } } as never);
  mockCallableGrants(['finance']);
  useAgentsStore.setState({ agents: structure, loaded: true, loading: false } as never);
  renderWithProviders(<OrgChartPage />);
  await screen.findByText('Finance assistant');
  act(() => chart.mock.calls.at(-1)![0].onNodeClick('finance'));
  const content = panel.setPanel.mock.calls.at(-1)![0].content as ReactElement<{
    onPause: () => Promise<void>; onResume: () => Promise<void>;
  }>;
  panel.clearPanel.mockClear();
  await act(async () => {
    mockCallableGrants([]);
    await content.props.onPause();
    await content.props.onResume();
  });
  expect(panel.clearPanel).toHaveBeenCalled();
  expect(panel.setSheetOpen).toHaveBeenLastCalledWith(false);
  expect(mockWsClient.call.mock.calls.some(([m]) => m === 'agents.pause' || m === 'agents.resume')).toBe(false);
});

describe('org chart editing (RM-027)', () => {
  const roster = [
    { name: 'main', display_name: 'Main bot', role: 'main', status: 'active', icon: '', reports_to: '', department: '' },
    { name: 'finance', display_name: 'Finance assistant', role: 'specialist', status: 'active', icon: '', reports_to: '', department: 'Finance' },
  ];
  const waitingRow = (over: Record<string, unknown> = {}) => ({
    approval_id: 'a1', agent_id: 'finance', before: { reports_to: '', department: 'Finance' },
    after: { reports_to: 'main', department: 'Finance' }, base: 'h', stale: false, proposer: 'manager',
    proposer_email: 'm@test.invalid', reason: '', created_at: new Date().toISOString(), expires_at: null, ...over,
  });
  let pending: unknown[] = [];
  let currentRoster: typeof roster = roster;

  beforeEach(() => {
    pending = [];
    currentRoster = roster;
    useAuthStore.setState({ user: { id: 'manager', email: 'm@test.invalid', role: 'manager', status: 'active' } } as never);
    mockCallableGrants(['main', 'finance']);
    useAgentsStore.setState({ agents: roster, loaded: true, loading: false } as never);
    mockWsClient.call.mockImplementation(async (method: string) => {
      if (method === 'org.pending_changes') return { count: pending.length, pending };
      if (method === 'org.placement') return { agent_id: 'finance', placement: { reports_to: '', department: 'Finance' }, source: 'authority', mirror_drift: false, base: 'b1' };
      if (method === 'departments.list') return { departments: [] };
      return { agents: currentRoster };
    });
  });

  it('badges a node with a waiting change and lists it in the 待核准 table as 待核准', async () => {
    pending = [waitingRow()];
    renderWithProviders(<OrgChartPage />);
    const table = await screen.findByRole('table');
    expect(within(table).getByText('Finance assistant：manager Top level (no manager) → Main bot')).toBeInTheDocument();
    expect(within(table).getByText('Pending approval')).toBeInTheDocument();
    expect(within(table).getByText('m@test.invalid (you)')).toBeInTheDocument();
    await waitFor(() => expect(chart.mock.calls.at(-1)![0].pendingNames).toEqual(new Set(['finance'])));
  });

  it('shows a request made against a moved position as needing a new request', async () => {
    pending = [waitingRow({ stale: true })];
    renderWithProviders(<OrgChartPage />);
    const table = await screen.findByRole('table');
    expect(within(table).getByText('Resubmit needed')).toHaveAttribute('title', 'The organization has changed since this request. Please submit a new one.');
  });

  it('moves a request that left the waiting list to 已同意 once the employee sits where it asked', async () => {
    pending = [waitingRow()];
    renderWithProviders(<OrgChartPage />);
    await screen.findByRole('table');
    act(() => chart.mock.calls.at(-1)![0].onNodeClick('finance'));
    const content = panel.setPanel.mock.calls.at(-1)![0].content as ReactElement<{ placement: ReactElement<{ onChanged: () => void }> }>;
    pending = [];
    currentRoster = [roster[0], { ...roster[1], reports_to: 'main' }];
    await act(async () => content.props.placement.props.onChanged());
    expect(await within(await screen.findByRole('table')).findByText('Approved')).toBeInTheDocument();
  });

  it('hides other people’s waiting requests from a manager', async () => {
    pending = [waitingRow({ proposer: 'someone-else', proposer_email: 'x@test.invalid' })];
    renderWithProviders(<OrgChartPage />);
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('org.pending_changes', {}));
    expect(screen.queryByRole('table')).not.toBeInTheDocument();
  });

  it('opens 調整位置 for the selected node with the manager pre-set when a node is dropped on another', async () => {
    renderWithProviders(<OrgChartPage />);
    await screen.findByText('Finance assistant');
    act(() => chart.mock.calls.at(-1)![0].onReparent('finance', 'main'));
    expect(panel.setSheetOpen).toHaveBeenLastCalledWith(true);
    const content = panel.setPanel.mock.calls.at(-1)![0].content as ReactElement<{
      placement: ReactElement<{ draft: unknown; isAdmin: boolean }>;
    }>;
    expect(content.props.placement.props.draft).toMatchObject({ agent: 'finance', manager: 'main' });
    expect(content.props.placement.props.isAdmin).toBe(false);

    renderWithProviders(content);
    expect(await screen.findByLabelText('Manager')).toHaveValue('main');
    expect(screen.getByRole('button', { name: 'Submit request' })).toBeEnabled();
    // Dropping only proposes: nothing is sent until the form is submitted.
    expect(mockWsClient.call.mock.calls.some(([m]) => m === 'org.propose_change' || m === 'org.apply_change')).toBe(false);
  });

  it('lets an admin drag too and applies through the confirmation', async () => {
    useAuthStore.setState({ user: { id: 'admin', email: 'a@test.invalid', role: 'admin', status: 'active' } } as never);
    mockCallableGrants(['main', 'finance']);
    renderWithProviders(<OrgChartPage />);
    await screen.findByText('Finance assistant');
    expect(typeof chart.mock.calls.at(-1)![0].onReparent).toBe('function');
    act(() => chart.mock.calls.at(-1)![0].onReparent('finance', 'main'));
    const content = panel.setPanel.mock.calls.at(-1)![0].content as ReactElement<{ placement: ReactElement<{ isAdmin: boolean }> }>;
    expect(content.props.placement.props.isAdmin).toBe(true);
    renderWithProviders(content);
    expect(await screen.findByRole('button', { name: 'Apply change' })).toBeEnabled();
  });
});


describe('enterprise merged organization chart (RM-215)', () => {
  const result: OrgChartResult = {
    scope: 'department', scope_valid: true, departments: [{ name: 'Finance' }],
    people: [{ id: 'employee-one', display_name: 'Reader', role: 'employee', department: 'Finance', manager_id: 'ancestor', is_self: true }],
    people_stubs: [{ id: 'ancestor', display_name: 'Outside manager', role: 'manager' }],
    agents: [{ ...structure[0], kind: 'avatar', owner_user_id: 'employee-one', responsible_user_ids: [] }],
    agent_stubs: [{ name: 'outside-ai', role: 'main' }],
  };
  beforeEach(() => {
    useSystemStore.setState({ status: { edition_profile: 'enterprise' } as never });
    vi.spyOn(api.org, 'chart').mockResolvedValue(result);
    vi.spyOn(api.org, 'pendingChanges').mockResolvedValue({ pending: [], count: 0 } as never);
  });

  it.each(['employee', 'manager', 'admin'] as const)('renders people, ancestors and owned AI for %s using org.chart', async role => {
    useAuthStore.setState({ user: { id: 'employee-one', role, status: 'active' } } as never);
    renderWithProviders(<OrgChartPage />);
    const tree = await screen.findByRole('tree', { name: 'Finance' });
    expect(within(tree).getByRole('treeitem', { name: 'Reader' })).toBeInTheDocument();
    const stub = within(tree).getByRole('treeitem', { name: 'Outside manager' });
    expect(within(stub).queryByRole('button', { name: /Outside manager/ })).toBeInTheDocument(); // Collapse only; the ancestor has no selection action.
    expect(within(tree).getByText('Avatar')).toBeInTheDocument();
    expect(within(tree).getByText('Finance assistant')).toBeInTheDocument();
    expect(api.org.chart).toHaveBeenCalled();
    expect(mockWsClient.call.mock.calls.some(([method]) => method === 'agents.org_chart')).toBe(false);
    if (role === 'employee') expect(mockWsClient.call.mock.calls.some(([method]) => method === 'agents.list')).toBe(false);
  });

  it('explains own-only visibility even when there are no chart nodes', async () => {
    vi.mocked(api.org.chart).mockResolvedValue({ ...result, scope: 'own', people: [], people_stubs: [], agents: [], agent_stubs: [] });
    renderWithProviders(<OrgChartPage />);
    expect(await screen.findByText('The organization chart has no content yet')).toBeInTheDocument();
    expect(screen.getByText(/An admin can open wider visibility/)).toBeInTheDocument();
  });

  it('shows the safe scope fallback when visibility settings cannot be read', async () => {
    vi.mocked(api.org.chart).mockResolvedValue({ ...result, scope: 'own', scope_valid: false });
    renderWithProviders(<OrgChartPage />);
    expect(await screen.findByText(/visibility settings are unavailable/)).toBeInTheDocument();
  });

  it('shows the org_chart_too_large message', async () => {
    vi.mocked(api.org.chart).mockRejectedValue({ code: 'org_chart_too_large' });
    renderWithProviders(<OrgChartPage />);
    expect(await screen.findByText(/exceeds the display limit/)).toBeInTheDocument();
    expect(screen.queryByRole('tree')).not.toBeInTheDocument();
  });

  it('retries a failed directory request', async () => {
    vi.mocked(api.org.chart).mockRejectedValueOnce(new Error('Directory unavailable')).mockResolvedValueOnce(result);
    renderWithProviders(<OrgChartPage />);
    expect(await screen.findByRole('alert')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Try again' }));
    expect(await screen.findByRole('tree', { name: 'Finance' })).toBeInTheDocument();
    expect(api.org.chart).toHaveBeenCalledTimes(2);
  });

  it('switches to the existing AI chart, provides a text alternative and remembers the view', async () => {
    renderWithProviders(<OrgChartPage />);
    await screen.findByRole('tree', { name: 'Finance' });
    fireEvent.click(screen.getByRole('radio', { name: 'AI staff only' }));
    expect(screen.getByRole('radio', { name: 'AI staff only' })).toBeChecked();
    expect(screen.getByRole('img', { name: 'AI staff organization chart' })).toBeInTheDocument();
    expect(screen.getByText('View text alternative')).toBeInTheDocument();
    expect(chart.mock.calls.at(-1)?.[0].agents.map((a: OrgChartAgent) => a.name)).toEqual(['finance', 'outside-ai']);
    expect(localStorage.getItem('duduclaw.org-chart.view')).toBe('ai');
    fireEvent.click(screen.getByRole('radio', { name: 'People and AI' }));
    expect(screen.getByRole('tree', { name: 'Finance' })).toBeInTheDocument();
    expect(localStorage.getItem('duduclaw.org-chart.view')).toBe('combined');
  });

  it('restores the AI view and tolerates unavailable storage', async () => {
    localStorage.setItem('duduclaw.org-chart.view', 'ai');
    const rendered = renderWithProviders(<OrgChartPage />);
    expect(await screen.findByRole('img', { name: 'AI staff organization chart' })).toBeInTheDocument();
    rendered.unmount();
    const get = vi.spyOn(localStorage, 'getItem').mockImplementation(() => { throw new Error('blocked'); });
    const set = vi.spyOn(localStorage, 'setItem').mockImplementation(() => { throw new Error('blocked'); });
    try {
      renderWithProviders(<OrgChartPage />);
      expect(await screen.findByRole('tree', { name: 'Finance' })).toBeInTheDocument();
      expect(get).toHaveBeenCalledWith('duduclaw.org-chart.view');
      fireEvent.click(screen.getByRole('radio', { name: 'AI staff only' }));
      expect(screen.getByRole('img', { name: 'AI staff organization chart' })).toBeInTheDocument();
      expect(set).toHaveBeenCalledWith('duduclaw.org-chart.view', 'ai');
    } finally {
      get.mockRestore();
      set.mockRestore();
    }
  });

  it('navigates and collapses the tree with the keyboard and opens person facts', async () => {
    renderWithProviders(<OrgChartPage />);
    const tree = await screen.findByRole('tree', { name: 'Finance' });
    const ancestor = within(tree).getByRole('treeitem', { name: 'Outside manager' });
    const person = within(tree).getByRole('treeitem', { name: 'Reader' });
    act(() => ancestor.focus());
    fireEvent.keyDown(ancestor, { key: 'ArrowDown' });
    expect(person).toHaveFocus();
    fireEvent.keyDown(person, { key: 'Enter' });
    expect(panel.setPanel).toHaveBeenLastCalledWith(expect.objectContaining({ title: 'Reader' }));
    expect(panel.setSheetOpen).toHaveBeenLastCalledWith(true);
    panel.setPanel.mockClear();
    fireEvent.keyDown(ancestor, { key: 'Enter' });
    expect(panel.setPanel).not.toHaveBeenCalled();
    expect(ancestor).toHaveAttribute('aria-expanded', 'false');
    expect(within(tree).queryByRole('treeitem', { name: 'Reader' })).not.toBeInTheDocument();
  });

  it('opens a read-only AI card for an employee without requesting configuration', async () => {
    renderWithProviders(<OrgChartPage />);
    const ai = await screen.findByRole('treeitem', { name: 'Finance assistant' });
    fireEvent.keyDown(ai, { key: 'Enter' });
    await waitFor(() => expect(panel.setPanel).toHaveBeenLastCalledWith(expect.objectContaining({ title: 'Finance assistant' })));
    const content = panel.setPanel.mock.calls.at(-1)![0].content as ReactElement<{ readOnly: boolean }>;
    expect(content.props.readOnly).toBe(true);
    renderWithProviders(content);
    expect(screen.queryByRole('button', { name: 'Pause' })).not.toBeInTheDocument();
    expect(mockWsClient.call.mock.calls.some(([method]) => ['agents.list', 'agents.status', 'agents.inspect', 'agents.pause'].includes(String(method)))).toBe(false);
  });

  it('opens admin person editing through keyboard selection and reloads the tree after confirmation', async () => {
    useAuthStore.setState({ user: { id: 'admin', role: 'admin', status: 'active' } } as never);
    vi.spyOn(api.users, 'managerChangePreview').mockResolvedValue({
      digest: 'a'.repeat(64), call_access: { gained: [], lost: [] },
      history_oversight: { enabled: false, gained: [], lost: [] },
      department: { before: 'Finance', after: null, approval_routing_note: '' },
    });
    vi.spyOn(api.users, 'update').mockResolvedValue({ status: 'ok' });
    renderWithProviders(<OrgChartPage />);
    const person = await screen.findByRole('treeitem', { name: 'Reader' });
    fireEvent.keyDown(person, { key: 'Enter' });
    const content = panel.setPanel.mock.calls.at(-1)![0].content as ReactElement;
    renderWithProviders(content);
    fireEvent.change(screen.getByLabelText('New department'), { target: { value: '' } });
    const confirm = screen.getByRole('button', { name: 'Confirm adjustment' });
    await waitFor(() => expect(confirm).toBeEnabled());
    fireEvent.click(confirm);
    await waitFor(() => expect(api.org.chart).toHaveBeenCalledTimes(2));
    expect(api.users.update).toHaveBeenCalledWith({ user_id: 'employee-one', department: '', preview_digest: 'a'.repeat(64) });
  });

  it.each(['employee', 'manager'] as const)('keeps person panels read-only for %s', async role => {
    useAuthStore.setState({ user: { id: 'employee-one', role, status: 'active' } } as never);
    renderWithProviders(<OrgChartPage />);
    const person = await screen.findByRole('treeitem', { name: 'Reader' });
    expect(person.firstElementChild).toHaveAttribute('draggable', 'false');
    fireEvent.keyDown(person, { key: 'Enter' });
    renderWithProviders(panel.setPanel.mock.calls.at(-1)![0].content as ReactElement);
    expect(screen.queryByLabelText('New direct manager')).not.toBeInTheDocument();
  });

  it('previews a person dropped on a person without updating before confirmation', async () => {
    useAuthStore.setState({ user: { id: 'admin', role: 'admin', status: 'active' } } as never);
    vi.mocked(api.org.chart).mockResolvedValue({ ...result, people: [...result.people,
      { id: 'new-manager', display_name: 'New manager', role: 'manager', department: 'Finance', manager_id: null, is_self: false }],
    });
    vi.spyOn(api.users, 'managerChangePreview').mockResolvedValue({
      digest: 'a'.repeat(64), call_access: { gained: [], lost: [] },
      history_oversight: { enabled: false, gained: [], lost: [] },
      department: { before: 'Finance', after: 'Finance', approval_routing_note: '' },
    });
    const update = vi.spyOn(api.users, 'update').mockResolvedValue({ status: 'ok' });
    update.mockClear();
    renderWithProviders(<OrgChartPage />);
    const person = await screen.findByRole('treeitem', { name: 'Reader' });
    const manager = screen.getByRole('treeitem', { name: 'New manager' });
    const transfer = { setData: vi.fn(), effectAllowed: '', types: ['application/x-duduclaw-person'],
      getData: (type: string) => type === 'application/x-duduclaw-person' ? 'employee-one' : '' };
    fireEvent.dragStart(person.firstElementChild!, { dataTransfer: transfer });
    expect(transfer.setData).toHaveBeenCalledWith('application/x-duduclaw-person', 'employee-one');
    fireEvent.drop(manager.firstElementChild!, { dataTransfer: transfer });
    renderWithProviders(panel.setPanel.mock.calls.at(-1)![0].content as ReactElement);
    expect(screen.getByLabelText('New direct manager')).toHaveValue('new-manager');
    await waitFor(() => expect(api.users.managerChangePreview).toHaveBeenCalledWith({ user_id: 'employee-one', manager_user_id: 'new-manager' }));
    expect(update).not.toHaveBeenCalled();
  });

  it('rejects AI drops on people with the Members page guidance', async () => {
    useAuthStore.setState({ user: { id: 'admin', role: 'admin', status: 'active' } } as never);
    const notice = vi.spyOn(toast, 'info');
    const update = vi.spyOn(api.users, 'update');
    renderWithProviders(<OrgChartPage />);
    const person = await screen.findByRole('treeitem', { name: 'Reader' });
    panel.setPanel.mockClear();
    fireEvent.drop(person.firstElementChild!, { dataTransfer: {
      getData: (type: string) => type === 'application/x-duduclaw-agent' ? 'finance' : '',
    } });
    expect(notice).toHaveBeenCalledWith('To change the responsible person, go to Members.');
    expect(update).not.toHaveBeenCalled();
    expect(panel.setPanel).not.toHaveBeenCalled();
    notice.mockRestore();
  });

  it('shows a loading state until the request completes', async () => {
    let resolve!: (value: OrgChartResult) => void;
    vi.mocked(api.org.chart).mockImplementation(() => new Promise(r => { resolve = r; }));
    renderWithProviders(<OrgChartPage />);
    expect(screen.getByRole('status', { name: 'Loading organization chart' })).toBeInTheDocument();
    expect(screen.queryByRole('tree')).not.toBeInTheDocument();
    await waitFor(() => expect(api.org.chart).toHaveBeenCalled());
    await act(async () => resolve(result));
    expect(await screen.findByRole('tree', { name: 'Finance' })).toBeInTheDocument();
  });
});
