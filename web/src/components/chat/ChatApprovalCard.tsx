import { useCallback, useEffect, useId, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { ActorAvatar, Badge, Button, Textarea } from '@/components/mds';
import { api, type ApprovalItem, type OwnerApprovalCard } from '@/lib/api';
import { rpcErrorCode, rpcErrorMessage } from '@/lib/rpc-error';
import { formatError } from '@/lib/toast';
import { cardReadDenied, ChatCardState, chatCardClass, useCardRead } from './chat-card-state';

type ApprovalView = { owner: true; card: OwnerApprovalCard } | { owner: false; card: ApprovalItem };

export function ChatApprovalCard({ id }: { id: string }) {
  const read = useCallback(async (): Promise<ApprovalView> => {
    try {
      const card = await api.me.approvals.get(id);
      if (card.id !== id) throw new Error('Invalid card response');
      return { owner: true, card };
    } catch (error) {
      if (!cardReadDenied(error)) throw error;
      const { approvals } = await api.approvals.chatGet(id);
      const card = approvals.find(card => card.id === id);
      if (!card) throw 'permission_denied';
      return { owner: false, card };
    }
  }, [id]);
  const { data, loading, error, retry } = useCardRead(read, 30_000);
  if (!data) return <ChatCardState loading={loading} error={error} retry={retry} />;
  return <ApprovalContent key={id} view={data} />;
}

function ApprovalContent({ view }: { view: ApprovalView }) {
  const intl = useIntl();
  const t = (key: string, values?: Record<string, string | number>) => intl.formatMessage({ id: `webchat.card.${key}` }, values);
  const { card } = view;
  const [busy, setBusy] = useState(false);
  const pending = useRef(false);
  const [editing, setEditing] = useState(false);
  const [note, setNote] = useState('');
  const [result, setResult] = useState<string>();
  const [error, setError] = useState<string>();
  const [now, setNow] = useState(Date.now);
  const input = useRef<HTMLTextAreaElement>(null);
  const resultLine = useRef<HTMLParagraphElement>(null);
  const fieldId = useId();
  const deadline = view.owner ? Date.parse(view.card.expires_at) : (view.card.expires_at ?? 0) * 1000;
  const status = card.status;
  const expires = Number.isFinite(deadline) && deadline > 0;
  const expired = status === 'expired' || (status === 'pending' && expires && deadline <= now);
  const active = view.owner && status === 'pending' && expires && !expired && /^[a-f0-9]{64}$/.test(view.card.digest);
  useEffect(() => {
    if (status !== 'pending' || !expires) return;
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [status, expires]);
  useEffect(() => { if (editing) input.current?.focus(); }, [editing]);
  useEffect(() => { if (result) resultLine.current?.focus(); }, [result]);

  const decide = async (approve: boolean, editNote?: string) => {
    if (!view.owner || !active || pending.current) return;
    pending.current = true;
    setBusy(true);
    setError(undefined);
    try {
      const outcome = await api.me.approvals.decide(card.id, approve, view.card.digest, editNote);
      if (outcome.id !== card.id || outcome.decided !== (approve ? 'approved' : 'denied')) {
        throw new Error('Invalid decision response');
      }
      setResult(editNote ? 'rewritten' : approve ? ('to' in view.card.display ? 'queued' : 'approved') : 'cancelled');
      setEditing(false);
    } catch (failure) {
      setError(formatError(failure));
      // Keep the feedback for a retry. Polling refreshes cross-surface decisions.
      // Legacy owner decisions have no structured error code yet.
      const code = rpcErrorCode(failure) ?? rpcErrorMessage(failure);
      if (code === 'digest_mismatch' || code === 'approval digest mismatch; refetch the approval before deciding') setResult('changed');
      else if (code === 'expired') setResult('expired');
      else if (cardReadDenied(failure)) setResult('denied');
    } finally { pending.current = false; setBusy(false); }
  };
  const terminal = result ?? (expired ? 'expired' : status === 'approved' ? (view.owner && 'to' in view.card.display ? 'queued' : 'approved')
    : status === 'denied' ? (view.owner && view.card.answer ? 'rewritten' : 'cancelled')
      : status === 'invalidated' ? 'changed' : status !== 'pending' ? 'unavailable' : !view.owner ? 'waiting' : !active ? 'unavailable' : undefined);
  return <section className={chatCardClass} role="group" aria-label={t('approvalLabel', { summary: card.summary })}>
    <div className="flex flex-wrap items-start justify-between gap-2">
      <span className="font-medium">{card.summary}</span>
      {busy ? <Badge variant="secondary">{t('busy')}</Badge> : terminal ? <Badge variant="secondary">{t(terminal)}</Badge>
        : active && <span role="timer" aria-live="off" className="text-xs tabular-nums text-muted-foreground" aria-label={t('minutes', { minutes: Math.max(0, Math.ceil((deadline - now) / 60000)) })}>
          <span aria-hidden="true">{t('remaining', { minutes: Math.max(0, Math.floor((deadline - now) / 60000)), seconds: Math.max(0, Math.ceil((deadline - now) / 1000) % 60) })}</span>
        </span>}
    </div>
    <div className="mt-1 flex items-center gap-1 text-xs text-muted-foreground"><ActorAvatar actorType="agent" size="xs" name={card.agent_id} /><span>{card.agent_id}</span></div>
    <p role="status" tabIndex={-1} ref={resultLine} className="mt-2 text-sm focus-visible:outline-none focus-visible:ring-3 focus-visible:ring-ring/50">
      {terminal ? t(`${terminal}Detail`) : t('confirmDetail')}
    </p>
    {card.decided_by_display && <p className="mt-1 text-xs text-muted-foreground">{card.decided_by_display}{card.decided_at && <> · {intl.formatDate(card.decided_at, { year: 'numeric', month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' })}</>}</p>}
    {view.owner && !terminal && !editing && <div className="mt-3 space-y-2 text-sm">
      {Object.entries(view.card.display).map(([key, value]) => {
        if (key === 'attachments' && Array.isArray(value)) return <ul key={key} className="space-y-1">{value.map((file, index) => <li key={index}>{file.name}{file.size != null && <> · {intl.formatNumber(file.size)} {t('bytes')}</>}</li>)}</ul>;
        if (typeof value !== 'string') return null;
        if (key === 'body_preview') return <div key={key}><p className="line-clamp-3 whitespace-pre-wrap">{value}</p><details><summary className="cursor-pointer rounded-md focus-visible:ring-3 focus-visible:ring-ring/50">{t('preview')}</summary><p className="mt-2 whitespace-pre-wrap">{value}</p></details></div>;
        // Only display known labels; never surface internal payload keys.
        if (!['account', 'from', 'to', 'cc', 'bcc', 'subject', 'space', 'message', 'text', 'text_display', 'title', 'name', 'path', 'file_name', 'destination_name', 'preview', 'rename_before', 'rename_after'].includes(key)) return null;
        return <div key={key} className="grid grid-cols-1 gap-1 sm:grid-cols-3"><span className="text-muted-foreground">{t(`field.${key}`)}</span><span className="whitespace-pre-wrap sm:col-span-2">{value}</span></div>;
      })}
    </div>}
    {error && <p role="alert" className="mt-2 text-sm text-destructive">{error}</p>}
    {!terminal && active && <div className="mt-3 space-y-2">
      {editing && <div className="space-y-1"><label htmlFor={fieldId}>{t('editLabel')}</label><Textarea id={fieldId} ref={input} value={note} disabled={busy} onChange={event => setNote(event.target.value)} placeholder={t('editPlaceholder')} aria-describedby={`${fieldId}-count`} />
        <p id={`${fieldId}-count`} className="text-right text-xs text-muted-foreground">{Array.from(note).length}/500</p></div>}
      <div className="flex flex-col gap-2 sm:flex-row-reverse [&>button]:min-h-11 sm:[&>button]:min-h-9">
        <Button variant="brand" size="lg" disabled={busy || (editing && (!note.trim() || Array.from(note).length > 500))} onClick={() => void decide(!editing, editing ? note.trim() : undefined)}>{t(busy ? 'busy' : editing ? 'submitEdit' : 'submit')}</Button>
        <Button variant="outline" size="lg" disabled={busy} onClick={() => setEditing(value => !value)}>{t(editing ? 'back' : 'edit')}</Button>
        {!editing && <Button variant="outline" size="lg" disabled={busy} onClick={() => void decide(false)}>{t('cancel')}</Button>}
      </div>
    </div>}
  </section>;
}
