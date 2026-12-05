import { act, cleanup, fireEvent, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import '@/test/mocks';
import { mockWsClient } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { ChatApprovalCard } from './ChatApprovalCard';

const id = 'private-approval-id';
const digest = 'a'.repeat(64);
const owner = (extra = {}) => ({ id, agent_id: 'internal-agent-id', summary: 'Send quotation',
  status: 'pending', digest, expires_at: new Date(Date.now() + 300_000).toISOString(),
  display: { to: 'customer@example.com', subject: 'Quotation', body_preview: 'Hello' }, ...extra });
let current: ReturnType<typeof owner>;
let decision: () => Promise<unknown>;
const show = () => renderWithProviders(<ChatApprovalCard id={id} />);
const submit = () => screen.findByRole('button', { name: 'Submit' });

beforeEach(() => {
  current = owner();
  decision = async () => { current = { ...current, status: 'approved' }; return { id, decided: 'approved' }; };
  mockWsClient.call.mockReset();
  mockWsClient.call.mockImplementation(async (method: string) => {
    if (method === 'me.approvals.get') return current;
    if (method === 'me.approvals.decide') return decision();
    throw { code: 'permission_denied' };
  });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.useRealTimers(); });

async function poll(interval: { mock: { calls: unknown[][] } }) {
  const callback = interval.mock.calls.find((call: unknown[]) => call[1] === 30_000)?.[0];
  expect(callback).toBeDefined();
  await act(async () => { (callback as () => void)(); });
}

describe('owner confirmation card', () => {
  it('loads without stealing focus and hides internal identifiers', async () => {
    show();
    expect(screen.getByRole('status')).toHaveTextContent('Loading card');
    await submit();
    expect(screen.getByRole('group')).toHaveAccessibleName('Your confirmation is needed: Send quotation');
    expect(screen.getByRole('timer')).toHaveAttribute('aria-live', 'off');
    expect(document.body).toHaveFocus();
    expect(screen.queryByText('internal-agent-id')).not.toBeInTheDocument();
    expect(screen.queryByText(id)).not.toBeInTheDocument();
  });

  it.each([
    ['approved', null, 'Queued to send'], ['denied', null, 'Cancelled'],
    ['denied', 'Next Monday', 'Revision requested'], ['expired', null, 'Expired'],
    ['invalidated', null, 'Content changed'], ['revoked', null, 'No longer valid'],
    ['retired', null, 'No longer valid'], ['unknown', null, 'Unavailable'],
  ])('renders terminal state %s', async (status, answer, label) => {
    current = owner({ status, answer });
    show();
    expect(await screen.findByText(label)).toBeInTheDocument();
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
  });

  it('shows server-provided decision attribution without claiming mail was sent', async () => {
    current = owner({ status: 'approved', decided_by_display: 'Mei', decided_at: '2026-12-03T01:00:00Z' });
    show();
    await screen.findByText('Queued to send');
    expect(screen.getByText(/Mei/)).toBeInTheDocument();
    expect(screen.getByText(/Dec 3, 2026/)).toBeInTheDocument();
  });

  it('sends the displayed digest once and refreshes the result', async () => {
    let resolve!: (value: unknown) => void;
    decision = () => new Promise(r => { resolve = r; });
    show();
    const button = await submit();
    fireEvent.click(button);
    fireEvent.click(button);
    expect(screen.getByRole('status')).toHaveTextContent('Submitting…');
    for (const control of screen.getAllByRole('button')) expect(control).toBeDisabled();
    expect(mockWsClient.call.mock.calls.filter(([method]) => method === 'me.approvals.decide')).toHaveLength(1);
    expect(mockWsClient.call).toHaveBeenCalledWith('me.approvals.decide', { id, approve: true, expected_digest: digest });
    current = owner({ status: 'approved' });
    await act(async () => resolve({ id, decided: 'approved' }));
    expect(await screen.findByText('Queued to send')).toBeInTheDocument();
    expect(screen.getByRole('status')).toHaveFocus();
    expect(mockWsClient.call.mock.calls.filter(([method]) => method === 'me.approvals.get').length).toBeGreaterThan(1);
  });

  it('allows keyboard users to reach and activate the actions', async () => {
    const user = userEvent.setup();
    show();
    await submit();
    await user.tab(); // Preview disclosure.
    expect(screen.getByText('View message')).toHaveFocus();
    await user.keyboard('{Enter}');
    expect(screen.getByRole('button', { name: 'View message' })).toHaveAttribute('aria-expanded', 'true');
    await user.tab();
    expect(await submit()).toHaveFocus();
    await user.tab();
    expect(screen.getByRole('button', { name: 'Request changes' })).toHaveFocus();
    await user.keyboard('{Enter}');
    expect(screen.getByRole('textbox')).toHaveFocus();
    await user.keyboard('{Escape}');
    expect(screen.getByRole('button', { name: 'Request changes' })).toHaveFocus();
  });

  it('shows a plain read error and supports retry', async () => {
    mockWsClient.call.mockRejectedValueOnce(new Error('internal-stack-trace'));
    show();
    fireEvent.click(await screen.findByRole('button', { name: 'Retry' }));
    expect(await submit()).toBeEnabled();
    expect(screen.queryByText(/internal-stack-trace/)).not.toBeInTheDocument();
  });

  it('hides content and controls when both authorized reads deny access', async () => {
    mockWsClient.call.mockRejectedValue({ code: 'permission_denied' });
    show();
    expect(await screen.findByText('You do not have permission to view this card.')).toBeInTheDocument();
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
    expect(screen.queryByText('Quotation')).not.toBeInTheDocument();
  });

  it('shows status only for a designated-approver card', async () => {
    mockWsClient.call.mockImplementation(async (method: string) => {
      if (method === 'me.approvals.get') throw { code: 'permission_denied' };
      return { approvals: [owner({ expires_at: Date.now() / 1000 + 300, may_decide: true })] };
    });
    show();
    await screen.findByText('Awaiting approval');
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
  });

  it('reconciles an already-decided refusal instead of offering a second submission', async () => {
    decision = async () => { current = owner({ status: 'denied' }); throw `approval ${id} already denied`; };
    show();
    fireEvent.click(await submit());
    await screen.findByText('Cancelled');
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
    expect(screen.queryByText(id)).not.toBeInTheDocument();
  });

  it('cancels without approving', async () => {
    decision = async () => { current = owner({ status: 'denied' }); return { id, decided: 'denied' }; };
    show();
    fireEvent.click(await screen.findByRole('button', { name: 'Cancel' }));
    expect(await screen.findByText('Cancelled')).toBeInTheDocument();
    expect(mockWsClient.call).toHaveBeenCalledWith('me.approvals.decide', { id, approve: false, expected_digest: digest });
  });

  it('expands a labelled editor, supports Escape and returns focus', async () => {
    show();
    const edit = await screen.findByRole('button', { name: 'Request changes' });
    expect(edit).toHaveAttribute('aria-expanded', 'false');
    fireEvent.click(edit);
    const input = screen.getByRole('textbox', { name: 'What should change?' });
    expect(input).toHaveFocus();
    expect(screen.getByRole('button', { name: 'Back' })).toHaveAttribute('aria-expanded', 'true');
    expect(screen.getByRole('button', { name: 'Submit feedback' })).toBeDisabled();
    fireEvent.change(input, { target: { value: '🙂'.repeat(500) } });
    expect(screen.getByRole('button', { name: 'Submit feedback' })).toBeEnabled();
    fireEvent.change(input, { target: { value: '🙂'.repeat(501) } });
    expect(input).toHaveAttribute('aria-invalid', 'true');
    expect(screen.getByRole('button', { name: 'Submit feedback' })).toBeDisabled();
    fireEvent.keyDown(input, { key: 'Escape' });
    expect(screen.queryByRole('textbox')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Request changes' })).toHaveFocus();
  });

  it('keeps feedback and the card after failure, then retires it after editing', async () => {
    decision = async () => { throw new Error('me.approvals.decide secret-id stack trace'); };
    show();
    fireEvent.click(await screen.findByRole('button', { name: 'Request changes' }));
    fireEvent.change(screen.getByRole('textbox'), { target: { value: 'Next Monday' } });
    fireEvent.click(screen.getByRole('button', { name: 'Submit feedback' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not submit your choice. Please try again.');
    expect(screen.getByRole('textbox')).toHaveValue('Next Monday');
    expect(screen.queryByText(/stack trace/)).not.toBeInTheDocument();
    await waitFor(() => expect(screen.getByRole('button', { name: 'Submit feedback' })).toBeEnabled());
    decision = async () => { current = owner({ status: 'denied', answer: 'Next Monday' }); return { id, decided: 'denied' }; };
    fireEvent.click(screen.getByRole('button', { name: 'Submit feedback' }));
    await screen.findByText('Revision requested');
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
    expect(mockWsClient.call).toHaveBeenCalledWith('me.approvals.decide', { id, approve: false, expected_digest: digest, edit_note: 'Next Monday' });
  });

  it('expires while editing and never submits the elapsed card', async () => {
    const interval = vi.spyOn(globalThis, 'setInterval');
    current = owner({ expires_at: new Date(Date.now() + 2000).toISOString() });
    show();
    fireEvent.click(await screen.findByRole('button', { name: 'Request changes' }));
    vi.spyOn(Date, 'now').mockReturnValue(Date.now() + 5000);
    const tick = interval.mock.calls.find(([, delay]) => delay === 1000)?.[0];
    act(() => { (tick as () => void)(); });
    expect(screen.getByText('Expired')).toBeInTheDocument();
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
    expect(mockWsClient.call.mock.calls.some(([method]) => method === 'me.approvals.decide')).toBe(false);
  });

  it.each(['digest_mismatch', 'permission_denied', 'login_required', 'expired'])('explains refusal %s without raw errors', async code => {
    decision = async () => { throw { code, message: 'internal-private-id' }; };
    show();
    fireEvent.click(await submit());
    await screen.findByRole('alert');
    expect(screen.queryByRole('button', { name: 'Submit' })).not.toBeInTheDocument();
    expect(screen.queryByText('internal-private-id')).not.toBeInTheDocument();
  });

  it('adopts a private-chat decision on the next poll, even with the editor open', async () => {
    const interval = vi.spyOn(globalThis, 'setInterval');
    show();
    fireEvent.click(await screen.findByRole('button', { name: 'Request changes' }));
    current = owner({ status: 'denied', answer: 'Next Monday' });
    await poll(interval);
    expect(screen.getByText('Revision requested')).toBeInTheDocument();
    expect(screen.queryByRole('textbox')).not.toBeInTheDocument();
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
  });

  it('does not let a local success hide a later invalidation', async () => {
    const interval = vi.spyOn(globalThis, 'setInterval');
    show();
    fireEvent.click(await submit());
    await screen.findByText('Queued to send');
    current = owner({ status: 'invalidated', invalidated_reason: 'revoked' });
    await poll(interval);
    expect(screen.getByText('No longer valid')).toBeInTheDocument();
    expect(screen.queryByText('Queued to send')).not.toBeInTheDocument();
  });

  it('retires a displayed snapshot when its digest changes', async () => {
    const interval = vi.spyOn(globalThis, 'setInterval');
    show();
    await submit();
    current = owner({ digest: 'b'.repeat(64) });
    await poll(interval);
    expect(screen.getByText('Content changed')).toBeInTheDocument();
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
  });

  it('retains feedback across a failed poll and blocks actions until retry succeeds', async () => {
    const interval = vi.spyOn(globalThis, 'setInterval');
    show();
    fireEvent.click(await screen.findByRole('button', { name: 'Request changes' }));
    fireEvent.change(screen.getByRole('textbox'), { target: { value: 'Next Monday' } });
    mockWsClient.call.mockRejectedValueOnce(new Error('offline'));
    await poll(interval);
    expect(screen.getByRole('textbox')).toHaveValue('Next Monday');
    expect(screen.getByRole('button', { name: 'Submit feedback' })).toBeDisabled();
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    await waitFor(() => expect(screen.getByRole('button', { name: 'Submit feedback' })).toBeEnabled());
  });

  it('renders Odoo labels, record names and attachment sizes as text', async () => {
    current = owner({ display: { model: 'Quotation', records: ['S00231 · ABC'],
      fields: [{ label: 'Notes', value: '<script>text</script>' }], attachments: [{ name: 'quote.pdf', size: 1234 }] } });
    show();
    await submit();
    expect(screen.getAllByText('Quotation').length).toBeGreaterThan(0);
    expect(screen.getByText('S00231 · ABC')).toBeInTheDocument();
    expect(screen.getByText('<script>text</script>')).toBeInTheDocument();
    expect(screen.getByText(/quote.pdf/)).toHaveTextContent('1,234 bytes');
    expect(document.querySelector('script')).toBeNull();
  });
});


describe('P26 standing mail choice', () => {
  it('hides the choice without a server-issued offer (off or ineligible)', async () => {
    show(); await submit();
    expect(screen.queryByRole('checkbox', { name: 'Send like this from now on' })).not.toBeInTheDocument();
  });
  it('sends the selected conditions with the digest-bound owner decision', async () => {
    current = owner({ standing_offer: { max_daily_per_grant: 10, max_valid_days: 30, max_grants_per_user: 5, limit_reached: false } });
    show(); await submit();
    await userEvent.click(screen.getByRole('checkbox', { name: 'Send like this from now on' }));
    fireEvent.change(screen.getByRole('spinbutton', { name: 'Daily email cap' }), { target: { value: '3' } });
    await userEvent.click(await submit());
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('me.approvals.decide', { id, approve: true, expected_digest: digest, standing: { subject_mode: 'exact', daily_cap: 3, valid_days: 30 } }));
    expect(await screen.findByText(/Review or revoke it in My connections/)).toBeVisible();
  });
  it('disables the choice at the grant limit, while retaining one-message confirmation', async () => {
    current = owner({ standing_offer: { max_daily_per_grant: 10, max_valid_days: 30, max_grants_per_user: 5, limit_reached: true } });
    show(); await submit();
    expect(screen.getByRole('checkbox', { name: 'Send like this from now on' })).toBeDisabled();
    expect(await submit()).toBeEnabled();
  });
  it('rejects out-of-range daily caps before sending a decision', async () => {
    current = owner({ standing_offer: { max_daily_per_grant: 10, max_valid_days: 30, max_grants_per_user: 5, limit_reached: false } });
    show(); await submit();
    await userEvent.click(screen.getByRole('checkbox', { name: 'Send like this from now on' }));
    fireEvent.change(screen.getByRole('spinbutton', { name: 'Daily email cap' }), { target: { value: '11' } });
    expect(await submit()).toBeDisabled();
    expect(mockWsClient.call.mock.calls.some(call => call[0] === 'me.approvals.decide')).toBe(false);
  });
});
