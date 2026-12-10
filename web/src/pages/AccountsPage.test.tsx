import { setStandardProductPolicyFixture } from '@/test/product-policy';
import { useProductPolicyStore } from '@/lib/product-policy';
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { screen, within, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { mockWsClient } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { AccountsPage } from './AccountsPage';
import { useConnectionStore } from '@/stores/connection-store';

beforeEach(() => {
  vi.clearAllMocks();
  useConnectionStore.setState({ state: 'authenticated' as never, error: null });
  // Budget summary tolerates missing fields — {} keeps every ?? 0 fallback safe.
  mockWsClient.call.mockResolvedValue({});
});

describe('AccountsPage (MDS)', () => {
  it('renders the accounts tab description and budget KPI', async () => {
    renderWithProviders(<AccountsPage />);
    expect(await screen.findByText('Accounts & Budget')).toBeInTheDocument();
  });

  it('offers Grok in the one-click-login CLI picker and opens its login modal with the Docker caveat', async () => {
    const user = userEvent.setup();
    renderWithProviders(<AccountsPage />);

    // 2026-08-04 (WP3): the picker's chrome is i18n'd, so this asserts the
    // English catalogue the test provider loads rather than hardcoded zh-TW.
    await user.click(screen.getByRole('button', { name: /One-click sign-in/i }));
    const grokOption = await screen.findByRole('button', { name: /Grok/ });
    await user.click(grokOption);

    // CliLoginModal opened for the grok runtime — title + Docker volume caveat.
    expect(
      await screen.findByText(/Sign in to Grok \(SuperGrok subscription\)/i),
    ).toBeInTheDocument();
    expect(
      await screen.findByText(/container's ~\/.grok/),
    ).toBeInTheDocument();
  });

  it('does not offer the removed Gemini CLI in the one-click-login picker', async () => {
    const user = userEvent.setup();
    renderWithProviders(<AccountsPage />);

    await user.click(screen.getByRole('button', { name: /One-click sign-in/i }));
    expect(await screen.findByRole('button', { name: /Grok/ })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /Gemini/i })).not.toBeInTheDocument();
  });

  it('offers every scriptable CLI login and keeps the Grok qualifier on a separate line', async () => {
    const user = userEvent.setup();
    renderWithProviders(<AccountsPage />);
    await user.click(screen.getByRole('button', { name: /One-click sign-in/i }));
    for (const name of ['Claude', 'Codex', 'Grok', 'Kimi Code', 'GitHub Copilot', 'Kiro CLI', 'OpenCode']) {
      expect(screen.getByRole('button', { name: new RegExp(name) })).toBeInTheDocument();
    }
    expect(screen.queryByRole('button', { name: /Cursor CLI/ })).not.toBeInTheDocument();
    const grok = screen.getByRole('button', { name: /Grok/ });
    expect(grok.querySelectorAll('span')).toHaveLength(2);
    expect(grok).toHaveClass('flex-col');
  });

  it('hides CLI logins disabled by the installation policy', async () => {
    const user = userEvent.setup();
    useProductPolicyStore.setState({
      policy: { profile: 'restricted', blocked_channels: [], blocked_runtimes: ['kimi'], blocked_providers: [] },
      loading: false,
      error: false,
    });
    renderWithProviders(<AccountsPage />);
    await user.click(screen.getByRole('button', { name: /One-click sign-in/i }));
    expect(screen.queryByRole('button', { name: /Kimi Code/i })).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: /Codex/i })).toBeInTheDocument();
  });

  it('hides the Claude subscription wizard when its runtime is blocked', async () => {
    const user = userEvent.setup();
    useProductPolicyStore.setState({
      policy: { profile: 'restricted', blocked_channels: [], blocked_runtimes: ['claude'], blocked_providers: [] },
      loading: false,
      error: false,
    });
    renderWithProviders(<AccountsPage />);
    expect(screen.queryByRole('button', { name: 'Connect subscription account' })).not.toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: /One-click sign-in/i }));
    expect(screen.queryByRole('button', { name: 'Claude' })).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Codex' })).toBeInTheDocument();
  });

  it.each([
    ['loading', { policy: null, loading: true, error: false }],
    ['failed', { policy: null, loading: false, error: true }],
  ] as const)('keeps CLI login closed while installation policy is %s', (_status, state) => {
    useProductPolicyStore.setState(state);
    renderWithProviders(<AccountsPage />);
    expect(screen.queryByRole('button', { name: 'Connect subscription account' })).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: /One-click sign-in/i })).toBeDisabled();
    expect(screen.queryByRole('button', { name: 'Claude' })).not.toBeInTheDocument();
  });

  it('requires the account ID before deleting a stored API token', async () => {
    const user = userEvent.setup();
    mockWsClient.call.mockImplementation((method: string) => {
      if (method === 'accounts.budget_summary') {
        return Promise.resolve({ total_budget_cents: 1000, total_spent_cents: 0, accounts: [
          { id: 'old-token', auth_method: 'apikey', provider: 'openai', priority: 1,
            is_healthy: true, spent_this_month: 0, monthly_budget_cents: 1000 },
        ] });
      }
      return Promise.resolve({});
    });
    renderWithProviders(<AccountsPage />);
    const card = await screen.findByText('old-token');
    const cardRoot = card.closest('.rounded-xl') as HTMLElement;
    await user.click(within(cardRoot).getByRole('button', { name: 'Delete account' }));
    const confirm = screen.getByRole('button', { name: 'Delete' });
    expect(confirm).toBeDisabled();
    await user.type(screen.getByPlaceholderText('old-token'), 'old-token');
    expect(confirm).toBeEnabled();
    await user.click(confirm);
    expect(mockWsClient.call).toHaveBeenCalledWith('accounts.remove', { account_id: 'old-token' });
  });

  // WP-C (§2-2): the page used to have zero links to any AI staff member, so an
  // account could not be traced back to the work it pays for.
  it('lists the staff members whose account pool names each account', async () => {
    mockWsClient.call.mockImplementation((method: string) => {
      if (method === 'accounts.budget_summary') {
        return Promise.resolve({
          total_budget_cents: 5000,
          total_spent_cents: 100,
          accounts: [
            { id: 'main', auth_method: 'oauth', priority: 1, is_healthy: true, spent_this_month: 100, monthly_budget_cents: 5000 },
            { id: 'spare', auth_method: 'apikey', priority: 2, is_healthy: true, spent_this_month: 0, monthly_budget_cents: 1000 },
          ],
        });
      }
      if (method === 'agents.list') {
        return Promise.resolve({
          agents: [
            { name: 'sales', display_name: 'Sales Bot', model: { account_pool: ['main'] } },
            { name: 'ops', display_name: 'Ops Bot', model: { account_pool: [] } },
          ],
        });
      }
      return Promise.resolve({});
    });

    renderWithProviders(<AccountsPage />);

    expect(await screen.findByText('Sales Bot')).toBeInTheDocument();
    expect(screen.getAllByText('Staff members using this account')).toHaveLength(2);
    // The account nobody points at says so — it never borrows the other card's list.
    expect(
      screen.getByText(/No staff member names this account yet/),
    ).toBeInTheDocument();
    expect(screen.queryByText('Ops Bot')).not.toBeInTheDocument();
  });

  it('says the roster is unavailable rather than claiming nobody uses the account', async () => {
    mockWsClient.call.mockImplementation((method: string) => {
      if (method === 'accounts.budget_summary') {
        return Promise.resolve({
          total_budget_cents: 5000,
          total_spent_cents: 0,
          accounts: [
            { id: 'main', auth_method: 'oauth', priority: 1, is_healthy: true, spent_this_month: 0, monthly_budget_cents: 5000 },
          ],
        });
      }
      if (method === 'agents.list') return Promise.reject(new Error('forbidden'));
      return Promise.resolve({});
    });

    renderWithProviders(<AccountsPage />);

    expect(
      await screen.findByText('The staff roster could not be loaded, so this cannot be shown.'),
    ).toBeInTheDocument();
    expect(screen.queryByText(/No staff member names this account yet/)).not.toBeInTheDocument();
  });

  // Backend contract addition: `accounts.list`/`accounts.budget_summary`
  // items may carry `credential_state` — a signal independent of the
  // existing `is_healthy` rotation/cooldown badge. `ok` must stay quiet
  // (no extra badge); a broken credential must surface a clear error badge
  // with the backend's detail sentence as its tooltip.
  it('shows a credential-state badge only for the account whose credential is not ok', async () => {
    mockWsClient.call.mockImplementation((method: string) => {
      if (method === 'accounts.budget_summary') {
        return Promise.resolve({
          total_budget_cents: 5000,
          total_spent_cents: 0,
          accounts: [
            {
              id: 'main',
              auth_method: 'oauth',
              priority: 1,
              is_healthy: true,
              spent_this_month: 0,
              monthly_budget_cents: 5000,
              credential_state: 'ok',
            },
            {
              id: 'broken-one',
              auth_method: 'apikey',
              priority: 2,
              is_healthy: true,
              spent_this_month: 0,
              monthly_budget_cents: 1000,
              credential_state: 'broken',
              credential_detail: 'Credential probe failed: 401',
            },
          ],
        });
      }
      return Promise.resolve({});
    });

    renderWithProviders(<AccountsPage />);

    const brokenBadge = await screen.findByText('Credential broken');
    expect(brokenBadge).toBeInTheDocument();
    expect(brokenBadge).toHaveAttribute('title', 'Credential probe failed: 401');

    const mainHeading = await screen.findByText('main');
    const mainCard = mainHeading.closest('.rounded-xl');
    expect(mainCard).not.toBeNull();
    expect(within(mainCard as HTMLElement).queryByText('Credential broken')).not.toBeInTheDocument();
    expect(within(mainCard as HTMLElement).queryByText('Unverified')).not.toBeInTheDocument();
  });

  it('renders no credential-state badge when the field is absent (older gateway)', async () => {
    mockWsClient.call.mockImplementation((method: string) => {
      if (method === 'accounts.budget_summary') {
        return Promise.resolve({
          total_budget_cents: 5000,
          total_spent_cents: 0,
          accounts: [
            { id: 'main', auth_method: 'oauth', priority: 1, is_healthy: true, spent_this_month: 0, monthly_budget_cents: 5000 },
          ],
        });
      }
      return Promise.resolve({});
    });

    renderWithProviders(<AccountsPage />);

    await screen.findByText('main');
    expect(screen.queryByText('Credential broken')).not.toBeInTheDocument();
    expect(screen.queryByText('Unverified')).not.toBeInTheDocument();
    expect(screen.queryByText('Token invalid')).not.toBeInTheDocument();
    expect(screen.queryByText('Org disabled')).not.toBeInTheDocument();
  });
});

// This suite exercises the standard installation catalog.
beforeEach(setStandardProductPolicyFixture);

// 2026-10-16 risk disclosure: the OAuth-token path stores a subscription
// credential, so it carries the same disclosure + acknowledgment as the
// one-click logins, and only then sends `accept_subscription_risk`.
describe('AccountsPage subscription risk disclosure', () => {
  async function openAddDialog(user: ReturnType<typeof userEvent.setup>) {
    renderWithProviders(<AccountsPage />);
    await user.click(screen.getByRole('button', { name: /Add account/i }));
    return screen.findByRole('dialog');
  }

  it('gates the OAuth token path of Add account behind the risk disclosure', async () => {
    const user = userEvent.setup();
    const dialog = await openAddDialog(user);

    // API key (default): no disclosure.
    expect(within(dialog).queryByTestId('subscription-risk-disclosure')).not.toBeInTheDocument();

    await user.click(within(dialog).getAllByRole('combobox')[1]);
    await user.click(await screen.findByRole('option', { name: 'OAuth Token' }));
    expect(within(dialog).getByTestId('subscription-risk-disclosure')).toBeInTheDocument();
    expect(within(dialog).getByRole('link', { name: /legal and compliance/i })).toHaveAttribute(
      'href',
      'https://code.claude.com/docs/en/legal-and-compliance',
    );

    await user.type(within(dialog).getByPlaceholderText(/e\.g\. main/i), 'sub-1');
    await user.type(within(dialog).getByPlaceholderText('oauth-token-...'), 'sk-ant-oat01-x');
    const submit = within(dialog).getByRole('button', { name: /^Add Account$/ });
    expect(submit).toBeDisabled();

    await user.click(within(dialog).getByRole('checkbox', { name: /read the policy and risks/i }));
    expect(submit).toBeEnabled();
    await user.click(submit);

    expect(mockWsClient.call).toHaveBeenCalledWith(
      'accounts.add',
      expect.objectContaining({ id: 'sub-1', type: 'oauth', accept_subscription_risk: true }),
    );
  });

  it('sends no risk flag for an API key account', async () => {
    const user = userEvent.setup();
    const dialog = await openAddDialog(user);
    await user.type(within(dialog).getByPlaceholderText(/e\.g\. main/i), 'key-1');
    await user.type(within(dialog).getByPlaceholderText(/sk-ant/i), 'sk-ant-api03-x');
    await user.click(within(dialog).getByRole('button', { name: /^Add Account$/ }));

    const call = mockWsClient.call.mock.calls.find((c) => c[0] === 'accounts.add');
    expect(call?.[1]).toMatchObject({ id: 'key-1', type: 'api_key' });
    expect(call?.[1]).not.toHaveProperty('accept_subscription_risk');
  });

  it('shows the policy note on the subscription hero card', async () => {
    renderWithProviders(<AccountsPage />);
    expect((await screen.findAllByTestId('subscription-risk-note')).length).toBeGreaterThan(0);
  });
});

it('adds a labelled self-hosted account and resets LAN consent when its URL changes', async () => {
  const user = userEvent.setup();
  renderWithProviders(<AccountsPage />);
  await user.click(screen.getByRole('button', { name: /Add account/i }));
  const dialog = await screen.findByRole('dialog');
  await user.click(within(dialog).getAllByRole('combobox')[0]);
  await user.click(await screen.findByRole('option', { name: 'OpenAI-compatible (self-hosted)' }));
  await user.type(within(dialog).getByPlaceholderText(/e\.g\. main/i), 'local-ai');
  await user.type(within(dialog).getByRole('textbox', { name: 'Label' }), 'Office AI');
  const url = within(dialog).getByRole('textbox', { name: 'Service URL' });
  await user.type(url, 'http://127.0.0.1:8080');
  const consent = within(dialog).getByRole('checkbox', { name: /I trust this self-hosted service/ });
  expect(consent).not.toBeChecked();
  await user.click(consent);
  await user.type(url, '/v1');
  expect(consent).not.toBeChecked();
  await user.click(consent);
  await user.type(within(dialog).getByPlaceholderText('API key'), 'fixture-local-key');
  await user.click(within(dialog).getByRole('button', { name: /^Add Account$/ }));
  expect(mockWsClient.call).toHaveBeenCalledWith('accounts.add', expect.objectContaining({
    provider: 'compat', label: 'Office AI', base_url: 'http://127.0.0.1:8080/v1',
    allow_private_network: true, key: 'fixture-local-key',
  }));
});

describe('AccountsPage vendor groups (035-P8)', () => {
  const account = (id: string, provider = 'openai', extra: Record<string, unknown> = {}) => ({
    id, provider, vendor: provider, auth_method: 'apikey', priority: 1,
    is_healthy: true, is_available: true, spent_this_month: 1234,
    monthly_budget_cents: 10000, models: [], ...extra,
  });
  function mockAccounts(accounts: ReturnType<typeof account>[], vendors: Record<string, unknown>[] = []) {
    mockWsClient.call.mockImplementation((method: string) => {
      if (method === 'accounts.budget_summary') return Promise.resolve({ accounts, vendors, total_spent_cents: 1234, total_budget_cents: 10000, budget_timezone: "Asia/Taipei", month_key: "2026-12" });
      if (method === 'accounts.list') return Promise.resolve({ accounts });
      if (method === 'accounts.cli_credentials') return Promise.resolve({ credentials: [] });
      return Promise.resolve({});
    });
  }

  it('groups vendors in stable order and sorts managed accounts by priority then ID before read-only rows', async () => {
    mockAccounts([
      account('local', 'compat', { label: 'Office AI' }), account('xai-main', 'xai'),
      account('z', 'openai', { priority: 2 }), account('cli:codex', 'openai', { read_only: true, auth_method: 'oauth', priority: 0 }),
      account('b', 'openai'), account('a', 'openai'), account('anthropic-main', 'anthropic'),
    ], [{ vendor: 'unused-vendor', spent_cents: 0, subscription_tokens: 0 }]);
    renderWithProviders(<AccountsPage />);
    await screen.findByRole('article', { name: 'anthropic-main' });
    expect(screen.getAllByRole('region').map(el => el.getAttribute('aria-label'))).toEqual(['Anthropic', 'OpenAI', 'xAI', 'Self-hosted services']);
    expect(within(screen.getByRole('region', { name: 'OpenAI' })).getAllByRole('article').map(el => el.getAttribute('aria-label'))).toEqual(['a', 'b', 'z', 'cli:codex']);
    expect(screen.queryByRole('region', { name: 'unused-vendor' })).not.toBeInTheDocument();
  });

  it('keeps CLI and environment rows read-only with no edit, delete or CLI-use switch', async () => {
    mockAccounts([account('cli:codex', 'openai', { read_only: true, auth_method: 'oauth' }), account('env:openai', 'openai', { read_only: true })]);
    renderWithProviders(<AccountsPage />);
    const cli = await screen.findByRole('article', { name: 'cli:codex' });
    const env = screen.getByRole('article', { name: 'env:openai' });
    for (const row of [cli, env]) {
      expect(within(row).queryByRole('button', { name: 'Edit Account' })).not.toBeInTheDocument();
      expect(within(row).queryByRole('button', { name: 'Delete account' })).not.toBeInTheDocument();
      expect(within(row).queryByRole('switch')).not.toBeInTheDocument();
    }
    expect(within(cli).getByRole('button', { name: 'Sign in again' })).toBeInTheDocument();
    expect(within(env).queryByRole('button', { name: 'Sign in again' })).not.toBeInTheDocument();
  });

  it('merges CLI presence into its vendor without duplicating a cached CLI account', async () => {
    mockWsClient.call.mockImplementation((method: string) => {
      if (method === 'accounts.budget_summary') return Promise.resolve({ accounts: [account('cli:codex', 'openai', { read_only: true, auth_method: 'oauth' })], vendors: [] });
      if (method === 'accounts.cli_credentials') return Promise.resolve({ credentials: [{ runtime: 'codex', installed: true, present: true }, { runtime: 'grok', installed: true, present: true }] });
      return Promise.resolve({});
    });
    renderWithProviders(<AccountsPage />);
    await screen.findByRole('article', { name: 'cli:grok' });
    expect(screen.getAllByRole('article', { name: 'cli:codex' })).toHaveLength(1);
    expect(within(screen.getByRole('region', { name: 'xAI' })).getByRole('article', { name: 'cli:grok' })).toBeInTheDocument();
  });

  it('requires a fresh risk acknowledgement before enabling cli_use and cancellation sends no update', async () => {
    const user = userEvent.setup();
    mockAccounts([account('openai-main', 'openai', { monthly_budget_cents: 18446744073709551615 })]);
    renderWithProviders(<AccountsPage />);
    const toggle = await screen.findByRole('switch', { name: 'Use for Codex engine' });
    await user.click(toggle);
    let dialog = screen.getByRole('dialog');
    expect(within(dialog).getByText(/Spending is unlimited/)).toBeInTheDocument();
    expect(within(dialog).getByRole('button', { name: 'Enable' })).toBeDisabled();
    await user.click(within(dialog).getByRole('checkbox', { name: /billing will be metered/ }));
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    expect(mockWsClient.call).not.toHaveBeenCalledWith('accounts.update', expect.anything());
    await user.click(toggle);
    dialog = screen.getByRole('dialog');
    expect(within(dialog).getByRole('button', { name: 'Enable' })).toBeDisabled();
    await user.click(within(dialog).getByRole('checkbox', { name: /billing will be metered/ }));
    await user.click(within(dialog).getByRole('button', { name: 'Enable' }));
    expect(mockWsClient.call).toHaveBeenCalledWith('accounts.update', { account_id: 'openai-main', cli_use: true });
  });

  it('disables cli_use directly and never offers it for Grok', async () => {
    const user = userEvent.setup();
    mockAccounts([account('openai-main', 'openai', { cli_use: true }), account('grok-main', 'xai')]);
    renderWithProviders(<AccountsPage />);
    await user.click(await screen.findByRole('switch', { name: 'Use for Codex engine' }));
    expect(mockWsClient.call).toHaveBeenCalledWith('accounts.update', { account_id: 'openai-main', cli_use: false });
    const grok = screen.getByRole('article', { name: 'grok-main' });
    expect(within(grok).queryByRole('switch')).not.toBeInTheDocument();
    expect(within(grok).getByText(/does not support managed API keys yet/)).toBeInTheDocument();
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it('requires both label and URL for a compat account and sends the probe setting', async () => {
    const user = userEvent.setup();
    mockAccounts([]);
    renderWithProviders(<AccountsPage />);
    await user.click(screen.getByRole('button', { name: /Add account/i }));
    const dialog = screen.getByRole('dialog');
    await user.click(within(dialog).getAllByRole('combobox')[0]);
    await user.click(await screen.findByRole('option', { name: 'OpenAI-compatible (self-hosted)' }));
    await user.type(within(dialog).getByPlaceholderText(/e\.g\. main/i), 'local');
    const submit = within(dialog).getByRole('button', { name: /^Add Account$/ });
    expect(submit).toBeDisabled();
    await user.type(within(dialog).getByRole('textbox', { name: 'Label' }), 'Office');
    expect(submit).toBeDisabled();
    await user.type(within(dialog).getByRole('textbox', { name: 'Service URL' }), 'https://local.example/v1');
    expect(submit).toBeEnabled();
    await user.click(submit);
    expect(within(dialog).getByText('Please enter an API Key')).toBeInTheDocument();
    expect(mockWsClient.call).not.toHaveBeenCalledWith('accounts.add', expect.anything());
    await user.type(within(dialog).getByPlaceholderText('API key'), 'fixture-key');
    await user.click(within(dialog).getByRole('checkbox', { name: /Do not fetch models automatically/ }));
    await user.click(submit);
    expect(mockWsClient.call).toHaveBeenCalledWith('accounts.add', expect.objectContaining({ provider: 'compat', label: 'Office', base_url: 'https://local.example/v1', probe_models: false }));
    const params = mockWsClient.call.mock.calls.find(c => c[0] === 'accounts.add')?.[1];
    expect(params).not.toHaveProperty('monthly_budget_cents');
  });

  it('edits a vendor budget in cents, warns below spending, and clears it with null', async () => {
    const user = userEvent.setup();
    mockAccounts([account('openai-main')], [{ vendor: 'openai', spent_cents: 1234, budget_cents: 2000, subscription_tokens: 50 }]);
    renderWithProviders(<AccountsPage />);
    const group = await screen.findByRole('region', { name: 'OpenAI' });
    await user.click(within(group).getByRole('button', { name: 'Vendor budget' }));
    const input = within(group).getByRole('spinbutton', { name: 'OpenAI monthly budget (USD)' });
    expect(input).toHaveValue(20);
    await user.clear(input); await user.type(input, '10.25');
    expect(within(group).getByText(/Saving pauses this vendor/)).toBeInTheDocument();
    await user.click(within(group).getByRole('button', { name: 'Save' }));
    expect(mockWsClient.call).toHaveBeenCalledWith('accounts.vendor_budget.set', { vendor: 'openai', monthly_cents: 1025 });
    await user.click(within(group).getByRole('button', { name: 'Vendor budget' }));
    await user.click(within(group).getByRole('button', { name: 'Clear (unlimited)' }));
    await user.click(within(group).getByRole('button', { name: 'Save' }));
    expect(mockWsClient.call).toHaveBeenCalledWith('accounts.vendor_budget.set', { vendor: 'openai', monthly_cents: null });
  });

  it('keeps vendor-budget write errors visible and rejects negative amounts', async () => {
    const user = userEvent.setup();
    mockAccounts([account('openai-main')]);
    const original = mockWsClient.call.getMockImplementation()!;
    mockWsClient.call.mockImplementation((method: string, params?: unknown) => method === 'accounts.vendor_budget.set' ? Promise.reject(new Error('save failed')) : original(method, params));
    renderWithProviders(<AccountsPage />);
    const group = await screen.findByRole('region', { name: 'OpenAI' });
    await user.click(within(group).getByRole('button', { name: 'Vendor budget' }));
    const input = within(group).getByRole('spinbutton', { name: 'OpenAI monthly budget (USD)' });
    await user.type(input, '-1');
    await user.click(within(group).getByRole('button', { name: 'Save' }));
    expect(within(group).getByRole('alert')).toHaveTextContent('Enter a valid non-negative amount.');
    expect(mockWsClient.call).not.toHaveBeenCalledWith('accounts.vendor_budget.set', expect.anything());
    await user.clear(input); await user.type(input, '10');
    await user.click(within(group).getByRole('button', { name: 'Save' }));
    expect(within(group).getByRole('alert')).toBeInTheDocument();
    expect(input).toBeInTheDocument();
  });

  it('shows a ledger failure banner, loads read-only account data separately, and pauses only metered accounts', async () => {
    const accounts = [account('paid'), account('subscription', 'openai', { auth_method: 'oauth' })];
    mockWsClient.call.mockImplementation((method: string) => {
      if (method === 'accounts.budget_summary') return Promise.reject(new Error('廠商預算或帳本無法讀取，請通知管理員。'));
      if (method === 'accounts.list') return Promise.resolve({ accounts });
      return Promise.resolve({});
    });
    renderWithProviders(<AccountsPage />);
    expect(await screen.findByRole('alert')).toHaveTextContent(/Metered accounts are paused/);
    const paid = await screen.findByRole('article', { name: 'paid' });
    expect(within(paid).getByText('Paused')).toBeInTheDocument();
    expect(within(screen.getByRole('article', { name: 'subscription' })).getByText('Available')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Vendor budget' })).toBeDisabled();
    expect(mockWsClient.call).toHaveBeenCalledWith('accounts.list');
  });

  it('shows probe errors separately from credential health, retains cached models, and refreshes one account', async () => {
    const user = userEvent.setup();
    mockAccounts([account('main', 'openai', { models: [{ id: 'gpt-test', label: 'Test model' }], probe: { source: 'account_api', fetched_at: '2026-12-09T08:00:00Z', error: 'auth' } })]);
    renderWithProviders(<AccountsPage />);
    const row = await screen.findByRole('article', { name: 'main' });
    expect(within(row).getByText('Available')).toBeInTheDocument();
    expect(within(row).getByRole('status')).toHaveTextContent('Could not fetch models: invalid credential');
    expect(within(row).queryByText('Credential broken')).not.toBeInTheDocument();
    const details = row.querySelector('details')!;
    expect(details.open).toBe(false);
    await user.click(within(row).getByText(/1 available model/));
    expect(details.open).toBe(true);
    expect(within(row).getByText('Test model')).toBeVisible();
    await user.click(within(row).getByRole('button', { name: 'Retry' }));
    expect(mockWsClient.call).toHaveBeenCalledWith('accounts.refresh_models', { account_id: 'main' });
  });

  it('shows pending state while a per-account model refresh is running', async () => {
    const user = userEvent.setup();
    mockAccounts([account('main')]);
    const original = mockWsClient.call.getMockImplementation()!;
    let finish!: (value: unknown) => void;
    mockWsClient.call.mockImplementation((method: string, params?: unknown) => method === 'accounts.refresh_models' ? new Promise(resolve => { finish = resolve; }) : original(method, params));
    renderWithProviders(<AccountsPage />);
    const row = await screen.findByRole('article', { name: 'main' });
    await user.click(within(row).getByRole('button', { name: 'Refresh models' }));
    expect(within(row).getByRole('button', { name: 'Fetching models…' })).toBeDisabled();
    finish({ accounts: {} });
    await waitFor(() => expect(within(row).getByRole('button', { name: 'Refresh models' })).toBeEnabled());
  });

  it('shows unlimited and subscription usage honestly instead of inventing an account budget or token count', async () => {
    mockAccounts([account('unlimited', 'openai', { monthly_budget_cents: 18446744073709551615 }), account('subscription', 'openai', { auth_method: 'oauth' })]);
    renderWithProviders(<AccountsPage />);
    const unlimited = await screen.findByRole('article', { name: 'unlimited' });
    expect(within(unlimited).getByText(/No budget set/)).toBeInTheDocument();
    expect(within(unlimited).queryByText(/184467/)).not.toBeInTheDocument();
    const sub = screen.getByRole('article', { name: 'subscription' });
    expect(within(sub).getByText('Unavailable')).toBeInTheDocument();
    expect(screen.queryByText('Per-account usage is not available yet')).not.toBeInTheDocument();
    expect(within(sub).queryByText(/US\$/)).not.toBeInTheDocument();
  });
  it('displays the configured budget timezone and per-account tokens including zero', async () => {
    mockAccounts([account('paid', 'openai', { tokens_this_month: 321 }), account('subscription', 'openai', { auth_method: 'oauth', tokens_this_month: 0 })]);
    renderWithProviders(<AccountsPage />);
    const paid = await screen.findByRole('article', { name: 'paid' });
    expect(within(paid).getByText('321 token')).toBeInTheDocument();
    expect(within(screen.getByRole('article', { name: 'subscription' })).getByText('0 token')).toBeInTheDocument();
    expect(screen.getByText('This month (2026-12; Asia/Taipei)')).toBeInTheDocument();
  });

  it('shows CLI usage even before its model cache has been populated', async () => {
    mockWsClient.call.mockImplementation((method: string) => {
      if (method === 'accounts.budget_summary') return Promise.resolve({ accounts: [], vendors: [], host_tokens_this_month: { 'cli:codex': 789 } });
      if (method === 'accounts.cli_credentials') return Promise.resolve({ credentials: [{ runtime: 'codex', installed: true, present: true }] });
      return Promise.resolve({});
    });
    renderWithProviders(<AccountsPage />);
    const cli = await screen.findByRole('article', { name: 'cli:codex' });
    expect(within(cli).getByText('789 token')).toBeInTheDocument();
  });

  it('clears an existing account budget with explicit null', async () => {
    const user = userEvent.setup();
    mockAccounts([account('limited')]);
    renderWithProviders(<AccountsPage />);
    const row = await screen.findByRole('article', { name: 'limited' });
    await user.click(within(row).getByRole('button', { name: 'Edit Account' }));
    const dialog = screen.getByRole('dialog');
    await user.clear(within(dialog).getByRole('spinbutton', { name: 'Monthly Budget (USD)' }));
    await user.click(within(dialog).getByRole('button', { name: 'Save' }));
    expect(mockWsClient.call).toHaveBeenCalledWith('accounts.update', expect.objectContaining({ account_id: 'limited', monthly_budget_cents: null }));
  });

  it('shows an empty state and can refresh all models without an account ID', async () => {
    const user = userEvent.setup();
    mockAccounts([]);
    renderWithProviders(<AccountsPage />);
    expect(await screen.findByText('No AI accounts yet')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Refresh all models' }));
    expect(mockWsClient.call).toHaveBeenCalledWith('accounts.refresh_models', {});
  });

  it('shows an account-load error and recovers through retry without displaying a false zero spend', async () => {
    const user = userEvent.setup();
    let broken = true;
    mockWsClient.call.mockImplementation((method: string) => {
      if (method === 'accounts.budget_summary') return broken ? Promise.reject(new Error('offline')) : Promise.resolve({ accounts: [account('recovered')], vendors: [] });
      if (method === 'accounts.list') return Promise.reject(new Error('offline'));
      return Promise.resolve({});
    });
    renderWithProviders(<AccountsPage />);
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load the account list');
    expect(screen.queryByText('No AI accounts yet')).not.toBeInTheDocument();
    expect(screen.queryByText('US$ 0.00')).not.toBeInTheDocument();
    broken = false;
    await user.click(screen.getByRole('button', { name: 'Retry' }));
    expect(await screen.findByRole('article', { name: 'recovered' })).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('does not pause subscriptions when the vendor budget is exhausted', async () => {
    mockAccounts([account('paid'), account('subscription', 'openai', { auth_method: 'oauth', tokens_this_month: 456 })],
      [{ vendor: 'openai', spent_cents: 1000, budget_cents: 1000, subscription_tokens: 456 }]);
    renderWithProviders(<AccountsPage />);
    const paid = await screen.findByRole('article', { name: 'paid' });
    expect(within(paid).getByText('Paused')).toBeInTheDocument();
    const subscription = screen.getByRole('article', { name: 'subscription' });
    expect(within(subscription).getByText('Available')).toBeInTheDocument();
    expect(within(subscription).getByText('456 token')).toBeInTheDocument();
    expect(within(subscription).queryByText(/US\$/)).not.toBeInTheDocument();
  });

});
