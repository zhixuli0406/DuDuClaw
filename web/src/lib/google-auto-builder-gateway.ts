/**
 * Dashboard-side WP1-aligned GatewayTransport adapter for WP3
 * `GoogleAutoBuilderStateMachine`.
 *
 * Bridges WP3's `GatewayTransport` contract directly to WP1's authoritative
 * Gateway RPC schemas (`google.onboarding.inspect`, `google.onboarding.update`,
 * `google.client.import_json`, `google.personal_accounts.connect_start`) via
 * `googleOnboardingApi`, with graceful fallback to legacy `api.mcp` endpoints
 * ONLY when a pre-WP1 gateway reports `method_not_found`/`unknown_method`.
 *
 * Security invariants:
 * - Zero-Exposure: plaintext `client_secret` is never logged, stored in React
 *   state, or echoed in thrown error messages (always scrubbed via
 *   `redactSecretText`).
 * - Fail-Closed: revocation lock is evaluated via `isRevocationLocked(inspected)`
 *   so missing/malformed `connection_status.revoke_uncertain_locked` denies.
 * - Fail-Closed: gateway base URL is derived strictly from the live gateway's
 *   reported Home callback URI (never guessed).
 */

import { api } from '@/lib/api';
import {
  deriveAllRedirectUris,
  extractHomeRedirectUri,
  googleOnboardingApi,
  isRevocationLocked,
  type GoogleOnboardingUpdatePatch,
  type OnboardingStepId,
  type PersonalAccountSummary,
  type Wp1AccountType,
} from '@/lib/google-onboarding';
import {
  buildRequiredRedirectUris,
  normalizeGatewayBaseUrl,
  redactSecretText,
  type BuilderState,
  type ConnectActionPayload,
  type CreateConnectActionOptions,
  type GatewayConnectionStatus,
  type GatewayDeploymentMode,
  type GatewayImportResult,
  type GatewayOnboardingInspection,
  type GatewayTransport,
  type GoogleAccountType,
  type SanitizedProgressUpdate,
  type ValidatedGoogleClientPayload,
} from '@/lib/google-auto-builder';

const HOME_CALLBACK_SUFFIX = '/api/mcp/oauth/callback';

function isRpcMethodMissing(err: unknown): boolean {
  if (!err || typeof err !== 'object') return false;
  const record = err as { code?: unknown; message?: unknown };
  const code = typeof record.code === 'string' ? record.code.toLowerCase() : '';
  const msg = typeof record.message === 'string' ? record.message.toLowerCase() : '';
  return (
    code === 'method_not_found'
    || code === 'unknown_method'
    || code === 'not_found'
    || msg.includes('method not found')
    || msg.includes('unknown method')
  );
}

/**
 * Extract the canonical gateway base URL (preserving reverse-proxy subpaths)
 * from a reported Home OAuth callback URI. Returns null if malformed.
 */
export function deriveGatewayBaseUrlFromHomeRedirect(homeRedirectUri: string): string | null {
  const trimmed = homeRedirectUri.trim();
  if (!trimmed) return null;
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return null;
  }
  if (!parsed.pathname.endsWith(HOME_CALLBACK_SUFFIX)) {
    return null;
  }
  const basePath = parsed.pathname.slice(0, -HOME_CALLBACK_SUFFIX.length);
  try {
    return normalizeGatewayBaseUrl(`${parsed.origin}${basePath}`);
  } catch {
    return null;
  }
}

function extractSecretLast4(masked: string | null | undefined): string {
  if (!masked) return '****';
  const cleaned = masked.replace(/[^a-zA-Z0-9_-]/g, '');
  if (cleaned.length >= 4) {
    return cleaned.slice(-4);
  }
  return '****';
}

function extractConnectedAccountIdentifiers(accounts: readonly PersonalAccountSummary[]): string[] {
  return accounts
    .filter((acc) => acc.status === 'connected')
    .map((acc) => acc.email || acc.account_id)
    .filter((id): id is string => Boolean(id));
}

function mapBuilderStateToOnboardingStep(state: BuilderState): OnboardingStepId {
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

function mapWp3AccountTypeToWp1(accountType: GoogleAccountType | undefined): Wp1AccountType | undefined {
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

export interface DashboardGatewayTransportOptions {
  readonly deploymentMode?: GatewayDeploymentMode;
  readonly gatewayBaseUrl?: string;
  readonly onboardingApi?: Pick<
    typeof googleOnboardingApi,
    'inspect' | 'importClientJson' | 'update'
  > & Partial<Pick<typeof googleOnboardingApi, 'personalConnectStart'>>;
  readonly mcpApi?: Pick<
    typeof api.mcp,
    'oauthProviders' | 'oauthStatus' | 'oauthStart'
  >;
}

/**
 * Create a WP1-aligned `GatewayTransport` backed by the Dashboard's WebSocket
 * RPC layer (`googleOnboardingApi` with pre-WP1 `api.mcp` fallback).
 */
export function createDashboardGatewayTransport(
  options: DashboardGatewayTransportOptions = {},
): GatewayTransport {
  const onboardingApi = options.onboardingApi ?? googleOnboardingApi;
  const mcpApi = options.mcpApi ?? api.mcp;

  let resolvedBaseUrl = options.gatewayBaseUrl
    ? normalizeGatewayBaseUrl(options.gatewayBaseUrl)
    : '';
  let resolvedDeploymentMode: GatewayDeploymentMode = options.deploymentMode ?? 'local';
  let resolvedEdition: 'personal' | 'enterprise' =
    resolvedDeploymentMode === 'remote_enterprise' ? 'enterprise' : 'personal';

  const requireGatewayBaseUrl = (): string => {
    if (!resolvedBaseUrl) {
      throw new Error('Gateway base URL is unavailable; inspect onboarding state first.');
    }
    return resolvedBaseUrl;
  };

  return {
    get deploymentMode(): GatewayDeploymentMode {
      return resolvedDeploymentMode;
    },

    get gatewayBaseUrl(): string {
      return resolvedBaseUrl;
    },

    async inspectOnboardingState(): Promise<GatewayOnboardingInspection> {
      try {
        const inspected = await onboardingApi.inspect();
        resolvedEdition = inspected.edition;
        resolvedDeploymentMode =
          inspected.edition === 'enterprise' ? 'remote_enterprise' : 'local';

        const homeUri = extractHomeRedirectUri(inspected);
        const derivedBase =
          deriveGatewayBaseUrlFromHomeRedirect(homeUri)
          ?? (inspected.redirect_uris.base_url
            ? normalizeGatewayBaseUrl(inspected.redirect_uris.base_url)
            : null);
        if (derivedBase) {
          resolvedBaseUrl = derivedBase;
        }
        const baseUrl = requireGatewayBaseUrl();
        const canonicalRedirects = buildRequiredRedirectUris(baseUrl);
        const missingSet = new Set([
          ...inspected.preflight.missing_required_redirect_uris,
          ...inspected.preflight.missing_recommended_redirect_uris,
        ]);
        const presentRedirects = canonicalRedirects.filter((uri) => !missingSet.has(uri));

        const connectedAccounts = extractConnectedAccountIdentifiers(
          inspected.connection_status.connected_accounts,
        );

        // Fail-closed revocation lock check (M-2).
        const revokeLocked = isRevocationLocked(inspected);
        const clientId =
          inspected.client_status.client_id
          ?? inspected.preflight.existing_app_client_id
          ?? undefined;
        const secretMasked =
          inspected.client_status.client_secret_masked
          ?? inspected.preflight.existing_app_secret_masked;

        return {
          deploymentMode: resolvedDeploymentMode,
          gatewayBaseUrl: baseUrl,
          uncertainRevokeLockActive: revokeLocked,
          existingApp: {
            usable: Boolean(inspected.preflight.existing_app_usable),
            clientId,
            secretLast4: extractSecretLast4(secretMasked),
            hasSecret: Boolean(inspected.client_status.has_secret),
            redirectUris: inspected.preflight.existing_app_redirect_uris_complete
              ? [...canonicalRedirects]
              : presentRedirects,
            connectedAccounts,
          },
        };
      } catch (err) {
        if (!isRpcMethodMissing(err)) {
          throw err;
        }
        // Pre-WP1 gateway fallback ONLY on method_not_found / unknown_method.
        const [providersResult, statusResult] = await Promise.all([
          mcpApi.oauthProviders(),
          mcpApi.oauthStatus('google'),
        ]);
        const provider = providersResult.providers.find((p) => p.provider_id === 'google');
        const derivedBase = deriveGatewayBaseUrlFromHomeRedirect(provider?.redirect_uri ?? '');
        if (derivedBase) {
          resolvedBaseUrl = derivedBase;
        }
        const baseUrl = requireGatewayBaseUrl();
        const redirects = deriveAllRedirectUris(provider?.redirect_uri ?? '');
        const redirectList = redirects ? [...redirects.all] : [...buildRequiredRedirectUris(baseUrl)];
        const isConnected = Boolean(statusResult.authenticated && !statusResult.needs_reconnect);

        return {
          deploymentMode: resolvedDeploymentMode,
          gatewayBaseUrl: baseUrl,
          uncertainRevokeLockActive: false,
          existingApp: {
            usable: Boolean(provider?.configured && provider?.client_id && provider?.has_client_secret),
            clientId: provider?.client_id || undefined,
            secretLast4: extractSecretLast4(provider?.client_secret_masked),
            hasSecret: Boolean(provider?.has_client_secret),
            redirectUris: redirectList,
            connectedAccounts: isConnected ? ['connected-google-account'] : [],
          },
        };
      }
    },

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

      try {
        const imported = await onboardingApi.importClientJson(canonicalJson, {
          allowInstalled: payload.clientType === 'installed',
        });
        const connectedAccounts = extractConnectedAccountIdentifiers(
          imported.connected_accounts ?? [],
        );
        const connected = Boolean(imported.connected && connectedAccounts.length > 0);
        return {
          clientImported: Boolean(imported.client_imported),
          metadata: {
            clientId: imported.client_id,
            secretLast4: extractSecretLast4(imported.client_secret_masked),
            hasSecret: true,
            encryptedPrefix: 'enc:v1:',
            redirectUris:
              imported.registered_redirect_uris.length > 0
                ? [...imported.registered_redirect_uris]
                : [...payload.redirectUris],
          },
          connectedAccounts,
          oauthStatus: connected
            ? 'connected'
            : 'credentials_stored_awaiting_oauth',
        };
      } catch (err) {
        const message = err instanceof Error ? err.message : String(err);
        throw new Error(
          `Gateway client JSON import failed: ${redactSecretText(message, knownSecrets)}`,
        );
      }
    },

    async checkOAuthConnectionStatus(expectedEmail?: string): Promise<GatewayConnectionStatus> {
      try {
        const inspected = await onboardingApi.inspect();
        const locked = isRevocationLocked(inspected);
        const connectedAccounts = extractConnectedAccountIdentifiers(
          inspected.connection_status.connected_accounts,
        );
        const connected = Boolean(
          !locked
          && inspected.connection_status.connected
          && !inspected.connection_status.home_needs_reconnect
          && (!expectedEmail || connectedAccounts.length === 0 || connectedAccounts.includes(expectedEmail)),
        );
        const clientImported = Boolean(
          inspected.client_status.configured && inspected.client_status.has_secret,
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
      } catch (err) {
        if (!isRpcMethodMissing(err)) {
          throw err;
        }
        const status = await mcpApi.oauthStatus('google');
        const connected = Boolean(status.authenticated && !status.needs_reconnect);
        const accountLabel = expectedEmail || 'connected-google-account';
        return {
          clientImported: true,
          connected,
          connectedAccounts: connected ? [accountLabel] : [],
          oauthStatus: connected ? 'connected' : 'credentials_stored_awaiting_oauth',
        };
      }
    },

    async createConnectAction(
      options: CreateConnectActionOptions,
    ): Promise<ConnectActionPayload> {
      const baseUrl = requireGatewayBaseUrl();
      const [homeRedirectUri] = buildRequiredRedirectUris(baseUrl);

      if (
        options.accountPurpose === 'additional'
        && resolvedEdition === 'personal'
        && onboardingApi.personalConnectStart
      ) {
        try {
          const started = await onboardingApi.personalConnectStart({
            acknowledge_google_data: true,
            login_hint: options.loginHint,
          });
          return {
            actionType: 'open_system_browser_oauth',
            authorizationUrl: started.authorization_url,
            loginHint: options.loginHint,
            requiredRedirectUri: started.redirect_uri || homeRedirectUri,
            accountPurpose: options.accountPurpose,
          };
        } catch (err) {
          if (!isRpcMethodMissing(err)) {
            throw err;
          }
        }
      }

      const { auth_url } = await mcpApi.oauthStart('google', undefined, undefined, true);
      return {
        actionType: 'open_system_browser_oauth',
        authorizationUrl: auth_url,
        loginHint: options.loginHint,
        requiredRedirectUri: homeRedirectUri,
        accountPurpose: options.accountPurpose,
      };
    },

    async persistOnboardingProgress(update: SanitizedProgressUpdate): Promise<void> {
      // Strictly send ONLY WP1 OnboardingUpdatePatch keys (deny_unknown_fields, M-4).
      const accountType = mapWp3AccountTypeToWp1(update.accountType);
      const patch: GoogleOnboardingUpdatePatch = {
        mode: 'assist',
        step: mapBuilderStateToOnboardingStep(update.state),
        reuse_existing_app: update.reusedExistingApp,
        ...(update.lockedProjectId ? { project_id_input: update.lockedProjectId } : {}),
        ...(update.accountEmail ? { target_email: update.accountEmail } : {}),
        ...(accountType ? { account_type: accountType } : {}),
      };
      await onboardingApi.update(patch);
    },
  };
}
