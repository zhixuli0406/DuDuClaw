import { useCompanyTimeZone } from '@/lib/company-time';
import { useDepartmentAgents } from '@/lib/use-department-agents';
import type { DeptGrantsMineResult } from '@/lib/dept-grants-types';
import { canSelectAgent } from '@/stores/callable-agents-store';
import { useSelectableAgents } from '@/lib/data-scope';
import { useCallback, useEffect, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { Clock, Play, Pause, Trash2, Plus, Pencil, MoreHorizontal, FlaskConical, XCircle } from 'lucide-react';
import { api, type StandingSendList } from '@/lib/api';
import { DepartmentAutomationTab } from '@/components/tasks/DepartmentAutomationTab';
import { AffectingRulesTab } from '@/components/tasks/AffectingRulesTab';
import { CreatorAccessLostBadge } from '@/components/tasks/CreatorAccessLostBadge';
import { useUrlState } from '@/lib/use-url-state';
import { client } from '@/lib/ws-client';
import { debounceTrailing } from '@/lib/debounce';
import { useConnectionStore } from '@/stores/connection-store';
import { useAuthStore } from '@/stores/auth-store';
import { ScheduledAssignmentsSection } from '@/components/tasks/ScheduledAssignmentsSection';
import { AutomationReminders } from '@/components/tasks/AutomationReminders';
import { useAgentsStore } from '@/stores/agents-store';
import { toast } from '@/lib/toast';
import { runStatusText } from '@/components/workflow/workflow-text';
import { createRequestIdKeeper, serverAnswered } from '@/lib/request-id-keeper';
import {
  CollectionPageHeader,
  CollectionPageState,
  ErrorState,
  useErrorMessage,
  Button,
  Badge,
  Switch,
  Input,
  Textarea,
  Select,
  SelectTrigger,
  SelectValue,
  SelectContent,
  SelectItem,
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogFooter,
  DialogClose,
  DropdownMenu,
  DropdownMenuTrigger,
  DropdownMenuContent,
  DropdownMenuItem,
  ListGridContainer,
  ListGridHeader,
  ListGridHeaderCell,
  ListGridRow,
  ListGridCell,
  ActorAvatar,
  Tabs, TabsList, TabsTab, TabsPanel,
} from '@/components/mds';
import { ScheduleBuilder, ConfirmDialog } from '@/components/settings/controls';
import { AutonomyNote } from '@/components/AutonomyNote';
import { timeAgo } from '@/lib/format';
import { glyphText } from '@/lib/agent-glyph';

interface Routine {
  id: string;
  name?: string;
  agent_id: string;
  cron: string;
  schedule?: string;
  cron_timezone?: string | null;
  task?: string;
  enabled: boolean;
  creator_access_lost?: boolean | null;
  can_manage?: boolean;
  can_edit?: boolean;
  can_resume?: boolean;
  can_run?: boolean;
  can_trial?: boolean;
  last_run_at?: string | null;
  last_status?: string | null;
  skip_reason?: 'timezone_or_interval' | null;
  last_delivery_status?: string | null;
  last_delivery_reason?: string | null;
  queue_run_id?: string | null;
  queue_state?:
    | 'queued'
    | 'running'
    | 'completed'
    | 'failed'
    | 'queue_timed_out'
    | 'cancelled'
    | 'interrupted_by_restart'
    | null;
  queue_status?: string | null;
  queue_substatus?: string | null;
  enqueued_at?: string | null;
  started_at?: string | null;
  finished_at?: string | null;
  queue_position?: number | null;
  deferred_secs?: number | null;
}

interface CronQueueSummary {
  max_concurrent: number;
  max_concurrent_cron: number;
  queued_count: number;
  running_count: number;
  deferred_count: number;
  oldest_queued_at?: string | null;
}

interface CronTemplate {
  id: string;
  name: string;
  cron: string;
  description: string;
  prompt: string;
}

/** Column template shared by the routines ListGrid header + rows (spec §4). */
const ROUTINE_COLUMNS =
  'minmax(0,1.4fr) minmax(0,1fr) minmax(0,0.9fr) auto minmax(0,0.8fr) 2.5rem';

/** Agent picker shared by the routine create/edit dialog (MDS Select). */
function AgentSelect({ value, onChange, departmentAgents }: {
  value: string; onChange: (v: string) => void; departmentAgents: DeptGrantsMineResult['agents'];
}) {
  const intl = useIntl();
  const { fetchAgents } = useAgentsStore();
  const agents = useSelectableAgents(false);
  useEffect(() => {
    fetchAgents();
  }, [fetchAgents]);
  const { user, bindings } = useAuthStore();
  const bound = !user || user.role === 'admin' ? agents : agents.filter((a) =>
    bindings.some((b) => b.agent_name === a.name && b.access_level !== 'viewer'));
  const selectable = [...bound, ...departmentAgents.filter(a => !bound.some(b => b.name === a.id))
    .map(a => ({ name: a.id, display_name: a.display_name, icon: '' }))];
  useEffect(() => {
    if (value && !selectable.some(a => a.name === value)) onChange('');
  }, [value, selectable, onChange]);
  const current = selectable.find((a) => a.name === value);
  const label = current
    ? `${glyphText(current.icon)} ${current.display_name || current.name}`
    : intl.formatMessage({ id: 'settings.system.none' });
  return (
    <Select value={value} onValueChange={(v) => onChange(String(v))}>
      <SelectTrigger className="w-full">
        <SelectValue placeholder={intl.formatMessage({ id: 'settings.cron.agentPick' })}>
          {label}
        </SelectValue>
      </SelectTrigger>
      <SelectContent>
        {selectable.map((a) => (
          <SelectItem key={a.name} value={a.name}>
            {glyphText(a.icon) + ' ' + (a.display_name || a.name)}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}

/**
 * Create / edit dialog for a routine (MDS Dialog). `task === null` ⇒ create mode
 * (`cron.add`); otherwise edit mode (`cron.update`). Reuses the same
 * `ScheduleBuilder` so the schedule UX is unchanged — same `cron.*` RPCs with server-side
 * record authorization.
 */
function RoutineFormDialog({
  task,
  onClose,
  onSaved,
  departmentAgents,
  hasSendGrant,
}: {
  hasSendGrant: boolean;
  departmentAgents: DeptGrantsMineResult['agents'];
  task: Routine | null;
  onClose: () => void;
  onSaved: () => Promise<void>;
}) {
  const intl = useIntl();
  const errorText = useErrorMessage();
  const isEdit = !!task;
  const companyTime = useCompanyTimeZone();
  const employee = useAuthStore((s) => !!s.user && s.user.role !== 'admin');
  const [name, setName] = useState(task?.name ?? '');
  const [schedule, setSchedule] = useState(task?.schedule ?? task?.cron ?? '0 * * * *');
  const [agent, setAgent] = useState(task?.agent_id ?? '');
  const [body, setBody] = useState(task?.task ?? '');
  const [saving, setSaving] = useState(false);
  // Office scheduling templates (create mode only) — prefill name/cron/prompt.
  const [templates, setTemplates] = useState<CronTemplate[]>([]);
  const [templateId, setTemplateId] = useState('');

  useEffect(() => {
    if (isEdit) return;
    api.cron
      .templates()
      .then((res) => setTemplates(res?.templates ?? []))
      .catch((e) => console.warn('[api]', e));
  }, [isEdit]);

  const applyTemplate = (id: string) => {
    const t = templates.find((x) => x.id === id);
    if (!t) return;
    setTemplateId(id);
    setName(t.name);
    setSchedule(t.cron);
    setBody(t.prompt);
  };

  const canSave = !!schedule.trim() && (isEdit || !!name.trim()) && (!employee || !!agent.trim());

  const handleSave = async () => {
    if ((agent && !canSelectAgent(agent) && !departmentAgents.some(a => a.id === agent) && !(isEdit && task?.can_edit === true && task.agent_id === agent)) || !canSave) return;
    setSaving(true);
    try {
      if (isEdit && task) {
        await api.cron.update(task.id, {
          name: name.trim() || undefined,
          agent_id: agent.trim() || undefined,
          cron: schedule.trim() || undefined,
          task: body.trim() || undefined,
        });
        toast.success(intl.formatMessage({ id: 'routines.savedToast' }));
      } else {
        const result = await api.cron.add({
          name: name.trim(),
          agent_id: agent.trim() || 'default',
          cron: schedule.trim(),
          task: body.trim() || undefined,
        });
        toast.success([intl.formatMessage({ id: 'routines.addedToast' }), result?.zone_note].filter(Boolean).join(' '));
      }
      await onSaved();
      onClose();
    } catch (e) {
      toast.error(
        intl.formatMessage({ id: 'toast.error.saveFailed' }, { message: errorText(e) }),
      );
    } finally {
      setSaving(false);
    }
  };

  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>
            {intl.formatMessage({ id: isEdit ? 'routines.editTitle' : 'routines.addTitle' })}
          </DialogTitle>
        </DialogHeader>

        <div className="space-y-4">
          {!isEdit && templates.length > 0 && (
            <div className="space-y-1.5">
              <label className="text-xs font-medium text-muted-foreground">
                {intl.formatMessage({ id: 'routines.template.label' })}
              </label>
              <Select value={templateId} onValueChange={(v) => applyTemplate(String(v))}>
                <SelectTrigger className="w-full">
                  <SelectValue
                    placeholder={intl.formatMessage({ id: 'routines.template.placeholder' })}
                  />
                </SelectTrigger>
                <SelectContent>
                  {templates.map((t) => (
                    <SelectItem key={t.id} value={t.id}>
                      {t.name} · {t.description}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </div>
          )}

          <div className="space-y-1.5">
            <label htmlFor="routine-name" className="text-xs font-medium text-muted-foreground">
              {intl.formatMessage({ id: 'settings.cron.name' })}
            </label>
            <Input id="routine-name" value={name} onChange={(e) => setName(e.target.value)} />
          </div>

          <div className="space-y-1.5">
            <label className="text-xs font-medium text-muted-foreground">
              {intl.formatMessage({ id: 'settings.cron.schedule' })}
            </label>
            <ScheduleBuilder value={schedule} onChange={setSchedule} />
            <p className="text-xs text-muted-foreground">
              {intl.formatMessage({ id: isEdit ? 'routines.zone.edit' : companyTime.status === 'set' ? 'routines.zone.company' : 'routines.zone.unset' }, { zone: isEdit ? task?.cron_timezone ?? 'UTC' : companyTime.zone ?? 'UTC' })}
            </p>
          </div>

          <div className="space-y-1.5">
            <label className="text-xs font-medium text-muted-foreground">
              {intl.formatMessage({ id: 'settings.cron.agentPick' })}
            </label>
            {employee && isEdit ? <p className="text-sm">{agent}</p> : <AgentSelect value={agent} onChange={setAgent} departmentAgents={departmentAgents} />}
          </div>

          <div className="space-y-1.5">
            <label htmlFor="routine-task" className="text-xs font-medium text-muted-foreground">
              {intl.formatMessage({ id: 'settings.cron.task' })}
            </label>
            <Textarea
              id="routine-task"
              rows={3}
              value={body}
              onChange={(e) => setBody(e.target.value)}
            />
          </div>

          {hasSendGrant && <p role="note" className="text-sm text-warning">{intl.formatMessage({ id: 'standingSend.editWarning' })}</p>}
          <AutonomyNote id="routinesEnable" />
        </div>

        <DialogFooter>
          <DialogClose
            render={<Button variant="outline">{intl.formatMessage({ id: 'common.cancel' })}</Button>}
          />
          <Button variant="brand" onClick={handleSave} disabled={saving || !canSave}>
            {saving
              ? intl.formatMessage({ id: 'common.saving' })
              : intl.formatMessage({ id: 'common.save' })}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/** One routine row in the ListGrid. */
function RoutineRow({
  routine,
  busy,
  onToggle,
  onEdit,
  onRemove,
  onRunNow,
  onCancelQueued,
  authorized,
  onTrial,
  trialSupported,
}: {
  trialSupported: boolean;
  authorized: boolean;
  onTrial?: () => void;
  onCancelQueued?: () => void;
  routine: Routine;
  busy: boolean;
  onToggle: () => void;
  onEdit: () => void;
  onRemove: () => void;
  onRunNow: () => void;
}) {
  const intl = useIntl();
  const isDeliveryUncertain =
    routine.queue_substatus === 'delivery_uncertain' ||
    routine.last_delivery_reason === 'delivery_uncertain_on_restart';
  const isInterrupted =
    routine.queue_state === 'interrupted_by_restart' ||
    routine.queue_substatus === 'interrupted_by_restart';
  const isQueued = routine.queue_state === 'queued';
  const isRunning = routine.queue_state === 'running';
  const isTimedOut = routine.queue_state === 'queue_timed_out';
  const hasQueueTimes = Boolean(routine.enqueued_at || routine.started_at);
  return (
    <ListGridRow rowSize="lg" className="cursor-default py-2">
      <ListGridCell className="gap-2">
        <Clock className="size-4 shrink-0 text-muted-foreground" />
        <div className="min-w-0 space-y-1">
          <span className="block truncate text-sm font-medium text-foreground" title={routine.name || routine.id}>
            {routine.name || routine.id}
          </span>
          {authorized && <Badge variant="secondary">{intl.formatMessage({ id: 'standingSend.badge' })}</Badge>}
          {routine.creator_access_lost === true && <CreatorAccessLostBadge />}
        </div>
      </ListGridCell>
      <ListGridCell>
        <span className="truncate font-mono text-xs text-muted-foreground">
          {routine.schedule || routine.cron}{' '}{intl.formatMessage({ id: 'companyTime.zoneSuffix' }, { zone: routine.cron_timezone ?? 'UTC' })}
        </span>
      </ListGridCell>
      <ListGridCell className="gap-1.5">
        <ActorAvatar actorType="agent" size="sm" name={routine.agent_id} />
        <span className="truncate text-sm text-muted-foreground" title={routine.agent_id}>
          {routine.agent_id}
        </span>
      </ListGridCell>
      <ListGridCell className="justify-center" data-stop-row-nav>
        <Switch
          checked={routine.enabled}
          disabled={busy || routine.can_manage !== true || (!routine.enabled && routine.can_resume !== true)}
          onCheckedChange={onToggle}
          aria-label={intl.formatMessage({
            id: routine.enabled ? 'routines.pause' : 'routines.resume',
          })}
        />
      </ListGridCell>
      <ListGridCell className="min-w-0 flex-col items-start gap-1">
        {hasQueueTimes ? (
          <div className="flex flex-col gap-0.5 text-xs text-muted-foreground">
            {routine.enqueued_at && (
              <span>
                {intl.formatMessage(
                  { id: 'routines.queue.enqueuedAt' },
                  { time: timeAgo(routine.enqueued_at) },
                )}
              </span>
            )}
            {routine.started_at && (
              <span>
                {intl.formatMessage(
                  { id: 'routines.queue.startedAt' },
                  { time: timeAgo(routine.started_at) },
                )}
              </span>
            )}
          </div>
        ) : (
          <span className="text-xs text-muted-foreground">
            {routine.last_run_at ? timeAgo(routine.last_run_at) : '\u2014'}
          </span>
        )}
        {isQueued && (
          <div className="flex flex-wrap items-center gap-1">
            <Badge variant="secondary" className="bg-info/15 text-info">
              {routine.queue_position != null
                ? intl.formatMessage(
                    { id: 'routines.queue.queuedPosition' },
                    { position: routine.queue_position },
                  )
                : intl.formatMessage({ id: 'routines.queue.queued' })}
            </Badge>
            {routine.deferred_secs != null && (
              <Badge variant="secondary" className="bg-warning/15 text-warning">
                {intl.formatMessage({ id: 'routines.queue.deferredInteractive' })}
              </Badge>
            )}
          </div>
        )}
        {isRunning && (
          <Badge variant="secondary" className="bg-primary/15 text-primary">
            {intl.formatMessage({ id: 'routines.queue.running' })}
          </Badge>
        )}
        {isTimedOut && (
          <Badge variant="secondary" className="bg-warning/15 text-warning">
            {intl.formatMessage({ id: 'routines.queue.timedOut' })}
          </Badge>
        )}
        {isInterrupted && (
          <Badge variant="secondary" className="bg-destructive/15 text-destructive">
            {intl.formatMessage({ id: 'routines.queue.interrupted' })}
          </Badge>
        )}
        {isDeliveryUncertain && (
          <>
            <Badge variant="secondary" className="bg-destructive/15 text-destructive">
              {intl.formatMessage({ id: 'routines.queue.deliveryUncertain' })}
            </Badge>
            <span className="whitespace-normal text-xs text-destructive">
              {intl.formatMessage({ id: 'routines.queue.deliveryUncertainDetail' })}
            </span>
          </>
        )}
        {routine.skip_reason === 'timezone_or_interval' ? (
          <>
            <Badge variant="secondary" className="bg-warning/15 text-warning">
              {intl.formatMessage({ id: 'routines.skipped.label' })}
            </Badge>
            <span className="whitespace-normal text-xs text-muted-foreground">
              {intl.formatMessage({ id: 'routines.skipped.explanation' })}
            </span>
          </>
        ) : !isDeliveryUncertain ? (
          <>
            <span className={`text-xs ${routine.last_delivery_status === 'delivery_failed' || routine.last_delivery_status === 'delivery_refused' ? 'text-destructive' : 'text-muted-foreground'}`}>
              {intl.formatMessage({ id: `routines.delivery.${routine.last_delivery_status === 'delivered' ? 'delivered' : routine.last_delivery_status === 'delivery_failed' ? 'failed' : routine.last_delivery_status === 'delivery_refused' ? 'refused' : 'none'}` })}
            </span>
            {(routine.last_delivery_status === 'delivery_failed' || routine.last_delivery_status === 'delivery_refused') && (
              <span className="text-xs text-muted-foreground">
                {intl.formatMessage({ id: routine.last_delivery_reason === 'notification_delivery_failed'
                  ? 'routines.delivery.notificationFailed'
                  : routine.last_delivery_status === 'delivery_refused' ? 'routines.delivery.accessChanged' : 'routines.delivery.unknownReason' })}
              </span>
            )}
          </>
        ) : null}
      </ListGridCell>
      <ListGridCell className="justify-end">
        {(routine.can_manage === true || routine.can_run === true) && <DropdownMenu>
          <DropdownMenuTrigger
            render={
              <Button
                variant="ghost"
                size="icon-sm"
                aria-label={intl.formatMessage({ id: 'routines.moreActions' })}
                data-stop-row-nav
              />
            }
          >
            <MoreHorizontal />
          </DropdownMenuTrigger>
          <DropdownMenuContent>
            <DropdownMenuItem onClick={onRunNow} disabled={busy || routine.can_run !== true}>
              <FlaskConical />
              {intl.formatMessage({ id: 'routines.runNow' })}
            </DropdownMenuItem>
            {onCancelQueued && isQueued && (
              <DropdownMenuItem onClick={onCancelQueued} disabled={busy}>
                <XCircle />
                {intl.formatMessage({ id: 'routines.queue.cancelQueued' })}
              </DropdownMenuItem>
            )}
            {onTrial && <DropdownMenuItem title={!trialSupported ? intl.formatMessage({ id: 'standingSend.trialPending' }) : undefined} disabled={busy || routine.can_run !== true || !trialSupported} onClick={onTrial}><FlaskConical />{intl.formatMessage({ id: 'standingSend.trial' })}</DropdownMenuItem>}
            <DropdownMenuItem onClick={onEdit} disabled={busy || routine.can_edit !== true}>
              <Pencil />
              {intl.formatMessage({ id: 'routines.edit' })}
            </DropdownMenuItem>
            <DropdownMenuItem onClick={onToggle} disabled={busy || routine.can_manage !== true || (!routine.enabled && routine.can_resume !== true)}>
              {routine.enabled ? <Pause /> : <Play />}
              {intl.formatMessage({ id: routine.enabled ? 'routines.pause' : 'routines.resume' })}
            </DropdownMenuItem>
            <DropdownMenuItem variant="destructive" onClick={onRemove} disabled={busy || routine.can_manage !== true}>
              <Trash2 />
              {intl.formatMessage({ id: 'routines.remove' })}
            </DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>}
      </ListGridCell>
    </ListGridRow>
  );
}

/**
 * RoutinesPage (`/routines`, Zone B) — the single "例行工作" home (MDS surface).
 * A CollectionPageHeader + a Linear-style ListGrid of scheduled tasks with an
 * enable Switch and a kebab (edit / pause / delete). Create/edit is an MDS
 * Dialog reusing the same `ScheduleBuilder`. The same `cron.*` RPCs enforce
 * server-side record authorization.
 */
export function RoutinesPage() {
  const { user, bindings, deptGrants } = useAuthStore();
  const accessKey = JSON.stringify([user?.id, user?.role, deptGrants,
    bindings.map((b) => [b.agent_name, b.access_level]).sort()]);
  return <RoutinesTabs key={accessKey} />;
}

function RoutinesTabs() {
  const intl = useIntl();
  const user = useAuthStore(s => s.user);
  const grants = useAuthStore(s => s.deptGrants);
  const departmentRules = user?.role === 'manager' && grants.some(g => g.groups.includes('automation'));
  const [tab, setTab] = useUrlState('tab', 'schedules', { allowed: departmentRules ? ['schedules', 'affecting-me', 'department-rules'] as const : ['schedules', 'affecting-me'] as const });
  if (!user || user.role === 'admin') return <RoutinesContent />;
  return <Tabs variant="line" value={tab} onValueChange={v => setTab(v as typeof tab)}>
    <TabsList className="max-w-full overflow-x-auto border-b border-surface-border">
      <TabsTab value="schedules">{intl.formatMessage({ id: 'routines.tabs.schedules' })}</TabsTab>
      <TabsTab value="affecting-me">{intl.formatMessage({ id: 'routines.tabs.affectingMe' })}</TabsTab>
      {departmentRules && <TabsTab value="department-rules">{intl.formatMessage({ id: 'routines.tabs.departmentRules' })}</TabsTab>}
    </TabsList>
    {departmentRules && <TabsPanel value="department-rules" className="p-4 md:p-6"><DepartmentAutomationTab /></TabsPanel>}
    <TabsPanel value="schedules" className="pt-4"><RoutinesContent /></TabsPanel>
    <TabsPanel value="affecting-me" className="pt-4"><AffectingRulesTab /></TabsPanel>
  </Tabs>;
}

function RoutinesContent() {
  const intl = useIntl();
  const errorText = useErrorMessage();
  const connectionState = useConnectionStore((s) => s.state);
  const { user, bindings } = useAuthStore();
  const isAdmin = !user || user.role === 'admin';
  const deptGrants = useAuthStore(s => s.deptGrants);
  const departments = [...new Set(deptGrants.filter(g => g.groups.includes('schedules')).map(g => g.department))];
  const manager = !isAdmin && departments.length > 0;
  const { data: departmentAccess, error: departmentError } = useDepartmentAgents('schedules');
  const agents = useAgentsStore(s => s.agents);
  const fetchAgents = useAgentsStore(s => s.fetchAgents);
  const [department, setDepartment] = useState('');
  useEffect(() => {
    if (manager && connectionState === 'authenticated') void fetchAgents();
  }, [manager, connectionState, fetchAgents]);
  const canCreate = isAdmin || bindings.some((b) => b.access_level !== 'viewer') || departmentAccess.agents.length > 0;
  const [standing, setStanding] = useState<StandingSendList>();
  const [routines, setRoutines] = useState<Routine[]>([]);
  const [queueSummary, setQueueSummary] = useState<CronQueueSummary | null>(null);
  const filteredRoutines = manager && department ? routines.filter(r =>
    departmentAccess.agents.some(a => a.id === r.agent_id) &&
    agents.some(a => a.name === r.agent_id && a.department === department)) : routines;
  const [loading, setLoading] = useState(true);
  // A failed load must not read as "you have no routines" — that misleads the
  // user into creating duplicates (P05 Blocker, phase-4 audit).
  const [loadError, setLoadError] = useState<unknown>(null);
  const [busy, setBusy] = useState<Record<string, boolean>>({});
  // `undefined` = dialog closed; `null` = create; a Routine = edit that task.
  const [dialog, setDialog] = useState<Routine | null | undefined>(undefined);
  // Delete used to fire straight off the kebab menu with zero confirmation
  // (phase4 audit C06 Blocker) — gate it behind the shared ConfirmDialog.
  const [toRemove, setToRemove] = useState<Routine | null>(null);

  const loadStanding = useCallback(async () => {
    try { setStanding(await api.standingSend.list(isAdmin)); } catch { setStanding(undefined); }
  }, [isAdmin]);
  useEffect(() => {
    if (connectionState !== 'authenticated') { setStanding(undefined); return; }
    void loadStanding();
    const refresh = () => void loadStanding();
    const timer = window.setInterval(refresh, 30_000);
    window.addEventListener('focus', refresh);
    return () => { window.clearInterval(timer); window.removeEventListener('focus', refresh); };
  }, [connectionState, loadStanding]);
  const mailGrants = (id: string) => standing?.enabled === true && standing.readable === true
    ? (standing.grants ?? []).filter(g => g.source_kind === 'cron' && g.source_id === id && ['active', 'suspended'].includes(g.state) && Date.parse(g.expires_at) > Date.now()) : [];
  const load = useCallback(async () => {
    try {
      const res = await api.cron.list();
      setRoutines(res?.tasks ?? []);
      setQueueSummary(res?.queue_summary ?? null);
      setLoadError(null);
    } catch (e) {
      console.warn('[api]', e);
      setRoutines([]);
      setQueueSummary(null);
      setLoadError(e);
    } finally {
      setLoading(false);
    }
  }, [intl]);

  useEffect(() => {
    if (connectionState !== 'authenticated') return;
    setLoading(true);
    load();
  }, [connectionState, load]);

  // WP6 — a routine created from a channel ("每天九點幫我看信") used to land in
  // `cron_tasks.db` and stay invisible here until a manual reload, which reads
  // as "the bot ignored me". The gateway now pushes `cron.changed` for every
  // cron mutation (dashboard RPC, MCP `tasks_create` with `schedule`, agent self-scheduling);
  // refetch on it. Refetch rather than patch: the list is small and cannot
  // drift from the server's view this way.
  // A bulk edit raises one event per row, so the refetch is debounced (M4) —
  // the last event in a burst is the one whose state is worth reading.
  useEffect(() => {
    if (connectionState !== 'authenticated') return;
    const refresh = debounceTrailing(() => void load());
    const unsubscribe = client.subscribe('cron.changed', refresh);
    return () => {
      refresh.cancel();
      unsubscribe();
    };
  }, [connectionState, load]);

  // One request id per "run now" press, kept until the server answers so a
  // retry after a lost reply reconnects to the same run instead of starting
  // another one (a routine bound to a workflow requires the id).
  const runNowIds = useRef(createRequestIdKeeper());
  const runNow = useCallback(
    async (id: string, trial = false) => {
      const requestId = runNowIds.current.take(id);
      setBusy((p) => ({ ...p, [id]: true }));
      try {
        const res = await api.cron.runNow(id, requestId, trial);
        runNowIds.current.settle(id);
        toast.success(
          res?.run_status
            ? intl.formatMessage(
                { id: 'routines.runNowStatus' },
                { status: runStatusText(intl, res.run_status) },
              )
            : intl.formatMessage({ id: trial ? 'standingSend.trialStarted' : 'routines.runNowToast' }),
        );
        await load();
      } catch (e) {
        // A stated refusal ends this press; the next one is a new request.
        // A timeout or lost connection keeps the id for the retry.
        if (serverAnswered(e)) runNowIds.current.settle(id);
        // Only these exact, static admission messages are safe to surface as-is.
        const admissionMessage = e instanceof Error && [
          'Automation run limit reached (3 per schedule per 10 minutes)',
          'Automation run limit reached (10 per user per 10 minutes)',
          'Automation busy; retry after an active run finishes',
        ].includes(e.message) ? e.message : errorText(e);
        console.warn('[api]', e);
        toast.error(
          intl.formatMessage({ id: 'toast.error.actionFailed' }, { message: admissionMessage }),
        );
      } finally {
        setBusy((p) => {
          const next = { ...p };
          delete next[id];
          return next;
        });
      }
    },
    [intl, load, errorText],
  );

  const act = useCallback(
    async (id: string, fn: () => Promise<unknown>, successId: string) => {
      setBusy((p) => ({ ...p, [id]: true }));
      try {
        await fn();
        toast.success(intl.formatMessage({ id: successId }));
        await load();
      } catch (e) {
        console.warn('[api]', e);
        toast.error(
          intl.formatMessage({ id: 'toast.error.actionFailed' }, { message: errorText(e) }),
        );
      } finally {
        setBusy((p) => {
          const next = { ...p };
          delete next[id];
          return next;
        });
      }
    },
    [intl, load],
  );

  return (
    <div className="-mx-4 -mt-4 flex flex-col md:-mx-6 md:-mt-6">
      <CollectionPageHeader
        hideTrigger
        icon={Clock}
        title={intl.formatMessage({ id: 'routines.title' })}
        count={filteredRoutines.length || undefined}
        description={intl.formatMessage({ id: 'routines.subtitle' })}
        action={canCreate ? (
          <Button variant="brand" size="sm" onClick={() => setDialog(null)}>
            <Plus />
            <span className="hidden sm:inline">{intl.formatMessage({ id: 'routines.add' })}</span>
          </Button>
        ) : undefined}
      />

      {dialog !== undefined && (
        <RoutineFormDialog
          task={dialog}
          hasSendGrant={!!dialog && mailGrants(dialog.id).length > 0}
          departmentAgents={departmentAccess.agents}
          onClose={() => setDialog(undefined)}
          onSaved={async () => { await load(); await loadStanding(); }}
        />
      )}

      <div className="flex flex-1 flex-col gap-4 p-4 md:p-6">
        {isAdmin && queueSummary && (queueSummary.running_count > 0 || queueSummary.queued_count > 0) && (
          <div className="flex items-center gap-2" role="status">
            <Badge variant="secondary" className="bg-surface-secondary text-foreground">
              {intl.formatMessage(
                { id: 'routines.queue.summary' },
                {
                  running: queueSummary.running_count,
                  max: queueSummary.max_concurrent_cron || queueSummary.max_concurrent,
                  queued: queueSummary.queued_count,
                },
              )}
            </Badge>
          </div>
        )}
        {manager && <label className="w-fit space-y-1 text-sm">
          <span className="block">{intl.formatMessage({ id: 'department.filter' })}</span>
          <select className="rounded-lg border border-input bg-surface px-3 py-2 focus-visible:outline-2 focus-visible:outline-ring" value={department} onChange={e => setDepartment(e.target.value)}>
            <option value="">{intl.formatMessage({ id: 'department.all' })}</option>
            {departments.map(d => <option key={d} value={d}>{d}</option>)}
          </select>
        </label>}
        {manager && departmentError != null && <p role="status" className="text-sm text-muted-foreground">{intl.formatMessage({ id: 'department.loadFailed' })}</p>}
        {manager && departmentAccess.needs_sync.length > 0 && <p role="status" className="text-sm text-muted-foreground">
          {intl.formatMessage({ id: 'routines.department.needsSync' }, { count: departmentAccess.needs_sync.length })}
        </p>}
        {loading ? (
          <CollectionPageState state="loading" />
        ) : loadError ? (
          <ErrorState
            icon={Clock}
            error={loadError}
            onRetry={() => {
              setLoading(true);
              void load();
            }}
          />
        ) : filteredRoutines.length === 0 ? (
          <CollectionPageState
            state="empty"
            icon={Clock}
            title={intl.formatMessage({ id: 'routines.empty' })}
            description={intl.formatMessage({ id: 'routines.emptyHint' })}
            action={canCreate ? (
              <Button variant="brand" size="sm" onClick={() => setDialog(null)}>
                <Plus />
                {intl.formatMessage({ id: 'routines.add' })}
              </Button>
            ) : undefined}
          />
        ) : (
          <div className="overflow-hidden rounded-xl border border-surface-border">
            <ListGridContainer
              columns={ROUTINE_COLUMNS}
              className="!h-auto [&>[aria-hidden]]:hidden"
              header={
                <ListGridHeader>
                  <ListGridHeaderCell>{intl.formatMessage({ id: 'routines.col.name' })}</ListGridHeaderCell>
                  <ListGridHeaderCell>{intl.formatMessage({ id: 'routines.col.schedule' })}</ListGridHeaderCell>
                  <ListGridHeaderCell>{intl.formatMessage({ id: 'routines.col.agent' })}</ListGridHeaderCell>
                  <ListGridHeaderCell className="justify-center">
                    {intl.formatMessage({ id: 'routines.col.enabled' })}
                  </ListGridHeaderCell>
                  <ListGridHeaderCell>{intl.formatMessage({ id: 'routines.col.lastRun' })}</ListGridHeaderCell>
                  <ListGridHeaderCell aria-hidden />
                </ListGridHeader>
              }
            >
              {filteredRoutines.map((r) => (
                <RoutineRow
                  key={r.id}
                  routine={r}
                  trialSupported={standing?.trial_supported === true}
                  authorized={mailGrants(r.id).some(g => g.state === 'active')}
                  onTrial={standing?.enabled === true && standing.readable === true && r.can_trial === true ? () => void runNow(r.id, true) : undefined}
                  busy={!!busy[r.id]}
                  onToggle={() =>
                    act(
                      r.id,
                      () => (r.enabled ? api.cron.pause(r.id) : api.cron.resume(r.id)),
                      r.enabled ? 'routines.pausedToast' : 'routines.resumedToast',
                    )
                  }
                  onEdit={() => setDialog(r)}
                  onRemove={() => setToRemove(r)}
                  onRunNow={() => void runNow(r.id)}
                  onCancelQueued={
                    isAdmin && r.queue_state === 'queued' && r.queue_run_id
                      ? () => {
                          const runId = r.queue_run_id as string;
                          void act(
                            r.id,
                            () => api.cron.cancelQueued(runId),
                            'routines.queue.cancelledToast',
                          );
                        }
                      : undefined
                  }
                />
              ))}
            </ListGridContainer>
          </div>
        )}
      </div>

      <div className="space-y-6 px-4 pb-6 md:px-6">
        <ScheduledAssignmentsSection enabled={connectionState === 'authenticated'} isAdmin={isAdmin} accessible />
        <AutomationReminders enabled={connectionState === 'authenticated'} />
      </div>

      {toRemove && (
        <ConfirmDialog
          open
          title={intl.formatMessage({ id: 'routines.remove' })}
          message={intl.formatMessage(
            { id: 'routines.remove.confirm' },
            { name: toRemove.name || toRemove.id },
          )}
          confirmLabel={intl.formatMessage({ id: 'routines.remove' })}
          onConfirm={() => {
            const target = toRemove;
            setToRemove(null);
            void act(target.id, () => api.cron.remove(target.id), 'routines.removedToast');
          }}
          onClose={() => setToRemove(null)}
        />
      )}
    </div>
  );
}
