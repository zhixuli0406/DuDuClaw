import { beforeEach, expect, it, vi } from 'vitest';
import { act, renderHook, waitFor } from '@testing-library/react';
import { mockWsClient } from '@/test/mocks';
import { useAuthStore } from '@/stores/auth-store';
import { useAvailableModels } from '@/hooks/useAvailableModels';
vi.mock('@/lib/product-policy', () => ({ useProductPolicy: () => ({ allows: () => true }) }));
beforeEach(() => {
  vi.clearAllMocks();
  useAuthStore.setState({ user: { id: 'catalogue-member', role: 'employee' } } as never);
  mockWsClient.call.mockImplementation(async (_method, args) => ({ models: [{
    id: (args as { agent_id: string })?.agent_id ?? 'unscoped', label: 'Model', type: 'cloud', has_account: true, within_cap: false,
  }] }));
});
it('requests agent-scoped within_cap metadata and keeps each employee catalogue separate', async () => {
  const { result, rerender } = renderHook(({ id }) => useAvailableModels(id), { initialProps: { id: 'first-employee' } });
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(mockWsClient.call).toHaveBeenCalledWith('models.list', { agent_id: 'first-employee' });
  expect(result.current.models[0].within_cap).toBe(false);
  rerender({ id: 'second-employee' });
  await waitFor(() => expect(result.current.models[0]?.id).toBe('second-employee'));
  expect(mockWsClient.call).toHaveBeenCalledWith('models.list', { agent_id: 'second-employee' });
  act(() => useAuthStore.setState({ user: { id: 'other-member', role: 'employee' } } as never));
  await waitFor(() => expect(mockWsClient.call.mock.calls.filter(([method]) => method === 'models.list')).toHaveLength(3));
});
