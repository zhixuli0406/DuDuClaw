import { OwnerAskCard } from './OwnerAskCard';
import { useIntl } from 'react-intl';
import type { CardRef } from '@/stores/chat-frames';
import { ChatApprovalCard } from './ChatApprovalCard';
import { ChatTaskCard } from './ChatTaskCard';
import { chatCardClass } from './chat-card-state';

/** Host-issued references only. No text/Markdown artifact inference. */
export function ChatCard({ card }: { card: { readonly kind: string; readonly id: string } }) {
  if (card.kind === 'owner_ask') return <OwnerAskCard key={card.id} id={card.id} />;
  if (card.kind === 'approval') return <ChatApprovalCard key={card.id} id={card.id} />;
  if (card.kind === 'task') return <ChatTaskCard key={card.id} id={card.id} />;
  return <UnknownCard />;
}

function UnknownCard() {
  const intl = useIntl();
  return <div className={chatCardClass}>{intl.formatMessage({ id: 'webchat.card.unknown' })}</div>;
}

export function ChatCards({ cards }: { cards: readonly CardRef[] }) {
  // Stable within each kind; confirmation always precedes task summaries.
  return <div className="mt-2 space-y-2">{[...cards].sort((a, b) => Number(a.kind === 'task') - Number(b.kind === 'task'))
    .map(card => <ChatCard key={`${card.kind}:${card.id}`} card={card} />)}</div>;
}
