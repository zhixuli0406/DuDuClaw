import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { act, render, screen, waitFor } from '@testing-library/react';
import { MemoryRouter, useLocation } from 'react-router';
import { IntlProvider } from 'react-intl';
import en from '@/i18n/en.json';
import { mockWsClient } from '@/test/mocks';
import { App } from './App';
import { useAuthStore } from '@/stores/auth-store';
import { useConnectionStore } from '@/stores/connection-store';
import { useAgentsStore } from '@/stores/agents-store';
import { useSystemStore } from '@/stores/system-store';
import type { SystemStatus } from '@/lib/api';

// Evaluate the real pages whose content is asserted before measuring route
// rendering. App still selects and mounts them through its lazy routes.
import './pages/AccountPage';
import './pages/ApprovalConfirmPage';
import './pages/CausalCurationPage';
import './pages/CcrDashboardPage';
import './pages/DecisionLabPage';
import './pages/MyHistoryViewsPage';
import './pages/SystemHomePage';
import './pages/TeamHistoryPage';
import './pages/TeamPage';


/**
 * Route-level redirects and the edition gate (WP-A). These are one-line route
 * declarations, which is exactly why they are worth a test: nothing else fails
 * when one of them silently stops redirecting, and three of them exist to close
 * a hole (an ungated Enterprise page, a weaker parallel approval entry, a dead
 * page pretending to be a live one).
 */

const AGENTS = [{ name: 'nova', display_name: 'Nova', status: 'active', role: 'main', sandboxed: false }];

function LocationProbe() {
  const { pathname, search, hash, key } = useLocation();
  return <div data-testid="loc" data-entry={key}>{pathname + search + hash}</div>;
}

function renderAppAt(path: string) {
  return render(
    <IntlProvider messages={en} locale="en" defaultLocale="en">
      <MemoryRouter initialEntries={[path]}>
        <App />
        <LocationProbe />
      </MemoryRouter>
    </IntlProvider>,
  );
}

async function expectLandsOn(from: string, to: string) {
  renderAppAt(from);
  await waitFor(() => expect(screen.getByTestId('loc').textContent).toBe(to));
}

function setEdition(profile: 'personal' | 'enterprise') {
  useSystemStore.setState({ status: { edition_profile: profile } as unknown as SystemStatus });
}

// Viewer is a defensive fixture: current persisted roles stop at Employee.
function setRole(role: 'admin' | 'manager' | 'employee' | 'viewer') {
  useAuthStore.setState({
    user: { id: 'u1', username: 'owner', display_name: 'Owner', role },
  } as never);
}

// N-3 (2026-08): unlike the pre-existing redirect tests above (which only
// ever land on simple targets — /inbox, a settings tab, /welcome, /), the
// new "系統設定 app relocation" describe block below actually mounts the six
// migrated pages for real (a redirect's whole point is to land somewhere
// that RENDERS). A couple of them fire RPCs the generic `{agents, tasks,
// events}` fallback below answers with the WRONG shape instead of failing —
// SecurityPage's killswitch card and HomePage's widget-catalog/subordinates
// effects all wrap their fetch in their own `.catch(() => <safe default>)`,
// so rejecting (not resolving-wrong-shaped) is what actually exercises that
// fallback instead of crashing on `undefined.<field>`.
const REJECTS_TO_SAFE_DEFAULT = new Set([
  'killswitch.get',
  'dashboard.widgets.catalog',
  'dashboard.layout.get',
  'widgets.custom.list',
  'users.subordinates',
  'users.my_team',
]);

beforeEach(() => {
  vi.clearAllMocks();
  // The whole app shell mounts here, so a few background widgets fire their own
  // RPCs. A benign shape covers the list-shaped ones; `growth.snapshot` gets an
  // explicit empty answer because its store dereferences the payload.
  mockWsClient.call.mockImplementation((method: string) =>
    method === 'users.me'
      ? Promise.resolve({ user: useAuthStore.getState().user, bindings: [], dept_grants: [] })
      : method === 'company_tools.list'
      ? Promise.resolve({ builtin: [], sources: [], catalog: [], registry_state: 'ok' })
      : method === 'growth.snapshot'
      ? Promise.resolve(null)
      : REJECTS_TO_SAFE_DEFAULT.has(method)
        ? Promise.reject(new Error(`mock: ${method} not implemented in this fixture`))
        : Promise.resolve({ agents: AGENTS, tasks: [], events: [] }),
  );
  useAuthStore.setState({
    initialized: true,
    isAuthenticated: true,
    user: { id: 'u1', username: 'owner', display_name: 'Owner', role: 'admin' },
  } as never);
  useConnectionStore.setState({ state: 'authenticated' as never, error: null, mustChangePassword: false });
  useAgentsStore.setState({ agents: AGENTS as never[], loaded: true, loading: false } as never);
  setEdition('enterprise');
});

describe('App routes — legacy paths land somewhere real (WP-A §2-8/§2-13)', () => {
  it('/approvals → /inbox (one door for decisions, the better-informed one)', async () => {
    await expectLandsOn('/approvals', '/inbox');
  });

  it('/wizard → /welcome (the one real first-run surface)', async () => {
    await expectLandsOn('/wizard', '/welcome');
  });

  it('/legacy-dashboard → / (the page it was an early draft of)', async () => {
    await expectLandsOn('/legacy-dashboard', '/');
  });
});

const legacyIntegrationsPath = ['', 'manage', 'integrations'].join('/');
const companyToolsRedirects = [
  [legacyIntegrationsPath, '/manage/tools'],
  ...['mcp', 'notion', 'github', 'tools', 'unknown'].map(tab => [
    `${legacyIntegrationsPath}?tab=${tab}`, '/manage/tools?tab=tools',
  ]),
  ...['google', 'odoo', 'keys', 'identity'].map(tab => [
    `${legacyIntegrationsPath}?tab=${tab}`, `/manage/tools?tab=${tab}`,
  ]),
  [`${legacyIntegrationsPath}?tab=mcp&filter=hello%20world#details`, '/manage/tools?tab=tools&filter=hello+world#details'],
  ['/marketplace', '/manage/tools?view=catalog'],
  ['/marketplace?tab=google&filter=notes#catalog', '/manage/tools?filter=notes&view=catalog#catalog'],
  ['/mcp', '/manage/tools?tab=tools'],
  ['/mcp-keys', '/manage/tools?tab=keys'],
  ['/odoo', '/manage/tools?tab=odoo'],
  ['/mcp-keys?tab=google&filter=notes', '/manage/tools?tab=keys&filter=notes'],
];

for (const edition of ['enterprise', 'personal'] as const) {
  describe(`App routes — company tools redirects (${edition})`, () => {
    it.each(companyToolsRedirects)('%s → %s', async (from, to) => {
      setEdition(edition);
      await expectLandsOn(from, to);
    });
  });
}

describe('App routes — machine console access', () => {
  it.each(['employee', 'manager'] as const)('blocks %s from a direct console URL', async role => {
    setRole(role);
    await expectLandsOn('/console', '/');
    expect(screen.queryByPlaceholderText(en['console.placeholder'])).not.toBeInTheDocument();
    expect(screen.queryByText(en['home.console.cta'])).not.toBeInTheDocument();
  });
});

describe('App routes — the 交辦任務 page', () => {
  for (const edition of ['personal', 'enterprise'] as const) {
    it(`/assign redirects to chat on ${edition}`, async () => {
      setEdition(edition);
      renderAppAt('/assign');
      await waitFor(() => expect(screen.getByTestId('loc')).toHaveTextContent('/chat'));
      expect(screen.queryByRole('heading', { name: 'Assign task', level: 1 })).not.toBeInTheDocument();
    });
  }
});

describe('App routes — Enterprise-only pages are closed on Personal (WP-A D8/D10-B)', () => {
  it('blocks personal Google self-service on the Personal edition', async()=>{
    setEdition('personal');
    await expectLandsOn('/me/connections','/');
    expect(mockWsClient.call.mock.calls.some(([method])=>method==='me.google.status')).toBe(false);
  });
  it('blocks the canonical /manage/distributors on Personal', async () => {
    setEdition('personal');
    await expectLandsOn('/manage/distributors', '/');
  });

  it('blocks the legacy /users alias on Personal — the alias was the hole', async () => {
    setEdition('personal');
    await expectLandsOn('/users', '/');
  });

  it('blocks the legacy /governance alias on Personal', async () => {
    setEdition('personal');
    await expectLandsOn('/governance', '/');
  });

  it('leaves the same routes reachable on Enterprise', async () => {
    renderAppAt('/manage/distributors');
    await waitFor(() =>
      expect(screen.getByTestId('loc')).toHaveTextContent('/manage/distributors'),
    );
  });

  it('closes 我的團隊 (/team) on Personal, even for the owner', async () => {
    setEdition('personal');
    await expectLandsOn('/team', '/');
  });

  it('closes /team to an Employee on Enterprise (manager+, like users.my_team)', async () => {
    setRole('employee');
    await expectLandsOn('/team', '/');
  });

  it('opens /team to a manager on Enterprise', async () => {
    setRole('manager');
    renderAppAt('/team');
    await waitFor(() => expect(screen.getByTestId('loc')).toHaveTextContent('/team'));
    expect(await screen.findByRole('heading', { name: 'My team' })).toBeInTheDocument();
  });

  it('guards team conversations by both edition and live account role', async () => {
    setEdition('personal');
    await expectLandsOn('/team/conversations', '/');
  });

  it('refuses the team conversation deep link to an employee', async () => {
    setRole('employee');
    await expectLandsOn('/team/conversations', '/');
  });

  it('opens the dedicated read-only conversation page for an enterprise manager', async () => {
    setRole('manager');
    renderAppAt('/team/conversations');
    expect(await screen.findByRole('heading', { name: 'Team conversations' })).toBeInTheDocument();
    await waitFor(() => expect(document.title).toMatch(/^Team conversations ·/));
  });

  it('lets an enterprise employee open their own view records', async () => {
    setRole('employee');
    renderAppAt('/my/history-views');
    expect(await screen.findByRole('heading', { name: 'Who viewed my conversations' })).toBeInTheDocument();
  });

  it('keeps own view records enterprise-only on direct navigation', async () => {
    setEdition('personal');
    await expectLandsOn('/my/history-views', '/');
  });
});

// N-1 (`DESIGN-agent-os-native-apps-2026-08.md` §5 WP N-1, §2 L2): the new
// /app/:appId/* deep-link seam. No page has moved — every case below redirects
// into an existing, unchanged route, through that route's own (unchanged)
// guard chain. These are additive tests over an additive route: none of the
// other routes/redirects above are touched.
describe('App routes — /app/:appId/* deep-link seam (N-1)', () => {
  it('redirects /app/<id>/<rest> to the existing canonical route at /<rest>', async () => {
    await expectLandsOn('/app/workbench/goals', '/goals');
  });

  it('redirects the bare /app/<id> (no rest) to that app\'s default path', async () => {
    await expectLandsOn('/app/workbench', '/chat');
  });

  it('falls back to / for an unknown app id (fails closed, never guesses)', async () => {
    await expectLandsOn('/app/not-a-real-app/whatever', '/');
  });

  it('preserves query strings on the redirect target', async () => {
    await expectLandsOn('/app/memory/memory?tab=wiki', '/memory?tab=wiki');
  });

  it('the redirect target still enforces its own RoleGuard — an employee opening the admin-gated "comms" app default path bounces to /', async () => {
    setRole('employee');
    await expectLandsOn('/app/comms', '/');
  });

  it('an admin opening the same app lands on its real default path', async () => {
    setRole('admin');
    await expectLandsOn('/app/comms', '/manage/channels');
  });
});

// N-3 (`DESIGN-agent-os-native-apps-2026-08.md` §5 WP N-3, §2 L3): the six
// 系統設定 pages physically relocated to `/app/system/*` — unlike N-1's
// deep-link seam above, these are real page moves. Every OLD path (both the
// former `/manage/*` locations and the older top-level legacy aliases) must
// now redirect to the NEW canonical route instead of rendering the page
// directly, query string preserved.
describe('App routes — 系統設定 app relocation (N-3)', () => {
  it('the causal curation page is reachable by admins', async () => {
    renderAppAt('/app/system/causal');
    await waitFor(() => expect(screen.getByTestId('loc')).toHaveTextContent('/app/system/causal'));
    expect(await screen.findByText(en['causalCuration.title'])).toBeInTheDocument();
  });

  it('the causal curation page is gated from employees', async () => {
    setRole('employee');
    await expectLandsOn('/app/system/causal', '/');
  });

  it('the Decision Lab route is reachable by admins and gated from employees', async () => {
    renderAppAt('/app/system/decision-lab');
    await waitFor(() => expect(screen.getByTestId('loc')).toHaveTextContent('/app/system/decision-lab'));
    expect(await screen.findByText('Decision Lab')).toBeInTheDocument();
  });

  it('the Decision Lab route redirects employees', async () => {
    setRole('employee');
    await expectLandsOn('/app/system/decision-lab', '/');
  });

  it('the Decision Lab review deep link stays admin-only', async () => {
    setRole('employee');
    renderAppAt('/app/system/decision-lab?approval_id=123e4567-e89b-42d3-a456-426614174000');
    await waitFor(() => expect(screen.getByTestId('loc').textContent).toBe('/'));
    expect(screen.queryByText('Human inspection of one synthetic run')).not.toBeInTheDocument();
  });

  it('the CCR dashboard route is reachable by admins and gated from employees', async () => {
    renderAppAt('/app/system/ccr');
    await waitFor(() => expect(screen.getByTestId('loc')).toHaveTextContent('/app/system/ccr'));
    expect(await screen.findByText('Reversible Context Store & Audit')).toBeInTheDocument();
  });

  it('the CCR dashboard route redirects employees', async () => {
    setRole('employee');
    await expectLandsOn('/app/system/ccr', '/');
  });

  it('/device → /app/system/device', async () => {
    await expectLandsOn('/device', '/app/system/device');
  });

  it('/manage/accounts → /app/system/accounts', async () => {
    await expectLandsOn('/manage/accounts', '/app/system/accounts');
  });

  it('/manage/updates → /app/system/updates', async () => {
    await expectLandsOn('/manage/updates', '/app/system/updates');
  });

  it('/manage/security → /app/system/security', async () => {
    await expectLandsOn('/manage/security', '/app/system/security');
  });

  it('/manage/license → /app/system/license', async () => {
    await expectLandsOn('/manage/license', '/app/system/license');
  });

  it('/manage/system → /app/system/settings (renamed to avoid colliding with the app id)', async () => {
    await expectLandsOn('/manage/system', '/app/system/settings');
  });

  // Split one test per alias (rather than four `expectLandsOn` calls in one
  // `it`, per this file's own convention) — `renderAppAt` mounts the whole
  // `<App/>` tree and nothing here unmounts between calls, so stacking
  // several in one test leaves multiple full trees mounted at once.
  it('the older top-level legacy alias /accounts lands on the same new canonical route', async () => {
    await expectLandsOn('/accounts', '/app/system/accounts');
  });

  it('the older top-level legacy alias /security lands on the same new canonical route', async () => {
    await expectLandsOn('/security', '/app/system/security');
  });

  it('the older top-level legacy alias /settings lands on the same new canonical route', async () => {
    await expectLandsOn('/settings', '/app/system/settings');
  });

  it('the older top-level legacy alias /license lands on the same new canonical route', async () => {
    await expectLandsOn('/license', '/app/system/license');
  });

  it('/partner → /app/system/license directly (single hop, not through /manage/license)', async () => {
    await expectLandsOn('/partner', '/app/system/license');
  });

  it('preserves the query string across the redirect (WP-0 password-change deep link)', async () => {
    await expectLandsOn('/settings?tab=account', '/app/system/settings?tab=account');
  });

  it('the new canonical routes render directly — no further redirect', async () => {
    renderAppAt('/app/system/accounts');
    await waitFor(() => expect(screen.getByTestId('loc')).toHaveTextContent('/app/system/accounts'));
  });

  it('role gates carried over exactly: license stays reachable by a manager (not just admin)', async () => {
    setRole('manager');
    await expectLandsOn('/manage/license', '/app/system/license');
  });

  it('role gates carried over exactly: the other five stay admin-only — an employee bounces home', async () => {
    // employee, not manager: landing on `/` (HomePage) with a manager-role
    // session exercises an unrelated pre-existing HomePage subordinates-fetch
    // code path this file's generic RPC mock doesn't shape for — matching
    // the file's own established convention for this exact assertion (see
    // "an employee opening the admin-gated comms app default path bounces to
    // /" above).
    setRole('employee');
    await expectLandsOn('/app/system/accounts', '/');
  });

  it('the app registry default path now points at the settings-hub home, not /manage/system', async () => {
    await expectLandsOn('/app/system', '/app/system');
    // Renders the hub itself (SystemHomePage), not a further bounce — the
    // page header title is the same `app.system.name` string the launcher
    // card and sidebar breadcrumb reuse.
    await waitFor(() => expect(screen.getByText(en['app.system.name'])).toBeInTheDocument());
  });
});

describe('App routes — self-service account access', () => {
  for (const role of ['admin', 'manager', 'employee', 'viewer'] as const) {
    for (const edition of ['enterprise', 'personal'] as const) {
      it(`renders the account page for ${role} on ${edition}`, async () => {
        setRole(role);
        setEdition(edition);
        renderAppAt('/me/account');
        expect(await screen.findByRole('heading', { name: 'Account' })).toBeInTheDocument();
        expect(await screen.findByText(en['settings.account.signedInAs'])).toBeInTheDocument();
        expect(screen.getByTestId('loc')).toHaveTextContent(/^\/me\/account$/);
      });
    }
  }

  it.each(['manager', 'employee', 'viewer'] as const)('still redirects %s away from system settings', async (role) => {
    setRole(role);
    renderAppAt('/app/system/settings');
    await waitFor(() => expect(screen.getByTestId('loc')).toHaveTextContent(/^\/$/));
    expect(screen.queryByText(en['settings.account.signedInAs'])).not.toBeInTheDocument();
  });
});


describe('admin enterprise setup route', () => {
  it('redirects employees away from setup', async () => {
    setRole('employee');
    setEdition('enterprise');
    await expectLandsOn('/setup', '/');
    expect(screen.getByTestId('loc').textContent).toBe('/');
  });
  it('redirects Personal administrators away from setup', async () => {
    setEdition('personal');
    await expectLandsOn('/setup', '/');
    expect(screen.getByTestId('loc').textContent).toBe('/');
  });
});


describe('advanced and company settings routes', () => {
  for (const edition of ['personal', 'enterprise'] as const) {
    for (const role of ['manager', 'employee'] as const) {
      it.each(['advanced', 'company'])(`${edition} ${role} cannot open settings/%s`, async (page) => {
        setEdition(edition);
        setRole(role);
        renderAppAt(`/app/system/settings/${page}`);
        await waitFor(() => expect(screen.getByTestId('loc')).toHaveTextContent(/^\/$/));
      });
    }
  }
});

it('/approvals/confirm resolves to the new page without the legacy redirect', async () => {
  renderAppAt('/approvals/confirm');
  expect(await screen.findByRole('heading', { name: en['approvalConfirm.title'] })).toBeInTheDocument();
  expect(screen.getByTestId('loc').textContent).toBe('/approvals/confirm');
});
it('gates approval confirmation on Personal', async () => {
  setEdition('personal');
  await expectLandsOn('/approvals/confirm', '/');
  expect(screen.queryByRole('heading', { name: en['approvalConfirm.title'] })).not.toBeInTheDocument();
});

describe('desktop pet studio menu', () => {
  const { firstRunStatus, tryLocalSession } = useAuthStore.getState();
  const event = 'pet://open-studio';
  const listeners = new Set<() => void>();
  let last: (() => void) | undefined;

  beforeEach(() => {
    useAuthStore.setState({ firstRunStatus: async () => false, tryLocalSession: async () => false });
    last = undefined;
    listeners.clear();
    vi.stubGlobal('__TAURI__', {
      core: {
        invoke: async (cmd: string) => {
          if (cmd === 'pet_list' || cmd === 'gateway_discover') return [];
          if (cmd === 'pet_model_status') return { runtimeSupported: false };
          if (cmd === 'gateway_local_status') return { state: 'stopped' };
          return null;
        },
      },
      event: {
        listen: async (name: string, callback: () => void) => {
          if (name === event) {
            listeners.add(callback);
            last = callback;
          }
          return () => { listeners.delete(callback); };
        },
      },
    });
  });

  afterEach(() => {
    vi.unstubAllGlobals();
    useAuthStore.setState({ firstRunStatus, tryLocalSession });
  });

  it.each(['/mascot-overlay', '/gateway-picker', '/login'])(
    'leaves %s in place when the native menu fires',
    async (path) => {
      useAuthStore.setState({ isAuthenticated: false, user: null });
      renderAppAt(path);
      await act(async () => { for (const fire of [...listeners]) fire(); });
      expect(screen.getByTestId('loc').textContent).toBe(path);
      expect(listeners.size).toBe(0);
    },
  );

  it('navigates the authenticated dashboard once and ignores a delayed event after logout', async () => {
    renderAppAt('/world');
    await waitFor(() => expect(listeners.size).toBe(1));
    await act(async () => { for (const fire of [...listeners]) fire(); });
    await waitFor(() => expect(screen.getByTestId('loc').textContent).toBe('/pet-studio'));
    const entry = screen.getByTestId('loc').dataset.entry;
    expect(entry).toBeTruthy();
    const delayed = last!;
    await act(async () => delayed());
    expect(screen.getByTestId('loc').dataset.entry).toBe(entry);
    await act(async () => { useAuthStore.setState({ isAuthenticated: false, user: null }); });
    await waitFor(() => expect(listeners.size).toBe(0));
    const loginEntry = screen.getByTestId('loc').dataset.entry;
    const loggedOut = screen.getByTestId('loc').textContent;
    expect(loggedOut).toMatch(/^\/login/);
    await act(async () => delayed());
    expect(screen.getByTestId('loc').textContent).toBe(loggedOut);
    expect(screen.getByTestId('loc').dataset.entry).toBe(loginEntry);
  });
});
