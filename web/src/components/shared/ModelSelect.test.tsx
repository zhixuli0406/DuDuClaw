import { describe, expect, it, vi } from 'vitest';
import { screen } from '@testing-library/react';
import { IntlProvider } from 'react-intl';
import { renderWithProviders } from '@/test/render';
import { ModelSelect } from './ModelSelect';
import zhTW from '@/i18n/zh-TW.json';
import en from '@/i18n/en.json';
import jaJP from '@/i18n/ja-JP.json';

vi.mock('@/lib/product-policy', () => ({
  useProductPolicy: () => ({ allows: () => true }),
}));

describe('ModelSelect source labels', () => {
  for (const [locale, messages] of [['zh-TW', zhTW], ['en', en], ['ja-JP', jaJP]] as const) {
    for (const [source, key] of [['cli_catalog', 'models.source.cliCatalog'], ['cli_bundled', 'models.source.cliBundled']] as const) {
      it(`shows ${source} in ${locale} without changing the selected model`, () => {
        const onChange = vi.fn();
        renderWithProviders(
          <IntlProvider locale={locale} messages={messages}>
            <ModelSelect value="gpt-new" onChange={onChange} ariaLabel="Model" models={[
              { id: 'gpt-new', label: 'New GPT', type: 'cloud', provider: 'codex', source },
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
      { id: 'gpt-6.2-sol', label: 'GPT', type: 'cloud', provider: 'codex', source: 'fallback' },
    ]} />);
    expect(screen.getByRole('group')).toHaveAttribute('label', expect.stringContaining(en['model.select.fallbackNote']));
    expect(screen.getByRole('combobox')).toHaveValue('gpt-saved');
  });
});
