import { describe, it, expect, vi, beforeEach } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { renderWithProviders } from '@/test/render';
import { useLocaleStore } from '@/i18n';
import { AccountTab } from './AccountTab';
import { api } from '@/lib/api';
import { useAuthStore } from '@/stores/auth-store';
import { useSystemStore } from '@/stores/system-store';
import { useConnectionStore } from '@/stores/connection-store';

beforeEach(() => {
  vi.restoreAllMocks();
  useAuthStore.setState({
    user: { id: '1', email: 'admin@local', display_name: 'Admin', role: 'admin', status: 'active' },
    jwt: 'jwt-123',
  } as never);
  useSystemStore.setState({ status: null });
  useConnectionStore.setState({ mustChangePassword: false } as never);
  vi.spyOn(api.users, 'me').mockResolvedValue({
    user: {},
    bindings: [],
    email_setup: { placeholder: false, password_required: true },
  } as never);
});

// The three password fields (現在/新/確認) render through `SettingsRow`,
// which pairs its label with the control visually — not via `<label
// htmlFor>` — so there's no accessible name to query by. Positional lookup
// (current → new → confirm, the form's own field order) is the pragmatic
// alternative other pages in this codebase reach for in the same situation.
async function fillAndSubmit(container: HTMLElement) {
  const user = userEvent.setup();
  const [currentInput, newInput, confirmInput] = Array.from(
    container.querySelectorAll<HTMLInputElement>('input[type="password"]'),
  );
  await user.type(currentInput, 'oldpass1');
  await user.type(newInput, 'newpass1');
  await user.type(confirmInput, 'newpass1');
  await user.click(screen.getByRole('button', { name: 'Update password' }));
}

describe('<AccountTab> — WP-0 must-change-password recovery', () => {
  it('shows no banner and does not reconnect when the flag is clear', async () => {
    useConnectionStore.setState({ mustChangePassword: false } as never);
    vi.spyOn(api.users, 'changePassword').mockResolvedValue({ success: true } as never);
    const connectSpy = vi.fn().mockResolvedValue(undefined);
    const disconnectSpy = vi.fn();
    useConnectionStore.setState({ connectWithAuth: connectSpy, disconnect: disconnectSpy } as never);

    const { container } = renderWithProviders(<AccountTab />);

    expect(screen.queryByText('Set your password first')).toBeNull();

    await fillAndSubmit(container);

    await waitFor(() => expect(api.users.changePassword).toHaveBeenCalledWith('oldpass1', 'newpass1'));
    expect(disconnectSpy).not.toHaveBeenCalled();
    expect(connectSpy).not.toHaveBeenCalled();
  });

  it('shows the mustChange banner, and forces a reconnect after a successful change', async () => {
    useConnectionStore.setState({ mustChangePassword: true } as never);
    vi.spyOn(api.users, 'changePassword').mockResolvedValue({ success: true } as never);
    const disconnectSpy = vi.fn();
    // The reconnect resolves and flips the flag back to false server-side —
    // simulate that by clearing it inside the mocked connectWithAuth, same
    // as the real `connect` handshake response would.
    const connectSpy = vi.fn().mockImplementation(async () => {
      useConnectionStore.setState({ mustChangePassword: false } as never);
    });
    useConnectionStore.setState({ connectWithAuth: connectSpy, disconnect: disconnectSpy } as never);

    const { container } = renderWithProviders(<AccountTab />);

    expect(screen.getByText('Set your password first')).toBeInTheDocument();

    await fillAndSubmit(container);

    await waitFor(() => expect(api.users.changePassword).toHaveBeenCalledWith('oldpass1', 'newpass1'));
    await waitFor(() => expect(disconnectSpy).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(connectSpy).toHaveBeenCalledTimes(1));
  });

  it('does not navigate away if the server still reports the flag set after reconnecting', async () => {
    useConnectionStore.setState({ mustChangePassword: true } as never);
    vi.spyOn(api.users, 'changePassword').mockResolvedValue({ success: true } as never);
    const disconnectSpy = vi.fn();
    // Reconnect resolves but the flag stays true (server didn't clear it) —
    // the banner must still be visible, proving no premature navigation.
    const connectSpy = vi.fn().mockResolvedValue(undefined);
    useConnectionStore.setState({ connectWithAuth: connectSpy, disconnect: disconnectSpy } as never);

    const { container } = renderWithProviders(<AccountTab />);
    await fillAndSubmit(container);

    await waitFor(() => expect(connectSpy).toHaveBeenCalledTimes(1));
    expect(screen.getByText('Set your password first')).toBeInTheDocument();
  });

  it('reconnects with password-change tokens after the same family refreshes during the RPC', async () => {
    const family = '11111111-1111-4111-8111-111111111111';
    const original = `ddc_rt_${family}.0.${'a'.repeat(64)}`;
    const rotated = `ddc_rt_${family}.1.${'b'.repeat(64)}`;
    const replacement = `ddc_rt_22222222-2222-4222-8222-222222222222.0.${'c'.repeat(64)}`;
    let resolveChange!: (result: Awaited<ReturnType<typeof api.users.changePassword>>) => void;
    const response = new Promise<Awaited<ReturnType<typeof api.users.changePassword>>>((resolve) => {
      resolveChange = resolve;
    });
    vi.spyOn(api.users, 'changePassword').mockReturnValue(response);

    const disconnectSpy = vi.fn();
    const connectSpy = vi.fn(async (getToken?: () => string | undefined) => {
      expect(getToken?.()).toBe('jwt-replaced');
      useConnectionStore.setState({ mustChangePassword: false });
    });
    useAuthStore.setState({ isAuthenticated: true, jwt: 'jwt-old', refreshToken: original });
    useConnectionStore.setState({
      mustChangePassword: true,
      connectWithAuth: connectSpy,
      disconnect: disconnectSpy,
    });

    const { container } = renderWithProviders(<AccountTab />);
    await fillAndSubmit(container);
    expect(api.users.changePassword).toHaveBeenCalledTimes(1);

    useAuthStore.setState({ jwt: 'jwt-rotated', refreshToken: rotated });
    sessionStorage.setItem('duduclaw-refresh-token', rotated);
    resolveChange({
      status: 'changed',
      access_token: 'jwt-replaced',
      refresh_token: replacement,
      session_id: '22222222-2222-4222-8222-222222222222',
    });

    await waitFor(() => expect(connectSpy).toHaveBeenCalledTimes(1));
    expect(disconnectSpy).toHaveBeenCalledTimes(1);
    expect(useAuthStore.getState().refreshToken).toBe(replacement);
    expect(sessionStorage.getItem('duduclaw-refresh-token')).toBe(replacement);
  });
});

describe('<AccountTab> — email change', () => {
  it('changes the email without a password when the server says none is needed', async () => {
    const user = userEvent.setup();
    vi.spyOn(api.users, 'me').mockResolvedValue({
      user: {},
      bindings: [],
      email_setup: { placeholder: false, password_required: false },
    } as never);
    vi.spyOn(api.users, 'changeEmail').mockResolvedValue({ status: 'changed', email: 'owner@example.com' });
    const refresh = vi.fn().mockResolvedValue(undefined);
    useAuthStore.setState({ refresh } as never);
    const connectSpy = vi.fn().mockResolvedValue(undefined);
    useConnectionStore.setState({ connectWithAuth: connectSpy, disconnect: vi.fn() } as never);

    renderWithProviders(<AccountTab />);
    const input = await screen.findByPlaceholderText('you@company.com');
    // Only new + confirm: no current-password field in either form.
    await waitFor(() => expect(document.querySelectorAll('input[type="password"]')).toHaveLength(2));
    await user.type(input, 'owner@example.com');
    await user.click(screen.getByRole('button', { name: 'Update email' }));

    await waitFor(() => expect(api.users.changeEmail).toHaveBeenCalledWith('owner@example.com', undefined));
    expect(refresh).toHaveBeenCalled();
    expect(connectSpy).toHaveBeenCalled();
  });

  it('asks for the current password and shows a taken-email error', async () => {
    const user = userEvent.setup();
    vi.spyOn(api.users, 'me').mockResolvedValue({
      user: {},
      bindings: [],
      email_setup: { placeholder: false, password_required: true },
    } as never);
    vi.spyOn(api.users, 'changeEmail').mockRejectedValue('email is already in use');

    renderWithProviders(<AccountTab />);
    await waitFor(() => expect(document.querySelectorAll('input[type="password"]')).toHaveLength(4));
    await user.type(screen.getByPlaceholderText('you@company.com'), 'taken@example.com');
    const pw = document.querySelectorAll<HTMLInputElement>('input[type="password"]')[3];
    await user.type(pw, 'secret-pw');
    await user.click(screen.getByRole('button', { name: 'Update email' }));

    await waitFor(() =>
      expect(api.users.changeEmail).toHaveBeenCalledWith('taken@example.com', 'secret-pw'),
    );
    expect(await screen.findByText('Another account already uses this email. Please use a different one.')).toBeInTheDocument();
  });
});

describe('<AccountTab> — Personal owner sets a password', () => {
  it('hides the current-password field and sends none when the server says so', async () => {
    const user = userEvent.setup();
    vi.spyOn(api.users, 'me').mockResolvedValue({
      user: {},
      bindings: [],
      email_setup: { placeholder: false, password_required: false },
    } as never);
    vi.spyOn(api.users, 'changePassword').mockResolvedValue({ status: 'changed' });

    renderWithProviders(<AccountTab />);
    await waitFor(() => expect(document.querySelectorAll('input[type="password"]')).toHaveLength(2));
    const [newInput, confirmInput] = Array.from(
      document.querySelectorAll<HTMLInputElement>('input[type="password"]'),
    );
    await user.type(newInput, 'chosen-pw-1');
    await user.type(confirmInput, 'chosen-pw-1');
    await user.click(screen.getByRole('button', { name: 'Update password' }));

    await waitFor(() => expect(api.users.changePassword).toHaveBeenCalledWith('', 'chosen-pw-1'));
  });
});

it('lets an employee choose a language in account settings', async () => {
  useAuthStore.setState({ user: { id: 'employee', role: 'employee' } as never });
  useLocaleStore.setState({ locale: 'en' });
  const user = userEvent.setup();
  renderWithProviders(<AccountTab />);
  await user.selectOptions(screen.getByRole('combobox', { name: 'Switch language' }), 'zh-TW');
  expect(useLocaleStore.getState().locale).toBe('zh-TW');
  expect(localStorage.getItem('duduclaw-locale')).toBe('zh-TW');
  useLocaleStore.setState({ locale: 'en' });
});
