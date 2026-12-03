import { act, renderHook, waitFor } from '@testing-library/react';
import { beforeEach, expect, it, vi } from 'vitest';
import { client } from '@/lib/ws-client';
import { useAuthStore } from '@/stores/auth-store';
import { useSystemStore } from '@/stores/system-store';
import { useConnectionStore } from '@/stores/connection-store';
import { useSelfCreateAvailable } from './useSelfCreateAvailable';
vi.mock('@/lib/ws-client', () => ({ client: { call: vi.fn(), subscribe: vi.fn() } }));
beforeEach(() => {
  vi.clearAllMocks();
  useAuthStore.setState({ user: { id: 'member', role: 'employee' } as never });
  useSystemStore.setState({ status: { edition_profile: 'team' } as never });
  useConnectionStore.setState({ state: 'authenticated' });
});
it('fails closed for disabled status and RPC failures', async () => {
  vi.mocked(client.call).mockResolvedValue({ available: false });
  const { result } = renderHook(useSelfCreateAvailable);
  await waitFor(() => expect(client.call).toHaveBeenCalled()); expect(result.current).toBe(false);
  vi.mocked(client.call).mockRejectedValue({ code: 'unavailable' });
  await act(async () => { window.dispatchEvent(new Event('focus')); }); expect(result.current).toBe(false);
});
it('discards a response received after switching accounts', async () => {
  let resolve!: (value: unknown) => void;
  vi.mocked(client.call).mockReturnValue(new Promise(done => { resolve = done; }));
  const { result } = renderHook(useSelfCreateAvailable);
  act(() => { useAuthStore.setState({ user: null }); });
  await act(async () => { resolve({ available: true }); }); expect(result.current).toBe(false);
});
it.each(['admin', 'personal'])('does not probe for %s', mode => {
  if (mode === 'admin') useAuthStore.setState({ user: { id: 'admin', role: 'admin' } as never });
  else useSystemStore.setState({ status: { edition_profile: 'personal' } as never });
  const { result } = renderHook(useSelfCreateAvailable); expect(result.current).toBe(false); expect(client.call).not.toHaveBeenCalled();
});
it('opens the entry only after an affirmative server response', async () => {
  vi.mocked(client.call).mockResolvedValue({ available: true });
  const { result } = renderHook(useSelfCreateAvailable); expect(result.current).toBe(false);
  await waitFor(() => expect(result.current).toBe(true));
  act(() => useConnectionStore.setState({ state: 'disconnected' })); expect(result.current).toBe(false);
});
