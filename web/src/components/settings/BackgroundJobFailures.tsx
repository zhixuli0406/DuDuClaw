import { useEffect, useState } from 'react';
import { useIntl } from 'react-intl';
import { api, type BackgroundJobFailure } from '@/lib/api';
import { useAuthStore } from '@/stores/auth-store';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/mds';

const REASONS = new Set([
  'not_logged_in', 'org_disabled', 'no_usable_account', 'rate_limited', 'billing',
  'timeout', 'empty_output', 'binary_missing', 'account_config_unavailable',
  'execution_failed', 'oversize_output', 'refusal_or_meta', 'protected_output',
  'empty_input', 'read_state', 'store', 'budget', 'utility',
]);

/** Read-only diagnostics. The RPC independently requires a live Admin identity. */
export function BackgroundJobFailures() {
  const intl = useIntl();
  const isAdmin = useAuthStore((s) => s.user?.role === 'admin');
  const [rows, setRows] = useState<BackgroundJobFailure[] | null>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    if (!isAdmin) return;
    let active = true;
    const load = async () => {
      try {
        const result = await api.system.backgroundFailures();
        if (!Array.isArray(result.failures)) throw new Error('Invalid status');
        if (active) { setRows(result.failures); setFailed(false); }
      } catch {
        if (active) setFailed(true);
      }
    };
    void load();
    const timer = window.setInterval(() => { void load(); }, 60_000);
    return () => { active = false; window.clearInterval(timer); };
  }, [isAdmin]);
  if (!isAdmin) return null;
  const t = (key: string) => intl.formatMessage({ id: `backgroundJobs.${key}` });
  return (
    <Card>
      <CardHeader>
        <CardTitle>{t('title')}</CardTitle>
        <CardDescription>{t('description')}</CardDescription>
      </CardHeader>
      <CardContent>
        {failed ? <p role="status">{t('unavailable')}</p> : rows === null ? (
          <p role="status">{t('loading')}</p>
        ) : rows.length === 0 ? <p>{t('empty')}</p> : (
          <ul className="space-y-4" aria-label={t('title')}>
            {rows.map((row, index) => (
              <li key={`${row.job}:${row.agent_id}:${index}`} className="rounded-xl border border-surface-border p-4">
                <p className="font-medium">{row.agent_name || t(row.agent_id ? 'unknownAgent' : 'system')} · {t(`job.${row.job}`)}</p>
                <p className="mt-1">{t(`reason.${REASONS.has(row.reason) ? row.reason : 'utility'}`)}</p>
                <p className="mt-2 text-sm text-muted-foreground">
                  {intl.formatMessage({ id: 'backgroundJobs.count' }, { count: row.count })}
                  {' · '}{t('lastTime')}{' '}
                  {row.last_time > 0 ? <time dateTime={new Date(row.last_time * 1000).toISOString()}>
                    {intl.formatDate(row.last_time * 1000, { year: 'numeric', month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' })}
                  </time> : t('unknownTime')}
                </p>
              </li>
            ))}
          </ul>
        )}
      </CardContent>
    </Card>
  );
}
