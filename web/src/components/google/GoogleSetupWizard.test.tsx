import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { useAuthStore } from '@/stores/auth-store';
import { api } from '@/lib/api';
import {
  googleOnboardingApi,
  type GoogleOnboardingInspectResponse,
} from '@/lib/google-onboarding';
import type { DesktopOnboardingEvent, GoogleDesktopOnboardingDriver } from '@/lib/google-onboarding-bridge';
import { GoogleSetupWizard, GOOGLE_SETUP_STORAGE } from './GoogleSetupWizard';

function createMockDesktopDriver(available = false) {
  let listener: ((event: DesktopOnboardingEvent) => void) | null = null;
  const driver: GoogleDesktopOnboardingDriver = {
    isAvailable: vi.fn().mockResolvedValue(available),
    startGuidedSetup: vi.fn().mockResolvedValue({ sessionId: 'sess-1', mode: 'assist' }),
    handoffToUser: vi.fn().mockResolvedValue(undefined),
    resumeAutomation: vi.fn().mockResolvedValue(undefined),
    closeWindow: vi.fn().mockResolvedValue(undefined),
    subscribeEvents: vi.fn((fn) => {
      listener = fn;
      return () => {
        listener = null;
      };
    }),
  };
  return {
    driver,
    emit: (event: DesktopOnboardingEvent) => listener?.(event),
  };
}

beforeEach(() => {
  vi.restoreAllMocks();
  sessionStorage.clear();
  delete (window as unknown as { __TAURI__?: unknown }).__TAURI__;
  useAuthStore.setState({
    user: { id: 'admin', email: 'admin@example.com', display_name: 'Admin', role: 'admin', status: 'active' },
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
        redirect_uri: 'http://localhost:9999/api/mcp/oauth/callback',
      },
    ],
  });
  vi.spyOn(api.mcp, 'oauthStatus').mockResolvedValue({ authenticated: false, expires_at: null });
  vi.spyOn(api.googleCredentials, 'get').mockResolvedValue({
    integration_enabled: true,
    effective: 'none',
    required_scopes: [],
    service_account: { configured: false, error: '' },
    apps_script: { configured: false, error: '' },
  });
  vi.spyOn(googleOnboardingApi, 'inspect').mockRejectedValue({ code: 'method_not_found' });
});

afterEach(() => {
  delete (window as unknown as { __TAURI__?: unknown }).__TAURI__;
});

const renderWizard = (desktopDriver?: GoogleDesktopOnboardingDriver) =>
  renderWithProviders(<GoogleSetupWizard open onOpenChange={vi.fn()} desktopDriver={desktopDriver} />);

describe('Google setup wizard — v1.90.0 three-path onboarding', () => {
  it('shows P0 auto-open browser entry card, 3 human checkpoints, and headless fallback to External Stepper', async () => {
    renderWizard();
    expect(await screen.findByTestId('google-desktop-auto-card')).toBeInTheDocument();
    expect(screen.getByTestId('google-env-badge')).toHaveTextContent('Web / Self-Hosted Server');
    expect(screen.getByText(/Sign in to Google/i)).toBeInTheDocument();
    expect(screen.getByText(/Tick Google policy/i)).toBeInTheDocument();
    expect(screen.getByText(/Click Allow on the final Google OAuth consent screen/i)).toBeInTheDocument();

    await userEvent.click(screen.getByRole('button', { name: /Open automatic setup/i }));
    expect(await screen.findByTestId('google-desktop-unavailable-notice')).toHaveTextContent(
      /Self-hosted Web environment detected/i,
    );

    await userEvent.click(screen.getByRole('button', { name: /Switch to External Browser Stepper/i }));
    expect(await screen.findByTestId('google-external-stepper')).toBeInTheDocument();
  });

  it('connects to WP3 desktop driver, reacts to checkpoints and zero-exposure JSON import, and allows manual handoff', async () => {
    (window as unknown as { __TAURI__?: unknown }).__TAURI__ = {
      core: { invoke: vi.fn().mockResolvedValue(undefined) },
    };
    const mock = createMockDesktopDriver(true);
    renderWizard(mock.driver);

    await waitFor(() =>
      expect(screen.getByRole('button', { name: /Start automatic setup/i })).toBeInTheDocument(),
    );
    await userEvent.click(screen.getByRole('button', { name: /Start automatic setup/i }));
    await userEvent.click(screen.getByRole('button', { name: /Open guided browser/i }));

    await waitFor(() => expect(mock.driver.startGuidedSetup).toHaveBeenCalledTimes(1));
    act(() => {
      mock.emit({
        type: 'awaiting_human_action',
        sessionId: 'sess-1',
        step: 'account',
        reason: 'google_login',
      });
    });
    expect(await screen.findByTestId('google-human-checkpoint-banner')).toHaveTextContent(/Sign in to Google/i);

    act(() => {
      mock.emit({ type: 'zero_exposure_lock_changed', sessionId: 'sess-1', locked: true });
    });
    expect(await screen.findByTestId('zero-exposure-lock-badge')).toBeInTheDocument();

    // Handoff keeps progress and lands in External Stepper
    act(() => {
      mock.emit({ type: 'project_id_locked', sessionId: 'sess-1', projectId: 'duduclaw-desktop-1234' });
    });
    await userEvent.click(screen.getByRole('button', { name: /I will do this step myself/i }));
    expect(mock.driver.handoffToUser).toHaveBeenCalledWith('sess-1');
    expect(await screen.findByTestId('locked-project-badge')).toHaveTextContent('duduclaw-desktop-1234');
  });

  it('surfaces Pre-flight Reuse Existing App card and jumps directly to Stage-2 Connect', async () => {
    vi.mocked(api.mcp.oauthProviders).mockResolvedValue({
      providers: [
        {
          provider_id: 'google',
          name: 'Google',
          configured: true,
          client_id: 'existing-app.apps.googleusercontent.com',
          has_client_secret: true,
          client_secret_masked: '••••ab12',
          auth_url: '',
          scopes: [],
          token_status: 'none',
          expires_at: null,
          redirect_uri: 'http://localhost:9999/api/mcp/oauth/callback',
        },
      ],
    });

    renderWizard();
    expect(await screen.findByTestId('google-reuse-existing-card')).toHaveTextContent(
      'existing-app.apps.googleusercontent.com',
    );
    await userEvent.click(screen.getByRole('button', { name: /Connect Google account now/i }));

    expect(await screen.findByTestId('google-connect-card')).toBeInTheDocument();
    expect(screen.getByTestId('google-stage-credentials')).toHaveTextContent('Credentials stored');
    expect(screen.getByTestId('google-stage-authorization')).toHaveTextContent('Not authorized yet');
  });

  it('locks dynamic Project ID, updates deep links with project/authuser/hl=en, copies all 3 Redirect URIs, and transitions JSON import to Stage-2 Connect', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText } });
    vi.spyOn(googleOnboardingApi, 'importClientJson').mockResolvedValue({
      client_imported: true,
      client_type: 'web',
      client_id: 'fresh-client.apps.googleusercontent.com',
      client_secret_masked: '••••8899',
      project_id: 'duduclaw-live-482913',
      registered_redirect_uris: [
        'http://localhost:9999/api/mcp/oauth/callback',
        'http://localhost:9999/api/me/google/callback',
        'http://localhost:9999/api/login/google/callback',
      ],
      missing_recommended_uris: [],
      warnings: [],
      connected: false,
      connected_accounts: [],
      next_step: 'connect',
      onboarding: {} as GoogleOnboardingInspectResponse,
    });

    renderWizard();
    await userEvent.click(await screen.findByRole('button', { name: /Use step-by-step cards/i }));

    fireEvent.change(screen.getByLabelText(/Google account email/i), {
      target: { value: 'owner@company.test' },
    });
    fireEvent.change(screen.getByLabelText(/Project ID or Google Cloud Console URL/i), {
      target: { value: 'https://console.cloud.google.com/home/dashboard?project=duduclaw-live-482913' },
    });
    await userEvent.click(screen.getByRole('button', { name: /Lock Project ID/i }));

    expect(screen.getByTestId('locked-project-badge')).toHaveTextContent('duduclaw-live-482913');
    const enableLink = screen.getByTestId('google-batch-enable-apis-link');
    const enableUrl = new URL(enableLink.getAttribute('href')!);
    expect(enableUrl.searchParams.get('project')).toBe('duduclaw-live-482913');
    expect(enableUrl.searchParams.get('authuser')).toBe('owner@company.test');
    expect(enableUrl.searchParams.get('hl')).toBe('en');

    const createClientLink = screen.getByTestId('google-deeplink-create-client');
    expect(new URL(createClientLink.getAttribute('href')!).searchParams.get('hl')).toBe('en');

    // Copy all 3 Redirect URIs
    await userEvent.click(screen.getByRole('button', { name: /Copy all 3 URIs/i }));
    expect(writeText).toHaveBeenCalledWith(
      [
        'http://localhost:9999/api/mcp/oauth/callback',
        'http://localhost:9999/api/me/google/callback',
        'http://localhost:9999/api/login/google/callback',
      ].join('\n'),
    );

    // Upload valid client_secret_*.json -> moves to Stage 2 Connect (NOT connected yet)
    const fixtureToken = ['mock', 'oauth', 'fixture', '8899'].join('-');
    const rawJson = JSON.stringify({
      web: {
        client_id: 'fresh-client.apps.googleusercontent.com',
        project_id: 'duduclaw-live-482913',
        auth_uri: 'https://accounts.google.com/o/oauth2/auth',
        token_uri: 'https://oauth2.googleapis.com/token',
        client_secret: fixtureToken,
        redirect_uris: [
          'http://localhost:9999/api/mcp/oauth/callback',
          'http://localhost:9999/api/me/google/callback',
          'http://localhost:9999/api/login/google/callback',
        ],
      },
    });
    const file = new File([rawJson], 'client_secret_fresh.json', { type: 'application/json' });
    fireEvent.drop(screen.getByTestId('google-json-dropzone'), { dataTransfer: { files: [file] } });

    expect(await screen.findByTestId('google-connect-card')).toBeInTheDocument();
    expect(screen.getByTestId('google-stage-credentials')).toHaveTextContent('Credentials stored');
    expect(screen.getByTestId('google-stage-authorization')).toHaveTextContent('Not authorized yet');
    expect(document.body.textContent).not.toContain(fixtureToken);
  });

  it('guides non-OAuth enterprise paths (delegation and bridge) and never persists secrets in sessionStorage', async () => {
    renderWizard();
    await userEvent.click(screen.getByRole('button', { name: 'Company Workspace with a super administrator' }));
    expect(screen.getByText(/Create a service account and a JSON key/)).toBeInTheDocument();
    const saved = JSON.parse(sessionStorage.getItem(GOOGLE_SETUP_STORAGE)!);
    expect(saved.path).toBe('delegation');
    expect(saved).not.toHaveProperty('secret');
  });

  it('fails closed and displays revocation lock when WP1 inspect reports connection_status.revoke_uncertain_locked (M-2)', async () => {
    vi.mocked(googleOnboardingApi.inspect).mockResolvedValue({
      edition: 'personal',
      resumable: true,
      state: {
        schema_version: 1,
        session_id: 'sess-lock',
        mode: 'assist',
        step: 'connect',
        account_type: 'personal',
        target_email: null,
        provisional_project_id: null,
        locked_project_id: null,
        project_id_locked_at: null,
        reuse_existing_app: true,
        include_chat_api: false,
        include_meet_api: false,
        publish_mode: 'testing',
        imported_client_type: 'web',
        imported_redirect_uris: [],
        awaiting_human_action: null,
        step_failures: {},
        last_diagnostic_code: null,
        created_at: '2026-12-25T00:00:00Z',
        updated_at: '2026-12-25T00:00:00Z',
      },
      preflight: {
        has_existing_app: true,
        existing_app_usable: true,
        existing_app_client_id: 'locked-app.apps.googleusercontent.com',
        existing_app_secret_masked: '••••3344',
        existing_app_redirect_uris_complete: true,
        missing_required_redirect_uris: [],
        missing_recommended_redirect_uris: [],
        can_reuse_existing_app: false,
        recommended_path: 'resolve_revoke_lock',
      },
      client_status: {
        configured: true,
        has_secret: true,
        client_id: 'locked-app.apps.googleusercontent.com',
        client_secret_masked: '••••3344',
        client_type: 'web',
        redirect_uri: 'http://localhost:9999/api/mcp/oauth/callback',
      },
      connection_status: {
        connected: false,
        home_connected: false,
        home_needs_reconnect: false,
        home_testing_warning: false,
        home_error_code: null,
        home_connected_at: null,
        integration_enabled: true,
        selected_credential_path: 'oauth',
        connected_account_count: 0,
        connected_accounts: [],
        enterprise_personal_connection_count: 0,
        revoke_uncertain_locked: true,
      },
      redirect_uris: {
        edition: 'personal',
        base_url: 'http://localhost:9999',
        using_public_url: false,
        public_url_error: null,
        all: [
          {
            kind: 'home',
            path: '/api/mcp/oauth/callback',
            uri: 'http://localhost:9999/api/mcp/oauth/callback',
            required_now: true,
            recommended_register_now: true,
          },
        ],
        required: ['http://localhost:9999/api/mcp/oauth/callback'],
        recommended: [],
      },
      step_urls: {
        project_create: 'https://console.cloud.google.com/projectcreate?hl=en',
        enable_apis: null,
        branding: null,
        audience: null,
        scopes: null,
        clients: null,
        client_create: null,
        enabled_api_ids: [],
        required_scopes: [],
      },
      recovery: {
        two_strike_handoff_recommended: false,
        handoff_target_mode: null,
        active_blockers: [],
      },
    });

    sessionStorage.setItem(
      GOOGLE_SETUP_STORAGE,
      JSON.stringify({ path: 'external', entryMode: 'reuse_existing', step: 2, testing: true }),
    );
    renderWizard();

    expect(await screen.findByTestId('google-recovery-revocation_locked')).toBeInTheDocument();
    expect(screen.getByTestId('google-stage-authorization')).toHaveTextContent(/revocation lock/i);
    expect(screen.queryByTestId('google-connect-action-card')).not.toBeInTheDocument();
  });
});

describe('Google setup wizard — security and verification invariants', () => {
  it('preselects Chat reading without saving until Save is pressed', async () => {
    sessionStorage.setItem(GOOGLE_SETUP_STORAGE, JSON.stringify({ path: 'external', step: 2, testing: false }));
    const save = vi.spyOn(api.googleCredentials, 'setChatRead').mockResolvedValue({ chat_read: true, changed: true });
    renderWizard();
    expect(await screen.findByRole('checkbox', { name: 'Read Google Chat' })).toBeChecked();
    expect(save).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('button', { name: 'Save Chat reading option' }));
    expect(save).toHaveBeenCalledWith(true);
  });

  it('strips unexpected secret keys when resuming sessionStorage progress', async () => {
    sessionStorage.setItem(
      GOOGLE_SETUP_STORAGE,
      JSON.stringify({ path: 'external', step: 3, testing: true, secret: 'must-never-persist' }),
    );
    renderWizard();
    expect(screen.getByText(/credentials are saved/i)).toBeInTheDocument();
    expect(await screen.findByText('http://localhost:9999/api/mcp/oauth/callback')).toBeInTheDocument();
    expect(sessionStorage.getItem(GOOGLE_SETUP_STORAGE)).not.toContain('secret');
  });

  it('shows a failed service and a safe enable link, without allowing completion', async () => {
    sessionStorage.setItem(GOOGLE_SETUP_STORAGE, JSON.stringify({ path: 'external', step: 4, testing: true }));
    vi.spyOn(api.googleCredentials, 'test').mockResolvedValue({
      ok: false,
      path: 'direct',
      detail: 'services_checked',
      services: [
        {
          service: 'Gmail',
          ok: false,
          verified: true,
          reason: 'service_disabled',
          enable_url: 'https://console.cloud.google.com/apis/library/gmail.googleapis.com',
        },
      ],
    });
    renderWizard();
    await userEvent.click(screen.getByRole('button', { name: 'Run service checks' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Service check failed');
    expect(screen.getByRole('link', { name: 'Enable this API' })).toHaveAttribute(
      'href',
      'https://console.cloud.google.com/apis/library/gmail.googleapis.com',
    );
    expect(screen.getByRole('button', { name: 'Done' })).toBeDisabled();
  });

  it('labels scope-only checks and rejects an untrusted enable URL', async () => {
    sessionStorage.setItem(GOOGLE_SETUP_STORAGE, JSON.stringify({ path: 'external', step: 4, testing: true }));
    vi.spyOn(api.googleCredentials, 'test').mockResolvedValue({
      ok: false,
      result: 'partial',
      path: 'direct',
      account: 'owner@example.test',
      detail: 'services_checked',
      services: ['gmail', 'calendar', 'drive', 'sheets', 'docs'].map((service) => ({
        service,
        ok: true,
        verified: !['sheets', 'docs'].includes(service),
        reason: 'scope_granted',
        enable_url: 'https://console.cloud.google.com.evil.example/',
      })),
    });
    renderWizard();
    await userEvent.click(screen.getByRole('button', { name: 'Run service checks' }));
    expect(await screen.findAllByText('Document reads have not been checked.')).toHaveLength(2);
    expect(screen.queryByRole('link', { name: 'Enable this API' })).not.toBeInTheDocument();
    expect(await screen.findByText(/Authenticated account: owner@example.test/)).toBeInTheDocument();
    expect(screen.getByRole('status')).toHaveTextContent('Google connection setup is complete');
    await userEvent.click(screen.getByRole('button', { name: 'Done' }));
    expect(screen.getByText(/Google connection setup is complete/)).toBeInTheDocument();
  });

  it('does not offer the wizard to a non-admin', () => {
    useAuthStore.setState({
      user: { id: 'employee', email: 'employee@example.com', display_name: 'Employee', role: 'employee', status: 'active' },
    });
    renderWizard();
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it('persists the Testing answer for an existing OAuth connection without reauthorization', async () => {
    sessionStorage.setItem(GOOGLE_SETUP_STORAGE, JSON.stringify({ path: 'external', step: 2, testing: true }));
    vi.mocked(api.googleCredentials.get).mockResolvedValue({
      integration_enabled: true,
      effective: 'oauth',
      required_scopes: [],
      service_account: { configured: false, error: '' },
      apps_script: { configured: false, error: '' },
    });
    const save = vi.spyOn(api.googleCredentials, 'set').mockResolvedValue({ ok: true, mode: 'oauth' });
    const start = vi.spyOn(api.mcp, 'oauthStart');
    renderWizard();
    await userEvent.click(await screen.findByRole('button', { name: 'I have connected; check the services' }));
    await waitFor(() => expect(save).toHaveBeenCalledWith({ mode: 'oauth', testing: true }));
    expect(start).not.toHaveBeenCalled();
    expect(screen.getByText(/credentials are saved/i)).toBeInTheDocument();
  });

  it('shows an unknown reason as escaped diagnostic text', async () => {
    sessionStorage.setItem(GOOGLE_SETUP_STORAGE, JSON.stringify({ path: 'external', step: 4, testing: true }));
    vi.spyOn(api.googleCredentials, 'test').mockResolvedValue({
      ok: false,
      path: 'direct',
      detail: 'service_probe_results',
      services: [{ service: 'Gmail', ok: false, verified: false, reason: '<img src=x onerror=alert(1)>', enable_url: null }],
    });
    renderWizard();
    await userEvent.click(screen.getByRole('button', { name: 'Run service checks' }));
    expect(await screen.findByText('<img src=x onerror=alert(1)>')).toBeInTheDocument();
    expect(document.body.querySelector('img')).toBeNull();
  });

  it('does not accept a legacy success that only checked scopes', async () => {
    sessionStorage.setItem(GOOGLE_SETUP_STORAGE, JSON.stringify({ path: 'external', step: 4, testing: true }));
    vi.spyOn(api.googleCredentials, 'test').mockResolvedValue({
      ok: true,
      path: 'direct',
      account: 'owner@example.test',
      detail: 'service_probe_results',
      services: ['gmail', 'calendar', 'drive', 'sheets', 'docs'].map((service) => ({
        service,
        ok: true,
        verified: false,
        reason: 'scope_granted',
      })),
    });
    renderWizard();
    await userEvent.click(screen.getByRole('button', { name: 'Run service checks' }));
    expect(await screen.findByRole('alert')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Done' })).toBeDisabled();
  });

  it('does not offer a guessed redirect URI when provider loading fails', async () => {
    sessionStorage.setItem(GOOGLE_SETUP_STORAGE, JSON.stringify({ path: 'external', step: 1, testing: true }));
    vi.mocked(api.mcp.oauthProviders).mockRejectedValue(new Error('offline'));
    renderWizard();
    expect(
      await screen.findByText('The redirect URI is unavailable. Reopen setup to try loading it again.'),
    ).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /Copy all 3 URIs/i })).toBeDisabled();
    expect(screen.queryByText('http://localhost:3000/api/mcp/oauth/callback')).not.toBeInTheDocument();
  });

  it('shows the Enterprise Shared GCP Project Handoff Card in Enterprise mode after app setup and hides it in Personal mode', async () => {
    vi.mocked(googleOnboardingApi.inspect).mockResolvedValue({
      edition: 'enterprise',
      resumable: true,
      state: {
        schema_version: 1,
        session_id: 'sess-ent',
        mode: 'external',
        step: 'connect',
        account_type: 'workspace_internal',
        target_email: 'admin@corp.example',
        provisional_project_id: 'corp-shared-482913',
        locked_project_id: 'corp-shared-482913',
        project_id_locked_at: '2026-12-25T00:00:00Z',
        reuse_existing_app: false,
        include_chat_api: true,
        include_meet_api: false,
        publish_mode: 'production',
        imported_client_type: 'web',
        imported_redirect_uris: [
          'https://claw.corp.example/api/mcp/oauth/callback',
          'https://claw.corp.example/api/me/google/callback',
          'https://claw.corp.example/api/login/google/callback',
        ],
        awaiting_human_action: null,
        step_failures: {},
        last_diagnostic_code: null,
        created_at: '2026-12-25T00:00:00Z',
        updated_at: '2026-12-25T00:00:00Z',
      },
      preflight: {
        has_existing_app: true,
        existing_app_usable: true,
        existing_app_client_id: 'corp-app.apps.googleusercontent.com',
        existing_app_secret_masked: '••••1234',
        existing_app_redirect_uris_complete: true,
        missing_required_redirect_uris: [],
        missing_recommended_redirect_uris: [],
        can_reuse_existing_app: true,
        recommended_path: 'complete_connect',
      },
      client_status: {
        configured: true,
        has_secret: true,
        client_id: 'corp-app.apps.googleusercontent.com',
        client_secret_masked: '••••1234',
        client_type: 'web',
        redirect_uri: 'https://claw.corp.example/api/mcp/oauth/callback',
      },
      connection_status: {
        connected: false,
        home_connected: false,
        home_needs_reconnect: false,
        home_testing_warning: false,
        home_error_code: null,
        home_connected_at: null,
        integration_enabled: true,
        selected_credential_path: 'oauth',
        connected_account_count: 0,
        connected_accounts: [],
        enterprise_personal_connection_count: 2,
        revoke_uncertain_locked: false,
      },
      redirect_uris: {
        edition: 'enterprise',
        base_url: 'https://claw.corp.example',
        using_public_url: true,
        public_url_error: null,
        all: [
          {
            kind: 'home',
            path: '/api/mcp/oauth/callback',
            uri: 'https://claw.corp.example/api/mcp/oauth/callback',
            required_now: true,
            recommended_register_now: true,
          },
          {
            kind: 'personal',
            path: '/api/me/google/callback',
            uri: 'https://claw.corp.example/api/me/google/callback',
            required_now: true,
            recommended_register_now: true,
          },
          {
            kind: 'signin',
            path: '/api/login/google/callback',
            uri: 'https://claw.corp.example/api/login/google/callback',
            required_now: false,
            recommended_register_now: true,
          },
        ],
        required: [
          'https://claw.corp.example/api/mcp/oauth/callback',
          'https://claw.corp.example/api/me/google/callback',
        ],
        recommended: ['https://claw.corp.example/api/login/google/callback'],
      },
      step_urls: {
        project_create: 'https://console.cloud.google.com/projectcreate?hl=en',
        enable_apis: null,
        branding: null,
        audience: null,
        scopes: null,
        clients: null,
        client_create: null,
        enabled_api_ids: [],
        required_scopes: [],
      },
      recovery: {
        two_strike_handoff_recommended: false,
        handoff_target_mode: null,
        active_blockers: [],
      },
    });

    sessionStorage.setItem(
      GOOGLE_SETUP_STORAGE,
      JSON.stringify({
        path: 'internal',
        entryMode: 'external_stepper',
        step: 2,
        testing: false,
        lockedProjectId: 'corp-shared-482913',
      }),
    );

    const view = renderWizard();

    const handoffCard = await screen.findByTestId('google-enterprise-handoff-card');
    expect(handoffCard).toBeInTheDocument();
    expect(screen.getByTestId('enterprise-locked-project-id')).toHaveTextContent(
      'corp-shared-482913',
    );
    expect(screen.getByTestId('enterprise-status-company-credentials')).toHaveTextContent('Ready');
    expect(screen.getByTestId('enterprise-status-member-auth')).toHaveTextContent(
      '2 members authorized',
    );
    expect(screen.getByTestId('enterprise-redirect-uris-status')).toHaveTextContent(
      '3 / 3 verified',
    );
    expect(screen.getByTestId('enterprise-handoff-googlechat-btn')).toBeInTheDocument();

    view.unmount();

    // Verify Personal edition hides the Enterprise Handoff Card completely.
    const enterpriseFixture = await googleOnboardingApi.inspect();
    vi.mocked(googleOnboardingApi.inspect).mockResolvedValue({
      ...enterpriseFixture,
      edition: 'personal',
      redirect_uris: {
        ...enterpriseFixture.redirect_uris,
        edition: 'personal',
      },
    });
    renderWizard();
    expect(await screen.findByTestId('google-connect-card')).toBeInTheDocument();
    expect(screen.queryByTestId('google-enterprise-handoff-card')).not.toBeInTheDocument();
    expect(screen.queryByTestId('google-enterprise-handoff-member-readonly')).not.toBeInTheDocument();
  });
});
