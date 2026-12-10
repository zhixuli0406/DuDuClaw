import { mockWsClient } from '@/test/mocks';
import { useAuthStore } from '@/stores/auth-store';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, screen, waitFor } from '@testing-library/react';
import { IntlProvider } from 'react-intl';
import { renderWithProviders } from '@/test/render';
import { ModelSelect } from './ModelSelect';
import zhTW from '@/i18n/zh-TW.json';
import en from '@/i18n/en.json';
import jaJP from '@/i18n/ja-JP.json';

vi.mock('@/lib/product-policy', () => ({
  useProductPolicy: () => ({ allows: () => true }),
}));

beforeEach(() => { localStorage.clear(); useAuthStore.setState({ user: { id: 'admin', role: 'admin' } } as never); });

describe('ModelSelect source labels', () => {
  for (const [locale, messages] of [['zh-TW', zhTW], ['en', en], ['ja-JP', jaJP]] as const) {
    for (const [source, key] of [['cli_catalog', 'models.source.cliCatalog'], ['cli_bundled', 'models.source.cliBundled']] as const) {
      it(`shows ${source} in ${locale} without changing the selected model`, () => {
        const onChange = vi.fn();
        renderWithProviders(
          <IntlProvider locale={locale} messages={messages}>
            <ModelSelect value="gpt-new" onChange={onChange} ariaLabel="Model" models={[
              { id: 'gpt-new', label: 'New GPT', type: 'cloud', has_account: true, provider: 'codex', source },
            ]} />
          </IntlProvider>
        );
        expect(screen.getByRole('group')).toHaveAttribute('label', expect.stringContaining(messages[key]));
        expect(screen.getByRole('combobox', { name: 'Model' })).toHaveValue('gpt-new');
        expect(onChange).not.toHaveBeenCalled();
      });
    }
  }

  it('keeps the static fallback notice and saved custom model', () => {
    renderWithProviders(<ModelSelect value="gpt-saved" onChange={vi.fn()} models={[
      { id: 'gpt-6.2-sol', label: 'GPT', type: 'cloud', has_account: true, provider: 'codex', source: 'fallback' },
    ]} />);
    expect(screen.getByRole('group')).toHaveAttribute('label', expect.stringContaining(en['model.select.fallbackNote']));
    expect(screen.getByRole('combobox')).toHaveValue('gpt-saved');
  });
});


describe('ModelSelect account filter', () => {
  it('keeps over-cap models disabled, including the saved value, when showing all', () => {
    const onChange = vi.fn();
    renderWithProviders(<ModelSelect value="over-cap" onChange={onChange} models={[
      { id: 'allowed', label: 'Allowed', type: 'cloud', has_account: true, within_cap: true },
      { id: 'missing', label: 'Missing account', type: 'cloud', has_account: false, within_cap: true },
      { id: 'over-cap', label: 'Over cap', type: 'cloud', has_account: true, within_cap: false },
      { id: 'over-cap-missing', label: 'Over cap missing', type: 'cloud', has_account: false, within_cap: false },
    ]} />);
    const optionValues = () => screen.getAllByRole('option').map(option => option.getAttribute('value'));
    expect(optionValues()).toEqual(['allowed', 'over-cap', '__custom__']);
    expect(screen.getByRole('option', { name: /Over cap/ })).toBeDisabled();
    fireEvent.click(screen.getByRole('checkbox', { name: 'Show all' }));
    expect(optionValues()).toEqual(['allowed', 'missing', 'over-cap', 'over-cap-missing', '__custom__']);
    expect(screen.getByRole('option', { name: /Over cap missing/ })).toBeDisabled();
    expect(onChange).not.toHaveBeenCalled();
  });
  const models = [
    { id: 'gpt-added', label: 'Added', type: 'cloud' as const, provider: 'codex', has_account: true },
    { id: 'gpt-no-account', label: 'Unavailable', type: 'cloud' as const, provider: 'codex', has_account: false },
  ];
  it('filters by default, keeps current missing account first, and supports show all', () => {
    const onChange = vi.fn();
    renderWithProviders(<ModelSelect value="gpt-saved" onChange={onChange} models={models} />);
    expect(screen.queryByRole('option', { name: 'Unavailable' })).not.toBeInTheDocument();
    expect(screen.getAllByRole('option')[0]).toHaveValue('gpt-saved');
    expect(screen.getAllByRole('option')[0]).toHaveTextContent('Current setting (no available account)');
    fireEvent.click(screen.getByRole('checkbox', { name: 'Show all' }));
    expect(screen.getByRole('option', { name: 'Unavailable' })).toBeInTheDocument();
    expect(onChange).not.toHaveBeenCalled();
  });
  it('keeps a known model without an account pinned in show all mode', () => {
    renderWithProviders(<ModelSelect value="gpt-no-account" onChange={vi.fn()} models={models} />);
    fireEvent.click(screen.getByRole('checkbox', { name: 'Show all' }));
    expect(screen.getAllByRole('option').filter(o => o.getAttribute('value') === 'gpt-no-account')).toHaveLength(1);
    expect(screen.getAllByRole('option')[0]).toHaveValue('gpt-no-account');
  });
  it('still toggles when preference storage is unavailable', () => {
    const read = vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => { throw new Error('denied'); });
    const write = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => { throw new Error('denied'); });
    renderWithProviders(<ModelSelect value="" onChange={vi.fn()} models={models} />);
    fireEvent.click(screen.getByRole('checkbox', { name: 'Show all' }));
    expect(screen.getByRole('option', { name: 'Unavailable' })).toBeInTheDocument();
    read.mockRestore(); write.mockRestore();
  });
  it.each(['admin', 'employee'] as const)('shows the empty account message without clearing the current value for %s', async role => {
    useAuthStore.setState({ user: { id: 'viewer', role } } as never);
    mockWsClient.call.mockResolvedValue({ levels: [{ id: 'basic', label: 'Basic' }], effective_cap: null });
    const onChange = vi.fn();
    renderWithProviders(<ModelSelect value="gpt-no-account" onChange={onChange} models={[models[1]]} />);
    await waitFor(() => expect(screen.getByRole('combobox')).toBeEnabled());
    expect(screen.getByText(en[role === 'admin' ? 'model.select.noAccounts' : 'model.select.noAccountsMember'])).toBeInTheDocument();
    expect(screen.getByRole('combobox')).toHaveValue('gpt-no-account');
    expect(onChange).not.toHaveBeenCalled();
  });
});


describe('ModelSelect member caps', () => {
  const models = [
    { id: 'basic', label: 'Basic model', type: 'cloud' as const, has_account: true, tier: { id: 'basic', label: 'Basic' } },
    { id: 'advanced', label: 'Advanced model', type: 'cloud' as const, has_account: false, tier: { id: 'advanced', label: 'Advanced' } },
    { id: 'unknown', label: 'Unclassified', type: 'local' as const },
  ];
  const levels = [{ id: 'basic', label: 'Basic' }, { id: 'advanced', label: 'Advanced' }];
  it('disables above-cap models with tier badges and an explanation even after show all', async () => {
    useAuthStore.setState({ user: { id: 'member', role: 'employee' } } as never);
    mockWsClient.call.mockResolvedValue({ levels, effective_cap: 'basic' });
    renderWithProviders(<ModelSelect value="basic" onChange={vi.fn()} models={models} />);
    await waitFor(() => expect(screen.getByRole('combobox')).toBeEnabled());
    expect(screen.getByRole('option', { name: 'Basic model · Basic' })).toBeEnabled();
    expect(screen.queryByRole('option', { name: /Advanced model/ })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('checkbox', { name: 'Show all' }));
    expect(screen.getByRole('option', { name: /Advanced model · Advanced.*cap: Basic/ })).toBeDisabled();
    expect(screen.getByRole('option', { name: /Custom/ })).toBeDisabled();
  });
  it('fails closed on me.model_cap failure, including the manual-input fallback', async () => {
    useAuthStore.setState({ user: { id: 'member', role: 'employee' } } as never);
    mockWsClient.call.mockRejectedValue(new Error('unreadable'));
    renderWithProviders(<ModelSelect value="saved" onChange={vi.fn()} models={[]} error="catalogue unavailable" />);
    expect(screen.getByRole('textbox')).toBeDisabled();
    expect(await screen.findByRole('alert')).toHaveTextContent('Model selection is disabled');
    expect(screen.getByRole('textbox')).toBeDisabled();
  });
  it('ignores a stale successful cap response after switching members', async () => {
    let resolve!: (value: unknown) => void;
    useAuthStore.setState({ user: { id: 'first', role: 'employee' } } as never);
    mockWsClient.call.mockImplementationOnce(() => new Promise(r => { resolve = r; })).mockRejectedValue(new Error('unreadable'));
    renderWithProviders(<ModelSelect value="basic" onChange={vi.fn()} models={models} />);
    useAuthStore.setState({ user: { id: 'second', role: 'employee' } } as never);
    await screen.findByRole('alert');
    resolve({ levels, effective_cap: null });
    await waitFor(() => expect(screen.getByRole('combobox')).toBeDisabled());
  });
});
