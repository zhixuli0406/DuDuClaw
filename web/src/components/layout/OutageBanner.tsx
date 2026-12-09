import { useEffect, useState } from 'react';
import { Link } from 'react-router';
import { useIntl } from 'react-intl';
import { Info } from 'lucide-react';
import { client } from '@/lib/ws-client';
import { useAuthStore } from '@/stores/auth-store';
import { useConnectionStore } from '@/stores/connection-store';

export interface OutageStatus {
  kind: 'quota' | 'auth';
  since: string;
  vendor: string | null;
  affected_agent_count: number | null;
  next_retry_at: string | null;
}

function isOutageStatus(value: unknown): value is OutageStatus {
  if (!value || typeof value !== 'object') return false;
  const row = value as Record<string, unknown>;
  return (row.kind === 'quota' || row.kind === 'auth')
    && typeof row.since === 'string' && Number.isFinite(Date.parse(row.since))
    && (row.vendor == null || typeof row.vendor === 'string')
    && (row.affected_agent_count == null || (typeof row.affected_agent_count === 'number'
      && Number.isSafeInteger(row.affected_agent_count) && row.affected_agent_count >= 0))
    && (row.next_retry_at == null || (typeof row.next_retry_at === 'string'
      && Number.isFinite(Date.parse(row.next_retry_at))));
}

/** Poll only for the current administrator; discard late identity/connection results. */
export function OutageBanner() {
  const intl = useIntl();
  const userId = useAuthStore(s => s.user?.id);
  const admin = useAuthStore(s => s.user?.role === 'admin');
  const connected = useConnectionStore(s => s.state === 'connected');
  const [outages, setOutages] = useState<OutageStatus[]>([]);

  useEffect(() => {
    setOutages([]);
    if (!admin || !connected) return;
    let disposed = false;
    let pending = false;
    const refresh = async () => {
      if (pending) return;
      pending = true;
      try {
        const result = await client.call('system.outage_status', {}) as { outages?: unknown };
        if (!Array.isArray(result?.outages) || !result.outages.every(isOutageStatus)) {
          throw new Error('Invalid outage status');
        }
        if (!disposed) setOutages(result.outages);
      } catch {
        // An unreadable status must not be presented as a confirmed outage.
        if (!disposed) setOutages([]);
      } finally {
        pending = false;
      }
    };
    void refresh();
    const timer = setInterval(() => void refresh(), 30_000);
    return () => { disposed = true; clearInterval(timer); };
  }, [admin, connected, userId]);

  if (!admin || !connected || outages.length === 0) return null;
  return (
    <div role="status" className="flex items-start gap-3 rounded-lg border border-info/30 bg-info/10 px-4 py-3 text-sm">
      <Info className="mt-0.5 size-4 shrink-0 text-info" aria-hidden="true" />
      <div className="min-w-0 space-y-1">
        {outages.map(outage => (
          <p key={outage.kind}>
            {intl.formatMessage({ id: `outage.banner.${outage.kind}` }, {
              since: intl.formatTime(outage.since, { hour: '2-digit', minute: '2-digit' }),
            })}
            {' '}
            {intl.formatMessage({ id: 'outage.metadata' }, {
              vendor: outage.vendor ?? intl.formatMessage({ id: 'outage.unknown' }),
              count: outage.affected_agent_count == null
                ? intl.formatMessage({ id: 'outage.unknown' })
                : intl.formatNumber(outage.affected_agent_count),
              retry: outage.next_retry_at == null
                ? intl.formatMessage({ id: 'outage.unknown' })
                : intl.formatDate(outage.next_retry_at, {
                  month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit',
                }),
            })}
          </p>
        ))}
        <Link to="/app/system/accounts" className="inline-block font-medium underline underline-offset-4 focus-visible:outline focus-visible:outline-ring">
          {intl.formatMessage({ id: 'outage.accounts' })}
        </Link>
      </div>
    </div>
  );
}
