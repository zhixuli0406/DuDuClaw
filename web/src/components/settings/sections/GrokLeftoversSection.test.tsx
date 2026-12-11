import '@/test/mocks';
import { mockWsClient } from '@/test/mocks';
import { beforeEach, describe, expect, it } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { renderWithProviders } from '@/test/render';
import { GrokLeftoversSection } from './GrokLeftoversSection';

const TOKEN = Array.from({ length: 32 }, () => 7);

beforeEach(() => {
  mockWsClient.call.mockReset();
  mockWsClient.call.mockImplementation(async (method: string, params: { scan_id?: string; step_up_csrf?: number[] }) => {
    if (method === 'system.grok_leftovers.scan') {
      return {
        scan_id: 'scan-1',
        rows: [{ agent_id: 'writer', kind: 'sessions', counts: { directories: 2, files: 3, bytes: 40 } }],
        total: { directories: 2, files: 3, bytes: 40 },
        memory_unverified: true,
        links_refused: false,
        expires_in_seconds: 300,
      };
    }
    if (method === 'isolation.connector_step_up') {
      return { verified: true, step_up_csrf: TOKEN };
    }
    if (method === 'system.grok_leftovers.purge') {
      return {
        deleted: { directories: 2, files: 3, bytes: 40 },
        complete: true,
        memory_unverified: true,
        links_refused: false,
        audit_failed: false,
        echo: params,
      };
    }
    throw new Error(`unexpected ${method}`);
  });
});

describe('GrokLeftoversSection', () => {
  it('scans counts, confirms with step-up, then shows the purge result', async () => {
    const user = userEvent.setup();
    renderWithProviders(<GrokLeftoversSection />);
    await user.click(screen.getByRole('button', { name: 'Scan old Grok data' }));
    expect(await screen.findByText('2 folders, 3 files, 40 bytes')).toBeVisible();
    expect(screen.getByText('writer: 3 files')).toBeVisible();
    expect(screen.getByText('Workspace memory could not be matched to an employee, so it stays.')).toBeVisible();
    expect(screen.queryByText('scan-1')).toBeNull();

    await user.click(screen.getByRole('button', { name: 'Clear old Grok data' }));
    expect(screen.getByText(/Your own Grok chats are not included/)).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Delete old Grok data' }));

    expect(await screen.findByText('Confirm your identity')).toBeVisible();
    await user.type(screen.getByLabelText('Current password'), 'pw');
    await user.type(screen.getByLabelText('Verification code'), '123456');
    await user.click(screen.getByRole('button', { name: 'Verify and continue' }));

    expect(await screen.findByRole('status')).toHaveTextContent('Removed 2 folders and 3 files (40 bytes).');
    await waitFor(() => {
      const purge = mockWsClient.call.mock.calls.find((call) => call[0] === 'system.grok_leftovers.purge');
      expect(purge?.[1]).toEqual({ scan_id: 'scan-1', step_up_csrf: TOKEN });
    });
    expect(mockWsClient.call.mock.calls.some((call) => call[0] === 'isolation.connector_step_up')).toBe(true);
    expect(screen.queryByText(/could not be recorded/)).toBeNull();
  });

  it('asks only for the current password when the admin has no TOTP', async () => {
    mockWsClient.call.mockImplementation(async (method: string, params: { password?: string; scan_id?: string; step_up_csrf?: number[] }) => {
      if (method === 'system.grok_leftovers.scan') {
        return {
          scan_id: 'scan-password',
          rows: [{ agent_id: 'writer', kind: 'sessions', counts: { directories: 1, files: 1, bytes: 4 } }],
          total: { directories: 1, files: 1, bytes: 4 },
          memory_unverified: false,
          links_refused: false,
          expires_in_seconds: 300,
          totp_configured: false,
        };
      }
      if (method === 'system.grok_leftovers.step_up') {
        return { verified: true, step_up_csrf: TOKEN, step_up: 'password', echo: params };
      }
      if (method === 'system.grok_leftovers.purge') {
        return {
          deleted: { directories: 1, files: 1, bytes: 4 },
          complete: true,
          memory_unverified: false,
          links_refused: false,
          audit_failed: false,
        };
      }
      throw new Error(`unexpected ${method}`);
    });
    const user = userEvent.setup();
    renderWithProviders(<GrokLeftoversSection />);
    await user.click(screen.getByRole('button', { name: 'Scan old Grok data' }));
    expect(await screen.findByText(/no verification code/)).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Clear old Grok data' }));
    expect(screen.queryByLabelText('Verification code')).toBeNull();
    await user.type(screen.getByLabelText('Current password'), 'pw-only');
    await user.click(screen.getByRole('button', { name: 'Delete old Grok data' }));
    expect(await screen.findByRole('status')).toHaveTextContent('Removed 1 folders and 1 files (4 bytes).');
    const stepUp = mockWsClient.call.mock.calls.find((call) => call[0] === 'system.grok_leftovers.step_up');
    expect(stepUp?.[1]).toEqual({ password: 'pw-only' });
    const purge = mockWsClient.call.mock.calls.find((call) => call[0] === 'system.grok_leftovers.purge');
    expect(purge?.[1]).toEqual({ scan_id: 'scan-password', step_up_csrf: TOKEN });
    expect(mockWsClient.call.mock.calls.some((call) => call[0] === 'isolation.connector_step_up')).toBe(false);
  });

  it('shows a warning when the deletion was not recorded', async () => {
    mockWsClient.call.mockImplementation(async (method: string) => {
      if (method === 'system.grok_leftovers.scan') {
        return {
          scan_id: 'scan-1',
          rows: [{ agent_id: 'writer', kind: 'sessions', counts: { directories: 2, files: 3, bytes: 40 } }],
          total: { directories: 2, files: 3, bytes: 40 },
          memory_unverified: false,
          links_refused: false,
          expires_in_seconds: 300,
        };
      }
      if (method === 'isolation.connector_step_up') {
        return { verified: true, step_up_csrf: TOKEN };
      }
      if (method === 'system.grok_leftovers.purge') {
        return {
          deleted: { directories: 2, files: 3, bytes: 40 },
          complete: true,
          memory_unverified: false,
          links_refused: false,
          audit_failed: true,
        };
      }
      throw new Error(`unexpected ${method}`);
    });
    const user = userEvent.setup();
    renderWithProviders(<GrokLeftoversSection />);
    await user.click(screen.getByRole('button', { name: 'Scan old Grok data' }));
    await user.click(await screen.findByRole('button', { name: 'Clear old Grok data' }));
    expect(screen.getByText(/Your own Grok chats are not included/)).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Delete old Grok data' }));
    await user.type(screen.getByLabelText('Current password'), 'pw');
    await user.type(screen.getByLabelText('Verification code'), '123456');
    await user.click(screen.getByRole('button', { name: 'Verify and continue' }));

    expect(await screen.findByText(/could not be recorded/)).toBeVisible();
    expect(screen.getByRole('status')).toHaveTextContent('Removed 2 folders and 3 files (40 bytes).');
  });
});
