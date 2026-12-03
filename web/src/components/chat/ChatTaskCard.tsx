import { useEffect, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { Link } from 'react-router';
import { ChevronRight } from 'lucide-react';
import { ActorAvatar, Badge, Button, Textarea } from '@/components/mds';
import { useTaskCardPoll } from './task-card-poll';
import { api } from '@/lib/api';
import { useAuthStore } from '@/stores/auth-store';
import { useSystemStore } from '@/stores/system-store';
import { ChatCardState, cardReadDenied, chatCardClass } from './chat-card-state';

export function ChatTaskCard({ id }: { id: string }) {
  const enabled = useSystemStore(state => state.status?.task_entries === true);
  const userId = useAuthStore(state => state.user?.id);
  return <div data-task-id={id}>{enabled ? <TaskProgress key={`${id}:${userId}`} id={id} /> : <TaskReceipt id={id} />}</div>;
}

function TaskReceipt({ id }: { id: string }) {
  const intl = useIntl();
  return <div className={`${chatCardClass} text-sm`}>{intl.formatMessage({ id: 'webchat.card.task.receipt' }, { id: Array.from(id).slice(0, 8).join('') })}</div>;
}

function TaskProgress({ id }: { id: string }) {
  const intl = useIntl();
  const { tasks, loading, error, retry } = useTaskCardPoll();
  const [note, setNote] = useState('');
  const [noteRevision, setNoteRevision] = useState<string>();
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const [settled, setSettled] = useState<string>();
  const sending = useRef(false);
  const canOperate = useAuthStore(state => state.user?.role === 'admin' || state.bindings.some(binding =>
    binding.agent_name === tasks?.find(row => row.id === id)?.assigned_to && binding.access_level !== 'viewer'));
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
    {Boolean(error) && <Button variant="outline" onClick={retry}>{intl.formatMessage({ id: 'webchat.card.retry' })}</Button>}
  </div>;
  const statusClass = status === 'decision' || status === 'answer' ? 'bg-warning/10 text-amber-700 dark:text-amber-400'
    : status === 'done' ? 'bg-success/10 text-emerald-700 dark:text-emerald-300'
      : status === 'failed' ? 'bg-destructive/10 text-destructive' : '';
  const question = status === 'answer' ? task.pending_question : null;
  const expired = !question || !Number.isFinite(Date.parse(question.expires_at)) || Date.parse(question.expires_at) <= Date.now();
  const decide = async (action: 'retry' | 'done' | 'abort' | 'answer', answer = note) => {
    if (sending.current || !task.updated_at || Array.from(answer).length > 2000
      || (action === 'answer' && (!answer.trim() || expired))) return;
    sending.current = true; setBusy(true); setFailed(false);
    try {
      const result = action === 'answer'
        ? await api.tasks.goalAnswer(id, answer.trim(), noteRevision ?? task.updated_at)
        : await api.tasks.goalDecide(id, action, note.trim(), noteRevision ?? task.updated_at);
      if (!result.ok || !result.task || result.task.status === 'needs_human') throw new Error('stale decision');
      setSettled(task.updated_at); setNote(''); setNoteRevision(undefined); retry();
    } catch { setFailed(true); }
    finally { sending.current = false; setBusy(false); }
  };
  const decisions = status === 'decision' && task.status === 'needs_human' && task.updated_at && canOperate;
  const processed = settled !== undefined && settled === task.updated_at;
  return <div className={chatCardClass}>
  <Link to={`/tasks/${encodeURIComponent(id)}`} className={`rounded-md flex items-center gap-3 focus-visible:outline-none focus-visible:ring-3 focus-visible:ring-ring/50 hover:bg-muted`}>
    <span className="min-w-0 flex-1"><span className="line-clamp-2 font-medium">{task.title}</span>
      <span className="flex flex-wrap items-center gap-1 text-xs text-muted-foreground">
        <span>{intl.formatMessage({ id: 'webchat.card.taskNumber' }, { id: Array.from(id).slice(0, 8).join('') })}</span>
        {task.assigned_to && <><ActorAvatar actorType="agent" size="xs" name={task.assigned_to} /><span>{task.assigned_to}</span></>}
      </span>
    </span>
    <span role="status" aria-live="polite" aria-atomic="true" className="sr-only">{announcement}</span>
    <Badge variant="secondary" className={`shrink-0 ${statusClass}`}>{intl.formatMessage({ id: `webchat.card.task.${status}` })}</Badge><ChevronRight className="size-4 shrink-0" aria-hidden="true" />
  </Link>
  {processed && <p role="status" className="mt-3 text-sm">{intl.formatMessage({ id: 'webchat.card.task.processed' })}</p>}
  {question && <div className="mt-3 space-y-3">
    <p className="whitespace-pre-wrap break-words text-sm">{question.question}</p>
    {expired && <p role="status" className="text-sm text-muted-foreground">{intl.formatMessage({ id: 'webchat.card.task.questionExpired' })}</p>}
    {canOperate && !processed && <div role="group" aria-label={intl.formatMessage({ id: 'webchat.card.task.answer' })} className="space-y-3">
      <div className="flex flex-wrap gap-2">{question.options.slice(0, 5).map((option, index) =>
        <Button key={index} size="sm" variant="outline" className="h-auto whitespace-normal break-words text-left" disabled={busy || expired}
          onClick={() => void decide('answer', option)}>{option}</Button>)}</div>
      <Textarea aria-label={intl.formatMessage({ id: 'webchat.card.task.answerLabel' })}
        placeholder={intl.formatMessage({ id: 'webchat.card.task.replyHint' })}
        value={note} disabled={busy || expired} onChange={event => { setNoteRevision(noteRevision ?? task.updated_at); setNote(Array.from(event.target.value).slice(0, 2000).join('')); }} />
      <Button size="sm" disabled={busy || expired || !note.trim()} onClick={() => void decide('answer')}>
        {intl.formatMessage({ id: busy ? 'webchat.card.task.sending' : 'webchat.card.task.sendAnswer' })}</Button>
    </div>}
  </div>}
  {(decisions || (question && canOperate)) && failed && !processed && <div role="alert" className="mt-3 space-y-2 text-sm text-destructive">
    <p>{intl.formatMessage({ id: 'webchat.card.task.decisionFailed' })}</p>
    <Button size="sm" variant="outline" onClick={() => { retry(); setNote(''); setNoteRevision(undefined); setFailed(false); }}>{intl.formatMessage({ id: 'webchat.card.task.reload' })}</Button>
  </div>}
  {decisions && !processed && <div className="mt-3 space-y-3" role="group" aria-label={intl.formatMessage({ id: 'webchat.card.task.decision' })}>
    <Textarea aria-label={intl.formatMessage({ id: 'webchat.card.task.reply' })}
      placeholder={intl.formatMessage({ id: 'webchat.card.task.replyHint' })}
      value={note} disabled={busy} onChange={event => { setNoteRevision(noteRevision ?? task.updated_at); setNote(Array.from(event.target.value).slice(0, 2000).join('')); }} />
    <div className="flex flex-wrap justify-end gap-2">
      <Button size="sm" variant="outline" disabled={busy} onClick={() => void decide('abort')}>{intl.formatMessage({ id: 'webchat.card.task.abort' })}</Button>
      <Button size="sm" variant="outline" disabled={busy} onClick={() => void decide('done')}>{intl.formatMessage({ id: 'webchat.card.task.markDone' })}</Button>
      <Button size="sm" disabled={busy} onClick={() => void decide('retry')}>{intl.formatMessage({ id: busy ? 'webchat.card.task.sending' : note.trim() ? 'webchat.card.task.replyRetry' : 'webchat.card.task.retry' })}</Button>
    </div>
  </div>}
  </div>;
}
