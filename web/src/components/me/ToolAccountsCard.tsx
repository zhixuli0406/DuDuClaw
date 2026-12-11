import { useCallback, useEffect, useId, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { useSearchParams } from 'react-router';
import { api, type MemberToolAccount, type MemberToolConnectStart } from '@/lib/api';
import { Badge, Button, Card, CardContent, CardHeader, CardTitle, ErrorState, Input } from '@/components/mds';
import { ConfirmDialog } from '@/components/settings/controls/ConfirmDialog';

export function ToolAccountsCard() {
  const intl = useIntl();
  const [query, setQuery] = useSearchParams();
  const [accounts, setAccounts] = useState<MemberToolAccount[]>([]);
  const [error, setError] = useState<unknown>(null);
  const finishing = useRef<string | null>(null);
  const retryFinish = useRef<{ server: string; state: string } | null>(null);
  const load = useCallback(async () => {
    try {
      const result = await api.me.tools.list();
      setAccounts(result.connections);
      setError(null);
      return result.connections;
    } catch (e) { setAccounts([]); setError(e); return []; }
  }, []);
  useEffect(() => {
    void load();
    const focus = () => { void load(); };
    window.addEventListener('focus', focus);
    return () => window.removeEventListener('focus', focus);
  }, [load]);
  useEffect(() => {
    const state = query.get('tool_state');
    const server = query.get('tool_server');
    if (!state || !server || finishing.current === state) return;
    finishing.current = state;
    setQuery(previous => {
      const next = new URLSearchParams(previous);
      next.delete('tool_state'); next.delete('tool_server');
      return next;
    }, { replace: true });
    retryFinish.current = { server, state };
    void api.me.tools.finish(server, state).then(() => { retryFinish.current = null; return load(); }).catch(setError);
  }, [query, setQuery, load]);

  // The RPC is authoritative for assignment and chat access. Do not expand its
  // employee list with the general employee directory or administrator data.
  const available = accounts.some(row => row.enabled && row.auth_mode === 'member' && row.agents.length > 0);
  if (!available && !error) return null;
  return <Card>
    <CardHeader><CardTitle>{intl.formatMessage({ id: 'toolAccounts.title' })}</CardTitle></CardHeader>
    <CardContent className="space-y-4">
      {error ? <ErrorState error={error} onRetry={() => {
        const pending = retryFinish.current;
        if (pending) void api.me.tools.finish(pending.server, pending.state).then(() => { retryFinish.current = null; return load(); }).catch(setError);
        else void load();
      }} /> : <>
        <p className="text-sm text-muted-foreground">{intl.formatMessage({ id: 'toolAccounts.intro' })}</p>
        <p className="rounded-lg bg-muted p-3 text-sm">{intl.formatMessage({ id: 'toolAccounts.background' })}</p>
        {accounts.map(account => <ToolAccountRow key={account.server} account={account} reload={load} />)}
      </>}
    </CardContent>
  </Card>;
}

function ToolAccountRow({ account, reload }: { account: MemberToolAccount; reload: () => Promise<MemberToolAccount[]> }) {
  const intl = useIntl();
  const t = (id: string, values?: Record<string, string>) => intl.formatMessage({ id: `toolAccounts.${id}` }, values);
  const inputId = useId();
  const [busy, setBusy] = useState(false);
  const [awaiting, setAwaiting] = useState(false);
  const [confirmed, setConfirmed] = useState(false);
  const [disconnecting, setDisconnecting] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const [note, setNote] = useState('');
  const [started, setStarted] = useState<MemberToolConnectStart | null>(null);
  const [url, setUrl] = useState('');
  const popup = useRef<Window | null>(null);
  const name = account.display_name || account.server;
  const eligible = account.enabled && account.auth_mode === 'member' && account.agents.length > 0;
  const connected = account.status === 'connected';
  const run = async (action: () => Promise<unknown>) => {
    setBusy(true); setError(null); setNote('');
    try { await action(); await reload(); }
    catch (e) { setError(e); }
    finally { setBusy(false); }
  };
  useEffect(() => {
    if (!started || !popup.current) return;
    const timer = window.setInterval(() => {
      if (!popup.current?.closed) return;
      window.clearInterval(timer);
      popup.current = null;
      setAwaiting(false);
      void reload().then(rows => {
        if (rows.find(row => row.server === account.server)?.status === 'connected') {
          setStarted(null); setUrl('');
        } else { setNote(t('incomplete')); }
      });
    }, 1000);
    return () => window.clearInterval(timer);
    // Message changes do not restart a pending OAuth flow.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [started, reload, account.server]);
  useEffect(() => {
    if (!connected) setConfirmed(false);
  }, [connected]);
  const connect = () => {
    // Open synchronously so the browser treats this as a user gesture.
    const opened = window.open('about:blank', '_blank');
    if (opened) opened.opener = null;
    popup.current = opened;
    void run(async () => {
      try {
        const result = await api.me.tools.start(account.server);
        setStarted(result); setUrl(''); setConfirmed(false); setAwaiting(!!opened);
        if (opened) opened.location.replace(result.authorize_url);
      } catch (e) { opened?.close(); throw e; }
    });
  };
  return <section className="space-y-3 rounded-lg border border-border p-4" aria-label={name} aria-busy={busy}>
    <div className="flex flex-wrap items-center gap-3">
      <h3 className="min-w-0 flex-1 break-words font-medium">{name}</h3>
      <Badge variant="secondary" className={account.status === 'needs_reauth' ? 'text-warning' : connected ? 'text-success' : ''}>{t(`status.${account.status}`)}</Badge>
      {!connected && eligible && <Button disabled={busy || awaiting} onClick={connect}>{t(busy || awaiting ? 'connecting' : account.status === 'needs_reauth' ? 'reconnect' : 'connect')}</Button>}
      {account.status !== 'not_connected' && <Button variant="outline" disabled={busy} onClick={() => setDisconnecting(true)}>{t('disconnect')}</Button>}
    </div>
    {account.status === 'needs_reauth' && <p className="text-sm text-warning">{t('expired')}</p>}
    {error != null && <ErrorState error={error} onRetry={() => { setError(null); void reload(); }} />}
    {note && <p role="status" className="text-sm text-warning">{note}</p>}
    {started && !connected && <div className="space-y-3 rounded-lg bg-muted p-3">
      <p role="status" className="text-sm">{t('waiting')}</p>
      <a className="text-sm underline" href={started.authorize_url} target="_blank" rel="noopener noreferrer">{t('openAuthorization')}</a>
      <p className="text-sm text-muted-foreground">{t('pasteHint')}</p>
      <label htmlFor={inputId} className="block text-sm">{t('returnUrl')}</label>
      <Input id={inputId} type="url" autoComplete="off" value={url} onChange={e => setUrl(e.target.value)} />
      <div className="flex flex-wrap gap-2">
        <Button disabled={busy || !url.trim()} onClick={() => void run(async () => {
          await api.me.tools.paste(account.server, url.trim()); setStarted(null); setUrl(''); setAwaiting(false);
        })}>{t('finish')}</Button>
        <Button variant="outline" disabled={busy} onClick={() => { setStarted(null); setUrl(''); setAwaiting(false); setNote(t('incomplete')); }}>{t('cancel')}</Button>
      </div>
    </div>}
    <fieldset className="space-y-3">
      <legend className="text-sm font-medium">{t('employees')}</legend>
      {!connected ? <p className="text-sm text-muted-foreground">{t('connectFirst')}</p> : eligible && <>
        <label className="flex items-start gap-2 text-sm"><input className="mt-1 size-4 shrink-0" type="checkbox" checked={confirmed} disabled={busy} onChange={e => setConfirmed(e.target.checked)} />{t('confirm')}</label>
        <div className="divide-y divide-border rounded-lg border border-border">
          {account.agents.map(agent => <label key={agent.agent_id} className="flex min-h-12 items-center gap-3 p-3 text-sm">
            <input type="checkbox" className="size-4 shrink-0" checked={agent.allowed} disabled={busy || (!agent.allowed && !confirmed)}
              onChange={e => { const allowed = e.target.checked; if (allowed && !confirmed) return; void run(() => api.me.tools.consent(account.server, agent.agent_id, allowed, confirmed)); }} />
            <span className="min-w-0 flex-1 break-words">{agent.agent_id}</span><span className="text-muted-foreground">{t(agent.allowed ? 'allowed' : 'notAllowed')}</span>
          </label>)}
        </div>
      </>}
      {eligible && <p className="text-xs text-muted-foreground">{t('employeeHint', { tool: name })}</p>}
    </fieldset>
    <ConfirmDialog open={disconnecting} onClose={() => { if (!busy) setDisconnecting(false); }}
      title={t('disconnectTitle', { tool: name })} message={t('disconnectMessage', { tool: name })}
      confirmLabel={t('disconnect')} busy={busy} onConfirm={() => void run(async () => {
        const result = await api.me.tools.disconnect(account.server);
        setConfirmed(false); setStarted(null); setUrl(''); setAwaiting(false); setDisconnecting(false);
        if (result.provider_revocation !== 'accepted') setNote(t('revocationNote'));
      })} />
  </section>;
}
