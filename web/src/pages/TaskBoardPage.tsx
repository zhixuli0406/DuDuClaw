import { useAuthStore } from '@/stores/auth-store';
import { useSelectableAgents, useVisibleAgents } from '@/lib/data-scope';
import { useTaskEntriesVisible, chatEntryLabel } from '@/lib/task-entry-visibility';
import { DataExportButton } from '@/components/DataExportButton';
import { useCallback, useEffect, useMemo, useRef, useState, type DragEvent } from 'react';
import { useIntl } from 'react-intl';
import { useNavigate, useSearchParams } from 'react-router';
import { cn } from '@/lib/utils';
import { useTasksStore } from '@/stores/tasks-store';
import { PartialLoadNotice } from '@/components/PartialLoadNotice';
import { useAgentsStore } from '@/stores/agents-store';
import { useOpenAssign } from '@/hooks/useOpenAssign';
import {
  PageHeader,
  Button,
  Badge,
  Empty,
  ErrorState,
  Segmented,
  Checkbox,
  ActorAvatar,
  Popover,
  PopoverTrigger,
  PopoverContent,
  DropdownMenu,
  DropdownMenuTrigger,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogDescription,
  DialogFooter,
  DialogClose,
  type SegmentedOption,
} from '@/components/mds';
import {
  StatusIcon,
  PriorityIcon,
  type TaskStatusKey,
} from '@/components/ui';
import { CreateTaskModal, TaskDoneBurst, celebrateTaskDone } from '@/components/task';
import { NeedsHumanActions } from '@/components/inbox/NeedsHumanTaskPanel';
import { toStatusKey, toBackendStatus } from '@/lib/task-status';
import { toast } from '@/lib/toast';
import { timeAgo } from '@/lib/format';
import { withParam, parseEnumParam } from '@/lib/url-params';
import { api, type TaskInfo, type TaskStatus, type TaskPriority, type TaskCreateParams, type FlowMetrics } from '@/lib/api';
import {
  Plus,
  Trash2,
  Filter as FilterIcon,
  SlidersHorizontal,
  KanbanSquare,
  List as ListIcon,
  Check,
  X,
  ChevronDown,
  UserRoundPlus,
} from 'lucide-react';

// ── Preferences (localStorage, §5.4 view memory) ────────────
const VIEW_KEY = 'duduclaw:tasks:view';
const GROUP_KEY = 'duduclaw:tasks:group';
const ORDER_KEY = 'duduclaw:tasks:order';
// Persisted set of collapsed group/swimlane keys (shared by the list group-by
// and the kanban by-agent swimlanes, both keyed by assignee).
const COLLAPSE_KEY = 'duduclaw:tasks:collapsed';
// When grouping by AI staff, auto-collapse the swimlanes once there are this
// many buckets — so a large roster doesn't unfurl into a wall of boards.
const MANY_AGENTS = 4;
type ViewMode = 'kanban' | 'list';
type GroupMode = 'status' | 'assignee';
type OrderMode = 'recent' | 'priority' | 'title';

function readPref<T extends string>(key: string, allowed: readonly T[], fallback: T): T {
  try {
    const v = localStorage.getItem(key);
    return v && (allowed as readonly string[]).includes(v) ? (v as T) : fallback;
  } catch {
    return fallback;
  }
}
function writePref(key: string, value: string) {
  try {
    localStorage.setItem(key, value);
  } catch {
    /* private mode — preference just won't persist */
  }
}

function readCollapsed(): Set<string> {
  try {
    const raw = localStorage.getItem(COLLAPSE_KEY);
    if (raw) {
      const arr = JSON.parse(raw);
      if (Array.isArray(arr)) return new Set(arr.filter((v): v is string => typeof v === 'string'));
    }
  } catch {
    /* ignore malformed / unavailable storage */
  }
  return new Set();
}
function writeCollapsed(s: ReadonlySet<string>) {
  try {
    localStorage.setItem(COLLAPSE_KEY, JSON.stringify([...s]));
  } catch {
    /* private mode — preference just won't persist */
  }
}

// Iterative Kanban: 7 columns. `review` (goal-mode acceptance pending) and
// `revising` (judge-rejected, looping for the next round) are goal-loop-owned —
// the human never drags a card into them, so they are read-only drop targets.
// `failed` folds into the `blocked` column (differentiated by a badge);
// transient `pending` folds into `todo`.
const COLUMNS: ReadonlyArray<{ status: TaskStatus; writable: boolean }> = [
  { status: 'todo', writable: true },
  { status: 'in_progress', writable: true },
  { status: 'review', writable: false },
  { status: 'revising', writable: false },
  // P2a: autonomous goal tasks parked for a human decision (retry/done/abort).
  { status: 'needs_human', writable: false },
  { status: 'done', writable: true },
  { status: 'blocked', writable: true },
];

/** Discovery rows are run by the dedicated lifecycle service; the gateway
 *  refuses every generic `tasks.update`-family write on them. */
function isDiscoveryTask(task: TaskInfo): boolean {
  return task.kind === 'discovery';
}

const COLUMN_STATUSES: ReadonlySet<string> = new Set(COLUMNS.map((c) => c.status));

/** Which board column a task's status belongs to (folds failed→blocked;
 *  pending / discovery `pending_approval` / `queued` → todo, matching
 *  `toStatusKey`). `cancelled` stays off the board as before; any status the
 *  UI does not know lands in todo rather than silently vanishing. */
function columnOf(taskStatus: TaskStatus): TaskStatus | null {
  if (taskStatus === 'failed') return 'blocked';
  if (taskStatus === 'cancelled') return null;
  return COLUMN_STATUSES.has(taskStatus) ? taskStatus : 'todo';
}

/** Pure — shared by the board filter and list grouping. */
function inColumn(taskStatus: TaskStatus, column: TaskStatus): boolean {
  return columnOf(taskStatus) === column;
}

/** 1-based round number shown on revising/review cards. */
function roundNumber(task: TaskInfo): number {
  return (task.revision_round ?? 0) + 1;
}

/** A leased in_progress task whose lease deadline has passed is a stale/zombie
 *  candidate — the dispatcher will reclaim it. Pure. */
function isStale(task: TaskInfo, now: number): boolean {
  if (task.status !== 'in_progress' || !task.lease_expires_at) return false;
  const t = Date.parse(task.lease_expires_at);
  return Number.isFinite(t) && t < now;
}

const PRIORITY_RANK: Record<TaskPriority, number> = { urgent: 0, high: 1, medium: 2, low: 3 };
/** The full `TaskPriority` set, in filter-menu order — shared by the filter
 *  menu items and the `?priority=` URL param parser (W3-3). */
const TASK_PRIORITIES: readonly TaskPriority[] = ['low', 'medium', 'high', 'urgent'];

/** Order rows within a group by the active ordering preference (pure). */
function orderRows(rows: ReadonlyArray<TaskInfo>, order: OrderMode): TaskInfo[] {
  const copy = [...rows];
  if (order === 'priority') {
    copy.sort((a, b) => PRIORITY_RANK[a.priority] - PRIORITY_RANK[b.priority] || b.updated_at.localeCompare(a.updated_at));
  } else if (order === 'title') {
    copy.sort((a, b) => a.title.localeCompare(b.title));
  } else {
    copy.sort((a, b) => b.updated_at.localeCompare(a.updated_at));
  }
  return copy;
}

// ── Board card ──────────────────────────────────────────────
function TaskCard({
  task,
  agent,
  onOpen,
  onRemove,
  onResolved,
}: {
  task: TaskInfo;
  agent?: { name: string; display_name: string };
  onOpen: (id: string) => void;
  onRemove: (task: TaskInfo) => void;
  /** Re-fetch after a `needs_human` card was resolved from the board (WP-A §2-6). */
  onResolved: () => void;
}) {
  const intl = useIntl();
  const handleDragStart = useCallback(
    (e: DragEvent<HTMLDivElement>) => {
      e.dataTransfer.setData('text/plain', task.id);
      e.dataTransfer.effectAllowed = 'move';
    },
    [task.id],
  );

  // Discovery runs belong to their own lifecycle service — the gateway refuses
  // every `tasks.update` on them, so the card cannot be moved between columns.
  const lifecycleLocked = isDiscoveryTask(task);
  return (
    <div
      draggable={!lifecycleLocked}
      onDragStart={lifecycleLocked ? undefined : handleDragStart}
      onClick={() => onOpen(task.id)}
      title={lifecycleLocked ? intl.formatMessage({ id: 'tasks.discovery.locked' }) : undefined}
      className={cn(
        'group/card w-64 shrink-0 rounded-lg border border-surface-border bg-surface p-3 shadow-[var(--surface-shadow)] transition-colors hover:bg-surface-hover',
        lifecycleLocked ? 'cursor-pointer' : 'cursor-grab active:cursor-grabbing',
      )}
    >
      <div className="flex items-start justify-between gap-2">
        <p className="min-w-0 flex-1 truncate text-sm font-medium text-foreground">{task.title}</p>
        {/* The gateway refuses `tasks.remove` on a discovery run (it would
            orphan the run) — no delete affordance for it. */}
        {!lifecycleLocked && (
          <button
            type="button"
            onClick={(e) => {
              e.stopPropagation();
              onRemove(task);
            }}
            className="shrink-0 rounded p-0.5 text-muted-foreground opacity-0 transition-opacity hover:text-destructive group-hover/card:opacity-100 pointer-coarse:opacity-100"
            title={intl.formatMessage({ id: 'tasks.remove' })}
            aria-label={intl.formatMessage({ id: 'tasks.remove' })}
          >
            <Trash2 className="size-3.5" />
          </button>
        )}
      </div>

      {task.description && (
        <p className="mt-1 line-clamp-2 text-xs text-muted-foreground">{task.description}</p>
      )}

      {/* Iterative Kanban badges: revision round · diminishing returns · stale lease. */}
      {(task.status === 'revising' || task.status === 'review' || task.diminishing || isStale(task, Date.now())) && (
        <div className="mt-2 flex flex-wrap items-center gap-1">
          {(task.status === 'revising' || task.status === 'review') && (
            <Badge variant="secondary" className="tabular-nums">
              {intl.formatMessage({ id: 'tasks.badge.round' }, { n: roundNumber(task) })}
            </Badge>
          )}
          {task.diminishing && (
            <Badge className="border-amber-500/30 bg-amber-500/15 text-amber-700 dark:text-amber-300">
              {intl.formatMessage({ id: 'tasks.badge.diminishing' })}
            </Badge>
          )}
          {isStale(task, Date.now()) && (
            <Badge className="border-rose-500/30 bg-rose-500/15 text-rose-700 dark:text-rose-300">
              {intl.formatMessage({ id: 'tasks.badge.stale' })}
            </Badge>
          )}
        </div>
      )}

      <div className="mt-3 flex items-center justify-between gap-2">
        <div className="flex min-w-0 items-center gap-1.5">
          <PriorityIcon priority={task.priority} size="sm" />
          <span className="font-mono text-xs tabular-nums text-muted-foreground">{timeAgo(task.updated_at)}</span>
        </div>
        {agent && (
          <ActorAvatar actorType="agent" size="sm" agentId={agent.name} name={agent.display_name} aria-label={agent.display_name} />
        )}
      </div>

      {task.status === 'blocked' && task.blocked_reason && (
        <div className="mt-2 rounded-md bg-destructive/10 px-2 py-1 text-xs text-destructive">{task.blocked_reason}</div>
      )}
      {task.status === 'failed' && (
        <div className="mt-2 rounded-md bg-destructive/10 px-2 py-1 text-xs text-destructive">
          <span className="font-medium">{intl.formatMessage({ id: 'tasks.badge.failed' })}</span>
          {task.judge_feedback || task.blocked_reason ? `：${task.judge_feedback || task.blocked_reason}` : ''}
        </div>
      )}
      {/* WP-A (§2-6): a "等你決定" card carries the SAME three choices as the
          inbox — 重試 / 標記完成 / 放棄 — instead of being a read-only badge that
          pushed people into dragging the card past the decision. `stopPropagation`
          keeps a button press from also opening the task. */}
      {task.status === 'needs_human' && (
        <div className="mt-2 space-y-2" onClick={(e) => e.stopPropagation()}>
          <div className="rounded-md bg-destructive/10 px-2 py-1 text-xs text-destructive">
            <span className="font-medium">{intl.formatMessage({ id: 'tasks.column.needs_human' })}</span>
            {task.judge_feedback ? `：${task.judge_feedback}` : ''}
          </div>
          <NeedsHumanActions taskId={task.id} onResolved={onResolved} size="sm" />
        </div>
      )}
    </div>
  );
}

// ── Kanban column ───────────────────────────────────────────
function KanbanColumn({
  status,
  writable,
  tasks,
  agents,
  wip,
  onDrop,
  onOpen,
  onRemove,
  onResolved,
  onAdd,
}: {
  status: TaskStatus;
  writable: boolean;
  tasks: ReadonlyArray<TaskInfo>;
  agents: ReadonlyArray<{ name: string; display_name: string }>;
  /** Review-column WIP gauge (limit + Little's-Law wait estimate). */
  wip?: { limit: number; wait: string | null };
  onDrop: (taskId: string, status: TaskStatus) => void;
  onOpen: (id: string) => void;
  onRemove: (task: TaskInfo) => void;
  onResolved: () => void;
  onAdd: () => void;
}) {
  const intl = useIntl();
  const [isDragOver, setIsDragOver] = useState(false);
  const overWip = wip != null && tasks.length > wip.limit;

  return (
    <div className="flex w-70 shrink-0 flex-col">
      <div className="flex items-center gap-2 px-1 pb-2">
        <StatusIcon status={toStatusKey(status)} size="sm" />
        <h3 className="text-sm font-medium text-foreground">
          {intl.formatMessage({ id: `tasks.column.${status}` })}
        </h3>
        {wip ? (
          <span
            className={cn(
              'font-mono text-xs tabular-nums',
              overWip ? 'font-semibold text-amber-600 dark:text-amber-400' : 'text-muted-foreground',
            )}
            title={
              overWip
                ? intl.formatMessage(
                    { id: 'tasks.wip.over' },
                    { count: tasks.length, limit: wip.limit, wait: wip.wait ?? '—' },
                  )
                : intl.formatMessage({ id: 'tasks.wip.within' }, { count: tasks.length, limit: wip.limit })
            }
          >
            {tasks.length} / {wip.limit}
          </span>
        ) : (
          <span className="font-mono text-xs tabular-nums text-muted-foreground">{tasks.length}</span>
        )}
        {writable && (
          <button
            type="button"
            onClick={onAdd}
            className="ml-auto rounded p-0.5 text-muted-foreground hover:bg-surface-hover hover:text-foreground"
            title={intl.formatMessage({ id: 'tasks.create' })}
            aria-label={`${intl.formatMessage({ id: 'tasks.create' })} · ${intl.formatMessage({ id: `tasks.column.${status}` })}`}
          >
            <Plus className="size-4" />
          </button>
        )}
      </div>
      <div
        className={cn(
          'flex min-h-[200px] flex-col gap-2 rounded-xl bg-muted/40 p-2 transition-shadow',
          isDragOver && writable && 'ring-2 ring-brand/25',
        )}
        onDragOver={(e) => {
          if (!writable) return; // read-only goal-loop column — no manual drops
          e.preventDefault();
          e.dataTransfer.dropEffect = 'move';
          setIsDragOver(true);
        }}
        onDragLeave={() => setIsDragOver(false)}
        onDrop={(e) => {
          if (!writable) return;
          e.preventDefault();
          setIsDragOver(false);
          const taskId = e.dataTransfer.getData('text/plain');
          if (taskId) onDrop(taskId, status);
        }}
      >
        {tasks.map((task) => (
          <TaskCard
            key={task.id}
            task={task}
            agent={agents.find((a) => a.name === task.assigned_to)}
            onOpen={onOpen}
            onRemove={onRemove}
            onResolved={onResolved}
          />
        ))}
        {tasks.length === 0 && (
          <p className="px-2 py-6 text-center text-xs text-muted-foreground/70">
            {intl.formatMessage({ id: writable ? 'tasks.dropHint' : 'tasks.column.empty' })}
          </p>
        )}
      </div>
    </div>
  );
}

/** One horizontal board (seven status columns), shared by the flat + swimlane
 *  views. `reviewWip` gauges the review column (WIP limit + wait estimate). */
function KanbanBoard({
  rows,
  agents,
  reviewWip,
  onDrop,
  onOpen,
  onRemove,
  onResolved,
  onAdd,
}: {
  rows: ReadonlyArray<TaskInfo>;
  agents: ReadonlyArray<{ name: string; display_name: string }>;
  reviewWip?: { limit: number; wait: string | null };
  onDrop: (taskId: string, status: TaskStatus) => void;
  onOpen: (id: string) => void;
  onRemove: (task: TaskInfo) => void;
  onResolved: () => void;
  onAdd: () => void;
}) {
  return (
    <div className="flex gap-4 overflow-x-auto p-2">
      {COLUMNS.map(({ status, writable }) => (
        <KanbanColumn
          key={status}
          status={status}
          writable={writable}
          tasks={rows.filter((t) => inColumn(t.status, status))}
          agents={agents}
          wip={status === 'review' ? reviewWip : undefined}
          onDrop={onDrop}
          onOpen={onOpen}
          onRemove={onRemove}
          onResolved={onResolved}
          onAdd={onAdd}
        />
      ))}
    </div>
  );
}

// ── List row ────────────────────────────────────────────────
function TaskListRow({
  task,
  agent,
  selected,
  onToggleSelect,
  onOpen,
  onStatus,
}: {
  task: TaskInfo;
  agent?: { name: string; display_name: string };
  selected: boolean;
  onToggleSelect: (id: string) => void;
  onOpen: (id: string) => void;
  onStatus: (task: TaskInfo, key: TaskStatusKey) => void;
}) {
  const intl = useIntl();
  return (
    <li
      onClick={() => onOpen(task.id)}
      className={cn(
        'group/row flex h-9 cursor-pointer items-center gap-2 px-4 text-sm transition-colors',
        selected ? 'bg-surface-selected' : 'hover:bg-surface-hover',
      )}
    >
      {/* Selection checkbox — reveals on hover, sticky once selected. */}
      <span
        onClick={(e) => e.stopPropagation()}
        className={cn(
          'flex shrink-0 items-center transition-opacity',
          selected ? 'opacity-100' : 'opacity-0 group-hover/row:opacity-100 pointer-coarse:opacity-100',
        )}
      >
        <Checkbox
          checked={selected}
          onCheckedChange={() => onToggleSelect(task.id)}
          aria-label={intl.formatMessage({ id: 'tasks.select.toggle' })}
        />
      </span>

      {/* Inline status editor (kept: list quick-status change). Discovery
          runs are read-only here — their lifecycle service owns the status. */}
      <span
        onClick={(e) => e.stopPropagation()}
        className="flex shrink-0 items-center"
        title={isDiscoveryTask(task) ? intl.formatMessage({ id: 'tasks.discovery.locked' }) : undefined}
      >
        <StatusIcon
          status={toStatusKey(task.status)}
          size="sm"
          onChange={isDiscoveryTask(task) ? undefined : (key) => onStatus(task, key)}
        />
      </span>

      <span className="hidden w-16 shrink-0 font-mono text-xs tabular-nums text-muted-foreground md:inline">
        {task.id.slice(0, 8)}
      </span>

      <button
        type="button"
        onClick={(e) => {
          e.stopPropagation();
          onOpen(task.id);
        }}
        className="min-w-0 flex-1 truncate text-left text-sm text-foreground hover:text-foreground/80"
      >
        {task.title}
      </button>

      {task.tags.length > 0 && (
        <span className="hidden shrink-0 items-center gap-1 md:flex">
          {task.tags.slice(0, 3).map((tag) => (
            <Badge key={tag} variant="secondary" className="max-w-24 truncate">
              {tag}
            </Badge>
          ))}
        </span>
      )}

      <PriorityIcon priority={task.priority} size="sm" className="shrink-0" />

      <span className="hidden w-10 shrink-0 text-right font-mono text-xs tabular-nums text-muted-foreground sm:inline">
        {timeAgo(task.updated_at)}
      </span>

      {agent && (
        <span className="hidden shrink-0 sm:inline-flex" title={agent.display_name}>
          <ActorAvatar actorType="agent" size="sm" agentId={agent.name} name={agent.display_name} aria-label={agent.display_name} />
        </span>
      )}
    </li>
  );
}

/** Plain Multica swimlane header (status/agent glyph + name + count + collapse). */
function SwimlaneHeader({
  label,
  avatar,
  count,
  collapsed,
  onToggle,
}: {
  label: string;
  avatar?: React.ReactNode;
  count: number;
  collapsed: boolean;
  onToggle: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onToggle}
      aria-expanded={!collapsed}
      className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left transition-colors hover:bg-surface-hover"
    >
      <ChevronDown className={cn('size-4 shrink-0 text-muted-foreground transition-transform', collapsed && '-rotate-90')} />
      {avatar}
      <span className="truncate text-sm font-medium text-foreground">{label}</span>
      <span className="font-mono text-xs tabular-nums text-muted-foreground">{count}</span>
    </button>
  );
}

// ── Filter menu (nested-style grouped DropdownMenu) ──────────
function FilterMenu({
  agents,
  filterAgent,
  filterPriority,
  setFilterAgent,
  setFilterPriority,
}: {
  agents: ReadonlyArray<{ name: string; display_name: string }>;
  filterAgent: string | null;
  filterPriority: TaskPriority | null;
  setFilterAgent: (v: string | null) => void;
  setFilterPriority: (v: TaskPriority | null) => void;
}) {
  const intl = useIntl();
  const activeCount = (filterAgent ? 1 : 0) + (filterPriority ? 1 : 0);
  const active = activeCount > 0;

  const clearAll = () => {
    setFilterAgent(null);
    setFilterPriority(null);
  };

  return (
    <div className="flex shrink-0 items-center">
      <DropdownMenu>
        <DropdownMenuTrigger
          className={cn(
            'inline-flex h-7 items-center gap-1 rounded-lg border px-2.5 text-[0.8rem] font-medium outline-none transition-colors focus-visible:ring-3 focus-visible:ring-ring/50',
            active
              ? 'border-brand bg-brand text-brand-foreground hover:bg-brand/90'
              : 'border-border bg-background text-foreground hover:bg-muted',
          )}
        >
          <FilterIcon className="size-3.5" />
          {intl.formatMessage({ id: 'tasks.filter.title' })}
          {active && <span className="font-mono text-xs tabular-nums">{activeCount}</span>}
        </DropdownMenuTrigger>
        <DropdownMenuContent className="min-w-52">
          <DropdownMenuLabel>{intl.formatMessage({ id: 'tasks.field.priority' })}</DropdownMenuLabel>
          <DropdownMenuItem
            closeOnClick={false}
            onClick={() => setFilterPriority(null)}
            className={cn(!filterPriority && 'font-medium text-foreground')}
          >
            <span className="flex-1">{intl.formatMessage({ id: 'tasks.filter.all' })}</span>
            {!filterPriority && <Check className="size-3.5 text-brand" />}
          </DropdownMenuItem>
          {(['low', 'medium', 'high', 'urgent'] as const).map((p) => (
            <DropdownMenuItem
              key={p}
              closeOnClick={false}
              onClick={() => setFilterPriority(p)}
              className={cn(filterPriority === p && 'font-medium text-foreground')}
            >
              <PriorityIcon priority={p} size="sm" />
              <span className="flex-1">{intl.formatMessage({ id: `tasks.priority.${p}` })}</span>
              {filterPriority === p && <Check className="size-3.5 text-brand" />}
            </DropdownMenuItem>
          ))}

          <DropdownMenuSeparator />
          <DropdownMenuLabel>{intl.formatMessage({ id: 'tasks.field.assignTo' })}</DropdownMenuLabel>
          <DropdownMenuItem
            closeOnClick={false}
            onClick={() => setFilterAgent(null)}
            className={cn(!filterAgent && 'font-medium text-foreground')}
          >
            <span className="flex-1">{intl.formatMessage({ id: 'tasks.filter.all' })}</span>
            {!filterAgent && <Check className="size-3.5 text-brand" />}
          </DropdownMenuItem>
          {agents.map((a) => (
            <DropdownMenuItem
              key={a.name}
              closeOnClick={false}
              onClick={() => setFilterAgent(a.name)}
              className={cn(filterAgent === a.name && 'font-medium text-foreground')}
            >
              <ActorAvatar actorType="agent" size="xs" agentId={a.name} name={a.display_name} />
              <span className="min-w-0 flex-1 truncate">{a.display_name}</span>
              {filterAgent === a.name && <Check className="size-3.5 shrink-0 text-brand" />}
            </DropdownMenuItem>
          ))}

          {active && (
            <>
              <DropdownMenuSeparator />
              <DropdownMenuItem variant="destructive" onClick={clearAll}>
                <X className="size-3.5" />
                {intl.formatMessage({ id: 'tasks.filter.clear' })}
              </DropdownMenuItem>
            </>
          )}
        </DropdownMenuContent>
      </DropdownMenu>
    </div>
  );
}

// ── Display popover (grouping + ordering) ────────────────────
function DisplayPopover({
  group,
  setGroup,
  order,
  setOrder,
}: {
  group: GroupMode;
  setGroup: (g: GroupMode) => void;
  order: OrderMode;
  setOrder: (o: OrderMode) => void;
}) {
  const intl = useIntl();
  const groupOptions: SegmentedOption<GroupMode>[] = [
    { value: 'status', label: intl.formatMessage({ id: 'tasks.groupBy.status' }) },
    { value: 'assignee', label: intl.formatMessage({ id: 'tasks.groupBy.assignee' }) },
  ];
  const orderOptions: SegmentedOption<OrderMode>[] = [
    { value: 'recent', label: intl.formatMessage({ id: 'tasks.order.recent' }) },
    { value: 'priority', label: intl.formatMessage({ id: 'tasks.order.priority' }) },
    { value: 'title', label: intl.formatMessage({ id: 'tasks.order.title' }) },
  ];
  return (
    <Popover>
      <PopoverTrigger
        className="inline-flex h-7 shrink-0 items-center gap-1 rounded-lg border border-border bg-background px-2.5 text-[0.8rem] font-medium text-foreground outline-none transition-colors hover:bg-muted focus-visible:ring-3 focus-visible:ring-ring/50"
      >
        <SlidersHorizontal className="size-3.5" />
        {intl.formatMessage({ id: 'tasks.display' })}
      </PopoverTrigger>
      <PopoverContent align="end" className="w-64 space-y-3 p-3">
        <div className="space-y-1.5">
          <p className="text-xs font-medium text-muted-foreground">
            {intl.formatMessage({ id: 'tasks.display.grouping' })}
          </p>
          <Segmented
            value={group}
            onValueChange={setGroup}
            options={groupOptions}
            aria-label={intl.formatMessage({ id: 'tasks.display.grouping' })}
          />
        </div>
        <div className="space-y-1.5">
          <p className="text-xs font-medium text-muted-foreground">
            {intl.formatMessage({ id: 'tasks.display.ordering' })}
          </p>
          <Segmented
            value={order}
            onValueChange={setOrder}
            options={orderOptions}
            aria-label={intl.formatMessage({ id: 'tasks.display.ordering' })}
          />
        </div>
      </PopoverContent>
    </Popover>
  );
}

// ── Page ────────────────────────────────────────────────────
export function TaskBoardPage() {
  const taskEntries = useTaskEntriesVisible();
  const intl = useIntl();
  const navigate = useNavigate();
  const openAssign = useOpenAssign();
  const [searchParams, setSearchParams] = useSearchParams();
  // `error` was unread across this whole file (P05 Blocker, phase-4 audit):
  // every failed read and write was silent, and a failed delete still closed
  // its confirmation dialog as if the task were gone.
  const {
    tasks,
    loading,
    error,
    tasksPartialError,
    clearError,
    fetchTasks,
    createTask,
    moveTask,
    removeTask,
    filterAgent: requestedAgent,
    filterPriority,
    setFilterAgent,
    setFilterPriority,
  } = useTasksStore();
  const { fetchAgents } = useAgentsStore();
  const agents = useVisibleAgents(false);
  const selectableAgents = useSelectableAgents(false);
  const filterAgent = useAuthStore(s => s.user?.role) === 'admin' || agents.some(a => a.name === requestedAgent) ? requestedAgent : null;

  const [view, setView] = useState<ViewMode>(() => readPref(VIEW_KEY, ['kanban', 'list'] as const, 'kanban'));
  const [group, setGroup] = useState<GroupMode>(() => readPref(GROUP_KEY, ['status', 'assignee'] as const, 'status'));
  const [order, setOrder] = useState<OrderMode>(() => readPref(ORDER_KEY, ['recent', 'priority', 'title'] as const, 'recent'));
  const [collapsed, setCollapsed] = useState<ReadonlySet<string>>(readCollapsed);
  const [selected, setSelected] = useState<ReadonlySet<string>>(new Set());
  const [showCreate, setShowCreate] = useState(false);
  const [removeTarget, setRemoveTarget] = useState<TaskInfo | null>(null);
  const [confirmBatch, setConfirmBatch] = useState(false);
  const [burst, setBurst] = useState<{ agentId: string } | null>(null);
  const [flow, setFlow] = useState<FlowMetrics | null>(null);

  useEffect(() => {
    fetchTasks();
    fetchAgents();
    // Iterative Kanban: fetch flow metrics for the review-column WIP gauge.
    // Best-effort — the board renders fine without it (no gauge, plain count).
    api.tasks
      .flowMetrics()
      .then(setFlow)
      .catch(() => setFlow(null));
  }, [fetchTasks, fetchAgents]);

  // Open the record-only create modal when routed here with `?new=1`. The
  // sidebar / mobile ＋ stopped pointing here in UX plan I-1a (they open the
  // /assign page now); the param stays for existing bookmarks and for the
  // employee-detail "＋" deep links below.
  useEffect(() => {
    if (searchParams.get('new') === '1') setShowCreate(true);
  }, [searchParams]);

  // `?assignee=<id>` (employee-detail "交辦" button) preselects the assignee.
  const defaultAssignee = agents.find(a => a.name === searchParams.get('assignee'))?.name;

  // W3-3 (state-as-URL, Stripe pattern B4): seed the agent/priority filters
  // from the URL once on mount so a bookmarked/shared `/tasks?agent=…` link
  // opens with the same view. Absent params leave whatever the store already
  // carries untouched — this must not change default (no-param) behaviour.
  const urlFiltersSeededRef = useRef(false);
  useEffect(() => {
    if (urlFiltersSeededRef.current) return;
    urlFiltersSeededRef.current = true;
    const agentParam = searchParams.get('agent');
    const priorityParam = parseEnumParam(searchParams.get('priority'), TASK_PRIORITIES);
    if (agentParam) setFilterAgent(agentParam);
    if (priorityParam) setFilterPriority(priorityParam);
    // Runs once; `searchParams`/setters are read at mount time only.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Mirror the active filters back into the URL so the current view is
  // bookmarkable/shareable (W3-3). Functional update to avoid clobbering
  // `new`/`assignee` set by the effects above / `closeCreate` below.
  useEffect(() => {
    setSearchParams(
      (prev) => withParam(withParam(prev, 'agent', filterAgent), 'priority', filterPriority),
      { replace: true },
    );
  }, [filterAgent, filterPriority, setSearchParams]);

  const setViewPref = (v: ViewMode) => {
    setView(v);
    writePref(VIEW_KEY, v);
  };
  const setGroupPref = (g: GroupMode) => {
    setGroup(g);
    writePref(GROUP_KEY, g);
  };
  const setOrderPref = (o: OrderMode) => {
    setOrder(o);
    writePref(ORDER_KEY, o);
  };

  const closeCreate = useCallback(() => {
    setShowCreate(false);
    if (searchParams.get('new') || searchParams.get('assignee')) {
      const next = new URLSearchParams(searchParams);
      next.delete('new');
      next.delete('assignee');
      setSearchParams(next, { replace: true });
    }
  }, [searchParams, setSearchParams]);

  const openTask = useCallback((id: string) => navigate(`/tasks/${id}`), [navigate]);

  const handleCreate = useCallback(async (params: TaskCreateParams) => createTask(params), [createTask]);

  /**
   * WP-A (§2-6) source validation. The board used to check only whether the
   * DESTINATION column was writable, never where the card came from — so a
   * 等你決定 card could be dragged straight into 完成 / 卡住了 / 待處理, silently
   * skipping the three-choice decision the card (and the inbox) are built
   * around. A task waiting on a person is resolved only through that decision,
   * so the move is refused and the user is pointed at where it happens.
   *
   * Returns `true` when the write was refused.
   */
  const refuseIfNeedsHuman = useCallback(
    (task: TaskInfo): boolean => {
      if (task.status !== 'needs_human') return false;
      toast.info(intl.formatMessage({ id: 'tasks.needsHuman.locked' }), {
        action: {
          label: intl.formatMessage({ id: 'tasks.needsHuman.locked.action' }),
          onClick: () => navigate('/inbox'),
        },
      });
      return true;
    },
    [intl, navigate],
  );

  /** Discovery runs: the gateway refuses `tasks.update` (only the discovery
   *  lifecycle service may change them). Covers batch "mark done", which
   *  never went through the drag / picker guards. */
  const refuseIfDiscovery = useCallback(
    (task: TaskInfo): boolean => {
      if (!isDiscoveryTask(task)) return false;
      toast.info(intl.formatMessage({ id: 'tasks.discovery.locked' }), {
        action: !taskEntries ? undefined : {
          label: intl.formatMessage({ id: 'tasks.discovery.locked.action' }),
          onClick: () => navigate('/goals'),
        },
      });
      return true;
    },
    [intl, navigate, taskEntries],
  );

  // One completion path for drag-drop, list StatusIcon, and batch: write via the
  // store, and fire the §5.5 celebration when a task first reaches `done`.
  // The needs_human refusal lives HERE rather than at each call site, so a path
  // added later (or the batch action, which never went through the drag guard)
  // cannot route around it.
  const applyStatus = useCallback(
    (task: TaskInfo, next: TaskStatus) => {
      if (next === task.status) return;
      if (refuseIfNeedsHuman(task)) return;
      if (refuseIfDiscovery(task)) return;
      if (next === 'done') {
        celebrateTaskDone(intl.formatMessage({ id: 'tasks.celebrate.done' }));
        if (task.assigned_to) setBurst({ agentId: task.assigned_to });
      }
      moveTask(task.id, next);
    },
    [moveTask, intl, refuseIfNeedsHuman, refuseIfDiscovery],
  );

  const handleDrop = useCallback(
    (taskId: string, status: TaskStatus) => {
      const task = tasks.find((t) => t.id === taskId);
      if (task) applyStatus(task, status);
    },
    [tasks, applyStatus],
  );

  const handleListStatus = useCallback(
    (task: TaskInfo, key: TaskStatusKey) => {
      const backend = toBackendStatus(key);
      if (backend) applyStatus(task, backend);
    },
    [applyStatus],
  );

  const handleRemoveConfirm = useCallback(async () => {
    if (!removeTarget) return;
    clearError();
    await removeTask(removeTarget.id);
    // Keep the dialog open when the delete didn't land — closing it is what
    // made a failed delete look like a successful one.
    if (useTasksStore.getState().error != null) {
      toast.error(intl.formatMessage({ id: 'tasks.remove.failed' }));
      return;
    }
    setRemoveTarget(null);
  }, [removeTarget, removeTask, clearError, intl]);

  // ── Selection (batch) ────────────────────────────────────
  const toggleSelect = useCallback((id: string) => {
    setSelected((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }, []);
  const clearSelection = useCallback(() => setSelected(new Set()), []);

  const filteredTasks = useMemo(
    () =>
      tasks.filter((t) => {
        if (filterAgent && t.assigned_to !== filterAgent) return false;
        if (filterPriority && t.priority !== filterPriority) return false;
        return true;
      }),
    [tasks, filterAgent, filterPriority],
  );

  // Prune the selection to what's still visible (filters can hide selected rows).
  useEffect(() => {
    setSelected((prev) => {
      if (prev.size === 0) return prev;
      const visible = new Set(filteredTasks.map((t) => t.id));
      const next = new Set([...prev].filter((id) => visible.has(id)));
      return next.size === prev.size ? prev : next;
    });
  }, [filteredTasks]);

  const selectedTasks = useMemo(
    () => filteredTasks.filter((t) => selected.has(t.id)),
    [filteredTasks, selected],
  );

  /** One toast for a whole batch that contained discovery runs (they are
   *  skipped, never written — the gateway refuses update/remove on them). */
  const noteDiscoverySkipped = useCallback(
    (count: number) => {
      if (count === 0) return;
      toast.info(intl.formatMessage({ id: 'tasks.batch.discoverySkipped' }, { count }), {
        action: !taskEntries ? undefined : {
          label: intl.formatMessage({ id: 'tasks.discovery.locked.action' }),
          onClick: () => navigate('/goals'),
        },
      });
    },
    [intl, navigate, taskEntries],
  );

  const handleBatchDone = useCallback(() => {
    const writable = selectedTasks.filter((t) => !isDiscoveryTask(t));
    for (const t of writable) applyStatus(t, 'done');
    noteDiscoverySkipped(selectedTasks.length - writable.length);
    clearSelection();
  }, [selectedTasks, applyStatus, clearSelection, noteDiscoverySkipped]);

  // Toolbar "Delete": a selection of ONLY discovery runs has nothing to
  // delete — skip the "delete 0 tasks?" confirmation, say why, clear.
  const requestBatchDelete = useCallback(() => {
    if (selectedTasks.length > 0 && selectedTasks.every(isDiscoveryTask)) {
      noteDiscoverySkipped(selectedTasks.length);
      clearSelection();
      return;
    }
    setConfirmBatch(true);
  }, [selectedTasks, noteDiscoverySkipped, clearSelection]);

  const handleBatchDelete = useCallback(async () => {
    clearError();
    const deletable = selectedTasks.filter((t) => !isDiscoveryTask(t));
    noteDiscoverySkipped(selectedTasks.length - deletable.length);
    // Drop the skipped runs from the selection now, so a retry after a
    // partial failure neither re-sends them nor repeats the skipped toast.
    if (deletable.length !== selectedTasks.length) setSelected(new Set(deletable.map((t) => t.id)));
    let failed = 0;
    for (const t of deletable) {
      await removeTask(t.id);
      if (useTasksStore.getState().error != null) {
        failed += 1;
        clearError();
      }
    }
    if (failed > 0) {
      // Report the real outcome instead of closing on a partial failure.
      toast.error(intl.formatMessage({ id: 'tasks.batch.deleteFailed' }, { count: failed }));
      return;
    }
    clearSelection();
    setConfirmBatch(false);
  }, [selectedTasks, removeTask, clearSelection, clearError, intl, noteDiscoverySkipped]);

  // Per-AI-staff buckets (incl. an unassigned bucket) — the single grouping
  // source shared by the list "by staff" view and the kanban swimlanes.
  const agentBuckets = useMemo(() => {
    const buckets = new Map<string, TaskInfo[]>();
    for (const t of filteredTasks) {
      const key = t.assigned_to || '__unassigned';
      (buckets.get(key) ?? buckets.set(key, []).get(key)!).push(t);
    }
    return Array.from(buckets.entries()).map(([key, rows]) => ({
      key,
      agentId: key === '__unassigned' ? undefined : key,
      label:
        key === '__unassigned'
          ? intl.formatMessage({ id: 'tasks.assignee.none' })
          : agents.find((a) => a.name === key)?.display_name ?? key,
      rows,
    }));
  }, [filteredTasks, agents, intl]);

  // List grouping — by status (column order) or by assignee (shared buckets).
  const listGroups = useMemo(() => {
    if (group === 'assignee') {
      return agentBuckets.map((b) => ({ ...b, rows: orderRows(b.rows, order) }));
    }
    return COLUMNS.map(({ status }) => ({
      key: status,
      agentId: undefined as string | undefined,
      label: intl.formatMessage({ id: `tasks.column.${status}` }),
      rows: orderRows(filteredTasks.filter((t) => inColumn(t.status, status)), order),
    })).filter((g) => g.rows.length > 0);
  }, [group, agentBuckets, filteredTasks, intl, order]);

  // First time the user lands on an assignee grouping with a large roster,
  // seed the swimlanes collapsed (unless they already have a saved preference).
  const seededRef = useRef(false);
  useEffect(() => {
    if (seededRef.current || group !== 'assignee' || agentBuckets.length === 0) return;
    seededRef.current = true;
    let hasStored = false;
    try {
      hasStored = localStorage.getItem(COLLAPSE_KEY) != null;
    } catch {
      /* ignore */
    }
    if (!hasStored && agentBuckets.length >= MANY_AGENTS) {
      const all = new Set(agentBuckets.map((b) => b.key));
      setCollapsed(all);
      writeCollapsed(all);
    }
  }, [group, agentBuckets]);

  const toggleGroup = (key: string) =>
    setCollapsed((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      writeCollapsed(next);
      return next;
    });

  // Iterative Kanban review-column WIP gauge (flat board only — a board-wide
  // policy limit against per-lane counts would mislead in swimlanes). Wait
  // estimate is Little's Law: queue depth ÷ 7-day daily acceptance throughput.
  const reviewWip = useMemo(() => {
    if (!flow) return undefined;
    const rate = flow.avg_daily_accepts_7d;
    const wait =
      rate > 0
        ? intl.formatMessage(
            { id: 'tasks.wip.waitDays' },
            { days: (flow.review_queue_depth / rate).toFixed(1) },
          )
        : null;
    return { limit: flow.review_wip_limit, wait };
  }, [flow, intl]);

  const openCreate = () => setShowCreate(true);

  return (
    <div className="-mx-4 -mt-4 flex flex-col md:-mx-6 md:-mt-6">
      {/* Layer 1 — page header (icon + title + count). */}
      <PageHeader hideTrigger className="px-5">
        <KanbanSquare className="size-4 shrink-0 text-muted-foreground" />
        <h1 className="truncate text-sm font-medium">{intl.formatMessage({ id: 'nav.tasks' })}</h1>
        <span className="font-mono text-xs tabular-nums text-muted-foreground">{filteredTasks.length}</span>
        <div className="ml-auto flex items-center gap-2">
          <DataExportButton dataset="tasks" />
          {/* Two distinct actions, deliberately not the same weight (UX plan
              I-1a). 新增任務 files a passive card for the human's own tracking
              and never dispatches; 交辦任務 hands the work to an AI employee
              and starts the loop. Same board, different intent. */}
          <Button variant="outline" size="sm" onClick={openCreate}>
            <Plus />
            <span className="hidden sm:inline">{intl.formatMessage({ id: 'tasks.create' })}</span>
          </Button>
          <Button variant="brand" size="sm" onClick={() => openAssign()}>
            <UserRoundPlus />
            <span className="hidden sm:inline">{intl.formatMessage({ id: chatEntryLabel('assign.submit', taskEntries) })}</span>
          </Button>
        </div>
      </PageHeader>

      {/* Layer 2 — control row (scope · filter / display / view). */}
      <div className="flex h-12 shrink-0 items-center gap-2 overflow-x-auto border-b border-surface-border px-4">
        <span className="mr-auto shrink-0 text-xs text-muted-foreground">
          {intl.formatMessage({ id: 'tasks.scope.all' })}
        </span>
        <FilterMenu
          agents={selectableAgents}
          filterAgent={filterAgent}
          filterPriority={filterPriority}
          setFilterAgent={setFilterAgent}
          setFilterPriority={setFilterPriority}
        />
        <DisplayPopover group={group} setGroup={setGroupPref} order={order} setOrder={setOrderPref} />
        <Segmented
          value={view}
          onValueChange={setViewPref}
          aria-label={intl.formatMessage({ id: 'tasks.groupBy' })}
          options={[
            {
              value: 'kanban',
              label: (
                <>
                  <KanbanSquare className="size-3.5" />
                  <span className="sr-only">{intl.formatMessage({ id: 'tasks.view.kanban' })}</span>
                </>
              ),
            },
            {
              value: 'list',
              label: (
                <>
                  <ListIcon className="size-3.5" />
                  <span className="sr-only">{intl.formatMessage({ id: 'tasks.view.list' })}</span>
                </>
              ),
            },
          ]}
        />
      </div>

      {/* Body */}
      <div className="min-h-[50vh] pb-16 pt-2">
        {error == null && tasksPartialError != null && (
          <PartialLoadNotice className="px-2 pb-3" onRetry={() => void fetchTasks()} />
        )}
        {error != null && (
          <div className="px-2 pb-3">
            <ErrorState
              variant="inline"
              error={error}
              onRetry={() => {
                clearError();
                void fetchTasks();
              }}
            />
          </div>
        )}
        {filteredTasks.length === 0 && !loading && error != null ? (
          // A failed load must not borrow the "no tasks yet" empty state.
          <ErrorState
            icon={KanbanSquare}
            error={error}
            onRetry={() => {
              clearError();
              void fetchTasks();
            }}
          />
        ) : filteredTasks.length === 0 && !loading ? (
          <Empty
            icon={KanbanSquare}
            title={intl.formatMessage({ id: 'tasks.empty' })}
            action={
              // An empty board is where the real first step matters: hand
              // something to an AI employee, not file a card for yourself.
              <Button variant="brand" size="sm" onClick={() => openAssign()}>
                <UserRoundPlus />
                {intl.formatMessage({ id: chatEntryLabel('assign.submit', taskEntries) })}
              </Button>
            }
          />
        ) : view === 'kanban' ? (
          group === 'assignee' ? (
            <div className="space-y-2 px-2">
              {agentBuckets.map((b) => {
                const isCollapsed = collapsed.has(b.key);
                return (
                  <div key={b.key}>
                    <SwimlaneHeader
                      label={b.label}
                      avatar={
                        b.agentId ? (
                          <ActorAvatar actorType="agent" size="sm" name={b.label} />
                        ) : undefined
                      }
                      count={b.rows.length}
                      collapsed={isCollapsed}
                      onToggle={() => toggleGroup(b.key)}
                    />
                    {!isCollapsed && (
                      <KanbanBoard
                        rows={b.rows}
                        agents={agents}
                        onDrop={handleDrop}
                        onOpen={openTask}
                        onRemove={setRemoveTarget}
                        onResolved={fetchTasks}
                        onAdd={openCreate}
                      />
                    )}
                  </div>
                );
              })}
            </div>
          ) : (
            <KanbanBoard
              rows={filteredTasks}
              agents={agents}
              reviewWip={reviewWip}
              onDrop={handleDrop}
              onOpen={openTask}
              onRemove={setRemoveTarget}
              onResolved={fetchTasks}
              onAdd={openCreate}
            />
          )
        ) : (
          <div className="space-y-3 px-2">
            {listGroups.map((g) => {
              const isCollapsed = collapsed.has(g.key);
              return (
                <div key={g.key}>
                  <SwimlaneHeader
                    label={g.label}
                    avatar={
                      group === 'assignee'
                        ? g.agentId
                          ? <ActorAvatar actorType="agent" size="sm" name={g.label} />
                          : undefined
                        : <StatusIcon status={toStatusKey(g.key as TaskStatus)} size="sm" />
                    }
                    count={g.rows.length}
                    collapsed={isCollapsed}
                    onToggle={() => toggleGroup(g.key)}
                  />
                  {!isCollapsed && (
                    <ul className="mt-1 overflow-hidden rounded-xl border border-surface-border bg-surface">
                      {g.rows.map((t) => (
                        <TaskListRow
                          key={t.id}
                          task={t}
                          agent={agents.find((a) => a.name === t.assigned_to)}
                          selected={selected.has(t.id)}
                          onToggleSelect={toggleSelect}
                          onOpen={openTask}
                          onStatus={handleListStatus}
                        />
                      ))}
                    </ul>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>

      {/* Batch action toolbar — floats bottom-center while rows are selected. */}
      {selected.size > 0 && (
        <div className="pointer-events-none fixed inset-x-0 bottom-6 z-40 flex justify-center px-4">
          <div className="pointer-events-auto flex items-center gap-2 rounded-xl bg-surface-raised px-3 py-2 shadow-[var(--floating-shadow)] ring-1 ring-surface-border">
            <span className="px-1 text-sm font-medium text-foreground">
              {intl.formatMessage({ id: 'tasks.select.count' }, { count: selected.size })}
            </span>
            <Button variant="outline" size="sm" onClick={handleBatchDone}>
              <Check />
              {intl.formatMessage({ id: 'tasks.batch.markDone' })}
            </Button>
            <Button variant="destructive" size="sm" onClick={requestBatchDelete}>
              <Trash2 />
              {intl.formatMessage({ id: 'tasks.batch.delete' })}
            </Button>
            <Button
              variant="ghost"
              size="icon-sm"
              onClick={clearSelection}
              aria-label={intl.formatMessage({ id: 'tasks.select.clear' })}
            >
              <X />
            </Button>
          </div>
        </div>
      )}

      <CreateTaskModal
        open={showCreate}
        onClose={closeCreate}
        agents={agents}
        onCreate={handleCreate}
        defaultAssignee={defaultAssignee}
      />

      {/* Single-task delete confirmation. */}
      <Dialog open={removeTarget !== null} onOpenChange={(o) => !o && setRemoveTarget(null)}>
        <DialogContent className="sm:max-w-sm">
          <DialogHeader>
            <DialogTitle>{intl.formatMessage({ id: 'tasks.remove' })}</DialogTitle>
            <DialogDescription>
              {removeTarget && intl.formatMessage({ id: 'tasks.remove.confirm' }, { title: removeTarget.title })}
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <DialogClose
              render={<Button variant="outline">{intl.formatMessage({ id: 'agents.delegate.close' })}</Button>}
            />
            <Button variant="destructive" onClick={handleRemoveConfirm}>
              {intl.formatMessage({ id: 'tasks.remove' })}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      {/* Batch delete confirmation. */}
      <Dialog open={confirmBatch} onOpenChange={setConfirmBatch}>
        <DialogContent className="sm:max-w-sm">
          <DialogHeader>
            <DialogTitle>{intl.formatMessage({ id: 'tasks.batch.delete' })}</DialogTitle>
            <DialogDescription>
              {intl.formatMessage(
                { id: 'tasks.batch.deleteConfirm' },
                // Discovery runs in the selection are skipped, not deleted.
                { count: selectedTasks.filter((t) => !isDiscoveryTask(t)).length },
              )}
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <DialogClose
              render={<Button variant="outline">{intl.formatMessage({ id: 'agents.delegate.close' })}</Button>}
            />
            <Button variant="destructive" onClick={handleBatchDelete}>
              {intl.formatMessage({ id: 'tasks.batch.delete' })}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      {burst && (
        <TaskDoneBurst
          agentId={burst.agentId}
          agentName={agents.find((a) => a.name === burst.agentId)?.display_name}
          onDone={() => setBurst(null)}
        />
      )}
    </div>
  );
}
