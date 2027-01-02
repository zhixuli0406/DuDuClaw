import { OwnerApprovalSection } from '@/components/inbox/OwnerApprovalSection';
import { orgErrorCode } from '@/lib/org-change';
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { useIntl } from 'react-intl';
import { useNavigate, useSearchParams } from 'react-router';
import {
  Inbox as InboxIcon,
  SlidersHorizontal,
  CheckCheck,
  Undo2,
  ArrowLeft,
  Check,
  ExternalLink,
} from 'lucide-react';
import { api, type ApprovalItem, type TaskInfo, type DecisionInfo, type InstallRequestInfo, type BudgetIncident, type UnifiedAuditEvent, type MemberNotification } from '@/lib/api';
import { approvalListTitle, parseKnowledgeQuarantine, quarantineResultMessage } from '@/components/inbox/knowledge-quarantine';
import { useConnectionStore } from '@/stores/connection-store';
import { selectInboxCount, useApprovalsStore } from '@/stores/approvals-store';
import { INBOX_INVALIDATIONS, subscribeInvalidations } from '@/lib/live-events';
import { useAuthStore } from '@/stores/auth-store';
import { useSystemStore } from '@/stores/system-store';
import { notificationId } from '@/lib/member-notification-link';
import { useConversationsStore } from '@/stores/conversations-store';
import { excludeRecoveredChannelFailures, channelFailureChannel, resolveFailureAgentId, failedRunTitle, failedRunHref, failureRunId } from '@/lib/home-overview';
import { toast, formatError } from '@/lib/toast';
import { withBreakGlass } from '@/lib/break-glass';
import { cn } from '@/lib/utils';
import {
  Tabs, TabsList, TabsTab,
  PageHeader,
  Button,
  Empty,
  ErrorState,
  Skeleton,
  ResizablePanelGroup,
  ResizablePanel,
  ResizableHandle,
  DropdownMenu,
  DropdownMenuTrigger,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  useIsMobile,
} from '@/components/mds';
import { InboxList, type InboxGroup } from '@/components/inbox/InboxList';
import { ApprovalDetailPanel } from '@/components/inbox/ApprovalDetailPanel';
import { InstallDetailPanel } from '@/components/inbox/InstallDetailPanel';
import { NeedsHumanTaskPanel } from '@/components/inbox/NeedsHumanTaskPanel';
import { DetailShell } from '@/components/inbox/DetailShell';
import { OpenInChannelButton } from '@/components/inbox/OpenInChannelButton';
import { SendMemberNotification } from '@/components/inbox/SendMemberNotification';
import { BrowserPushSettings } from '@/components/inbox/BrowserPushSettings';
import { TYPE_META } from '@/components/inbox/meta';
import type { InboxRowLabels } from '@/components/inbox/InboxRow';
import {
  approvalRisk,
  readApprovedToday,
  bumpApprovedToday,
  similarBatches,
  FATIGUE_NUDGE_THRESHOLD,
  type RiskLevel,
} from '@/lib/approval-risk';
import {
  actionableInboxItems,
  canArchiveInboxItem,
  type InboxItem,
  type InboxTab,
  type InboxGroupBy,
  type InboxSortBy,
  type InboxItemType,
  type InboxPrefs,
  INBOX_TABS,
  TYPE_URGENCY,
  BLOCKED_BUCKET_ORDER,
  ACTION_QUEUE_TABS,
  blockedBucket,
  groupKeyOf,
  filterByTab,
  filterByCategory,
  filterByStatus,
  filterByDepartment,
  distinctStatuses,
  distinctDepartments,
  excludeArchived,
  excludeProcessed,
  sinkProcessed,
  statusLabelKey,
  sortInbox,
  withId,
  withoutId,
  loadIdSet,
  persistIdSet,
  loadPrefs,
  persistPrefs,
  READ_KEY,
  ARCHIVED_KEY,
  PROCESSED_KEY,
  inboxSourcesDeniedFor,
  type InboxRoleGatedSource,
} from '@/lib/inbox-model';

/** How many agents to poll for open decisions (best-effort, capped). */
const DECISION_AGENT_CAP = 12;
/** Max concurrent per-agent decision RPCs — the decisions poll is deferred and
 *  chunked so opening the Inbox no longer fires ~17 RPCs at once (Bug#2). */
const DECISION_POLL_CONCURRENCY = 4;
/** Cap on failed-run rows pulled from the unified audit log. */
const FAILED_RUN_CAP = 30;

const GROUP_OPTIONS: InboxGroupBy[] = ['none', 'type', 'agent', 'channel'];
const SORT_OPTIONS: InboxSortBy[] = ['urgency', 'time', 'stuck'];
const CATEGORY_OPTIONS: (InboxItemType | 'all')[] = ['all', 'approval', 'install', 'decision', 'blocked', 'budget', 'failed_run', 'notification'];

/** Split an array into fixed-size chunks (for concurrency-capped polling). */
function chunked<T>(arr: readonly T[], size: number): T[][] {
  const out: T[][] = [];
  for (let i = 0; i < arr.length; i += size) out.push(arr.slice(i, i + size));
  return out;
}

interface RawEntry {
  item: InboxItem;
  /** Original source payload for running the action. */
  raw: unknown;
}

export function InboxPage() {
  const userId = useAuthStore(s => s.user?.id);
  const enterprise = useSystemStore(s => s.status?.edition_profile === 'enterprise');
  // A different sign-in must never inherit previously projected notifications.
  return <InboxPageContent key={userId} memberId={enterprise ? userId : undefined} />;
}

function InboxPageContent({ memberId }: { memberId?: string }) {
  const intl = useIntl();
  const t = useCallback((id: string) => intl.formatMessage({ id }), [intl]);
  const navigate = useNavigate();
  const isMobile = useIsMobile();
  const connectionState = useConnectionStore((s) => s.state);
  const isAdmin = useAuthStore(s => s.user?.role === 'admin');
  const setInboxItems = useApprovalsStore((s) => s.setItems);
  const inboxCount = useApprovalsStore(selectInboxCount);

  // H5 deep link: `?item=<id>` selects + scrolls to a specific row on load
  // (captured once at mount — the effect below resolves it against the
  // loaded entries and never re-reads the URL after that).
  const [searchParams, setSearchParams] = useSearchParams();
  const deepLinkItemRef = useRef(searchParams.get('item'));
  const includedNotification = useRef(notificationId(deepLinkItemRef.current));
  const deepLinkAppliedRef = useRef(false);
  const [selectionReady, setSelectionReady] = useState(false);
  const [loadedNotificationScope, setLoadedNotificationScope] = useState<string>();
  const [notificationBefore, setNotificationBefore] = useState<string>();
  const [nextNotificationPage, setNextNotificationPage] = useState<string>();

  const loadSeq = useRef(0);
  const [entries, setEntries] = useState<RawEntry[]>([]);
  const [agentNames, setAgentNames] = useState<Record<string, string>>({});
  const [loading, setLoading] = useState(true);
  /** First failure among the aggregate sources, if any (partial-load notice). */
  const [decisionCoverage, setDecisionCoverage] = useState(0);
  const [outcomes, setOutcomes] = useState<Record<string, 'approved' | 'denied'>>(() => {
    try {
      const saved: unknown = JSON.parse(localStorage.getItem('duduclaw:inbox:outcomes') ?? '{}');
      return saved && typeof saved === 'object' ? Object.fromEntries(Object.entries(saved).filter(([, value]) => value === 'approved' || value === 'denied')) : {};
    } catch { return {}; }
  });
  const [taskOutcomes, setTaskOutcomes] = useState<Record<string, string>>({});
  useEffect(() => {
    try { localStorage.setItem('duduclaw:inbox:outcomes', JSON.stringify(Object.fromEntries(Object.entries(outcomes).slice(-500)))); } catch { /* private mode */ }
  }, [outcomes]);
  const [loadError, setLoadError] = useState<unknown>(null);
  const [prefs, setPrefs] = useState<InboxPrefs>(loadPrefs);
  const [departmentFilter, setDepartmentFilter] = useState<string>('all');
  const [read, setRead] = useState<ReadonlySet<string>>(() => loadIdSet(READ_KEY));
  const [archived, setArchived] = useState<ReadonlySet<string>>(() => loadIdSet(ARCHIVED_KEY));
  // §C6: a second, independent triage axis from `read` — has the user
  // actually resolved this item? Never hides it (that's `archived`); it
  // sinks to the bottom and dims instead.
  const [processed, setProcessed] = useState<ReadonlySet<string>>(() => loadIdSet(PROCESSED_KEY));
  const [undoStack, setUndoStack] = useState<RawEntry[]>([]);
  // The open item in the detail pane (split layout).
  const [selectedId, setSelectedId] = useState<string | null>(null);
  // Fatigue protection (arXiv:2606.08919): today's approval volume, surfaced
  // (not enforced) so a tired operator notices before rubber-stamping.
  const [approvedToday, setApprovedToday] = useState<number>(() => readApprovedToday());

  const updatePrefs = useCallback((patch: Partial<InboxPrefs>) => {
    setPrefs((p) => {
      const next = { ...p, ...patch };
      persistPrefs(next);
      return next;
    });
  }, []);

  const agentName = useCallback((id: string) => agentNames[id] ?? id, [agentNames]);

  // ── Load: six aggregate sources merged for the first paint, then a deferred,
  // concurrency-capped per-agent decisions poll. Each source is best-effort (a
  // manager-gated source that errors for this viewer contributes nothing —
  // fail-safe, not fail-loud). Splitting the decisions poll out of the initial
  // burst keeps the Inbox from firing ~17 RPCs the moment it opens (Bug#2).
  const load = useCallback(async () => {
    const seq = ++loadSeq.current;
    // Each source stays best-effort, but a source that failed is recorded so
    // the list can say "part of this didn't load" instead of silently folding
    // the failure into an empty tab (P05, phase-4 audit).
    let firstFailure: unknown = null;
    const note = (e: unknown) => {
      if (firstFailure == null) firstFailure = e;
      return null;
    };
    // L2: a source the gateway refuses for this viewer's role is skipped, not
    // called — its denial is expected and must not raise the partial-load
    // banner. Every other failure (incl. a denial the role should NOT get)
    // still goes through `note`.
    const denied = inboxSourcesDeniedFor(useAuthStore.getState().user?.role);
    const unlessDenied = <T,>(src: InboxRoleGatedSource, run: () => Promise<T>) =>
      denied.has(src) ? Promise.resolve(null) : run().catch(note);
    const [approvalsRes, budgetRes, tasksRes, needsHumanRes, agentsRes, failedRes, installRes, notificationsRes] = await Promise.all([
      unlessDenied('approvals', () => api.approvals.list()),
      unlessDenied('budget', () => api.budget.incidents()),
      // Non-admins: `tasks.list` fans out over the viewer's bound agents
      // (gateway agent_id contract) inside the API layer.
      api.tasks.list({ status: 'blocked' }).catch(note),
      // W1-2: a goal-loop task escalated to needs_human is a distinct status
      // from plain `blocked` (task_store.rs) — the Inbox previously never
      // fetched it at all, so it never appeared here despite being exactly
      // the kind of "等你決定" item this page exists for (04 doc §D.6).
      api.tasks.list({ status: 'needs_human' }).catch(note),
      api.agents.list().catch(note),
      unlessDenied('failedRuns', () => api.audit.unifiedLog({ sources: ['channel_failure'], limit: FAILED_RUN_CAP })),
      // Install approval requests actionable by this viewer (manager/admin).
      // Employees are refused by design (Bug#3) — skipped via `unlessDenied`.
      unlessDenied('installs', () => api.installRequests.list()),
      memberId ? api.memberNotifications.list(notificationBefore ? undefined : includedNotification.current, notificationBefore).catch(note) : null,
    ]);
    // L2: a fanned-out task list can come back partial (one bound agent's
    // request failed) — keep its rows, but say part of the Inbox is missing.
    if (tasksRes?.partial_error != null) note(tasksRes.partial_error);
    if (needsHumanRes?.partial_error != null) note(needsHumanRes.partial_error);
    if (seq !== loadSeq.current) return firstFailure == null;
    setLoadError(firstFailure);
    setLoadedNotificationScope(memberId);
    setNextNotificationPage(notificationsRes?.next_before ?? undefined);

    const nameMap: Record<string, string> = {};
    const deptMap: Record<string, string> = {};
    for (const a of agentsRes?.agents ?? []) {
      nameMap[a.name] = a.display_name || a.name;
      const dept = a.department?.trim();
      if (dept) deptMap[a.name] = dept;
    }
    setAgentNames(nameMap);

    const merged: RawEntry[] = [];

    for (const notification of notificationsRes?.items ?? []) {
      if (notification.kind !== 'webchat_session') continue;
      merged.push({
        raw: notification,
        item: {
          id: `notification:${notification.id}`,
          type: 'notification',
          title: intl.formatMessage({ id: 'inbox.notification.threadTitle' }),
          timestamp: notification.written_at,
          urgency: TYPE_URGENCY.notification,
          actionable: notification.read_at == null,
        },
      });
    }

    for (const a of approvalsRes?.approvals ?? []) {
      merged.push({
        raw: a,
        item: {
          id: `approval:${a.id}`,
          type: 'approval',
          question: a.request_kind === 'question',
          // The server sentence for a held conflict carries internal detail;
          // the row says what it is in plain words instead.
          title: approvalListTitle(a, intl.formatMessage),
          agentId: a.agent_id,
          department: deptMap[a.agent_id],
          timestamp: a.created_at,
          urgency: TYPE_URGENCY.approval,
          actionable: true,
          status: 'pending',
          risk: approvalRisk(a.kind, a.payload),
          expiresAt: a.expires_at,
        },
      });
    }

    for (const req of installRes?.requests ?? []) {
      merged.push({
        raw: req,
        item: {
          id: `install:${req.id}`,
          type: 'install',
          title: req.title,
          department: req.requester_department?.trim() || undefined,
          timestamp: req.created_at,
          urgency: TYPE_URGENCY.install,
          actionable: true,
          status: req.stage,
          // W0-9 parity: install requests carry the same TTL countdown shape
          // as approvals — surface it so the row's near-expiry marker (which
          // already exists, don't regress it) also fires for install rows.
          expiresAt: req.expires_at,
        },
      });
    }

    const blockedTasks = [...(tasksRes?.tasks ?? []), ...(needsHumanRes?.tasks ?? [])];
    for (const task of blockedTasks) {
      merged.push({
        raw: task,
        item: {
          id: `blocked:${task.id}`,
          type: 'blocked',
          title: task.title,
          agentId: task.assigned_to || undefined,
          department: task.assigned_to ? deptMap[task.assigned_to] : undefined,
          timestamp: task.updated_at,
          urgency: TYPE_URGENCY.blocked,
          actionable: true,
          status: task.status,
        },
      });
    }

    for (const inc of budgetRes?.incidents ?? []) {
      merged.push({
        raw: inc,
        item: {
          id: `budget:${inc.agent_id}:${inc.ts}`,
          type: 'budget',
          title: intl.formatMessage({ id: 'inbox.budget.title' }, { agent: nameMap[inc.agent_id] ?? inc.agent_id, scope: intl.formatMessage({ id: inc.scope === 'daily' ? 'inbox.budget.daily' : inc.scope === 'monthly' ? 'inbox.budget.monthly' : 'inbox.budget.period' }) }),
          agentId: inc.agent_id,
          department: deptMap[inc.agent_id],
          timestamp: inc.ts,
          urgency: TYPE_URGENCY.budget,
          actionable: true,
          status: inc.event,
        },
      });
    }

    // W2-8: `channel_recovered` resolution rows must never appear as a
    // "沒送出去" item, and a failure a later recovery already resolved for
    // the same channel is dropped too (see `lib/home-overview.ts`).
    for (const ev of excludeRecoveredChannelFailures(failedRes?.events ?? [])) {
      const resolvedAgentId = resolveFailureAgentId(ev.agent_id, agentsRes?.agents ?? []);
      merged.push({
        raw: ev,
        item: {
          id: `failed_run:${ev.agent_id}:${ev.timestamp}`,
          type: 'failed_run',
          title: failedRunTitle(ev, intl.formatMessage, nameMap[ev.agent_id] ?? ev.agent_id),
          agentId: resolvedAgentId,
          department: resolvedAgentId ? deptMap[resolvedAgentId] : undefined,
          channel: channelFailureChannel(ev),
          timestamp: ev.timestamp,
          urgency: TYPE_URGENCY.failed_run,
          actionable: false,
          status: ev.severity,
        },
      });
    }

    // Paint the aggregate sources immediately so the list is usable without
    // waiting on the per-agent decisions poll below.
    setEntries(merged);
    setLoading(false);

    // Decisions require a per-agent call — poll a capped set of agents in
    // small concurrency-limited waves (rather than one N-wide burst) and fold
    // the results into the already-painted list.
    setDecisionCoverage(agentsRes?.agents?.length ?? 0);
    const agentIds = (agentsRes?.agents ?? []).slice(0, DECISION_AGENT_CAP).map((a) => a.name);
    const decisionEntries: RawEntry[] = [];
    for (const wave of chunked(agentIds, DECISION_POLL_CONCURRENCY)) {
      const results = await Promise.all(
        wave.map((name) =>
          api.decisions
            .list(name, 10)
            .then((r) => ({ name, decisions: r?.decisions ?? [] }))
            .catch((error: unknown) => {
              note(error);
              return { name, decisions: [] as DecisionInfo[] };
            }),
        ),
      );
      for (const { name, decisions } of results) {
        for (const d of decisions) {
          decisionEntries.push({
            raw: { agentId: name, decision: d },
            item: {
              id: `decision:${name}:${d.id}`,
              type: 'decision',
              title: d.question,
              agentId: name,
              department: deptMap[name],
              timestamp: d.created_at ?? undefined,
              urgency: TYPE_URGENCY.decision,
              actionable: true,
              status: 'open',
            },
          });
        }
      }
    }
    if (seq !== loadSeq.current) return firstFailure == null;
    setLoadError(firstFailure);
    if (decisionEntries.length > 0) {
      setEntries([...merged, ...decisionEntries]);
    }
    return firstFailure == null;
  }, [intl, memberId, notificationBefore]);

  useEffect(() => {
    if (connectionState !== 'authenticated') return;
    setLoading(true);
    void load().finally(() => setLoading(false));
    const unsubscribe = subscribeInvalidations(INBOX_INVALIDATIONS, load, () => {
      ++loadSeq.current;
    });
    const fallback = setInterval(() => { void load(); }, 5 * 60_000);
    const refreshOnFocus = () => { void load(); };
    if (memberId) window.addEventListener('focus', refreshOnFocus);
    return () => {
      ++loadSeq.current;
      unsubscribe();
      clearInterval(fallback);
      if (memberId) window.removeEventListener('focus', refreshOnFocus);
    };
  }, [connectionState, load, memberId]);

  const visibleEntries = useMemo(() => memberId && connectionState === 'authenticated'
    ? entries : entries.filter(e => e.item.type !== 'notification'), [entries, memberId, connectionState]);
  const items = useMemo(() => visibleEntries.map((e) => e.item), [visibleEntries]);
  const nonArchived = useMemo(() => excludeArchived(items, archived), [items, archived]);

  // Pending badge = actionable, non-archived, not-yet-processed items — a
  // decided approval shouldn't keep inflating the "needs you" count (§C6).
  useEffect(() => {
    if (!loading) {
      const current = actionableInboxItems(items, processed, archived);
      // A partial refresh cannot prove that previously seen work disappeared.
      const missing = loadError == null ? [] : useApprovalsStore.getState().items.filter((old) =>
        old.type !== 'notification' && !items.some((item) => item.id === old.id));
      setInboxItems(actionableInboxItems([...current, ...missing], processed, archived));
    }
  }, [items, archived, processed, loading, loadError, setInboxItems]);

  const findEntry = useCallback((id: string) => visibleEntries.find((e) => e.item.id === id), [visibleEntries]);

  const setNotificationRead = useCallback(async (ids: readonly string[], value: boolean) => {
    let failed = false;
    for (const id of ids) {
      if (useAuthStore.getState().user?.id !== memberId) return;
      try { await api.memberNotifications.setRead(id, value); }
      catch { failed = true; }
    }
    if (useAuthStore.getState().user?.id !== memberId) return;
    if (failed) toast.error(t('inbox.notification.unavailable'));
    await load();
  }, [load, memberId, t]);

  // ── State mutators ──────────────────────────────────────────────────────────
  const markRead = useCallback((id: string) => {
    const memberItem = notificationId(id);
    if (memberItem) {
      if (findEntry(id)?.item.actionable) void setNotificationRead([memberItem], true);
      return;
    }
    setRead((prev) => {
      if (prev.has(id)) return prev;
      const next = withId(prev, id);
      persistIdSet(READ_KEY, next);
      return next;
    });
  }, [findEntry, setNotificationRead]);

  const markUnread = useCallback((id: string) => {
    const memberItem = notificationId(id);
    if (memberItem) {
      void setNotificationRead([memberItem], false);
      return;
    }
    setRead((prev) => {
      if (!prev.has(id)) return prev;
      const next = withoutId(prev, id);
      persistIdSet(READ_KEY, next);
      return next;
    });
  }, [setNotificationRead]);

  const archive = useCallback(
    (item: InboxItem) => {
      const entry = findEntry(item.id);
      if (!entry) return;
      if (!canArchiveInboxItem(item, processed.has(item.id))) { toast.error(t('inbox.archiveBlocked')); return; }
      setArchived((prev) => {
        const next = withId(prev, item.id);
        persistIdSet(ARCHIVED_KEY, next);
        return next;
      });
      setUndoStack((s) => [entry, ...s].slice(0, 20));
      setSelectedId((cur) => (cur === item.id ? null : cur));
      toast.success(t('inbox.archivedToast'));

    },
    [findEntry, processed, t],
  );

  const undo = useCallback(() => {
    setUndoStack((s) => {
      if (s.length === 0) return s;
      const [restored, ...rest] = s;
      setArchived((prev) => {
        const next = withoutId(prev, restored.item.id);
        persistIdSet(ARCHIVED_KEY, next);
        return next;
      });
      return rest;
    });
  }, []);

  // Archive removes the focused row, so undo must also work from the page.
  useEffect(() => {
    if (undoStack.length === 0) return;
    const onKeyDown = (event: KeyboardEvent) => {
      const target = event.target;
      if (target instanceof Element && target.closest('input, textarea, select, [contenteditable]:not([contenteditable="false"])')) return;
      if (event.defaultPrevented || event.altKey || !(event.metaKey || event.ctrlKey) || event.key.toLowerCase() !== 'z' || event.shiftKey) return;
      event.preventDefault();
      undo();
    };
    document.addEventListener('keydown', onKeyDown);
    return () => document.removeEventListener('keydown', onKeyDown);
  }, [undoStack.length, undo]);

  // Mark a resolved item processed (§C6) and close its detail. Unlike
  // `archive`, this does NOT hide the row outright — it graduates out of the
  // action-required tabs (`ACTION_QUEUE_TABS`) but stays visible, sunk to the
  // bottom, everywhere else. There is no undo: a server-decided item can't be
  // cheaply un-decided, so this axis has no undo stack (unlike `archive`'s).
  const markProcessed = useCallback((id: string) => {
    setProcessed((prev) => {
      if (prev.has(id)) return prev;
      const next = withId(prev, id);
      persistIdSet(PROCESSED_KEY, next);
      return next;
    });
    setSelectedId((cur) => (cur === id ? null : cur));
  }, []);

  // The server records a decision only after its effect succeeded, so a
  // failed decide leaves the item pending: keep the row and show why.
  const [decideErrors, setDecideErrors] = useState<Record<string, unknown>>({});

  const decide = useCallback(
    async (item: InboxItem, approve: boolean, renderedDigest?: string, reachDigest?: string) => {
      const entry = findEntry(item.id);
      if (!entry) return;
      const a = entry.raw as ApprovalItem;
      // v1.82: a view that renders the complete card (autopilot actions)
      // passes the digest of exactly what it rendered.
      const digest = renderedDigest ?? a.digest ?? undefined;
      setDecideErrors((prev) => {
        if (!(item.id in prev)) return prev;
        const { [item.id]: _cleared, ...rest } = prev;
        return rest;
      });
      try {
        // v1.81 P1 break-glass: see lib/break-glass.ts.
        const res = await withBreakGlass(
          (token) => (token
            ? api.approvals.decide(a.id, approve, undefined, digest, token, reachDigest)
            : api.approvals.decide(a.id, approve, undefined, digest, undefined, reachDigest)),
          { purpose: 'decide' },
        );
        if (approve) setApprovedToday(bumpApprovedToday());
        // A knowledge-quarantine decision says what happened to the memory;
        // every other kind keeps the generic text.
        const knowledge = parseKnowledgeQuarantine(a.kind, a.payload, a.summary);
        const result = knowledge ? quarantineResultMessage(res, knowledge.variant) : null;
        toast.success(
          result
            ? intl.formatMessage({ id: result.id }, result.values)
            : approve
              ? intl.formatMessage({ id: 'approvals.approvedToast' }, { summary: a.summary })
              : t('inbox.approval.rejectedToast'),
        );
        setOutcomes((previous) => ({ ...previous, [item.id]: approve ? 'approved' : 'denied' }));
        markProcessed(item.id);
      } catch (e) {
        setDecideErrors((prev) => ({ ...prev, [item.id]: e }));
        toast.error(orgErrorCode(e) === 'reach_changed' ? t('orgReach.changed') : intl.formatMessage({ id: 'toast.error.actionFailed' }, { message: formatError(e) }));
      }
    },
    [findEntry, intl, t, markProcessed],
  );

  // Open a row in the detail pane (marks it read).
  const select = useCallback(
    (item: InboxItem) => {
      markRead(item.id);
      setSelectedId(item.id);
    },
    [markRead],
  );

  // H5 deep link resolution: once the first aggregate load settles, try to
  // match `?item=<id>` against the loaded entries and open it — same as
  // clicking the row. Matched with a suffix fallback (`endsWith(':' + id)`)
  // because a gateway-side push (`deep_link.rs`) only ever has the bare
  // `ApprovalRecord`/`InstallRequest` id, not the frontend's type-prefixed
  // `approval:<id>`/`install:<id>` form — a dashboard-originated link (e.g.
  // `NeedsAttentionList`) already passes the prefixed id, which matches
  // exactly. Runs at most once (`deepLinkAppliedRef`): a miss on the first
  // (aggregate) paint is not retried once the deferred decisions poll lands,
  // so it never fights a manual selection made in between.
  useEffect(() => {
    if (loading || deepLinkAppliedRef.current
      || (includedNotification.current && (!memberId || loadedNotificationScope !== memberId))) return;
    deepLinkAppliedRef.current = true;
    const param = deepLinkItemRef.current;
    if (param) {
      const match = visibleEntries.find((e) => e.item.id === param || (e.item.type !== 'notification' && e.item.id.endsWith(`:${param}`)));
      if (match) select(match.item);
      else if (includedNotification.current) toast.error(t('inbox.notification.unavailable'));
    }
    setSelectionReady(true);
  }, [loading, visibleEntries, select, memberId, loadedNotificationScope, t]);

  // Mirror the open item back into the URL so the current view is
  // bookmarkable/shareable (H5). `replace: true` avoids stacking a history
  // entry per row click.
  useEffect(() => {
    if (!selectionReady || searchParams.get('item') === selectedId) return;
    setSearchParams(
      (prev) => {
        const next = new URLSearchParams(prev);
        if (selectedId) next.set('item', selectedId);
        else next.delete('item');
        return next;
      },
      { replace: true },
    );
  }, [selectedId, selectionReady, searchParams, setSearchParams]);

  const markAllRead = useCallback(() => {
    const pending = nonArchived.flatMap(item => {
      const id = item.actionable ? notificationId(item.id) : undefined;
      return id ? [id] : [];
    });
    if (pending.length > 0) void setNotificationRead(pending, true);
    setRead((prev) => {
      let next = prev;
      for (const it of nonArchived) if (it.type !== 'notification' && !next.has(it.id)) next = withId(next, it.id);
      persistIdSet(READ_KEY, next);
      return next;
    });
  }, [nonArchived, setNotificationRead]);

  const isUnread = useCallback((item: InboxItem) => item.type === 'notification' ? item.actionable : !read.has(item.id), [read]);
  const isProcessed = useCallback((item: InboxItem) => processed.has(item.id), [processed]);

  const availableDepartments = useMemo(() => distinctDepartments(nonArchived), [nonArchived]);
  const activeDepartment = departmentFilter !== 'all' && availableDepartments.includes(departmentFilter)
    ? departmentFilter
    : 'all';
  const scopedNonArchived = useMemo(
    () => filterByDepartment(nonArchived, activeDepartment),
    [nonArchived, activeDepartment],
  );

  // ── Tab population + grouping ────────────────────────────────────────────────
  // §C6 / 04 doc §E11: the action-required tabs ("我的"/"受阻") graduate a
  // processed item out entirely; every other tab keeps it (sunk to the
  // bottom via `sinkProcessed` below) rather than hiding it outright.
  const tabItems = useMemo(() => {
    const readIds = new Set(read);
    for (const item of scopedNonArchived) {
      if (item.type === 'notification' && !item.actionable) readIds.add(item.id);
    }
    const base = filterByTab(scopedNonArchived, prefs.tab, { readIds });
    return ACTION_QUEUE_TABS.includes(prefs.tab) ? excludeProcessed(base, processed) : base;
  }, [scopedNonArchived, prefs.tab, read, processed]);
  const filtered = useMemo(() => {
    if (prefs.tab !== 'all') return tabItems;
    return filterByStatus(filterByCategory(tabItems, prefs.categoryFilter), prefs.statusFilter);
  }, [tabItems, prefs.tab, prefs.categoryFilter, prefs.statusFilter]);
  const statuses = useMemo(() => distinctStatuses(tabItems), [tabItems]);
  const sorted = useMemo(
    () => sinkProcessed(sortInbox(filtered, prefs.tab === 'mine' ? 'urgency' : prefs.sortBy), processed),
    [filtered, prefs.tab, prefs.sortBy, processed],
  );

  const groupLabel = useCallback(
    (key: string, by: InboxGroupBy, sample: InboxItem): string => {
      if (by === 'type') return t(TYPE_META[sample.type].labelKey);
      if (by === 'agent') return key === '—' ? t('inbox.group.system') : agentName(key);
      if (by === 'channel') return key.startsWith('type:') ? t(TYPE_META[sample.type].labelKey) : key;
      return key;
    },
    [t, agentName],
  );

  const groups = useMemo<InboxGroup[]>(() => {
    if (prefs.tab === 'blocked') {
      const buckets: Record<string, InboxItem[]> = { decide: [], input: [], attention: [] };
      for (const it of sorted) buckets[blockedBucket(it)].push(it);
      return BLOCKED_BUCKET_ORDER.filter((b) => buckets[b].length).map((b) => ({
        key: b,
        label: t(`inbox.blocked.${b}`),
        hint: t(`inbox.blocked.${b}Hint`),
        items: buckets[b],
      }));
    }
    if (prefs.groupBy === 'none' || prefs.tab === 'mine') {
      return [{ key: '', items: sorted }];
    }
    const map = new Map<string, InboxItem[]>();
    for (const it of sorted) {
      const k = groupKeyOf(it, prefs.groupBy);
      const arr = map.get(k);
      if (arr) arr.push(it);
      else map.set(k, [it]);
    }
    return [...map.entries()].map(([k, its]) => ({
      key: k,
      label: groupLabel(k, prefs.groupBy, its[0]),
      items: its,
    }));
  }, [sorted, prefs.tab, prefs.groupBy, t, groupLabel]);

  const rowLabels: InboxRowLabels = useMemo(
    () => ({
      // §C.3: a needs_human task shares "等你決定" with an approval's
      // `pending` status — show that instead of the generic "受阻" category
      // label, the single biggest vocabulary payoff of the object-model
      // convergence (04 doc §C.3).
      typeLabel: (item) =>
        processed.has(item.id) ? t(statusLabelKey(outcomes[item.id] ?? item.status ?? '') ?? 'inbox.processed.receipt') : item.question ? t('inbox.type.question') : item.type === 'blocked' && item.status === 'needs_human'
          ? t('inbox.status.pending')
          : t(TYPE_META[item.type].labelKey),
      riskLabel: (level: RiskLevel) => t(`approval.risk.${level}`),
      archive: t('inbox.action.archive'),
      archiveBlocked: t('inbox.archiveBlocked'),
      nearExpiry: t('inbox.approval.nearExpiry'),
      nearExpiryTooltip: t('inbox.approval.nearExpiryTooltip'),
      processedTooltip: t('inbox.processed.tooltip'),
    }),
    [t, processed, outcomes],
  );

  // ── Fatigue signals (arXiv:2606.08919) ──────────────────────────────────────
  const approvalKinds = useMemo(
    () => entries.filter((e) => e.item.type === 'approval').map((e) => (e.raw as ApprovalItem).kind),
    [entries],
  );
  const batches = useMemo(() => similarBatches(approvalKinds), [approvalKinds]);
  const approvalKindLabel = useCallback(
    (kind: string) => {
      const key = `approvals.kind.${kind}`;
      const label = t(key);
      return label === key ? t('approvals.kind.unknown') : label;
    },
    [t],
  );

  // §C.2/§C.3: never print a raw internal status token in the "全部" tab's
  // status filter — fall back to the raw token only when there's no vocab
  // mapping (open-ended values like a failed-run severity).
  const statusFilterLabel = useCallback(
    (status: string) => {
      const key = statusLabelKey(status);
      return key ? t(key) : t('inbox.status.other');
    },
    [t],
  );

  const tabItemsFor = useCallback(
    (tab: InboxTab) => {
      const base = filterByTab(scopedNonArchived, tab, { readIds: read });
      return ACTION_QUEUE_TABS.includes(tab) ? excludeProcessed(base, processed) : base;
    },
    [scopedNonArchived, read, processed],
  );

  const canArchive = true;

  // Keep the selection valid as the loaded set changes. Checked against
  // `nonArchived` (tab-independent), not the current tab's filtered `sorted`
  // list: the detail pane already renders off `entries` regardless of the
  // active tab (`findEntry` below), so clearing the selection just because
  // the current tab's filter excludes it would fight that — most sharply for
  // the H5 deep-link flow, where `select()` marks the item read as a side
  // effect and could otherwise immediately fall out of an `unread`-tab view
  // and get its own just-applied selection wiped. Also gated on `!loading`
  // so the deep-link resolution above has a chance to run before this ever
  // sees an (still-empty) entry set and clears it.
  useEffect(() => {
    if (loading) return;
    if (selectedId && !nonArchived.some((it) => it.id === selectedId)) setSelectedId(null);
  }, [loading, nonArchived, selectedId]);

  const selectedEntry = selectedId ? findEntry(selectedId) : undefined;

  const openNotification = useCallback(async (id: string) => {
    try {
      const { source } = await api.memberNotifications.open(id);
      if (useAuthStore.getState().user?.id !== memberId) return;
      if (source.kind !== 'webchat_session') throw new Error();
      const resumed = await useConversationsStore.getState().resume({
        session_id: source.session_id, agent_id: source.agent_id,
        title: '', channel: 'webchat', last_active: '', turns: 0, tokens: 0,
      });
      if (!resumed) throw new Error();
      if (useAuthStore.getState().user?.id === memberId) navigate('/chat');
    } catch {
      toast.error(t('inbox.notification.unavailable'));
      void load();
    }
  }, [load, memberId, navigate, t]);

  // ── Detail pane body ─────────────────────────────────────────────────────────
  const detailBody = useMemo<ReactNode>(() => {
    if (!selectedEntry) return null;
    const { item, raw } = selectedEntry;
    // §C.3: mirrors `rowLabels.typeLabel` — a needs_human task's detail panel
    // must say the same "等你決定" the row does, not the generic "受阻".
    const typeLabel =
      item.type === 'blocked' && item.status === 'needs_human'
        ? t('inbox.status.pending')
        : t(TYPE_META[item.type].labelKey);
    if (processed.has(item.id) && item.type !== 'approval' && item.type !== 'install') {
      return <DetailShell icon={TYPE_META[item.type].icon} title={item.title} typeLabel={t('inbox.processed.receipt')}>
        <p>{taskOutcomes[item.id] ? t(`inbox.needsHuman.${taskOutcomes[item.id]}Toast`) : t('inbox.processed.receipt')}</p>
      </DetailShell>;
    }
    switch (item.type) {
      case 'notification':
        return <DetailShell icon={TYPE_META.notification.icon} title={item.title} typeLabel={typeLabel}>
          <Button variant="outline" onClick={() => void openNotification((raw as MemberNotification).id)}>
            {t('inbox.notification.open')}
          </Button>
        </DetailShell>;
      case 'approval':
        return (
          <ApprovalDetailPanel
            key={item.id}
            processed={processed.has(item.id)}
            outcome={outcomes[item.id]}
            approval={raw as ApprovalItem}
            agentName={agentName((raw as ApprovalItem).agent_id)}
            onApprove={(renderedDigest, reachDigest) => decide(item, true, renderedDigest, reachDigest)}
            onReject={() => decide(item, false)}
            decideError={decideErrors[item.id]}
            onDecided={(outcome) => { if (outcome) setOutcomes((previous) => ({ ...previous, [item.id]: outcome })); markProcessed(item.id); }}
          />
        );
      case 'install': {
        const req = raw as InstallRequestInfo;
        // W1-2 / 04 doc §E17: self-contained in the Inbox — no more bouncing
        // to `/approvals` just to see (or act on) an install request's detail.
        return <InstallDetailPanel key={item.id} processed={processed.has(item.id)} outcome={outcomes[item.id]} request={req} onDecided={(outcome) => { if (outcome) setOutcomes((previous) => ({ ...previous, [item.id]: outcome })); markProcessed(item.id); }} />;
      }
      case 'blocked': {
        const task = raw as TaskInfo;
        // A needs_human task gets the full "等你決定" treatment (retry/mark
        // complete/abandon) — a plain blocked task (no goal-loop escalation)
        // keeps the lighter read-only view; there is no defined resolution
        // protocol for it here.
        if (task.status === 'needs_human') {
          return (
            <NeedsHumanTaskPanel
              task={task}
              typeLabel={typeLabel}
              agentName={item.agentId ? agentName(item.agentId) : undefined}
              onOutcome={(action) => setTaskOutcomes((previous) => ({ ...previous, [item.id]: action }))}
              onResolved={() => markProcessed(item.id)}
            />
          );
        }
        return (
          <DetailShell
            icon={TYPE_META.blocked.icon}
            title={item.title}
            typeLabel={typeLabel}
            agentId={item.agentId}
            agentName={item.agentId ? agentName(item.agentId) : undefined}
          >
            {task.blocked_reason && (
              <p className="rounded-lg bg-destructive/10 px-3 py-2 text-sm text-destructive">{task.blocked_reason}</p>
            )}
            <div className="flex flex-wrap items-center gap-2">
              <Button variant="brand" onClick={() => navigate(`/tasks/${task.id}`)}>
                <ExternalLink />
                {t('inbox.detail.viewTask')}
              </Button>
              {/* W2-3 reverse handoff (E8): jump back to the /goal conversation. */}
              <OpenInChannelButton channel={task.channel} link={task.channel_link} variant="outline" />
            </div>
          </DetailShell>
        );
      }
      case 'budget': {
        const incident = raw as BudgetIncident;
        return (
          <DetailShell
            icon={TYPE_META.budget.icon}
            title={item.title}
            typeLabel={typeLabel}
            agentId={item.agentId}
            agentName={item.agentId ? agentName(item.agentId) : undefined}
          >
            <p className="text-sm">{intl.formatMessage({ id: 'inbox.budget.detail' }, {
              scope: t(incident.scope === 'daily' ? 'inbox.budget.daily' : incident.scope === 'monthly' ? 'inbox.budget.monthly' : 'inbox.budget.period'),
              spent: intl.formatNumber(incident.spent_cents / 100, { style: 'currency', currency: 'USD' }),
              cap: intl.formatNumber(incident.cap_cents / 100, { style: 'currency', currency: 'USD' }),
            })}</p>
            <Button variant="brand" onClick={() => navigate('/manage/billing')}>
              <ExternalLink />
              {t('inbox.detail.viewBilling')}
            </Button>
          </DetailShell>
        );
      }
      case 'decision':
        return (
          <DetailShell
            icon={TYPE_META.decision.icon}
            title={item.title}
            typeLabel={typeLabel}
            agentId={item.agentId}
            agentName={item.agentId ? agentName(item.agentId) : undefined}
          >
            <div className="flex flex-wrap items-center gap-2">
              <Button variant="brand" onClick={() => navigate(`/agents/${encodeURIComponent(item.agentId ?? '')}`)}>
                <ExternalLink />
                {t('inbox.detail.viewAgent')}
              </Button>
              <Button variant="outline" onClick={() => archive(item)}>
                <Check />
                {t('inbox.detail.dismiss')}
              </Button>
            </div>
          </DetailShell>
        );
      case 'failed_run':
        return (
          <DetailShell
            icon={TYPE_META.failed_run.icon}
            title={item.title}
            typeLabel={typeLabel}
            agentId={item.agentId}
            agentName={item.agentId ? agentName(item.agentId) : undefined}
          >
            <p className="text-sm">{t('inbox.failedRun.summary')}</p>
            <Button variant="brand" onClick={() => {
              const event = raw as UnifiedAuditEvent;
              navigate(failedRunHref({ runId: failureRunId(event), agentId: item.agentId }));
            }}><ExternalLink />{t('inbox.detail.viewRun')}</Button>
          </DetailShell>
        );
    }
  }, [selectedEntry, agentName, decide, decideErrors, markProcessed, navigate, archive, processed, outcomes, taskOutcomes, intl, t, openNotification]);

  // ── Left column: header + tabs + list ────────────────────────────────────────
  const listColumn = (
    <div className="flex h-full min-h-0 w-full flex-col overflow-hidden">
      <PageHeader hideTrigger>
        <InboxIcon className="size-4 shrink-0 text-muted-foreground" />
        <h1 className="truncate text-sm font-medium">{t('inbox.title')}</h1>
        <span className="font-mono text-xs tabular-nums text-muted-foreground">{inboxCount}</span>
        <div className="ml-auto flex items-center gap-1">
          {memberId && <BrowserPushSettings />}
          {memberId && isAdmin && connectionState === 'authenticated' && <SendMemberNotification agents={agentNames} onChange={() => void load()} />}
          {undoStack.length > 0 && (
            <Button variant="ghost" size="icon-sm" onClick={undo} title={t('inbox.undo')} aria-label={t('inbox.undo')}>
              <Undo2 />
            </Button>
          )}
          <Button variant="ghost" size="icon-sm" onClick={markAllRead} title={t('inbox.markAllRead')} aria-label={t('inbox.markAllRead')}>
            <CheckCheck />
          </Button>
          <DropdownMenu>
            <DropdownMenuTrigger
              render={
                <Button variant="ghost" size="icon-sm" aria-label={t('inbox.group.label')}>
                  <SlidersHorizontal />
                </Button>
              }
            />
            <DropdownMenuContent className="min-w-44">
              <DropdownMenuLabel>{t('inbox.group.label')}</DropdownMenuLabel>
              {GROUP_OPTIONS.map((g) => (
                <DropdownMenuItem
                  key={g}
                  disabled={prefs.tab === 'blocked' || prefs.tab === 'mine'}
                  onClick={() => updatePrefs({ groupBy: g })}
                  className={cn(prefs.groupBy === g && 'font-medium text-foreground')}
                >
                  <span className="flex-1">{t(`inbox.group.${g}`)}</span>
                  {prefs.groupBy === g && <Check className="size-3.5 text-brand" />}
                </DropdownMenuItem>
              ))}
              <DropdownMenuSeparator />
              <DropdownMenuLabel>{t('inbox.sort.label')}</DropdownMenuLabel>
              {SORT_OPTIONS.map((s) => (
                <DropdownMenuItem
                  key={s}
                  disabled={prefs.tab === 'mine'}
                  onClick={() => updatePrefs({ sortBy: s })}
                  className={cn(prefs.sortBy === s && 'font-medium text-foreground')}
                >
                  <span className="flex-1">{t(`inbox.sort.${s}`)}</span>
                  {prefs.sortBy === s && <Check className="size-3.5 text-brand" />}
                </DropdownMenuItem>
              ))}
              {prefs.tab === 'all' && (
                <>
                  <DropdownMenuSeparator />
                  <DropdownMenuLabel>{t('inbox.filter.category')}</DropdownMenuLabel>
                  {CATEGORY_OPTIONS.map((c) => (
                    <DropdownMenuItem
                      key={c}
                      onClick={() => updatePrefs({ categoryFilter: c })}
                      className={cn(prefs.categoryFilter === c && 'font-medium text-foreground')}
                    >
                      <span className="flex-1">{c === 'all' ? t('inbox.filter.all') : t(`inbox.type.${c}`)}</span>
                      {prefs.categoryFilter === c && <Check className="size-3.5 text-brand" />}
                    </DropdownMenuItem>
                  ))}
                  {statuses.length > 0 && (
                    <>
                      <DropdownMenuLabel>{t('inbox.filter.status')}</DropdownMenuLabel>
                      <DropdownMenuItem
                        onClick={() => updatePrefs({ statusFilter: 'all' })}
                        className={cn(prefs.statusFilter === 'all' && 'font-medium text-foreground')}
                      >
                        <span className="flex-1">{t('inbox.filter.all')}</span>
                        {prefs.statusFilter === 'all' && <Check className="size-3.5 text-brand" />}
                      </DropdownMenuItem>
                      {statuses.map((s) => (
                        <DropdownMenuItem
                          key={s}
                          onClick={() => updatePrefs({ statusFilter: s })}
                          className={cn(prefs.statusFilter === s && 'font-medium text-foreground')}
                        >
                          <span className="flex-1 truncate">{statusFilterLabel(s)}</span>
                          {prefs.statusFilter === s && <Check className="size-3.5 text-brand" />}
                        </DropdownMenuItem>
                      ))}
                    </>
                  )}
                </>
              )}
            </DropdownMenuContent>
          </DropdownMenu>
        </div>
      </PageHeader>

      <Tabs className="min-w-0 shrink-0" value={prefs.tab} onValueChange={(value) => updatePrefs({ tab: value as InboxTab })} variant="line">
        <TabsList aria-label={t('inbox.title')} className="overflow-x-auto border-b border-surface-border px-2 py-2">
          {INBOX_TABS.map((tab) => <TabsTab key={tab} value={tab} className="shrink-0 whitespace-nowrap">
            {t(`inbox.tab.${tab}`)}
            {tabItemsFor(tab).length > 0 && <span className="font-mono text-xs tabular-nums">{tabItemsFor(tab).length}</span>}
          </TabsTab>)}
        </TabsList>
      </Tabs>
      {availableDepartments.length > 0 && (
        <div
          role="group"
          aria-label={t('inbox.filter.department')}
          data-testid="inbox-department-filter"
          className="flex shrink-0 items-center gap-1 overflow-x-auto border-b border-surface-border bg-surface-soft/50 px-2.5 py-1.5"
        >
          <button
            type="button"
            aria-pressed={activeDepartment === 'all'}
            onClick={() => setDepartmentFilter('all')}
            className={cn(
              'console-transition shrink-0 rounded-md px-2 py-1 text-xs font-medium',
              activeDepartment === 'all'
                ? 'bg-primary text-primary-foreground'
                : 'text-muted-foreground hover:bg-surface-hover hover:text-foreground',
            )}
          >
            {t('inbox.filter.allDepartments')}
          </button>
          {availableDepartments.map((dept) => (
            <button
              key={dept}
              type="button"
              aria-pressed={activeDepartment === dept}
              onClick={() => setDepartmentFilter(dept)}
              className={cn(
                'console-transition shrink-0 rounded-md px-2 py-1 text-xs font-medium',
                activeDepartment === dept
                  ? 'bg-primary text-primary-foreground'
                  : 'text-muted-foreground hover:bg-surface-hover hover:text-foreground',
              )}
            >
              {dept}
            </button>
          ))}
        </div>
      )}
      {decisionCoverage > DECISION_AGENT_CAP && <p role="status" className="px-3 py-2 text-xs text-muted-foreground">{intl.formatMessage({ id: 'inbox.decisionCoverage' }, { cap: DECISION_AGENT_CAP, total: decisionCoverage })}</p>}

      {/* Fatigue hint (compact). */}
      {(approvedToday > 0 || batches.length > 0) && (
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1 border-b border-surface-border px-3 py-1.5 text-xs text-muted-foreground" role="status">
          {approvedToday > 0 && (
            <span className={cn(approvedToday >= FATIGUE_NUDGE_THRESHOLD && 'font-medium text-warning')}>
              {intl.formatMessage({ id: 'approval.fatigue.today' }, { count: approvedToday })}
              {approvedToday >= FATIGUE_NUDGE_THRESHOLD && ` · ${t('approval.fatigue.nudge')}`}
            </span>
          )}
          {batches.map((b) => (
            <span key={b.kind} className="rounded bg-muted px-1.5 py-0.5">
              {intl.formatMessage({ id: 'approval.batch.hint' }, { count: b.count, kind: approvalKindLabel(b.kind) })}
            </span>
          ))}
        </div>
      )}

      {/* List */}
      <div className="min-h-0 flex-1 overflow-y-auto px-2 py-1">
        {prefs.tab === 'all' && <OwnerApprovalSection />}
        {loading ? (
          <div className="space-y-2 p-2">
            {Array.from({ length: 5 }).map((_, i) => (
              <Skeleton key={i} className="h-10 w-full" />
            ))}
          </div>
        ) : (
          <>
            {loadError != null && (
              <ErrorState
                variant="inline"
                className="mb-3"
                title={t('inbox.partialLoad')}
                error={loadError}
                onRetry={() => void load()}
              />
            )}
            <InboxList
              groups={groups}
              canArchive={canArchive}
              agentName={agentName}
              labels={rowLabels}
              selectedId={selectedId}
              isUnread={isUnread}
              isProcessed={isProcessed}
              onSelect={select}
              onArchive={archive}
              onUnread={(item) => markUnread(item.id)}
              onUndo={undo}
              emptyState={
                <Empty icon={InboxIcon} title={t(inboxCount === 0 ? 'inbox.empty' : 'inbox.emptyTab')} variant="dashed" className="mt-6" />
              }
            />
            {memberId && prefs.tab === 'all' && (notificationBefore || nextNotificationPage) &&
              <div className="flex flex-wrap justify-end gap-2 px-2 py-3">
                {notificationBefore && <Button variant="ghost" size="sm" onClick={() => setNotificationBefore(undefined)}>
                  {t('inbox.notification.latest')}
                </Button>}
                {nextNotificationPage && <Button variant="ghost" size="sm" onClick={() => setNotificationBefore(nextNotificationPage)}>
                  {t('inbox.notification.older')}
                </Button>}
              </div>}
          </>
        )}
      </div>
      {/* Keyboard shortcuts (j/k/Enter…) are meaningless on touch devices —
          hide the hint below the md breakpoint / on the mobile layout (#8). */}
      <p className="hidden shrink-0 border-t border-surface-border px-3 py-1.5 text-xs text-muted-foreground md:block">
        {t('inbox.keyboardHint')}
      </p>
    </div>
  );

  // ── Detail column ────────────────────────────────────────────────────────────
  const detailColumn = (
    <div className="flex h-full min-h-0 w-full flex-col overflow-hidden">
      {isMobile && selectedEntry && (
        <div className="flex h-12 shrink-0 items-center gap-2 border-b border-surface-border px-2">
          <Button variant="ghost" size="icon-sm" onClick={() => setSelectedId(null)} aria-label={t('common.back')}>
            <ArrowLeft />
          </Button>
          <span className="truncate text-sm font-medium">{selectedEntry.item.title}</span>
        </div>
      )}
      {selectedEntry && !canArchiveInboxItem(selectedEntry.item, processed.has(selectedEntry.item.id)) && <p className="shrink-0 border-b border-surface-border px-4 py-2 text-xs text-muted-foreground">{t('inbox.archiveBlocked')}</p>}
      {selectedEntry ? (
        <div key={selectedEntry.item.id} data-testid="inbox-detail-content" className={cn('min-h-0 flex-1 p-4 md:p-6', !processed.has(selectedEntry.item.id) && !selectedEntry.item.question && (selectedEntry.item.type === 'approval' || selectedEntry.item.type === 'install') ? 'flex flex-col overflow-hidden' : 'overflow-y-auto')}>{detailBody}</div>
      ) : (
        <div className="flex h-full flex-col items-center justify-center gap-3 p-6 text-center">
          <InboxIcon className="size-10 text-muted-foreground/30" />
          <p className="text-sm text-muted-foreground">{t('inbox.detail.empty')}</p>
        </div>
      )}
    </div>
  );

  // ── Whole-inbox empty (nothing in any tab, not loading). ─────────────────────
  const totallyEmpty = !loading && nonArchived.length === 0;

  return (
    <div data-testid="inbox-page" className="flex min-h-0 min-w-0 flex-1 overflow-hidden">
      {isMobile ? (
        selectedEntry ? (
          detailColumn
        ) : totallyEmpty ? (
          <div className="flex h-full w-full flex-col">
            {listColumn}
          </div>
        ) : (
          <div className="h-full min-h-0 w-full">{listColumn}</div>
        )
      ) : (
        <ResizablePanelGroup orientation="horizontal" id="inbox-split" className="h-full w-full">
          <ResizablePanel defaultSize={320} minSize={240} maxSize={480} className="border-r border-surface-border">
            {listColumn}
          </ResizablePanel>
          <ResizableHandle />
          <ResizablePanel minSize="40">{detailColumn}</ResizablePanel>
        </ResizablePanelGroup>
      )}
    </div>
  );
}
