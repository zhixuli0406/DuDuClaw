/**
 * Desktop-shell-aware "open in the user's real browser".
 *
 * Inside the Tauri desktop shell, `window.open` / `<a target="_blank">` are
 * silent no-ops — the wry webview has no new-window handler — which dead-ended
 * every OAuth consent flow on desktop. There the URL goes through the shell's
 * `open_external_url` command (http/https only, validated Rust-side) to the
 * system default browser; in a plain browser tab it uses `window.open` with
 * `noopener,noreferrer` and reports when a popup blocker intercepts it.
 *
 * The app runs with `withGlobalTauri: true`, so the runtime is reached through
 * `window.__TAURI__` rather than an npm package (same pattern as lib/pet.ts).
 */

type TauriInvoke = (cmd: string, args?: Record<string, unknown>) => Promise<unknown>;

export interface OpenExternalUrlOptions {
  /**
   * Optional exact origin allowlist (for example `['https://accounts.google.com']`).
   * Validation fails closed when supplied and the target origin does not match.
   */
  allowedOrigins?: readonly string[];
}

export interface OpenExternalResult {
  opened: boolean;
  mode: 'tauri' | 'web';
  blocked: boolean;
  url: string;
  error?: string;
}

function tauriInvoke(): TauriInvoke | undefined {
  if (typeof window === 'undefined') return undefined;
  const w = window as unknown as { __TAURI__?: { core?: { invoke?: TauriInvoke } } };
  const fn = w.__TAURI__?.core?.invoke;
  return typeof fn === 'function' ? fn : undefined;
}

/** Returns true when running inside the Tauri desktop shell. */
export function isTauriDesktop(): boolean {
  return tauriInvoke() !== undefined;
}

/**
 * Validate that a destination URL is a safe http(s) URL without embedded
 * credentials, and optionally matches an exact origin allowlist.
 */
export function validateExternalUrl(
  rawUrl: string,
  allowedOrigins?: readonly string[],
): { ok: true; href: string } | { ok: false; error: string } {
  let parsed: URL;
  try {
    parsed = new URL(rawUrl);
  } catch {
    return { ok: false, error: 'invalid_url' };
  }
  if (parsed.protocol !== 'https:' && parsed.protocol !== 'http:') {
    return { ok: false, error: 'unsupported_protocol' };
  }
  if (parsed.username || parsed.password) {
    return { ok: false, error: 'credentials_not_allowed' };
  }
  if (allowedOrigins && allowedOrigins.length > 0 && !allowedOrigins.includes(parsed.origin)) {
    return { ok: false, error: 'origin_not_allowed' };
  }
  return { ok: true, href: parsed.href };
}

/**
 * Open `url` safely across Tauri desktop and plain Web browsers, returning a
 * structured result so callers can surface a manual open / copy fallback when
 * a browser popup blocker or an older desktop shell blocks the window.
 */
export async function openExternalUrl(
  url: string,
  options?: OpenExternalUrlOptions,
): Promise<OpenExternalResult> {
  const invoke = tauriInvoke();
  const mode: 'tauri' | 'web' = invoke ? 'tauri' : 'web';
  const checked = validateExternalUrl(url, options?.allowedOrigins);
  if (!checked.ok) {
    return { opened: false, mode, blocked: false, url: '', error: checked.error };
  }

  if (invoke) {
    try {
      await invoke('open_external_url', { url: checked.href });
      return { opened: true, mode: 'tauri', blocked: false, url: checked.href };
    } catch (err) {
      return {
        opened: false,
        mode: 'tauri',
        blocked: true,
        url: checked.href,
        error: err instanceof Error ? err.message : 'tauri_open_failed',
      };
    }
  }

  const popup = window.open(checked.href, '_blank', 'noopener,noreferrer');
  if (popup) {
    try {
      popup.opener = null;
    } catch {
      /* Cross-origin or read-only opener handle in strict browsers. */
    }
    return { opened: true, mode: 'web', blocked: false, url: checked.href };
  }
  return { opened: false, mode: 'web', blocked: true, url: checked.href, error: 'popup_blocked' };
}

/** Open `url` in the system browser (desktop shell) or a new tab (browser). */
export function openExternal(url: string): void {
  const checked = validateExternalUrl(url);
  if (!checked.ok) return;
  const invoke = tauriInvoke();
  if (invoke) {
    // Older shells without the command reject; window.open is a no-op there,
    // but callers surface the URL as select-all text, so the flow stays alive.
    void invoke('open_external_url', { url: checked.href }).catch(() => {
      window.open(checked.href, '_blank', 'noopener,noreferrer');
    });
    return;
  }
  window.open(checked.href, '_blank', 'noopener,noreferrer');
}

/**
 * Route every `<a target="_blank" href="http(s)…">` click through
 * {@link openExternal}. Installed once at boot; does nothing outside the
 * desktop shell, where anchors already work natively. This covers the long
 * tail of outbound links (pricing, docs, file downloads) without touching
 * each component.
 */
export function installExternalLinkInterceptor(): void {
  if (!tauriInvoke()) return;
  document.addEventListener('click', (e) => {
    if (e.defaultPrevented) return;
    const anchor = (e.target as Element | null)?.closest?.('a[target="_blank"]');
    const href = anchor instanceof HTMLAnchorElement ? anchor.href : '';
    if (!/^https?:/i.test(href)) return;
    e.preventDefault();
    openExternal(href);
  });
}
