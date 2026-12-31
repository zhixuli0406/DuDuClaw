import { useEffect, useCallback, useState, useMemo } from 'react';
import { useIntl } from 'react-intl';
import { Link } from 'react-router';
import { cn } from '@/lib/utils';
import { useTasksStore } from '@/stores/tasks-store';
import { useAuthStore } from '@/stores/auth-store';
import { PartialLoadNotice } from '@/components/PartialLoadNotice';
import { useConnectionStore } from '@/stores/connection-store';
import type { ActivityEvent, ActivityType } from '@/lib/api';
import { glyphText } from '@/lib/agent-glyph';
import {
  Plus,
  CheckCircle2,
  Ban,
  UserCheck,
  MessageSquare,
  Sparkles,
  Zap,
  AlertTriangle,
  ChevronDown,
  Activity,
  Eye,
  EyeOff,
  Layers,
  RadioTower,
  Info,
  ShieldCheck,
} from 'lucide-react';

type TypeConfig = {
  icon: React.ComponentType<{ className?: string }>;
  color: string;
  bgColor: string;
};

const FALLBACK_CONFIG: TypeConfig = {
  icon: Activity,
  color: 'text-muted-foreground',
  bgColor: 'bg-muted',
};

const OUTAGE_MESSAGES: Partial<Record<ActivityType, string>> = {
  quota_outage: 'outage.activity.quota',
  auth_outage: 'outage.activity.auth',
  quota_outage_recovered: 'outage.activity.recovered',
  auth_outage_recovered: 'outage.activity.recovered',
};

const TYPE_CONFIG: Record<ActivityType, TypeConfig> = {
  quota_outage: { icon: Info, color: 'text-info', bgColor: 'bg-info/10' },
  auth_outage: { icon: Info, color: 'text-info', bgColor: 'bg-info/10' },
  quota_outage_recovered: { icon: CheckCircle2, color: 'text-success', bgColor: 'bg-success/10' },
  auth_outage_recovered: { icon: CheckCircle2, color: 'text-success', bgColor: 'bg-success/10' },
  'computer_session.started': { icon: Eye, color: 'text-brand', bgColor: 'bg-brand/10' },
  task_created: {
    icon: Plus,
    color: 'text-blue-500',
    bgColor: 'bg-blue-100 dark:bg-blue-900/30',
  },
  task_completed: {
    icon: CheckCircle2,
    color: 'text-success',
    bgColor: 'bg-success/10',
  },
  task_blocked: {
    icon: Ban,
    color: 'text-destructive',
    bgColor: 'bg-destructive/10',
  },
  task_assigned: {
    icon: UserCheck,
    color: 'text-brand',
    bgColor: 'bg-brand/10',
  },
  agent_reply: {
    icon: MessageSquare,
    color: 'text-muted-foreground',
    bgColor: 'bg-muted',
  },
  agent_created: {
    icon: UserCheck,
    color: 'text-brand',
    bgColor: 'bg-brand/10',
  },
  memory_distilled: {
    icon: Sparkles,
    color: 'text-purple-500',
    bgColor: 'bg-purple-100 dark:bg-purple-900/30',
  },
  wiki_written: {
    icon: Layers,
    color: 'text-emerald-500',
    bgColor: 'bg-emerald-100 dark:bg-emerald-900/30',
  },
  skill_learned: {
    icon: Sparkles,
    color: 'text-purple-500',
    bgColor: 'bg-purple-100 dark:bg-purple-900/30',
  },
  evolution_triggered: {
    icon: Zap,
    color: 'text-brand',
    bgColor: 'bg-brand/10',
  },
  autopilot_triggered: {
    icon: Zap,
    color: 'text-brand',
    bgColor: 'bg-brand/10',
  },
  autopilot_lag: {
    icon: AlertTriangle,
    color: 'text-warning',
    bgColor: 'bg-warning/10',
  },
  autopilot_awaiting_approval: {
    icon: Zap,
    color: 'text-warning',
    bgColor: 'bg-warning/10',
  },
  autopilot_approval_blocked: {
    icon: AlertTriangle,
    color: 'text-destructive',
    bgColor: 'bg-destructive/10',
  },
  autopilot_approval_settled: {
    icon: Ban,
    color: 'text-muted-foreground',
    bgColor: 'bg-muted',
  },
  error: {
    icon: AlertTriangle,
    color: 'text-destructive',
    bgColor: 'bg-destructive/10',
  },
  // W2-8 — a channel outage crossing the alert threshold (warning) and its
  // later resolution (success), so the two are visually distinguishable at a
  // glance instead of sharing the generic gray fallback icon.
  channel_send_failure_alert: {
    icon: RadioTower,
    color: 'text-warning',
    bgColor: 'bg-warning/10',
  },
  channel_recovered: {
    icon: CheckCircle2,
    color: 'text-success',
    bgColor: 'bg-success/10',
  },
  company_tool_blocked: {
    icon: AlertTriangle,
    color: 'text-warning',
    bgColor: 'bg-warning/10',
  },
  company_tool_batch_adopted: {
    icon: ShieldCheck,
    color: 'text-success',
    bgColor: 'bg-success/10',
  },
};

/**
 * Three-tier denoising (WP14-T14.3). The owner should see big events by
 * default and only drill into routine chatter on demand.
 *  Tier 1 — headline events (task lifecycle, learning, errors): always shown.
 *  Tier 2 — secondary signals (assignment, autopilot, evolution): always shown.
 *  Tier 3 — routine chatter (per-message replies): hidden until "show all".
 */
type Tier = 1 | 2 | 3;
const TIER: Record<ActivityType, Tier> = {
  quota_outage: 1,
  auth_outage: 1,
  quota_outage_recovered: 1,
  auth_outage_recovered: 1,
  'computer_session.started': 2,
  task_created: 1,
  agent_created: 1,
  task_completed: 1,
  task_blocked: 1,
  error: 1,
  skill_learned: 1,
  // W2-8 — a channel outage and its resolution are headline events (the
  // owner needs to know a delivery path broke, and when it's fine again),
  // not routine chatter to fold behind "show all".
  channel_send_failure_alert: 1,
  channel_recovered: 1,
  company_tool_blocked: 1,
  company_tool_batch_adopted: 1,
  task_assigned: 2,
  evolution_triggered: 2,
  autopilot_triggered: 2,
  autopilot_lag: 2,
  // An approval-gate outcome an Admin must hear about is a headline event.
  autopilot_approval_blocked: 1,
  autopilot_awaiting_approval: 2,
  autopilot_approval_settled: 2,
  memory_distilled: 2,
  wiki_written: 2,
  agent_reply: 3,
};

function ActivityItem({ event, isAdmin }: { event: ActivityEvent; isAdmin: boolean }) {
  const intl = useIntl();
  const outageMessage = OUTAGE_MESSAGES[event.type];
  const config = TYPE_CONFIG[event.type] ?? FALLBACK_CONFIG;
  const Icon = config.icon;

  const timeAgo = formatTimeAgo(event.timestamp);

  return (
    <div className="flex items-start gap-3 py-2">
      <div className={cn('mt-0.5 flex h-7 w-7 flex-shrink-0 items-center justify-center rounded-full', config.bgColor)}>
        <Icon className={cn('h-3.5 w-3.5', config.color)} />
      </div>
      <div className="min-w-0 flex-1">
        <p className="text-sm text-foreground">
          {outageMessage
            ? intl.formatMessage({ id: outageMessage })
            : event.summary || (event.type === 'company_tool_batch_adopted'
              ? intl.formatMessage({ id: 'activity.companyToolAdoptedFallback' })
              : '')}
        </p>
        {event.type === 'company_tool_blocked' && isAdmin && (
          <Link
            to="/manage/tools?tab=tools&review=unmanaged"
            className="mt-1 inline-block text-xs font-medium text-brand underline hover:text-brand/80"
          >
            {intl.formatMessage({ id: 'activity.companyToolBlockedAction' })}
          </Link>
        )}
        <div className="mt-0.5 flex items-center gap-2">
          <span className="text-xs text-muted-foreground">{event.agent_id}</span>
          <span className="text-xs text-muted-foreground/50">·</span>
          <span className="text-xs text-muted-foreground">{timeAgo}</span>
        </div>
      </div>
    </div>
  );
}

/** A run of ≥3 consecutive updates from the same agent, folded into one row. */
function CollapsedRun({ agentId, count }: { agentId: string; count: number }) {
  const intl = useIntl();
  return (
    <div className="flex items-center gap-3 py-2 pl-1 text-xs text-muted-foreground">
      <div className="flex h-7 w-7 flex-shrink-0 items-center justify-center rounded-full bg-muted">
        <Layers className="h-3.5 w-3.5 text-muted-foreground" />
      </div>
      <span>
        <span className="text-muted-foreground">{agentId}</span>{' '}
        {intl.formatMessage({ id: 'activity.collapsed' }, { count })}
      </span>
    </div>
  );
}

function formatTimeAgo(timestamp: string): string {
  const now = Date.now();
  const then = new Date(timestamp).getTime();
  const diffMs = now - then;
  const diffMin = Math.floor(diffMs / 60_000);

  if (diffMin < 1) return 'just now';
  if (diffMin < 60) return `${diffMin}m ago`;
  const diffHr = Math.floor(diffMin / 60);
  if (diffHr < 24) return `${diffHr}h ago`;
  const diffDay = Math.floor(diffHr / 24);
  return `${diffDay}d ago`;
}

// A rendered row is either a single event or a collapsed run of same-agent updates.
type Row =
  | { kind: 'event'; event: ActivityEvent }
  | { kind: 'run'; agentId: string; count: number; key: string };

/**
 * Fold runs of ≥3 consecutive same-agent events (within 5 minutes of each
 * other) into a single "N consecutive updates" row so a chatty agent doesn't
 * bury everyone else.
 */
function foldRuns(events: ReadonlyArray<ActivityEvent>): Row[] {
  const rows: Row[] = [];
  let i = 0;
  while (i < events.length) {
    let j = i + 1;
    while (
      j < events.length &&
      !OUTAGE_MESSAGES[events[i].type] && !OUTAGE_MESSAGES[events[j].type] &&
      events[i].type !== 'company_tool_blocked' && events[j].type !== 'company_tool_blocked' &&
      events[i].type !== 'company_tool_batch_adopted' && events[j].type !== 'company_tool_batch_adopted' &&
      events[j].agent_id === events[i].agent_id &&
      Math.abs(
        new Date(events[i].timestamp).getTime() - new Date(events[j].timestamp).getTime(),
      ) <= 5 * 60_000
    ) {
      j++;
    }
    const runLen = j - i;
    if (runLen >= 3) {
      rows.push({ kind: 'run', agentId: events[i].agent_id, count: runLen, key: events[i].id });
    } else {
      for (let k = i; k < j; k++) rows.push({ kind: 'event', event: events[k] });
    }
    i = j;
  }
  return rows;
}

export function ActivityFeed({
  limit = 20,
  agentId,
  showFilter = false,
  agents = [],
}: {
  limit?: number;
  agentId?: string;
  showFilter?: boolean;
  agents?: ReadonlyArray<{ name: string; display_name: string; icon: string }>;
}) {
  const intl = useIntl();
  const isAdmin = useAuthStore((s) => s.user?.role === 'admin');
  const { activities, activitiesPartialError, fetchActivities } = useTasksStore();
  const connectionState = useConnectionStore((s) => s.state);
  const [visibleCount, setVisibleCount] = useState(limit);
  const [filterAgent, setFilterAgent] = useState<string>(agentId ?? '');
  // Tier 3 (routine chatter) hidden by default — the owner opts into detail.
  const [showAll, setShowAll] = useState(false);

  useEffect(() => {
    if (connectionState !== 'authenticated') return;
    fetchActivities({ limit: 50, agent_id: filterAgent || undefined });
  }, [connectionState, fetchActivities, filterAgent]);

  const handleLoadMore = useCallback(() => {
    setVisibleCount((prev) => prev + 20);
  }, []);

  // Tier filter → slice → fold consecutive same-agent runs.
  const rows = useMemo(() => {
    const tierFiltered = activities.filter(
      (e) => showAll || (TIER[e.type] ?? 1) <= 2,
    );
    return { total: tierFiltered.length, rows: foldRuns(tierFiltered.slice(0, visibleCount)) };
  }, [activities, showAll, visibleCount]);

  return (
    <div>
      <div className="mb-3 flex flex-wrap items-center gap-2">
        {showFilter && agents.length > 0 && (
          <select
            value={filterAgent}
            onChange={(e) => { setFilterAgent(e.target.value); setVisibleCount(limit); }}
            className="rounded-lg border border-surface-border bg-surface px-3 py-1.5 text-xs text-foreground focus:border-brand focus:outline-none"
          >
            <option value="">{intl.formatMessage({ id: 'activity.filter.all' })}</option>
            {agents.map((a) => (
              <option key={a.name} value={a.name}>{glyphText(a.icon)} {a.display_name}</option>
            ))}
          </select>
        )}
        <button
          onClick={() => setShowAll((v) => !v)}
          className="ml-auto inline-flex items-center gap-1.5 rounded-lg px-2.5 py-1.5 text-xs font-medium text-muted-foreground transition-colors hover:bg-muted hover:text-foreground outline-none focus-visible:ring-3 focus-visible:ring-ring/50"
          aria-pressed={showAll}
        >
          {showAll ? <EyeOff className="h-3.5 w-3.5" /> : <Eye className="h-3.5 w-3.5" />}
          {intl.formatMessage({ id: showAll ? 'activity.showLess' : 'activity.showAll' })}
        </button>
      </div>
      {/* L2: some bound employees' activity didn't load — no retry here (the
          feed has no refresh affordance; it reloads on filter / reconnect). */}
      {activitiesPartialError != null && <PartialLoadNotice className="mb-2" />}
      {rows.rows.length === 0 ? (
        <div className="flex items-center justify-center py-12 text-muted-foreground">
          <p>{intl.formatMessage({ id: 'activity.empty' })}</p>
        </div>
      ) : (
        <div className="divide-y divide-surface-border">
          {rows.rows.map((row) =>
            row.kind === 'event' ? (
              <ActivityItem key={row.event.id} event={row.event} isAdmin={isAdmin} />
            ) : (
              <CollapsedRun key={`run-${row.key}`} agentId={row.agentId} count={row.count} />
            ),
          )}
        </div>
      )}

      {rows.total > visibleCount && (
        <button
          onClick={handleLoadMore}
          className="mt-3 flex w-full items-center justify-center gap-1 rounded-lg bg-muted py-2 text-xs text-muted-foreground transition-colors hover:bg-surface-hover"
        >
          <ChevronDown className="h-3 w-3" />
          {intl.formatMessage({ id: 'activity.loadMore' })}
        </button>
      )}
    </div>
  );
}
