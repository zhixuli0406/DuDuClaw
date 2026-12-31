/**
 * Unified "needs me" item model (dashboard-redesign-v2 §5.2). The Inbox merges
 * five gateway sources — approvals / decisions / blocked tasks / budget
 * incidents / failed runs — into ONE clearable queue. Each source maps into
 * this shape; the list renders type-agnostically off it.
 *
 * This module is the pure logic layer (V4-T4.1): tab semantics, sorting,
 * grouping, the blocked tri-bucket classifier, and read/archive persistence.
 * Everything here is a pure function or a thin localStorage wrapper so it is
 * unit-testable in isolation from React.
 */
import type { RiskLevel } from './approval-risk';

export type InboxItemType = 'approval' | 'install' | 'decision' | 'blocked' | 'budget' | 'failed_run' | 'notification';

export interface InboxItem {
  /** Unique across all types — always prefixed with the type (`approval:<id>`). */
  readonly id: string;
  readonly type: InboxItemType;
  /** One-line human title. */
  readonly title: string;
  readonly question?: boolean;
  /** Originating AI staff id, when the item belongs to one. */
  readonly agentId?: string;
  /** Originating department name from real agent/request metadata, when present. */
  readonly department?: string;
  /** Channel of origin, when applicable (failed runs). Drives group-by channel. */
  readonly channel?: string;
  readonly runId?: string;
  /** ISO timestamp for `timeAgo` + time/stuck sort. */
  readonly timestamp?: string;
  /** Higher = more urgent; drives the "urgency" sort. */
  readonly urgency: number;
  /** Whether a primary "act" (approve / jump) is available. */
  readonly actionable: boolean;
  /** Free-form status token (task status / incident severity) — the "全部" tab filters on it. */
  readonly status?: string;
  /** Whole-action risk band (approvals only) — drives the row's risk badge (U2). */
  readonly risk?: RiskLevel;
  /** Unix epoch (seconds) this item auto-denies at (approvals only — a
   *  server-computed TTL deadline). `undefined`/`null` on every other type,
   *  and on an approval whose `created_at` was unparseable server-side. */
  readonly expiresAt?: number | null;
}

/** The five inbox lenses (§5.2). */
export type InboxTab = 'mine' | 'recent' | 'unread' | 'blocked' | 'all';
export const INBOX_TABS: readonly InboxTab[] = ['mine', 'recent', 'unread', 'blocked', 'all'];

export type InboxGroupBy = 'none' | 'type' | 'agent' | 'channel';
export type InboxSortBy = 'urgency' | 'time' | 'stuck';

/** Which optional columns a row shows (leading avatar + title are always on). */
export type InboxColumn = 'type' | 'agent' | 'channel' | 'time';
export const ALL_COLUMNS: readonly InboxColumn[] = ['type', 'agent', 'channel', 'time'];
export const DEFAULT_COLUMNS: readonly InboxColumn[] = ['type', 'agent', 'time'];

/** Blocked-tab tri-classification (§5.2): what does this item need from me? */
export type BlockedBucket = 'decide' | 'input' | 'attention';
export const BLOCKED_BUCKET_ORDER: readonly BlockedBucket[] = ['decide', 'input', 'attention'];

/** Recent window for the "最近" tab. */
export const RECENT_WINDOW_MS = 7 * 24 * 60 * 60 * 1000;

/** Baseline urgency per type, so the queue orders sensibly before timestamps. */
export const TYPE_URGENCY: Record<InboxItemType, number> = {
  budget: 40,
  failed_run: 35,
  blocked: 30,
  install: 25,
  approval: 20,
  decision: 10,
  notification: 5,
};

/** Parse an item timestamp to epoch ms, or null when absent/invalid. */
function tsMs(item: InboxItem): number | null {
  if (!item.timestamp) return null;
  const t = Date.parse(item.timestamp);
  return Number.isFinite(t) ? t : null;
}

// ── Sorting ─────────────────────────────────────────────────────────────────

export function sortInbox(items: readonly InboxItem[], by: InboxSortBy): InboxItem[] {
  const copy = [...items];
  if (by === 'time') {
    // Newest first; undated sink to the bottom.
    return copy.sort((a, b) => (tsMs(b) ?? -Infinity) - (tsMs(a) ?? -Infinity));
  }
  if (by === 'stuck') {
    // "卡最久" — oldest first; undated sink to the bottom.
    return copy.sort((a, b) => (tsMs(a) ?? Infinity) - (tsMs(b) ?? Infinity));
  }
  // Deadlines come first, then risk and the owner's waiting decisions.
  const rank = (i: InboxItem) => i.risk === 'high' ? 3 : i.status === 'needs_human' || i.type === 'decision' ? 2 : i.type === 'budget' ? 1 : 0;
  return copy.sort((a, b) => {
    const expiryOrder = (a.expiresAt ?? Infinity) - (b.expiresAt ?? Infinity);
    return (Number.isNaN(expiryOrder) ? 0 : expiryOrder) || rank(b) - rank(a) || b.urgency - a.urgency || (tsMs(b) ?? -Infinity) - (tsMs(a) ?? -Infinity);
  });
}

// ── Tab filtering ────────────────────────────────────────────────────────────

export interface InboxContext {
  /** Ids the user has marked / opened as read. */
  readonly readIds: ReadonlySet<string>;
  /** Injectable clock for deterministic tests. */
  readonly nowMs?: number;
}

/**
 * Filter to a tab's population. Note on "我的": with the current source set every
 * item is something surfaced to the operator, so "mine" = the actionable subset
 * (things that offer a primary act). This is honest given the data — there is no
 * per-user ownership field on approvals/incidents to filter on. Documented, not
 * faked.
 */
export function filterByTab(items: readonly InboxItem[], tab: InboxTab, ctx: InboxContext): InboxItem[] {
  switch (tab) {
    case 'mine':
      return items.filter((i) => i.actionable);
    case 'recent': {
      const now = ctx.nowMs ?? Date.now();
      return items.filter((i) => {
        const t = tsMs(i);
        return t != null && now - t <= RECENT_WINDOW_MS;
      });
    }
    case 'unread':
      return items.filter((i) => !ctx.readIds.has(i.id));
    case 'blocked':
      // Everything that maps into a "what does it need from me" bucket. In the
      // current source set that is all types; the value of this tab is the
      // tri-bucket re-organisation (blockedBucket) + stuck-sort, not a narrower
      // population.
      return items.filter((i) => i.type !== 'notification' && i.actionable && tsMs(i) != null && (ctx.nowMs ?? Date.now()) - tsMs(i)! >= 24 * 60 * 60 * 1000);
    case 'all':
      return [...items];
  }
}

/** Classify an item into the blocked-tab tri-bucket. */
export function blockedBucket(item: InboxItem): BlockedBucket {
  if (item.type === 'approval' || item.type === 'install' || item.type === 'decision') return 'decide';
  if (item.type === 'blocked') {
    // A goal-loop task escalated to `needs_human` IS a decision point — the
    // agent is not waiting on input, it is waiting on a yes/no/give-up call
    // (§C.2 `needs_human` → "等你決定", the same word approvals use). A task
    // merely `blocked` (no escalation) keeps the input/attention split.
    if (item.status === 'needs_human') return 'decide';
    return item.agentId ? 'input' : 'attention';
  }
  // budget / failed_run — nothing to decide, just needs eyes.
  return 'attention';
}

// ── Expiry countdown (approvals) ────────────────────────────────────────────

/** Structural subset of [`InboxItem`] `expiryState` needs — lets the raw
 *  `ApprovalItem` API shape (`created_at` / `expires_at`) feed the same
 *  computation via an inline object literal, without importing `InboxItem`
 *  into `api.ts` consumers just to reuse this one function. */
export interface ExpiryInput {
  /** ISO instant the countdown window started from. */
  timestamp?: string | null;
  /** Unix epoch (seconds) the countdown ends at. */
  expiresAt?: number | null;
}

export interface ExpiryState {
  /** Time left until the deadline, in ms. Never negative (clamped at 0). */
  remainingMs: number;
  /** True once at most a third of the original window remains — the "⏳ 即將
   *  逾時" amber-marker threshold. */
  nearExpiry: boolean;
  /** True once the deadline has passed. */
  expired: boolean;
}

/**
 * Countdown state for an approval-type item's TTL deadline. Pure — takes
 * `nowMs` as a parameter rather than reading the clock itself — so it is
 * unit-testable without a ticking timer; callers supply a live `Date.now()`
 * from a small ticking hook (`useNowTick`).
 *
 * `null` when there isn't enough data to compute a window: no `expiresAt`
 * (every non-approval type, and an approval whose `created_at` was
 * unparseable server-side), no/unparseable `timestamp`, or a non-positive
 * window (`expiresAt` at or before `timestamp` — a malformed pair that must
 * not be guessed at).
 */
export function expiryState(item: ExpiryInput, nowMs: number): ExpiryState | null {
  if (item.expiresAt == null || !item.timestamp) return null;
  const createdMs = Date.parse(item.timestamp);
  if (!Number.isFinite(createdMs)) return null;
  const expiresAtMs = item.expiresAt * 1000;
  const totalMs = expiresAtMs - createdMs;
  if (totalMs <= 0) return null;
  return {
    remainingMs: Math.max(0, expiresAtMs - nowMs),
    nearExpiry: expiresAtMs > nowMs && expiresAtMs - nowMs <= totalMs / 3,
    expired: expiresAtMs <= nowMs,
  };
}

// ── Grouping ─────────────────────────────────────────────────────────────────

/** Group bucket key for an item under a group-by mode. `''` = single bucket. */
export function groupKeyOf(item: InboxItem, by: InboxGroupBy): string {
  switch (by) {
    case 'none':
      return '';
    case 'type':
      return item.type;
    case 'agent':
      return item.agentId ?? '—';
    case 'channel':
      return item.channel ?? `type:${item.type}`;
  }
}

// ── "全部" tab filters ─────────────────────────────────────────────────────────

export function filterByCategory(items: readonly InboxItem[], category: InboxItemType | 'all'): InboxItem[] {
  if (category === 'all') return [...items];
  return items.filter((i) => i.type === category);
}

export function filterByStatus(items: readonly InboxItem[], status: string | 'all'): InboxItem[] {
  if (status === 'all') return [...items];
  return items.filter((i) => (i.status ?? '') === status);
}

/** Distinct non-empty status tokens present, sorted, for the status Select. */
export function distinctStatuses(items: readonly InboxItem[]): string[] {
  const set = new Set<string>();
  for (const i of items) if (i.status) set.add(i.status);
  return [...set].sort();
}

/** Distinct non-empty department names present on loaded items, sorted. */
export function distinctDepartments(items: readonly InboxItem[]): string[] {
  const set = new Set<string>();
  for (const i of items) {
    const dept = i.department?.trim();
    if (dept) set.add(dept);
  }
  return [...set].sort((a, b) => a.localeCompare(b));
}

/** Filter items by department scope (`'all'` returns all items unchanged). */
export function filterByDepartment(items: readonly InboxItem[], department: string | 'all'): InboxItem[] {
  if (department === 'all') return [...items];
  return items.filter((i) => i.department?.trim() === department);
}

/** Exclude archived ids (archived rows never render). */
export function excludeArchived(items: readonly InboxItem[], archived: ReadonlySet<string>): InboxItem[] {
  if (archived.size === 0) return [...items];
  return items.filter((i) => !archived.has(i.id));
}

// ── "已讀" vs "處理完" — two independent triage axes (03 doc §C6, GitHub inbox:
// Read/Unread on one axis, Done/Saved on another). `read` above is axis one.
// `processed` below is axis two: has the user actually resolved this item
// (approved/rejected/retried/completed/abandoned an install or a needs_human
// task)? Unlike `archived` (an explicit, permanent "get this out of my
// sight"), a processed item is never hidden outright — it sinks to the
// bottom of the ordered list and dims, staying browsable in the time-ordered
// tabs, while graduating out of the action-required tabs (04 doc §E11: "GUI:
// 移出待辦"). Front-end-only, localStorage-backed — no backend schema change.

/** Tabs that represent "things still needing me" — the actionable queue.
 *  Processed items are excluded from these (§E11) but remain visible,
 *  sunk to the bottom, in every other tab (§C6). */
export const ACTION_QUEUE_TABS: readonly InboxTab[] = ['mine', 'blocked'];

/** Drop processed ids from an item list — used only for the action-required
 *  tabs (`ACTION_QUEUE_TABS`); every other tab keeps processed items visible
 *  via `sinkProcessed` instead. */
export function excludeProcessed(items: readonly InboxItem[], processed: ReadonlySet<string>): InboxItem[] {
  if (processed.size === 0) return [...items];
  return items.filter((i) => !processed.has(i.id));
}

/** Stable-partition: processed items move to the end of an already-ordered
 *  list, each partition keeping its relative order. "摺疊到底部", never
 *  removed — the opposite of `excludeArchived`/`excludeProcessed`. */
export function sinkProcessed(items: readonly InboxItem[], processed: ReadonlySet<string>): InboxItem[] {
  if (processed.size === 0) return [...items];
  const head: InboxItem[] = [];
  const tail: InboxItem[] = [];
  for (const it of items) (processed.has(it.id) ? tail : head).push(it);
  return [...head, ...tail];
}

// ── Status vocabulary (§C.2/§C.3) ───────────────────────────────────────────

/**
 * Raw backend status token → its §C.2/§C.3-aligned i18n message id. Exists so
 * surfaces that would otherwise print an internal state-machine token
 * verbatim (the "全部" tab's status filter pulls `item.status` straight off
 * `TaskInfo.status` / `InstallRequestInfo.stage` / `ApprovalItem`'s implicit
 * `pending`) show the shared, human status vocabulary instead — rule 2's
 * "不外洩內部詞" applied to a filter control, not just prose.
 *
 * `pending` and `needs_human` deliberately share one id: the single biggest
 * vocabulary payoff of converging tasks/approvals into one "待辦決定" object
 * is that both say "等你決定" (§C.3).
 *
 * Deliberately NOT exhaustive: open-ended business values (a failed-run
 * severity, an unrecognized future status) have no entry — callers fall back
 * to the raw token for those rather than guess at a translation.
 */
export const STATUS_LABEL_KEYS: Readonly<Record<string, string>> = {
  pending: 'inbox.status.pending',
  pending_approval: 'inbox.status.pending',
  open: 'inbox.type.question',
  critical: 'inbox.status.other',
  warning: 'inbox.status.other',
  info: 'inbox.status.other',
  needs_human: 'inbox.status.pending',
  approved: 'inbox.status.approved',
  denied: 'inbox.status.denied',
  expired: 'inbox.status.expired',
  awaiting_manager: 'inbox.status.awaitingManager',
  awaiting_admin: 'inbox.status.awaitingAdmin',
  blocked: 'inbox.status.blocked',
  done: 'inbox.status.done',
  cancelled: 'inbox.status.cancelled',
  failed: 'inbox.status.failed',
  in_progress: 'inbox.status.inProgress',
  review: 'inbox.status.review',
  revising: 'inbox.status.inProgress',
  budget_breaker_open: 'inbox.status.budgetBreakerOpen',
};

/** i18n message id for a raw status token, or `null` when there is no
 *  §C-aligned mapping — the caller should use a plain-language fallback. */
export function statusLabelKey(status: string): string | null {
  return STATUS_LABEL_KEYS[status] ?? null;
}

// ── Immutable id-set helpers (read / archived membership) ──────────────────────

export function withId(set: ReadonlySet<string>, id: string): Set<string> {
  const next = new Set(set);
  next.add(id);
  return next;
}

export function withoutId(set: ReadonlySet<string>, id: string): Set<string> {
  const next = new Set(set);
  next.delete(id);
  return next;
}

// ── localStorage persistence ──────────────────────────────────────────────────

export const READ_KEY = 'duduclaw:inbox:read';
export const ARCHIVED_KEY = 'duduclaw:inbox:archived';
/** Axis two of §C6's triage model — see the "已讀 vs 處理完" block above. */
export const PROCESSED_KEY = 'duduclaw:inbox:processed';
export const PREFS_KEY = 'duduclaw:inbox:prefs';

/** Cap on how many ids we retain per set, newest-wins, to bound storage growth. */
const ID_SET_CAP = 500;

export function loadIdSet(key: string): Set<string> {
  try {
    const raw = localStorage.getItem(key);
    if (!raw) return new Set();
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? new Set(parsed.filter((x): x is string => typeof x === 'string')) : new Set();
  } catch {
    return new Set();
  }
}

export function persistIdSet(key: string, set: ReadonlySet<string>): void {
  try {
    // Keep the tail (most-recently added survive the cap).
    const arr = [...set].slice(-ID_SET_CAP);
    localStorage.setItem(key, JSON.stringify(arr));
  } catch {
    /* private mode — preference just won't persist */
  }
}

export interface InboxPrefs {
  tab: InboxTab;
  groupBy: InboxGroupBy;
  sortBy: InboxSortBy;
  columns: InboxColumn[];
  categoryFilter: InboxItemType | 'all';
  statusFilter: string | 'all';
}

export const DEFAULT_PREFS: InboxPrefs = {
  tab: 'mine',
  groupBy: 'type',
  sortBy: 'urgency',
  columns: [...DEFAULT_COLUMNS],
  categoryFilter: 'all',
  statusFilter: 'all',
};

const TAB_SET = new Set<InboxTab>(INBOX_TABS);
const GROUP_SET = new Set<InboxGroupBy>(['none', 'type', 'agent', 'channel']);
const SORT_SET = new Set<InboxSortBy>(['urgency', 'time', 'stuck']);
const COL_SET = new Set<InboxColumn>(ALL_COLUMNS);

/** Load prefs, defaulting any missing/invalid field (never throws). */
export function loadPrefs(): InboxPrefs {
  try {
    const raw = localStorage.getItem(PREFS_KEY);
    if (!raw) return { ...DEFAULT_PREFS };
    const p = JSON.parse(raw) as Partial<InboxPrefs>;
    const columns = Array.isArray(p.columns) ? p.columns.filter((c): c is InboxColumn => COL_SET.has(c as InboxColumn)) : [];
    return {
      tab: TAB_SET.has(p.tab as InboxTab) ? (p.tab as InboxTab) : DEFAULT_PREFS.tab,
      groupBy: GROUP_SET.has(p.groupBy as InboxGroupBy) ? (p.groupBy as InboxGroupBy) : DEFAULT_PREFS.groupBy,
      sortBy: SORT_SET.has(p.sortBy as InboxSortBy) ? (p.sortBy as InboxSortBy) : DEFAULT_PREFS.sortBy,
      columns: columns.length ? columns : [...DEFAULT_COLUMNS],
      categoryFilter: typeof p.categoryFilter === 'string' ? p.categoryFilter : 'all',
      statusFilter: typeof p.statusFilter === 'string' ? p.statusFilter : 'all',
    };
  } catch {
    return { ...DEFAULT_PREFS };
  }
}

export function persistPrefs(prefs: InboxPrefs): void {
  try {
    localStorage.setItem(PREFS_KEY, JSON.stringify(prefs));
  } catch {
    /* private mode */
  }
}

/** Inbox sources gated by viewer role on the gateway (not by agent binding). */
export type InboxRoleGatedSource = 'approvals' | 'budget' | 'failedRuns' | 'installs';

/**
 * L2: sources the gateway is KNOWN to refuse for this role (verified against a
 * live gateway) — the Inbox skips them instead of turning an expected denial
 * into the "part of this didn't load" banner. Unknown role ⇒ nothing skipped
 * (call everything; a denial then surfaces like any other failure).
 *
 * This MIRRORS server role gates — the gateway stays the source of truth;
 * keep in sync when these change:
 *   - `approvals.list`, `install_requests.list`, `budget.incidents` →
 *     `require_manager!()` in `crates/duduclaw-gateway/src/handlers/dispatch_org.rs`
 *   - `audit.unified_log` → `require_admin!()` in
 *     `crates/duduclaw-gateway/src/handlers/dispatch_system.rs`
 */
export function inboxSourcesDeniedFor(role: string | undefined): ReadonlySet<InboxRoleGatedSource> {
  if (role === 'employee') return new Set(['approvals', 'budget', 'failedRuns', 'installs']);
  if (role === 'manager') return new Set(['failedRuns']);
  return new Set();
}

/** One actionable population for every inbox counter. */
export function actionableInboxItems(items: readonly InboxItem[], processed: ReadonlySet<string> = loadIdSet(PROCESSED_KEY), archived: ReadonlySet<string> = loadIdSet(ARCHIVED_KEY)): InboxItem[] {
  return items.filter((item) => item.actionable && !processed.has(item.id) && !archived.has(item.id));
}

/** Hiding a live decision would leave the employee waiting or let it expire. */
export function canArchiveInboxItem(item: InboxItem, processed = false): boolean {
  return processed || !((item.type === 'approval' || item.type === 'install') || item.status === 'needs_human');
}
