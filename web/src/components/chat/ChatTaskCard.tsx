import { useEffect, useState } from 'react';
import { useIntl } from 'react-intl';
import { Link } from 'react-router';
import { ChevronRight } from 'lucide-react';
import { ActorAvatar, Badge, Button } from '@/components/mds';
import { useTaskCardPoll } from './task-card-poll';
import { useSystemStore } from '@/stores/system-store';
import { ChatCardState, cardReadDenied, chatCardClass } from './chat-card-state';

export function ChatTaskCard({ id }: { id: string }) {
  const enabled = useSystemStore(state => state.status?.task_entries === true);
  return <div data-task-id={id}>{enabled ? <TaskProgress id={id} /> : <TaskReceipt id={id} />}</div>;
}

function TaskReceipt({ id }: { id: string }) {
  const intl = useIntl();
  return <div className={`${chatCardClass} text-sm`}>{intl.formatMessage({ id: 'webchat.card.task.receipt' }, { id: Array.from(id).slice(0, 8).join('') })}</div>;
}

function TaskProgress({ id }: { id: string }) {
  const intl = useIntl();
  const { tasks, loading, error, retry } = useTaskCardPoll();
  const task = tasks?.find(task => task.id === id);
  const status = !task || task.restricted ? undefined : task.status === 'done' ? 'done' : task.status === 'failed' ? 'failed'
    : task.status === 'needs_human' && String(task.pause_reason) === 'awaiting_reply' ? 'answer'
      : task.status === 'needs_human' || task.status === 'pending_approval' ? 'decision'
      : task.status === 'cancelled' ? 'cancelled' : 'running';
  const [announcement, setAnnouncement] = useState('');
  useEffect(() => {
    setAnnouncement(status === 'decision' || status === 'answer'
      ? intl.formatMessage({ id: `webchat.card.task.${status}` }) : '');
  }, [id, status, intl]);
  if (task?.restricted || cardReadDenied(error)) return <div className={chatCardClass}>
    {intl.formatMessage({ id: 'webchat.card.task.denied' })}
  </div>;
  if (!task) return loading ? <ChatCardState loading /> : <div className={`${chatCardClass} space-y-2`}>
    <p>{intl.formatMessage({ id: 'webchat.card.task.unavailable' })}</p>
    <Button variant="outline" onClick={retry}>{intl.formatMessage({ id: 'webchat.card.retry' })}</Button>
  </div>;
  const statusClass = status === 'decision' || status === 'answer' ? 'bg-warning/10 text-amber-700 dark:text-amber-400'
    : status === 'done' ? 'bg-success/10 text-emerald-700 dark:text-emerald-300'
      : status === 'failed' ? 'bg-destructive/10 text-destructive' : '';
  return <Link to={`/tasks/${encodeURIComponent(id)}`} className={`${chatCardClass} flex items-center gap-3 focus-visible:outline-none focus-visible:ring-3 focus-visible:ring-ring/50 hover:bg-muted`}>
    <span className="min-w-0 flex-1"><span className="line-clamp-2 font-medium">{task.title}</span>
      <span className="flex flex-wrap items-center gap-1 text-xs text-muted-foreground">
        <span>{intl.formatMessage({ id: 'webchat.card.taskNumber' }, { id: Array.from(id).slice(0, 8).join('') })}</span>
        {task.assigned_to && <><ActorAvatar actorType="agent" size="xs" name={task.assigned_to} /><span>{task.assigned_to}</span></>}
      </span>
    </span>
    <span role="status" aria-live="polite" aria-atomic="true" className="sr-only">{announcement}</span>
    <Badge variant="secondary" className={`shrink-0 ${statusClass}`}>{intl.formatMessage({ id: `webchat.card.task.${status}` })}</Badge><ChevronRight className="size-4 shrink-0" aria-hidden="true" />
  </Link>;
}
