// Install the transport mock before importing the page and its API consumers.
import { mockWsClient } from '@/test/mocks';
import { beforeEach, expect, it, vi } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { IntlProvider } from 'react-intl';
import { MemoryRouter, Route, Routes } from 'react-router';
import en from '@/i18n/en.json';
import { EditAgentPage } from './agent-form/EditAgentPage';
import { useAuthStore } from '@/stores/auth-store';
import { useAgentsStore } from '@/stores/agents-store';
import { SidebarProvider } from '@/components/mds';
import { setConfirmedCallableAgents } from '@/test/callable-agents';
import { setStandardProductPolicyFixture } from '@/test/product-policy';

const modelFixture = vi.hoisted(() => ({ models: [] as import('@/hooks/useAvailableModels').AvailableModel[] }));
vi.mock('@/hooks/useAvailableModels', () => ({ useAvailableModels: () => ({
  models: modelFixture.models, loading: false, error: null, discoveredAt: null, refreshing: false, refresh: vi.fn(),
  brainCatalog: { max_fallback_hops: 3, runtimes: [
    { id: 'claude', effort_levels: ['low', 'medium', 'high', 'xhigh', 'max'] },
    { id: 'codex', effort_levels: ['low', 'medium', 'high', 'xhigh'] },
    { id: 'grok', effort_levels: ['low', 'medium', 'high'] },
    { id: 'kimi', effort_levels: [] },
  ] },
}) }));
const detail = {
  name: 'brain-bot', display_name: 'Brain Bot', role: 'specialist', status: 'active',
  model: { preferred: 'gpt-test', api_mode: 'cli', effort: 'medium' },
  runtime: { provider: 'codex', fallback: 'claude' },
  settings: { model: { effort: 'medium', effort_by_runtime: { codex: 'xhigh', claude: 'max' } }, runtime: { fallback: 'claude', fallbacks: ['grok', 'kimi'] } },
  budget: {}, permissions: {}, evolution: {}, heartbeat: {}, must_not: [], must_always: [], departments: [],
};
function mount() {
  return render(<IntlProvider locale="en" messages={en}><MemoryRouter initialEntries={['/agents/brain-bot/edit?tab=brain']}><SidebarProvider><Routes><Route path="/agents/:id/edit" element={<EditAgentPage />} /></Routes></SidebarProvider></MemoryRouter></IntlProvider>);
}
beforeEach(async () => {
  vi.clearAllMocks();
  modelFixture.models = [];
  useAuthStore.setState({ user: { id: 'admin', role: 'admin' }, bindings: [] } as never);
  useAgentsStore.setState({ agents: [detail], loaded: true, fetchAgents: vi.fn(), updateAgent: vi.fn().mockResolvedValue(undefined) } as never);
  mockWsClient.call.mockResolvedValue(detail);
  await setStandardProductPolicyFixture();
  setConfirmedCallableAgents(true);
});
it('loads settings JSON, preserves saved effort on reorder, and saves the ordered multi-hop chain', async () => {
  mount();
  const add = await screen.findByRole('button', { name: 'Add AI service' });
  expect(add).toBeDisabled();
  await userEvent.click(screen.getByRole('button', { name: 'Set separately by AI service' }));
  expect(screen.getByRole('combobox', { name: 'Codex thinking effort' })).toHaveTextContent('(current setting)');
  expect(screen.queryByRole('combobox', { name: 'Kimi thinking effort' })).not.toBeInTheDocument();
  await userEvent.click(screen.getByRole('button', { name: 'Move Grok up' }));
  await waitFor(() => expect(useAgentsStore.getState().updateAgent).toHaveBeenCalledWith('brain-bot', { runtime: { fallback: 'grok', fallbacks: ['claude', 'kimi'] } }), { timeout: 3000 });
});
it('saves a per-service effort override without rewriting the default or other saved levels', async () => {
  mount();
  await userEvent.click(await screen.findByRole('button', { name: 'Set separately by AI service' }));
  await userEvent.click(screen.getByRole('combobox', { name: 'Codex thinking effort' }));
  await userEvent.click(screen.getByRole('option', { name: 'Follow default' }));
  await waitFor(() => expect(useAgentsStore.getState().updateAgent).toHaveBeenCalledWith('brain-bot', { model: { effort_by_runtime: { claude: 'max' } } }), { timeout: 3000 });
});
it('shows the chain read-only to an employee owner', async () => {
  useAuthStore.setState({ user: { id: 'owner', role: 'employee' }, bindings: [{ user_id: 'owner', agent_name: 'brain-bot', access_level: 'owner', bound_at: '' }] } as never);
  setConfirmedCallableAgents(false, [{ name: 'brain-bot', display_name: 'Brain Bot', via: 'binding', call_text: '@brain-bot', level: 'owner', assignable: true, selectable: true }]);
  mount();
  expect(await screen.findByText('Set by an administrator')).toBeInTheDocument();
  expect(screen.getByRole('list', { name: 'AI services to take over in order' }).children).toHaveLength(3);
  expect(screen.queryByRole('button', { name: 'Add AI service' })).not.toBeInTheDocument();
  expect(screen.queryByRole('switch', { name: 'Resume native conversations' })).not.toBeInTheDocument();
  expect(screen.getByText('Only an administrator can change this setting.')).toBeInTheDocument();
});

it('loads the stored native resume preference and saves an explicit opt-out only', async () => {
  mockWsClient.call.mockResolvedValue({ ...detail,
    settings: { ...detail.settings, runtime: { ...detail.settings.runtime, native_resume: true } },
    native_resume: { enabled: true, supported: true, last_7d: { turns: 0, resumed: 0, top_reasons: [] } },
  });
  mount();
  const toggle = await screen.findByRole('switch', { name: 'Resume native conversations' });
  expect(toggle).toBeChecked();
  await userEvent.click(toggle);
  await waitFor(() => expect(useAgentsStore.getState().updateAgent).toHaveBeenCalledWith('brain-bot', { runtime: { native_resume: false } }), { timeout: 3000 });
});
it('requires acknowledgement before saving native resume for Grok', async () => {
  mockWsClient.call.mockResolvedValue({ ...detail, runtime: { provider: 'grok' },
    native_resume: { enabled: false, supported: true },
  });
  mount();
  await userEvent.click(await screen.findByRole('switch', { name: 'Resume native conversations' }));
  expect(useAgentsStore.getState().updateAgent).not.toHaveBeenCalled();
  await userEvent.click(screen.getByRole('checkbox', { name: 'I understand' }));
  await userEvent.click(screen.getByRole('button', { name: 'Enable and save' }));
  await waitFor(() => expect(useAgentsStore.getState().updateAgent).toHaveBeenCalledWith('brain-bot', { runtime: { native_resume: true } }), { timeout: 3000 });
});
it('blocks native resume when inspect reports a full-access employee', async () => {
  mockWsClient.call.mockResolvedValue({ ...detail, capabilities: { computer_use: true },
    native_resume: { enabled: false, supported: false, unsupported_reason: 'unguarded' },
  });
  mount();
  expect(await screen.findByRole('switch', { name: 'Resume native conversations' })).toBeDisabled();
  expect(screen.getByText(/This employee has full access/)).toBeInTheDocument();
});
it('enables native resume for a sandboxed employee even if the form still has computer use', async () => {
  mockWsClient.call.mockResolvedValue({ ...detail, capabilities: { computer_use: true },
    native_resume: { enabled: false, supported: true },
  });
  mount();
  expect(await screen.findByRole('switch', { name: 'Resume native conversations' })).toBeEnabled();
});

it('loads streaming opt-out and saves only the model streaming setting when following company policy', async () => {
  mockWsClient.call.mockResolvedValue({ ...detail, webchat_stream_reply: false,
    model: { ...detail.model, stream_reply: false },
    settings: { ...detail.settings, model: { ...detail.settings.model, stream_reply: false } },
  });
  mount();
  const control = await screen.findByRole('combobox', { name: 'Stream replies' });
  await waitFor(() => expect(control).toHaveTextContent('Off'));
  expect(screen.getByText('Reply streaming is currently turned off for the company.')).toBeInTheDocument();
  await userEvent.click(control);
  const options = within(await screen.findByRole('listbox'));
  expect(options.getAllByRole('option')).toHaveLength(2);
  await userEvent.click(options.getByRole('option', { name: 'Follow company setting' }));
  await waitFor(() => expect(useAgentsStore.getState().updateAgent).toHaveBeenCalledWith('brain-bot', { model: { stream_reply: true } }), { timeout: 3000 });
});
it('lets an employee owner turn streaming off without sending administrator settings', async () => {
  useAuthStore.setState({ user: { id: 'owner', role: 'employee' }, bindings: [{ user_id: 'owner', agent_name: 'brain-bot', access_level: 'owner', bound_at: '' }] } as never);
  setConfirmedCallableAgents(false, [{ name: 'brain-bot', display_name: 'Brain Bot', via: 'binding', call_text: '@brain-bot', level: 'owner', assignable: true, selectable: true }]);
  mockWsClient.call.mockResolvedValue({ ...detail, webchat_stream_reply: true });
  mount();
  const control = await screen.findByRole('combobox', { name: 'Stream replies' });
  expect(control).toHaveTextContent('Follow company setting');
  await userEvent.click(control);
  await userEvent.click(screen.getByRole('option', { name: 'Off' }));
  await waitFor(() => expect(useAgentsStore.getState().updateAgent).toHaveBeenCalledWith('brain-bot', { model: { stream_reply: false } }), { timeout: 3000 });
});


for (const kind of ['avatar', 'self-created']) {
  it(`lets a member change their own ${kind} model within the cap`, async () => {
    modelFixture.models = [
      { id: 'gpt-test', label: 'Current', type: 'cloud', has_account: true, tier: { id: 'basic', label: 'Basic' } },
      { id: 'gpt-next', label: 'Next', type: 'cloud', has_account: true, tier: { id: 'basic', label: 'Basic' } },
    ];
    useAuthStore.setState({ user: { id: 'owner', role: 'employee', avatar_agent_id: kind === 'avatar' ? 'brain-bot' : null },
      bindings: [{ user_id: 'owner', agent_name: 'brain-bot', access_level: 'owner', bound_at: '' }] } as never);
    setConfirmedCallableAgents(false, [{ name: 'brain-bot', display_name: 'Brain Bot', via: 'binding', call_text: '@brain-bot', level: 'owner', assignable: true, selectable: true }]);
    mockWsClient.call.mockImplementation(async (method: string) => method === 'me.model_cap'
      ? { levels: [{ id: 'basic', label: 'Basic' }], effective_cap: 'basic' } : detail);
    mount();
    const picker = await screen.findByRole('combobox', { name: en['agents.edit.preferredModel'] });
    await waitFor(() => expect(picker).toBeEnabled());
    await userEvent.selectOptions(picker, 'gpt-next');
    await waitFor(() => expect(useAgentsStore.getState().updateAgent).toHaveBeenCalledWith('brain-bot', { preferred: 'gpt-next' }), { timeout: 3000 });
  });
}
it('keeps company employee models read-only for a member operator', async () => {
  useAuthStore.setState({ user: { id: 'member', role: 'employee' },
    bindings: [{ user_id: 'member', agent_name: 'brain-bot', access_level: 'operator', bound_at: '' }] } as never);
  setConfirmedCallableAgents(false, [{ name: 'brain-bot', display_name: 'Brain Bot', via: 'binding', call_text: '@brain-bot', level: 'operator', assignable: true, selectable: true }]);
  mockWsClient.call.mockImplementation(async (method: string) => method === 'me.model_cap'
    ? { levels: [{ id: 'basic', label: 'Basic' }], effective_cap: null } : detail);
  mount();
  expect(await screen.findByText('An administrator sets models for company employees.')).toBeInTheDocument();
  expect(screen.getByRole('textbox', { name: en['agents.edit.preferredModel'] })).toBeDisabled();
  expect(screen.getByRole('textbox', { name: en['agents.edit.fallbackModel'] })).toBeDisabled();
});
