/**
 * Pure domain logic, GCP deep-link builders, `client_secret_*.json` pre-flight
 * validation, and WP1 Gateway RPC contract adapters for the v1.90.0 (RM-247)
 * Google setup & onboarding flow.
 *
 * Security invariants:
 * - Zero-Exposure: plaintext `client_secret` values are never logged, persisted
 *   to browser storage, or echoed into UI state/error messages.
 * - Fail-Closed: redirect URIs are never guessed when the gateway cannot report
 *   the active home callback URI; untrusted OAuth endpoints or non-Google client
 *   IDs are rejected before submission.
 */

import { client } from '@/lib/ws-client';

export type OnboardingTrack = 'assist' | 'side_by_side' | 'external';
export type OnboardingEntryMode = 'desktop_auto' | 'external_stepper' | 'reuse_existing';
export type OnboardingStepId =
  | 'account'
  | 'project'
  | 'apis'
  | 'branding'
  | 'links'
  | 'publish'
  | 'client'
  | 'connect';
export type AccountKind = 'personal_gmail' | 'workspace_internal' | 'workspace_external';

/** Non-secret persisted progress metadata (matches WP1 `<home>/google-onboarding-state.json`). */
export interface GoogleOnboardingState {
  step: OnboardingStepId;
  mode: OnboardingTrack;
  account_email: string;
  account_kind: AccountKind;
  provisional_project_id: string;
  locked_project_id: string;
  testing_mode: boolean;
  consecutive_failures: number;
  updated_at?: string;
}

export interface GoogleExistingAppInfo {
  available: boolean;
  client_id: string;
  has_secret: boolean;
  secret_masked: string;
  redirect_uris_complete?: boolean;
  missing_redirect_uris?: string[];
}

export interface GoogleConnectionStageInfo {
  connected: boolean;
  account_email: string | null;
  status: 'disconnected' | 'connected' | 'needs_reconnect' | 'revocation_locked';
  testing_warning?: boolean;
  error_code?: 'access_denied' | 'admin_policy_enforced' | 'invalid_scope' | 'other' | null;
  connected_accounts?: Array<{ email: string; sub?: string; is_default?: boolean }>;
}

export interface GoogleRedirectUris {
  home: string;
  personal: string;
  signin: string;
  all: readonly [string, string, string];
}

/** WP1 `google.onboarding.inspect` response contract. */
export interface GoogleOnboardingInspectResponse {
  existing_app: GoogleExistingAppInfo;
  connection: GoogleConnectionStageInfo;
  redirect_uris: {
    home: string;
    personal: string;
    signin: string;
  };
  edition: 'personal' | 'enterprise';
  revocation_locked: boolean;
  saved_state: GoogleOnboardingState | null;
}

/** WP1 `google.client.import_json` response contract. */
export interface GoogleClientJsonImportResponse {
  client_imported: boolean;
  client_id: string;
  secret_masked: string;
  connected_accounts: Array<{ email: string }>;
  missing_redirect_uris: string[];
  next_step: 'connect';
}

export const GCP_CONSOLE_ORIGIN = 'https://console.cloud.google.com';
export const GOOGLE_ACCOUNTS_ORIGIN = 'https://accounts.google.com';
export const MAX_CLIENT_JSON_BYTES = 64 * 1024;

export const CORE_WORKSPACE_API_IDS = [
  'gmail.googleapis.com',
  'calendar-json.googleapis.com',
  'sheets.googleapis.com',
  'drive.googleapis.com',
  'docs.googleapis.com',
  'slides.googleapis.com',
  'forms.googleapis.com',
  'tasks.googleapis.com',
] as const;

const GCP_PROJECT_ID_REGEX = /^[a-z][a-z0-9-]{4,28}[a-z0-9]$/;
const ALLOWED_AUTH_URIS = new Set([
  'https://accounts.google.com/o/oauth2/auth',
  'https://accounts.google.com/o/oauth2/v2/auth',
]);
const ALLOWED_TOKEN_URI = 'https://oauth2.googleapis.com/token';
const CLIENT_ID_SUFFIX = '.apps.googleusercontent.com';
const CONTROL_CHAR_REGEX = /[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/;
const WHITESPACE_OR_CONTROL_REGEX = /[\s\x00-\x1f\x7f]/;

/** Validate a Google Cloud Project ID against GCP naming rules (6-30 lowercase alphanumeric/hyphen). */
export function validateGcpProjectId(value: string): boolean {
  return GCP_PROJECT_ID_REGEX.test(value.trim());
}

/**
 * Extract and validate a GCP Project ID from either a bare ID string or a
 * pasted Google Cloud Console URL containing `?project=<id>`.
 */
export function extractGcpProjectId(input: string): string | null {
  const trimmed = input.trim();
  if (!trimmed) return null;
  if (validateGcpProjectId(trimmed)) {
    return trimmed;
  }
  try {
    const parsed = new URL(trimmed);
    if (
      parsed.protocol === 'https:'
      && parsed.hostname === 'console.cloud.google.com'
      && !parsed.username
      && !parsed.password
    ) {
      const candidate = parsed.searchParams.get('project')?.trim() ?? '';
      return validateGcpProjectId(candidate) ? candidate : null;
    }
  } catch {
    /* Not a URL; fall through to null. */
  }
  return null;
}

/** Classify an email address to pick the safest default Google Auth Platform audience flow. */
export function inferAccountKind(email: string): AccountKind {
  const normalized = email.trim().toLowerCase();
  const atIndex = normalized.lastIndexOf('@');
  if (atIndex <= 0) return 'personal_gmail';
  const domain = normalized.slice(atIndex + 1);
  if (domain === 'gmail.com' || domain === 'googlemail.com') {
    return 'personal_gmail';
  }
  return 'workspace_internal';
}

export interface GcpStepUrlOptions {
  lockedProjectId?: string;
  authUser?: string;
  includeChatApi?: boolean;
  includeMeetApi?: boolean;
}

export interface GcpStepUrls {
  projectCreate: string;
  enableApis: string;
  branding: string;
  audience: string;
  scopes: string;
  createClient: string;
  clientsList: string;
}

function buildConsoleUrl(path: string, params: Record<string, string | undefined>): string {
  const url = new URL(path, GCP_CONSOLE_ORIGIN);
  for (const [key, value] of Object.entries(params)) {
    if (value) {
      url.searchParams.set(key, value);
    }
  }
  // Always enforce English labels (`hl=en`) for deterministic GCP navigation and Zero-Exposure download flow.
  url.searchParams.set('hl', 'en');
  return url.href;
}

/**
 * Generate parameterized Google Cloud Console deep links anchored strictly to
 * `https://console.cloud.google.com`, always enforcing `hl=en` and attaching
 * `project` / `authuser` whenever available.
 */
export function buildGcpStepUrls(options: GcpStepUrlOptions = {}): GcpStepUrls {
  const project = options.lockedProjectId && validateGcpProjectId(options.lockedProjectId)
    ? options.lockedProjectId.trim()
    : undefined;
  const rawAuthUser = options.authUser?.trim();
  const authuser = rawAuthUser && !WHITESPACE_OR_CONTROL_REGEX.test(rawAuthUser)
    ? rawAuthUser
    : undefined;

  const apis: string[] = [...CORE_WORKSPACE_API_IDS];
  if (options.includeChatApi) apis.push('chat.googleapis.com');
  if (options.includeMeetApi) apis.push('meet.googleapis.com');

  return {
    projectCreate: buildConsoleUrl('/projectcreate', { authuser }),
    enableApis: buildConsoleUrl('/apis/enableflow', {
      apiid: apis.join(','),
      project,
      authuser,
    }),
    branding: buildConsoleUrl('/auth/branding', { project, authuser }),
    audience: buildConsoleUrl('/auth/audience', { project, authuser }),
    scopes: buildConsoleUrl('/auth/scopes', { project, authuser }),
    createClient: buildConsoleUrl('/auth/clients/create', { project, authuser }),
    clientsList: buildConsoleUrl('/auth/clients', { project, authuser }),
  };
}

const HOME_CALLBACK_SUFFIX = '/api/mcp/oauth/callback';

/**
 * Derive all three canonical DuDuClaw Google OAuth Redirect URIs from the
 * gateway's live Home callback URI while preserving reverse-proxy subpaths.
 * Returns `null` when the gateway URI is missing or malformed (fail-closed).
 */
export function deriveAllRedirectUris(homeRedirectUri: string): GoogleRedirectUris | null {
  const trimmed = homeRedirectUri.trim();
  if (!trimmed) return null;
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return null;
  }
  if (
    (parsed.protocol !== 'http:' && parsed.protocol !== 'https:')
    || parsed.username
    || parsed.password
    || parsed.search
    || parsed.hash
  ) {
    return null;
  }
  if (!parsed.pathname.endsWith(HOME_CALLBACK_SUFFIX)) {
    return null;
  }
  const basePath = parsed.pathname.slice(0, -HOME_CALLBACK_SUFFIX.length);
  const home = `${parsed.origin}${basePath}/api/mcp/oauth/callback`;
  const personal = `${parsed.origin}${basePath}/api/me/google/callback`;
  const signin = `${parsed.origin}${basePath}/api/login/google/callback`;
  return {
    home,
    personal,
    signin,
    all: [home, personal, signin],
  };
}

/** Mask a secret down to at most its last 4 characters, never revealing short secrets in full. */
export function maskSecretTail(secret: string): string {
  const trimmed = secret.trim();
  if (trimmed.length <= 6) return '••••';
  return `••••${trimmed.slice(-4)}`;
}

export type ClientJsonValidationErrorCode =
  | 'empty_input'
  | 'file_too_large'
  | 'control_characters'
  | 'invalid_json'
  | 'service_account_json'
  | 'unsupported_structure'
  | 'installed_not_supported_for_web'
  | 'invalid_client_id'
  | 'missing_client_secret'
  | 'untrusted_endpoint';

/** Safe, non-secret metadata extracted from a validated `client_secret_*.json` file. */
export interface ClientJsonSafeSummary {
  clientType: 'web';
  clientId: string;
  projectId: string | null;
  secretMasked: string;
  redirectUris: string[];
  missingRedirectUris: string[];
}

export type ClientJsonValidationResult =
  | {
      ok: true;
      summary: ClientJsonSafeSummary;
      /**
       * Ephemeral submission payload passed directly to the gateway RPC and
       * immediately discarded. Never render, log, or persist this object.
       */
      submitPayload: {
        rawJson: string;
        clientId: string;
        clientSecret: string;
      };
    }
  | {
      ok: false;
      code: ClientJsonValidationErrorCode;
      clientType?: 'installed' | 'service_account';
      clientId?: string;
    };

/**
 * Client-side pre-flight validation for Google OAuth `client_secret_*.json`.
 * Mirrors WP1 server-side fail-closed rules without ever echoing or logging
 * the plaintext `client_secret`.
 */
export function validateGoogleClientSecretJson(
  rawText: string,
  expectedRedirectUris: readonly string[] = [],
): ClientJsonValidationResult {
  if (!rawText || !rawText.trim()) {
    return { ok: false, code: 'empty_input' };
  }
  const byteLength = new TextEncoder().encode(rawText).byteLength;
  if (byteLength > MAX_CLIENT_JSON_BYTES) {
    return { ok: false, code: 'file_too_large' };
  }
  if (CONTROL_CHAR_REGEX.test(rawText)) {
    return { ok: false, code: 'control_characters' };
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(rawText);
  } catch {
    return { ok: false, code: 'invalid_json' };
  }

  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
    return { ok: false, code: 'unsupported_structure' };
  }

  const root = parsed as Record<string, unknown>;
  if (root.type === 'service_account') {
    return { ok: false, code: 'service_account_json', clientType: 'service_account' };
  }

  const topKeys = Object.keys(root);
  if (topKeys.length !== 1 || (topKeys[0] !== 'web' && topKeys[0] !== 'installed')) {
    return { ok: false, code: 'unsupported_structure' };
  }

  const kind = topKeys[0];
  const section = root[kind];
  if (!section || typeof section !== 'object' || Array.isArray(section)) {
    return { ok: false, code: 'unsupported_structure' };
  }
  const fields = section as Record<string, unknown>;

  const clientId = typeof fields.client_id === 'string' ? fields.client_id.trim() : '';
  if (
    !clientId
    || WHITESPACE_OR_CONTROL_REGEX.test(clientId)
    || !clientId.endsWith(CLIENT_ID_SUFFIX)
    || clientId.length <= CLIENT_ID_SUFFIX.length
  ) {
    return { ok: false, code: 'invalid_client_id' };
  }

  if (kind === 'installed') {
    return {
      ok: false,
      code: 'installed_not_supported_for_web',
      clientType: 'installed',
      clientId,
    };
  }

  const clientSecret = typeof fields.client_secret === 'string' ? fields.client_secret.trim() : '';
  if (!clientSecret || WHITESPACE_OR_CONTROL_REGEX.test(clientSecret)) {
    return { ok: false, code: 'missing_client_secret' };
  }

  const authUri = typeof fields.auth_uri === 'string' ? fields.auth_uri.trim() : '';
  const tokenUri = typeof fields.token_uri === 'string' ? fields.token_uri.trim() : '';
  if (!ALLOWED_AUTH_URIS.has(authUri) || tokenUri !== ALLOWED_TOKEN_URI) {
    return { ok: false, code: 'untrusted_endpoint' };
  }

  const rawProjectId = typeof fields.project_id === 'string' ? fields.project_id.trim() : '';
  const projectId = rawProjectId && validateGcpProjectId(rawProjectId) ? rawProjectId : null;

  const redirectUris = Array.isArray(fields.redirect_uris)
    ? fields.redirect_uris
        .filter((item): item is string => typeof item === 'string')
        .map((item) => item.trim())
        .filter(Boolean)
    : [];

  const redirectSet = new Set(redirectUris);
  const missingRedirectUris = expectedRedirectUris.filter((uri) => uri && !redirectSet.has(uri));

  return {
    ok: true,
    summary: {
      clientType: 'web',
      clientId,
      projectId,
      secretMasked: maskSecretTail(clientSecret),
      redirectUris,
      missingRedirectUris,
    },
    submitPayload: {
      rawJson: rawText,
      clientId,
      clientSecret,
    },
  };
}

export type RecoveryKind =
  | 'revocation_locked'
  | 'credentials_stored_not_connected'
  | 'testing_expired'
  | 'access_denied'
  | 'admin_policy_enforced'
  | 'missing_redirect_uris';

export interface RecoveryActionCard {
  kind: RecoveryKind;
  severity: 'info' | 'warning' | 'error';
  deepLinkUrl?: string;
}

/** Determine blame-free recovery cards from live two-stage connection & app state. */
export function deriveRecoveryCards(params: {
  revocationLocked?: boolean;
  appAvailable: boolean;
  accountConnected: boolean;
  needsReconnect?: boolean;
  testingWarning?: boolean;
  errorCode?: 'access_denied' | 'admin_policy_enforced' | 'invalid_scope' | 'other' | null;
  missingRedirectUris?: readonly string[];
  stepUrls: GcpStepUrls;
}): RecoveryActionCard[] {
  const cards: RecoveryActionCard[] = [];
  if (params.revocationLocked) {
    cards.push({ kind: 'revocation_locked', severity: 'error' });
    return cards;
  }
  if (params.missingRedirectUris && params.missingRedirectUris.length > 0) {
    cards.push({
      kind: 'missing_redirect_uris',
      severity: 'warning',
      deepLinkUrl: params.stepUrls.clientsList,
    });
  }
  if (params.errorCode === 'access_denied') {
    cards.push({
      kind: 'access_denied',
      severity: 'warning',
      deepLinkUrl: params.stepUrls.audience,
    });
  } else if (params.errorCode === 'admin_policy_enforced') {
    cards.push({
      kind: 'admin_policy_enforced',
      severity: 'error',
    });
  } else if (params.testingWarning || params.needsReconnect) {
    cards.push({
      kind: 'testing_expired',
      severity: 'warning',
      deepLinkUrl: params.stepUrls.audience,
    });
  } else if (params.appAvailable && !params.accountConnected) {
    cards.push({
      kind: 'credentials_stored_not_connected',
      severity: 'info',
    });
  }
  return cards;
}

/**
 * Typed RPC client for WP1 Google onboarding endpoints.
 * Callers treat `method_not_found` / RPC unavailability gracefully so WP2 runs
 * smoothly both against WP1-enabled gateways and older gateways.
 */
export const googleOnboardingApi = {
  inspect: () =>
    client.call('google.onboarding.inspect', {}) as Promise<GoogleOnboardingInspectResponse>,
  update: (state: Partial<GoogleOnboardingState>) =>
    client.call('google.onboarding.update', state) as Promise<{ state: GoogleOnboardingState }>,
  reset: () =>
    client.call('google.onboarding.reset', {}) as Promise<{ reset: boolean }>,
  importClientJson: (rawJson: string) =>
    client.call('google.client.import_json', { client_json: rawJson }) as Promise<GoogleClientJsonImportResponse>,
};
