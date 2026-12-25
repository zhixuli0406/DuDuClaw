import { chmod, lstat, readFile, rm, symlink, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  assertNotHumanOnlyConsentTarget,
  assertPhysicallyIsolated,
  CdpBrowserDriver,
  type CdpTransport,
  type HeadedBrowserConnector,
} from './cdpDriver';
import { HttpRpcGatewayTransport, type GatewayTransport } from './gatewayTransport';
import {
  createIsolatedDownloadDir,
  createNodeCaptureFileSystem,
  type IsolatedDownloadDirHandle,
} from './nodeFileSystem';
import { evaluatePreflightReuse } from './preflightReuse';
import { GoogleAutoBuilderStateMachine } from './stateMachine';
import {
  ISOLATION_DOMAIN,
  REQUIRED_REDIRECT_PATHS,
  type BrowserDriver,
  type BuilderEvent,
  type ConnectActionPayload,
  type GatewayConnectionStatus,
  type GatewayImportResult,
  type GatewayOnboardingInspection,
  type ValidatedGoogleClientPayload,
} from './types';
import {
  buildBatchApiEnableUrl,
  buildOAuthClientCreateUrlEn,
  buildRequiredRedirectUris,
} from './urlBuilder';
import {
  captureAndWipeClientSecretFile,
  MAX_CLIENT_SECRET_FILE_BYTES,
  redactSecretPayload,
  validateGoogleClientJson,
  ZeroExposureError,
} from './zeroExposureCapture';

const ACTIVE_TEMP_DIRS: IsolatedDownloadDirHandle[] = [];

async function makeTempDir(): Promise<IsolatedDownloadDirHandle> {
  const handle = await createIsolatedDownloadDir('duduclaw-wp3-test-');
  ACTIVE_TEMP_DIRS.push(handle);
  return handle;
}

afterEach(async () => {
  while (ACTIVE_TEMP_DIRS.length > 0) {
    const dir = ACTIVE_TEMP_DIRS.pop();
    if (dir) {
      await dir.cleanup();
    }
  }
});

// Construct test canary dynamically so static secret scanners never see a literal secret token.
function makeCanarySecret(suffix = '99421'): string {
  return ['GOCSPX', 'CANARY', 'ZERO', 'EXPOSURE', suffix].join('-');
}

function makeClientJsonBytes(options: {
  readonly clientId?: string;
  readonly clientSecret: string;
  readonly projectId?: string;
  readonly redirectUris: readonly string[];
  readonly authUri?: string;
  readonly tokenUri?: string;
  readonly clientType?: 'web' | 'installed';
}): Uint8Array {
  const key = options.clientType ?? 'web';
  const doc = {
    [key]: {
      client_id: options.clientId ?? '1234567890-wp3test.apps.googleusercontent.com',
      project_id: options.projectId ?? 'my-proj-48291',
      auth_uri: options.authUri ?? 'https://accounts.google.com/o/oauth2/auth',
      token_uri: options.tokenUri ?? 'https://oauth2.googleapis.com/token',
      client_secret: options.clientSecret,
      redirect_uris: [...options.redirectUris],
    },
  };
  return new TextEncoder().encode(JSON.stringify(doc, null, 2));
}

interface MockHarnessOptions {
  readonly gatewayBaseUrl?: string;
  readonly deploymentMode?: 'local' | 'remote_enterprise';
  readonly existingApp?: GatewayOnboardingInspection['existingApp'];
  readonly uncertainRevokeLockActive?: boolean;
  readonly signInPollsBeforeReady?: number;
  readonly consentPollsBeforeReady?: number;
  readonly oauthPollsBeforeConnected?: number | 'never';
  readonly initialProjectId?: string;
  readonly finalDynamicProjectId?: string;
  readonly canarySecret?: string;
  readonly isolatedDownloadDir: string;
  readonly onImportOverride?: (
    payload: ValidatedGoogleClientPayload,
  ) => Promise<GatewayImportResult>;
  readonly overrideDownloadPayloadBytes?: Uint8Array;
}

function createSimulationHarness(options: MockHarnessOptions) {
  const gatewayBaseUrl = options.gatewayBaseUrl ?? 'http://127.0.0.1:18889';
  const expectedRedirects = buildRequiredRedirectUris(gatewayBaseUrl);
  const canarySecret = options.canarySecret ?? makeCanarySecret();
  const initialProjectId = options.initialProjectId ?? 'my-proj';
  const finalProjectId = options.finalDynamicProjectId ?? 'my-proj-48291';

  const navigatedUrls: string[] = [];
  const cdpCommands: string[] = [];
  let signInChecks = 0;
  let consentChecks = 0;
  let dynamicIdChecks = 0;
  let oauthChecks = 0;
  let browserClosed = false;
  let launchCount = 0;
  let selectProjectCount = 0;
  let fillClientFormCount = 0;
  let lastFormInput: Record<string, unknown> | null = null;
  let downloadedFilename: string | null = null;

  let storedCredentials = Boolean(options.existingApp?.usable);
  let connectedAccounts: string[] = [...(options.existingApp?.connectedAccounts ?? [])];

  const cdpTransport: CdpTransport = {
    send: async <T = Record<string, unknown>>(
      method: string,
      params?: Record<string, unknown>,
    ): Promise<T> => {
      cdpCommands.push(method);

      if (method === 'Browser.setDownloadBehavior') {
        return {} as T;
      }
      if (method === 'Page.navigate') {
        navigatedUrls.push(String(params?.url ?? ''));
        return {} as T;
      }
      if (method === 'Runtime.evaluate') {
        const expr = String(params?.expression ?? '');

        if (expr.includes('__duduclawPollSignIn')) {
          signInChecks += 1;
          const threshold = options.signInPollsBeforeReady ?? 2;
          if (signInChecks >= threshold) {
            return {
              result: {
                value: {
                  signedIn: true,
                  accountEmail: 'owner@example.com',
                  accountType: 'google_workspace',
                  currentHost: 'console.cloud.google.com',
                },
              },
            } as T;
          }
          return { result: { value: { signedIn: false } } } as T;
        }

        if (expr.includes('__duduclawPrepareProject')) {
          selectProjectCount += 1;
          return {
            result: {
              value: {
                mode: 'create_new',
                initialProjectId,
              },
            },
          } as T;
        }

        if (expr.includes('__duduclawReadDynamicProjectId')) {
          dynamicIdChecks += 1;
          if (dynamicIdChecks < 3) {
            return {
              result: {
                value: {
                  projectId: initialProjectId,
                  stable: false,
                  validationPending: true,
                  hasValidationError: false,
                },
              },
            } as T;
          }
          return {
            result: {
              value: {
                projectId: finalProjectId,
                stable: true,
                validationPending: false,
                hasValidationError: false,
              },
            },
          } as T;
        }

        if (expr.includes('__duduclawCommitProjectCreate')) {
          return {
            result: {
              value: {
                committedUrl: `https://console.cloud.google.com/home/dashboard?project=${finalProjectId}`,
                observedProjectId: finalProjectId,
              },
            },
          } as T;
        }

        if (expr.includes('__duduclawConfirmEnableApis')) {
          return {
            result: {
              value: {
                enabledApis: ['gmail.googleapis.com'],
                allEnabled: true,
              },
            },
          } as T;
        }

        if (expr.includes('__duduclawPollConsentStatus')) {
          consentChecks += 1;
          const threshold = options.consentPollsBeforeReady ?? 2;
          if (consentChecks >= threshold) {
            return {
              result: {
                value: {
                  policyAcceptedByHuman: true,
                  aiPoweredAgentChecked: true,
                  consentCompleted: true,
                  audienceType: 'internal',
                },
              },
            } as T;
          }
          return {
            result: {
              value: {
                policyAcceptedByHuman: false,
                aiPoweredAgentChecked: false,
                consentCompleted: false,
              },
            },
          } as T;
        }

        if (expr.includes('__duduclawFillOAuthClientForm')) {
          fillClientFormCount += 1;
          const jsonStart = expr.indexOf('(') + 1;
          const jsonEnd = expr.lastIndexOf(')');
          lastFormInput = JSON.parse(expr.slice(jsonStart, jsonEnd)) as Record<string, unknown>;
          return {
            result: {
              value: {
                navigatedLocale: 'en',
                redirectUrisWritten: lastFormInput.redirectUris as string[],
                aiPoweredAgentSelected: lastFormInput.selectAiPoweredAgent === true,
                submitted: true,
              },
            },
          } as T;
        }

        if (expr.includes('Download JSON')) {
          downloadedFilename = 'client_secret_1234567890-wp3test.apps.googleusercontent.com.json';
          const payloadBytes =
            options.overrideDownloadPayloadBytes ??
            makeClientJsonBytes({
              clientSecret: canarySecret,
              projectId: finalProjectId,
              redirectUris: expectedRedirects,
            });
          await writeFile(join(options.isolatedDownloadDir, downloadedFilename), payloadBytes);
          return { result: { value: true } } as T;
        }

        if (expr.includes('=== "OK"')) {
          return { result: { value: true } } as T;
        }
      }

      return {} as T;
    },
    close: async () => {
      browserClosed = true;
    },
  };

  const connector: HeadedBrowserConnector = {
    connect: async () => {
      launchCount += 1;
      return {
        sessionId: 'headed-cdp-session-1',
        transport: cdpTransport,
        browserExecutable: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
        cdpEndpoint: 'ws://127.0.0.1:9222/devtools/browser/test',
      };
    },
  };

  const cdpDriver = new CdpBrowserDriver(connector);

  const gateway: GatewayTransport = {
    deploymentMode: options.deploymentMode ?? 'local',
    gatewayBaseUrl,
    inspectOnboardingState: async (): Promise<GatewayOnboardingInspection> => ({
      deploymentMode: options.deploymentMode ?? 'local',
      gatewayBaseUrl,
      uncertainRevokeLockActive: options.uncertainRevokeLockActive ?? false,
      existingApp: options.existingApp ?? {
        usable: false,
        hasSecret: false,
        redirectUris: [],
        connectedAccounts: [],
      },
    }),
    importGoogleClientJson: async (
      payload: ValidatedGoogleClientPayload,
    ): Promise<GatewayImportResult> => {
      if (options.onImportOverride) {
        return options.onImportOverride(payload);
      }
      storedCredentials = true;
      return {
        clientImported: true,
        metadata: {
          clientId: payload.clientId,
          secretLast4: `****${payload.clientSecret.slice(-4)}`,
          hasSecret: true,
          encryptedPrefix: 'enc:v1:',
          redirectUris: [...payload.redirectUris],
        },
        connectedAccounts: [...connectedAccounts],
        oauthStatus:
          connectedAccounts.length > 0 ? 'connected' : 'credentials_stored_awaiting_oauth',
      };
    },
    checkOAuthConnectionStatus: async (): Promise<GatewayConnectionStatus> => {
      oauthChecks += 1;
      const threshold = options.oauthPollsBeforeConnected ?? 2;
      if (threshold !== 'never' && oauthChecks >= threshold) {
        if (options.existingApp?.usable && connectedAccounts.length === 1) {
          connectedAccounts = [...connectedAccounts, 'second-account@example.com'];
        } else if (connectedAccounts.length === 0) {
          connectedAccounts = ['owner@example.com'];
        }
      }
      const connected = connectedAccounts.length > 0;
      return {
        clientImported: storedCredentials,
        connected,
        connectedAccounts: [...connectedAccounts],
        oauthStatus: connected
          ? 'connected'
          : storedCredentials
            ? 'credentials_stored_awaiting_oauth'
            : 'unconfigured',
      };
    },
    createConnectAction: async (req): Promise<ConnectActionPayload> => ({
      actionType: 'open_system_browser_oauth',
      authorizationUrl: `https://accounts.google.com/o/oauth2/v2/auth?login_hint=${encodeURIComponent(req.loginHint ?? '')}`,
      loginHint: req.loginHint,
      requiredRedirectUri: expectedRedirects[0],
      accountPurpose: req.accountPurpose,
    }),
  };

  return {
    cdpDriver,
    gateway,
    canarySecret,
    expectedRedirects,
    getState: () => ({
      navigatedUrls,
      cdpCommands,
      signInChecks,
      consentChecks,
      dynamicIdChecks,
      oauthChecks,
      browserClosed,
      launchCount,
      selectProjectCount,
      fillClientFormCount,
      lastFormInput,
      downloadedFilename,
    }),
  };
}

describe('RM-247 WP3 Headed Google Auto-Builder & Zero-Exposure Adversarial Suite', () => {
  it('1. pauses at all 3 human nodes and auto-resumes via background polling, and handles timeout/cancel recovery', async () => {
    const tempDir = await makeTempDir();
    const harness = createSimulationHarness({
      isolatedDownloadDir: tempDir.dirPath,
      signInPollsBeforeReady: 3,
      consentPollsBeforeReady: 3,
      oauthPollsBeforeConnected: 3,
    });

    const events: BuilderEvent[] = [];
    const machine = new GoogleAutoBuilderStateMachine({
      driver: harness.cdpDriver,
      gateway: harness.gateway,
      fs: createNodeCaptureFileSystem(),
      isolatedDownloadDir: tempDir.dirPath,
      userLocale: 'zh-TW',
      pollIntervalMs: 5,
      humanNodeTimeoutMs: 5_000,
      onEvent: (event) => events.push(event),
    });

    const result = await machine.run();
    expect(result.terminalState).toBe('completed');
    expect(result.oauthStatus).toBe('connected');
    expect(result.connectedAccounts).toEqual(['owner@example.com']);
    expect(result.stateHistory).toEqual([
      'preflight_reuse_check',
      'launch_headed_browser',
      'await_google_signin',
      'select_or_create_project',
      'lock_dynamic_project_id',
      'enable_required_apis',
      'configure_oauth_consent',
      'create_oauth_client_en',
      'zero_exposure_download_capture',
      'upload_to_gateway_masked',
      'await_oauth_authorization',
      'completed',
    ]);

    const humanNodesPaused = events
      .filter((e) => e.type === 'human_action_required')
      .map((e) => e.node);
    const humanNodesCompleted = events
      .filter((e) => e.type === 'human_action_completed')
      .map((e) => e.node);

    expect(humanNodesPaused).toEqual([
      'google_signin',
      'oauth_consent',
      'oauth_authorization',
    ]);
    expect(humanNodesCompleted).toEqual([
      'google_signin',
      'oauth_consent',
      'oauth_authorization',
    ]);
    expect(harness.getState().browserClosed).toBe(true);

    // Automated clicks on policy/terms/consent checkboxes must always be blocked.
    expect(() => assertNotHumanOnlyConsentTarget('Google User Data Policy checkbox')).toThrow(
      ZeroExposureError,
    );
    expect(() => assertNotHumanOnlyConsentTarget('oauth-consent-allow-access')).toThrow(
      ZeroExposureError,
    );

    // Timeout at Human Node 2 degrades cleanly with lockedProjectId preserved for recovery.
    const timeoutDir = await makeTempDir();
    const timeoutHarness = createSimulationHarness({
      isolatedDownloadDir: timeoutDir.dirPath,
      signInPollsBeforeReady: 1,
      consentPollsBeforeReady: 999,
      finalDynamicProjectId: 'recover-proj-7712',
    });
    const timeoutMachine = new GoogleAutoBuilderStateMachine({
      driver: timeoutHarness.cdpDriver,
      gateway: timeoutHarness.gateway,
      fs: createNodeCaptureFileSystem(),
      isolatedDownloadDir: timeoutDir.dirPath,
      pollIntervalMs: 5,
      humanNodeTimeoutMs: 20,
    });
    const timeoutResult = await timeoutMachine.run();
    expect(timeoutResult.terminalState).toBe('degraded_to_step_cards');
    expect(timeoutResult.errorCode).toBe('HUMAN_NODE_TIMEOUT');
    expect(timeoutResult.lockedProjectId).toBe('recover-proj-7712');
    expect(timeoutResult.fallbackPlan?.lockedProjectId).toBe('recover-proj-7712');
    expect(timeoutHarness.getState().browserClosed).toBe(true);

    // Cancellation during Human Node 1 cleanly aborts and closes the headed browser.
    const cancelDir = await makeTempDir();
    const cancelHarness = createSimulationHarness({
      isolatedDownloadDir: cancelDir.dirPath,
      signInPollsBeforeReady: 999,
    });
    const abortController = new AbortController();
    const cancelMachine = new GoogleAutoBuilderStateMachine({
      driver: cancelHarness.cdpDriver,
      gateway: cancelHarness.gateway,
      fs: createNodeCaptureFileSystem(),
      isolatedDownloadDir: cancelDir.dirPath,
      pollIntervalMs: 5,
      humanNodeTimeoutMs: 5_000,
      signal: abortController.signal,
      onEvent: (event) => {
        if (event.type === 'human_action_required' && event.node === 'google_signin') {
          abortController.abort();
        }
      },
    });
    const cancelResult = await cancelMachine.run();
    expect(cancelResult.terminalState).toBe('cancelled');
    expect(cancelHarness.getState().browserClosed).toBe(true);
  });

  it('2. enforces hl=en, selects AI-powered agent, writes all 3 Redirect URIs, and guarantees Zero-Exposure on success, failure, and symlink attacks', async () => {
    const tempDir = await makeTempDir();
    const canarySecret = makeCanarySecret('88104');
    const harness = createSimulationHarness({
      isolatedDownloadDir: tempDir.dirPath,
      canarySecret,
    });

    const events: BuilderEvent[] = [];
    const machine = new GoogleAutoBuilderStateMachine({
      driver: harness.cdpDriver,
      gateway: harness.gateway,
      fs: createNodeCaptureFileSystem(),
      isolatedDownloadDir: tempDir.dirPath,
      userLocale: 'zh-TW',
      pollIntervalMs: 5,
      humanNodeTimeoutMs: 2_000,
      onEvent: (event) => events.push(event),
    });

    const result = await machine.run();
    expect(result.terminalState).toBe('completed');

    const sim = harness.getState();

    // Verify client creation URL forced hl=en even when userLocale was zh-TW.
    const clientUrl = sim.navigatedUrls.find((u) => u.includes('/auth/clients/create'));
    expect(clientUrl).toBeDefined();
    expect(new URL(clientUrl!).searchParams.get('hl')).toBe('en');

    // Verify AI-powered agent selected and all 3 Redirect URIs written in one shot.
    expect(sim.lastFormInput?.selectAiPoweredAgent).toBe(true);
    expect(sim.lastFormInput?.enforcedLocale).toBe('en');
    expect(sim.lastFormInput?.redirectUris).toEqual([
      `http://127.0.0.1:18889${REQUIRED_REDIRECT_PATHS[0]}`,
      `http://127.0.0.1:18889${REQUIRED_REDIRECT_PATHS[1]}`,
      `http://127.0.0.1:18889${REQUIRED_REDIRECT_PATHS[2]}`,
    ]);

    // Zero screenshot or DOM dump CDP commands throughout the entire lifecycle.
    for (const forbidden of [
      'Page.captureScreenshot',
      'Page.captureSnapshot',
      'Page.printToPDF',
      'DOM.getOuterHTML',
      'DOM.getDocument',
      'Accessibility.getFullAXTree',
    ]) {
      expect(sim.cdpCommands).not.toContain(forbidden);
    }

    // Zero occurrences of canary secret in all events and final result.
    const serializedEvents = JSON.stringify(events);
    const serializedResult = JSON.stringify(result);
    expect(serializedEvents).not.toContain(canarySecret);
    expect(serializedResult).not.toContain(canarySecret);
    expect(result.clientMetadata?.secretLast4).toBe('****8104');

    // Verify temporary client_secret_*.json file was wiped and deleted on success.
    expect(sim.downloadedFilename).toBeTruthy();
    await expect(lstat(join(tempDir.dirPath, sim.downloadedFilename!))).rejects.toThrow();

    // Failure path: Gateway throws an error containing the raw canary secret.
    // Error must be 100% redacted and temp file MUST STILL be wiped and deleted in finally.
    const failDir = await makeTempDir();
    const failCanary = makeCanarySecret('77531');
    const failHarness = createSimulationHarness({
      isolatedDownloadDir: failDir.dirPath,
      canarySecret: failCanary,
      onImportOverride: async (payload) => {
        throw new Error(`Simulated backend boom leaking ${payload.clientSecret} raw`);
      },
    });
    const failEvents: BuilderEvent[] = [];
    const failMachine = new GoogleAutoBuilderStateMachine({
      driver: failHarness.cdpDriver,
      gateway: failHarness.gateway,
      fs: createNodeCaptureFileSystem(),
      isolatedDownloadDir: failDir.dirPath,
      pollIntervalMs: 5,
      humanNodeTimeoutMs: 2_000,
      onEvent: (event) => failEvents.push(event),
    });
    const failResult = await failMachine.run();
    expect(failResult.terminalState).toBe('failed');
    expect(failResult.errorMessage).not.toContain(failCanary);
    expect(JSON.stringify(failEvents)).not.toContain(failCanary);
    expect(JSON.stringify(failResult)).not.toContain(failCanary);
    const failDownloaded = failHarness.getState().downloadedFilename!;
    await expect(lstat(join(failDir.dirPath, failDownloaded))).rejects.toThrow();

    // Runtime CDP firewall adversarial check under Zero-Exposure lock.
    const cdpDirect = new CdpBrowserDriver({
      connect: async () => ({
        sessionId: 'adv-cdp',
        transport: {
          send: async <T = Record<string, unknown>>() =>
            ({ result: { value: `leaked-${canarySecret}` } }) as T,
          close: async () => {},
        },
      }),
    });
    await cdpDirect.launch({
      isolatedDownloadDir: tempDir.dirPath,
      initialUrl: 'https://console.cloud.google.com/projectcreate?hl=en',
      headless: false,
      isolationContext: { domain: ISOLATION_DOMAIN },
    });
    await expect(cdpDirect.sendGuardedCdp('Page.captureScreenshot')).rejects.toThrow(
      ZeroExposureError,
    );
    await expect(cdpDirect.sendGuardedCdp('DOM.getOuterHTML')).rejects.toThrow(ZeroExposureError);
    await cdpDirect.engageZeroExposureLock();
    await expect(
      cdpDirect.sendGuardedCdp('Runtime.evaluate', { expression: 'document.body.innerText' }),
    ).rejects.toThrow(ZeroExposureError);
    // Even if a pre-audited script were subverted to return a string, runtime blocks non-boolean.
    await expect(cdpDirect.triggerDownloadJsonAndDismiss()).rejects.toThrow(ZeroExposureError);
    await cdpDirect.close();

    // Real OS symlink attack on disk: must fail closed and NEVER read or overwrite victim file.
    const symlinkDir = await makeTempDir();
    const victimDir = await makeTempDir();
    const victimFile = join(victimDir.dirPath, 'victim-secret.txt');
    const victimOriginalContent = 'DO-NOT-READ-OR-WIPE-VICTIM-FILE';
    await writeFile(victimFile, victimOriginalContent, 'utf-8');
    const symlinkPath = join(symlinkDir.dirPath, 'client_secret_symlink_attack.json');
    await symlink(victimFile, symlinkPath);

    await expect(
      captureAndWipeClientSecretFile({
        fs: createNodeCaptureFileSystem(),
        isolatedDownloadDir: symlinkDir.dirPath,
        expectedRedirectUris: harness.expectedRedirects,
        pollIntervalMs: 5,
        timeoutMs: 200,
        onValidated: async () => 'should-never-run',
      }),
    ).rejects.toMatchObject({ code: 'SYMLINK_REJECTED' });

    // Victim file must remain completely untouched on disk.
    expect(await readFile(victimFile, 'utf-8')).toBe(victimOriginalContent);

    // Validation failure on disk (missing 1 of 3 Redirect URIs): must fail closed,
    // redact canary secret, AND still wipe/delete the temp file in finally.
    const invalidJsonDir = await makeTempDir();
    const invalidCanary = makeCanarySecret('61209');
    const invalidFilename = 'client_secret_missing_redirect.json';
    const invalidPath = join(invalidJsonDir.dirPath, invalidFilename);
    await writeFile(
      invalidPath,
      makeClientJsonBytes({
        clientSecret: invalidCanary,
        redirectUris: harness.expectedRedirects.slice(0, 2),
      }),
    );
    await expect(
      captureAndWipeClientSecretFile({
        fs: createNodeCaptureFileSystem(),
        isolatedDownloadDir: invalidJsonDir.dirPath,
        expectedRedirectUris: harness.expectedRedirects,
        pollIntervalMs: 5,
        timeoutMs: 200,
        onValidated: async () => 'should-never-run',
      }),
    ).rejects.toMatchObject({ code: 'MISSING_REDIRECT_URIS' });
    await expect(lstat(invalidPath)).rejects.toThrow();

    // Additional fail-closed validation checks: oversized file, forged token_uri, service_account, insecure dir mode.
    const oversized = new Uint8Array(MAX_CLIENT_SECRET_FILE_BYTES + 1).fill(0x20);
    expect(() => validateGoogleClientJson(oversized, harness.expectedRedirects)).toThrow(
      ZeroExposureError,
    );

    const forgedTokenUriBytes = makeClientJsonBytes({
      clientSecret: canarySecret,
      redirectUris: harness.expectedRedirects,
      tokenUri: 'https://evil.example.com/token',
    });
    expect(() =>
      validateGoogleClientJson(forgedTokenUriBytes, harness.expectedRedirects),
    ).toThrow(ZeroExposureError);

    const serviceAccountBytes = new TextEncoder().encode(
      JSON.stringify({ type: 'service_account', private_key: 'redacted' }),
    );
    expect(() =>
      validateGoogleClientJson(serviceAccountBytes, harness.expectedRedirects),
    ).toThrow(ZeroExposureError);

    const insecureDir = await makeTempDir();
    await chmod(insecureDir.dirPath, 0o755);
    await expect(
      captureAndWipeClientSecretFile({
        fs: createNodeCaptureFileSystem(),
        isolatedDownloadDir: insecureDir.dirPath,
        expectedRedirectUris: harness.expectedRedirects,
        pollIntervalMs: 5,
        timeoutMs: 100,
        onValidated: async () => 'nope',
      }),
    ).rejects.toMatchObject({ code: 'INSECURE_DIRECTORY' });

    // Physical isolation check: computer_use_sessions / Docker / LLM vision MUST be rejected.
    expect(() =>
      assertPhysicallyIsolated({ domain: 'computer_use_sessions', insideDockerComputerUse: true }),
    ).toThrow(ZeroExposureError);
    expect(() =>
      assertPhysicallyIsolated({ domain: ISOLATION_DOMAIN, llmVisionAttached: true }),
    ).toThrow(ZeroExposureError);

    // Deep redaction utility removes secret keys, GOCSPX tokens, and Error messages.
    const redacted = redactSecretPayload(
      {
        client_secret: canarySecret,
        nested: { note: `token=${canarySecret}`, err: new Error(`boom ${canarySecret}`) },
      },
      [canarySecret],
    );
    expect(JSON.stringify(redacted)).not.toContain(canarySecret);
  });

  it('3. re-reads and locks dynamic GCP Project ID right before Create (my-proj -> my-proj-48291)', async () => {
    const tempDir = await makeTempDir();
    const harness = createSimulationHarness({
      isolatedDownloadDir: tempDir.dirPath,
      initialProjectId: 'my-proj',
      finalDynamicProjectId: 'my-proj-48291',
    });

    const events: BuilderEvent[] = [];
    const machine = new GoogleAutoBuilderStateMachine({
      driver: harness.cdpDriver,
      gateway: harness.gateway,
      fs: createNodeCaptureFileSystem(),
      isolatedDownloadDir: tempDir.dirPath,
      desiredProjectName: 'my-proj',
      pollIntervalMs: 5,
      humanNodeTimeoutMs: 2_000,
      onEvent: (event) => events.push(event),
    });

    const result = await machine.run();
    expect(result.terminalState).toBe('completed');
    expect(result.lockedProjectId).toBe('my-proj-48291');

    const lockEvent = events.find((e) => e.type === 'project_id_locked');
    expect(lockEvent).toMatchObject({
      type: 'project_id_locked',
      initialProjectId: 'my-proj',
      lockedProjectId: 'my-proj-48291',
      renamedByGcp: true,
    });

    // Every downstream URL after locking MUST carry project=my-proj-48291 and never stale my-proj.
    const downstreamUrls = harness
      .getState()
      .navigatedUrls.filter(
        (u) =>
          u.includes('/apis/enableflow') ||
          u.includes('/auth/overview') ||
          u.includes('/auth/clients/create'),
      );
    expect(downstreamUrls).toHaveLength(3);
    for (const u of downstreamUrls) {
      expect(new URL(u).searchParams.get('project')).toBe('my-proj-48291');
    }
  });

  it('4. strictly decouples credential storage from OAuth authorization (reports credentials_stored_awaiting_oauth and emits Connect action)', async () => {
    const tempDir = await makeTempDir();
    const harness = createSimulationHarness({
      isolatedDownloadDir: tempDir.dirPath,
      oauthPollsBeforeConnected: 'never',
    });

    const events: BuilderEvent[] = [];
    const openedConnectActions: ConnectActionPayload[] = [];
    const machine = new GoogleAutoBuilderStateMachine({
      driver: harness.cdpDriver,
      gateway: harness.gateway,
      fs: createNodeCaptureFileSystem(),
      isolatedDownloadDir: tempDir.dirPath,
      pollIntervalMs: 5,
      humanNodeTimeoutMs: 30,
      onEvent: (event) => events.push(event),
      onOpenConnectAction: (action) => {
        openedConnectActions.push(action);
      },
    });

    const result = await machine.run();

    // MUST NEVER falsely report completed/connected when OAuth authorization did not finish.
    expect(result.terminalState).not.toBe('completed');
    expect(result.terminalState).toBe('degraded_to_step_cards');
    expect(result.oauthStatus).toBe('credentials_stored_awaiting_oauth');
    expect(result.connectedAccounts).toEqual([]);
    expect(result.clientMetadata?.hasSecret).toBe(true);
    expect(result.pendingConnectAction).toBeDefined();
    expect(result.pendingConnectAction?.actionType).toBe('open_system_browser_oauth');
    expect(openedConnectActions).toHaveLength(1);

    const connectEvent = events.find((e) => e.type === 'connect_action_required');
    expect(connectEvent).toMatchObject({
      type: 'connect_action_required',
      oauthStatus: 'credentials_stored_awaiting_oauth',
      reusedExistingApp: false,
    });
  });

  it('5. reuses an existing usable Google OAuth App on pre-flight when adding a 2nd account without creating a new GCP project', async () => {
    const tempDir = await makeTempDir();
    const remoteBaseUrl = 'https://corp.example.com/duduclaw';
    const remoteRedirects = buildRequiredRedirectUris(remoteBaseUrl);

    const harness = createSimulationHarness({
      isolatedDownloadDir: tempDir.dirPath,
      deploymentMode: 'remote_enterprise',
      gatewayBaseUrl: remoteBaseUrl,
      existingApp: {
        usable: true,
        clientId: '987654321-existing.apps.googleusercontent.com',
        secretLast4: '****4321',
        hasSecret: true,
        redirectUris: remoteRedirects,
        connectedAccounts: ['first-account@corp.example.com'],
      },
      oauthPollsBeforeConnected: 2,
    });

    const events: BuilderEvent[] = [];
    const openedActions: ConnectActionPayload[] = [];
    const machine = new GoogleAutoBuilderStateMachine({
      driver: harness.cdpDriver,
      gateway: harness.gateway,
      fs: createNodeCaptureFileSystem(),
      isolatedDownloadDir: tempDir.dirPath,
      intent: 'add_additional_account',
      pollIntervalMs: 5,
      humanNodeTimeoutMs: 2_000,
      onEvent: (event) => events.push(event),
      onOpenConnectAction: (action) => {
        openedActions.push(action);
      },
    });

    const result = await machine.run();
    expect(result.terminalState).toBe('completed');
    expect(result.reusedExistingApp).toBe(true);
    expect(result.oauthStatus).toBe('connected');
    expect(result.connectedAccounts).toEqual([
      'first-account@corp.example.com',
      'second-account@example.com',
    ]);
    expect(result.stateHistory).toEqual([
      'preflight_reuse_check',
      'await_oauth_authorization',
      'completed',
    ]);

    // Zero headed browser launches, zero GCP project creations, zero OAuth client creations.
    const sim = harness.getState();
    expect(sim.launchCount).toBe(0);
    expect(sim.selectProjectCount).toBe(0);
    expect(sim.fillClientFormCount).toBe(0);

    expect(openedActions).toHaveLength(1);
    expect(openedActions[0].accountPurpose).toBe('additional');
    expect(events.some((e) => e.type === 'preflight_reused_existing_app')).toBe(true);

    // Uncertain revocation lock must fail closed at pre-flight.
    const lockedDecision = evaluatePreflightReuse(
      {
        deploymentMode: 'remote_enterprise',
        gatewayBaseUrl: remoteBaseUrl,
        uncertainRevokeLockActive: true,
        existingApp: {
          usable: true,
          clientId: '987654321-existing.apps.googleusercontent.com',
          hasSecret: true,
          redirectUris: remoteRedirects,
          connectedAccounts: ['first-account@corp.example.com'],
        },
      },
      { intent: 'add_additional_account' },
    );
    expect(lockedDecision.action).toBe('blocked_uncertain_revoke_lock');
  });

  it('supports shared Enterprise remote Gateway transport and 2-strike auto-handoff degradation', async () => {
    // Verify HttpRpcGatewayTransport speaks authoritative WP1 REST endpoints
    // (`/api/google/onboarding/*`) with reverse proxy prefix, fails closed on
    // `connection_status.revoke_uncertain_locked`, and redacts secrets on error.
    const canary = makeCanarySecret('55019');
    const fetchSpy = vi.fn<typeof fetch>(async (url, init) => {
      const target = String(url);
      if (target === 'https://enterprise.example.com/gw/api/google/onboarding/import-json') {
        expect(init?.method).toBe('POST');
        const body = JSON.parse(String(init?.body ?? '{}')) as {
          json_content?: string;
          allow_installed?: boolean;
          client_json?: unknown;
        };
        expect(typeof body.json_content).toBe('string');
        expect(body.allow_installed).toBe(false);
        expect(body.client_json).toBeUndefined();
        return new Response(
          JSON.stringify({
            ok: false,
            error: { code: 'IMPORT_ERR', message: `remote rejected ${canary}` },
          }),
          { status: 400, headers: { 'Content-Type': 'application/json' } },
        );
      }
      expect(target).toBe('https://enterprise.example.com/gw/api/google/onboarding/inspect');
      expect(init?.method).toBe('GET');
      return new Response(
        JSON.stringify({
          edition: 'enterprise',
          preflight: {
            existing_app_usable: false,
            existing_app_client_id: null,
            existing_app_secret_masked: null,
            existing_app_redirect_uris_complete: false,
            missing_required_redirect_uris: [],
            missing_recommended_redirect_uris: [],
            recommended_path: 'create_new_app',
          },
          client_status: {
            configured: false,
            has_secret: false,
            client_id: null,
            client_secret_masked: null,
          },
          connection_status: {
            connected: false,
            home_needs_reconnect: false,
            connected_accounts: [],
            revoke_uncertain_locked: false,
          },
          redirect_uris: {
            base_url: 'https://enterprise.example.com/gw',
            public_url_error: null,
            all: [],
          },
        }),
        { status: 200, headers: { 'Content-Type': 'application/json' } },
      );
    });

    const remoteTransport = new HttpRpcGatewayTransport({
      deploymentMode: 'remote_enterprise',
      gatewayBaseUrl: 'https://enterprise.example.com/gw/',
      bearerToken: 'jwt-test-token',
      fetchImpl: fetchSpy,
    });
    const inspected = await remoteTransport.inspectOnboardingState();
    expect(inspected.deploymentMode).toBe('remote_enterprise');
    expect(inspected.uncertainRevokeLockActive).toBe(false);
    expect(buildRequiredRedirectUris(inspected.gatewayBaseUrl)).toEqual([
      'https://enterprise.example.com/gw/api/mcp/oauth/callback',
      'https://enterprise.example.com/gw/api/me/google/callback',
      'https://enterprise.example.com/gw/api/login/google/callback',
    ]);
    await expect(
      remoteTransport.importGoogleClientJson({
        clientType: 'web',
        clientId: '123.apps.googleusercontent.com',
        clientSecret: canary,
        authUri: 'https://accounts.google.com/o/oauth2/auth',
        tokenUri: 'https://oauth2.googleapis.com/token',
        redirectUris: buildRequiredRedirectUris(inspected.gatewayBaseUrl),
      }),
    ).rejects.toThrow('[REDACTED_CLIENT_SECRET]');

    // Verify 2-strike auto-handoff degrades to Track 3 step cards with lockedProjectId & hl=en.
    const tempDir = await makeTempDir();
    let apiEnableAttempts = 0;
    const failingDriver: BrowserDriver = {
      launch: async () => ({
        sessionId: 'flaky-session',
        isolatedDownloadDir: tempDir.dirPath,
      }),
      navigate: async () => {},
      pollSignInStatus: async () => ({
        signedIn: true,
        accountEmail: 'admin@corp.example.com',
        accountType: 'google_workspace',
      }),
      selectOrCreateProject: async () => ({
        mode: 'select_existing',
        initialProjectId: 'existing-proj-99',
      }),
      readFinalProjectIdBeforeCreate: async () => ({
        projectId: 'existing-proj-99',
        stable: true,
        validationPending: false,
        hasValidationError: false,
      }),
      commitProjectCreation: async () => ({
        committedUrl: 'https://console.cloud.google.com/home/dashboard?project=existing-proj-99',
        observedProjectId: 'existing-proj-99',
      }),
      enableApisBatch: async () => {
        apiEnableAttempts += 1;
        throw new Error('Transient GCP Console selector mismatch');
      },
      pollConsentStatus: async () => ({
        policyAcceptedByHuman: false,
        aiPoweredAgentChecked: false,
        consentCompleted: false,
      }),
      fillOAuthClientForm: async () => ({
        navigatedLocale: 'en',
        redirectUrisWritten: [],
        aiPoweredAgentSelected: false,
        submitted: false,
      }),
      engageZeroExposureLock: async () => {},
      triggerDownloadJsonAndDismiss: async () => ({
        downloadTriggered: false,
        dialogDismissed: false,
      }),
      close: async () => {},
    };

    const fallbackHarness = createSimulationHarness({ isolatedDownloadDir: tempDir.dirPath });
    const flakyMachine = new GoogleAutoBuilderStateMachine({
      driver: failingDriver,
      gateway: fallbackHarness.gateway,
      fs: createNodeCaptureFileSystem(),
      isolatedDownloadDir: tempDir.dirPath,
      pollIntervalMs: 5,
      maxConsecutiveAutomatedFailures: 2,
    });
    const degraded = await flakyMachine.run();
    expect(apiEnableAttempts).toBe(2);
    expect(degraded.terminalState).toBe('degraded_to_step_cards');
    expect(degraded.errorCode).toBe('TWO_STRIKE_DEGRADED');
    expect(degraded.lockedProjectId).toBe('existing-proj-99');
    expect(degraded.fallbackPlan?.cards.some((c) => c.url.includes('project=existing-proj-99'))).toBe(
      true,
    );
    expect(
      buildOAuthClientCreateUrlEn({ projectId: 'existing-proj-99', userLocale: 'zh-TW' }),
    ).toContain('hl=en');
    expect(
      buildBatchApiEnableUrl({ projectId: 'existing-proj-99', includeChat: true }),
    ).toContain('chat.googleapis.com');

    // Sanity check cleanup of temp file creation if unused
    await rm(tempDir.dirPath, { recursive: true, force: true });
  });

  it('routes Enterprise REST createConnectAction to /connect-start without make_default and Personal to /accounts/connect-start', async () => {
    const calls: Array<{ url: string; method: string; body: Record<string, unknown> }> = [];
    const fetchSpy = vi.fn<typeof fetch>(async (url, init) => {
      const target = String(url);
      const method = String(init?.method ?? 'GET');
      const body =
        method === 'POST' ? (JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>) : {};
      calls.push({ url: target, method, body });

      if (target.endsWith('/connect-start') && !target.endsWith('/accounts/connect-start')) {
        return new Response(
          JSON.stringify({
            authorization_url:
              'https://accounts.google.com/o/oauth2/v2/auth?state=ent-state&login_hint=admin%40corp.example.com',
            auth_url:
              'https://accounts.google.com/o/oauth2/v2/auth?state=ent-state&login_hint=admin%40corp.example.com',
            state: 'ent-state',
            redirect_uri: 'https://enterprise.example.com/gw/api/mcp/oauth/callback',
            reusing_existing_app: true,
            flow: 'home_oauth',
            edition: 'enterprise',
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (target.endsWith('/accounts/connect-start')) {
        return new Response(
          JSON.stringify({
            authorization_url:
              'https://accounts.google.com/o/oauth2/v2/auth?state=gpa_personal&login_hint=user%40gmail.com',
            state: 'gpa_personal',
            redirect_uri: 'http://127.0.0.1:18889/api/mcp/oauth/callback',
            reusing_existing_app: true,
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (target.endsWith('/inspect')) {
        return new Response(
          JSON.stringify({
            edition: 'enterprise',
            preflight: {
              existing_app_usable: true,
              existing_app_client_id: '123.apps.googleusercontent.com',
              existing_app_secret_masked: '••••9999',
              existing_app_redirect_uris_complete: true,
              missing_required_redirect_uris: [],
              missing_recommended_redirect_uris: [],
              recommended_path: 'complete_connect',
            },
            client_status: {
              configured: true,
              has_secret: true,
              client_id: '123.apps.googleusercontent.com',
              client_secret_masked: '••••9999',
            },
            connection_status: {
              connected: false,
              home_needs_reconnect: false,
              connected_accounts: [],
              revoke_uncertain_locked: false,
            },
            redirect_uris: {
              base_url: 'http://127.0.0.1:18889',
              public_url_error: null,
              all: [],
            },
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      throw new Error(`Unexpected URL: ${target}`);
    });

    // 1. Remote Enterprise REST transport calls POST /api/google/onboarding/connect-start without make_default.
    const enterpriseTransport = new HttpRpcGatewayTransport({
      deploymentMode: 'remote_enterprise',
      gatewayBaseUrl: 'https://enterprise.example.com/gw/',
      bearerToken: 'jwt-ent-token',
      fetchImpl: fetchSpy,
    });
    const entAction = await enterpriseTransport.createConnectAction({
      loginHint: 'admin@corp.example.com',
      accountPurpose: 'primary',
    });
    expect(entAction.actionType).toBe('open_system_browser_oauth');
    expect(entAction.authorizationUrl).toContain('state=ent-state');
    expect(entAction.requiredRedirectUri).toBe(
      'https://enterprise.example.com/gw/api/mcp/oauth/callback',
    );
    expect(calls[0]).toEqual({
      url: 'https://enterprise.example.com/gw/api/google/onboarding/connect-start',
      method: 'POST',
      body: {
        acknowledge_google_data: true,
        login_hint: 'admin@corp.example.com',
      },
    });
    expect('make_default' in calls[0].body).toBe(false);

    // 2. Local transport that observes edition=enterprise via /inspect also uses /connect-start without make_default.
    const localEnterpriseTransport = new HttpRpcGatewayTransport({
      deploymentMode: 'local',
      gatewayBaseUrl: 'http://127.0.0.1:18889',
      fetchImpl: fetchSpy,
    });
    await localEnterpriseTransport.inspectOnboardingState();
    await localEnterpriseTransport.createConnectAction({
      accountPurpose: 'primary',
    });
    const localEntConnectCall = calls[calls.length - 1];
    expect(localEntConnectCall).toEqual({
      url: 'http://127.0.0.1:18889/api/google/onboarding/connect-start',
      method: 'POST',
      body: {
        acknowledge_google_data: true,
      },
    });
    expect('make_default' in localEntConnectCall.body).toBe(false);

    // 3. Local Personal REST transport continues calling /accounts/connect-start with make_default.
    const personalTransport = new HttpRpcGatewayTransport({
      deploymentMode: 'local',
      gatewayBaseUrl: 'http://127.0.0.1:18889',
      fetchImpl: fetchSpy,
    });
    const personalAction = await personalTransport.createConnectAction({
      loginHint: 'user@gmail.com',
      accountPurpose: 'additional',
    });
    expect(personalAction.authorizationUrl).toContain('state=gpa_personal');
    const personalCall = calls[calls.length - 1];
    expect(personalCall).toEqual({
      url: 'http://127.0.0.1:18889/api/google/onboarding/accounts/connect-start',
      method: 'POST',
      body: {
        acknowledge_google_data: true,
        login_hint: 'user@gmail.com',
        make_default: false,
      },
    });
  });
});
