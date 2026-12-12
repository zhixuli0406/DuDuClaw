import { canSelectAgent, useSelectableCallableAgents } from '@/stores/callable-agents-store';
import { useSystemStore } from '@/stores/system-store';
import { useVisibleAgents } from '@/lib/data-scope';
import { chatEntryLabel } from '@/lib/task-entry-visibility';
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { useIntl } from 'react-intl';
import { useNavigate, useParams } from 'react-router';
import {
  ChevronRight,
  MessageSquare,
  Plus,
  Pause,
  Play,
  LogOut,
  RotateCcw,
  Archive,
  Settings,
  Shirt,
  Upload,
  Download,
  Trash2,
  MoreHorizontal,
  Cpu,
  Server,
  Activity,
  ListTodo,
  CheckCircle2,
  Loader2,
  Ban,
} from 'lucide-react';
import {
  api,
  type AgentDetail,
  type TaskInfo,
  type ActivityEvent,
} from '@/lib/api';
import { useAgentsStore } from '@/stores/agents-store';
import { useOpenAssign } from '@/hooks/useOpenAssign';
import { useAgentAvatarStore } from '@/stores/agent-avatar-store';
import { useConnectionStore } from '@/stores/connection-store';
import { useAgentGlyphState } from '@/stores/agent-activity-store';
import { readFileAsBase64 } from '@/lib/attachments';
import { toast } from '@/lib/toast';
import { cn } from '@/lib/utils';
import {
  PageHeader,
  Button,
  Badge,
  Empty,
  ErrorState,
  useErrorMessage,
  Card,
  CardHeader,
  CardTitle,
  CardContent,
  ActorAvatar,
  Tabs,
  TabsList,
  TabsTab,
  TabsPanel,
  DropdownMenu,
  DropdownMenuTrigger,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  Skeleton,
  CrossLink,
  type ActorStatus,
} from '@/components/mds';
import { StatusIcon } from '@/components/ui';
import { agentTaskStats, isLiveState, type AgentTaskStats } from '@/components/agent';
import { OffboardDialog } from '@/components/agent/OffboardDialog';
import { ExportProfileDialog } from '@/components/agent/ExportProfileDialog';
import { useAuthStore } from '@/stores/auth-store';
import { hasMinRole } from '@/lib/roles';
import { WardrobeDialog } from '@/components/agent/WardrobeDialog';
import { ToolPruningCard } from '@/components/agent/ToolPruningCard';
import { DelegationEffectiveCard } from '@/components/agent/DelegationEffectiveCard';
import { ComputerSessionPanel } from '@/components/agent/ComputerSessionPanel';
import { AgentFilesTab } from '@/pages/agent-files/AgentFilesTab';
import { UnsavedChangesDialog } from '@/components/agent-files/UnsavedChangesDialog';
import { AgentSourcesTab } from '@/pages/agent-sources/AgentSourcesTab';
import { AgentConnectionsTab } from '@/components/agent/AgentConnectionsTab';
import { computeMood } from '@/lib/mascot-mood';
import { toStatusKey } from '@/lib/task-status';
import { timeAgo, formatCents } from '@/lib/format';

/** 512 KB — matches the backend avatar cap (`agents.set_avatar`). */
const MAX_AVATAR_BYTES = 512 * 1024;
const AVATAR_ACCEPT = '.png,.jpg,.jpeg,.webp';
const AVATAR_MIME = new Set(['image/png', 'image/jpeg', 'image/webp']);

const TAB_IDS = ['overview', 'work', 'records', 'files', 'computer', 'sources', 'connections'] as const;
type TabId = (typeof TAB_IDS)[number];

/** Old or guessed tab paths and the tab that holds that content. */
const TAB_ALIASES: Readonly<Record<string, TabId>> = {
  'data-sources': 'sources',
  datasources: 'sources',
  knowledge: 'sources',
  documents: 'sources',
  file: 'files',
  profile: 'files',
  tasks: 'work',
  history: 'records',
  activity: 'records',
};

const MOOD_EMOJI: Record<string, string> = {
  focused: '🧐',
  relaxed: '😌',
  resting: '💤',
  offline: '😴',
};

function actorStatus(status: string, archived: boolean, live: boolean): ActorStatus {
  if (archived) return 'offline';
  if (status === 'active') return live ? 'busy' : 'online';
  if (status === 'paused') return 'busy';
  if (status === 'terminated') return 'error';
  return 'offline';
}

/**
 * AgentDetailPage (`/agents/:id/:tab`) — the Multica "員工" hero detail
 * (spec §5.3 式2). A border-bottom hero header (breadcrumb → avatar + name +
 * presence + meta) over a line-underline tab strip: 總覽 / 工作 / 紀錄. The
 * bust立繪 is gone — a plain ActorAvatar carries the identity, mood is a small
 * element inside the overview card, and per-tab content is mds-Card slim lists.
 */
export function AgentDetailPage() {
  const intl = useIntl();
  const { id } = useParams();
  const user = useAuthStore(s => s.user);
  const bindings = useAuthStore(s => s.bindings);
  const visible = useVisibleAgents();
  const isPersonal = useSystemStore(s => s.status?.edition_profile) === 'personal';
  if (user?.role !== 'admin' && !isPersonal && !visible.some(a => a.name === id)) {
    return <div role="note" className="p-6 text-sm text-muted-foreground">{intl.formatMessage({ id: 'agents.teamReadOnly' })}</div>;
  }
  // Team access is display-only; do not mount editors or memory loaders.
  if (user?.role === 'manager' && !bindings.some(b => b.agent_name === id)) {
    return <div role="note" className="p-6 text-sm text-muted-foreground">{intl.formatMessage({ id: 'agents.teamReadOnly' })}</div>;
  }
  return <AgentDetailPageContent />;
}

function AgentDetailPageContent() {
  const intl = useIntl();
  const navigate = useNavigate();
  const openAssign = useOpenAssign();
  const params = useParams();
  const id = params.id ?? '';
  const rawTab = params.tab ?? 'overview';
  const knownTab = (TAB_IDS as readonly string[]).includes(rawTab);
  const tab: TabId = knownTab ? (rawTab as TabId) : (TAB_ALIASES[rawTab.toLowerCase()] ?? 'overview');
  // An unknown tab path lands on the closest real tab and the address bar says so
  // (it used to show the overview under a URL that named something else).
  useEffect(() => {
    if (id && params.tab && !knownTab) {
      navigate(`/agents/${encodeURIComponent(id)}${tab === 'overview' ? '' : `/${tab}`}`, { replace: true });
    }
  }, [id, params.tab, knownTab, tab, navigate]);

  const errorText = useErrorMessage();
  const connectionState = useConnectionStore((s) => s.state);
  const { pauseAgent, resumeAgent, archiveAgent, unarchiveAgent, fetchAgents } = useAgentsStore();
  const agentsForHandoff = useVisibleAgents(false);
  const setAvatarCache = useAgentAvatarStore((s) => s.set);

  const [detail, setDetail] = useState<AgentDetail | null>(null);
  // A failed inspect used to fire a toast and leave the page in the same
  // "not found" state as a deleted staff member (P05, phase-4 audit).
  const [loadError, setLoadError] = useState<unknown>(null);
  const [tasks, setTasks] = useState<TaskInfo[] | null>(null);
  const [activities, setActivities] = useState<ActivityEvent[] | null>(null);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [showOffboard, setShowOffboard] = useState(false);
  const [showWardrobe, setShowWardrobe] = useState(false);
  const [showExport, setShowExport] = useState(false);
  const canExport = hasMinRole(useAuthStore((s) => s.user?.role), 'manager');
  const [avatarBusy, setAvatarBusy] = useState(false);
  const avatarFileRef = useRef<HTMLInputElement>(null);

  const glyph = useAgentGlyphState(id, detail?.status);
  const live = isLiveState(glyph);

  const loadDetail = useCallback(async () => {
    setLoading(true);
    try {
      const d = await api.agents.inspect(id);
      setDetail(d);
      setLoadError(null);
      setAvatarCache(id, d.avatar ?? null);
    } catch (e) {
      console.warn('[api]', e);
      setLoadError(e);
    } finally {
      setLoading(false);
    }
  }, [id, setAvatarCache]);

  useEffect(() => {
    if (connectionState !== 'authenticated' || !id) return;
    loadDetail();
  }, [connectionState, id, loadDetail]);

  // Tasks power the win tally + the 工作 tab.
  useEffect(() => {
    if (connectionState !== 'authenticated' || !id) return;
    api.tasks
      .list({ agent_id: id })
      .then((r) => setTasks(r?.tasks ?? []))
      .catch((e) => {
        console.warn('[api]', e);
        setTasks([]);
      });
  }, [connectionState, id]);

  // Activity ledger (總覽 live tail + 紀錄 tab). Loaded lazily on first need.
  useEffect(() => {
    if (connectionState !== 'authenticated' || !id) return;
    if ((tab === 'overview' || tab === 'records') && activities === null) {
      api.activity
        .list({ agent_id: id, limit: 50 })
        .then((r) => setActivities(r?.events ?? []))
        .catch((e) => {
          console.warn('[api]', e);
          toast.error(intl.formatMessage({ id: 'toast.error.loadFailed' }, { message: errorText(e) }));
          setActivities([]);
        });
    }
  }, [tab, connectionState, id, activities, intl]);

  // Roster (for the handoff target picker).
  useEffect(() => {
    if (connectionState === 'authenticated') fetchAgents();
  }, [connectionState, fetchAgents]);

  // The 設定檔 tab reports an unsaved edit; leaving the tab asks first.
  const filesDirtyRef = useRef(false);
  const onFilesDirty = useCallback((dirty: boolean) => {
    filesDirtyRef.current = dirty;
  }, []);
  const [leaveToTab, setLeaveToTab] = useState<string | null>(null);
  const goTab = (next: string) => navigate(`/agents/${encodeURIComponent(id)}/${next}`);
  const setTab = (next: string) => {
    if (tab === 'files' && next !== 'files' && filesDirtyRef.current) {
      setLeaveToTab(next);
      return;
    }
    goTab(next);
  };

  useSelectableCallableAgents();

  const lifecycleAction = useCallback(
    async (fn: () => Promise<void>, successId: string) => {
      if (!canSelectAgent(id)) return;
      setBusy(true);
      try {
        await fn();
        toast.success(intl.formatMessage({ id: successId }, { name: detail?.display_name ?? id }));
        await loadDetail();
      } catch (e) {
        // Reachable at last: `pauseAgent`/`resumeAgent` used to swallow their
        // own errors and resolve, so this page toasted "已讓他休息" for calls
        // that never landed (P05 Blocker, phase-4 audit).
        toast.error(intl.formatMessage({ id: 'toast.error.actionFailed' }, { message: errorText(e) }));
      } finally {
        setBusy(false);
      }
    },
    [detail, id, intl, loadDetail, errorText],
  );

  const handleAvatarFile = useCallback(
    async (file: File) => {
      if (!AVATAR_MIME.has(file.type)) {
        toast.error(intl.formatMessage({ id: 'agents.avatar.badType' }));
        return;
      }
      if (file.size > MAX_AVATAR_BYTES) {
        toast.error(intl.formatMessage({ id: 'agents.avatar.tooLarge' }));
        return;
      }
      setAvatarBusy(true);
      try {
        const b64 = await readFileAsBase64(file);
        const dataUri = `data:${file.type};base64,${b64}`;
        if (!canSelectAgent(id)) return;
        await api.agents.setAvatar(id, dataUri);
        setAvatarCache(id, dataUri);
        setDetail((d) => (d ? { ...d, avatar: dataUri, has_avatar: true } : d));
        toast.success(intl.formatMessage({ id: 'agents.avatar.saved' }));
      } catch (e) {
        toast.error(intl.formatMessage({ id: 'toast.error.saveFailed' }, { message: errorText(e) }));
      } finally {
        setAvatarBusy(false);
      }
    },
    [id, intl, setAvatarCache],
  );

  const handleAvatarClear = useCallback(async () => {
    setAvatarBusy(true);
    try {
      if (!canSelectAgent(id)) return;
      await api.agents.clearAvatar(id);
      setAvatarCache(id, null);
      setDetail((d) => (d ? { ...d, avatar: null, has_avatar: false } : d));
      toast.success(intl.formatMessage({ id: 'agents.avatar.removed' }));
    } catch (e) {
      toast.error(intl.formatMessage({ id: 'toast.error.saveFailed' }, { message: errorText(e) }));
    } finally {
      setAvatarBusy(false);
    }
  }, [id, intl, setAvatarCache]);

  const stats = useMemo(() => agentTaskStats(tasks ?? [], id), [tasks, id]);

  if (loading && !detail) {
    return (
      <div className="-mx-4 -mt-4 flex flex-col md:-mx-6 md:-mt-6">
        <PageHeader hideTrigger>
          <Skeleton className="h-4 w-40" />
        </PageHeader>
        <div className="mx-auto w-full max-w-[1440px] space-y-4 p-4 sm:p-6">
          <Skeleton className="h-24 w-full" />
          <Skeleton className="h-64 w-full" />
        </div>
      </div>
    );
  }

  if (!detail) {
    return (
      <div className="-mx-4 -mt-4 flex flex-col md:-mx-6 md:-mt-6">
        <PageHeader hideTrigger>
          <button
            onClick={() => navigate('/agents')}
            className="text-sm text-muted-foreground hover:text-foreground"
          >
            {intl.formatMessage({ id: 'nav.agents' })}
          </button>
        </PageHeader>
        {loadError != null ? (
          <ErrorState
            icon={ListTodo}
            error={loadError}
            onRetry={() => void loadDetail()}
            action={
              <Button variant="outline" size="sm" onClick={() => navigate('/agents')}>
                {intl.formatMessage({ id: 'agentDetail.back' })}
              </Button>
            }
          />
        ) : (
          <Empty
            icon={ListTodo}
            title={intl.formatMessage({ id: 'agentDetail.notFound' })}
            action={
              <Button variant="outline" size="sm" onClick={() => navigate('/agents')}>
                {intl.formatMessage({ id: 'agentDetail.back' })}
              </Button>
            }
          />
        )}
      </div>
    );
  }

  const archived = !!detail.archived;
  const isMain = detail.role === 'main';
  const roleTitle = detail.role
    ? intl.formatMessage({ id: `agents.role.${detail.role}` })
    : detail.name;

  // Mood — an honest one-member-company projection (display only).
  const moodKey =
    detail.status === 'paused'
      ? 'resting'
      : detail.status === 'terminated'
        ? 'offline'
        : computeMood({ total: 1, active: live ? 1 : 0, error: 0, inbox: 0 });

  return (
    <div className="-mx-4 -mt-4 flex flex-col md:-mx-6 md:-mt-6">
      {/* Hero header (spec §5.3 式2). */}
      <div className="border-b border-surface-border px-4 pt-3 pb-5 sm:px-6">
        <div className="mx-auto w-full max-w-[1440px]">
          {/* Breadcrumb */}
          <nav className="mb-3 flex items-center gap-1 text-xs text-muted-foreground">
            <button onClick={() => navigate('/agents')} className="hover:text-foreground">
              {intl.formatMessage({ id: 'nav.agents' })}
            </button>
            <ChevronRight className="size-3" />
            <span className="truncate text-foreground">{detail.display_name}</span>
          </nav>

          <div className="flex flex-col gap-4 sm:flex-row sm:items-start sm:justify-between">
            <div className="flex min-w-0 items-start gap-4">
              <ActorAvatar
                actorType="agent"
                agentId={detail.name}
                size="2xl"
                name={detail.display_name}
                src={detail.avatar ?? undefined}
                showStatusDot
                status={actorStatus(detail.status, archived, live)}
                className="ring-1"
              />
              <div className="min-w-0 space-y-1.5">
                <div className="flex flex-wrap items-center gap-2">
                  <h1 className="truncate text-xl font-semibold tracking-tight text-foreground sm:text-2xl">
                    {detail.display_name}
                  </h1>
                  <Badge
                    variant={
                      archived ? 'secondary' : detail.status === 'active' ? 'default' : 'secondary'
                    }
                  >
                    {intl.formatMessage({ id: `status.${archived ? 'archived' : detail.status}` })}
                  </Badge>
                </div>
                <p className="max-w-2xl truncate text-sm text-muted-foreground">
                  {roleTitle}
                  {detail.department ? ` · ${detail.department}` : ''}
                </p>
                {/* Meta row */}
                <div className="flex flex-wrap items-center gap-x-4 gap-y-1 pt-0.5 text-xs text-muted-foreground">
                  {detail.model?.preferred && (
                    <span className="inline-flex items-center gap-1">
                      <Cpu className="size-3" />
                      <span className="font-mono">{detail.model.preferred}</span>
                    </span>
                  )}
                  {detail.model?.api_mode && (
                    <span className="inline-flex items-center gap-1">
                      <Server className="size-3" />
                      {intl.formatMessage({ id: `agents.apiMode.${detail.model.api_mode}` })}
                    </span>
                  )}
                </div>
              </div>
            </div>

            {/* Actions */}
            <div className="flex shrink-0 items-center gap-2">
              <Button
                variant="outline"
                size="sm"
                onClick={() => { if (canSelectAgent(id)) navigate(`/chat?agent=${encodeURIComponent(id)}`); }}
              >
                <MessageSquare />
                {intl.formatMessage({ id: 'agentDetail.action.chat' })}
              </Button>
              <Button
                variant="brand"
                size="sm"
                onClick={() => openAssign({ agentId: id })}
              >
                <Plus />
                {intl.formatMessage({ id: chatEntryLabel('agentDetail.action.delegate') })}
              </Button>
              <input
                ref={avatarFileRef}
                type="file"
                accept={AVATAR_ACCEPT}
                className="hidden"
                onChange={(e) => {
                  const f = e.target.files?.[0];
                  if (f) void handleAvatarFile(f);
                  e.target.value = '';
                }}
              />
              <DropdownMenu>
                <DropdownMenuTrigger
                  render={
                    <Button
                      variant="ghost"
                      size="icon-sm"
                      aria-label={intl.formatMessage({ id: 'agentDetail.more' })}
                    />
                  }
                >
                  <MoreHorizontal />
                </DropdownMenuTrigger>
                <DropdownMenuContent>
                  {!archived &&
                    (detail.status === 'active' ? (
                      <DropdownMenuItem
                        disabled={busy}
                        onClick={() => lifecycleAction(() => pauseAgent(id), 'agentDetail.rested')}
                      >
                        <Pause />
                        {intl.formatMessage({ id: 'agentDetail.rest' })}
                      </DropdownMenuItem>
                    ) : (
                      <DropdownMenuItem
                        disabled={busy}
                        onClick={() => lifecycleAction(() => resumeAgent(id), 'agentDetail.resumed')}
                      >
                        <Play />
                        {intl.formatMessage({ id: 'agentDetail.resume' })}
                      </DropdownMenuItem>
                    ))}
                  <DropdownMenuItem onClick={() => setShowWardrobe(true)}>
                    <Shirt />
                    {intl.formatMessage({ id: 'wardrobe.open' })}
                  </DropdownMenuItem>
                  <DropdownMenuItem disabled={avatarBusy} onClick={() => avatarFileRef.current?.click()}>
                    <Upload />
                    {intl.formatMessage({ id: 'agents.avatar.upload' })}
                  </DropdownMenuItem>
                  {detail.has_avatar && (
                    <DropdownMenuItem disabled={avatarBusy} onClick={handleAvatarClear}>
                      <Trash2 />
                      {intl.formatMessage({ id: 'agents.avatar.remove' })}
                    </DropdownMenuItem>
                  )}
                  {canExport && (
                    <DropdownMenuItem onClick={() => setShowExport(true)}>
                      <Download />
                      {intl.formatMessage({ id: 'agentProfile.export.title' })}
                    </DropdownMenuItem>
                  )}
                  <DropdownMenuSeparator />
                  <DropdownMenuItem onClick={() => navigate(`/agents/${encodeURIComponent(id)}/edit`)}>
                    <Settings />
                    {intl.formatMessage({ id: 'agentDetail.editFull' })}
                  </DropdownMenuItem>
                  {archived ? (
                    <DropdownMenuItem
                      disabled={busy}
                      onClick={() => lifecycleAction(() => unarchiveAgent(id), 'agents.unarchive.done')}
                    >
                      <RotateCcw />
                      {intl.formatMessage({ id: 'agents.unarchive' })}
                    </DropdownMenuItem>
                  ) : (
                    !isMain && (
                      <>
                        <DropdownMenuItem
                          disabled={busy}
                          onClick={() => lifecycleAction(() => archiveAgent(id), 'agents.archive.done')}
                        >
                          <Archive />
                          {intl.formatMessage({ id: 'agents.archive' })}
                        </DropdownMenuItem>
                        <DropdownMenuItem variant="destructive" onClick={() => setShowOffboard(true)}>
                          <LogOut />
                          {intl.formatMessage({ id: 'agentDetail.dismiss' })}
                        </DropdownMenuItem>
                      </>
                    )
                  )}
                </DropdownMenuContent>
              </DropdownMenu>
            </div>
          </div>
        </div>
      </div>

      {/* Archived banner */}
      {archived && (
        <div className="flex flex-wrap items-center justify-between gap-3 border-b border-surface-border bg-muted/50 px-4 py-2 sm:px-6">
          <span className="text-sm text-muted-foreground">
            {intl.formatMessage({ id: 'agents.archived.notice' }, { name: detail.display_name })}
          </span>
          <Button
            variant="outline"
            size="sm"
            disabled={busy}
            onClick={() => lifecycleAction(() => unarchiveAgent(id), 'agents.unarchive.done')}
          >
            <RotateCcw />
            {intl.formatMessage({ id: 'agents.unarchive' })}
          </Button>
        </div>
      )}

      {/* Tab strip (line underline). */}
      <Tabs value={tab} onValueChange={(v) => setTab(String(v))} variant="line" className="gap-0">
        <div className="border-b border-surface-border px-4 sm:px-6">
          <div className="mx-auto w-full max-w-[1440px]">
            <TabsList className="h-11">
              <TabsTab value="overview">{intl.formatMessage({ id: 'agentDetail.tab.overview' })}</TabsTab>
              <TabsTab value="work">{intl.formatMessage({ id: 'agentDetail.tab.work' })}</TabsTab>
              <TabsTab value="records">{intl.formatMessage({ id: 'agentDetail.tab.records' })}</TabsTab>
              <TabsTab value="files">{intl.formatMessage({ id: 'agentDetail.tab.files' })}</TabsTab>
              {(detail.capabilities?.computer_use || tab === 'computer') && (
                <TabsTab value="computer">{intl.formatMessage({ id: 'agentDetail.tab.computer' })}</TabsTab>
              )}
              <TabsTab value="sources">{intl.formatMessage({ id: 'agentDetail.tab.sources' })}</TabsTab>
              <TabsTab value="connections">{intl.formatMessage({ id: 'agentDetail.tab.connections' })}</TabsTab>
            </TabsList>
          </div>
        </div>

        <TabsPanel value="overview">
          <OverviewTab
            detail={detail}
            stats={stats}
            activities={activities}
            live={live}
            moodKey={moodKey}
          />
        </TabsPanel>
        <TabsPanel value="work">
          <WorkTab tasks={tasks} onOpen={(taskId) => navigate(`/tasks/${taskId}`)} />
        </TabsPanel>
        <TabsPanel value="records">
          <RecordsTab activities={activities} />
        </TabsPanel>
        <TabsPanel value="files">
          {tab === 'files' && (
            <div className="mx-auto w-full max-w-[1440px] p-4 sm:p-6">
              <AgentFilesTab key={id} agentId={id} onDirtyChange={onFilesDirty} />
            </div>
          )}
        </TabsPanel>
        <TabsPanel value="computer">
          {tab === 'computer' && <ComputerSessionPanel agentId={id} />}
        </TabsPanel>
        <TabsPanel value="connections">
          {tab === 'connections' && (
            <div className="mx-auto w-full max-w-[1440px] p-4 sm:p-6">
              <AgentConnectionsTab key={id} agentId={id} />
            </div>
          )}
        </TabsPanel>
        <TabsPanel value="sources">
          {tab === 'sources' && (
            <div className="mx-auto w-full max-w-[1440px] p-4 sm:p-6">
              <AgentSourcesTab key={id} agentId={id} agentName={detail.display_name || id} />
            </div>
          )}
        </TabsPanel>
      </Tabs>
      <UnsavedChangesDialog
        open={leaveToTab !== null}
        onStay={() => setLeaveToTab(null)}
        onDiscard={() => {
          const next = leaveToTab;
          setLeaveToTab(null);
          filesDirtyRef.current = false;
          if (next) goTab(next);
        }}
      />

      <OffboardDialog
        open={showOffboard}
        agent={detail}
        candidates={agentsForHandoff.filter((a) => a.name !== id && !a.archived)}
        busy={busy}
        onClose={() => setShowOffboard(false)}
        onDone={() => {
          setShowOffboard(false);
          navigate('/agents');
        }}
      />

      {showExport && <ExportProfileDialog agentId={id} onClose={() => setShowExport(false)} />}
      {showWardrobe && (
        <WardrobeDialog
          agentId={detail.name}
          displayName={detail.display_name}
          outfit={detail.outfit ?? null}
          onClose={() => setShowWardrobe(false)}
          onSaved={() => {
            void loadDetail();
            void fetchAgents();
          }}
        />
      )}
    </div>
  );
}

// ── Overview ────────────────────────────────────────────────
function OverviewTab({
  detail,
  stats,
  activities,
  live,
  moodKey,
}: {
  detail: AgentDetail;
  stats: AgentTaskStats;
  activities: ReadonlyArray<ActivityEvent> | null;
  live: boolean;
  moodKey: string;
}) {
  const intl = useIntl();
  const navigate = useNavigate();
  return (
    <div className="mx-auto w-full max-w-[1440px] p-4 sm:p-6">
      <div className="grid gap-6 xl:grid-cols-[minmax(0,1fr)_320px]">
        {/* Left: mood + tally + live tail. */}
        <div className="space-y-6">
          {/* Mood (small element, no bust). */}
          <Card data-size="sm">
            <CardContent className="flex items-center gap-3">
              <span className="text-2xl" aria-hidden="true">
                {MOOD_EMOJI[moodKey] ?? '😌'}
              </span>
              <p className="text-sm text-foreground">
                {intl.formatMessage({ id: `agentDetail.mood.${moodKey}` })}
              </p>
            </CardContent>
          </Card>

          {/* Win tally. */}
          <div className="grid grid-cols-3 gap-3">
            <StatTile icon={CheckCircle2} tone="text-success" value={stats.done} label={intl.formatMessage({ id: 'agentDetail.stats.done' })} />
            <StatTile icon={Loader2} tone="text-info" value={stats.inProgress} label={intl.formatMessage({ id: 'agentDetail.stats.inProgress' })} />
            <StatTile icon={Ban} tone="text-destructive" value={stats.blocked} label={intl.formatMessage({ id: 'agentDetail.stats.blocked' })} />
          </div>

          <ToolPruningCard key={detail.name} agentId={detail.name} />

          {/* RM-137: the delegation the gateway applies to this employee (read-only). */}
          <DelegationEffectiveCard agentId={detail.name} />

          {/* Live activity tail. */}
          <Card>
            <CardHeader>
              <CardTitle className="flex items-center gap-2 text-sm">
                {intl.formatMessage({ id: 'agentDetail.live.title' })}
                {live && <span className="size-1.5 rounded-full bg-success" />}
              </CardTitle>
            </CardHeader>
            <CardContent>
              {activities === null ? (
                <ActivitySkeleton />
              ) : activities.length === 0 ? (
                <Empty icon={Activity} variant="dashed" title={intl.formatMessage({ id: 'agentDetail.live.empty' })} />
              ) : (
                <ul className="space-y-1.5">
                  {activities.slice(0, 6).map((ev) => (
                    <li key={ev.id} className="flex items-baseline gap-2 text-sm">
                      <span className="shrink-0 font-mono text-xs tabular-nums text-muted-foreground">
                        {timeAgo(ev.timestamp)}
                      </span>
                      <span className="min-w-0 flex-1 truncate text-foreground">{ev.summary}</span>
                    </li>
                  ))}
                </ul>
              )}
            </CardContent>
          </Card>
        </div>

        {/* Right: summary property rows. */}
        <Card className="h-fit">
          <CardHeader>
            <CardTitle className="text-sm">{intl.formatMessage({ id: 'agentDetail.summary.title' })}</CardTitle>
          </CardHeader>
          <CardContent className="divide-y divide-surface-border">
            <PropertyRow label={intl.formatMessage({ id: 'agents.inspect.status' })}>
              {intl.formatMessage({ id: `status.${detail.archived ? 'archived' : detail.status}` })}
            </PropertyRow>
            {/* X03 (UX audit §3.3): 模型/執行環境 used to be dead text with no
                route to the 腦袋與引擎 tab that actually sets them — bring the
                same "value opens its own edit tab" affordance the budget row
                below already established, via the shared CrossLink primitive. */}
            <PropertyRow label={intl.formatMessage({ id: 'agentDetail.field.model' })}>
              <CrossLink
                label={detail.model?.preferred || '—'}
                onClick={() => navigate(`/agents/${encodeURIComponent(detail.name)}/edit?tab=brain`)}
              />
            </PropertyRow>
            <PropertyRow label={intl.formatMessage({ id: 'agentDetail.summary.runtime' })}>
              <CrossLink
                label={
                  detail.model?.api_mode
                    ? intl.formatMessage({ id: `agents.apiMode.${detail.model.api_mode}` })
                    : '—'
                }
                onClick={() => navigate(`/agents/${encodeURIComponent(detail.name)}/edit?tab=brain`)}
              />
            </PropertyRow>
            <PropertyRow label={intl.formatMessage({ id: 'agentDetail.field.skills' })}>
              <span className="font-mono tabular-nums">{detail.skills?.length ?? 0}</span>
            </PropertyRow>
            {detail.department && (
              <PropertyRow label={intl.formatMessage({ id: 'agents.department.label' })}>
                {detail.department}
              </PropertyRow>
            )}
            {/* R-EDIT-SOURCE (§2-2): the spend/limit pair used to be dead text
                on a page with no route to the field that sets it. It now opens
                the staff member's own budget settings. */}
            <PropertyRow label={intl.formatMessage({ id: 'agentDetail.overview.budget' })}>
              <button
                type="button"
                onClick={() => navigate(`/agents/${encodeURIComponent(detail.name)}/edit?tab=budget`)}
                className="inline-flex items-center gap-1 font-mono text-xs tabular-nums text-foreground underline-offset-2 transition-colors hover:text-brand hover:underline"
                title={intl.formatMessage({ id: 'agentDetail.overview.budget.edit' })}
              >
                {formatCents(detail.budget?.spent_cents)} / {formatCents(detail.budget?.monthly_limit_cents)}
                <ChevronRight className="size-3" />
              </button>
            </PropertyRow>
            {/* X03: 心跳 mirrors [heartbeat] in agent.toml — the switch itself
                lives on the 自動化 tab. */}
            <PropertyRow label={intl.formatMessage({ id: 'agentDetail.field.heartbeat' })}>
              <CrossLink
                label={
                  detail.heartbeat?.enabled
                    ? intl.formatMessage({ id: 'common.enabled' })
                    : intl.formatMessage({ id: 'common.disabled' })
                }
                onClick={() => navigate(`/agents/${encodeURIComponent(detail.name)}/edit?tab=automation`)}
              />
            </PropertyRow>
            {/* Evolution v3: runtime-true GVU toggle (agent.toml `[evolution]
                gvu_enabled`, WP0.1 — not the struct default). Full diagnostics
                (stagnation/telemetry/playbook) live on the 記憶 › 自主學習 tab;
                this is just the at-a-glance state on the staff member's own card.
                X03: the on/off badge itself carries meaningful color, so it
                stays a Badge rather than becoming CrossLink's plain-text label
                — a quiet CrossLink sits beside it to reach the 自動化 tab
                (same tab as 心跳, above) where gvu_enabled actually lives. */}
            <PropertyRow label={intl.formatMessage({ id: 'agentDetail.field.evolution' })}>
              <span className="inline-flex items-center gap-2">
                <Badge
                  variant="secondary"
                  className={detail.evolution?.gvu_enabled ? 'bg-success/15 text-success' : undefined}
                >
                  {detail.evolution?.gvu_enabled
                    ? intl.formatMessage({ id: 'common.enabled' })
                    : intl.formatMessage({ id: 'common.disabled' })}
                </Badge>
                <CrossLink
                  label={intl.formatMessage({ id: 'crosslink.agentDetail.editLink' })}
                  onClick={() => navigate(`/agents/${encodeURIComponent(detail.name)}/edit?tab=automation`)}
                />
              </span>
            </PropertyRow>
          </CardContent>
        </Card>
      </div>
    </div>
  );
}

// ── Work (task list) ────────────────────────────────────────
function WorkTab({
  tasks,
  onOpen,
}: {
  tasks: ReadonlyArray<TaskInfo> | null;
  onOpen: (taskId: string) => void;
}) {
  const intl = useIntl();
  const rows = useMemo(
    () =>
      [...(tasks ?? [])].sort(
        (a, b) => new Date(b.updated_at).getTime() - new Date(a.updated_at).getTime(),
      ),
    [tasks],
  );

  return (
    <div className="mx-auto w-full max-w-[1440px] p-4 sm:p-6">
      {tasks === null ? (
        <ActivitySkeleton />
      ) : rows.length === 0 ? (
        <Empty icon={ListTodo} title={intl.formatMessage({ id: 'agentDetail.work.empty' })} />
      ) : (
        <ul className="overflow-hidden rounded-xl border border-surface-border bg-surface">
          {rows.map((t) => (
            <li
              key={t.id}
              onClick={() => onOpen(t.id)}
              className="flex h-9 cursor-pointer items-center gap-2.5 border-b border-surface-border px-4 text-sm transition-colors last:border-b-0 hover:bg-surface-hover"
            >
              <StatusIcon status={toStatusKey(t.status)} size="sm" />
              <span className="min-w-0 flex-1 truncate text-foreground">{t.title}</span>
              <span className="shrink-0 font-mono text-xs tabular-nums text-muted-foreground">
                {timeAgo(t.updated_at)}
              </span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

// ── Records (activity ledger) ───────────────────────────────
function RecordsTab({ activities }: { activities: ReadonlyArray<ActivityEvent> | null }) {
  const intl = useIntl();
  return (
    <div className="mx-auto w-full max-w-[1440px] p-4 sm:p-6">
      {activities === null ? (
        <ActivitySkeleton />
      ) : activities.length === 0 ? (
        <Empty icon={Activity} title={intl.formatMessage({ id: 'agentDetail.records.empty' })} />
      ) : (
        <ul className="overflow-hidden rounded-xl border border-surface-border bg-surface">
          {activities.map((ev) => (
            <li
              key={ev.id}
              className="flex h-9 items-center gap-2.5 border-b border-surface-border px-4 text-sm last:border-b-0"
            >
              <span className="min-w-0 flex-1 truncate text-foreground">{ev.summary}</span>
              <span className="shrink-0 font-mono text-xs tabular-nums text-muted-foreground">
                {timeAgo(ev.timestamp)}
              </span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

// ── Small pieces ────────────────────────────────────────────
function PropertyRow({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-3 py-2.5 first:pt-0 last:pb-0">
      <dt className="shrink-0 text-xs text-muted-foreground">{label}</dt>
      <dd className="min-w-0 truncate text-right text-sm text-foreground">{children}</dd>
    </div>
  );
}

function StatTile({
  icon: Icon,
  tone,
  value,
  label,
}: {
  icon: React.ComponentType<{ className?: string }>;
  tone: string;
  value: number;
  label: string;
}) {
  return (
    <Card data-size="sm">
      <CardContent className="flex flex-col items-center gap-1 text-center">
        <Icon className={cn('size-5', tone)} />
        <span className="text-2xl font-semibold tabular-nums text-foreground">{value}</span>
        <span className="text-xs text-muted-foreground">{label}</span>
      </CardContent>
    </Card>
  );
}

function ActivitySkeleton() {
  return (
    <div className="space-y-2">
      {Array.from({ length: 3 }).map((_, i) => (
        <Skeleton key={i} className="h-8 w-full" />
      ))}
    </div>
  );
}
