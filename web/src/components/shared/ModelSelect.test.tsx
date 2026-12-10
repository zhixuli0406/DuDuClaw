import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, screen } from '@testing-library/react';
import { IntlProvider } from 'react-intl';
import { renderWithProviders } from '@/test/render';
import { ModelSelect } from './ModelSelect';
import zhTW from '@/i18n/zh-TW.json';
import en from '@/i18n/en.json';
import jaJP from '@/i18n/ja-JP.json';

vi.mock('@/lib/product-policy', () => ({
  useProductPolicy: () => ({ allows: () => true }),
}));

beforeEach(() => localStorage.clear());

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
  it('never reveals over-cap models, including a saved value, when showing all', () => {
    const onChange = vi.fn();
    renderWithProviders(<ModelSelect value="over-cap" onChange={onChange} models={[
      { id: 'allowed', label: 'Allowed', type: 'cloud', has_account: true, within_cap: true },
      { id: 'missing', label: 'Missing account', type: 'cloud', has_account: false, within_cap: true },
      { id: 'over-cap', label: 'Over cap', type: 'cloud', has_account: true, within_cap: false },
      { id: 'over-cap-missing', label: 'Over cap missing', type: 'cloud', has_account: false, within_cap: false },
    ]} />);
    const optionValues = () => screen.getAllByRole('option').map(option => option.getAttribute('value'));
    expect(optionValues()).toEqual(['allowed', '__custom__']);
    fireEvent.click(screen.getByRole('checkbox', { name: 'Show all' }));
    expect(optionValues()).toEqual(['allowed', 'missing', '__custom__']);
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
  it('shows the empty account message without clearing the current value', () => {
    renderWithProviders(<ModelSelect value="gpt-no-account" onChange={vi.fn()} models={[models[1]]} />);
    expect(screen.getByText(en['model.select.noAccountsMember'])).toBeInTheDocument();
    expect(screen.getByRole('combobox')).toHaveValue('gpt-no-account');
  });
});
