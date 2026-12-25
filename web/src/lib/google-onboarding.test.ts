import { describe, expect, it } from 'vitest';
import {
  buildGcpStepUrls,
  CORE_WORKSPACE_API_IDS,
  deriveAllRedirectUris,
  deriveRecoveryCards,
  extractGcpProjectId,
  inferAccountKind,
  MAX_CLIENT_JSON_BYTES,
  validateGcpProjectId,
  validateGoogleClientSecretJson,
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
