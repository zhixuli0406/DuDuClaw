import { beforeEach, describe, expect, it, vi } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { mockWsClient } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { useAuthStore } from '@/stores/auth-store';
import { RedactionModelChecksCard } from './RedactionModelChecksCard';
import { modelCheckResult, validCanaries } from './redactionModelChecks';

const counts = { checks: 12, residual: 2, canary: 1, unredacted_tool_results: 3 };
const summary = { last_24_hours: counts, last_7_days: { ...counts, checks: 70 }, recent: [], banner: { active: true, incident_id: 'incident-1' }, coverage: 'retained_audit_files' };

beforeEach(() => {
  vi.clearAllMocks();
  useAuthStore.setState({ user: { role: 'admin' } as never });
  mockWsClient.call.mockImplementation((method: string) => {
    if (method === 'redaction.model_checks.summary') return Promise.resolve(summary);
    if (method === 'redaction.canaries.list') return Promise.resolve({ count: 0, ids: [] });
    return Promise.resolve({ ok: true });
  });
});

describe('model checks', () => {
  it('uses Unicode character limits and caps the list at fifty', () => {
    expect(validCanaries(['🙂🙂🙂🙂'])).toBe(true);
    expect(validCanaries(['abc'])).toBe(false);
    expect(validCanaries(['🙂'.repeat(128)])).toBe(true);
    expect(validCanaries(['🙂'.repeat(129)])).toBe(false);
    expect(validCanaries(Array(51).fill('fake'))).toBe(false);
    expect(validCanaries([])).toBe(true);
  });
  it('distinguishes a stopped turn from an audit-only match', () => {
    const event = { event: 'canary_leak', canary: 1, residual: 0 };
    expect(modelCheckResult({ ...event, action: 'stop' } as never)).toBe('blocked');
    expect(modelCheckResult({ ...event, action: 'audit' } as never)).toBe('canaryFound');
  });
  it('does not request Admin data for employees', () => {
    useAuthStore.setState({ user: { role: 'employee' } as never });
    renderWithProviders(<RedactionModelChecksCard enabled />);
    expect(mockWsClient.call).not.toHaveBeenCalled();
    expect(screen.queryByText('Outgoing checks')).not.toBeInTheDocument();
  });
  it('switches periods and acknowledges the exact incident, then re-reads it', async () => {
    renderWithProviders(<RedactionModelChecksCard enabled />);
    expect(await screen.findByText('12')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Last 7 days' }));
    expect(screen.getByText('70')).toBeInTheDocument();
    mockWsClient.call.mockImplementation((method: string) => Promise.resolve(method === 'redaction.model_checks.summary' ? { ...summary, banner: { active: false, incident_id: 'incident-1' } } : { ok: true }));
    await userEvent.click(screen.getByRole('button', { name: 'Mark handled' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('redaction.canaries.acknowledge', { incident_id: 'incident-1' }));
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Mark handled' })).not.toBeInTheDocument());
  });
  it('keeps the banner when acknowledgment fails', async () => {
    renderWithProviders(<RedactionModelChecksCard enabled />);
    await screen.findByRole('button', { name: 'Mark handled' });
    mockWsClient.call.mockImplementation((method: string) => method === 'redaction.canaries.acknowledge' ? Promise.reject(new Error('stale')) : Promise.resolve(summary));
    await userEvent.click(screen.getByRole('button', { name: 'Mark handled' }));
    expect(await screen.findByText('The change could not be confirmed. Refresh and try again.')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Mark handled' })).toBeInTheDocument();
  });
  it('shows read errors instead of healthy zero counts, including while off', async () => {
    mockWsClient.call.mockRejectedValue(new Error('offline'));
    renderWithProviders(<RedactionModelChecksCard enabled={false} />);
    expect(await screen.findByText('Outgoing checks could not be loaded. Please refresh.')).toBeInTheDocument();
    expect(screen.queryByText('Checked payloads')).not.toBeInTheDocument();
    expect(screen.getByText(/De-identification is off/)).toBeInTheDocument();
  });
  it('shows only identifiers and replaces write-only values without retaining them', async () => {
    const id = 'a'.repeat(64);
    let saved = false;
    mockWsClient.call.mockImplementation((method: string) => {
      if (method === 'redaction.model_checks.summary') return Promise.resolve(summary);
      if (method === 'redaction.canaries.list') return Promise.resolve({ count: 1, ids: [id], values: ['PRIVATE-LEGACY-VALUE'] });
      if (method === 'redaction.canaries.set') { saved = true; return Promise.resolve({ ok: true }); }
      return Promise.resolve({ ok: true });
    });
    renderWithProviders(<RedactionModelChecksCard enabled />);
    expect(await screen.findByText(id)).toBeInTheDocument();
    expect(screen.queryByText('PRIVATE-LEGACY-VALUE')).not.toBeInTheDocument();
    const input = screen.getByRole('textbox', { name: 'Replacement test values, one per line' });
    await userEvent.type(input, 'abc');
    expect(screen.getByRole('button', { name: 'Replace all test values' })).toBeDisabled();
    await userEvent.type(input, 'd\nnew-canary');
    await userEvent.click(screen.getByRole('button', { name: 'Replace all test values' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('redaction.canaries.set', { values: ['abcd', 'new-canary'] }));
    await waitFor(() => expect(input).toHaveValue(''));
    expect(saved).toBe(true);
    expect(screen.queryByText('new-canary')).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Clear all test values' }));
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('redaction.canaries.set', { values: [] }));
  });
  it('projects only event metadata, never extra original payload fields', async () => {
    mockWsClient.call.mockImplementation((method: string) => Promise.resolve(method === 'redaction.canaries.list' ? { count: 0, ids: [] } : {
      ...summary, recent: [{ ts: '2026-12-03T01:00:00Z', agent_id: 'helper', source: 'user_input', tool: null, event: 'model_bound_check', residual: 1, canary: 0, action: null, original: 'PRIVATE_ORIGINAL_VALUE' }],
    }));
    renderWithProviders(<RedactionModelChecksCard enabled />);
    expect(await screen.findByText('helper')).toBeInTheDocument();
    expect(screen.queryByText('PRIVATE_ORIGINAL_VALUE')).not.toBeInTheDocument();
  });
});
