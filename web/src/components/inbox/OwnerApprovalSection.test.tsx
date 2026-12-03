import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import '@/test/mocks';
import { api } from '@/lib/api';
import { renderWithProviders } from '@/test/render';
import { OwnerApprovalSection } from './OwnerApprovalSection';

vi.mock('@/components/chat/ChatApprovalCard', () => ({ ChatApprovalCard: () => <p>Owner sample card</p> }));
beforeEach(() => vi.spyOn(api.me.approvals, 'list').mockResolvedValue({ approvals: [] }));
afterEach(() => vi.restoreAllMocks());

it('shows the owner-only empty state', async () => {
  renderWithProviders(<OwnerApprovalSection />);
  expect(await screen.findByText('Nothing needs your confirmation right now.')).toBeVisible();
});
it('loads sample cards through the owner card component', async () => {
  vi.mocked(api.me.approvals.list).mockResolvedValue({ approvals: [{ id: 'private-card-id' }] as never });
  const { container } = renderWithProviders(<OwnerApprovalSection />);
  expect(await screen.findByText('Owner sample card')).toBeVisible();
  expect(container.textContent).not.toContain('private-card-id');
});
it('retries failed owner reads without displaying raw errors', async () => {
  vi.mocked(api.me.approvals.list).mockRejectedValueOnce(new Error('private-card-id'));
  renderWithProviders(<OwnerApprovalSection />);
  await screen.findByRole('alert');
  expect(screen.queryByText('private-card-id')).not.toBeInTheDocument();
  await userEvent.click(screen.getByRole('button', { name: 'Reload' }));
  expect(await screen.findByText('Nothing needs your confirmation right now.')).toBeVisible();
});
