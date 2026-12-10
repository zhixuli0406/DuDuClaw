import { useEffect, useState } from 'react';
import { useIntl } from 'react-intl';
import { api, type AccountInfo } from '@/lib/api';
import { formatError } from '@/lib/toast';
import { supportsBaseUrl } from '@/lib/provider-catalog';
import { SecretSourceField } from '@/components/shared/SecretSourceField';
import { ChipEditor } from '@/components/shared/ChipEditor';
import { Button, Input, Dialog, DialogContent, DialogHeader, DialogTitle, DialogFooter, DialogClose } from '@/components/mds';
import { Field, EndpointFields } from './Fields';
export function EditAccountDialog({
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
  const [budget, setBudget] = useState((Number.isSafeInteger(account.monthly_budget_cents) ? String(account.monthly_budget_cents / 100) : ''));
  const [probeModels, setProbeModels] = useState(account.probe_models !== false);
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
      setBudget((Number.isSafeInteger(account.monthly_budget_cents) ? String(account.monthly_budget_cents / 100) : ''));
      setProbeModels(account.probe_models !== false);
      setError(null);
    }
  }, [open, account]);

  const handleSubmit = async () => {
    if (account.provider === 'compat' && (!label.trim() || !baseUrl.trim())) { setError(intl.formatMessage({ id: 'accounts.endpoint.required' })); return; }
    if (account.auth_method !== 'oauth' && !budget.trim() && Number.isSafeInteger(account.monthly_budget_cents)) { setError(intl.formatMessage({ id: 'accounts.vendorBudget.accountClearUnsupported' })); return; }
    if (!Number.isSafeInteger(Math.round(Number(budget) * 100)) || Number(budget) < 0) { setError(intl.formatMessage({ id: 'accounts.vendorBudget.invalid' })); return; }
    setSaving(true);
    setError(null);
    try {
      await api.accounts.update({
        account_id: account.id,
        ...(customEndpoint && (endpointChanged || allowPrivate !== !!account.allow_private_network) ? { base_url: baseUrl.trim(), allow_private_network: !!baseUrl.trim() && allowPrivate,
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
        ...(account.auth_method !== 'oauth' && budget.trim() ? { monthly_budget_cents: Math.round(Number(budget) * 100) } : {}),
        probe_models: probeModels,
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
      <DialogContent className="max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-lg">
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
            {account.auth_method !== 'oauth' && <Field label={intl.formatMessage({ id: 'accounts.provider.budget' })}>
              <Input type="number" min={0} step="0.01" placeholder={intl.formatMessage({ id: 'accounts.group.unlimited' })} value={budget} onChange={(e) => setBudget(e.target.value)} />
            </Field>}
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
          <label className="flex items-start gap-2 text-sm"><input type="checkbox" checked={!probeModels} onChange={e => setProbeModels(!e.target.checked)} />{intl.formatMessage({ id: 'accounts.probe.disabledSetting' })}</label>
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
