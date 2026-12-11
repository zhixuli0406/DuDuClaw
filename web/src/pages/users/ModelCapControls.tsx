import { useCallback, useEffect, useState } from 'react';
import { useIntl } from 'react-intl';
import { Link } from 'react-router';
import { api, type ModelTierCap, type ModelTierLevel } from '@/lib/api';
import { useAuthStore } from '@/stores/auth-store';
import { useSystemStore } from '@/stores/system-store';
import { Button, Dialog, DialogContent, DialogHeader, DialogTitle, DialogFooter } from '@/components/mds';
import { selectClass } from '@/components/shared/controlClass';

export function useModelCaps() {
  const user = useAuthStore(s => s.user);
  const enterprise = useSystemStore(s => s.status?.edition_profile === 'enterprise');
  const { locale } = useIntl();
  const enabled = user?.role === 'admin' && enterprise;
  const key = `${user?.id}:${locale}`;
  const [state, setState] = useState<{ key: string; levels: ModelTierLevel[]; caps: ModelTierCap[] }>();
  const [error, setError] = useState(false);
  const reload = useCallback(async () => {
    if (!enabled) return;
    setState(undefined); setError(false);
    try {
      const [tiers, caps] = await Promise.all([api.modelTiers.get(locale), api.modelTiers.caps()]);
      if (!Array.isArray(tiers.levels) || !Array.isArray(caps.caps)) throw new Error('Invalid caps');
      setState({ key, levels: tiers.levels, caps: caps.caps });
    } catch { setError(true); }
  }, [enabled, key, locale]);
  useEffect(() => { void reload(); }, [reload]);
  const current = enabled && state?.key === key ? state : undefined;
  return { enabled, levels: current?.levels ?? [], caps: current?.caps ?? [], loading: enabled && !current && !error, error,
    ready: enabled && !!current && !error, reload };
}

type CapsState = ReturnType<typeof useModelCaps>;
export function effectiveLevel(levels: ModelTierLevel[], ...ids: (string | null | undefined)[]) {
  const present = ids.filter((id): id is string => !!id);
  if (!present.length) return null;
  // Preserve invalid references as an error rather than displaying unlimited.
  if (present.some(id => !levels.some(l => l.id === id))) return '__unknown__';
  return levels.find(l => present.includes(l.id))!.id;
}

export function ModelCapControl({ state, scope, subject, name, department }: {
  state: CapsState; scope: ModelTierCap['scope']; subject: string; name: string; department?: string | null;
}) {
  const intl = useIntl();
  const t = (key: string, values?: Record<string, string>) => intl.formatMessage({ id: `model.cap.${key}` }, values);
  const own = state.caps.find(c => c.scope === scope && c.subject === subject)?.level_id ?? null;
  const inherited = scope === 'user' ? state.caps.find(c => c.scope === 'department' && c.subject === department)?.level_id ?? null : null;
  const [open, setOpen] = useState(false);
  const [draft, setDraft] = useState('');
  const [busy, setBusy] = useState(false);
  const [saveError, setSaveError] = useState(false);
  const label = (id: string | null) => id === null ? t('unlimited') : state.levels.find(l => l.id === id)?.label ?? t('unreadable');
  if (!state.enabled) return null;
  if (!state.ready) return <span className="text-xs text-muted-foreground">{t(state.error ? 'unreadable' : 'loading')}</span>;
  if (!state.levels.length) return <Link className="text-sm text-brand" to="/manage/model-tiers">{t('configure')}</Link>;
  const effective = effectiveLevel(state.levels, own, inherited);
  const save = async () => {
    if (busy || !state.ready || (draft && !state.levels.some(l => l.id === draft))) return;
    setBusy(true); setSaveError(false);
    try { await api.modelTiers.setCap(scope, subject, draft || null); await state.reload(); setOpen(false); }
    catch { setSaveError(true); }
    finally { setBusy(false); }
  };
  return <>
    <button type="button" className="min-h-11 text-left text-sm hover:text-brand" aria-label={t('edit', { name })}
      onClick={() => { setDraft(own ?? ''); setSaveError(false); setOpen(true); }}>
      <span className="block font-medium">{label(effective)}</span>
      {scope === 'user' && own && <span className="block text-xs text-muted-foreground">{t('personal', { cap: label(own) })}</span>}
      {scope === 'user' && inherited && <span className="block text-xs text-muted-foreground">{t('department', { cap: label(inherited) })}</span>}
    </button>
    {open && <Dialog open onOpenChange={next => { if (!next && !busy) setOpen(false); }}>
      <DialogContent className="sm:max-w-md" showClose={!busy}>
        <DialogHeader><DialogTitle>{t('edit', { name })}</DialogTitle></DialogHeader>
        <label className="space-y-2 text-sm"><span className="block">{t('title')}</span>
          <select className={selectClass} value={draft} disabled={busy} onChange={e => setDraft(e.target.value)} aria-label={t('title')}>
            <option value="">{t('unlimited')}</option>
            {own && !state.levels.some(l => l.id === own) && <option value={own} disabled>{t('unreadable')}</option>}
            {state.levels.map(l => <option key={l.id} value={l.id}>{l.label}</option>)}
          </select>
        </label>
        {scope === 'user' && <div className="space-y-2 rounded-lg bg-muted p-3 text-sm">
          <p>{t('department', { cap: label(inherited) })}</p>
          <p>{t('effective', { cap: label(effectiveLevel(state.levels, draft, inherited)) })}</p>
          <p className="text-xs text-muted-foreground">{t('stricter')}</p>
        </div>}
        {scope === 'department' && <p className="text-sm text-muted-foreground">{t('departmentHelp')}{own && <> {t('clearBeforeDelete')}</>}</p>}
        {saveError && <p role="alert" className="text-sm text-destructive">{t('saveError')}</p>}
        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={() => setOpen(false)}>{intl.formatMessage({ id: 'common.cancel' })}</Button>
          <Button disabled={busy || (draft !== '' && !state.levels.some(l => l.id === draft))} onClick={() => void save()}>{intl.formatMessage({ id: 'common.save' })}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>}
  </>;
}
