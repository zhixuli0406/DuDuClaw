import { standingSendGrant } from '@/test/standing-send';
import { useLocation, useNavigate } from 'react-router';
import { useCompanyTimeStore } from '@/lib/company-time';
import { toast } from '@/lib/toast';
import { describe, it, expect, vi, beforeEach } from 'vitest';
import userEvent from '@testing-library/user-event';
import { screen, waitFor, act, fireEvent } from '@testing-library/react';
import { mockWsClient } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { useConnectionStore } from '@/stores/connection-store';
import { useAuthStore } from '@/stores/auth-store';
import { RoutinesPage } from './RoutinesPage';

/** Handlers registered via `client.subscribe`, keyed by event name — lets a
 *  test fire a server push the way the gateway would. */
const wsHandlers = new Map<string, (payload: unknown) => void>();

beforeEach(() => {
  vi.clearAllMocks();
  useCompanyTimeStore.setState({ zone: null, status: 'unset', source: null });
  useAuthStore.setState({ user: null, bindings: [], deptGrants: [], deptGroups: new Set() });
  wsHandlers.clear();
  mockWsClient.call.mockResolvedValue({ tasks: [] });
  mockWsClient.subscribe.mockImplementation((event: string, handler: (p: unknown) => void) => {
    wsHandlers.set(event, handler);
    return () => wsHandlers.delete(event);
  });
  useConnectionStore.setState({ state: 'disconnected' });
});

describe('RoutinesPage', () => {
  it('renders the collection header with the create action', () => {
    renderWithProviders(<RoutinesPage />);
    expect(screen.getByRole('heading', { name: 'Automations' })).toBeInTheDocument();
    // Primary create CTA (routines.add).
    expect(screen.getAllByText('New automation').length).toBeGreaterThan(0);
  });

  it.each([true, false])('shows the skip status only for a skipped row (%s)', async (skipped) => {
    useConnectionStore.setState({ state: 'authenticated' });
    mockWsClient.call.mockImplementation((method: string) => Promise.resolve(method === 'cron.list' ? {
      tasks: [{ id: 'schedule', name: 'Morning report', agent_id: 'sales', cron: '0 9 * * *', enabled: true,
        last_status: skipped ? 'skipped' : 'success', skip_reason: skipped ? 'timezone_or_interval' : null,
        last_delivery_status: 'delivered' }],
    } : {}));
    renderWithProviders(<RoutinesPage />);
    await screen.findByText('Morning report');
    if (skipped) {
      expect(screen.getByText('Skipped')).toBeInTheDocument();
      expect(screen.getByText(/This schedule did not run because/)).toBeInTheDocument();
      expect(screen.queryByText('Delivered')).not.toBeInTheDocument();
    } else {
      expect(screen.queryByText('Skipped')).not.toBeInTheDocument();
      expect(screen.queryByText(/This schedule did not run because/)).not.toBeInTheDocument();
      expect(screen.getByText('Delivered')).toBeInTheDocument();
    }
  });

  // ── WP6: channel-action → dashboard live feedback ──────────────────────

  it('subscribes to cron.changed once authenticated', async () => {
    useConnectionStore.setState({ state: 'authenticated' });
    renderWithProviders(<RoutinesPage />);
    await waitFor(() => expect(wsHandlers.has('cron.changed')).toBe(true));
  });

  it('refetches the routine list when a cron.changed push arrives', async () => {
    useConnectionStore.setState({ state: 'authenticated' });
    renderWithProviders(<RoutinesPage />);

    await waitFor(() =>
      expect(mockWsClient.call.mock.calls.some((c) => c[0] === 'cron.list')).toBe(true),
    );
    const before = mockWsClient.call.mock.calls.filter((c) => c[0] === 'cron.list').length;

    // A routine created from Telegram: the gateway pushes `cron.changed`.
    wsHandlers.get('cron.changed')?.({ action: 'created', name: '每日晨報' });

    await waitFor(
      () => {
        const after = mockWsClient.call.mock.calls.filter((c) => c[0] === 'cron.list').length;
        expect(after).toBeGreaterThan(before);
      },
      { timeout: 2000 },
    );
  });

  // M4 — a bulk cron edit raises one event per row; the page must not fire one
  // RPC per event.
  it('collapses a burst of cron.changed pushes into a single refetch', async () => {
    vi.useFakeTimers();
    try {
      useConnectionStore.setState({ state: 'authenticated' });
      renderWithProviders(<RoutinesPage />);
      await vi.waitFor(() =>
        expect(mockWsClient.call.mock.calls.some((c) => c[0] === 'cron.list')).toBe(true),
      );
      const before = mockWsClient.call.mock.calls.filter((c) => c[0] === 'cron.list').length;

      const push = wsHandlers.get('cron.changed');
      expect(push).toBeDefined();
      for (let i = 0; i < 6; i++) push?.({ action: 'updated', id: `t${i}` });

      // Nothing yet — the trailing window is still open.
      expect(mockWsClient.call.mock.calls.filter((c) => c[0] === 'cron.list').length).toBe(before);

      await vi.advanceTimersByTimeAsync(500);
      expect(mockWsClient.call.mock.calls.filter((c) => c[0] === 'cron.list').length).toBe(
        before + 1,
      );
    } finally {
      vi.useRealTimers();
    }
  });

  // M3 — a reconnect must re-read: pushes raised while the socket was down
  // are gone, so without this the list is stranded on pre-outage state.
  it('refetches after the socket reconnects', async () => {
    useConnectionStore.setState({ state: 'authenticated' });
    renderWithProviders(<RoutinesPage />);
    await waitFor(() =>
      expect(mockWsClient.call.mock.calls.some((c) => c[0] === 'cron.list')).toBe(true),
    );
    const before = mockWsClient.call.mock.calls.filter((c) => c[0] === 'cron.list').length;

    // Two separate renders — batching them into one would keep the effect
    // dependency at 'authenticated' and the test would prove nothing.
    await act(async () => {
      useConnectionStore.setState({ state: 'disconnected' });
    });
    await act(async () => {
      useConnectionStore.setState({ state: 'authenticated' });
    });

    await waitFor(() => {
      const after = mockWsClient.call.mock.calls.filter((c) => c[0] === 'cron.list').length;
      expect(after).toBeGreaterThan(before);
    });
  });

  it('does not subscribe while the socket is unauthenticated', () => {
    renderWithProviders(<RoutinesPage />);
    expect(wsHandlers.has('cron.changed')).toBe(false);
  });
});


describe('employee automations', () => {
  const employee = { id: 'viewer', email: 'viewer@example.invalid', display_name: 'Viewer', role: 'employee' as const, status: 'active' };
  it('shows viewer rows without mutation controls or create action', async () => {
    useAuthStore.setState({ user: employee, bindings: [{ user_id: employee.id, agent_name: 'sales', access_level: 'viewer', bound_at: '' }] });
    useConnectionStore.setState({ state: 'authenticated' });
    mockWsClient.call.mockImplementation((method: string) => Promise.resolve(method === 'cron.list' ? {
      tasks: [{ id: 'read-only', name: 'Visible schedule', agent_id: 'sales', cron: '0 9 * * *', enabled: true,
        can_manage: false, can_edit: false, can_resume: false, can_run: false }],
    } : {}));
    renderWithProviders(<RoutinesPage />);
    await screen.findByText('Visible schedule');
    expect(screen.queryByText('New automation')).not.toBeInTheDocument();
    // Base UI renders a span switch, whose disabled state is expressed through ARIA.
    const toggle = screen.getByRole('switch');
    expect(toggle).toHaveAttribute('aria-disabled', 'true');
    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute('aria-checked', 'true');
    expect(mockWsClient.call.mock.calls.some((c) => c[0] === 'cron.pause' || c[0] === 'cron.resume')).toBe(false);
    expect(screen.queryByRole('button', { name: 'More actions' })).not.toBeInTheDocument();
    expect(mockWsClient.call).toHaveBeenCalledWith('assign_schedules.list', { scope: 'accessible' });
    expect(mockWsClient.call.mock.calls.some((c) => c[0] === 'reminders.list')).toBe(true);
  });

  it('drops cached admin rows and late replies after role downgrade', async () => {
    useAuthStore.setState({ user: { ...employee, role: 'admin' }, bindings: [] });
    useConnectionStore.setState({ state: 'authenticated' });
    let resolveOld!: (value: unknown) => void;
    let requests = 0;
    mockWsClient.call.mockImplementation((method: string) => {
      if (method !== 'cron.list') return Promise.resolve({});
      requests += 1;
      return requests === 1 ? new Promise((resolve) => { resolveOld = resolve; }) : Promise.resolve({ tasks: [] });
    });
    renderWithProviders(<RoutinesPage />);
    await waitFor(() => expect(requests).toBe(1));
    act(() => useAuthStore.setState({ user: employee, bindings: [] }));
    await waitFor(() => expect(requests).toBe(2));
    await act(async () => resolveOld({ tasks: [{ id: 'private', name: 'Admin confidential', agent_id: 'private', cron: '0 9 * * *', enabled: true }] }));
    expect(screen.queryByText('Admin confidential')).not.toBeInTheDocument();
  });
});

describe('routine delivery status', () => {
  it('shows delivered and failed delivery independently of run time', async () => {
    useConnectionStore.setState({ state: 'authenticated' });
    mockWsClient.call.mockImplementation((method: string) => Promise.resolve(method === 'cron.list' ? {
      tasks: [
        { id: 'failed-delivery', name: 'Failed delivery', agent_id: 'sales', cron: '0 9 * * *', enabled: true,
          last_status: 'success', last_delivery_status: 'delivery_failed', last_delivery_reason: 'notification_delivery_failed' },
        { id: 'delivered', name: 'Delivered routine', agent_id: 'sales', cron: '0 9 * * *', enabled: true,
          last_delivery_status: 'delivered' },
        { id: 'refused', name: 'Refused routine', agent_id: 'sales', cron: '0 9 * * *', enabled: true,
          last_delivery_status: 'delivery_refused', last_delivery_reason: 'origin_access_revoked' },
        { id: 'old', name: 'Older routine', agent_id: 'sales', cron: '0 9 * * *', enabled: true },
      ],
    } : {}));
    renderWithProviders(<RoutinesPage />);
    expect(await screen.findByText('Delivery failed')).toBeInTheDocument();
    expect(screen.getByText('Notification could not be delivered. Check the channel settings.')).toBeInTheDocument();
    expect(screen.getByText('Delivered')).toBeInTheDocument();
    expect(screen.getByText('No delivery recorded')).toBeInTheDocument();
    expect(screen.getByText('Delivery refused')).toBeInTheDocument();
    expect(screen.getByText('Destination access changed. Review the notification destination.')).toBeInTheDocument();
  });
});


describe('routine time zones', () => {
  it('shows the stored zone and UTC for legacy rows', async () => {
    useConnectionStore.setState({ state: 'authenticated' });
    mockWsClient.call.mockImplementation((method: string) => Promise.resolve(method === 'cron.list' ? {
      tasks: [
        { id: 'new', name: 'New', agent_id: 'sales', cron: '0 9 * * *', enabled: true, cron_timezone: 'Asia/Taipei' },
        { id: 'old', name: 'Old', agent_id: 'sales', cron: '0 8 * * *', enabled: true, cron_timezone: null },
      ],
    } : {}));
    renderWithProviders(<RoutinesPage />);
    expect(await screen.findByText('0 9 * * * (Asia/Taipei)')).toBeInTheDocument();
    expect(screen.getByText('0 8 * * * (UTC)')).toBeInTheDocument();
  });

  it.each(['set', 'unset'] as const)('explains the create zone (%s) and shows the server notice', async (status) => {
    const success = vi.spyOn(toast, 'success');
    try {
      useCompanyTimeStore.setState({ zone: 'Asia/Taipei', status, source: null });
      useConnectionStore.setState({ state: 'authenticated' });
      mockWsClient.call.mockImplementation((method: string) => Promise.resolve(
        method === 'cron.list' ? { tasks: [] } : method === 'cron.add' ? { zone_note: 'Server fallback notice' } : {},
      ));
      renderWithProviders(<RoutinesPage />);
      fireEvent.click((await screen.findAllByText('New automation'))[0]);
      expect(await screen.findByText(status === 'set' ? 'Runs in the company time zone (Asia/Taipei)' : 'Company time zone is not set; runs in UTC')).toBeInTheDocument();
      fireEvent.change(screen.getByLabelText('Task Name'), { target: { value: 'Morning' } });
      fireEvent.click(screen.getByRole('button', { name: 'Save' }));
      await waitFor(() => expect(success).toHaveBeenCalledWith(expect.stringContaining('Server fallback notice')));
    } finally {
      success.mockRestore();
    }
  });
});

it('filters department schedules using granted employees and reports employees needing sync', async () => {
  useAuthStore.setState({ user: { id: 'manager', role: 'manager' } as never, bindings: [],
    deptGrants: [{ department: 'Sales', groups: ['schedules'] }, { department: 'Support', groups: ['schedules'] }] });
  useConnectionStore.setState({ state: 'authenticated' });
  mockWsClient.call.mockImplementation((method: string) => Promise.resolve(
    method === 'users.dept_grants.mine' ? { agents: [{ id: 'agnes', display_name: 'Agnes', groups: ['schedules'] }, { id: 'bruno', display_name: 'Bruno', groups: ['schedules'] }], needs_sync: [{ id: 'drift', display_name: 'Drift' }] }
    : method === 'agents.list' ? { agents: [{ name: 'agnes', department: 'Sales' }, { name: 'bruno', department: 'Support' }] }
    : method === 'agents.callable' ? { agents: [], unrestricted: false, default_agent: null }
    : method === 'cron.list' ? { tasks: [{ id: 'a', name: 'Sales report', agent_id: 'agnes', enabled: true, can_manage: true }, { id: 'b', name: 'Support report', agent_id: 'bruno', enabled: true, can_manage: false }] } : {}));
  renderWithProviders(<RoutinesPage />);
  await screen.findByText('Sales report');
  await screen.findByText('1 AI employee needs an administrator to sync their department details before you can manage them.');
  fireEvent.change(screen.getByRole('combobox', { name: 'Department' }), { target: { value: 'Sales' } });
  await waitFor(() => expect(screen.queryByText('Support report')).not.toBeInTheDocument());
  expect(screen.getByText('Sales report')).toBeInTheDocument();
  expect(screen.getByRole('switch')).not.toHaveAttribute('data-disabled');
  expect(screen.getByText('New automation')).toBeInTheDocument();
  expect(mockWsClient.call).toHaveBeenCalledWith('users.dept_grants.mine', { group: 'schedules' });
});


it('uses each server action flag for a department manager', async () => {
  const user = userEvent.setup();
  useAuthStore.setState({ user: { id: 'manager', role: 'manager' } as never, bindings: [],
    deptGrants: [{ department: 'Sales', groups: ['schedules'] }] });
  useConnectionStore.setState({ state: 'authenticated' });
  mockWsClient.call.mockImplementation((method: string) => Promise.resolve(method === 'cron.list' ? {
    tasks: [{ id: 'restricted', name: 'Restricted schedule', agent_id: 'agnes', enabled: false,
      can_manage: true, can_edit: false, can_resume: false, can_run: false }],
  } : {}));
  renderWithProviders(<RoutinesPage />);
  await screen.findByText('Restricted schedule');
  expect(screen.getByRole('switch')).toHaveAttribute('data-disabled');
  await user.click(screen.getByRole('button', { name: 'More actions' }));
  expect(await screen.findByRole('menuitem', { name: 'Test run' })).toHaveAttribute('data-disabled');
  expect(screen.getByRole('menuitem', { name: 'Edit' })).toHaveAttribute('data-disabled');
  expect(screen.getByRole('menuitem', { name: 'Resume' })).toHaveAttribute('data-disabled');
  expect(screen.getByRole('menuitem', { name: 'Remove' })).not.toHaveAttribute('data-disabled');
});

const member = { id: 's21-member', email: 'member@example.invalid', display_name: 'Member', role: 'employee' as const, status: 'active' };
const delegatedPrompt = 'Review {{task.title}}.\nKeep <em>this example</em> in plain text.';
const affectingRule = {
  id: 'private-rule-id', name: 'Escalation', enabled: true, trigger_event: 'channel_message',
  conditions: { field: 'text', op: 'contains', value: 'return' },
  action_kinds: ['delegate', 'run_skill', 'notify'], target_agents: ['private-agent-id', 'hidden-agent-id'],
  actions: [{ type: 'delegate', target_agent: 'private-agent-id', require_approval: true, prompt: delegatedPrompt },
    { type: 'notify', channel: 'private-channel', text: 'private-notification' }],
  require_approval: true, owner_department: null, creator_access_lost: null,
  history: [{ triggered_at: '2026-11-26T09:00:00Z', result: 'private-result', details: 'private-history-details' },
    { triggered_at: '2026-11-27T09:00:00Z', result: 'awaiting_approval' }],
};

function mockAffecting(rules: unknown[] = [affectingRule]) {
  useAuthStore.setState({ user: member, bindings: [] });
  useConnectionStore.setState({ state: 'authenticated' });
  mockWsClient.call.mockImplementation((method: string) => Promise.resolve(
    method === 'autopilot.affecting_me' ? { rules } : method === 'agents.list' ? {
      agents: [{ name: 'private-agent-id', display_name: 'Sales assistant' }],
    } : {},
  ));
}

async function openAffecting() {
  renderWithProviders(<RoutinesPage />);
  await userEvent.click(screen.getByRole('tab', { name: 'Rules affecting my AI employees' }));
}

describe('S-21 automation tabs', () => {
  it('keeps the admin page without tabs', async () => {
    useAuthStore.setState({ user: { ...member, role: 'admin' } });
    renderWithProviders(<RoutinesPage />);
    expect(screen.queryByRole('tablist')).not.toBeInTheDocument();
    expect(mockWsClient.call.mock.calls.some(c => c[0] === 'autopilot.affecting_me')).toBe(false);
  });

  it.each(['employee', 'manager'] as const)('shows both tabs for %s', role => {
    useAuthStore.setState({ user: { ...member, role } });
    renderWithProviders(<RoutinesPage />);
    expect(screen.getByRole('tab', { name: 'Schedules' })).toBeInTheDocument();
    expect(screen.getByRole('tab', { name: 'Rules affecting my AI employees' })).toBeInTheDocument();
    expect(screen.getAllByRole('tab')).toHaveLength(2);
  });

  it('labels only schedules whose creator access was lost, without disabling execution', async () => {
    useConnectionStore.setState({ state: 'authenticated' });
    mockWsClient.call.mockImplementation((method: string) => Promise.resolve(method === 'cron.list' ? {
      tasks: [true, false, null].map((lost, i) => ({ id: String(i), name: `Cron ${i}`, agent_id: 'sales', cron: '0 9 * * *', enabled: true, creator_access_lost: lost, can_manage: true })),
    } : method === 'assign_schedules.list' ? {
      schedules: [true, false, null].map((lost, i) => ({ id: String(i), title: `Assignment ${i}`, agent_id: 'sales', schedule: { kind: 'daily', hour: 9, minute: 0 }, timezone: 'UTC', status: 'active', creator_access_lost: lost, can_manage: false })),
    } : {}));
    renderWithProviders(<RoutinesPage />);
    await screen.findByText('Assignment 0');
    const tags = screen.getAllByText('Creator no longer has access');
    expect(tags).toHaveLength(2);
    for (const tag of tags) expect(tag).toHaveAttribute('title', 'The manager who created this item lost authorization or changed roles. The schedule keeps running pending administrator review.');
    expect(screen.getAllByRole('switch').every(s => s.getAttribute('aria-checked') === 'true')).toBe(true);
  });

  it('expands the visible delegated template as read-only text alongside sorted history', async () => {
    mockAffecting();
    await openAffecting();
    await screen.findByRole('button', { name: 'Escalation' });
    expect(mockWsClient.call).toHaveBeenCalledWith('autopilot.affecting_me', {});
    for (const title of ['Rule', 'Enabled', 'Trigger event', 'Conditions', 'Actions', 'Targets', 'Approval required', 'Department', 'Latest trigger']) {
      expect(screen.getByRole('columnheader', { name: title })).toBeInTheDocument();
    }
    expect(await screen.findByText('Sales assistant、AI employee unavailable')).toBeInTheDocument();
    expect(screen.getByText('(Company-wide)')).toBeInTheDocument();
    expect(screen.getByText('Channel message received')).toBeInTheDocument();
    expect(screen.getByText(/Message text.*return/)).toBeInTheDocument();
    expect(screen.getByText('Yes')).toBeInTheDocument();
    expect(screen.getByText(/Waiting for approval/)).toBeInTheDocument();
    expect(screen.queryByText('Last 20 triggers')).not.toBeInTheDocument();
    expect(screen.queryByText('What the AI employee should do')).not.toBeInTheDocument();
    const row = screen.getByRole('button', { name: 'Escalation' });
    expect(row).toHaveAttribute('aria-expanded', 'false');
    await userEvent.click(row);
    expect(row).toHaveAttribute('aria-expanded', 'true');
    expect(screen.getByRole('heading', { name: 'What the AI employee should do' })).toBeInTheDocument();
    const template = screen.getByText(delegatedPrompt, { normalizer: text => text });
    expect(template.closest('li')).toHaveTextContent('Sales assistant');
    expect(template.querySelector('em')).toBeNull();
    expect(screen.getByText('Last 20 triggers')).toBeInTheDocument();
    expect(screen.getByText(/Not completed/)).toBeInTheDocument();
    expect(screen.getAllByText(/Waiting for approval/)).toHaveLength(2);
    for (const secret of ['private-rule-id', 'private-agent-id', 'hidden-agent-id', 'private-channel', 'private-notification', 'private-result', 'private-history-details']) expect(document.body).not.toHaveTextContent(secret);
    expect(screen.queryByRole('switch')).not.toBeInTheDocument();
    expect(screen.queryByRole('textbox')).not.toBeInTheDocument();
    expect(mockWsClient.call.mock.calls.filter(([method]) => method.startsWith('autopilot.')))
      .toEqual([['autopilot.affecting_me', {}]]);
    await userEvent.click(row);
    expect(template).not.toBeInTheDocument();
    expect(screen.queryByText('Last 20 triggers')).not.toBeInTheDocument();
  });

  it.each([
    { label: 'missing actions', actions: undefined },
    { label: 'unavailable templates', actions: [
      { type: 'delegate', target_agent: 'outside-projection', prompt: 'unavailable-target-template' },
      { type: 'notify', target_agent: 'private-agent-id', prompt: 'private-notification-template' },
      { type: 'run_skill', target_agent: 'private-agent-id', prompt: 'private-skill-template' },
      { type: 'delegate', target_agent: 'private-agent-id' },
      { type: 'delegate', target_agent: 'private-agent-id', prompt: ' \n ' },
    ] },
  ])('shows history without a template section for $label', async ({ actions }) => {
    mockAffecting([{ ...affectingRule, actions }]);
    await openAffecting();
    await userEvent.click(await screen.findByRole('button', { name: 'Escalation' }));

    expect(screen.getByRole('heading', { name: 'Last 20 triggers' })).toBeInTheDocument();
    expect(screen.queryByRole('heading', { name: 'What the AI employee should do' })).not.toBeInTheDocument();
    for (const text of ['unavailable-target-template', 'private-notification-template', 'private-skill-template']) {
      expect(document.body).not.toHaveTextContent(text);
    }
  });

  it('shows the member empty state', async () => {
    mockAffecting([]);
    await openAffecting();
    expect(await screen.findByText('No rules currently affect your AI employees')).toBeInTheDocument();
  });

  it('shows a plain load failure and retries without leaking the backend error', async () => {
    mockAffecting();
    const normal = mockWsClient.call.getMockImplementation()!;
    let fail = true;
    mockWsClient.call.mockImplementation((method: string, ...args: unknown[]) => {
      if (method === 'autopilot.affecting_me' && fail) return Promise.reject(new Error('private-backend-error'));
      return normal(method, ...args);
    });
    await openAffecting();
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load rules. Please try again.');
    expect(document.body).not.toHaveTextContent('private-backend-error');
    expect(screen.queryByText('No rules currently affect your AI employees')).not.toBeInTheDocument();
    fail = false;
    await userEvent.click(screen.getByRole('button', { name: 'Retry' }));
    expect(await screen.findByRole('button', { name: 'Escalation' })).toBeInTheDocument();
  });
});


it('stores the member tab in the URL and responds to URL changes', async () => {
  mockAffecting([]);
  function UrlProbe() {
    const location = useLocation();
    const navigate = useNavigate();
    return <><output aria-label="URL search">{location.search}</output><button onClick={() => navigate('?tab=schedules')}>Navigate to schedules</button></>;
  }
  renderWithProviders(<><RoutinesPage /><UrlProbe /></>);
  await userEvent.click(screen.getByRole('tab', { name: 'Rules affecting my AI employees' }));
  expect(screen.getByLabelText('URL search')).toHaveTextContent('?tab=affecting-me');
  expect(await screen.findByText('No rules currently affect your AI employees')).toBeInTheDocument();
  await userEvent.click(screen.getByRole('button', { name: 'Navigate to schedules' }));
  expect(screen.getByRole('tab', { name: 'Schedules' })).toHaveAttribute('aria-selected', 'true');
});

// S-22: department automation grants are independent from schedule grants.
describe('department automation tab', () => {
  it.each([
    ['manager', ['automation'], true],
    ['manager', ['schedules'], false],
    ['employee', ['automation'], false],
    ['admin', ['automation'], false],
    ['manager', [], false],
  ])('gates %s with %j grants', (role, groups, visible) => {
    useAuthStore.setState({ user: { id: 'scope-user', role } as never,
      deptGrants: [{ department: 'Sales', groups } as never] });
    renderWithProviders(<RoutinesPage />);
    const tab = screen.queryByRole('tab', { name: 'Department automation rules' });
    expect(!!tab).toBe(visible);
  });

  it('lists only automation departments and isolates rule workspaces when switching', async () => {
    useAuthStore.setState({ user: { id: 'manager', role: 'manager' } as never,
      deptGrants: [
        { department: 'Sales', groups: ['automation'] },
        { department: 'Support', groups: ['automation'] },
        { department: 'Finance', groups: ['schedules'] },
      ] });
    useConnectionStore.setState({ state: 'authenticated' });
    mockWsClient.call.mockImplementation((method: string) => Promise.resolve(
      method === 'users.dept_grants.mine' ? { grants: [], agents: [], needs_sync: [] }
      : method === 'agents.list' ? { agents: [] }
      : method === 'autopilot.notify_destinations' ? { destinations: [] }
      : method === 'autopilot.list' ? { rules: [
        { id: 'sales-rule', name: 'Sales rule', owner_department: 'Sales', trigger_event: 'task_created', action: { type: 'delegate' } },
        { id: 'support-rule', name: 'Support rule', owner_department: 'Support', trigger_event: 'task_created', action: { type: 'delegate' } },
      ] }
      : { tasks: [] }));
    renderWithProviders(<RoutinesPage />);
    await userEvent.click(screen.getByRole('tab', { name: 'Department automation rules' }));
    await screen.findByText('Sales rule');
    expect(screen.queryByText('Support rule')).not.toBeInTheDocument();
    fireEvent.keyDown(screen.getByRole('combobox', { name: 'Department' }), { key: 'ArrowDown' });
    await screen.findByRole('listbox');
    const options = screen.getAllByRole('option');
    expect(options.map(option => option.textContent)).toEqual(['Sales', 'Support']);
    await userEvent.click(screen.getByRole('option', { name: 'Support' }));
    await screen.findByText('Support rule');
    expect(screen.queryByText('Sales rule')).not.toBeInTheDocument();
    expect(mockWsClient.call).toHaveBeenCalledWith('users.dept_grants.mine', { group: 'automation' });
    expect(mockWsClient.call).toHaveBeenCalledWith('autopilot.notify_destinations', { owner_department: 'Support' });
  });
});


describe('P26 automation mail authorization', () => {
  it.each([false, true])('hides all three additions unless the master switch is effective (%s)', async enabled => {
    const user = userEvent.setup();
    useConnectionStore.setState({ state: 'authenticated' });
    useAuthStore.setState({ user: { id: 'admin', role: 'admin' } as never });
    mockWsClient.call.mockImplementation(async (method: string) => {
      if (method === 'cron.list') return { tasks: [{ id: standingSendGrant.source_id, name: 'Weekly quote', agent_id: 'sales', cron: '0 9 * * *', enabled: true, can_manage: true, can_edit: true, can_run: true, can_trial: true }] };
      if (method === 'approvals.standing_send.list') return { grants: [standingSendGrant], enabled, readable: true, trial_supported: true };
      if (method === 'agents.list') return { agents: [] };
      return {};
    });
    renderWithProviders(<RoutinesPage />);
    await screen.findByText('Weekly quote');
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('approvals.standing_send.list', {}));
    if (enabled) expect(await screen.findByText('Mail authorized')).toBeVisible();
    else expect(screen.queryByText('Mail authorized')).not.toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'More actions' }));
    const edit = await screen.findByRole('menuitem', { name: 'Edit' });
    if (enabled) expect(screen.getByRole('menuitem', { name: 'Trial run and authorize mail' })).toBeVisible();
    else expect(screen.queryByRole('menuitem', { name: 'Trial run and authorize mail' })).not.toBeInTheDocument();
    await user.click(edit);
    const warning = 'Saving will suspend this automation’s mail authorization. The next email needs a new confirmation.';
    if (enabled) expect(await screen.findByText(warning)).toBeVisible();
    else expect(screen.queryByText(warning)).not.toBeInTheDocument();
  });
});


describe('P27 trial run and authorize mail', () => {
  function setupTrial({ enabled = true, readable = true, supported = true, canTrial = true, canRun = true, failure = '' } = {}) {
    useConnectionStore.setState({ state: 'authenticated' });
    useAuthStore.setState({ user: { id: 'owner', role: 'employee' } as never });
    mockWsClient.call.mockImplementation(async (method: string) => {
      if (method === 'cron.list') return { tasks: [{ id: 'first-mail', name: 'First mail schedule', agent_id: 'sales',
        cron: '0 9 * * *', enabled: true, can_manage: true, can_run: canRun, can_trial: canTrial }] };
      if (method === 'me.standing_sends.list') return { grants: [], enabled, readable, trial_supported: supported };
      if (method === 'cron.run_now') {
        if (failure) throw new Error(failure);
        return { success: true, name: 'First mail schedule' };
      }
      if (method === 'agents.list') return { agents: [] };
      return {};
    });
  }

  it('starts the first sample without an existing grant and directs the owner to the inbox', async () => {
    const success = vi.spyOn(toast, 'success');
    const user = userEvent.setup();
    setupTrial();
    renderWithProviders(<RoutinesPage />);
    await screen.findByText('First mail schedule');
    await user.click(screen.getByRole('button', { name: 'More actions' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Trial run and authorize mail' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('cron.run_now', {
      id: 'first-mail', request_id: expect.any(String), trial: true,
    }));
    expect(success).toHaveBeenCalledWith(expect.stringContaining('confirm it in your inbox'));
    expect(mockWsClient.call.mock.calls.some(([method]) => method === 'me.approvals.decide')).toBe(false);
  });

  it.each([{ enabled: false }, { readable: false }, { canTrial: false }])('hides the entry when unavailable (%j)', async options => {
    const user = userEvent.setup();
    setupTrial(options);
    renderWithProviders(<RoutinesPage />);
    await screen.findByText('First mail schedule');
    await user.click(screen.getByRole('button', { name: 'More actions' }));
    expect(screen.queryByRole('menuitem', { name: 'Trial run and authorize mail' })).not.toBeInTheDocument();
  });

  it.each([{ supported: false }, { canRun: false }])('disables the entry without backend support or run permission (%j)', async options => {
    const user = userEvent.setup();
    setupTrial(options);
    renderWithProviders(<RoutinesPage />);
    await screen.findByText('First mail schedule');
    await user.click(screen.getByRole('button', { name: 'More actions' }));
    expect(await screen.findByRole('menuitem', { name: 'Trial run and authorize mail' })).toHaveAttribute('data-disabled');
    expect(mockWsClient.call.mock.calls.some(([method]) => method === 'cron.run_now')).toBe(false);
  });

  it('shows the existing admission refusal and does not claim that a sample was produced', async () => {
    const error = vi.spyOn(toast, 'error');
    const success = vi.spyOn(toast, 'success');
    const user = userEvent.setup();
    const message = 'Automation run limit reached (3 per schedule per 10 minutes)';
    setupTrial({ failure: message });
    renderWithProviders(<RoutinesPage />);
    await screen.findByText('First mail schedule');
    await user.click(screen.getByRole('button', { name: 'More actions' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Trial run and authorize mail' }));
    await waitFor(() => expect(error).toHaveBeenCalledWith(expect.stringContaining(message)));
    expect(success).not.toHaveBeenCalled();
  });
});

describe('RM-256 cron queue status UI', () => {
  const queueTasks = [
    {
      id: 'queued-job',
      name: 'Queued report',
      agent_id: 'sales',
      cron: '0 9 * * *',
      enabled: true,
      can_manage: true,
      can_edit: true,
      can_run: true,
      queue_run_id: 'run-queued-1',
      queue_state: 'queued',
      queue_status: 'queued',
      queue_position: 1,
      deferred_secs: 45,
      enqueued_at: '2026-12-26T09:00:00Z',
      started_at: null,
    },
    {
      id: 'running-job',
      name: 'Running sync',
      agent_id: 'sales',
      cron: '0 9 * * *',
      enabled: true,
      can_manage: true,
      queue_run_id: 'run-running-1',
      queue_state: 'running',
      queue_status: 'running',
      enqueued_at: '2026-12-26T09:00:00Z',
      started_at: '2026-12-26T09:01:00Z',
    },
    {
      id: 'timed-out-job',
      name: 'Timed out digest',
      agent_id: 'sales',
      cron: '0 9 * * *',
      enabled: true,
      can_manage: true,
      queue_run_id: 'run-timeout-1',
      queue_state: 'queue_timed_out',
      queue_status: 'queue_timed_out',
      enqueued_at: '2026-12-26T08:00:00Z',
      started_at: null,
    },
    {
      id: 'interrupted-job',
      name: 'Interrupted alert',
      agent_id: 'sales',
      cron: '0 9 * * *',
      enabled: true,
      can_manage: true,
      queue_run_id: 'run-interrupted-1',
      queue_state: 'interrupted_by_restart',
      queue_status: 'interrupted_by_restart',
      queue_substatus: 'delivery_uncertain',
      enqueued_at: '2026-12-26T07:00:00Z',
      started_at: '2026-12-26T07:00:10Z',
    },
  ];

  const queueSummary = {
    max_concurrent: 4,
    max_concurrent_cron: 4,
    queued_count: 1,
    running_count: 1,
    deferred_count: 1,
    oldest_queued_at: '2026-12-26T09:00:00Z',
  };

  it('renders admin queue summary, queue badges, delivery_uncertain warning, distinct times, and cancel action', async () => {
    const user = userEvent.setup();
    const success = vi.spyOn(toast, 'success');
    try {
      useAuthStore.setState({ user: { id: 'admin', role: 'admin' } as never, bindings: [] });
      useConnectionStore.setState({ state: 'authenticated' });
      mockWsClient.call.mockImplementation(async (method: string) => {
        if (method === 'cron.list') return { tasks: queueTasks, queue_summary: queueSummary };
        if (method === 'cron.cancel_queued') return { cancelled: true, run_id: 'run-queued-1' };
        if (method === 'agents.list') return { agents: [] };
        return {};
      });

      renderWithProviders(<RoutinesPage />);
      expect(await screen.findByText('Queued report')).toBeInTheDocument();
      expect(screen.getByRole('status')).toHaveTextContent('1/4 running');
      expect(screen.getByRole('status')).toHaveTextContent('1 queued');
      expect(screen.getByText('Queued (#1)')).toBeInTheDocument();
      expect(screen.getByText('Yielding to live chat')).toBeInTheDocument();
      expect(screen.getByText('Running')).toBeInTheDocument();
      expect(screen.getByText('Queue timed out')).toBeInTheDocument();
      expect(screen.getByText('Interrupted by restart')).toBeInTheDocument();
      expect(screen.getByText('Delivery uncertain')).toBeInTheDocument();
      expect(
        screen.getByText('The server restarted while delivering this message. Check the channel to confirm whether it arrived.'),
      ).toBeInTheDocument();

      // Distinct Enqueued vs Started timestamps are rendered separately.
      expect(screen.getAllByText(/^Enqueued /).length).toBeGreaterThanOrEqual(4);
      expect(screen.getAllByText(/^Started /).length).toBeGreaterThanOrEqual(2);

      // Admin can cancel a queued run from the row action menu.
      const menuButtons = screen.getAllByRole('button', { name: 'More actions' });
      await user.click(menuButtons[0]);
      await user.click(await screen.findByRole('menuitem', { name: 'Cancel queued run' }));
      await waitFor(() =>
        expect(mockWsClient.call).toHaveBeenCalledWith('cron.cancel_queued', { run_id: 'run-queued-1' }),
      );
      expect(success).toHaveBeenCalledWith('Queued run cancelled');
    } finally {
      success.mockRestore();
    }
  });

  it('hides global queue summary and cancel action for non-admin employees while keeping row queue status', async () => {
    const user = userEvent.setup();
    useAuthStore.setState({
      user: { id: 'emp-1', email: 'emp@example.invalid', display_name: 'Emp', role: 'employee', status: 'active' },
      bindings: [{ user_id: 'emp-1', agent_name: 'sales', access_level: 'operator', bound_at: '' }],
    });
    useConnectionStore.setState({ state: 'authenticated' });
    mockWsClient.call.mockImplementation(async (method: string) => {
      if (method === 'cron.list') return { tasks: [queueTasks[0]], queue_summary: queueSummary };
      if (method === 'agents.list') return { agents: [] };
      return {};
    });

    renderWithProviders(<RoutinesPage />);
    expect(await screen.findByText('Queued report')).toBeInTheDocument();
    expect(screen.getByText('Queued (#1)')).toBeInTheDocument();
    expect(screen.queryByRole('status')).not.toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: 'More actions' }));
    expect(await screen.findByRole('menuitem', { name: 'Test run' })).toBeInTheDocument();
    expect(screen.queryByRole('menuitem', { name: 'Cancel queued run' })).not.toBeInTheDocument();
  });
});
