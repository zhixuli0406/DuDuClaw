import { useState } from 'react';
import { useIntl } from 'react-intl';
import { api, type RedactionEgressRule } from '@/lib/api';
import { Switch, Select, SelectTrigger, SelectValue, SelectContent, SelectItem } from '@/components/mds';
import { QUERY_RESTORE_KEYS, queryRestoreEnabled, buildQueryRestorePatch } from './redactionSystems';

export function RedactionQueryRestore({ kind, protection, rules, onReload }: {
  kind: string; protection: boolean; rules: Record<string, RedactionEgressRule>; onReload: () => Promise<unknown>;
}) {
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: `redaction.query.${key}` });
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  if (kind === 'files') return null;
  if (kind !== 'db' && kind !== 'odoo') return <p className="mt-3 text-xs text-muted-foreground">{t('label')}：{t('notApplicable')}</p>;
  const keys = QUERY_RESTORE_KEYS[kind];
  const enabled = queryRestoreEnabled(rules, keys);
  const form = rules[keys[0]]?.restore_form ?? 'original';
  const save = async (next: boolean, nextForm = form) => {
    if (busy || !protection) return;
    setBusy(true); setFailed(false);
    try {
      const result = await api.redaction.update({ tool_egress: buildQueryRestorePatch(keys, next, nextForm, rules) });
      if (result.warning || !result.applied) { setFailed(true); return; }
      if (!await onReload()) setFailed(true);
    } catch { setFailed(true); }
    finally { setBusy(false); }
  };
  return <div className="mt-3 space-y-2 border-t border-surface-border pt-3 text-xs">
    <label className="flex items-center justify-between gap-3">
      <span>{t('label')}</span>
      <Switch checked={enabled} disabled={busy || !protection} onCheckedChange={(value) => void save(value)} aria-label={t('label')} />
    </label>
    {!protection && <p className="text-muted-foreground">{t('disabled')}</p>}
    {kind === 'db' && <p className="text-muted-foreground">{t('allDatabases')}</p>}
    {enabled && <div className="flex items-center gap-2">
      <span>{t('format')}</span>
      <Select value={form} onValueChange={(value) => { if (value === 'original' || value === 'normalized') void save(true, value); }}>
        <SelectTrigger size="sm" disabled={busy || !protection} aria-label={t('format')}><SelectValue>{t(form)}</SelectValue></SelectTrigger>
        <SelectContent>{(['original', 'normalized'] as const).map((value) => <SelectItem key={value} value={value}>{t(value)}</SelectItem>)}</SelectContent>
      </Select>
    </div>}
    {failed && <p role="alert" className="text-destructive">{t('failed')}</p>}
  </div>;
}
