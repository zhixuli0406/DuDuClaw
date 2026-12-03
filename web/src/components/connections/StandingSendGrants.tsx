import { useCallback, useEffect, useRef, useState } from 'react';
import { visibleEscapes } from '@/lib/visible-escapes';
import { useIntl } from 'react-intl';
import { api, type StandingSendList } from '@/lib/api';
import { Badge, Button, Card, CardContent, CardHeader, CardTitle, Input, Dialog, DialogContent, DialogTitle, DialogDescription, DialogFooter } from '@/components/mds';

/** Own grants for members; the admin variant is mounted only in security settings. */
export function StandingSendGrants({ admin = false, revision = '' }: { admin?: boolean; revision?: string }) {
  const intl = useIntl();
  const t = (key: string, values?: Record<string, string | number>) => intl.formatMessage({ id: `standingSend.${key}` }, values);
  const [data, setData] = useState<StandingSendList>();
  const [error, setError] = useState(false);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const pending = useRef(false);
  const [target, setTarget] = useState<string | null | undefined>();
  const [typed, setTyped] = useState('');
  const cancel = useRef<HTMLButtonElement>(null);
  const load = useCallback(async () => {
    setLoading(true); setError(false);
    try {
      const next = await api.standingSend.list(admin);
      if (!Array.isArray(next.grants) || typeof next.enabled !== 'boolean' || typeof next.readable !== 'boolean') throw new Error('Invalid list');
      setData(next);
    } catch { setData(undefined); setError(true); }
    finally { setLoading(false); }
  }, [admin]);
  useEffect(() => {
    void load();
    const refresh = () => void load();
    window.addEventListener('focus', refresh);
    const timer = window.setInterval(refresh, 30_000);
    return () => { window.removeEventListener('focus', refresh); window.clearInterval(timer); };
  }, [load, revision]);
  async function mutate(action: () => Promise<unknown>) {
    if (pending.current) return;
    pending.current = true; setBusy(true); setError(false);
    try { await action(); setTarget(undefined); await load(); }
    catch { setTarget(undefined); setData(undefined); setError(true); }
    finally { pending.current = false; setBusy(false); }
  }
  const content = <>
    {loading && <p role="status">{t('loading')}</p>}
    {error && <div role="alert" className="space-y-2"><p>{t('error')}</p><Button variant="outline" disabled={busy || loading} onClick={() => void load()}>{t('retry')}</Button></div>}
    {data && <>
      {!data.readable ? <p role="status" className="text-sm text-warning">{t('unreadable')}</p> : !data.enabled && <p role="status" className="text-sm text-warning">{t('off')}</p>}
      {!data.grants.length && <p className="text-sm text-muted-foreground">{t(admin ? 'emptyAdmin' : data.enabled ? 'empty' : 'emptyOff')}</p>}
      {admin && data.grants.some(g => ['active', 'suspended'].includes(g.state)) && <Button variant="outline" disabled={busy || loading} onClick={() => { setTyped(''); setTarget(null); }}>{t('revokeAll')}</Button>}
      <ul className="divide-y divide-border">{data.grants.map(grant => {
        const expired = Date.parse(grant.expires_at) <= Date.now();
        const state = grant.state === 'revoked' ? 'revoked' : expired || grant.state === 'expired' ? 'expired' : !data.enabled ? 'suspended' : grant.state;
        const waiting = state === 'suspended' && data.enabled && grant.suspend_reason === 'awaiting_sample';
        const reason = !data.enabled ? 'global' : grant.suspend_reason === 'awaiting_sample' ? 'awaiting'
          : ['source changed', 'schedule removed', 'schedule disabled or employee changed', '自動化排程已變更', '來源已修改、停用或移除', 'rule removed', 'rule disabled'].includes(grant.suspend_reason ?? '') ? 'source'
          : ['skill changed', 'skill missing', '員工設定或技能內容已變更'].includes(grant.suspend_reason ?? '') ? 'skill'
          : ['owner inactive', 'owner removed', 'owner access removed', 'owner credentials or access changed'].includes(grant.suspend_reason ?? '') ? 'owner' : 'changed';
        const field = (key: string, value: string | number) => <div key={key} className="grid gap-1 sm:grid-cols-3"><dt className="text-muted-foreground">{t(key)}</dt><dd className="min-w-0 break-words sm:col-span-2">{visibleEscapes(String(value)).text}</dd></div>;
        return <li key={grant.grant_id} className="space-y-3 py-4 first:pt-0">
          <div className="flex flex-wrap items-start justify-between gap-2"><h3 className="min-w-0 break-words font-medium">{grant.agent_name || t('unknownAgent')} · {grant.source_name || t(`source.${grant.source_kind}`)}</h3><Badge variant="secondary">{t(waiting ? 'awaiting' : `state.${state}`)}</Badge></div>
          {state === 'suspended' && <p className="text-sm text-warning">{t(`reason.${reason}`)}</p>}
          <dl className="space-y-2 text-sm">
            {admin && field('owner', grant.owner_name || t('unknownOwner'))}
            {field('sender', grant.sender_account)}
            {(['to', 'cc', 'bcc'] as const).map(role => field(role, grant.recipients[role].join('；') || t('none')))}
            {grant.skill_name && field('skill', grant.skill_name)}
            {field('daily', t('usage', { used: grant.uses_today ?? t('unknownUsage'), cap: grant.daily_cap }))}
          </dl>
          <details className="text-sm"><summary className="min-h-11 cursor-pointer rounded-md py-2 focus-visible:ring-3 focus-visible:ring-ring/50">{t('details')}</summary><dl className="space-y-2 pt-2">
            {field('subject', t(`subject.${grant.subject_mode}`, { value: grant.subject_value }))}
            {grant.mail_binding && field('from', grant.mail_binding.from)}
            {grant.mail_binding?.sender && field('senderHeader', grant.mail_binding.sender)}
            {field('replyTo', grant.mail_binding?.reply_to || t('replyDefault'))}
            {field('routing', t(`routing.${['new', 'reply', 'forward'].includes(grant.mail_binding?.shape ?? '') ? grant.mail_binding!.shape : 'fixed'}`))}
            {field('expires', Number.isFinite(Date.parse(grant.expires_at)) ? intl.formatDate(grant.expires_at, { year: 'numeric', month: 'short', day: 'numeric' }) : t('unknownUsage'))}
          </dl></details>
          {['active', 'suspended'].includes(state) && <div className="flex flex-wrap gap-2">
            <Button variant="outline" disabled={busy || loading} onClick={() => setTarget(grant.grant_id)}>{t('revoke')}</Button>
            {!admin && state === 'suspended' && data.enabled && !waiting && <Button variant="outline" disabled={busy || loading} onClick={() => void mutate(() => api.standingSend.reauthorize(grant.grant_id))}>{t('reauthorize')}</Button>}
          </div>}
        </li>;
      })}</ul>
    </>}
    <Dialog open={target !== undefined} onOpenChange={open => { if (!open && !busy) setTarget(undefined); }}>
      <DialogContent initialFocus={cancel} showClose={false}>
        <DialogTitle>{t(target === null ? 'revokeAllTitle' : 'revokeTitle')}</DialogTitle>
        <DialogDescription>{t('revokeBody')}</DialogDescription>
        {target === null && <label className="space-y-2 text-sm">{t('typeToConfirm', { text: t('revokeAll') })}<Input value={typed} disabled={busy} onChange={event => setTyped(event.target.value)} /></label>}
        <DialogFooter><Button ref={cancel} variant="outline" disabled={busy} onClick={() => setTarget(undefined)}>{t('cancel')}</Button><Button variant="destructive" disabled={busy || target === undefined || (target === null && typed !== t('revokeAll'))} onClick={() => { if (target !== undefined) void mutate(() => api.standingSend.revoke(target, admin)); }}>{t(target === null ? 'revokeAll' : 'revoke')}</Button></DialogFooter>
      </DialogContent>
    </Dialog>
  </>;
  return admin ? <section className="space-y-4 border-t pt-4" aria-label={t('allTitle')}><h3 className="min-w-0 break-words font-medium">{t('allTitle')}</h3>{content}</section>
    : <Card><CardHeader><CardTitle role="heading" aria-level={2}>{t('title')}</CardTitle><p className="text-sm text-muted-foreground">{t('intro')}</p></CardHeader><CardContent className="space-y-4">{content}</CardContent></Card>;
}
