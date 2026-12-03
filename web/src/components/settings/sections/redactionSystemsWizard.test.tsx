import { beforeEach, describe, expect, it, vi } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { mockWsClient } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { useAuthStore } from '@/stores/auth-store';
import { RedactionSourceWizard } from './RedactionSourceWizard';
import type { DbSourceSummary } from '@/lib/api';

const db: DbSourceSummary = {
  name: 'crm', label: 'CRM', driver: 'sqlite', allowed_tables: ['people'], max_rows: 100, timeout_ms: 5000,
  url_status: { configured: true, source: 'inline', source_label: 'Configured', writable: true, residue: false },
};
const props = {
  open: true, target: { mode: 'edit' as const, type: 'db' as const, row: db }, toolEgress: {},
  existingSourceNames: [], existingDbNames: ['crm'], grantAgents: [], grantSources: [], onClose: vi.fn(), onSaved: vi.fn(),
};
beforeEach(() => {
  vi.clearAllMocks();
  useAuthStore.setState({ user: { role: 'admin' } as never });
  mockWsClient.call.mockResolvedValue({ success: true, tables: [{ name: 'people', columns: [{ name: 'mobile', type: 'integer' }] }] });
});

describe('data-source step 3 field-name hint', () => {
  it('adds the opt-in profile without replacing existing profiles when finishing', async () => {
    mockWsClient.call.mockImplementation((method: string) => {
      if (method === 'db_sources.test') return Promise.resolve({ success: true, tables: [{ name: 'people', columns: [{ name: 'mobile', type: 'integer' }] }] });
      if (method === 'redaction.get') return Promise.resolve({ profiles: ['taiwan_strict'] });
      if (method === 'redaction.update') return Promise.resolve({ success: true, applied: true, warning: null });
      return Promise.resolve({ success: true });
    });
    renderWithProviders(<RedactionSourceWizard {...props} />);
    await userEvent.click(screen.getByRole('button', { name: 'Next' }));
    await userEvent.click(screen.getByRole('button', { name: 'Test connection' }));
    await userEvent.click(await screen.findByRole('checkbox', { name: 'Protect common field names' }));
    await userEvent.click(screen.getByRole('button', { name: 'Next' }));
    await userEvent.click(screen.getByRole('button', { name: 'Finish' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('redaction.update', { profiles: ['taiwan_strict', 'field_names_tw'] }));
  });

  it('appears only after a successful test and does not enable protection automatically', async () => {
    renderWithProviders(<RedactionSourceWizard {...props} />);
    await userEvent.click(screen.getByRole('button', { name: 'Next' }));
    expect(screen.queryByText(/Possible personal data columns found/)).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Test connection' }));
    expect(await screen.findByText(/Possible personal data columns found: mobile/)).toBeInTheDocument();
    expect(screen.getByRole('checkbox', { name: 'Protect common field names' })).not.toBeChecked();
    expect(mockWsClient.call).not.toHaveBeenCalledWith('redaction.update', expect.anything());
  });
  it('does not offer protection based on a failed test', async () => {
    mockWsClient.call.mockResolvedValue({ success: false, message: 'failed', tables: [] });
    renderWithProviders(<RedactionSourceWizard {...props} />);
    await userEvent.click(screen.getByRole('button', { name: 'Next' }));
    await userEvent.click(screen.getByRole('button', { name: 'Test connection' }));
    await screen.findByText(/failed/);
    expect(screen.queryByRole('checkbox', { name: 'Protect common field names' })).not.toBeInTheDocument();
  });
});
