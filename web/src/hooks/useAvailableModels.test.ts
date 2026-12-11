import { expect, it, vi } from 'vitest';
import { act, renderHook, waitFor } from '@testing-library/react';
import { mockWsClient } from '@/test/mocks';
import { useAuthStore } from '@/stores/auth-store';
import { useAvailableModels } from './useAvailableModels';

vi.mock('@/lib/product-policy', () => ({
  useProductPolicy: () => ({ allows: () => true }),
}));

it('useAvailableModels preserves Codex source on list and refresh', async () => {
  useAuthStore.setState({ user: {
    id: 'manager', email: 'manager@example.com', display_name: 'Manager', role: 'manager', status: 'active',
  } });
  mockWsClient.call.mockImplementation((method: string) => Promise.resolve({
    models: [{ id: 'gpt-new', label: 'New GPT', type: 'cloud', provider: 'codex',
      vendor: 'openai', has_account: true, account_count: 2, tier: null,
      source: method === 'models.refresh' ? 'cli_bundled' : 'cli_catalog' }],
    discovered_at: '2026-12-09T00:00:00Z',
  }));
  const { result } = renderHook(() => useAvailableModels());
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(result.current.models[0].source).toBe('cli_catalog');
  expect(result.current.models[0]).toMatchObject({ vendor: 'openai', has_account: true, account_count: 2, tier: null });
  await act(async () => { await result.current.refresh(); });
  expect(result.current.models[0].source).toBe('cli_bundled');
  expect(mockWsClient.call).toHaveBeenCalledWith('models.refresh');
  useAuthStore.setState({ user: null });
});
