import { useCallback, useEffect, useId, useRef, useState, type ReactNode } from 'react';
import { useIntl } from 'react-intl';
import { Badge, Button, Skeleton, Textarea } from '@/components/mds';
import { api, type ApprovalItem, type OwnerApprovalCard, type StandingSendRequest } from '@/lib/api';
import { rpcErrorCode, rpcErrorMessage } from '@/lib/rpc-error';
import { cardReadDenied, chatCardClass, useCardRead } from './chat-card-state';

import { StandingSendFields } from './StandingSendFields';

type ApprovalView = { owner: true; card: OwnerApprovalCard } | { owner: false; card: ApprovalItem };
type Result = 'queued' | 'approved' | 'cancelled' | 'rewritten' | 'expired' | 'changed' | 'retired' | 'denied' | 'settled';

/** Legacy refusals are matched only against known responses, never shown verbatim. */
function refusal(failure: unknown, id: string): string | undefined {
  const code = rpcErrorCode(failure);
  if (code) return code;
  const message = rpcErrorMessage(failure);
  if (message === 'approval digest mismatch; refetch the approval before deciding') return 'digest_mismatch';
  if (message === 'approval expired') return 'expired';
  if (['approved', 'denied', 'expired', 'invalidated'].some(status => message === `approval ${id} already ${status}`)) return 'already_decided';
  if (message === '沒有權限決定這張卡，或確認資格已變更。') return 'permission_denied';
  return cardReadDenied(failure) ? 'permission_denied' : undefined;
}

export function ChatApprovalCard({ id }: { id: string }) {
  const read = useCallback(async (): Promise<ApprovalView> => {
    try {
      const card = await api.me.approvals.get(id);
      if (card.id !== id || typeof card.status !== 'string' || !card.display || typeof card.digest !== 'string') throw new Error('Invalid card response');
      return { owner: true, card };
    } catch (error) {
      if (!cardReadDenied(error)) throw error;
      const { approvals } = await api.approvals.chatGet(id);
      const card = approvals.find(card => card.id === id);
      if (!card) throw 'permission_denied';
      return { owner: false, card };
    }
  }, [id]);
  const { data, loading, error, retry, refresh } = useCardRead(read, 30_000);
  const intl = useIntl();
  if (!data) return <div className={chatCardClass}>
    {loading ? <div role="status" aria-live="polite" className="space-y-2"><span>{intl.formatMessage({ id: 'webchat.card.loading' })}</span><Skeleton className="h-3 w-3/5 motion-reduce:animate-none" /><Skeleton className="h-3 w-4/5 motion-reduce:animate-none" /></div> : <>
      <p>{intl.formatMessage({ id: cardReadDenied(error) ? 'webchat.card.denied' : 'webchat.card.loadError' })}</p>
      {!cardReadDenied(error) && <Button className="mt-2 min-h-11" variant="outline" onClick={() => void retry()}>{intl.formatMessage({ id: 'webchat.card.retry' })}</Button>}
    </>}
  </div>;
  return <ApprovalContent key={id} view={data} readFailed={error !== undefined} refresh={refresh} />;
}

function ApprovalContent({ view, readFailed, refresh }: { view: ApprovalView; readFailed: boolean; refresh: () => Promise<void> }) {
  const intl = useIntl();
  const t = (key: string, values?: Record<string, string | number>) => intl.formatMessage({ id: `webchat.card.${key}` }, values);
  const { card } = view;
  const [busy, setBusy] = useState(false);
  const pending = useRef(false);
  const mounted = useRef(true);
  const initialDigest = useRef(view.owner ? view.card.digest : undefined);
  const [editing, setEditing] = useState(false);
  const [standing, setStanding] = useState<StandingSendRequest>();
  const [standingSaved, setStandingSaved] = useState(false);
  const offer = view.owner ? view.card.standing_offer : null;
  const standingAvailable = !!offer && !offer.limit_reached;
  const standingValid = !standing || (!!offer && !offer.limit_reached && Number.isInteger(standing.daily_cap) && standing.daily_cap >= 1 && standing.daily_cap <= offer.max_daily_per_grant && Number.isInteger(standing.valid_days) && standing.valid_days >= 1 && standing.valid_days <= offer.max_valid_days);
  const [note, setNote] = useState('');
  const [result, setResult] = useState<Result>();
  const [error, setError] = useState<string>();
  const [now, setNow] = useState(Date.now);
  const input = useRef<HTMLTextAreaElement>(null);
  const editButton = useRef<HTMLButtonElement>(null);
  const resultLine = useRef<HTMLParagraphElement>(null);
  const actionFocused = useRef(false);
  const fieldId = useId();
  const deadline = view.owner ? Date.parse(view.card.expires_at) : (view.card.expires_at ?? 0) * 1000;
  const status = card.status;
  const expires = Number.isFinite(deadline) && deadline > 0;
  const expired = status === 'expired' || (status === 'pending' && expires && deadline <= now);
  const digestChanged = view.owner && initialDigest.current !== view.card.digest;
  const active = view.owner && status === 'pending' && expires && !expired && !digestChanged && /^[a-f0-9]{64}$/.test(view.card.digest);
  const noteLength = Array.from(note).length;
  const invalidNote = !note.trim() || noteLength > 500;
  const retired = ['revoked', 'retired'].includes(status ?? '') || (status === 'invalidated' && !!card.invalidated_reason
    && !['content_changed', 'digest_mismatch'].includes(card.invalidated_reason));
  // Fresh terminal states supersede local receipts; a receipt supersedes client-only expiry.
  const terminal = retired ? 'retired' : status === 'expired' ? 'expired' : status === 'invalidated' || digestChanged ? 'changed'
    : status === 'approved' ? (view.owner && 'to' in view.card.display ? 'queued' : 'approved')
      : status === 'denied' ? (view.owner && view.card.answer ? 'rewritten' : 'cancelled')
        : status !== 'pending' ? 'unavailable' : !view.owner ? 'waiting' : result ?? (expired ? 'expired' : !active ? 'unavailable' : undefined);

  useEffect(() => { if (!standingAvailable) setStanding(undefined); }, [standingAvailable]);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  useEffect(() => {
    if (status !== 'pending' || !expires) return;
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [status, expires]);
  useEffect(() => { if (editing) input.current?.focus(); }, [editing]);
  useEffect(() => {
    if (terminal && actionFocused.current) {
      resultLine.current?.focus();
      actionFocused.current = false;
    }
  }, [terminal]);

  const showBusy = busy && !terminal;
  const closeEditor = () => {
    if (pending.current) return;
    setEditing(false);
    editButton.current?.focus();
  };
  const decide = async (approve: boolean, editNote?: string) => {
    if (!view.owner || !active || result || readFailed || pending.current || (approve && !standingValid)) return;
    if (Date.now() >= deadline) { setNow(Date.now()); return; }
    if (editNote !== undefined && (!editNote.trim() || Array.from(editNote).length > 500)) return;
    pending.current = true;
    setBusy(true);
    setError(undefined);
    actionFocused.current = true;
    try {
      const outcome = await api.me.approvals.decide(card.id, approve, view.card.digest, editNote, approve && !editing && offer && !offer.limit_reached ? standing : undefined);
      if (!mounted.current) return;
      if (outcome.id !== card.id || outcome.decided !== (approve ? 'approved' : 'denied')) throw new Error('Invalid decision response');
      setStandingSaved(approve && !editing && !!standing && !!offer);
      setResult(editNote ? 'rewritten' : approve ? ('to' in view.card.display ? 'queued' : 'approved') : 'cancelled');
      setEditing(false);
    } catch (failure) {
      if (!mounted.current) return;
      const code = refusal(failure, card.id);
      if (code === 'digest_mismatch') { setResult('changed'); setError(t('changedDetail')); }
      else if (code === 'expired') { setResult('expired'); setError(t('expiredDetail')); }
      else if (['forbidden', 'permission_denied', 'unauthorized', 'login_required'].includes(code ?? '')) {
        setResult('denied'); setError(t(code === 'login_required' || code === 'unauthorized' ? 'loginAgain' : 'deniedDetail'));
      } else if (code === 'already_decided') { setResult('settled'); setError(t('settledDetail')); }
      else setError(t('submitError'));
    } finally {
      if (mounted.current) {
        // Refresh without unmounting the editor or reopening a completed card.
        await refresh();
        if (mounted.current) { pending.current = false; setBusy(false); }
      }
    }
  };

  return <section className={chatCardClass} role="group" aria-label={t('approvalLabel', { summary: card.summary })}
    onFocusCapture={() => { actionFocused.current = true; }} onBlurCapture={event => {
      if (!event.currentTarget.contains(event.relatedTarget as Node | null)) actionFocused.current = false;
    }}>
    <div className="flex flex-wrap items-start justify-between gap-2">
      <span className="font-medium">{card.summary}</span>
      {showBusy ? <Badge variant="secondary">{t('busy')}</Badge> : terminal ? <Badge variant="secondary">{t(terminal)}</Badge>
        : active && <span role="timer" aria-live="off" className="text-xs tabular-nums text-muted-foreground" aria-label={t('minutes', { minutes: Math.max(0, Math.ceil((deadline - now) / 60000)) })}>
          <span aria-hidden="true">{t('remaining', { minutes: Math.floor(Math.max(0, Math.ceil((deadline - now) / 1000)) / 60), seconds: Math.max(0, Math.ceil((deadline - now) / 1000)) % 60 })}</span>
        </span>}
    </div>
    <p role="status" aria-live="polite" aria-atomic="true" tabIndex={-1} ref={resultLine} className="mt-2 text-sm focus-visible:outline-none focus-visible:ring-3 focus-visible:ring-ring/50">
      {standingSaved && terminal === 'queued' ? intl.formatMessage({ id: 'standingSend.created' }) : showBusy ? t('busy') : terminal ? t(`${terminal}Detail`) : t('confirmDetail')}
    </p>
    {card.decided_by_display && <p className="mt-1 text-xs text-muted-foreground">{card.decided_by_display}{card.decided_at && Number.isFinite(Date.parse(card.decided_at)) && <> · {intl.formatDate(card.decided_at, { year: 'numeric', month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' })}</>}</p>}
    {active && !terminal && <span className="sr-only" aria-live="polite" aria-atomic="true">{t('minutes', { minutes: Math.max(0, Math.ceil((deadline - now) / 60000)) })}</span>}
    {view.owner && !terminal && !editing && <ApprovalDisplay display={view.card.display} disabled={busy || readFailed} />}
    {error && status === 'pending' && <p role="alert" className="mt-2 text-sm text-destructive">{error}</p>}
    {readFailed && <div className="mt-2 space-y-2"><p role="alert">{t('loadError')}</p><Button variant="outline" className="min-h-11" disabled={busy} onClick={() => void refresh()}>{t('retry')}</Button></div>}
    {!terminal && active && <div className="mt-3 space-y-2">
      {!editing && offer && <StandingSendFields offer={offer} value={standing} onChange={setStanding} disabled={busy || readFailed} />}
      {editing && <div id={`${fieldId}-editor`} className="space-y-1" onKeyDown={event => {
        if (event.key === 'Escape' && !busy) { event.preventDefault(); event.stopPropagation(); closeEditor(); }
      }}><label htmlFor={fieldId}>{t('editLabel')}</label><Textarea id={fieldId} ref={input} value={note} disabled={busy} onChange={event => setNote(event.target.value)} placeholder={t('editPlaceholder')} aria-describedby={`${fieldId}-count`} aria-invalid={noteLength > 500} />
        <p id={`${fieldId}-count`} className="text-right text-xs text-muted-foreground">{t('editCount', { count: noteLength })}</p></div>}
      <div aria-label={t('approvalActions')} className="flex flex-col gap-2 sm:flex-row-reverse [&>button]:min-h-11">
        <Button type="button" variant="brand" size="lg" disabled={busy || readFailed || (editing ? invalidNote : !standingValid)} onClick={() => void decide(!editing, editing ? note.trim() : undefined)}>{t(busy ? 'busy' : editing ? 'submitEdit' : 'submit')}</Button>
        <Button type="button" ref={editButton} variant="outline" size="lg" disabled={busy || readFailed} aria-expanded={editing} aria-controls={`${fieldId}-editor`} onClick={() => editing ? closeEditor() : setEditing(true)}>{t(editing ? 'back' : 'edit')}</Button>
        {!editing && <Button type="button" variant="outline" size="lg" disabled={busy || readFailed} onClick={() => void decide(false)}>{t('cancel')}</Button>}
      </div>
    </div>}
  </section>;
}

function ApprovalDisplay({ display, disabled }: { display: OwnerApprovalCard['display']; disabled: boolean }) {
  const intl = useIntl();
  const t = (key: string, values?: Record<string, string | number>) => intl.formatMessage({ id: `webchat.card.${key}` }, values);
  return <div className="mt-3 space-y-2 text-sm">
    {Object.entries(display).map(([key, value]) => {
      if (key === 'attachments' && Array.isArray(value)) return <ul key={key} aria-label={t('field.attachments')} className="space-y-1">{value.map((file, index) => file && typeof file === 'object' && 'name' in file
        ? <li key={index}>{file.name}{file.size != null && <> · {intl.formatNumber(file.size)} {t('bytes')}</>}</li> : null)}</ul>;
      if (key === 'records' && Array.isArray(value)) return <div key={key}><p className="text-muted-foreground">{t('field.records')}</p><ul>{value.map((name, index) => typeof name === 'string' ? <li key={index}>{name}</li> : null)}</ul></div>;
      if (key === 'fields' && Array.isArray(value)) return <dl key={key} className="space-y-1">{value.map((field, index) => field && typeof field === 'object' && 'label' in field
        ? <div key={index}><dt className="text-muted-foreground">{field.label}</dt><dd className="whitespace-pre-wrap">{field.value}</dd></div> : null)}</dl>;
      if (typeof value !== 'string') return null;
      if (key === 'body_preview') return <div key={key}><p className="line-clamp-3 whitespace-pre-wrap">{value}</p><ApprovalDisclosure disabled={disabled} label={t('preview')}><p className="mt-2 whitespace-pre-wrap">{value}</p></ApprovalDisclosure></div>;
      // Render only explicit public labels, never internal payload keys or IDs.
      if (!['account', 'from', 'to', 'cc', 'bcc', 'subject', 'space', 'message', 'text', 'text_display', 'title', 'name', 'path', 'file_name', 'destination_name', 'preview', 'rename_before', 'rename_after', 'model'].includes(key)) return null;
      const recipients = ['to', 'cc', 'bcc'].includes(key) ? value.split('；').filter(Boolean) : [];
      return <div key={key} className="grid grid-cols-1 gap-1 sm:grid-cols-3"><span className="text-muted-foreground">{t(`field.${key}`)}</span><div className="min-w-0 whitespace-pre-wrap sm:col-span-2">{recipients.length > 3 ? <>
        <span>{recipients.slice(0, 3).join('；')}</span><ApprovalDisclosure disabled={disabled} label={t('moreRecipients', { count: recipients.length - 3 })}>{recipients.slice(3).map((recipient, index) => <p key={index}>{recipient}</p>)}</ApprovalDisclosure>
      </> : value}</div></div>;
    })}
  </div>;
}

function ApprovalDisclosure({ label, children, disabled }: { label: string; children: ReactNode; disabled: boolean }) {
  const [open, setOpen] = useState(false);
  const contentId = useId();
  return <div>
    <button type="button" disabled={disabled} aria-expanded={open} aria-controls={contentId}
      className="cursor-pointer rounded-md focus-visible:outline-none focus-visible:ring-3 focus-visible:ring-ring/50"
      onClick={() => setOpen(value => !value)}>{label}</button>
    <div id={contentId} hidden={!open}>{children}</div>
  </div>;
}
