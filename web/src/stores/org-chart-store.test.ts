import { beforeEach, describe, expect, it, vi } from 'vitest';
import { mockWsClient } from '@/test/mocks';
import { useAuthStore } from './auth-store';
import { useOrgChartStore } from './org-chart-store';
import type { OrgChartResult } from '@/lib/api';

const empty: OrgChartResult = { scope: 'own', scope_valid: false, departments: [], people: [], people_stubs: [], agents: [], agent_stubs: [] };
beforeEach(() => {
  useOrgChartStore.getState().reset();
  mockWsClient.call.mockReset();
});
describe('org chart data store', () => {
  it('distinguishes empty success from failure and deduplicates pending loads', async () => {
    mockWsClient.call.mockResolvedValue(empty);
    await Promise.all([useOrgChartStore.getState().load(), useOrgChartStore.getState().load()]);
    expect(mockWsClient.call).toHaveBeenCalledTimes(1);
    expect(useOrgChartStore.getState()).toMatchObject({ status: 'ready', data: empty, error: null, tree: { departments: [], unassigned: [], sharedAgents: [] } });
  });
  it('exposes too-large separately, clears previous data, and supports retry', async () => {
    mockWsClient.call.mockResolvedValueOnce(empty).mockRejectedValueOnce({ code: 'org_chart_too_large' }).mockResolvedValueOnce(empty);
    await useOrgChartStore.getState().load();
    await useOrgChartStore.getState().load();
    expect(useOrgChartStore.getState()).toMatchObject({ status: 'too_large', data: null, tree: null, error: { code: 'org_chart_too_large' } });
    await useOrgChartStore.getState().load();
    expect(useOrgChartStore.getState().status).toBe('ready');
  });
  it('keeps generic failure explicit', async () => {
    mockWsClient.call.mockRejectedValueOnce(new Error('offline'));
    await useOrgChartStore.getState().load();
    expect(useOrgChartStore.getState()).toMatchObject({ status: 'error', data: null, tree: null });
  });
  it('discards a response after identity change, even if a new request finishes first', async () => {
    let resolve!: (data: OrgChartResult) => void;
    mockWsClient.call.mockImplementationOnce(() => new Promise<OrgChartResult>(r => { resolve = r; }));
    const old = useOrgChartStore.getState().load();
    await vi.waitFor(() => expect(mockWsClient.call).toHaveBeenCalledTimes(1));
    useAuthStore.setState({ jwt: 'next-identity' });
    expect(useOrgChartStore.getState().status).toBe('idle');
    const next = { ...empty, scope: 'company' as const };
    mockWsClient.call.mockResolvedValueOnce(next);
    await useOrgChartStore.getState().load();
    resolve(empty);
    await old;
    expect(useOrgChartStore.getState().data).toEqual(next);
  });
});
