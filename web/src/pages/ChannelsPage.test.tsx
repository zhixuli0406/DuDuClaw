import { describe, it, expect, vi, beforeEach } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { mockWsClient } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { ChannelsPage } from './ChannelsPage';
import { useConnectionStore } from '@/stores/connection-store';
import { useSystemStore } from '@/stores/system-store';
import { useAuthStore } from '@/stores/auth-store';

beforeEach(() => {
  vi.clearAllMocks();
  useConnectionStore.setState({ state: 'authenticated' as never, error: null });
});

describe('ChannelsPage', () => {
  it('renders channel list heading', () => {
    mockWsClient.call.mockResolvedValue({ channels: [] });
    renderWithProviders(<ChannelsPage />);

    expect(screen.getByText('Channel Management')).toBeInTheDocument();
  });

  it('shows empty state when no channels', async () => {
    mockWsClient.call.mockResolvedValue({ channels: [] });
    renderWithProviders(<ChannelsPage />);

    expect(
      await screen.findByText('No channels configured yet')
    ).toBeInTheDocument();
  });

  it('shows channels returned by API', async () => {
    mockWsClient.call.mockResolvedValue({
      channels: [
        { name: 'telegram', connected: true, last_connected: null, error: null },
        { name: 'line', connected: false, last_connected: null, error: 'Token expired' },
      ],
    });

    renderWithProviders(<ChannelsPage />);

    expect(await screen.findByText('telegram')).toBeInTheDocument();
    expect(await screen.findByText('line')).toBeInTheDocument();
  });

  it('opens add channel dialog when button clicked', async () => {
    const user = userEvent.setup();
    mockWsClient.call.mockResolvedValue({ channels: [] });

    renderWithProviders(<ChannelsPage />);

    const addButton = screen.getByRole('button', { name: /add channel/i });
    await user.click(addButton);

    // The dialog should open — look for form elements
    expect(screen.getByRole('dialog')).toBeInTheDocument();
  });
});

// W2-2 (E1/E2) — 行為 / 存取 detail dialog.
describe('ChannelsPage — behavior & access detail dialog', () => {
  const configSettings = {
    mention_only: false,
    auto_thread: false,
    allowed_channels: [],
    allowed_guilds: [],
    agent_override: '',
    response_mode: 'auto' as const,
    thread_archive_minutes: null,
  };
  const accessSettings = {
    require_pairing: false,
    allowed_users: [],
    blocked_users: [],
    admin_users: [],
  };

  function mockRpcs() {
    mockWsClient.call.mockImplementation((method: string) => {
      if (method === 'channels.status') {
        return Promise.resolve({
          channels: [{ name: 'discord', connected: true, last_connected: null, error: null }],
        });
      }
      if (method === 'channels.config_get') {
        return Promise.resolve({
          success: true,
          channel: 'discord',
          scope_id: 'global',
          settings: configSettings,
          scopes: [],
        });
      }
      if (method === 'channels.access_get') {
        return Promise.resolve({ success: true, channel: 'discord', settings: accessSettings });
      }
      if (method === 'channels.pairing_list') {
        return Promise.resolve({ success: true, approved: ['u-alice'] });
      }
      return Promise.resolve(null);
    });
  }

  async function openDetailDialog(user: ReturnType<typeof userEvent.setup>) {
    renderWithProviders(<ChannelsPage />);
    await screen.findByText('discord');
    const kebab = screen.getByRole('button', { name: /more/i });
    await user.click(kebab);
    const detailItem = await screen.findByText('Behavior & Access');
    await user.click(detailItem);
  }

  it('enterprise: links to the member page for channel identity', async () => {
    const user = userEvent.setup();
    mockRpcs();
    useSystemStore.setState({ status: { edition_profile: 'enterprise' } } as never);

    await openDetailDialog(user);

    expect(await screen.findByRole('button', { name: 'Go to User Management' })).toBeInTheDocument();
    expect(screen.queryByText(/not available in the personal edition/)).not.toBeInTheDocument();
  });

  it('personal: no link to the enterprise-only member page, a plain sentence instead', async () => {
    const user = userEvent.setup();
    mockRpcs();
    useSystemStore.setState({ status: { edition_profile: 'personal' } } as never);

    await openDetailDialog(user);

    expect(await screen.findByText(/not available in the personal edition/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Go to User Management' })).not.toBeInTheDocument();
    useSystemStore.setState({ status: null } as never);
  });

  it('loads behavior settings and shows both tabs', async () => {
    const user = userEvent.setup();
    mockRpcs();

    await openDetailDialog(user);

    expect(await screen.findByRole('tab', { name: /behavior/i })).toBeInTheDocument();
    expect(screen.getByRole('tab', { name: /access/i })).toBeInTheDocument();
    expect(await screen.findByText('Reply only when mentioned')).toBeInTheDocument();
    expect(mockWsClient.call).toHaveBeenCalledWith(
      'channels.config_get',
      expect.objectContaining({ channel: 'discord' }),
    );
  });

  it('saves behavior settings via channels.config_set', async () => {
    const user = userEvent.setup();
    mockRpcs();

    await openDetailDialog(user);
    await screen.findByText('Reply only when mentioned');

    // The behavior tab's first switch is always "mention_only" (row order is
    // fixed); SettingsRow doesn't wire an accessible name onto the control.
    const mentionSwitch = screen.getAllByRole('switch')[0];
    await user.click(mentionSwitch);
    const saveButtons = screen.getAllByRole('button', { name: 'Save' });
    await user.click(saveButtons[saveButtons.length - 1]);

    expect(mockWsClient.call).toHaveBeenCalledWith(
      'channels.config_set',
      expect.objectContaining({
        channel: 'discord',
        settings: expect.objectContaining({ mention_only: true }),
      }),
    );
  });

  it('switches to the access tab, lists paired users, and revokes one', async () => {
    const user = userEvent.setup();
    mockRpcs();

    await openDetailDialog(user);
    await screen.findByText('Reply only when mentioned');

    await user.click(screen.getByRole('tab', { name: /access/i }));
    expect(await screen.findByText('Require pairing before first use')).toBeInTheDocument();
    expect(await screen.findByText('u-alice')).toBeInTheDocument();

    const revokeButton = screen.getByRole('button', { name: /revoke/i });
    await user.click(revokeButton);

    expect(mockWsClient.call).toHaveBeenCalledWith(
      'channels.pairing_revoke',
      expect.objectContaining({ subject: 'u-alice' }),
    );
  });
});

describe('ChannelsPage — Telegram table display setting', () => {
  const configSettings = {
    dm_reply_placement: 'main',
    mention_only: false,
    auto_thread: false,
    allowed_channels: [],
    allowed_guilds: [],
    agent_override: '',
    response_mode: 'auto',
    thread_archive_minutes: null,
  };

  function mockRpcs(settings: unknown = configSettings, rawResult?: { content?: string; hash?: string } | null) {
    useAuthStore.setState({ user: { id: 'admin', email: 'admin@example.com', display_name: 'Admin', role: 'admin', status: 'active' } } as never);
    let rawConfig = '[channels]\nother_setting = true\n';
    let hash = 'hash-1';
    mockWsClient.call.mockImplementation((method: string, params?: Record<string, unknown>) => {
      if (method === 'channels.status') return Promise.resolve({ channels: [{ name: 'telegram', connected: true, last_connected: null, error: null }] });
      if (method === 'channels.config_get') return Promise.resolve({ success: true, channel: 'telegram', scope_id: 'global', settings, scopes: [] });
      if (method === 'channels.access_get') return Promise.resolve({ success: true, channel: 'telegram', settings: { require_pairing: false, allowed_users: [], blocked_users: [], admin_users: [] } });
      if (method === 'config.raw.get') return Promise.resolve(rawResult === undefined ? { file: 'config', content: rawConfig, hash } : rawResult);
      if (method === 'config.raw.set') {
        rawConfig = String(params?.content);
        hash = 'hash-2';
        return Promise.resolve({ success: true, hash });
      }
      return Promise.resolve(null);
    });
    return () => rawConfig;
  }

  async function openDetailDialog(user: ReturnType<typeof userEvent.setup>) {
    renderWithProviders(<ChannelsPage />);
    await screen.findByText('telegram');
    await user.click(screen.getByRole('button', { name: /more/i }));
    await user.click(await screen.findByText('Behavior & Access'));
  }

  it.each([
    ['missing lists', {}],
    ['null settings', null],
    ['invalid list', { ...configSettings, allowed_channels: 'all' }],
    ['invalid list item', { ...configSettings, allowed_channels: [{}] }],
  ])('shows a load error without unmounting the page for %s', async (_name, settings) => {
    const user = userEvent.setup();
    mockRpcs(settings);

    await openDetailDialog(user);

    expect(await screen.findByRole('alert')).toHaveTextContent('Failed to load settings');
    expect(screen.getByRole('dialog')).toBeInTheDocument();
    expect(screen.getByText('Channel Management')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Save' })).not.toBeInTheDocument();
    expect(mockWsClient.call).not.toHaveBeenCalledWith('channels.config_set', expect.anything());
  });

  it.each([null, {}, { content: '[channels]\n' }])('keeps the dialog open and disables table editing for an incomplete raw config: %j', async (rawResult) => {
    const user = userEvent.setup();
    mockRpcs(configSettings, rawResult);

    await openDetailDialog(user);

    expect(await screen.findByRole('alert')).toHaveTextContent('This setting could not be read safely');
    expect(screen.getByRole('dialog')).toBeInTheDocument();
    expect(screen.getByRole('combobox')).toBeDisabled();
    expect(screen.getAllByRole('button', { name: 'Save' })[0]).toBeDisabled();
    expect(mockWsClient.call).not.toHaveBeenCalledWith('config.raw.set', expect.anything());
  });

  it('requires risk acknowledgement before saving native tables through the config commit RPC', async () => {
    const user = userEvent.setup();
    const getRawConfig = mockRpcs();

    await openDetailDialog(user);
    await screen.findByText('Table display');
    await waitFor(() => expect(screen.getByRole('combobox')).toBeEnabled());
    expect(mockWsClient.call).toHaveBeenCalledWith('config.raw.get', { file: 'config' });

    await user.click(screen.getByRole('combobox'));
    await user.click(await screen.findByText('Telegram native tables'));
    expect(screen.getByText(/A recent Telegram version is required/)).toBeInTheDocument();
    const saveButton = screen.getAllByRole('button', { name: 'Save' })[0];
    expect(saveButton).toBeDisabled();

    await user.click(screen.getByRole('checkbox', { name: /I understand the impact/ }));
    expect(saveButton).toBeEnabled();
    await user.click(saveButton);
    await screen.findByText('Saved');

    expect(mockWsClient.call).toHaveBeenCalledWith('config.raw.set', expect.objectContaining({
      file: 'config',
      base_hash: 'hash-1',
      content: expect.stringContaining('telegram_table_format = "rich"'),
    }));
    expect(getRawConfig()).toContain('other_setting = true');
    expect(getRawConfig()).toContain('telegram_table_format = "rich"');
  });
});
