import { beforeEach, describe, expect, it, vi } from 'vitest';
import userEvent from '@testing-library/user-event';
import { fireEvent, screen, waitFor, within } from '@testing-library/react';
import { renderWithProviders } from '@/test/render';
import { useAuthStore, type AuthUser } from '@/stores/auth-store';
import { useCompanyTimeStore } from '@/lib/company-time';
import { buildCreatePayload, buildUpdatePayload, driveConditionRows, driveFolderId, emptyRuleForm, emptyStep, formStateFromRule, type AutopilotRule, type DriveWatchSummary } from '@/lib/autopilot-rules';

const mocks = vi.hoisted(() => ({ list: vi.fn(), add: vi.fn(), remove: vi.fn(), resume: vi.fn(), create: vi.fn(), update: vi.fn(), agentsList: vi.fn() }));
vi.mock('@/lib/api', () => ({ api: {
  driveWatch: mocks,
  agents: { list: mocks.agentsList },
  autopilot: { templateFields: vi.fn().mockResolvedValue({ fields: ['watch_id', 'kind', 'mime_type', 'name'] }), create: mocks.create, update: mocks.update },
} }));
import { AutopilotRuleDialog } from './AutopilotRuleDialog';
import { DriveWatchesCard } from './AutopilotTab';

const watch: DriveWatchSummary = {
  id: 'dw_reports', folder_id: 'folder123', folder_name: 'Reports', state: 'paused',
  last_ok: null, last_error: 'needs reconnect', error_code: 'reconnect', backoff_secs: 0, next_poll_at: 0,
};
const rule: AutopilotRule = {
  id: 'r1', name: 'Drive reports', enabled: true, trigger_event: 'drive_file',
  conditions: { all: [{ field: 'watch_id', op: 'eq', value: 'dw_reports' }, { field: 'kind', op: 'in', value: ['created', 'modified'] }] },
  action: { type: 'notify', channel: 'line', chat_id: 'C1', text: 'File: {name}' },
  created_at: '2026-12-01T00:00:00Z', trigger_count: 0,
};
const user = (role: AuthUser['role']): AuthUser => ({ id: role, role, email: `${role}@example.com`, display_name: role, status: 'active' });

beforeEach(() => {
  vi.clearAllMocks();
  useCompanyTimeStore.setState({ zone: 'Asia/Taipei', status: 'set' });
  useAuthStore.setState({ user: user('admin') });
  mocks.agentsList.mockResolvedValue({ agents: [] });
  mocks.list.mockResolvedValue({ watches: [watch], limit: 20, connection_error: null });
  mocks.add.mockResolvedValue({ id: watch.id, watch });
  mocks.remove.mockResolvedValue({ id: watch.id, removed: true });
  mocks.resume.mockResolvedValue({ id: watch.id, watch: { ...watch, state: 'active' } });
  mocks.create.mockResolvedValue({ rule });
  mocks.update.mockResolvedValue({ rule });
});

describe('AutopilotRuleDialog managed delivery failure', () => {
  it('creates a protected company rule through the Admin dialog', async () => {
    mocks.agentsList.mockResolvedValue({ agents: [{ name: 'support', display_name: 'Support', icon: '' }] });
    renderWithProviders(<AutopilotRuleDialog onClose={vi.fn()} onSaved={vi.fn()} />);
    const user = userEvent.setup();
    await user.click(screen.getByRole('combobox', { name: 'Trigger event' }));
    await user.click(await screen.findByRole('option', { name: 'Delivery failed' }));
    fireEvent.change(screen.getByLabelText('Rule name'), { target: { value: 'Review a failed delivery' } });
    fireEvent.change(screen.getByLabelText('What the AI employee should do'), { target: { value: 'Review the event' } });
    await waitFor(() => expect(screen.getByRole('combobox', { name: 'Action agent' })).toHaveTextContent('Support'));
    await user.click(screen.getByRole('button', { name: 'New Rule' }));
    await waitFor(() => expect(mocks.create).toHaveBeenCalledWith(expect.objectContaining({
      trigger_event: 'delivery_failed',
      action: { type: 'steps', steps: [{ type: 'delegate', target_agent: 'support', prompt: 'Review the event' }] },
    })));
    expect(mocks.create.mock.calls[0][0]).not.toHaveProperty('owner_department');
  });

  it.each(['manager', 'department'] as const)('does not offer the company trigger in %s context', async context => {
    if (context === 'manager') useAuthStore.setState({ user: user('manager') });
    const departmentMode = context === 'department' ? { department: 'sales', agents: [], notifyDestinations: [] } : undefined;
    renderWithProviders(<AutopilotRuleDialog departmentMode={departmentMode} onClose={vi.fn()} onSaved={vi.fn()} />);
    await userEvent.click(screen.getByRole('combobox', { name: 'Trigger event' }));
    expect(await screen.findByRole('option', { name: 'Task created' })).toBeInTheDocument();
    expect(screen.queryByRole('option', { name: 'Delivery failed' })).not.toBeInTheDocument();
  });
});

describe('AutopilotRuleDialog Drive file trigger', () => {
  it('builds watch and multi-event conditions with an anchored MIME prefix', () => {
    const form = { ...emptyRuleForm(), name: 'Images', triggerEvent: 'drive_file', conditions: driveConditionRows('123', ['created', 'removed'], 'image/'), steps: formStateFromRule(rule).steps };
    const result = buildCreatePayload(form, { driveWatchIds: ['123'] });
    expect(result.issues).toEqual([]);
    expect(result.payload?.conditions).toEqual({ all: [
      { field: 'watch_id', op: 'eq', value: '123' }, { field: 'kind', op: 'in', value: ['created', 'removed'] },
      { field: 'mime_type', op: 'starts_with', value: 'image/' },
    ] });
    expect(buildCreatePayload(form, { driveWatchIds: [] }).issues).toContainEqual({ kind: 'driveWatch' });
    expect(buildCreatePayload({ ...form, conditions: driveConditionRows('123', []) }, { driveWatchIds: ['123'] }).issues).toContainEqual({ kind: 'driveKinds' });
    expect(buildCreatePayload({ ...form, conditions: driveConditionRows('123', ['created'], 'bad mime') }, { driveWatchIds: ['123'] }).issues).toContainEqual({ kind: 'driveMime' });
  });

  it('round-trips existing Drive conditions and preserves advanced trees', () => {
    expect(buildUpdatePayload(formStateFromRule(rule), rule).fields).toEqual({});
    const advanced = { ...rule, conditions: { any: [rule.conditions, { field: 'mime_type', op: 'eq', value: 'text/plain' }] } };
    expect(buildUpdatePayload({ ...formStateFromRule(advanced), name: 'Renamed' }, advanced).fields).toEqual({ name: 'Renamed' });
  });

  it('offers Drive on new rules with a watch picker', async () => {
    renderWithProviders(<AutopilotRuleDialog onClose={vi.fn()} onSaved={vi.fn()} />);
    const user = userEvent.setup();
    await user.click(screen.getByRole('combobox', { name: 'Trigger event' }));
    await user.click(await screen.findByRole('option', { name: 'Google Drive file' }));
    expect(await screen.findByRole('combobox', { name: 'Watched folder' })).toBeInTheDocument();
    await waitFor(() => expect(mocks.list).toHaveBeenCalledOnce());
    for (const name of ['Created', 'Updated', 'Removed']) expect(screen.getByRole('checkbox', { name })).toBeChecked();
  });

  it('edits event types and MIME prefix without losing the watch', async () => {
    renderWithProviders(<AutopilotRuleDialog rule={rule} onClose={vi.fn()} onSaved={vi.fn()} />);
    await waitFor(() => expect(screen.getByRole('combobox', { name: 'Watched folder' })).toHaveTextContent('Reports'));
    fireEvent.click(screen.getByRole('checkbox', { name: 'Updated' }));
    fireEvent.click(screen.getByRole('checkbox', { name: 'Removed' }));
    fireEvent.change(screen.getByLabelText('MIME prefix (optional)'), { target: { value: 'image/' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save changes' }));
    await waitFor(() => expect(mocks.update).toHaveBeenCalledWith('r1', { conditions: { all: [
      { field: 'watch_id', op: 'eq', value: watch.id }, { field: 'kind', op: 'in', value: ['created', 'removed'] },
      { field: 'mime_type', op: 'starts_with', value: 'image/' },
    ] } }));
  });

  it('blocks changed conditions when the selected watch was removed', async () => {
    mocks.list.mockResolvedValue({ watches: [], limit: 20, connection_error: null });
    renderWithProviders(<AutopilotRuleDialog rule={rule} onClose={vi.fn()} onSaved={vi.fn()} />);
    await screen.findByText('No watches yet. Add a folder in the Automation tab first.');
    fireEvent.click(screen.getByRole('checkbox', { name: 'Removed' }));
    fireEvent.click(screen.getByRole('button', { name: 'Save changes' }));
    expect(mocks.update).not.toHaveBeenCalled();
    expect(screen.getAllByText('Choose a folder from the watch list. The previous watch may have been removed.').length).toBeGreaterThan(0);
  });

  it('shows load failures and retries without replacing saved conditions', async () => {
    mocks.list.mockRejectedValueOnce(new Error('offline'));
    renderWithProviders(<AutopilotRuleDialog rule={rule} onClose={vi.fn()} onSaved={vi.fn()} />);
    await screen.findByText('Could not load watches. Please retry.');
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    await waitFor(() => expect(screen.getByRole('combobox', { name: 'Watched folder' })).toHaveTextContent('Reports'));
  });

  it.each([undefined, {}])('shows a load error for a missing watch list (%j)', async result => {
    mocks.list.mockResolvedValue(result);
    renderWithProviders(<AutopilotRuleDialog rule={rule} onClose={vi.fn()} onSaved={vi.fn()} />);
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load watches. Please retry.');
    expect(screen.getByRole('combobox', { name: 'Watched folder' })).toBeDisabled();
    expect(screen.getByRole('dialog')).toBeInTheDocument();
  });

  it('accepts only folder IDs and exact Google Drive folder URLs', () => {
    expect(driveFolderId(' https://drive.google.com/drive/u/0/folders/abc_123?usp=sharing ')).toBe('abc_123');
    expect(driveFolderId('abc-123')).toBe('abc-123');
    for (const input of ['https://drive.google.com.evil/drive/folders/abc', 'https://evil@drive.google.com/drive/folders/abc', 'http://drive.google.com/drive/folders/abc', 'https://drive.google.com/file/d/abc', '../abc']) expect(driveFolderId(input)).toBeNull();
  });
});

describe('AutopilotRuleDialog watch management', () => {
  it.each([undefined, {}])('shows a load error for a missing watch list (%j)', async result => {
    mocks.list.mockResolvedValue(result);
    renderWithProviders(<DriveWatchesCard />);
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load watches. Please retry.');
    expect(screen.queryByRole('button', { name: 'Add watch' })).not.toBeInTheDocument();
  });

  it('shows watch list request failures', async () => {
    mocks.list.mockRejectedValueOnce(new Error('offline'));
    renderWithProviders(<DriveWatchesCard />);
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load watches. Please retry.');
  });

  it('does not request or expose company watches to managers', async () => {
    useAuthStore.setState({ user: user('manager') });
    renderWithProviders(<DriveWatchesCard />);
    expect(await screen.findByText('Drive watches are managed by administrators.')).toBeInTheDocument();
    expect(screen.queryByText('Reports')).not.toBeInTheDocument();
    expect(mocks.list).not.toHaveBeenCalled();
    for (const name of ['Add watch', 'Remove watch', 'Resume watch']) expect(screen.queryByRole('button', { name })).not.toBeInTheDocument();
    expect(mocks.add).not.toHaveBeenCalled();
    expect(mocks.resume).not.toHaveBeenCalled();
  });

  it('does not request company watches from a manager rule editor', async () => {
    useAuthStore.setState({ user: user('manager') });
    renderWithProviders(<AutopilotRuleDialog rule={rule} onClose={vi.fn()} onSaved={vi.fn()} />);
    expect(await screen.findByText('Drive watches are managed by administrators.')).toBeInTheDocument();
    expect(mocks.list).not.toHaveBeenCalled();
    expect(screen.queryByRole('combobox', { name: 'Watched folder' })).not.toBeInTheDocument();
  });

  it('lets admins add by folder link and resume a paused watch', async () => {
    renderWithProviders(<DriveWatchesCard />);
    await screen.findByText('Reports');
    fireEvent.change(screen.getByLabelText('Folder link or ID'), { target: { value: 'https://drive.google.com/drive/folders/new_folder' } });
    fireEvent.click(screen.getByRole('button', { name: 'Add watch' }));
    await waitFor(() => expect(mocks.add).toHaveBeenCalledWith('new_folder'));
    await waitFor(() => expect(screen.getByRole('button', { name: 'Resume watch' })).not.toBeDisabled());
    fireEvent.click(screen.getByRole('button', { name: 'Resume watch' }));
    await waitFor(() => expect(mocks.resume).toHaveBeenCalledWith(watch.id));
  });

  it('confirms removal and disables adding at the watch limit', async () => {
    mocks.list.mockResolvedValue({ watches: [watch], limit: 1, connection_error: null });
    renderWithProviders(<DriveWatchesCard />);
    await screen.findByText('Reports');
    expect(screen.getByRole('button', { name: 'Add watch' })).toBeDisabled();
    fireEvent.click(screen.getByRole('button', { name: 'Remove watch' }));
    const dialog = await screen.findByRole('dialog');
    expect(mocks.remove).not.toHaveBeenCalled();
    fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));
    await waitFor(() => expect(mocks.remove).toHaveBeenCalledWith(watch.id));
  });
});

it('keeps per-draft approval mandatory and clears the mailbox on provider change', async () => {
  const draftRule = { ...rule, trigger_event: 'task_created', conditions: null,
    action: { type: 'steps', steps: [{ type: 'draft_mail', target_agent: 'sales', provider: 'codrive',
      mailbox: 'sales@example.test', to: 'other@example.test', subject: 'Subject', body: 'Body', require_approval: true }] } };
  renderWithProviders(<AutopilotRuleDialog rule={draftRule} onClose={vi.fn()} onSaved={vi.fn()} />);
  const user = userEvent.setup();
  const mailbox = screen.getByRole('textbox', { name: 'From mailbox' });
  expect(mailbox).toHaveValue('sales@example.test');
  const mandatory = screen.getAllByRole('checkbox').find(box => box.hasAttribute('disabled'));
  expect(mandatory).toBeChecked();
  await user.click(screen.getByRole('combobox', { name: 'Mail provider' }));
  await user.click(await screen.findByRole('option', { name: 'Gmail' }));
  expect(mailbox).toHaveValue('');
  expect(mandatory).toBeDisabled();
});


describe('managed webhook authoring', () => {
  const destination = { destination: 'inventory', event: 'task_created', fields: ['status', 'title'], revision: 'a'.repeat(64), private: true };
  it('keeps draft approval and webhook projection separate in either order', () => {
    const draft = { ...emptyStep('draft_mail', 'sales'), mailbox: 'sales@example.test',
      to: 'other@example.test', subject: 'Subject', body: 'Body' };
    const hook = { ...emptyStep('webhook'), destination: destination.destination,
      revision: destination.revision, fields: ['title'] };
    const context = { webhooks: [destination] };
    for (const steps of [[draft, hook], [hook, draft]]) {
      const form = { ...emptyRuleForm(), name: 'Mixed', steps };
      const result = buildCreatePayload(form, context);
      expect(result.payload?.action).toEqual({ type: 'steps', steps: steps.map(step =>
        step === hook
          ? { type: 'webhook', destination: 'inventory', revision: destination.revision, fields: ['title'] }
          : { type: 'draft_mail', target_agent: 'sales', provider: 'codrive', mailbox: draft.mailbox,
              to: draft.to, subject: draft.subject, body: draft.body, require_approval: true }) });
      expect(buildCreatePayload(form, { webhooks: [] }).payload).toBeNull();
      expect(buildCreatePayload({ ...form, triggerEvent: 'delivery_failed' }, context).payload).toBeNull();
    }
  });

  it('creates a projected step from the administrator menu without editable transport settings', async () => {
    renderWithProviders(<AutopilotRuleDialog webhooks={[destination]} onClose={vi.fn()} onSaved={vi.fn()} />);
    const actor = userEvent.setup();
    fireEvent.change(screen.getByLabelText('Rule name'), { target: { value: 'Inventory' } });
    await actor.click(screen.getByRole('button', { name: 'Remove step 1' }));
    await actor.click(screen.getByRole('button', { name: /Add step/ }));
    await actor.click(await screen.findByRole('menuitem', { name: 'Managed webhook' }));
    await actor.click(screen.getByRole('combobox', { name: 'Approved destination' }));
    await actor.click(await screen.findByRole('option', { name: /inventory/ }));
    expect(screen.getByText(destination.revision)).toBeInTheDocument();
    expect(screen.queryByRole('textbox', { name: /url|header|bearer|revision/i })).not.toBeInTheDocument();
    await actor.click(screen.getByRole('checkbox', { name: 'status' }));
    await actor.click(screen.getByRole('button', { name: 'New Rule' }));
    await waitFor(() => expect(mocks.create).toHaveBeenCalledWith(expect.objectContaining({
      action: { type: 'steps', steps: [{ type: 'webhook', destination: 'inventory', revision: destination.revision, fields: ['status'] }] },
    })));
  });

  it('never offers the managed action to employees even with stale catalog data', async () => {
    useAuthStore.setState({ user: user('employee') });
    renderWithProviders(<AutopilotRuleDialog webhooks={[destination]} onClose={vi.fn()} onSaved={vi.fn()} />);
    await userEvent.setup().click(screen.getByRole('button', { name: /Add step/ }));
    expect(await screen.findAllByRole('menuitem')).not.toHaveLength(0);
    expect(screen.queryByText('Managed webhook')).not.toBeInTheDocument();
  });

  it('rejects stale revision, empty selection, additional fields and missing authority', () => {
    const step = { type: 'webhook', destination: destination.destination, revision: destination.revision, fields: ['title'] };
    const stored = { ...rule, trigger_event: 'task_created', conditions: {}, action: { type: 'steps', steps: [step] } };
    const form = formStateFromRule(stored);
    expect(form.actionLocked).toBe(false);
    expect(buildUpdatePayload(form, stored, { webhooks: [destination] }).fields).toEqual({});
    for (const webhooks of [[], [{ ...destination, revision: 'b'.repeat(64) }], [{ ...destination, fields: ['status'] }]]) {
      expect(buildUpdatePayload(form, stored, { webhooks }).fields).toBeNull();
    }
    form.steps[0].fields = [];
    expect(buildUpdatePayload(form, stored, { webhooks: [destination] }).fields).toBeNull();
  });
});
