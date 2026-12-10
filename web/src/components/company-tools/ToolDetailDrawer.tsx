import { useState } from 'react';
import { useIntl } from 'react-intl';
import { formatDateTime } from '@/lib/company-time';
import { api, type CompanyToolSource } from '@/lib/api';
import { formatError } from '@/lib/toast';
import type { AgentLite } from '@/components/mcp/AgentSelect';
import { Badge, Button, Sheet, SheetContent, SheetHeader, SheetTitle, SheetDescription } from '@/components/mds';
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
      {source.fingerprint_mismatch_agents.length > 0 && <p role="status" className="rounded-lg border border-surface-border p-3 text-sm">{t('changedHint')} {source.fingerprint_mismatch_agents.map(id => agents.find(a => a.name === id)?.display_name || id).join('、')}</p>}
      {!personal && <section className="space-y-2"><h3 className="font-medium">{t('auth')}</h3><Badge variant="secondary">{t(`auth.${source.auth_mode}`)}</Badge><p className="text-xs text-muted-foreground">{t(source.kind === 'remote' ? 'remoteAuthHint' : 'localAuthHint')}</p></section>}
      <section className="space-y-3"><h3 className="font-medium">{t('assignedAgents')} <span className="font-mono text-muted-foreground">{source.assigned_agents.length}</span></h3>
        <div className="divide-y divide-surface-border rounded-lg border border-surface-border">{source.assigned_agents.map(id => <div key={id} className="flex items-center justify-between gap-3 p-3"><span className="min-w-0 break-words">{agents.find(a => a.name === id)?.display_name || id}</span><Button size="sm" variant="ghost" disabled={busy || !ready} aria-label={`${t('unassign')} ${agents.find(a => a.name === id)?.display_name || id}`} onClick={() => void mutate(() => api.companyTools.unassign(source.server, id))}>{t('unassign')}</Button></div>)}</div>
        {source.assigned_agents.length === 0 && <p className="text-sm text-muted-foreground">{t('unassigned')}</p>}
        <Button variant="outline" disabled={busy || !ready || !source.enabled || !source.platform_supported} onClick={onAssign}>{t('assign')}</Button>
      </section>
      <section className="space-y-2"><h3 className="font-medium">{t('toolCount')}: {source.tool_count ?? '—'}</h3><p className="text-xs text-muted-foreground">{source.tools_seen_at ? formatDateTime(source.tools_seen_at, { locale: intl.locale, dateStyle: 'medium', timeStyle: 'short' }) : t('notSeen')}</p><p className="text-sm text-muted-foreground">{t('permissionHint')}</p></section>
      <div className="mt-auto border-t border-surface-border pt-4"><Button variant="outline" disabled={busy} onClick={onClose}>{t('close')}</Button></div>
    </SheetContent>
  </Sheet>;
}
