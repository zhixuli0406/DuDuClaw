import { useCompanyTimeZone } from '@/lib/company-time';
import { useProductPolicy } from '@/lib/product-policy';
import { useEffect, useState, useCallback } from 'react';
import { useIntl } from 'react-intl';
import { api, type AccountInfo, type BudgetSummary } from '@/lib/api';
import { toast, formatError } from '@/lib/toast';
import { Button, Empty, Dialog, DialogContent, DialogHeader, DialogTitle } from '@/components/mds';
import { CliLoginModal, type LoginRuntime } from '@/components/CliLoginModal';
import { SubscriptionSetupWizard } from '@/components/SubscriptionSetupWizard';
import { SubscriptionRiskNote } from '@/components/SubscriptionRiskDisclosure';
import { Wallet, Plus, LogIn, RefreshCw, QrCode as QrCodeIcon } from 'lucide-react';
import { AddAccountDialog } from './accounts/AddAccountDialog';
import { VendorGroup } from './accounts/VendorGroup';
import { groupAccounts, vendorName, vendorForRuntime, money } from './accounts/helpers';
import type { PoolUser } from './accounts/AccountRow';

const CLI_OPTIONS: ReadonlyArray<[LoginRuntime, string, string?]> = [
  ['claude', 'Claude'],
  ['codex', 'Codex'],
  ['grok', 'Grok', 'cliLogin.runtime.grok.suffix'],
  ['kimi', 'Kimi Code'],
  ['copilot', 'GitHub Copilot'],
  ['kiro', 'Kiro CLI'],
  ['opencode', 'OpenCode'],
];


export function AccountsPage() {
  const policy = useProductPolicy();
  useCompanyTimeZone();
  const intl = useIntl();
  const [budget, setBudget] = useState<BudgetSummary | null>(null);
  const [loading, setLoading] = useState(true);
  const [rows, setRows] = useState<AccountInfo[]>([]);
  const [loadError, setLoadError] = useState(false);
  const [ledgerUnavailable, setLedgerUnavailable] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [showAddDialog, setShowAddDialog] = useState(false);
  const [pickerOpen, setPickerOpen] = useState(false);
  const [subscriptionWizardOpen, setSubscriptionWizardOpen] = useState(false);
  const [loginRuntime, setLoginRuntime] = useState<LoginRuntime | null>(null);
  // Reverse index of employee account pools; null means the roster is unavailable.
  const [poolUsers, setPoolUsers] = useState<ReadonlyMap<string, ReadonlyArray<PoolUser>> | null>(null);

  const fetchBudget = useCallback(async () => {
    setLoading(true);
    let accounts: AccountInfo[] = [];
    let hostTokens: Record<string, number> | null = null;
    try {
      const result = await api.accounts.budgetSummary();
      setBudget(result);
      hostTokens = result.host_tokens_this_month ?? null;
      accounts = (result.accounts ?? []).map(account => ({ ...account }));
      setLoadError(false); setLedgerUnavailable(false);
    } catch (e) {
      setBudget(null); setLoadError(true);
      // The current gateway reports ledger/config failures as one RPC error.
      const message = formatError(e);
      setLedgerUnavailable(/帳本|預算.*無法讀取|vendor_budget_refused|ledger/i.test(message));
      try { accounts = (await api.accounts.list()).accounts ?? []; } catch { /* Keep the error visible. */ }
    }
    try {
      const result = await api.accounts.cliCredentials();
      for (const credential of result.credentials ?? []) {
        if (String(credential.runtime) === 'gemini') continue;
        const id = `cli:${credential.runtime}`;
        const existing = accounts.find(a => a.id === id);
        if (existing) {
          existing.read_only = true; existing.is_healthy = credential.present; existing.is_available = credential.present;
        } else if (credential.installed || credential.present) accounts.push({
          id, vendor: vendorForRuntime(credential.runtime), read_only: true, auth_method: 'oauth',
          is_healthy: credential.present, is_available: credential.present, label: '', email: '', subscription: '',
          tokens_this_month: hostTokens ? hostTokens[id] ?? 0 : undefined,
          priority: 0, spent_this_month: 0, monthly_budget_cents: 0, total_requests: 0, expires_at: null, days_until_expiry: null,
        });
      }
    } catch { /* CLI presence is optional; account-list failures remain visible. */ }
    setRows(accounts); setLoading(false);
  }, []);

  useEffect(() => {
    fetchBudget();
  }, [fetchBudget]);

  useEffect(() => {
    let alive = true;
    api.agents
      .list()
      .then((res) => {
        if (!alive) return;
        const index = new Map<string, PoolUser[]>();
        for (const a of res?.agents ?? []) {
          for (const accountId of a.model?.account_pool ?? []) {
            const arr = index.get(accountId) ?? [];
            arr.push({ name: a.name, display: a.display_name || a.name });
            index.set(accountId, arr);
          }
        }
        setPoolUsers(index);
      })
      .catch(() => {
        if (alive) setPoolUsers(null);
      });
    return () => {
      alive = false;
    };
  }, []);

  const handleRefresh = async () => {
    setRefreshing(true);
    try { await api.accounts.refreshModels(); await fetchBudget(); }
    catch (e) { toast.error(formatError(e)); }
    finally { setRefreshing(false); }
  };
  const visibleRows = rows.filter(a => !a.id.startsWith('cli:') || (a.id !== 'cli:gemini' && policy.allows('runtimes', a.id.slice(4))));
  const groups = groupAccounts(visibleRows, budget?.vendors ?? []);
  const availableCliOptions = CLI_OPTIONS.filter(([rt]) => policy.allows('runtimes', rt));
  const claudeLoginAllowed = policy.allows('runtimes', 'claude');

  return (
    <div className="space-y-6">
      {/* Slim tab header — description left, actions right (spec §5.2). */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div><h1 className="text-lg font-semibold">{intl.formatMessage({ id: 'accounts.title' })}</h1><p className="mt-1 text-sm text-muted-foreground">{intl.formatMessage({ id: 'accounts.group.description' })}</p></div>
        <div className="flex flex-wrap items-center gap-2">
          <Button variant="outline" size="sm" onClick={handleRefresh} disabled={refreshing}>
            <RefreshCw />
            {intl.formatMessage({ id: refreshing ? 'accounts.probe.refreshing' : 'accounts.probe.refreshAll' })}
          </Button>
          {claudeLoginAllowed && <Button variant="outline" size="sm" onClick={() => setSubscriptionWizardOpen(true)}><QrCodeIcon />{intl.formatMessage({ id: 'accounts.subscriptionSetup' })}</Button>}
          <Button variant="outline" size="sm" disabled={availableCliOptions.length === 0} onClick={() => setPickerOpen(true)}><LogIn />{intl.formatMessage({ id: 'accounts.cliLogin' })}</Button>
          <Button variant="brand" size="sm" onClick={() => setShowAddDialog(true)}>
            <Plus />
            {intl.formatMessage({ id: 'accounts.add' })}
          </Button>
        </div>
      </div>

      {claudeLoginAllowed && <SubscriptionRiskNote />}

      <SubscriptionSetupWizard
        open={subscriptionWizardOpen && claudeLoginAllowed}
        onClose={() => setSubscriptionWizardOpen(false)}
        onSuccess={fetchBudget}
      />

      {/* CLI picker for one-click login */}
      <Dialog open={pickerOpen} onOpenChange={(o) => !o && setPickerOpen(false)}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{intl.formatMessage({ id: 'accounts.cliLogin.pick' })}</DialogTitle>
          </DialogHeader>
          <div className="grid grid-cols-2 gap-2">
            {availableCliOptions.map(([rt, label, suffixKey]) => (
              <Button
                key={rt}
                variant="outline"
                className="h-auto min-h-11 flex-col gap-0.5 py-2 text-center"
                onClick={() => {
                  setPickerOpen(false);
                  setLoginRuntime(rt);
                }}
              >
                <span>{label}</span>
                {suffixKey && <span className="text-[11px] font-normal text-muted-foreground">{intl.formatMessage({ id: suffixKey })}</span>}
              </Button>
            ))}
          </div>
          <p className="text-xs text-muted-foreground">
            {intl.formatMessage({ id: 'accounts.cliLogin.pickHint' })}
          </p>
          <SubscriptionRiskNote />
        </DialogContent>
      </Dialog>

      {loginRuntime && (
        <CliLoginModal
          open={loginRuntime !== null}
          runtime={loginRuntime}
          onClose={() => setLoginRuntime(null)}
          onSuccess={fetchBudget}
        />
      )}

      {loading && <p role="status">{intl.formatMessage({ id: 'common.loading' })}</p>}
      {loadError && <div role="alert" className="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-destructive/30 bg-destructive/5 p-4 text-sm">
        <p>{intl.formatMessage({ id: ledgerUnavailable ? 'accounts.group.ledgerError' : 'accounts.group.loadError' })}</p>
        <Button variant="outline" onClick={fetchBudget}>{intl.formatMessage({ id: 'accounts.probe.retry' })}</Button>
      </div>}
      {(budget || rows.length > 0) && <div className="grid gap-4 rounded-xl border border-surface-border bg-card p-5 md:grid-cols-3">
        <div><p className="text-sm text-muted-foreground">{intl.formatMessage({ id: 'accounts.group.monthlySpend' })}</p>
          <p className="mt-2 text-2xl font-semibold tabular-nums">{loadError ? intl.formatMessage({ id: 'accounts.group.unreadable' }) : money(budget?.vendors?.reduce((total, vendor) => total + vendor.spent_cents, 0) ?? budget?.total_spent_cents ?? 0)}</p>
          <p className="mt-1 text-xs text-muted-foreground">{intl.formatMessage({ id: 'accounts.group.month' }, { month: budget?.month_key ?? rows.find(a => a.month_key)?.month_key ?? intl.formatMessage({ id: 'accounts.group.hostMonth' }), timezone: budget?.budget_timezone ?? intl.formatMessage({ id: 'accounts.group.hostTimezone' }) })}</p>
        </div>
        <div><p className="text-sm text-muted-foreground">{intl.formatMessage({ id: 'accounts.group.vendorUsage' })}</p>
          {loadError ? <p>{intl.formatMessage({ id: 'accounts.group.unreadable' })}</p> : groups.map(g => <p key={g.vendor} className="mt-2 text-xs">{vendorName(g.vendor, intl)} · {g.summary ? money(g.summary.spent_cents) : intl.formatMessage({ id: 'accounts.group.unreadable' })} / {g.summary?.budget_cents == null ? intl.formatMessage({ id: 'accounts.group.unlimited' }) : money(g.summary.budget_cents)}</p>)}
        </div>
        <div><p className="text-sm text-muted-foreground">{intl.formatMessage({ id: 'accounts.group.subscriptionUsage' })}</p>
          <p className="mt-2 text-2xl font-semibold tabular-nums">{budget?.vendors ? intl.formatNumber(budget.vendors.reduce((n, v) => n + v.subscription_tokens, 0)) + ' token' : intl.formatMessage({ id: 'accounts.group.unreadable' })}</p>
          <p className="mt-1 text-xs text-muted-foreground">{intl.formatMessage({ id: 'accounts.group.subscriptionHint' })}</p>
        </div>
      </div>}
      {groups.map(group => <VendorGroup key={group.vendor} {...group} unavailable={!!loadError} ledgerUnavailable={ledgerUnavailable} refreshingAll={refreshing}
        onUpdated={fetchBudget} poolUsers={poolUsers} onLogin={rt => setLoginRuntime(rt)} />)}
      {!loading && !loadError && groups.length === 0 && <Empty icon={Wallet} title={intl.formatMessage({ id: 'accounts.group.empty' })} variant="dashed" />}
      <p className="text-xs text-muted-foreground">{intl.formatMessage({ id: 'accounts.group.footer' })}</p>

      {/* Add Account Dialog */}
      <AddAccountDialog open={showAddDialog} onClose={() => setShowAddDialog(false)} onCreated={fetchBudget} />
    </div>
  );
}

