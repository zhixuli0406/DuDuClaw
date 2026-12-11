import { beforeEach, expect, it, vi } from 'vitest';
import { screen } from '@testing-library/react';
import { mockWsClient } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { SelfCreateSettingsPanel } from './SelfCreateSettingsPanel';
const state = vi.hoisted(() => ({ allowed: true, data: null, loading: true, error: false, reload: vi.fn() }));
vi.mock('./useSelfCreateAdmin', () => ({ useSelfCreateAdmin: () => state }));
beforeEach(() => { state.allowed = true; mockWsClient.call.mockResolvedValue({ accounts: [] }); });
it('explains that self-created employees and avatars use member and department model caps', () => {
  renderWithProviders(<SelfCreateSettingsPanel />);
  expect(screen.getByText(/Member-created AI employees and avatars follow personal and department model caps/)).toBeInTheDocument();
  expect(screen.getByRole('link', { name: 'Model tiers' })).toHaveAttribute('href', '/manage/model-tiers');
});
it('keeps administrative model-cap settings hidden from members', () => {
  state.allowed = false;
  renderWithProviders(<SelfCreateSettingsPanel />);
  expect(screen.queryByRole('link', { name: 'Model tiers' })).not.toBeInTheDocument();
});
