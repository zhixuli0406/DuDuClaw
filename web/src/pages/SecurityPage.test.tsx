import { describe, it, expect, vi, beforeEach } from 'vitest';
import { screen, fireEvent, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { mockWsClient } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { SecurityPage } from './SecurityPage';
import { useConnectionStore } from '@/stores/connection-store';
import { useAuthStore } from '@/stores/auth-store';
import { mfaApi } from '@/lib/mfa-api';
import { useSystemStore } from '@/stores/system-store';

/** Shared response shape — satisfies security.status() / auditLog() /
 *  killswitch.get() in one mocked call (see the first test's own note). */
const SECURITY_RESPONSE = {
  grants: [],
  enabled: false, channels: ['telegram'], step_up_methods: ['web'], card_valid_hours: 168,
  readable: true, hash: 'chat-hash', enabled_ack: null, kinds: [], t1_kinds: [],
  admins: [], web_link_available: false, unsupported_channels_ignored: false,
  events: [],
  triggers: {
    max_replies_per_minute: 30,
    max_consecutive_errors: 5,
    error_rate_threshold: 0.5,
    cost_limit_usd: 10,
  },
  circuit_breaker: {
    frequency_window_secs: 60,
    frequency_max_replies: 20,
    similarity_threshold: 0.8,
    token_explosion_multiplier: 5,
    cooldown_secs: 30,
    half_open_allow_count: 3,
  },
  safety_words: { stop: ['stop'], stop_all: [], resume: [], status: [] },
  defensive_prompt: { enabled: true, languages: ['zh-TW'] },
};

beforeEach(() => {
  vi.clearAllMocks();
  useConnectionStore.setState({ state: 'authenticated' as never, error: null });
  // Default to the non-personal layout; the D9 split tests opt into Personal.
  useSystemStore.setState({ status: null } as never);
  // AdvancedSection remembers open/closed per storageKey in localStorage —
  // clear so the D9 fold test always starts from the documented collapsed default.
  try { localStorage.clear(); } catch { /* jsdom */ }
});

describe('SecurityPage', () => {
  it('renders the security heading and audit empty state', async () => {
    // A single mocked WS response shape must satisfy security.status(),
    // security.auditLog() (reads `.events`), and killswitch.get() (reads
    // triggers/circuit_breaker/safety_words/defensive_prompt) — the page
    // renders defensively via optional chaining for the fields this shape
    // doesn't carry (credential_proxy / mount_guard / rbac / rate_limiter).
    mockWsClient.call.mockResolvedValue({
      events: [],
      triggers: {
        max_replies_per_minute: 0,
        max_consecutive_errors: 0,
        error_rate_threshold: 0,
        cost_limit_usd: 0,
      },
      circuit_breaker: {
        frequency_window_secs: 0,
        frequency_max_replies: 0,
        similarity_threshold: 0,
        token_explosion_multiplier: 1,
        cooldown_secs: 0,
        half_open_allow_count: 1,
      },
      safety_words: { stop: [], stop_all: [], resume: [], status: [] },
      defensive_prompt: { enabled: false, languages: [] },
    });

    renderWithProviders(<SecurityPage />);

    expect(screen.getByText('Security')).toBeInTheDocument();
    expect(await screen.findByText('No security events')).toBeInTheDocument();
  });

  it('renders the killswitch editor once config loads', async () => {
    mockWsClient.call.mockResolvedValue({
      events: [],
      triggers: {
        max_replies_per_minute: 30,
        max_consecutive_errors: 5,
        error_rate_threshold: 0.5,
        cost_limit_usd: 10,
      },
      circuit_breaker: {
        frequency_window_secs: 60,
        frequency_max_replies: 20,
        similarity_threshold: 0.8,
        token_explosion_multiplier: 5,
        cooldown_secs: 30,
        half_open_allow_count: 3,
      },
      safety_words: { stop: ['stop'], stop_all: [], resume: [], status: [] },
      defensive_prompt: { enabled: true, languages: ['zh-TW'] },
    });

    renderWithProviders(<SecurityPage />);

    expect(await screen.findByText('Kill Switch')).toBeInTheDocument();
  });

  // D9 (09-edition-split-features.md §4) — the organisation-scale cards have
  // no single-owner counterpart and stay off the page entirely.
  // G2 (2026-09 feature audit): the credential-proxy and mount-guard cards
  // were removed — their Rust modules were deleted and the numbers measured
  // something other than what the labels claimed. What stays organisation-
  // scale on this page is the RBAC matrix.
  it('enterprise: renders the RBAC card and no removed credential/mount cards', async () => {
    mockWsClient.call.mockResolvedValue(SECURITY_RESPONSE);
    renderWithProviders(<SecurityPage />);
    expect(await screen.findByText('Role permissions')).toBeInTheDocument();
    expect(screen.queryByText('Credential proxy')).not.toBeInTheDocument();
    expect(screen.queryByText('Mount guard')).not.toBeInTheDocument();
    // Kill switch is unfolded by default on this edition.
    expect(screen.getByText('Kill Switch')).toBeInTheDocument();
  });

  it('personal: hides RBAC, folds audit log + kill switch', async () => {
    const user = userEvent.setup();
    useSystemStore.setState({ status: { edition_profile: 'personal' } as never });
    mockWsClient.call.mockResolvedValue(SECURITY_RESPONSE);
    renderWithProviders(<SecurityPage />);

    // Organisation-scale cards are gone, not just collapsed.
    expect(screen.queryByText('Role permissions')).not.toBeInTheDocument();
    expect(screen.queryByText('Credential proxy')).not.toBeInTheDocument();
    expect(screen.queryByText('Mount guard')).not.toBeInTheDocument();

    // Audit log + kill switch are reachable but start folded (D9 "頁內摺疊區").
    expect(screen.queryByText('Kill Switch')).not.toBeInTheDocument();
    const toggle = screen.getByRole('button', { name: /Advanced: logs & emergency brake/i });
    await user.click(toggle);
    expect(await screen.findByText('Kill Switch')).toBeInTheDocument();
    expect(screen.getByText('Security Audit Log')).toBeInTheDocument();
  });
});


describe('Mail requester approval setting', () => {
  it('defaults on and saves only the explicit Admin opt-out', async () => {
    mockWsClient.call.mockResolvedValue({ ...SECURITY_RESPONSE, config: '[security]\n', success: true });
    renderWithProviders(<SecurityPage />);
    const toggle = await screen.findByRole('switch', { name: 'Let the requester confirm outgoing mail' });
    await waitFor(() => expect(toggle).toBeChecked());
    fireEvent.click(toggle);
    fireEvent.click(screen.getByRole('button', { name: 'Save outgoing data guard' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('system.update_config', { security: { mail_requester_approval: false } }));
  });

  it.each(['false', '"invalid"'])('shows %s as Admin-only', async (value) => {
    mockWsClient.call.mockResolvedValue({ ...SECURITY_RESPONSE, config: `[security]\nmail_requester_approval=${value}` });
    renderWithProviders(<SecurityPage />);
    const toggle = await screen.findByRole('switch', { name: 'Let the requester confirm outgoing mail' });
    await waitFor(() => expect(toggle).toBeEnabled());
    expect(toggle).not.toBeChecked();
  });
});

describe('Recipient guard setting', () => {
  it('defaults to shadow and writes only the recipient setting', async () => {
    mockWsClient.call.mockResolvedValue({ ...SECURITY_RESPONSE, config: '[security]\n', success: true });
    renderWithProviders(<SecurityPage />);
    const select = await screen.findByLabelText('Recipient guard');
    await waitFor(() => expect(select).toHaveValue('shadow'));
    fireEvent.change(select, { target: { value: 'ask' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save outgoing data guard' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('system.update_config', { security: { recipient_guard: 'ask' } }));
  });

  it('shows an unknown configured recipient mode as ask', async () => {
    mockWsClient.call.mockResolvedValue({ ...SECURITY_RESPONSE, config: '[security]\nrecipient_guard="unknown"' });
    renderWithProviders(<SecurityPage />);
    const select = await screen.findByLabelText('Recipient guard');
    await waitFor(() => expect(select).toHaveValue('ask'));
  });
});

describe('Egress guard setting', () => {
  it('defaults to shadow and writes only the chosen security setting', async () => {
    mockWsClient.call.mockResolvedValue({ ...SECURITY_RESPONSE, config: '[security]\n', success: true });
    renderWithProviders(<SecurityPage />);
    const select = await screen.findByLabelText('Mode');
    await waitFor(() => expect(select).toHaveValue('shadow'));
    fireEvent.change(select, { target: { value: 'ask' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save outgoing data guard' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('system.update_config', { security: { egress_guard: 'ask' } }));
  });
});


describe('Egress Bash exposure notice', () => {
  it('lists server-resolved employee overrides even when the global mode is shadow', async () => {
    mockWsClient.call.mockResolvedValue({
      ...SECURITY_RESPONSE,
      config: '[security]\negress_guard="shadow"',
      egress_bash_exposure: [{ agent_id: 'shell-worker', mode: 'ask' }, { agent_id: 'restricted-worker', mode: 'block' }],
    });
    renderWithProviders(<SecurityPage />);
    expect(await screen.findByText('shell-worker · Ask before sending')).toBeInTheDocument();
    expect(screen.getByText('restricted-worker · Block sending')).toBeInTheDocument();
    expect(screen.getByText(/Bash hooks are a speed bump and telemetry/)).toBeInTheDocument();
    expect(screen.getByText(/task sandbox covers delegated tasks only/)).toBeInTheDocument();
  });

  // Not run: builds and tests are prohibited on the memory-constrained host.
  it('shows recipient-only ask exposure when outgoing data guard is off', async () => {
    mockWsClient.call.mockResolvedValue({
      ...SECURITY_RESPONSE,
      config: '[security]\negress_guard="off"\nrecipient_guard="ask"',
      egress_bash_exposure: [{ agent_id: 'recipient-worker', mode: 'ask' }],
    });
    renderWithProviders(<SecurityPage />);
    expect(await screen.findByText('recipient-worker · Ask before sending')).toBeInTheDocument();
    expect(screen.getByText(/Bash hooks are a speed bump and telemetry/)).toBeInTheDocument();
  });

  // Not run: builds and tests are prohibited on the memory-constrained host.
  it('reports unavailable exposure data when only recipient guard enforces', async () => {
    mockWsClient.call.mockResolvedValue({
      ...SECURITY_RESPONSE, config: '[security]\negress_guard="off"\nrecipient_guard="ask"',
    });
    renderWithProviders(<SecurityPage />);
    expect(await screen.findByText(/Could not verify which employees/)).toBeInTheDocument();
  });

  it('does not show a warning when the server reports no exposed employees', async () => {
    mockWsClient.call.mockResolvedValue({ ...SECURITY_RESPONSE, config: '[security]\negress_guard="block"', egress_bash_exposure: [] });
    renderWithProviders(<SecurityPage />);
    await waitFor(() => expect(screen.getByLabelText('Mode')).toHaveValue('block'));
    expect(screen.queryByText(/Bash hooks are a speed bump and telemetry/)).not.toBeInTheDocument();
    expect(screen.queryByText(/Could not verify which employees/)).not.toBeInTheDocument();
  });

  it('reports unavailable exposure data in enforcing mode', async () => {
    mockWsClient.call.mockResolvedValue({ ...SECURITY_RESPONSE, config: '[security]\negress_guard="ask"' });
    renderWithProviders(<SecurityPage />);
    expect(await screen.findByText(/Could not verify which employees/)).toBeInTheDocument();
  });

  it('refreshes exposure after saving the guard mode', async () => {
    mockWsClient.call.mockImplementation(async (method: string) => ({
      ...SECURITY_RESPONSE,
      config: '[security]\negress_guard="shadow"',
      success: true,
      egress_bash_exposure: method === 'security.status' ? [] : undefined,
    }));
    renderWithProviders(<SecurityPage />);
    await waitFor(() => expect(screen.getByLabelText('Mode')).toHaveValue('shadow'));
    const initialCalls = mockWsClient.call.mock.calls.filter(([method]) => method === 'security.status').length;
    fireEvent.change(screen.getByLabelText('Mode'), { target: { value: 'ask' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save outgoing data guard' }));
    await waitFor(() => expect(mockWsClient.call.mock.calls.filter(([method]) => method === 'security.status')).toHaveLength(initialCalls + 1));
  });
});


describe('Egress shadow report', () => {
  const emptyReport = {
    days: 7, total: 0, ticket_total: 0,
    by_employee: [], by_tool: [], by_source_class: [], daily: [], by_transport: [],
  };

  it('shows an honest empty state without claiming zero future approvals', async () => {
    mockWsClient.call.mockImplementation(async (method: string) => method === 'security.egress_shadow_report'
      ? emptyReport : { ...SECURITY_RESPONSE, config: '[security]\n' });
    renderWithProviders(<SecurityPage />);
    expect(await screen.findByText('No observations in this period')).toBeInTheDocument();
    expect(screen.queryByText(/would have created 0 approval requests/)).not.toBeInTheDocument();
    expect(mockWsClient.call).toHaveBeenCalledWith('security.egress_shadow_report', { days: 7 });
  });

  it('counts would-be tickets separately from refusal observations and shows breakdowns', async () => {
    mockWsClient.call.mockImplementation(async (method: string) => method === 'security.egress_shadow_report'
      ? { ...emptyReport, total: 5, ticket_total: 3,
        by_employee: [{ key: 'analyst', count: 5 }],
        by_tool: [{ key: 'send_message', count: 5 }],
        by_source_class: [{ key: 'memory', count: 5 }],
        daily: [{ key: '2026-10-30', count: 5 }],
        by_transport: [{ key: 'hook', count: 2 }, { key: 'mcp', count: 3 }],
      } : { ...SECURITY_RESPONSE, config: '[security]\n' });
    renderWithProviders(<SecurityPage />);
    expect(await screen.findByText('Ask before sending would have created 3 approval requests over these 7 days')).toBeInTheDocument();
    expect(screen.getByText('analyst')).toBeInTheDocument();
    expect(screen.getByText('send_message')).toBeInTheDocument();
    expect(screen.getByText('Built-in web and shell tools')).toBeInTheDocument();
    expect(screen.getByText('Platform and connected tools')).toBeInTheDocument();
  });

  it('requests the selected 30-day window', async () => {
    mockWsClient.call.mockImplementation(async (method: string, params?: { days?: number }) => method === 'security.egress_shadow_report'
      ? { ...emptyReport, days: params?.days } : { ...SECURITY_RESPONSE, config: '[security]\n' });
    renderWithProviders(<SecurityPage />);
    await screen.findByText('No observations in this period');
    fireEvent.change(screen.getByLabelText('Period'), { target: { value: '30' } });
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('security.egress_shadow_report', { days: 30 }));
  });

  it('shows a report error instead of an empty result when reading fails', async () => {
    mockWsClient.call.mockImplementation(async (method: string) => {
      if (method === 'security.egress_shadow_report') throw new Error('unavailable');
      return { ...SECURITY_RESPONSE, config: '[security]\n' };
    });
    renderWithProviders(<SecurityPage />);
    expect(await screen.findByText('Could not load observations. Try again later.')).toBeInTheDocument();
    expect(screen.queryByText('No observations in this period')).not.toBeInTheDocument();
  });
});

it('keeps the existing MFA policy switch reachable on Personal for an Admin', async () => {
  const previousUser = useAuthStore.getState().user;
  useAuthStore.setState({ user: { id: 'admin', role: 'admin' } as never });
  useSystemStore.setState({ status: { edition_profile: 'personal' } as never });
  mockWsClient.call.mockResolvedValue(SECURITY_RESPONSE);
  const overview = vi.spyOn(mfaApi, 'overview').mockResolvedValue({ enforced: true, policy: { degraded: false }, users: [] });
  try {
    renderWithProviders(<SecurityPage />);
    expect(await screen.findByRole('switch', { name: 'Stop requiring two-factor login' })).toBeEnabled();
    expect(screen.queryByText('Role permissions')).toBeNull();
  } finally {
    useAuthStore.setState({ user: previousUser });
    overview.mockRestore();
  }
});

describe('Knowledge owner self-add master setting', () => {
  it('defaults off and saves an administrator opt-in', async () => {
    useAuthStore.setState({ user: { id: 'admin', role: 'admin' } } as never);
    mockWsClient.call.mockResolvedValue({ ...SECURITY_RESPONSE, config: '[knowledge]\n', success: true });
    renderWithProviders(<SecurityPage />);
    const toggle = await screen.findByRole('switch', { name: 'Allow owners to enable AI self-add' });
    await waitFor(() => expect(toggle).toBeEnabled());
    expect(toggle).not.toBeChecked();
    fireEvent.click(toggle);
    fireEvent.click(screen.getByRole('button', { name: 'Save outgoing data guard' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('system.update_config', { knowledge: { owner_self_add: true } }));
  });

  it('hides the master switch from non-administrators', () => {
    useAuthStore.setState({ user: { id: 'member', role: 'employee' } } as never);
    mockWsClient.call.mockResolvedValue(SECURITY_RESPONSE);
    renderWithProviders(<SecurityPage />);
    expect(screen.queryByRole('switch', { name: 'Allow owners to enable AI self-add' })).toBeNull();
    expect(screen.queryByText('Approve in chat')).not.toBeInTheDocument();
    expect(mockWsClient.call).not.toHaveBeenCalledWith('approvals.chat_admin.get', {});
  });
});

// RM-028 P15: exact RPC contracts for the sections mounted by SecurityPage.
import { ConfirmPolicySection, confirmPolicyLoosens } from '@/components/settings/sections/ConfirmPolicySection';
import { StandingSendSettingsSection } from '@/components/settings/sections/StandingSendSettingsSection';
import type { ConfirmPolicy } from '@/lib/api';
import { afterEach } from 'vitest';

const CONFIRM_POLICY: ConfirmPolicy = {
  mail_external: 'owner', mail_internal: 'owner', chat_on_behalf: 'owner',
  odoo_message: 'approver', external_api: 'approver', delete: 'approver', purchase: 'approver',
  internal_domains: [], agents: {},
};
const CONFIRM_SNAPSHOT = {
  readable: true, hash: 'policy-hash', policy: CONFIRM_POLICY, effective: CONFIRM_POLICY,
  mail_requester_approval: true, forbid_self_approval: false,
  fixed_categories: ['external_api', 'delete', 'purchase'],
};
const STANDING_SNAPSHOT = {
  grants: [],
  readable: true, hash: 'standing-hash', enabled: false, risk_notice: 'risk',
  settings: { enabled: false, max_daily_per_grant: 20, max_grants_per_user: 10, max_valid_days: 90 },
};

describe('Actions requiring confirmation (P15)', () => {
  let previousUser: ReturnType<typeof useAuthStore.getState>['user'];
  beforeEach(() => {
    previousUser = useAuthStore.getState().user;
    useAuthStore.setState({ user: { id: 'admin', role: 'admin' } as never });
    mockWsClient.call.mockImplementation(async (method: string) => {
      if (method === 'approvals.confirm_policy.get') return CONFIRM_SNAPSHOT;
      if (method === 'agents.list') return { agents: [{ name: 'assistant', display_name: 'Assistant' }] };
      if (method === 'approvals.standing_send.list') return { grants: [], enabled: false, readable: true };
      if (method === 'approvals.standing_send.get' || method === 'approvals.standing_send.set') return STANDING_SNAPSHOT;
      return { success: true, hash: 'next-hash' };
    });
  });
  afterEach(() => { useAuthStore.setState({ user: previousUser }); });

  it('requires a fresh acknowledgement before widening and sends the backend ack', async () => {
    renderWithProviders(<ConfirmPolicySection />);
    fireEvent.change(await screen.findByLabelText('Send Odoo messages'), { target: { value: 'owner' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save confirmation policy' }));
    expect(await screen.findByRole('button', { name: 'Confirm change' })).toBeDisabled();
    expect(mockWsClient.call).not.toHaveBeenCalledWith('approvals.confirm_policy.set', expect.anything());
    await waitFor(() => expect(screen.getByRole('checkbox')).toHaveFocus());
    fireEvent.click(screen.getByRole('checkbox'));
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
    fireEvent.click(screen.getByRole('button', { name: 'Save confirmation policy' }));
    expect(await screen.findByRole('button', { name: 'Confirm change' })).toBeDisabled();
    fireEvent.click(screen.getByRole('checkbox'));
    fireEvent.click(screen.getByRole('button', { name: 'Confirm change' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('approvals.confirm_policy.set', {
      expected_hash: 'policy-hash', acknowledge_risk: true, policy: { ...CONFIRM_POLICY, odoo_message: 'owner' },
    }));
  });

  it('keeps fixed rows read-only and lets an Admin tighten Gmail confirmation without ack', async () => {
    renderWithProviders(<ConfirmPolicySection />);
    expect(await screen.findByLabelText('Call external systems')).toBeDisabled();
    expect(screen.getByLabelText('Delete')).toBeDisabled();
    expect(screen.getByLabelText('Payments')).toBeDisabled();
    expect(screen.getByLabelText('Mail outside the company')).toHaveValue('owner');
    expect(screen.getByText(/Includes regular mail and sending Gmail drafts/)).toBeInTheDocument();
    fireEvent.change(screen.getByLabelText('Mail outside the company'), { target: { value: 'approver' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save confirmation policy' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('approvals.confirm_policy.set', {
      expected_hash: 'policy-hash', policy: { ...CONFIRM_POLICY, mail_external: 'approver' },
    }));
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('shows Personal Admins the policy and hides both sections from other roles without Admin RPCs', async () => {
    useSystemStore.setState({ status: { edition_profile: 'personal' } as never });
    const view = renderWithProviders(<ConfirmPolicySection />);
    expect(await screen.findByLabelText('Mail outside the company')).toBeEnabled();
    view.unmount(); mockWsClient.call.mockClear();
    useAuthStore.setState({ user: { id: 'manager', role: 'manager' } as never });
    renderWithProviders(<><ConfirmPolicySection /><StandingSendSettingsSection /></>);
    expect(screen.queryByText('Actions requiring confirmation')).toBeNull();
    expect(mockWsClient.call).not.toHaveBeenCalled();
  });

  it('restores persisted values and displays stale-hash refusals after failed writes', async () => {
    mockWsClient.call.mockImplementation(async (method: string) => {
      if (method === 'approvals.confirm_policy.set') throw new Error('設定已變更，請重新整理後再試。');
      return method === 'agents.list' ? { agents: [] } : CONFIRM_SNAPSHOT;
    });
    renderWithProviders(<ConfirmPolicySection />);
    fireEvent.change(await screen.findByLabelText('Mail outside the company'), { target: { value: 'approver' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save confirmation policy' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('These settings have changed. Reload before saving again.');
    expect(screen.getByLabelText('Mail outside the company')).toHaveValue('owner');
  });

  it('requires ack when restoring an employee exception to an owner-confirmed company default', async () => {
    const policy = { ...CONFIRM_POLICY, agents: { assistant: { mail_external: 'approver' as const } } };
    mockWsClient.call.mockImplementation(async (method: string) => method === 'agents.list'
      ? { agents: [{ name: 'assistant', display_name: 'Assistant' }] } : { ...CONFIRM_SNAPSHOT, policy });
    renderWithProviders(<ConfirmPolicySection />);
    fireEvent.change(await screen.findByLabelText('Choose an AI employee'), { target: { value: 'assistant' } });
    fireEvent.click(screen.getByRole('button', { name: 'Restore company default' }));
    fireEvent.click(screen.getByRole('button', { name: 'Save confirmation policy' }));
    expect(await screen.findByRole('button', { name: 'Confirm change' })).toBeDisabled();
  });

  it('detects domain reclassification and inherited employee modes as relaxations', () => {
    const before = { ...CONFIRM_POLICY, mail_external: 'approver' as const };
    expect(confirmPolicyLoosens(before, { ...before, internal_domains: ['example.com'] })).toBe(true);
    expect(confirmPolicyLoosens({ ...CONFIRM_POLICY, agents: { assistant: { mail_external: 'approver' } } }, CONFIRM_POLICY)).toBe(true);
    expect(confirmPolicyLoosens(CONFIRM_POLICY, before)).toBe(false);
  });

  it('shows legacy and self-approval masks and acknowledges legacy migration', async () => {
    mockWsClient.call.mockImplementation(async (method: string) => method === 'agents.list' ? { agents: [] }
      : { ...CONFIRM_SNAPSHOT, mail_requester_approval: false, forbid_self_approval: true });
    renderWithProviders(<ConfirmPolicySection />);
    expect(await screen.findByText(/Owner mail confirmation is disabled/)).toBeInTheDocument();
    expect(screen.getByText(/Self-approval is forbidden/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Manage mail with this table' }));
    expect(await screen.findByRole('button', { name: 'Confirm change' })).toBeDisabled();
    fireEvent.click(screen.getByRole('checkbox'));
    fireEvent.click(screen.getByRole('button', { name: 'Confirm change' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('system.update_config', { security: { mail_requester_approval: true } }));
  });

  it('shows unreadable policy warnings and disables writes without a hash', async () => {
    mockWsClient.call.mockResolvedValue({ ...CONFIRM_SNAPSHOT, readable: false, hash: null });
    renderWithProviders(<ConfirmPolicySection />);
    expect(await screen.findByText(/All categories currently require designated approval/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Save confirmation policy' })).toBeDisabled();
    expect(screen.getByLabelText('Mail outside the company')).toBeDisabled();
  });

  it('requires ack when saving enabled standing mail settings', async () => {
    renderWithProviders(<StandingSendSettingsSection />);
    fireEvent.click(await screen.findByRole('switch', { name: 'Standing mail authorization' }));
    fireEvent.click(screen.getByRole('button', { name: 'Save standing mail settings' }));
    expect(await screen.findByRole('button', { name: 'Confirm change' })).toBeDisabled();
    expect(screen.getByText(/Body text may change; sent mail cannot be recalled/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole('checkbox'));
    fireEvent.click(screen.getByRole('button', { name: 'Confirm change' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('approvals.standing_send.set', {
      ...STANDING_SNAPSHOT.settings, enabled: true, expected_hash: 'standing-hash', acknowledge_risk: true,
    }));
  });

  it('rejects invalid standing limits without writing', async () => {
    renderWithProviders(<StandingSendSettingsSection />);
    fireEvent.change(await screen.findByLabelText('Daily emails per grant'), { target: { value: '201' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save standing mail settings' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Enter whole numbers');
    expect(mockWsClient.call).not.toHaveBeenCalledWith('approvals.standing_send.set', expect.anything());
  });
});

describe('P15 standing mail tightening', () => {
  const previousUser = useAuthStore.getState().user;
  afterEach(() => { useAuthStore.setState({ user: previousUser }); });
  it('can disable standing mail without risk acknowledgement or deleting grants', async () => {
    useAuthStore.setState({ user: { id: 'admin', role: 'admin' } as never });
    mockWsClient.call.mockResolvedValue({ ...STANDING_SNAPSHOT, enabled: true,
      settings: { ...STANDING_SNAPSHOT.settings, enabled: true } });
    renderWithProviders(<StandingSendSettingsSection />);
    fireEvent.click(await screen.findByRole('switch', { name: 'Standing mail authorization' }));
    fireEvent.click(screen.getByRole('button', { name: 'Save standing mail settings' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('approvals.standing_send.set', {
      ...STANDING_SNAPSHOT.settings, expected_hash: 'standing-hash',
    }));
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(mockWsClient.call).not.toHaveBeenCalledWith('approvals.standing_send.revoke', expect.anything());
  });

  it('requires renewed acknowledgement when lowering limits while enabled', async () => {
    useAuthStore.setState({ user: { id: 'admin', role: 'admin' } as never });
    mockWsClient.call.mockResolvedValue({ ...STANDING_SNAPSHOT, enabled: true,
      settings: { ...STANDING_SNAPSHOT.settings, enabled: true } });
    renderWithProviders(<StandingSendSettingsSection />);
    fireEvent.change(await screen.findByLabelText('Daily emails per grant'), { target: { value: '10' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save standing mail settings' }));
    expect(await screen.findByRole('button', { name: 'Confirm change' })).toBeDisabled();
    expect(mockWsClient.call).not.toHaveBeenCalledWith('approvals.standing_send.set', expect.anything());
  });
});
