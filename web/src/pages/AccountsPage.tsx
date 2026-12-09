import { formatDateTime, useCompanyTimeZone } from '@/lib/company-time';
import { useProductPolicy } from '@/lib/product-policy';
import { useEffect, useState, useCallback, type ComponentType, type ReactNode } from 'react';
import { isRemovedRuntime } from '@/lib/deprecated-runtimes';
import { useIntl } from 'react-intl';
import { useNavigate } from 'react-router';
import { cn } from '@/lib/utils';
import { api, type AccountInfo, type BudgetSummary, type CliCredentialInfo } from '@/lib/api';
import { toast, formatError } from '@/lib/toast';
import { ChipEditor } from '@/components/shared/ChipEditor';
import { ConfirmDialog } from '@/components/settings/controls/ConfirmDialog';
import { SecretSourceField } from '@/components/shared/SecretSourceField';
import { PROVIDER_CATALOG, DEFAULT_PROVIDER_ID, findProviderEntry, providerDisplayName, supportsBaseUrl } from '@/lib/provider-catalog';
import {
  Button,
  Badge,
  Card,
  CardContent,
  CardHeader,
  CardTitle,
  Empty,
  Input,
  Select,
  SelectTrigger,
  SelectValue,
  SelectContent,
  SelectItem,
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogFooter,
  DialogClose,
} from '@/components/mds';
import { CliLoginModal, type LoginRuntime } from '@/components/CliLoginModal';
import { SubscriptionSetupWizard } from '@/components/SubscriptionSetupWizard';
import { SubscriptionRiskDisclosure, SubscriptionRiskNote } from '@/components/SubscriptionRiskDisclosure';
import { isSubscriptionRiskRefusal, subscriptionVendorFor } from '@/lib/subscription-risk';
import {
  Wallet,
  Plus,
  LogIn,
  RefreshCw,
  CheckCircle,
  AlertTriangle,
  Key,
  KeyRound,
  Pencil,
  QrCode as QrCodeIcon,
  Settings2,
  Trash2,
  TrendingUp,
  PiggyBank,
} from 'lucide-react';

/** KPI tile (spec §5.5): tinted icon + label + big value. */
function StatTile({
  icon: Icon,
  tone,
  label,
  value,
}: {
  icon: ComponentType<{ className?: string }>;
  tone: 'brand' | 'success' | 'warning';
  label: string;
  value: string;
}) {
  const toneClass = tone === 'success' ? 'text-success' : tone === 'warning' ? 'text-warning' : 'text-brand';
  return (
    <div className="rounded-lg border border-surface-border bg-card p-4">
      <div className="flex items-center gap-2">
        <Icon className={cn('size-4', toneClass)} />
        <p className="text-sm text-muted-foreground">{label}</p>
      </div>
      <p className="mt-2 text-2xl font-semibold tabular-nums text-foreground">{value}</p>
    </div>
  );
}

/** Local labeled-field wrapper (spec §4 form pattern). */
function Field({
  label,
  hint,
  children,
  className,
}: {
  label: string;
  hint?: string;
  children: ReactNode;
  className?: string;
}) {
  return (
    <div className={cn('space-y-1.5', className)}>
      <label className="text-xs font-medium text-muted-foreground">{label}</label>
      {children}
      {hint && <p className="text-xs text-muted-foreground">{hint}</p>}
    </div>
  );
}

/**
 * The CLIs one-click sign-in can drive. Product names stay verbatim;
 * subscription qualifiers carry an i18n key.
 */
const CLI_OPTIONS: ReadonlyArray<[LoginRuntime, string, string?]> = [
  ['claude', 'Claude'],
  ['codex', 'Codex'],
  ['grok', 'Grok', 'cliLogin.runtime.grok.suffix'],
  ['kimi', 'Kimi Code'],
  ['copilot', 'GitHub Copilot'],
  ['kiro', 'Kiro CLI'],
  ['opencode', 'OpenCode'],
];

/** Card titles for the CLI-store credential section. */
const CLI_CRED_LABELS: Record<string, string> = {
  codex: 'Codex CLI',
  grok: 'Grok CLI',
  kimi: 'Kimi Code',
  copilot: 'GitHub Copilot CLI',
  kiro: 'Kiro CLI',
  cursor: 'Cursor CLI',
  opencode: 'OpenCode',
};

/** One AI staff member that names a given account in its `[model] account_pool`. */
interface PoolUser {
  readonly name: string;
  readonly display: string;
}

/** i18n id for each non-`ok` `credential_state` badge label. `ok` renders no
 *  badge at all — green "all is well" stays the dominant, quiet state. */
const CREDENTIAL_STATE_LABEL_IDS: Record<Exclude<NonNullable<AccountInfo['credential_state']>, 'ok'>, string> = {
  unverified: 'accounts.credentialState.unverified',
  broken: 'accounts.credentialState.broken',
  'auth_dead:invalid_token': 'accounts.credentialState.authDeadInvalidToken',
  'auth_dead:org_disabled': 'accounts.credentialState.authDeadOrgDisabled',
};

/**
 * Compact status badge for `AccountInfo.credential_state` (independent of
 * the existing `is_healthy` rotation/cooldown badge next to it). `ok` and
 * missing state (older gateways) render nothing — no noise for the healthy
 * majority. `credential_detail`, when present, becomes the badge's `title`
 * tooltip.
 */
function CredentialStateBadge({
  state,
  detail,
  intl,
}: {
  state: AccountInfo['credential_state'];
  detail: string | null | undefined;
  intl: ReturnType<typeof useIntl>;
}) {
  if (!state || state === 'ok') return null;
  const labelId = CREDENTIAL_STATE_LABEL_IDS[state];
  return (
    <Badge variant={state === 'unverified' ? 'outline' : 'destructive'} title={detail ?? undefined}>
      {intl.formatMessage({ id: labelId })}
    </Badge>
  );
}

/**
 * AccountsPage — multi-account rotation surface (MDS, the accounts tab of
 * `/manage/billing` + legacy `/accounts`). Budget KPIs, a usage bar, and a grid
 * of per-account cards; add / edit / one-click-login all go through MDS dialogs.
 */
export function AccountsPage() {
  const policy = useProductPolicy();
  useCompanyTimeZone();
  const intl = useIntl();
  const [budget, setBudget] = useState<BudgetSummary | null>(null);
  const [loading, setLoading] = useState(false);
  const [showAddDialog, setShowAddDialog] = useState(false);
  const [pickerOpen, setPickerOpen] = useState(false);
  const [subscriptionWizardOpen, setSubscriptionWizardOpen] = useState(false);
  const [loginRuntime, setLoginRuntime] = useState<LoginRuntime | null>(null);
  const [cliCreds, setCliCreds] = useState<CliCredentialInfo[]>([]);
  // WP-C (§2-2) — the reverse of `[model] account_pool`: which staff members
  // name each account. `agents.list` already returns each agent's whole `model`
  // block (handlers.rs `handle_agents_list_filtered`), so this is one existing
  // RPC and zero backend work — no per-agent inspect fan-out. `null` means the
  // roster never resolved; the cards then show guidance instead of claiming
  // "nobody uses this account", which would be a fabricated answer.
  const [poolUsers, setPoolUsers] = useState<ReadonlyMap<string, ReadonlyArray<PoolUser>> | null>(null);

  const fetchBudget = useCallback(async () => {
    setLoading(true);
    try {
      const result = await api.accounts.budgetSummary();
      setBudget(result);
    } catch (e) {
      toast.error(intl.formatMessage({ id: 'toast.error.loadFailed' }, { message: formatError(e) }));
    } finally {
      setLoading(false);
    }
    // CLI-store credentials live outside the rotator —
    // fetched separately, and a failure here never blocks the budget view.
    try {
      const r = await api.accounts.cliCredentials();
      setCliCreds(r.credentials.filter((c) => String(c.runtime) !== 'gemini' && (c.installed || c.present)));
    } catch {
      setCliCreds([]);
    }
  }, [intl]);

  useEffect(() => {
    fetchBudget();
  }, [fetchBudget]);

  // Build the account → staff-members index once. A failure here must never
  // degrade the accounts view itself, so it stays in its own effect and leaves
  // `poolUsers` null (= "roster unavailable") rather than an empty map.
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

  const handleRotate = async () => {
    try {
      await api.accounts.rotate();
      await fetchBudget();
    } catch (e) {
      toast.error(intl.formatMessage({ id: 'toast.error.actionFailed' }, { message: formatError(e) }));
    }
  };

  const totalBudget = budget?.total_budget_cents ?? 0;
  const totalSpent = budget?.total_spent_cents ?? 0;
  const usagePercent = totalBudget > 0 ? Math.min(100, (totalSpent / totalBudget) * 100) : 0;
  const availableCliOptions = CLI_OPTIONS.filter(([rt]) => policy.allows('runtimes', rt));
  const claudeLoginAllowed = policy.allows('runtimes', 'claude');

  return (
    <div className="space-y-6">
      {/* Slim tab header — description left, actions right (spec §5.2). */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <p className="text-sm text-muted-foreground">{intl.formatMessage({ id: 'accounts.title' })}</p>
        <div className="flex flex-wrap items-center gap-2">
          <Button variant="outline" size="sm" onClick={handleRotate}>
            <RefreshCw />
            {intl.formatMessage({ id: 'accounts.rotate' })}
          </Button>
          <Button variant="brand" size="sm" onClick={() => setShowAddDialog(true)}>
            <Plus />
            {intl.formatMessage({ id: 'accounts.add' })}
          </Button>
        </div>
      </div>

      {/*
        一鍵登入 hero (2026-08-04, WP14). It used to be a small outline button
        wedged between 輪換 and 新增 above the budget tiles — the one thing every
        new user must do, dressed as the least important control on the page and
        buried in a spend readout. It now opens the page as a full-width card
        with room for what it actually does.

        WP-D (2026-08-18) split this into two entry points: a guided,
        QR-code + validated wizard for the common case (connecting a Claude
        subscription — the only flow headless boxes can actually complete,
        since `claude login`'s browser callback targets the CLI's own
        machine), and the original CLI picker for the other four runtimes /
        power users who want the raw streamed terminal.
      */}
      <div className="flex flex-wrap items-center gap-4 rounded-xl border border-brand/30 bg-brand/8 p-4">
        <span className="grid size-10 shrink-0 place-items-center rounded-lg bg-brand/15 text-brand">
          {claudeLoginAllowed ? <QrCodeIcon className="size-5" /> : <LogIn className="size-5" />}
        </span>
        <div className="min-w-56 flex-1">
          <p className="text-sm font-medium text-foreground">
            {intl.formatMessage({ id: claudeLoginAllowed ? 'accounts.subscriptionSetup.heroTitle' : 'accounts.cliLogin' })}
          </p>
          <p className="mt-0.5 text-xs text-muted-foreground">
            {intl.formatMessage({ id: claudeLoginAllowed ? 'accounts.subscriptionSetup.heroDesc' : policy.error ? 'productPolicy.error' : policy.loading ? 'productPolicy.loading' : 'accounts.cliLogin.pickHint' })}
          </p>
          {claudeLoginAllowed && <SubscriptionRiskNote className="mt-1.5" />}
        </div>
        <div className="flex flex-wrap items-center gap-2">
          {claudeLoginAllowed && (
            <Button variant="brand" onClick={() => setSubscriptionWizardOpen(true)}>
              <QrCodeIcon />
              {intl.formatMessage({ id: 'accounts.subscriptionSetup' })}
            </Button>
          )}
          <Button variant="outline" disabled={availableCliOptions.length === 0} onClick={() => setPickerOpen(true)}>
            <LogIn />
            {intl.formatMessage({ id: 'accounts.cliLogin' })}
          </Button>
        </div>
      </div>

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

      {/* Budget Summary KPIs */}
      <div className="grid grid-cols-1 gap-4 sm:grid-cols-3">
        <StatTile
          icon={TrendingUp}
          tone="warning"
          label={intl.formatMessage({ id: 'accounts.budget.used' })}
          value={`$${(totalSpent / 100).toFixed(2)}`}
        />
        <StatTile
          icon={PiggyBank}
          tone="success"
          label={intl.formatMessage({ id: 'accounts.budget.remaining' })}
          value={`$${((totalBudget - totalSpent) / 100).toFixed(2)}`}
        />
        <StatTile
          icon={Wallet}
          tone="brand"
          label={intl.formatMessage({ id: 'accounts.budget.total' })}
          value={`$${(totalBudget / 100).toFixed(2)}`}
        />
      </div>

      {/* Budget Summary progress */}
      <Card>
        <CardHeader>
          <CardTitle>{intl.formatMessage({ id: 'accounts.budget.total' })}</CardTitle>
        </CardHeader>
        <CardContent>
          <div className="h-3 overflow-hidden rounded-full bg-muted">
            <div
              className={cn(
                'h-full rounded-full transition-all',
                usagePercent > 80 ? 'bg-destructive' : usagePercent > 60 ? 'bg-warning' : 'bg-success'
              )}
              style={{ width: `${usagePercent}%` }}
            />
          </div>
          <p className="mt-2 flex justify-between text-xs text-muted-foreground">
            <span className="tabular-nums">
              ${(totalSpent / 100).toFixed(2)} / ${(totalBudget / 100).toFixed(2)}
            </span>
            <span className="tabular-nums">{usagePercent.toFixed(0)}%</span>
          </p>
        </CardContent>
      </Card>

      {/* Accounts List */}
      {!loading && budget?.accounts && budget.accounts.length > 0 ? (
        <div className="grid gap-4 sm:grid-cols-2 lg:grid-cols-3">
          {budget.accounts.map((account) => (
            <AccountCard
              key={account.id}
              account={account}
              intl={intl}
              onBudgetUpdated={fetchBudget}
              usedBy={poolUsers === null ? null : (poolUsers.get(account.id) ?? [])}
            />
          ))}
        </div>
      ) : !loading ? (
        <Empty icon={Wallet} title={intl.formatMessage({ id: 'common.noData' })} variant="dashed" />
      ) : null}

      {/* CLI subscription credentials keep their login in
          the CLI's own store (never a rotator account), surfaced here so a
          successful one-click login is visible on this page. */}
      {cliCreds.length > 0 && (
        <div className="space-y-3">
          <div>
            <h3 className="text-sm font-medium text-foreground">
              {intl.formatMessage({ id: 'accounts.cliCreds.title' })}
            </h3>
            <p className="text-xs text-muted-foreground">
              {intl.formatMessage({ id: 'accounts.cliCreds.desc' })}
            </p>
            <SubscriptionRiskNote className="mt-1" />
          </div>
          <div className="grid gap-4 sm:grid-cols-2 lg:grid-cols-3">
            {cliCreds.filter(c => policy.allows('runtimes', c.runtime)).map((c) => (
              <Card key={c.runtime}>
                <CardContent className="pt-5">
                  <div className="flex items-start justify-between gap-2">
                    <div className="flex items-center gap-3">
                      <div className="flex h-9 w-9 items-center justify-center rounded-lg bg-surface-muted">
                        <KeyRound className="h-4 w-4 text-muted-foreground" />
                      </div>
                      <div>
                        <p className="font-medium text-foreground">
                          {CLI_CRED_LABELS[c.runtime] ?? c.runtime}
                          {c.runtime === 'grok' && intl.formatMessage({ id: 'cliLogin.runtime.grok.suffix' })}
                          {isRemovedRuntime(c.runtime) && ` (${intl.formatMessage({ id: 'common.removed' })})`}
                        </p>
                        <p className="font-mono text-xs text-muted-foreground">{c.store}</p>
                      </div>
                    </div>
                    {c.present ? (
                      <Badge variant="secondary" className="bg-success/15 text-success">
                        {intl.formatMessage({ id: 'accounts.cliCreds.loggedIn' })}
                      </Badge>
                    ) : (
                      <Badge variant="outline">
                        {intl.formatMessage({ id: 'accounts.cliCreds.notLoggedIn' })}
                      </Badge>
                    )}
                  </div>
                  <div className="mt-3 flex items-center justify-between">
                    <p className="text-xs text-muted-foreground">
                      {c.present && c.modified_at
                        ? intl.formatMessage(
                            { id: 'accounts.cliCreds.updatedAt' },
                            { date: formatDateTime(c.modified_at * 1000, { year: 'numeric', month: 'numeric', day: 'numeric', hour: 'numeric', minute: 'numeric', second: 'numeric' }) },
                          )
                        : ' '}
                    </p>
                    <Button variant="outline" size="sm" onClick={() => setLoginRuntime(c.runtime)}>
                      <LogIn />
                      {intl.formatMessage({
                        id: c.present ? 'accounts.cliCreds.relogin' : 'accounts.cliCreds.login',
                      })}
                    </Button>
                  </div>
                </CardContent>
              </Card>
            ))}
          </div>
        </div>
      )}

      {/* Add Account Dialog */}
      <AddAccountDialog open={showAddDialog} onClose={() => setShowAddDialog(false)} onCreated={fetchBudget} />
    </div>
  );
}

function EndpointFields({ value, onChange, allowPrivate, onAllowPrivate }: {
  value: string; onChange: (value: string) => void;
  allowPrivate: boolean; onAllowPrivate: (value: boolean) => void;
}) {
  const intl = useIntl();
  return <>
    <Field label={intl.formatMessage({ id: 'accounts.endpoint.url' })} hint={intl.formatMessage({ id: 'accounts.endpoint.hint' })}>
      <Input aria-label={intl.formatMessage({ id: 'accounts.endpoint.url' })} value={value}
        placeholder="https://server.example/v1" onChange={(e) => onChange(e.target.value)} />
    </Field>
    {value.trim() !== '' && <label className="flex items-start gap-2 text-sm">
      <input type="checkbox" checked={allowPrivate} onChange={(e) => onAllowPrivate(e.target.checked)} />
      {intl.formatMessage({ id: 'accounts.endpoint.privateAck' })}
    </label>}
  </>;
}

function AddAccountDialog({
  open,
  onClose,
  onCreated,
}: {
  open: boolean;
  onClose: () => void;
  onCreated: () => void;
}) {
  const policy = useProductPolicy();
  const intl = useIntl();
  const [name, setName] = useState('');
  const [accountType, setAccountType] = useState('api_key');
  const [provider, setProvider] = useState(DEFAULT_PROVIDER_ID);
  const [apiKey, setApiKey] = useState('');
  const [baseUrl, setBaseUrl] = useState('');
  const [label, setLabel] = useState('');
  const [allowPrivate, setAllowPrivate] = useState(false);
  const [budget, setBudget] = useState('50');
  const [priority, setPriority] = useState('1');
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // An OAuth token is a consumer-subscription credential DuDuClaw would
  // store: same disclosure + acknowledgment as the one-click logins, and the
  // gateway refuses `accounts.add` type `oauth` without the flag.
  const [riskAck, setRiskAck] = useState(false);
  const isOauth = accountType === 'oauth';

  const providerEntry = findProviderEntry(provider);
  const customEndpoint = !isOauth && supportsBaseUrl(provider);
  useEffect(() => { setBaseUrl(''); setAllowPrivate(false); setApiKey(''); }, [provider, accountType]);

  // Every open starts unacknowledged; so does every switch to OAuth.
  useEffect(() => {
    if (open) setRiskAck(false);
  }, [open, accountType]);

  const handleSubmit = async () => {
    if (!name.trim()) return;
    if (!apiKey.trim()) {
      setError(intl.formatMessage({ id: 'accounts.provider.keyRequired' }));
      return;
    }
    if (isOauth && !riskAck) {
      setError(intl.formatMessage({ id: 'subscriptionRisk.error.notAccepted' }));
      return;
    }
    if (provider === 'compat' && (!label.trim() || !baseUrl.trim() || isOauth)) {
      setError(intl.formatMessage({ id: 'accounts.endpoint.required' }));
      return;
    }
    setSubmitting(true);
    setError(null);
    try {
      const result = await api.accounts.add({
        id: name.trim(),
        type: accountType,
        provider,
        key: apiKey.trim(),
        ...(customEndpoint ? { label: label.trim(), ...(baseUrl.trim() ? {
          base_url: baseUrl.trim(), allow_private_network: allowPrivate,
        } : {}) } : {}),
        monthly_budget_cents: Math.round(Number(budget) * 100),
        priority: Number(priority),
        ...(isOauth ? { accept_subscription_risk: riskAck } : {}),
      });
      onCreated();
      onClose();
      setName('');
      setBaseUrl(''); setLabel(''); setAllowPrivate(false);
      setProvider(DEFAULT_PROVIDER_ID);
      setApiKey('');
      setBudget('50');
      setPriority('1');
      // verified === false: saved, but the backend couldn't reach the
      // provider to confirm the credential is actually good (network, most
      // likely) — not an error, but worth a nudge to go check.
      if (result.verified === false) {
        toast.info(intl.formatMessage({ id: 'accounts.add.unverifiedNotice' }));
      }
    } catch (e) {
      // The gateway now returns human-written zh-TW sentences for credential
      // failures ("憑證無效（401）…" / "此組織已停用…" / short-lived token…) —
      // formatError() passes short CJK server sentences through verbatim
      // (sanitized) instead of the generic 加入失敗 clause that used to
      // swallow them here (this catch previously discarded `e` entirely).
      setError(
        isSubscriptionRiskRefusal(e)
          ? intl.formatMessage({ id: 'subscriptionRisk.error.notAccepted' })
          : formatError(e),
      );
    } finally {
      setSubmitting(false);
    }
  };

  const keyLabel = accountType === 'api_key' ? 'API Key' : 'OAuth Token';
  const keyPlaceholder =
    accountType === 'api_key'
      ? (providerEntry?.keyPlaceholder ?? intl.formatMessage({ id: 'accounts.provider.keyPlaceholder.generic' }))
      : 'oauth-token-...';

  return (
    <Dialog open={open} onOpenChange={(o) => !o && onClose()}>
      {/* The OAuth path adds the full risk disclosure; keep the dialog
          inside short viewports and scroll instead of clipping. */}
      <DialogContent className="max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>{intl.formatMessage({ id: 'accounts.add' })}</DialogTitle>
        </DialogHeader>

        <div className="space-y-4">
          <Field label={intl.formatMessage({ id: 'accounts.provider.name' })}>
            <Input
              type="text"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder={intl.formatMessage({ id: 'accounts.name.placeholder' })}
            />
          </Field>

          <Field label={intl.formatMessage({ id: 'accounts.provider.select' })}>
            <Select value={provider} onValueChange={(v) => setProvider(String(v))}>
              <SelectTrigger className="w-full">
                <SelectValue>{providerEntry?.label ?? provider}</SelectValue>
              </SelectTrigger>
              <SelectContent>
                {PROVIDER_CATALOG.filter(p => policy.allows('providers', p.id)).map((p) => (
                  <SelectItem key={p.id} value={p.id}>
                    {p.label}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </Field>

          <Field label={intl.formatMessage({ id: 'accounts.provider.authMethod' })}>
            <Select value={accountType} onValueChange={(v) => setAccountType(String(v))}>
              <SelectTrigger className="w-full">
                <SelectValue>{accountType === 'api_key' ? 'API Key' : 'OAuth Token'}</SelectValue>
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="api_key">API Key</SelectItem>
                <SelectItem value="oauth">OAuth Token</SelectItem>
              </SelectContent>
            </Select>
          </Field>

          {customEndpoint && <>
            {provider === 'compat' && <Field label={intl.formatMessage({ id: 'accounts.field.label' })}>
              <Input aria-label={intl.formatMessage({ id: 'accounts.field.label' })} value={label} onChange={(e) => setLabel(e.target.value)} />
            </Field>}
            <EndpointFields value={baseUrl} onChange={(value) => { setBaseUrl(value); setAllowPrivate(false); setApiKey(''); }}
              allowPrivate={allowPrivate} onAllowPrivate={setAllowPrivate} />
          </>}
          <Field label={keyLabel}>
            <div className="space-y-1.5">
              <SecretSourceField value={apiKey} onChange={setApiKey} placeholder={keyPlaceholder} />
              {accountType === 'api_key' && providerEntry?.keyUrl && (
                <a
                  href={providerEntry.keyUrl}
                  target="_blank"
                  rel="noreferrer"
                  className="inline-block text-xs text-brand underline underline-offset-2 hover:text-brand/80"
                >
                  {intl.formatMessage({ id: 'accounts.provider.getKey' }, { provider: providerEntry.label })}
                </a>
              )}
            </div>
          </Field>

          <div className="grid grid-cols-2 gap-4">
            <Field label={intl.formatMessage({ id: 'accounts.provider.budget' })}>
              <Input type="number" value={budget} onChange={(e) => setBudget(e.target.value)} min="1" />
            </Field>
            <Field
              label={intl.formatMessage({ id: 'accounts.provider.priority' })}
              hint={intl.formatMessage({ id: 'accounts.provider.priorityHint' })}
            >
              <Input type="number" value={priority} onChange={(e) => setPriority(e.target.value)} min="1" max="10" />
            </Field>
          </div>

          {isOauth && (
            <SubscriptionRiskDisclosure
              checked={riskAck}
              onCheckedChange={setRiskAck}
              vendor={subscriptionVendorFor(provider)}
            />
          )}

          {error && <p className="text-sm text-destructive">{error}</p>}
        </div>

        <DialogFooter>
          <DialogClose render={<Button variant="outline">{intl.formatMessage({ id: 'common.cancel' })}</Button>} />
          <Button
            variant="brand"
            onClick={handleSubmit}
            disabled={submitting || !name.trim() || (isOauth && !riskAck)}
          >
            {submitting ? intl.formatMessage({ id: 'common.loading' }) : intl.formatMessage({ id: 'accounts.add' })}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function AccountCard({
  account,
  intl,
  onBudgetUpdated,
  usedBy,
}: {
  account: AccountInfo;
  intl: ReturnType<typeof useIntl>;
  onBudgetUpdated: () => void;
  /** Staff members naming this account; `null` = roster unavailable (§2-2). */
  usedBy: ReadonlyArray<PoolUser> | null;
}) {
  const navigate = useNavigate();
  const [editing, setEditing] = useState(false);
  const [showDetails, setShowDetails] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [budgetInput, setBudgetInput] = useState(String(account.monthly_budget_cents / 100));
  const [saving, setSaving] = useState(false);

  const spentPercent =
    account.monthly_budget_cents > 0
      ? Math.min(100, (account.spent_this_month / account.monthly_budget_cents) * 100)
      : 0;

  const handleSaveBudget = async () => {
    setSaving(true);
    try {
      await api.accounts.updateBudget(account.id, Math.round(Number(budgetInput) * 100));
      setEditing(false);
      onBudgetUpdated();
    } catch (e) {
      toast.error(intl.formatMessage({ id: 'toast.error.saveFailed' }, { message: formatError(e) }));
    } finally {
      setSaving(false);
    }
  };

  const handleDelete = async () => {
    setDeleting(true);
    try {
      await api.accounts.remove(account.id);
      setConfirmDelete(false);
      onBudgetUpdated();
    } catch (e) {
      toast.error(intl.formatMessage({ id: 'toast.error.actionFailed' }, { message: formatError(e) }));
    } finally {
      setDeleting(false);
    }
  };

  return (
    <div className="rounded-xl border border-surface-border bg-surface p-5 shadow-[var(--surface-shadow)]">
      <div className="flex items-start justify-between">
        <div className="flex items-center gap-3">
          <div className="rounded-lg bg-muted p-2 text-muted-foreground">
            {(account.auth_method ?? 'unknown') === 'apikey' ? (
              <Key className="size-4" />
            ) : (
              <KeyRound className="size-4" />
            )}
          </div>
          <div>
            <h3 className="font-medium text-foreground">{account.id}</h3>
            <p className="text-xs text-muted-foreground">
              <span className="capitalize">
                {(account.auth_method ?? account.account_type ?? 'unknown').replace('_', ' ')}
              </span>
              {' · '}
              {account.provider === 'compat' ? account.label : providerDisplayName(account.provider)}
            </p>
          </div>
        </div>
        <div className="flex items-center gap-2">
          <Button
            variant="ghost"
            size="icon-sm"
            onClick={() => setShowDetails(true)}
            title={intl.formatMessage({ id: 'accounts.edit' })}
            aria-label={intl.formatMessage({ id: 'accounts.edit' })}
          >
            <Settings2 />
          </Button>
          <Button
            variant="ghost"
            size="icon-sm"
            className="text-destructive"
            onClick={() => setConfirmDelete(true)}
            title={intl.formatMessage({ id: 'accounts.remove' })}
            aria-label={intl.formatMessage({ id: 'accounts.remove' })}
          >
            <Trash2 />
          </Button>
          <CredentialStateBadge state={account.credential_state} detail={account.credential_detail} intl={intl} />
          {account.is_healthy ? (
            <Badge variant="secondary" className="bg-success/15 text-success">
              <CheckCircle />
            </Badge>
          ) : (
            <Badge variant="secondary" className="bg-warning/15 text-warning">
              <AlertTriangle />
            </Badge>
          )}
        </div>
      </div>

      <EditAccountDialog
        account={account}
        open={showDetails}
        onClose={() => setShowDetails(false)}
        onSaved={() => {
          setShowDetails(false);
          onBudgetUpdated();
        }}
      />
      <ConfirmDialog
        open={confirmDelete}
        onClose={() => setConfirmDelete(false)}
        onConfirm={() => void handleDelete()}
        title={intl.formatMessage({ id: 'accounts.remove' })}
        message={intl.formatMessage({ id: 'accounts.remove.confirm' }, { id: account.id })}
        requireText={account.id}
        requireTextHint={intl.formatMessage({ id: 'accounts.remove.typeId' })}
        busy={deleting}
      />

      <div className="mt-3 flex items-center gap-2 text-xs text-muted-foreground">
        <span>
          {intl.formatMessage({ id: 'accounts.priority' })}:{' '}
          <strong className="tabular-nums text-foreground">{account.priority}</strong>
        </span>
      </div>

      <div className="mt-4">
        <div className="mb-1 flex items-center justify-between text-xs text-muted-foreground">
          <span>{intl.formatMessage({ id: 'accounts.budget.used' })}</span>
          {editing ? (
            <div className="flex items-center gap-1">
              <span className="tabular-nums">${(account.spent_this_month / 100).toFixed(2)} / $</span>
              <Input
                type="number"
                min="1"
                value={budgetInput}
                onChange={(e) => setBudgetInput(e.target.value)}
                className="h-7 w-20 tabular-nums"
                autoFocus
              />
              <Button size="sm" variant="brand" onClick={handleSaveBudget} disabled={saving}>
                {intl.formatMessage({ id: 'common.save' })}
              </Button>
              <Button size="sm" variant="ghost" onClick={() => setEditing(false)}>
                {intl.formatMessage({ id: 'common.cancel' })}
              </Button>
            </div>
          ) : (
            <button
              onClick={() => {
                setBudgetInput(String(account.monthly_budget_cents / 100));
                setEditing(true);
              }}
              className="flex items-center gap-1 hover:text-brand"
            >
              <span className="tabular-nums">
                ${(account.spent_this_month / 100).toFixed(2)} / $
                {(account.monthly_budget_cents / 100).toFixed(2)}
              </span>
              <Pencil className="size-3" />
            </button>
          )}
        </div>
        <div className="h-1.5 overflow-hidden rounded-full bg-muted">
          <div
            className={cn('h-full rounded-full transition-all', spentPercent > 80 ? 'bg-destructive' : 'bg-warning')}
            style={{ width: `${spentPercent}%` }}
          />
        </div>
      </div>

      {/* WP-C (§2-2) — "which staff members run on this account". The page used
          to have zero links to any AI staff member, so an account could not be
          traced to the work it pays for. Each name opens that staff member's
          own 腦袋與引擎 settings, where the assignment is actually made
          (R-EDIT-SOURCE). */}
      <div className="mt-4 border-t border-surface-border pt-3">
        <p className="text-xs font-medium text-muted-foreground">
          {intl.formatMessage({ id: 'accounts.usedBy.title' })}
        </p>
        {usedBy === null ? (
          <p className="mt-1 text-xs text-muted-foreground">
            {intl.formatMessage({ id: 'accounts.usedBy.unavailable' })}
          </p>
        ) : usedBy.length === 0 ? (
          <p className="mt-1 text-xs text-muted-foreground">
            {intl.formatMessage({ id: 'accounts.usedBy.none' })}
          </p>
        ) : (
          <div className="mt-1.5 flex flex-wrap gap-1.5">
            {usedBy.map((u) => (
              <button
                key={u.name}
                type="button"
                onClick={() => navigate(`/agents/${encodeURIComponent(u.name)}/edit?tab=brain`)}
                className="inline-flex max-w-full items-center gap-1 rounded-4xl bg-brand/12 px-2.5 py-0.5 text-xs font-medium text-brand transition-colors hover:bg-brand/20"
                title={intl.formatMessage({ id: 'accounts.usedBy.openAgent' }, { name: u.display })}
              >
                <span className="truncate">{u.display}</span>
              </button>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}

// ── G.5 — full per-account edit (priority/tags/profile/email/subscription/label) ──

function EditAccountDialog({
  account,
  open,
  onClose,
  onSaved,
}: {
  account: AccountInfo;
  open: boolean;
  onClose: () => void;
  onSaved: () => void;
}) {
  const intl = useIntl();
  const [priority, setPriority] = useState(String(account.priority ?? 1));
  const [label, setLabel] = useState(account.label ?? '');
  const [email, setEmail] = useState(account.email ?? '');
  const [subscription, setSubscription] = useState(account.subscription ?? '');
  const [profile, setProfile] = useState('');
  const [baseUrl, setBaseUrl] = useState(account.base_url ?? '');
  const [allowPrivate, setAllowPrivate] = useState(account.allow_private_network ?? false);
  const [endpointKey, setEndpointKey] = useState('');
  const customEndpoint = account.auth_method !== 'oauth' && supportsBaseUrl(account.provider);
  const endpointChanged = baseUrl.trim() !== (account.base_url ?? '');
  // v1.68: prefilled from `accounts.list` (older gateways send none).
  const [tags, setTags] = useState<string[]>(account.tags ?? []);
  const [budget, setBudget] = useState(String((account.monthly_budget_cents ?? 0) / 100));
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // Reset form whenever a different account opens.
  useEffect(() => {
    if (open) {
      setPriority(String(account.priority ?? 1));
      setLabel(account.label ?? '');
      setEmail(account.email ?? '');
      setSubscription(account.subscription ?? '');
      setProfile('');
      setBaseUrl(account.base_url ?? '');
      setAllowPrivate(account.allow_private_network ?? false);
      setEndpointKey('');
      setTags(account.tags ?? []);
      setBudget(String((account.monthly_budget_cents ?? 0) / 100));
      setError(null);
    }
  }, [open, account]);

  const handleSubmit = async () => {
    setSaving(true);
    setError(null);
    try {
      await api.accounts.update({
        account_id: account.id,
        ...(customEndpoint ? { base_url: baseUrl.trim(), allow_private_network: !!baseUrl.trim() && allowPrivate,
          ...(endpointChanged ? { key: endpointKey.trim() } : {}),
        } : {}),
        priority: Number(priority),
        label,
        email,
        subscription,
        ...(profile.trim() !== '' ? { profile: profile.trim() } : {}),
        // Send the list whenever the gateway reported one (so clearing sends
        // `[]`); an older gateway without `tags` only gets typed tags.
        ...(account.tags !== undefined || tags.length > 0 ? { tags } : {}),
        monthly_budget_cents: Math.round(Number(budget) * 100),
      });
      onSaved();
    } catch (e) {
      setError(formatError(e));
    } finally {
      setSaving(false);
    }
  };

  return (
    <Dialog open={open} onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>
            {intl.formatMessage({ id: 'accounts.edit' })} — {account.id}
          </DialogTitle>
        </DialogHeader>
        <div className="space-y-4">
          <div className="grid grid-cols-2 gap-3">
            <Field label={intl.formatMessage({ id: 'accounts.provider.priority' })}>
              <Input type="number" min={1} max={100} value={priority} onChange={(e) => setPriority(e.target.value)} />
            </Field>
            <Field label={intl.formatMessage({ id: 'accounts.provider.budget' })}>
              <Input type="number" min={0} value={budget} onChange={(e) => setBudget(e.target.value)} />
            </Field>
          </div>
          {customEndpoint && <>
            <EndpointFields value={baseUrl} onChange={(value) => { setBaseUrl(value); setAllowPrivate(false); setEndpointKey(''); }}
              allowPrivate={allowPrivate} onAllowPrivate={setAllowPrivate} />
            {endpointChanged && <Field label={intl.formatMessage({ id: 'accounts.endpoint.newKey' })}>
              <SecretSourceField value={endpointKey} onChange={setEndpointKey} />
            </Field>}
          </>}
          <Field label={intl.formatMessage({ id: 'accounts.field.label' })}>
            <Input type="text" value={label} onChange={(e) => setLabel(e.target.value)} />
          </Field>
          <div className="grid grid-cols-2 gap-3">
            <Field label={intl.formatMessage({ id: 'accounts.field.email' })}>
              <Input type="email" value={email} onChange={(e) => setEmail(e.target.value)} />
            </Field>
            <Field label={intl.formatMessage({ id: 'accounts.field.subscription' })}>
              <Input
                type="text"
                value={subscription}
                onChange={(e) => setSubscription(e.target.value)}
                placeholder="pro / max / team"
              />
            </Field>
          </div>
          <Field
            label={intl.formatMessage({ id: 'accounts.field.profile' })}
            hint={intl.formatMessage({ id: 'accounts.field.profile.hint' })}
          >
            <Input type="text" value={profile} onChange={(e) => setProfile(e.target.value)} />
          </Field>
          <Field
            label={intl.formatMessage({ id: 'accounts.field.tags' })}
            hint={intl.formatMessage({ id: 'accounts.field.tags.hint' })}
          >
            <ChipEditor values={tags} onChange={setTags} placeholder="prod" addLabel={intl.formatMessage({ id: 'common.add' })} />
          </Field>
          {error && <p className="text-sm text-destructive">{error}</p>}
        </div>
        <DialogFooter>
          <DialogClose render={<Button variant="outline">{intl.formatMessage({ id: 'common.cancel' })}</Button>} />
          <Button variant="brand" onClick={handleSubmit} disabled={saving}>
            {saving ? intl.formatMessage({ id: 'common.saving' }) : intl.formatMessage({ id: 'common.save' })}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
