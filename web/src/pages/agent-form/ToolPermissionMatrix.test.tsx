import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { IntlProvider } from 'react-intl';
import en from '@/i18n/en.json';
import type { BuiltinToolEntry, ThirdPartyPermissionRow, ThirdPartyPermissionRows } from '@/lib/api';
import { ToolPermissionMatrix } from './ToolPermissionMatrix';
import { ActionRulesEditor } from './ActionRulesEditor';

vi.mock('@/lib/api', () => ({ api: { tools: { thirdPartyRows: vi.fn(), refreshThirdPartyTools: vi.fn() } } }));
import { api } from '@/lib/api';

vi.mock('@/components/shared/ToolCatalogPicker', () => ({ fetchCatalog: vi.fn() }));
import { fetchCatalog } from '@/components/shared/ToolCatalogPicker';

const mcp = (name: string, category: string): BuiltinToolEntry => ({
  name,
  qualified: `mcp__duduclaw__${name}`,
  description: `${name} description`,
  scope: '',
  category,
  kind: 'mcp',
});
const CATALOG = [
  mcp('read_file', 'office'),
  mcp('write_file', 'office'),
  mcp('send_message', 'channel'),
  { name: 'Bash', qualified: 'Bash', description: 'shell', scope: '', category: 'claude', kind: 'claude' },
];

type Props = Partial<React.ComponentProps<typeof ToolPermissionMatrix>>;

function renderMatrix(props: Props = {}) {
  const onApply = vi.fn();
  const view = (current: Props) => (
    <IntlProvider messages={en} locale="en" defaultLocale="en">
      <ToolPermissionMatrix
        agentName="Quote Bot"
        allowedTools={[]}
        deniedTools={[]}
        approvalRequiredTools={[]}
        isAdmin
        onApply={onApply}
        {...current}
      />
    </IntlProvider>
  );
  const utils = render(view(props));
  return { onApply, ...utils, updateProps: (next: Props) => utils.rerender(view({ ...props, ...next })) };
}

const isDisabled = (el: HTMLElement) =>
  el.hasAttribute('disabled') || el.getAttribute('aria-disabled') === 'true' || el.hasAttribute('data-disabled');

const policyGroup = (name: string) =>
  screen.getByRole('radiogroup', { name: `Permission policy for ${name}` });
const modeRadio = (name: string, mode: 'Allow' | 'Ask' | 'Block') =>
  within(policyGroup(name)).getByRole('radio', { name: mode });

beforeEach(() => {
  vi.mocked(fetchCatalog).mockResolvedValue(CATALOG);
  vi.mocked(api.tools.thirdPartyRows).mockResolvedValue({ rows: [], builtin_company_state: { google_workspace: true, github: true } });
  vi.clearAllMocks();
});

describe('ToolPermissionMatrix (3-state segmented control)', () => {
  it('shows the catalog by category with N/M can-use counts and 3-state radio values', async () => {
    renderMatrix({ allowedTools: ['mcp__duduclaw__*'], deniedTools: ['write_file'] });
    await screen.findByText('read_file');
    expect(screen.getByText('1/2 can use')).toBeInTheDocument();
    expect(screen.getByText('1/1 can use')).toBeInTheDocument();
    expect(modeRadio('read_file', 'Allow')).toHaveAttribute('aria-checked', 'true');
    expect(modeRadio('write_file', 'Block')).toHaveAttribute('aria-checked', 'true');
    // Native tool is not covered by the MCP wildcard allowlist.
    expect(modeRadio('Bash', 'Block')).toHaveAttribute('aria-checked', 'true');
    expect(screen.getByText('read_file description')).toBeInTheDocument();
  });

  it('supports lossless 3-state round-trip transitions and keyboard arrow navigation', async () => {
    const user = userEvent.setup();
    renderMatrix();
    await screen.findByText('read_file');

    const allow = modeRadio('read_file', 'Allow');
    const ask = modeRadio('read_file', 'Ask');
    const block = modeRadio('read_file', 'Block');

    expect(allow).toHaveAttribute('aria-checked', 'true');
    expect(allow).toHaveAttribute('tabindex', '0');
    expect(ask).toHaveAttribute('tabindex', '-1');

    // Keyboard navigation: Allow -> Ask -> Block -> Allow
    allow.focus();
    await user.keyboard('{ArrowRight}');
    expect(ask).toHaveFocus();
    expect(ask).toHaveAttribute('aria-checked', 'true');
    expect(screen.getByText('1 unsaved changes')).toBeInTheDocument();

    await user.keyboard('{ArrowRight}');
    expect(block).toHaveFocus();
    expect(block).toHaveAttribute('aria-checked', 'true');

    await user.keyboard('{Home}');
    expect(allow).toHaveFocus();
    expect(allow).toHaveAttribute('aria-checked', 'true');
    // Returning to baseline clears the unsaved draft cleanly.
    expect(screen.queryByText(/unsaved changes/)).not.toBeInTheDocument();

    await user.keyboard('{End}');
    expect(block).toHaveFocus();
    expect(block).toHaveAttribute('aria-checked', 'true');

    await user.keyboard('{ArrowLeft}');
    expect(ask).toHaveFocus();
    expect(ask).toHaveAttribute('aria-checked', 'true');
  });

  it('Allow -> Ask -> Block via keyboard never pollutes approval_required_tools (P1-1)', async () => {
    const user = userEvent.setup();
    const { onApply } = renderMatrix({ allowedTools: ['mcp__duduclaw__*'] });
    await screen.findByText('write_file');

    const allow = modeRadio('write_file', 'Allow');
    allow.focus();
    await user.keyboard('{ArrowRight}');
    expect(modeRadio('write_file', 'Ask')).toHaveAttribute('aria-checked', 'true');
    await user.keyboard('{ArrowRight}');
    expect(modeRadio('write_file', 'Block')).toHaveAttribute('aria-checked', 'true');

    await user.click(screen.getByRole('button', { name: 'Save' }));
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByText('Needs approval 0')).toBeInTheDocument();
    await user.click(within(dialog).getByRole('button', { name: 'Confirm and save' }));
    expect(onApply).toHaveBeenCalledTimes(1);
    expect(onApply).toHaveBeenCalledWith({
      denied_tools: ['mcp__duduclaw__write_file'],
    });
  });

  it('Ask -> Allow -> Block preserves existing approval_required_tools to prevent fail-open on re-enable (P1-1)', async () => {
    const user = userEvent.setup();
    const { onApply } = renderMatrix({ approvalRequiredTools: ['write_file'] });
    await screen.findByText('write_file');

    expect(modeRadio('write_file', 'Ask')).toHaveAttribute('aria-checked', 'true');
    await user.click(modeRadio('write_file', 'Allow'));
    await user.click(modeRadio('write_file', 'Block'));

    await user.click(screen.getByRole('button', { name: 'Save' }));
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByText('Needs approval 0')).toBeInTheDocument();
    await user.click(within(dialog).getByRole('button', { name: 'Confirm and save' }));
    expect(onApply).toHaveBeenCalledTimes(1);
    // Must only write denied_tools; existing approval_required_tools stays intact.
    expect(onApply).toHaveBeenCalledWith({
      denied_tools: ['mcp__duduclaw__write_file'],
    });
  });

  it('Block -> Ask -> Block returns cleanly to zero unsaved changes with no ghost dirty state (P1-1)', async () => {
    const user = userEvent.setup();
    renderMatrix({ deniedTools: ['write_file'] });
    await screen.findByText('write_file');

    expect(modeRadio('write_file', 'Block')).toHaveAttribute('aria-checked', 'true');
    await user.click(modeRadio('write_file', 'Ask'));
    expect(screen.getByText('1 unsaved changes')).toBeInTheDocument();
    expect(screen.getAllByText('Changed')).toHaveLength(1);

    await user.click(modeRadio('write_file', 'Block'));
    expect(screen.queryByText(/unsaved changes/)).not.toBeInTheDocument();
    expect(screen.queryByText('Changed')).not.toBeInTheDocument();
  });

  it('shows honest Bash speed-bump boundary warning only when Bash is active without sandbox', async () => {
    const user = userEvent.setup();
    const { updateProps } = renderMatrix({ allowedTools: ['mcp__duduclaw__*'], sandboxEnabled: false });
    await screen.findByText('Bash');
    // Bash is blocked initially (not in MCP wildcard allowlist) -> no warning.
    expect(screen.queryByTestId('bash-boundary-warning')).not.toBeInTheDocument();

    // Enabling Bash without sandbox surfaces the honest boundary warning.
    await user.click(modeRadio('Bash', 'Allow'));
    expect(screen.getByTestId('bash-boundary-warning')).toHaveTextContent(en['agents.perm.matrix.bashBoundary.body']);

    // Still shown when Bash is set to Ask without sandbox.
    await user.click(modeRadio('Bash', 'Ask'));
    expect(screen.getByTestId('bash-boundary-warning')).toBeInTheDocument();

    // Hidden when task sandbox is enabled.
    updateProps({ allowedTools: ['mcp__duduclaw__*'], sandboxEnabled: true });
    expect(screen.queryByTestId('bash-boundary-warning')).not.toBeInTheDocument();
  });

  it('marks a changed row, confirms with counts and a per-tool diff, then applies only the changed lists', async () => {
    const user = userEvent.setup();
    const { onApply } = renderMatrix({ allowedTools: ['mcp__duduclaw__*'], deniedTools: ['read_file'] });
    await screen.findByText('write_file');

    await user.click(modeRadio('write_file', 'Block'));
    await user.click(modeRadio('read_file', 'Allow'));
    await user.click(modeRadio('send_message', 'Ask'));
    expect(screen.getByText('3 unsaved changes')).toBeInTheDocument();
    expect(screen.getAllByText('Changed')).toHaveLength(3);

    await user.click(screen.getByRole('button', { name: 'Save' }));
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByText('Newly allowed 1')).toBeInTheDocument();
    expect(within(dialog).getByText('No longer allowed 1')).toBeInTheDocument();
    expect(within(dialog).getByText('Needs approval 1')).toBeInTheDocument();
    expect(within(dialog).getByText(/Cannot use → Can use$/)).toBeInTheDocument();
    expect(within(dialog).getByText(/Can use → Cannot use$/)).toBeInTheDocument();
    expect(within(dialog).getByText(/Can use → Can use, but approval is needed each time/)).toBeInTheDocument();
    expect(onApply).not.toHaveBeenCalled();

    await user.click(within(dialog).getByRole('button', { name: 'Confirm and save' }));
    expect(onApply).toHaveBeenCalledTimes(1);
    expect(onApply).toHaveBeenCalledWith({
      denied_tools: ['mcp__duduclaw__write_file'],
      approval_required_tools: ['send_message'],
    });
    expect(screen.queryByText('3 unsaved changes')).not.toBeInTheDocument();
  });

  it('"Back to editing" and "Discard changes" send nothing', async () => {
    const user = userEvent.setup();
    const { onApply } = renderMatrix();
    await screen.findByText('read_file');
    await user.click(modeRadio('read_file', 'Block'));
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await user.click(await screen.findByRole('button', { name: 'Back to editing' }));
    await user.click(screen.getByRole('button', { name: 'Discard changes' }));
    expect(screen.queryByText(/unsaved changes/)).not.toBeInTheDocument();
    expect(modeRadio('read_file', 'Allow')).toHaveAttribute('aria-checked', 'true');
    expect(onApply).not.toHaveBeenCalled();
  });

  it('group select-all toggles every row of the group', async () => {
    const user = userEvent.setup();
    const { onApply } = renderMatrix();
    await screen.findByText('read_file');
    await user.click(screen.getByRole('checkbox', { name: 'Select all “Documents” as can use' }));
    expect(modeRadio('read_file', 'Block')).toHaveAttribute('aria-checked', 'true');
    expect(modeRadio('write_file', 'Block')).toHaveAttribute('aria-checked', 'true');
    expect(screen.getByText('0/2 can use')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await user.click(await screen.findByRole('button', { name: 'Confirm and save' }));
    expect(onApply).toHaveBeenCalledWith({
      denied_tools: ['mcp__duduclaw__read_file', 'mcp__duduclaw__write_file'],
    });
  });

  it('search narrows the rows', async () => {
    const user = userEvent.setup();
    renderMatrix();
    await screen.findByText('read_file');
    await user.type(screen.getByRole('textbox', { name: 'Search tools' }), 'send');
    expect(screen.queryByText('read_file')).not.toBeInTheDocument();
    expect(screen.getByText('send_message')).toBeInTheDocument();
  });

  it('locks a tool covered by a wildcard deny (never expands the wildcard)', async () => {
    renderMatrix({ deniedTools: ['mcp__duduclaw__*'] });
    await screen.findByText('read_file');
    expect(modeRadio('read_file', 'Block')).toHaveAttribute('aria-checked', 'true');
    expect(isDisabled(modeRadio('read_file', 'Allow'))).toBe(true);
    expect(isDisabled(modeRadio('read_file', 'Ask'))).toBe(true);
    expect(modeRadio('read_file', 'Allow')).toHaveAttribute('title', en['agents.perm.matrix.allowLocked']);
  });

  it('locks Allow when an approval wildcard covers the tool, while still permitting Block', async () => {
    renderMatrix({ approvalRequiredTools: ['read_*'] });
    await screen.findByText('read_file');
    expect(modeRadio('read_file', 'Ask')).toHaveAttribute('aria-checked', 'true');
    expect(isDisabled(modeRadio('read_file', 'Allow'))).toBe(true);
    expect(isDisabled(modeRadio('read_file', 'Block'))).toBe(false);
    expect(modeRadio('read_file', 'Allow')).toHaveAttribute('title', en['agents.perm.matrix.approvalLocked']);
  });

  it('non-admin: read-only table, lock note, no select-all, no save bar', async () => {
    renderMatrix({ isAdmin: false, deniedTools: ['write_file'], approvalRequiredTools: ['send_message'] });
    await screen.findByText('read_file');
    expect(screen.getByText(/Only an administrator can change tool permissions/)).toBeInTheDocument();
    for (const radio of screen.getAllByRole('radio')) expect(isDisabled(radio)).toBe(true);
    expect(screen.queryByRole('checkbox', { name: /Select all/ })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Save' })).not.toBeInTheDocument();
    expect(modeRadio('write_file', 'Block')).toHaveAttribute('aria-checked', 'true');
    expect(modeRadio('send_message', 'Ask')).toHaveAttribute('aria-checked', 'true');
  });

  it('shows a retryable error when the catalog cannot be read', async () => {
    const user = userEvent.setup();
    vi.mocked(fetchCatalog).mockRejectedValueOnce(new Error('down'));
    renderMatrix();
    expect(await screen.findByText('Can’t load the tool list right now')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Retry' }));
    expect(await screen.findByText('read_file')).toBeInTheDocument();
  });
});

const thirdRow = (overrides: Partial<ThirdPartyPermissionRow> = {}): ThirdPartyPermissionRow => ({
  server: 'crm', tool: 'put', description: 'Update CRM', effect: 'modify', verdict: 'ask',
  reason: 'default_ask', editable_use: true, editable_ask: true, default_policy: 'ask_all',
  upstream_read_only_claim: false, seen_at: null, seen_by: 'company', placeholder: false,
  ...overrides,
});
function thirdRows(rows: ThirdPartyPermissionRow[], enabled = true) {
  vi.mocked(api.tools.thirdPartyRows).mockResolvedValue({ rows,
    builtin_company_state: { google_workspace: enabled, github: enabled } });
}

describe('third-party permission groups', () => {
  it.each([undefined, null, {}, { rows: undefined }, { rows: null }, { rows: {} },
    { rows: [null] }, { rows: [{ server: 'crm' }] },
  ])('keeps built-in permissions usable for an incomplete rows response: %j', async (response) => {
    vi.mocked(api.tools.thirdPartyRows).mockResolvedValueOnce(response as ThirdPartyPermissionRows);
    const user = userEvent.setup();
    const { onApply } = renderMatrix({ agentId: 'bot' });
    expect(await screen.findByText(en['agents.perm.third.error'])).toBeInTheDocument();
    expect(modeRadio('read_file', 'Allow')).toHaveAttribute('aria-checked', 'true');
    expect(screen.queryByRole('region', { name: /Third-party tools/ })).not.toBeInTheDocument();
    await user.click(modeRadio('read_file', 'Block'));
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await user.click(await screen.findByRole('button', { name: 'Confirm and save' }));
    expect(onApply).toHaveBeenCalledWith({ denied_tools: ['mcp__duduclaw__read_file'] });
  });

  it('shows an empty state for an empty third-party list', async () => {
    renderMatrix({ agentId: 'bot' });
    expect(await screen.findByText(en['agents.perm.matrix.empty'])).toBeInTheDocument();
    expect(modeRadio('read_file', 'Allow')).toHaveAttribute('aria-checked', 'true');
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('surfaces default ask-each-time badge and read-only note for newly installed third-party tools', async () => {
    thirdRows([thirdRow({ tool: 'list', effect: 'read', upstream_read_only_claim: true, default_policy: 'ask_all' })]);
    renderMatrix({ agentId: 'bot' });
    await screen.findByRole('region', { name: 'Third-party tools · crm' });
    expect(screen.getByTestId('third-party-default-ask-badge')).toHaveTextContent(en['agents.perm.third.defaultAskBadge']);
    expect(screen.getByText(en['agents.perm.third.readOnlyStillAsks'])).toBeInTheDocument();
    expect(modeRadio('crm.list', 'Ask')).toHaveAttribute('aria-checked', 'true');
  });

  it('defaults missing policy to approval and missing company flags to locked', async () => {
    vi.mocked(fetchCatalog).mockResolvedValue([...CATALOG, mcp('gmail_search', 'google'), mcp('github_issue', 'github')]);
    vi.mocked(api.tools.thirdPartyRows).mockResolvedValueOnce({
      rows: [thirdRow({ default_policy: undefined })], builtin_company_state: { google_workspace: true },
    } as ThirdPartyPermissionRows);
    const user = userEvent.setup();
    renderMatrix({ agentId: 'bot' });
    await screen.findByRole('region', { name: 'Third-party tools · crm' });
    expect(modeRadio('crm.put', 'Ask')).toHaveAttribute('aria-checked', 'true');
    await user.type(screen.getByRole('textbox', { name: 'Search tools' }), 'github');
    expect(modeRadio('github_issue', 'Block')).toHaveAttribute('aria-checked', 'true');
    expect(isDisabled(modeRadio('github_issue', 'Allow'))).toBe(true);
    await user.clear(screen.getByRole('textbox', { name: 'Search tools' }));
    await user.type(screen.getByRole('textbox', { name: 'Search tools' }), 'gmail');
    expect(modeRadio('gmail_search', 'Allow')).toHaveAttribute('aria-checked', 'true');
    expect(isDisabled(modeRadio('gmail_search', 'Block'))).toBe(false);
  });

  it('clears stale third-party rows if refreshing returns undefined rows', async () => {
    thirdRows([thirdRow({ tool: null, effect: null, placeholder: true })]);
    const user = userEvent.setup();
    renderMatrix({ agentId: 'bot' });
    await screen.findByText('Tool list not fetched yet');
    vi.mocked(api.tools.thirdPartyRows).mockResolvedValueOnce({} as ThirdPartyPermissionRows);
    await user.click(screen.getByRole('button', { name: 'Fetch tool list' }));
    expect(await screen.findByText(en['agents.perm.third.error'])).toBeInTheDocument();
    expect(screen.queryByText('Tool list not fetched yet')).not.toBeInTheDocument();
    expect(modeRadio('read_file', 'Allow')).toHaveAttribute('aria-checked', 'true');
  });

  it('groups by server and writes exact rules through the model, preserving built-in lists', async () => {
    thirdRows([thirdRow(), thirdRow({ server: 'notes', tool: 'read', effect: 'read' })]);
    const user = userEvent.setup();
    const { onApply } = renderMatrix({ agentId: 'bot', actionRules: [] });
    await screen.findByRole('region', { name: 'Third-party tools · crm' });
    expect(screen.getByRole('region', { name: 'Third-party tools · notes' })).toBeInTheDocument();
    await user.click(modeRadio('crm.put', 'Allow'));
    expect(onApply).not.toHaveBeenCalled();
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await user.click(await screen.findByRole('button', { name: 'Confirm and save' }));
    expect(onApply).toHaveBeenCalledWith({ action_rules: [{ tool: 'mcp__crm__put', verdict: 'allow' }] });
  });

  it('reads back editability after saving and leaves the other tool on the same server blocked', async () => {
    const blocked = { verdict: 'block', reason: 'rule_tool_exact', editable_ask: false } as const;
    const otherRule = { tool: 'mcp__crm__get', verdict: 'block' } as const;
    thirdRows([thirdRow(blocked), thirdRow({ tool: 'get', ...blocked })]);
    const user = userEvent.setup();
    const { onApply, updateProps } = renderMatrix({ agentId: 'bot', actionRules: [
      { tool: 'mcp__crm__put', verdict: 'block' }, otherRule,
    ] });
    await screen.findByRole('region', { name: 'Third-party tools · crm' });
    // With editable_use=true and editable_ask=false, unblocking reaches Ask (default_ask) while Allow stays locked.
    expect(isDisabled(modeRadio('crm.put', 'Allow'))).toBe(true);
    expect(isDisabled(modeRadio('crm.put', 'Ask'))).toBe(false);

    await user.click(modeRadio('crm.put', 'Ask'));
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await user.click(await screen.findByRole('button', { name: 'Confirm and save' }));
    expect(onApply).toHaveBeenLastCalledWith({ action_rules: [otherRule] });
    expect(api.tools.thirdPartyRows).toHaveBeenCalledTimes(1);

    thirdRows([thirdRow(), thirdRow({ tool: 'get', ...blocked })]);
    updateProps({ actionRules: [otherRule], thirdPartyRefreshKey: 1 });
    await screen.findByRole('region', { name: 'Third-party tools · crm' });
    expect(api.tools.thirdPartyRows).toHaveBeenCalledTimes(2);
    expect(modeRadio('crm.put', 'Ask')).toHaveAttribute('aria-checked', 'true');
    expect(isDisabled(modeRadio('crm.put', 'Allow'))).toBe(false);
    expect(modeRadio('crm.get', 'Block')).toHaveAttribute('aria-checked', 'true');

    await user.click(modeRadio('crm.put', 'Allow'));
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await user.click(await screen.findByRole('button', { name: 'Confirm and save' }));
    expect(onApply).toHaveBeenLastCalledWith({ action_rules: [otherRule, { tool: 'mcp__crm__put', verdict: 'allow' }] });
  });

  it.each(['rule_effect', 'rule_tool_wildcard'] as const)('explains %s locks and never loosens a block', async (reason) => {
    thirdRows([thirdRow({ verdict: 'block', reason, editable_use: false, editable_ask: false })]);
    const rules = reason === 'rule_effect'
      ? [{ effect: 'modify' as const, verdict: 'block' as const }]
      : [{ tool: 'mcp__crm__*', verdict: 'block' as const }];
    renderMatrix({ agentId: 'bot', actionRules: rules });
    await screen.findByText(en[`agents.perm.third.${reason}`]);
    expect(modeRadio('crm.put', 'Block')).toHaveAttribute('aria-checked', 'true');
    expect(isDisabled(modeRadio('crm.put', 'Allow'))).toBe(true);
    expect(isDisabled(modeRadio('crm.put', 'Ask'))).toBe(true);
    expect(screen.queryByRole('button', { name: 'Save' })).not.toBeInTheDocument();
  });

  it('shows a missing snapshot, fetches it, and supports blocking the whole server', async () => {
    thirdRows([thirdRow({ tool: null, effect: null, placeholder: true, verdict: 'block', reason: 'none', editable_use: false, editable_ask: false })]);
    const user = userEvent.setup();
    const { onApply } = renderMatrix({ agentId: 'bot' });
    await screen.findByText('Tool list not fetched yet');
    await user.click(screen.getByRole('button', { name: 'Block entire server' }));
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await user.click(await screen.findByRole('button', { name: 'Confirm and save' }));
    expect(onApply).toHaveBeenCalledWith({ action_rules: [{ tool: 'mcp__crm__*', verdict: 'block' }] });
    thirdRows([thirdRow()]);
    await user.click(screen.getByRole('button', { name: 'Fetch tool list' }));
    expect(api.tools.refreshThirdPartyTools).toHaveBeenCalledWith('bot', 'crm');
    await screen.findByText('put');
  });

  it('locks third-party and built-in company-disabled rows', async () => {
    thirdRows([thirdRow({ reason: 'company_disabled', verdict: 'block', editable_use: false, editable_ask: false })], false);
    vi.mocked(fetchCatalog).mockResolvedValue([mcp('gmail_search', 'google'), mcp('github_issue', 'github')]);
    renderMatrix({ agentId: 'bot' });
    await screen.findByRole('region', { name: 'Third-party tools · crm' });
    expect(screen.getAllByText('Not enabled by company').length).toBeGreaterThan(0);
    for (const name of ['crm.put', 'gmail_search', 'github_issue']) {
      expect(modeRadio(name, 'Block')).toHaveAttribute('aria-checked', 'true');
      expect(isDisabled(modeRadio(name, 'Allow'))).toBe(true);
      expect(isDisabled(modeRadio(name, 'Ask'))).toBe(true);
    }
    expect(screen.getByRole('link', { name: 'Go to company tools' })).toHaveAttribute('href', '/manage/tools');
  });

  it('does not request or disclose third-party rows to non-admins', async () => {
    thirdRows([thirdRow()]);
    renderMatrix({ agentId: 'bot', isAdmin: false });
    await screen.findByText('read_file');
    expect(api.tools.thirdPartyRows).not.toHaveBeenCalled();
    expect(screen.queryByRole('region', { name: /Third-party tools/ })).not.toBeInTheDocument();
    expect(screen.getByText('Only administrators can view third-party tools')).toBeInTheDocument();
  });

  it('restores the original rules when a third-party draft is toggled back', async () => {
    thirdRows([thirdRow()]);
    const user = userEvent.setup();
    renderMatrix({ agentId: 'bot' });
    await screen.findByRole('region', { name: 'Third-party tools · crm' });
    await user.click(modeRadio('crm.put', 'Allow'));
    expect(screen.getByText('1 unsaved changes')).toBeInTheDocument();
    await user.click(modeRadio('crm.put', 'Ask'));
    expect(screen.queryByRole('button', { name: 'Save' })).not.toBeInTheDocument();
  });

  it('reports RPC failure with a retry instead of allowing edits', async () => {
    vi.mocked(api.tools.thirdPartyRows).mockRejectedValueOnce(new Error('unavailable'));
    const user = userEvent.setup();
    renderMatrix({ agentId: 'bot' });
    await screen.findByText(en['agents.perm.third.error']);
    await user.click(screen.getByRole('button', { name: 'Retry' }));
    expect(api.tools.thirdPartyRows).toHaveBeenCalledTimes(2);
  });
});

it('marks only exact third-party overrides as managed by the permission table', () => {
  render(<IntlProvider messages={en} locale="en" defaultLocale="en">
    <ActionRulesEditor rules={[
      { tool: 'mcp__crm__put', verdict: 'block' },
      { tool: 'mcp__crm__*', verdict: 'ask' },
      { tool: 'mcp__duduclaw__read_file', verdict: 'ask' },
    ]} onChange={vi.fn()} />
  </IntlProvider>);
  expect(screen.getAllByText('Managed by permission table')).toHaveLength(1);
});
