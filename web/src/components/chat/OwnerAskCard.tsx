import { useCallback, useEffect, useId, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { Link } from 'react-router';
import { Badge, Button, Input } from '@/components/mds';
import { api, type OwnerAskAnswer, type OwnerAskQuestion } from '@/lib/api';
import { useAuthStore } from '@/stores/auth-store';
import { useChatStore } from '@/stores/chat-store';
import { ChatCardState, chatCardClass, useCardRead } from './chat-card-state';

const states = new Set(['waiting', 'sending', 'answered_option', 'answered_text', 'timeout_default', 'timeout_paused', 'cancelled', 'answered_elsewhere']);
function validQuestion(value: OwnerAskQuestion, id: string): boolean {
  return value?.id === id && typeof value.agent_id === 'string' && typeof value.question === 'string'
    && Array.isArray(value.options) && value.options.length >= 2 && value.options.length <= 4
    && value.options.every(option => typeof option === 'string') && Number.isInteger(value.default_index)
    && value.default_index >= 0 && value.default_index < value.options.length
    && typeof value.expires_at === 'number' && Number.isFinite(value.expires_at)
    && states.has(value.state);
}

/** Authority comes from the authenticated get RPC, never an envelope or role guess. */
export function OwnerAskCard({ id }: { id: string }) {
  const user = useAuthStore(s => s.user);
  return <OwnerAskContent key={`${id}:${user?.id}:${user?.role}`} id={id} />;
}

function OwnerAskContent({ id }: { id: string }) {
  const intl = useIntl();
  const t = (key: string, values?: Record<string, string | number>) => intl.formatMessage({ id: `ownerAsk.${key}` }, values);
  const read = useCallback(async () => {
    const value = await api.ownerAsks.get(id);
    if (!validQuestion(value, id)) throw new Error('Invalid question card');
    return value;
  }, [id]);
  const { data: question, loading, error, retry, refresh } = useCardRead(read, 5000);
  const [now, setNow] = useState(Date.now);
  const [text, setText] = useState('');
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const [settled, setSettled] = useState<{ state: OwnerAskQuestion['state']; picked?: number }>();
  const sending = useRef(false);
  const alive = useRef(true);
  const fieldId = useId();
  useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  if (!question) return <ChatCardState loading={loading} error={error} retry={retry} />;
  const state = settled && ['waiting', 'sending'].includes(question.state) ? settled.state : question.state;
  const pending = state === 'waiting' || state === 'sending';
  const expired = now >= question.expires_at;
  const disabled = busy || !!error || !pending || expired;
  const minutes = Math.max(0, Math.ceil((question.expires_at - now) / 60000));
  // The clock never claims a timeout outcome before the gateway commits it.
  const countdown = expired ? t('checkingTimeout') : t(question.timeout_action === 'default' ? 'countdownDefault'
    : question.timeout_action === 'pause' ? 'countdownPause' : 'countdown', { minutes });
  const submit = async (answer: OwnerAskAnswer) => {
    if (disabled || sending.current || Date.now() >= question.expires_at) return;
    sending.current = true; setBusy(true); setFailed(false);
    try {
      const result = await api.ownerAsks.answer(answer);
      if (result.id !== id || !(result.accepted || result.resumed)) throw new Error('Answer not accepted');
      if (!alive.current) return;
      setSettled({ state: 'free_text' in answer ? 'answered_text' : 'answered_option', picked: answer.picked_index });
      setText('');
      useChatStore.setState(s => ({ historyReplyRevision: s.historyReplyRevision + 1 }));
      await refresh();
    } catch {
      if (alive.current) { setFailed(true); await refresh(); }
    } finally {
      sending.current = false;
      if (alive.current) setBusy(false);
    }
  };
  const option = question.options[question.picked_index ?? settled?.picked ?? question.default_index];
  const channel = ({ telegram: 'Telegram', line: 'LINE', slack: 'Slack', googlechat: 'Google Chat', webchat: t('dashboard'), dashboard: t('dashboard') } as Record<string, string>)[question.answered_surface?.split(':')[0] ?? ''];
  const status = state === 'answered_elsewhere' && channel ? t('answeredSurface', { channel })
    : state === 'answered_option' ? t('answeredOption', { option })
    : state === 'timeout_default' ? t('timeoutDefault', { option: question.options[question.default_index] })
      : t(state);
  return <section role="group" aria-label={t('label', { name: question.agent_id })} aria-busy={busy} className={`${chatCardClass} space-y-3 p-4`}>
    <div className="flex flex-wrap items-center justify-between gap-2">
      <span className="font-medium">{t('title', { name: question.agent_id })}</span>
      {pending && <span role="timer" aria-live="polite" aria-atomic="true" className="text-xs tabular-nums text-muted-foreground">{countdown}</span>}
    </div>
    <p className="whitespace-pre-wrap [overflow-wrap:anywhere]">{question.question}</p>
    {pending ? <>
      <div role="group" aria-label={t('options')} className="flex flex-col gap-2 sm:flex-row sm:flex-wrap">
        {question.options.map((option, index) => <Button key={index} variant="outline" disabled={disabled}
          className="h-auto min-h-11 justify-start whitespace-normal text-left" aria-describedby={index === question.default_index ? `${fieldId}-default` : undefined}
          onClick={() => void submit({ id, picked_index: index })}>
          <span className="[overflow-wrap:anywhere]">{option}</span>
          {index === question.default_index && <Badge id={`${fieldId}-default`} variant="secondary" aria-hidden="true">{t('default')}</Badge>}
        </Button>)}
      </div>
      <form className="flex flex-col gap-2 sm:flex-row" onSubmit={event => {
        event.preventDefault();
        if (text.trim() && Array.from(text.trim()).length <= 2000) void submit({ id, free_text: text.trim() });
      }}>
        <label htmlFor={fieldId} className="sr-only">{t('freeText')}</label>
        <Input id={fieldId} className="min-h-11 flex-1" placeholder={t('placeholder')} value={text} disabled={disabled}
          aria-invalid={Array.from(text.trim()).length > 2000} aria-describedby={`${fieldId}-hint`} onChange={event => setText(event.target.value)} />
        <Button type="submit" variant="outline" className="min-h-11" disabled={disabled || !text.trim() || Array.from(text.trim()).length > 2000}>{t(busy ? 'sendingAnswer' : 'send')}</Button>
      </form>
      <p id={`${fieldId}-hint`} className="text-xs text-muted-foreground">{t('hint')}</p>
      {Array.from(text.trim()).length > 2000 && <p role="alert">{t('tooLong')}</p>}
    </> : <p role="status" aria-live="polite" className="text-sm text-muted-foreground">{status}</p>}
    {question.resolved_at != null && !pending && <time className="text-xs text-muted-foreground" dateTime={new Date(question.resolved_at).toISOString()}>{intl.formatDate(question.resolved_at, { hour: 'numeric', minute: 'numeric' })}</time>}
    {state === 'timeout_paused' && question.kind === 'goal' && question.ref_id && <Link className="text-primary underline" to={`/tasks/${encodeURIComponent(question.ref_id)}`}>{t('openTask')}</Link>}
    {(failed || !!error) && <p role="alert">{t('answerFailed')} <button type="button" className="underline" onClick={() => void retry()}>{t('retry')}</button></p>}
  </section>;
}
