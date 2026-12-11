import { useIntl } from 'react-intl';
import type { ReactNode } from 'react';
import type { ChatMessage, TurnThinking } from '@/stores/chat-store';
import type { TurnTimeline as Timeline } from '@/stores/chat-timeline';
import { TurnTimeline } from './TurnTimeline';

/** Stable sibling keys preserve disclosure choices when a reply first appears. */
export function TimelineMessages({ messages, timeline, thinking, activeMessageId, isStreaming, compact, renderMessage }: {
  messages: readonly ChatMessage[];
  timeline: Timeline;
  thinking: TurnThinking | null;
  activeMessageId: string | null;
  isStreaming: boolean;
  compact?: boolean;
  renderMessage: (message: ChatMessage) => ReactNode;
}) {
  const intl = useIntl();
  const processFor = (message: ChatMessage) => {
    const user = message.role === 'user' ? message : message.turnId ? messages.find(row => row.role === 'user' && row.turnId === message.turnId) : undefined;
    const live = !!user && user.delivery === 'running';
    const active = isStreaming && !!user?.turnId && user.turnId === activeMessageId;
    const activity = user?.liveActivity;
    const incomplete = user?.delivery === 'failed' || user?.delivery === 'cancelled';
    const process = message.role === 'assistant' && message.process !== undefined ? message.process
      : active ? { items: timeline.items, truncated: false }
        : activity ? { items: activity.timeline.items, truncated: false } : undefined;
    return <TurnTimeline key={`process:${message.turnId ?? message.id}`} compact={compact}
      live={live || active} incomplete={incomplete}
      process={process}
      thinking={active ? thinking : activity?.thinking ?? message.thinking} />;
  };
  return messages.flatMap(message => {
    const writing = isStreaming && message.role === 'assistant' && !('tokens' in message)
      && (!message.turnId || messages.some(user => user.turnId === message.turnId && user.delivery === 'running'));
    const rendered = <div key={`message:${message.id}`} aria-busy={writing || undefined}>
      {renderMessage(message)}
      {writing && !!message.content && <p className="px-3 py-1 text-xs text-muted-foreground">{intl.formatMessage({ id: 'chat.answer.writing' })}</p>}
    </div>;
    if (message.role === 'assistant') return [processFor(message),
      ...(message.content || message.artifact || message.cards?.length || message.computerWatch ? [rendered] : [])];
    if (message.role === 'user' && message.turnId && !messages.some(row => row.role === 'assistant' && row.turnId === message.turnId)
      && (message.delivery === 'running' || message.delivery === 'failed' || message.delivery === 'cancelled' || (isStreaming && message.turnId === activeMessageId))) {
      return [rendered, processFor(message)];
    }
    return [rendered];
  });
}
