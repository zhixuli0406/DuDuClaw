import { useEffect, useState } from 'react';
import { useIntl } from 'react-intl';
import { Button, Skeleton } from '@/components/mds';
import { rpcErrorCode, rpcErrorMessage } from '@/lib/rpc-error';
import { formatError } from '@/lib/toast';
export const chatCardClass = 'min-w-0 rounded-xl border border-surface-border bg-card p-3 text-card-foreground [overflow-wrap:anywhere]';

/** Only enumerated RPC permission failures are treated as denied reads. */
export function cardReadDenied(error: unknown): boolean {
  const code = rpcErrorCode(error);
  if (code) return ['forbidden', 'permission_denied', 'unauthorized', 'login_required'].includes(code);
  // Owner RPCs currently return plain strings; remove this fallback after backend migration.
  return ['forbidden', 'permission_denied', 'unauthorized', 'permission denied', '沒有權限檢視或決定這張卡。', '請登入後再確認自己的卡片。'].includes(rpcErrorMessage(error) ?? '');
}

export function useCardRead<T>(read: () => Promise<T>, interval = 0) {
  const [state, setState] = useState<{ data?: T; error?: unknown; loading: boolean }>({ loading: true });
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    let active = true;
    let busy = false;
    setState({ loading: true });
    const load = async () => {
      if (busy) return;
      busy = true;
      try {
        const data = await read();
        if (active) setState({ data, loading: false });
      } catch (error) {
        // Clear previously visible data when permissions or the read change.
        if (active) setState({ error, loading: false });
      } finally { busy = false; }
    };
    void load();
    const timer = interval ? setInterval(() => void load(), interval) : undefined;
    return () => { active = false; clearInterval(timer); };
  }, [read, interval, attempt]);
  return { ...state, retry: () => setAttempt(value => value + 1) };
}

export function ChatCardState({ loading, error, retry }: { loading?: boolean; error?: unknown; retry?: () => void }) {
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: `webchat.card.${key}` });
  return <div className={chatCardClass}>
    {loading ? <div role="status" className="space-y-2"><span>{t('loading')}</span><Skeleton className="h-3 w-3/5 motion-reduce:animate-none" /><Skeleton className="h-3 w-4/5 motion-reduce:animate-none" /></div>
      : <div className="space-y-2" role="status"><p>{t(cardReadDenied(error) ? 'denied' : 'loadError')}</p>
        {!cardReadDenied(error) && <><p className="text-xs text-muted-foreground">{formatError(error)}</p><Button variant="outline" onClick={retry}>{t('retry')}</Button></>}
      </div>}
  </div>;
}

