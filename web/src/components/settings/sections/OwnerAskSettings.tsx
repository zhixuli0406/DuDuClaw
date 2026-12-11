import { useCallback, useEffect, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { Button, Input } from '@/components/mds';
import { api } from '@/lib/api';
import { useAuthStore } from '@/stores/auth-store';
import { useRestartRequiredStore } from '@/stores/restart-required-store';
import { normalizeRestartRequired } from '@/lib/config-toml';
import { readOwnerAskSettings, writeOwnerAskSettings, type OwnerAskSettings as Settings } from './owner-ask-config';

type Snapshot = { content: string; hash: string; values: Settings };
export function OwnerAskSettings() {
  const user = useAuthStore(s => s.user);
  return user?.role === 'admin' ? <OwnerAskSettingsForm key={user.id} /> : null;
}
function OwnerAskSettingsForm() {
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: `ownerAsk.settings.${key}` });
  const [snapshot, setSnapshot] = useState<Snapshot>();
  const [values, setValues] = useState<Settings>();
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState(false);
  const [saveError, setSaveError] = useState(false);
  const [saved, setSaved] = useState(false);
  const [ack, setAck] = useState(false);
  const [saving, setSaving] = useState(false);
  const sending = useRef(false);
  const load = useCallback(async () => {
    setLoading(true); setLoadError(false); setAck(false); setSnapshot(undefined); setValues(undefined);
    try {
      const response = await api.configRaw.get('config');
      if (!response.hash || typeof response.content !== 'string') throw new Error('Missing config hash');
      const values = readOwnerAskSettings(response.content);
      setSnapshot({ content: response.content, hash: response.hash, values }); setValues(values);
    } catch { setLoadError(true); }
    finally { setLoading(false); }
  }, []);
  useEffect(() => { void load(); }, [load]);
  if (loading) return <p role="status">{t('loading')}</p>;
  if (loadError || !snapshot || !values) return <div role="alert" className="space-y-2"><p>{t('loadError')}</p><Button variant="outline" onClick={() => void load()}>{t('retry')}</Button></div>;
  const numbers = [values.min_wait_mins, values.default_wait_mins, values.max_wait_mins];
  const invalid = numbers.some(value => !Number.isSafeInteger(value) || value <= 0)
    || values.min_wait_mins > values.default_wait_mins || values.default_wait_mins > values.max_wait_mins;
  const widening = snapshot.values.timeout_action === 'pause' && values.timeout_action === 'default';
  const dirty = JSON.stringify(values) !== JSON.stringify(snapshot.values);
  const set = <K extends keyof Settings>(key: K, value: Settings[K]) => { setValues({ ...values, [key]: value }); setSaved(false); setAck(false); };
  const save = async () => {
    if (sending.current || invalid || !dirty || (widening && !ack)) return;
    sending.current = true; setSaving(true); setSaveError(false); setSaved(false);
    try {
      const content = writeOwnerAskSettings(snapshot.content, values);
      const result = await api.configRaw.set('config', content, snapshot.hash);
      if (result.success !== true) throw new Error('Config not committed');
      const restart = normalizeRestartRequired(result.restart_required, 'owner_ask');
      if (restart.length) useRestartRequiredStore.getState().add(restart);
      await load(); setSaved(true);
    } catch { setSaveError(true); }
    finally { sending.current = false; setSaving(false); }
  };
  return <form className="space-y-4" onSubmit={event => { event.preventDefault(); void save(); }}>
    <fieldset disabled={saving} className="space-y-4">
      <label className="flex min-h-11 items-center gap-2"><input type="checkbox" checked={values.enabled} onChange={e => set('enabled', e.target.checked)} />{t('enabled')}</label>
      {(['default_wait_mins', 'min_wait_mins', 'max_wait_mins'] as const).map(key => <div key={key} className="space-y-1">
        <label htmlFor={`owner-ask-${key}`}>{t(key)}</label>
        <Input id={`owner-ask-${key}`} type="number" min={1} step={1} value={Number.isNaN(values[key]) ? '' : values[key]}
          className="min-h-11" aria-invalid={invalid} aria-describedby={invalid ? 'owner-ask-validation' : undefined}
          onChange={e => set(key, e.target.value === '' ? NaN : Number(e.target.value))} />
      </div>)}
      {invalid && <p id="owner-ask-validation" role="alert" className="text-sm text-destructive">{t('invalid')}</p>}
      <div className="space-y-1"><label htmlFor="owner-ask-action">{t('timeout_action')}</label>
        <select id="owner-ask-action" className="min-h-11 w-full rounded-lg border border-input bg-surface px-3 text-sm focus-visible:ring-2 focus-visible:ring-ring" value={values.timeout_action}
          onChange={e => set('timeout_action', e.target.value === 'default' ? 'default' : 'pause')}>
          <option value="default">{t('default')}</option><option value="pause">{t('pause')}</option>
        </select>
      </div>
      <p className="text-sm text-muted-foreground">{t('hint')}</p>
      {widening && <div className="space-y-2 rounded-lg border border-surface-border p-3"><p>{t('risk')}</p>
        <label className="flex min-h-11 items-center gap-2"><input type="checkbox" checked={ack} onChange={e => setAck(e.target.checked)} />{t('ack')}</label>
      </div>}
    </fieldset>
    {saveError && <p role="alert">{t('saveError')} <Button variant="outline" onClick={() => { setSaveError(false); void load(); }}>{t('reload')}</Button></p>}
    {saved && <p role="status">{t('saved')}</p>}
    <div className="flex justify-end"><Button type="submit" variant="brand" disabled={saving || invalid || !dirty || (widening && !ack)}>{intl.formatMessage({ id: saving ? 'common.saving' : 'common.save' })}</Button></div>
  </form>;
}
