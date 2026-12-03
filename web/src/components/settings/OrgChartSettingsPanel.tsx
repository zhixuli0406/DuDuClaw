import { useEffect, useState } from 'react';
import { useIntl } from 'react-intl';
import { api, type OrgChartScope, type OrgChartSettings } from '@/lib/api';
import { useAuthStore } from '@/stores/auth-store';
import { useSystemStore } from '@/stores/system-store';
import { Button } from '@/components/mds';
import { RiskConfirmDialog } from './controls';

export function OrgChartSettingsPanel() {
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: `orgChartSettings.${key}` });
  const allowed = useAuthStore(s => s.user?.role === 'admin');
  const enterprise = useSystemStore(s => s.status?.edition_profile === 'enterprise');
  const [data, setData] = useState<OrgChartSettings | null>(null);
  const [scope, setScope] = useState<OrgChartScope>('own');
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [readError, setReadError] = useState(false);
  const [stale, setStale] = useState(false);
  const [saved, setSaved] = useState(false);
  const [auditWarning, setAuditWarning] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    if (!allowed || !enterprise) return;
    let active = true;
    setLoading(true); setReadError(false); setData(null); setScope('own');
    setStale(false); setConfirm(false); setSaved(false);
    api.org.chartSettings.get().then(value => {
      if (!active) return;
      setData(value); setScope(value.valid ? value.member_scope : 'own');
    }).catch(() => { if (active) setReadError(true); })
      .finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [allowed, enterprise, attempt]);

  if (!allowed || !enterprise) return null;
  const ready = !loading && !readError && !!data?.hash && !stale;
  const dirty = data && (!data.valid || scope !== data.member_scope);
  const save = async (acknowledged = false) => {
    if (!ready || !data?.hash || busy || (scope === 'company' && !acknowledged)) return;
    setBusy(true); setSaved(false);
    try {
      const result = await api.org.chartSettings.set({ member_scope: scope, expected_hash: data.hash,
        ...(acknowledged ? { acknowledge_risk: true as const } : {}) });
      setData({ member_scope: result.member_scope, hash: result.hash, valid: true });
      setScope(result.member_scope); setSaved(true); setAuditWarning(result.audit_recorded === false);
      setConfirm(false);
    } catch {
      // Every failed write requires a fresh snapshot, including hash conflicts.
      setStale(true); setConfirm(false);
    } finally { setBusy(false); }
  };
  return <div className="space-y-5">
    {loading && <p role="status" className="text-sm">{t('loading')}</p>}
    {(readError || (!loading && (!data?.valid || !data?.hash))) && <p role="alert" className="rounded-lg border border-warning/40 bg-warning/10 p-3 text-sm text-foreground">{t('readError')}</p>}
    <fieldset disabled={!ready || busy} className="space-y-3">
      <legend className="mb-3 text-sm font-medium">{t('scope')}</legend>
      {(['own', 'department', 'company'] as const).map(value => <label key={value} className="flex min-h-11 cursor-pointer items-start gap-3 rounded-lg border border-border p-3 has-[:checked]:bg-surface-selected">
        <input className="mt-1 size-4 accent-primary" type="radio" name="org-chart-scope" value={value} checked={scope === value} onChange={() => { setScope(value); setSaved(false); }} aria-labelledby={`org-chart-${value}-label`} aria-describedby={`org-chart-${value}-help`} />
        <span className="space-y-1 text-sm"><span id={`org-chart-${value}-label`} className="block font-medium">{t(value)}</span><span id={`org-chart-${value}-help`} className="block text-muted-foreground">{t(`${value}Help`)}</span></span>
      </label>)}
    </fieldset>
    {stale && <p role="alert" className="text-sm text-destructive">{t('saveError')}</p>}
    {saved && <p role="status" className="text-sm">{t('saved')}</p>}
    {auditWarning && <p role="alert" className="rounded-lg border border-warning/40 bg-warning/10 p-3 text-sm text-foreground">{t('auditWarning')}</p>}
    <div className="flex flex-wrap justify-end gap-2">
      <Button variant="outline" className="min-h-11" disabled={loading || busy} onClick={() => setAttempt(n => n + 1)}>{t('reload')}</Button>
      <Button className="min-h-11" disabled={!ready || !dirty || busy} onClick={() => scope === 'company' ? setConfirm(true) : void save()}>{t(busy ? 'saving' : 'save')}</Button>
    </div>
    <RiskConfirmDialog open={confirm} onClose={() => { if (!busy) setConfirm(false); }} onConfirm={() => void save(true)} title={t('confirmTitle')} body={t('risk')} acknowledgeLabel={t('ack')} confirmLabel={t('save')} busy={busy} />
  </div>;
}
