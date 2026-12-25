import { formatDateTime, useCompanyTimeZone } from '@/lib/company-time';
import { useCallback, useEffect, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { Link, useSearchParams } from 'react-router';
import { api, type PersonalGoogleStatus } from '@/lib/api';
import { DriveWriteMemberCard } from '@/components/connections/DriveWriteMemberCard';
import { DriveWriteConfirmations } from '@/components/connections/DriveWriteConfirmationCard';
import { OdooConnectionCard } from '@/components/connections/OdooConnectionCard';
import { GoogleSigninCard } from '@/components/connections/GoogleSigninCard';
import { ToolAccountsCard } from '@/components/me/ToolAccountsCard';
import { StandingSendGrants } from '@/components/connections/StandingSendGrants';
import { ChatLinkCard } from '@/components/connections/ChatLinkCard';
import { useAuthStore } from '@/stores/auth-store';
import { toast } from '@/lib/toast';
import { Button, Card, CardContent, CardHeader, CardTitle, ErrorState, Input, Skeleton } from '@/components/mds';
import { GoogleDataDisclosure } from '@/components/GoogleDataDisclosure';
import { openExternalUrl } from '@/lib/external-link';
import { GOOGLE_ACCOUNTS_ORIGIN } from '@/lib/google-onboarding';
import { DRIVE_FILE_SCOPE, MEET_READ_SCOPE } from '@/lib/meeting/drive';

export function MyConnectionsPage() {
  const isAdmin = useAuthStore(state => state.user?.role === 'admin');
  useCompanyTimeZone();
  const intl = useIntl();
  const t = (id: string, values?: Record<string,string|number>) => intl.formatMessage({id},values);
  const [query, setQuery] = useSearchParams();
  const finishing = useRef<string|null>(null);
  const [status,setStatus] = useState<PersonalGoogleStatus|null>(null);
  const [error,setError] = useState<unknown>(null);
  const [busy,setBusy] = useState(false);
  const [paste,setPaste] = useState(false);
  const [redirectUri,setRedirectUri] = useState('');
  const [url,setUrl] = useState('');
  const [manualAuthUrl,setManualAuthUrl] = useState<string|null>(null);
  const [popupBlocked,setPopupBlocked] = useState(false);
  const [confirmed,setConfirmed] = useState<Record<string,boolean>>({});
  const [disconnectConfirmed,setDisconnectConfirmed] = useState(false);
  const [googleDataConfirmed,setGoogleDataConfirmed] = useState(false);
  const [meetingConfirmed,setMeetingConfirmed] = useState(false);
  const [driveToolsConfirmed,setDriveToolsConfirmed] = useState(false);
  const [chatSendConfirmed,setChatSendConfirmed] = useState(false);
  const [chatRequests,setChatRequests] = useState<Awaited<ReturnType<typeof api.personalGoogle.chatConfirmations>>['requests']>([]);
  const [disconnectNote,setDisconnectNote] = useState('');
  const load = useCallback(async () => {
    setError(null);
    try { setStatus(await api.personalGoogle.status()); setError(null); } catch(e) { setError(e); }
  },[]);
  useEffect(() => { void load(); const focus = () => void load(); window.addEventListener('focus',focus); return () => window.removeEventListener('focus',focus); },[load]);
  useEffect(() => {
    let active = true;
    const refresh = () => void api.personalGoogle.chatConfirmations().then(result => { if (active) setChatRequests(result.requests); }).catch(() => { if (active) setChatRequests([]); });
    refresh();
    const timer = window.setInterval(refresh, 3000);
    return () => { active = false; window.clearInterval(timer); };
  }, []);
  const run = useCallback(async (action:()=>Promise<unknown>) => {
    setBusy(true);
    try { await action(); await load(); } catch(e) { toast.error(e instanceof Error ? e.message : String(e)); } finally { setBusy(false); }
  },[load]);
  useEffect(() => {
    const state = query.get('google_state');
    if (!state || finishing.current === state) return;
    finishing.current = state;
    // Remove the nonce from browser history immediately; the code never
    // reaches this page and authentication remains in the normal WS client.
    setQuery(previous => { const next = new URLSearchParams(previous); next.delete('google_state'); return next; }, {replace:true});
    void run(()=>api.personalGoogle.finish(state));
  },[query,setQuery,run]);
  const connect = async (purpose?: 'meeting' | 'drive_tools' | 'chat_send') => {
    setBusy(true);
    setManualAuthUrl(null);
    setPopupBlocked(false);
    try {
      const started = await api.personalGoogle.start(googleDataConfirmed, purpose === 'meeting', purpose === 'drive_tools', purpose === 'chat_send');
      setChatSendConfirmed(false); setGoogleDataConfirmed(false); setMeetingConfirmed(false); setDriveToolsConfirmed(false);
      setRedirectUri(started.redirect_uri);
      setPaste(started.completion === 'paste');
      const opened = await openExternalUrl(started.authorization_url, { allowedOrigins: [GOOGLE_ACCOUNTS_ORIGIN] });
      if (!opened.opened && !opened.blocked) {
        toast.error(t('google.onboarding.connect.invalidAuthUrl'));
        return;
      }
      if (opened.blocked) {
        setManualAuthUrl(opened.url);
        setPopupBlocked(true);
      }
    }
    catch(e) { toast.error(e instanceof Error ? e.message : String(e)); }
    finally { setBusy(false); }
  };
  return <div className="mx-auto max-w-4xl space-y-6 p-6">
    <div><h1 className="text-2xl font-semibold">{t('myConnections.title')}</h1><p className="mt-2 text-sm text-muted-foreground">{t('myConnections.intro')}</p></div>
    {status && <>{(status.notices ?? []).map(notice => <p key={notice.id} role="status" className="rounded-lg border border-border p-3 text-sm">
      {t(notice.kind === 'google_identity_data_test' ? 'myConnections.testNoticeData' : 'myConnections.testNotice', { agent: notice.agent_id, time: formatDateTime(notice.timestamp, { locale: intl.locale, year: 'numeric', month: 'numeric', day: 'numeric', hour: 'numeric', minute: 'numeric', second: 'numeric' }) })}
    </p>)}
    {!!status.authorization_requests?.length && <Card><CardHeader><CardTitle>{t('googleAuthorization.requests')}</CardTitle></CardHeader><CardContent>
      <ul className="space-y-3 text-sm">{status.authorization_requests.map(request => <li key={request.id}>
        {request.agent} · {t(`googleAuthorization.purpose.${request.purpose}`)} · {t(`googleAuthorization.status.${request.status}`)}
      </li>)}</ul>
    </CardContent></Card>}
    </>}
    <ToolAccountsCard />
    <Card><CardHeader><CardTitle>Google</CardTitle></CardHeader><CardContent className="space-y-3">
      {error ? <ErrorState error={error} onRetry={()=>void load()} /> : !status ? <Skeleton className="h-40 w-full" /> : <>
      {status.connection && <><p className="font-medium">{status.connection.account_email}</p><p className="text-sm">{t(`myConnections.status.${status.connection.status}`)}</p>
        <Link to="/mail" className="text-sm underline">{t('nav.mail')}</Link>
        {status.connection.account_email.toLowerCase() !== status.login_email.toLowerCase() && <p className="text-sm text-warning">{t('myConnections.different',{email:status.login_email})}</p>}
        <p className="text-sm">{t('myConnections.connectedAt',{time:formatDateTime(status.connection.connected_at, { locale: intl.locale, year: 'numeric', month: 'numeric', day: 'numeric', hour: 'numeric', minute: 'numeric', second: 'numeric' })})}</p>
        <p className="text-sm">{t('myConnections.services')}: {['gmail','calendar','drive','spreadsheets','documents','presentations','forms','tasks','chat'].filter(service=>status.connection!.local_purposes?.includes(service === 'drive' ? 'drive_tools' : service === 'chat' ? 'chat_read' : 'base') && status.connection!.granted_scopes.some(scope=>service === 'drive' ? ['https://www.googleapis.com/auth/drive.readonly','https://www.googleapis.com/auth/drive'].includes(scope) : scope.includes(service))).map(service=>t(`myConnections.service.${service}`)).join('、') || t('myConnections.noServices')}</p>
      </>}
      {!status.client_configured && <p>{t('myConnections.noClient')}</p>}
      {status.client_configured && !status.connection && (
        <p role="status" data-testid="my-connections-company-app-ready" className="rounded-lg border border-brand/30 bg-brand/5 p-3 text-xs text-foreground">
          {t('myConnections.companyAppReady')}
        </p>
      )}
      {!status.integration_enabled && <p className="text-sm text-warning">{t('myConnections.integrationOff')}</p>}
      {status.requires_login && <p className="text-sm text-warning">{t('myConnections.loginAgain')}</p>}
      <p className="text-xs text-muted-foreground">{t('myConnections.testing')}</p>
      {status.chat_read && status.connection?.status === 'connected' && (!status.connection.local_purposes?.includes('chat_read') || !['chat.spaces.readonly', 'chat.messages.readonly'].every(scope => status.connection!.granted_scopes.includes(`https://www.googleapis.com/auth/${scope}`))) && <p role="status" className="text-sm text-warning">{t('myConnections.reconnectChat')}</p>}
      {status.chat_read && <p className="text-sm text-muted-foreground">{t('google.chatRead.hint')}</p>}
      {status.connection && <section className="space-y-3 rounded-lg border border-border p-4">
        <h2 className="font-medium">{t('google.chatSend.title')}</h2>
        <p className="text-sm">{t('google.chatSend.hint')}</p>
        <p role="status" className="text-sm">{t(status.chat_send && status.integration_enabled && status.connection.status === 'connected' && status.connection.local_purposes?.includes('chat_send') && status.connection.granted_scopes.some(scope => ['https://www.googleapis.com/auth/chat.messages.create', 'https://www.googleapis.com/auth/chat.messages'].includes(scope)) ? 'myConnections.chatSend.enabled' : 'myConnections.chatSend.missing')}</p>
        <label className="flex items-start gap-2 text-sm"><input type="checkbox" checked={chatSendConfirmed} onChange={e=>setChatSendConfirmed(e.target.checked)}/>{t('myConnections.chatSend.consent')}</label>
        <Button variant="outline" disabled={busy||!status.chat_send||!status.client_configured||status.requires_login||!googleDataConfirmed||!chatSendConfirmed} onClick={()=>void connect('chat_send')}>{t('myConnections.chatSend.authorize')}</Button>
      </section>}
      <GoogleDataDisclosure confirmed={googleDataConfirmed} onConfirmedChange={setGoogleDataConfirmed}/>
      <Button disabled={busy||!status.client_configured||status.requires_login||!googleDataConfirmed} onClick={()=>void connect()}>{status.connection ? t('myConnections.reconnect') : t('myConnections.connect')}</Button>
      {status.connection && <section className="space-y-3 rounded-lg border border-border p-4" aria-labelledby="meeting-google-consent">
        <h2 id="meeting-google-consent" className="font-medium">{t('meeting.drive.consentTitle')}</h2>
        <p className="text-sm leading-6">{t('meeting.drive.consentDescription')}</p>
        <ul className="space-y-2 text-xs text-muted-foreground"><li className="break-all">{DRIVE_FILE_SCOPE}</li><li className="break-all">{MEET_READ_SCOPE}</li></ul>
        <label className="flex items-start gap-2 text-sm"><input type="checkbox" checked={meetingConfirmed} onChange={e=>setMeetingConfirmed(e.target.checked)}/>{t('meeting.drive.consentConfirm')}</label>
        <Button variant="outline" disabled={busy||!status.client_configured||status.requires_login||!googleDataConfirmed||!meetingConfirmed} onClick={()=>void connect('meeting')}>{t('meeting.drive.authorize')}</Button>
        <p className="text-xs text-muted-foreground">{t('meeting.drive.revokeHint')}</p>
        <Link to="/meeting-transcripts" className="text-sm underline">{t('meeting.title')}</Link>
      </section>}
      {status.connection && <section className="space-y-3 rounded-lg border border-border p-4" aria-labelledby="drive-tools-google-consent">
        <h2 id="drive-tools-google-consent" className="font-medium">{t('myConnections.driveTools.title')}</h2>
        <p className="text-sm leading-6">{t('myConnections.driveTools.description')}</p>
        <p className="text-sm leading-6">{t('myConnections.driveTools.chatAttachments')}</p>
        <p className="break-all text-xs text-muted-foreground">https://www.googleapis.com/auth/drive.readonly</p>
        <label className="flex items-start gap-2 text-sm"><input type="checkbox" checked={driveToolsConfirmed} onChange={e=>setDriveToolsConfirmed(e.target.checked)}/>{t('myConnections.driveTools.confirm')}</label>
        <Button variant="outline" disabled={busy||!status.client_configured||status.requires_login||!googleDataConfirmed||!driveToolsConfirmed} onClick={()=>void connect('drive_tools')}>{t('myConnections.driveTools.authorize')}</Button>
      </section>}
      {redirectUri&&<div className="space-y-2"><label htmlFor="google-registered-return">{t('myConnections.registeredReturn')}</label><Input id="google-registered-return" readOnly value={redirectUri}/><Button variant="outline" onClick={()=>void navigator.clipboard.writeText(redirectUri).catch(e=>toast.error(e instanceof Error?e.message:String(e)))}>{t('myConnections.copyReturn')}</Button></div>}
      {popupBlocked && manualAuthUrl && <div role="status" data-testid="my-connections-popup-fallback" className="space-y-2 rounded-lg border border-warning/40 bg-warning/10 p-3 text-xs"><p className="font-medium text-foreground">{t('google.onboarding.popupBlocked.title')}</p><p className="text-muted-foreground">{t('google.onboarding.popupBlocked.hint')}</p><a href={manualAuthUrl} target="_blank" rel="noopener noreferrer" className="inline-block font-medium text-brand underline">{t('google.onboarding.popupBlocked.openLink')}</a><Button type="button" size="sm" variant="outline" onClick={()=>void navigator.clipboard.writeText(manualAuthUrl).catch(e=>toast.error(e instanceof Error?e.message:String(e)))}>{t('common.copy')}</Button></div>}
      {disconnectNote&&<p className="text-sm text-warning">{disconnectNote}</p>}
      {status.connection && <div className="space-y-2"><label className="flex items-center gap-2 text-sm"><input type="checkbox" checked={disconnectConfirmed} onChange={e=>setDisconnectConfirmed(e.target.checked)}/>{t('myConnections.disconnectConfirm')}</label><Button variant="outline" disabled={busy||!disconnectConfirmed} onClick={()=>void run(async()=>{const result=await api.personalGoogle.disconnect();setDisconnectNote(result.provider_note??'');})}>{t('myConnections.disconnect')}</Button></div>}
      {paste && <div className="space-y-2"><p className="text-sm">{t('myConnections.pasteHint')}</p><label htmlFor="google-return-url">{t('myConnections.returnUrl')}</label><Input id="google-return-url" type="url" value={url} onChange={e=>setUrl(e.target.value)} autoComplete="off"/><Button disabled={busy||!url} onClick={()=>void run(async()=>{await api.personalGoogle.paste(url);setUrl('');setPaste(false);})}>{t('myConnections.finish')}</Button></div>}
      </>}
    </CardContent></Card>
    {status && !error && <DriveWriteMemberCard status={status} onRefresh={load} onStarted={started => { setRedirectUri(started.redirect_uri); setPaste(started.completion === 'paste'); }} />}
    <StandingSendGrants />
    <OdooConnectionCard />
    <GoogleSigninCard />
    <DriveWriteConfirmations />
    <ChatLinkCard canManage={isAdmin} />
    {chatRequests.map(request => <Card key={request.id}><CardHeader><CardTitle>{t('myConnections.chatSend.confirmTitle')}</CardTitle></CardHeader><CardContent className="space-y-3">
      <p>{request.employee} · {request.account}</p><p className="break-all">{request.space} {request.thread ?? ''}</p>
      <pre className="whitespace-pre-wrap break-words rounded-lg border border-border p-4 font-sans text-sm">{request.text_display}</pre>
      <p className="text-sm">{t('myConnections.chatSend.egress')}</p><p>{t('myConnections.chatSend.expires', {time:formatDateTime(request.expires_at, { locale: intl.locale, year: 'numeric', month: 'numeric', day: 'numeric', hour: 'numeric', minute: 'numeric', second: 'numeric' })})}</p>
      <div className="flex gap-2"><Button disabled={busy||Date.parse(request.expires_at)<=Date.now()} onClick={()=>void run(async()=>{await api.personalGoogle.confirmChat(request.id,true);setChatRequests(rows=>rows.filter(r=>r.id!==request.id));})}>{t('myConnections.chatSend.confirm')}</Button>
      <Button variant="outline" disabled={busy} onClick={()=>void run(async()=>{await api.personalGoogle.confirmChat(request.id,false);setChatRequests(rows=>rows.filter(r=>r.id!==request.id));})}>{t('myConnections.chatSend.cancel')}</Button></div>
    </CardContent></Card>)}
    {status && <><Card><CardHeader><CardTitle>{t('myConnections.employees')}</CardTitle></CardHeader><CardContent className="space-y-4">
      {status.requests.length===0 && <p className="text-sm text-muted-foreground">{t('myConnections.noEmployees')}</p>}
      {status.requests.map(request=><div key={request.agent_id} className="space-y-2 rounded border border-border p-3">
        <Link className="font-medium underline" to={`/agents/${encodeURIComponent(request.agent_id)}/connections`}>{request.agent_id}</Link>
        <p className="text-sm">{request.allowed===null ? t('myConnections.awaiting') : request.allowed ? t('myConnections.allowed') : t('myConnections.declined')}</p>
        <p className="text-sm">{t(`myConnections.requesters.${request.requesters}`)} {request.bound_people.map(person=>`${person.name} (${person.email})`).join('、')}</p>
        <p className="text-xs text-muted-foreground">{t('myConnections.channels',{channels:request.channels.join('、')||t('myConnections.noChannels')})} {t('myConnections.publicDenied')}</p>
        {request.allowed!==true && <label className="flex items-center gap-2 text-sm"><input type="checkbox" checked={confirmed[request.agent_id]??false} onChange={e=>setConfirmed({...confirmed,[request.agent_id]:e.target.checked})}/>{t('myConnections.sharedConfirm')}</label>}
        <div className="flex gap-2">{request.allowed!==true && <Button disabled={busy||!confirmed[request.agent_id]} onClick={()=>void run(()=>api.personalGoogle.consent(request.agent_id,true))}>{t('myConnections.allow')}</Button>}<Button variant="outline" disabled={busy||request.allowed===false} onClick={()=>void run(()=>api.personalGoogle.consent(request.agent_id,false))}>{t('myConnections.deny')}</Button></div>
      </div>)}
    </CardContent></Card>
    <Card><CardHeader><CardTitle>{t('myConnections.delegated')}</CardTitle></CardHeader><CardContent><p className="text-sm text-muted-foreground">{t('myConnections.adminManaged')}</p>{status.delegated.map(row=><p key={row.agent_id}>{row.agent_id} — {row.email}</p>)}</CardContent></Card>
    <Card><CardHeader><CardTitle>{t('myConnections.history')}</CardTitle></CardHeader><CardContent><p className="text-xs text-muted-foreground">{t('myConnections.historyHint')}</p>{status.recent_usage.map((row,index)=><div className="mt-2 flex flex-wrap gap-3 text-sm" key={`${row.timestamp}-${index}`}><time>{formatDateTime(row.timestamp, { locale: intl.locale, year: 'numeric', month: 'numeric', day: 'numeric', hour: 'numeric', minute: 'numeric', second: 'numeric' })}</time><span>{row.agent_id}</span><span>{row.tool_name}</span><span>{t(row.success?'myConnections.success':'myConnections.failure')}</span></div>)}</CardContent></Card>
    </>}
  </div>;
}
