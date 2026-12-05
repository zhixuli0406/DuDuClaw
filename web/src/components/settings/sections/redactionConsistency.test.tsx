import { beforeEach, describe, expect, it, vi } from 'vitest';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { mockWsClient } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { useAuthStore } from '@/stores/auth-store';
import { RedactionConsistencyCard } from './RedactionConsistencyCard';
import { fieldRuleCategoryDefault } from './redactionConsistency';

const stepUp = vi.hoisted(() => ({ ensure: vi.fn(), invalidate: vi.fn() }));
vi.mock('@/components/step-up/useAdminStepUp', () => ({ useAdminStepUp: () => ({ ...stepUp, dialog: null }) }));
const proof = Array(32).fill(7);

const risk = 'Exact backend risk notice';
const state = { consistency: { categories: [], scope: 'employee', organization_ack: null }, effective_scope: 'employee', hash: 'revision-1', risk_notice: risk };
const loaded = vi.fn();
function renderCard(enabled = true) {
  return renderWithProviders(<RedactionConsistencyCard enabled={enabled} fieldRules={[{ id: 'mobile', category: 'TW_MOBILE', cross_session_stable: true } as never]} profiles={[]} onLoaded={loaded} />);
}
beforeEach(() => {
  stepUp.ensure.mockResolvedValue(proof);
  vi.clearAllMocks();
  useAuthStore.setState({ user: { id: 'admin', role: 'admin' } as never });
  mockWsClient.call.mockImplementation((method: string, params: any) => {
    if (method === 'redaction.consistency.get') return Promise.resolve(state);
    if (method === 'redaction.consistency.set') return Promise.resolve({ success: true, applied: true, hash: 'revision-2', consistency: { categories: params.categories, scope: params.scope, organization_ack: params.scope === 'organization' ? { by: 'admin', at: '2026-12-02T00:00:00Z' } : null } });
    return Promise.resolve(null);
  });
});
describe('redactionConsistency', () => {
  it('defaults built-ins to saved settings, custom categories on, and unknown settings to unavailable', () => {
    expect(fieldRuleCategoryDefault('TW_MOBILE', state.consistency as never)).toBe(false);
    expect(fieldRuleCategoryDefault('TW_MOBILE', { ...state.consistency, categories: ['TW_MOBILE'] } as never)).toBe(true);
    expect(fieldRuleCategoryDefault('CUSTOM', null)).toBe(true);
    expect(fieldRuleCategoryDefault('TW_MOBILE', null)).toBeNull();
  });
  it('never reads Admin RPCs for non-admins', () => {
    useAuthStore.setState({ user: { role: 'employee' } as never });
    renderCard();
    expect(screen.queryByText('Consistent tokens across conversations')).not.toBeInTheDocument();
    expect(mockWsClient.call).not.toHaveBeenCalled();
  });
  it('shows unknown state on read failure and supports retry', async () => {
    mockWsClient.call.mockRejectedValueOnce(new Error('offline'));
    renderCard();
    expect(await screen.findByRole('alert')).toHaveTextContent('Current state is unknown');
    expect(screen.queryByRole('switch')).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Retry' }));
    expect(await screen.findByRole('switch', { name: 'Mobile number' })).toBeInTheDocument();
  });
  it('disables changes when redaction is off', async () => {
    renderCard(false);
    expect(await screen.findByText('Enable redaction first.')).toBeInTheDocument();
    expect(screen.getByRole('switch', { name: 'Mobile number' })).toHaveAttribute('aria-disabled', 'true');
  });
  it('aligns field and text tokens and saves employee scope with a step-up proof', async () => {
    const user = userEvent.setup();
    renderCard();
    expect(await screen.findByText(/will receive different tokens/)).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Enable together' }));
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('redaction.consistency.set', { step_up_csrf: proof, expected_hash: 'revision-1', scope: 'employee', categories: ['TW_MOBILE'] }));
  });
  it('requires consent and sends exact server ack and hash for every organization save', async () => {
    const user = userEvent.setup();
    renderCard();
    await user.click(await screen.findByRole('radio', { name: 'Organization' }));
    let dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByText(risk)).toBeInTheDocument();
    expect(within(dialog).getByRole('button', { name: 'Confirm' })).toBeDisabled();
    await user.click(within(dialog).getByRole('checkbox'));
    await user.click(within(dialog).getByRole('button', { name: 'Confirm' }));
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('redaction.consistency.set', { step_up_csrf: proof, expected_hash: 'revision-1', scope: 'organization', categories: [], acknowledge_risk: risk }));
    await waitFor(() => expect(screen.getByRole('button', { name: 'Save' })).toBeDisabled());
    await user.click(screen.getByRole('switch', { name: 'Mobile number' }));
    await user.click(screen.getByRole('button', { name: 'Save' }));
    dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByRole('checkbox')).not.toBeChecked();
    await user.click(within(dialog).getByRole('checkbox'));
    await user.click(within(dialog).getByRole('button', { name: 'Confirm' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenLastCalledWith('redaction.consistency.set', { step_up_csrf: proof, expected_hash: 'revision-2', scope: 'organization', categories: ['TW_MOBILE'], acknowledge_risk: risk }));
  });
  it('cancels organization changes and displays failed writes', async () => {
    const user = userEvent.setup();
    renderCard();
    await user.click(await screen.findByRole('radio', { name: 'Organization' }));
    await user.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Cancel' }));
    expect(screen.getByRole('radio', { name: 'Per AI employee' })).toBeChecked();
    mockWsClient.call.mockRejectedValueOnce(new Error('stale hash'));
    await user.click(screen.getByRole('switch', { name: 'Mobile number' }));
    await user.click(screen.getByRole('button', { name: 'Save' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('stale hash');
  });
});

it('does not save when step-up is cancelled', async () => {
  stepUp.ensure.mockResolvedValueOnce(null);
  renderCard();
  await userEvent.click(await screen.findByRole('switch', { name: 'Mobile number' }));
  await userEvent.click(screen.getByRole('button', { name: 'Save' }));
  await waitFor(() => expect(stepUp.ensure).toHaveBeenCalled());
  expect(mockWsClient.call.mock.calls.some(([method]) => method === 'redaction.consistency.set')).toBe(false);
});

it('invalidates a refused proof so the next save authenticates again', async () => {
  renderCard();
  await userEvent.click(await screen.findByRole('switch', { name: 'Mobile number' }));
  mockWsClient.call.mockRejectedValueOnce(new Error('stale step-up'));
  await userEvent.click(screen.getByRole('button', { name: 'Save' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('stale step-up');
  expect(stepUp.invalidate).toHaveBeenCalled();
});
