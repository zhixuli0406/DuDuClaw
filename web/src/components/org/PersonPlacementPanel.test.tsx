import '@/test/mocks';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, screen, waitFor } from '@testing-library/react';
import { renderWithProviders } from '@/test/render';
import { api, type ManagerChangePreview, type OrgChartResult } from '@/lib/api';
import { useAuthStore } from '@/stores/auth-store';
import { PersonPlacementPanel } from './PersonPlacementPanel';

const chart: OrgChartResult = {
  scope: 'admin', scope_valid: true, departments: [{ name: 'Sales' }, { name: 'Finance' }],
  people: [
    { id: 'person', display_name: 'Reader', role: 'employee', department: 'Sales', manager_id: 'old', is_self: false },
    { id: 'old', display_name: 'Old manager', role: 'manager', department: 'Sales', manager_id: null, is_self: false },
    { id: 'new', display_name: 'New manager', role: 'manager', department: 'Finance', manager_id: null, is_self: false },
  ], people_stubs: [], agent_stubs: [],
  agents: [{ name: 'assistant', display_name: 'Assistant', role: 'specialist', kind: 'shared', responsible_user_ids: [] }],
};
const preview: ManagerChangePreview = {
  digest: 'a'.repeat(64),
  call_access: { gained: [{ user_id: 'new', agent_name: 'assistant', level: 'operator' }], lost: [{ user_id: 'old', agent_name: 'assistant', level: 'viewer' }] },
  history_oversight: { enabled: true, gained: [{ viewer_user_id: 'new', user_id: 'person', agent_name: 'assistant' }], lost: [] },
  department: { before: 'Sales', after: 'Sales', approval_routing_note: '' },
};
const onChanged = vi.fn();
const confirmButton = () => screen.getByRole('button', { name: 'Confirm adjustment' });
const chooseManager = (value = 'new') => fireEvent.change(screen.getByLabelText('New direct manager'), { target: { value } });
function renderPanel(draft?: { manager: string; nonce: number }) {
  return renderWithProviders(<PersonPlacementPanel person={chart.people[0]} chart={chart} draft={draft} onChanged={onChanged} />);
}
beforeEach(() => {
  vi.restoreAllMocks();
  onChanged.mockClear();
  useAuthStore.setState({ user: { id: 'admin', role: 'admin', status: 'active' } } as never);
  vi.spyOn(api.users, 'managerChangePreview').mockResolvedValue(preview);
  vi.spyOn(api.users, 'update').mockResolvedValue({ status: 'ok' });
});

describe('person placement impact preview', () => {
  it('previews a selection and only writes the reviewed fields and digest after confirmation', async () => {
    renderPanel();
    expect(confirmButton()).toBeDisabled();
    expect(api.users.managerChangePreview).not.toHaveBeenCalled();
    chooseManager();
    await waitFor(() => expect(confirmButton()).toBeEnabled());
    expect(api.users.managerChangePreview).toHaveBeenLastCalledWith({ user_id: 'person', manager_user_id: 'new' });
    expect(screen.getByText('2 gained, 1 lost')).toBeInTheDocument();
    expect(screen.getByText('New manager can call Assistant (operator)')).toBeInTheDocument();
    expect(screen.getByText('New manager can view conversations between Reader and Assistant')).toBeInTheDocument();
    expect(api.users.update).not.toHaveBeenCalled();
    fireEvent.click(confirmButton());
    await waitFor(() => expect(onChanged).toHaveBeenCalledOnce());
    expect(api.users.update).toHaveBeenCalledExactlyOnceWith({ user_id: 'person', manager_user_id: 'new', preview_digest: preview.digest });
  });

  it('previews a drag draft without writing and cancels back to the original values', async () => {
    renderPanel({ manager: 'new', nonce: 1 });
    await waitFor(() => expect(confirmButton()).toBeEnabled());
    expect(api.users.update).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(screen.getByLabelText('New direct manager')).toHaveValue('old');
    expect(confirmButton()).toBeDisabled();
    expect(api.users.update).not.toHaveBeenCalled();
  });

  it('preserves explicit manager and department clearing between preview and confirm', async () => {
    renderPanel();
    chooseManager('');
    fireEvent.change(screen.getByLabelText('New department'), { target: { value: '' } });
    await waitFor(() => expect(confirmButton()).toBeEnabled());
    const fields = { user_id: 'person', manager_user_id: null, department: '' };
    expect(api.users.managerChangePreview).toHaveBeenLastCalledWith(fields);
    fireEvent.click(confirmButton());
    await waitFor(() => expect(api.users.update).toHaveBeenCalledWith({ ...fields, preview_digest: preview.digest }));
  });

  it('refuses a stale digest and requires confirmation of the recomputed preview', async () => {
    let resolve!: (value: ManagerChangePreview) => void;
    vi.mocked(api.users.managerChangePreview).mockResolvedValueOnce(preview).mockImplementationOnce(() => new Promise(r => { resolve = r; }));
    vi.mocked(api.users.update).mockRejectedValueOnce({ code: 'manager_preview_stale' });
    renderPanel({ manager: 'new', nonce: 1 });
    await waitFor(() => expect(confirmButton()).toBeEnabled());
    fireEvent.click(confirmButton());
    expect(await screen.findByText(/Permissions have changed/)).toBeInTheDocument();
    await waitFor(() => expect(api.users.managerChangePreview).toHaveBeenCalledTimes(2));
    expect(confirmButton()).toBeDisabled();
    const fresh = { ...preview, digest: 'b'.repeat(64) };
    await act(async () => resolve(fresh));
    await waitFor(() => expect(confirmButton()).toBeEnabled());
    expect(api.users.update).toHaveBeenCalledTimes(1);
    expect(onChanged).not.toHaveBeenCalled();
    fireEvent.click(confirmButton());
    await waitFor(() => expect(api.users.update).toHaveBeenLastCalledWith({ user_id: 'person', manager_user_id: 'new', preview_digest: fresh.digest }));
    await waitFor(() => expect(onChanged).toHaveBeenCalledOnce());
  });

  it('ignores a late preview for an earlier selection', async () => {
    let resolve!: (value: ManagerChangePreview) => void;
    vi.mocked(api.users.managerChangePreview).mockImplementationOnce(() => new Promise(r => { resolve = r; }))
      .mockResolvedValueOnce({ ...preview, digest: 'b'.repeat(64) });
    renderPanel();
    chooseManager();
    await waitFor(() => expect(api.users.managerChangePreview).toHaveBeenCalledTimes(1));
    expect(confirmButton()).toBeDisabled();
    chooseManager('');
    await waitFor(() => expect(confirmButton()).toBeEnabled());
    await act(async () => resolve(preview));
    fireEvent.click(confirmButton());
    await waitFor(() => expect(api.users.update).toHaveBeenCalledWith({ user_id: 'person', manager_user_id: null, preview_digest: 'b'.repeat(64) }));
  });

  it('invalidates a ready preview immediately when either target changes', async () => {
    renderPanel({ manager: 'new', nonce: 1 });
    await waitFor(() => expect(confirmButton()).toBeEnabled());
    vi.mocked(api.users.managerChangePreview).mockImplementation(() => new Promise(() => {}));
    fireEvent.change(screen.getByLabelText('New department'), { target: { value: 'Finance' } });
    expect(confirmButton()).toBeDisabled();
    expect(api.users.update).not.toHaveBeenCalled();
  });

  it('hides conversation oversight when disabled and explains a no-impact change', async () => {
    vi.mocked(api.users.managerChangePreview).mockResolvedValue({ ...preview, call_access: { gained: [], lost: [] }, history_oversight: { enabled: false, gained: [], lost: [] } });
    renderPanel({ manager: 'new', nonce: 1 });
    expect(await screen.findByText('No changes to other people’s permissions.')).toBeInTheDocument();
    expect(screen.queryByText('Changes to conversation history access')).not.toBeInTheDocument();
  });

  it.each(['employee', 'manager'] as const)('hides editing for %s', role => {
    useAuthStore.setState({ user: { id: role, role, status: 'active' } } as never);
    renderPanel({ manager: 'new', nonce: 1 });
    expect(screen.queryByLabelText('New direct manager')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Confirm adjustment' })).not.toBeInTheDocument();
    expect(api.users.managerChangePreview).not.toHaveBeenCalled();
    expect(api.users.update).not.toHaveBeenCalled();
  });

  it('removes the editor when admin permission is revoked during preview', async () => {
    let resolve!: (value: ManagerChangePreview) => void;
    vi.mocked(api.users.managerChangePreview).mockImplementationOnce(() => new Promise(r => { resolve = r; }));
    renderPanel({ manager: 'new', nonce: 1 });
    await waitFor(() => expect(api.users.managerChangePreview).toHaveBeenCalledOnce());
    act(() => useAuthStore.setState({ user: { id: 'admin', role: 'employee', status: 'active' } } as never));
    await act(async () => resolve(preview));
    expect(screen.queryByRole('button', { name: 'Confirm adjustment' })).not.toBeInTheDocument();
    expect(api.users.update).not.toHaveBeenCalled();
  });

  it.each([
    ['manager_cycle', /cannot report to themselves/],
    ['manager_too_deep', /at most 8 levels/],
    ['manager_role', /must be a manager or admin/],
    ['manager_not_found', /manager was not found/],
    ['manager_inactive', /manager is suspended/],
    ['permission_denied', /do not have permission/],
    ['internal_error', /Unable to preview or apply/],
  ])('explains %s without showing raw backend text', async (code, message) => {
    vi.mocked(api.users.managerChangePreview).mockRejectedValueOnce({ code, message: 'internal backend details' });
    renderPanel({ manager: 'new', nonce: 1 });
    expect(await screen.findByRole('alert')).toHaveTextContent(message);
    expect(screen.queryByText('internal backend details')).not.toBeInTheDocument();
    expect(confirmButton()).toBeDisabled();
    fireEvent.click(screen.getByRole('button', { name: 'Preview again' }));
    await waitFor(() => expect(confirmButton()).toBeEnabled());
  });

  it('invalidates the preview on a failed save and allows a fresh retry', async () => {
    vi.mocked(api.users.update).mockRejectedValueOnce(new Error('network internals'));
    renderPanel({ manager: 'new', nonce: 1 });
    await waitFor(() => expect(confirmButton()).toBeEnabled());
    fireEvent.click(confirmButton());
    expect(await screen.findByRole('alert')).toHaveTextContent('Unable to preview or apply');
    expect(confirmButton()).toBeDisabled();
    expect(onChanged).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Preview again' }));
    await waitFor(() => expect(confirmButton()).toBeEnabled());
  });

  it('disables fields and prevents duplicate confirmation while saving', async () => {
    let resolve!: (value: { status: string }) => void;
    vi.mocked(api.users.update).mockImplementationOnce(() => new Promise(r => { resolve = r; }));
    renderPanel({ manager: 'new', nonce: 1 });
    await waitFor(() => expect(confirmButton()).toBeEnabled());
    fireEvent.click(confirmButton());
    expect(screen.getByRole('button', { name: 'Applying adjustment…' })).toBeDisabled();
    expect(screen.getByLabelText('New direct manager')).toBeDisabled();
    expect(screen.getByLabelText('New department')).toBeDisabled();
    await act(async () => resolve({ status: 'ok' }));
    expect(api.users.update).toHaveBeenCalledOnce();
  });
});
