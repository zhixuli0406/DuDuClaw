import { beforeEach, describe, expect, it, vi } from 'vitest';
import { client } from '@/lib/ws-client';
import {
  buildGcpStepUrls,
  CORE_WORKSPACE_API_IDS,
  deriveAllRedirectUris,
  deriveConnectionStageFromInspect,
  deriveExistingAppFromInspect,
  deriveRecoveryCards,
  extractGcpProjectId,
  extractHomeRedirectUri,
  fromWp1AccountType,
  googleOnboardingApi,
  inferAccountKind,
  isInstalledJsonAllowedForInspect,
  isRevocationLocked,
  MAX_CLIENT_JSON_BYTES,
  normalizeHumanCheckpoint,
  toWp1AccountType,
  validateGcpProjectId,
  validateGoogleClientSecretJson,
  type GoogleOnboardingInspectResponse,
} from './google-onboarding';

const TEST_FIXTURE_TOKEN = ['mock', 'oauth', 'fixture', '9999'].join('-');

function makeWebClientJson(overrides: Record<string, unknown> = {}) {
  return JSON.stringify({
    web: {
      client_id: '1234567890-abcdef.apps.googleusercontent.com',
      project_id: 'duduclaw-prod-482913',
      auth_uri: 'https://accounts.google.com/o/oauth2/auth',
      token_uri: 'https://oauth2.googleapis.com/token',
      client_secret: TEST_FIXTURE_TOKEN,
      redirect_uris: [
        'http://localhost:18889/api/mcp/oauth/callback',
        'http://localhost:18889/api/me/google/callback',
        'http://localhost:18889/api/login/google/callback',
      ],
      ...overrides,
    },
  });
}

describe('GCP Project ID extraction and locking', () => {
  it('accepts valid bare project IDs and extracts from console.cloud.google.com URLs', () => {
    expect(validateGcpProjectId('duduclaw-app-482913')).toBe(true);
    expect(extractGcpProjectId('duduclaw-app-482913')).toBe('duduclaw-app-482913');
    expect(
      extractGcpProjectId('https://console.cloud.google.com/home/dashboard?project=duduclaw-app-482913&authuser=1'),
    ).toBe('duduclaw-app-482913');
  });

  it('rejects untrusted hosts, uppercase letters, and malformed project IDs', () => {
    expect(extractGcpProjectId('https://console.cloud.google.com.evil.test/?project=duduclaw-app-482913')).toBeNull();
    expect(extractGcpProjectId('UpperCase-12345')).toBeNull();
    expect(extractGcpProjectId('1starts-with-digit')).toBeNull();
    expect(extractGcpProjectId('short')).toBeNull();
    expect(extractGcpProjectId('ends-with-hyphen-')).toBeNull();
  });
});

describe('Parameterized GCP deep-link builder', () => {
  it('attaches locked project, authuser, mandatory hl=en, and batch enableflow APIs', () => {
    const urls = buildGcpStepUrls({
      lockedProjectId: 'duduclaw-app-482913',
      authUser: 'owner@company.test',
      includeChatApi: true,
      includeMeetApi: true,
    });

    for (const href of Object.values(urls)) {
      const parsed = new URL(href);
      expect(parsed.origin).toBe('https://console.cloud.google.com');
      expect(parsed.searchParams.get('hl')).toBe('en');
      expect(parsed.searchParams.get('authuser')).toBe('owner@company.test');
    }

    const enableUrl = new URL(urls.enableApis);
    expect(enableUrl.pathname).toBe('/apis/enableflow');
    expect(enableUrl.searchParams.get('project')).toBe('duduclaw-app-482913');
    const apiIds = (enableUrl.searchParams.get('apiid') || '').split(',');
    for (const coreApi of CORE_WORKSPACE_API_IDS) {
      expect(apiIds).toContain(coreApi);
    }
    expect(apiIds).toContain('chat.googleapis.com');
    expect(apiIds).toContain('meet.googleapis.com');

    const createClientUrl = new URL(urls.createClient);
    expect(createClientUrl.pathname).toBe('/auth/clients/create');
    expect(createClientUrl.searchParams.get('project')).toBe('duduclaw-app-482913');
    expect(createClientUrl.searchParams.get('hl')).toBe('en');
  });

  it('infers account kind from email domain', () => {
    expect(inferAccountKind('alice@gmail.com')).toBe('personal_gmail');
    expect(inferAccountKind('alice@googlemail.com')).toBe('personal_gmail');
    expect(inferAccountKind('admin@company.example')).toBe('workspace_internal');
  });
});

describe('Three Redirect URIs derivation', () => {
  it('derives all 3 callback URIs preserving reverse-proxy subpaths', () => {
    const uris = deriveAllRedirectUris('https://ops.example.com/claw/api/mcp/oauth/callback');
    expect(uris).toEqual({
      home: 'https://ops.example.com/claw/api/mcp/oauth/callback',
      personal: 'https://ops.example.com/claw/api/me/google/callback',
      signin: 'https://ops.example.com/claw/api/login/google/callback',
      all: [
        'https://ops.example.com/claw/api/mcp/oauth/callback',
        'https://ops.example.com/claw/api/me/google/callback',
        'https://ops.example.com/claw/api/login/google/callback',
      ],
    });
  });

  it('fails closed when home redirect URI is missing or unexpected', () => {
    expect(deriveAllRedirectUris('')).toBeNull();
    expect(deriveAllRedirectUris('http://localhost:18889/wrong/path')).toBeNull();
    expect(deriveAllRedirectUris('javascript:alert(1)')).toBeNull();
  });
});

describe('validateGoogleClientSecretJson', () => {
  it('validates a legitimate web client JSON without echoing plaintext client_secret in summary', () => {
    const expected = [
      'http://localhost:18889/api/mcp/oauth/callback',
      'http://localhost:18889/api/me/google/callback',
      'http://localhost:18889/api/login/google/callback',
    ];
    const result = validateGoogleClientSecretJson(makeWebClientJson(), expected);
    expect(result.ok).toBe(true);
    if (!result.ok) return;

    expect(result.summary.clientType).toBe('web');
    expect(result.summary.clientId).toBe('1234567890-abcdef.apps.googleusercontent.com');
    expect(result.summary.projectId).toBe('duduclaw-prod-482913');
    expect(result.summary.secretMasked).toBe('••••9999');
    expect(result.summary.missingRedirectUris).toEqual([]);
    expect(JSON.stringify(result.summary)).not.toContain(TEST_FIXTURE_TOKEN);
  });

  it('reports missing redirect URIs accurately', () => {
    const raw = makeWebClientJson({
      redirect_uris: ['http://localhost:18889/api/mcp/oauth/callback'],
    });
    const result = validateGoogleClientSecretJson(raw, [
      'http://localhost:18889/api/mcp/oauth/callback',
      'http://localhost:18889/api/me/google/callback',
      'http://localhost:18889/api/login/google/callback',
    ]);
    expect(result.ok).toBe(true);
    if (!result.ok) return;
    expect(result.summary.missingRedirectUris).toEqual([
      'http://localhost:18889/api/me/google/callback',
      'http://localhost:18889/api/login/google/callback',
    ]);
  });

  it('rejects desktop installed JSON with actionable installed_not_supported_for_web code', () => {
    const raw = JSON.stringify({
      installed: {
        client_id: '1234567890-desktop.apps.googleusercontent.com',
        client_secret: TEST_FIXTURE_TOKEN,
        auth_uri: 'https://accounts.google.com/o/oauth2/auth',
        token_uri: 'https://oauth2.googleapis.com/token',
      },
    });
    const result = validateGoogleClientSecretJson(raw);
    expect(result).toEqual({
      ok: false,
      code: 'installed_not_supported_for_web',
      clientType: 'installed',
      clientId: '1234567890-desktop.apps.googleusercontent.com',
    });
    expect(JSON.stringify(result)).not.toContain(TEST_FIXTURE_TOKEN);
  });

  it('rejects service account JSON with service_account_json code', () => {
    const raw = JSON.stringify({
      type: 'service_account',
      project_id: 'duduclaw-prod-482913',
      private_key: '-----BEGIN PRIVATE KEY-----',
    });
    expect(validateGoogleClientSecretJson(raw)).toEqual({
      ok: false,
      code: 'service_account_json',
      clientType: 'service_account',
    });
  });

  it('rejects tampered token_uri or auth_uri endpoints', () => {
    const tampered = makeWebClientJson({ token_uri: 'https://evil.example/token' });
    const result = validateGoogleClientSecretJson(tampered);
    expect(result).toEqual({ ok: false, code: 'untrusted_endpoint' });
    expect(JSON.stringify(result)).not.toContain(TEST_FIXTURE_TOKEN);
  });

  it('rejects invalid client_id, missing secret, oversized payload, and control chars', () => {
    expect(validateGoogleClientSecretJson(makeWebClientJson({ client_id: 'not-google-client' }))).toEqual({
      ok: false,
      code: 'invalid_client_id',
    });
    expect(validateGoogleClientSecretJson(makeWebClientJson({ client_secret: '' }))).toEqual({
      ok: false,
      code: 'missing_client_secret',
    });
    expect(validateGoogleClientSecretJson('x'.repeat(MAX_CLIENT_JSON_BYTES + 1))).toEqual({
      ok: false,
      code: 'file_too_large',
    });
    expect(validateGoogleClientSecretJson('{"web":\u0001{}}')).toEqual({
      ok: false,
      code: 'control_characters',
    });
  });
});

describe('Recovery card derivation', () => {
  const stepUrls = buildGcpStepUrls({ lockedProjectId: 'duduclaw-app-482913' });

  it('surfaces credentials_stored_not_connected when app exists without authorized account', () => {
    const cards = deriveRecoveryCards({
      appAvailable: true,
      accountConnected: false,
      stepUrls,
    });
    expect(cards.map((c) => c.kind)).toEqual(['credentials_stored_not_connected']);
  });

  it('prioritizes revocation_locked fail-closed above all other states', () => {
    const cards = deriveRecoveryCards({
      revocationLocked: true,
      appAvailable: true,
      accountConnected: false,
      testingWarning: true,
      stepUrls,
    });
    expect(cards).toEqual([{ kind: 'revocation_locked', severity: 'error' }]);
  });
});

function makeWp1InspectFixture(
  overrides: Partial<GoogleOnboardingInspectResponse> = {},
): GoogleOnboardingInspectResponse {
  return {
    edition: 'personal',
    resumable: false,
    state: {
      schema_version: 1,
      session_id: 'sess-wp1-1',
      mode: 'assist',
      step: 'account',
      account_type: 'personal',
      target_email: 'owner@gmail.com',
      provisional_project_id: null,
      locked_project_id: 'duduclaw-app-482913',
      project_id_locked_at: '2026-12-25T00:00:00Z',
      reuse_existing_app: false,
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
      existing_app_client_id: '1234567890-abcdef.apps.googleusercontent.com',
      existing_app_secret_masked: '••••9999',
      existing_app_redirect_uris_complete: true,
      missing_required_redirect_uris: [],
      missing_recommended_redirect_uris: [],
      can_reuse_existing_app: true,
      recommended_path: 'complete_connect',
    },
    client_status: {
      configured: true,
      has_secret: true,
      client_id: '1234567890-abcdef.apps.googleusercontent.com',
      client_secret_masked: '••••9999',
      client_type: 'web',
      redirect_uri: 'http://localhost:18889/api/mcp/oauth/callback',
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
      revoke_uncertain_locked: false,
    },
    redirect_uris: {
      edition: 'personal',
      base_url: 'http://localhost:18889',
      using_public_url: false,
      public_url_error: null,
      all: [
        {
          kind: 'home',
          path: '/api/mcp/oauth/callback',
          uri: 'http://localhost:18889/api/mcp/oauth/callback',
          required_now: true,
          recommended_register_now: true,
        },
        {
          kind: 'personal',
          path: '/api/me/google/callback',
          uri: 'http://localhost:18889/api/me/google/callback',
          required_now: false,
          recommended_register_now: true,
        },
        {
          kind: 'signin',
          path: '/api/login/google/callback',
          uri: 'http://localhost:18889/api/login/google/callback',
          required_now: false,
          recommended_register_now: true,
        },
      ],
      required: ['http://localhost:18889/api/mcp/oauth/callback'],
      recommended: [
        'http://localhost:18889/api/me/google/callback',
        'http://localhost:18889/api/login/google/callback',
      ],
    },
    step_urls: {
      project_create: 'https://console.cloud.google.com/projectcreate?hl=en',
      enable_apis: 'https://console.cloud.google.com/apis/enableflow?hl=en',
      branding: 'https://console.cloud.google.com/auth/branding?hl=en',
      audience: 'https://console.cloud.google.com/auth/audience?hl=en',
      scopes: 'https://console.cloud.google.com/auth/scopes?hl=en',
      clients: 'https://console.cloud.google.com/auth/clients?hl=en',
      client_create: 'https://console.cloud.google.com/auth/clients/create?hl=en',
      enabled_api_ids: [...CORE_WORKSPACE_API_IDS],
      required_scopes: [],
    },
    recovery: {
      two_strike_handoff_recommended: false,
      handoff_target_mode: null,
      active_blockers: [],
    },
    ...overrides,
  };
}

describe('WP1 authoritative contract alignment (M-1 through M-8)', () => {
  beforeEach(() => {
    vi.restoreAllMocks();
  });

  it('sends WP1-exact RPC request shapes for importClientJson (json_content), update, and reset (M-1, M-4, M-6)', async () => {
    const callSpy = vi.spyOn(client, 'call').mockResolvedValue({});

    await googleOnboardingApi.importClientJson('{"web":{}}', { allowInstalled: true });
    expect(callSpy).toHaveBeenCalledWith('google.client.import_json', {
      json_content: '{"web":{}}',
      allow_installed: true,
    });

    await googleOnboardingApi.update({
      step: 'project',
      target_email: 'owner@gmail.com',
      account_type: toWp1AccountType('personal_gmail'),
      project_id_input: 'duduclaw-app-482913',
      publish_mode: 'testing',
      awaiting_human_action: 'google_login',
    });
    expect(callSpy).toHaveBeenCalledWith('google.onboarding.update', {
      step: 'project',
      target_email: 'owner@gmail.com',
      account_type: 'personal',
      project_id_input: 'duduclaw-app-482913',
      publish_mode: 'testing',
      awaiting_human_action: 'google_login',
    });

    await googleOnboardingApi.reset();
    expect(callSpy).toHaveBeenCalledWith('google.onboarding.reset', {
      preserve_client: true,
    });
  });

  it('evaluates connection_status.revoke_uncertain_locked fail-closed (M-2)', () => {
    const unlocked = makeWp1InspectFixture();
    expect(isRevocationLocked(unlocked)).toBe(false);

    const lockedExplicit = makeWp1InspectFixture({
      connection_status: { ...unlocked.connection_status, revoke_uncertain_locked: true },
    });
    expect(isRevocationLocked(lockedExplicit)).toBe(true);
    expect(deriveConnectionStageFromInspect(lockedExplicit).status).toBe('revocation_locked');
    expect(deriveConnectionStageFromInspect(lockedExplicit).connected).toBe(false);

    const lockedByPath = makeWp1InspectFixture({
      preflight: { ...unlocked.preflight, recommended_path: 'resolve_revoke_lock' },
    });
    expect(isRevocationLocked(lockedByPath)).toBe(true);

    // Fail-closed: missing or malformed connection_status / revoke_uncertain_locked MUST lock.
    expect(isRevocationLocked(null)).toBe(true);
    expect(isRevocationLocked({} as GoogleOnboardingInspectResponse)).toBe(true);
    const missingField = makeWp1InspectFixture();
    delete (missingField.connection_status as unknown as Record<string, unknown>).revoke_uncertain_locked;
    expect(isRevocationLocked(missingField)).toBe(true);
  });

  it('hydrates existingApp, homeRedirectUri, and installed-JSON policy from WP1 inspect (M-3, M-7)', () => {
    const personalLoopback = makeWp1InspectFixture();
    expect(extractHomeRedirectUri(personalLoopback)).toBe(
      'http://localhost:18889/api/mcp/oauth/callback',
    );
    expect(isInstalledJsonAllowedForInspect(personalLoopback)).toBe(true);
    expect(deriveExistingAppFromInspect(personalLoopback)).toEqual({
      available: true,
      client_id: '1234567890-abcdef.apps.googleusercontent.com',
      has_secret: true,
      secret_masked: '••••9999',
      redirect_uris_complete: true,
      missing_redirect_uris: [],
    });

    // Enterprise or public_url disallows installed JSON (fail-closed)
    const enterprise = makeWp1InspectFixture({ edition: 'enterprise' });
    expect(isInstalledJsonAllowedForInspect(enterprise)).toBe(false);
    const withPublicUrl = makeWp1InspectFixture({
      redirect_uris: { ...personalLoopback.redirect_uris, using_public_url: true },
    });
    expect(isInstalledJsonAllowedForInspect(withPublicUrl)).toBe(false);
    const withPublicUrlErr = makeWp1InspectFixture({
      redirect_uris: { ...personalLoopback.redirect_uris, public_url_error: 'invalid public_url' },
    });
    expect(extractHomeRedirectUri(withPublicUrlErr)).toBe('');
    expect(isInstalledJsonAllowedForInspect(withPublicUrlErr)).toBe(false);

    // Allow installed JSON ONLY when explicitly enabled for Personal loopback
    const installedRaw = JSON.stringify({
      installed: {
        client_id: '1234567890-desktop.apps.googleusercontent.com',
        project_id: 'duduclaw-prod-482913',
        client_secret: TEST_FIXTURE_TOKEN,
        auth_uri: 'https://accounts.google.com/o/oauth2/auth',
        token_uri: 'https://oauth2.googleapis.com/token',
        redirect_uris: ['http://localhost'],
      },
    });
    const accepted = validateGoogleClientSecretJson(installedRaw, [], { allowInstalled: true });
    expect(accepted.ok).toBe(true);
    if (accepted.ok) {
      expect(accepted.summary.clientType).toBe('installed');
      expect(accepted.summary.secretMasked).toBe('••••9999');
      expect(JSON.stringify(accepted.summary)).not.toContain(TEST_FIXTURE_TOKEN);
    }
  });

  it('normalizes WP1 HumanCheckpoint and AccountType enums cleanly (M-4, M-8)', () => {
    expect(normalizeHumanCheckpoint('google_login')).toBe('google_login');
    expect(normalizeHumanCheckpoint('policy_terms')).toBe('policy_terms');
    expect(normalizeHumanCheckpoint('oauth_consent')).toBe('oauth_consent');
    expect(normalizeHumanCheckpoint('unknown_checkpoint')).toBeNull();

    expect(toWp1AccountType('personal_gmail')).toBe('personal');
    expect(fromWp1AccountType('personal')).toBe('personal_gmail');
    expect(fromWp1AccountType('workspace_internal')).toBe('workspace_internal');
    expect(fromWp1AccountType('unknown')).toBeNull();
  });
});
