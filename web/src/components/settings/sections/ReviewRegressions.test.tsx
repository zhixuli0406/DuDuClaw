import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { IntlProvider } from 'react-intl';
import { MemoryRouter } from 'react-router';
import { mockWsClient } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { useAuthStore } from '@/stores/auth-store';
import en from '@/i18n/en.json';
import ja from '@/i18n/ja-JP.json';
import { RedactionConsistencyCard } from './RedactionConsistencyCard';
import { ConfirmPolicySection } from './ConfirmPolicySection';
import { StandingSendSettingsSection } from './StandingSendSettingsSection';

const stepUp = vi.hoisted(() => ({ ensure: vi.fn(), invalidate: vi.fn() }));
vi.mock('@/components/step-up/useAdminStepUp', () => ({ useAdminStepUp: () => ({ ...stepUp, dialog: null }) }));
const proof = Array(32).fill(7);

beforeEach(() => {
  stepUp.ensure.mockResolvedValue(proof);
  mockWsClient.call.mockReset();
  useAuthStore.setState({ user: { id: 'admin', role: 'admin' } } as never);
});
describe('review settings regressions', () => {
  it('preserves the dirty redaction draft and consent across locale and callback changes', async () => {
    const snapshot = { hash: 'original', risk_notice: 'Shared token risk', effective_scope: 'employee', consistency: { scope: 'employee', categories: [] } };
    mockWsClient.call.mockImplementation(async method => {
      if (method === 'redaction.consistency.get') return snapshot;
      if (method === 'redaction.consistency.set') return { success: true, applied: true, hash: 'next', consistency: { scope: 'organization', categories: [] } };
      return null;
    });
    const ui = (locale: string) => <IntlProvider locale={locale} messages={locale === 'en' ? en : ja}><MemoryRouter>
      <RedactionConsistencyCard enabled fieldRules={[]} profiles={[]} onLoaded={() => {}} />
    </MemoryRouter></IntlProvider>;
    const view = render(ui('en'));
    fireEvent.click(await screen.findByRole('radio', { name: 'Organization' }));
    fireEvent.click(screen.getByRole('checkbox', { name: 'I understand the impact of enabling this' }));
    fireEvent.click(screen.getByRole('button', { name: 'Confirm' }));
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    view.rerender(ui('ja'));
    expect(screen.getByRole('radio', { name: ja['redaction.consistency.organization'] })).toBeChecked();
    expect(mockWsClient.call.mock.calls.filter(([method]) => method === 'redaction.consistency.get')).toHaveLength(1);
    fireEvent.click(screen.getByRole('button', { name: ja['redaction.consistency.save'] }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('redaction.consistency.set', {
      step_up_csrf: proof, expected_hash: 'original', scope: 'organization', categories: [], acknowledge_risk: snapshot.risk_notice,
    }));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });
  it('bases the standing notice on the saved settings when the switch is edited', async () => {
    mockWsClient.call.mockResolvedValue({ readable: true, hash: 'hash', enabled: false,
      settings: { enabled: false, max_daily_per_grant: 10, max_grants_per_user: 3, max_valid_days: 30 } });
    renderWithProviders(<StandingSendSettingsSection />);
    fireEvent.click(await screen.findByRole('switch'));
    expect(screen.getByText(en['security.standingSend.paused'])).toBeVisible();
    expect(screen.queryByText(en['security.standingSend.inactive'])).not.toBeInTheDocument();
  });
  it.each([{ code: 'stale_hash', message: 'Concurrent change' }, '設定已變更，請重新整理後再試。'])('uses a load error state and asks for reload after a stale-hash save: %s', async (failure) => {
    const policy = { mail_external: 'owner', mail_internal: 'owner', chat_on_behalf: 'owner', odoo_message: 'owner',
      external_api: 'approver', delete: 'approver', purchase: 'approver', internal_domains: [], agents: {} };
    let failLoad = true;
    mockWsClient.call.mockImplementation(async method => {
      if (method === 'agents.list') return { agents: [] };
      if (method === 'approvals.confirm_policy.set') throw failure;
      if (failLoad) throw new Error('offline');
      return { readable: true, hash: 'hash', policy, effective: policy, mail_requester_approval: true };
    });
    renderWithProviders(<ConfirmPolicySection />);
    expect(await screen.findByRole('alert')).toHaveTextContent(en['security.confirmPolicy.loadError']);
    failLoad = false;
    fireEvent.click(screen.getByRole('button', { name: 'Reload confirmation policy' }));
    fireEvent.change(await screen.findByRole('combobox', { name: 'Mail outside the company' }), { target: { value: 'approver' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save confirmation policy' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(en['security.confirmPolicy.staleError']);
  });
});


it('retains a dirty draft and its original hash when retry refetches settings', async () => {
  let reads = 0;
  mockWsClient.call.mockImplementation(async method => {
    if (method === 'redaction.consistency.get') return { hash: ++reads === 1 ? 'original' : 'concurrent', risk_notice: 'Risk',
      effective_scope: 'employee', consistency: { scope: 'employee', categories: [] } };
    if (method === 'redaction.consistency.set') throw new Error('offline');
    return null;
  });
  renderWithProviders(<RedactionConsistencyCard enabled fieldRules={[]} profiles={[]} onLoaded={() => {}} />);
  await screen.findByRole('radio', { name: 'Per AI employee' });
  const toggle = screen.getAllByRole('switch')[0];
  fireEvent.click(toggle);
  expect(toggle).toBeChecked();
  fireEvent.click(screen.getByRole('button', { name: 'Save' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Retry' }));
  await waitFor(() => expect(reads).toBe(2));
  await waitFor(() => expect(screen.getByRole('button', { name: 'Save' })).toBeEnabled());
  expect(toggle).toBeChecked();
  fireEvent.click(screen.getByRole('button', { name: 'Save' }));
  await waitFor(() => expect(mockWsClient.call.mock.calls.filter(([method]) => method === 'redaction.consistency.set')).toHaveLength(2));
  expect(mockWsClient.call.mock.calls.filter(([method]) => method === 'redaction.consistency.set').every(([, params]) => params.expected_hash === 'original')).toBe(true);
});
