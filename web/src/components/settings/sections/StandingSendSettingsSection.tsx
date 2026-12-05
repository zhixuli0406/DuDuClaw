import { useCallback, useEffect, useState } from 'react';
import { useIntl } from 'react-intl';
import { api, type StandingSendSnapshot, type StandingSendSettings } from '@/lib/api';
import { useAuthStore } from '@/stores/auth-store';
import { settingsRefusal } from '@/lib/settings-refusal';
import { Button, Card, CardHeader, CardTitle, CardDescription, CardContent, Input, Switch } from '@/components/mds';
import { StandingSendGrants } from '@/components/connections/StandingSendGrants';
import { PolicyRiskDialog } from './ConfirmPolicySection';

const limits = [
  ['max_daily_per_grant', 200], ['max_grants_per_user', 50], ['max_valid_days', 365],
] as const;
export function StandingSendSettingsSection() {
  const isAdmin = useAuthStore((s) => s.user?.role) === 'admin';
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: `security.standingSend.${key}` });
  const [snapshot, setSnapshot] = useState<StandingSendSnapshot | null>(null);
  const [form, setForm] = useState<StandingSendSettings | null>(null);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const [saved, setSaved] = useState(false);
  const [risk, setRisk] = useState(false);
  const load = useCallback(async () => {
    setLoading(true); setError(''); setSaved(false); setSnapshot(null); setForm(null);
    try {
      const next = await api.standingSend.get();
      setSnapshot(next);
      if (next.readable && next.settings) setForm(next.settings);
    } catch { setError('loadError'); }
    finally { setLoading(false); }
  }, []);
  useEffect(() => { if (isAdmin) void load(); }, [isAdmin, load]);
  if (!isAdmin) return null;
  const disabled = loading || saving || !snapshot?.readable || !snapshot.hash;
  async function save(ack = false) {
    if (disabled || !form || !snapshot?.hash) return;
    if (limits.some(([key, max]) => !Number.isInteger(form[key]) || form[key] < 1 || form[key] > max)) { setError(t('limitsError')); return; }
    // The backend requires fresh acknowledgement on every save with enabled=true.
    const raisesLimit = snapshot.settings && limits.some(([key]) => form[key] > snapshot.settings![key]);
    if ((form.enabled || raisesLimit) && !ack) { setRisk(true); return; }
    setSaving(true); setError(''); setSaved(false); setRisk(false);
    try {
      const { enabled_ack: _ack, ...settings } = form;
      const next = await api.standingSend.set({ ...settings, expected_hash: snapshot.hash, ...(ack ? { acknowledge_risk: true } : {}) });
      setSnapshot(next); setForm(next.readable && next.settings ? next.settings : null); setSaved(true);
    } catch (err) { setForm(snapshot.settings ?? null); setError(settingsRefusal(err, t('saveError'))); }
    finally { setSaving(false); }
  }
  return <Card>
    <CardHeader><CardTitle>{t('title')}</CardTitle><CardDescription>{t('description')}</CardDescription></CardHeader>
    <CardContent className="space-y-4">
      {loading && <p role="status">{t('loading')}</p>}
      {error && <p role="alert" className="text-sm text-destructive">{error === 'loadError' ? t(error) : error}</p>}
      {!loading && snapshot && !snapshot.readable && <p role="status" className="text-sm text-warning">{t('unreadable')}</p>}
      <Button variant="outline" disabled={loading || saving} onClick={() => void load()}>{t('reload')}</Button>
      {form && <>
        <div className="flex items-center justify-between gap-3"><label htmlFor="standing-enabled">{t('title')}</label><Switch id="standing-enabled" checked={form.enabled} disabled={disabled} onCheckedChange={(enabled) => { setForm({ ...form, enabled }); setSaved(false); }} /></div>
        {!snapshot?.enabled && <p role="status" className="text-sm text-warning">{t(snapshot?.settings?.enabled ? 'inactive' : 'paused')}</p>}
        {form.enabled_ack && <p className="break-words text-sm text-muted-foreground">{intl.formatMessage({ id: 'security.standingSend.ackBy' }, { by: snapshot?.enabled_by_display || intl.formatMessage({ id: 'standingSend.administrator' }), at: intl.formatDate(form.enabled_ack.at, { year: 'numeric', month: 'short', day: 'numeric' }) })}</p>}
        <div className="grid gap-4 sm:grid-cols-3">{limits.map(([key, max]) => <div className="space-y-2" key={key}><label className="text-sm" htmlFor={`standing-${key}`}>{t(key)}</label><Input className="min-h-11" id={`standing-${key}`} type="number" min={1} max={max} step={1} value={Number.isNaN(form[key]) ? '' : form[key]} disabled={disabled} onChange={(e) => { setForm({ ...form, [key]: e.target.valueAsNumber }); setSaved(false); }} /><p className="text-xs text-muted-foreground">1–{max}</p></div>)}</div>
        <div className="flex flex-wrap justify-end gap-2"><Button variant="outline" disabled={disabled} onClick={() => { setForm(snapshot?.settings ?? null); setSaved(false); }}>{t('reset')}</Button><Button disabled={disabled} onClick={() => void save()}>{t('save')}</Button></div>
        {saved && <p role="status">{t('saved')}</p>}
      </>}
      <StandingSendGrants admin revision={`${snapshot?.hash}:${snapshot?.enabled}`} />
      <PolicyRiskDialog open={risk} title={t('riskTitle')} body={t('riskBody')} busy={saving} onClose={() => setRisk(false)} onConfirm={() => void save(true)} />
    </CardContent>
  </Card>;
}
