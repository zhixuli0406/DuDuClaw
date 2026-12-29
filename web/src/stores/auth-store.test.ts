import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { mockWsClient } from '@/test/mocks';
import {
  useAuthStore,
  isRetryableAuthError,
  ApiError,
  resetLocalSessionProbe,
  parseApiRefreshParts,
} from './auth-store';

const STORAGE_KEY_REFRESH = 'duduclaw-refresh-token';

/** Build a minimal fetch Response stand-in. */
function res(status: number, body: unknown) {
  return {
    ok: status >= 200 && status < 300,
    status,
    json: async () => body,
  } as unknown as Response;
}

const ME_OK = { user: { id: 'u1', email: 'a@b.c', display_name: 'A', role: 'admin', status: 'active' }, bindings: [] };

function resetStore() {
  useAuthStore.setState({
    user: null,
    jwt: null,
    refreshToken: null,
    isAuthenticated: false,
    initialized: false,
    bindings: [],
    deptGrants: [],
    deptGroups: new Set(),
    mainAgentAccess: false,
    loading: false,
  });
  sessionStorage.clear();
  localStorage.clear();
  // WP-F1: the local-session probe is a module-level one-shot, so it has to be
  // forgotten between tests or the second test in a file silently skips it.
  resetLocalSessionProbe();
}

beforeEach(() => {
  vi.clearAllMocks();
  resetStore();
});

afterEach(() => {
  vi.restoreAllMocks();
});

describe('isRetryableAuthError (#1 — 401/403 vs transient)', () => {
  it('does NOT retry a rejected credential (401 / 403)', () => {
    expect(isRetryableAuthError(new ApiError(401, 'unauthorized'))).toBe(false);
    expect(isRetryableAuthError(new ApiError(403, 'forbidden'))).toBe(false);
  });

  it('retries transient failures (429 rate-limit, 5xx)', () => {
    expect(isRetryableAuthError(new ApiError(429, 'too many'))).toBe(true);
    expect(isRetryableAuthError(new ApiError(500, 'boom'))).toBe(true);
    expect(isRetryableAuthError(new ApiError(503, 'unavailable'))).toBe(true);
  });

  it('retries non-HTTP failures (network / parse)', () => {
    expect(isRetryableAuthError(new Error('network down'))).toBe(true);
    expect(isRetryableAuthError('weird')).toBe(true);
  });
});

describe('loadFromStorage (#1 — token lifecycle)', () => {
  it('clears the refresh token and stays logged out on 401', async () => {
    sessionStorage.setItem(STORAGE_KEY_REFRESH, 'rt-1');
    const fetchMock = vi.fn(async (url: string) => {
      void url;
      return res(401, { error: 'bad token' });
    });
    vi.stubGlobal('fetch', fetchMock);

    const ok = await useAuthStore.getState().loadFromStorage();

    expect(ok).toBe(false);
    expect(useAuthStore.getState().isAuthenticated).toBe(false);
    // 401 = credential genuinely dead → token wiped, must re-login.
    expect(sessionStorage.getItem(STORAGE_KEY_REFRESH)).toBeNull();
    // No retry on a hard credential rejection. (Counted per-endpoint: since
    // WP-F1 the dead-credential path also probes `/api/session/local` once,
    // which 403s on any non-Personal install.)
    const refreshAttempts = fetchMock.mock.calls.filter((c) =>
      String(c[0]).includes('/api/refresh'),
    ).length;
    expect(refreshAttempts).toBe(1);
  });

  it('KEEPS the token on 429 and recovers the session on retry', async () => {
    sessionStorage.setItem(STORAGE_KEY_REFRESH, 'rt-1');
    let refreshCalls = 0;
    const fetchMock = vi.fn(async (url: string) => {
      if (String(url).includes('/api/refresh')) {
        refreshCalls += 1;
        // First attempt trips the rate limit, second succeeds.
        return refreshCalls === 1
          ? res(429, { error: 'rate limited' })
          : res(200, { access_token: 'jwt-1' });
      }
      return res(200, ME_OK); // /api/me
    });
    vi.stubGlobal('fetch', fetchMock);

    const ok = await useAuthStore.getState().loadFromStorage();

    expect(ok).toBe(true);
    expect(useAuthStore.getState().isAuthenticated).toBe(true);
    expect(useAuthStore.getState().jwt).toBe('jwt-1');
    // Token was never wiped by the transient 429.
    expect(sessionStorage.getItem(STORAGE_KEY_REFRESH)).toBe('rt-1');
    expect(refreshCalls).toBe(2);
  });

  it('never wipes the token even when all retries fail (persistent 429)', async () => {
    sessionStorage.setItem(STORAGE_KEY_REFRESH, 'rt-1');
    const fetchMock = vi.fn(async () => res(429, { error: 'rate limited' }));
    vi.stubGlobal('fetch', fetchMock);

    const ok = await useAuthStore.getState().loadFromStorage();

    expect(ok).toBe(false);
    expect(useAuthStore.getState().initialized).toBe(true);
    // Critical: the refresh token survives so the next reload re-establishes
    // the session without a fresh login (#1).
    expect(sessionStorage.getItem(STORAGE_KEY_REFRESH)).toBe('rt-1');
  }, 10_000);
});

/**
 * WP-F1 — Personal-edition passwordless local session (design §2, D3-A).
 * The client half is deliberately dumb: ask once, take a session if offered,
 * stay silent if refused. The security decision is entirely server-side, so
 * what matters here is that a refusal degrades to the login form without a
 * single visible error, and that the request carries the custom header that
 * forces a CORS preflight (§2.4.3).
 */
describe('tryLocalSession (WP-F1)', () => {
  it('establishes a session when the gateway offers one', async () => {
    const fetchMock = vi.fn(async (url: string) => {
      if (String(url).includes('/api/session/local')) {
        return res(200, { access_token: 'jwt-local', refresh_token: 'rt-local' });
      }
      return res(200, ME_OK); // /api/me
    });
    vi.stubGlobal('fetch', fetchMock);

    const ok = await useAuthStore.getState().tryLocalSession();

    expect(ok).toBe(true);
    expect(useAuthStore.getState().isAuthenticated).toBe(true);
    expect(useAuthStore.getState().jwt).toBe('jwt-local');
    expect(sessionStorage.getItem(STORAGE_KEY_REFRESH)).toBe('rt-local');
  });

  it('POSTs with the custom header that forces a CORS preflight', async () => {
    const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
      void init;
      if (String(url).includes('/api/session/local')) {
        return res(200, { access_token: 'jwt-local', refresh_token: 'rt-local' });
      }
      return res(200, ME_OK);
    });
    vi.stubGlobal('fetch', fetchMock);

    await useAuthStore.getState().tryLocalSession();

    const call = fetchMock.mock.calls.find((c) => String(c[0]).includes('/api/session/local'));
    expect(call).toBeDefined();
    const init = call?.[1] as RequestInit | undefined;
    expect(init?.method).toBe('POST');
    expect((init?.headers as Record<string, string>)['X-DuDuClaw-Local']).toBe('1');
  });

  it('stays quietly logged out when the gateway refuses (403)', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => res(403, { error: 'local auto-login unavailable' })));

    const ok = await useAuthStore.getState().tryLocalSession();

    expect(ok).toBe(false);
    expect(useAuthStore.getState().isAuthenticated).toBe(false);
    // No token written, nothing to clean up, no error to show the user.
    expect(sessionStorage.getItem(STORAGE_KEY_REFRESH)).toBeNull();
  });

  it('swallows a network failure rather than surfacing an error', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => { throw new Error('failed to fetch'); }));
    await expect(useAuthStore.getState().tryLocalSession()).resolves.toBe(false);
  });

  it('probes at most once per page load', async () => {
    const fetchMock = vi.fn(async () => res(403, { error: 'nope' }));
    vi.stubGlobal('fetch', fetchMock);

    expect(await useAuthStore.getState().tryLocalSession()).toBe(false);
    expect(await useAuthStore.getState().tryLocalSession()).toBe(false);
    expect(await useAuthStore.getState().tryLocalSession()).toBe(false);

    // A refusal is a property of the install, not a transient error — asking
    // again on every AuthGuard re-mount would be noise.
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });

  it('is what rescues a first visit with no stored token', async () => {
    // No refresh token in storage: previously an instant bounce to /login.
    const fetchMock = vi.fn(async (url: string) => {
      if (String(url).includes('/api/session/local')) {
        return res(200, { access_token: 'jwt-local', refresh_token: 'rt-local' });
      }
      return res(200, ME_OK);
    });
    vi.stubGlobal('fetch', fetchMock);

    const ok = await useAuthStore.getState().loadFromStorage();

    expect(ok).toBe(true);
    expect(useAuthStore.getState().isAuthenticated).toBe(true);
    expect(fetchMock.mock.calls.some((c) => String(c[0]).includes('/api/refresh'))).toBe(false);
  });

  it('leaves an ineligible install on the login form after loadFromStorage', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => res(403, { error: 'local auto-login unavailable' })));

    const ok = await useAuthStore.getState().loadFromStorage();

    expect(ok).toBe(false);
    expect(useAuthStore.getState().initialized).toBe(true);
    expect(useAuthStore.getState().isAuthenticated).toBe(false);
  });
});

describe('refresh (#1 — only 401/403 logs out)', () => {
  it('logs out on 401', async () => {
    sessionStorage.setItem(STORAGE_KEY_REFRESH, 'rt-1');
    useAuthStore.setState({ refreshToken: 'rt-1', jwt: 'old', isAuthenticated: true, user: ME_OK.user as never });
    vi.stubGlobal('fetch', vi.fn(async () => res(401, { error: 'bad token' })));

    await useAuthStore.getState().refresh();

    expect(useAuthStore.getState().isAuthenticated).toBe(false);
    expect(sessionStorage.getItem(STORAGE_KEY_REFRESH)).toBeNull();
    expect(mockWsClient.disconnect).toHaveBeenCalled();
  });

  it('keeps the session on 429 (no logout, token preserved)', async () => {
    sessionStorage.setItem(STORAGE_KEY_REFRESH, 'rt-1');
    useAuthStore.setState({ refreshToken: 'rt-1', jwt: 'old', isAuthenticated: true, user: ME_OK.user as never });
    vi.stubGlobal('fetch', vi.fn(async () => res(429, { error: 'rate limited' })));

    await useAuthStore.getState().refresh();

    expect(useAuthStore.getState().isAuthenticated).toBe(true);
    expect(sessionStorage.getItem(STORAGE_KEY_REFRESH)).toBe('rt-1');
    expect(mockWsClient.disconnect).not.toHaveBeenCalled();
  });
});


describe('department grant state', () => {
  it.each([
    { bindings: [], dept_grants: [], main_agent_access: false },
    {
      bindings: [{ user_id: 'u1', agent_name: 'support', access_level: 'viewer', bound_at: '' }],
      dept_grants: [{ department: 'support', groups: ['skills'] }],
      main_agent_access: true,
    },
  ])('accepts a minimal users.me user and replaces authority: %j', async (response) => {
    const user = { ...ME_OK.user, avatar_agent_id: 'agnes', department: 'sales' };
    const bindings = [{ user_id: 'u1', agent_name: 'agnes', access_level: 'owner' as const, bound_at: '' }];
    useAuthStore.setState({ isAuthenticated: true, jwt: 'jwt-1' });
    useAuthStore.getState().setUser(user as never, bindings, {
      dept_grants: [{ department: 'sales', groups: ['schedules'] }], main_agent_access: true,
    });
    mockWsClient.call.mockResolvedValueOnce({
      ...response,
      user: { id: 'u1', email: 'fallback@b.c', role: 'manager' },
    });

    await useAuthStore.getState().refreshMe();

    expect(useAuthStore.getState().user).toEqual({ ...user, role: 'manager' });
    expect(useAuthStore.getState().bindings).toBe(response.bindings);
    expect(useAuthStore.getState().deptGrants).toEqual(response.dept_grants);
    expect([...useAuthStore.getState().deptGroups]).toEqual(response.dept_grants.flatMap((grant) => grant.groups));
    expect(useAuthStore.getState().mainAgentAccess).toBe(response.main_agent_access);
  });

  it.each([
    null,
    { agents: [], tasks: [], events: [] },
    { user: null, bindings: [] },
    { user: 'u1', bindings: [] },
    { user: { ...ME_OK.user, id: 'another-user' }, bindings: [] },
    { user: { id: 'another-user', email: 'a@b.c', role: 'manager' }, bindings: [] },
    { user: { id: 'u1', email: 'a@b.c', role: 'unknown' }, bindings: [] },
    { user: { id: 'u1', email: 'a@b.c', role: 'manager' }, bindings: {} },
    { user: ME_OK.user },
    { user: ME_OK.user, bindings: {} },
    { user: { id: 'u1', role: 'admin' }, bindings: [] },
    { ...ME_OK, bindings: [{ user_id: 'u1', agent_name: 'agnes', access_level: 'owner' }] },
    { ...ME_OK, bindings: [{ user_id: 'u1', agent_name: 'agnes', access_level: 'admin', bound_at: '' }] },
  ])('preserves identity and bindings but clears authority for malformed users.me: %j', async (response) => {
    const bindings = [{ user_id: 'u1', agent_name: 'agnes', access_level: 'owner' as const, bound_at: '' }];
    useAuthStore.setState({ isAuthenticated: true, jwt: 'jwt-1' });
    useAuthStore.getState().setUser(ME_OK.user as never, bindings, {
      dept_grants: [{ department: 'sales', groups: ['schedules'] }], main_agent_access: true,
    });
    mockWsClient.call.mockResolvedValueOnce(response);
    await useAuthStore.getState().refreshMe();
    expect(useAuthStore.getState().user).toBe(ME_OK.user);
    expect(useAuthStore.getState().bindings).toBe(bindings);
    expect(useAuthStore.getState().deptGrants).toEqual([]);
    expect([...useAuthStore.getState().deptGroups]).toEqual([]);
    expect(useAuthStore.getState().mainAgentAccess).toBe(false);
  });

  it.each([null, {}, 'sales'])('treats non-array department grants as empty: %j', async (dept_grants) => {
    useAuthStore.setState({ isAuthenticated: true, user: ME_OK.user as never, jwt: 'jwt-1' });
    useAuthStore.getState().setUser(ME_OK.user as never, [], {
      dept_grants: [{ department: 'sales', groups: ['schedules'] }], main_agent_access: true,
    });
    mockWsClient.call.mockResolvedValueOnce({ ...ME_OK, dept_grants, main_agent_access: true });
    await useAuthStore.getState().refreshMe();
    expect(useAuthStore.getState().deptGrants).toEqual([]);
    expect([...useAuthStore.getState().deptGroups]).toEqual([]);
    expect(useAuthStore.getState().mainAgentAccess).toBe(false);
  });

  it.each([
    { department: 42, groups: ['skills'] },
    { department: '', groups: ['skills'] },
    { department: 'support', groups: null },
    { department: 'support', groups: 'skills' },
    { department: 'support', groups: ['skills', 42] },
  ])('drops all grant state without throwing for a malformed department grant: %j', (grant) => {
    const store = useAuthStore.getState();
    store.setUser(ME_OK.user as never, [], {
      dept_grants: [{ department: 'sales', groups: ['schedules'] }], main_agent_access: true,
    });
    expect(() => store.setUser(ME_OK.user as never, [], {
      dept_grants: [{ department: 'sales', groups: ['schedules'] }, grant], main_agent_access: true,
    } as never)).not.toThrow();
    expect(useAuthStore.getState().deptGrants).toEqual([]);
    expect([...useAuthStore.getState().deptGroups]).toEqual([]);
    expect(useAuthStore.getState().mainAgentAccess).toBe(false);
  });

  it.each([false, 'true', 1, null, undefined])('requires literal true for main-agent access: %j', (main_agent_access) => {
    useAuthStore.getState().setUser(ME_OK.user as never, [], { main_agent_access } as never);
    expect(useAuthStore.getState().mainAgentAccess).toBe(false);
  });

  it('loads grants from the authenticated users.me RPC', async () => {
    useAuthStore.setState({ isAuthenticated: true, user: ME_OK.user as never, jwt: 'jwt-1' });
    mockWsClient.call.mockResolvedValueOnce({
      ...ME_OK,
      dept_grants: [{ department: 'sales', groups: ['schedules', 'skills_install', 'future'] }],
      main_agent_access: true,
    });
    await useAuthStore.getState().refreshMe();
    expect(mockWsClient.call).toHaveBeenCalledWith('users.me');
    expect([...useAuthStore.getState().deptGroups]).toEqual(['schedules', 'skills_install']);
    expect(useAuthStore.getState().mainAgentAccess).toBe(true);
  });

  it.each(['absent', 'rejected'] as const)('clears RPC grant state when %s', async (result) => {
    useAuthStore.setState({ isAuthenticated: true, user: ME_OK.user as never, jwt: 'jwt-1' });
    useAuthStore.getState().setUser(ME_OK.user as never, [], {
      dept_grants: [{ department: 'sales', groups: ['schedules'] }], main_agent_access: true,
    });
    if (result === 'absent') mockWsClient.call.mockResolvedValueOnce(ME_OK);
    else mockWsClient.call.mockRejectedValueOnce(new Error('unavailable'));
    await useAuthStore.getState().refreshMe();
    expect([...useAuthStore.getState().deptGroups]).toEqual([]);
    expect(useAuthStore.getState().mainAgentAccess).toBe(false);
  });

  it('ignores an RPC response after logout', async () => {
    useAuthStore.setState({ isAuthenticated: true, user: ME_OK.user as never, jwt: 'jwt-1' });
    let resolve!: (value: unknown) => void;
    mockWsClient.call.mockReturnValueOnce(new Promise((done) => { resolve = done; }));
    const pending = useAuthStore.getState().refreshMe();
    useAuthStore.getState().logout();
    resolve({ ...ME_OK, dept_grants: [{ department: 'sales', groups: ['schedules'] }], main_agent_access: true });
    await pending;
    expect(useAuthStore.getState().user).toBeNull();
    expect([...useAuthStore.getState().deptGroups]).toEqual([]);
    expect(useAuthStore.getState().mainAgentAccess).toBe(false);
  });

  const grants = [
    { department: 'sales', groups: ['schedules', 'unknown'] },
    { department: 'support', groups: ['skills', 'schedules'] },
  ];

  it.each(['establishSession', 'refresh', 'loadFromStorage'] as const)(
    'parses grants and main-agent access through %s', async (method) => {
      sessionStorage.setItem(STORAGE_KEY_REFRESH, 'rt-1');
      useAuthStore.setState({ refreshToken: 'rt-1' });
      vi.stubGlobal('fetch', vi.fn(async (url: string) =>
        String(url).includes('/api/me')
          ? res(200, { ...ME_OK, dept_grants: grants, main_agent_access: true })
          : res(200, { access_token: 'jwt-1' })));
      if (method === 'establishSession') {
        await useAuthStore.getState().establishSession({ access_token: 'jwt-1', refresh_token: 'rt-1' });
      } else {
        await useAuthStore.getState()[method]();
      }
      expect(useAuthStore.getState().deptGrants).toEqual([
        { department: 'sales', groups: ['schedules'] },
        { department: 'support', groups: ['skills', 'schedules'] },
      ]);
      expect([...useAuthStore.getState().deptGroups].sort()).toEqual(['schedules', 'skills']);
      expect(useAuthStore.getState().mainAgentAccess).toBe(true);
    },
  );

  it('keeps grants when setUser omits me, but clears them for explicit empty me and logout', () => {
    const store = useAuthStore.getState();
    store.setUser(ME_OK.user as never, [], { dept_grants: grants, main_agent_access: true });
    expect(useAuthStore.getState().mainAgentAccess).toBe(true);
    store.setUser(ME_OK.user as never, []);
    expect([...useAuthStore.getState().deptGroups].sort()).toEqual(['schedules', 'skills']);
    expect(useAuthStore.getState().mainAgentAccess).toBe(true);
    store.setUser(ME_OK.user as never, [], {});
    expect([...useAuthStore.getState().deptGroups]).toEqual([]);
    expect(useAuthStore.getState().deptGrants).toEqual([]);
    expect(useAuthStore.getState().mainAgentAccess).toBe(false);
    store.setUser(ME_OK.user as never, [], { dept_grants: grants, main_agent_access: true });
    store.logout();
    expect([...useAuthStore.getState().deptGroups]).toEqual([]);
    expect(useAuthStore.getState().mainAgentAccess).toBe(false);
  });

  it('defaults absent fields when establishing a session', async () => {
    useAuthStore.getState().setUser(ME_OK.user as never, [], { dept_grants: grants, main_agent_access: true });
    vi.stubGlobal('fetch', vi.fn(async () => res(200, ME_OK)));
    await useAuthStore.getState().establishSession({ access_token: 'jwt-1', refresh_token: 'rt-1' });
    expect([...useAuthStore.getState().deptGroups]).toEqual([]);
    expect(useAuthStore.getState().mainAgentAccess).toBe(false);
  });
});


it('retains users.me org headcount and clears missing or malformed values', () => {
  const user = { id: 'org-admin', role: 'admin' } as never;
  useAuthStore.getState().setUser(user, [], { org_people_count: 2 });
  expect(useAuthStore.getState().orgPeopleCount).toBe(2);
  for (const org_people_count of [undefined, null, -1, 1.5, NaN]) {
    useAuthStore.getState().setUser(user, [], { org_people_count });
    expect(useAuthStore.getState().orgPeopleCount).toBeNull();
  }
});

describe('RM-255 sliding refresh rotation and logout', () => {
  const RT0 = `ddc_rt_11111111-1111-4111-8111-111111111111.0.${'a'.repeat(64)}`;
  const RT1 = `ddc_rt_11111111-1111-4111-8111-111111111111.1.${'b'.repeat(64)}`;

  const RT2 = RT1.replace('.1.', '.2.');
  const sharedKey = 'duduclaw-api-refresh-result:11111111-1111-4111-8111-111111111111';

  function publishFromSibling(refresh: string, access: string, expiresAt = Date.now() + 30_000) {
    localStorage.setItem(sharedKey, JSON.stringify({
      generation: parseApiRefreshParts(refresh)?.generation,
      expiresAt,
      tokens: { refresh, access },
    }));
  }

  it('adopts a sibling rotation under the lock before any broadcast arrives', async () => {
    sessionStorage.setItem(STORAGE_KEY_REFRESH, RT0);
    useAuthStore.setState({ refreshToken: RT0, jwt: 'jwt-0', isAuthenticated: true });
    const request = vi.fn(async (_name: string, callback: () => Promise<unknown>) => {
      publishFromSibling(RT1, 'jwt-1');
      return callback();
    });
    vi.stubGlobal('navigator', Object.assign(Object.create(navigator), { locks: { request } }));
    try {
      const fetchMock = vi.fn(async (_url: string) => res(200, ME_OK));
      vi.stubGlobal('fetch', fetchMock);
      await useAuthStore.getState().refresh();
      expect(request).toHaveBeenCalledWith('duduclaw-api-refresh:11111111-1111-4111-8111-111111111111', expect.any(Function));
      expect(fetchMock.mock.calls).toHaveLength(1);
      expect(String(fetchMock.mock.calls[0]?.[0])).toContain('/api/me');
      expect(useAuthStore.getState().jwt).toBe('jwt-1');
      expect(sessionStorage.getItem(STORAGE_KEY_REFRESH)).toBe(RT1);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('cannot roll back a newer tab rotation while /api/me is in flight', async () => {
    sessionStorage.setItem(STORAGE_KEY_REFRESH, RT0);
    useAuthStore.setState({ refreshToken: RT0, jwt: 'jwt-0', isAuthenticated: true });
    let finishMe!: (response: Response) => void;
    const waiting = new Promise<Response>((resolve) => { finishMe = resolve; });
    const fetchMock = vi.fn(async (url: string) =>
      url.includes('/api/refresh') ? res(200, { access_token: 'jwt-1', refresh_token: RT1 }) : waiting);
    vi.stubGlobal('fetch', fetchMock);
    const refreshing = useAuthStore.getState().refresh();
    await vi.waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(2));

    publishFromSibling(RT2, 'jwt-2');
    sessionStorage.setItem(STORAGE_KEY_REFRESH, RT2);
    useAuthStore.setState({ refreshToken: RT2, jwt: 'jwt-2' });
    finishMe(res(200, ME_OK));
    await refreshing;
    expect(useAuthStore.getState().jwt).toBe('jwt-2');
    expect(useAuthStore.getState().refreshToken).toBe(RT2);
    expect(sessionStorage.getItem(STORAGE_KEY_REFRESH)).toBe(RT2);
  });

  it('restores using the latest sibling generation when the earlier /api/me finishes late', async () => {
    sessionStorage.setItem(STORAGE_KEY_REFRESH, RT0);
    let finishMe!: (response: Response) => void;
    const waiting = new Promise<Response>((resolve) => { finishMe = resolve; });
    const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
      if (url.includes('/api/refresh')) return res(200, { access_token: 'jwt-1', refresh_token: RT1 });
      const headers = new Headers(init?.headers);
      return headers.get('Authorization') === 'Bearer jwt-1' ? waiting : res(200, ME_OK);
    });
    vi.stubGlobal('fetch', fetchMock);
    const restoring = useAuthStore.getState().loadFromStorage();
    await vi.waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(2));

    publishFromSibling(RT2, 'jwt-2');
    finishMe(res(200, ME_OK));
    expect(await restoring).toBe(true);
    expect(useAuthStore.getState().jwt).toBe('jwt-2');
    expect(useAuthStore.getState().refreshToken).toBe(RT2);
    expect(sessionStorage.getItem(STORAGE_KEY_REFRESH)).toBe(RT2);
    expect(fetchMock.mock.calls.filter(([url]) => url.includes('/api/refresh'))).toHaveLength(1);
  });

  it('does not replay or revoke a sibling family when its faster rotation handoff has expired', async () => {
    sessionStorage.setItem(STORAGE_KEY_REFRESH, RT0);
    useAuthStore.setState({ refreshToken: RT0, jwt: 'jwt-0', isAuthenticated: true });
    publishFromSibling(RT1, 'jwt-1', Date.now() - 1);
    const fetchMock = vi.fn(async () => res(200, ME_OK));
    vi.stubGlobal('fetch', fetchMock);
    await useAuthStore.getState().refresh();
    expect(useAuthStore.getState().isAuthenticated).toBe(false);
    expect(fetchMock.mock.calls).toHaveLength(0);
  });

  it('accepts password-change tokens after same-family rotation and rejects a departed account', () => {
    const replacement = { access_token: 'replacement-jwt', refresh_token: RT0.replace('11111111-1111-4111-8111-111111111111', '33333333-3333-4333-8333-333333333333') };
    useAuthStore.setState({ refreshToken: RT1, jwt: 'jwt-1', isAuthenticated: true });
    sessionStorage.setItem(STORAGE_KEY_REFRESH, RT1);
    const authAttempt = useAuthStore.getState().authAttempt;
    expect(useAuthStore.getState().replaceSessionTokens(replacement, RT0, authAttempt)).toBe(true);
    expect(useAuthStore.getState().jwt).toBe(replacement.access_token);
    expect(sessionStorage.getItem(STORAGE_KEY_REFRESH)).toBe(replacement.refresh_token);
    expect(useAuthStore.getState().replaceSessionTokens(
      { access_token: 'late-access', refresh_token: RT2 }, RT0, authAttempt,
    )).toBe(false);
    expect(useAuthStore.getState().jwt).toBe(replacement.access_token);
  });

  it('renews a five-minute access token one minute before expiry', async () => {
    vi.useFakeTimers();
    try {
      const exp = Math.floor(Date.now() / 1000) + 300;
      const access = `header.${btoa(JSON.stringify({ exp }))}.signature`;
      const fetchMock = vi.fn(async (url: string) => {
        if (url.includes('/api/refresh')) return res(200, { access_token: 'renewed', refresh_token: RT2 });
        return res(200, ME_OK);
      });
      vi.stubGlobal('fetch', fetchMock);
      useAuthStore.setState({ refreshToken: RT0, jwt: 'jwt-0', isAuthenticated: true });
      expect(useAuthStore.getState().replaceSessionTokens({ access_token: access, refresh_token: RT1 }, RT0)).toBe(true);
      await vi.advanceTimersByTimeAsync(238_000);
      expect(fetchMock).not.toHaveBeenCalled();
      await vi.advanceTimersByTimeAsync(2_000);
      expect(fetchMock.mock.calls.some(([url]) => url.includes('/api/refresh'))).toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it('parses opaque ddc_rt_ family and generation and rejects malformed inputs', () => {
    expect(parseApiRefreshParts(RT0)).toEqual({
      familyId: '11111111-1111-4111-8111-111111111111',
      generation: 0,
    });
    expect(parseApiRefreshParts('eyJhbGciOiJIUzI1NiJ9.payload.sig')).toBeNull();
    expect(parseApiRefreshParts('ddc_rt_missing_dots')).toBeNull();
    expect(parseApiRefreshParts('ddc_rt_id.-1.mac')).toBeNull();
    expect(parseApiRefreshParts(null)).toBeNull();
  });

  it('persists rotated refresh_token on refresh() and sends web/1.90 client hint', async () => {
    sessionStorage.setItem(STORAGE_KEY_REFRESH, RT0);
    useAuthStore.setState({
      refreshToken: RT0,
      jwt: 'jwt-0',
      isAuthenticated: true,
      user: ME_OK.user as never,
    });
    const fetchMock = vi.fn(async (url: string, _init?: RequestInit) => {
      void _init;
      if (String(url).includes('/api/refresh')) {
        return res(200, { access_token: 'jwt-1', refresh_token: RT1 });
      }
      return res(200, ME_OK);
    });
    vi.stubGlobal('fetch', fetchMock);

    await useAuthStore.getState().refresh();

    expect(useAuthStore.getState().jwt).toBe('jwt-1');
    expect(useAuthStore.getState().refreshToken).toBe(RT1);
    expect(sessionStorage.getItem(STORAGE_KEY_REFRESH)).toBe(RT1);
    const refreshCall = fetchMock.mock.calls.find((c) => String(c[0]).includes('/api/refresh'));
    expect(refreshCall).toBeDefined();
    const headers = (refreshCall?.[1] as RequestInit | undefined)?.headers as Record<string, string>;
    expect(headers['X-DuDuClaw-Client']).toBe('web/1.90');
  });

  it('persists rotated refresh_token during loadFromStorage()', async () => {
    sessionStorage.setItem(STORAGE_KEY_REFRESH, RT0);
    const fetchMock = vi.fn(async (url: string, _init?: RequestInit) => {
      void _init;
      if (String(url).includes('/api/refresh')) {
        return res(200, { access_token: 'jwt-1', refresh_token: RT1 });
      }
      return res(200, ME_OK);
    });
    vi.stubGlobal('fetch', fetchMock);

    const ok = await useAuthStore.getState().loadFromStorage();

    expect(ok).toBe(true);
    expect(useAuthStore.getState().refreshToken).toBe(RT1);
    expect(sessionStorage.getItem(STORAGE_KEY_REFRESH)).toBe(RT1);
  });

  it('calls POST /api/logout on non-cookie logout and clears storage', async () => {
    sessionStorage.setItem(STORAGE_KEY_REFRESH, RT0);
    useAuthStore.setState({
      refreshToken: RT0,
      jwt: 'jwt-0',
      isAuthenticated: true,
      user: ME_OK.user as never,
    });
    const fetchMock = vi.fn(async (_url: string, _init?: RequestInit) => {
      void _url;
      void _init;
      return res(200, { revoked: true });
    });
    vi.stubGlobal('fetch', fetchMock);

    await useAuthStore.getState().logout();

    expect(useAuthStore.getState().isAuthenticated).toBe(false);
    expect(sessionStorage.getItem(STORAGE_KEY_REFRESH)).toBeNull();
    const logoutCall = fetchMock.mock.calls.find((c) => String(c[0]).includes('/api/logout'));
    expect(logoutCall).toBeDefined();
    const init = logoutCall?.[1] as RequestInit | undefined;
    expect(init?.method).toBe('POST');
    expect(JSON.parse(String(init?.body))).toEqual({ refresh_token: RT0 });
  });
});
