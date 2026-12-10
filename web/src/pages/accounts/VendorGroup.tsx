import { useState } from 'react';
import { useIntl } from 'react-intl';
import { api, type AccountInfo, type VendorBudgetSummary } from '@/lib/api';
import { money, vendorName } from './helpers';
import { Button, Input } from '@/components/mds';
import type { LoginRuntime } from '@/components/CliLoginModal';
import { formatError } from '@/lib/toast';
import { AccountRow, type PoolUser } from './AccountRow';


export function VendorGroup({ vendor, accounts, summary, unavailable, ledgerUnavailable, refreshingAll, onUpdated, poolUsers, onLogin }: {
  vendor: string; accounts: AccountInfo[]; summary?: VendorBudgetSummary;
  unavailable: boolean; ledgerUnavailable: boolean; refreshingAll: boolean; onUpdated: () => void;
  poolUsers: ReadonlyMap<string, ReadonlyArray<PoolUser>> | null;
  onLogin: (runtime: LoginRuntime) => void;
}) {
  const intl = useIntl();
  const t = (id: string) => intl.formatMessage({ id });
  const [editing, setEditing] = useState(false);
  const [value, setValue] = useState('');
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const spent = summary?.spent_cents;
  const budget = summary?.budget_cents;
  const reached = budget != null && spent != null && spent >= budget;
  const models = new Set(accounts.flatMap(a => (a.models ?? []).map(m => m.id))).size;
  const save = async () => {
    const cents = value.trim() ? Math.round(Number(value) * 100) : null;
    if (cents !== null && (!Number.isSafeInteger(cents) || cents < 0)) { setError(t('accounts.vendorBudget.invalid')); return; }
    setSaving(true); setError(null);
    try { await api.accounts.setVendorBudget(vendor, cents); setEditing(false); onUpdated(); }
    catch (e) { setError(formatError(e)); }
    finally { setSaving(false); }
  };
  const name = vendorName(vendor, intl);
  return <section aria-label={name} className="overflow-hidden rounded-xl border border-surface-border bg-card">
    <header className="flex flex-wrap items-center justify-between gap-4 bg-muted/30 p-5">
      <div><h2 className="text-lg font-semibold">{name}</h2><p className="text-xs text-muted-foreground">{intl.formatMessage({ id: 'accounts.group.count' }, { count: accounts.length })}</p></div>
      <div className="flex flex-wrap gap-x-8 gap-y-3 text-sm">
        <div><p className="text-xs text-muted-foreground">{t('accounts.group.monthlySpend')}</p>
          <p className="mt-1 tabular-nums">{unavailable || spent == null ? t('accounts.group.unreadable') : money(spent)} / {budget == null ? t('accounts.group.unlimited') : money(budget)}</p>
          {!unavailable && budget != null && spent != null && <><div className="mt-2 h-1.5 overflow-hidden rounded-full bg-muted"><div className={reached ? 'h-full bg-destructive' : 'h-full bg-brand'} style={{ width: `${budget > 0 ? Math.min(100, spent / budget * 100) : 100}%` }} /></div>
            <p className={reached ? 'mt-1 text-xs text-destructive' : 'mt-1 text-xs text-muted-foreground'}>{reached ? t('accounts.vendorBudget.reached') : intl.formatMessage({ id: 'accounts.vendorBudget.percent' }, { percent: Math.round(budget > 0 ? spent / budget * 100 : 100) })}</p></>}
        </div>
        <div><p className="text-xs text-muted-foreground">{t('accounts.group.subscriptionUsage')}</p><p className="mt-1 tabular-nums">{summary ? `${intl.formatNumber(summary.subscription_tokens)} token` : t('accounts.group.unreadable')}</p></div>
        <div><p className="text-xs text-muted-foreground">{t('accounts.group.models')}</p><p className="mt-1 tabular-nums">{models}</p></div>
      </div>
      <Button variant="outline" size="sm" disabled={unavailable} onClick={() => { setValue(budget == null ? '' : String(budget / 100)); setError(null); setEditing(!editing); }}>{t('accounts.vendorBudget.edit')}</Button>
    </header>
    {editing && <div className="space-y-3 border-t border-surface-border p-5">
      <label className="block text-sm"><span>{intl.formatMessage({ id: 'accounts.vendorBudget.label' }, { vendor: name })}</span>
        <Input type="number" min={0} step="0.01" value={value} onChange={e => setValue(e.target.value)} placeholder={t('accounts.group.unlimited')} className="mt-2 max-w-xs" /></label>
      <p className="text-xs text-muted-foreground">{t('accounts.vendorBudget.hint')}</p>
      {value.trim() && Number(value) >= 0 && Number(value) * 100 <= (spent ?? 0) && <p role="status" className="text-sm text-warning">{t('accounts.vendorBudget.lowerWarning')}</p>}
      {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
      <div className="flex flex-wrap gap-2"><Button variant="outline" disabled={saving} onClick={() => setValue('')}>{t('accounts.vendorBudget.clear')}</Button><Button variant="outline" disabled={saving} onClick={() => setEditing(false)}>{t('common.cancel')}</Button><Button variant="brand" disabled={saving} onClick={save}>{t(saving ? 'common.saving' : 'common.save')}</Button></div>
    </div>}
    <div className="divide-y divide-surface-border">{accounts.map(account => <AccountRow key={account.id} account={account} vendorBudgetReached={reached} vendorHasBudget={budget != null}
      ledgerUnavailable={ledgerUnavailable} refreshingAll={refreshingAll} onUpdated={onUpdated} onLogin={onLogin} usedBy={poolUsers === null ? null : poolUsers.get(account.id) ?? []} />)}</div>
  </section>;
}
