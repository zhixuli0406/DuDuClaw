/**
 * Typed Tauri IPC bridge contract for launching a headed Chromium/Chrome
 * browser session for the RM-247 WP3/WP4 Google OAuth App Auto-Builder.
 *
 * Security & Isolation Invariants:
 * 1. Physical isolation: strictly enforces `user-headed-oauth-builder` domain
 *    and refuses headless mode, Docker `computer_use_sessions`, or LLM vision.
 * 2. Zero-Exposure & No-Screenshot contract: compile-time `never` guards and a
 *    frozen IPC command allowlist ensure this launcher exposes zero screenshot,
 *    DOM snapshot, or arbitrary eval interfaces and never handles or returns
 *    plaintext `client_secret` values. All error messages pass through
 *    `redactSecretText`.
 * 3. Loopback-only CDP boundary: CDP endpoints returned from Tauri are verified
 *    via `URL` parsing against exact loopback hostnames (`127.0.0.1`,
 *    `localhost`, `[::1]`) and unprivileged ports (`1024..65535`).
 * 4. Fail-closed fallback: outside Tauri or upon any probe/launch/validation
 *    error, the launcher automatically degrades to `external_stepper` with a
 *    complete `StepCardFallbackPlan`.
 */

import {
  assertPhysicallyIsolated,
  type CdpTransport,
  type HeadedBrowserConnector,
} from './cdpDriver';
import {
  ISOLATION_DOMAIN,
  type HeadedBrowserLaunchOptions,
  type IsolationContext,
  type StepCardFallbackPlan,
} from './types';
import {
  buildBatchApiEnableUrl,
  buildOAuthClientCreateUrlEn,
  buildOAuthConsentUrl,
  buildProjectCreateUrl,
  buildRequiredRedirectUris,
  isValidGcpProjectId,
  validateAllowedGoogleUrl,
} from './urlBuilder';
import { redactSecretText } from './zeroExposureCapture';

/** Frozen allowlist of Tauri Rust commands permitted for the headed browser launcher. */
export const TAURI_HEADED_LAUNCHER_COMMANDS = {
  probe: 'google_headed_browser_probe',
  launch: 'google_headed_browser_launch',
  queryCdpEndpoint: 'google_headed_browser_cdp_endpoint',
  cleanup: 'google_headed_browser_cleanup',
} as const;

export type TauriHeadedLauncherCommand =
  (typeof TAURI_HEADED_LAUNCHER_COMMANDS)[keyof typeof TAURI_HEADED_LAUNCHER_COMMANDS];

const ALLOWED_LAUNCHER_COMMANDS = new Set<string>(
  Object.values(TAURI_HEADED_LAUNCHER_COMMANDS),
);

const LOOPBACK_HOSTS = new Set(['127.0.0.1', 'localhost', '[::1]', '::1']);
const ALLOWED_CDP_PROTOCOLS = new Set(['http:', 'ws:']);
const MIN_UNPRIVILEGED_PORT = 1024;
const MAX_TCP_PORT = 65535;
const CONTROL_CHAR_RE = /[\x00-\x1f\x7f]/;
const SAFE_SESSION_ID_RE = /^[A-Za-z0-9._-]{1,128}$/;

export type TauriInvokeFn = (
  cmd: string,
  args?: Record<string, unknown>,
) => Promise<unknown>;

export interface TauriHeadedRuntime {
  readonly core?: {
    readonly invoke?: TauriInvokeFn;
  };
}

export type TauriHeadedFallbackReason =
  | 'not_tauri_runtime'
  | 'command_not_registered'
  | 'browser_not_found'
  | 'isolation_violation'
  | 'invalid_initial_url'
  | 'invalid_cdp_endpoint'
  | 'invalid_isolated_dir'
  | 'ipc_error';

/** Wire response from Rust command `google_headed_browser_probe`. */
export interface TauriHeadedProbeWireResponse {
  readonly supported: boolean;
  readonly browser_executable?: string | null;
  readonly browser_family?: 'chrome' | 'chromium' | 'edge' | 'brave' | 'unknown' | null;
  readonly platform?: string | null;
  readonly reason?: string | null;
}

/** Wire request to Rust command `google_headed_browser_launch`. */
export interface TauriHeadedLaunchWireRequest {
  readonly initial_url: string;
  readonly isolation_domain: typeof ISOLATION_DOMAIN;
  readonly headless: false;
  readonly enforce_dir_mode_0700: true;
  readonly preferred_browser_executable?: string | null;
}

/** Wire response from Rust command `google_headed_browser_launch`. */
export interface TauriHeadedLaunchWireResponse {
  readonly session_id: string;
  readonly cdp_port: number;
  readonly cdp_ws_url: string;
  readonly isolated_download_dir: string;
  readonly browser_executable?: string | null;
  readonly pid?: number | null;
}

/** Wire response from Rust command `google_headed_browser_cdp_endpoint`. */
export interface TauriCdpEndpointWireResponse {
  readonly session_id: string;
  readonly running: boolean;
  readonly cdp_port: number;
  readonly cdp_ws_url: string;
}

/** Wire response from Rust command `google_headed_browser_cleanup`. */
export interface TauriHeadedCleanupWireResponse {
  readonly session_id: string;
  readonly process_terminated: boolean;
  readonly temp_dir_removed: boolean;
  readonly files_wiped: number;
}

export interface TauriHeadedProbeResult {
  readonly available: boolean;
  readonly browserExecutable?: string;
  readonly browserFamily?: 'chrome' | 'chromium' | 'edge' | 'brave' | 'unknown';
  readonly fallbackMode: 'tauri_headed' | 'external_stepper';
  readonly reason?: TauriHeadedFallbackReason;
  readonly message?: string;
}

export interface ValidatedLoopbackCdpEndpoint {
  readonly url: string;
  readonly protocol: 'http:' | 'ws:';
  readonly hostname: string;
  readonly port: number;
}

export interface TauriHeadedSession {
  readonly sessionId: string;
  readonly cdpPort: number;
  readonly cdpWsUrl: string;
  readonly isolatedDownloadDir: string;
  readonly browserExecutable?: string;
  readonly isolationDomain: typeof ISOLATION_DOMAIN;
}

export interface TauriHeadedLaunchRequest {
  readonly initialUrl: string;
  readonly isolationContext?: IsolationContext;
  readonly preferredBrowserExecutable?: string;
  readonly gatewayBaseUrl?: string;
  readonly lockedProjectId?: string;
  readonly authUser?: string;
  readonly includeChatApi?: boolean;
  readonly includeMeetApi?: boolean;
}

export type TauriHeadedLaunchOutcome =
  | {
      readonly ok: true;
      readonly mode: 'tauri_headed';
      readonly session: TauriHeadedSession;
    }
  | {
      readonly ok: false;
      readonly fallbackMode: 'external_stepper';
      readonly reason: TauriHeadedFallbackReason;
      readonly message: string;
      readonly fallbackPlan: StepCardFallbackPlan;
    };

export type TauriCdpEndpointResult =
  | {
      readonly ok: true;
      readonly sessionId: string;
      readonly running: boolean;
      readonly cdpPort: number;
      readonly cdpWsUrl: string;
    }
  | {
      readonly ok: false;
      readonly fallbackMode: 'external_stepper';
      readonly reason: TauriHeadedFallbackReason;
      readonly message: string;
    };

export interface TauriHeadedCleanupResult {
  readonly cleaned: boolean;
  readonly processTerminated: boolean;
  readonly tempDirRemoved: boolean;
  readonly filesWiped: number;
  readonly reason?: TauriHeadedFallbackReason;
  readonly message?: string;
}

function defaultGetTauriRuntime(): TauriHeadedRuntime | undefined {
  if (typeof window === 'undefined') return undefined;
  return (window as unknown as { __TAURI__?: TauriHeadedRuntime }).__TAURI__;
}

function classifyIpcError(err: unknown): {
  readonly reason: TauriHeadedFallbackReason;
  readonly message: string;
} {
  const rawMessage =
    err instanceof Error
      ? err.message
      : typeof err === 'string'
        ? err
        : 'Tauri IPC invocation failed.';
  const safeMessage = redactSecretText(rawMessage);
  const lower = safeMessage.toLowerCase();

  if (
    lower.includes('command') && (lower.includes('not found') || lower.includes('not allowed') || lower.includes('unknown'))
  ) {
    return { reason: 'command_not_registered', message: safeMessage };
  }
  if (lower.includes('browser') && (lower.includes('not found') || lower.includes('missing'))) {
    return { reason: 'browser_not_found', message: safeMessage };
  }
  return { reason: 'ipc_error', message: safeMessage };
}

/**
 * Strictly validate a loopback CDP endpoint URL (`ws://` or `http://` on
 * `127.0.0.1`, `localhost`, or `[::1]`, unprivileged port `1024..65535`).
 * Fails closed by returning `null` on any malformed, non-loopback, or
 * credential-bearing URL.
 */
export function validateLoopbackCdpEndpoint(
  rawUrl: string,
  expectedPort?: number,
): ValidatedLoopbackCdpEndpoint | null {
  if (typeof rawUrl !== 'string' || !rawUrl.trim() || CONTROL_CHAR_RE.test(rawUrl)) {
    return null;
  }
  const trimmed = rawUrl.trim();
  const lowerRaw = trimmed.toLowerCase();
  // Check raw input before URL normalization so `/devtools/../../etc/passwd` cannot hide traversal.
  if (
    lowerRaw.includes('..')
    || lowerRaw.includes('%2e')
    || lowerRaw.includes('%5c')
    || lowerRaw.includes('\\')
  ) {
    return null;
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return null;
  }
  if (!ALLOWED_CDP_PROTOCOLS.has(parsed.protocol)) {
    return null;
  }
  if (parsed.username !== '' || parsed.password !== '' || parsed.hash !== '') {
    return null;
  }
  const hostname = parsed.hostname.toLowerCase();
  if (!LOOPBACK_HOSTS.has(hostname)) {
    return null;
  }
  const port = Number(parsed.port);
  if (
    !parsed.port
    || !Number.isInteger(port)
    || port < MIN_UNPRIVILEGED_PORT
    || port > MAX_TCP_PORT
  ) {
    return null;
  }
  if (expectedPort !== undefined && port !== expectedPort) {
    return null;
  }
  const lowerPath = parsed.pathname.toLowerCase();
  if (
    lowerPath.includes('..')
    || lowerPath.includes('%2e')
    || lowerPath.includes('%5c')
    || (!lowerPath.startsWith('/devtools/') && !lowerPath.startsWith('/json'))
  ) {
    return null;
  }
  return {
    url: parsed.toString(),
    protocol: parsed.protocol as 'http:' | 'ws:',
    hostname,
    port,
  };
}

/**
 * Strictly validate an isolated temporary download directory path returned by
 * the native desktop shell. Rejects empty paths, relative paths, control chars,
 * and directory traversal segments (`..`).
 */
export function validateIsolatedTempDirPath(rawPath: string): string | null {
  if (typeof rawPath !== 'string') return null;
  const trimmed = rawPath.trim();
  if (!trimmed || CONTROL_CHAR_RE.test(trimmed)) return null;
  const isPosixAbsolute = trimmed.startsWith('/');
  const isWindowsAbsolute = /^[A-Za-z]:[\\/]/.test(trimmed);
  if (!isPosixAbsolute && !isWindowsAbsolute) {
    return null;
  }
  const segments = trimmed.split(/[\\/]+/);
  if (segments.some((seg) => seg === '..')) {
    return null;
  }
  return trimmed;
}

/**
 * Build a safe External Browser Stepper fallback plan whenever native headed
 * browser launch is unavailable or fails closed.
 */
export function buildExternalStepperFallbackPlan(params: {
  readonly reason: string;
  readonly gatewayBaseUrl?: string;
  readonly lockedProjectId?: string;
  readonly authUser?: string;
  readonly includeChatApi?: boolean;
  readonly includeMeetApi?: boolean;
}): StepCardFallbackPlan {
  const safeProjectId =
    params.lockedProjectId && isValidGcpProjectId(params.lockedProjectId)
      ? params.lockedProjectId
      : undefined;

  let requiredRedirectUris: readonly string[] = [];
  if (params.gatewayBaseUrl) {
    try {
      requiredRedirectUris = buildRequiredRedirectUris(params.gatewayBaseUrl);
    } catch {
      requiredRedirectUris = [];
    }
  }

  const cards = [
    {
      id: 'create_project',
      title: 'Create or select Google Cloud project',
      url: buildProjectCreateUrl(params.authUser),
      notes: 'Copy the final Project ID or Console URL after creation.',
    },
    ...(safeProjectId
      ? [
          {
            id: 'enable_apis',
            title: 'Enable Google Workspace APIs in one batch',
            url: buildBatchApiEnableUrl({
              projectId: safeProjectId,
              authUser: params.authUser,
              includeChat: params.includeChatApi,
              includeMeet: params.includeMeetApi,
            }),
            notes: 'Confirm batch enablement for your locked Project ID.',
          },
          {
            id: 'oauth_consent',
            title: 'Configure Google Auth Platform consent',
            url: buildOAuthConsentUrl({
              projectId: safeProjectId,
              authUser: params.authUser,
            }),
            notes: 'Accept Google User Data Policy yourself.',
          },
          {
            id: 'create_oauth_client',
            title: 'Create Web OAuth Client (hl=en) and download JSON',
            url: buildOAuthClientCreateUrlEn({
              projectId: safeProjectId,
              authUser: params.authUser,
            }),
            notes: 'Paste all required Redirect URIs, download client_secret_*.json, and upload it in the dropzone.',
          },
        ]
      : []),
  ];

  return {
    reason: redactSecretText(params.reason),
    failedState: 'launch_headed_browser',
    lockedProjectId: safeProjectId,
    requiredRedirectUris,
    cards,
  };
}

export interface TauriHeadedBrowserLauncherOptions {
  /** Optional Tauri runtime resolver override for deterministic tests. */
  readonly getRuntime?: () => TauriHeadedRuntime | undefined;
}

/**
 * Typed, Zero-Exposure Tauri IPC launcher for the headed Chromium/Chrome
 * auto-builder session.
 *
 * Compile-time `never` guards prohibit screenshot, snapshot, or raw DOM-read
 * methods from ever being added to this contract.
 */
export class TauriHeadedBrowserLauncher {
  declare readonly screenshot?: never;
  declare readonly captureScreenshot?: never;
  declare readonly capturePageSnapshot?: never;
  declare readonly getOuterHtml?: never;
  declare readonly readDomText?: never;

  private readonly getRuntime: () => TauriHeadedRuntime | undefined;
  private readonly activeSessions = new Map<string, TauriHeadedSession>();

  constructor(options: TauriHeadedBrowserLauncherOptions = {}) {
    this.getRuntime = options.getRuntime ?? defaultGetTauriRuntime;
  }

  private getInvoke(): TauriInvokeFn | null {
    const fn = this.getRuntime()?.core?.invoke;
    return typeof fn === 'function' ? fn : null;
  }

  private async invokeAllowlisted<T>(
    command: TauriHeadedLauncherCommand,
    args?: Record<string, unknown>,
  ): Promise<T> {
    if (!ALLOWED_LAUNCHER_COMMANDS.has(command)) {
      throw new Error(`Blocked Tauri IPC command: "${command}" is not allowlisted.`);
    }
    const invoke = this.getInvoke();
    if (!invoke) {
      throw new Error('not_tauri_runtime');
    }
    return (await invoke(command, args)) as T;
  }

  /** Probe native headed Chromium/Chrome availability. Fails closed to `external_stepper`. */
  async probe(): Promise<TauriHeadedProbeResult> {
    if (!this.getInvoke()) {
      return {
        available: false,
        fallbackMode: 'external_stepper',
        reason: 'not_tauri_runtime',
        message: 'Running outside the Tauri desktop shell; falling back to External Browser Stepper.',
      };
    }

    try {
      const wire = await this.invokeAllowlisted<TauriHeadedProbeWireResponse | null>(
        TAURI_HEADED_LAUNCHER_COMMANDS.probe,
      );
      if (!wire || typeof wire !== 'object' || wire.supported !== true) {
        const rawReason = typeof wire?.reason === 'string' ? redactSecretText(wire.reason) : '';
        const reason: TauriHeadedFallbackReason =
          rawReason.toLowerCase().includes('not found') || rawReason.toLowerCase().includes('missing')
            ? 'browser_not_found'
            : 'browser_not_found';
        return {
          available: false,
          fallbackMode: 'external_stepper',
          reason,
          message: rawReason || 'No supported Chromium/Chrome browser was detected on this desktop.',
        };
      }

      return {
        available: true,
        fallbackMode: 'tauri_headed',
        browserExecutable:
          typeof wire.browser_executable === 'string' && wire.browser_executable.trim()
            ? wire.browser_executable.trim()
            : undefined,
        browserFamily: wire.browser_family ?? undefined,
      };
    } catch (err) {
      const classified = classifyIpcError(err);
      return {
        available: false,
        fallbackMode: 'external_stepper',
        reason: classified.reason,
        message: classified.message,
      };
    }
  }

  /**
   * Launch an isolated, headed Chromium/Chrome window bound to a loopback CDP
   * port with an OS-enforced `0700` temporary download directory.
   *
   * On any non-Tauri runtime, isolation violation, invalid loopback CDP port,
   * or IPC error, fails closed and returns `{ ok: false, fallbackMode: 'external_stepper', fallbackPlan }`.
   */
  async launch(request: TauriHeadedLaunchRequest): Promise<TauriHeadedLaunchOutcome> {
    const buildDegraded = (
      reason: TauriHeadedFallbackReason,
      message: string,
    ): TauriHeadedLaunchOutcome => ({
      ok: false,
      fallbackMode: 'external_stepper',
      reason,
      message: redactSecretText(message),
      fallbackPlan: buildExternalStepperFallbackPlan({
        reason,
        gatewayBaseUrl: request.gatewayBaseUrl,
        lockedProjectId: request.lockedProjectId,
        authUser: request.authUser,
        includeChatApi: request.includeChatApi,
        includeMeetApi: request.includeMeetApi,
      }),
    });

    const isolationContext: IsolationContext = request.isolationContext ?? {
      domain: ISOLATION_DOMAIN,
      insideDockerComputerUse: false,
      llmVisionAttached: false,
    };

    try {
      assertPhysicallyIsolated(isolationContext);
    } catch (err) {
      return buildDegraded(
        'isolation_violation',
        err instanceof Error ? err.message : 'Physical isolation check failed.',
      );
    }

    let validatedInitialUrl: string;
    try {
      validatedInitialUrl = validateAllowedGoogleUrl(request.initialUrl).toString();
    } catch (err) {
      return buildDegraded(
        'invalid_initial_url',
        err instanceof Error ? err.message : 'Initial URL is not in the Google allowlist.',
      );
    }

    if (!this.getInvoke()) {
      return buildDegraded(
        'not_tauri_runtime',
        'Tauri desktop runtime is unavailable; use the External Browser Stepper.',
      );
    }

    const payload: TauriHeadedLaunchWireRequest = {
      initial_url: validatedInitialUrl,
      isolation_domain: ISOLATION_DOMAIN,
      headless: false,
      enforce_dir_mode_0700: true,
      preferred_browser_executable: request.preferredBrowserExecutable ?? null,
    };

    try {
      const wire = await this.invokeAllowlisted<TauriHeadedLaunchWireResponse | null>(
        TAURI_HEADED_LAUNCHER_COMMANDS.launch,
        payload as unknown as Record<string, unknown>,
      );

      if (
        !wire
        || typeof wire !== 'object'
        || typeof wire.session_id !== 'string'
        || !SAFE_SESSION_ID_RE.test(wire.session_id)
      ) {
        return buildDegraded('ipc_error', 'Native launcher returned an invalid session identifier.');
      }

      const validatedCdp = validateLoopbackCdpEndpoint(wire.cdp_ws_url, wire.cdp_port);
      if (!validatedCdp) {
        // Fail closed and proactively clean up the orphaned native session.
        await this.cleanup(wire.session_id, { reason: 'invalid_cdp_endpoint' });
        return buildDegraded(
          'invalid_cdp_endpoint',
          'Native launcher returned a non-loopback or invalid CDP endpoint.',
        );
      }

      const validatedDir = validateIsolatedTempDirPath(wire.isolated_download_dir);
      if (!validatedDir) {
        await this.cleanup(wire.session_id, { reason: 'invalid_isolated_dir' });
        return buildDegraded(
          'invalid_isolated_dir',
          'Native launcher returned an unsafe or relative download directory path.',
        );
      }

      const session: TauriHeadedSession = {
        sessionId: wire.session_id,
        cdpPort: validatedCdp.port,
        cdpWsUrl: validatedCdp.url,
        isolatedDownloadDir: validatedDir,
        browserExecutable:
          typeof wire.browser_executable === 'string' && wire.browser_executable.trim()
            ? wire.browser_executable.trim()
            : undefined,
        isolationDomain: ISOLATION_DOMAIN,
      };
      this.activeSessions.set(session.sessionId, session);

      return {
        ok: true,
        mode: 'tauri_headed',
        session,
      };
    } catch (err) {
      const classified = classifyIpcError(err);
      return buildDegraded(classified.reason, classified.message);
    }
  }

  /**
   * Query the loopback CDP port & WebSocket endpoint for an active headed
   * browser session. Strictly rejects non-loopback hosts or privileged ports.
   */
  async queryCdpEndpoint(sessionId: string): Promise<TauriCdpEndpointResult> {
    if (!SAFE_SESSION_ID_RE.test(sessionId)) {
      return {
        ok: false,
        fallbackMode: 'external_stepper',
        reason: 'ipc_error',
        message: 'Invalid headed browser session ID.',
      };
    }
    if (!this.getInvoke()) {
      return {
        ok: false,
        fallbackMode: 'external_stepper',
        reason: 'not_tauri_runtime',
        message: 'Tauri desktop runtime is unavailable.',
      };
    }

    try {
      const wire = await this.invokeAllowlisted<TauriCdpEndpointWireResponse | null>(
        TAURI_HEADED_LAUNCHER_COMMANDS.queryCdpEndpoint,
        { session_id: sessionId },
      );
      if (!wire || typeof wire !== 'object') {
        return {
          ok: false,
          fallbackMode: 'external_stepper',
          reason: 'ipc_error',
          message: 'CDP endpoint query returned an empty response.',
        };
      }
      const validated = validateLoopbackCdpEndpoint(wire.cdp_ws_url, wire.cdp_port);
      if (!validated) {
        return {
          ok: false,
          fallbackMode: 'external_stepper',
          reason: 'invalid_cdp_endpoint',
          message: 'Blocked non-loopback or invalid CDP endpoint returned from native shell.',
        };
      }
      return {
        ok: true,
        sessionId: wire.session_id || sessionId,
        running: wire.running === true,
        cdpPort: validated.port,
        cdpWsUrl: validated.url,
      };
    } catch (err) {
      const classified = classifyIpcError(err);
      return {
        ok: false,
        fallbackMode: 'external_stepper',
        reason: classified.reason,
        message: classified.message,
      };
    }
  }

  /**
   * Terminate the headed browser process and securely wipe & remove the
   * isolated `0700` temporary download directory. Safe and idempotent.
   */
  async cleanup(
    sessionId: string,
    options?: { readonly reason?: string },
  ): Promise<TauriHeadedCleanupResult> {
    this.activeSessions.delete(sessionId);

    if (!SAFE_SESSION_ID_RE.test(sessionId)) {
      return {
        cleaned: false,
        processTerminated: false,
        tempDirRemoved: false,
        filesWiped: 0,
        reason: 'ipc_error',
        message: 'Invalid headed browser session ID.',
      };
    }
    if (!this.getInvoke()) {
      return {
        cleaned: false,
        processTerminated: false,
        tempDirRemoved: false,
        filesWiped: 0,
        reason: 'not_tauri_runtime',
        message: 'Tauri desktop runtime is unavailable.',
      };
    }

    try {
      const wire = await this.invokeAllowlisted<TauriHeadedCleanupWireResponse | null>(
        TAURI_HEADED_LAUNCHER_COMMANDS.cleanup,
        {
          session_id: sessionId,
          cleanup_mode: 'secure_wipe_and_remove',
          reason: options?.reason ?? 'session_finished',
        },
      );
      return {
        cleaned: wire?.temp_dir_removed === true,
        processTerminated: wire?.process_terminated === true,
        tempDirRemoved: wire?.temp_dir_removed === true,
        filesWiped: typeof wire?.files_wiped === 'number' && wire.files_wiped >= 0 ? wire.files_wiped : 0,
      };
    } catch (err) {
      const classified = classifyIpcError(err);
      return {
        cleaned: false,
        processTerminated: false,
        tempDirRemoved: false,
        filesWiped: 0,
        reason: classified.reason,
        message: classified.message,
      };
    }
  }

  /** Clean up every tracked session (e.g. on wizard unmount or app shutdown). */
  async cleanupAll(reason = 'shutdown'): Promise<void> {
    const ids = [...this.activeSessions.keys()];
    await Promise.allSettled(ids.map((id) => this.cleanup(id, { reason })));
  }

  getActiveSessionIds(): readonly string[] {
    return [...this.activeSessions.keys()];
  }
}

export type CdpTransportFactory = (cdpWsUrl: string) => Promise<CdpTransport>;

export interface TauriHeadedConnectorOptions {
  readonly launcher?: TauriHeadedBrowserLauncher;
  readonly connectCdpTransport: CdpTransportFactory;
  readonly gatewayBaseUrl?: string;
  readonly lockedProjectId?: string;
  readonly authUser?: string;
  readonly onFallbackDegraded?: (outcome: Extract<TauriHeadedLaunchOutcome, { ok: false }>) => void;
}

/**
 * Bridge {@link TauriHeadedBrowserLauncher} to {@link HeadedBrowserConnector}
 * so `CdpBrowserDriver` automatically launches through Tauri IPC, validates the
 * loopback CDP endpoint, and cleans up the isolated temp directory on `close()`.
 */
export function createTauriHeadedBrowserConnector(
  options: TauriHeadedConnectorOptions,
): HeadedBrowserConnector {
  const launcher = options.launcher ?? new TauriHeadedBrowserLauncher();

  return {
    async connect(launchOptions: HeadedBrowserLaunchOptions) {
      const outcome = await launcher.launch({
        initialUrl: launchOptions.initialUrl,
        isolationContext: launchOptions.isolationContext,
        gatewayBaseUrl: options.gatewayBaseUrl,
        lockedProjectId: options.lockedProjectId,
        authUser: options.authUser,
      });

      if (!outcome.ok) {
        options.onFallbackDegraded?.(outcome);
        throw new Error(`tauri_headed_fallback:${outcome.reason}:${outcome.message}`);
      }

      const { session } = outcome;
      let rawTransport: CdpTransport;
      try {
        rawTransport = await options.connectCdpTransport(session.cdpWsUrl);
      } catch (err) {
        await launcher.cleanup(session.sessionId, { reason: 'cdp_connect_failed' });
        throw new Error(
          redactSecretText(err instanceof Error ? err.message : 'Failed to connect to loopback CDP endpoint.'),
        );
      }

      let closed = false;
      const guardedTransport: CdpTransport = {
        send: (method, params) => rawTransport.send(method, params),
        close: async () => {
          if (closed) return;
          closed = true;
          try {
            await rawTransport.close();
          } finally {
            await launcher.cleanup(session.sessionId, { reason: 'driver_closed' });
          }
        },
      };

      return {
        sessionId: session.sessionId,
        transport: guardedTransport,
        browserExecutable: session.browserExecutable,
        cdpEndpoint: session.cdpWsUrl,
      };
    },
  };
}
