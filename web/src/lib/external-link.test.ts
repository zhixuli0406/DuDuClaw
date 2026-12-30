import { afterEach, describe, expect, it, vi } from 'vitest';
import { isTauriDesktop, openExternalUrl, validateExternalUrl } from './external-link';

afterEach(() => {
  vi.restoreAllMocks();
  delete (window as unknown as { __TAURI__?: unknown }).__TAURI__;
});

describe('openExternalUrl', () => {
  it('routes through Tauri open_external_url when running inside the desktop shell', async () => {
    const invoke = vi.fn().mockResolvedValue(undefined);
    (window as unknown as { __TAURI__?: unknown }).__TAURI__ = { core: { invoke } };
    const openSpy = vi.spyOn(window, 'open');

    expect(isTauriDesktop()).toBe(true);
    const result = await openExternalUrl('https://accounts.google.com/o/oauth2/v2/auth?state=1', {
      allowedOrigins: ['https://accounts.google.com'],
    });

    expect(result).toEqual({
      opened: true,
      mode: 'tauri',
      blocked: false,
      url: 'https://accounts.google.com/o/oauth2/v2/auth?state=1',
    });
    expect(invoke).toHaveBeenCalledWith('open_external_url', {
      url: 'https://accounts.google.com/o/oauth2/v2/auth?state=1',
    });
    expect(openSpy).not.toHaveBeenCalled();
  });

  it('reports blocked fallback when Tauri invoke rejects on an older shell', async () => {
    const invoke = vi.fn().mockRejectedValue(new Error('command not allowed'));
    (window as unknown as { __TAURI__?: unknown }).__TAURI__ = { core: { invoke } };

    const result = await openExternalUrl('https://accounts.google.com/o/oauth2/v2/auth');
    expect(result).toEqual({
      opened: false,
      mode: 'tauri',
      blocked: true,
      url: 'https://accounts.google.com/o/oauth2/v2/auth',
      error: 'command not allowed',
    });
  });

  it('opens a detached noopener,noreferrer tab in plain Web browsers', async () => {
    const popup = { opener: window } as unknown as Window;
    const openSpy = vi.spyOn(window, 'open').mockReturnValue(popup);

    expect(isTauriDesktop()).toBe(false);
    const result = await openExternalUrl('https://accounts.google.com/o/oauth2/v2/auth');

    expect(openSpy).toHaveBeenCalledWith(
      'https://accounts.google.com/o/oauth2/v2/auth',
      '_blank',
      'noopener,noreferrer',
    );
    expect(popup.opener).toBeNull();
    expect(result).toEqual({
      opened: true,
      mode: 'web',
      blocked: false,
      url: 'https://accounts.google.com/o/oauth2/v2/auth',
    });
  });

  it('reports popup_blocked when browser blocks window.open', async () => {
    vi.spyOn(window, 'open').mockReturnValue(null);

    const result = await openExternalUrl('https://accounts.google.com/o/oauth2/v2/auth');
    expect(result).toEqual({
      opened: false,
      mode: 'web',
      blocked: true,
      url: 'https://accounts.google.com/o/oauth2/v2/auth',
      error: 'popup_blocked',
    });
  });

  it.each([
    ['javascript:alert(1)', undefined, 'unsupported_protocol'],
    ['https://user:pass@accounts.google.com/auth', undefined, 'credentials_not_allowed'],
    ['https://accounts.google.com.evil.test/auth', ['https://accounts.google.com'], 'origin_not_allowed'],
    ['not a url', undefined, 'invalid_url'],
  ])('fails closed on unsafe URL %s', async (rawUrl, allowedOrigins, expectedError) => {
    const openSpy = vi.spyOn(window, 'open');
    const result = await openExternalUrl(rawUrl, { allowedOrigins });
    expect(result.opened).toBe(false);
    expect(result.blocked).toBe(false);
    expect(result.error).toBe(expectedError);
    expect(openSpy).not.toHaveBeenCalled();
  });

  it('validates allowed origins strictly', () => {
    expect(validateExternalUrl('https://accounts.google.com/auth', ['https://accounts.google.com'])).toEqual({
      ok: true,
      href: 'https://accounts.google.com/auth',
    });
    expect(validateExternalUrl('http://accounts.google.com/auth', ['https://accounts.google.com'])).toEqual({
      ok: false,
      error: 'origin_not_allowed',
    });
  });
});
