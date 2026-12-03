import { useIntl } from 'react-intl';
import { Input } from '@/components/mds';
import type { StandingSendOffer, StandingSendRequest } from '@/lib/api';

export function StandingSendFields({ offer, value, onChange, disabled }: { offer: StandingSendOffer; value?: StandingSendRequest; onChange: (value?: StandingSendRequest) => void; disabled: boolean }) {
  const intl = useIntl();
  const t = (key: string, values?: Record<string, string | number>) => intl.formatMessage({ id: `standingSend.${key}` }, values);
  return <fieldset disabled={disabled || offer.limit_reached} className="space-y-3 rounded-lg border border-border p-4 text-sm">
    <label className="flex min-h-11 items-center gap-2"><input type="checkbox" checked={!!value} onChange={event => onChange(event.target.checked ? { subject_mode: 'exact', daily_cap: 1, valid_days: offer.max_valid_days } : undefined)} />{t('choose')}</label>
    {offer.limit_reached ? <p role="status">{t('limit', { count: offer.max_grants_per_user })}</p> : <p className="text-muted-foreground">{t('conditions')}</p>}
    {value && <>
      <label className="block space-y-1"><span>{t('subject')}</span><select className="min-h-11 w-full rounded-md border border-border bg-background px-3" value={value.subject_mode} onChange={event => onChange({ ...value, subject_mode: event.target.value as StandingSendRequest['subject_mode'] })}><option value="exact">{t('exact')}</option><option value="prefix">{t('prefix')}</option></select></label>
      <div className="grid gap-3 sm:grid-cols-2">{(['daily_cap', 'valid_days'] as const).map(key => <label key={key} className="space-y-1"><span>{t(key)}</span><Input type="number" min={1} step={1} max={key === 'daily_cap' ? offer.max_daily_per_grant : offer.max_valid_days} value={Number.isFinite(value[key]) ? value[key] : ''} onChange={event => onChange({ ...value, [key]: event.target.valueAsNumber })} /></label>)}</div>
    </>}
  </fieldset>;
}
