import { describe, it, expect, beforeEach, vi } from 'vitest';
import { render, screen } from '@testing-library/react';
import { MemoryRouter, Routes, Route } from 'react-router';
import { IntlProvider } from 'react-intl';
import '@/test/mocks';
import en from '@/i18n/en.json';
import { useAuthStore } from '@/stores/auth-store';
import { useSystemStore } from '@/stores/system-store';
import { ManageShell } from './ManageShell';
import { manageAdvancedNav, allManageNav } from './nav-model';

/** Render ManageShell with a real nested-route tree (NavLink + Outlet need it —
 *  Zone D is real routing, not `?tab=`, per WP4.1).
 *
 * N-3 (2026-08, `DESIGN-agent-os-native-apps-2026-08.md` §5 WP N-3) relocated
 * five `allManageNav` entries (帳戶與登入 / 系統更新 / 安全 / 授權 / 設定) out
 * of `/manage/*` entirely, into the 系統設定 app — their `to` no longer
 * starts with `/manage/`. ManageShell itself still renders them as rail rows
 * (that part of this fixture, and every test asserting on rail LABELS/order,
 * is unaffected — see the tests below); what changes is that clicking one now
 * navigates the viewer OUT of this shell, so there is no `/manage/*` child
 * page left to mock a route for. Only items still living under `/manage/*`
 * get a stub `<Route>` here. */
function renderManage(initialPath: string) {
  return render(
    <IntlProvider messages={en} locale="en" defaultLocale="en">
      <MemoryRouter initialEntries={[initialPath]}>
        <Routes>
          <Route path="/" element={<div>Home page</div>} />
          <Route path="manage" element={<ManageShell />}>
            {allManageNav
              .filter((item) => item.to.startsWith('/manage/'))
              .map((item) => (
                <Route
                  key={item.to}
                  path={item.to.replace('/manage/', '')}
                  element={<div>{item.to} page</div>}
                />
              ))}
          </Route>
        </Routes>
      </MemoryRouter>
    </IntlProvider>,
  );
}

beforeEach(() => {
  vi.clearAllMocks();
  useAuthStore.setState({
    user: { display_name: 'Boss', role: 'admin' } as never,
    bindings: [],
  } as never);
  useSystemStore.setState({ status: { edition_profile: 'enterprise' } as never });
});

describe('ManageShell management rail', () => {
  it('renders management entries with the Enterprise setup checklist', () => {
    renderManage('/manage/channels');
    const links = screen
      .getAllByRole('link')
      .map((el) => el.textContent?.trim())
      .filter(Boolean);
    expect(links).toEqual([
      en['manage.channels'],
      en['manage.tools'],
      en['manage.accounts'],
      en['manage.updates'],
      en['setup.title'],
      en['manage.advanced'],
    ]);
    // The former group labels are gone with the grouping itself.
    expect(screen.queryByText('Operations')).not.toBeInTheDocument();
    expect(screen.queryByText('Billing & licensing')).not.toBeInTheDocument();
  });

  it.each(['enterprise', 'personal'] as const)('opens company tools in the management rail on %s', edition => {
    useSystemStore.setState({ status: { edition_profile: edition } as never });
    renderManage('/manage/tools');
    const link = screen.getByRole('link', { name: edition === 'personal' ? en['companyTools.personalTitle'] : en['manage.tools'] });
    expect(link).toHaveAttribute('href', '/manage/tools');
    expect(link).toHaveAttribute('aria-current', 'page');
    expect(screen.getByText('/manage/tools page')).toBeInTheDocument();
    expect(screen.queryByRole('link', { name: en['manage.integrations'] })).not.toBeInTheDocument();
  });

  it('unfolds the 進階設定 sub-list, and keeps 進階設定 lit, inside that subtree', () => {
    renderManage('/manage/billing');
    // Every folded surface is reachable from the rail once you are inside it.
    for (const item of manageAdvancedNav) {
      const label = en[item.label as keyof typeof en] as string;
      expect(screen.getByRole('link', { name: label })).toBeInTheDocument();
    }
    // The parent row stays highlighted so you can see where you are.
    const parent = screen.getByRole('link', { name: en['manage.advanced'] });
    expect(parent.className).toContain('bg-surface-selected');
  });

  it('keeps advanced entries folded outside the 進階設定 subtree', () => {
    renderManage('/manage/channels');
    expect(screen.queryByRole('link', { name: en['manage.billing'] })).not.toBeInTheDocument();
    expect(screen.queryByRole('link', { name: en['manage.system'] })).not.toBeInTheDocument();
  });

  it('marks the active route with aria-current and the selected-surface class', () => {
    renderManage('/manage/channels');
    const active = screen.getByRole('link', { name: en['manage.channels'] });
    expect(active).toHaveAttribute('aria-current', 'page');
    expect(active.className).toContain('bg-surface-selected');

    const inactive = screen.getByRole('link', { name: en['manage.tools'] });
    expect(inactive).not.toHaveAttribute('aria-current', 'page');
    expect(inactive.className).toContain('text-muted-foreground');
  });

  it('renders the routed child page inside the content pane', () => {
    // N-3: `/manage/accounts` relocated to `/app/system/accounts` (outside
    // this shell); `/manage/logs` is still a genuine `/manage/*` child, so it
    // exercises the exact same Outlet-rendering behaviour this test targets.
    renderManage('/manage/logs');
    expect(screen.getByText('/manage/logs page')).toBeInTheDocument();
  });

  it('hides admin-gated items for a manager-only viewer', () => {
    useAuthStore.setState({ user: { display_name: 'M', role: 'manager' } as never });
    renderManage('/manage/billing');
    expect(screen.queryByRole('link', { name: en['manage.channels'] })).not.toBeInTheDocument();
    expect(screen.queryByRole('link', { name: en['manage.system'] })).not.toBeInTheDocument();
    // 進階設定 is manager-visible, and so is what a manager may see under it.
    expect(screen.getByRole('link', { name: en['manage.advanced'] })).toBeInTheDocument();
    expect(screen.getByRole('link', { name: en['manage.billing'] })).toBeInTheDocument();
    expect(screen.queryByRole('link', { name: en['manage.logs'] })).not.toBeInTheDocument();
  });

  it('hides enterprise-only items on the personal edition', () => {
    useSystemStore.setState({ status: { edition_profile: 'personal' } as never });
    renderManage('/manage/billing');
    expect(screen.queryByRole('link', { name: en['wikiTrust.title'] })).not.toBeInTheDocument();
    expect(screen.queryByRole('link', { name: en['manage.users'] })).not.toBeInTheDocument();
    expect(screen.queryByRole('link', { name: en['manage.departments'] })).not.toBeInTheDocument();
    // Non-gated items in the same sub-list stay visible.
    expect(screen.getByRole('link', { name: en['manage.billing'] })).toBeInTheDocument();
    expect(screen.getByRole('link', { name: en['manage.inference'] })).toBeInTheDocument();
  });

  // 2026-10-21: 授權 is the upgrade path itself — the edition is derived from
  // the license tier, so hiding it on Personal left no way to activate an
  // Enterprise key from the UI.
  it('shows 授權 on the personal edition (upgrade path)', () => {
    useSystemStore.setState({ status: { edition_profile: 'personal' } as never });
    renderManage('/manage/billing');
    expect(screen.getByRole('link', { name: en['manage.license'] })).toBeInTheDocument();
  });

  // D9 (09-edition-split-features.md §4, 2026-08-12) revises the 2026-08-04
  // call: 安全 and 日誌 are no longer `personalHidden` — a single operator
  // still needs an emergency brake and a way to see what happened, so both
  // stay in the rail (still folded under 進階設定, same as everything else
  // here). 可靠性 (an SRE-style fleet report) is the one that stays hidden.
  it('hides 可靠性 on the personal edition but keeps 安全 / 日誌 (D9), and keeps all three on enterprise', () => {
    useSystemStore.setState({ status: { edition_profile: 'personal' } as never });
    const { unmount } = renderManage('/manage/billing');
    expect(screen.queryByRole('link', { name: en['manage.reliability'] })).not.toBeInTheDocument();
    expect(screen.getByRole('link', { name: en['manage.security'] })).toBeInTheDocument();
    expect(screen.getByRole('link', { name: en['manage.logs'] })).toBeInTheDocument();
    unmount();

    useSystemStore.setState({ status: { edition_profile: 'enterprise' } as never });
    renderManage('/manage/billing');
    expect(screen.getByRole('link', { name: en['manage.security'] })).toBeInTheDocument();
    expect(screen.getByRole('link', { name: en['manage.reliability'] })).toBeInTheDocument();
    expect(screen.getByRole('link', { name: en['manage.logs'] })).toBeInTheDocument();
  });

  // 帳務 first, 設定 last — the client-annotated order of the advanced list.
  it('keeps the money surfaces above 設定 in the 進階設定 sub-list', () => {
    renderManage('/manage/billing');
    const labels = screen
      .getAllByRole('link')
      .map((el) => el.textContent?.trim())
      .filter(Boolean) as string[];
    expect(labels.indexOf(en['manage.billing'])).toBeLessThan(labels.indexOf(en['manage.system']));
    expect(labels.indexOf(en['manage.license'])).toBeLessThan(labels.indexOf(en['manage.system']));
    expect(labels.at(-1)).toBe(en['manage.system']);
  });

  // WP-NAV (2026-08-12): 進階設定 IS the 進階層, sorted 低頻・高重要 →
  // 低頻・低重要 (12-ia-redesign-blueprint.md §2 over the frequency × importance
  // matrix). Asserted as an exact sequence, not a set of pairwise "before"
  // checks, so a future reshuffle has to come back here and restate the intent.
  it('orders the 進階設定 sub-list 錢 → 存取與安全 → 維運 → 設定', () => {
    renderManage('/manage/billing');
    const labels = screen
      .getAllByRole('link')
      .map((el) => el.textContent?.trim())
      .filter(Boolean) as string[];
    // Drop the primary rows; what follows 進階設定 is the sub-list.
    const sub = labels.slice(labels.indexOf(en['manage.advanced']) + 1);
    expect(sub).toEqual([
      // 錢 — client order invariant (2026-08-04 WP14).
      en['manage.billing'],
      en['manage.license'],
      en['manage.distributors'],
      // 存取與安全 — 低頻・高重要. 安全審計 (secaudit dashboard) sits right
      // after 安全 — same cluster, manager+ bar (DESIGN-code-security-audit-
      // 2026-08 §3.1).
      en['manage.security'],
      en['manage.secaudit'],
      // 2026-09 evidence/audit surfaces (Causal Curation, Decision Lab, CCR
      // Store) ride with 安全／安全審計: read-mostly inspection over evidence
      // the system already collected, admin-only, all three `newIn: 1.66.0`.
      en['causalCuration.title'],
      en['decisionLab.title'],
      en['ccrDashboard.title'],
      en['wikiTrust.title'],
      en['manage.users'],
      en['manage.departments'],
      // Model tier limits belong beside the member/department administration (A4).
      en['manage.modelTiers'],
      // 維運 — 低頻・低重要; 可靠性 and 模型用量 stay adjacent (§2-14).
      en['manage.logs'],
      en['manage.reliability'],
      en['manage.inference'],
      // 本地模型市集 rides directly after 推理設定 — same mental bucket
      // (local model runtime), install surface next to its settings.
      en['manage.localModels'],
      // 微調與後訓練 (WP-E) follows 本地模型 for the same reason 本地模型
      // follows 推理設定: it is the surface that PRODUCES what the row above
      // lists — a finished LoRA/GGUF is imported into that same models
      // directory. Curation happens here; training happens on a GPU host
      // elsewhere (the appliance's iGPU cannot train).
      en['manage.finetune'],
      en['manage.migrate'],
      // catch-all last.
      en['manage.system'],
    ]);
  });

  // X1 落日條款 (2026-09-29 audit): `config.toml [decision] enabled = false`
  // already 404s every `/api/decision/*` route, so the rail row goes with it
  // rather than pointing at a page that can only fail. Fail-open — the field
  // absent (an older gateway, or a status that has not landed) keeps the row,
  // which is why every other test in this file still sees it.
  it('drops the Decision Lab row when the operator disabled it, and keeps it otherwise', () => {
    useSystemStore.setState({
      status: { edition_profile: 'enterprise', decision_enabled: false } as never,
    });
    const { unmount } = renderManage('/manage/billing');
    expect(screen.queryByRole('link', { name: en['decisionLab.title'] })).not.toBeInTheDocument();
    // Its two neighbours in the same cluster are untouched.
    expect(screen.getByRole('link', { name: en['causalCuration.title'] })).toBeInTheDocument();
    expect(screen.getByRole('link', { name: en['ccrDashboard.title'] })).toBeInTheDocument();
    unmount();

    useSystemStore.setState({
      status: { edition_profile: 'enterprise', decision_enabled: true } as never,
    });
    const second = renderManage('/manage/billing');
    expect(screen.getByRole('link', { name: en['decisionLab.title'] })).toBeInTheDocument();
    second.unmount();

    // Field absent ⇒ visible (fail-open), byte-identical to pre-X1 behaviour.
    useSystemStore.setState({ status: { edition_profile: 'enterprise' } as never });
    renderManage('/manage/billing');
    expect(screen.getByRole('link', { name: en['decisionLab.title'] })).toBeInTheDocument();
  });

  it('redirects bare /manage to the first surface the viewer can see', () => {
    renderManage('/manage');
    expect(screen.getByText('/manage/channels page')).toBeInTheDocument();
  });

  it('fail-closes: an employee visiting /manage is redirected home', () => {
    useAuthStore.setState({ user: { display_name: 'E', role: 'employee' } as never });
    renderManage('/manage/channels');
    expect(screen.getByText('Home page')).toBeInTheDocument();
  });
});
