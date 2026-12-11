import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { IntlProvider } from 'react-intl';
import { MemoryRouter } from 'react-router';
import en from '@/i18n/en.json';
import { mockWsClient } from '@/test/mocks';
import { useAuthStore } from '@/stores/auth-store';
import { useAgentsStore } from '@/stores/agents-store';
import { useSystemStore } from '@/stores/system-store';
import { navGroups, personalPrimaryItems } from '@/components/layout/nav-model';
import { SelfCreateSettingsPanel } from '@/components/self-create/SelfCreateSettingsPanel';
import { TemplatesPage } from './TemplatesPage';

const builtin = { id: 'builtin:assistant', name: 'Office assistant', description: 'Prepare quotations', kind: 'agent', source: 'builtin' };
const company = { id: 'company:123', name: 'Company assistant', description: 'Company workflow', kind: 'agent', source: 'company' };
const team = { id: 'team:office', name: 'Office team', description: 'A coordinated team', kind: 'team', source: 'builtin' };
const detail = {
  ...builtin, soul_md: 'Patient and precise', contract_toml: 'purpose = "Help customers"', skill_contents: { quotation: 'Quote only reviewed prices', research: 'Cite sources' }, skills: ['quotation', 'research'],
  allowed_tools: ['Read', 'Write'], denied_tools: ['Bash'], model: 'configured-model', runtime: 'configured-provider',
};
const fetchAgents = vi.fn().mockResolvedValue(undefined);

function renderPage() {
  return render(<IntlProvider locale="en" messages={en}><MemoryRouter><TemplatesPage /></MemoryRouter></IntlProvider>);
}

beforeEach(() => {
  vi.clearAllMocks();
  useAuthStore.setState({ user: { id: 'admin', role: 'admin' } } as never);
  useSystemStore.setState({ status: { edition_profile: 'enterprise' } } as never);
  useAgentsStore.setState({ agents: [{ name: 'existing', display_name: 'Existing assistant' }], fetchAgents } as never);
  mockWsClient.call.mockImplementation(async (method: string, params?: { id?: string; preview?: boolean }) => {
    switch (method) {
      case 'templates.self_create.get': return selfCreateSnapshot();
      case 'templates.self_create.preview': return selfCreatePreview();
      case 'templates.self_create.open': return { template_key: '123', revision: 4 };
      case 'templates.self_create.close': return { closed: true };
      case 'templates.self_create.set_settings': return { hash: 'saved-hash' };
      case 'accounts.list': return { accounts: [] };
      case 'license.status': return {};
      case 'templates.catalog': return { templates: [builtin, company, team] };
      case 'templates.get': return params?.id === company.id ? { ...detail, ...company, revision: 4 }
        : params?.id === team.id ? { ...detail, ...team, members: [{ ...detail, id: 'member-0', name: 'Office assistant', description: '' }] } : detail;
      case 'users.list': return { users: [{ id: 'user-1', display_name: 'Alice', status: 'active' }] };
      case 'departments.list': return { departments: [{ name: 'Sales' }] };
      case 'templates.apply': return { success: true, agents: ['new-assistant'] };
      case 'templates.copy': return params?.preview ? { preview: detail, review_digest: 'review-digest' } : { id: company.id };
      case 'templates.save': return { ...detail, ...company, revision: 5 };
      default: throw new Error(`Unexpected method ${method}`);
    }
  });
});

describe('TemplatesPage', () => {
  it('searches templates and shows reviewed detail without editable built-in fields', async () => {
    const user = userEvent.setup();
    renderPage();
    await screen.findByRole('button', { name: /Office assistant/ });
    await user.type(screen.getByRole('textbox', { name: 'Search templates' }), 'quotation');
    expect(screen.queryByRole('button', { name: /Company assistant/ })).not.toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: /Office assistant/ }));
    expect(await screen.findByText('Patient and precise')).toBeInTheDocument();
    expect(screen.getByText('configured-model')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Copy to edit' })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Edit company template' })).not.toBeInTheDocument();
  });

  it('collects identity and bindings, and only creates after review', async () => {
    const user = userEvent.setup();
    renderPage();
    await user.click(await screen.findByRole('button', { name: /Office assistant/ }));
    await user.click(await screen.findByRole('button', { name: 'Apply' }));
    const dialog = screen.getByRole('dialog');
    await user.type(within(dialog).getByLabelText(/^Identifier/), 'new-assistant');
    await user.type(within(dialog).getByLabelText('Display name'), 'New assistant');
    await user.click(await within(dialog).findByRole('checkbox', { name: 'Alice' }));
    await user.click(within(dialog).getByRole('button', { name: 'Next: review' }));
    expect(mockWsClient.call).not.toHaveBeenCalledWith('templates.apply', expect.anything());
    await user.click(within(dialog).getByRole('checkbox', { name: en['templates.reviewed'] }));
    await user.click(within(dialog).getByRole('button', { name: 'Create employees' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('templates.apply', {
      id: builtin.id, name: 'new-assistant', display_name: 'New assistant', department: '', bound_users: ['user-1'], reviewed: true,
    }));
    expect(await within(dialog).findByRole('link', { name: 'new-assistant' })).toHaveAttribute('href', '/agents/new-assistant');
  });


  it('applies the reviewed company revision', async () => {
    const user = userEvent.setup();
    renderPage();
    await user.click(await screen.findByRole('button', { name: /Company assistant/ }));
    await user.click(await screen.findByRole('button', { name: 'Apply' }));
    const dialog = screen.getByRole('dialog');
    await user.type(within(dialog).getByLabelText(/^Identifier/), 'new-assistant');
    await user.type(within(dialog).getByLabelText('Display name'), 'New assistant');
    await waitFor(() => expect(within(dialog).getByRole('button', { name: 'Next: review' })).toBeEnabled());
    await user.click(within(dialog).getByRole('button', { name: 'Next: review' }));
    await user.click(within(dialog).getByRole('checkbox', { name: en['templates.reviewed'] }));
    await user.click(within(dialog).getByRole('button', { name: 'Create employees' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('templates.apply', expect.objectContaining({ id: company.id, revision: 4 })));
  });

  it('keeps partial team results visible and does not offer a blind retry', async () => {
    const implementation = mockWsClient.call.getMockImplementation()!;
    mockWsClient.call.mockImplementation((method, params) => method === 'templates.apply'
      ? Promise.resolve({ success: false, agents: ['new-assistant'] }) : implementation(method, params));
    const user = userEvent.setup();
    renderPage();
    await user.click(await screen.findByRole('button', { name: /Office team/ }));
    await user.click(await screen.findByRole('button', { name: 'Apply' }));
    const dialog = screen.getByRole('dialog');
    await user.type(within(dialog).getByLabelText(/^Identifier/), 'new');
    await user.type(within(dialog).getByLabelText('Display name'), 'New team');
    await waitFor(() => expect(within(dialog).getByRole('button', { name: 'Next: review' })).toBeEnabled());
    await user.click(within(dialog).getByRole('button', { name: 'Next: review' }));
    await user.click(within(dialog).getByRole('checkbox', { name: en['templates.reviewed'] }));
    await user.click(within(dialog).getByRole('button', { name: 'Create employees' }));
    expect(await within(dialog).findByText(en['templates.partial'])).toBeInTheDocument();
    expect(within(dialog).queryByRole('button', { name: 'Create employees' })).not.toBeInTheDocument();
  });

  it.each(['rolled_back', 'cleanup_pending'] as const)('shows %s steps from templates.apply', async (status) => {
    const implementation = mockWsClient.call.getMockImplementation()!;
    mockWsClient.call.mockImplementation((method, params) => method === 'templates.apply'
      ? Promise.resolve({ success: false, agents: [], steps: [
        { agent: 'new-lead', status, error_code: status === 'cleanup_pending' ? 'cleanup_failed' : null },
        { agent: 'new-worker', status: 'failed', error_code: 'creation_failed' },
        { agent: 'new-later', status: 'skipped' },
      ] }) : implementation(method, params));
    const user = userEvent.setup();
    renderPage();
    await user.click(await screen.findByRole('button', { name: /Office team/ }));
    await user.click(await screen.findByRole('button', { name: 'Apply' }));
    const dialog = screen.getByRole('dialog');
    await user.type(within(dialog).getByLabelText(/^Identifier/), 'new');
    await user.type(within(dialog).getByLabelText('Display name'), 'New team');
    await waitFor(() => expect(within(dialog).getByRole('button', { name: 'Next: review' })).toBeEnabled());
    await user.click(within(dialog).getByRole('button', { name: 'Next: review' }));
    await user.click(within(dialog).getByRole('checkbox', { name: en['templates.reviewed'] }));
    await user.click(within(dialog).getByRole('button', { name: 'Create employees' }));
    expect(await within(dialog).findByText(en[`teamCreation.status.${status}`])).toBeInTheDocument();
    expect(within(dialog).getByText(en['teamCreation.reason.creation_failed'])).toBeInTheDocument();
    expect(within(dialog).getByText(en['teamCreation.status.skipped'])).toBeInTheDocument();
    expect(within(dialog).queryByText(en['templates.partial'])).not.toBeInTheDocument();
    expect(within(dialog).queryByRole('button', { name: 'Create employees' })).not.toBeInTheDocument();
    if (status === 'cleanup_pending') expect(within(dialog).getByRole('link', { name: en['teamCreation.openAgents'] })).toHaveAttribute('href', '/agents');
  });

  it('sends the company revision and narrowed skills when saving', async () => {
    const user = userEvent.setup();
    renderPage();
    await user.click(await screen.findByRole('button', { name: /Company assistant/ }));
    await user.click(await screen.findByRole('button', { name: 'Edit company template' }));
    const dialog = screen.getByRole('dialog');
    await user.click(within(dialog).getByRole('checkbox', { name: 'research' }));
    await user.click(within(dialog).getByRole('button', { name: 'Next: review' }));
    await user.click(await within(dialog).findByRole('checkbox', { name: en['templates.reviewed'] }));
    await user.click(within(dialog).getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('templates.save', expect.objectContaining({
      id: company.id, revision: 4, reviewed: true, skills: ['quotation'], allowed_tools: ['Read', 'Write'], denied_tools: ['Bash'],
    })));
  });


  it('exports only the selected employee and template metadata', async () => {
    const user = userEvent.setup();
    renderPage();
    await user.click(screen.getByRole('button', { name: 'Save employee as company template' }));
    const dialog = screen.getByRole('dialog');
    expect(within(dialog).getByRole('button', { name: 'Next: review' })).toBeDisabled();
    await user.click(within(dialog).getByRole('combobox', { name: 'Choose AI employee' }));
    await user.click(await screen.findByRole('option', { name: 'Existing assistant' }));
    await user.type(within(dialog).getByLabelText('Template name'), 'Shared assistant');
    await user.type(within(dialog).getByLabelText('Description'), 'Reviewed workflow');
    await user.click(within(dialog).getByRole('button', { name: 'Next: review' }));
    await user.click(await within(dialog).findByRole('checkbox', { name: en['templates.reviewed'] }));
    await user.click(within(dialog).getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('templates.copy', {
      agent: 'existing', name: 'Shared assistant', description: 'Reviewed workflow', reviewed: true, review_digest: 'review-digest',
    }));
  });

  it('does not fetch enterprise binding data on personal editions', async () => {
    useSystemStore.setState({ status: { edition_profile: 'personal' } } as never);
    const user = userEvent.setup();
    renderPage();
    await user.click(await screen.findByRole('button', { name: /Office assistant/ }));
    await user.click(await screen.findByRole('button', { name: 'Apply' }));
    expect(screen.queryByText('People with access')).not.toBeInTheDocument();
    expect(mockWsClient.call).not.toHaveBeenCalledWith('users.list');
    expect(mockWsClient.call).not.toHaveBeenCalledWith('departments.list');
  });

  it('refuses non-admin page access before loading template data', () => {
    useAuthStore.setState({ user: { id: 'employee', role: 'employee' } } as never);
    renderPage();
    expect(screen.getByText(en['templates.adminOnly'])).toBeInTheDocument();
    expect(mockWsClient.call).not.toHaveBeenCalled();
  });

  it('copies a whole built-in team before editing', async () => {
    const user = userEvent.setup();
    renderPage();
    await user.click(await screen.findByRole('button', { name: /Office team/ }));
    await user.click(await screen.findByRole('button', { name: 'Copy to edit' }));
    const dialog = screen.getByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: 'Next: review' }));
    await user.click(await within(dialog).findByRole('checkbox', { name: en['templates.reviewed'] }));
    await user.click(within(dialog).getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('templates.copy', expect.objectContaining({ template_id: team.id })));
  });

  it('exports the selected team root', async () => {
    const user = userEvent.setup();
    renderPage();
    await user.click(screen.getByRole('button', { name: en['templates.exportTeam'] }));
    const dialog = screen.getByRole('dialog');
    await user.click(within(dialog).getByRole('combobox', { name: en['templates.teamRoot'] }));
    await user.click(await screen.findByRole('option', { name: 'Existing assistant' }));
    await user.type(within(dialog).getByLabelText('Template name'), 'Shared team');
    await user.click(within(dialog).getByRole('button', { name: 'Next: review' }));
    await user.click(await within(dialog).findByRole('checkbox', { name: en['templates.reviewed'] }));
    await user.click(within(dialog).getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('templates.copy', { team_agent: 'existing', name: 'Shared team', description: '', reviewed: true, review_digest: 'review-digest' }));
  });

  it('edits company team members with the reviewed revision', async () => {
    const implementation = mockWsClient.call.getMockImplementation()!;
    mockWsClient.call.mockImplementation((method, params) => method === 'templates.get' && (params as { id: string }).id === company.id
      ? Promise.resolve({ ...detail, ...company, kind: 'team', revision: 4, members: [{ ...detail, id: 'member-0' }] }) : implementation(method, params));
    const user = userEvent.setup();
    renderPage();
    await user.click(await screen.findByRole('button', { name: /Company assistant/ }));
    await user.click(await screen.findByRole('button', { name: 'Edit company template' }));
    const dialog = screen.getByRole('dialog');
    await user.click(within(dialog).getByRole('checkbox', { name: 'research' }));
    await user.click(within(dialog).getByRole('button', { name: 'Next: review' }));
    await user.click(await within(dialog).findByRole('checkbox', { name: en['templates.reviewed'] }));
    await user.click(within(dialog).getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('templates.save', expect.objectContaining({ revision: 4,
      members: [expect.objectContaining({ id: 'member-0', edit: expect.objectContaining({ skills: ['quotation'] }) })],
    })));
  });

  it('shows full raw documents and requires an explicit review acknowledgement', async () => {
    const implementation = mockWsClient.call.getMockImplementation()!;
    mockWsClient.call.mockImplementation((method, params) => method === 'templates.get'
      ? Promise.resolve({ ...detail, skill_contents: { quotation: '<!-- raw review text -->', research: 'Cite sources' } }) : implementation(method, params));
    const user = userEvent.setup();
    renderPage();
    await user.click(await screen.findByRole('button', { name: /Office assistant/ }));
    expect(await screen.findByText('<!-- raw review text -->')).toBeInTheDocument();
    expect(screen.getByText(detail.contract_toml)).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Apply' }));
    const dialog = screen.getByRole('dialog');
    await user.type(within(dialog).getByLabelText(/^Identifier/), 'reviewed-agent');
    await user.type(within(dialog).getByLabelText('Display name'), 'Reviewed');
    await waitFor(() => expect(within(dialog).getByRole('button', { name: 'Next: review' })).toBeEnabled());
    await user.click(within(dialog).getByRole('button', { name: 'Next: review' }));
    expect(within(dialog).getByText(detail.contract_toml)).toBeInTheDocument();
    expect(within(dialog).getByText('<!-- raw review text -->')).toBeInTheDocument();
    expect(within(dialog).getByRole('button', { name: 'Create employees' })).toBeDisabled();
    expect(mockWsClient.call).not.toHaveBeenCalledWith('templates.apply', expect.anything());
    await user.click(within(dialog).getByRole('checkbox', { name: en['templates.reviewed'] }));
    await user.click(within(dialog).getByRole('button', { name: 'Back' }));
    await user.click(within(dialog).getByRole('button', { name: 'Next: review' }));
    expect(within(dialog).getByRole('checkbox', { name: en['templates.reviewed'] })).not.toBeChecked();
    expect(within(dialog).getByRole('button', { name: 'Create employees' })).toBeDisabled();
  });

  it('previews a copy without saving and discards a late preview after metadata changes', async () => {
    const implementation = mockWsClient.call.getMockImplementation()!;
    let resolvePreview!: (value: unknown) => void;
    mockWsClient.call.mockImplementation((method, params) => method === 'templates.copy'
      ? new Promise((resolve) => { resolvePreview = resolve; }) : implementation(method, params));
    const user = userEvent.setup();
    renderPage();
    await user.click(await screen.findByRole('button', { name: /Office assistant/ }));
    await user.click(await screen.findByRole('button', { name: 'Copy to edit' }));
    const dialog = screen.getByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: 'Next: review' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('templates.copy', expect.objectContaining({ preview: true })));
    await user.type(within(dialog).getByLabelText('Template name'), ' changed');
    resolvePreview({ preview: detail, review_digest: 'stale' });
    await waitFor(() => expect(within(dialog).getByRole('button', { name: 'Next: review' })).toBeEnabled());
    expect(within(dialog).queryByRole('checkbox', { name: en['templates.reviewed'] })).not.toBeInTheDocument();
    expect(mockWsClient.call.mock.calls.filter(([method]) => method === 'templates.copy')).toHaveLength(1);
  });

  it('explains a mid-team revision change while keeping created employees visible', async () => {
    const implementation = mockWsClient.call.getMockImplementation()!;
    mockWsClient.call.mockImplementation((method, params) => method === 'templates.apply'
      ? Promise.resolve({ success: false, agents: ['created-member'], warning: 'template_changed' }) : implementation(method, params));
    const user = userEvent.setup();
    renderPage();
    await user.click(await screen.findByRole('button', { name: /Office team/ }));
    await user.click(await screen.findByRole('button', { name: 'Apply' }));
    const dialog = screen.getByRole('dialog');
    await user.type(within(dialog).getByLabelText(/^Identifier/), 'new-team');
    await user.type(within(dialog).getByLabelText('Display name'), 'New team');
    await waitFor(() => expect(within(dialog).getByRole('button', { name: 'Next: review' })).toBeEnabled());
    await user.click(within(dialog).getByRole('button', { name: 'Next: review' }));
    await user.click(within(dialog).getByRole('checkbox', { name: en['templates.reviewed'] }));
    await user.click(within(dialog).getByRole('button', { name: 'Create employees' }));
    expect(await within(dialog).findByText(en['templates.templateChanged'])).toBeInTheDocument();
    expect(within(dialog).getByRole('link', { name: 'created-member' })).toBeInTheDocument();
    expect(within(dialog).queryByRole('button', { name: 'Create employees' })).not.toBeInTheDocument();
  });

  it('shows the rejecting file and server scan message after apply fails', async () => {
    const error = 'SKILLS/writing/SKILL.md 含隱藏內容或提示注入模式，已拒絕複製';
    const implementation = mockWsClient.call.getMockImplementation()!;
    mockWsClient.call.mockImplementation((method, params) => method === 'templates.apply'
      ? Promise.resolve({ success: false, agents: [], warning: 'creation_failed', error }) : implementation(method, params));
    const user = userEvent.setup();
    renderPage();
    await user.click(await screen.findByRole('button', { name: /Office assistant/ }));
    await user.click(await screen.findByRole('button', { name: 'Apply' }));
    const dialog = screen.getByRole('dialog');
    await user.type(within(dialog).getByLabelText(/^Identifier/), 'new-assistant');
    await user.type(within(dialog).getByLabelText('Display name'), 'New assistant');
    await waitFor(() => expect(within(dialog).getByRole('button', { name: 'Next: review' })).toBeEnabled());
    await user.click(within(dialog).getByRole('button', { name: 'Next: review' }));
    await user.click(within(dialog).getByRole('checkbox', { name: en['templates.reviewed'] }));
    await user.click(within(dialog).getByRole('button', { name: 'Create employees' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(error);
    expect(within(dialog).queryByRole('button', { name: 'Create employees' })).not.toBeInTheDocument();
  });

  it('provides admin navigation and a release badge on both editions', () => {
    const enterprise = navGroups.flatMap((group) => group.items).find((item) => item.to === '/templates');
    const personal = personalPrimaryItems.find((item) => item.to === '/templates');
    expect(enterprise).toMatchObject({ minRole: 'admin', newIn: '1.80.0' });
    expect(personal).toMatchObject({ minRole: 'admin', newIn: '1.80.0' });
  });
});


function selfCreateSnapshot(enabled = false) {
  return { settings: { enabled, valid: true, per_member_limit: 1, hourly_create_limit: 3, account_pool: [] }, hash: 'current-hash', openings: [], usage: [{ user_id: 'user-1', count: 1 }] };
}
function selfCreatePreview() {
  return { eligible: true, refusals: [], forced_off: ['permissions.can_create_agents'], forced_denied_tools_count: 23, kept_permissions: [], budget_monthly_limit_cents: 1000, revision: 4 };
}
function overrideRpc(method: string, result: unknown) {
  const implementation = mockWsClient.call.getMockImplementation()!;
  mockWsClient.call.mockImplementation((name, params) => name === method ? Promise.resolve(result) : implementation(name, params));
}
function renderSettings() {
  return render(<IntlProvider locale="en" messages={en}><MemoryRouter><SelfCreateSettingsPanel /></MemoryRouter></IntlProvider>);
}

describe('216-P7 member creation administration', () => {
  it('explains ineligible built-in and team templates without an opening switch', async () => {
    const user = userEvent.setup(); renderPage();
    await user.click(await screen.findByRole('button', { name: /Office assistant/ }));
    expect(await screen.findByText(en['selfCreate.reason.builtin'])).toBeInTheDocument();
    expect(screen.queryByRole('switch')).not.toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: /Office team/ }));
    expect(await screen.findByText(en['selfCreate.reason.builtin'])).toBeInTheDocument();
    expect(screen.queryByRole('switch')).not.toBeInTheDocument();
  });

  it.each([
    [{ allowed_tools: [] }, 'unbounded'],
    [{ locked: true }, 'paid'],
    [{ kind: 'team' }, 'team'],
  ])('explains ineligible company templates: %s', async (fields, reason) => {
    const implementation = mockWsClient.call.getMockImplementation()!;
    mockWsClient.call.mockImplementation((method, params) => method === 'templates.get'
      ? Promise.resolve({ ...detail, ...company, revision: 4, ...fields }) : implementation(method, params));
    const user = userEvent.setup(); renderPage();
    await user.click(await screen.findByRole('button', { name: /Company assistant/ }));
    expect(await screen.findByText(en[`selfCreate.reason.${reason}` as keyof typeof en])).toBeInTheDocument();
    expect(screen.queryByRole('switch')).not.toBeInTheDocument();
  });

  it('requires acknowledgement and sends the reviewed revision and permissions', async () => {
    const user = userEvent.setup(); renderPage();
    await user.click(await screen.findByRole('button', { name: /Company assistant/ }));
    await user.click(await screen.findByRole('switch', { name: en['selfCreate.templateTitle'] }));
    const dialog = screen.getByRole('dialog');
    const submit = within(dialog).getByRole('button', { name: en['selfCreate.confirmOpen'] });
    expect(submit).toBeDisabled();
    await within(dialog).findByRole('list', { name: en['selfCreate.forcedTitle'] });
    expect(mockWsClient.call).not.toHaveBeenCalledWith('templates.self_create.open', expect.anything());
    await user.click(within(dialog).getByRole('checkbox', { name: en['selfCreate.ack'] }));
    await user.click(submit);
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('templates.self_create.open', {
      template_id: company.id, revision: 4, kept_permissions: [], acknowledge_risk: true,
    }));
  });

  it('re-previews changed permissions and clears acknowledgement', async () => {
    const implementation = mockWsClient.call.getMockImplementation()!;
    mockWsClient.call.mockImplementation((method, params) => method === 'templates.self_create.preview'
      ? Promise.resolve({ ...selfCreatePreview(), kept_permissions: (params as { kept_permissions: string[] }).kept_permissions }) : implementation(method, params));
    const user = userEvent.setup(); renderPage();
    await user.click(await screen.findByRole('button', { name: /Company assistant/ }));
    await user.click(await screen.findByRole('switch'));
    const dialog = screen.getByRole('dialog');
    await user.click(await within(dialog).findByRole('checkbox', { name: en['selfCreate.ack'] }));
    await user.click(within(dialog).getByRole('checkbox', { name: en['selfCreate.permission.can_send_cross_agent'] }));
    await waitFor(() => expect(within(dialog).getByRole('checkbox', { name: en['selfCreate.ack'] })).not.toBeChecked());
    expect(within(dialog).getByRole('button', { name: en['selfCreate.confirmOpen'] })).toBeDisabled();
    await user.click(within(dialog).getByRole('checkbox', { name: en['selfCreate.ack'] }));
    await user.click(within(dialog).getByRole('button', { name: en['selfCreate.confirmOpen'] }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('templates.self_create.open', expect.objectContaining({ kept_permissions: ['can_send_cross_agent'] })));
  });

  it('offers review and reopening for lapsed revisions', async () => {
    overrideRpc('templates.self_create.get', { ...selfCreateSnapshot(true), openings: [{ template_key: '123', revision: 3, current_revision: 4, status: 'lapsed', kept_permissions: [] }] });
    const user = userEvent.setup(); renderPage();
    await user.click(await screen.findByRole('button', { name: /Company assistant/ }));
    expect(await screen.findByText(en['selfCreate.lapsed'])).toBeInTheDocument();
    await user.click(await screen.findByRole('button', { name: en['selfCreate.reopen'] }));
    expect(screen.getByRole('dialog')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: en['selfCreate.confirmOpen'] })).toBeDisabled();
  });

  it('closes an open template without a risk dialog', async () => {
    overrideRpc('templates.self_create.get', { ...selfCreateSnapshot(true), openings: [{ template_key: '123', revision: 4, current_revision: 4, status: 'open', kept_permissions: [] }] });
    const user = userEvent.setup(); renderPage();
    await user.click(await screen.findByRole('button', { name: /Company assistant/ }));
    await user.click(await screen.findByRole('switch'));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('templates.self_create.close', { template_id: company.id }));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it('blocks confirmation when the preview fails', async () => {
    const implementation = mockWsClient.call.getMockImplementation()!;
    let calls = 0;
    mockWsClient.call.mockImplementation((method, params) => method === 'templates.self_create.preview'
      ? ++calls === 1 ? Promise.resolve(selfCreatePreview()) : Promise.reject(new Error('preview failed')) : implementation(method, params));
    const user = userEvent.setup(); renderPage();
    await user.click(await screen.findByRole('button', { name: /Company assistant/ }));
    await user.click(await screen.findByRole('switch'));
    expect(await screen.findByRole('alert')).toHaveTextContent(en['selfCreate.previewError']);
    expect(screen.getByRole('button', { name: en['selfCreate.confirmOpen'] })).toBeDisabled();
  });

  it('hides member creation in personal edition', async () => {
    useSystemStore.setState({ status: { edition_profile: 'personal' } } as never);
    const user = userEvent.setup(); renderPage();
    await user.click(await screen.findByRole('button', { name: /Company assistant/ }));
    await screen.findByText('Patient and precise');
    expect(screen.queryByRole('switch')).not.toBeInTheDocument();
    expect(mockWsClient.call).not.toHaveBeenCalledWith('templates.self_create.get', expect.anything());
  });

  it('keeps defaults off and asks for risk acknowledgement before enabling', async () => {
    const user = userEvent.setup(); renderSettings();
    const toggle = await screen.findByRole('switch', { name: en['selfCreate.title'] });
    expect(toggle).not.toBeChecked();
    await user.click(toggle);
    await user.click(screen.getByRole('button', { name: en['selfCreate.save'] }));
    const dialog = screen.getByRole('dialog');
    const submit = within(dialog).getByRole('button', { name: en['riskConfirm.confirm'] });
    expect(submit).toBeDisabled();
    expect(mockWsClient.call).not.toHaveBeenCalledWith('templates.self_create.set_settings', expect.anything());
    await user.click(within(dialog).getByRole('checkbox', { name: en['selfCreate.ack'] }));
    await user.click(submit);
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('templates.self_create.set_settings', {
      expected_hash: 'current-hash', enabled: true, per_member_limit: 1, hourly_create_limit: 3, account_pool: [], acknowledge_risk: true,
    }));
  });

  it('saves a narrower limit without acknowledgement and validates the range', async () => {
    overrideRpc('templates.self_create.get', { ...selfCreateSnapshot(true), settings: { ...selfCreateSnapshot(true).settings, per_member_limit: 3 } });
    const user = userEvent.setup(); renderSettings();
    const input = await screen.findByRole('spinbutton', { name: en['selfCreate.per_member_limit'] });
    await user.clear(input); await user.type(input, '21');
    expect(screen.getByRole('button', { name: en['selfCreate.save'] })).toBeDisabled();
    await user.clear(input); await user.type(input, '2');
    await user.click(screen.getByRole('button', { name: en['selfCreate.save'] }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('templates.self_create.set_settings', expect.objectContaining({ per_member_limit: 2 })));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it('treats invalid settings as off and prevents saving', async () => {
    overrideRpc('templates.self_create.get', { ...selfCreateSnapshot(true), settings: { ...selfCreateSnapshot(true).settings, valid: false } });
    renderSettings();
    expect(await screen.findByRole('alert')).toHaveTextContent(en['selfCreate.readError']);
    expect(screen.getByRole('switch')).not.toBeChecked();
    expect(screen.getByRole('switch')).toHaveAttribute('aria-disabled', 'true');
    expect(screen.getByRole('button', { name: en['selfCreate.save'] })).toBeDisabled();
  });

  it('treats unreadable settings as off until a successful reload', async () => {
    const implementation = mockWsClient.call.getMockImplementation()!;
    let reads = 0;
    mockWsClient.call.mockImplementation((method, params) => method === 'templates.self_create.get'
      ? ++reads === 1 ? Promise.reject(new Error('unreadable settings')) : Promise.resolve(selfCreateSnapshot())
      : implementation(method, params));
    const user = userEvent.setup(); renderSettings();
    expect(await screen.findByRole('alert')).toHaveTextContent(en['selfCreate.readError']);
    const toggle = screen.getByRole('switch');
    expect(toggle).not.toBeChecked();
    expect(toggle).toHaveAttribute('aria-disabled', 'true');
    await user.click(toggle);
    await user.click(screen.getByRole('button', { name: en['selfCreate.save'] }));
    expect(toggle).not.toBeChecked();
    expect(screen.getByRole('button', { name: en['selfCreate.save'] })).toBeDisabled();
    expect(mockWsClient.call).not.toHaveBeenCalledWith('templates.self_create.set_settings', expect.anything());
    await user.click(screen.getByRole('button', { name: en['selfCreate.reload'] }));
    await waitFor(() => expect(screen.getByRole('switch')).not.toHaveAttribute('aria-disabled', 'true'));
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });
});


describe('216-P7 stale previews and unavailable administration', () => {
  it('refuses a preview for a revision different from the displayed template', async () => {
    const implementation = mockWsClient.call.getMockImplementation()!;
    let calls = 0;
    mockWsClient.call.mockImplementation((method, params) => method === 'templates.self_create.preview'
      ? Promise.resolve({ ...selfCreatePreview(), revision: ++calls === 1 ? 4 : 5 }) : implementation(method, params));
    const user = userEvent.setup(); renderPage();
    await user.click(await screen.findByRole('button', { name: /Company assistant/ }));
    await user.click(await screen.findByRole('switch'));
    expect(await screen.findByRole('alert')).toHaveTextContent(en['selfCreate.changed']);
    expect(screen.getByRole('button', { name: en['selfCreate.confirmOpen'] })).toBeDisabled();
    expect(mockWsClient.call).not.toHaveBeenCalledWith('templates.self_create.open', expect.anything());
  });

  it('fails closed when the backend refuses a company template', async () => {
    overrideRpc('templates.self_create.preview', { ...selfCreatePreview(), eligible: false, refusals: ['self_create_policy_violation'] });
    const user = userEvent.setup(); renderPage();
    await user.click(await screen.findByRole('button', { name: /Company assistant/ }));
    expect(await screen.findByText(en['selfCreate.reason.unavailable'])).toBeInTheDocument();
    expect(screen.queryByRole('switch')).not.toBeInTheDocument();
  });

  it('requires acknowledgement for a higher quota', async () => {
    const user = userEvent.setup(); renderSettings();
    const input = await screen.findByRole('spinbutton', { name: en['selfCreate.per_member_limit'] });
    await user.clear(input); await user.type(input, '2');
    await user.click(screen.getByRole('button', { name: en['selfCreate.save'] }));
    expect(screen.getByRole('dialog')).toBeInTheDocument();
    expect(within(screen.getByRole('dialog')).getByRole('button', { name: en['riskConfirm.confirm'] })).toBeDisabled();
  });

  it('requires a reload after a failed settings save', async () => {
    overrideRpc('templates.self_create.get', selfCreateSnapshot(true));
    const implementation = mockWsClient.call.getMockImplementation()!;
    mockWsClient.call.mockImplementation((method, params) => method === 'templates.self_create.set_settings'
      ? Promise.reject(new Error('stale hash')) : implementation(method, params));
    const user = userEvent.setup(); renderSettings();
    await user.click(await screen.findByRole('switch'));
    await user.click(screen.getByRole('button', { name: en['selfCreate.save'] }));
    expect(await screen.findByRole('alert')).toHaveTextContent(en['selfCreate.saveError']);
    expect(screen.getByRole('button', { name: en['selfCreate.save'] })).toBeDisabled();
    expect(screen.getByRole('switch')).toHaveAttribute('aria-disabled', 'true');
    await user.click(screen.getByRole('switch'));
    await user.click(screen.getByRole('button', { name: en['selfCreate.save'] }));
    expect(mockWsClient.call.mock.calls.filter(([method]) => method === 'templates.self_create.set_settings')).toHaveLength(1);
    await user.click(screen.getByRole('button', { name: en['selfCreate.reload'] }));
    await waitFor(() => expect(screen.getByRole('switch')).not.toHaveAttribute('aria-disabled', 'true'));
    expect(screen.getByRole('switch')).toBeChecked();
    await user.click(screen.getByRole('switch'));
    expect(screen.getByRole('button', { name: en['selfCreate.save'] })).toBeEnabled();
  });

  it('does not request admin data as a member', async () => {
    useAuthStore.setState({ user: { id: 'member', role: 'employee' } } as never);
    renderSettings();
    expect(screen.queryByRole('switch')).not.toBeInTheDocument();
    expect(mockWsClient.call).not.toHaveBeenCalledWith('templates.self_create.get', expect.anything());
  });
});
