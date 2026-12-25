import { useSelectableAgents } from '@/lib/data-scope';
import { chatEntryLabel } from '@/lib/task-entry-visibility';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { useNavigate, useSearchParams } from 'react-router';
import {
  AlertTriangle,
  Check,
  ChevronDown,
  ChevronRight,
  Hand,
  Inbox,
  Lock,
  Pin,
  Plus,
  RefreshCw,
  Search,
  Target,
  Trash2,
} from 'lucide-react';

import { api, type CriteriaLedger, type TaskInfo } from '@/lib/api';
import { DiscoverySection } from '@/components/tasks/DiscoverySection';
import { ScheduledAssignmentsSection } from '@/components/tasks/ScheduledAssignmentsSection';
import { formatHms, timeAgo } from '@/lib/format';
import { toast, formatError } from '@/lib/toast';
import { useAgentsStore } from '@/stores/agents-store';
import { useOpenAssign } from '@/hooks/useOpenAssign';
import { useAuthStore } from '@/stores/auth-store';
import { useConnectionStore } from '@/stores/connection-store';
import { CriteriaLedgerView, PauseReasonChip, TaskListActionsMenu, RenameTaskDialog } from '@/components/task';
import { computeGoalQuotaMetrics, parseFrozenCriteriaLines } from '@/components/task/goal-criteria';
import {
  ActorAvatar,
  Button,
  Card,
  CardContent,
  CollectionPageState,
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
  Input,
  Select,
  SelectTrigger,
  SelectValue,
  SelectContent,
  SelectItem,
  Spinner,
  Switch,
  useErrorMessage,
} from '@/components/mds';

/**
 * GoalsPage (`/goals`) — assign and manage autonomous goal-loop tasks.
 *
 * Everything the channel `/goal` command can do, from the dashboard: assign
 * a goal to an AI employee (with acceptance criteria), watch every judge
 * round of the loop, and intervene at the human nodes — pending kickoff
 * approvals (collaborator/consultant autonomy) and `needs_human`
 * escalations (retry / mark done / abandon / take over). Interventions go
 * through the same fail-closed path as the channel buttons
 * (`tasks.goal_decide`), never a bare status write.
 *
 * I-2c (2026-08-15): the per-task detail used to live in a page-local dialog
 * (`GoalDetailDialog`, `?task=<id>`) with its own timeline/contract/kickoff
 * rendering — a second detail UI diverging from `/tasks/:id`'s four-tab
 * page. That content now lives in `/tasks/:id` (via the shared
 * `GoalLoopPanel` pieces), so opening a task here just navigates there;
 * `?task=<id>` is kept as a redirect-only compatibility shim for existing
 * entry points (the `/assign` page still lands on this URL after creating a goal).
 */

const ACTIVE_STATUSES = ['todo', 'pending', 'in_progress', 'review', 'revising'] as const;
const WAITING_STATUSES = ['needs_human'] as const;
const FINISHED_STATUSES = ['done', 'cancelled', 'failed', 'blocked'] as const;

/** I-3b: page size for the 已結束／已封存 section's "load more" pagination
 *  (replaces the old client-side `.slice(0, 20)` hard cutoff). */
const LIST_PAGE_SIZE = 20;
/** The agent-filter value for "tasks I handed over" (`tasks.list_page`
 *  with `on_behalf_of: 'me'`); never a real staff id (ids have no `_` lead). */
const ASSIGNED_BY_ME = '__assigned_by_me__';
/** Unfinished goals shown in the waiting / active sections in that view. */
const MINE_ACTIVE_LIMIT = 200;

function statusTone(status: string): string {
  switch (status) {
    case 'needs_human':
      return 'text-status-ask-ink';
    case 'done':
      return 'text-status-allow-ink';
    case 'cancelled':
    case 'failed':
      return 'text-status-block-ink';
    case 'review':
    case 'revising':
      return 'text-chart-1';
    default:
      return 'text-muted-foreground';
  }
}

function GoalStatusBadge({ status }: { status: string }) {
  const intl = useIntl();
  return (
    <span className={`shrink-0 text-xs font-medium ${statusTone(status)}`}>
      {intl.formatMessage({ id: `goals.status.${status}`, defaultMessage: status })}
    </span>
  );
}

/**
 * Single primary CTA (Retry) + accessible overflow menu for secondary and
 * destructive needs_human decisions (eliminates the flat 4-button card wall
 * and protects Abort behind an explicit confirmation dialog).
 */
function GoalDecisionBar({
  task,
  compact,
  onDecided,
  onOpenInbox,
}: {
  task: TaskInfo;
  compact?: boolean;
  onDecided: () => void;
  onOpenInbox: () => void;
}) {
  const intl = useIntl();
  const [busy, setBusy] = useState<string | null>(null);
  const [noteOpen, setNoteOpen] = useState(false);
  const [note, setNote] = useState('');
  const [abortConfirmOpen, setAbortConfirmOpen] = useState(false);

  const decide = async (action: 'retry' | 'done' | 'abort' | 'takeover', withNote?: string) => {
    setBusy(action);
    try {
      const r = await api.tasks.goalDecide(task.id, action, withNote, task.updated_at);
      toast.success(r.message);
      setNoteOpen(false);
      setNote('');
      setAbortConfirmOpen(false);
      onDecided();
    } catch (e) {
      toast.error(intl.formatMessage({ id: 'toast.error.loadFailed' }, { message: formatError(e) }));
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className="space-y-2" data-testid="goal-decision-bar">
      <div className="flex flex-wrap items-center gap-2">
        <Button
          variant="brand"
          size="sm"
          disabled={busy !== null}
          onClick={() => setNoteOpen((prev) => !prev)}
        >
          <RefreshCw className="size-3.5" aria-hidden="true" />
          {intl.formatMessage({ id: 'goals.decide.retry' })}
        </Button>
        <DropdownMenu>
          <DropdownMenuTrigger
            render={
              <Button
                variant="outline"
                size="sm"
                disabled={busy !== null}
                data-testid="goal-more-actions"
              >
                {intl.formatMessage({ id: 'goals.decide.more' })}
                <ChevronDown className="size-3.5" aria-hidden="true" />
              </Button>
            }
          />
          <DropdownMenuContent className="min-w-44">
            <DropdownMenuItem disabled={busy !== null} onClick={() => void decide('done')}>
              <Check className="size-3.5" aria-hidden="true" />
              {intl.formatMessage({ id: 'goals.decide.done' })}
            </DropdownMenuItem>
            <DropdownMenuItem disabled={busy !== null} onClick={() => void decide('takeover')}>
              <Hand className="size-3.5" aria-hidden="true" />
              {intl.formatMessage({ id: 'goals.decide.takeover' })}
            </DropdownMenuItem>
            <DropdownMenuItem onClick={onOpenInbox}>
              <Inbox className="size-3.5" aria-hidden="true" />
              {intl.formatMessage({ id: 'goals.decide.openInInbox' })}
            </DropdownMenuItem>
            <DropdownMenuSeparator />
            <DropdownMenuItem
              variant="destructive"
              disabled={busy !== null}
              onClick={() => setAbortConfirmOpen(true)}
            >
              <Trash2 className="size-3.5" aria-hidden="true" />
              {intl.formatMessage({ id: 'goals.decide.abort' })}
            </DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
      </div>

      {noteOpen && (
        <div className="flex gap-1.5">
          <Input
            value={note}
            placeholder={intl.formatMessage({ id: 'goals.decide.notePlaceholder' })}
            onChange={(e) => setNote(e.target.value)}
            className={compact ? 'h-8 text-xs' : ''}
          />
          <Button variant="brand" size="sm" disabled={busy !== null} onClick={() => void decide('retry', note)}>
            {intl.formatMessage({ id: 'goals.decide.retryGo' })}
          </Button>
        </div>
      )}

      <Dialog open={abortConfirmOpen} onOpenChange={setAbortConfirmOpen}>
        <DialogContent className="sm:max-w-sm" data-testid="goal-abort-dialog">
          <DialogHeader>
            <DialogTitle>{intl.formatMessage({ id: 'goals.decide.abortConfirmTitle' })}</DialogTitle>
            <DialogDescription>
              {intl.formatMessage({ id: 'goals.decide.abortConfirmDesc' }, { title: task.title })}
            </DialogDescription>
          </DialogHeader>
          <div className="flex items-start gap-2 rounded-md border border-status-block-border bg-status-block-bg px-3 py-2 text-xs text-status-block-ink">
            <AlertTriangle className="mt-0.5 size-4 shrink-0" aria-hidden="true" />
            <span className="min-w-0 break-words">{task.title}</span>
          </div>
          <DialogFooter>
            <DialogClose render={<Button variant="outline">{intl.formatMessage({ id: 'common.cancel' })}</Button>} />
            <Button
              variant="destructive"
              disabled={busy !== null}
              onClick={() => void decide('abort')}
            >
              {intl.formatMessage({ id: 'goals.decide.abortConfirmAction' })}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}

/** In-page frozen acceptance criteria inspection with lazy judge ledger hydration. */
function GoalCriteriaDisclosure({ task }: { task: TaskInfo }) {
  const intl = useIntl();
  const criteriaLines = useMemo(() => parseFrozenCriteriaLines(task.acceptance_criteria), [task.acceptance_criteria]);
  const [open, setOpen] = useState(false);
  const [loadingLedger, setLoadingLedger] = useState(false);
  const [ledger, setLedger] = useState<CriteriaLedger | null>(null);
  const fetchedKeyRef = useRef<string | null>(null);

  const shouldRender = criteriaLines.length > 0 || task.status === 'needs_human';
  if (!shouldRender) return null;

  const cacheKey = `${task.id}:${task.updated_at}`;

  const toggle = () => {
    const nextOpen = !open;
    setOpen(nextOpen);
    if (nextOpen && fetchedKeyRef.current !== cacheKey) {
      fetchedKeyRef.current = cacheKey;
      setLoadingLedger(true);
      void api.tasks
        .timeline(task.id)
        .then((timeline) => {
          if (fetchedKeyRef.current === cacheKey) {
            setLedger(timeline?.criteria_ledger ?? null);
          }
        })
        .catch(() => {
          if (fetchedKeyRef.current === cacheKey) {
            setLedger(null);
          }
        })
        .finally(() => {
          if (fetchedKeyRef.current === cacheKey) {
            setLoadingLedger(false);
          }
        });
    }
  };

  const ledgerUnits = ledger?.units ?? [];
  const ledgerCovered = ledgerUnits.filter((u) => u.status === 'covered').length;
  const countText =
    ledgerUnits.length > 0
      ? intl.formatMessage(
          { id: 'goals.criteria.progress' },
          {
            done: ledgerCovered,
            total: ledgerUnits.length,
            pct: Math.round((ledgerCovered / ledgerUnits.length) * 100),
          },
        )
      : criteriaLines.length > 0
        ? intl.formatMessage({ id: 'goals.criteria.count' }, { n: criteriaLines.length })
        : null;

  return (
    <div className="border-t border-surface-border pt-2">
      <button
        type="button"
        aria-expanded={open}
        data-testid="goal-criteria-toggle"
        onClick={toggle}
        className="console-transition flex w-full items-center gap-1.5 rounded-md px-1 py-1 text-left text-xs font-medium text-ink-muted hover:bg-surface-hover hover:text-ink"
      >
        {open ? (
          <ChevronDown className="size-3.5 shrink-0" aria-hidden="true" />
        ) : (
          <ChevronRight className="size-3.5 shrink-0" aria-hidden="true" />
        )}
        <Lock className="size-3.5 shrink-0" aria-hidden="true" />
        <span className="min-w-0 flex-1 truncate">{intl.formatMessage({ id: 'goals.criteria.toggle' })}</span>
        {countText && <span className="shrink-0 font-mono tabular-nums text-ink-muted">{countText}</span>}
      </button>

      {open && (
        <div
          data-testid="goal-criteria-panel"
          className="mt-1.5 space-y-2 rounded-md border border-surface-border bg-page-canvas px-2.5 py-2 text-xs"
        >
          {loadingLedger && ledgerUnits.length === 0 && (
            <p className="text-xs text-muted-foreground">{intl.formatMessage({ id: 'goals.criteria.loading' })}</p>
          )}
          {ledger && ledgerUnits.length > 0 ? (
            <CriteriaLedgerView ledger={ledger} />
          ) : criteriaLines.length > 0 ? (
            <div className="space-y-1.5">
              <p className="flex items-center gap-1.5 font-medium text-ink-muted">
                <Lock className="size-3 shrink-0" aria-hidden="true" />
                {intl.formatMessage({ id: 'goals.criteria.frozenHeader' })}
              </p>
              <ul className="space-y-1">
                {criteriaLines.map((line, index) => (
                  <li
                    key={index}
                    className="flex items-start gap-2 rounded border border-surface-border bg-surface px-2 py-1.5"
                  >
                    <span className="mt-0.5 shrink-0 rounded bg-surface-soft px-1.5 py-0.5 font-mono text-xs font-medium tabular-nums text-foreground">
                      C{index + 1}
                    </span>
                    <span className="min-w-0 flex-1 whitespace-pre-wrap break-words text-xs leading-relaxed text-foreground">
                      {line}
                    </span>
                  </li>
                ))}
              </ul>
            </div>
          ) : (
            !loadingLedger && (
              <p className="text-xs text-muted-foreground">{intl.formatMessage({ id: 'goals.criteria.empty' })}</p>
            )
          )}
        </div>
      )}
    </div>
  );
}

function GoalSpend({ task }: { task: TaskInfo }) {
  const intl = useIntl();
  const cap = task.effective_cost_cap_cents ?? task.cost_cap_cents;
  if (!cap) return null;
  const money = (cents: number) => intl.formatNumber(cents / 100, { style: 'currency', currency: 'USD' });
  return (
    <p className="font-mono text-xs tabular-nums text-muted-foreground">
      {intl.formatMessage({ id: task.measured_spent_cents == null ? 'goals.cost.unavailable' : 'goals.cost.spent' }, {
        spent: money(task.measured_spent_cents ?? 0), cap: money(cap),
      })}
    </p>
  );
}

function GoalCostLedger({ task, onChanged }: { task: TaskInfo; onChanged: () => void }) {
  const intl = useIntl();
  const [newCap, setNewCap] = useState('');
  const [busy, setBusy] = useState(false);
  const metrics = useMemo(() => computeGoalQuotaMetrics(task), [task]);
  const cap = metrics.capCents;
  const hasSecondaryMetrics = metrics.agentSeconds !== null || metrics.retryMax !== null;
  if (!cap && !hasSecondaryMetrics) return null;

  const parsed = Number(newCap);
  const canRaise =
    cap !== null && Number.isSafeInteger(parsed) && parsed > Math.max(cap, task.measured_spent_cents ?? 0);
  const raiseAndRetry = async () => {
    if (!canRaise || busy) return;
    setBusy(true);
    try {
      await api.tasks.update(task.id, { cost_cap_cents: parsed });
      const result = await api.tasks.goalDecide(task.id, 'retry', '', task.updated_at);
      toast.success(result.message);
      setNewCap('');
      onChanged();
    } catch (e) {
      toast.error(intl.formatMessage({ id: 'toast.error.actionFailed' }, { message: formatError(e) }));
      onChanged();
    } finally {
      setBusy(false);
    }
  };

  const meterToneClass =
    metrics.tone === 'exceeded'
      ? 'bg-status-block-ink'
      : metrics.tone === 'warning'
        ? 'bg-status-ask-ink'
        : 'bg-status-allow-ink';

  const ratioToneClass =
    metrics.tone === 'exceeded'
      ? 'text-status-block-ink'
      : metrics.tone === 'warning'
        ? 'text-status-ask-ink'
        : 'text-ink-muted';

  return (
    <div className="space-y-2 border-t border-surface-border pt-2 text-xs text-muted-foreground" data-testid="goal-cost-ledger">
      {cap !== null && (
        <div className="space-y-1">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <GoalSpend task={task} />
            {metrics.usagePercent !== null && (
              <span className={`font-mono text-xs font-medium tabular-nums ${ratioToneClass}`}>
                {intl.formatMessage(
                  { id: metrics.tone === 'exceeded' ? 'goals.cost.overCap' : 'goals.cost.usageRatio' },
                  { pct: metrics.usagePercent },
                )}
              </span>
            )}
          </div>
          {metrics.usagePercent !== null && (
            <div
              role="progressbar"
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={metrics.clampedPercent}
              aria-label={intl.formatMessage(
                { id: metrics.tone === 'exceeded' ? 'goals.cost.overCap' : 'goals.cost.usageRatio' },
                { pct: metrics.usagePercent },
              )}
              className="h-1.5 w-full overflow-hidden rounded-full bg-surface-soft"
            >
              <div
                className={`h-full rounded-full transition-[width] duration-200 ${meterToneClass}`}
                style={{ width: `${metrics.clampedPercent}%` }}
              />
            </div>
          )}
        </div>
      )}

      {hasSecondaryMetrics && (
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1 font-mono text-xs tabular-nums text-ink-muted">
          {metrics.agentSeconds !== null && (
            <span>
              {intl.formatMessage({ id: 'goals.ledger.agentTime' }, { duration: formatHms(metrics.agentSeconds) })}
            </span>
          )}
          {metrics.retryMax !== null && metrics.retryUsed !== null && (
            <span>
              {intl.formatMessage(
                { id: 'goals.ledger.retries' },
                { used: metrics.retryUsed, max: metrics.retryMax },
              )}
            </span>
          )}
        </div>
      )}

      {cap !== null && task.status === 'needs_human' && (
        <div className="flex flex-wrap items-end gap-1.5 pt-0.5">
          <div className="space-y-1">
            <label htmlFor={`goal-cap-${task.id}`}>{intl.formatMessage({ id: 'goals.cost.newCap' })}</label>
            <Input
              id={`goal-cap-${task.id}`}
              type="number"
              min={Math.floor(Math.max(cap, task.measured_spent_cents ?? 0)) + 1}
              step={1}
              value={newCap}
              disabled={busy}
              onChange={(e) => setNewCap(e.target.value)}
              className="h-8 w-40 font-mono text-xs tabular-nums"
            />
          </div>
          <Button variant="outline" size="sm" disabled={!canRaise || busy} onClick={() => void raiseAndRetry()}>
            {intl.formatMessage({ id: 'goals.cost.raiseRetry' })}
          </Button>
        </div>
      )}
    </div>
  );
}

function GoalCard({
  task,
  onOpen,
  onOpenInbox,
  onChanged,
  onTogglePin,
  onToggleArchive,
  onRename,
}: {
  task: TaskInfo;
  onOpen: () => void;
  onOpenInbox: () => void;
  onChanged: () => void;
  onTogglePin: () => void;
  onToggleArchive: () => void;
  onRename: () => void;
}) {
  const intl = useIntl();
  return (
    <Card data-size="sm" className="console-transition hover:border-surface-border-strong">
      <CardContent className="space-y-2.5 py-3">
        <div className="flex items-start gap-1">
          <button type="button" onClick={onOpen} className="block min-w-0 flex-1 text-left">
            <div className="flex items-center gap-2">
              <ActorAvatar actorType="agent" size="xs" name={task.assigned_to} />
              <span className="min-w-0 flex-1 truncate text-sm font-medium text-foreground">{task.title}</span>
              {task.pinned && <Pin className="size-3 shrink-0 text-amber-500" aria-hidden="true" />}
              <GoalStatusBadge status={task.status} />
            </div>
            <div className="mt-1 flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
              <span className="font-mono tabular-nums">
                {intl.formatMessage({ id: 'goals.roundBadge' }, { n: (task.revision_round ?? 0) + 1 })}
              </span>
              {task.diminishing && (
                <span className="text-status-ask-ink">
                  {intl.formatMessage({ id: 'goals.diminishing' })}
                </span>
              )}
              {task.claimed_by?.startsWith('dashboard:') || task.claimed_by?.startsWith('channel:') ? (
                <span className="text-chart-1">{intl.formatMessage({ id: 'goals.takenOver' })}</span>
              ) : null}
              <span className="ml-auto font-mono tabular-nums">{timeAgo(task.updated_at)}</span>
            </div>
          </button>
          <TaskListActionsMenu
            task={task}
            onTogglePin={onTogglePin}
            onToggleArchive={onToggleArchive}
            onRename={onRename}
          />
        </div>

        <GoalCostLedger task={task} onChanged={onChanged} />

        <GoalCriteriaDisclosure task={task} />

        {task.blocked_reason && (
          <p role="status" className="whitespace-pre-wrap break-words text-xs text-warning">{task.blocked_reason}</p>
        )}
        {task.status === 'needs_human' && (
          <div className="space-y-2 border-t border-surface-border pt-2">
            <div>
              <PauseReasonChip reason={task.pause_reason} />
            </div>
            {task.judge_feedback && (
              <p className="whitespace-pre-wrap break-words text-xs text-muted-foreground">{task.judge_feedback}</p>
            )}
            <GoalDecisionBar task={task} compact onDecided={onChanged} onOpenInbox={onOpenInbox} />
          </div>
        )}
      </CardContent>
    </Card>
  );
}

/** One row in the 已結束／已封存 list — same kebab as `GoalCard`, flat layout. */
function GoalListRow({
  task,
  onOpen,
  onTogglePin,
  onToggleArchive,
  onRename,
}: {
  task: TaskInfo;
  onOpen: () => void;
  onTogglePin: () => void;
  onToggleArchive: () => void;
  onRename: () => void;
}) {
  return (
    <div className="flex items-center gap-2 py-2 text-xs">
      <button type="button" onClick={onOpen} className="flex min-w-0 flex-1 items-center gap-2 text-left">
        {task.pinned && <Pin className="size-3 shrink-0 text-amber-500" aria-hidden="true" />}
        <div className="min-w-0 flex-1">
          <span className="block truncate text-foreground">{task.title}</span>
          <GoalSpend task={task} />
        </div>
        <GoalStatusBadge status={task.status} />
        <span className="font-mono tabular-nums text-muted-foreground">
          {timeAgo(task.completed_at ?? task.updated_at)}
        </span>
      </button>
      <TaskListActionsMenu
        task={task}
        onTogglePin={onTogglePin}
        onToggleArchive={onToggleArchive}
        onRename={onRename}
      />
    </div>
  );
}

export function GoalsPage() {
  const intl = useIntl();
  const navigate = useNavigate();
  const errorText = useErrorMessage();
  // Entry policy keeps the legacy assignment surface available for restoration.
  const openAssign = useOpenAssign();
  const connState = useConnectionStore((s) => s.state);
  const { fetchAgents, loaded: agentsLoaded } = useAgentsStore();
  const agents = useSelectableAgents(false);
  const isAdmin = useAuthStore((s) => s.user?.role === 'admin');
  const [searchParams] = useSearchParams();
  const [tasks, setTasks] = useState<TaskInfo[]>([]);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  // `/goals?assigned=me` (the WebChat task card) opens the "assigned by me" view.
  const [requestedAgent, setAgentFilter] = useState(() =>
    searchParams.get('assigned') === 'me' ? ASSIGNED_BY_ME : '',
  );
  const agentFilter = isAdmin || requestedAgent === ASSIGNED_BY_ME || agents.some(a => a.name === requestedAgent) ? requestedAgent : '';
  const mine = agentFilter === ASSIGNED_BY_ME;
  const realAgent = mine ? '' : agentFilter;
  const [search, setSearch] = useState('');
  const [renameTarget, setRenameTarget] = useState<TaskInfo | null>(null);

  // I-3b: 已結束／已封存 — a separate paginated fetch (`tasks.list_page`)
  // replacing the old `.slice(0, 20)` client-side cutoff on `tasks`. Two
  // modes share one state slice: `showArchived=false` pages through the four
  // FINISHED_STATUSES (excluding archived rows, one `list_page` call per
  // status so an active/waiting-heavy account can't push finished rows off
  // the page); `showArchived=true` switches to a single unfiltered-by-status
  // `archived: true` query — "browse everything I've archived", regardless
  // of what status it was in when archived (a `needs_human` or `in_progress`
  // task can be archived too; the plain `tasks.list` used for the sections
  // above always excludes archived rows, so this toggle is the only way back
  // to one of those).
  const [showArchived, setShowArchived] = useState(false);
  const [listTasks, setListTasks] = useState<TaskInfo[]>([]);
  const [listHasMore, setListHasMore] = useState(false);
  const [listLoading, setListLoading] = useState(true);
  const [listLoadingMore, setListLoadingMore] = useState(false);
  const finishedOffsetsRef = useRef<Record<string, number>>({});
  const archivedOffsetRef = useRef(0);

  // Non-admins must scope tasks.list to a bound agent (check_agent_filter) —
  // an unscoped first load would error out. `agents.list` is already
  // binding-filtered server-side, so its first entry is a valid default scope.
  // An account with no staff of its own (a manager who only reaches a
  // report's staff) starts on the tasks it handed over.
  useEffect(() => {
    if (!isAdmin && !agentFilter && agents.length > 0) {
      setAgentFilter(agents[0].name);
    } else if (!isAdmin && !agentFilter && agentsLoaded && agents.length === 0) {
      setAgentFilter(ASSIGNED_BY_ME);
    }
  }, [isAdmin, agentFilter, agents, agentsLoaded]);

  const load = useCallback(async () => {
    if (!isAdmin && !agentFilter) {
      // Waiting for the default scope above; a non-admin with zero bound
      // agents will never get one — settle into the empty state instead of
      // an endless skeleton.
      if (agentsLoaded && agents.length === 0) setLoading(false);
      return;
    }
    try {
      const r = mine
        ? await api.tasks.listPage({ goal_mode: true, on_behalf_of: 'me', archived: false, limit: MINE_ACTIVE_LIMIT })
        : await api.tasks.list({
            goal_mode: true,
            ...(agentFilter ? { agent_id: agentFilter } : {}),
          });
      setTasks((r.tasks ?? []).filter((t) => t.goal_mode && t.kind !== 'discovery'));
      setLoadError(null);
    } catch (e) {
      console.warn('[api]', e);
      setLoadError(errorText(e));
      toast.error(intl.formatMessage({ id: 'toast.error.loadFailed' }, { message: errorText(e) }));
    } finally {
      setLoading(false);
    }
    // errorText stable; intl from context.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [agentFilter, mine, isAdmin, agentsLoaded, agents.length]);

  const loadList = useCallback(
    async (reset: boolean) => {
      if (!isAdmin && !agentFilter) {
        if (reset) {
          setListTasks([]);
          setListHasMore(false);
          setListLoading(false);
        }
        return;
      }
      (reset ? setListLoading : setListLoadingMore)(true);
      const scope = mine
        ? { on_behalf_of: 'me' as const }
        : agentFilter
          ? { agent_id: agentFilter }
          : {};
      try {
        if (showArchived) {
          if (reset) archivedOffsetRef.current = 0;
          const r = await api.tasks.listPage({
            goal_mode: true,
            ...scope,
            archived: true,
            limit: LIST_PAGE_SIZE,
            offset: archivedOffsetRef.current,
          });
          const rows = (r.tasks ?? []).filter(t => t.kind !== 'discovery');
          archivedOffsetRef.current += (r.tasks ?? []).length;
          setListHasMore(archivedOffsetRef.current < (r.total ?? 0));
          setListTasks((prev) => {
            const base = reset ? [] : prev;
            const seen = new Set(base.map((t) => t.id));
            return [...base, ...rows.filter((t) => !seen.has(t.id))];
          });
        } else {
          if (reset) finishedOffsetsRef.current = {};
          const offsets = finishedOffsetsRef.current;
          const results = await Promise.all(
            FINISHED_STATUSES.map((status) =>
              api.tasks.listPage({
                status,
                goal_mode: true,
                ...scope,
                archived: false,
                limit: LIST_PAGE_SIZE,
                offset: offsets[status] ?? 0,
              }),
            ),
          );
          let hasMore = false;
          let fetched: TaskInfo[] = [];
          const nextOffsets: Record<string, number> = { ...offsets };
          results.forEach((r, i) => {
            const status = FINISHED_STATUSES[i];
            const rows = (r.tasks ?? []).filter(t => t.kind !== 'discovery');
            nextOffsets[status] = (offsets[status] ?? 0) + (r.tasks ?? []).length;
            if (nextOffsets[status] < (r.total ?? 0)) hasMore = true;
            fetched = fetched.concat(rows);
          });
          finishedOffsetsRef.current = nextOffsets;
          setListHasMore(hasMore);
          setListTasks((prev) => {
            const base = reset ? [] : prev;
            const seen = new Set(base.map((t) => t.id));
            const merged = [...base, ...fetched.filter((t) => !seen.has(t.id))];
            // Backend sorts each per-status page `pinned DESC, updated_at
            // DESC`; merging four pages needs one more pass to keep that
            // order globally.
            merged.sort((a, b) => {
              if (!!a.pinned !== !!b.pinned) return a.pinned ? -1 : 1;
              return (b.updated_at || '').localeCompare(a.updated_at || '');
            });
            return merged;
          });
        }
      } catch (e) {
        console.warn('[api]', e);
        toast.error(intl.formatMessage({ id: 'toast.error.loadFailed' }, { message: errorText(e) }));
      } finally {
        (reset ? setListLoading : setListLoadingMore)(false);
      }
      // errorText/intl stable from context.
      // eslint-disable-next-line react-hooks/exhaustive-deps
    },
    [agentFilter, mine, isAdmin, showArchived],
  );

  useEffect(() => {
    if (connState === 'authenticated') {
      fetchAgents();
      void load();
      void loadList(true);
    }
    // `load`/`loadList` already depend on everything relevant.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [connState, fetchAgents, load, loadList]);

  // I-2c: `/goals?task=<id>` used to open a page-local detail dialog; the
  // dialog is gone and `/tasks/:id` is the single detail surface now. Kept
  // as a redirect so existing links (the `/assign` page lands here right
  // after `tasks.goal_create` / `tasks.skill_assign`) keep working.
  const redirectTaskId = searchParams.get('task');
  useEffect(() => {
    if (redirectTaskId) navigate(`/tasks/${redirectTaskId}`, { replace: true });
  }, [redirectTaskId, navigate]);

  const openDetail = useCallback((id: string) => navigate(`/tasks/${id}`), [navigate]);
  const openInInbox = useCallback(
    (id: string) => navigate(`/inbox?item=${encodeURIComponent(`blocked:${id}`)}`),
    [navigate],
  );

  const handleTogglePin = useCallback(
    async (task: TaskInfo) => {
      try {
        await (task.pinned ? api.tasks.unpin(task.id) : api.tasks.pin(task.id));
        toast.success(intl.formatMessage({ id: task.pinned ? 'goals.unpin.success' : 'goals.pin.success' }));
        void load();
        void loadList(true);
      } catch (e) {
        toast.error(intl.formatMessage({ id: 'toast.error.actionFailed' }, { message: formatError(e) }));
      }
    },
    [intl, load, loadList],
  );

  const handleToggleArchive = useCallback(
    async (task: TaskInfo) => {
      try {
        await (task.archived ? api.tasks.unarchive(task.id) : api.tasks.archive(task.id));
        toast.success(
          intl.formatMessage({ id: task.archived ? 'goals.unarchive.success' : 'goals.archive.success' }),
        );
        void load();
        void loadList(true);
      } catch (e) {
        toast.error(intl.formatMessage({ id: 'toast.error.actionFailed' }, { message: formatError(e) }));
      }
    },
    [intl, load, loadList],
  );

  const handleRenamed = useCallback(() => {
    void load();
    void loadList(true);
  }, [load, loadList]);

  const waiting = tasks.filter((t) => (WAITING_STATUSES as readonly string[]).includes(t.status));
  const active = tasks.filter((t) => (ACTIVE_STATUSES as readonly string[]).includes(t.status));

  // I-3b: free-text title search across every section. Scoped to what's
  // currently loaded — `waiting`/`active` are always fully loaded (no
  // pagination there), `listTasks` covers whatever "load more" has pulled in
  // so far for the 已結束／已封存 section.
  const searchNorm = search.trim().toLowerCase();
  const matchesSearch = useCallback(
    (t: TaskInfo) => !searchNorm || t.title.toLowerCase().includes(searchNorm),
    [searchNorm],
  );
  const filteredWaiting = waiting.filter(matchesSearch);
  const filteredActive = active.filter(matchesSearch);
  const filteredList = listTasks.filter(matchesSearch);
  const noSearchMatches =
    searchNorm.length > 0 &&
    filteredWaiting.length === 0 &&
    filteredActive.length === 0 &&
    filteredList.length === 0 &&
    (tasks.length > 0 || listTasks.length > 0);

  const agentLabel = mine
    ? intl.formatMessage({ id: 'goals.filter.assignedByMe' })
    : agentFilter
      ? agents.find((a) => a.name === agentFilter)?.display_name || agentFilter
      : intl.formatMessage({ id: 'foresight.allAgents' });

  // Only declare "nothing here at all" once BOTH fetches have had a chance to
  // answer — otherwise an account with zero active/waiting but non-zero
  // finished/archived history would flash the big empty state before the
  // second fetch resolves.
  const bigEmpty = tasks.length === 0 && (listLoading ? false : listTasks.length === 0);
  const waitingForListToRuleOutEmpty = tasks.length === 0 && listLoading;

  return (
    <div className="mx-auto w-full max-w-[1200px] space-y-5">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex min-w-0 items-center gap-2">
          <Target className="size-5 text-muted-foreground" />
          <div>
            <h1 className="text-base font-medium">{intl.formatMessage({ id: 'goals.title' })}</h1>
            <p className="text-sm text-muted-foreground">{intl.formatMessage({ id: 'goals.subtitle' })}</p>
          </div>
        </div>
        <div className="flex items-center gap-2">
          <Select value={agentFilter} onValueChange={(v) => setAgentFilter(String(v))}>
            <SelectTrigger className="w-44">
              <SelectValue>{agentLabel}</SelectValue>
            </SelectTrigger>
            <SelectContent>
              {/* Non-admins cannot query unscoped (check_agent_filter) — hide "all". */}
              {isAdmin && (
                <SelectItem value="">{intl.formatMessage({ id: 'foresight.allAgents' })}</SelectItem>
              )}
              {/* Tasks this account handed over (chat 「/交辦」, the dashboard),
                  including ones for a report's AI staff. */}
              <SelectItem value={ASSIGNED_BY_ME}>{intl.formatMessage({ id: 'goals.filter.assignedByMe' })}</SelectItem>
              {agents.map((a) => (
                <SelectItem key={a.name} value={a.name}>
                  {a.display_name || a.name}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          <Button variant="brand" size="sm" onClick={() => openAssign()}>
            <Plus />
            <span className="hidden sm:inline">{intl.formatMessage({ id: chatEntryLabel('goals.assign') })}</span>
          </Button>
        </div>
      </div>

      <DiscoverySection agentId={realAgent || undefined} enabled={connState === 'authenticated' && (isAdmin || !!realAgent)} />

      {/* 我交辦的 → 排程: work handed over for later or on a repeat. */}
      <ScheduledAssignmentsSection enabled={mine && connState === 'authenticated'} isAdmin={isAdmin} />

      {loading || waitingForListToRuleOutEmpty ? (
        <CollectionPageState state="loading" />
      ) : loadError ? (
        <CollectionPageState
          state="error"
          icon={Target}
          title={intl.formatMessage({ id: 'goals.error.title' })}
          description={loadError}
          action={
            <Button variant="outline" size="sm" onClick={() => void load()}>
              {intl.formatMessage({ id: 'foresight.error.retry' })}
            </Button>
          }
        />
      ) : bigEmpty ? (
        <CollectionPageState
          state="empty"
          icon={Target}
          title={intl.formatMessage({ id: 'goals.empty.title' })}
          description={intl.formatMessage({ id: 'goals.empty.desc' })}
        />
      ) : (
        <>
          {/* I-3b: search across every section + the 已封存 visibility toggle. */}
          <div className="flex flex-wrap items-center gap-3 border-b border-surface-border pb-3">
            <div className="relative min-w-0 flex-1 sm:max-w-xs">
              <Search className="pointer-events-none absolute left-2.5 top-1/2 size-4 -translate-y-1/2 text-muted-foreground" />
              <Input
                value={search}
                onChange={(e) => setSearch(e.target.value)}
                placeholder={intl.formatMessage({ id: 'goals.search.placeholder' })}
                aria-label={intl.formatMessage({ id: 'goals.search.placeholder' })}
                className="pl-8"
                autoComplete="off"
                spellCheck={false}
              />
            </div>
            <label className="flex items-center gap-2 text-sm text-muted-foreground">
              <Switch checked={showArchived} onCheckedChange={(v) => setShowArchived(Boolean(v))} />
              {intl.formatMessage({ id: 'goals.filter.showArchived' })}
            </label>
          </div>

          {noSearchMatches ? (
            <p className="py-8 text-center text-sm text-muted-foreground">
              {intl.formatMessage({ id: 'goals.search.empty' })}
            </p>
          ) : (
            <>
              {filteredWaiting.length > 0 && (
                <section className="space-y-2">
                  <h2 className="text-sm font-medium text-status-ask-ink">
                    {intl.formatMessage({ id: 'goals.section.waiting' }, { n: filteredWaiting.length })}
                  </h2>
                  <div className="grid gap-3 lg:grid-cols-2">
                    {filteredWaiting.map((t) => (
                      <GoalCard
                        key={t.id}
                        task={t}
                        onOpen={() => openDetail(t.id)}
                        onOpenInbox={() => openInInbox(t.id)}
                        onChanged={load}
                        onTogglePin={() => void handleTogglePin(t)}
                        onToggleArchive={() => void handleToggleArchive(t)}
                        onRename={() => setRenameTarget(t)}
                      />
                    ))}
                  </div>
                </section>
              )}

              <section className="space-y-2">
                <h2 className="text-sm font-medium text-foreground">
                  {intl.formatMessage({ id: 'goals.section.active' }, { n: filteredActive.length })}
                </h2>
                {filteredActive.length === 0 ? (
                  <p className="text-xs text-muted-foreground">
                    {intl.formatMessage({ id: 'goals.section.activeEmpty' })}
                  </p>
                ) : (
                  <div className="grid gap-3 lg:grid-cols-2">
                    {filteredActive.map((t) => (
                      <GoalCard
                        key={t.id}
                        task={t}
                        onOpen={() => openDetail(t.id)}
                        onOpenInbox={() => openInInbox(t.id)}
                        onChanged={load}
                        onTogglePin={() => void handleTogglePin(t)}
                        onToggleArchive={() => void handleToggleArchive(t)}
                        onRename={() => setRenameTarget(t)}
                      />
                    ))}
                  </div>
                )}
              </section>

              <section className="space-y-2">
                <h2 className="text-sm font-medium text-muted-foreground">
                  {intl.formatMessage({ id: showArchived ? 'goals.section.archived' : 'goals.section.finished' })}
                </h2>
                {listLoading ? (
                  <div className="flex justify-center py-6">
                    <Spinner />
                  </div>
                ) : filteredList.length === 0 ? (
                  <p className="text-xs text-muted-foreground">
                    {intl.formatMessage({
                      id: showArchived ? 'goals.section.archivedEmpty' : 'goals.section.finishedEmpty',
                    })}
                  </p>
                ) : (
                  <Card data-size="sm">
                    <CardContent className="divide-y divide-surface-border">
                      {filteredList.map((t) => (
                        <GoalListRow
                          key={t.id}
                          task={t}
                          onOpen={() => openDetail(t.id)}
                          onTogglePin={() => void handleTogglePin(t)}
                          onToggleArchive={() => void handleToggleArchive(t)}
                          onRename={() => setRenameTarget(t)}
                        />
                      ))}
                    </CardContent>
                  </Card>
                )}
                {listHasMore && !searchNorm && (
                  <div className="flex justify-center pt-1">
                    <Button
                      variant="outline"
                      size="sm"
                      disabled={listLoadingMore}
                      onClick={() => void loadList(false)}
                    >
                      {listLoadingMore && <Spinner className="size-3.5" />}
                      {intl.formatMessage({ id: 'activity.loadMore' })}
                    </Button>
                  </div>
                )}
              </section>
            </>
          )}
        </>
      )}

      <RenameTaskDialog task={renameTarget} onClose={() => setRenameTarget(null)} onRenamed={handleRenamed} />
    </div>
  );
}
