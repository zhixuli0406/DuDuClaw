import { useCallback, useEffect, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { AlertTriangle } from 'lucide-react';
import { api, type RedactionModelChecks } from '@/lib/api';
import { useAuthStore } from '@/stores/auth-store';
import { formatDateTime, useCompanyTimeZone } from '@/lib/company-time';
import { Card, CardHeader, CardTitle, CardContent, Button } from '@/components/mds';
import { validCanaries, modelCheckResult } from './redactionModelChecks';

export function RedactionModelChecksCard({ enabled }: { enabled: boolean }) {
  const admin = useAuthStore((s) => s.user?.role === 'admin');
  return admin ? <ModelChecks enabled={enabled} /> : null;
}

function ModelChecks({ enabled }: { enabled: boolean }) {
  const intl = useIntl();
  useCompanyTimeZone();
  const t = (key: string) => intl.formatMessage({ id: `redaction.checks.${key}` });
  const [summary, setSummary] = useState<RedactionModelChecks | null>(null);
  const [failed, setFailed] = useState(false);
  const [loading, setLoading] = useState(true);
  const [metadata, setMetadata] = useState<{ count: number; ids: string[] } | null>(null);
  const [valuesFailed, setValuesFailed] = useState(false);
  const [draft, setDraft] = useState('');
  const [busy, setBusy] = useState(false);
  const [actionFailed, setActionFailed] = useState(false);
  const [period, setPeriod] = useState<'last_24_hours' | 'last_7_days'>('last_24_hours');
  // Prevent an older poll from restoring a banner after acknowledgment.
  const request = useRef(0);
  const load = useCallback(async () => {
    const id = ++request.current;
    try {
      const next = await api.redaction.modelChecks.summary();
      if (id === request.current) { setSummary(next); setFailed(false); }
    } catch { if (id === request.current) setFailed(true); }
    finally { if (id === request.current) setLoading(false); }
  }, []);
  const loadValues = useCallback(async () => {
    setValuesFailed(false);
    try {
      const { count, ids } = await api.redaction.canaries.list();
      setMetadata({ count, ids });
    }
    catch { setValuesFailed(true); }
  }, []);
  useEffect(() => {
    void load(); void loadValues();
    const timer = setInterval(() => void load(), 30000);
    return () => { clearInterval(timer); request.current++; };
  }, [load, loadValues, enabled]);
  const saveValues = async (next: string[]) => {
    if (busy || !validCanaries(next)) return;
    setBusy(true); setActionFailed(false);
    try {
      const result = await api.redaction.canaries.set(next);
      if (!result.ok) throw new Error('Test values not saved');
      setDraft(''); await loadValues();
    }
    catch { setActionFailed(true); }
    finally { setBusy(false); }
  };
  const acknowledge = async () => {
    const incident = summary?.banner.incident_id;
    if (busy || !incident) return;
    setBusy(true); setActionFailed(false);
    ++request.current;
    try { await api.redaction.canaries.acknowledge(incident); await load(); }
    catch { setActionFailed(true); await load(); }
    finally { setBusy(false); }
  };
  const counts = summary?.[period];
  const replacement = draft.split('\n').map((value) => value.trim()).filter(Boolean);
  return <div className="space-y-4">
    {summary?.banner.active && <div role="alert" className="flex flex-wrap items-center gap-3 rounded-lg border border-destructive/30 bg-destructive/10 p-3 text-sm text-destructive">
      <AlertTriangle className="size-4 shrink-0" aria-hidden="true" />
      <span className="min-w-0 flex-1">{t('banner')}</span>
      <Button size="sm" variant="outline" disabled={busy || failed || !summary.banner.incident_id} onClick={() => void acknowledge()}>{t('acknowledge')}</Button>
    </div>}
    <Card>
      <CardHeader className="grid-cols-[1fr_auto] items-center"><CardTitle>{t('title')}</CardTitle><Button size="sm" variant="outline" onClick={() => void load()}>{t('refresh')}</Button></CardHeader>
      <CardContent className="space-y-4">
        {!enabled && <p className="text-sm text-muted-foreground">{t('off')}</p>}
        {loading && <p role="status">{t('loading')}</p>}
        {failed && <p role="alert" className="text-sm text-destructive">{t('failed')}</p>}
        {summary && counts && !failed && <>
          <div className="flex flex-wrap gap-2">{(['last_24_hours', 'last_7_days'] as const).map((value) => <Button key={value} size="sm" variant={period === value ? 'brand' : 'outline'} aria-pressed={period === value} onClick={() => setPeriod(value)}>{t(value)}</Button>)}</div>
          <dl className="grid grid-cols-2 gap-3 sm:grid-cols-4">{(['checks', 'residual', 'canary', 'unredacted_tool_results'] as const).map((key) => <div key={key} className="space-y-1 rounded-lg bg-muted p-3"><dt className="text-xs text-muted-foreground">{t(key)}</dt><dd className="text-lg font-semibold tabular-nums">{intl.formatNumber(counts[key])}</dd></div>)}</dl>
          <p className="text-xs text-muted-foreground">{t('coverage')}</p>
          <h4 className="text-sm font-medium">{t('recent')}</h4>
          {summary.recent.length === 0 ? <p className="text-sm text-muted-foreground">{t('empty')}</p> : <ul className="divide-y divide-surface-border">{summary.recent.map((event, i) => <li key={`${event.ts}-${i}`} className="grid gap-1 py-3 text-xs sm:grid-cols-4">
            <time>{formatDateTime(event.ts)}</time><span className="break-words">{event.agent_id}</span><span className="break-words">{event.tool || (event.source ? intl.formatMessage({ id: `redaction.source.${event.source}`, defaultMessage: t('otherSource') }) : '—')}</span><span>{t(modelCheckResult(event))}</span>
          </li>)}</ul>}
        </>}
        <div className="space-y-3 border-t border-surface-border pt-4">
          <h4 className="text-sm font-medium">{t('values')} {metadata && <span className="tabular-nums">{metadata.count}/50</span>}</h4>
          <p className="text-xs text-muted-foreground">{t('hint')}</p>
          {valuesFailed && <div role="alert" className="text-sm text-destructive">{t('valuesFailed')} <Button size="sm" variant="outline" onClick={() => void loadValues()}>{t('refresh')}</Button></div>}
          {metadata && !valuesFailed && <>
            <ul className="space-y-1">{metadata.ids.map((id, index) => <li key={`${id}-${index}`} className="break-all rounded-lg bg-muted px-2 py-1 font-mono text-xs">{id}</li>)}</ul>
            <textarea className="min-h-24 w-full rounded-md border border-surface-border bg-background p-2 text-sm" value={draft} disabled={busy} aria-label={t('replacement')} placeholder={t('replacement')} onChange={(e) => setDraft(e.target.value)} />
            <div className="flex gap-2"><Button variant="outline" disabled={busy || replacement.length === 0 || !validCanaries(replacement)} onClick={() => void saveValues(replacement)}>{t('replaceAll')}</Button><Button variant="outline" disabled={busy || metadata.count === 0} onClick={() => void saveValues([])}>{t('clearAll')}</Button></div>
          </>}
          {actionFailed && <p role="alert" className="text-sm text-destructive">{t('actionFailed')}</p>}
        </div>
        <a className="inline-block text-xs underline underline-offset-4" href="https://github.com/zhixuli0406/DuDuClaw/blob/main/docs/features/55-data-sources.md#model-bound-checks" target="_blank" rel="noreferrer">{t('help')}</a>
      </CardContent>
    </Card>
  </div>;
}
