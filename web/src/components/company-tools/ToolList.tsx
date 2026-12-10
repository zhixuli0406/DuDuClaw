import { useState } from 'react';
import { useIntl } from 'react-intl';
import { formatDateTime } from '@/lib/company-time';
import { Link } from 'react-router';
import { ChevronRight, Package } from 'lucide-react';
import { Badge, Button, Input } from '@/components/mds';
import type { CompanyToolsList, CompanyToolSource, CompanyToolCatalogItem } from '@/lib/api';

export function toolStatus(source: CompanyToolSource): string {
  if (!source.platform_supported) return 'unsupported';
  if (source.fingerprint_mismatch_agents.length) return 'changed';
  return source.enabled ? 'enabled' : 'disabled';
}
export function toolStatusClass(source: CompanyToolSource): string {
  const status = toolStatus(source);
  if (status === 'enabled') return 'bg-emerald-500/10 text-emerald-700 dark:text-emerald-400';
  if (status === 'changed' || status === 'unsupported') return 'bg-amber-500/10 text-amber-800 dark:text-amber-300';
  return 'text-muted-foreground';
}
const priority: Record<string, number> = { changed: 0, unsupported: 1, enabled: 2, disabled: 3 };
const builtinNames = { google: 'Google Workspace', github: 'GitHub', odoo: 'Odoo' };
const builtinLinks = { google: '/manage/integrations?tab=google', github: '/manage/integrations?tab=mcp', odoo: '/manage/integrations?tab=odoo' };

export function ToolList({ data, personal, onSelect, onAdd, onBuiltin, children }: {
  data: CompanyToolsList;
  personal: boolean;
  onSelect: (source: CompanyToolSource) => void;
  onAdd: (item: CompanyToolCatalogItem) => void;
  children?: React.ReactNode;
  onBuiltin?: (tab: 'google' | 'odoo') => void;
}) {
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: `companyTools.${key}` });
  const [query, setQuery] = useState('');
  const ready = data.registry_state === 'ok';
  const sources = [...data.sources].sort((a, b) => priority[toolStatus(a)] - priority[toolStatus(b)] || a.server.localeCompare(b.server))
    .filter(s => `${s.display_name ?? ''} ${s.server}`.toLocaleLowerCase().includes(query.toLocaleLowerCase()));
  const available = data.catalog.filter(item => !data.sources.some(source => source.server === item.id));
  const cell = 'px-4 py-3 text-left';
  return <div className="space-y-8">
    <section aria-labelledby="builtin-tools-title" className="space-y-3">
      <h2 id="builtin-tools-title" className="font-semibold">{t('builtin')}</h2>
      <p className="text-sm text-muted-foreground">{t('builtinHint')}</p>
      <div className="divide-y divide-surface-border rounded-xl border border-surface-border bg-surface">
        {data.builtin.map(item => <div key={item.name} className="flex flex-wrap items-center gap-3 p-4">
          <span className="grid size-9 place-items-center rounded-lg bg-surface-hover"><Package className="size-4" /></span>
          <span className="min-w-0 flex-1 font-medium">{builtinNames[item.name]}</span>
          <Badge variant="secondary">{t(item.enabled ? 'enabled' : 'disabled')}</Badge>
          {onBuiltin && item.name !== 'github' ? <Button variant="outline" onClick={() => onBuiltin(item.name as 'google' | 'odoo')}>{t('settings')}<ChevronRight /></Button> : <Link className="inline-flex min-h-11 items-center gap-1 rounded-md border border-surface-border px-3 text-sm" to={builtinLinks[item.name]}>{t('settings')}<ChevronRight className="size-4" /></Link>}
        </div>)}
      </div>
    </section>
    <section aria-labelledby="joined-tools-title" className="space-y-3">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div><h2 id="joined-tools-title" className="font-semibold">{t('joined')} <span className="font-mono text-muted-foreground">{ready ? data.sources.length : '—'}</span></h2>
          <p className="mt-1 text-sm text-muted-foreground">{t('joinedHint')}</p></div>
        <Input type="search" aria-label={t('search')} placeholder={t('search')} value={query} onChange={e => setQuery(e.target.value)} className="w-full sm:w-64" />
      </div>
      {!ready ? <p className="rounded-xl border border-surface-border p-6 text-sm text-muted-foreground">{t('registryEmpty')}</p> : sources.length === 0 ?
        <div role="status" className="rounded-xl border border-dashed border-surface-border p-8 text-center"><Package className="mx-auto mb-3 size-6 text-muted-foreground" /><p>{t(query ? 'noResults' : 'empty')}</p><p className="mt-2 text-sm text-muted-foreground">{t('emptyHint')}</p></div> : <>
          <div className="hidden overflow-hidden rounded-xl border border-surface-border bg-surface md:block">
            <table className="w-full text-sm"><thead className="bg-surface-hover text-xs text-muted-foreground"><tr>
              {['tool', 'kind', 'status', ...(!personal ? ['auth'] : []), 'agents', ...(!personal ? ['members'] : []), 'lastSeen'].map(key => <th scope="col" className={cell} key={key}>{t(key)}</th>)}
            </tr></thead><tbody className="divide-y divide-surface-border">
              {sources.map(source => <tr key={source.server} aria-disabled={!source.platform_supported} className="hover:bg-surface-hover">
                <th scope="row" className={cell}><button className="min-h-11 text-left font-medium text-foreground hover:underline" onClick={() => onSelect(source)}>{source.display_name || source.server}</button>{source.origin === 'migrated' && <p className="text-xs font-normal text-muted-foreground">{t('migrated')}</p>}</th>
                <td className={cell}>{t(source.kind === 'remote' ? 'remote' : 'local')}</td>
                <td className={cell}><Badge variant="secondary" className={toolStatusClass(source)}>{t(toolStatus(source))}</Badge></td>
                {!personal && <td className={cell}>{t(`auth.${source.auth_mode}`)}</td>}
                <td className={`${cell} font-mono`}>{source.assigned_agents.length}</td>
                {!personal && <td className={`${cell} font-mono`}>{source.auth_mode === 'member' ? source.member_connected_count ?? 0 : '—'}</td>}
                <td className={`${cell} text-xs text-muted-foreground`}>{source.tools_seen_at ? formatDateTime(source.tools_seen_at, { locale: intl.locale, month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' }) : t('notSeen')}</td>
              </tr>)}
            </tbody></table>
          </div>
          <div className="space-y-3 md:hidden">{sources.map(source => <button key={source.server} aria-disabled={!source.platform_supported} onClick={() => onSelect(source)} className="flex w-full items-center gap-3 rounded-xl border border-surface-border bg-surface p-4 text-left">
            <div className="min-w-0 flex-1"><p className="break-words font-medium">{source.display_name || source.server}</p><p className="mt-1 text-xs text-muted-foreground">{t(source.kind === 'remote' ? 'remote' : 'local')} · {t('agents')}: {source.assigned_agents.length}</p></div><Badge variant="secondary" className={toolStatusClass(source)}>{t(toolStatus(source))}</Badge><ChevronRight className="size-4 shrink-0" />
          </button>)}</div>
        </>}
    </section>
    <section id="catalog" aria-labelledby="catalog-tools-title" className="space-y-3">
      <h2 id="catalog-tools-title" className="font-semibold">{t('catalog')}</h2><p className="text-sm text-muted-foreground">{t('catalogHint')}</p>
      <div className="grid gap-3 sm:grid-cols-2 xl:grid-cols-4">{available.map(item => <div key={item.id} className="flex flex-col gap-3 rounded-xl border border-surface-border bg-surface p-4">
        <h3 className="font-medium">{item.name}</h3><p className="flex-1 text-sm text-muted-foreground">{item.description}</p><div className="flex items-center justify-between gap-2"><Badge variant="secondary">{t(item.remote ? 'remote' : 'local')}</Badge><Button variant="outline" size="sm" disabled={!ready} onClick={() => onAdd(item)} aria-label={`${t('add')} ${item.name}`}>{t('add')}</Button></div>
      </div>)}</div>
      {available.length === 0 && <p className="text-sm text-muted-foreground">{t('catalogEmpty')}</p>}
      {children}
    </section>
  </div>;
}
