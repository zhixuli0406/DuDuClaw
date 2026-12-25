/**
 * Strict URL construction and allowlist validation for GCP Console navigation
 * and Gateway OAuth Redirect URI calculation.
 *
 * Security rules:
 * - Never use unanchored substring checks (`includes` / `startsWith`) for host
 *   allowlists; always parse with `URL` and verify exact protocol + hostname.
 * - Client creation URLs unconditionally force `hl=en` to keep Zero-Exposure
 *   semantic selectors deterministic regardless of user OS/browser locale.
 */

import {
  ALLOWED_GCP_HOSTS,
  CORE_GOOGLE_WORKSPACE_APIS,
  OPTIONAL_GOOGLE_CHAT_API,
  OPTIONAL_GOOGLE_MEET_API,
  REQUIRED_REDIRECT_PATHS,
} from './types';

const GCP_PROJECT_ID_RE = /^[a-z][a-z0-9-]{4,28}[a-z0-9]$/;
const LOOPBACK_IPV4_RE = /^127(?:\.\d{1,3}){3}$/;

function hasControlChars(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code < 0x20 || (code >= 0x7f && code <= 0x9f)) {
      return true;
    }
  }
  return false;
}

export function isValidGcpProjectId(projectId: string): boolean {
  return GCP_PROJECT_ID_RE.test(projectId);
}

export function validateAllowedGoogleUrl(rawUrl: string): URL {
  if (!rawUrl || hasControlChars(rawUrl)) {
    throw new Error('Blocked navigation: URL is empty or contains control characters.');
  }
  let parsed: URL;
  try {
    parsed = new URL(rawUrl);
  } catch {
    throw new Error('Blocked navigation: malformed URL.');
  }
  if (parsed.protocol !== 'https:') {
    throw new Error(`Blocked navigation: non-HTTPS protocol "${parsed.protocol}" is forbidden.`);
  }
  if (parsed.username !== '' || parsed.password !== '') {
    throw new Error('Blocked navigation: embedded credentials are forbidden.');
  }
  if (parsed.port !== '') {
    throw new Error('Blocked navigation: non-default ports are forbidden.');
  }
  const hostname = parsed.hostname.toLowerCase();
  const isAllowed = (ALLOWED_GCP_HOSTS as readonly string[]).includes(hostname);
  if (!isAllowed) {
    throw new Error(`Blocked navigation: host "${hostname}" is not in the Google allowlist.`);
  }
  return parsed;
}

export function normalizeGatewayBaseUrl(rawBaseUrl: string): string {
  const trimmed = rawBaseUrl.trim();
  if (!trimmed || hasControlChars(trimmed) || trimmed.includes('\\')) {
    throw new Error('Invalid gateway base URL.');
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    throw new Error('Malformed gateway base URL.');
  }
  if (parsed.username !== '' || parsed.password !== '' || parsed.search !== '' || parsed.hash !== '') {
    throw new Error('Gateway base URL must not contain credentials, query strings, or fragments.');
  }
  const lowerPath = parsed.pathname.toLowerCase();
  if (lowerPath.includes('..') || lowerPath.includes('%2e') || lowerPath.includes('%2f') || lowerPath.includes('%5c')) {
    throw new Error('Gateway base URL contains forbidden path traversal tokens.');
  }
  const host = parsed.hostname.toLowerCase();
  const isLoopback = host === 'localhost' || host === '[::1]' || host === '::1' || LOOPBACK_IPV4_RE.test(host);
  if (parsed.protocol !== 'https:' && !(parsed.protocol === 'http:' && isLoopback)) {
    throw new Error('Remote gateway base URL must use HTTPS; HTTP is only allowed for loopback.');
  }
  const cleanPath = parsed.pathname.replace(/\/+$/, '');
  return `${parsed.origin}${cleanPath}`;
}

export function buildRequiredRedirectUris(
  gatewayBaseUrl: string,
): readonly [string, string, string] {
  const base = normalizeGatewayBaseUrl(gatewayBaseUrl);
  return [
    `${base}${REQUIRED_REDIRECT_PATHS[0]}`,
    `${base}${REQUIRED_REDIRECT_PATHS[1]}`,
    `${base}${REQUIRED_REDIRECT_PATHS[2]}`,
  ];
}

export interface GcpUrlParams {
  readonly projectId?: string;
  readonly authUser?: string;
}

function appendCommonGcpParams(url: URL, params: GcpUrlParams, forceEnglish: boolean): URL {
  if (params.projectId) {
    if (!isValidGcpProjectId(params.projectId)) {
      throw new Error(`Invalid GCP project ID: "${params.projectId}".`);
    }
    url.searchParams.set('project', params.projectId);
  }
  if (params.authUser && params.authUser.trim() !== '') {
    url.searchParams.set('authuser', params.authUser.trim());
  }
  if (forceEnglish) {
    url.searchParams.set('hl', 'en');
  }
  return validateAllowedGoogleUrl(url.toString());
}

export function buildProjectCreateUrl(authUser?: string): string {
  const url = new URL('https://console.cloud.google.com/projectcreate');
  return appendCommonGcpParams(url, { authUser }, true).toString();
}

export function buildRequiredApiList(options?: {
  readonly includeChat?: boolean;
  readonly includeMeet?: boolean;
}): readonly string[] {
  const apis: string[] = [...CORE_GOOGLE_WORKSPACE_APIS];
  if (options?.includeChat) {
    apis.push(OPTIONAL_GOOGLE_CHAT_API);
  }
  if (options?.includeMeet) {
    apis.push(OPTIONAL_GOOGLE_MEET_API);
  }
  return apis;
}

export function buildBatchApiEnableUrl(params: {
  readonly projectId: string;
  readonly authUser?: string;
  readonly includeChat?: boolean;
  readonly includeMeet?: boolean;
}): string {
  const apis = buildRequiredApiList({
    includeChat: params.includeChat,
    includeMeet: params.includeMeet,
  });
  const url = new URL('https://console.cloud.google.com/apis/enableflow');
  url.searchParams.set('apiid', apis.join(','));
  return appendCommonGcpParams(
    url,
    { projectId: params.projectId, authUser: params.authUser },
    true,
  ).toString();
}

export function buildOAuthConsentUrl(params: {
  readonly projectId: string;
  readonly authUser?: string;
}): string {
  const url = new URL('https://console.cloud.google.com/auth/overview');
  return appendCommonGcpParams(url, params, true).toString();
}

/**
 * Build the Google Auth Platform OAuth Client creation URL with enforced `hl=en`.
 * Any non-English user locale hint is intentionally ignored and overwritten.
 */
export function buildOAuthClientCreateUrlEn(params: {
  readonly projectId: string;
  readonly authUser?: string;
  readonly userLocale?: string;
}): string {
  const url = new URL('https://console.cloud.google.com/auth/clients/create');
  if (params.userLocale && params.userLocale !== 'en') {
    // Explicitly overwrite any caller locale with English for Zero-Exposure determinism.
    url.searchParams.set('hl', 'en');
  }
  return appendCommonGcpParams(
    url,
    { projectId: params.projectId, authUser: params.authUser },
    true,
  ).toString();
}

export function extractProjectIdFromUrl(rawUrl: string): string | null {
  try {
    const parsed = validateAllowedGoogleUrl(rawUrl);
    const project = parsed.searchParams.get('project')?.trim() ?? '';
    if (isValidGcpProjectId(project)) {
      return project;
    }
    return null;
  } catch {
    return null;
  }
}
