import { useModelCap } from '@/hooks/useModelCap';
import { useAuthStore } from '@/stores/auth-store';
import { hasMinRole } from '@/lib/roles';
import { useProductPolicy } from '@/lib/product-policy';
import { useState } from 'react';
import { Link } from 'react-router';
import { filterModels, hasModelAccount, withinModelTierCap, modelPreferenceKey, readShowAll, writeShowAll } from './model-picker-filter';
import { useIntl } from 'react-intl';
import { RefreshCw } from 'lucide-react';
import { inputClass, selectClass } from './controlClass';
import type { AvailableModel } from '@/hooks/useAvailableModels';

const CUSTOM = '__custom__';

interface ModelSelectProps {
  value: string;
  onChange: (value: string) => void;
  models: AvailableModel[];
  loading?: boolean;
  disabled?: boolean;
  error?: string | null;
  id?: string;
  ariaLabel?: string;
  /** RFC3339 timestamp of the last discovery run — drives "updated N ago". */
  discoveredAt?: string | null;
  /** True while a live re-probe is in flight (disables the refresh button). */
  refreshing?: boolean;
  /** When provided, renders a refresh button that triggers a live re-probe. */
  onRefresh?: () => void;
}

/** Coarse relative-time bucket for `intl.formatRelativeTime`. */
function relativeParts(
  iso: string | null | undefined
): { value: number; unit: 'second' | 'minute' | 'hour' | 'day' } | null {
  if (!iso) return null;
  const then = Date.parse(iso);
  if (Number.isNaN(then)) return null;
  const diffSec = Math.round((then - Date.now()) / 1000); // negative = past
  const abs = Math.abs(diffSec);
  if (abs < 60) return { value: diffSec, unit: 'second' };
  if (abs < 3600) return { value: Math.round(diffSec / 60), unit: 'minute' };
  if (abs < 86400) return { value: Math.round(diffSec / 3600), unit: 'hour' };
  return { value: Math.round(diffSec / 86400), unit: 'day' };
}

/**
 * Unified model picker backed by the live `models.list` registry.
 *
 * - Lists cloud/local models grouped by provider type.
 * - Keeps the current value selectable even when it is not in the registry
 *   (shown as "custom") — never silently drops an unknown / local model id.
 * - Offers manual entry only when no model cap restricts the selection.
 * - Degrades to a plain text input when the registry cannot be fetched, so the
 *   operator can still enter a model instead of facing a fake or empty list.
 */
export function ModelSelect({
  value,
  onChange,
  models,
  loading,
  disabled,
  error,
  id,
  ariaLabel,
  discoveredAt,
  refreshing,
  onRefresh,
}: ModelSelectProps) {
  const user = useAuthStore(s => s.user);
  const capState = useModelCap();
  const blocked = disabled || capState.loading || capState.error;
  const capIndex = capState.levels.findIndex(l => l.id === capState.cap);
  const withinCap = (m: AvailableModel) => {
    if (!withinModelTierCap(m)) return false;
    if (!capState.required || capState.cap === null) return true;
    const index = m.type === 'local' ? 0 : capState.levels.findIndex(l => l.id === m.tier?.id);
    return (index < 0 ? capState.levels.length - 1 : index) <= capIndex;
  };
  const restricted = (capState.required && capState.cap !== null) || models.some(m => !withinModelTierCap(m));

  const canRefresh = hasMinRole(user?.role, 'manager');
  const preferenceKey = modelPreferenceKey(user?.id ?? 'anonymous');
  const [preference, setPreference] = useState(() => ({ key: preferenceKey, showAll: readShowAll(preferenceKey) }));
  const showAll = preference.key === preferenceKey ? preference.showAll : readShowAll(preferenceKey);
  const policy = useProductPolicy();
  const intl = useIntl();
  const [custom, setCustom] = useState(false);

  const allowed = filterModels(models, [m => m.type === 'local' || policy.allows('providers', m.provider ?? '')]);
  const visible = filterModels(allowed, showAll ? [] : [hasModelAccount]);
  const current = allowed.find(m => m.id === value);
  const currentOverCap = models.some(m => m.id === value && !withinCap(m));
  const currentWithoutAccount = value !== '' && !currentOverCap && (!current || !hasModelAccount(current));
  const cloud = visible.filter(m => m.type === 'cloud' && !(currentWithoutAccount && m.id === value));
  const local = visible.filter(m => m.type === 'local');
  const empty = !loading && visible.length === 0;
  const noList = Boolean(error) || (!loading && models.length === 0);

  // Group cloud models by provider so a provider whose live discovery failed
  // (source === 'fallback') can be flagged as a stale default list.
  const providerOrder: string[] = [];
  const byProvider = new Map<string, AvailableModel[]>();
  for (const m of cloud) {
    const p = m.provider ?? 'cloud';
    if (!byProvider.has(p)) {
      byProvider.set(p, []);
      providerOrder.push(p);
    }
    byProvider.get(p)!.push(m);
  }

  const parts = relativeParts(discoveredAt);
  const updatedText = parts
    ? intl.formatMessage(
        { id: 'model.select.updated' },
        { time: intl.formatRelativeTime(parts.value, parts.unit) }
      )
    : intl.formatMessage({ id: 'model.select.neverUpdated' });

  // Header row: "updated N ago" + optional refresh button. Shown whenever a
  // refresh handler is wired, regardless of list/manual mode.
  const header = onRefresh && canRefresh ? (
    <div className="flex items-center justify-between gap-2">
      <span className="text-xs text-muted-foreground">{updatedText}</span>
      <button
        type="button"
        onClick={onRefresh}
        disabled={refreshing || blocked}
        title={intl.formatMessage({ id: 'model.select.refresh' })}
        aria-label={intl.formatMessage({ id: 'model.select.refresh' })}
        className="cursor-pointer text-xs text-muted-foreground transition hover:text-brand disabled:cursor-not-allowed disabled:opacity-50"
      >
        <RefreshCw className={refreshing ? 'size-3.5 animate-spin' : 'size-3.5'} aria-hidden="true" />
      </button>
    </div>
  ) : null;

  // No usable registry (fetch failed, or empty and not loading) OR the operator
  // opted into free-form entry → plain text input. Never fabricate a list.
  if ((noList || custom) && !restricted) {
    return (
      <div className="space-y-1">
        {header}
        {capState.error && <p role="alert" className="text-xs text-destructive">{intl.formatMessage({ id: 'model.cap.unreadable' })}</p>}
        <input
          id={id}
          type="text"
          disabled={blocked}
          value={value}
          aria-label={ariaLabel}
          onChange={(e) => { if (!blocked) onChange(e.target.value); }}
          placeholder={intl.formatMessage({ id: 'model.select.customPlaceholder' })}
          className={inputClass}
        />
        {noList ? (
          <p className="text-xs text-destructive">
            {intl.formatMessage({ id: 'model.select.unavailable' })}
          </p>
        ) : (
          <button
            type="button"
            disabled={blocked}
            onClick={() => setCustom(false)}
            className="cursor-pointer text-xs text-brand hover:underline"
          >
            {intl.formatMessage({ id: 'model.select.backToList' })}
          </button>
        )}
      </div>
    );
  }

  const optionLabel = (m: AvailableModel, label: string) => {
    const tier = capState.levels.find(l => l.id === m.tier?.id)?.label ?? m.tier?.label ?? (m.type === 'local' ? capState.levels[0]?.label : capState.levels.at(-1)?.label);
    const text = tier ? `${label} · ${tier}` : label;
    return withinCap(m) ? text : `${text} — ${intl.formatMessage({ id: 'model.cap.exceeded' }, { cap: capState.levels.find(l => l.id === capState.cap)?.label ?? '—' })}`;
  };
  const cloudLabel = intl.formatMessage({ id: 'model.select.cloud' });
  const fallbackNote = intl.formatMessage({ id: 'model.select.fallbackNote' });

  return (
    <div className="space-y-1">
      {header}
      {capState.error && <p role="alert" className="text-xs text-destructive">{intl.formatMessage({ id: 'model.cap.unreadable' })}</p>}
      <select
        id={id}
        aria-label={ariaLabel}
        value={value}
        disabled={loading || blocked || (restricted && noList)}
        onChange={(e) => {
          if (blocked || (restricted && noList)) return;
          if (e.target.value === CUSTOM) {
            setCustom(true);
            return;
          }
          if (models.some(m => m.id === e.target.value && !withinCap(m))) return;
          onChange(e.target.value);
        }}
        className={selectClass}
      >
        {loading && <option value={value}>{intl.formatMessage({ id: 'model.select.loading' })}</option>}
        {!loading && value === '' && (
          <option value="">{intl.formatMessage({ id: 'model.select.placeholder' })}</option>
        )}
        {currentOverCap && !visible.some(m => m.id === value) && <option value={value} disabled>{optionLabel(current ?? models.find(m => m.id === value)!, current?.label ?? value)}</option>}
        {currentWithoutAccount && (
          <option value={value} disabled={restricted}>
            {intl.formatMessage({ id: 'model.select.currentWithoutAccount' }, { model: current?.label ?? value })}
          </option>
        )}
        {providerOrder.map((provider) => {
          const group = byProvider.get(provider)!;
          const isFallback = group.every((m) => m.source === 'fallback');
          const providerLabel = provider === 'cloud' ? cloudLabel : `${cloudLabel} · ${provider}`;
          const source = group.every((m) => m.source === 'cli_catalog') ? 'cliCatalog'
            : group.every((m) => m.source === 'cli_bundled') ? 'cliBundled' : null;
          const label = isFallback ? `${providerLabel} ${fallbackNote}`
            : source ? `${providerLabel} · ${intl.formatMessage({ id: `models.source.${source}` })}` : providerLabel;
          return (
            <optgroup key={provider} label={label}>
              {group.map((m) => {
                const sourceKey = ({ account_api: 'accountApi', cli_help: 'cliHelp', cli_catalog: 'cliCatalog', cli_bundled: 'cliBundled', price_table: 'priceTable', fallback: 'fallback', cli_probe: 'cliProbe', live_api: 'accountApi', help_parse: 'cliHelp', pty_probe: 'cliProbe' } as Record<string, string>)[m.source ?? ''];
                const label = sourceKey ? `${m.label} · ${intl.formatMessage({ id: `models.source.${sourceKey}` })}` : m.label;
                return <option key={`${m.vendor}:${m.id}`} value={m.id} disabled={!withinCap(m)}>{optionLabel(m, label)}</option>;
              })}
            </optgroup>
          );
        })}
        {local.length > 0 && (
          <optgroup label={intl.formatMessage({ id: 'model.select.local' })}>
            {local.map((m) => (
              <option key={m.id} value={m.id} disabled={!withinCap(m)}>{optionLabel(m, m.label)}</option>
            ))}
          </optgroup>
        )}
        <option value={CUSTOM} disabled={restricted || models.some(m => !withinCap(m))}>{intl.formatMessage({ id: 'model.select.custom' })}</option>
      </select>
      {restricted && noList && <p role="alert" className="text-xs text-destructive">{intl.formatMessage({ id: 'model.select.unavailable' })}</p>}
      {currentOverCap && <p className="text-xs text-muted-foreground">{intl.formatMessage({ id: 'model.cap.exceeded' }, { cap: capState.levels.find(l => l.id === capState.cap)?.label ?? '—' })}</p>}
      {empty && (
        <p className="text-xs text-muted-foreground">
          {intl.formatMessage({ id: user?.role === 'admin' ? 'model.select.noAccounts' : 'model.select.noAccountsMember' })}
          {user?.role === 'admin' && <> <Link className="text-brand hover:underline" to="/app/system/accounts">{intl.formatMessage({ id: 'model.select.addAccount' })}</Link></>}
        </p>
      )}
      <label className="flex cursor-pointer items-center gap-2 text-xs text-muted-foreground">
        <input type="checkbox" disabled={blocked} checked={showAll} onChange={e => {
          const next = e.target.checked;
          setPreference({ key: preferenceKey, showAll: next });
          writeShowAll(preferenceKey, next);
        }} />
        {intl.formatMessage({ id: 'model.select.showAll' })}
      </label>
    </div>
  );
}
