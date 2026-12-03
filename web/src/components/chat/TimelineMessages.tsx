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
      live={(live || active) && !!process?.items.length} incomplete={incomplete}
      process={process}
      thinking={active ? thinking : activity?.thinking ?? message.thinking} />;
  };
  return messages.flatMap(message => {
    const rendered = <div key={`message:${message.id}`}>{renderMessage(message)}</div>;
    if (message.role === 'assistant') return [processFor(message), rendered];
    if (message.role === 'user' && message.turnId && !messages.some(row => row.role === 'assistant' && row.turnId === message.turnId)
      && (message.delivery === 'running' || message.delivery === 'failed' || message.delivery === 'cancelled' || (isStreaming && message.turnId === activeMessageId))) {
      return [rendered, processFor(message)];
    }
    return [rendered];
  });
}
