import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import '@/test/mocks';
import { api } from '@/lib/api';
import { renderWithProviders } from '@/test/render';
import { standingSendGrant as grant } from '@/test/standing-send';
import { StandingSendGrants } from './StandingSendGrants';

beforeEach(() => {
  vi.spyOn(api.standingSend, 'list').mockResolvedValue({ enabled: true, readable: true, grants: [grant] });
  vi.spyOn(api.standingSend, 'revoke').mockResolvedValue({ success: true, changed: 1 });
  vi.spyOn(api.standingSend, 'reauthorize').mockResolvedValue({ success: true, changed: 1 });
});
afterEach(() => vi.restoreAllMocks());

describe('standing mail grant management', () => {
  it('shows fixed recipients, sender, skill, allowance, expiry and state without internal IDs', async () => {
    const { container } = renderWithProviders(<StandingSendGrants />);
    await screen.findByText('Sales assistant · Weekly quote');
    for (const text of ['customer@example.com', 'team@example.com', 'Quote follow-up', '3 used today / up to 10 per day', 'Active']) expect(screen.getByText(text)).toBeVisible();
    await userEvent.click(screen.getByText('Subject, reply routing and expiry'));
    expect(screen.getByText('Exact match: Weekly quotation')).toBeVisible();
    expect(screen.getByText('sales@example.com')).toBeVisible();
    for (const id of [grant.grant_id, grant.owner_user_id, grant.agent_id, grant.source_id]) expect(container.textContent).not.toContain(id);
  });
  it('shows a suspended reason and reauthorization waits for a new sample', async () => {
    vi.mocked(api.standingSend.list).mockResolvedValue({ enabled: true, readable: true, grants: [{ ...grant, state: 'suspended', suspend_reason: 'source changed' }] });
    renderWithProviders(<StandingSendGrants />);
    await screen.findByText('The automation was changed, disabled or removed. Confirm a new sample.');
    vi.mocked(api.standingSend.list).mockResolvedValue({ enabled: true, readable: true, grants: [{ ...grant, state: 'suspended', suspend_reason: 'awaiting_sample' }] });
    await userEvent.click(screen.getByRole('button', { name: 'Reauthorize' }));
    expect(api.standingSend.reauthorize).toHaveBeenCalledWith(grant.grant_id);
    expect(await screen.findByText('Awaiting next sample')).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Reauthorize' })).not.toBeInTheDocument();
  });
  it('keeps existing grants paused while off and hides reauthorization', async () => {
    vi.mocked(api.standingSend.list).mockResolvedValue({ enabled: false, readable: true, grants: [grant] });
    renderWithProviders(<StandingSendGrants />);
    expect(await screen.findByText('Suspended')).toBeVisible();
    expect(screen.queryByText('Active')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Reauthorize' })).not.toBeInTheDocument();
    expect(screen.queryByText('Send like this from now on')).not.toBeInTheDocument();
  });
  it('requires confirmation before revoking and reloads the persisted result', async () => {
    renderWithProviders(<StandingSendGrants />);
    await userEvent.click(await screen.findByRole('button', { name: 'Revoke' }));
    expect(api.standingSend.revoke).not.toHaveBeenCalled();
    await waitFor(() => expect(screen.getByRole('button', { name: 'Cancel' })).toHaveFocus());
    vi.mocked(api.standingSend.list).mockResolvedValue({ enabled: true, readable: true, grants: [{ ...grant, state: 'revoked' }] });
    await userEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Revoke' }));
    await screen.findByText('Revoked');
    expect(api.standingSend.revoke).toHaveBeenCalledWith(grant.grant_id, false);
  });
  it('requires typed confirmation to revoke all as admin', async () => {
    renderWithProviders(<StandingSendGrants admin />);
    await userEvent.click(await screen.findByRole('button', { name: 'Revoke all' }));
    const dialog = within(screen.getByRole('dialog'));
    await waitFor(() => expect(dialog.getByRole('button', { name: 'Cancel' })).toHaveFocus());
    expect(dialog.getByRole('button', { name: 'Revoke all' })).toBeDisabled();
    await userEvent.type(dialog.getByRole('textbox'), 'Revoke all');
    await userEvent.click(dialog.getByRole('button', { name: 'Revoke all' }));
    await waitFor(() => expect(api.standingSend.revoke).toHaveBeenCalledWith(null, true));
  });
  it.each(['revoked', 'expired'] as const)('does not mutate a %s grant', async state => {
    vi.mocked(api.standingSend.list).mockResolvedValue({ enabled: true, readable: true, grants: [{ ...grant, state }] });
    renderWithProviders(<StandingSendGrants />);
    await screen.findByText(state === 'revoked' ? 'Revoked' : 'Expired');
    expect(screen.queryByRole('button', { name: 'Revoke' })).not.toBeInTheDocument();
  });
  it('shows a retryable error without leaking server identifiers', async () => {
    vi.mocked(api.standingSend.list).mockRejectedValue(new Error('private-grant-id'));
    renderWithProviders(<StandingSendGrants />);
    await screen.findByRole('alert');
    expect(screen.queryByText('private-grant-id')).not.toBeInTheDocument();
    vi.mocked(api.standingSend.list).mockResolvedValue({ enabled: false, readable: false, grants: [] });
    await userEvent.click(screen.getByRole('button', { name: 'Reload' }));
    expect(await screen.findByText('Settings are unreadable. All mail authorizations are paused.')).toBeVisible();
  });
});
