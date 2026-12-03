import { useCallback, useEffect, useState } from 'react';
import { useIntl } from 'react-intl';
import { api, type OwnerApprovalCard } from '@/lib/api';
import { Button } from '@/components/mds';
import { ChatApprovalCard } from '@/components/chat/ChatApprovalCard';

export function OwnerApprovalSection() {
  const intl = useIntl();
  const t = (key: string) => intl.formatMessage({ id: `standingSend.${key}` });
  const [cards, setCards] = useState<OwnerApprovalCard[]>();
  const [error, setError] = useState(false);
  const load = useCallback(async () => {
    try {
      const result = await api.me.approvals.list();
      if (!Array.isArray(result.approvals)) throw new Error('Invalid list');
      setCards(result.approvals); setError(false);
    } catch { setCards(undefined); setError(true); }
  }, []);
  useEffect(() => {
    void load();
    const timer = window.setInterval(load, 30_000);
    window.addEventListener('focus', load);
    return () => { window.clearInterval(timer); window.removeEventListener('focus', load); };
  }, [load]);
  return <section className="space-y-3 border-b border-border p-3" aria-label={t('inboxTitle')}>
    <h2 className="font-medium">{t('inboxTitle')}</h2>
    {error ? <div role="alert"><p>{t('cardsError')}</p><Button variant="outline" onClick={() => void load()}>{t('retry')}</Button></div>
      : !cards ? <p aria-live="polite">{t('loading')}</p> : cards.length === 0 ? <p className="text-sm text-muted-foreground">{t('cardsEmpty')}</p>
        : cards.map(card => <ChatApprovalCard key={card.id} id={card.id} />)}
  </section>;
}
