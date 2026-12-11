import { useEffect, useState } from 'react';
import { useIntl } from 'react-intl';
import { formatDateTime } from '@/lib/company-time';
import { api, type CompanyToolSource } from '@/lib/api';
import { formatError } from '@/lib/toast';
import type { AgentLite } from '@/components/mcp/AgentSelect';
import { Badge, Button, Sheet, SheetContent, SheetHeader, SheetTitle, SheetDescription } from '@/components/mds';
import { Link } from 'react-router';
import { RemoteConnectDialog } from '@/components/mcp/RemoteServersTab';
import { ToolEffectsPanel } from '@/components/mcp/ToolEffectsPanel';
import { AgentSelect } from '@/components/mcp/AgentSelect';
import { toolStatus } from './ToolList';

export function ToolDetailDrawer({ source, agents, personal, ready, onClose, onAssign, onChanged }: {
  source: CompanyToolSource;
  agents: ReadonlyArray<AgentLite>;
  personal: boolean;
  ready: boolean;
  onClose: () => void;
  onAssign: () => void;
  onChanged: () => Promise<void>;
}) {
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: `companyTools.${key}` });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [mode, setMode] = useState(source.auth_mode);
  const [acknowledged, setAcknowledged] = useState(false);
  const [connecting, setConnecting] = useState(false);
  const [reviewing, setReviewing] = useState<string | null>(null);
  const [reviewedFingerprint, setReviewedFingerprint] = useState<string | null>(null);
  const [reviewAck, setReviewAck] = useState(false);
  const [removing, setRemoving] = useState(false);
  const [removeAck, setRemoveAck] = useState(false);
  const [agentId, setAgentId] = useState(source.assigned_agents[0] ?? '');
  const [effectsVersion, setEffectsVersion] = useState(0);
  const assigned = source.assigned_agents.map(id => agents.find(a => a.name === id) ?? { name: id, display_name: id });
  useEffect(() => { setMode(source.auth_mode); setAcknowledged(false); }, [source.auth_mode]);
  const saveMode = async () => {
    if (personal || mode === 'none' || mode === source.auth_mode || (mode === 'company' && !acknowledged)) return;
    setBusy(true); setError(null);
    try {
      await api.companyTools.setAuthMode(source.server, mode, mode === 'company' && acknowledged);
      await onChanged();
      if (mode === 'company') setConnecting(true);
    } catch (e) { setError(formatError(e)); }
    finally { setBusy(false); }
  };
  const mutate = async (action: () => Promise<unknown>) => {
    setBusy(true); setError(null);
    try { await action(); await onChanged(); }
    catch (e) { setError(formatError(e)); }
    finally { setBusy(false); }
  };
  return <Sheet open onOpenChange={open => { if (!open && !busy) onClose(); }}>
    <SheetContent showClose={false} className="inset-x-0 bottom-0 top-auto h-[90dvh] w-full max-w-none overflow-y-auto rounded-t-xl md:inset-y-0 md:left-auto md:right-0 md:h-full md:w-[560px] md:max-w-[560px] md:rounded-none">
      <SheetHeader><SheetTitle>{source.display_name || source.server}</SheetTitle><SheetDescription>{t(source.kind === 'remote' ? 'remote' : 'local')} · {t(toolStatus(source))}</SheetDescription></SheetHeader>
      {error && <p role="alert" className="rounded-lg border border-destructive/30 p-3 text-destructive">{error}</p>}
      <div className="flex items-start justify-between gap-4 rounded-xl border border-surface-border p-4"><div><h3 className="font-medium">{t('enableTool')}</h3><p className="mt-1 text-xs text-muted-foreground">{t('disableHint')}</p></div>
        <button role="switch" aria-checked={source.enabled} aria-label={t('enableTool')} disabled={busy || !ready || (!source.enabled && !source.platform_supported)} onClick={() => void mutate(() => source.enabled ? api.companyTools.disable(source.server) : api.companyTools.enable({ server: source.server }))} className={`relative mt-1 h-6 w-11 shrink-0 rounded-full disabled:opacity-50 ${source.enabled ? 'bg-brand' : 'bg-muted'}`}><span className={`absolute top-0.5 size-5 rounded-full bg-surface transition-transform motion-reduce:transition-none ${source.enabled ? 'left-0.5 translate-x-5' : 'left-0.5'}`} /></button>
      </div>
      {!source.platform_supported && <p role="status" className="text-sm text-muted-foreground">{t('unsupportedHint')}</p>}
      {source.fingerprint_mismatch_agents.length > 0 && <section className="space-y-3 rounded-lg border border-warning/30 p-3">
        <p role="status" className="text-sm">{t('changedHint')}</p><p className="text-xs text-muted-foreground">{t('reconfirmHint')}</p>
        {source.fingerprint_mismatch_agents.map(id => <div key={id} className="space-y-2">
          <div className="flex flex-wrap items-center justify-between gap-2"><span>{agents.find(a => a.name === id)?.display_name || id}</span>
            <Button variant="outline" disabled={busy || !ready || !source.current_fingerprints?.[id]} onClick={() => { setReviewing(id); setReviewedFingerprint(source.current_fingerprints?.[id] ?? null); setReviewAck(false); }}>{t('reviewSettings')}</Button></div>
          {reviewing === id && <div className="space-y-2">
            <Link className="text-sm underline" to={`/agents/${encodeURIComponent(id)}/edit`}>{t('inspectSettings')}</Link>
            <p className="break-all font-mono text-xs">{reviewedFingerprint}</p>
            <label className="flex min-h-11 items-center gap-2"><input type="checkbox" checked={reviewAck} disabled={busy} onChange={e => setReviewAck(e.target.checked)} />{t('reconfirmAck')}</label>
            <Button disabled={busy || !ready || !reviewAck || !reviewedFingerprint || reviewedFingerprint !== source.current_fingerprints?.[id]} onClick={() => void mutate(async () => { await api.companyTools.reconfirm(source.server, id, reviewedFingerprint!); setReviewing(null); setReviewAck(false); })}>{t('reconfirm')}</Button>
          </div>}
        </div>)}
      </section>}
      {!personal && <section className="space-y-2"><h3 className="font-medium">{t('auth')}</h3>
        {source.kind === 'remote' && source.auth_mode !== 'none' ? <>
          <fieldset disabled={busy || !ready} className="space-y-2" aria-label={t('auth')}>
            {(['member', 'company'] as const).map(value => <label key={value} className="flex min-h-11 items-center gap-2"><input type="radio" name="tool-auth" checked={mode === value} onChange={() => { setMode(value); setAcknowledged(false); }} />{t(`auth.${value}`)}</label>)}
          </fieldset>
          {mode === 'company' && mode !== source.auth_mode && <div className="space-y-2 rounded-lg border border-warning/30 p-3"><p className="text-sm">{t('sharedRisk')}</p><label className="flex min-h-11 items-center gap-2"><input type="checkbox" checked={acknowledged} disabled={busy} onChange={e => setAcknowledged(e.target.checked)} />{t('sharedAck')}</label></div>}
          {mode !== source.auth_mode && <Button disabled={busy || !ready || (mode === 'company' && !acknowledged)} onClick={() => void saveMode()}>{t(mode === 'company' ? 'saveAndSignIn' : 'saveAuth')}</Button>}
        </> : <Badge variant="secondary">{t(`auth.${source.auth_mode}`)}</Badge>}
        <p className="text-xs text-muted-foreground">{t(source.kind === 'remote' ? 'remoteAuthHint' : 'localAuthHint')}</p>
        {source.auth_mode === 'member' && <p role="status" className="text-sm">{t('memberHint')} <Link className="underline" to="/me/connections">{t('myConnections')}</Link></p>}
      </section>}
      <section className="space-y-3"><h3 className="font-medium">{t('assignedAgents')} <span className="font-mono text-muted-foreground">{source.assigned_agents.length}</span></h3>
        <div className="divide-y divide-surface-border rounded-lg border border-surface-border">{source.assigned_agents.map(id => <div key={id} className="flex items-center justify-between gap-3 p-3"><span className="min-w-0 break-words">{agents.find(a => a.name === id)?.display_name || id}</span><Button size="sm" variant="ghost" disabled={busy || !ready} aria-label={`${t('unassign')} ${agents.find(a => a.name === id)?.display_name || id}`} onClick={() => void mutate(() => api.companyTools.unassign(source.server, id))}>{t('unassign')}</Button></div>)}</div>
        {source.assigned_agents.length === 0 && <p className="text-sm text-muted-foreground">{t('unassigned')}</p>}
        <Button variant="outline" disabled={busy || !ready || !source.enabled || !source.platform_supported} onClick={onAssign}>{t('assign')}</Button>
      </section>
      <section className="space-y-2"><h3 className="font-medium">{t('toolCount')}: {source.tool_count ?? '—'}</h3><p className="text-xs text-muted-foreground">{source.tools_seen_at ? formatDateTime(source.tools_seen_at, { locale: intl.locale, dateStyle: 'medium', timeStyle: 'short' }) : t('notSeen')}</p><p className="text-sm text-muted-foreground">{t('permissionHint')}</p>
        {assigned.length > 0 && <div className="flex flex-wrap items-center gap-2"><AgentSelect agents={assigned} value={agentId} onChange={setAgentId} />
          <Button variant="outline" disabled={busy || !ready || !source.enabled || !source.platform_supported || !source.assigned_agents.includes(agentId) || source.fingerprint_mismatch_agents.includes(agentId)} onClick={() => void mutate(async () => { const result = await api.companyTools.refreshTools(source.server, agentId); if (result.ok === false || result.probe?.ok === false) throw new Error(result.reason || result.probe?.reason || t('probeFailed')); setEffectsVersion(v => v + 1); })}>{t('refreshTools')}</Button></div>}
        {!personal && source.auth_mode === 'member' && <p className="text-xs text-muted-foreground">{t('probeMemberHint')} <Link className="underline" to="/me/connections">{t('myConnections')}</Link></p>}
        {assigned.length > 0 && <ToolEffectsPanel key={effectsVersion} agents={assigned} server={source.server} />}
      </section>
      {removing && <div className="space-y-2 rounded-lg border border-destructive/30 p-3"><p>{t('removeHint')}</p><label className="flex min-h-11 items-center gap-2"><input type="checkbox" disabled={busy} checked={removeAck} onChange={e => setRemoveAck(e.target.checked)} />{t('removeAck')}</label><Button disabled={busy || !ready || !removeAck} onClick={() => void mutate(async () => { await api.companyTools.remove(source.server); onClose(); })}>{t('confirmRemove')}</Button></div>}
      <div className="mt-auto flex justify-between gap-3 border-t border-surface-border pt-4"><Button variant="outline" disabled={busy || !ready} onClick={() => { setRemoving(!removing); setRemoveAck(false); }}>{t('remove')}</Button><Button variant="outline" disabled={busy} onClick={onClose}>{t('close')}</Button></div>
      {connecting && <RemoteConnectDialog open agents={[]} initial={{ name: source.server, locked: true }} company={{ personal, authMode: 'company', acknowledgeSharedRisk: acknowledged }} onClose={() => setConnecting(false)} onConnected={() => { setConnecting(false); void onChanged(); }} />}
    </SheetContent>
  </Sheet>;
}
