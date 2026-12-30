import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  CdpBrowserDriver,
  ISOLATION_DOMAIN,
  TAURI_HEADED_LAUNCHER_COMMANDS,
  TauriHeadedBrowserLauncher,
  createTauriHeadedBrowserConnector,
  redactLauncherText,
  validateIsolatedTempDirPath,
  validateLoopbackCdpEndpoint,
  type CdpTransport,
  type HeadedBrowserFamily,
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

  it('fails closed on non-loopback hosts, privileged ports, queries, port mismatch, credentials, and traversal', () => {
    const badEndpoints = [
      'ws://evil.example:9222/devtools/browser/x',
      'ws://localhost.evil.com:9222/devtools/browser/x',
      'ws://0.0.0.0:9222/devtools/browser/x',
      'ws://127.0.0.1:80/devtools/browser/x',
      'ws://127.0.0.1:0/devtools/browser/x',
      'ws://user:pass@127.0.0.1:9222/devtools/browser/x',
      'ws://127.0.0.1:9222/devtools/browser/x?token=secret',
      'ws://127.0.0.1:9222/devtools/browser/x#frag',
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

  it('validates controlled isolated temp directory paths and rejects root, system dirs, and uncontrolled dirs', () => {
    expect(validateIsolatedTempDirPath('/tmp/duduclaw-headed-oauth-xyz/downloads')).toBe(
      '/tmp/duduclaw-headed-oauth-xyz/downloads',
    );
    expect(validateIsolatedTempDirPath('C:\\Users\\example-user\\AppData\\Local\\Temp\\duduclaw-1')).toBe(
      'C:\\Users\\example-user\\AppData\\Local\\Temp\\duduclaw-1',
    );
    for (const bad of [
      '/',
      'C:\\',
      '/etc',
      '/etc/duduclaw-fake',
      '/Users/example-user/.ssh',
      'C:\\Windows\\System32\\duduclaw-fake',
      'relative/duduclaw-dir',
      '/tmp/duduclaw-1/../etc',
      '/tmp/duduclaw-1\0bad',
    ]) {
      expect(validateIsolatedTempDirPath(bad)).toBeNull();
    }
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

  it('launches headed browser via closed browser_family enum (zero path args), queries loopback CDP, and cleans up', async () => {
    const invoke = vi.fn<TauriInvokeFn>(async (cmd) => {
      if (cmd === TAURI_HEADED_LAUNCHER_COMMANDS.probe) {
        return {
          supported: true,
          browser_family: 'chrome',
          platform: 'macos',
        };
      }
      if (cmd === TAURI_HEADED_LAUNCHER_COMMANDS.launch) {
        return {
          session_id: 'headed-sess-42',
          cdp_port: 49222,
          cdp_ws_url: 'ws://127.0.0.1:49222/devtools/browser/uuid-42',
          isolated_download_dir: '/private/var/folders/xx/duduclaw-headed-oauth-42/downloads',
          browser_family: 'chrome',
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
      preferredBrowserFamily: 'chrome',
    });
    expect(launched.ok).toBe(true);
    if (!launched.ok) return;

    expect(launched.session).toEqual({
      sessionId: 'headed-sess-42',
      cdpPort: 49222,
      cdpWsUrl: 'ws://127.0.0.1:49222/devtools/browser/uuid-42',
      isolatedDownloadDir: '/private/var/folders/xx/duduclaw-headed-oauth-42/downloads',
      browserFamily: 'chrome',
      isolationDomain: ISOLATION_DOMAIN,
    });
    // Strictly sends closed `preferred_browser_family` enum, NEVER `preferred_browser_executable`.
    const launchArgs = invoke.mock.calls.find(
      ([cmd]) => cmd === TAURI_HEADED_LAUNCHER_COMMANDS.launch,
    )?.[1];
    expect(launchArgs).toEqual({
      initial_url: 'https://console.cloud.google.com/projectcreate?hl=en',
      isolation_domain: ISOLATION_DOMAIN,
      headless: false,
      enforce_dir_mode_0700: true,
      preferred_browser_family: 'chrome',
    });
    expect(launchArgs).not.toHaveProperty('preferred_browser_executable');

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
    expect(launcher.getActiveSessionIds()).toEqual([]);
  });

  it('rejects unsupported browser family, non-default ports, myaccount host, and sensitive outbound payloads without calling IPC', async () => {
    const invoke = vi.fn<TauriInvokeFn>();
    const launcher = new TauriHeadedBrowserLauncher({
      getRuntime: () => ({ core: { invoke } }),
    });

    const badFamily = await launcher.launch({
      initialUrl: 'https://console.cloud.google.com/projectcreate?hl=en',
      preferredBrowserFamily: '/bin/sh' as unknown as HeadedBrowserFamily,
    });
    expect(badFamily.ok).toBe(false);
    if (!badFamily.ok) expect(badFamily.reason).toBe('invalid_browser_family');

    const nonDefaultPort = await launcher.launch({
      initialUrl: 'https://console.cloud.google.com:8443/projectcreate?hl=en',
    });
    expect(nonDefaultPort.ok).toBe(false);
    if (!nonDefaultPort.ok) expect(nonDefaultPort.reason).toBe('invalid_initial_url');

    const myAccountHost = await launcher.launch({
      initialUrl: 'https://myaccount.google.com/permissions',
    });
    expect(myAccountHost.ok).toBe(false);
    if (!myAccountHost.ok) expect(myAccountHost.reason).toBe('invalid_initial_url');

    const secretOutbound = await launcher.launch({
      initialUrl: 'https://console.cloud.google.com/projectcreate?hl=en',
      ...({ password: 'leaked-password' } as Record<string, unknown>),
    });
    expect(secretOutbound.ok).toBe(false);
    if (!secretOutbound.ok) expect(secretOutbound.reason).toBe('sensitive_payload_rejected');

    expect(invoke).not.toHaveBeenCalled();
  });

  it('fails closed on missing cdp_port, non-loopback CDP, uncontrolled temp dir, sensitive inbound fields, and session mismatch', async () => {
    const invoke = vi.fn<TauriInvokeFn>(async (cmd) => {
      if (cmd === TAURI_HEADED_LAUNCHER_COMMANDS.cleanup) {
        return {
          session_id: 's-1',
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

    // 1. Missing cdp_port must NOT bypass port validation
    invoke.mockImplementationOnce(async () => ({
      session_id: 's-missing-port',
      cdp_ws_url: 'ws://127.0.0.1:49222/devtools/browser/abc',
      isolated_download_dir: '/tmp/duduclaw-headed-oauth-1/downloads',
    }));
    const missingPortRes = await launcher.launch({
      initialUrl: 'https://console.cloud.google.com/projectcreate?hl=en',
    });
    expect(missingPortRes.ok).toBe(false);
    if (!missingPortRes.ok) expect(missingPortRes.reason).toBe('invalid_cdp_endpoint');
    expect(invoke).toHaveBeenCalledWith(
      TAURI_HEADED_LAUNCHER_COMMANDS.cleanup,
      expect.objectContaining({ session_id: 's-missing-port', reason: 'invalid_cdp_endpoint' }),
    );

    // 2. Uncontrolled temp dir triggers proactive cleanup
    invoke.mockImplementationOnce(async () => ({
      session_id: 's-bad-dir',
      cdp_port: 49222,
      cdp_ws_url: 'ws://127.0.0.1:49222/devtools/browser/abc',
      isolated_download_dir: '/Users/example-user/.ssh',
    }));
    const badDirRes = await launcher.launch({
      initialUrl: 'https://console.cloud.google.com/projectcreate?hl=en',
    });
    expect(badDirRes.ok).toBe(false);
    if (!badDirRes.ok) expect(badDirRes.reason).toBe('invalid_isolated_dir');
    expect(invoke).toHaveBeenCalledWith(
      TAURI_HEADED_LAUNCHER_COMMANDS.cleanup,
      expect.objectContaining({ session_id: 's-bad-dir', reason: 'invalid_isolated_dir' }),
    );

    // 3. Inbound response with forbidden sensitive field triggers fail-closed rejection + cleanup
    invoke.mockImplementationOnce(async () => ({
      session_id: 's-secret-resp',
      cdp_port: 49222,
      cdp_ws_url: 'ws://127.0.0.1:49222/devtools/browser/abc',
      isolated_download_dir: '/tmp/duduclaw-headed-oauth-2/downloads',
      cookie: 'SID=secret-session-cookie',
    }));
    const secretResp = await launcher.launch({
      initialUrl: 'https://console.cloud.google.com/projectcreate?hl=en',
    });
    expect(secretResp.ok).toBe(false);
    if (!secretResp.ok) expect(secretResp.reason).toBe('sensitive_payload_rejected');
    expect(invoke).toHaveBeenCalledWith(
      TAURI_HEADED_LAUNCHER_COMMANDS.cleanup,
      expect.objectContaining({ session_id: 's-secret-resp', reason: 'sensitive_payload_rejected' }),
    );

    // 4. queryCdpEndpoint rejects session_id mismatch and non-loopback endpoint
    invoke.mockImplementationOnce(async () => ({
      session_id: 'wrong-session',
      running: true,
      cdp_port: 49222,
      cdp_ws_url: 'ws://127.0.0.1:49222/devtools/browser/abc',
    }));
    const mismatchRes = await launcher.queryCdpEndpoint('expected-session');
    expect(mismatchRes.ok).toBe(false);
    if (!mismatchRes.ok) expect(mismatchRes.reason).toBe('session_mismatch');

    // 5. probe() classifies non-browser-not-found reasons accurately
    invoke.mockImplementationOnce(async () => ({
      supported: false,
      reason: 'unsupported_platform',
    }));
    const probeRes = await launcher.probe();
    expect(probeRes.available).toBe(false);
    expect(probeRes.reason).toBe('unsupported_platform');
  });

  it('redacts GOCSPX, Bearer, Authorization, Proxy-Authorization, multi-part Cookie, Set-Cookie, refresh_token, and password in IPC errors', async () => {
    const secretFixture = ['GOCSPX', 'leak', 'canary', '9999'].join('-');
    const refreshFixture = ['1//', 'test', 'refresh', '000000000000'].join('');
    const rawMsg = [
      `Command google_headed_browser_launch not found; ${secretFixture} Bearer tok_demo_0000`,
      'Authorization: Basic user_pass_demo_0000',
      'Proxy-Authorization: Basic proxy_demo_0000',
      'Cookie: SID=abc_demo_1; HSID=def_demo_2',
      'Set-Cookie: session_id=xyz_demo_3; HttpOnly',
      `refresh_token=${refreshFixture} password=pw99`,
    ].join('\n');
    const redacted = redactLauncherText(rawMsg);
    for (const secret of [
      secretFixture,
      'tok_demo_0000',
      'user_pass_demo_0000',
      'proxy_demo_0000',
      'abc_demo_1',
      'def_demo_2',
      'xyz_demo_3',
      refreshFixture,
      'pw99',
    ]) {
      expect(redacted).not.toContain(secret);
    }

    const invoke = vi.fn<TauriInvokeFn>().mockRejectedValue(new Error(rawMsg));
    const launcher = new TauriHeadedBrowserLauncher({
      getRuntime: () => ({ core: { invoke } }),
    });
    const outcome = await launcher.launch({
      initialUrl: 'https://console.cloud.google.com/projectcreate?hl=en',
    });
    expect(outcome.ok).toBe(false);
    if (!outcome.ok) {
      expect(outcome.reason).toBe('command_not_registered');
      expect(outcome.message).not.toContain(secretFixture);
      expect(outcome.message).not.toContain('user_pass_demo_0000');
      expect(outcome.message).not.toContain('def_demo_2');
      expect(outcome.message).not.toContain('pw99');
    }

    // Session IDs containing `..` are rejected fail-closed before IPC.
    const badSess = await launcher.queryCdpEndpoint('bad..session');
    expect(badSess.ok).toBe(false);
    if (!badSess.ok) expect(badSess.reason).toBe('ipc_error');
  });

  it('bridges cleanly to CdpBrowserDriver, cleans up on close(), and cleans up on cdp_connect_failed', async () => {
    const invoke = vi.fn<TauriInvokeFn>(async (cmd) => {
      if (cmd === TAURI_HEADED_LAUNCHER_COMMANDS.launch) {
        return {
          session_id: 'cdp-bridge-1',
          cdp_port: 51234,
          cdp_ws_url: 'ws://127.0.0.1:51234/devtools/browser/bridge-1',
          isolated_download_dir: '/tmp/duduclaw-headed-oauth-bridge-1/downloads',
          browser_family: 'chromium',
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
      isolatedDownloadDir: '/tmp/duduclaw-headed-oauth-bridge-1/downloads',
      initialUrl: 'https://console.cloud.google.com/projectcreate?hl=en',
      headless: false,
      isolationContext: { domain: ISOLATION_DOMAIN },
    });
    expect(info.sessionId).toBe('cdp-bridge-1');

    await driver.close();
    expect(closeTransport).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith(TAURI_HEADED_LAUNCHER_COMMANDS.cleanup, {
      session_id: 'cdp-bridge-1',
      cleanup_mode: 'secure_wipe_and_remove',
      reason: 'driver_closed',
    });

    // Verify cleanup runs when connectCdpTransport rejects
    const failingConnector = createTauriHeadedBrowserConnector({
      launcher,
      connectCdpTransport: vi.fn().mockRejectedValue(new Error('ws handshake failed Bearer secretTok')),
    });
    const failingDriver = new CdpBrowserDriver(failingConnector);
    await expect(
      failingDriver.launch({
        isolatedDownloadDir: '/tmp/duduclaw-headed-oauth-bridge-1/downloads',
        initialUrl: 'https://console.cloud.google.com/projectcreate?hl=en',
        headless: false,
        isolationContext: { domain: ISOLATION_DOMAIN },
      }),
    ).rejects.toThrow(/\[REDACTED_SECRET\]/);
    expect(invoke).toHaveBeenCalledWith(TAURI_HEADED_LAUNCHER_COMMANDS.cleanup, {
      session_id: 'cdp-bridge-1',
      cleanup_mode: 'secure_wipe_and_remove',
      reason: 'cdp_connect_failed',
    });
  });
});
