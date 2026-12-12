import { useEffect, useState } from 'react';
import { useIntl } from 'react-intl';
import { Globe2 } from 'lucide-react';
import { useAgentsStore } from '@/stores/agents-store';
import { useConnectionStore } from '@/stores/connection-store';
import { useVisibleAgents } from '@/lib/data-scope';
import { Office } from '@/components/world/Office';
import { useTaskEntriesVisible } from '@/lib/task-entry-visibility';
import { useTasksStore } from '@/stores/tasks-store';
import { useAuthStore } from '@/stores/auth-store';
import { hasMinRole } from '@/lib/roles';
import { WorldRoster } from '@/components/world/WorldRoster';
import { PageHeader } from '@/components/mds';

export function WorldPage() {
  const account = useAuthStore((s) => s.user?.id);
  const [synced, setSynced] = useState<string>();
  const entries = useTaskEntriesVisible();
  const manager = useAuthStore((s) => hasMinRole(s.user?.role, 'manager'));
  const tasks = useTasksStore((s) => s.tasks);
  const fetchTasks = useTasksStore((s) => s.fetchTasks);
  const incomplete = useTasksStore((s) => !!(s.error || s.loading || s.tasksPartialError));
  const intl = useIntl();
  const fetchAgents = useAgentsStore((s) => s.fetchAgents);
  // Data-scoped: an employee sees only their own AI staff (§3.4 WP11-T11.3).
  const agents = useVisibleAgents(false);
  const authed = useConnectionStore((s) => s.state) === 'authenticated';

  useEffect(() => {
    if (authed) fetchAgents();
  }, [authed, fetchAgents]);

  useEffect(() => {
    let alive = true;
    setSynced(undefined);
    if (authed && account && entries) {
      void fetchTasks().then((ok) => {
        if (alive && ok) setSynced(account);
      });
    }
    return () => {
      alive = false;
    };
  }, [authed, account, entries, fetchTasks]);

  const ready = authed && !!account && synced === account && !incomplete;

  return (
    <div className="-m-6 flex h-[calc(100dvh-3.5rem)] flex-col overflow-hidden">
      <PageHeader hideTrigger className="shrink-0 px-5">
        <Globe2 className="size-4 shrink-0 text-muted-foreground" />
        <h1 className="truncate text-sm font-medium">{intl.formatMessage({ id: 'nav.world' })}</h1>
        <span className="hidden truncate text-sm text-muted-foreground md:block">
          {intl.formatMessage({ id: 'nav.world.desc' })}
        </span>
      </PageHeader>
      <div className="relative min-h-0 flex-1">
        <Office
          agents={agents}
          key={account}
          tasks={ready ? tasks : undefined}
          taskEntries={entries && authed}
          manager={manager}
          incomplete={!ready}
        />
      </div>
      <WorldRoster agents={agents} />
    </div>
  );
}
