/**
 * Dashboard-side WP1-decoupled GatewayTransport adapter for WP3
 * `GoogleAutoBuilderStateMachine`.
 *
 * Bridges WP3's `GatewayTransport` contract to WP2's typed Gateway RPC helpers
 * (`googleOnboardingApi` + `api.mcp` fallback) without coupling WP3 to WP1's
 * internal wire schema or transport mechanism.
 *
 * Security invariants:
 * - Zero-Exposure: plaintext `client_secret` is never logged, stored in React
 *   state, or echoed in thrown error messages (always scrubbed via
 *   `redactSecretText`).
 * - Fail-Closed: gateway base URL is derived strictly from the live gateway's
 *   reported Home callback URI (never guessed).
 */

import { api } from '@/lib/api';
import {
  deriveAllRedirectUris,
  googleOnboardingApi,
  type GoogleOnboardingState,
  type OnboardingStepId,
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
  type SanitizedProgressUpdate,
  type ValidatedGoogleClientPayload,
} from '@/lib/google-auto-builder';

const HOME_CALLBACK_SUFFIX = '/api/mcp/oauth/callback';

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

function extractSecretLast4(masked: string | undefined): string {
  if (!masked) return '****';
  const cleaned = masked.replace(/[^a-zA-Z0-9_-]/g, '');
  if (cleaned.length >= 4) {
    return cleaned.slice(-4);
  }
  return '****';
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
    case 'completed':
    case 'degraded_to_step_cards':
    case 'cancelled':
    case 'failed':
      return 'connect';
  }
}

export interface DashboardGatewayTransportOptions {
  readonly deploymentMode?: GatewayDeploymentMode;
  readonly gatewayBaseUrl?: string;
  readonly onboardingApi?: Pick<
    typeof googleOnboardingApi,
    'inspect' | 'importClientJson' | 'update'
  >;
  readonly mcpApi?: Pick<
    typeof api.mcp,
    'oauthProviders' | 'oauthStatus' | 'oauthStart'
  >;
}

/**
 * Create a WP1-decoupled `GatewayTransport` backed by the Dashboard's existing
 * WebSocket RPC layer (`googleOnboardingApi` with pre-WP1 `api.mcp` fallback).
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
        const derivedBase = deriveGatewayBaseUrlFromHomeRedirect(inspected.redirect_uris?.home ?? '');
        if (derivedBase) {
          resolvedBaseUrl = derivedBase;
        }
        if (inspected.edition === 'enterprise') {
          resolvedDeploymentMode = 'remote_enterprise';
        }
        const baseUrl = requireGatewayBaseUrl();
        const canonicalRedirects = buildRequiredRedirectUris(baseUrl);
        const missingSet = new Set(inspected.existing_app.missing_redirect_uris ?? []);
        const presentRedirects = canonicalRedirects.filter((uri) => !missingSet.has(uri));

        const connectedAccounts = inspected.connection.connected_accounts?.length
          ? inspected.connection.connected_accounts.map((acc) => acc.email).filter(Boolean)
          : inspected.connection.connected && inspected.connection.account_email
            ? [inspected.connection.account_email]
            : [];

        return {
          deploymentMode: resolvedDeploymentMode,
          gatewayBaseUrl: baseUrl,
          uncertainRevokeLockActive: Boolean(inspected.revocation_locked),
          existingApp: {
            usable: Boolean(inspected.existing_app.available),
            clientId: inspected.existing_app.client_id || undefined,
            secretLast4: extractSecretLast4(inspected.existing_app.secret_masked),
            hasSecret: Boolean(inspected.existing_app.has_secret),
            redirectUris: inspected.existing_app.redirect_uris_complete === false
              ? presentRedirects
              : [...canonicalRedirects],
            connectedAccounts,
          },
        };
      } catch {
        // Pre-WP1 gateway fallback: derive inspection from `mcp.oauth.*`.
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
        const imported = await onboardingApi.importClientJson(canonicalJson);
        const connectedAccounts = (imported.connected_accounts ?? [])
          .map((item) => item.email)
          .filter(Boolean);
        return {
          clientImported: Boolean(imported.client_imported),
          metadata: {
            clientId: imported.client_id,
            secretLast4: extractSecretLast4(imported.secret_masked),
            hasSecret: true,
            encryptedPrefix: 'enc:v1:',
            redirectUris: [...payload.redirectUris],
          },
          connectedAccounts,
          oauthStatus: connectedAccounts.length > 0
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
        const connectedAccounts = inspected.connection.connected_accounts?.length
          ? inspected.connection.connected_accounts.map((acc) => acc.email).filter(Boolean)
          : inspected.connection.connected && inspected.connection.account_email
            ? [inspected.connection.account_email]
            : [];
        const connected = Boolean(
          inspected.connection.connected
          && inspected.connection.status === 'connected'
          && (!expectedEmail || connectedAccounts.length === 0 || connectedAccounts.includes(expectedEmail)),
        );
        const clientImported = Boolean(inspected.existing_app.available);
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
      } catch {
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
      const patch: Partial<GoogleOnboardingState> = {
        step: mapBuilderStateToOnboardingStep(update.state),
        mode: 'assist',
        ...(update.lockedProjectId ? { locked_project_id: update.lockedProjectId } : {}),
        ...(update.accountEmail ? { account_email: update.accountEmail } : {}),
      };
      await onboardingApi.update(patch);
    },
  };
}
