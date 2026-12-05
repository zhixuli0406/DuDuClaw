import { isGrantGroup, type DepartmentGrant, type GrantGroup, type MeGrantFields } from '@/lib/dept-grants-types';
import { dashboardEndpoint } from '@/lib/dashboard-base';
import { create } from 'zustand';
import { client } from '@/lib/ws-client';
import { refreshBrandRevision } from '@/stores/brand-store';

export type UserRole = 'admin' | 'manager' | 'employee';

export interface AuthUser {
  id: string;
  email: string;
  display_name: string;
  avatar_agent_id?: string | null;
  primary_agent_id?: string | null;
  department?: string | null;
  role: UserRole;
  status: string;
}

export interface AgentBinding {
  user_id: string;
  agent_name: string;
  access_level: 'owner' | 'operator' | 'viewer';
  bound_at: string;
}

export interface SessionTokens {
  access_token: string;
  refresh_token?: string;
  remembered?: boolean;
}
export interface FactorAvailability {
  factors?: { totp: boolean; email: boolean; passkey: boolean };
  last_used?: 'totp' | 'email' | 'passkey';
  email_available?: boolean;
  email_unavailable_reason?: string | null;
}
export type LoginChallenge = FactorAvailability & (
  | { mfa_required: true; challenge_id: string }
  | { mfa_enrollment_required: true; enrollment_token: string; challenge_ref: string; setup_code_required?: boolean });
export type LoginResult = LoginChallenge | void;
export type GoogleLoginResult = LoginResult | { result: string };

interface AuthMe extends MeGrantFields {
  user: AuthUser;
  bindings: AgentBinding[];
}

const EMPTY_DEPT_GROUPS: ReadonlySet<GrantGroup> = new Set();

function isMinimalMeUser(v: unknown): v is Pick<AuthUser, 'id' | 'email' | 'role'> {
  if (!v || typeof v !== 'object' || Array.isArray(v)) return false;
  const user = v as Record<string, unknown>;
  return typeof user.id === 'string'
    && typeof user.email === 'string'
    && (user.role === 'admin' || user.role === 'manager' || user.role === 'employee');
}

function isAuthUser(v: unknown): v is AuthUser {
  if (!v || typeof v !== 'object' || Array.isArray(v)) return false;
  const user = v as Record<string, unknown>;
  return typeof user.id === 'string'
    && typeof user.email === 'string'
    && typeof user.display_name === 'string'
    && typeof user.status === 'string'
    && (user.role === 'admin' || user.role === 'manager' || user.role === 'employee')
    && [user.avatar_agent_id, user.primary_agent_id, user.department]
      .every((value) => value === undefined || value === null || typeof value === 'string');
}

function isAgentBinding(v: unknown): v is AgentBinding {
  if (!v || typeof v !== 'object' || Array.isArray(v)) return false;
  const binding = v as Record<string, unknown>;
  return typeof binding.user_id === 'string'
    && typeof binding.agent_name === 'string'
    && typeof binding.bound_at === 'string'
    && (binding.access_level === 'owner' || binding.access_level === 'operator' || binding.access_level === 'viewer');
}

function isDepartmentGrant(v: unknown): v is { department: string; groups: string[] } {
  if (!v || typeof v !== 'object' || Array.isArray(v)) return false;
  const grant = v as Record<string, unknown>;
  return typeof grant.department === 'string' && grant.department.length > 0
    && Array.isArray(grant.groups) && grant.groups.every((group) => typeof group === 'string');
}

function grantState(me: MeGrantFields = {}) {
  if ('dept_grants' in me
    && (!Array.isArray(me.dept_grants) || !me.dept_grants.every(isDepartmentGrant))) {
    return { deptGrants: [], deptGroups: EMPTY_DEPT_GROUPS, mainAgentAccess: false, orgPeopleCount: null };
  }
  const deptGrants: DepartmentGrant[] = (Array.isArray(me.dept_grants) ? me.dept_grants : []).map((grant) => ({
    department: grant.department,
    groups: grant.groups.filter(isGrantGroup),
  }));
  return {
    deptGrants,
    deptGroups: new Set(deptGrants.flatMap((grant) => grant.groups)) as ReadonlySet<GrantGroup>,
    mainAgentAccess: me.main_agent_access === true,
    orgPeopleCount: typeof me.org_people_count === 'number' && Number.isInteger(me.org_people_count) && me.org_people_count >= 0 ? me.org_people_count : null,
  };
}

interface AuthStore {
  readonly orgPeopleCount: number | null;
  readonly deptGrants: readonly DepartmentGrant[];
  readonly deptGroups: ReadonlySet<GrantGroup>;
  readonly mainAgentAccess: boolean;
  refreshMe: () => Promise<void>;
  readonly user: AuthUser | null;
  readonly jwt: string | null;
  readonly refreshToken: string | null;
  readonly isAuthenticated: boolean;
  readonly initialized: boolean;
  readonly bindings: AgentBinding[];
  readonly loading: boolean;
  readonly authAttempt: number;

  login: (email: string, password: string, remember?: boolean) => Promise<LoginResult>;
  googleComplete: (ticket: string) => Promise<GoogleLoginResult>;
  establishSession: (tokens: SessionTokens, attempt?: number, isActive?: () => boolean) => Promise<boolean>;
  /** The MFA RPC has already rebound this socket; keep the mounted route. */
  replaceSessionTokens: (tokens: SessionTokens, previousRefreshToken: string | null) => void;
  /** Passwordless login step 1: ask the gateway to DM a code. Returns the
   *  challenge id (+ masked target hint when the account has a channel). */
  otpRequest: (email: string) => Promise<{ challenge_id: string; hint?: string }>;
  /** Passwordless login step 2: verify the code and establish the session. */
  otpVerify: (challengeId: string, code: string, remember?: boolean) => Promise<LoginResult>;
  /**
   * Personal edition, loopback caller: ask the gateway to issue a session
   * without a password (WP-F1 / design §2, D3-A). Resolves `true` when a
   * session was established. Never throws and never surfaces an error — on
   * every other kind of install this is expected to be refused, and a refusal
   * simply means "show the login form".
   */
  tryLocalSession: () => Promise<boolean>;
  /** First-run onboarding: is this instance unclaimed (needs an admin password)? */
  firstRunStatus: () => Promise<boolean>;
  /** First-run onboarding: set the initial admin password, then establish the
   *  session (no console one-time password needed). */
  firstRunClaim: (email: string, password: string) => Promise<LoginResult>;
  logout: () => void;
  refresh: () => Promise<void>;
  loadFromStorage: () => Promise<boolean>;
  setUser: (user: AuthUser, bindings: AgentBinding[], me?: MeGrantFields) => void;
}

const STORAGE_KEY_REFRESH = 'duduclaw-refresh-token';
const REMEMBER_MARKER = 'duduclaw-remembered';
const COOKIE_SESSION = 'cookie';
let pendingRemember: boolean | null = null;

// Serialize locally even when Web Locks are unavailable. Web Locks also protect
// cross-tab rotation, including response-cookie updates before the next request.
let cookieQueue: Promise<unknown> = Promise.resolve();
let cookieOperationsPending = 0;
function cookieOperation<T>(run: () => Promise<T>): Promise<T> {
  cookieOperationsPending++;
  const result = cookieQueue.then<T>(async () => {
    if (typeof navigator !== 'undefined' && navigator.locks) {
      return await navigator.locks.request('duduclaw-session-cookie', run);
    }
    return await run();
  }).finally(() => { cookieOperationsPending--; });
  cookieQueue = result.catch(() => undefined);
  return result;
}

// Ordinary sessions retain the existing tab-scoped JWT. Remembered sessions
// persist only a non-secret marker; the rotating credential is HttpOnly.
const refreshTokenStorage = {
  get(): string | null {
    if (typeof localStorage !== 'undefined' && localStorage.getItem(REMEMBER_MARKER) === '1') return COOKIE_SESSION;
    if (typeof sessionStorage === 'undefined') return null;
    const fromSession = sessionStorage.getItem(STORAGE_KEY_REFRESH);
    if (fromSession) return fromSession;
    // One-time migration from the legacy localStorage location.
    if (typeof localStorage !== 'undefined') {
      const legacy = localStorage.getItem(STORAGE_KEY_REFRESH);
      if (legacy) {
        sessionStorage.setItem(STORAGE_KEY_REFRESH, legacy);
        localStorage.removeItem(STORAGE_KEY_REFRESH);
        return legacy;
      }
    }
    return null;
  },
  set(token: string): void {
    if (token === COOKIE_SESSION) {
      if (typeof sessionStorage !== 'undefined') sessionStorage.removeItem(STORAGE_KEY_REFRESH);
      if (typeof localStorage !== 'undefined') {
        localStorage.removeItem(STORAGE_KEY_REFRESH);
        localStorage.setItem(REMEMBER_MARKER, '1');
      }
      return;
    }
    if (typeof localStorage !== 'undefined') localStorage.removeItem(REMEMBER_MARKER);
    if (typeof sessionStorage !== 'undefined') {
      sessionStorage.setItem(STORAGE_KEY_REFRESH, token);
    }
    // Ensure no stale copy lingers in localStorage.
    if (typeof localStorage !== 'undefined') {
      localStorage.removeItem(STORAGE_KEY_REFRESH);
    }
  },
  clear(): void {
    if (typeof localStorage !== 'undefined') localStorage.removeItem(REMEMBER_MARKER);
    if (typeof sessionStorage !== 'undefined') {
      sessionStorage.removeItem(STORAGE_KEY_REFRESH);
    }
    if (typeof localStorage !== 'undefined') {
      localStorage.removeItem(STORAGE_KEY_REFRESH);
    }
  },
};

// Auto-refresh interval — JWT access token TTL is 30min server-side,
// refresh at 25min so we never serve a request with an expired token.
const REFRESH_INTERVAL_MS = 25 * 60 * 1000;

let refreshTimer: ReturnType<typeof setInterval> | null = null;
let visibilityHandler: (() => void) | null = null;
let lastRefreshAt = 0;

function stopRefreshTimer() {
  if (refreshTimer) {
    clearInterval(refreshTimer);
    refreshTimer = null;
  }
  if (visibilityHandler && typeof document !== 'undefined') {
    document.removeEventListener('visibilitychange', visibilityHandler);
    visibilityHandler = null;
  }
}

function startRefreshTimer(refresh: () => Promise<void>) {
  stopRefreshTimer();
  lastRefreshAt = Date.now();

  const tick = () => {
    void refresh()
      .then(() => { lastRefreshAt = Date.now(); void refreshBrandRevision(); })
      .catch(() => { /* refresh handles its own logout */ });
  };

  refreshTimer = setInterval(tick, REFRESH_INTERVAL_MS);

  // Background tabs throttle setInterval to ~1/min; when the user returns,
  // proactively refresh if more than the interval has elapsed since last refresh.
  if (typeof document !== 'undefined') {
    visibilityHandler = () => {
      if (document.visibilityState === 'visible'
          && Date.now() - lastRefreshAt >= REFRESH_INTERVAL_MS) {
        tick();
      }
    };
    document.addEventListener('visibilitychange', visibilityHandler);
  }
}

/** Error carrying the HTTP status so callers can tell a rejected credential
 *  (401/403 → wipe token, re-login) apart from a transient failure
 *  (429 rate-limit / 5xx / network → keep token, retry later). */
export class ApiError extends Error {
  readonly status: number;
  constructor(status: number, message: string) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
  }
}

/**
 * Should an auth failure keep the refresh token and retry, rather than force a
 * logout? Only an explicit credential rejection (401 Unauthorized / 403
 * Forbidden) means the refresh token is actually invalid. Everything else —
 * 429 (the per-IP `/api/refresh` rate limit tripped by opening many tabs),
 * 5xx, or a network blip — is transient: wiping the token there needlessly
 * bounces a still-valid session back to the login screen (bug #1).
 */
export function isRetryableAuthError(err: unknown): boolean {
  if (err instanceof ApiError) {
    return err.status !== 401 && err.status !== 403;
  }
  // Non-HTTP failures (fetch/network/JSON parse) are transient.
  return true;
}

// Backoff base for transient `/api/refresh` failures during initial load.
const RETRY_BASE_MS = 250;
const RETRY_MAX_ATTEMPTS = 4;

const delay = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));

export async function apiPost<T>(path: string, body: Record<string, unknown>): Promise<T> {
  const res = await fetch(dashboardEndpoint(path), {
    method: 'POST',
    credentials: 'same-origin',
    cache: 'no-store',
    headers: { 'Content-Type': 'application/json', 'X-DuDuClaw-CSRF': '1' },
    body: JSON.stringify(body),
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    throw new ApiError(res.status, data.error || `HTTP ${res.status}`);
  }
  return data as T;
}

async function apiGet<T>(path: string, jwt: string): Promise<T> {
  const res = await fetch(dashboardEndpoint(path), {
    headers: { Authorization: `Bearer ${jwt}` },
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    throw new ApiError(res.status, data.error || `HTTP ${res.status}`);
  }
  return data as T;
}

// H8 fix: in-flight lock for refresh to prevent concurrent refresh calls
let refreshPromise: Promise<void> | null = null;

// WP-F1: the local-session probe runs at most once per page load. A refusal is
// a property of the install (not Personal / switch off / behind a proxy /
// remote peer), not a transient failure, so it cannot become true while the
// tab is open — retrying on every AuthGuard re-mount would be pure noise
// against an endpoint that answers 403.
let localSessionTried = false;

/** Test seam: forget the one-shot probe result. */
export function resetLocalSessionProbe(): void {
  localSessionTried = false;
}

/** Custom header required by `POST /api/session/local`. Its purpose is not
 *  authentication — it makes the request non-simple so a malicious page cannot
 *  fire it without a CORS preflight the gateway will not answer (design §2.4.3). */
const LOCAL_SESSION_HEADER = 'X-DuDuClaw-Local';

export const useAuthStore = create<AuthStore>((set, get) => ({
  ...grantState(),
  user: null,
  jwt: null,
  refreshToken: null,
  isAuthenticated: false,
  initialized: false,
  bindings: [],
  loading: false,
  authAttempt: 0,

  establishSession: async (data, attempt = get().authAttempt, isActive = () => true) => {
    if (attempt !== get().authAttempt || !isActive()) return false;
    const wasRemembered = (get().refreshToken ?? refreshTokenStorage.get()) === COOKIE_SESSION;
    const remember = pendingRemember ?? wasRemembered;
    if (pendingRemember === false && wasRemembered) {
      await cookieOperation(() => apiPost('/api/session/logout', {}));
      if (attempt !== get().authAttempt || !isActive()) return false;
    }
    if (remember && data.refresh_token) {
      const original = data;
      data = await cookieOperation(() => apiPost<SessionTokens>('/api/session/remember', {
        access_token: original.access_token, refresh_token: original.refresh_token,
      }));
      if (attempt !== get().authAttempt || !isActive()) return false;
    }
    const token = data.remembered ? COOKIE_SESSION : data.refresh_token;
    if (!token) throw new Error('Missing session credential');
    const me = await apiGet<AuthMe>('/api/me', data.access_token);
    if (attempt !== get().authAttempt || !isActive()) return false;
    refreshTokenStorage.set(token);
    pendingRemember = null;
    set({ ...grantState(me), user: me.user, jwt: data.access_token, refreshToken: token,
      isAuthenticated: true, initialized: true, bindings: me.bindings });
    startRefreshTimer(get().refresh);
    return true;
  },

  replaceSessionTokens: (data, previousRefreshToken) => {
    // A response arriving after logout or a different login belongs to the
    // departed session and must not replace the current account's tokens.
    if (!get().isAuthenticated || get().refreshToken !== previousRefreshToken) return;
    // No /api/me fetch or socket reconnect between receipt and showing codes.
    // The connected socket is already authenticated at this token's epoch;
    // its reconnect token getter reads jwt directly from this store.
    const token = data.remembered ? COOKIE_SESSION : data.refresh_token;
    if (!token) return;
    set({ jwt: data.access_token, refreshToken: token });
    try { refreshTokenStorage.set(token); }
    catch { /* Keep the live session and recovery codes if storage is unavailable. */ }
    if (previousRefreshToken === COOKIE_SESSION && data.refresh_token) {
      const attempt = get().authAttempt;
      // The mutation already revoked the old epoch. Reissue this device only,
      // while keeping its replacement access token usable during the exchange.
      void cookieOperation(() => apiPost<SessionTokens>('/api/session/remember', {
        access_token: data.access_token, refresh_token: data.refresh_token,
      })).then(next => {
        if (attempt !== get().authAttempt || get().jwt !== data.access_token || !next.remembered) return;
        set({ jwt: next.access_token, refreshToken: COOKIE_SESSION });
        refreshTokenStorage.set(COOKIE_SESSION);
      }).catch(() => { /* The short session remains usable; the revoked persistent credential is never restored. */ });
    }
    startRefreshTimer(get().refresh);
  },

  login: async (email, password, remember = false) => {
    pendingRemember = remember;
    const attempt = get().authAttempt + 1;
    set({ loading: true, authAttempt: attempt });
    try {
      const data = await apiPost<SessionTokens | LoginChallenge>('/api/login', { email, password });
      if (attempt !== get().authAttempt) return;
      if ('mfa_required' in data || 'mfa_enrollment_required' in data) return data;
      await get().establishSession(data, attempt);
    } finally { if (attempt === get().authAttempt) set({ loading: false }); }
  },

  googleComplete: async (ticket) => {
    // Google sign-in does not opt into persistent sessions.
    pendingRemember = false;
    const attempt = get().authAttempt + 1;
    set({ loading: true, authAttempt: attempt });
    try {
      const data = await apiPost<SessionTokens | LoginChallenge | { result: string }>(
        '/api/login/google/complete', { ticket },
      );
      if (attempt !== get().authAttempt) return { result: 'failed' };
      if ('mfa_required' in data || 'mfa_enrollment_required' in data || 'result' in data) return data;
      if (!await get().establishSession(data, attempt)) return { result: 'failed' };
    } finally { if (attempt === get().authAttempt) set({ loading: false }); }
  },

  otpRequest: async (email: string) => {
    set({ authAttempt: get().authAttempt + 1 });
    const data = await apiPost<{ challenge_id: string; sent: boolean; hint?: string }>(
      '/api/otp/request',
      { email },
    );
    return { challenge_id: data.challenge_id, hint: data.hint };
  },

  otpVerify: async (challengeId, code, remember = false) => {
    pendingRemember = remember;
    const attempt = get().authAttempt + 1;
    set({ loading: true, authAttempt: attempt });
    try {
      const data = await apiPost<SessionTokens | LoginChallenge>('/api/otp/verify', { challenge_id: challengeId, code });
      if (attempt !== get().authAttempt) return;
      if ('mfa_required' in data || 'mfa_enrollment_required' in data) return data;
      await get().establishSession(data, attempt);
    } finally { if (attempt === get().authAttempt) set({ loading: false }); }
  },

  tryLocalSession: async () => {
    if (localSessionTried) return false;
    localSessionTried = true;
    const attempt = get().authAttempt + 1;
    set({ authAttempt: attempt });
    try {
      const res = await fetch(dashboardEndpoint('/api/session/local'), {
        method: 'POST',
        headers: { [LOCAL_SESSION_HEADER]: '1' },
      });
      if (!res.ok) return false; // 403 on every non-eligible install — stay quiet
      const data = (await res.json()) as {
        access_token?: string;
        refresh_token?: string;
      };
      if (!data.access_token || !data.refresh_token) return false;

      return await get().establishSession({ access_token: data.access_token, refresh_token: data.refresh_token }, attempt);
    } catch {
      return false; // network/parse failure → login form, never an error toast
    }
  },

  firstRunStatus: async () => {
    try {
      const res = await fetch(dashboardEndpoint('/api/first-run/status'));
      if (!res.ok) return false;
      const data = (await res.json()) as { claimable?: boolean };
      return data.claimable === true;
    } catch {
      return false; // fail-closed: no claim UI if we can't confirm
    }
  },

  firstRunClaim: async (email: string, password: string) => {
    const attempt = get().authAttempt + 1;
    set({ loading: true, authAttempt: attempt });
    try {
      const res = await apiPost<{ email?: string }>('/api/first-run/claim', { email, password });
      if (attempt !== get().authAttempt) return;
      // Claim only sets the owner's email and password; establish the session
      // via the normal login path so token wiring / refresh timer are
      // identical. The server echoes the stored (trimmed) email.
      return await get().login(res.email ?? email.trim(), password);
    } catch (e) {
      if (attempt === get().authAttempt) set({ loading: false });
      throw e;
    }
  },

  // R2 fix: disconnect WebSocket on logout (via client singleton, avoids circular dep)
  logout: () => {
    const remembered = (get().refreshToken ?? refreshTokenStorage.get()) === COOKIE_SESSION || cookieOperationsPending > 0;
    pendingRemember = null;
    if (remembered) void cookieOperation(() => apiPost('/api/session/logout', {})).catch(() => { /* Local logout remains immediate; retry on the next explicit sign-in. */ });
    set({ authAttempt: get().authAttempt + 1 });
    stopRefreshTimer();
    client.disconnect();
    refreshTokenStorage.clear();
    set({
      ...grantState(),
      user: null,
      jwt: null,
      refreshToken: null,
      isAuthenticated: false,
      initialized: true, // keep initialized=true so AuthGuard redirects to login
      bindings: [],
    });
  },

  // H8 fix: singleton Promise prevents concurrent refresh calls
  // R2 fix: microtask-deferred cleanup to prevent sub-ms race window
  refresh: async () => {
    if (refreshPromise) return refreshPromise;
    refreshPromise = (async () => {
      const refreshToken = get().refreshToken ?? refreshTokenStorage.get();
      const stillCurrent = () => refreshToken === (get().refreshToken ?? refreshTokenStorage.get());
      try {
        if (!refreshToken) {
          get().logout();
          return;
        }

        const data = refreshToken === COOKIE_SESSION
          ? await cookieOperation(() => apiPost<SessionTokens>('/api/session/refresh', {}))
          : await apiPost<SessionTokens>('/api/refresh', { refresh_token: refreshToken });
        if (!stillCurrent()) return;

        const me = await apiGet<AuthMe>(
          '/api/me',
          data.access_token
        );

        if (!stillCurrent()) return;
        set({
          jwt: data.access_token,
          ...grantState(me),
          user: me.user,
          bindings: me.bindings,
          isAuthenticated: true,
          initialized: true,
        });
        // Re-arm in case timer was lost (e.g., first refresh after loadFromStorage)
        startRefreshTimer(get().refresh);
      } catch (err) {
        // Only a rejected credential (401/403) means the refresh token is dead
        // and we must log out. A transient failure (429 rate-limit / 5xx /
        // network) keeps the session — the current access token is usually
        // still valid (we refresh at 25min for a 30min TTL) and the next timer
        // tick (or an on-demand call) retries. Never bounce to login here (#1).
        if (stillCurrent() && !isRetryableAuthError(err)) {
          get().logout();
        }
      } finally {
        // Defer cleanup by one microtask so all concurrent awaiters
        // share the same promise (R2 race fix)
        await Promise.resolve();
        refreshPromise = null;
      }
    })();
    return refreshPromise;
  },

  // C6 fix: verifies JWT via server, uses refresh token to get fresh access token.
  // Sets `initialized: true` when done (regardless of success/failure) so AuthGuard
  // only runs this once (R2 AuthGuard re-mount fix).
  loadFromStorage: async () => {
    if (get().initialized) return get().isAuthenticated;

    const refreshToken = refreshTokenStorage.get();
    if (!refreshToken) {
      // WP-F1: no stored session. On a Personal install reached over loopback
      // the gateway issues one here and the operator never sees a password
      // prompt; everywhere else this is refused and we fall through to /login.
      if (await get().tryLocalSession()) return true;
      set({ initialized: true });
      return false;
    }

    // Retry transient failures with backoff so a `/api/refresh` rate-limit
    // spike (429, tripped by opening many tabs) or a network blip doesn't wipe
    // the token and bounce a valid session to /login (#1). Only an explicit
    // 401/403 clears the token.
    for (let attempt = 0; attempt < RETRY_MAX_ATTEMPTS; attempt++) {
      try {
        const data = refreshToken === COOKIE_SESSION
          ? await cookieOperation(() => apiPost<SessionTokens>('/api/session/refresh', {}))
          : await apiPost<SessionTokens>('/api/refresh', { refresh_token: refreshToken });

        const me = await apiGet<AuthMe>(
          '/api/me',
          data.access_token
        );

        set({
          ...grantState(me),
          user: me.user,
          jwt: data.access_token,
          refreshToken,
          isAuthenticated: true,
          initialized: true,
          bindings: me.bindings,
        });
        startRefreshTimer(get().refresh);
        return true;
      } catch (err) {
        if (!isRetryableAuthError(err)) {
          // 401/403: the refresh token is genuinely invalid — re-login. On a
          // Personal loopback install "re-login" is passwordless.
          refreshTokenStorage.clear();
          if (await get().tryLocalSession()) return true;
          set({ initialized: true });
          return false;
        }
        // Transient: back off and retry, but KEEP the token.
        if (attempt < RETRY_MAX_ATTEMPTS - 1) {
          await delay(RETRY_BASE_MS * 2 ** attempt);
        }
      }
    }

    // Retries exhausted (persistent 429/network). Preserve the token so the
    // next reload re-establishes the session without a fresh login; surface
    // login for now but never wipe the credential.
    if (await get().tryLocalSession()) return true;
    set({ initialized: true });
    return false;
  },

  refreshMe: async () => {
    const { authAttempt, jwt, user } = get();
    if (!user || !get().isAuthenticated) return;
    const stillCurrent = () => get().authAttempt === authAttempt && get().jwt === jwt
      && get().user?.id === user.id && get().isAuthenticated;
    try {
      const me = await client.call('users.me') as MeGrantFields & { user: unknown; bindings: unknown };
      if (!stillCurrent()) return;
      if (!me || !Array.isArray(me.bindings) || !me.bindings.every(isAgentBinding)) {
        set(grantState());
        return;
      }
      if (isAuthUser(me.user) && me.user.id === user.id) {
        set({ user: me.user, bindings: me.bindings, ...grantState(me) });
      } else if (isMinimalMeUser(me.user) && me.user.id === user.id) {
        set({ user: { ...get().user!, role: me.user.role }, bindings: me.bindings, ...grantState(me) });
      } else {
        set(grantState());
      }
    } catch {
      if (stillCurrent()) set(grantState());
    }
  },

  setUser: (user: AuthUser, bindings: AgentBinding[], me?: MeGrantFields) => {
    set({ user, bindings, ...(me === undefined ? {} : grantState(me)) });
  },
}));

/** Stable store-owned union; never create a Set inside a Zustand selector. */
export function useDeptGroups(): ReadonlySet<GrantGroup> {
  return useAuthStore((state) => state.deptGroups ?? EMPTY_DEPT_GROUPS);
}
