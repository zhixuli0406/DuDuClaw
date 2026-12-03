import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, screen, waitFor, within } from '@testing-library/react';
import { renderWithProviders } from '@/test/render';
import { api, type OrgChartScope } from '@/lib/api';
import { useAuthStore } from '@/stores/auth-store';
import { useSystemStore } from '@/stores/system-store';
import en from '@/i18n/en.json';
import { OrgChartSettingsPanel } from './OrgChartSettingsPanel';

const t = (key: string) => en[`orgChartSettings.${key}` as keyof typeof en];
beforeEach(() => {
  vi.restoreAllMocks();
  useAuthStore.setState({ user: { id: 'admin', role: 'admin' } as never });
  useSystemStore.setState({ status: { edition_profile: 'enterprise' } as never });
  vi.spyOn(api.org.chartSettings, 'get').mockResolvedValue({ member_scope: 'own', valid: true, hash: 'hash-1' });
  vi.spyOn(api.org.chartSettings, 'set').mockImplementation(async params => ({ member_scope: params.member_scope, hash: 'hash-2', audit_recorded: true }));
});

async function ready() {
  renderWithProviders(<OrgChartSettingsPanel />);
  await waitFor(() => expect(screen.getByRole('radio', { name: t('own') })).toBeEnabled());
  for (const scope of ['own', 'department', 'company']) {
    expect(screen.getByRole('radio', { name: t(scope) })).toHaveAccessibleDescription(t(`${scope}Help`));
  }
}

describe('org chart visibility settings', () => {
  it.each(['own', 'department', 'company'] as OrgChartScope[])('saves %s with the snapshot hash and acknowledges company explicitly', async scope => {
    vi.mocked(api.org.chartSettings.get).mockResolvedValue({ member_scope: scope === 'own' ? 'department' : 'own', valid: true, hash: 'hash-1' });
    await ready();
    fireEvent.click(screen.getByRole('radio', { name: t(scope) }));
    expect(api.org.chartSettings.set).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: t('save') }));
    if (scope === 'company') {
      const dialog = screen.getByRole('dialog');
      const save = within(dialog).getByRole('button', { name: t('save') });
      expect(save).toBeDisabled();
      expect(api.org.chartSettings.set).not.toHaveBeenCalled();
      fireEvent.click(within(dialog).getByRole('checkbox', { name: t('ack') }));
      fireEvent.click(save);
    }
    await waitFor(() => expect(api.org.chartSettings.set).toHaveBeenCalledWith({ member_scope: scope, expected_hash: 'hash-1', ...(scope === 'company' ? { acknowledge_risk: true } : {}) }));
    expect(await screen.findByText(t('saved'))).toBeInTheDocument();
    expect(screen.getByRole('button', { name: t('save') })).toBeDisabled();
  });

  it('warns for an unset policy and lets an admin explicitly save own', async () => {
    vi.mocked(api.org.chartSettings.get).mockResolvedValue({ member_scope: 'own', valid: false, hash: 'hash-1' });
    await ready();
    expect(screen.getByRole('alert')).toHaveTextContent(t('readError'));
    expect(screen.getByRole('radio', { name: t('own') })).toBeChecked();
    fireEvent.click(screen.getByRole('button', { name: t('save') }));
    await waitFor(() => expect(api.org.chartSettings.set).toHaveBeenCalledWith({ member_scope: 'own', expected_hash: 'hash-1' }));
  });

  it.each(['failed', 'missing-hash'])('fails closed for %s reads and offers reload', async mode => {
    if (mode === 'failed') vi.mocked(api.org.chartSettings.get).mockRejectedValueOnce(new Error('offline'));
    else vi.mocked(api.org.chartSettings.get).mockResolvedValueOnce({ member_scope: 'own', valid: false, hash: null });
    renderWithProviders(<OrgChartSettingsPanel />);
    expect(await screen.findByRole('alert')).toHaveTextContent(t('readError'));
    expect(screen.getByRole('radio', { name: t('own') })).toBeChecked();
    expect(screen.getByRole('radio', { name: t('company') })).toBeDisabled();
    expect(screen.getByRole('button', { name: t('save') })).toBeDisabled();
    fireEvent.click(screen.getByRole('button', { name: t('reload') }));
    await waitFor(() => expect(screen.getByRole('radio', { name: t('own') })).toBeEnabled());
  });

  it('requires reload after a hash conflict and uses the refreshed hash', async () => {
    vi.mocked(api.org.chartSettings.set).mockRejectedValueOnce(new Error('設定已被其他人變更，請重新整理後再儲存。'));
    await ready();
    fireEvent.click(screen.getByRole('radio', { name: t('department') }));
    fireEvent.click(screen.getByRole('button', { name: t('save') }));
    expect(await screen.findByRole('alert')).toHaveTextContent(t('saveError'));
    expect(screen.getByRole('button', { name: t('save') })).toBeDisabled();
    expect(screen.getByRole('radio', { name: t('company') })).toBeDisabled();
    vi.mocked(api.org.chartSettings.get).mockResolvedValueOnce({ member_scope: 'own', valid: true, hash: 'fresh' });
    fireEvent.click(screen.getByRole('button', { name: t('reload') }));
    await waitFor(() => expect(screen.getByRole('radio', { name: t('department') })).toBeEnabled());
    fireEvent.click(screen.getByRole('radio', { name: t('department') }));
    fireEvent.click(screen.getByRole('button', { name: t('save') }));
    await waitFor(() => expect(api.org.chartSettings.set).toHaveBeenLastCalledWith({ member_scope: 'department', expected_hash: 'fresh' }));
  });

  it('shows an audit warning while keeping the successfully saved state', async () => {
    vi.mocked(api.org.chartSettings.set).mockResolvedValue({ member_scope: 'department', hash: 'hash-2', audit_recorded: false });
    await ready();
    fireEvent.click(screen.getByRole('radio', { name: t('department') }));
    fireEvent.click(screen.getByRole('button', { name: t('save') }));
    expect(await screen.findByRole('alert')).toHaveTextContent(t('auditWarning'));
    expect(screen.getByText(t('saved'))).toBeInTheDocument();
    expect(screen.getByRole('radio', { name: t('department') })).toBeChecked();
  });

  it.each([['manager', 'enterprise'], ['employee', 'enterprise'], ['admin', 'personal']] as const)('hides the card and does not read settings for %s on %s', (role, edition_profile) => {
    useAuthStore.setState({ user: { id: 'user', role } as never });
    useSystemStore.setState({ status: { edition_profile } as never });
    const { container } = renderWithProviders(<OrgChartSettingsPanel />);
    expect(container).toBeEmptyDOMElement();
    expect(api.org.chartSettings.get).not.toHaveBeenCalled();
  });
});
