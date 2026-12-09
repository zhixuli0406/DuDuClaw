import { useState } from 'react';
import { useIntl } from 'react-intl';
import { ArrowDown, ArrowUp, Plus, Trash2 } from 'lucide-react';
import { Button } from '@/components/mds';
import type { SelectOption } from '@/components/settings/controls';
import type { BrainCatalog } from '@/lib/api';
import { RowSelect } from '@/pages/agent-form/form-rows';

export interface FallbackChainEditorProps {
  primary: string;
  chain: string[];
  providers: SelectOption[];
  catalog?: BrainCatalog;
  readOnly: boolean;
  onChange: (chain: string[]) => void;
  error?: string;
}

export function FallbackChainEditor({ primary, chain, providers, catalog, readOnly, onChange, error }: FallbackChainEditorProps) {
  const intl = useIntl();
  const t = (id: string) => intl.formatMessage({ id });
  const [announcement, setAnnouncement] = useState('');
  const [adding, setAdding] = useState(false);
  const name = (runtime: string) => providers.find(p => p.value === runtime)?.label ?? intl.formatMessage({ id: 'brain.removed' }, { service: intl.formatMessage({ id: `agents.runtime.provider.${runtime}`, defaultMessage: runtime }) });
  const available = providers.filter(p => p.value !== primary && !chain.includes(p.value));
  const max = catalog?.max_fallback_hops ?? 3;
  const move = (index: number, offset: number) => {
    const next = [...chain];
    [next[index], next[index + offset]] = [next[index + offset], next[index]];
    onChange(next);
    setAnnouncement(intl.formatMessage({ id: 'brain.moved' }, { service: name(chain[index]), number: index + offset + 1 }));
  };
  return <div className="space-y-3 py-3">
    <div><h4 className="text-sm font-medium">{t('brain.fallback.title')}</h4><p className="text-xs text-muted-foreground">{t('brain.fallback.help')}</p></div>
    {readOnly && <p className="text-xs text-muted-foreground">{t('brain.adminOnly')}</p>}
    {!chain.length && <p className="rounded-lg border border-dashed p-3 text-sm text-muted-foreground">{t('brain.fallback.empty')}</p>}
    <ol aria-label={t('brain.fallback.title')} className="space-y-2">
      {chain.map((runtime, index) => <li key={runtime} aria-label={intl.formatMessage({ id: 'brain.hopLabel' }, { number: index + 1, service: name(runtime) })} className="flex flex-wrap items-center gap-3 rounded-lg border p-3">
        <span className="text-sm tabular-nums text-muted-foreground">{index + 1}</span>
        <div className="min-w-0 flex-1 text-sm"><div>{name(runtime)}</div><p className="text-xs text-muted-foreground">{t(providers.some(p => p.value === runtime) ? 'brain.fallback.autoModel' : 'brain.fallback.removed')}</p>
          {!!catalog?.runtimes.find(row => row.id === runtime)?.effort_levels.length && <p className="text-xs text-muted-foreground">{t('brain.effort.supported')}</p>}
        </div>
        {!readOnly && <div className="flex gap-1">
          <Button type="button" variant="ghost" size="icon" disabled={index === 0} aria-label={intl.formatMessage({ id: 'brain.up' }, { service: name(runtime) })} onClick={() => move(index, -1)}><ArrowUp aria-hidden="true" /></Button>
          <Button type="button" variant="ghost" size="icon" disabled={index === chain.length - 1} aria-label={intl.formatMessage({ id: 'brain.down' }, { service: name(runtime) })} onClick={() => move(index, 1)}><ArrowDown aria-hidden="true" /></Button>
          <Button type="button" variant="ghost" size="icon" aria-label={intl.formatMessage({ id: 'brain.remove' }, { service: name(runtime) })} onClick={() => onChange(chain.filter((_, i) => i !== index))}><Trash2 aria-hidden="true" /></Button>
        </div>}
      </li>)}
    </ol>
    {!readOnly && <>
      <div className="flex flex-wrap items-center gap-2"><Button type="button" variant="outline" disabled={chain.length >= max || !available.length || !catalog} onClick={() => setAdding(v => !v)} aria-expanded={adding}><Plus aria-hidden="true" />{t('brain.fallback.add')}</Button>
        {chain.length >= max && <span className="text-xs text-muted-foreground">{intl.formatMessage({ id: 'brain.fallback.max' }, { max })}</span>}
      </div>
      {adding && chain.length < max && <RowSelect label={t('brain.fallback.choose')} value="" options={available} onChange={runtime => { if (available.some(p => p.value === runtime)) onChange([...chain, runtime]); setAdding(false); }} />}
      {!catalog && <p className="text-xs text-muted-foreground">{t('brain.catalogUnavailable')}</p>}
    </>}
    <p role="status" className="sr-only">{announcement}</p>
    {error && <p role="alert" className="text-xs text-destructive">{error}</p>}
  </div>;
}
