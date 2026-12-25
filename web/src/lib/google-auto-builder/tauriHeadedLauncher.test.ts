import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  CdpBrowserDriver,
  ISOLATION_DOMAIN,
  TAURI_HEADED_LAUNCHER_COMMANDS,
  TauriHeadedBrowserLauncher,
  createTauriHeadedBrowserConnector,
  validateIsolatedTempDirPath,
  validateLoopbackCdpEndpoint,
  type CdpTransport,
  type TauriInvokeFn,
} from './index';

describe('validateLoopbackCdpEndpoint & validateIsolatedTempDirPath', () => {
  it('accepts valid loopback ws/http CDP endpoints with unprivileged ports', () => {
    const ws = validateLoopbackCdpEndpoint('ws://127.0.0.1:49222/devtools/browser/abc', 49222);
    expect(ws).toEqual({
      url: 'ws://127.0.0.1:49222/devtools/browser/abc',
      protocol: 'ws:',
      hostname: '127.0.0.1',
      port: 49222,
    });
    expect(validateLoopbackCdpEndpoint('http://localhost:9222/json/version', 9222)?.port).toBe(9222);
    expect(validateLoopbackCdpEndpoint('ws://[::1]:55123/devtools/browser/v6', 55123)?.port).toBe(55123);
  });

  it('fails closed on non-loopback hosts, privileged ports, port mismatch, credentials, and traversal', () => {
    const badEndpoints = [
      'ws://evil.example:9222/devtools/browser/x',
      'ws://localhost.evil.com:9222/devtools/browser/x',
      'ws://0.0.0.0:9222/devtools/browser/x',
      'ws://127.0.0.1:80/devtools/browser/x',
      'ws://127.0.0.1:0/devtools/browser/x',
      'ws://user:pass@127.0.0.1:9222/devtools/browser/x',
      'https://127.0.0.1:9222/devtools/browser/x',
      'file:///tmp/cdp',
      'ws://127.0.0.1:9222/devtools/../../etc/passwd',
      'ws://127.0.0.1:9222/devtools\n/inject',
    ];
    for (const bad of badEndpoints) {
      expect(validateLoopbackCdpEndpoint(bad)).toBeNull();
    }
    expect(validateLoopbackCdpEndpoint('ws://127.0.0.1:9222/devtools/browser/x', 9333)).toBeNull();
  });

  it('validates absolute temp directory paths and rejects traversal or control chars', () => {
    expect(validateIsolatedTempDirPath('/tmp/duduclaw-oauth-xyz')).toBe('/tmp/duduclaw-oauth-xyz');
    expect(validateIsolatedTempDirPath('C:\\Users\\demo\\AppData\\Local\\Temp\\duduclaw-1')).toBe(
      'C:\\Users\\demo\\AppData\\Local\\Temp\\duduclaw-1',
    );
    expect(validateIsolatedTempDirPath('relative/path')).toBeNull();
    expect(validateIsolatedTempDirPath('/tmp/duduclaw/../etc')).toBeNull();
    expect(validateIsolatedTempDirPath('/tmp/duduclaw\0bad')).toBeNull();
  });
});

describe('TauriHeadedBrowserLauncher — IPC contract & fail-closed degradation', () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    delete (window as unknown as { __TAURI__?: unknown }).__TAURI__;
  });

  afterEach(() => {
    delete (window as unknown as { __TAURI__?: unknown }).__TAURI__;
  });

  it('fails closed to external_stepper outside Tauri runtime with complete fallback plan', async () => {
    const launcher = new TauriHeadedBrowserLauncher();

    const probe = await launcher.probe();
    expect(probe.available).toBe(false);
    expect(probe.fallbackMode).toBe('external_stepper');
    expect(probe.reason).toBe('not_tauri_runtime');

    const launched = await launcher.launch({
      initialUrl: 'https://console.cloud.google.com/projectcreate?hl=en',
      gatewayBaseUrl: 'https://claw.corp.example',
      lockedProjectId: 'corp-shared-482913',
      authUser: 'admin@corp.example',
    });
    expect(launched.ok).toBe(false);
    if (!launched.ok) {
      expect(launched.fallbackMode).toBe('external_stepper');
      expect(launched.reason).toBe('not_tauri_runtime');
      expect(launched.fallbackPlan.lockedProjectId).toBe('corp-shared-482913');
      expect(launched.fallbackPlan.requiredRedirectUris).toEqual([
        'https://claw.corp.example/api/mcp/oauth/callback',
        'https://claw.corp.example/api/me/google/callback',
        'https://claw.corp.example/api/login/google/callback',
      ]);
      expect(launched.fallbackPlan.cards.length).toBe(4);
    }

    const endpoint = await launcher.queryCdpEndpoint('sess-1');
    expect(endpoint.ok).toBe(false);
    if (!endpoint.ok) {
      expect(endpoint.fallbackMode).toBe('external_stepper');
      expect(endpoint.reason).toBe('not_tauri_runtime');
    }

    const cleaned = await launcher.cleanup('sess-1');
    expect(cleaned.cleaned).toBe(false);
    expect(cleaned.reason).toBe('not_tauri_runtime');
  });

  it('launches headed Chromium/Chrome via Tauri IPC, queries loopback CDP port, and cleans up isolated temp dir', async () => {
    const invoke = vi.fn<TauriInvokeFn>(async (cmd) => {
      if (cmd === TAURI_HEADED_LAUNCHER_COMMANDS.probe) {
        return {
          supported: true,
          browser_executable: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
          browser_family: 'chrome',
          platform: 'macos',
        };
      }
      if (cmd === TAURI_HEADED_LAUNCHER_COMMANDS.launch) {
        return {
          session_id: 'headed-sess-42',
          cdp_port: 49222,
          cdp_ws_url: 'ws://127.0.0.1:49222/devtools/browser/uuid-42',
          isolated_download_dir: '/private/var/folders/xx/duduclaw-google-oauth-42',
          browser_executable: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
          pid: 9876,
        };
      }
      if (cmd === TAURI_HEADED_LAUNCHER_COMMANDS.queryCdpEndpoint) {
        return {
          session_id: 'headed-sess-42',
          running: true,
          cdp_port: 49222,
          cdp_ws_url: 'ws://127.0.0.1:49222/devtools/browser/uuid-42',
        };
      }
      if (cmd === TAURI_HEADED_LAUNCHER_COMMANDS.cleanup) {
        return {
          session_id: 'headed-sess-42',
          process_terminated: true,
          temp_dir_removed: true,
          files_wiped: 1,
        };
      }
      throw new Error(`unexpected command: ${cmd}`);
    });

    const launcher = new TauriHeadedBrowserLauncher({
      getRuntime: () => ({ core: { invoke } }),
    });

    // Zero-Exposure: no screenshot or DOM-dump methods exist on the launcher.
    expect('screenshot' in launcher).toBe(false);
    expect('captureScreenshot' in launcher).toBe(false);
    expect('getOuterHtml' in launcher).toBe(false);

    const probe = await launcher.probe();
    expect(probe.available).toBe(true);
    expect(probe.fallbackMode).toBe('tauri_headed');
    expect(probe.browserFamily).toBe('chrome');

    const launched = await launcher.launch({
      initialUrl: 'https://console.cloud.google.com/projectcreate?hl=en',
    });
    expect(launched.ok).toBe(true);
    if (!launched.ok) return;

    expect(launched.session).toEqual({
      sessionId: 'headed-sess-42',
      cdpPort: 49222,
      cdpWsUrl: 'ws://127.0.0.1:49222/devtools/browser/uuid-42',
      isolatedDownloadDir: '/private/var/folders/xx/duduclaw-google-oauth-42',
      browserExecutable: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
      isolationDomain: ISOLATION_DOMAIN,
    });
    expect(invoke).toHaveBeenCalledWith(TAURI_HEADED_LAUNCHER_COMMANDS.launch, {
      initial_url: 'https://console.cloud.google.com/projectcreate?hl=en',
      isolation_domain: ISOLATION_DOMAIN,
      headless: false,
      enforce_dir_mode_0700: true,
      preferred_browser_executable: null,
    });

    const cdp = await launcher.queryCdpEndpoint('headed-sess-42');
    expect(cdp).toEqual({
      ok: true,
      sessionId: 'headed-sess-42',
      running: true,
      cdpPort: 49222,
      cdpWsUrl: 'ws://127.0.0.1:49222/devtools/browser/uuid-42',
    });

    const cleaned = await launcher.cleanup('headed-sess-42', { reason: 'completed' });
    expect(cleaned).toEqual({
      cleaned: true,
      processTerminated: true,
      tempDirRemoved: true,
      filesWiped: 1,
    });
    expect(invoke).toHaveBeenCalledWith(TAURI_HEADED_LAUNCHER_COMMANDS.cleanup, {
      session_id: 'headed-sess-42',
      cleanup_mode: 'secure_wipe_and_remove',
      reason: 'completed',
    });
    expect(launcher.getActiveSessionIds()).toEqual([]);
  });

  it('rejects non-loopback CDP endpoint from Tauri, proactively cleans up, and degrades to external_stepper', async () => {
    const invoke = vi.fn<TauriInvokeFn>(async (cmd) => {
      if (cmd === TAURI_HEADED_LAUNCHER_COMMANDS.launch) {
        return {
          session_id: 'bad-cdp-sess',
          cdp_port: 9222,
          cdp_ws_url: 'ws://attacker.example:9222/devtools/browser/evil',
          isolated_download_dir: '/tmp/duduclaw-safe-dir',
        };
      }
      if (cmd === TAURI_HEADED_LAUNCHER_COMMANDS.cleanup) {
        return {
          session_id: 'bad-cdp-sess',
          process_terminated: true,
          temp_dir_removed: true,
          files_wiped: 0,
        };
      }
      return null;
    });

    const launcher = new TauriHeadedBrowserLauncher({
      getRuntime: () => ({ core: { invoke } }),
    });

    const outcome = await launcher.launch({
      initialUrl: 'https://console.cloud.google.com/projectcreate?hl=en',
    });
    expect(outcome.ok).toBe(false);
    if (!outcome.ok) {
      expect(outcome.fallbackMode).toBe('external_stepper');
      expect(outcome.reason).toBe('invalid_cdp_endpoint');
    }
    expect(invoke).toHaveBeenCalledWith(
      TAURI_HEADED_LAUNCHER_COMMANDS.cleanup,
      expect.objectContaining({
        session_id: 'bad-cdp-sess',
        reason: 'invalid_cdp_endpoint',
      }),
    );
  });

  it('blocks physical isolation violations and non-Google URLs without ever invoking Tauri IPC', async () => {
    const invoke = vi.fn<TauriInvokeFn>();
    const launcher = new TauriHeadedBrowserLauncher({
      getRuntime: () => ({ core: { invoke } }),
    });

    const dockerRes = await launcher.launch({
      initialUrl: 'https://console.cloud.google.com/projectcreate?hl=en',
      isolationContext: {
        domain: 'computer_use_sessions',
        insideDockerComputerUse: true,
        llmVisionAttached: true,
      },
    });
    expect(dockerRes.ok).toBe(false);
    if (!dockerRes.ok) {
      expect(dockerRes.reason).toBe('isolation_violation');
      expect(dockerRes.fallbackMode).toBe('external_stepper');
    }

    const evilUrlRes = await launcher.launch({
      initialUrl: 'https://evil.example/phish',
    });
    expect(evilUrlRes.ok).toBe(false);
    if (!evilUrlRes.ok) {
      expect(evilUrlRes.reason).toBe('invalid_initial_url');
      expect(evilUrlRes.fallbackMode).toBe('external_stepper');
    }

    expect(invoke).not.toHaveBeenCalled();
  });

  it('redacts accidental client_secret tokens in Tauri IPC errors and classifies unregistered commands', async () => {
    const secretFixture = ['GOCSPX', 'leak', 'canary', '9999'].join('-');
    const invoke = vi.fn<TauriInvokeFn>().mockRejectedValue(
      new Error(`Command google_headed_browser_launch not found; debug=${secretFixture}`),
    );
    const launcher = new TauriHeadedBrowserLauncher({
      getRuntime: () => ({ core: { invoke } }),
    });

    const outcome = await launcher.launch({
      initialUrl: 'https://console.cloud.google.com/projectcreate?hl=en',
    });
    expect(outcome.ok).toBe(false);
    if (!outcome.ok) {
      expect(outcome.reason).toBe('command_not_registered');
      expect(outcome.fallbackMode).toBe('external_stepper');
      expect(outcome.message).not.toContain(secretFixture);
      expect(outcome.message).toContain('[REDACTED_CLIENT_SECRET]');
    }
  });

  it('bridges cleanly to CdpBrowserDriver and cleans up isolated temp dir on driver close()', async () => {
    const invoke = vi.fn<TauriInvokeFn>(async (cmd) => {
      if (cmd === TAURI_HEADED_LAUNCHER_COMMANDS.launch) {
        return {
          session_id: 'cdp-bridge-1',
          cdp_port: 51234,
          cdp_ws_url: 'ws://127.0.0.1:51234/devtools/browser/bridge-1',
          isolated_download_dir: '/tmp/duduclaw-bridge-1',
        };
      }
      if (cmd === TAURI_HEADED_LAUNCHER_COMMANDS.cleanup) {
        return {
          session_id: 'cdp-bridge-1',
          process_terminated: true,
          temp_dir_removed: true,
          files_wiped: 0,
        };
      }
      return null;
    });

    const launcher = new TauriHeadedBrowserLauncher({
      getRuntime: () => ({ core: { invoke } }),
    });
    const send = vi.fn(async () => ({})) as unknown as CdpTransport['send'];
    const closeTransport = vi.fn(async () => {});
    const fakeTransport: CdpTransport = { send, close: closeTransport };

    const connector = createTauriHeadedBrowserConnector({
      launcher,
      connectCdpTransport: vi.fn(async (wsUrl) => {
        expect(wsUrl).toBe('ws://127.0.0.1:51234/devtools/browser/bridge-1');
        return fakeTransport;
      }),
    });

    const driver = new CdpBrowserDriver(connector);
    const info = await driver.launch({
      isolatedDownloadDir: '/tmp/duduclaw-bridge-1',
      initialUrl: 'https://console.cloud.google.com/projectcreate?hl=en',
      headless: false,
      isolationContext: { domain: ISOLATION_DOMAIN },
    });

    expect(info.sessionId).toBe('cdp-bridge-1');
    expect(info.cdpEndpoint).toBe('ws://127.0.0.1:51234/devtools/browser/bridge-1');

    await driver.close();
    expect(closeTransport).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith(TAURI_HEADED_LAUNCHER_COMMANDS.cleanup, {
      session_id: 'cdp-bridge-1',
      cleanup_mode: 'secure_wipe_and_remove',
      reason: 'driver_closed',
    });
  });
});
