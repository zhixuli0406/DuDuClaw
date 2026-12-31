import { useCallback, useEffect, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { useSearchParams } from 'react-router';
import { AlertTriangle, Loader2, Plus, ScanSearch, Terminal } from 'lucide-react';
import { api, type CompanyToolsList, type CompanyToolCatalogItem, type CompanyToolEnableParams } from '@/lib/api';
import { isAdminRevokedError, subscribeAdminRevocation } from '@/lib/company-tools-admin-guard';
import { formatError } from '@/lib/toast';
import { openExternal } from '@/lib/external-link';
import { useAuthStore } from '@/stores/auth-store';
import { useSystemStore } from '@/stores/system-store';
import { Button, Input, Dialog, DialogContent, DialogHeader, DialogTitle, DialogDescription, DialogFooter } from '@/components/mds';
import { McpRegistryTab } from '@/components/mcp/McpRegistryTab';
import type { AgentLite } from '@/components/mcp/AgentSelect';
import { ImportFromUrlDialog } from './McpPage';
import { RequiredEnvFields, missingRequiredEnv, requiredEnvPayload, unmaskedEnv } from '@/components/shared/RequiredEnvFields';
import { ToolList } from '@/components/company-tools/ToolList';
import { ToolDetailDrawer } from '@/components/company-tools/ToolDetailDrawer';
import { Tabs, TabsList, TabsTab, TabsPanel } from '@/components/mds';
import { RemoteServersTab, RemoteConnectDialog } from '@/components/mcp/RemoteServersTab';
import { GoogleIntegrationPage } from './GoogleIntegrationPage';
import { OdooPage } from './OdooPage';
import { McpKeysPage } from './McpKeysPage';
import { IdentityPage } from './IdentityPage';
import { AssignDialog } from '@/components/company-tools/AssignDialog';
import { UnmanagedAdoptDialog } from '@/components/company-tools/UnmanagedAdoptDialog';
import { AddCustomLocalDialog } from '@/components/company-tools/AddCustomLocalDialog';

const TABS = ['tools', 'google', 'odoo', 'keys', 'identity'] as const;
export function companyToolsTab(raw: string | null, personal: boolean): typeof TABS[number] {
  if (raw === 'identity' && personal) return 'tools';
  return TABS.find(tab => tab === raw) ?? 'tools';
}

export function CompanyToolsPage() {
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: `companyTools.${key}` });
  const personal = useSystemStore(s => s.status?.edition_profile) === 'personal';
  const admin = useAuthStore(s => s.user?.role) === 'admin';
  const [params, setParams] = useSearchParams();
  const tab = companyToolsTab(params.get('tab'), personal);
  const setTab = (value: string) => setParams(previous => { const next = new URLSearchParams(previous); next.set('tab', value); return next; });
  const [data, setData] = useState<CompanyToolsList | null>(null);
  const [agents, setAgents] = useState<AgentLite[]>([]);
  const [agentsError, setAgentsError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const [assigning, setAssigning] = useState<string | null>(null);
  const [adding, setAdding] = useState<CompanyToolCatalogItem | null>(null);
  const [importing, setImporting] = useState(false);
  const [rebuilding, setRebuilding] = useState(false);
  const [reviewingUnmanaged, setReviewingUnmanaged] = useState(false);
  const [addingCustomLocal, setAddingCustomLocal] = useState(false);
  const [confirmed, setConfirmed] = useState(false);
  const [busy, setBusy] = useState(false);
  const request = useRef(0);
  const clearAdminState = useCallback(() => {
    request.current += 1;
    setData(null);
    setAgents([]);
    setSelected(null);
    setAssigning(null);
    setAdding(null);
    setImporting(false);
    setRebuilding(false);
    setReviewingUnmanaged(false);
    setAddingCustomLocal(false);
  }, []);
  useEffect(() => subscribeAdminRevocation(clearAdminState), [clearAdminState]);
  const load = useCallback(async () => {
    const id = ++request.current;
    setLoading(true); setError(null);
    try { const result = await api.companyTools.list(); if (id === request.current) setData(result); }
    catch (e) {
      if (isAdminRevokedError(e)) clearAdminState();
      if (id === request.current) { setError(formatError(e)); setData(null); }
    }
    finally { if (id === request.current) setLoading(false); }
  }, [clearAdminState]);
  const loadAgents = useCallback(async () => {
    setAgentsError(null);
    try { const result = await api.agents.list(); setAgents(result.agents.map(a => ({ name: a.name, display_name: a.display_name }))); }
    catch (e) { setAgents([]); setAgentsError(formatError(e)); }
  }, []);
  useEffect(() => {
    if (!admin) { clearAdminState(); return; }
    void load(); void loadAgents();
    return () => { request.current++; };
  }, [admin, load, loadAgents, clearAdminState]);
  useEffect(() => {
    if (data && tab === 'tools' && params.get('view') === 'catalog') document.getElementById('catalog')?.scrollIntoView?.({ block: 'start' });
  }, [data, params, tab]);
  useEffect(() => {
    if (data && data.registry_state === 'ok' && tab === 'tools' && params.get('review') === 'unmanaged') {
      setReviewingUnmanaged(true);
    }
  }, [data, params, tab]);
  const closeUnmanagedDialog = useCallback(() => {
    setReviewingUnmanaged(false);
    if (params.get('review') === 'unmanaged') {
      setParams(previous => {
        const next = new URLSearchParams(previous);
        next.delete('review');
        return next;
      });
    }
  }, [params, setParams]);
  const ready = data?.registry_state === 'ok';
  const unmanagedSummary = data?.unmanaged_blocked_summary;
  const source = data?.sources.find(s => s.server === selected);
  const assignSource = data?.sources.find(s => s.server === assigning);
  const rebuild = async () => {
    if (!confirmed) return;
    setBusy(true); setError(null);
    try { await api.companyTools.rebuild(); setRebuilding(false); await load(); }
    catch (e) {
      if (isAdminRevokedError(e)) clearAdminState();
      setError(formatError(e));
    }
    finally { setBusy(false); }
  };
  if (!admin) return <p role="alert">{t('adminOnly')}</p>;
  return <div className="mx-auto w-full max-w-7xl space-y-6 pb-8">
    <header className="flex flex-wrap items-start justify-between gap-4"><div><h1 className="text-2xl font-semibold">{t(personal ? 'personalTitle' : 'title')}</h1><p className="mt-2 text-sm text-muted-foreground">{t(personal ? 'personalSubtitle' : 'subtitle')}</p></div><div className="flex flex-wrap items-center gap-2"><Button variant="outline" disabled={!ready || loading} onClick={() => setReviewingUnmanaged(true)}><ScanSearch />{t('unmanaged.scanButton')}</Button><Button variant="outline" disabled={!ready || loading} onClick={() => setAddingCustomLocal(true)}><Terminal />{t('customLocal.openButton')}</Button><Button disabled={!ready || loading} onClick={() => { setParams(previous => { const next = new URLSearchParams(previous); next.set('tab', 'tools'); next.set('view', 'catalog'); return next; }); }}><Plus />{t('addTool')}</Button></div></header>
    <Tabs value={tab} onValueChange={value => setTab(String(value))} variant="line">
      <TabsList className="mb-4 max-w-full overflow-x-auto" aria-label={t('tabsLabel')}>
        {TABS.filter(id => id !== 'identity' || !personal).map(id => <TabsTab key={id} value={id} className="min-h-11 shrink-0">{t(`tab.${id}`)}</TabsTab>)}
      </TabsList>
      <TabsPanel value="tools" className="space-y-6">
    {error && <div role="alert" className="space-y-3 rounded-xl border border-destructive/30 bg-destructive/5 p-4"><p>{error}</p><Button variant="outline" onClick={() => void load()} disabled={loading}>{t('retry')}</Button></div>}
    {loading && !data && <div role="status" className="flex items-center gap-3 rounded-xl border border-surface-border p-8"><Loader2 className="size-5 animate-spin motion-reduce:animate-none" />{t('loading')}</div>}
    {agentsError && <div role="alert" className="space-y-2"><p>{t('agentsError')} {agentsError}</p><Button variant="outline" onClick={() => void loadAgents()}>{t('retry')}</Button></div>}
    {data && <>
      {!ready && <div role="alert" className="flex items-start gap-3 rounded-xl border border-destructive/30 bg-destructive/5 p-4"><AlertTriangle className="mt-0.5 size-5 shrink-0 text-destructive" /><div className="space-y-2"><p className="font-medium">{t(`registry.${data.registry_state}`)}</p><p className="text-sm text-muted-foreground">{t('registryHint')}</p><Button variant="outline" disabled={busy} onClick={() => { setConfirmed(false); setRebuilding(true); }}>{t(data.registry_state === 'migration_failed' ? 'retry' : 'rebuild')}</Button></div></div>}
      {ready && unmanagedSummary && unmanagedSummary.blocked_instances > 0 && (
        <div role="alert" className="flex flex-wrap items-start justify-between gap-4 rounded-xl border border-warning/40 bg-warning/10 p-4">
          <div className="flex items-start gap-3">
            <AlertTriangle className="mt-0.5 size-5 shrink-0 text-warning" />
            <div className="space-y-1">
              <p className="font-medium text-foreground">
                {intl.formatMessage(
                  { id: 'companyTools.unmanaged.bannerTitle' },
                  { servers: unmanagedSummary.distinct_servers, agents: unmanagedSummary.affected_agents },
                )}
              </p>
              <p className="text-sm text-muted-foreground">
                {intl.formatMessage(
                  { id: 'companyTools.unmanaged.bannerHint' },
                  { instances: unmanagedSummary.blocked_instances },
                )}
              </p>
            </div>
          </div>
          <Button variant="outline" disabled={busy} onClick={() => setReviewingUnmanaged(true)}>
            {t('unmanaged.bannerAction')}
          </Button>
        </div>
      )}
      <ToolList data={data} personal={personal} onSelect={s => setSelected(s.server)} onAdd={setAdding} onBuiltin={setTab}>
        <div className="space-y-4 rounded-xl border border-surface-border p-4">
          <div className="flex flex-wrap items-center justify-between gap-3"><h3 className="font-medium">{t('publicRegistry')}</h3><Button variant="outline" disabled={!ready} onClick={() => setImporting(true)}>{t('importUrl')}</Button></div>
          {ready && <McpRegistryTab agents={agents} onInstalled={() => void load()} />}
        </div>
      </ToolList>
      {ready && <RemoteServersTab agents={agents} company={{ sources: data.sources, personal, onChanged: load }} /> }
    </>}
      </TabsPanel>
      <TabsPanel value="google">{tab === 'google' && <GoogleIntegrationPage />}</TabsPanel>
      <TabsPanel value="odoo">{tab === 'odoo' && <OdooPage />}</TabsPanel>
      <TabsPanel value="keys">{tab === 'keys' && <McpKeysPage />}</TabsPanel>
      {!personal && <TabsPanel value="identity">{tab === 'identity' && <IdentityPage />}</TabsPanel>}
    </Tabs>
    {source && !assigning && <ToolDetailDrawer key={source.server} source={source} agents={agents} personal={personal} ready={ready} onClose={() => setSelected(null)} onAssign={() => setAssigning(source.server)} onChanged={load} />}
    {assignSource && ready && <AssignDialog key={assignSource.server} source={assignSource} agents={agents} onClose={() => setAssigning(null)} onChanged={load} />}
    {adding && ready && <AddCatalogDialog item={adding} personal={personal} onClose={() => setAdding(null)} onEnabled={async server => { setAdding(null); await load(); setSelected(server); setAssigning(server); }} />}
    {importing && ready && <ImportFromUrlDialog agents={agents} onClose={() => setImporting(false)} onInstalled={() => void load()} />}
    {reviewingUnmanaged && ready && <UnmanagedAdoptDialog agents={agents} onClose={closeUnmanagedDialog} onAdopted={load} />}
    {addingCustomLocal && ready && <AddCustomLocalDialog agents={agents} onClose={() => setAddingCustomLocal(false)} onCreated={async server => { setAddingCustomLocal(false); await load(); setSelected(server); }} />}
    {rebuilding && <Dialog open onOpenChange={open => { if (!open && !busy) setRebuilding(false); }}><DialogContent showClose={false}><DialogHeader><DialogTitle>{t('rebuild')}</DialogTitle><DialogDescription>{t('rebuildHint')}</DialogDescription></DialogHeader>
      {error && <p role="alert" className="text-destructive">{error}</p>}
      <label className="flex min-h-11 items-start gap-3"><input type="checkbox" checked={confirmed} disabled={busy} onChange={e => setConfirmed(e.target.checked)} />{t('rebuildConfirm')}</label><DialogFooter><Button variant="outline" disabled={busy} onClick={() => setRebuilding(false)}>{t('close')}</Button><Button disabled={!confirmed || busy} onClick={() => void rebuild()}>{t(busy ? 'saving' : 'rebuild')}</Button></DialogFooter></DialogContent></Dialog>}
  </div>;
}

function AddCatalogDialog({ item, personal, onClose, onEnabled }: {
  item: CompanyToolCatalogItem;
  personal: boolean;
  onClose: () => void;
  onEnabled: (server: string) => Promise<void>;
}) {
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: `companyTools.${key}` });
  const [env, setEnv] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [oauth, setOauth] = useState<{ url: string; state: string } | null>(null);
  const [pasted, setPasted] = useState('');
  const [remote, setRemote] = useState<import('@/components/mcp/RemoteServersTab').RemoteConnectInitial | null>(null);
  const enable = async () => {
    setBusy(true); setError(null);
    try {
      let params: CompanyToolEnableParams;
      if (oauth) {
        params = { server: item.id, ...(pasted.trim() ? { url: pasted.trim() } : { state: oauth.state }) };
      } else {
        const { catalog } = await api.mcp.list();
        const template = catalog.find(c => c.id === item.id);
        if (!template) throw new Error(t('catalogUnavailable'));
        if (template.remote) { setRemote({ name: item.id, url: template.remote.url_hint, auth: template.remote.auth }); return; }
        params = { server: item.id, display_name: item.name, kind: 'stdio', redirect_origin: window.location.origin };
        params.definition = { ...template.default_def, env: { ...unmaskedEnv(template.default_def.env ?? {}), ...requiredEnvPayload(item.required_env, env) } };
      }
      const result = await api.companyTools.enable(params);
      setEnv({});
      if (result.authorize_url && result.state) {
        setOauth({ url: result.authorize_url, state: result.state });
        openExternal(result.authorize_url);
      } else { await onEnabled(item.id); }
    } catch (e) { setError(formatError(e)); }
    finally { setBusy(false); }
  };
  if (remote) return <RemoteConnectDialog open agents={[]} initial={remote} company={{ personal }} onClose={onClose} onConnected={(_, server) => void onEnabled(server)} />;
  return <Dialog open onOpenChange={open => { if (!open && !busy) onClose(); }}><DialogContent className="sm:max-w-lg" showClose={false}>
    <DialogHeader><DialogTitle>{t('add')} · {item.name}</DialogTitle><DialogDescription>{t('enableHint')}</DialogDescription></DialogHeader>
    {error && <p role="alert" className="text-destructive">{error}</p>}
    {!oauth && !item.remote && <RequiredEnvFields required={item.required_env} values={env} onChange={setEnv} />}
    {oauth && <div className="space-y-3"><p>{t('oauthHint')}</p><Button variant="outline" onClick={() => openExternal(oauth.url)}>{t('openSignIn')}</Button><Input aria-label={t('pasteCallback')} placeholder={t('pasteCallback')} value={pasted} onChange={e => setPasted(e.target.value)} /></div>}
    <DialogFooter><Button variant="outline" disabled={busy} onClick={onClose}>{t('close')}</Button><Button disabled={busy || (!oauth && !item.remote && missingRequiredEnv(item.required_env, env).length > 0)} onClick={() => void enable()}>{t(busy ? 'saving' : oauth ? 'finishSignIn' : 'enable')}</Button></DialogFooter>
  </DialogContent></Dialog>;
}
