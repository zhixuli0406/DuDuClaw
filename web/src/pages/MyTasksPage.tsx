import { useEffect, useState } from 'react';
import { useIntl } from 'react-intl';
import { Link, Navigate, useNavigate } from 'react-router';
import { ListChecks, RefreshCw } from 'lucide-react';
import { api, type TaskInfo } from '@/lib/api';
import { useTaskEntriesVisible } from '@/lib/task-entry-visibility';
import { formatError } from '@/lib/toast';
import { timeAgo } from '@/lib/format';
import { useAgentsStore } from '@/stores/agents-store';
import { useAuthStore } from '@/stores/auth-store';
import { useConnectionStore } from '@/stores/connection-store';
import { useConversationsStore } from '@/stores/conversations-store';
import { Badge, Button, PageHeader, Spinner, Tabs, TabsList, TabsTab, TabsPanel } from '@/components/mds';

type TaskTab = 'active' | 'waiting' | 'finished';
const TABS: TaskTab[] = ['active', 'waiting', 'finished'];
const PAGE_SIZE = 20;

function taskTab(task: TaskInfo): TaskTab {
  if (task.status === 'needs_human' || task.status === 'pending_approval') return 'waiting';
  if (['done', 'cancelled', 'failed', 'blocked'].includes(task.status)) return 'finished';
  return 'active';
}

export function MyTasksPage() {
  const enabled = useTaskEntriesVisible();
  return enabled ? <MyTasksContent /> : <Navigate to="/chat" replace />;
}

function MyTasksContent() {
  const intl = useIntl();
  const navigate = useNavigate();
  const agents = useAgentsStore(s => s.agents);
  const userId = useAuthStore(s => s.user?.id);
  const connection = useConnectionStore(s => s.state);
  const [tab, setTab] = useState<TaskTab>('active');
  const [revision, setRevision] = useState(0);
  const [visible, setVisible] = useState(PAGE_SIZE);
  const [result, setResult] = useState<{ owner: string; tasks: TaskInfo[] } | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [opening, setOpening] = useState<string | null>(null);
  const [openError, setOpenError] = useState<string | null>(null);
  const t = (id: string) => intl.formatMessage({ id });

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    setResult(null);
    setOpenError(null);
    if (!userId || connection !== 'authenticated') return;
    void (async () => {
      try {
        const tasks: TaskInfo[] = [];
        // Read every server page before grouping: a fixed active-task cap
        // silently loses older waiting/finished tasks and gives false counts.
        let offset = 0;
        while (!cancelled) {
          const page = await api.tasks.listPage({ on_behalf_of: 'me', goal_mode: true, archived: false, limit: 200, offset });
          tasks.push(...page.tasks.filter(task => task.kind !== 'discovery'));
          offset += page.tasks.length;
          if (offset >= page.total) break;
          if (page.tasks.length === 0) throw new Error('incomplete task page');
        }
        if (!cancelled) setResult({ owner: userId, tasks: [...new Map(tasks.map(task => [task.id, task])).values()] });
      } catch (e) {
        if (!cancelled) setError(formatError(e));
      } finally {
        if (!cancelled) setLoading(false);
      }
    })();
    return () => { cancelled = true; };
  }, [userId, connection, revision]);

  const tasks = result && result.owner === userId ? result.tasks : [];
  const busy = loading || !userId || connection !== 'authenticated';
  const openChat = async (task: TaskInfo) => {
    if (!task.source_chat_session || opening) return;
    setOpening(task.id);
    setOpenError(null);
    try {
      const opened = await useConversationsStore.getState().resume({
        session_id: task.source_chat_session, agent_id: task.assigned_to, channel: 'webchat',
        title: task.title, last_active: task.updated_at, turns: 0, tokens: 0,
      });
      if (useAuthStore.getState().user?.id !== userId) return;
      if (opened) navigate('/chat', { state: { focusTaskId: task.id } });
      else setOpenError(t('myTasks.chatError'));
    } catch (e) {
      setOpenError(formatError(e));
    } finally {
      setOpening(null);
    }
  };

  return <div className="flex min-h-0 min-w-0 flex-1 flex-col">
    <PageHeader><ListChecks className="size-4" aria-hidden="true" /><h1 className="text-sm font-medium">{t('nav.myTasks')}</h1>
      <Button variant="ghost" className="ml-auto min-h-11" disabled={busy} onClick={() => setRevision(n => n + 1)} aria-label={t('myTasks.refresh')}><RefreshCw /></Button>
    </PageHeader>
    <div className="min-w-0 overflow-y-auto p-4 sm:p-6">
      <p className="mb-4 text-sm text-muted-foreground">{t('myTasks.description')}</p>
      <Tabs variant="line" value={tab} onValueChange={value => { setTab(value as TaskTab); setVisible(PAGE_SIZE); }}>
        <div className="overflow-x-auto pb-2"><TabsList aria-label={t('nav.myTasks')} className="w-max min-w-full border-b border-border">
          {TABS.map(key => <TabsTab key={key} value={key} className="min-h-11 shrink-0 px-3" aria-label={intl.formatMessage({ id: 'myTasks.tabCount' }, { tab: t(`myTasks.${key}`), count: tasks.filter(task => taskTab(task) === key).length })}>
            {t(`myTasks.${key}`)}{!busy && !error && <Badge variant="secondary" className="font-mono tabular-nums">{tasks.filter(task => taskTab(task) === key).length}</Badge>}
          </TabsTab>)}
        </TabsList></div>
        {TABS.map(key => {
          const rows = tasks.filter(task => taskTab(task) === key);
          return <TabsPanel key={key} value={key}>
            {busy ? <div role="status" className="flex items-center gap-2 py-8 text-sm text-muted-foreground"><Spinner aria-hidden="true" />{t('myTasks.loading')}</div>
              : error ? <div role="alert" className="flex flex-wrap items-center gap-3 py-8 text-sm"><span>{t('myTasks.loadError')}</span><Button variant="outline" className="min-h-11" onClick={() => setRevision(n => n + 1)}>{t('myTasks.retry')}</Button></div>
                : rows.length === 0 ? <p role="status" className="py-12 text-center text-sm text-muted-foreground">{t(`myTasks.empty.${key}`)}</p>
                  : <>
                    <div className="hidden grid-cols-[minmax(0,2fr)_minmax(0,1fr)_minmax(0,1fr)_minmax(0,1fr)_minmax(0,1fr)] gap-4 border-b border-border px-3 py-3 text-xs text-muted-foreground md:grid" aria-hidden="true">
                      <span>{t('myTasks.task')}</span><span>{t('myTasks.employee')}</span><span>{t('myTasks.status')}</span><span>{t('myTasks.updated')}</span><span />
                    </div>
                    <ul className="space-y-3 md:space-y-0">{rows.slice(0, visible).map(task => {
                      const status = task.status === 'needs_human' ? (String(task.pause_reason) === 'awaiting_reply' ? 'answer' : 'decision')
                        : task.status === 'pending_approval' ? 'decision' : task.status;
                      return <li key={task.id} className="grid min-w-0 gap-3 rounded-xl border border-border bg-surface p-3 md:grid-cols-[minmax(0,2fr)_minmax(0,1fr)_minmax(0,1fr)_minmax(0,1fr)_minmax(0,1fr)] md:items-center md:gap-4 md:rounded-none md:border-x-0 md:border-t-0 md:bg-transparent">
                        <Link to={`/tasks/${encodeURIComponent(task.id)}`} className="flex min-h-11 min-w-0 items-center break-words text-sm font-medium hover:underline focus-visible:outline-none focus-visible:ring-3 focus-visible:ring-ring/50">{task.title}</Link>
                        <span className="break-words text-sm text-muted-foreground">{agents.find(agent => agent.name === task.assigned_to)?.display_name || task.assigned_to}</span>
                        <span><Badge variant="secondary">{intl.formatMessage({ id: `myTasks.status.${status}`, defaultMessage: t('myTasks.status.unknown') })}</Badge></span>
                        <time dateTime={task.updated_at} className="font-mono text-xs tabular-nums text-muted-foreground">{timeAgo(task.updated_at)}</time>
                        {key === 'waiting' && task.source_chat_session && !task.restricted ? <Button variant="outline" className="min-h-11" disabled={opening !== null} onClick={() => void openChat(task)}>{opening === task.id ? <Spinner aria-hidden="true" /> : t('myTasks.openChat')}</Button> : <span />}
                      </li>;
                    })}</ul>
                    {rows.length > visible && <Button variant="outline" className="mt-4 min-h-11" onClick={() => setVisible(n => n + PAGE_SIZE)}>{t('myTasks.more')}</Button>}
                  </>}
          </TabsPanel>;
        })}
      </Tabs>
      {openError && <p role="alert" className="mt-4 text-sm text-destructive">{t('myTasks.chatError')}</p>}
    </div>
  </div>;
}
