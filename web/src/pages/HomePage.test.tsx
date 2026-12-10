import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { IntlProvider } from 'react-intl';
import en from '@/i18n/en.json';
import userEvent from '@testing-library/user-event';
import { mockWsClient } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import type { OwnerAskStats, OwnerAskStatsResponse } from '@/lib/api';
import { HomePage, greetingName } from './HomePage';
import { useAuthStore } from '@/stores/auth-store';
import { useConnectionStore } from '@/stores/connection-store';
import { useAgentsStore } from '@/stores/agents-store';
import { useSystemStore } from '@/stores/system-store';

/**
 * WP1.5 — Multica-style home overview smoke tests. Locks in the reading-type
 * layout: the greeting line, the fixed 用量摘要 KPI strip, and the removal of the
 * PixiJS world stage from the home canvas (it now lives on `/world`).
 */
beforeEach(() => {
  vi.clearAllMocks();
  // A superset payload satisfies every home RPC accessor (each reads its own
  // field with a `?? []` guard); `available:false` keeps the KPI tiles honest.
  mockWsClient.call.mockResolvedValue({
    widgets: [],
    layout: null,
    tasks: [],
    approvals: [],
    incidents: [],
    events: [],
    channels: [],
    users: [],
    available: false,
  });
  useAgentsStore.setState({ agents: [], loading: false, error: null, fetchAgents: vi.fn() });
  useConnectionStore.setState({ state: 'authenticated' });
  useSystemStore.setState({ status: null } as never);
  useAuthStore.setState({
    user: { id: 'u1', display_name: 'Alice', role: 'employee' } as never,
    bindings: [],
  });
  try {
    localStorage.clear();
  } catch {
    /* jsdom */
  }
});

describe('HomePage (WP1.5)', () => {
  it('never renders viewer widgets while another dashboard is loading or unavailable', async () => {
    useAuthStore.setState({ user: { id: 'u1', display_name: 'Alice', role: 'admin' } as never });
    let resolveView!: (value: unknown) => void;
    const pendingView = new Promise((resolve) => { resolveView = resolve; });
    mockWsClient.call.mockImplementation((method) => method === 'dashboard.layout.view'
      ? pendingView
      : Promise.resolve({ widgets: [{ id: 'needs_me' }, { id: 'my_tasks' }], layout: null, tasks: [], users: [], count: 99, available: false }));
    render(
      <IntlProvider messages={en} locale="en">
        <MemoryRouter initialEntries={['/?view_as=bob']}><HomePage /></MemoryRouter>
      </IntlProvider>,
    );
    expect(screen.getByText('Loading...')).toBeInTheDocument();
    expect(screen.queryByText('Cost (24h)')).not.toBeInTheDocument();
    expect(screen.queryByText('Edit layout')).not.toBeInTheDocument();
    resolveView({
      user: { display_name: 'Bob', role: 'employee' },
      widgets: [{ id: 'needs_me' }, { id: 'my_tasks' }],
      layout: { widgets: [{ id: 'needs_me', hidden: false }, { id: 'my_tasks', hidden: false }] },
      bound_agents: [], custom_widgets: [],
    });
    expect(await screen.findByText("This member's dashboard data is not available here.")).toBeInTheDocument();
    expect(screen.getByText(/Viewing Bob's personal dashboard/)).toBeInTheDocument();
    for (const label of ['Alice', 'Cost (24h)', 'Edit layout', 'Recent tasks']) {
      expect(screen.queryByText(label)).not.toBeInTheDocument();
    }
    expect(mockWsClient.call.mock.calls.map(([method]) => method)).not.toContain('dashboard.layout.get');
    expect(mockWsClient.call.mock.calls.map(([method]) => method)).not.toContain('onboarding.get');
  });

  it('renders the greeting line and the usage KPI strip for an admin', async () => {
    useAuthStore.setState({ user: { id: 'u1', display_name: 'Alice', role: 'admin' } as never });
    renderWithProviders(<HomePage />);

    // Admin-only KPI tiles remain visible even without telemetry.
    expect(await screen.findByText('Cost (24h)')).toBeInTheDocument();
    expect(screen.getByText('Tokens (24h)')).toBeInTheDocument();
    expect(screen.getByText('Runs (24h)')).toBeInTheDocument();
    expect(screen.getByText('Cache efficiency')).toBeInTheDocument();

    // Greeting heading carries the user's name (bucket varies by time of day).
    const heading = screen.getByRole('heading', { level: 1 });
    expect(heading.textContent).toContain('Alice');
  });

  it.each(['employee', 'manager'] as const)('loads the %s home without cost tiles or restricted RPCs', async (role) => {
    useAuthStore.setState({ user: { id: 'u1', display_name: 'Alice', role } as never });
    renderWithProviders(<HomePage />);
    expect(await screen.findByRole('heading', { level: 1 })).toHaveTextContent('Alice');
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('dashboard.layout.get'));
    expect(screen.getByText('Edit layout')).toBeInTheDocument();
    for (const label of ['Cost (24h)', 'Tokens (24h)', 'Runs (24h)', 'Cache efficiency']) {
      expect(screen.queryByText(label)).not.toBeInTheDocument();
    }
    const methods = mockWsClient.call.mock.calls.map(([method]) => method);
    expect(methods).not.toContain('cost.summary');
    expect(methods).not.toContain('billing.usage');
    if (role === 'employee') expect(methods).not.toContain('growth.daily_report');
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('does not mount the world stage on the home canvas', async () => {
    renderWithProviders(<HomePage />);
    await screen.findByRole('heading', { level: 1 });

    // The world stage moved to its own `/world` page — no office scene here.
    expect(screen.queryByLabelText('Office scene')).toBeNull();
    expect(document.querySelector('canvas')).toBeNull();
  });

  it('offers the layout edit affordance', async () => {
    const user = userEvent.setup();
    renderWithProviders(<HomePage />);
    await user.click(await screen.findByRole('button', { name: 'Edit layout' }));
    expect(screen.getByRole('button', { name: 'Done' })).toBeInTheDocument();
    expect(screen.queryByText('Cost (24h)')).not.toBeInTheDocument();
  });
});

/**
 * WP18-C (2026-08-04 client report): a fresh single-owner install greeted its
 * owner with 「晚安 Administrator」 — the seeded DB placeholder read back as a
 * name. The onboarding wizard now asks 「怎麼稱呼你」 and writes it to the
 * account; when it is left blank the greeting falls back to the warm default.
 */
describe('HomePage greeting name (WP18-C)', () => {
  it('shows the name the owner set, and falls back when only the placeholder is stored', () => {
    // Set → shown, on both editions.
    expect(greetingName('Louis', true, 'there')).toBe('Louis');
    expect(greetingName('Louis', false, 'there')).toBe('Louis');
    // Not set → the seeded placeholder is treated as absent on Personal…
    expect(greetingName('Administrator', true, 'there')).toBe('there');
    expect(greetingName('  ', true, 'there')).toBe('there');
    expect(greetingName(undefined, true, 'there')).toBe('there');
    // …but Enterprise is untouched: an admin typed that name on purpose.
    expect(greetingName('Administrator', false, 'there')).toBe('Administrator');
  });

  it('personal edition: renders the fallback instead of the seeded placeholder', async () => {
    useSystemStore.setState({ status: { edition_profile: 'personal' } as never });
    useAuthStore.setState({
      user: { user_id: 'u1', id: 'u1', display_name: 'Administrator', role: 'admin' } as never,
    });
    renderWithProviders(<HomePage />);
    await screen.findByText('Cost (24h)');

    const heading = screen.getByRole('heading', { level: 1 });
    expect(heading.textContent).not.toContain('Administrator');
    expect(heading.textContent).toContain('there');
  });

  it('personal edition: renders the name saved by the onboarding wizard', async () => {
    useSystemStore.setState({ status: { edition_profile: 'personal' } as never });
    useAuthStore.setState({
      user: { user_id: 'u1', id: 'u1', display_name: '小李', role: 'admin' } as never,
    });
    renderWithProviders(<HomePage />);
    await screen.findByText('Cost (24h)');

    expect(screen.getByRole('heading', { level: 1 }).textContent).toContain('小李');
  });
});


it('does not advertise recent tasks even when the saved dashboard layout includes them', async () => {
  useAuthStore.setState({ user: { id: 'u1', display_name: 'Alice', role: 'admin' } as never });
  mockWsClient.call.mockResolvedValue({
    widgets: [{ id: 'my_tasks' }], layout: { widgets: [{ id: 'my_tasks', hidden: false }] },
    tasks: [], approvals: [], incidents: [], events: [], channels: [], users: [], available: false,
  });
  const { container } = renderWithProviders(<HomePage />);
  await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('dashboard.layout.get'));
  expect(screen.queryByText('Recent tasks')).not.toBeInTheDocument();
  expect(container.querySelector('a[href="/tasks"]')).toBeNull();
});


it.each([true, false, undefined])('shows the saved task widget only when task_entries=%s', async taskEntries => {
  useSystemStore.setState({ status: { task_entries: taskEntries } as never });
  mockWsClient.call.mockResolvedValue({
    widgets: [{ id: 'my_tasks' }], layout: { widgets: [{ id: 'my_tasks', hidden: false }] },
    tasks: [], approvals: [], incidents: [], events: [], channels: [], users: [], available: false,
  });
  renderWithProviders(<HomePage />);
  await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('dashboard.layout.get'));
  if (taskEntries) expect(await screen.findByText('Recent tasks')).toBeInTheDocument();
  else expect(screen.queryByText('Recent tasks')).not.toBeInTheDocument();
});


describe('HomePage AI questions overview', () => {
  const stat = (agent_id: string, asked: number, overrides: Partial<OwnerAskStats> = {}): OwnerAskStats => ({
    agent_id, asked, answered: 2, option_answers: 1, picked_default: 1, timeout_default: 1, timeout_paused: 1,
    answer_rate: 0.5, default_pick_rate: 1, timeout_default_rate: 0.25,
    median_answer_ms: 1000, median_answer_samples: 2, ...overrides,
  });
  function statsRpc(respond: (range: string) => Promise<OwnerAskStatsResponse>) {
    const fallback = mockWsClient.call.getMockImplementation()!;
    mockWsClient.call.mockImplementation((method, params) => method === 'owner_asks.stats'
      ? respond(params.range)
      : fallback(method, params));
  }
  const admin = () => useAuthStore.setState({ user: { id: 'u1', display_name: 'Alice', role: 'admin' } as never });
  const card = () => screen.getByRole('region', { name: 'AI questions' });

  it('sorts the top five, expands all, and computes weighted totals from all rows', async () => {
    admin();
    statsRpc(async () => ({ enabled: true, agents: [stat('low', 2, { answered: 0, answer_rate: 0 }),
      ...Array.from({ length: 5 }, (_, i) => stat(`worker-${i}`, 10 + i))] }));
    const user = userEvent.setup();
    renderWithProviders(<HomePage />);
    const table = await screen.findByRole('table');
    expect(within(table).queryByText('low')).not.toBeInTheDocument();
    expect(within(table).getAllByRole('row')[1]).toHaveTextContent('worker-4');
    // 62 asks in all six rows, even while only five rows are shown.
    expect(within(card()).getByText('62')).toBeInTheDocument();
    // 10 human answers / (10 human + 6 default + 6 paused), not a mean of row rates.
    expect(within(card()).getByText('45%')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Show all 6' }));
    expect(within(table).getByText('low')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Show top 5' }));
    expect(within(table).queryByText('low')).not.toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'How these numbers work' }));
    expect(within(card()).getByRole('note')).toHaveTextContent('Excludes free-text answers');
  });

  it('switches ranges with the keyboard and ignores a late response from the old range', async () => {
    admin();
    let finishSeven!: (result: OwnerAskStatsResponse) => void;
    const seven = new Promise<OwnerAskStatsResponse>((resolve) => { finishSeven = resolve; });
    statsRpc((range) => range === '7d' ? seven : Promise.resolve({ enabled: true, agents: [stat('thirty-day-worker', 30)] }));
    const user = userEvent.setup();
    renderWithProviders(<HomePage />);
    expect(within(card()).getByRole('status')).toHaveTextContent('Loading AI question statistics');
    screen.getByRole('radio', { name: '7 days' }).focus();
    await user.keyboard('{ArrowRight}');
    expect(screen.getByRole('radio', { name: '30 days' })).toHaveAttribute('aria-checked', 'true');
    expect(screen.getByRole('radio', { name: '30 days' })).toHaveFocus();
    await screen.findByRole('table');
    finishSeven({ enabled: true, agents: [stat('old-range-worker', 99)] });
    await waitFor(() => expect(within(screen.getByRole('table')).getByText('thirty-day-worker')).toBeInTheDocument());
    expect(screen.queryByText('old-range-worker')).not.toBeInTheDocument();
    expect(mockWsClient.call).toHaveBeenCalledWith('owner_asks.stats', { range: '30d' });
  });

  it('explains an empty period, offers 30 days and renders unknown rates as a dash', async () => {
    admin();
    statsRpc(async (range) => ({ enabled: true, agents: range === '7d' ? [] : [stat('waiting', 1, {
      answered: 0, option_answers: 0, picked_default: 0, timeout_default: 0, timeout_paused: 0,
      answer_rate: null, default_pick_rate: null,
    })] }));
    const user = userEvent.setup();
    renderWithProviders(<HomePage />);
    expect(await screen.findByText('No AI employees asked questions during this period.')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'See past 30 days' }));
    const table = await screen.findByRole('table');
    expect(within(table).getAllByText('—')).toHaveLength(2);
  });

  it('retries an isolated statistics failure without removing the other home sections', async () => {
    admin();
    let attempts = 0;
    statsRpc(async () => {
      if (++attempts === 1) throw new Error('unavailable');
      return { enabled: true, agents: [] };
    });
    const user = userEvent.setup();
    renderWithProviders(<HomePage />);
    expect(await screen.findByText('AI question statistics are temporarily unavailable.')).toBeInTheDocument();
    expect(screen.getByText('Cost (24h)')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Retry' }));
    expect(await screen.findByText('No AI employees asked questions during this period.')).toBeInTheDocument();
  });

  it('hides the whole card when owner questions are disabled', async () => {
    admin();
    statsRpc(async () => ({ enabled: false, agents: [] }));
    renderWithProviders(<HomePage />);
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('owner_asks.stats', { range: '7d' }));
    await waitFor(() => expect(screen.queryByRole('region', { name: 'AI questions' })).not.toBeInTheDocument());
  });

  it('does not fetch statistics for employees or while viewing another dashboard', async () => {
    const rendered = renderWithProviders(<HomePage />);
    await screen.findByRole('heading', { level: 1 });
    expect(mockWsClient.call.mock.calls.map(([method]) => method)).not.toContain('owner_asks.stats');
    rendered.unmount();
    admin();
    const fallback = mockWsClient.call.getMockImplementation()!;
    mockWsClient.call.mockImplementation((method, params) => method === 'dashboard.layout.view'
      ? new Promise(() => {})
      : fallback(method, params));
    render(<IntlProvider messages={en} locale="en"><MemoryRouter initialEntries={['/?view_as=bob']}><HomePage /></MemoryRouter></IntlProvider>);
    await screen.findByRole('button', { name: 'Exit view' });
    expect(mockWsClient.call.mock.calls.map(([method]) => method)).not.toContain('owner_asks.stats');
  });

  it('shows manager scope without the admin settings shortcut', async () => {
    useAuthStore.setState({ user: { id: 'u1', display_name: 'Alice', role: 'manager' } as never });
    statsRpc(async () => ({ enabled: true, agents: [stat('managed-worker', 3)] }));
    renderWithProviders(<HomePage />);
    await screen.findByRole('table');
    expect(screen.getByText('AI employees in your scope, past 7 days')).toBeInTheDocument();
    expect(screen.queryByText('Adjust wait time and timeout behavior')).not.toBeInTheDocument();
  });
});
