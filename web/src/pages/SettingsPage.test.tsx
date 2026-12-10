import { describe, it, expect, beforeEach } from 'vitest';
import { screen, fireEvent, waitFor } from '@testing-library/react';
import { renderWithProviders } from '@/test/render';
import { mockWsClient } from '@/test/mocks';
import { useAuthStore } from '@/stores/auth-store';
import { useSystemStore } from '@/stores/system-store';
import { SettingsPage } from './SettingsPage';

// Sections fire RPCs on mount (system.config, redaction.get, …); a broad
// resolved-empty mock keeps them quiet so we can smoke-test the shell + rail.
describe('SettingsPage', () => {
  beforeEach(() => {
    mockWsClient.call.mockResolvedValue({});
    useAuthStore.setState({ user: { id: 'admin', username: 'admin', display_name: 'Admin', role: 'admin' } } as never);
  });

  it('renders the settings rail with the General tab active by default', () => {
    renderWithProviders(<SettingsPage />);
    // "General" reads both as a rail item and the active panel's title.
    expect(screen.getAllByText('General').length).toBeGreaterThan(0);
    expect(screen.getByRole('tab', { name: /Advanced/i })).toBeInTheDocument();
    expect(screen.queryByRole('tab', { name: /^System$/i })).not.toBeInTheDocument();
    expect(screen.queryByRole('combobox', { name: 'Log Level' })).not.toBeInTheDocument();
    expect(screen.getByRole('link', { name: 'Log Level' })).toHaveAttribute('href', '/app/system/settings/advanced#logging');
  });

  it('hides advanced and company tabs for a non-admin even when rendered directly', () => {
    useAuthStore.setState({ user: { id: 'employee', username: 'employee', display_name: 'Employee', role: 'employee' } } as never);
    renderWithProviders(<SettingsPage />);
    expect(screen.queryByRole('tab', { name: /Advanced/i })).not.toBeInTheDocument();
    expect(screen.queryByRole('link', { name: 'Log Level' })).not.toBeInTheDocument();
  });

  it('switches to the Account panel when its rail item is clicked', async () => {
    renderWithProviders(<SettingsPage />);
    fireEvent.click(screen.getByRole('tab', { name: /Account/i }));
    // The Account panel renders its title (settings.account.title).
    await waitFor(() => {
      expect(screen.getByText('Account & Password')).toBeInTheDocument();
    });
  });
});

// Both editions use this same settings rail; the invitation tab is Admin-only.
it('shows the invitation tab with the 1.80.0 badge and opens its editor', async () => {
  useAuthStore.setState({ user: { id: 'admin', role: 'admin' } as never });
  useSystemStore.setState({ status: { version: '1.80.0' } as never });
  mockWsClient.call.mockImplementation(async (method: string) => {
    if (method === 'invitation.get') return { locale: 'en', content: { opening: 'Welcome', steps: 'Set a password', examples: ['A', 'B', 'C'], course_url: '' } };
    if (method === 'invitation.preview') return { subject: 'Welcome', html: '<p>Welcome</p>', text: 'Welcome', examples: ['A', 'B', 'C'] };
    return {};
  });
  renderWithProviders(<SettingsPage />);
  const tab = screen.getByRole('tab', { name: /Invitation email/i });
  expect(tab).toHaveTextContent('New');
  fireEvent.click(tab);
  expect(await screen.findByLabelText('Opening text')).toHaveValue('Welcome');
  expect(mockWsClient.call).toHaveBeenCalledWith('invitation.get', { locale: 'en' });
});

it('hides invitation settings from a manager', () => {
  useAuthStore.setState({ user: { id: 'manager', role: 'manager' } as never });
  mockWsClient.call.mockResolvedValue({});
  renderWithProviders(<SettingsPage />);
  expect(screen.queryByRole('tab', { name: /Invitation email/i })).not.toBeInTheDocument();
});

import { OwnerAskSettings } from '@/components/settings/sections/OwnerAskSettings';
import { readOwnerAskSettings, writeOwnerAskSettings } from '@/components/settings/sections/owner-ask-config';

const ownerAskRaw = '[general]\nname = "keep"\n\n[owner_ask]\nenabled = true\ndefault_wait_mins = 30\nmin_wait_mins = 5\nmax_wait_mins = 1440\ntimeout_action = "pause"\npresence_window_mins = 60\n\n[other]\nenabled = false\n';
describe('SettingsPage owner ask section', () => {
  beforeEach(() => {
    useAuthStore.setState({ user: { id: 'admin', role: 'admin' } as never });
    mockWsClient.call.mockImplementation(async (method: string) => {
      if (method === 'config.raw.get') return { content: ownerAskRaw, hash: 'config-hash' };
      if (method === 'config.raw.set') return { success: true, restart_required: [] };
      return {};
    });
  });
  it('opens AI questions from the advanced settings catalog', async () => {
    renderWithProviders(<SettingsPage />);
    fireEvent.click(screen.getByRole('tab', { name: /Advanced/i }));
    fireEvent.click(await screen.findByRole('button', { name: 'AI questions' }));
    expect(await screen.findByLabelText('Default wait (minutes)')).toHaveValue(30);
  });
  it('requires acknowledgement before widening timeout handling and commits with its hash', async () => {
    renderWithProviders(<OwnerAskSettings />);
    const action = await screen.findByLabelText('When time runs out');
    fireEvent.change(action, { target: { value: 'default' } });
    const save = screen.getByRole('button', { name: 'Save' });
    expect(save).toBeDisabled();
    fireEvent.click(screen.getByLabelText('I understand'));
    expect(save).not.toBeDisabled();
    fireEvent.click(save);
    await waitFor(() => expect(mockWsClient.call).toHaveBeenCalledWith('config.raw.set', {
      file: 'config', base_hash: 'config-hash',
      content: writeOwnerAskSettings(ownerAskRaw, { ...readOwnerAskSettings(ownerAskRaw), timeout_action: 'default' }),
    }));
    expect(await screen.findByText('Settings saved.')).toBeInTheDocument();
  });
  it('validates wait ordering and positive whole minutes', async () => {
    renderWithProviders(<OwnerAskSettings />);
    const min = await screen.findByLabelText('Minimum wait (minutes)');
    fireEvent.change(min, { target: { value: '31' } });
    expect(screen.getByRole('alert')).toHaveTextContent('minimum ≤ default ≤ maximum');
    expect(screen.getByRole('button', { name: 'Save' })).toBeDisabled();
    fireEvent.change(min, { target: { value: '0' } });
    expect(screen.getByRole('button', { name: 'Save' })).toBeDisabled();
  });
  it('refuses writes without a loaded hash and offers retry', async () => {
    mockWsClient.call.mockResolvedValue({ content: ownerAskRaw });
    renderWithProviders(<OwnerAskSettings />);
    expect(await screen.findByRole('alert')).toHaveTextContent('Settings could not be read');
    expect(screen.queryByRole('button', { name: 'Save' })).not.toBeInTheDocument();
  });
  it('reports a concurrent edit and keeps unsaved input for review', async () => {
    renderWithProviders(<OwnerAskSettings />);
    const input = await screen.findByLabelText('Default wait (minutes)');
    fireEvent.change(input, { target: { value: '40' } });
    mockWsClient.call.mockRejectedValue(new Error('changed since opened'));
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Someone may have changed');
    expect(input).toHaveValue(40);
  });
  it('does not load or render admin settings for other roles', () => {
    useAuthStore.setState({ user: { id: 'manager', role: 'manager' } as never });
    const count = mockWsClient.call.mock.calls.length;
    renderWithProviders(<OwnerAskSettings />);
    expect(screen.queryByLabelText('Default wait (minutes)')).not.toBeInTheDocument();
    expect(mockWsClient.call.mock.calls).toHaveLength(count);
  });
  it('preserves unrelated settings and unknown owner ask keys', () => {
    const updated = writeOwnerAskSettings(ownerAskRaw, { ...readOwnerAskSettings(ownerAskRaw), default_wait_mins: 40 });
    expect(updated).toContain('[general]\nname = "keep"');
    expect(updated).toContain('presence_window_mins = 60');
    expect(updated).toContain('[other]\nenabled = false');
    expect(updated).toContain('default_wait_mins = 40');
    expect(() => writeOwnerAskSettings('owner_ask = { enabled = true }', readOwnerAskSettings(''))).toThrow();
  });
});

it('uses safe timeout defaults for malformed owner ask policy values', () => {
  expect(readOwnerAskSettings('').timeout_action).toBe('default');
  expect(readOwnerAskSettings('[owner_ask]\ntimeout_action = {}').timeout_action).toBe('pause');
  expect(readOwnerAskSettings('[owner_ask]\ntimeout_action = "invalid"').timeout_action).toBe('pause');
});
