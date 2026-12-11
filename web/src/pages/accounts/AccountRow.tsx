import { useState } from 'react';
import { useIntl } from 'react-intl';
import { useNavigate } from 'react-router';
import { AlertTriangle, Pencil, Trash2 } from 'lucide-react';
import { api, type AccountInfo } from '@/lib/api';
import { formatDateTime } from '@/lib/company-time';
import { toast, formatError } from '@/lib/toast';
import { Button, Badge, Dialog, DialogContent, DialogHeader, DialogTitle, DialogFooter } from '@/components/mds';
import { ConfirmDialog } from '@/components/settings/controls/ConfirmDialog';
import type { LoginRuntime } from '@/components/CliLoginModal';
import { EditAccountDialog } from './EditAccountDialog';
import { hasAccountBudget, isMetered, money } from './helpers';

export interface PoolUser { readonly name: string; readonly display: string }
const CREDENTIAL_LABELS: Record<string, string> = {
  unverified: 'accounts.credentialState.unverified', broken: 'accounts.credentialState.broken',
  'auth_dead:invalid_token': 'accounts.credentialState.authDeadInvalidToken',
  'auth_dead:org_disabled': 'accounts.credentialState.authDeadOrgDisabled',
};
const LOGIN_RUNTIMES: LoginRuntime[] = ['claude', 'codex', 'grok', 'kimi', 'copilot', 'kiro', 'opencode', 'cursor'];

export function AccountRow({ account, vendorBudgetReached, vendorHasBudget, ledgerUnavailable, refreshingAll, onUpdated, usedBy, onLogin }: {
  account: AccountInfo; vendorBudgetReached: boolean; vendorHasBudget: boolean; ledgerUnavailable: boolean; refreshingAll: boolean;
  onUpdated: () => void; usedBy: ReadonlyArray<PoolUser> | null; onLogin: (runtime: LoginRuntime) => void;
}) {
  const intl = useIntl();
  const navigate = useNavigate();
  const t = (id: string) => intl.formatMessage({ id });
  const [editing, setEditing] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const fetching = refreshing || refreshingAll;
  const [riskOpen, setRiskOpen] = useState(false);
  const [riskAck, setRiskAck] = useState(false);
  const [savingCli, setSavingCli] = useState(false);
  const [cliError, setCliError] = useState<string | null>(null);
  const cli = account.id.startsWith('cli:');
  const env = account.id.startsWith('env:');
  const readOnly = !!account.read_only || cli || env;
  const metered = isMetered(account);
  const spent = account.spent_this_month_cents ?? account.spent_this_month;
  const hasBudget = hasAccountBudget(account);
  const accountReached = hasBudget && spent >= account.monthly_budget_cents;
  const paused = metered && (ledgerUnavailable || vendorBudgetReached || accountReached || !!account.budget_detail);
  const runtime = cli ? account.id.slice(4) : '';
  const canLogin = cli && LOGIN_RUNTIMES.includes(runtime as LoginRuntime);
  const credentialLabel = account.credential_state && CREDENTIAL_LABELS[account.credential_state];
  const refresh = async () => {
    setRefreshing(true);
    try { await api.accounts.refreshModels(account.id); onUpdated(); }
    catch (e) { toast.error(formatError(e)); }
    finally { setRefreshing(false); }
  };
  const setCliUse = async (enabled: boolean) => {
    setSavingCli(true); setCliError(null);
    try { await api.accounts.update({ account_id: account.id, cli_use: enabled }); setRiskOpen(false); onUpdated(); }
    catch (e) { setCliError(formatError(e)); }
    finally { setSavingCli(false); }
  };
  const remove = async () => {
    setDeleting(true);
    try { await api.accounts.remove(account.id); setConfirmDelete(false); onUpdated(); }
    catch (e) { toast.error(formatError(e)); }
    finally { setDeleting(false); }
  };
  const probeError = account.probe?.error;
  const probeErrorId = probeError === 'auth' ? 'accounts.probe.auth' : 'accounts.probe.failed';
  return <article aria-label={account.id} aria-busy={fetching} className="rounded-xl p-5">
    <div className="flex flex-wrap items-start justify-between gap-4">
      <div className="min-w-0 flex-1">
        <div className="flex flex-wrap items-center gap-2">
          <h3 className="break-words font-medium">{account.provider === 'compat' ? account.label || account.id : account.id}</h3>
          <Badge variant="outline">{t(cli ? 'accounts.group.cli' : env ? 'accounts.group.env' : metered ? 'accounts.group.apiKey' : 'accounts.group.subscription')}</Badge>
          <Badge variant={paused ? 'destructive' : 'secondary'}>{t(paused ? 'accounts.group.paused' : account.is_healthy === false ? 'accounts.group.unavailable' : 'accounts.group.available')}</Badge>
          {credentialLabel && <Badge variant={account.credential_state === 'unverified' ? 'outline' : 'destructive'} title={account.credential_detail ?? undefined}>{t(credentialLabel)}</Badge>}
        </div>
        <p className="mt-2 break-words text-xs text-muted-foreground">{readOnly ? t(env ? 'accounts.group.envHint' : 'accounts.group.readOnly') : `${t('accounts.priority')} ${account.priority ?? 1}`}</p>
        {account.base_url && <p className="mt-1 break-all text-xs text-muted-foreground">{account.base_url}</p>}
        {account.probe?.fetched_at && <p className="mt-1 text-xs text-muted-foreground">{intl.formatMessage({ id: 'accounts.probe.updated' }, { date: formatDateTime(account.probe.fetched_at, { locale: intl.locale }) })}</p>}
        {probeError && <p role="status" className="mt-2 flex items-center gap-1 text-xs text-warning"><AlertTriangle className="size-3" />{t(probeErrorId)}{account.models?.length ? ` · ${t('accounts.probe.cached')}` : ''}</p>}
        {account.probe_models === false && <p className="mt-2 text-xs text-muted-foreground">{t('accounts.probe.priceTable')}</p>}
        {paused && <p className="mt-2 text-xs text-destructive">{t(ledgerUnavailable ? 'accounts.group.resumeLedger' : 'accounts.vendorBudget.reachedHint')}</p>}
      </div>
      <div className="text-sm sm:text-right">
        <p className="text-xs text-muted-foreground">{t(metered ? 'accounts.group.monthlySpend' : 'accounts.group.subscriptionUsage')}</p>
        <p className="mt-1 tabular-nums">{metered ? ledgerUnavailable || spent == null ? t('accounts.group.unreadable') : `${money(spent)} / ${hasBudget ? money(account.monthly_budget_cents) : t('accounts.group.unlimited')}` : ledgerUnavailable || account.tokens_this_month == null ? t('accounts.group.unreadable') : `${intl.formatNumber(account.tokens_this_month)} token`}</p>
        {metered && <p className="mt-1 text-xs text-muted-foreground">{ledgerUnavailable || account.tokens_this_month == null ? t('accounts.group.unreadable') : `${intl.formatNumber(account.tokens_this_month)} token`}</p>}
        {metered && hasBudget && !ledgerUnavailable && <div className="mt-2 h-1.5 overflow-hidden rounded-full bg-muted"><div className={accountReached ? 'h-full bg-destructive' : 'h-full bg-brand'} style={{ width: `${account.monthly_budget_cents > 0 ? Math.min(100, spent / account.monthly_budget_cents * 100) : 100}%` }} /></div>}
      </div>
      <div className="flex flex-wrap gap-2">
        {canLogin && <Button variant="outline" size="sm" onClick={() => onLogin(runtime as LoginRuntime)}>{t('accounts.cliCreds.relogin')}</Button>}
        <Button variant="outline" size="sm" disabled={fetching} onClick={refresh}>{t(fetching ? 'accounts.probe.refreshing' : probeError ? 'accounts.probe.retry' : 'accounts.probe.refresh')}</Button>
        {!readOnly && <><Button variant="ghost" size="icon-sm" aria-label={t('accounts.edit')} onClick={() => setEditing(true)}><Pencil /></Button><Button variant="ghost" size="icon-sm" aria-label={t('accounts.remove')} className="text-destructive" onClick={() => setConfirmDelete(true)}><Trash2 /></Button></>}
      </div>
    </div>
    {!readOnly && metered && (account.vendor ?? account.provider) === 'openai' && <div className="mt-4 space-y-2 text-sm">
      <label className="flex items-center gap-2"><input type="checkbox" role="switch" aria-label={t('accounts.cliUse.codex')} checked={!!account.cli_use} disabled={savingCli} onChange={e => {
        if (e.target.checked) { setRiskAck(false); setCliError(null); setRiskOpen(true); } else void setCliUse(false);
      }} />{t('accounts.cliUse.codex')}</label>
      <p className="text-xs text-muted-foreground">{t('accounts.cliUse.hint')}</p>
    </div>}
    {!readOnly && metered && (account.vendor ?? account.provider) === 'xai' && <p className="mt-4 text-xs text-muted-foreground">{t('accounts.cliUse.grokUnsupported')}</p>}
    {!riskOpen && cliError && <p role="alert" className="mt-2 text-sm text-destructive">{cliError}</p>}
    <details className="mt-4 text-sm"><summary className="cursor-pointer text-muted-foreground">{intl.formatMessage({ id: 'accounts.group.modelCount' }, { count: account.models?.length ?? 0 })}{account.probe?.source && ` · ${t(`accounts.probe.source.${['account_api', 'price_table', 'cli_catalog', 'cli_bundled', 'cli_help', 'cli_probe', 'fallback'].includes(account.probe.source) ? account.probe.source : 'fallback'}`)}`}</summary>
      <ul className="mt-3 grid gap-2 sm:grid-cols-2 lg:grid-cols-3">{(account.models ?? []).map(model => <li key={model.id} className="break-words"><span>{model.label || model.id}</span><span className="block break-all text-xs text-muted-foreground">{model.id}</span></li>)}</ul>
    </details>
    {!readOnly && <div className="mt-4 border-t border-surface-border pt-3 text-xs text-muted-foreground">
      <p>{t('accounts.usedBy.title')}</p>
      {usedBy === null ? <p className="mt-1">{t('accounts.usedBy.unavailable')}</p> : usedBy.length === 0 ? <p className="mt-1">{t('accounts.usedBy.none')}</p> : <div className="mt-2 flex flex-wrap gap-2">{usedBy.map(user => <Button key={user.name} variant="ghost" size="sm" onClick={() => navigate(`/agents/${encodeURIComponent(user.name)}/edit?tab=brain`)}>{user.display}</Button>)}</div>}
    </div>}
    {!readOnly && <>
      <EditAccountDialog account={account} open={editing} onClose={() => setEditing(false)} onSaved={() => { setEditing(false); onUpdated(); }} />
      <ConfirmDialog open={confirmDelete} onClose={() => setConfirmDelete(false)} onConfirm={() => void remove()} title={t('accounts.remove')}
        message={intl.formatMessage({ id: 'accounts.remove.confirm' }, { id: account.id })} requireText={account.id} requireTextHint={t('accounts.remove.typeId')} busy={deleting} />
      <Dialog open={riskOpen} onOpenChange={open => !savingCli && setRiskOpen(open)}><DialogContent className="max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-lg">
        <DialogHeader><DialogTitle>{t('accounts.cliUse.title')}</DialogTitle></DialogHeader>
        <p className="text-sm">{intl.formatMessage({ id: 'accounts.cliUse.risk' }, { account: account.id })}</p>
        {!hasBudget && !vendorHasBudget && <p className="text-sm text-warning">{t('accounts.cliUse.unlimitedWarning')}</p>}
        <p className="text-sm text-muted-foreground">{t('accounts.cliUse.fallback')}</p>
        <label className="flex items-start gap-2 text-sm"><input type="checkbox" checked={riskAck} onChange={e => setRiskAck(e.target.checked)} />{t('accounts.cliUse.ack')}</label>
        {cliError && <p role="alert" className="text-sm text-destructive">{cliError}</p>}
        <DialogFooter><Button variant="outline" disabled={savingCli} onClick={() => setRiskOpen(false)}>{t('common.cancel')}</Button><Button variant="brand" disabled={!riskAck || savingCli} onClick={() => void setCliUse(true)}>{t('accounts.cliUse.enable')}</Button></DialogFooter>
      </DialogContent></Dialog>
    </>}
  </article>;
}
