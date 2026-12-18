import { useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { ListChecks } from 'lucide-react';
import {
  Badge, Button, Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle, Spinner,
} from '@/components/mds';
import { client } from '@/lib/ws-client';

type PreviewRow = {
  source: string;
  channel: string;
  agent_id: string | null;
  state: 'valid' | 'dangling' | 'unbound' | 'review';
  count: number;
  remedy: string;
};

type Preview =
  | { status: 'loading' }
  | { status: 'error' }
  | { status: 'ready'; rows: PreviewRow[] };

export function RouteUpgradePreview() {
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: `channels.routePreview.${key}` });
  const [preview, setPreview] = useState<Preview | null>(null);
  const request = useRef(0);

  async function load() {
    const id = ++request.current;
    setPreview({ status: 'loading' });
    try {
      const result = await client.call('channels.route_upgrade_preview') as { schema_version: number; rows: PreviewRow[] };
      if (id !== request.current) return;
      if (result?.schema_version !== 1 || !Array.isArray(result.rows)) {
        setPreview({ status: 'error' });
        return;
      }
      setPreview({ status: 'ready', rows: result.rows });
    } catch {
      if (id === request.current) setPreview({ status: 'error' });
    }
  }

  return (
    <>
      <Button variant="outline" size="sm" aria-label={t('title')} onClick={() => void load()}>
        <ListChecks />
        <span className="hidden sm:inline">{t('title')}</span>
      </Button>
      <Dialog open={preview !== null} onOpenChange={(open) => {
        if (!open) {
          request.current += 1;
          setPreview(null);
        }
      }}>
        <DialogContent className="sm:max-w-2xl">
          <DialogHeader>
            <DialogTitle>{t('title')}</DialogTitle>
            <DialogDescription>{t('description')}</DialogDescription>
          </DialogHeader>
          {preview?.status === 'loading' && <p role="status" className="flex items-center gap-2 text-sm"><Spinner />{t('loading')}</p>}
          {preview?.status === 'error' && (
            <div className="space-y-3">
              <p role="alert" className="text-sm">{t('error')}</p>
              <Button variant="outline" onClick={() => void load()}>{t('refresh')}</Button>
            </div>
          )}
          {preview?.status === 'ready' && (
            <>
              {preview.rows.length === 0 ? <p className="text-sm">{t('empty')}</p> : (
                <ul className="max-h-[55vh] divide-y overflow-auto pr-2">
                  {preview.rows.map((row, index) => (
                    <li key={index} className="space-y-1 py-3 text-sm">
                      <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
                        <span className="font-medium">{t(`source.${row.source}`)}</span>
                        <span className="text-muted-foreground">{row.channel}{row.agent_id ? ` · ${row.agent_id}` : ''} · {intl.formatNumber(row.count)}</span>
                        <Badge variant="outline">{t(row.state)}</Badge>
                      </div>
                      <p className="text-muted-foreground">{row.remedy}</p>
                    </li>
                  ))}
                </ul>
              )}
              <Button variant="outline" className="justify-self-start" onClick={() => void load()}>{t('refresh')}</Button>
            </>
          )}
        </DialogContent>
      </Dialog>
    </>
  );
}
