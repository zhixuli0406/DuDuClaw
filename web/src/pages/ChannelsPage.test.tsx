import { describe, it, expect, vi, beforeEach } from 'vitest';
import { screen, waitFor, within } from '@testing-library/react';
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
  it('shows a read-only route upgrade preview to an administrator', async () => {
    const previous = useAuthStore.getState().user;
    const user = userEvent.setup();
    useAuthStore.setState({ user: {
      id: 'admin-fixture', email: 'admin@test.invalid', display_name: 'Admin', role: 'admin', status: 'active',
    } });
    mockWsClient.call.mockImplementation((method: string) => {
      if (method === 'channels.route_upgrade_preview') return Promise.resolve({
        schema_version: 1,
        rows: [{ source: 'discord_override_guild', channel: 'discord', agent_id: null,
          state: 'dangling', count: 1, remedy: 'Choose an available employee in channel settings.' }],
      });
      return Promise.resolve({ channels: [] });
    });
    try {
      renderWithProviders(<ChannelsPage />);
      await user.click(screen.getByRole('button', { name: 'Routing upgrade preview' }));
      const dialog = screen.getByRole('dialog');
      expect(await within(dialog).findByText('Invalid reference')).toBeInTheDocument();
      expect(within(dialog).getByText('Discord server override')).toBeInTheDocument();
      expect(mockWsClient.call.mock.calls.map(([method]) => method)).toEqual(
        expect.arrayContaining(['channels.status', 'channels.route_upgrade_preview']),
      );
      expect(mockWsClient.call.mock.calls.some(([method]) => method === 'channels.config_set')).toBe(false);
    } finally {
      useAuthStore.setState({ user: previous });
    }
  });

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

    expect(await screen.findByText(/This setting could not be read safely/)).toHaveAttribute('role', 'alert');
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

describe('ChannelsPage — Google Chat files', () => {
  const defaults = '[channels] # keep header\nother_setting = true\n[unrelated]\ngooglechat_file_delivery = "notice"\n[googlechat]\nother = "keep"\n';
  const configSettings = { dm_reply_placement: 'main', mention_only: false, auto_thread: false, allowed_channels: [], allowed_guilds: [], agent_override: '', response_mode: 'auto', thread_archive_minutes: null };
  function mockGoogle(raw = defaults, role = 'admin', rawResult?: unknown, settings: unknown = configSettings) {
    useAuthStore.setState({ user: { id: role, role, email: 'a@example.com', display_name: role, status: 'active' } } as never);
    let content = raw;
    let hash = 'google-hash';
    mockWsClient.call.mockImplementation((method: string, params?: Record<string, unknown>) => {
      if (method === 'channels.status') return Promise.resolve({ channels: [{ name: 'googlechat', connected: true, last_connected: null, error: null }] });
      if (method === 'channels.config_get') return Promise.resolve({ success: true, channel: 'googlechat', scope_id: 'global', settings, scopes: [] });
      if (method === 'config.raw.get') return Promise.resolve(rawResult === undefined ? { file: 'config', content, hash } : rawResult);
      if (method === 'config.raw.set') { content = String(params?.content); hash = 'google-hash-2'; return Promise.resolve({ success: true, hash }); }
      return Promise.resolve(null);
    });
    return () => content;
  }
  async function openGoogle() {
    const user = userEvent.setup();
    renderWithProviders(<ChannelsPage />);
    await screen.findByText('googlechat');
    await user.click(screen.getByRole('button', { name: /more/i }));
    await user.click(await screen.findByText('Behavior & Access'));
    const dialog = await screen.findByRole('dialog', { name: 'Google Chat settings' });
    await user.click(within(dialog).getByRole('tab', { name: 'Behavior' }));
    expect(mockWsClient.call).toHaveBeenCalledWith('channels.config_get', expect.objectContaining({ channel: 'googlechat' }));
    return user;
  }
  function fileSettings() {
    return within(screen.getByRole('region', { name: 'How to send AI-generated files' }));
  }
  async function chooseDrive(user: ReturnType<typeof userEvent.setup>) {
    const select = await screen.findByRole('combobox', { name: 'How to send AI-generated files' });
    await waitFor(() => expect(select).toBeEnabled());
    await user.click(select);
    await user.click(await screen.findByRole('option', { name: 'Upload to Drive and send a link' }));
  }
  it.each([defaults, '[general]\nname = "Company"\n', '[channels]\ngooglechat_file_delivery = "notice"\ngooglechat_file_folder_id = "old"\ngooglechat_file_share_with_requester = false\n'])('saves all four settings with CAS, preserving other tables: %s', async raw => {
    const getContent = mockGoogle(raw);
    const user = await openGoogle();
    await chooseDrive(user);
    const save = fileSettings().getByRole('button', { name: 'Save' });
    expect(save).toBeDisabled();
    await user.clear(screen.getByRole('textbox', { name: 'Drive folder ID or URL' }));
    await user.type(screen.getByRole('textbox', { name: 'Drive folder ID or URL' }), 'https://drive.google.com/drive/folders/team-folder?usp=sharing');
    await user.click(screen.getByRole('switch', { name: 'Share with the requester in one-to-one DMs' }));
    expect(screen.getByText('This adds reader access for the member’s Google account.')).toBeInTheDocument();
    await user.click(screen.getByRole('switch', { name: 'Read DM attachments using the sender’s Google connection' }));
    await user.click(screen.getByRole('checkbox', { name: /I understand the file access/ }));
    await user.click(save);
    await screen.findByText('Saved');
    expect(mockWsClient.call).toHaveBeenCalledWith('config.raw.set', expect.objectContaining({ file: 'config', base_hash: 'google-hash' }));
    const content = getContent();
    expect(content).toContain('googlechat_file_delivery = "drive_link"');
    expect(content).toContain('googlechat_file_folder_id = "team-folder"');
    expect(content).toContain('googlechat_file_share_with_requester = true');
    expect(content).toContain('read_attachments_as_sender = false');
    if (raw === defaults) {
      expect(content).toContain('[channels] # keep header');
      expect(content).toContain('other_setting = true');
      expect(content).toContain('[unrelated]\ngooglechat_file_delivery = "notice"');
      expect(content).toContain('other = "keep"');
    }
  });
  it.each(['https://drive.google.com.evil.com/drive/folders/team-folder', 'https://example.com/drive/folders/team-folder', 'folder/id', 'https://drive.google.com/file/d/team-folder/view', 'short', 'permissions'])('rejects invalid folder input %s', async folder => {
    mockGoogle(); const user = await openGoogle(); await chooseDrive(user);
    await user.type(screen.getByRole('textbox', { name: 'Drive folder ID or URL' }), folder);
    await user.click(screen.getByRole('checkbox', { name: /I understand the file access/ }));
    expect(screen.getByRole('alert')).toHaveTextContent('Enter a valid Drive folder ID');
    expect(fileSettings().getByRole('button', { name: 'Save' })).toBeDisabled();
  });
  it.each([
    ['missing lists', {}],
    ['null settings', null],
    ['invalid list', { ...configSettings, allowed_channels: 'all' }],
    ['invalid DM placement', { ...configSettings, dm_reply_placement: {} }],
    ['invalid shared binding', { ...configSettings, shared_bot_binding: {} }],
    ['invalid unbound reply', { ...configSettings, unbound_reply: {} }],
  ])('keeps the page open without editable defaults for %s', async (_name, settings) => {
    mockGoogle(defaults, 'admin', undefined, settings);
    await openGoogle();
    expect(await screen.findByRole('alert')).toHaveTextContent('Failed to load settings');
    expect(screen.getByRole('dialog', { name: 'Google Chat settings' })).toBeInTheDocument();
    expect(screen.getByText('Channel Management')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Save' })).not.toBeInTheDocument();
    expect(mockWsClient.call).not.toHaveBeenCalledWith('channels.config_set', expect.anything());
    expect(mockWsClient.call).not.toHaveBeenCalledWith('config.raw.get', expect.anything());
  });
  it('disables file editing for a malformed delivery setting', async () => {
    mockGoogle('[channels]\ngooglechat_file_delivery = ["notice"]\n');
    await openGoogle();
    expect(await screen.findByRole('alert')).toHaveTextContent('Settings could not be read safely');
    expect(fileSettings().getByRole('combobox', { name: 'How to send AI-generated files' })).toBeDisabled();
    expect(fileSettings().getByRole('button', { name: 'Save' })).toBeDisabled();
    expect(mockWsClient.call).not.toHaveBeenCalledWith('config.raw.set', expect.anything());
  });
  it.each([null, {}, { content: defaults }, { content: defaults, hash: '' }, { content: defaults, hash: 123 }])('disables editing when raw config is incomplete: %j', async rawResult => {
    mockGoogle(defaults, 'admin', rawResult); await openGoogle();
    expect(await screen.findByRole('alert')).toHaveTextContent('Settings could not be read safely');
    expect(screen.getByRole('dialog', { name: 'Google Chat settings' })).toBeInTheDocument();
    expect(fileSettings().getByRole('button', { name: 'Save' })).toBeDisabled();
    expect(screen.getByRole('combobox', { name: 'How to send AI-generated files' })).toBeDisabled();
    expect(mockWsClient.call).not.toHaveBeenCalledWith('config.raw.set', expect.anything());
  });
  it('shows a conflict without reporting success or retrying with a stale hash', async () => {
    mockGoogle(); const user = await openGoogle();
    await waitFor(() => expect(fileSettings().getByRole('button', { name: 'Save' })).toBeEnabled());
    const original = mockWsClient.call.getMockImplementation()!;
    mockWsClient.call.mockImplementation((method: string, params?: Record<string, unknown>) => method === 'config.raw.set' ? Promise.reject(new Error('Config changed; reload before saving')) : original(method, params));
    await user.click(fileSettings().getByRole('button', { name: 'Save' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Config changed; reload before saving');
    expect(screen.queryByText('Saved')).not.toBeInTheDocument();
    expect(mockWsClient.call.mock.calls.filter(([method]) => method === 'config.raw.set')).toHaveLength(1);
  });
  it('does not expose raw configuration settings to non-admins', async () => {
    mockGoogle(defaults, 'employee'); await openGoogle();
    await screen.findByText('DM reply placement');
    expect(screen.queryByText('How to send AI-generated files')).not.toBeInTheDocument();
    expect(mockWsClient.call).not.toHaveBeenCalledWith('config.raw.get', expect.anything());
  });
  it.each(['employee', 'manager', null] as const)(
    'does not auto-open Google Chat add dialog via Enterprise handoff query params for non-admin role %s',
    async (role) => {
      const originalSearch = window.location.search;
      window.history.replaceState({}, '', '/manage/channels?channel=googlechat&projectId=corp-shared-482913');
      try {
        mockGoogle(defaults, role ?? 'employee');
        if (role === null) {
          useAuthStore.setState({ user: null });
        } else {
          useAuthStore.setState({
            user: {
              id: `${role}-id`,
              email: `${role}@corp.example`,
              display_name: role,
              role,
              status: 'active',
            },
          });
        }
        renderWithProviders(<ChannelsPage />);
        await screen.findByText('googlechat');
        expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
        expect(screen.queryByTestId('googlechat-shared-project-banner')).not.toBeInTheDocument();
      } finally {
        window.history.replaceState({}, '', originalSearch || '/');
      }
    },
  );
  it('auto-opens Google Chat setup with validated shared Project ID for admin deep link', async () => {
    const originalSearch = window.location.search;
    window.history.replaceState({}, '', '/manage/channels?channel=googlechat&projectId=corp-shared-482913');
    try {
      mockGoogle(defaults, 'admin');
      renderWithProviders(<ChannelsPage />);
      expect(await screen.findByTestId('googlechat-shared-project-banner')).toHaveTextContent(
        'corp-shared-482913',
      );
    } finally {
      window.history.replaceState({}, '', originalSearch || '/');
    }
  });
});

describe('ChannelsPage undeclared file delivery', () => {
  const label = 'Automatically send undeclared files';

  async function open(platform: string, role = 'admin') {
    useAuthStore.setState({ user: { id: role, role, email: 'a@example.test', display_name: role, status: 'active' } } as never);
    let enabled = platform === 'slack';
    let hash = 'initial-hash';
    mockWsClient.call.mockImplementation((method: string, params?: Record<string, unknown>) => {
      if (method === 'channels.status') return Promise.resolve({ channels: [{ name: platform, connected: true }] });
      if (method === 'channels.config_get') return Promise.resolve({
        success: true, channel: platform, scopes: [],
        settings: { allowed_channels: [], allowed_guilds: [], mention_only: false, auto_thread: false, agent_override: '', response_mode: 'auto', thread_archive_minutes: null },
      });
      if (method === 'config.raw.get') return Promise.resolve({ content: '', hash, undeclared_file_sweep: { [platform]: enabled } });
      if (method === 'config.raw.set') {
        enabled = Boolean((params?.undeclared_file_sweep as { enabled: boolean }).enabled);
        hash = 'new-hash';
        return Promise.resolve({ success: true, hash });
      }
      return Promise.resolve(null);
    });
    const user = userEvent.setup();
    renderWithProviders(<ChannelsPage />);
    if (platform === 'webchat') {
      await user.click(await screen.findByText('WebChat file delivery'));
      return user;
    }
    await screen.findByText(platform);
    await user.click(screen.getByRole('button', { name: /more/i }));
    await user.click(await screen.findByText('Behavior & Access'));
    return user;
  }

  it.each(['telegram', 'discord', 'slack', 'whatsapp', 'feishu', 'webchat'])('allows admins to configure %s', async platform => {
    const user = await open(platform);
    const panel = within(await screen.findByRole('region', { name: label }));
    const toggle = panel.getByRole('switch', { name: label });
    await waitFor(() => expect(toggle).toBeEnabled());
    expect(toggle).toHaveAttribute('aria-checked', String(platform === 'slack'));
    expect(panel.getByText(/Conversations share/)).toBeInTheDocument();
    await user.click(toggle);
    await user.click(panel.getByRole('button', { name: 'Save' }));
    await panel.findByText('Saved');
    expect(mockWsClient.call).toHaveBeenCalledWith('config.raw.set', {
      file: 'config', base_hash: 'initial-hash', undeclared_file_sweep: { channel: platform, enabled: platform !== 'slack' },
    });
  });

  it.each(['googlechat', 'line', 'teams', 'wecom', 'dingtalk'])('hides the switch for %s', async platform => {
    await open(platform);
    if (platform === 'googlechat') expect(await screen.findByText(/Drive links apply only/)).toBeInTheDocument();
    expect(screen.queryByRole('switch', { name: label })).not.toBeInTheDocument();
  });

  it('hides the switch for non-admins', async () => {
    await open('telegram', 'employee');
    expect(screen.queryByRole('switch', { name: label })).not.toBeInTheDocument();
    expect(mockWsClient.call).not.toHaveBeenCalledWith('config.raw.get', expect.anything());
  });
});
