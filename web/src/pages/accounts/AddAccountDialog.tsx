import { useEffect, useState } from 'react';
import { useIntl } from 'react-intl';
import { api } from '@/lib/api';
import { formatError, toast } from '@/lib/toast';
import { useProductPolicy } from '@/lib/product-policy';
import { PROVIDER_CATALOG, DEFAULT_PROVIDER_ID, findProviderEntry, supportsBaseUrl } from '@/lib/provider-catalog';
import { SecretSourceField } from '@/components/shared/SecretSourceField';
import { SubscriptionRiskDisclosure } from '@/components/SubscriptionRiskDisclosure';
import { isSubscriptionRiskRefusal, subscriptionVendorFor } from '@/lib/subscription-risk';
import { Button, Input, Select, SelectTrigger, SelectValue, SelectContent, SelectItem, Dialog, DialogContent, DialogHeader, DialogTitle, DialogFooter, DialogClose } from '@/components/mds';
import { Field, EndpointFields } from './Fields';
export function AddAccountDialog({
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
  const [budget, setBudget] = useState('');
  const [priority, setPriority] = useState('1');
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // An OAuth token is a consumer-subscription credential DuDuClaw would
  // store: same disclosure + acknowledgment as the one-click logins, and the
  // gateway refuses `accounts.add` type `oauth` without the flag.
  const [probeModels, setProbeModels] = useState(true);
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
    if (budget.trim() && (!Number.isSafeInteger(Math.round(Number(budget) * 100)) || Number(budget) < 0)) {
      setError(intl.formatMessage({ id: 'accounts.vendorBudget.invalid' })); return;
    }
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
        ...(!isOauth && budget.trim() ? { monthly_budget_cents: Math.round(Number(budget) * 100) } : {}),
        probe_models: probeModels,
        priority: Number(priority),
        ...(isOauth ? { accept_subscription_risk: riskAck } : {}),
      });
      onCreated();
      onClose();
      setName('');
      setBaseUrl(''); setLabel(''); setAllowPrivate(false);
      setProvider(DEFAULT_PROVIDER_ID);
      setApiKey('');
      setBudget('');
      setPriority('1'); setProbeModels(true);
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
            <Select value={provider} onValueChange={(v) => { setProvider(String(v)); if (v === 'compat') setAccountType('api_key'); }}>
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
                {provider !== 'compat' && <SelectItem value="oauth">OAuth Token</SelectItem>}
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
            {!isOauth && <Field label={intl.formatMessage({ id: 'accounts.provider.budget' })} hint={intl.formatMessage({ id: 'accounts.vendorBudget.addUnlimitedPending' })}>
              <Input type="number" value={budget} onChange={(e) => setBudget(e.target.value)} min="0" step="0.01" aria-label={intl.formatMessage({ id: 'accounts.provider.budget' })} />
            </Field>}
            <Field
              label={intl.formatMessage({ id: 'accounts.provider.priority' })}
              hint={intl.formatMessage({ id: 'accounts.provider.priorityHint' })}
            >
              <Input type="number" value={priority} onChange={(e) => setPriority(e.target.value)} min="1" max="10" />
            </Field>
          </div>

          <label className="flex items-start gap-2 text-sm"><input type="checkbox" checked={!probeModels} onChange={e => setProbeModels(!e.target.checked)} />{intl.formatMessage({ id: 'accounts.probe.disabledSetting' })}</label>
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
            disabled={submitting || !name.trim() || (isOauth && !riskAck) || (provider === 'compat' && (!label.trim() || !baseUrl.trim() || isOauth))}
          >
            {submitting ? intl.formatMessage({ id: 'common.loading' }) : intl.formatMessage({ id: 'accounts.add' })}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

