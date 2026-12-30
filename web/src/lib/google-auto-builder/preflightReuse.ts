/**
 * Pre-flight evaluation for reusing an existing Google OAuth App.
 *
 * Prevents creating duplicate GCP projects (which quickly exhausts per-account
 * GCP project quotas) when adding a second Google account or completing OAuth
 * authorization for an already imported OAuth client.
 */

import type { GatewayOnboardingInspection, SetupIntent } from './types';
import { buildRequiredRedirectUris } from './urlBuilder';

export interface PreflightReuseRequest {
  readonly intent: SetupIntent;
  readonly forceCreateNewApp?: boolean;
  readonly expectedRedirectUris?: readonly string[];
}

export type PreflightReuseDecision =
  | {
      readonly action: 'blocked_uncertain_revoke_lock';
      readonly reason: string;
    }
  | {
      readonly action: 'reuse_existing_app_connect';
      readonly clientId: string;
      readonly existingConnectedCount: number;
      readonly accountPurpose: 'primary' | 'additional';
      readonly reason: string;
    }
  | {
      readonly action: 'existing_app_awaiting_oauth';
      readonly clientId: string;
      readonly accountPurpose: 'primary';
      readonly reason: string;
    }
  | {
      readonly action: 'create_new_app';
      readonly missingRedirectUris: readonly string[];
      readonly reason: string;
    };

function hasValidGoogleClientId(clientId: string | undefined): clientId is string {
  if (!clientId) return false;
  const trimmed = clientId.trim();
  return trimmed.length > 0 && trimmed.endsWith('.apps.googleusercontent.com') && !/\s/.test(trimmed);
}

export function evaluatePreflightReuse(
  inspection: GatewayOnboardingInspection,
  request: PreflightReuseRequest,
): PreflightReuseDecision {
  // Fail closed when an uncertain revocation lock exists on the gateway.
  if (inspection.uncertainRevokeLockActive) {
    return {
      action: 'blocked_uncertain_revoke_lock',
      reason: 'Gateway holds an uncertain Google revocation lock; resolve offline before connecting.',
    };
  }

  const requiredRedirects =
    request.expectedRedirectUris ?? buildRequiredRedirectUris(inspection.gatewayBaseUrl);

  const existing = inspection.existingApp;
  const missingRedirectUris = requiredRedirects.filter(
    (uri) => !existing.redirectUris.includes(uri),
  );

  const appReady =
    existing.usable &&
    existing.hasSecret &&
    hasValidGoogleClientId(existing.clientId) &&
    missingRedirectUris.length === 0;

  if (!appReady || request.forceCreateNewApp || request.intent === 'replace_app') {
    const reason = request.forceCreateNewApp || request.intent === 'replace_app'
      ? 'Caller explicitly requested creating a new Google OAuth App.'
      : !existing.usable || !existing.hasSecret || !hasValidGoogleClientId(existing.clientId)
        ? 'No usable existing Google OAuth App found on gateway.'
        : 'Existing Google OAuth App is missing required Redirect URIs.';
    return {
      action: 'create_new_app',
      missingRedirectUris,
      reason,
    };
  }

  if (existing.connectedAccounts.length === 0) {
    return {
      action: 'existing_app_awaiting_oauth',
      clientId: existing.clientId,
      accountPurpose: 'primary',
      reason: 'Usable Google OAuth credentials are stored, but no Google account is authorized yet.',
    };
  }

  return {
    action: 'reuse_existing_app_connect',
    clientId: existing.clientId,
    existingConnectedCount: existing.connectedAccounts.length,
    accountPurpose: request.intent === 'add_additional_account' ? 'additional' : 'primary',
    reason: 'Reusing existing Google OAuth App to connect account without creating a new GCP project.',
  };
}
