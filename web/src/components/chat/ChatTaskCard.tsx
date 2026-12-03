import { useIntl } from 'react-intl';
import { Link } from 'react-router';
import { ChevronRight } from 'lucide-react';
import { ActorAvatar, Badge } from '@/components/mds';
import { useTaskCardPoll } from './task-card-poll';
import { useSystemStore } from '@/stores/system-store';
import { ChatCardState, chatCardClass } from './chat-card-state';

export function ChatTaskCard({ id }: { id: string }) {
  const enabled = useSystemStore(state => state.status?.task_entries === true);
  return <div data-task-id={id}>{enabled ? <TaskProgress id={id} /> : <TaskReceipt id={id} />}</div>;
}

function TaskReceipt({ id }: { id: string }) {
  const intl = useIntl();
  return <div className={chatCardClass}>{intl.formatMessage({ id: 'webchat.task.title' }, { id: Array.from(id).slice(0, 8).join('') })}</div>;
}

function TaskProgress({ id }: { id: string }) {
  const intl = useIntl();
  const { tasks, loading, error, retry } = useTaskCardPoll();
  const task = tasks?.find(task => task.id === id);
  if (task?.restricted) return <ChatCardState error="permission_denied" />;
  if (!task) return tasks
    ? <div className={chatCardClass} role="status">{intl.formatMessage({ id: 'webchat.card.task.unavailable' })}</div>
    : <ChatCardState loading={loading} error={error} retry={retry} />;
  const status = task.status === 'done' ? 'done' : task.status === 'failed' ? 'failed'
    : task.status === 'needs_human' && String(task.pause_reason) === 'awaiting_reply' ? 'answer'
      : task.status === 'needs_human' || task.status === 'pending_approval' ? 'decision'
      : task.status === 'cancelled' ? 'cancelled' : 'running';
  return <Link to={`/tasks/${encodeURIComponent(id)}`} className={`${chatCardClass} flex items-center gap-3 focus-visible:outline-none focus-visible:ring-3 focus-visible:ring-ring/50 hover:bg-muted`}>
    <span className="min-w-0 flex-1"><span className="block font-medium">{task.title}</span>
      <span className="flex flex-wrap items-center gap-1 text-xs text-muted-foreground">
        <span>{intl.formatMessage({ id: 'webchat.card.taskNumber' }, { id: Array.from(id).slice(0, 8).join('') })}</span>
        {task.assigned_to && <><ActorAvatar actorType="agent" size="xs" name={task.assigned_to} /><span>{task.assigned_to}</span></>}
      </span>
    </span>
    <span role="status" aria-live="polite">{(status === 'decision' || status === 'answer') && <span className="sr-only">{intl.formatMessage({ id: `webchat.card.task.${status}` })}</span>}</span>
    <Badge variant="secondary">{intl.formatMessage({ id: `webchat.card.task.${status}` })}</Badge><ChevronRight className="size-4 shrink-0" aria-hidden="true" />
  </Link>;
}
