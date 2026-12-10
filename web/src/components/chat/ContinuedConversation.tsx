import { useId, useState } from 'react';
import { useIntl } from 'react-intl';
import { Button } from '@/components/mds';
import { channelLabel } from '@/lib/session-channel';
import { conversationIdentityKey, useConversationsStore } from '@/stores/conversations-store';
import { useAgentsStore } from '@/stores/agents-store';
import { useChatStore } from '@/stores/chat-store';

/** Copied context is inert text, never a source of action cards or chat authority. */
export function ContinuedConversation({ content }: { content: string }) {
  const intl = useIntl();
  const regionId = useId();
  const [open, setOpen] = useState(false);
  const [loading, setLoading] = useState(false);
  const source = useConversationsStore(s => s.continuedFrom);
  const sessionId = useChatStore(s => s.sessionId);
  const envelope = /^<continued_context channel="([A-Za-z0-9_-]+)" from="[^"<>]*" to="[^"<>]*"(?: kind="summary")?>\n/.exec(content);
  const channel = source?.channel ?? envelope?.[1];
  const body = envelope ? content.slice(envelope[0].length).replace(/\n<\/continued_context>$/, '')
    .replace(/&(lt|gt|amp|quot|apos);/g, (_, entity: string) => ({ lt: '<', gt: '>', amp: '&', quot: '"', apos: "'" } as Record<string, string>)[entity]!) : content;
  const title = intl.formatMessage({ id: channel ? 'ownHistory.continuedTitle' : 'ownHistory.continuedGeneric' },
    channel ? { channel: channelLabel(channel) } : undefined);
  const viewSource = async () => {
    if (!source || loading) return;
    setLoading(true);
    const identity = conversationIdentityKey();
    const agentId = useChatStore.getState().selectedAgentId ?? useChatStore.getState().resolvedAgent?.id
      ?? useAgentsStore.getState().agents.find(agent => agent.role === 'main')?.name;
    if (!agentId) { setLoading(false); return; }
    const opened = await useConversationsStore.getState().resume({ session_id: source.session_id,
      agent_id: agentId, title: '', channel: source.channel, read_only: true, own_channel: true,
      last_active: '', tokens: 0, turns: 0 });
    if (!opened && identity === conversationIdentityKey() && sessionId === useChatStore.getState().sessionId
      && useConversationsStore.getState().viewError) {
      // Keep the copied Web conversation usable when the original lost access.
      useConversationsStore.setState({ viewOnly: false, viewError: false, viewIssue: null, continuedFrom: null });
    }
    setLoading(false);
  };
  return <div className="rounded-xl border border-surface-border bg-surface p-4 text-sm">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <Button variant="ghost" size="sm" aria-expanded={open} aria-controls={regionId} onClick={() => setOpen(!open)}>{title}</Button>
      {source ? <Button variant="link" size="sm" disabled={loading} aria-busy={loading} onClick={() => void viewSource()}>{intl.formatMessage({ id: 'ownHistory.viewSource' })}</Button>
        : <span className="text-xs text-muted-foreground">{intl.formatMessage({ id: 'ownHistory.sourceUnavailable' })}</span>}
    </div>
    <div id={regionId} role="region" aria-label={intl.formatMessage({ id: 'ownHistory.context' })} hidden={!open}
      className="mt-3 max-h-80 overflow-y-auto whitespace-pre-wrap break-words focus-visible:outline-none focus-visible:ring-3 focus-visible:ring-ring/50" tabIndex={open ? 0 : -1}>
      {body.replaceAll('〔使用者〕', `${intl.formatMessage({ id: 'ownHistory.you' })}: `).replaceAll('〔AI〕', 'AI: ')}
    </div>
  </div>;
}
