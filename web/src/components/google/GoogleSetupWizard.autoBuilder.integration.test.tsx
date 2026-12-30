import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { useAuthStore } from '@/stores/auth-store';
import { api } from '@/lib/api';
import {
  CORE_WORKSPACE_API_IDS,
  googleOnboardingApi,
  type GoogleClientJsonImportResponse,
  type GoogleOnboardingInspectResponse,
  type PersonalAccountSummary,
} from '@/lib/google-onboarding';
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

const ALLOWED_WP1_UPDATE_KEYS = new Set([
  'mode',
  'step',
  'advance',
  'target_email',
  'account_type',
  'provisional_project_id',
  'project_id_input',
  'clear_project_lock',
  'reuse_existing_app',
  'include_chat_api',
  'include_meet_api',
  'publish_mode',
  'awaiting_human_action',
  'clear_human_action',
  'record_step_failure',
  'clear_step_failure',
]);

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

function makeAccountSummary(email: string, accountId = 'acc-1'): PersonalAccountSummary {
  return {
    account_id: accountId,
    google_sub: 'sub-1',
    email,
    hosted_domain: 'company.test',
    oauth_client_id: 'e2e-auto-client.apps.googleusercontent.com',
    status: 'connected',
    source: 'multi_account_vault',
    is_default: true,
    can_refresh: true,
    access_token_valid: true,
    needs_reconnect: false,
    testing_warning: false,
    connected_at: '2026-12-25T00:00:00Z',
    scopes: ['openid', 'email'],
    bound_agents: [],
  };
}

function createWp1InspectResponse(options: {
  edition?: 'personal' | 'enterprise';
  baseUrl?: string;
  appAvailable?: boolean;
  clientId?: string;
  secretMasked?: string;
  connected?: boolean;
  accountEmail?: string | null;
  revokeLocked?: boolean;
} = {}): GoogleOnboardingInspectResponse {
  const edition = options.edition ?? 'personal';
  const baseUrl = options.baseUrl ?? 'http://127.0.0.1:18889';
  const homeUri = `${baseUrl}/api/mcp/oauth/callback`;
  const personalUri = `${baseUrl}/api/me/google/callback`;
  const signinUri = `${baseUrl}/api/login/google/callback`;
  const appAvailable = options.appAvailable ?? false;
  const connected = options.connected ?? false;
  const revokeLocked = options.revokeLocked ?? false;
  const clientId = appAvailable ? (options.clientId ?? 'existing-reuse-app.apps.googleusercontent.com') : null;
  const secretMasked = appAvailable ? (options.secretMasked ?? '••••a7b8') : null;
  const connectedAccounts =
    connected && options.accountEmail ? [makeAccountSummary(options.accountEmail)] : [];

  return {
    edition,
    resumable: appAvailable,
    state: {
      schema_version: 1,
      session_id: 'wp1-e2e-sess',
      mode: 'assist',
      step: connected ? 'done' : appAvailable ? 'connect' : 'account',
      account_type: 'unknown',
      target_email: options.accountEmail ?? null,
      provisional_project_id: null,
      locked_project_id: null,
      project_id_locked_at: null,
      reuse_existing_app: appAvailable,
      include_chat_api: false,
      include_meet_api: false,
      publish_mode: 'testing',
      imported_client_type: appAvailable ? 'web' : null,
      imported_redirect_uris: appAvailable ? [homeUri, personalUri, signinUri] : [],
      awaiting_human_action: null,
      step_failures: {},
      last_diagnostic_code: null,
      created_at: '2026-12-25T00:00:00Z',
      updated_at: '2026-12-25T00:00:00Z',
    },
    preflight: {
      has_existing_app: appAvailable,
      existing_app_usable: appAvailable,
      existing_app_client_id: clientId,
      existing_app_secret_masked: secretMasked,
      existing_app_redirect_uris_complete: appAvailable,
      missing_required_redirect_uris: [],
      missing_recommended_redirect_uris: [],
      can_reuse_existing_app: appAvailable && !revokeLocked,
      recommended_path: revokeLocked
        ? 'resolve_revoke_lock'
        : appAvailable
          ? connected
            ? 'reuse_connect'
            : 'complete_connect'
          : 'create_new_app',
    },
    client_status: {
      configured: appAvailable,
      has_secret: appAvailable,
      client_id: clientId,
      client_secret_masked: secretMasked,
      client_type: appAvailable ? 'web' : null,
      redirect_uri: homeUri,
    },
    connection_status: {
      connected,
      home_connected: connected,
      home_needs_reconnect: false,
      home_testing_warning: false,
      home_error_code: null,
      home_connected_at: connected ? '2026-12-25T00:00:00Z' : null,
      integration_enabled: true,
      selected_credential_path: 'oauth',
      connected_account_count: connectedAccounts.length,
      connected_accounts: connectedAccounts,
      enterprise_personal_connection_count: 0,
      revoke_uncertain_locked: revokeLocked,
    },
    redirect_uris: {
      edition,
      base_url: baseUrl,
      using_public_url: edition === 'enterprise',
      public_url_error: null,
      all: [
        {
          kind: 'home',
          path: '/api/mcp/oauth/callback',
          uri: homeUri,
          required_now: true,
          recommended_register_now: true,
        },
        {
          kind: 'personal',
          path: '/api/me/google/callback',
          uri: personalUri,
          required_now: edition === 'enterprise',
          recommended_register_now: true,
        },
        {
          kind: 'signin',
          path: '/api/login/google/callback',
          uri: signinUri,
          required_now: false,
          recommended_register_now: true,
        },
      ],
      required: edition === 'enterprise' ? [homeUri, personalUri] : [homeUri],
      recommended: [personalUri, signinUri],
    },
    step_urls: {
      project_create: 'https://console.cloud.google.com/projectcreate?hl=en',
      enable_apis: null,
      branding: null,
      audience: null,
      scopes: null,
      clients: null,
      client_create: null,
      enabled_api_ids: [...CORE_WORKSPACE_API_IDS],
      required_scopes: [],
    },
    recovery: {
      two_strike_handoff_recommended: false,
      handoff_target_mode: null,
      active_blockers: [],
    },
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
  vi.spyOn(googleOnboardingApi, 'update').mockImplementation(async (patch) => {
    // Enforce WP1 `#[serde(deny_unknown_fields)]` invariant across every E2E run (M-4).
    for (const key of Object.keys(patch)) {
      if (!ALLOWED_WP1_UPDATE_KEYS.has(key)) {
        throw new Error(`Unexpected non-WP1 update patch key: ${key}`);
      }
    }
    return createWp1InspectResponse();
  });
});

afterEach(() => {
  delete (window as unknown as { __TAURI__?: unknown }).__TAURI__;
});

describe('WP2 + WP3 End-to-End Integration — WP1-Aligned GoogleSetupWizard & GoogleAutoBuilderStateMachine', () => {
  it('short-circuits via Pre-flight existing app reuse without launching the headed browser and syncs Stage-2 authorization', async () => {
    let oauthAuthorized = false;
    vi.spyOn(googleOnboardingApi, 'inspect').mockImplementation(async () =>
      createWp1InspectResponse({
        appAvailable: true,
        clientId: 'existing-reuse-app.apps.googleusercontent.com',
        secretMasked: '••••a7b8',
        connected: oauthAuthorized,
        accountEmail: oauthAuthorized ? 'owner@company.test' : null,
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

    await waitFor(() =>
      expect(screen.getByRole('button', { name: /Start automatic setup/i })).toBeInTheDocument(),
    );
    await userEvent.click(screen.getByRole('button', { name: /Start automatic setup/i }));
    await userEvent.click(screen.getByRole('button', { name: /Open guided browser/i }));

    expect(await screen.findByTestId('google-preflight-reused-banner')).toBeInTheDocument();
    expect(await screen.findByTestId('google-connect-card')).toBeInTheDocument();
    expect(browser.spies.launch).not.toHaveBeenCalled();

    expect(screen.getByTestId('google-stage-credentials')).toHaveTextContent('Credentials stored');
    expect(screen.getByTestId('google-stage-credentials')).toHaveTextContent(
      'existing-reuse-app.apps.googleusercontent.com',
    );
    expect(screen.getByTestId('google-stage-authorization')).toHaveTextContent('Not authorized yet');
    await waitFor(() => expect(openedActions).toHaveLength(1));

    oauthAuthorized = true;
    await waitFor(() =>
      expect(screen.getByTestId('google-stage-authorization')).toHaveTextContent('Authorized'),
    );
    expect(screen.getByTestId('google-stage-authorization')).toHaveTextContent('owner@company.test');
    expect(browser.spies.launch).not.toHaveBeenCalled();
  });

  it('runs all 3 human checkpoints with auto-resume, dynamic Project ID rename, Zero-Exposure capture, two-stage Connect sync, and zero secret leakage in DOM/storage/console', async () => {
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
      createWp1InspectResponse({
        appAvailable: importedOnGateway,
        clientId: 'e2e-auto-client.apps.googleusercontent.com',
        secretMasked: '••••9f42',
        connected: oauthAuthorized,
        accountEmail: oauthAuthorized ? 'owner@company.test' : null,
      }),
    );

    const importSpy = vi.spyOn(googleOnboardingApi, 'importClientJson').mockImplementation(
      async (): Promise<GoogleClientJsonImportResponse> => {
        importedOnGateway = true;
        const snapshot = createWp1InspectResponse({
          appAvailable: true,
          clientId: 'e2e-auto-client.apps.googleusercontent.com',
          secretMasked: '••••9f42',
          connected: false,
          accountEmail: null,
        });
        return {
          client_imported: true,
          client_type: 'web',
          client_id: 'e2e-auto-client.apps.googleusercontent.com',
          client_secret_masked: '••••9f42',
          project_id: 'duduclaw-auto-48291',
          registered_redirect_uris: [HOME_REDIRECT, PERSONAL_REDIRECT, SIGNIN_REDIRECT],
          missing_recommended_uris: [],
          warnings: [],
          connected: false,
          connected_accounts: [],
          next_step: 'connect',
          onboarding: snapshot,
        };
      },
    );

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

    // Human Node 1: Google Sign-In / Passkey (WP1 `google_login`)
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

    // Dynamic Project ID renamed by GCP (`duduclaw-auto` -> `duduclaw-auto-48291`) + Human Node 2 (WP1 `policy_terms`)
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

    browser.completeConsent();

    expect(await screen.findByTestId('google-connect-card')).toBeInTheDocument();
    expect(importSpy).toHaveBeenCalledTimes(1);
    expect(importSpy).toHaveBeenCalledWith(expect.any(String), { allowInstalled: false });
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

    // Zero-Exposure assertion mid-flow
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

  it('blocks auto-builder at Pre-flight fail-closed when WP1 reports connection_status.revoke_uncertain_locked (M-2)', async () => {
    vi.spyOn(googleOnboardingApi, 'inspect').mockResolvedValue(
      createWp1InspectResponse({
        appAvailable: true,
        clientId: 'locked-client.apps.googleusercontent.com',
        secretMasked: '••••1122',
        revokeLocked: true,
      }),
    );

    const browser = createControlledBrowserDriver({});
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

    expect(await screen.findByRole('alert')).toBeInTheDocument();
    expect(browser.spies.launch).not.toHaveBeenCalled();
  });

  it('degrades seamlessly to External Browser Stepper when runtime is unsupported on Desktop', async () => {
    vi.spyOn(googleOnboardingApi, 'inspect').mockResolvedValue(createWp1InspectResponse());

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
    vi.spyOn(googleOnboardingApi, 'inspect').mockResolvedValue(createWp1InspectResponse());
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

    await waitFor(() =>
      expect(screen.getByTestId('google-auto-locked-project')).toHaveTextContent(
        'duduclaw-cancel-7788',
      ),
    );

    await userEvent.click(screen.getByTestId('google-desktop-cancel-button'));

    expect(await screen.findByTestId('google-external-stepper')).toBeInTheDocument();
    expect(screen.getByTestId('google-degraded-fallback-notice')).toHaveTextContent(/cancelled/i);
    expect(screen.getByTestId('locked-project-badge')).toHaveTextContent('duduclaw-cancel-7788');
    await waitFor(() => expect(browser.spies.close).toHaveBeenCalledTimes(1));
  });

  it('auto-degrades to External Stepper after 2-strike automation failure while preserving locked Project ID', async () => {
    vi.spyOn(googleOnboardingApi, 'inspect').mockResolvedValue(createWp1InspectResponse());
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

    expect(await screen.findByTestId('google-external-stepper')).toBeInTheDocument();
    expect(screen.getByTestId('google-degraded-fallback-notice')).toBeInTheDocument();
    expect(screen.getByTestId('locked-project-badge')).toHaveTextContent('duduclaw-degrade-5511');
    expect(browser.spies.enableApisBatch).toHaveBeenCalledTimes(2);
    expect(browser.spies.close).toHaveBeenCalledTimes(1);
  });

  it('scrubs synthetic client_secret from GatewayTransport import errors and preserves reverse-proxy subpaths', async () => {
    const syntheticSecret = ['SYNTH', 'TRANSPORT', 'ERR', '77c1'].join('_');
    const enterpriseInspect = createWp1InspectResponse({
      edition: 'enterprise',
      baseUrl: 'https://corp.example.com/duduclaw',
    });

    const transport = createDashboardGatewayTransport({
      onboardingApi: {
        inspect: vi.fn().mockResolvedValue(enterpriseInspect),
        importClientJson: vi
          .fn()
          .mockRejectedValue(new Error(`Rejected secret ${syntheticSecret} by upstream`)),
        update: vi.fn().mockResolvedValue(enterpriseInspect),
      },
    });

    const inspection = await transport.inspectOnboardingState();
    expect(inspection.deploymentMode).toBe('remote_enterprise');
    expect(inspection.gatewayBaseUrl).toBe('https://corp.example.com/duduclaw');
    expect(inspection.uncertainRevokeLockActive).toBe(false);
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
