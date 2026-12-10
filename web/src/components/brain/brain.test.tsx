import { useState, type ReactNode } from 'react';
import { describe, it, expect, vi } from 'vitest';
import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { IntlProvider } from 'react-intl';
import en from '@/i18n/en.json';
import type { BrainCatalog } from '@/lib/api';
import { EffortSettings } from './EffortSettings';
import { FallbackChainEditor } from './FallbackChainEditor';

const catalog: BrainCatalog = { max_fallback_hops: 3, runtimes: [
  { id: 'claude', effort_levels: ['low', 'medium', 'high', 'xhigh', 'max'] },
  { id: 'codex', effort_levels: ['low', 'medium', 'high', 'xhigh'] },
  { id: 'grok', effort_levels: ['low', 'medium', 'high'] },
  { id: 'kimi', effort_levels: [] },
] };
const providers = ['claude', 'codex', 'grok', 'kimi', 'qwen'].map(value => ({ value, label: value }));
function wrap(child: ReactNode) { return render(<IntlProvider locale="en" messages={en}>{child}</IntlProvider>); }

it('preserves saved xhigh and max, excludes services without effort controls', async () => {
  const onChange = vi.fn();
  const onOverridesChange = vi.fn();
  wrap(<EffortSettings value="max" overrides={{ codex: 'xhigh' }} primary="kimi" chain={['codex']} catalog={catalog} models={[]} preferred="" onChange={onChange} onOverridesChange={onOverridesChange} />);
  expect(screen.getByRole('combobox', { name: 'Thinking effort (default)' })).toHaveTextContent('(current setting)');
  await userEvent.click(screen.getByRole('button', { name: 'Set separately by AI service' }));
  expect(screen.getByRole('combobox', { name: 'Codex thinking effort' })).toHaveTextContent('(current setting)');
  expect(screen.queryByRole('combobox', { name: 'Kimi thinking effort' })).not.toBeInTheDocument();
  expect(screen.getAllByRole('combobox')).toHaveLength(2);
  expect(onChange).not.toHaveBeenCalled();
  expect(onOverridesChange).not.toHaveBeenCalled();
});

it('uses backend model levels and lets a service follow the default without changing others', async () => {
  const onOverridesChange = vi.fn();
  wrap(<EffortSettings value="medium" overrides={{ codex: 'high', claude: 'max' }} primary="codex" chain={[]} catalog={catalog} models={[{ id: 'gpt-test', label: 'GPT', type: 'cloud', reasoning_levels: ['low'] }]} preferred="gpt-test" onChange={vi.fn()} onOverridesChange={onOverridesChange} />);
  await userEvent.click(screen.getByRole('button', { name: 'Set separately by AI service' }));
  await userEvent.click(screen.getByRole('combobox', { name: 'Codex thinking effort' }));
  const options = within(await screen.findByRole('listbox'));
  const followDefault = await options.findByRole('option', { name: 'Follow default' });
  expect(options.queryByRole('option', { name: 'Medium' })).not.toBeInTheDocument();
  await userEvent.click(followDefault);
  expect(onOverridesChange).toHaveBeenCalledWith({ claude: 'max' });
});

describe('fallback chain', () => {
  function Editor({ readOnly = false, initial = ['codex', 'grok', 'kimi'] }: { readOnly?: boolean; initial?: string[] }) {
    const [chain, setChain] = useState(initial);
    return <FallbackChainEditor primary="claude" chain={chain} providers={providers} catalog={catalog} readOnly={readOnly} onChange={setChain} />;
  }
  it('blocks a fourth hop and reorders with keyboard buttons and announces the new position', async () => {
    wrap(<Editor />);
    expect(screen.getByRole('button', { name: 'Add AI service' })).toBeDisabled();
    const up = screen.getByRole('button', { name: 'Move grok up' });
    up.focus();
    await userEvent.keyboard('{Enter}');
    expect(screen.getByRole('status')).toHaveTextContent('grok moved to hop 1');
    expect(within(screen.getByRole('list')).getAllByRole('listitem')[0]).toHaveAttribute('aria-label', 'Hop 1: grok');
    await userEvent.click(screen.getByRole('button', { name: 'Remove kimi' }));
    expect(screen.getByRole('button', { name: 'Add AI service' })).toBeEnabled();
  });
  it('excludes the primary and already selected services when adding', async () => {
    wrap(<Editor initial={['codex']} />);
    await userEvent.click(screen.getByRole('button', { name: 'Add AI service' }));
    await userEvent.click(screen.getByRole('combobox', { name: 'Choose an AI service to add' }));
    const options = within(await screen.findByRole('listbox'));
    const grok = await options.findByRole('option', { name: 'grok' });
    expect(options.queryByRole('option', { name: 'claude' })).not.toBeInTheDocument();
    expect(options.queryByRole('option', { name: 'codex' })).not.toBeInTheDocument();
    await userEvent.click(grok);
    expect(screen.getByRole('listitem', { name: 'Hop 2: grok' })).toBeInTheDocument();
  });
  it('shows a readonly list and automatic models to non-admins', () => {
    wrap(<Editor readOnly />);
    expect(screen.getByText('Set by an administrator')).toBeInTheDocument();
    expect(screen.getAllByText('Automatically select a compatible model')).toHaveLength(3);
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
  });
  it('keeps removed services removable and does not guess capabilities when the catalog is missing', async () => {
    const onChange = vi.fn();
    wrap(<FallbackChainEditor primary="claude" chain={['gemini']} providers={providers} readOnly={false} onChange={onChange} />);
    expect(screen.getByText('Gemini (removed)')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Add AI service' })).toBeDisabled();
    await userEvent.click(screen.getByRole('button', { name: 'Remove Gemini (removed)' }));
    expect(onChange).toHaveBeenCalledWith([]);
  });
});
