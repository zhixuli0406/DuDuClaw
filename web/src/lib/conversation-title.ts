import type { IntlShape } from 'react-intl';
import type { ChatSessionSummary } from './api';
import { channelLabel } from './session-channel';

export function conversationTitle(session: ChatSessionSummary, intl: IntlShape): string {
  if (session.thread_id) return intl.formatMessage({ id: 'memberThread.title' }, { name: session.title || session.agent_id });
  if (session.read_only && !session.own_channel) return intl.formatMessage({ id: 'boundHistory.label' });
  return session.title?.trim() || (session.own_channel
    ? intl.formatMessage({ id: 'ownHistory.channelTitle' }, { channel: channelLabel(session.channel ?? '') })
    : intl.formatMessage({ id: 'webchat.history.untitled' }));
}

export function conversationCutoff(since: string | undefined, intl: IntlShape): string | null {
  if (!since || !Number.isFinite(Date.parse(since))) return null;
  return intl.formatMessage({ id: 'ownHistory.since' }, {
    date: intl.formatDate(new Date(since), { year: 'numeric', month: 'numeric', day: 'numeric' }),
  });
}
