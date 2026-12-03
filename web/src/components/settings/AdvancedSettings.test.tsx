import { beforeEach, describe, expect, it, vi } from 'vitest';
vi.mock('@/lib/ws-client', async () => {
  const m = await import('@/test/mocks');
  return { client: m.mockWsClient, DuDuClawClient: vi.fn(() => m.mockWsClient) };
});
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { IntlProvider } from 'react-intl';
import { MemoryRouter } from 'react-router';
import en from '@/i18n/en.json';
import { useSystemStore } from '@/stores/system-store';
import { useAuthStore } from '@/stores/auth-store';
import { mockWsClient } from '@/test/mocks';
import { AdvancedSettings } from './AdvancedSettings';

vi.mock('./sections/SystemTab', () => ({ SystemTab: ({ section }: { section: string }) => <input aria-label={`draft-${section}`} /> }));

function renderAdvanced(path = '/app/system/settings/advanced') {
  return render(<IntlProvider locale="en" messages={en}><MemoryRouter initialEntries={[path]}><AdvancedSettings /></MemoryRouter></IntlProvider>);
}

beforeEach(() => {
  useSystemStore.setState({ status: { edition_profile: 'enterprise' } as never });
  useAuthStore.setState({ user: { id: 'admin', username: 'admin', display_name: 'Admin', role: 'admin' } } as never);
  mockWsClient.call.mockResolvedValue({});
});

describe('AdvancedSettings', () => {
  it('filters visible cards immediately and preserves an open panel draft when searching', () => {
    renderAdvanced();
    fireEvent.click(screen.getByRole('button', { name: en['settings.utility.title'] }));
    fireEvent.change(screen.getByLabelText('draft-models'), { target: { value: 'unsaved model' } });
    fireEvent.change(screen.getByRole('searchbox'), { target: { value: 'impossible-setting-name' } });
    expect(screen.getByRole('status')).toHaveTextContent(en['advancedSettings.empty']);
    expect(screen.queryByRole('button', { name: en['settings.utility.title'] })).not.toBeInTheDocument();
    fireEvent.change(screen.getByRole('searchbox'), { target: { value: 'background tasks' } });
    expect(screen.getByLabelText('draft-models')).toHaveValue('unsaved model');
    expect(screen.queryByRole('button', { name: en['settings.system'] })).not.toBeInTheDocument();
  });

  it('opens the section addressed by a deep-link anchor', async () => {
    renderAdvanced('/app/system/settings/advanced#utility');
    await waitFor(() => expect(screen.getByRole('button', { name: en['settings.utility.title'] })).toHaveAttribute('aria-expanded', 'true'));
    expect(screen.getByLabelText('draft-models')).toBeInTheDocument();
  });

  it.each(['manager', 'employee'] as const)('does not render or load panels for %s', (role) => {
    useAuthStore.setState({ user: { id: 'user', username: 'user', display_name: 'User', role } } as never);
    mockWsClient.call.mockClear();
    const { container } = renderAdvanced('/app/system/settings/advanced#system');
    expect(container).toBeEmptyDOMElement();
    expect(mockWsClient.call).not.toHaveBeenCalled();
  });
});


it('opens the enterprise org settings card from its anchor', async () => {
  mockWsClient.call.mockResolvedValue({ member_scope: 'own', valid: true, hash: 'snapshot' });
  renderAdvanced('/app/system/settings/advanced#orgChart');
  await waitFor(() => expect(screen.getByRole('button', { name: en['orgChartSettings.title'] })).toHaveAttribute('aria-expanded', 'true'));
  expect(await screen.findByRole('radio', { name: en['orgChartSettings.own'] })).toBeChecked();
  expect(mockWsClient.call).toHaveBeenCalledWith('org.chart_settings.get');
});

it('does not mount enterprise org settings on personal even through a deep link', async () => {
  useSystemStore.setState({ status: { edition_profile: 'personal' } as never });
  mockWsClient.call.mockClear();
  renderAdvanced('/app/system/settings/advanced#orgChart');
  await waitFor(() => expect(screen.queryByRole('button', { name: en['orgChartSettings.title'] })).not.toBeInTheDocument());
  expect(mockWsClient.call).not.toHaveBeenCalledWith('org.chart_settings.get');
});
