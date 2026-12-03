import type { GrantGroup } from './dept-grants-types';
import { isTaskEntryVisible } from '@/lib/task-entry-visibility';
import type { UserRole } from '@/stores/auth-store';
import { hasMinRole } from '@/lib/roles';

/**
 * Shared visibility predicate for nav items and launcher cards
 * (TODO-genspark-workspace-shell §P3.1, extended by dashboard-redesign WP11-T11.1).
 * Keeps the sidebar and the workspace launcher grid using one rule so
 * role/edition gating never drifts between them.
 *
 * Mirrors `Sidebar`'s logic: role-gated by `minRole`, and enterprise-only
 * surfaces are hidden on the `personal` edition. An absent `minRole` is visible
 * to everyone; an absent edition profile is treated as enterprise (show all).
 *
 * Two finer-grained flags were added for the boss-oriented IA (§3.4 matrix):
 *  - `ownScope`  — a DATA-scope hint, NOT a visibility gate. Marks a page whose
 *    content an `employee` sees filtered to only their own bound agents (Home /
 *    Tasks / Memory / Agents). It never hides the nav entry; the data layer
 *    (`useDataScope`) consumes it. `isVisible` deliberately ignores it.
 *  - `operatorOnly` — a sensitive surface (per-user cost detail, redaction
 *    editing, security-posture widget, private-matter flags). Hidden unless the
 *    viewer has at least one `operator`/`owner` agent binding. Fail-closed: when
 *    the caller cannot supply that fact, the surface stays hidden.
 *
 * NOTE: front-end hiding is UX only. The gateway RPC layer is the real gate
 * (WP11-T11.6, fail-closed). Never rely on `isVisible` for security.
 */
export interface Gated {
  readonly to?: string;
  readonly minRole?: UserRole;
  /** Alternative to the role gate only; all other gates still apply. */
  readonly orGrant?: GrantGroup;
  readonly enterprise?: boolean;
  /**
   * Hidden on the Personal edition (2026-07-29 client feedback): unlike
   * `enterprise` (an enterprise-only *feature*), this marks a surface that
   * exists in Personal but is deliberately kept out of its simplified IA
   * (AI 員工 roster, 可靠性). 授權 was here until 2026-10-21; it is the upgrade
   * path and must stay visible on every edition. The route stays URL-reachable.
   */
  readonly personalHidden?: boolean;
  /**
   * Only meaningful inside the desktop app (Tauri) — e.g. 桌寵工作室. Hidden
   * in a plain browser, where the page could only show a "desktop-only" stub.
   * Fail-closed: callers that can't supply `ctx.isDesktop` hide the surface.
   */
  readonly desktopOnly?: boolean;
  /** Data-scope hint (employee sees only own agents). Does not gate visibility. */
  readonly ownScope?: boolean;
  /** Sensitive surface — requires operator/owner access to be shown. */
  readonly operatorOnly?: boolean;
  /**
   * Progressive disclosure: hide until the named data actually exists, so
   * never-used features don't occupy nav space with dead pages. `'forks'` =
   * at least one RFC-26 fork record exists (see `useForksExist`). `'org'` =
   * AI headcount has reached `ORG_CHART_MIN_AGENTS`, or Enterprise has
   * at least two people (RM-215). Personal keeps the AI-only threshold. `'appliance'`
   * (WP-C, 2026-08) = the running gateway IS the DuDuClaw appliance image
   * — the overwhelming majority of installs are a plain desktop/server
   * gateway, so the 「裝置」 hardware-management page (`/device`) only earns a
   * nav slot once a `device.status` probe confirms the RPC surface is
   * actually reachable (see `useIsAppliance`). Applies on every edition
   * (same as `'forks'`/`'org'`), not just Personal. The route itself stays
   * reachable by URL — this is presentation, not access control (the real
   * gate is the gateway's own `require_appliance!()`, fail-closed).
   */
  readonly requiresData?: 'forks' | 'org' | 'appliance' | 'protected' | 'selfCreate';
  /**
   * Hidden while the operator has switched the named feature OFF in
   * `config.toml`. `'decision'` = `[decision] enabled = false`, which already
   * 404s every `/api/decision/*` route — leaving the nav row visible would
   * advertise a page that can only fail.
   *
   * Unlike every gate above, this one fails **OPEN**: an unknown state (older
   * gateway with no `decision_enabled` field, or `system.status` not fetched
   * yet) keeps the surface visible, so a missing field can never make a live
   * feature disappear. That is the right default because this is presentation
   * of an operator preference, not access control — the gateway's own 404
   * middleware is the real gate.
   */
  readonly requiresFeature?: 'decision';
}

/** Minimum AI-employee headcount before the org chart earns a nav slot (D6). */
export const ORG_CHART_MIN_AGENTS = 3;

/** Extra context needed to evaluate the finer-grained gates. All optional so
 *  existing call sites keep compiling; omitted facts fail closed. */
export interface VisibilityContext {
  /** Only an explicit true restores task entry points. */
  readonly taskEntries?: boolean;
  readonly deptGroups?: ReadonlySet<GrantGroup>;
  /** True when the viewer holds at least one operator/owner agent binding. */
  readonly hasOperatorAccess?: boolean;
  /** True once at least one fork record exists (progressive disclosure). */
  readonly forksExist?: boolean;
  /** Current AI-employee headcount, for the org chart's progressive
   *  disclosure gate (D6). Absent/undefined counts as 0 (fail-closed: hidden
   *  until proven otherwise), matching `forksExist`'s default-hidden posture. */
  readonly agentCount?: number;
  /** Enterprise member headcount from users.me; absent stays hidden. */
  readonly orgPeopleCount?: number | null;
  /** True when running inside the desktop app (Tauri). */
  readonly isDesktop?: boolean;
  /** True once a `device.status` probe confirms this gateway is the
   *  appliance image (fail-closed: undefined/unresolved counts as false,
   *  same default-hidden posture as `forksExist`/`agentCount`). */
  readonly isAppliance?: boolean;
  /** `config.toml [decision] enabled`, as `system.status` reported it. Only
   *  `false` hides a `requiresFeature: 'decision'` surface; `undefined` (older
   *  gateway, or status not loaded yet) keeps it visible — see
   *  `Gated.requiresFeature`, the one deliberately fail-open gate here. */
  readonly decisionEnabled?: boolean;
  /** v1.81 F5: `system.status` reports protected-mode readiness evidence
   *  (`isolation_readiness.required`). Fail-closed: absent counts as false. */
  readonly protectedMode?: boolean;
  readonly selfCreateAvailable?: boolean;
}

export function isVisible(
  item: Gated,
  userRole: UserRole | undefined,
  isPersonal: boolean,
  ctx?: VisibilityContext,
): boolean {
  if (item.requiresData === 'selfCreate' && (isPersonal || !['employee', 'manager'].includes(userRole ?? '') || ctx?.selfCreateAvailable !== true)) return false;
  if (item.to && !isTaskEntryVisible(item.to, ctx?.taskEntries)) return false;
  if (!hasMinRole(userRole, item.minRole)
      && !(item.orGrant && ctx?.deptGroups?.has(item.orGrant))) return false;
  if (isPersonal && item.enterprise) return false;
  if (isPersonal && item.personalHidden) return false;
  // Desktop-only surfaces stay hidden unless we know we're in the app (fail-closed).
  if (item.desktopOnly && !ctx?.isDesktop) return false;
  // Sensitive surfaces stay hidden unless operator access is proven (fail-closed).
  if (item.operatorOnly && !ctx?.hasOperatorAccess) return false;
  // Progressive disclosure: hidden until the backing data exists.
  if (item.requiresData === 'forks' && !ctx?.forksExist) return false;
  if (item.requiresData === 'org' && !((ctx?.agentCount ?? 0) >= ORG_CHART_MIN_AGENTS
    || (!isPersonal && (ctx?.orgPeopleCount ?? 0) >= 2))) return false;
  if (item.requiresData === 'appliance' && !ctx?.isAppliance) return false;
  if (item.requiresData === 'protected' && !ctx?.protectedMode) return false;
  // Operator kill switch — fail OPEN: only an explicit `false` hides the row.
  if (item.requiresFeature === 'decision' && ctx?.decisionEnabled === false) return false;
  return true;
}

/** Filter a list of gated items down to those the current user may see. */
export function filterVisible<T extends Gated>(
  items: readonly T[],
  userRole: UserRole | undefined,
  isPersonal: boolean,
  ctx?: VisibilityContext,
): T[] {
  return items.filter((item) => isVisible(item, userRole, isPersonal, ctx));
}
