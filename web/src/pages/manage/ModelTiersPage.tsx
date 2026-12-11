import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { Link } from 'react-router';
import { ArrowDown, ArrowUp, Cpu, Pencil, Plus, RefreshCw, Save, Trash2 } from 'lucide-react';
import { api, type ModelTierCap, type ModelTierLevel, type ModelTiersSnapshot } from '@/lib/api';
import { Button, buttonVariants } from '@/components/mds/button';
import { Input } from '@/components/mds/input';
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogTitle } from '@/components/mds/dialog';
import { selectClass } from '@/components/shared/controlClass';
import { ADVANCED_SETTINGS_PATH } from '@/components/settings/advanced-settings-catalog';
import { formatError, toast } from '@/lib/toast';
import { cn } from '@/lib/utils';

type CatalogModel = Awaited<ReturnType<typeof api.models.list>>['models'][number];
type TierError = 'conflict' | 'unreadable' | 'inUse' | 'other';

// This RPC currently returns localized human messages, not stable reason codes.
// Match only its known responses; unknown failures never imply a broken config.
function tierError(error: unknown): { kind: TierError; users?: number; departments?: number } {
  const message = typeof error === 'string' ? error
    : error && typeof error === 'object' && 'message' in error ? String(error.message) : '';
  if (['設定已被變更，請重新整理後再儲存。', 'Settings have changed. Reload before saving.', '設定が変更されています。再読み込みしてから保存してください。'].includes(message)) return { kind: 'conflict' };
  if (['模型等級設定無法讀取，請通知管理員。', 'Model tier settings cannot be read. Contact your administrator.', 'モデル等級の設定を読み込めません。管理者に連絡してください。'].includes(message)) return { kind: 'unreadable' };
  const inUse = message.match(/^Cannot delete levels still used by limits for (\d+) members and (\d+) departments\.$/)
    ?? message.match(/^無法刪除仍被使用的等級：(\d+) 位成員、(\d+) 個部門的上限仍指向這些等級。$/)
    ?? message.match(/^(\d+) 人のメンバーと (\d+) 部門の上限で使用中の等級は削除できません。$/);
  return inUse ? { kind: 'inUse', users: Number(inUse[1]), departments: Number(inUse[2]) } : { kind: 'other' };
}

function assignmentKey(model: string, assign: Record<string, string>): string | undefined {
  const unwrapped = model.replace(/^compat:/, '');
  const bare = unwrapped.includes('/') ? unwrapped.slice(unwrapped.indexOf('/') + 1) : unwrapped;
  return [model, unwrapped, bare].find(key => Object.hasOwn(assign, key));
}

export function ModelTiersPage() {
  const intl = useIntl();
  const t = (key: string, values?: Record<string, string | number>) => intl.formatMessage({ id: `modelTiers.${key}` }, values);
  const [base, setBase] = useState<ModelTiersSnapshot | null>(null);
  const [levels, setLevels] = useState<ModelTierLevel[]>([]);
  const [assign, setAssign] = useState<Record<string, string>>({});
  const [catalog, setCatalog] = useState<CatalogModel[]>([]);
  const [caps, setCaps] = useState<ModelTierCap[]>([]);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<'unreadable' | 'other' | null>(null);
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<ReturnType<typeof tierError> | null>(null);
  const [query, setQuery] = useState('');
  const [provider, setProvider] = useState('');
  const [onlyUnknown, setOnlyUnknown] = useState(false);
  const [editing, setEditing] = useState<{ id: string | null; name: string } | null>(null);
  const [toDelete, setToDelete] = useState<ModelTierLevel | null>(null);
  const request = useRef(0);

  const load = useCallback(async () => {
    const sequence = ++request.current;
    setLoading(true);
    setLoadError(null);
    try {
      // Keep failures attributable: only model_tiers.get can mean unreadable config.
      const snapshot = await api.modelTiers.get(intl.locale);
      const [models, limits] = await Promise.all([api.models.list(), api.modelTiers.caps()]);
      if (sequence !== request.current) return;
      setBase(snapshot);
      setLevels(snapshot.levels);
      setAssign(snapshot.assign);
      setCatalog(models.models);
      setCaps(limits.caps);
      setSaveError(null);
      setEditing(null);
      setToDelete(null);
    } catch (error) {
      if (sequence === request.current) setLoadError(tierError(error).kind === 'unreadable' ? 'unreadable' : 'other');
    } finally {
      if (sequence === request.current) setLoading(false);
    }
  }, [intl.locale]);
  useEffect(() => {
    void load();
    return () => { request.current++; };
  }, [load]);

  const models = useMemo(() => {
    const rows = new Map(catalog.map(model => [model.id, model]));
    // Include persisted price-table/custom assignments even if discovery omits them.
    for (const id of new Set([...Object.keys(base?.assign ?? {}), ...Object.keys(assign)])) if (!rows.has(id)) rows.set(id, {
      id, label: id, type: id.startsWith('local:') ? 'local' : 'cloud',
    });
    return [...rows.values()];
  }, [catalog, assign, base]);
  const isLocal = (model: CatalogModel) => model.id.startsWith('local:');
  const isUnknown = (model: CatalogModel) => !isLocal(model) && assignmentKey(model.id, assign) === undefined;
  const vendor = (model: CatalogModel) => isLocal(model) ? t('localProvider') : model.provider || t('unknownProvider');
  const providers = [...new Set(models.map(vendor))];
  const unknownCount = models.filter(isUnknown).length;
  const visible = models.filter(model => (!provider || vendor(model) === provider)
    && (!onlyUnknown || isUnknown(model))
    && `${model.label} ${model.id}`.toLocaleLowerCase(intl.locale).includes(query.toLocaleLowerCase(intl.locale).trim()));
  const changes = base ? levels.filter((level, i) => base.levels[i]?.id !== level.id || base.levels[i]?.label !== level.label).length
    + base.levels.filter(level => !levels.some(current => current.id === level.id)).length
    + [...new Set([...Object.keys(base.assign), ...Object.keys(assign)])].filter(id => base.assign[id] !== assign[id]).length : 0;
  const locked = saving || saveError?.kind === 'conflict';
  const usage = (id: string) => ({
    users: caps.filter(cap => cap.level_id === id && cap.scope === 'user').length,
    departments: caps.filter(cap => cap.level_id === id && cap.scope === 'department').length,
  });
  const deleteUsage = toDelete ? usage(toDelete.id) : { users: 0, departments: 0 };
  const deletionBlocked = deleteUsage.users + deleteUsage.departments > 0;
  const assignedToDelete = toDelete ? Object.keys(assign).filter(model => assign[model] === toDelete.id) : [];
  const validName = Boolean(editing?.name.trim()) && Array.from(editing?.name.trim() ?? '').length <= 12
    && !/[\u0000-\u001f\u007f-\u009f]/.test(editing?.name ?? '');

  const finishEdit = () => {
    if (!editing || !validName) return;
    if (editing.id === null) {
      let index = 1;
      while (levels.some(level => level.id === `tier-${index}`)) index++;
      setLevels([...levels, { id: `tier-${index}`, label: editing.name.trim() }]);
    } else setLevels(levels.map(level => level.id === editing.id ? { ...level, label: editing.name.trim() } : level));
    setEditing(null);
  };
  const move = (index: number, delta: number) => {
    const next = [...levels];
    [next[index], next[index + delta]] = [next[index + delta], next[index]];
    setLevels(next);
  };
  const remove = () => {
    if (!toDelete || deletionBlocked || levels.length <= 1) return;
    setLevels(levels.filter(level => level.id !== toDelete.id));
    setAssign(Object.fromEntries(Object.entries(assign).filter(([, id]) => id !== toDelete.id)));
    setToDelete(null);
  };
  const save = async () => {
    if (!base || locked || editing) return;
    setSaving(true);
    setSaveError(null);
    try {
      const saved = await api.modelTiers.save({ levels, assign }, base.hash, intl.locale);
      setBase(saved);
      setLevels(saved.levels);
      setAssign(saved.assign);
      toast.success(t('saved'));
    } catch (error) {
      const failure = tierError(error);
      setSaveError(failure);
      if (failure.kind === 'other') toast.error(formatError(error));
    } finally {
      setSaving(false);
    }
  };

  const nameEditor = (
    <form className="flex w-full flex-wrap items-end gap-2" onSubmit={event => { event.preventDefault(); finishEdit(); }}>
      <div className="min-w-0 flex-1 space-y-1 text-xs text-muted-foreground">
        <label htmlFor="tier-name">{t('tierName')}</label>
        <Input id="tier-name" aria-describedby="tier-name-hint" autoFocus value={editing?.name ?? ''} onChange={event => setEditing(editing ? { ...editing, name: event.target.value } : null)}
          onKeyDown={event => { if (event.key === 'Escape') setEditing(null); }} className="h-11 sm:h-8" />
        <span id="tier-name-hint">{t('nameHint')}</span>
      </div>
      <Button type="submit" disabled={!validName} className="min-h-11 sm:min-h-8">{t('done')}</Button>
      <Button variant="ghost" onClick={() => setEditing(null)} className="min-h-11 sm:min-h-8">{t('cancel')}</Button>
    </form>
  );

  return (
    <div className="mx-auto w-full max-w-[1200px] space-y-6">
      <header className="flex items-start justify-between gap-4">
        <div className="min-w-0">
          <h1 className="flex items-center gap-2 text-base font-medium"><Cpu className="size-5 shrink-0 text-muted-foreground" aria-hidden="true" />{t('title')}</h1>
          <p className="mt-1 text-sm text-muted-foreground">{t('description')}</p>
        </div>
        {!loading && !loadError && base && <div className="flex shrink-0 flex-col items-end gap-2">
          <Button onClick={() => void save()} disabled={Boolean(locked || editing || (!base.seeded && changes === 0))} className="min-h-11 sm:min-h-9">
            <Save aria-hidden="true" />{saving ? t('saving') : t('save')}
          </Button>
          {changes > 0 && <p role="status" className="text-xs text-muted-foreground">{t('changes', { count: changes })}</p>}
        </div>}
      </header>
      {loading ? <div role="status" aria-busy="true" className="space-y-6">
        <p className="text-sm text-muted-foreground">{t('loading')}</p>
        {[0, 1, 2].map(row => <div key={row} className="h-24 rounded-xl bg-muted motion-safe:animate-pulse" />)}
      </div> : loadError ? <section role="alert" className="space-y-3 rounded-xl bg-destructive/10 p-6">
        <h2 className="font-medium">{t(loadError === 'unreadable' ? 'unreadable' : 'loadFailed')}</h2>
        <p className="text-sm">{t(loadError === 'unreadable' ? 'unreadableHelp' : 'connectionHelp')}</p>
        {loadError === 'unreadable' && <p className="text-sm text-muted-foreground">{t('unaffected')}</p>}
        <div className="flex flex-wrap gap-2">
          {loadError === 'unreadable' && <Link className={buttonVariants()} to={`${ADVANCED_SETTINGS_PATH}#configRaw`}>{t('openEditor')}</Link>}
          <Button variant="outline" onClick={() => void load()}><RefreshCw aria-hidden="true" />{t(loadError === 'unreadable' ? 'reload' : 'retry')}</Button>
        </div>
      </section> : base && <>
        {base.seeded && <div role="status" className="space-y-1 rounded-xl bg-brand/5 p-4 text-sm ring-1 ring-brand/20">
          <p>{t('seeded')}</p><p className="text-xs text-muted-foreground">{t('seededHint')}</p>
        </div>}
        {saveError && <div role="alert" className="space-y-2 rounded-xl bg-destructive/10 p-4 text-sm">
          <p className="font-medium">{t(saveError.kind === 'conflict' ? 'conflict' : saveError.kind === 'inUse' ? 'inUse' : saveError.kind === 'unreadable' ? 'unreadable' : 'saveFailed', {
            users: saveError.users ?? 0, departments: saveError.departments ?? 0,
          })}</p>
          {saveError.kind === 'conflict' && <><p>{t('conflictHelp', { count: changes })}</p><Button variant="outline" onClick={() => void load()}>{t('refresh')}</Button></>}
          {saveError.kind === 'inUse' && <div className="flex flex-wrap gap-4"><Link className="underline" to="/manage/users">{t('adjustMembers')}</Link><Link className="underline" to="/manage/departments">{t('adjustDepartments')}</Link></div>}
        </div>}
        <section aria-labelledby="tiers-heading" className="space-y-3">
          <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1"><h2 id="tiers-heading" className="font-medium">{t('tiers')}</h2><p className="text-xs text-muted-foreground">{t('orderHint')}</p></div>
          <ol className="divide-y divide-surface-border overflow-hidden rounded-xl bg-surface shadow-[var(--surface-shadow)] ring-1 ring-surface-border">
            {levels.map((level, index) => {
              const used = usage(level.id);
              const modelCount = models.filter(model => isLocal(model) ? index === 0 : assign[assignmentKey(model.id, assign) ?? ''] === level.id).length;
              return <li key={level.id} className="flex flex-wrap items-center gap-3 p-4">
                <div className="w-full text-xs text-muted-foreground sm:w-28">
                  {t('rank', { rank: index + 1 })}{index === 0 ? ` · ${t('lowest')}` : index === levels.length - 1 ? ` · ${t('highest')}` : ''}
                </div>
                <div className="min-w-0 flex-1 space-y-1">
                  {editing?.id === level.id ? nameEditor : <>
                    <p className="break-words text-sm font-medium">{level.label}</p>
                    <p className="text-xs text-muted-foreground">{t('modelsCount', { count: modelCount })}{index === levels.length - 1 && unknownCount > 0 ? ` · ${t('unknownInTier', { count: unknownCount })}` : ''}</p>
                    <p className="text-xs text-muted-foreground">{used.users + used.departments > 0 ? t('usage', used) : t(base.seeded ? 'seededUnused' : 'unused')}</p>
                  </>}
                </div>
                <div className="flex shrink-0 gap-1">
                  <Button variant="ghost" size="icon" className="size-11 sm:size-8" disabled={Boolean(locked || editing)} aria-label={t('rename', { name: level.label })} onClick={() => setEditing({ id: level.id, name: level.label })}><Pencil /></Button>
                  <Button variant="ghost" size="icon" className="size-11 sm:size-8" disabled={Boolean(locked || editing || index === 0)} aria-label={t('moveUp', { name: level.label })} onClick={() => move(index, -1)}><ArrowUp /></Button>
                  <Button variant="ghost" size="icon" className="size-11 sm:size-8" disabled={Boolean(locked || editing || index === levels.length - 1)} aria-label={t('moveDown', { name: level.label })} onClick={() => move(index, 1)}><ArrowDown /></Button>
                  <Button variant="ghost" size="icon" className="size-11 sm:size-8" disabled={Boolean(locked || editing || levels.length === 1)} aria-label={t('delete', { name: level.label })} onClick={() => setToDelete(level)}><Trash2 /></Button>
                </div>
              </li>;
            })}
          </ol>
          {editing?.id === null ? nameEditor : <div className="flex flex-wrap items-center gap-3">
            <Button variant="outline" className="min-h-11 sm:min-h-8" disabled={Boolean(locked || editing || levels.length === 6)} onClick={() => setEditing({ id: null, name: '' })}><Plus />{t('add')}</Button>
            <p className="text-xs text-muted-foreground">{levels.length === 6 ? t('maxTiers') : t('remaining', { count: 6 - levels.length })}</p>
          </div>}
        </section>
        <section aria-labelledby="mapping-heading" className="space-y-3">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="flex items-baseline gap-3"><h2 id="mapping-heading" className="font-medium">{t('mapping')}</h2><span className="text-xs text-muted-foreground">{t('modelsCount', { count: models.length })}</span></div>
            <Input type="search" className="h-11 w-full sm:h-9 sm:w-64" aria-label={t('search')} placeholder={t('search')} value={query} onChange={event => setQuery(event.target.value)} />
          </div>
          {unknownCount > 0 && <div className="flex flex-wrap items-center gap-3 text-sm text-amber-700 dark:text-amber-400">
            <p>{t('unknownHint', { count: unknownCount })}</p><Button variant="outline" aria-pressed={onlyUnknown} className="min-h-11 sm:min-h-8" onClick={() => setOnlyUnknown(!onlyUnknown)}>{t('onlyUnknown', { count: unknownCount })}</Button>
          </div>}
          <div className="flex flex-wrap gap-2" role="group" aria-label={t('providers')}>
            {['', ...providers].map(value => <Button key={value} variant={provider === value ? 'default' : 'outline'} className="min-h-11 rounded-full sm:min-h-8" aria-pressed={provider === value} onClick={() => setProvider(value)}>{value || t('allProviders')}</Button>)}
          </div>
          <div className="overflow-hidden rounded-xl bg-surface shadow-[var(--surface-shadow)] ring-1 ring-surface-border">
            <table className="block w-full text-sm sm:table">
              <thead className="hidden text-left text-xs text-muted-foreground sm:table-header-group"><tr>{['model', 'provider', 'price', 'tier'].map(key => <th key={key} className="border-b border-surface-border px-4 py-3 font-medium">{t(key)}</th>)}</tr></thead>
              <tbody className="block divide-y divide-surface-border sm:table-row-group">{visible.map(model => {
                const key = assignmentKey(model.id, assign);
                const unknown = isUnknown(model);
                return <tr key={model.id} className="grid min-w-0 gap-2 p-4 sm:table-row sm:p-0">
                  <th scope="row" className="min-w-0 text-left font-medium sm:w-1/3 sm:px-4 sm:py-3">
                    <span className="break-all">{model.label}</span>{unknown && <p className="mt-1 text-xs font-normal text-amber-700 dark:text-amber-400">{t('newUnknown')}</p>}
                    {base.assign[model.id] !== assign[model.id] && <p className="text-xs font-normal text-amber-700 dark:text-amber-400">{t('unsaved')}</p>}
                  </th>
                  <td className="text-muted-foreground sm:px-4 sm:py-3">{vendor(model)}</td>
                  <td className="text-muted-foreground sm:px-4 sm:py-3">{isLocal(model) ? t('free') : model.output_price
                    ? intl.formatNumber(model.output_price.per_million_tokens, { style: 'currency', currency: model.output_price.currency, maximumFractionDigits: 5 })
                    : t('noPrice')}</td>
                  <td className="min-w-0 sm:px-4 sm:py-3">{isLocal(model) ? <span className="text-muted-foreground">{t('localFixed')}</span> : <select
                    className={cn(selectClass, 'h-11 w-full sm:h-8 sm:max-w-56', unknown && 'border-amber-600 bg-amber-500/10')}
                    aria-label={t('tierFor', { name: model.label })} disabled={locked} value={key ? assign[key] : ''}
                    onChange={event => setAssign(current => {
                      const next = { ...current };
                      if (event.target.value) next[model.id] = event.target.value;
                      else delete next[model.id];
                      return next;
                    })}>
                    <option value="" disabled={Boolean(key && key !== model.id)}>{t('unclassified')}</option>
                    {levels.map(level => <option key={level.id} value={level.id}>{level.label}</option>)}
                  </select>}</td>
                </tr>;
              })}</tbody>
            </table>
            {visible.length === 0 && <div role="status" className="space-y-2 p-8 text-center text-sm"><p>{t('empty')}</p><p className="text-muted-foreground">{t('emptyHint')}</p><Button variant="outline" onClick={() => { setQuery(''); setProvider(''); setOnlyUnknown(false); }}>{t('clearFilters')}</Button></div>}
          </div>
        </section>
      </>}
      <Dialog open={Boolean(toDelete)} onOpenChange={open => { if (!open) setToDelete(null); }}>
        <DialogContent showClose={false}>
          <DialogTitle>{t(deletionBlocked ? 'cannotDelete' : 'confirmDelete', { name: toDelete?.label ?? '' })}</DialogTitle>
          <DialogDescription>{deletionBlocked ? t('inUse', deleteUsage) : t('deleteHint', { count: assignedToDelete.length, models: assignedToDelete.join(', ') })}</DialogDescription>
          {deletionBlocked && <div className="flex flex-wrap gap-3 text-sm"><Link className="text-brand underline" to="/manage/users">{t('adjustMembers')}</Link><Link className="text-brand underline" to="/manage/departments">{t('adjustDepartments')}</Link></div>}
          <DialogFooter><Button variant="outline" onClick={() => setToDelete(null)}>{t('cancel')}</Button>{!deletionBlocked && <Button variant="destructive" onClick={remove}>{t('deleteTier')}</Button>}</DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}
