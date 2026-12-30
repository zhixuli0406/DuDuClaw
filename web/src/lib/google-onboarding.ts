/**
 * Pure domain logic, GCP deep-link builders, `client_secret_*.json` pre-flight
 * validation, and authoritative WP1 Gateway RPC contract adapters for the
 * v1.90.0 (RM-247) Google setup & onboarding flow.
 *
 * Security invariants:
 * - Zero-Exposure: plaintext `client_secret` values are never logged, persisted
 *   to browser storage, or echoed into UI state/error messages.
 * - Fail-Closed: redirect URIs are never guessed when the gateway cannot report
 *   the active home callback URI; untrusted OAuth endpoints or non-Google client
 *   IDs are rejected before submission; missing or malformed revocation-lock
 *   metadata defaults to LOCKED.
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
  | 'connect'
  | 'done';

/** UI-level account classification selector. */
export type AccountKind = 'personal_gmail' | 'workspace_internal' | 'workspace_external';

/** Authoritative WP1 `state::AccountType` wire enum (`#[serde(rename_all = "snake_case")]`). */
export type Wp1AccountType =
  | 'unknown'
  | 'personal'
  | 'workspace_internal'
  | 'workspace_external';

/** Authoritative WP1 `state::PublishMode` wire enum. */
export type PublishMode = 'undecided' | 'testing' | 'production';

/** Authoritative WP1 `state::HumanCheckpoint` wire enum (M-8). */
export type HumanCheckpoint = 'google_login' | 'policy_terms' | 'oauth_consent';

/** Authoritative WP1 `state::ImportedClientType` wire enum. */
export type ImportedClientType = 'web' | 'installed';

/** Authoritative WP1 `RecommendedPath` wire enum. */
export type RecommendedPath =
  | 'resolve_revoke_lock'
  | 'reuse_connect'
  | 'complete_connect'
  | 'create_new_app';

/** Authoritative WP1 `redirect_uris::CallbackKind` wire enum. */
export type CallbackKind = 'home' | 'personal' | 'signin';

/** Authoritative WP1 `state::OnboardingState` persisted non-secret progress. */
export interface GoogleOnboardingState {
  schema_version: number;
  session_id: string;
  mode: OnboardingTrack;
  step: OnboardingStepId;
  account_type: Wp1AccountType;
  target_email?: string | null;
  provisional_project_id?: string | null;
  locked_project_id?: string | null;
  project_id_locked_at?: string | null;
  reuse_existing_app: boolean;
  include_chat_api: boolean;
  include_meet_api: boolean;
  publish_mode: PublishMode;
  imported_client_type?: ImportedClientType | null;
  imported_redirect_uris?: string[];
  awaiting_human_action?: HumanCheckpoint | null;
  step_failures?: Record<string, number>;
  last_diagnostic_code?: string | null;
  created_at: string;
  updated_at: string;
}

/** Authoritative WP1 `StepFailureInput` (`#[serde(deny_unknown_fields)]`). */
export interface StepFailureInput {
  step: OnboardingStepId;
  diagnostic_code: string;
}

/** Authoritative WP1 `OnboardingUpdatePatch` (`#[serde(deny_unknown_fields)]`, M-4). */
export interface GoogleOnboardingUpdatePatch {
  mode?: OnboardingTrack;
  step?: OnboardingStepId;
  advance?: boolean;
  target_email?: string;
  account_type?: Wp1AccountType;
  provisional_project_id?: string;
  project_id_input?: string;
  clear_project_lock?: boolean;
  reuse_existing_app?: boolean;
  include_chat_api?: boolean;
  include_meet_api?: boolean;
  publish_mode?: PublishMode;
  awaiting_human_action?: HumanCheckpoint;
  clear_human_action?: boolean;
  record_step_failure?: StepFailureInput;
  clear_step_failure?: OnboardingStepId;
}

/** Authoritative WP1 `PreflightSummary`. */
export interface PreflightSummary {
  has_existing_app: boolean;
  existing_app_usable: boolean;
  existing_app_client_id: string | null;
  existing_app_secret_masked: string | null;
  existing_app_redirect_uris_complete: boolean;
  missing_required_redirect_uris: string[];
  missing_recommended_redirect_uris: string[];
  can_reuse_existing_app: boolean;
  recommended_path: RecommendedPath;
}

/** Authoritative WP1 `ClientStatus`. */
export interface ClientStatus {
  configured: boolean;
  has_secret: boolean;
  client_id: string | null;
  client_secret_masked: string | null;
  client_type: ImportedClientType | null;
  redirect_uri: string | null;
}

/** Authoritative WP1 `personal_accounts::PersonalAccountSummary`. */
export interface PersonalAccountSummary {
  account_id: string;
  google_sub: string | null;
  email: string | null;
  hosted_domain: string | null;
  oauth_client_id: string | null;
  status: 'connected' | 'needs_reconnect';
  source: 'multi_account_vault' | 'legacy_home_token';
  is_default: boolean;
  can_refresh: boolean;
  access_token_valid: boolean;
  needs_reconnect: boolean;
  testing_warning: boolean;
  connected_at: string | null;
  scopes: string[];
  bound_agents: string[];
}

/** Authoritative WP1 `ConnectionStatus` (M-2 & M-3). */
export interface ConnectionStatus {
  connected: boolean;
  home_connected: boolean;
  home_needs_reconnect: boolean;
  home_testing_warning: boolean;
  home_error_code: 'access_denied' | 'admin_policy_enforced' | 'invalid_scope' | 'other' | null;
  home_connected_at: string | null;
  integration_enabled: boolean;
  selected_credential_path: string;
  connected_account_count: number;
  connected_accounts: PersonalAccountSummary[];
  enterprise_personal_connection_count: number;
  revoke_uncertain_locked: boolean;
}

/** Authoritative WP1 `redirect_uris::RedirectUriEntry`. */
export interface RedirectUriEntry {
  kind: CallbackKind;
  path: string;
  uri: string;
  required_now: boolean;
  recommended_register_now: boolean;
}

/** Authoritative WP1 `redirect_uris::RedirectUriPlan`. */
export interface RedirectUriPlan {
  edition: 'personal' | 'enterprise';
  base_url: string | null;
  using_public_url: boolean;
  public_url_error: string | null;
  all: RedirectUriEntry[];
  required: string[];
  recommended: string[];
}

/** Authoritative WP1 `state::GcpStepUrls`. */
export interface Wp1GcpStepUrls {
  project_create: string;
  enable_apis: string | null;
  branding: string | null;
  audience: string | null;
  scopes: string | null;
  clients: string | null;
  client_create: string | null;
  enabled_api_ids: string[];
  required_scopes: string[];
}

/** Authoritative WP1 `RecoveryBlocker` & `RecoveryHints`. */
export interface RecoveryBlocker {
  code: string;
  message: string;
  action: string;
}

export interface RecoveryHints {
  two_strike_handoff_recommended: boolean;
  handoff_target_mode: OnboardingTrack | null;
  auto_handoff_triggered_at?: string | null;
  active_blockers: RecoveryBlocker[];
}

/** Authoritative WP1 `google.onboarding.inspect` / `update` / `reset` response (M-3 & M-6). */
export interface GoogleOnboardingInspectResponse {
  edition: 'personal' | 'enterprise';
  resumable: boolean;
  state: GoogleOnboardingState;
  preflight: PreflightSummary;
  client_status: ClientStatus;
  connection_status: ConnectionStatus;
  redirect_uris: RedirectUriPlan;
  step_urls: Wp1GcpStepUrls;
  recovery: RecoveryHints;
}

/** Authoritative WP1 `client_import::ImportWarning`. */
export interface ImportWarning {
  code: string;
  message: string;
}

/** Authoritative WP1 `ImportJsonRequest` (`#[serde(deny_unknown_fields)]`, M-1). */
export interface GoogleClientJsonImportRequest {
  json_content?: string;
  json_base64?: string;
  allow_installed?: boolean;
}

/** Authoritative WP1 `google.client.import_json` response (M-5). */
export interface GoogleClientJsonImportResponse {
  client_imported: boolean;
  client_type: ImportedClientType;
  client_id: string;
  client_secret_masked: string;
  project_id: string | null;
  registered_redirect_uris: string[];
  missing_recommended_uris: string[];
  warnings: ImportWarning[];
  connected: boolean;
  connected_accounts: PersonalAccountSummary[];
  next_step: 'connect' | 'done';
  onboarding: GoogleOnboardingInspectResponse;
}

/** Authoritative WP1 `ResetRequest` (`#[serde(deny_unknown_fields)]`, M-6). */
export interface GoogleOnboardingResetRequest {
  preserve_client?: boolean;
}

/** Authoritative WP1 `google.personal_accounts.connect_start` response. */
export interface PersonalConnectStartResponse {
  authorization_url: string;
  state: string;
  redirect_uri: string;
  expires_in: number;
  reusing_existing_app: boolean;
  client_id: string;
}

/** UI view model for Stage-1 Google OAuth app credentials. */
export interface GoogleExistingAppInfo {
  available: boolean;
  client_id: string;
  has_secret: boolean;
  secret_masked: string;
  redirect_uris_complete?: boolean;
  missing_redirect_uris?: string[];
}

/** UI view model for Stage-2 Google account OAuth connection status. */
export interface GoogleConnectionStageInfo {
  connected: boolean;
  account_email: string | null;
  status: 'disconnected' | 'connected' | 'needs_reconnect' | 'revocation_locked';
  testing_warning?: boolean;
  error_code?: 'access_denied' | 'admin_policy_enforced' | 'invalid_scope' | 'other' | null;
  connected_accounts?: Array<{ email: string | null; account_id?: string; sub?: string | null; is_default?: boolean }>;
}

export interface GoogleRedirectUris {
  home: string;
  personal: string;
  signin: string;
  all: readonly [string, string, string];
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

/** Map UI AccountKind to authoritative WP1 `AccountType`. */
export function toWp1AccountType(kind: AccountKind): Wp1AccountType {
  switch (kind) {
    case 'personal_gmail':
      return 'personal';
    case 'workspace_internal':
      return 'workspace_internal';
    case 'workspace_external':
      return 'workspace_external';
  }
}

/** Map authoritative WP1 `AccountType` to UI AccountKind (`null` when `unknown`). */
export function fromWp1AccountType(accountType: Wp1AccountType | null | undefined): AccountKind | null {
  switch (accountType) {
    case 'personal':
      return 'personal_gmail';
    case 'workspace_internal':
      return 'workspace_internal';
    case 'workspace_external':
      return 'workspace_external';
    default:
      return null;
  }
}

/**
 * Normalize a human checkpoint string to WP1's authoritative `HumanCheckpoint`
 * enum (`google_login` | `policy_terms` | `oauth_consent`). Returns `null` on
 * unrecognized values (fail-closed).
 */
export function normalizeHumanCheckpoint(value: string | null | undefined): HumanCheckpoint | null {
  switch (value) {
    case 'google_login':
    case 'google_signin_passkey':
      return 'google_login';
    case 'policy_terms':
    case 'policy_checkbox':
      return 'policy_terms';
    case 'oauth_consent':
      return 'oauth_consent';
    default:
      return null;
  }
}

/**
 * Fail-closed revocation-lock evaluation against WP1 `OnboardingInspect` (M-2).
 *
 * Returns `true` (LOCKED) whenever:
 * - `connection_status.revoke_uncertain_locked` is NOT explicitly `false`
 *   (including missing `connection_status` or `undefined` field), OR
 * - `preflight.recommended_path === 'resolve_revoke_lock'`.
 */
export function isRevocationLocked(
  inspected: Partial<GoogleOnboardingInspectResponse> | null | undefined,
): boolean {
  if (!inspected || typeof inspected !== 'object') {
    return true;
  }
  if (inspected.preflight?.recommended_path === 'resolve_revoke_lock') {
    return true;
  }
  const status = inspected.connection_status;
  if (!status || typeof status !== 'object') {
    return true;
  }
  return status.revoke_uncertain_locked !== false;
}

/**
 * Extract the authoritative Home OAuth callback URI from WP1's `RedirectUriPlan`.
 * Fails closed (`''`) when `public_url_error` is present or the home entry is missing.
 */
export function extractHomeRedirectUri(inspected: GoogleOnboardingInspectResponse): string {
  if (inspected.redirect_uris.public_url_error) {
    return '';
  }
  const homeEntry = inspected.redirect_uris.all.find((entry) => entry.kind === 'home');
  return homeEntry?.uri?.trim() ?? '';
}

/**
 * Whether WP1 permits importing an `installed` (Desktop) OAuth JSON file (M-7).
 * Strictly limited to Personal edition pure loopback mode with no public_url.
 */
export function isInstalledJsonAllowedForInspect(
  inspected: GoogleOnboardingInspectResponse | null | undefined,
): boolean {
  if (!inspected) return false;
  return (
    inspected.edition === 'personal'
    && inspected.redirect_uris.using_public_url === false
    && !inspected.redirect_uris.public_url_error
  );
}

/** Derive UI Stage-1 app info from authoritative WP1 `OnboardingInspect` (M-3). */
export function deriveExistingAppFromInspect(
  inspected: GoogleOnboardingInspectResponse,
): GoogleExistingAppInfo {
  const preflight = inspected.preflight;
  const clientStatus = inspected.client_status;
  const clientId = clientStatus.client_id ?? preflight.existing_app_client_id ?? '';
  const secretMasked = clientStatus.client_secret_masked ?? preflight.existing_app_secret_masked ?? '';
  const missing = [
    ...preflight.missing_required_redirect_uris,
    ...preflight.missing_recommended_redirect_uris.filter(
      (uri) => !preflight.missing_required_redirect_uris.includes(uri),
    ),
  ];

  return {
    available: Boolean(preflight.existing_app_usable || (clientStatus.configured && clientStatus.has_secret && clientId)),
    client_id: clientId,
    has_secret: Boolean(clientStatus.has_secret),
    secret_masked: secretMasked,
    redirect_uris_complete: preflight.existing_app_redirect_uris_complete,
    missing_redirect_uris: missing,
  };
}

/** Derive UI Stage-2 connection info from authoritative WP1 `OnboardingInspect` (M-2 & M-3). */
export function deriveConnectionStageFromInspect(
  inspected: GoogleOnboardingInspectResponse,
): GoogleConnectionStageInfo {
  const locked = isRevocationLocked(inspected);
  const cs = inspected.connection_status;
  const primaryAccount =
    cs.connected_accounts.find((acc) => acc.is_default && acc.email)
    ?? cs.connected_accounts.find((acc) => acc.email)
    ?? null;

  const status: GoogleConnectionStageInfo['status'] = locked
    ? 'revocation_locked'
    : cs.home_needs_reconnect
      ? 'needs_reconnect'
      : cs.connected
        ? 'connected'
        : 'disconnected';

  return {
    connected: !locked && Boolean(cs.connected && !cs.home_needs_reconnect),
    account_email: primaryAccount?.email ?? null,
    status,
    testing_warning: cs.home_testing_warning,
    error_code: cs.home_error_code ?? null,
    connected_accounts: cs.connected_accounts.map((acc) => ({
      email: acc.email,
      account_id: acc.account_id,
      sub: acc.google_sub,
      is_default: acc.is_default,
    })),
  };
}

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
  clientType: ImportedClientType;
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

export interface ClientJsonValidationOptions {
  /**
   * Whether to accept Google `installed` (Desktop) JSON in addition to `web`.
   * Fail-closed default is `false`; set `true` ONLY when WP1 explicitly
   * confirms Personal edition pure loopback mode (`!using_public_url`, M-7).
   */
  allowInstalled?: boolean;
}

function isLoopbackInstalledRedirect(uri: string): boolean {
  try {
    const parsed = new URL(uri);
    if (parsed.protocol !== 'http:' || parsed.username || parsed.password || parsed.search || parsed.hash) {
      return false;
    }
    const host = parsed.hostname.toLowerCase();
    return host === 'localhost' || host === '127.0.0.1' || host === '[::1]' || host === '::1';
  } catch {
    return false;
  }
}

/**
 * Client-side pre-flight validation for Google OAuth `client_secret_*.json`.
 * Mirrors WP1 server-side fail-closed rules without ever echoing or logging
 * the plaintext `client_secret`.
 */
export function validateGoogleClientSecretJson(
  rawText: string,
  expectedRedirectUris: readonly string[] = [],
  options: ClientJsonValidationOptions = {},
): ClientJsonValidationResult {
  const allowInstalled = options.allowInstalled === true;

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

  const kind: ImportedClientType = topKeys[0];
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

  if (kind === 'installed' && !allowInstalled) {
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

  let missingRedirectUris: string[];
  if (kind === 'installed') {
    const hasLoopback = redirectUris.length === 0 || redirectUris.some(isLoopbackInstalledRedirect);
    missingRedirectUris = hasLoopback ? [] : [...expectedRedirectUris];
  } else {
    const redirectSet = new Set(redirectUris);
    missingRedirectUris = expectedRedirectUris.filter((uri) => uri && !redirectSet.has(uri));
  }

  return {
    ok: true,
    summary: {
      clientType: kind,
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
 * Typed RPC client aligned 100% with authoritative WP1 Google onboarding
 * endpoints (`crates/duduclaw-gateway/src/handlers/google_onboarding_rpc.rs`).
 *
 * Callers treat `method_not_found` / `unknown_method` gracefully so pre-WP1
 * gateways remain functional via legacy `mcp.oauth.*` endpoints.
 */
export const googleOnboardingApi = {
  inspect: () =>
    client.call('google.onboarding.inspect', {}) as Promise<GoogleOnboardingInspectResponse>,

  update: (patch: GoogleOnboardingUpdatePatch) =>
    client.call('google.onboarding.update', { ...patch }) as Promise<GoogleOnboardingInspectResponse>,

  reset: (options: GoogleOnboardingResetRequest = { preserve_client: true }) =>
    client.call('google.onboarding.reset', {
      preserve_client: options.preserve_client ?? true,
    }) as Promise<GoogleOnboardingInspectResponse>,

  importClientJson: (
    rawJson: string,
    options?: { allowInstalled?: boolean },
  ) =>
    client.call('google.client.import_json', {
      json_content: rawJson,
      ...(options?.allowInstalled !== undefined ? { allow_installed: options.allowInstalled } : {}),
    }) as Promise<GoogleClientJsonImportResponse>,

  personalConnectStart: (params: {
    acknowledge_google_data: boolean;
    login_hint?: string;
    make_default?: boolean;
    bind_agent_id?: string;
  }) =>
    client.call('google.personal_accounts.connect_start', {
      acknowledge_google_data: params.acknowledge_google_data,
      ...(params.login_hint ? { login_hint: params.login_hint } : {}),
      ...(params.make_default !== undefined ? { make_default: params.make_default } : {}),
      ...(params.bind_agent_id ? { bind_agent_id: params.bind_agent_id } : {}),
    }) as Promise<PersonalConnectStartResponse>,
};
