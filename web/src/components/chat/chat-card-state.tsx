import { useCallback, useEffect, useRef, useState } from 'react';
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
  return ['forbidden', 'permission_denied', 'unauthorized', 'permission denied', '沒有權限檢視或決定這張卡。', '請登入後再確認自己的卡片。', '無法回答這個問題，請確認身分與對話是否仍有效。'].includes(rpcErrorMessage(error) ?? '');
}

export function useCardRead<T>(read: () => Promise<T>, interval = 0) {
  const [state, setState] = useState<{ data?: T; error?: unknown; loading: boolean }>({ loading: true });
  const loader = useRef<() => Promise<void>>(async () => {});
  const refresh = useCallback(() => loader.current(), []);
  useEffect(() => {
    let active = true;
    let inflight = 0;
    let sequence = 0;
    setState({ loading: true });
    const load = async () => {
      const request = ++sequence;
      inflight++;
      try {
        const data = await read();
        if (active && request === sequence) setState({ data, loading: false });
      } catch (error) {
        if (active && request === sequence) setState(previous => ({
          // A temporary outage must not discard an owner's unsent edit.
          data: cardReadDenied(error) ? undefined : previous.data, error, loading: false,
        }));
      } finally { inflight--; }
    };
    loader.current = load;
    void load();
    const timer = interval ? setInterval(() => { if (!inflight) void load(); }, interval) : undefined;
    return () => { active = false; loader.current = async () => {}; clearInterval(timer); };
  }, [read, interval]);
  return { ...state, retry: refresh, refresh };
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

