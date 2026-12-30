import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, screen, waitFor, within } from '@testing-library/react';
import { renderWithProviders } from '@/test/render';
import { mockWsClient } from '@/test/mocks';
import { useAuthStore } from '@/stores/auth-store';
import { api, type OdooAgentConfig } from '@/lib/api';
import {
  DEFAULT_HIGH_RISK_ACTIONS,
  DEFAULT_MODULE_PERMISSIONS,
  validateAutoApproveMaxAmount,
} from '@/lib/odoo-access';
import { OdooAgentHighRiskSection } from './OdooAgentHighRiskSection';
import { useState } from 'react';

function makeAgentConfig(overrides: Partial<OdooAgentConfig> = {}): OdooAgentConfig {
  return {
    agent_id: 'acct-bot',
    configured: true,
    permission_override: 'inherit',
    act_as_requester: false,
    effective_unblock_models: [],
    unblock_inherited: true,
    effective_blocked_models: [],
    allowed_models: [],
    allowed_actions: [],
    company_ids: [],
    api_key_set: false,
    password_set: false,
    module_permissions: structuredClone(DEFAULT_MODULE_PERMISSIONS),
    effective_module_permissions: structuredClone(DEFAULT_MODULE_PERMISSIONS),
    read_only_models: ['account.tax'],
    effective_read_only_models: ['account.account', 'account.tax'],
    high_risk_actions: structuredClone(DEFAULT_HIGH_RISK_ACTIONS),
    ...overrides,
  };
}

function Harness({
  initial,
  onRevoked,
}: {
  initial: OdooAgentConfig;
  onRevoked?: () => void;
}) {
  const [cfg, setCfg] = useState<OdooAgentConfig | null>(initial);
  if (!cfg) return <div data-testid="revoked-cleared">cleared</div>;
  return (
    <OdooAgentHighRiskSection
      agentId={cfg.agent_id}
      config={cfg}
      onUpdated={(updater) => setCfg((curr) => (curr ? updater(curr) : curr))}
      onPermissionRevoked={() => {
        setCfg(null);
        onRevoked?.();
      }}
    />
  );
}

async function confirmRisk(name = 'Save') {
  const dialog = screen.getByRole('dialog');
  const button = within(dialog).getByRole('button', { name });
  expect(button).toBeDisabled();
  fireEvent.click(within(dialog).getByRole('checkbox'));
  fireEvent.click(button);
  await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
}

beforeEach(() => {
  vi.clearAllMocks();
  useAuthStore.setState({
    user: { id: 'admin-1', email: 'admin@example.com', display_name: 'Admin', role: 'admin', status: 'active' },
    isAuthenticated: true,
    authAttempt: 1,
  } as never);
  mockWsClient.call.mockImplementation((method: string, params: unknown) => {
    if (method === 'odoo.agent_access_set') {
      const p = params as Record<string, unknown>;
      return Promise.resolve({
        success: true,
        agent_id: p.agent_id,
        permission_override: 'inherit',
        act_as_requester: false,
        hot_reloaded: true,
        module_permissions: p.module_permissions,
        read_only_models: p.read_only_models,
        high_risk_actions: p.high_risk_actions,
      });
    }
    return Promise.resolve({});
  });
});

describe('OdooAgentHighRiskSection', () => {
  it('renders read-only effective module intersection and company-enforced read-only union', () => {
    const cfg = makeAgentConfig({
      module_permissions: {
        ...structuredClone(DEFAULT_MODULE_PERMISSIONS),
        accounting: { read: true, create: true, write: true, unlink: false },
      },
      // Company caps accounting to read-only.
      effective_module_permissions: structuredClone(DEFAULT_MODULE_PERMISSIONS),
      read_only_models: ['account.tax'],
      effective_read_only_models: ['account.account', 'account.tax'],
    });
    renderWithProviders(<Harness initial={cfg} />);

    // Clearly marks that company ceiling caps agent's accounting create/write.
    expect(screen.getByTestId('odoo-restricted-accounting-create')).toHaveTextContent('Capped by company');
    expect(screen.getByTestId('odoo-restricted-accounting-write')).toHaveTextContent('Capped by company');
    expect(screen.getByTestId('odoo-effective-accounting')).toHaveTextContent('Company limit');

    // Shows effective read-only union and marks company-enforced model.
    const effRo = screen.getByTestId('odoo-effective-read-only');
    expect(effRo).toHaveTextContent('account.account');
    expect(effRo).toHaveTextContent('(company)');
    expect(effRo).toHaveTextContent('account.tax');
  });

  it('defaults post, unpost, and confirm to require_approval and forces confirmation before allow_auto', async () => {
    renderWithProviders(<Harness initial={makeAgentConfig()} />);

    const postSelect = screen.getByLabelText('Post entries');
    const unpostSelect = screen.getByLabelText('Unpost / Cancel / Unreconcile');
    const confirmSelect = screen.getByLabelText('Confirm / Register payment / Reconcile');

    expect(postSelect).toHaveValue('require_approval');
    expect(unpostSelect).toHaveValue('require_approval');
    expect(confirmSelect).toHaveValue('require_approval');

    // Switching post to allow_auto requires explicit high-risk confirmation.
    fireEvent.change(postSelect, { target: { value: 'allow_auto' } });
    expect(mockWsClient.call).not.toHaveBeenCalled();
    const dialog = screen.getByRole('dialog');
    expect(within(dialog).getByText('Allow automatic execution of high-risk accounting actions?')).toBeInTheDocument();
    await confirmRisk('Save');

    await waitFor(() =>
      expect(mockWsClient.call).toHaveBeenCalledWith(
        'odoo.agent_access_set',
        expect.objectContaining({
          agent_id: 'acct-bot',
          acknowledge_risk: true,
          high_risk_actions: expect.objectContaining({ post: 'allow_auto' }),
        }),
      ),
    );

    // Tightening from allow_auto back to deny saves directly without dialog.
    fireEvent.change(screen.getByLabelText('Post entries'), { target: { value: 'deny' } });
    await waitFor(() =>
      expect(mockWsClient.call).toHaveBeenCalledWith(
        'odoo.agent_access_set',
        expect.objectContaining({
          agent_id: 'acct-bot',
          acknowledge_risk: false,
          high_risk_actions: expect.objectContaining({ post: 'deny' }),
        }),
      ),
    );
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it('validates auto_approve_max_amount boundaries and confirms when raising or removing cap under allow_auto', async () => {
    expect(validateAutoApproveMaxAmount('')).toEqual({ valid: true, value: null });
    expect(validateAutoApproveMaxAmount('0')).toEqual({ valid: true, value: 0 });
    expect(validateAutoApproveMaxAmount('5000.25')).toEqual({ valid: true, value: 5000.25 });
    expect(validateAutoApproveMaxAmount('-1')).toEqual({ valid: false, value: null });
    expect(validateAutoApproveMaxAmount('NaN')).toEqual({ valid: false, value: null });
    expect(validateAutoApproveMaxAmount('Infinity')).toEqual({ valid: false, value: null });
    expect(validateAutoApproveMaxAmount('abc')).toEqual({ valid: false, value: null });

    const cfg = makeAgentConfig({
      high_risk_actions: {
        post: 'allow_auto',
        unpost: 'require_approval',
        confirm: 'require_approval',
        auto_approve_max_amount: 1000,
      },
    });
    renderWithProviders(<Harness initial={cfg} />);

    const capInput = screen.getByLabelText('Auto-approve maximum amount (base currency)');
    expect(capInput).toHaveValue('1000');

    // Invalid negative number is blocked client-side.
    fireEvent.change(capInput, { target: { value: '-50' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    expect(screen.getByRole('alert')).toHaveTextContent(/valid non-negative number/);
    expect(mockWsClient.call).not.toHaveBeenCalled();

    // Raising cap from 1000 to 5000 while allow_auto is active requires risk confirmation.
    fireEvent.change(capInput, { target: { value: '5000' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    expect(mockWsClient.call).not.toHaveBeenCalled();
    expect(screen.getByRole('dialog')).toHaveTextContent('Increase or remove auto-approve amount cap?');
    await confirmRisk('Save');

    await waitFor(() =>
      expect(mockWsClient.call).toHaveBeenCalledWith(
        'odoo.agent_access_set',
        expect.objectContaining({
          acknowledge_risk: true,
          high_risk_actions: expect.objectContaining({ auto_approve_max_amount: 5000 }),
        }),
      ),
    );

    // Lowering cap from 5000 to 500 saves directly without risk confirmation.
    fireEvent.change(capInput, { target: { value: '500' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() =>
      expect(mockWsClient.call).toHaveBeenCalledWith(
        'odoo.agent_access_set',
        expect.objectContaining({
          acknowledge_risk: false,
          high_risk_actions: expect.objectContaining({ auto_approve_max_amount: 500 }),
        }),
      ),
    );
  });

  it('blocks agentAccessSet in beforeSend for non-admin and clears cache on same-session permission denied', async () => {
    const onRevoked = vi.fn();
    renderWithProviders(<Harness initial={makeAgentConfig()} onRevoked={onRevoked} />);

    // Open risk dialog, then return forbidden from server within same login session.
    fireEvent.change(screen.getByLabelText('Post entries'), { target: { value: 'allow_auto' } });
    expect(screen.getByRole('dialog')).toBeInTheDocument();

    mockWsClient.call.mockRejectedValueOnce({ code: 'forbidden', message: 'Admin privileges required' });
    const dialog = screen.getByRole('dialog');
    fireEvent.click(within(dialog).getByRole('checkbox'));
    fireEvent.click(within(dialog).getByRole('button', { name: 'Save' }));

    await waitFor(() => expect(onRevoked).toHaveBeenCalledTimes(1));
    expect(screen.getByTestId('revoked-cleared')).toBeInTheDocument();
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();

    // Direct transport guard rejects non-admin before wsClient.call.
    mockWsClient.call.mockClear();
    useAuthStore.setState({
      user: { id: 'mgr-1', email: 'm@example.com', display_name: 'Mgr', role: 'manager', status: 'active' },
      isAuthenticated: true,
    } as never);
    expect(() =>
      api.odoo.agentAccessSet({ agent_id: 'acct-bot', acknowledge_risk: false }),
    ).toThrow();
    expect(mockWsClient.call).not.toHaveBeenCalled();
  });

  it('requires risk confirmation when raising or clearing cap even when all actions are require_approval (P0-4 alignment)', async () => {
    const cfg = makeAgentConfig({
      high_risk_actions: {
        post: 'require_approval',
        unpost: 'require_approval',
        confirm: 'require_approval',
        auto_approve_max_amount: 100,
      },
    });
    renderWithProviders(<Harness initial={cfg} />);

    const capInput = screen.getByLabelText('Auto-approve maximum amount (base currency)');
    expect(capInput).toHaveValue('100');

    // Raising cap from 100 to 200 requires confirmation even with no allow_auto action.
    fireEvent.change(capInput, { target: { value: '200' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    expect(mockWsClient.call).not.toHaveBeenCalled();
    expect(screen.getByRole('dialog')).toHaveTextContent('Increase or remove auto-approve amount cap?');
    await confirmRisk('Save');

    await waitFor(() =>
      expect(mockWsClient.call).toHaveBeenCalledWith(
        'odoo.agent_access_set',
        expect.objectContaining({
          acknowledge_risk: true,
          high_risk_actions: expect.objectContaining({ auto_approve_max_amount: 200 }),
        }),
      ),
    );

    // Clearing cap to blank (unlimited) also requires confirmation.
    fireEvent.change(screen.getByLabelText('Auto-approve maximum amount (base currency)'), { target: { value: '' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    expect(screen.getByRole('dialog')).toHaveTextContent('Increase or remove auto-approve amount cap?');
    await confirmRisk('Save');

    await waitFor(() =>
      expect(mockWsClient.call).toHaveBeenCalledWith(
        'odoo.agent_access_set',
        expect.objectContaining({
          acknowledge_risk: true,
          high_risk_actions: expect.objectContaining({ auto_approve_max_amount: null }),
        }),
      ),
    );
  });

  it('invokes onPermissionRevoked and closes dialog on backend localized admin refusal (P2-2 alignment)', async () => {
    const onRevoked = vi.fn();
    renderWithProviders(<Harness initial={makeAgentConfig()} onRevoked={onRevoked} />);

    fireEvent.change(screen.getByLabelText('Post entries'), { target: { value: 'allow_auto' } });
    expect(screen.getByRole('dialog')).toBeInTheDocument();

    const localizedRefusal = '\u8acb\u4ee5\u7ba1\u7406\u54e1\u5e33\u865f\u767b\u5165\u700f\u89bd\u5668\u5f8c\u7ba1\u7406 Odoo \u6b0a\u9650\u3002';
    mockWsClient.call.mockRejectedValueOnce({ code: '', message: localizedRefusal });
    const dialog = screen.getByRole('dialog');
    fireEvent.click(within(dialog).getByRole('checkbox'));
    fireEvent.click(within(dialog).getByRole('button', { name: 'Save' }));

    await waitFor(() => expect(onRevoked).toHaveBeenCalledTimes(1));
    expect(screen.getByTestId('revoked-cleared')).toBeInTheDocument();
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });
});
