import { beforeEach, describe, expect, it } from 'vitest';
import { mockWsClient } from '@/test/mocks';
import { api } from './api';
beforeEach(() => mockWsClient.call.mockClear());
describe('combined organization RPC client', () => {
  it('uses the new chart while retaining the legacy AI client', async () => {
    await api.org.chart();
    expect(mockWsClient.call).toHaveBeenLastCalledWith('org.chart', {});
    await api.agents.orgChart();
    expect(mockWsClient.call).toHaveBeenLastCalledWith('agents.org_chart', {});
  });
  it('reads and updates settings including explicit company acknowledgement', async () => {
    await api.org.chartSettings.get();
    expect(mockWsClient.call).toHaveBeenLastCalledWith('org.chart_settings.get');
    const params = { member_scope: 'company' as const, expected_hash: 'hash', acknowledge_risk: true as const };
    await api.org.chartSettings.set(params);
    expect(mockWsClient.call).toHaveBeenLastCalledWith('org.chart_settings.set', params);
  });
  it('preserves null clearing and the preview digest on update', async () => {
    await api.users.managerChangePreview({ user_id: 'u', manager_user_id: null, department: null });
    expect(mockWsClient.call).toHaveBeenLastCalledWith('users.manager_change_preview', { user_id: 'u', manager_user_id: null, department: null });
    await api.users.update({ user_id: 'u', manager_user_id: null, preview_digest: 'digest' });
    expect(mockWsClient.call).toHaveBeenLastCalledWith('users.update', { user_id: 'u', manager_user_id: null, preview_digest: 'digest' });
  });
});
