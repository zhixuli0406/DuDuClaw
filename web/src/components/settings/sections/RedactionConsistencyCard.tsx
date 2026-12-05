import { useCallback, useEffect, useId, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { AlertTriangle } from 'lucide-react';
import { api, type RedactionConsistency, type RedactionConsistencyScope, type RedactionConsistencyState, type RedactionFieldRule, type RedactionProfileInfo } from '@/lib/api';
import { useAdminStepUp } from '@/components/step-up/useAdminStepUp';
import { useAuthStore } from '@/stores/auth-store';
import { formatError } from '@/lib/toast';
import { formatDateTime, useCompanyTimeZone } from '@/lib/company-time';
import { Badge, Button, Checkbox, Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle, Switch } from '@/components/mds';
import { categoryLabel } from './RedactionTab';
import { BUILTIN_CONSISTENCY_CATEGORIES, isBuiltinConsistencyCategory } from './redactionConsistency';

type Props = {
  enabled: boolean;
  fieldRules: RedactionFieldRule[];
  profiles: RedactionProfileInfo[];
  categoryLabels?: Record<string, string>;
  onLoaded: (value: RedactionConsistency | null) => void;
};

export function RedactionConsistencyCard(props: Props) {
  const isAdmin = useAuthStore((s) => s.user?.role === 'admin');
  return isAdmin ? <ConsistencySettings {...props} /> : null;
}

function ConsistencySettings({ enabled, fieldRules, profiles, categoryLabels, onLoaded }: Props) {
  const intl = useIntl();
  const stepUp = useAdminStepUp();
  useCompanyTimeZone();
  const scopeId = useId();
  const t = (key: string, values?: Record<string, string | number>) => intl.formatMessage({ id: `redaction.consistency.${key}` }, values);
  const [state, setState] = useState<RedactionConsistencyState | null>(null);
  const [draft, setDraft] = useState<RedactionConsistency | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [saved, setSaved] = useState(false);
  const [dialog, setDialog] = useState<'scope' | 'save' | null>(null);
  const [checked, setChecked] = useState(false);
  const [consent, setConsent] = useState(false);

  const latest = useRef({ intl, onLoaded, dirty: false });
  latest.current.intl = intl;
  latest.current.onLoaded = onLoaded;
  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    const preserveDraft = latest.current.dirty;
    setSaved(false);
    if (!preserveDraft) setConsent(false);
    try {
      const result = await api.redaction.consistency.get();
      if (!result?.hash || !result.risk_notice || !Array.isArray(result.consistency?.categories)
        || !['employee', 'organization'].includes(result.consistency.scope)
        || !['employee', 'organization'].includes(result.effective_scope)) throw new Error(latest.current.intl.formatMessage({ id: 'redaction.consistency.loadError' }));
      // Retain the original CAS token and risk notice with an unsaved draft.
      if (!preserveDraft && !latest.current.dirty) {
        setState(result);
        setDraft(result.consistency);
        latest.current.onLoaded(result.consistency);
      }
    } catch (e) { setError(formatError(e)); }
    finally { setLoading(false); }
  }, []);
  useEffect(() => { void load(); }, [load]);
  useEffect(() => { if (!enabled) { setConsent(false); setDialog(null); setChecked(false); } }, [enabled]);

  const categories = [...new Set([
    ...BUILTIN_CONSISTENCY_CATEGORIES,
    ...profiles.flatMap((p) => p.categories), ...fieldRules.map((r) => r.category),
    ...Object.keys(categoryLabels ?? {}), ...(draft?.categories ?? []),
  ])];
  const dirty = !!state && !!draft && (state.effective_scope !== state.consistency.scope || state.consistency.scope !== draft.scope
    || JSON.stringify([...state.consistency.categories].sort()) !== JSON.stringify([...draft.categories].sort()));
  latest.current.dirty = dirty;
  const disabled = !enabled || loading || saving;
  const label = (cat: string) => categoryLabel(intl, cat, categoryLabels);
  const toggle = (cat: string, active: boolean) => {
    if (!draft || disabled) return;
    setSaved(false);
    setDraft({ ...draft, categories: active ? [...new Set([...draft.categories, cat])] : draft.categories.filter((c) => c !== cat) });
  };
  const openConsent = (purpose: 'scope' | 'save') => { setChecked(false); setDialog(purpose); };
  const changeScope = (scope: RedactionConsistencyScope) => {
    if (!draft || disabled || scope === draft.scope) return;
    setSaved(false);
    if (scope === 'organization') openConsent('scope');
    else { setDraft({ ...draft, scope }); setConsent(false); }
  };
  const save = async (acknowledged: boolean) => {
    if (!state || !draft || disabled || !dirty) return;
    if (draft.scope === 'organization' && !acknowledged) { openConsent('save'); return; }
    setSaving(true);
    setError(null);
    setSaved(false);
    try {
      const proof = await stepUp.ensure();
      if (!proof) return;
      const result = await api.redaction.consistency.set({
        expected_hash: state.hash, scope: draft.scope, categories: draft.categories,
        ...(draft.scope === 'organization' ? { acknowledge_risk: state.risk_notice } : {}),
      }, proof);
      if (!result.success || !result.applied || !result.hash || !result.consistency) throw new Error(t('notApplied'));
      setState({ ...state, hash: result.hash, consistency: result.consistency, effective_scope: result.consistency.scope });
      setDraft(result.consistency);
      onLoaded(result.consistency);
      setSaved(true);
    } catch (e) { stepUp.invalidate(); setError(formatError(e)); }
    finally { setSaving(false); setConsent(false); }
  };

  return (
    <section className="space-y-4 border-t border-surface-border pt-4" aria-labelledby={`${scopeId}-title`}>
      {stepUp.dialog}
      <div className="space-y-1.5">
        <div className="flex flex-wrap items-center gap-2">
          <h4 id={`${scopeId}-title`} className="text-base font-medium">{t('title')}</h4>
          <Badge variant="outline">{t('new')}</Badge>
        </div>
        <p className="text-sm text-muted-foreground">{t('description')}</p>
      </div>
      {loading && <p role="status" className="text-sm text-muted-foreground">{t('loading')}</p>}
      {error && <div role="alert" className="space-y-2 rounded-lg bg-destructive/10 p-3 text-sm text-destructive">
        <p>{!state ? t('loadError') : t('saveError')} {error}</p>
        <Button variant="outline" size="sm" disabled={loading || saving} onClick={() => void load()}>{t('retry')}</Button>
      </div>}
      {state && draft && <>
        {!enabled && <p className="text-sm text-muted-foreground">{t('disabled')}</p>}
        <div className="hidden grid-cols-[1fr_2fr_auto] gap-4 text-xs text-muted-foreground sm:grid" aria-hidden="true">
          <span>{t('category')}</span><span>{t('rules')}</span><span>{t('tokens')}</span>
        </div>
        <div className="divide-y divide-surface-border">
          {categories.map((cat) => {
            const rules = fieldRules.filter((r) => r.category === cat);
            const textProfiles = profiles.filter((p) => p.categories.includes(cat));
            const names = [...textProfiles.map((p) => p.label || intl.formatMessage({ id: `redaction.profile.${p.name}`, defaultMessage: p.name })), ...rules.map((r) => r.id)];
            return <div key={cat} className="grid grid-cols-[1fr_auto] items-center gap-2 py-3 sm:grid-cols-[1fr_2fr_auto] sm:gap-4">
              <span className="text-sm">{label(cat)} {!isBuiltinConsistencyCategory(cat) && <Badge variant="outline">{t('custom')}</Badge>}</span>
              <p className="col-start-1 row-start-2 break-words text-xs text-muted-foreground sm:col-start-2 sm:row-start-1">{names.join(' · ') || t('noRules')}</p>
              <Switch className="col-start-2 row-start-1 sm:col-start-3" aria-label={label(cat)} checked={draft.categories.includes(cat)} disabled={!enabled || loading || saving || (!draft.categories.includes(cat) && draft.categories.length >= 32)} onCheckedChange={(value) => toggle(cat, value)} />
            </div>;
          })}
        </div>
        {[...new Set(fieldRules.filter((r) => r.cross_session_stable && !draft.categories.includes(r.category)).map((r) => r.category))].map((cat) => (
          <div key={cat} role="status" className="flex flex-wrap items-center gap-2 rounded-lg bg-warning/10 p-3 text-sm">
            <AlertTriangle className="size-4 shrink-0 text-warning" aria-hidden="true" />
            <p className="min-w-0 flex-1">{t('mismatch', { category: label(cat) })}</p>
            <Button variant="outline" size="sm" disabled={disabled || draft.categories.length >= 32} onClick={() => toggle(cat, true)}>{t('align')}</Button>
          </div>
        ))}
        {state.effective_scope !== state.consistency.scope && <p role="status" className="text-sm text-warning">{t('effectiveEmployee')}</p>}
        <fieldset disabled={disabled} className="space-y-2 border-t border-surface-border pt-3">
          <legend className="text-sm font-medium">{t('scope')}</legend>
          <div className="flex flex-col gap-3 sm:flex-row sm:gap-5">
            {(['employee', 'organization'] as const).map((scope) => <label key={scope} className="flex items-center gap-2 text-sm">
              <input type="radio" name={scopeId} value={scope} checked={draft.scope === scope} onChange={() => changeScope(scope)} className="size-4 accent-primary focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring" />{t(scope)}
            </label>)}
          </div>
        </fieldset>
        {state.consistency.organization_ack && <p className="text-xs text-muted-foreground">{t('ackBy', { by: state.consistency.organization_ack.by, at: formatDateTime(state.consistency.organization_ack.at) })}</p>}
        <p className="text-xs text-muted-foreground">{t('userSupplied')}</p>
        <div className="flex flex-wrap items-center justify-end gap-2">
          {saved && <span role="status" className="text-xs text-success">{t('saved')}</span>}
          <Button variant="outline" disabled={disabled || !dirty} onClick={() => { setDraft(state.consistency); setConsent(false); setSaved(false); setError(null); }}>{t('reset')}</Button>
          <Button disabled={disabled || !dirty} onClick={() => void save(consent)}>{t(saving ? 'saving' : 'save')}</Button>
        </div>
      </>}
      <Dialog open={dialog !== null} onOpenChange={(open) => { if (!open) { setDialog(null); setChecked(false); } }}>
        <DialogContent showClose={false}>
          <DialogHeader>
            <DialogTitle>{t('confirmTitle')}</DialogTitle>
            <DialogDescription>{t('risk')}</DialogDescription>
          </DialogHeader>
          <p className="text-sm">{state?.risk_notice}</p>
          <label className="flex items-start gap-2 text-sm"><Checkbox checked={checked} onCheckedChange={(value) => setChecked(value === true)} />{t('understand')}</label>
          <p className="text-xs text-muted-foreground">{t('audit')}</p>
          <DialogFooter>
            <Button variant="outline" onClick={() => { setDialog(null); setChecked(false); }}>{t('cancel')}</Button>
            <Button disabled={!checked || !enabled || saving} onClick={() => {
              const purpose = dialog;
              setDialog(null); setChecked(false);
              if (purpose === 'scope' && draft) { setDraft({ ...draft, scope: 'organization' }); setConsent(true); }
              else if (purpose === 'save') void save(true);
            }}>{t('confirm')}</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </section>
  );
}
