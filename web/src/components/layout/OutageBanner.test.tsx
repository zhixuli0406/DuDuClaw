import { act, screen, waitFor } from '@testing-library/react';
import { beforeEach, afterEach, describe, expect, it, vi } from 'vitest';
import { mockWsClient } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { useAuthStore, type AuthUser } from '@/stores/auth-store';
import { useConnectionStore } from '@/stores/connection-store';
import { OutageBanner } from './OutageBanner';

const quota = { kind: 'quota', since: '2026-12-09T14:20:00Z', vendor: null, affected_agent_count: null, next_retry_at: null };
const user = (role: AuthUser['role']): AuthUser => ({ id: role, role, email: 'user@test.invalid', display_name: 'User', status: 'active' });
beforeEach(() => {
  vi.clearAllMocks();
  useAuthStore.setState({ user: user('admin') });
  useConnectionStore.setState({ state: 'connected' });
  mockWsClient.call.mockResolvedValue({ outages: [quota] });
});
afterEach(() => { vi.useRealTimers(); });

describe('OutageBanner', () => {
  it.each(['manager', 'employee'] as const)('does not poll or display for %s', role => {
    useAuthStore.setState({ user: user(role) });
    renderWithProviders(<OutageBanner />);
    expect(screen.queryByRole('status')).not.toBeInTheDocument();
    expect(mockWsClient.call).not.toHaveBeenCalled();
  });

  it('shows a gentle, non-dismissible notice and the accounts link', async () => {
    renderWithProviders(<OutageBanner />);
    expect(await screen.findByRole('status')).toHaveTextContent('AI service usage limit reached');
    expect(screen.getByRole('link', { name: 'Go to AI accounts' })).toHaveAttribute('href', '/app/system/accounts');
    expect(screen.getByRole('status')).toHaveTextContent('Provider: unknown');
    expect(screen.getByRole('status')).toHaveTextContent('Affected AI employees: unknown');
    expect(screen.getByRole('status')).toHaveTextContent('Next retry: unknown');
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
    expect(mockWsClient.call).toHaveBeenCalledWith('system.outage_status', {});
  });

  it('shows the provider, affected count and next retry time', async () => {
    mockWsClient.call.mockResolvedValue({ outages: [{ ...quota, vendor: 'codex', affected_agent_count: 2, next_retry_at: '2026-12-10T15:00:00Z' }] });
    renderWithProviders(<OutageBanner />);
    const banner = await screen.findByRole('status');
    expect(banner).toHaveTextContent('Provider: codex');
    expect(banner).toHaveTextContent('Affected AI employees: 2');
    expect(banner).toHaveTextContent('Next retry:');
    expect(banner).not.toHaveTextContent('unknown');
  });

  it('polls every 30 seconds and disappears on recovery', async () => {
    vi.useFakeTimers();
    renderWithProviders(<OutageBanner />);
    await act(async () => {});
    expect(screen.getByRole('status')).toBeInTheDocument();
    mockWsClient.call.mockResolvedValue({ outages: [] });
    await act(async () => { await vi.advanceTimersByTimeAsync(30_000); });
    expect(mockWsClient.call).toHaveBeenCalledTimes(2);
    expect(screen.queryByRole('status')).not.toBeInTheDocument();
  });

  it('shows both causes and hides immediately when the role changes', async () => {
    mockWsClient.call.mockResolvedValue({ outages: [quota, { ...quota, kind: 'auth' }] });
    renderWithProviders(<OutageBanner />);
    await screen.findByText(/AI service sign-in is no longer valid/);
    expect(screen.getByText(/AI service usage limit reached/)).toBeInTheDocument();
    act(() => useAuthStore.setState({ user: user('employee') }));
    expect(screen.queryByRole('status')).not.toBeInTheDocument();
  });

  it('discards an in-flight response after an identity change', async () => {
    let resolve!: (value: unknown) => void;
    mockWsClient.call.mockImplementation(() => new Promise(done => { resolve = done; }));
    renderWithProviders(<OutageBanner />);
    act(() => useAuthStore.setState({ user: user('employee') }));
    await act(async () => resolve({ outages: [quota] }));
    expect(screen.queryByRole('status')).not.toBeInTheDocument();
  });

  it('does not fabricate an outage when the request fails', async () => {
    mockWsClient.call.mockRejectedValue(new Error('unavailable'));
    renderWithProviders(<OutageBanner />);
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledTimes(1));
    expect(screen.queryByRole('status')).not.toBeInTheDocument();
  });
});
