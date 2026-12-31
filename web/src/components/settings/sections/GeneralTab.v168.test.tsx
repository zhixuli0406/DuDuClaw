import { describe, it, expect, beforeEach, vi } from 'vitest';
import { screen, fireEvent, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { renderWithProviders } from '@/test/render';

const configMock = vi.fn();
const updateConfigMock = vi.fn();
const companyTimezoneMock = vi.fn();
vi.mock('@/lib/api', () => ({
  api: {
    system: {
      backgroundFailures: () => Promise.resolve({ failures: [] }),
      config: () => configMock(),
      companyTimezone: () => companyTimezoneMock(),
      updateConfig: (f: Record<string, unknown>) => updateConfigMock(f),
      autostartStatus: () => Promise.resolve({ supported: false, enabled: false }),
    },
  },
}));

import { GeneralTab } from './GeneralTab';
import { useAuthStore } from '@/stores/auth-store';
import { resetCompanyTimeZone, useCompanyTimeStore } from '@/lib/company-time';

beforeEach(() => {
  vi.clearAllMocks();
  resetCompanyTimeZone();
  companyTimezoneMock.mockResolvedValue({ timezone: null, status: 'unset', source: null });
  useAuthStore.setState({ user: null } as never);
  updateConfigMock.mockResolvedValue({ success: true, changes: [], restart_required: [] });
});

describe('<GeneralTab> dashboard public URL (RM-129)', () => {
  it('loads, validates and saves [dashboard] public_url for admins', async () => {
    useAuthStore.setState({ user: { id: 'admin', role: 'admin' } } as never);
    configMock.mockResolvedValue({ config: '[dashboard]\npublic_url = "https://example.com/"\n' });
    renderWithProviders(<GeneralTab />);
    const input = await screen.findByPlaceholderText('https://example.com/agents/');
    await waitFor(() => expect(input).toHaveValue('https://example.com/'));

    fireEvent.change(input, { target: { value: 'https://example.com/agents?x=1' } });
    expect(await screen.findByRole('alert')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await new Promise((r) => setTimeout(r, 20));
    expect(updateConfigMock).not.toHaveBeenCalled();

    fireEvent.change(input, { target: { value: 'http://dashboard.example/agents' } });
    expect(await screen.findByRole('alert')).toHaveTextContent('HTTPS');
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    expect(updateConfigMock).not.toHaveBeenCalled();

    fireEvent.change(input, { target: { value: ' https://example.com/agents/ ' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(updateConfigMock).toHaveBeenCalledWith({ dashboard: { public_url: 'https://example.com/agents/' } }));
  });

  it('hides the field from non-admins', async () => {
    configMock.mockResolvedValue({ config: '[dashboard]\npublic_url = "https://example.com/"\n' });
    renderWithProviders(<GeneralTab />);
    await waitFor(() => expect(configMock).toHaveBeenCalled());
    expect(screen.queryByPlaceholderText('https://example.com/agents/')).not.toBeInTheDocument();
  });
});

describe('<GeneralTab> v1.68', () => {
  it('keeps migrated log and rotation controls out of common settings and does not rewrite them', async () => {
    // `[redaction] level` and `[tick] strategy` used to win the unanchored regex.
    configMock.mockResolvedValue({
      config: '[redaction]\nlevel = "trace"\n\n[general]\nlog_level = "warn"\n\n[tick]\nstrategy = "aggressive"\n\n[rotation]\nstrategy = "round_robin"\n',
    });
    renderWithProviders(<GeneralTab />);
    await waitFor(() => expect(configMock).toHaveBeenCalled());
    expect(screen.queryByRole('combobox', { name: 'Log Level' })).not.toBeInTheDocument();
    expect(screen.queryByRole('combobox', { name: 'Account Rotation Strategy' })).not.toBeInTheDocument();
    // Saving without edits sends nothing — proving the loaded values match.
    fireEvent.click(await screen.findByRole('button', { name: 'Save' }));
    await new Promise((r) => setTimeout(r, 20));
    expect(updateConfigMock).not.toHaveBeenCalled();
  });
});

describe('<GeneralTab> external approval URL', () => {
  it('loads the workbench, validates edits and saves or clears only its URL', async () => {
    useAuthStore.setState({ user: { id: 'admin', role: 'admin' } } as never);
    configMock.mockResolvedValue({
      config: '[dashboard]\npublic_url = "https://dashboard.example"\n[approval]\nexternal_url = "https://workbench.example/old"\n',
    });
    renderWithProviders(<GeneralTab />);
    const input = await screen.findByRole('textbox', { name: 'External approval URL' });
    const save = screen.getByRole('button', { name: 'Save' });
    await waitFor(() => expect(input).toHaveValue('https://workbench.example/old'));

    for (const url of [
      'http://workbench.example/review', 'https://user:pass@workbench.example',
      'https://workbench.example/%2e', 'https://workbench.example/review?',
      'https://workbench.example/with space', ' https://workbench.example/review',
    ]) {
      fireEvent.change(input, { target: { value: url } });
      expect(screen.getByRole('alert')).toHaveTextContent('HTTPS');
      fireEvent.click(save);
      expect(updateConfigMock).not.toHaveBeenCalled();
    }

    fireEvent.change(input, { target: { value: 'http://127.0.0.2:8080/review' } });
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    fireEvent.change(input, { target: { value: 'https://workbench.example/new' } });
    fireEvent.click(save);
    await waitFor(() => expect(updateConfigMock).toHaveBeenCalledWith({
      approval: { external_url: 'https://workbench.example/new' },
    }));
    await waitFor(() => expect(input).toBeEnabled());
    fireEvent.change(input, { target: { value: '' } });
    fireEvent.click(save);
    await waitFor(() => expect(updateConfigMock).toHaveBeenLastCalledWith({ approval: { external_url: '' } }));
  });

  it('keeps the workbench setting hidden from non-admins', async () => {
    useAuthStore.setState({ user: { id: 'manager', role: 'manager' } } as never);
    configMock.mockResolvedValue({ config: '[approval]\nexternal_url = "https://workbench.example"\n' });
    renderWithProviders(<GeneralTab />);
    await waitFor(() => expect(configMock).toHaveBeenCalled());
    expect(screen.queryByRole('textbox', { name: 'External approval URL' })).not.toBeInTheDocument();
  });
});

describe('<GeneralTab> v1.87 controls', () => {
  beforeEach(() => useAuthStore.setState({ user: { id: 'admin', role: 'admin' } } as never));

  it('loads and saves task, own-history and process switches; warns for the deprecated value', async () => {
    configMock.mockResolvedValue({ config: '[dashboard]\ntask_entries = false\nemployee_tasks = true\n\n[people]\nown_channel_history = true\n\n[thinking]\npersist = true\n' });
    renderWithProviders(<GeneralTab />);
    const tasks = await screen.findByRole('switch', { name: 'Task features' });
    expect(screen.getByText(/old employee task-entry setting is deprecated/i))
      .toHaveAttribute('role', 'status');
    fireEvent.click(tasks);
    fireEvent.click(screen.getByRole('switch', { name: 'Show my messaging conversations' }));
    fireEvent.click(screen.getByRole('switch', { name: 'Save WebChat work process' }));
    fireEvent.click(screen.getByRole('switch', { name: 'Write tasks back to WebChat' }));
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(updateConfigMock).toHaveBeenCalledWith({
      dashboard: { task_entries: true, task_webchat_writeback: false }, people: { own_channel_history: false }, thinking: { persist: false },
    }));
  });

  it('keeps all policy switches out of non-admin settings', async () => {
    useAuthStore.setState({ user: { id: 'employee', role: 'employee' } } as never);
    configMock.mockResolvedValue({ config: '' });
    renderWithProviders(<GeneralTab />);
    await waitFor(() => expect(configMock).toHaveBeenCalled());
    expect(screen.queryByRole('switch', { name: 'Task features' })).not.toBeInTheDocument();
    expect(screen.queryByRole('switch', { name: 'Show my messaging conversations' })).not.toBeInTheDocument();
    expect(screen.queryByRole('switch', { name: 'Save WebChat work process' })).not.toBeInTheDocument();
    expect(screen.queryByRole('switch', { name: 'Write tasks back to WebChat' })).not.toBeInTheDocument();
  });

  it('shows the own-history risk notice and saves re-enabling through config update', async () => {
    configMock.mockResolvedValue({ config: '[people]\nown_channel_history = false\n' });
    renderWithProviders(<GeneralTab />);
    const historySwitch = await screen.findByRole('switch', { name: 'Show my messaging conversations' });
    expect(screen.queryByText(/Turning it back on restores eligible employees/)).not.toBeInTheDocument();
    await userEvent.click(historySwitch);
    expect(await screen.findByText(/Turning it back on restores eligible employees/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(updateConfigMock).toHaveBeenCalledWith({ people: { own_channel_history: true } }));
  });
});

describe('<GeneralTab> memory language (RM-178)', () => {
  it('loads the memory language and saves only the changed memory key', async () => {
    const user = userEvent.setup();
    useAuthStore.setState({ user: { id: 'admin', role: 'admin' } } as never);
    configMock.mockResolvedValue({ config: '[general]\ndefault_language = "en"\n[memory]\nlanguage = "zh-TW"\n' });
    renderWithProviders(<GeneralTab />);
    const select = await screen.findByRole('combobox', { name: 'Memory language' });
    await waitFor(() => expect(select).toHaveTextContent('Traditional Chinese'));
    await user.click(select);
    await user.click(await screen.findByRole('option', { name: 'Follow reply language' }));
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(updateConfigMock).toHaveBeenCalledWith({ memory: { language: 'auto' } }));
  });

  it('disables memory language for non-admins', async () => {
    configMock.mockResolvedValue({ config: '' });
    renderWithProviders(<GeneralTab />);
    expect(await screen.findByRole('combobox', { name: 'Memory language' })).toBeDisabled();
  });
});


describe('<GeneralTab> company time zone (RM-222)', () => {
  beforeEach(() => {
    useAuthStore.setState({ user: { id: 'admin', role: 'admin' } } as never);
  });

  it('loads the stored value and sends only the changed company zone', async () => {
    configMock.mockResolvedValue({ config: '[general]\ncompany_timezone = "Asia/Taipei"\n' });
    companyTimezoneMock.mockResolvedValue({ timezone: 'Asia/Tokyo', status: 'set', source: null });
    renderWithProviders(<GeneralTab />);
    const input = screen.getByRole('combobox', { name: 'Company time zone' });
    await waitFor(() => expect(input).toHaveValue('Asia/Taipei'));
    fireEvent.change(input, { target: { value: 'Asia/Tokyo' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(updateConfigMock).toHaveBeenCalledWith({ company_timezone: 'Asia/Tokyo' }));
    await waitFor(() => expect(companyTimezoneMock).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(useCompanyTimeStore.getState().zone).toBe('Asia/Tokyo'));
  });

  it('clears the stored zone with an empty string', async () => {
    configMock.mockResolvedValue({ config: '[general]\ncompany_timezone = "Asia/Taipei"\n' });
    renderWithProviders(<GeneralTab />);
    await waitFor(() => expect(screen.getByRole('combobox', { name: 'Company time zone' })).toHaveValue('Asia/Taipei'));
    fireEvent.click(screen.getByRole('button', { name: 'Clear' }));
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(updateConfigMock).toHaveBeenCalledWith({ company_timezone: '' }));
    await waitFor(() => expect(companyTimezoneMock).toHaveBeenCalledTimes(1));
  });

  it('confirms the automatically detected value even when unchanged', async () => {
    configMock.mockResolvedValue({ config: '[general]\ncompany_timezone = "Asia/Taipei"\ncompany_timezone_source = "detected_at_upgrade"\n' });
    companyTimezoneMock.mockResolvedValue({ timezone: 'Asia/Taipei', status: 'set', source: null });
    renderWithProviders(<GeneralTab />);
    expect(await screen.findByText('Filled in automatically from this host’s time zone. Please confirm.')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Confirm' }));
    await waitFor(() => expect(updateConfigMock).toHaveBeenCalledWith({ company_timezone: 'Asia/Taipei' }));
    await waitFor(() => expect(companyTimezoneMock).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Confirm' })).not.toBeInTheDocument());
  });

  it('explains the fallback when the company zone is unset', async () => {
    configMock.mockResolvedValue({ config: '' });
    renderWithProviders(<GeneralTab />);
    expect(await screen.findByText('Not set: new schedules use UTC. Times on screen follow each person’s computer time zone.')).toBeInTheDocument();
  });

  it('shows an invalid stored value and rejects an unknown selection', async () => {
    configMock.mockResolvedValue({ config: '[general]\ncompany_timezone = "Not/AZone"\n' });
    renderWithProviders(<GeneralTab />);
    expect(await screen.findByText('The current setting is invalid. Please choose a time zone again.')).toBeInTheDocument();
    fireEvent.change(screen.getByRole('combobox', { name: 'Company time zone' }), { target: { value: 'Still/Invalid' } });
    expect(screen.queryByText('The current setting is invalid. Please choose a time zone again.')).not.toBeInTheDocument();
    expect(screen.getByText('Choose a time zone from the list.')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    expect(updateConfigMock).not.toHaveBeenCalled();
  });

  it('disables changes and confirmation for non-admins', async () => {
    useAuthStore.setState({ user: null } as never);
    configMock.mockResolvedValue({ config: '[general]\ncompany_timezone = "Asia/Taipei"\ncompany_timezone_source = "detected_at_upgrade"\n' });
    renderWithProviders(<GeneralTab />);
    await waitFor(() => expect(screen.getByRole('combobox', { name: 'Company time zone' })).toHaveValue('Asia/Taipei'));
    expect(screen.getByRole('combobox', { name: 'Company time zone' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Clear' })).toBeDisabled();
    expect(screen.queryByRole('button', { name: 'Confirm' })).not.toBeInTheDocument();
  });
});


describe('GeneralTab load and save protection', () => {
  beforeEach(() => useAuthStore.setState({ user: { id: 'admin', role: 'admin' } } as never));
  it('disables switches and Save before a successful load, including after a failure', async () => {
    configMock.mockRejectedValue(new Error('offline'));
    renderWithProviders(<GeneralTab />);
    expect(screen.getByRole('button', { name: 'Save' })).toBeDisabled();
    await screen.findByRole('alert');
    for (const control of screen.getAllByRole('switch')) {
      expect(control).toHaveAttribute('aria-disabled', 'true');
      fireEvent.click(control);
    }
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    expect(updateConfigMock).not.toHaveBeenCalled();
  });
  it('restores loaded switch values after a rejected save', async () => {
    configMock.mockResolvedValue({ config: '[dashboard]\ntask_entries = true\n[people]\nown_channel_history = false\n[thinking]\npersist = false\n' });
    updateConfigMock.mockRejectedValue(new Error('refused'));
    renderWithProviders(<GeneralTab />);
    await waitFor(() => expect(screen.getByRole('switch', { name: 'Task features' })).toBeChecked());
    for (const control of screen.getAllByRole('switch')) fireEvent.click(control);
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await screen.findByRole('alert');
    expect(screen.getByRole('switch', { name: 'Task features' })).toBeChecked();
    expect(screen.getByRole('switch', { name: 'Show my messaging conversations' })).not.toBeChecked();
    expect(screen.getByRole('switch', { name: 'Save WebChat work process' })).not.toBeChecked();
    expect(screen.getByRole('switch', { name: 'Write tasks back to WebChat' })).toBeChecked();
  });
});


describe('GeneralTab default-on relaxations', () => {
  beforeEach(() => useAuthStore.setState({ user: { id: 'admin', role: 'admin' } } as never));
  it('defaults on and does not write untouched relaxation keys', async () => {
    configMock.mockResolvedValue({ config: '[general]\nlog_level="info"\n' });
    renderWithProviders(<GeneralTab />);
    await waitFor(() => expect(screen.getByRole('button', { name: 'Save' })).toBeEnabled());
    for (const name of ['Show my messaging conversations', 'Save WebChat work process', 'Write tasks back to WebChat']) {
      expect(screen.getByRole('switch', { name })).toBeChecked();
    }
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    expect(updateConfigMock).not.toHaveBeenCalled();
  });
  it('allows re-enabling without confirmation and sends only the changed key', async () => {
    configMock.mockResolvedValue({ config: '[thinking]\npersist=false\n[dashboard]\ntask_webchat_writeback=false\n' });
    renderWithProviders(<GeneralTab />);
    await waitFor(() => expect(screen.getByRole('button', { name: 'Save' })).toBeEnabled());
    fireEvent.click(screen.getByRole('switch', { name: 'Write tasks back to WebChat' }));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(updateConfigMock).toHaveBeenCalledWith({ dashboard: { task_webchat_writeback: true } }));
  });
});


describe('GeneralTab answer streaming', () => {
  beforeEach(() => useAuthStore.setState({ user: { id: 'admin', role: 'admin' } } as never));
  it('defaults on after loading and sends only the changed webchat key', async () => {
    configMock.mockResolvedValue({ config: '' });
    renderWithProviders(<GeneralTab />);
    const toggle = screen.getByRole('switch', { name: 'Stream replies in web conversations' });
    expect(toggle).toHaveAttribute('aria-disabled', 'true');
    await waitFor(() => expect(toggle).toBeChecked());
    fireEvent.click(toggle);
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(updateConfigMock).toHaveBeenCalledWith({ webchat: { stream_reply: false } }));
  });
  it('disables streaming on a failed load and explains why', async () => {
    configMock.mockRejectedValue(new Error('offline'));
    renderWithProviders(<GeneralTab />);
    await screen.findByText('Settings could not be loaded. Replies will not stream for now.');
    expect(screen.getByRole('switch', { name: 'Stream replies in web conversations' })).toHaveAttribute('aria-disabled', 'true');
  });
  it('disables a mistyped setting instead of displaying the default as active', async () => {
    configMock.mockResolvedValue({ config: '[webchat]\nstream_reply = "true"\n' });
    renderWithProviders(<GeneralTab />);
    await screen.findByText('Settings could not be loaded. Replies will not stream for now.');
    expect(screen.getByRole('switch', { name: 'Stream replies in web conversations' })).not.toBeChecked();
    expect(screen.getByRole('switch', { name: 'Stream replies in web conversations' })).toHaveAttribute('aria-disabled', 'true');
  });
});
