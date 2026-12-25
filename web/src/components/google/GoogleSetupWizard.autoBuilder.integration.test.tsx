import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { useAuthStore } from '@/stores/auth-store';
import { api } from '@/lib/api';
import { googleOnboardingApi, type GoogleOnboardingInspectResponse } from '@/lib/google-onboarding';
import { createDashboardGatewayTransport } from '@/lib/google-auto-builder-gateway';
import type { AutoBuilderRuntimeDependencies } from '@/lib/google-auto-builder-driver';
import type {
  BrowserDriver,
  CaptureFileSystemPort,
  ConnectActionPayload,
  FileStatResult,
} from '@/lib/google-auto-builder';
import { GoogleSetupWizard, GOOGLE_SETUP_STORAGE } from './GoogleSetupWizard';

const HOME_REDIRECT = 'http://127.0.0.1:18889/api/mcp/oauth/callback';
const PERSONAL_REDIRECT = 'http://127.0.0.1:18889/api/me/google/callback';
const SIGNIN_REDIRECT = 'http://127.0.0.1:18889/api/login/google/callback';

function createInMemoryCaptureFs(dirPath: string) {
  const files = new Map<string, Uint8Array>();
  const wipedAndUnlinkedPaths = new Set<string>();

  const fs: CaptureFileSystemPort = {
    joinPath(dir: string, filename: string): string {
      return `${dir}/${filename}`;
    },
    async readdir(path: string): Promise<readonly string[]> {
      if (path !== dirPath) return [];
      const prefix = `${dirPath}/`;
      return [...files.keys()]
        .filter((full) => full.startsWith(prefix))
        .map((full) => full.slice(prefix.length));
    },
    async lstat(path: string): Promise<FileStatResult> {
      if (path === dirPath) {
        return {
          isDirectory: true,
          isFile: false,
          isSymbolicLink: false,
          size: 0,
          mode: 0o40700,
        };
      }
      const data = files.get(path);
      if (!data) throw new Error('ENOENT');
      return {
        isDirectory: false,
        isFile: true,
        isSymbolicLink: false,
        size: data.byteLength,
        mode: 0o100600,
      };
    },
    async readFile(path: string): Promise<Uint8Array> {
      const data = files.get(path);
      if (!data) throw new Error('ENOENT');
      return new Uint8Array(data);
    },
    async secureOverwriteAndUnlink(path: string): Promise<void> {
      const existing = files.get(path);
      if (existing) {
        existing.fill(0);
      }
      files.delete(path);
      wipedAndUnlinkedPaths.add(path);
    },
  };

  return {
    fs,
    dropJsonFile(name: string, content: string) {
      const fullPath = `${dirPath}/${name}`;
      const encoded = new TextEncoder().encode(content);
      files.set(fullPath, encoded);
    },
    files,
    wipedAndUnlinkedPaths,
  };
}

function createInspectResponse(
  overrides: Partial<GoogleOnboardingInspectResponse> = {},
): GoogleOnboardingInspectResponse {
  return {
    existing_app: {
      available: false,
      client_id: '',
      has_secret: false,
      secret_masked: '',
      redirect_uris_complete: true,
      missing_redirect_uris: [],
    },
    connection: {
      connected: false,
      account_email: null,
      status: 'disconnected',
      connected_accounts: [],
    },
    redirect_uris: {
      home: HOME_REDIRECT,
      personal: PERSONAL_REDIRECT,
      signin: SIGNIN_REDIRECT,
    },
    edition: 'personal',
    revocation_locked: false,
    saved_state: null,
    ...overrides,
  };
}

function createControlledBrowserDriver(options: {
  onTriggerDownload?: () => void;
  draftProjectId?: string;
  finalProjectId?: string;
  failEnableApis?: boolean;
}) {
  let signInCompleted = false;
  let consentCompleted = false;
  let idPollCount = 0;

  const launch = vi.fn().mockResolvedValue({
    sessionId: 'cdp-sess-1',
    isolatedDownloadDir: '/tmp/duduclaw-oauth-0700',
  });
  const navigate = vi.fn().mockResolvedValue(undefined);
  const pollSignInStatus = vi.fn(async () => ({
    signedIn: signInCompleted,
    accountEmail: signInCompleted ? 'owner@company.test' : undefined,
    accountType: signInCompleted ? ('google_workspace' as const) : undefined,
    currentHost: 'console.cloud.google.com',
  }));
  const selectOrCreateProject = vi.fn().mockResolvedValue({
    mode: 'create_new' as const,
    initialProjectId: options.draftProjectId ?? 'duduclaw-auto',
    quotaExceeded: false,
  });
  const readFinalProjectIdBeforeCreate = vi.fn(async () => {
    idPollCount += 1;
    if (idPollCount === 1) {
      return {
        projectId: options.draftProjectId ?? 'duduclaw-auto',
        stable: false,
        validationPending: true,
        hasValidationError: false,
      };
    }
    return {
      projectId: options.finalProjectId ?? 'duduclaw-auto-48291',
      stable: true,
      validationPending: false,
      hasValidationError: false,
    };
  });
  const commitProjectCreation = vi.fn().mockResolvedValue({
    committedUrl: `https://console.cloud.google.com/home/dashboard?project=${
      options.finalProjectId ?? 'duduclaw-auto-48291'
    }`,
    observedProjectId: options.finalProjectId ?? 'duduclaw-auto-48291',
  });
  const enableApisBatch = vi.fn(async (_url: string, apis: readonly string[]) => {
    if (options.failEnableApis) {
      throw new Error('GCP batch API enable button not found');
    }
    return {
      enabledApis: [...apis],
      allEnabled: true,
    };
  });
  const pollConsentStatus = vi.fn(async () => ({
    policyAcceptedByHuman: consentCompleted,
    aiPoweredAgentChecked: consentCompleted,
    consentCompleted,
    audienceType: 'external' as const,
  }));
  const fillOAuthClientForm = vi.fn(async (input) => ({
    navigatedLocale: input.enforcedLocale,
    redirectUrisWritten: [...input.redirectUris],
    aiPoweredAgentSelected: input.selectAiPoweredAgent,
    submitted: true,
  }));
  const engageZeroExposureLock = vi.fn().mockResolvedValue(undefined);
  const triggerDownloadJsonAndDismiss = vi.fn(async () => {
    options.onTriggerDownload?.();
    return { downloadTriggered: true, dialogDismissed: true };
  });
  const close = vi.fn().mockResolvedValue(undefined);

  const driver: BrowserDriver = {
    launch,
    navigate,
    pollSignInStatus,
    selectOrCreateProject,
    readFinalProjectIdBeforeCreate,
    commitProjectCreation,
    enableApisBatch,
    pollConsentStatus,
    fillOAuthClientForm,
    engageZeroExposureLock,
    triggerDownloadJsonAndDismiss,
    close,
  };

  return {
    driver,
    completeSignIn: () => {
      signInCompleted = true;
    },
    completeConsent: () => {
      consentCompleted = true;
    },
    spies: {
      launch,
      navigate,
      enableApisBatch,
      fillOAuthClientForm,
      engageZeroExposureLock,
      triggerDownloadJsonAndDismiss,
      close,
    },
  };
}

function collectConsoleCalls(spies: Array<ReturnType<typeof vi.spyOn>>): string {
  return spies
    .flatMap((spy) => spy.mock.calls.flat())
    .map((arg) => (typeof arg === 'string' ? arg : JSON.stringify(arg)))
    .join('\n');
}

beforeEach(() => {
  vi.restoreAllMocks();
  sessionStorage.clear();
  (window as unknown as { __TAURI__?: unknown }).__TAURI__ = {
    core: { invoke: vi.fn().mockResolvedValue(undefined) },
  };
  useAuthStore.setState({
    user: {
      id: 'admin',
      email: 'admin@example.com',
      display_name: 'Admin',
      role: 'admin',
      status: 'active',
    },
  });
  vi.spyOn(api.mcp, 'oauthProviders').mockResolvedValue({
    providers: [
      {
        provider_id: 'google',
        name: 'Google',
        configured: false,
        auth_url: '',
        scopes: [],
        token_status: 'none',
        expires_at: null,
        redirect_uri: HOME_REDIRECT,
      },
    ],
  });
  vi.spyOn(api.mcp, 'oauthStatus').mockResolvedValue({
    authenticated: false,
    expires_at: null,
  });
  vi.spyOn(api.mcp, 'oauthStart').mockResolvedValue({
    auth_url: 'https://accounts.google.com/o/oauth2/v2/auth?client_id=test&state=wp3-e2e',
    state: 'wp3-e2e',
  });
  vi.spyOn(api.googleCredentials, 'get').mockResolvedValue({
    integration_enabled: true,
    effective: 'none',
    required_scopes: [],
    service_account: { configured: false, error: '' },
    apps_script: { configured: false, error: '' },
  });
  vi.spyOn(googleOnboardingApi, 'update').mockResolvedValue({
    state: {
      step: 'account',
      mode: 'assist',
      account_email: '',
      account_kind: 'personal_gmail',
      provisional_project_id: '',
      locked_project_id: '',
      testing_mode: true,
      consecutive_failures: 0,
    },
  });
});

afterEach(() => {
  delete (window as unknown as { __TAURI__?: unknown }).__TAURI__;
});

describe('WP2 + WP3 End-to-End Integration — GoogleSetupWizard & GoogleAutoBuilderStateMachine', () => {
  it('short-circuits via Pre-flight existing app reuse without launching the headed browser and syncs Stage-2 authorization', async () => {
    let oauthAuthorized = false;
    vi.spyOn(googleOnboardingApi, 'inspect').mockImplementation(async () =>
      createInspectResponse({
        existing_app: {
          available: true,
          client_id: 'existing-reuse-app.apps.googleusercontent.com',
          has_secret: true,
          secret_masked: '••••a7b8',
          redirect_uris_complete: true,
          missing_redirect_uris: [],
        },
        connection: oauthAuthorized
          ? {
              connected: true,
              account_email: 'owner@company.test',
              status: 'connected',
              connected_accounts: [{ email: 'owner@company.test' }],
            }
          : {
              connected: false,
              account_email: null,
              status: 'disconnected',
              connected_accounts: [],
            },
      }),
    );

    const browser = createControlledBrowserDriver({});
    const memFs = createInMemoryCaptureFs('/tmp/duduclaw-oauth-0700');
    const openedActions: ConnectActionPayload[] = [];

    const runtime: AutoBuilderRuntimeDependencies = {
      driver: browser.driver,
      fs: memFs.fs,
      isolatedDownloadDir: '/tmp/duduclaw-oauth-0700',
      pollIntervalMs: 10,
      humanNodeTimeoutMs: 5_000,
      onOpenConnectAction: (action) => {
        openedActions.push(action);
      },
    };

    renderWithProviders(
      <GoogleSetupWizard
        open
        onOpenChange={vi.fn()}
        autoBuilderRuntime={runtime}
      />,
    );

    // Enter via P0 "Start automatic setup" button to exercise WP3 Pre-flight reuse shortcut
    await waitFor(() =>
      expect(screen.getByRole('button', { name: /Start automatic setup/i })).toBeInTheDocument(),
    );
    await userEvent.click(screen.getByRole('button', { name: /Start automatic setup/i }));
    await userEvent.click(screen.getByRole('button', { name: /Open guided browser/i }));

    // Must jump straight to Stage-2 Connect Card with Pre-flight reuse banner and ZERO browser launches
    expect(await screen.findByTestId('google-preflight-reused-banner')).toBeInTheDocument();
    expect(await screen.findByTestId('google-connect-card')).toBeInTheDocument();
    expect(browser.spies.launch).not.toHaveBeenCalled();

    // Two-stage decoupling: credentials stored, account NOT authorized yet
    expect(screen.getByTestId('google-stage-credentials')).toHaveTextContent('Credentials stored');
    expect(screen.getByTestId('google-stage-credentials')).toHaveTextContent(
      'existing-reuse-app.apps.googleusercontent.com',
    );
    expect(screen.getByTestId('google-stage-authorization')).toHaveTextContent('Not authorized yet');
    await waitFor(() => expect(openedActions).toHaveLength(1));

    // Complete final OAuth authorization -> WP3 background poll completes and flips Stage 2 to Authorized
    oauthAuthorized = true;
    await waitFor(() =>
      expect(screen.getByTestId('google-stage-authorization')).toHaveTextContent('Authorized'),
    );
    expect(screen.getByTestId('google-stage-authorization')).toHaveTextContent('owner@company.test');
    expect(browser.spies.launch).not.toHaveBeenCalled();
  });

  it('runs all 3 human checkpoints with auto-resume, dynamic Project ID rename, Zero-Exposure capture, two-stage Connect sync, and zero secret leakage in DOM/storage/console', async () => {
    // Dynamically assembled synthetic secret so static secret scanners never false-positive.
    const syntheticSecret = ['SYNTH', 'E2E', 'ZERO', 'EXPOSURE', '9f42'].join('_');
    const consoleSpies = [
      vi.spyOn(console, 'log').mockImplementation(() => {}),
      vi.spyOn(console, 'info').mockImplementation(() => {}),
      vi.spyOn(console, 'warn').mockImplementation(() => {}),
      vi.spyOn(console, 'error').mockImplementation(() => {}),
      vi.spyOn(console, 'debug').mockImplementation(() => {}),
    ];

    let importedOnGateway = false;
    let oauthAuthorized = false;

    vi.spyOn(googleOnboardingApi, 'inspect').mockImplementation(async () =>
      createInspectResponse({
        existing_app: importedOnGateway
          ? {
              available: true,
              client_id: 'e2e-auto-client.apps.googleusercontent.com',
              has_secret: true,
              secret_masked: '••••9f42',
              redirect_uris_complete: true,
              missing_redirect_uris: [],
            }
          : {
              available: false,
              client_id: '',
              has_secret: false,
              secret_masked: '',
            },
        connection: oauthAuthorized
          ? {
              connected: true,
              account_email: 'owner@company.test',
              status: 'connected',
              connected_accounts: [{ email: 'owner@company.test' }],
            }
          : {
              connected: false,
              account_email: null,
              status: 'disconnected',
              connected_accounts: [],
            },
      }),
    );

    const importSpy = vi.spyOn(googleOnboardingApi, 'importClientJson').mockImplementation(async () => {
      importedOnGateway = true;
      return {
        client_imported: true,
        client_id: 'e2e-auto-client.apps.googleusercontent.com',
        secret_masked: '••••9f42',
        connected_accounts: [],
        missing_redirect_uris: [],
        next_step: 'connect',
      };
    });

    const isolatedDir = '/tmp/duduclaw-oauth-0700';
    const memFs = createInMemoryCaptureFs(isolatedDir);
    const clientJsonContent = JSON.stringify({
      web: {
        client_id: 'e2e-auto-client.apps.googleusercontent.com',
        project_id: 'duduclaw-auto-48291',
        auth_uri: 'https://accounts.google.com/o/oauth2/auth',
        token_uri: 'https://oauth2.googleapis.com/token',
        client_secret: syntheticSecret,
        redirect_uris: [HOME_REDIRECT, PERSONAL_REDIRECT, SIGNIN_REDIRECT],
      },
    });

    const browser = createControlledBrowserDriver({
      draftProjectId: 'duduclaw-auto',
      finalProjectId: 'duduclaw-auto-48291',
      onTriggerDownload: () => {
        memFs.dropJsonFile('client_secret_e2e_auto.json', clientJsonContent);
      },
    });

    const runtime: AutoBuilderRuntimeDependencies = {
      driver: browser.driver,
      fs: memFs.fs,
      isolatedDownloadDir: isolatedDir,
      pollIntervalMs: 10,
      humanNodeTimeoutMs: 5_000,
      downloadTimeoutMs: 5_000,
      onOpenConnectAction: vi.fn(),
    };

    renderWithProviders(
      <GoogleSetupWizard
        open
        onOpenChange={vi.fn()}
        autoBuilderRuntime={runtime}
      />,
    );

    await waitFor(() =>
      expect(screen.getByRole('button', { name: /Start automatic setup/i })).toBeInTheDocument(),
    );
    await userEvent.click(screen.getByRole('button', { name: /Start automatic setup/i }));
    await userEvent.click(screen.getByRole('button', { name: /Open guided browser/i }));

    // Human Node 1: Google Sign-In / Passkey
    await waitFor(() =>
      expect(screen.getByTestId('google-checkpoint-signin')).toHaveAttribute(
        'data-checkpoint-status',
        'active',
      ),
    );
    expect(screen.getByTestId('google-human-checkpoint-banner')).toHaveTextContent(
      /Sign in to Google/i,
    );

    browser.completeSignIn();

    // Dynamic Project ID renamed by GCP (`duduclaw-auto` -> `duduclaw-auto-48291`) + Human Node 2
    await waitFor(() =>
      expect(screen.getByTestId('google-checkpoint-signin')).toHaveAttribute(
        'data-checkpoint-status',
        'completed',
      ),
    );
    await waitFor(() =>
      expect(screen.getByTestId('google-auto-locked-project')).toHaveTextContent(
        'duduclaw-auto-48291',
      ),
    );
    expect(screen.getByTestId('google-auto-locked-project')).toHaveTextContent('duduclaw-auto');

    await waitFor(() =>
      expect(screen.getByTestId('google-checkpoint-policy')).toHaveAttribute(
        'data-checkpoint-status',
        'active',
      ),
    );
    expect(screen.getByTestId('google-auto-state-status')).toHaveTextContent(
      /AI-powered agent/i,
    );

    // Complete Human Node 2 -> OAuth client created -> Zero-Exposure download & masked upload -> Step 2 Connect Card
    browser.completeConsent();

    expect(await screen.findByTestId('google-connect-card')).toBeInTheDocument();
    expect(importSpy).toHaveBeenCalledTimes(1);
    expect(browser.spies.engageZeroExposureLock).toHaveBeenCalledTimes(1);
    expect(browser.spies.fillOAuthClientForm).toHaveBeenCalledWith(
      expect.objectContaining({
        enforcedLocale: 'en',
        selectAiPoweredAgent: true,
        redirectUris: [HOME_REDIRECT, PERSONAL_REDIRECT, SIGNIN_REDIRECT],
      }),
    );

    // Captured file must have been overwritten & unlinked in finally
    const capturedPath = `${isolatedDir}/client_secret_e2e_auto.json`;
    expect(memFs.wipedAndUnlinkedPaths.has(capturedPath)).toBe(true);
    expect(memFs.files.size).toBe(0);

    // Decoupled two-stage status: Stage 1 Credentials stored (masked tail only), Stage 2 NOT authorized yet!
    expect(screen.getByTestId('google-stage-credentials')).toHaveTextContent('Credentials stored');
    expect(screen.getByTestId('google-stage-credentials')).toHaveTextContent('••••9f42');
    expect(screen.getByTestId('google-stage-authorization')).toHaveTextContent('Not authorized yet');
    expect(screen.getByTestId('google-recovery-credentials_stored_not_connected')).toBeInTheDocument();
    expect(screen.getByTestId('google-human-checkpoint-banner')).toHaveTextContent(
      /Click Allow on the final Google OAuth consent screen/i,
    );

    // Zero-Exposure assertion mid-flow: zero secret in DOM, storage, or console
    expect(document.body.innerHTML).not.toContain(syntheticSecret);
    expect(document.body.textContent ?? '').not.toContain(syntheticSecret);
    expect(sessionStorage.getItem(GOOGLE_SETUP_STORAGE) ?? '').not.toContain(syntheticSecret);
    expect(collectConsoleCalls(consoleSpies)).not.toContain(syntheticSecret);

    // Complete Human Node 3 -> OAuth authorization verified -> Stage 2 flips to Authorized
    oauthAuthorized = true;
    await waitFor(() =>
      expect(screen.getByTestId('google-stage-authorization')).toHaveTextContent('Authorized'),
    );
    expect(screen.getByTestId('google-stage-authorization')).toHaveTextContent('owner@company.test');
    expect(browser.spies.close).toHaveBeenCalledTimes(1);

    // Zero-Exposure final assertion across DOM, storage, and all console logs
    expect(document.body.innerHTML).not.toContain(syntheticSecret);
    expect(document.body.textContent ?? '').not.toContain(syntheticSecret);
    expect(sessionStorage.getItem(GOOGLE_SETUP_STORAGE) ?? '').not.toContain(syntheticSecret);
    expect(collectConsoleCalls(consoleSpies)).not.toContain(syntheticSecret);
  });

  it('degrades seamlessly to External Browser Stepper when runtime is unsupported on Desktop', async () => {
    vi.spyOn(googleOnboardingApi, 'inspect').mockResolvedValue(createInspectResponse());

    renderWithProviders(
      <GoogleSetupWizard
        open
        onOpenChange={vi.fn()}
        autoBuilderRuntime={async () => null}
      />,
    );

    await waitFor(() =>
      expect(screen.getByRole('button', { name: /Open automatic setup/i })).toBeInTheDocument(),
    );
    await userEvent.click(screen.getByRole('button', { name: /Open automatic setup/i }));
    expect(await screen.findByTestId('google-desktop-unavailable-notice')).toHaveTextContent(
      /Native desktop browser driver is not active/i,
    );

    await userEvent.click(screen.getByRole('button', { name: /Switch to External Browser Stepper/i }));
    expect(await screen.findByTestId('google-external-stepper')).toBeInTheDocument();
  });

  it('cancels an active auto-builder session cleanly and degrades to External Stepper preserving locked Project ID', async () => {
    vi.spyOn(googleOnboardingApi, 'inspect').mockResolvedValue(createInspectResponse());
    const browser = createControlledBrowserDriver({
      draftProjectId: 'duduclaw-cancel',
      finalProjectId: 'duduclaw-cancel-7788',
    });
    const memFs = createInMemoryCaptureFs('/tmp/duduclaw-oauth-0700');

    renderWithProviders(
      <GoogleSetupWizard
        open
        onOpenChange={vi.fn()}
        autoBuilderRuntime={{
          driver: browser.driver,
          fs: memFs.fs,
          isolatedDownloadDir: '/tmp/duduclaw-oauth-0700',
          pollIntervalMs: 10,
          humanNodeTimeoutMs: 5_000,
        }}
      />,
    );

    await waitFor(() =>
      expect(screen.getByRole('button', { name: /Start automatic setup/i })).toBeInTheDocument(),
    );
    await userEvent.click(screen.getByRole('button', { name: /Start automatic setup/i }));
    await userEvent.click(screen.getByRole('button', { name: /Open guided browser/i }));

    await waitFor(() =>
      expect(screen.getByTestId('google-checkpoint-signin')).toHaveAttribute(
        'data-checkpoint-status',
        'active',
      ),
    );
    browser.completeSignIn();

    // Pause at Human Node 2 after Project ID is locked
    await waitFor(() =>
      expect(screen.getByTestId('google-auto-locked-project')).toHaveTextContent(
        'duduclaw-cancel-7788',
      ),
    );

    // Click Cancel & switch to step-by-step cards
    await userEvent.click(screen.getByTestId('google-desktop-cancel-button'));

    expect(await screen.findByTestId('google-external-stepper')).toBeInTheDocument();
    expect(screen.getByTestId('google-degraded-fallback-notice')).toHaveTextContent(/cancelled/i);
    expect(screen.getByTestId('locked-project-badge')).toHaveTextContent('duduclaw-cancel-7788');
    await waitFor(() => expect(browser.spies.close).toHaveBeenCalledTimes(1));
  });

  it('auto-degrades to External Stepper after 2-strike automation failure while preserving locked Project ID', async () => {
    vi.spyOn(googleOnboardingApi, 'inspect').mockResolvedValue(createInspectResponse());
    const browser = createControlledBrowserDriver({
      draftProjectId: 'duduclaw-degrade',
      finalProjectId: 'duduclaw-degrade-5511',
      failEnableApis: true,
    });
    const memFs = createInMemoryCaptureFs('/tmp/duduclaw-oauth-0700');

    renderWithProviders(
      <GoogleSetupWizard
        open
        onOpenChange={vi.fn()}
        autoBuilderRuntime={{
          driver: browser.driver,
          fs: memFs.fs,
          isolatedDownloadDir: '/tmp/duduclaw-oauth-0700',
          pollIntervalMs: 10,
          humanNodeTimeoutMs: 5_000,
          maxConsecutiveAutomatedFailures: 2,
        }}
      />,
    );

    await waitFor(() =>
      expect(screen.getByRole('button', { name: /Start automatic setup/i })).toBeInTheDocument(),
    );
    await userEvent.click(screen.getByRole('button', { name: /Start automatic setup/i }));
    await userEvent.click(screen.getByRole('button', { name: /Open guided browser/i }));

    await waitFor(() =>
      expect(screen.getByTestId('google-checkpoint-signin')).toHaveAttribute(
        'data-checkpoint-status',
        'active',
      ),
    );
    browser.completeSignIn();

    // After 2 failed attempts in enable_required_apis, auto-degrades to External Stepper with Project ID intact
    expect(await screen.findByTestId('google-external-stepper')).toBeInTheDocument();
    expect(screen.getByTestId('google-degraded-fallback-notice')).toBeInTheDocument();
    expect(screen.getByTestId('locked-project-badge')).toHaveTextContent('duduclaw-degrade-5511');
    expect(browser.spies.enableApisBatch).toHaveBeenCalledTimes(2);
    expect(browser.spies.close).toHaveBeenCalledTimes(1);
  });

  it('scrubs synthetic client_secret from GatewayTransport import errors and preserves reverse-proxy subpaths', async () => {
    const syntheticSecret = ['SYNTH', 'TRANSPORT', 'ERR', '77c1'].join('_');
    const transport = createDashboardGatewayTransport({
      onboardingApi: {
        inspect: vi.fn().mockResolvedValue(
          createInspectResponse({
            edition: 'enterprise',
            redirect_uris: {
              home: 'https://corp.example.com/duduclaw/api/mcp/oauth/callback',
              personal: 'https://corp.example.com/duduclaw/api/me/google/callback',
              signin: 'https://corp.example.com/duduclaw/api/login/google/callback',
            },
          }),
        ),
        importClientJson: vi
          .fn()
          .mockRejectedValue(new Error(`Rejected secret ${syntheticSecret} by upstream`)),
        update: vi.fn().mockResolvedValue({
          state: {
            step: 'account',
            mode: 'assist',
            account_email: '',
            account_kind: 'personal_gmail',
            provisional_project_id: '',
            locked_project_id: '',
            testing_mode: true,
            consecutive_failures: 0,
          },
        }),
      },
    });

    const inspection = await transport.inspectOnboardingState();
    expect(inspection.deploymentMode).toBe('remote_enterprise');
    expect(inspection.gatewayBaseUrl).toBe('https://corp.example.com/duduclaw');
    expect(inspection.existingApp.redirectUris).toEqual([
      'https://corp.example.com/duduclaw/api/mcp/oauth/callback',
      'https://corp.example.com/duduclaw/api/me/google/callback',
      'https://corp.example.com/duduclaw/api/login/google/callback',
    ]);

    await expect(
      transport.importGoogleClientJson({
        clientType: 'web',
        clientId: 'corp-client.apps.googleusercontent.com',
        clientSecret: syntheticSecret,
        projectId: 'corp-proj-1234',
        authUri: 'https://accounts.google.com/o/oauth2/auth',
        tokenUri: 'https://oauth2.googleapis.com/token',
        redirectUris: inspection.existingApp.redirectUris,
      }),
    ).rejects.toThrow(/\[REDACTED_CLIENT_SECRET\]/);

    try {
      await transport.importGoogleClientJson({
        clientType: 'web',
        clientId: 'corp-client.apps.googleusercontent.com',
        clientSecret: syntheticSecret,
        projectId: 'corp-proj-1234',
        authUri: 'https://accounts.google.com/o/oauth2/auth',
        tokenUri: 'https://oauth2.googleapis.com/token',
        redirectUris: inspection.existingApp.redirectUris,
      });
    } catch (err) {
      expect(String(err)).not.toContain(syntheticSecret);
    }
  });
});
