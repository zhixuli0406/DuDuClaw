import { beforeEach, describe, expect, it, vi } from 'vitest';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { mockWsClient } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { ModelTiersPage } from './ModelTiersPage';

const snapshot = {
  levels: [{ id: 'basic', label: 'Basic' }, { id: 'advanced', label: 'Advanced' }],
  assign: { 'known-model': 'basic' }, seeded: true, hash: 'original-hash',
};
let caps: { scope: 'user' | 'department'; subject: string; level_id: string }[];
let getFailure: unknown;
let saveFailure: unknown;

beforeEach(() => {
  vi.clearAllMocks();
  caps = [];
  getFailure = null;
  saveFailure = null;
  mockWsClient.call.mockImplementation(async (method, params) => {
    if (method === 'model_tiers.get') {
      if (getFailure) throw getFailure;
      return structuredClone(snapshot);
    }
    if (method === 'model_tiers.caps.list') return { caps };
    if (method === 'models.list') return { models: [
      { id: 'known-model', label: 'Known model', type: 'cloud', provider: 'Vendor A', output_price: { per_million_tokens: 12.345, currency: 'USD' } },
      { id: 'provider/unknown', label: 'New model', type: 'cloud', provider: 'Vendor B', output_price: null },
      { id: 'compat:vendor/known-model', label: 'Qualified model', type: 'cloud', provider: 'Vendor A' },
      { id: 'local:llama', label: 'Local model', type: 'local' },
    ] };
    if (method === 'model_tiers.set') {
      if (saveFailure) throw saveFailure;
      return { ...params, hash: 'saved-hash', seeded: false };
    }
    throw new Error(`Unexpected method: ${method}`);
  });
});

async function openPage() {
  const user = userEvent.setup();
  renderWithProviders(<ModelTiersPage />);
  await screen.findByRole('heading', { name: 'Tiers' });
  return user;
}

describe('ModelTiersPage', () => {
  it('shows registry output prices, unknown prices and free local models', async () => {
    await openPage();
    expect(within(screen.getByRole('row', { name: /Known model/ })).getByText('$12.345')).toBeInTheDocument();
    expect(within(screen.getByRole('row', { name: /New model/ })).getByText('No price available')).toBeInTheDocument();
    expect(within(screen.getByRole('row', { name: /Local model/ })).getByText('Free of charge')).toBeInTheDocument();
  });

  it('shows seeded guidance and saves using the loaded hash', async () => {
    const user = await openPage();
    expect(screen.getByText(/suggested tiers based on prices/)).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('model_tiers.set', {
      expected_hash: 'original-hash', levels: snapshot.levels, assign: snapshot.assign, locale: 'en',
    }));
    await waitFor(() => expect(screen.queryByText(/suggested tiers based on prices/)).not.toBeInTheDocument());
  });

  it('adds, renames and reorders tiers before saving', async () => {
    const user = await openPage();
    await user.click(screen.getByRole('button', { name: 'Add tier' }));
    await user.type(screen.getByRole('textbox', { name: 'Tier name' }), 'Flagship');
    await user.click(screen.getByRole('button', { name: 'Done' }));
    await user.click(screen.getByRole('button', { name: 'Move Flagship up' }));
    await user.click(screen.getByRole('button', { name: 'Rename Basic' }));
    const name = screen.getByRole('textbox', { name: 'Tier name' });
    await user.clear(name);
    await user.type(name, 'Entry');
    await user.click(screen.getByRole('button', { name: 'Done' }));
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('model_tiers.set', expect.objectContaining({
      levels: [{ id: 'basic', label: 'Entry' }, { id: 'tier-1', label: 'Flagship' }, { id: 'advanced', label: 'Advanced' }],
    })));
  });

  it('stops adding at six tiers and rejects blank names', async () => {
    const user = await openPage();
    for (const label of ['Third', 'Fourth', 'Fifth', 'Sixth']) {
      await user.click(screen.getByRole('button', { name: 'Add tier' }));
      expect(screen.getByRole('button', { name: 'Done' })).toBeDisabled();
      await user.type(screen.getByRole('textbox', { name: 'Tier name' }), label);
      await user.click(screen.getByRole('button', { name: 'Done' }));
    }
    expect(screen.getByRole('button', { name: 'Add tier' })).toBeDisabled();
    expect(screen.getByText(/Up to 6 tiers/)).toBeInTheDocument();
  });

  it('shows loading and offers no editable settings while requests are pending', () => {
    mockWsClient.call.mockReturnValue(new Promise(() => {}));
    renderWithProviders(<ModelTiersPage />);
    expect(screen.getByRole('status')).toHaveTextContent('Loading model tiers');
    expect(screen.queryByRole('button', { name: 'Save' })).not.toBeInTheDocument();
    expect(screen.queryByRole('combobox')).not.toBeInTheDocument();
  });

  it('blocks deleting an in-use tier and links to members and departments', async () => {
    caps = [
      { scope: 'user', subject: 'member', level_id: 'advanced' },
      { scope: 'department', subject: 'Sales', level_id: 'advanced' },
    ];
    const user = await openPage();
    await user.click(screen.getByRole('button', { name: 'Delete Advanced' }));
    const dialog = screen.getByRole('dialog');
    expect(within(dialog).getByText(/1 members and 1 departments/)).toBeInTheDocument();
    expect(within(dialog).getByRole('link', { name: 'Adjust members' })).toHaveAttribute('href', '/manage/users');
    expect(within(dialog).queryByRole('button', { name: 'Delete tier' })).not.toBeInTheDocument();
  });

  it('confirms deleting assigned models and makes them unclassified', async () => {
    const user = await openPage();
    await user.click(screen.getByRole('button', { name: 'Delete Basic' }));
    expect(screen.getByRole('dialog')).toHaveTextContent(/become unclassified/);
    await user.click(screen.getByRole('button', { name: 'Delete tier' }));
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('model_tiers.set', expect.objectContaining({ assign: {} })));
    expect(screen.getByRole('button', { name: 'Delete Advanced' })).toBeDisabled();
  });

  it('labels unclassified models highest, resolves qualified assignments, and fixes local models lowest', async () => {
    await openPage();
    expect(screen.getByRole('combobox', { name: 'Tier for New model' })).toHaveValue('');
    expect(screen.getByRole('combobox', { name: 'Tier for New model' })).toHaveDisplayValue('Highest (unclassified)');
    expect(screen.getByRole('combobox', { name: 'Tier for Qualified model' })).toHaveValue('basic');
    expect(screen.getByText('Lowest (local models are fixed)')).toBeInTheDocument();
    expect(screen.queryByRole('combobox', { name: 'Tier for Local model' })).not.toBeInTheDocument();
  });

  it('filters providers, searches, and clears an empty result', async () => {
    const user = await openPage();
    await user.click(screen.getByRole('button', { name: 'Vendor B' }));
    expect(screen.queryByText('Known model')).not.toBeInTheDocument();
    await user.type(screen.getByRole('searchbox', { name: 'Search models' }), 'absent');
    expect(screen.getByText('No matching models')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Clear search and filters' }));
    expect(screen.getByText('Known model')).toBeInTheDocument();
  });

  it('keeps edits on hash conflict and requires refresh before another save', async () => {
    saveFailure = { message: 'Settings have changed. Reload before saving.' };
    const user = await openPage();
    await user.selectOptions(screen.getByRole('combobox', { name: 'Tier for New model' }), 'basic');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Settings were just changed by someone else. Refresh this page.');
    expect(screen.getByRole('combobox', { name: 'Tier for New model' })).toHaveValue('basic');
    expect(screen.getByRole('button', { name: 'Save' })).toBeDisabled();
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => expect(screen.getByRole('combobox', { name: 'Tier for New model' })).toHaveValue(''));
  });

  it('shows a safe explanation if a cap was added after loading', async () => {
    saveFailure = 'Cannot delete levels still used by limits for 2 members and 1 departments.';
    const user = await openPage();
    await user.click(screen.getByRole('button', { name: 'Delete Advanced' }));
    await user.click(screen.getByRole('button', { name: 'Delete tier' }));
    await user.click(screen.getByRole('button', { name: 'Save' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(/2 members and 1 departments/);
  });

  it('distinguishes unreadable config from connection failure and offers recovery', async () => {
    getFailure = { message: 'Model tier settings cannot be read. Contact your administrator.' };
    renderWithProviders(<ModelTiersPage />);
    expect(await screen.findByRole('alert')).toHaveTextContent(/AI for members with tier limits is currently paused/);
    expect(screen.getByRole('link', { name: 'Open raw settings editor' })).toHaveAttribute('href', '/app/system/settings/advanced#configRaw');
    expect(screen.queryByRole('button', { name: 'Save' })).not.toBeInTheDocument();
  });

  it('retries connection failures without claiming AI has been paused', async () => {
    getFailure = new Error('Not connected');
    const user = userEvent.setup();
    renderWithProviders(<ModelTiersPage />);
    expect(await screen.findByRole('alert')).toHaveTextContent('Unable to load model tiers');
    expect(screen.queryByText(/AI for members with tier limits is currently paused/)).not.toBeInTheDocument();
    getFailure = null;
    await user.click(screen.getByRole('button', { name: 'Retry' }));
    expect(await screen.findByRole('heading', { name: 'Tiers' })).toBeInTheDocument();
  });
});
