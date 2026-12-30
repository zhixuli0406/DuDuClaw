/**
 * Transport abstraction shared between Local Desktop Gateway (loopback sidecar)
 * and Remote Self-Hosted Enterprise Gateway (HTTPS with optional subpath).
 *
 * Aligned 100% with authoritative WP1 REST endpoints (`google_onboarding/routes.rs`):
 * - `GET  /api/google/onboarding/inspect`
 * - `POST /api/google/onboarding/import-json` (`{ json_content, allow_installed }`)
 * - `POST /api/google/onboarding/update` (`OnboardingUpdatePatch`)
 * - `POST /api/google/onboarding/connect-start` (Enterprise / Home OAuth)
 * - `POST /api/google/onboarding/accounts/connect-start` (Personal multi-account OAuth)
 *
 * Security invariants:
 * - All responses returning client credential metadata are strictly masked
 *   (`clientId`, `secretLast4`, `hasSecret`, `encryptedPrefix: 'enc:v1:'`).
 * - Revocation lock fails closed: missing or non-false
 *   `connection_status.revoke_uncertain_locked` is treated as LOCKED.
 * - Any error body or exception text is scrubbed via `redactSecretText`.
 */

import type {
  BuilderState,
  ConnectActionPayload,
  GatewayConnectionStatus,
  GatewayDeploymentMode,
  GatewayImportResult,
  GatewayOnboardingInspection,
  GoogleAccountType,
  SanitizedProgressUpdate,
  ValidatedGoogleClientPayload,
} from './types';
import { buildRequiredRedirectUris, normalizeGatewayBaseUrl } from './urlBuilder';
import { redactSecretText } from './zeroExposureCapture';

export interface CreateConnectActionOptions {
  readonly loginHint?: string;
  readonly accountPurpose: 'primary' | 'additional';
}

export interface GatewayTransport {
  readonly deploymentMode: GatewayDeploymentMode;
  readonly gatewayBaseUrl: string;

  inspectOnboardingState(): Promise<GatewayOnboardingInspection>;
  importGoogleClientJson(
    payload: ValidatedGoogleClientPayload,
  ): Promise<GatewayImportResult>;
  checkOAuthConnectionStatus(expectedEmail?: string): Promise<GatewayConnectionStatus>;
  createConnectAction(options: CreateConnectActionOptions): Promise<ConnectActionPayload>;
  persistOnboardingProgress?(update: SanitizedProgressUpdate): Promise<void>;
}

export interface HttpRpcGatewayTransportOptions {
  readonly deploymentMode: GatewayDeploymentMode;
  readonly gatewayBaseUrl: string;
  readonly bearerToken?: string;
  /** Base REST prefix for WP1 Google onboarding routes (defaults to `/api/google/onboarding`). */
  readonly baseApiPath?: string;
  readonly fetchImpl?: typeof fetch;
}

interface Wp1ErrorEnvelope {
  readonly ok?: false;
  readonly error?: {
    readonly code?: string;
    readonly message?: string;
  };
}

interface Wp1PersonalAccountSummary {
  readonly account_id: string;
  readonly email: string | null;
  readonly status: 'connected' | 'needs_reconnect';
}

interface Wp1OnboardingInspectWire {
  readonly edition: 'personal' | 'enterprise';
  readonly preflight: {
    readonly existing_app_usable: boolean;
    readonly existing_app_client_id: string | null;
    readonly existing_app_secret_masked: string | null;
    readonly existing_app_redirect_uris_complete: boolean;
    readonly missing_required_redirect_uris: readonly string[];
    readonly missing_recommended_redirect_uris: readonly string[];
    readonly recommended_path: string;
  };
  readonly client_status: {
    readonly configured: boolean;
    readonly has_secret: boolean;
    readonly client_id: string | null;
    readonly client_secret_masked: string | null;
  };
  readonly connection_status: {
    readonly connected: boolean;
    readonly home_needs_reconnect: boolean;
    readonly connected_accounts: readonly Wp1PersonalAccountSummary[];
    readonly revoke_uncertain_locked: boolean;
  };
  readonly redirect_uris: {
    readonly base_url: string | null;
    readonly public_url_error: string | null;
    readonly all: ReadonlyArray<{ readonly kind: string; readonly uri: string }>;
  };
}

interface Wp1ImportJsonWire {
  readonly client_imported: boolean;
  readonly client_id: string;
  readonly client_secret_masked: string;
  readonly registered_redirect_uris: readonly string[];
  readonly connected: boolean;
  readonly connected_accounts: readonly Wp1PersonalAccountSummary[];
}

interface Wp1ConnectStartWire {
  readonly authorization_url: string;
  readonly redirect_uri?: string;
}

function extractSecretLast4(masked: string | null | undefined): string {
  if (!masked) return '****';
  const cleaned = masked.replace(/[^a-zA-Z0-9_-]/g, '');
  return cleaned.length >= 4 ? cleaned.slice(-4) : '****';
}

function isWp1RevokeLocked(inspected: Wp1OnboardingInspectWire | null | undefined): boolean {
  if (!inspected || typeof inspected !== 'object') return true;
  if (inspected.preflight?.recommended_path === 'resolve_revoke_lock') return true;
  const status = inspected.connection_status;
  if (!status || typeof status !== 'object') return true;
  // Fail closed: anything other than explicit boolean `false` denies.
  return status.revoke_uncertain_locked !== false;
}

function mapBuilderStateToWp1Step(state: BuilderState): string {
  switch (state) {
    case 'preflight_reuse_check':
    case 'launch_headed_browser':
    case 'await_google_signin':
      return 'account';
    case 'select_or_create_project':
    case 'lock_dynamic_project_id':
      return 'project';
    case 'enable_required_apis':
      return 'apis';
    case 'configure_oauth_consent':
      return 'branding';
    case 'create_oauth_client_en':
    case 'zero_exposure_download_capture':
    case 'upload_to_gateway_masked':
      return 'client';
    case 'await_oauth_authorization':
    case 'degraded_to_step_cards':
    case 'cancelled':
    case 'failed':
      return 'connect';
    case 'completed':
      return 'done';
  }
}

function mapAccountTypeToWp1(accountType: GoogleAccountType | undefined): string | undefined {
  switch (accountType) {
    case 'personal_gmail':
      return 'personal';
    case 'google_workspace':
      return 'workspace_internal';
    case 'unknown':
      return 'unknown';
    default:
      return undefined;
  }
}

/**
 * Standard HTTP/JSON REST transport aligned with WP1's
 * `/api/google/onboarding/*` endpoints, usable by both Tauri Desktop connected
 * to a local sidecar (`http://127.0.0.1:18889`) and Enterprise Desktop
 * connected to a remote self-hosted gateway (`https://corp.example.com/duduclaw`).
 */
export class HttpRpcGatewayTransport implements GatewayTransport {
  readonly deploymentMode: GatewayDeploymentMode;
  readonly gatewayBaseUrl: string;
  private readonly apiRoot: string;
  private readonly bearerToken?: string;
  private readonly fetchImpl: typeof fetch;
  private observedEdition?: 'personal' | 'enterprise';

  constructor(options: HttpRpcGatewayTransportOptions) {
    this.deploymentMode = options.deploymentMode;
    this.gatewayBaseUrl = normalizeGatewayBaseUrl(options.gatewayBaseUrl);
    const baseApiPath = (options.baseApiPath ?? '/api/google/onboarding').replace(/\/+$/, '');
    if (!baseApiPath.startsWith('/') || baseApiPath.startsWith('//')) {
      throw new Error('Gateway baseApiPath must be a single-leading-slash relative path.');
    }
    this.apiRoot = `${this.gatewayBaseUrl}${baseApiPath}`;
    this.bearerToken = options.bearerToken;
    this.fetchImpl = options.fetchImpl ?? fetch;
  }

  private async requestJson<T>(
    method: 'GET' | 'POST',
    subpath: string,
    body?: Record<string, unknown>,
    knownSecrets?: readonly string[],
  ): Promise<T> {
    const url = `${this.apiRoot}${subpath}`;
    const headers: Record<string, string> = {};
    if (method === 'POST') {
      headers['Content-Type'] = 'application/json';
    }
    if (this.bearerToken) {
      headers.Authorization = `Bearer ${this.bearerToken}`;
    }

    let response: Response;
    try {
      response = await this.fetchImpl(url, {
        method,
        headers,
        ...(method === 'POST' ? { body: JSON.stringify(body ?? {}) } : {}),
        cache: 'no-store',
        referrerPolicy: 'no-referrer',
      });
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      throw new Error(
        `Gateway REST ${method} "${subpath}" network failure: ${redactSecretText(msg, knownSecrets)}`,
      );
    }

    let parsed: unknown;
    try {
      parsed = await response.json();
    } catch {
      if (!response.ok) {
        throw new Error(
          `Gateway REST ${method} "${subpath}" rejected with HTTP ${response.status}.`,
        );
      }
      throw new Error(`Gateway REST ${method} "${subpath}" returned invalid JSON.`);
    }

    const maybeError = parsed as Wp1ErrorEnvelope;
    if (!response.ok || maybeError?.ok === false || maybeError?.error) {
      const safeMessage = redactSecretText(
        maybeError?.error?.message
          ?? `Gateway REST ${method} "${subpath}" failed with HTTP ${response.status}.`,
        knownSecrets,
      );
      throw new Error(safeMessage);
    }

    return parsed as T;
  }

  async inspectOnboardingState(): Promise<GatewayOnboardingInspection> {
    const inspected = await this.requestJson<Wp1OnboardingInspectWire>('GET', '/inspect');
    if (inspected.edition === 'enterprise' || inspected.edition === 'personal') {
      this.observedEdition = inspected.edition;
    }
    const resolvedBase =
      inspected.redirect_uris?.base_url && !inspected.redirect_uris.public_url_error
        ? normalizeGatewayBaseUrl(inspected.redirect_uris.base_url)
        : this.gatewayBaseUrl;
    const canonicalRedirects = buildRequiredRedirectUris(resolvedBase);
    const missingSet = new Set([
      ...(inspected.preflight?.missing_required_redirect_uris ?? []),
      ...(inspected.preflight?.missing_recommended_redirect_uris ?? []),
    ]);
    const presentRedirects = canonicalRedirects.filter((uri) => !missingSet.has(uri));

    const connectedAccounts = (inspected.connection_status?.connected_accounts ?? [])
      .filter((acc) => acc.status === 'connected')
      .map((acc) => acc.email || acc.account_id)
      .filter((id): id is string => Boolean(id));

    return {
      deploymentMode:
        inspected.edition === 'enterprise' ? 'remote_enterprise' : this.deploymentMode,
      gatewayBaseUrl: resolvedBase,
      uncertainRevokeLockActive: isWp1RevokeLocked(inspected),
      existingApp: {
        usable: Boolean(inspected.preflight?.existing_app_usable),
        clientId:
          inspected.client_status?.client_id
          ?? inspected.preflight?.existing_app_client_id
          ?? undefined,
        secretLast4: extractSecretLast4(
          inspected.client_status?.client_secret_masked
            ?? inspected.preflight?.existing_app_secret_masked,
        ),
        hasSecret: Boolean(inspected.client_status?.has_secret),
        redirectUris: inspected.preflight?.existing_app_redirect_uris_complete
          ? [...canonicalRedirects]
          : presentRedirects,
        connectedAccounts,
      },
    };
  }

  async importGoogleClientJson(
    payload: ValidatedGoogleClientPayload,
  ): Promise<GatewayImportResult> {
    const knownSecrets = [payload.clientSecret];
    const canonicalJson = JSON.stringify({
      [payload.clientType]: {
        client_id: payload.clientId,
        project_id: payload.projectId,
        auth_uri: payload.authUri,
        token_uri: payload.tokenUri,
        client_secret: payload.clientSecret,
        redirect_uris: [...payload.redirectUris],
      },
    });

    const imported = await this.requestJson<Wp1ImportJsonWire>(
      'POST',
      '/import-json',
      {
        json_content: canonicalJson,
        allow_installed: payload.clientType === 'installed',
      },
      knownSecrets,
    );

    const connectedAccounts = (imported.connected_accounts ?? [])
      .filter((acc) => acc.status === 'connected')
      .map((acc) => acc.email || acc.account_id)
      .filter((id): id is string => Boolean(id));
    const isConnected = Boolean(imported.connected && connectedAccounts.length > 0);

    return {
      clientImported: Boolean(imported.client_imported),
      metadata: {
        clientId: imported.client_id,
        secretLast4: extractSecretLast4(imported.client_secret_masked),
        hasSecret: true,
        encryptedPrefix: 'enc:v1:',
        redirectUris:
          imported.registered_redirect_uris?.length > 0
            ? [...imported.registered_redirect_uris]
            : [...payload.redirectUris],
      },
      connectedAccounts,
      oauthStatus: isConnected ? 'connected' : 'credentials_stored_awaiting_oauth',
    };
  }

  async checkOAuthConnectionStatus(expectedEmail?: string): Promise<GatewayConnectionStatus> {
    const inspected = await this.requestJson<Wp1OnboardingInspectWire>('GET', '/inspect');
    if (inspected.edition === 'enterprise' || inspected.edition === 'personal') {
      this.observedEdition = inspected.edition;
    }
    const locked = isWp1RevokeLocked(inspected);
    const connectedAccounts = (inspected.connection_status?.connected_accounts ?? [])
      .filter((acc) => acc.status === 'connected')
      .map((acc) => acc.email || acc.account_id)
      .filter((id): id is string => Boolean(id));
    const connected = Boolean(
      !locked
      && inspected.connection_status?.connected
      && !inspected.connection_status?.home_needs_reconnect
      && (!expectedEmail || connectedAccounts.length === 0 || connectedAccounts.includes(expectedEmail)),
    );
    const clientImported = Boolean(
      inspected.client_status?.configured && inspected.client_status?.has_secret,
    );
    return {
      clientImported,
      connected,
      connectedAccounts,
      oauthStatus: connected
        ? 'connected'
        : clientImported
          ? 'credentials_stored_awaiting_oauth'
          : 'unconfigured',
    };
  }

  async createConnectAction(
    options: CreateConnectActionOptions,
  ): Promise<ConnectActionPayload> {
    const [homeRedirectUri] = buildRequiredRedirectUris(this.gatewayBaseUrl);
    const useEnterpriseHomeRoute =
      this.observedEdition === 'enterprise'
      || (this.observedEdition === undefined && this.deploymentMode === 'remote_enterprise');
    const started = useEnterpriseHomeRoute
      ? await this.requestJson<Wp1ConnectStartWire>('POST', '/connect-start', {
          acknowledge_google_data: true,
          ...(options.loginHint ? { login_hint: options.loginHint } : {}),
        })
      : await this.requestJson<Wp1ConnectStartWire>('POST', '/accounts/connect-start', {
          acknowledge_google_data: true,
          ...(options.loginHint ? { login_hint: options.loginHint } : {}),
          make_default: options.accountPurpose === 'primary',
        });
    return {
      actionType: 'open_system_browser_oauth',
      authorizationUrl: started.authorization_url,
      loginHint: options.loginHint,
      requiredRedirectUri: started.redirect_uri || homeRedirectUri,
      accountPurpose: options.accountPurpose,
    };
  }

  async persistOnboardingProgress(update: SanitizedProgressUpdate): Promise<void> {
    const accountType = mapAccountTypeToWp1(update.accountType);
    await this.requestJson<Wp1OnboardingInspectWire>('POST', '/update', {
      mode: 'assist',
      step: mapBuilderStateToWp1Step(update.state),
      reuse_existing_app: update.reusedExistingApp,
      ...(update.lockedProjectId ? { project_id_input: update.lockedProjectId } : {}),
      ...(update.accountEmail ? { target_email: update.accountEmail } : {}),
      ...(accountType ? { account_type: accountType } : {}),
    });
  }
}
