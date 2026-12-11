import { useEffect, useState } from 'react';
import { useIntl } from 'react-intl';
import { Link } from 'react-router';
import { api, type AccountInfo, type SelfCreateSettings } from '@/lib/api';
import { useSystemStore } from '@/stores/system-store';
import { Button, Checkbox, Input, Switch } from '@/components/mds';
import { RiskConfirmDialog } from '@/components/settings/controls';
import { AgentSeatSummary } from '@/components/shared/AgentSeatSummary';
import { useSelfCreateAdmin } from './useSelfCreateAdmin';

export function SelfCreateSettingsPanel() {
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: `selfCreate.${key}` });
  const state = useSelfCreateAdmin();
  const protectedMode = useSystemStore(s => s.status?.isolation_readiness?.required === true);
  const [form, setForm] = useState<SelfCreateSettings | null>(null);
  const [accounts, setAccounts] = useState<AccountInfo[]>([]);
  const [accountsError, setAccountsError] = useState(false);
  const [accountsLoading, setAccountsLoading] = useState(true);
  const [accountAttempt, setAccountAttempt] = useState(0);
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [saved, setSaved] = useState(false);
  const [stale, setStale] = useState(false);
  useEffect(() => { setForm(state.data?.settings ? { ...state.data.settings, enabled: state.data.settings.valid && state.data.settings.enabled } : null); setConfirm(false); setStale(false); }, [state.data]);
  useEffect(() => {
    let active = true;
    setAccountsLoading(true); setAccountsError(false);
    if (!state.allowed) return;
    api.accounts.list().then(value => { if (active) setAccounts(value.accounts); })
      .catch(() => { if (active) setAccountsError(true); })
      .finally(() => { if (active) setAccountsLoading(false); });
    return () => { active = false; };
  }, [state.allowed, accountAttempt]);
  if (!state.allowed) return null;
  const settingsReady = !state.loading && !state.error && !!state.data?.hash && !!state.data.settings?.valid;
  const valid = settingsReady && form && form.valid && !stale && !accountsError && !accountsLoading
    && [form.per_member_limit, form.hourly_create_limit].every(n => Number.isInteger(n) && n >= 1 && n <= 20);
  const dirty = form && JSON.stringify(form) !== JSON.stringify(state.data?.settings);
  const widening = form && state.data && ((!state.data.settings.enabled && form.enabled)
    || form.per_member_limit > state.data.settings.per_member_limit || form.hourly_create_limit > state.data.settings.hourly_create_limit
    || (state.data.settings.account_pool.length > 0 && (!form.account_pool.length || form.account_pool.some(id => !state.data!.settings.account_pool.includes(id)))));
  const save = async (acknowledged = false) => {
    if (!valid || !form || !state.data?.hash || busy || (widening && !acknowledged)) return;
    setBusy(true); setError(''); setSaved(false);
    try {
      const { valid: _valid, ...settings } = form;
      await api.selfCreate.setSettings({ ...settings, expected_hash: state.data.hash, ...(acknowledged ? { acknowledge_risk: true as const } : {}) });
      setConfirm(false); await state.reload(); setSaved(true);
    } catch { setError(t('saveError')); setStale(true); }
    finally { setBusy(false); }
  };
  return <div className="space-y-5">
    <p className="text-sm text-muted-foreground">{intl.formatMessage({ id: 'model.cap.selfCreateHelp' })} <Link className="text-brand underline" to="/manage/model-tiers">{intl.formatMessage({ id: 'model.cap.configure' })}</Link></p>
    {state.loading && <p role="status" className="text-sm">{t('loading')}</p>}
    {(state.error || (!state.loading && !settingsReady)) && <p role="alert" className="text-sm text-destructive">{t('readError')}</p>}
    {protectedMode && <p className="text-sm text-muted-foreground">{t('protected')}</p>}
    {(form || (!state.loading && !settingsReady)) && <label className="flex min-h-11 items-center justify-between gap-3 text-sm font-medium">{t('title')}<Switch checked={settingsReady && !!form?.enabled} disabled={busy || state.loading || stale || !settingsReady || !form?.valid} onCheckedChange={enabled => { if (!form || !settingsReady || stale || busy) return; setSaved(false); setForm({ ...form, enabled }); }} /></label>}
    {form && <fieldset disabled={busy || state.loading || stale || !settingsReady} className="space-y-5">
      {!form.enabled && <p className="text-sm text-muted-foreground">{t('offHelp')}</p>}
      <div className="grid gap-4 sm:grid-cols-2">
        {(['per_member_limit', 'hourly_create_limit'] as const).map(key => <label key={key} className="space-y-2 text-sm">
          <span className="block font-medium">{t(key)}</span>
          <Input aria-label={t(key)} type="number" inputMode="numeric" min={1} max={20} step={1} value={Number.isNaN(form[key]) ? '' : form[key]} aria-invalid={!Number.isInteger(form[key]) || form[key] < 1 || form[key] > 20} aria-describedby={`self-create-${key}-help`} onChange={e => { setSaved(false); setForm({ ...form, [key]: e.target.value === '' ? NaN : Number(e.target.value) }); }} />
          <span id={`self-create-${key}-help`} className="block text-xs text-muted-foreground">{t(`${key}Help`)}</span>
        </label>)}
      </div>
      <p className="text-sm text-muted-foreground">{t('fixedBudget')}</p>
      <fieldset className="space-y-2" disabled={accountsLoading || accountsError}><legend className="mb-2 text-sm font-medium">{t('accounts')}</legend>
        {accounts.map(account => <label key={account.id} className="flex min-h-11 items-center gap-2 text-sm"><Checkbox checked={form.account_pool.includes(account.id)} onCheckedChange={checked => { setSaved(false); setForm({ ...form, account_pool: checked ? [...form.account_pool, account.id] : form.account_pool.filter(id => id !== account.id) }); }} />{account.label || account.id}</label>)}
        {!accountsLoading && !accountsError && !accounts.length && <p className="text-sm">{t('noAccounts')}</p>}
        <p className="text-xs text-muted-foreground">{t('accountHelp')}</p>
      </fieldset>
    </fieldset>}
    {accountsLoading && <p role="status" className="text-sm">{t('loading')}</p>}
    {accountsError && <div role="alert" className="space-y-2 text-sm"><p>{t('accountsError')}</p><Button variant="outline" onClick={() => setAccountAttempt(n => n + 1)}>{t('reload')}</Button></div>}
    <AgentSeatSummary refreshKey={state.data?.hash} />
    {state.data && <p className="text-sm">{intl.formatMessage({ id: 'selfCreate.usage' }, { people: state.data.usage.filter(u => u.count > 0).length, count: state.data.usage.reduce((sum, u) => sum + u.count, 0) })}</p>}
    <div className="flex flex-wrap gap-4 text-sm"><Link className="underline underline-offset-4" to="/templates">{t('templatesLink')}</Link><Link className="underline underline-offset-4" to="/manage/users">{t('usersLink')}</Link></div>
    {saved && <p role="status" className="text-sm">{t('saved')}</p>}
    {error && !confirm && <p role="alert" className="text-sm text-destructive">{error}</p>}
    <div className="flex flex-wrap justify-end gap-2">
      <Button variant="outline" disabled={busy || state.loading} onClick={() => { setError(''); setSaved(false); void state.reload(); }}>{t('reload')}</Button>
      <Button disabled={!valid || !dirty || busy || stale} onClick={() => widening ? setConfirm(true) : void save()}>{t('save')}</Button>
    </div>
    <RiskConfirmDialog open={confirm} onClose={() => { if (!busy) setConfirm(false); }} onConfirm={() => void save(true)} title={t('settingsConfirm')} body={t('risk')} acknowledgeLabel={t('ack')} busy={busy || stale} error={error || null} />
  </div>;
}
