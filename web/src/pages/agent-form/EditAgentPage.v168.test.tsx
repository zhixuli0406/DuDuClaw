import { useProductPolicyStore } from '@/lib/product-policy';
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { act, render, screen, waitFor, fireEvent } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { IntlProvider } from 'react-intl';
import { MemoryRouter, Routes, Route } from 'react-router';
import en from '@/i18n/en.json';
import { mockWsClient } from '@/test/mocks';
import { SidebarProvider } from '@/components/mds';
import { EditAgentPage } from './EditAgentPage';
import { useAgentsStore } from '@/stores/agents-store';
import { useAuthStore } from '@/stores/auth-store';
import authorityFields from './__fixtures__/authority-fields.json';

// v1.68 W1 — partial writes, typed key/value editor, new controls, admin gating.

vi.mock('@/hooks/useAvailableModels', () => ({
  useAvailableModels: () => ({
    models: [],
    loading: false,
    error: null,
    discoveredAt: null,
    refreshing: false,
    refresh: vi.fn(),
  }),
}));

const BASE = {
  name: 'my-bot',
  display_name: 'My Bot',
  role: 'specialist',
  trigger: '@bot',
  icon: '🤖',
  reports_to: 'boss',
  department: 'ops',
  status: 'active',
  model: { preferred: 'claude-sonnet', api_mode: 'cli' },
  budget: { monthly_limit_cents: 5000, warn_threshold_percent: 80, hard_stop: true },
  heartbeat: { enabled: true, interval_seconds: 3600 },
  permissions: {},
  evolution: {},
  must_not: [],
  must_always: [],
  departments: [],
};

/** A v1.68 gateway's inspect: every section present. */
const FULL = {
  ...BASE,
  heartbeat: { enabled: true, interval_seconds: 3600, cron: '7 */3 1 * *', cron_timezone: 'Asia/Taipei' },
  budget: { ...BASE.budget, daily_cap_cents: 250 },
  model: { ...BASE.model, effort: 'high' },
  runtime: { provider: 'claude', fallback: '', minimal_context: false },
  fork: { enabled: true },
  team: { enabled: true, roles: { executor: { runtime: 'claude' }, verifier: { runtime: 'codex', model: 'gpt-5' } } },
  guardrails: { enabled: true, block_secrets: true, block_injection_echo: false, redact_pii: true, deny_phrases: ['internal price'] },
  memory: { decision_continuity: true, decision_ttl_days: 21 },
  night_engine: { enabled: true },
  capabilities: { approval_required_tools: ['send_message'], scoped_tools: [] },
  prompt: { cli_bare_mode: true },
};

function renderAt(path: string) {
  return render(
    <IntlProvider messages={en} locale="en" defaultLocale="en">
      <MemoryRouter initialEntries={[path]}>
        <SidebarProvider>
          <Routes>
            <Route path="/agents/:id/edit" element={<EditAgentPage />} />
          </Routes>
        </SidebarProvider>
      </MemoryRouter>
    </IntlProvider>,
  );
}

function setRole(role: 'admin' | 'manager' | 'employee') {
  useAuthStore.setState({
    user: { id: 'u1', email: 'a@b.c', display_name: 'U', role, status: 'active' },
    bindings: [{ user_id: 'u1', agent_name: 'my-bot', access_level: 'owner', bound_at: '' }],
  } as never);
}

let updateAgent: ReturnType<typeof vi.fn>;

beforeEach(() => {
  useProductPolicyStore.setState({policy:{profile:'standard',blocked_channels:[],blocked_runtimes:[],blocked_providers:[]},loading:false,error:false});
  vi.clearAllMocks();
  vi.spyOn(api.agents, 'callable').mockResolvedValue({ agents: [{ ...BASE, via: 'binding', selectable: true }], default_agent: null } as never);
  setRole('admin');
  mockWsClient.call.mockResolvedValue({ ...FULL });
  updateAgent = vi.fn().mockResolvedValue({ success: true });
  useAgentsStore.setState({
    agents: [],
    loading: false,
    loaded: true,
    fetchAgents: vi.fn().mockResolvedValue(undefined),
    updateAgent,
  } as never);
});

async function renameTo(user: ReturnType<typeof userEvent.setup>, name: string) {
  const input = await screen.findByDisplayValue('My Bot');
  await user.clear(input);
  await user.type(input, name);
}

const lastPayload = () => (updateAgent.mock.calls.at(-1) as [string, Record<string, unknown>])[1];

describe('heartbeat cron (audit F1)', () => {
  it('prefills the saved cron and does not send it on an unrelated edit', async () => {
    const user = userEvent.setup();
    renderAt('/agents/my-bot/edit');
    await renameTo(user, 'Renamed');
    await waitFor(() => expect(updateAgent).toHaveBeenCalled(), { timeout: 3000 });
    // Exactly the edited field — no cron, no org fields, no local table.
    expect(lastPayload()).toEqual({ display_name: 'Renamed' });
  });

  it('with an older gateway (no cron in inspect) still never sends a blank cron', async () => {
    const user = userEvent.setup();
    mockWsClient.call.mockResolvedValue({ ...BASE });
    renderAt('/agents/my-bot/edit');
    await renameTo(user, 'Renamed');
    await waitFor(() => expect(updateAgent).toHaveBeenCalled(), { timeout: 3000 });
    expect(lastPayload()).not.toHaveProperty('heartbeat_cron');
    expect(lastPayload()).toEqual({ display_name: 'Renamed' });
  });

  it('shows the saved cron in the automation tab', async () => {
    renderAt('/agents/my-bot/edit?tab=automation');
    expect(await screen.findByDisplayValue('7 */3 1 * *')).toBeInTheDocument();
  });
});

describe('new controls round-trip from inspect to payload', () => {
  it('warns that a Claude utility model will fail on a Codex agent', async () => {
    mockWsClient.call.mockResolvedValue({
      ...FULL,
      runtime: { provider: 'codex' },
      model: { preferred: 'gpt-5.4', utility: 'claude-haiku-4-5' },
    });
    renderAt('/agents/my-bot/edit?tab=brain');
    const warning = await screen.findByText(en['agents.adv.utility.mismatch']);
    expect(warning).toHaveAttribute('role', 'alert');
  });

  it.each(['', 'gpt-5.4'])('keeps the utility warning quiet for a compatible or empty model (%s)', async (utility) => {
    mockWsClient.call.mockResolvedValue({
      ...FULL,
      runtime: { provider: 'codex' },
      model: { preferred: 'gpt-5.4', utility },
    });
    renderAt('/agents/my-bot/edit?tab=brain');
    await screen.findByRole('combobox', { name: 'Primary AI service' });
    expect(screen.queryByText(en['agents.adv.utility.mismatch'])).not.toBeInTheDocument();
  });

  it('shows an unset inspect utility as an empty selection without a warning', async () => {
    mockWsClient.call.mockResolvedValue({
      ...FULL,
      runtime: { provider: 'codex' },
      model: { preferred: 'gpt-5.4', utility: null },
    });
    renderAt('/agents/my-bot/edit?tab=brain');
    const utility = await screen.findByRole('textbox', { name: 'Utility Model' });
    await waitFor(() => expect(screen.getByRole('textbox', { name: 'Preferred Model' })).toHaveValue('gpt-5.4'));
    expect(utility).toHaveValue('');
    expect(screen.queryByText(en['agents.adv.utility.mismatch'])).not.toBeInTheDocument();
    expect(updateAgent).not.toHaveBeenCalled();
  });

  it('loads and saves runtime seconds independently of the container timeout', async () => {
    mockWsClient.call.mockResolvedValue({
      ...FULL,
      runtime: { provider: 'codex', timeout_secs: 450 },
      container: { timeout_ms: 1800000 },
    });
    renderAt('/agents/my-bot/edit?tab=brain');
    const timeout = await screen.findByRole('spinbutton', { name: 'Execution time limit' });
    await waitFor(() => expect(timeout).toHaveValue(450));
    expect(timeout).toHaveAttribute('min', '30');
    expect(timeout).toHaveAttribute('max', '3600');
    fireEvent.change(timeout, { target: { value: '600' } });
    await waitFor(() => expect(updateAgent).toHaveBeenCalled(), { timeout: 3000 });
    expect(lastPayload()).toEqual({ runtime: { timeout_secs: 600 } });
  });

  it('lets an owner lower timeout but rejects increases including after a saved decrease', async () => {
    setRole('employee');
    mockWsClient.call.mockResolvedValue({ ...FULL, runtime: { provider: 'codex', timeout_secs: 450 } });
    renderAt('/agents/my-bot/edit?tab=brain');
    const timeout = await screen.findByRole('spinbutton', { name: 'Execution time limit' });
    await waitFor(() => expect(timeout).toHaveValue(450));
    expect(timeout).toHaveAttribute('max', '450');
    expect(screen.getByText(en['agents.runtime.timeout.lowerOnly'])).toBeInTheDocument();
    fireEvent.change(timeout, { target: { value: '600' } });
    expect(timeout).toHaveValue(450);
    expect(updateAgent).not.toHaveBeenCalled();
    fireEvent.change(timeout, { target: { value: '300' } });
    await waitFor(() => expect(updateAgent).toHaveBeenCalledTimes(1), { timeout: 3000 });
    expect(lastPayload()).toEqual({ runtime: { timeout_secs: 300 } });
    await waitFor(() => expect(timeout).toHaveAttribute('max', '300'));
    fireEvent.change(timeout, { target: { value: '450' } });
    expect(timeout).toHaveValue(300);
  });

  it('shows the same 1800-second default for a non-Claude engine without an effective value from the gateway', async () => {
    mockWsClient.call.mockResolvedValue({
      ...FULL,
      runtime: { provider: 'codex' },
      model: { preferred: 'gpt-5.4', utility: null },
      effective_timeout_secs: undefined,
    });
    renderAt('/agents/my-bot/edit?tab=brain');
    const timeout = await screen.findByRole('spinbutton', { name: 'Execution time limit' });
    await waitFor(() => expect(timeout).toHaveValue(1800));
    expect(updateAgent).not.toHaveBeenCalled();
  });

  it('shows the 1800-second Claude default without writing it on an unrelated edit', async () => {
    const user = userEvent.setup();
    renderAt('/agents/my-bot/edit?tab=brain');
    const timeout = await screen.findByRole('spinbutton', { name: 'Execution time limit' });
    await waitFor(() => expect(timeout).toHaveValue(1800));
    await user.click(screen.getByRole('switch', { name: 'Slim startup context' }));
    await waitFor(() => expect(updateAgent).toHaveBeenCalled(), { timeout: 3000 });
    expect(lastPayload()).toEqual({ runtime: { minimal_context: true } });
  });

  it('prefills effort, minimal context, team roles and sends only the touched role field', async () => {
    const user = userEvent.setup();
    renderAt('/agents/my-bot/edit?tab=brain');

    const effort = await screen.findByRole('combobox', { name: 'Thinking effort (default)' });
    await waitFor(() => expect(effort).toHaveTextContent('High'));
    expect(screen.getByRole('switch', { name: 'Slim startup context' })).not.toBeChecked();
    expect(screen.getByDisplayValue('gpt-5')).toBeInTheDocument();
    expect(screen.getByRole('switch', { name: 'Allow forming a team' })).toBeChecked();

    await user.click(screen.getByRole('switch', { name: 'Slim startup context' }));
    await waitFor(() => expect(updateAgent).toHaveBeenCalled(), { timeout: 3000 });
    expect(lastPayload()).toEqual({ runtime: { minimal_context: true } });
  });

  it('warns when executor and verifier use the same vendor', async () => {
    mockWsClient.call.mockResolvedValue({
      ...FULL,
      team: { enabled: true, roles: { executor: { runtime: 'codex' }, verifier: { runtime: 'codex' } } },
    });
    renderAt('/agents/my-bot/edit?tab=brain');
    expect(await screen.findByText(en['agents.v168.team.sameVendor'])).toBeInTheDocument();
  });

  it('offers the generic command-line runtimes and notes the tool-limit gap', async () => {
    const user = userEvent.setup();
    renderAt('/agents/my-bot/edit?tab=brain');
    await user.click(await screen.findByRole('combobox', { name: 'Primary AI service' }));
    await user.click(await screen.findByRole('option', { name: 'Qwen (generic command-line tool)' }));
    expect(await screen.findAllByText(en['agents.v168.genericCli.note'])).not.toHaveLength(0);
    await waitFor(() => expect(updateAgent).toHaveBeenCalled(), { timeout: 3000 });
    expect(lastPayload()).toEqual({ runtime: { provider: 'qwen' } });
  });

  it('does not offer a runtime blocked by the installation policy', async () => {
    useProductPolicyStore.setState({policy:{profile:'restricted',blocked_channels:['slack'],blocked_runtimes:['claude'],blocked_providers:['openai']}});
    const user = userEvent.setup();
    renderAt('/agents/my-bot/edit?tab=brain');
    await user.click(await screen.findByRole('combobox', { name: 'Primary AI service' }));
    expect(await screen.findByRole('option', { name: 'Qwen (generic command-line tool)' })).toBeInTheDocument();
    expect(screen.queryByRole('option', { name: 'Claude' })).not.toBeInTheDocument();
  });

  it('prefills fork + guardrails and sends one section per edit', async () => {
    const user = userEvent.setup();
    renderAt('/agents/my-bot/edit?tab=tools');

    const fork = await screen.findByRole('switch', { name: 'Allow parallel branches' });
    await waitFor(() => expect(fork).toBeChecked());
    expect(screen.getByRole('switch', { name: 'Turn on reply protection' })).toBeChecked();
    expect(screen.getByRole('switch', { name: 'Block echoed injected instructions' })).not.toBeChecked();
    expect(screen.getByText('internal price')).toBeInTheDocument();

    await user.click(fork);
    await waitFor(() => expect(updateAgent).toHaveBeenCalled(), { timeout: 3000 });
    expect(lastPayload()).toEqual({ fork: { enabled: false } });
  });

  it('prefills the saved memory language from inspect', async () => {
    mockWsClient.call.mockResolvedValue({ ...FULL, memory: { ...FULL.memory, language: 'ja-JP' } });
    renderAt('/agents/my-bot/edit');
    const language = await screen.findByRole('combobox', { name: 'Memory language' });
    await waitFor(() => expect(language).toHaveTextContent(en['settings.general.defaultLanguage.ja-JP']));
    await userEvent.setup().click(language);
    expect(await screen.findByRole('option', { name: en['settings.general.memoryLanguage.auto'] })).toBeInTheDocument();
    expect(updateAgent).not.toHaveBeenCalled();
  });

  it('defaults task suggestions to on without sending the untouched setting', async () => {
    const user = userEvent.setup();
    renderAt('/agents/my-bot/edit?tab=automation');
    const toggle = await screen.findByRole('switch', { name: 'Suggest creating tasks in chat' });
    await waitFor(() => expect(toggle).toBeChecked());
    expect(updateAgent).not.toHaveBeenCalled();
    await user.click(screen.getByRole('switch', { name: 'Turn on night-time tidy-up' }));
    await waitFor(() => expect(updateAgent).toHaveBeenCalled(), { timeout: 3000 });
    expect(lastPayload()).toEqual({ night_engine: { enabled: false } });
  });

  it.each([false, true])('prefills task suggestions as %s and lets a non-admin toggle them', async (enabled) => {
    const user = userEvent.setup();
    setRole('employee');
    mockWsClient.call.mockResolvedValue({ ...FULL, goal_intent: { enabled } });
    renderAt('/agents/my-bot/edit?tab=automation');
    const toggle = await screen.findByRole('switch', { name: 'Suggest creating tasks in chat' });
    await waitFor(() => expect(toggle).toHaveAttribute('aria-checked', String(enabled)));
    expect(toggle).not.toHaveAttribute('data-disabled');
    await user.click(toggle);
    await waitFor(() => expect(updateAgent).toHaveBeenCalled(), { timeout: 3000 });
    expect(lastPayload()).toEqual({ goal_intent: { enabled: !enabled } });
  });

  it('prefills memory + night engine and sends the edited memory key only', async () => {
    const user = userEvent.setup();
    renderAt('/agents/my-bot/edit?tab=automation');

    const night = await screen.findByRole('switch', { name: 'Turn on night-time tidy-up' });
    await waitFor(() => expect(night).toBeChecked());
    expect(screen.getByRole('switch', { name: 'Decision continuity' })).toBeChecked();
    expect(screen.getByDisplayValue('21')).toBeInTheDocument();

    await user.click(screen.getByRole('switch', { name: 'Decision continuity' }));
    await waitFor(() => expect(updateAgent).toHaveBeenCalled(), { timeout: 3000 });
    expect(lastPayload()).toEqual({ memory: { decision_continuity: false } });
  });

  it('prefills the daily cap in the budget tab', async () => {
    renderAt('/agents/my-bot/edit?tab=budget');
    expect(await screen.findByText('Daily cap')).toBeInTheDocument();
    expect(screen.getByDisplayValue('2.50')).toBeInTheDocument();
  });

  it('adds a valid tool name to an approval list and refuses an invalid one', async () => {
    const user = userEvent.setup();
    renderAt('/agents/my-bot/edit?tab=tools');
    // RM-026: the raw approval list now lives in the collapsed 進階設定.
    await user.click(await screen.findByRole('button', { name: 'Show advanced settings' }));
    // The prefilled chip is unique (its remove button); the bare text
    // 'send_message' can also appear as a row in the permission table.
    await screen.findByRole('button', { name: 'remove send_message' });

    // Three other ToolNameListFields (irreversible / maybe / scoped) share the
    // same placeholder and sit earlier in the DOM; the approval list lives in
    // the advanced section at the bottom, so it is the last one.
    const approvalInputs = screen.getAllByPlaceholderText('send_message');
    const approvalInput = approvalInputs[approvalInputs.length - 1];
    await user.type(approvalInput, 'Bad-Name{Enter}');
    expect(await screen.findByText(/"Bad-Name" is not a valid tool name/)).toBeInTheDocument();

    await user.clear(approvalInput);
    await user.type(approvalInput, 'delete_file{Enter}');
    await waitFor(() => expect(updateAgent).toHaveBeenCalled(), { timeout: 3000 });
    expect(lastPayload()).toEqual({ capabilities: { approval_required_tools: ['send_message', 'delete_file'] } });
  });
});

describe('typed key/value editor', () => {
  // `[prompt]` is refused by the gateway's typed key/value write now, so the
  // editor no longer prefills it; rows are added by hand.
  async function addRow(user: ReturnType<typeof userEvent.setup>, key: string, type: string, value: string) {
    await user.click(screen.getByRole('button', { name: 'Add' }));
    const keys = screen.getAllByRole('textbox', { name: 'Key' });
    await user.type(keys[keys.length - 1], key);
    const types = screen.getAllByRole('combobox', { name: 'Type' });
    await user.selectOptions(types[types.length - 1], type);
    if (type === 'boolean') {
      const values = screen.getAllByRole('combobox', { name: 'Value' });
      await user.selectOptions(values[values.length - 1], value);
    } else {
      const values = screen.getAllByRole('textbox', { name: 'Value' });
      await user.type(values[values.length - 1], value);
    }
  }

  it('does not prefill the refused [prompt] section and sends typed values', async () => {
    const user = userEvent.setup();
    renderAt('/agents/my-bot/edit?tab=advanced');

    expect(await screen.findByText(en['agents.v168.kv.title'])).toBeInTheDocument();
    expect(screen.queryByDisplayValue('cli_bare_mode')).not.toBeInTheDocument();
    await addRow(user, 'skill_synthesis_threshold', 'integer', '4');

    await waitFor(
      () =>
        expect(updateAgent).toHaveBeenCalledWith(
          'my-bot',
          {
            advanced_kv: [
              { section: 'evolution', key: 'skill_synthesis_threshold', value: 4, type: 'integer' },
            ],
          },
        ),
      { timeout: 3000 },
    );
  });

  it('flags a row in the [prompt] section as not editable here', async () => {
    const user = userEvent.setup();
    renderAt('/agents/my-bot/edit?tab=advanced');
    await screen.findByText(en['agents.v168.kv.title']);
    await addRow(user, 'cli_bare_mode', 'boolean', 'true');
    const sections = screen.getAllByRole('combobox', { name: 'Section' });
    await user.clear(sections[sections.length - 1]);
    await user.type(sections[sections.length - 1], 'prompt');
    expect(screen.getByText(en['agents.v168.kv.error.section'])).toBeInTheDocument();
  });

  it('shows the server parse error inline when the save is rejected', async () => {
    const user = userEvent.setup();
    updateAgent.mockRejectedValue(new Error('agent.toml does not parse: invalid type at line 12'));
    renderAt('/agents/my-bot/edit?tab=advanced');

    await screen.findByText(en['agents.v168.kv.title']);
    await addRow(user, 'skill_synthesis_enabled', 'boolean', 'false');

    expect(
      await screen.findByText(/The server rejected this save: agent\.toml does not parse: invalid type at line 12/, {}, { timeout: 3000 }),
    ).toBeInTheDocument();
  });

  it('flags a value that does not match its type', async () => {
    const user = userEvent.setup();
    renderAt('/agents/my-bot/edit?tab=advanced');
    await screen.findByText(en['agents.v168.kv.title']);
    await addRow(user, 'skill_synthesis_threshold', 'integer', 'four');
    expect(screen.getByText(en['agents.v168.kv.error.value'])).toBeInTheDocument();
  });
});

describe('admin-only fields', () => {
  it.each([false, true])('prevents an owner from enabling unlimited skill content (server paths: %s)', async (serverPaths) => {
    const user = userEvent.setup();
    setRole('employee');
    mockWsClient.call.mockResolvedValue({
      ...FULL,
      ...(serverPaths ? {
        admin_only_fields: authorityFields.fields.filter((f) => f.kind === 'change').flatMap((f) => f.form_paths),
      } : {}),
    });
    renderAt('/agents/my-bot/edit?tab=skills');
    const unlimited = await screen.findByRole('switch', { name: en['agents.adv.skillBudgetUnlimited'] });
    expect(unlimited).toHaveAttribute('data-disabled');
    expect(screen.getByText(en['agents.adv.skillBudgetUnlimited.ownerHint'])).toBeInTheDocument();
    expect(screen.getByRole('spinbutton', { name: en['agents.adv.skillTokenBudget'] })).not.toBeDisabled();
    await user.click(unlimited);
    expect(unlimited).not.toBeChecked();
    expect(updateAgent).not.toHaveBeenCalled();
  });

  it.each([false, true])('lets an owner turn unlimited skill content off (server paths: %s)', async (serverPaths) => {
    const user = userEvent.setup();
    setRole('employee');
    mockWsClient.call.mockResolvedValue({
      ...FULL,
      evolution: { skill_budget_unlimited: true },
      ...(serverPaths ? {
        admin_only_fields: authorityFields.fields.filter((f) => f.kind === 'change').flatMap((f) => f.form_paths),
      } : {}),
    });
    renderAt('/agents/my-bot/edit?tab=skills');
    const unlimited = await screen.findByRole('switch', { name: en['agents.adv.skillBudgetUnlimited'] });
    expect(unlimited).toBeChecked();
    expect(unlimited).not.toHaveAttribute('data-disabled');
    expect(screen.getByText(en['agents.adv.skillBudgetUnlimited.ownerHint'])).toBeInTheDocument();
    await user.click(unlimited);
    expect(unlimited).not.toBeChecked();
    expect(unlimited).toHaveAttribute('data-disabled');
    await waitFor(() => expect(updateAgent).toHaveBeenCalledWith('my-bot', { skill_budget_unlimited: false }), { timeout: 3000 });
  });

  it('lets an admin enable unlimited skill content and save it', async () => {
    const user = userEvent.setup();
    renderAt('/agents/my-bot/edit?tab=skills');
    const unlimited = await screen.findByRole('switch', { name: en['agents.adv.skillBudgetUnlimited'] });
    expect(unlimited).not.toHaveAttribute('data-disabled');
    expect(screen.queryByText(en['agents.adv.skillBudgetUnlimited.ownerHint'])).not.toBeInTheDocument();
    await user.click(unlimited);
    await waitFor(() => expect(updateAgent).toHaveBeenCalledWith('my-bot', { skill_budget_unlimited: true }), { timeout: 3000 });
  });

  it('disables org, capability and sandbox controls for a non-admin and never sends them', async () => {
    const user = userEvent.setup();
    setRole('manager');
    renderAt('/agents/my-bot/edit');

    expect(await screen.findByRole('combobox', { name: 'Reports To' })).toBeDisabled();
    expect(screen.getByText(en['agents.v168.adminOnly.hint'])).toBeInTheDocument();

    await renameTo(user, 'Renamed');
    await waitFor(() => expect(updateAgent).toHaveBeenCalled(), { timeout: 3000 });
    expect(lastPayload()).toEqual({ display_name: 'Renamed' });
  });

  it('disables capability switches in the tools tab for a non-admin', async () => {
    const user = userEvent.setup();
    setRole('employee');
    renderAt('/agents/my-bot/edit?tab=tools');

    const git = await screen.findByRole('switch', { name: 'Allow Git/GPG credentials' });
    // Base UI switches are spans: disabled shows as data-disabled/aria-disabled.
    expect(git).toHaveAttribute('data-disabled');
    await user.click(git);
    expect(screen.queryByText('Confirm high-risk setting')).not.toBeInTheDocument();
    // The non-capability fork switch stays editable.
    expect(screen.getByRole('switch', { name: 'Allow parallel branches' })).not.toHaveAttribute('data-disabled');
  });

  it('disables the permission switches, guardrails and engine for a non-admin', async () => {
    setRole('manager');
    const { unmount } = renderAt('/agents/my-bot/edit?tab=tools');
    expect(await screen.findByRole('switch', { name: en['agents.edit.canSendCrossAgent'] })).toHaveAttribute('data-disabled');
    expect(screen.getByRole('switch', { name: en['agents.edit.canScheduleTasks'] })).toHaveAttribute('data-disabled');
    expect(screen.getByRole('switch', { name: en['agents.v168.guardrails.enabled'] })).toHaveAttribute('data-disabled');
    unmount();
    renderAt('/agents/my-bot/edit?tab=brain');
    expect(await screen.findByRole('combobox', { name: en['agents.runtime.provider'] })).toBeDisabled();
  });

  it('keeps the controls enabled for an admin', async () => {
    renderAt('/agents/my-bot/edit');
    expect(await screen.findByRole('combobox', { name: 'Reports To' })).not.toBeDisabled();
    expect(screen.queryByText(en['agents.v168.adminOnly.hint'])).not.toBeInTheDocument();
  });
});

describe('removed dead controls and enforced permissions', () => {
  it('no longer shows sticker, stagnation, container extras or skill scan/auto-activate controls', async () => {
    const { unmount } = renderAt('/agents/my-bot/edit?tab=advanced');
    await screen.findByText(en['agents.v168.kv.title']);
    expect(screen.queryByText(en['agents.edit.sticker'])).not.toBeInTheDocument();
    unmount();

    const r2 = renderAt('/agents/my-bot/edit?tab=skills');
    expect(await screen.findByText(en['agents.v168.skillScanAlways'])).toBeInTheDocument();
    expect(screen.queryByRole('switch', { name: en['agents.edit.skillSecurityScan'] })).not.toBeInTheDocument();
    expect(screen.queryByRole('switch', { name: en['agents.edit.skillAutoActivate'] })).not.toBeInTheDocument();
    expect(screen.getByText(en['agents.v168.perm.canModifySkills.help'])).toBeInTheDocument();
    r2.unmount();

    const r3 = renderAt('/agents/my-bot/edit?tab=brain');
    await screen.findByRole('switch', { name: 'Sandbox Isolation' });
    expect(screen.queryByRole('switch', { name: en['agents.edit.readonlyProject'] })).not.toBeInTheDocument();
    expect(screen.queryByText(en['agents.container.cmd'])).not.toBeInTheDocument();
    r3.unmount();

    renderAt('/agents/my-bot/edit?tab=automation');
    await screen.findByRole('switch', { name: 'Turn on night-time tidy-up' });
    expect(screen.queryByText(en['agents.adv.stagnation'])).not.toBeInTheDocument();
    expect(screen.queryByText(en['agents.adv.tokenBudgetPerCheck'])).not.toBeInTheDocument();
  });

  it('prefills the permission toggles from inspect and explains what each blocks', async () => {
    mockWsClient.call.mockResolvedValue({
      ...FULL,
      permissions: { can_send_cross_agent: false, can_schedule_tasks: true, permissions_enforced_since: '2026-10-03' },
      effective_permissions: {
        can_create_agents: false, can_send_cross_agent: false,
        can_schedule_tasks: true, can_modify_own_skills: false, error: null,
      },
    });
    renderAt('/agents/my-bot/edit?tab=tools');
    const cross = await screen.findByRole('switch', { name: en['agents.edit.canSendCrossAgent'] });
    await waitFor(() => expect(cross).not.toBeChecked());
    expect(screen.getByRole('switch', { name: en['agents.edit.canScheduleTasks'] })).toBeChecked();
    expect(screen.getByText(en['agents.v168.perm.canScheduleTasks.help'])).toBeInTheDocument();
    expect(screen.getByText(en['agents.v168.perm.canCreateAgents.help'])).toBeInTheDocument();
  });

  // An older gateway without `effective_permissions`: the gated switches show
  // OFF even where the stored file says ON (never a stored or guessed ON).
  it('shows the gated switches OFF when inspect carries no effective_permissions', async () => {
    mockWsClient.call.mockResolvedValue({
      ...FULL,
      permissions: { can_send_cross_agent: true, can_schedule_tasks: true },
    });
    renderAt('/agents/my-bot/edit?tab=tools');
    for (const id of ['agents.edit.canSendCrossAgent', 'agents.edit.canScheduleTasks'] as const) {
      const sw = await screen.findByRole('switch', { name: en[id] });
      await waitFor(() => expect(sw).not.toBeChecked());
    }
  });

  // RM-137: the switches show what the gateway applies (`effective_permissions`),
  // not a UI default — a non-main employee with no `can_create_agents` key is OFF.
  it('shows the effective permission values and an untouched save sends none of them', async () => {
    const user = userEvent.setup();
    mockWsClient.call.mockResolvedValue({
      ...FULL,
      permissions: {},
      effective_permissions: {
        can_create_agents: false, can_send_cross_agent: true,
        can_schedule_tasks: true, can_modify_own_skills: true, error: null,
      },
    });
    renderAt('/agents/my-bot/edit?tab=tools');
    for (const id of ['agents.edit.canSendCrossAgent', 'agents.edit.canScheduleTasks'] as const) {
      const sw = await screen.findByRole('switch', { name: en[id] });
      await waitFor(() => expect(sw).toBeChecked());
    }
    const create = await screen.findByRole('switch', { name: en['agents.edit.canCreateAgents'] });
    await waitFor(() => expect(create).not.toBeChecked());
    await user.click(screen.getByRole('switch', { name: 'Allow parallel branches' }));
    await waitFor(() => expect(updateAgent).toHaveBeenCalled(), { timeout: 3000 });
    expect(lastPayload()).toEqual({ fork: { enabled: false } });
  });

  it('shows a permission neither the gateway nor the file states as OFF and never sends it', async () => {
    const user = userEvent.setup();
    mockWsClient.call.mockResolvedValue({ ...FULL, permissions: {} });
    renderAt('/agents/my-bot/edit?tab=tools');
    for (const id of ['agents.edit.canSendCrossAgent', 'agents.edit.canScheduleTasks', 'agents.edit.canCreateAgents'] as const) {
      const sw = await screen.findByRole('switch', { name: en[id] });
      await waitFor(() => expect(sw).not.toBeChecked());
    }
    await user.click(screen.getByRole('switch', { name: 'Allow parallel branches' }));
    await waitFor(() => expect(updateAgent).toHaveBeenCalled(), { timeout: 3000 });
    const payload = lastPayload() as Record<string, unknown>;
    expect(payload).toEqual({ fork: { enabled: false } });
    for (const key of ['can_create_agents', 'can_send_cross_agent', 'can_schedule_tasks', 'can_modify_own_skills']) {
      expect(payload).not.toHaveProperty(key);
    }
  });
});

describe('boundaries (contract) review', () => {
  const contractCalls = () =>
    mockWsClient.call.mock.calls.filter(([m]) => m === 'contract.update') as Array<[string, Record<string, unknown>]>;

  function mockContract(update: (params: Record<string, unknown>) => unknown) {
    mockWsClient.call.mockImplementation(async (method: string, params: Record<string, unknown>) => {
      if (method === 'contract.get') {
        return { agent_id: 'my-bot', must_not: [], must_always: [], max_tool_calls_per_turn: 0, hash: 'h1' };
      }
      if (method === 'contract.update') return update(params);
      return { ...FULL };
    });
  }

  const held = {
    status: 'needs_confirmation',
    file: 'contract',
    agent_id: 'my-bot',
    review: {
      analysis_id: 'an-7',
      verdict: 'warn',
      basis: 'rules+ai',
      summary: '',
      reasons: [{ category: 'loosened_redline', severity: 'medium', message: 'x', evidence: '' }],
      can_confirm: true,
      can_request_approval: true,
    },
  };

  it('opens the review dialog on needs_confirmation and confirms with the analysis id', async () => {
    // Control the autosave clock instead of spending the test timeout on sleeps.
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTimeAsync });
      mockContract((p) => (p.action === 'confirm'
        ? { status: 'applied', file: 'contract', agent_id: 'my-bot', hash: 'h2' }
        : held));
      renderAt('/agents/my-bot/edit?tab=tools');

      const box = await screen.findByRole('textbox', { name: en['agents.contract.mustNot'] });
      await user.type(box, 'share prices');
      await act(() => vi.advanceTimersByTimeAsync(1000));
      const dialog = await screen.findByRole('dialog', {}, { timeout: 3000 });
      expect(dialog).toHaveAccessibleName(en['agentFiles.review.title.needsConfirmation']);
      expect(contractCalls()).toHaveLength(1);
      expect(contractCalls()[0][1]).toEqual({
        agent_id: 'my-bot',
        must_not: ['share prices'],
        must_always: [],
        max_tool_calls_per_turn: 0,
        base_hash: 'h1',
      });

      await user.type(screen.getByLabelText(en['agentFiles.review.reasonLabel']), 'the shop wants it');
      await user.click(screen.getByRole('button', { name: en['agentFiles.review.confirm'] }));

      await waitFor(() => expect(contractCalls()).toHaveLength(2));
      expect(contractCalls()[1][1]).toEqual({
        agent_id: 'my-bot',
        must_not: ['share prices'],
        must_always: [],
        max_tool_calls_per_turn: 0,
        action: 'confirm',
        analysis_id: 'an-7',
        reason: 'the shop wants it',
        base_hash: 'h1',
      });
      await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
      // The held answer is not re-sent by the autosave.
      await act(() => vi.advanceTimersByTimeAsync(1300));
      expect(contractCalls()).toHaveLength(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it('sends a non-admin owner\'s request to an admin', async () => {
    const user = userEvent.setup();
    setRole('employee');
    useAuthStore.setState({
      bindings: [{ user_id: 'u1', agent_name: 'my-bot', access_level: 'owner', bound_at: '2026-10-01' }],
    } as never);
    mockContract((p) => (p.action === 'request_approval'
      ? { status: 'pending_approval', file: 'contract', agent_id: 'my-bot', approval_id: 'apr-12345678-x' }
      : { ...held, status: 'blocked', review: { ...held.review, verdict: 'block', can_confirm: false } }));
    renderAt('/agents/my-bot/edit?tab=tools');

    const box = await screen.findByRole('textbox', { name: en['agents.contract.mustNot'] });
    await user.type(box, 'nothing');
    await screen.findByRole('dialog', {}, { timeout: 3000 });
    expect(screen.queryByRole('button', { name: en['agentFiles.review.confirm'] })).not.toBeInTheDocument();
    await user.type(screen.getByLabelText(en['agentFiles.review.reasonLabel']), 'please review');
    await user.click(screen.getByRole('button', { name: en['agentFiles.review.requestApproval'] }));

    await waitFor(() => expect(contractCalls()).toHaveLength(2));
    expect(contractCalls()[1][1]).toMatchObject({ action: 'request_approval', analysis_id: 'an-7', reason: 'please review' });
    expect(await screen.findByRole('dialog')).toHaveAccessibleName(en['agentFiles.review.title.pending']);
    useAuthStore.setState({ bindings: [] } as never);
  });

  it('reloads the boundaries after a conflict', async () => {
    const user = userEvent.setup();
    mockContract(() => ({ status: 'conflict', file: 'contract', agent_id: 'my-bot', current_hash: 'h9' }));
    renderAt('/agents/my-bot/edit?tab=tools');
    const box = await screen.findByRole('textbox', { name: en['agents.contract.mustNot'] });
    await user.type(box, 'mine');
    await screen.findByRole('dialog', {}, { timeout: 3000 });
    const getsBefore = mockWsClient.call.mock.calls.filter(([m]) => m === 'contract.get').length;
    await user.click(screen.getByRole('button', { name: en['agentFiles.review.reload'] }));
    await waitFor(() =>
      expect(mockWsClient.call.mock.calls.filter(([m]) => m === 'contract.get').length).toBe(getsBefore + 1),
    );
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    expect(screen.getByRole('textbox', { name: en['agents.contract.mustNot'] })).toHaveValue('');
  });

  it('is read-only for someone who neither owns the employee nor is an admin', async () => {
    setRole('employee');
    useAuthStore.setState({
      bindings: [{ user_id: 'u1', agent_name: 'my-bot', access_level: 'viewer', bound_at: '2026-10-01' }],
    } as never);
    mockContract(() => held);
    renderAt('/agents/my-bot/edit?tab=tools');
    const box = await screen.findByRole('textbox', { name: en['agents.contract.mustNot'] });
    expect(box).toBeDisabled();
    expect(screen.getByText(en['agents.contract.readOnly'])).toBeInTheDocument();
    useAuthStore.setState({ bindings: [] } as never);
  });
});

import { api } from '@/lib/api';

describe('RM-227 displayed runtime limits and external signals', () => {
  it.each([
    ['codex', ''], ['grok', ''], ['qwen', ''],
    ['claude', 'codex'], ['claude', 'grok'], ['claude', 'qwen'],
  ])('shows the tool-limit hint for provider %s and fallback %s', async (provider, fallback) => {
    mockWsClient.call.mockResolvedValue({ ...FULL, runtime: { provider, fallback } });
    renderAt('/agents/my-bot/edit?tab=brain');
    expect((await screen.findAllByText(en['agents.v168.genericCli.note'])).length).toBeGreaterThan(0);
  });

  it('does not show the coarse tool-limit hint for Claude alone', async () => {
    renderAt('/agents/my-bot/edit?tab=brain');
    await waitFor(() => expect(screen.getByRole('combobox', { name: 'Thinking effort (default)' })).toHaveTextContent('High'));
    expect(screen.queryByText(en['agents.v168.genericCli.note'])).not.toBeInTheDocument();
  });

  it.each([false, true])('shows external signals as %s from inspect, defaulting missing values off', async (enabled) => {
    const factors = {
      user_feedback: true, security_events: true, channel_metrics: true,
      business_context: true, peer_signals: true,
    };
    mockWsClient.call.mockResolvedValue({
      ...FULL, evolution: enabled ? { external_factors: factors } : {},
    });
    renderAt('/agents/my-bot/edit?tab=automation');
    await waitFor(() => expect(screen.getByRole('switch', { name: 'Turn on night-time tidy-up' })).toBeChecked());
    for (const id of [
      'agents.evo.userFeedback', 'agents.evo.securityEvents', 'agents.evo.channelMetrics',
      'agents.evo.businessContext', 'agents.evo.peerSignals',
    ] as const) {
      const toggle = await screen.findByRole('switch', { name: en[id] });
      await waitFor(() => expect(toggle).toHaveAttribute('aria-checked', String(enabled)));
    }
    expect(updateAgent).not.toHaveBeenCalled();
  });
});
