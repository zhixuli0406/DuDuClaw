import { useEffect, useRef, useState, type ReactNode } from 'react';
import { useIntl } from 'react-intl';
import { Badge, Button } from '@/components/mds';
import { conversationCutoff } from '@/lib/conversation-title';
import { channelLabel } from '@/lib/session-channel';
import { noticeLabelId } from '@/lib/session-notice';
import { historyToMessages, type ChatMessage } from '@/stores/chat-store';
import { useConversationsStore } from '@/stores/conversations-store';
import { useAgentsStore } from '@/stores/agents-store';
import { MarkdownContent } from './MarkdownContent';

/** External rows never enter the interactive chat store or its action cards. */
export function ThreadView({ messages, renderWeb }: {
  messages: readonly ChatMessage[];
  renderWeb: (messages: ChatMessage[]) => ReactNode;
}) {
  const intl = useIntl();
  const history = useConversationsStore(s => s.threadHistory);
  const loadThread = useConversationsStore(s => s.loadThread);
  const bindingsChanged = useConversationsStore(s => s.threadBindingsChanged);
  const loadingMore = useConversationsStore(s => s.threadLoadingMore);
  const agent = useAgentsStore(s => s.agents.find(a => a.name === history?.agent_id));
  const [announcement, setAnnouncement] = useState('');
  const previous = useRef<{ id: string; ids: Set<number>; latest: number } | null>(null);
  useEffect(() => {
    if (!history) return;
    const old = previous.current;
    const added = old?.id === history.thread_id ? history.messages.filter(row => row.read_only && !old.ids.has(row.id) && Date.parse(row.timestamp) >= old.latest) : [];
    setAnnouncement(added.length ? intl.formatMessage({ id: 'memberThread.newMessages' }, { count: added.length, channel: [...new Set(added.map(row => channelLabel(row.surface)))].join(', ') }) : '');
    previous.current = { id: history.thread_id, ids: new Set(history.messages.map(row => row.id)), latest: Math.max(0, ...history.messages.map(row => Date.parse(row.timestamp))) };
  }, [history, intl]);
  if (!history) return null;
  const msg = (key: string) => intl.formatMessage({ id: `memberThread.${key}` });
  const name = agent?.display_name || history.agent_id;
  const persistedWeb = history.messages.filter(row => !row.read_only && row.surface === 'webchat');
  const localById = new Map(messages.filter(row => row.historyId !== undefined).map(row => [row.historyId, row]));
  const web = historyToMessages(persistedWeb).map(row => localById.get(row.historyId) ?? { ...row, id: `thread:${row.historyId}` });
  // Include the active turn and later local rows while the dashboard RPC catches up.
  const lastWeb = Math.max(0, ...persistedWeb.map(row => Date.parse(row.timestamp)));
  const webIds = new Set(persistedWeb.map(row => row.id));
  const local = messages.filter(row => !webIds.has(row.historyId!) && row.timestamp >= lastWeb
    && !persistedWeb.some(saved => Date.parse(saved.timestamp) === row.timestamp && saved.role === row.role && saved.content === row.content));
  const rows = [
    ...web.concat(local).map(row => ({ key: `web:${row.id}`, at: row.timestamp, web: row, foreign: null })),
    ...history.messages.filter(row => row.read_only || row.surface !== 'webchat').map(row => ({ key: `channel:${row.id}`, at: Date.parse(row.timestamp), web: null, foreign: row })),
  ].sort((a, b) => a.at - b.at);
  const rendered: ReactNode[] = [];
  let batch: ChatMessage[] = [];
  const flush = () => { if (batch.length) { const current = batch; rendered.push(<div key={`web:${current[0].id}`} className="space-y-3">{renderWeb(current)}</div>); batch = []; } };
  for (const row of rows) {
    if (row.web) { batch.push(row.web); continue; }
    flush();
    const foreign = row.foreign!;
    const source = intl.formatMessage({ id: 'memberThread.source' }, { channel: channelLabel(foreign.surface) });
    const notice = noticeLabelId(foreign.notice_kind);
    rendered.push(<article key={row.key} className="space-y-2 rounded-xl border border-surface-border bg-surface p-4">
      <div className="flex flex-wrap items-center gap-2 text-xs text-muted-foreground"><Badge variant="secondary">{source}</Badge><span>{msg('readOnly')}</span><time>{Number.isFinite(row.at) ? intl.formatDate(row.at, { dateStyle: 'medium', timeStyle: 'short' }) : ''}</time></div>
      <p className="text-xs font-medium">{foreign.role === 'assistant' ? name : intl.formatMessage({ id: 'ownHistory.you' })}</p>
      {notice && <p className="text-xs text-muted-foreground">{intl.formatMessage({ id: notice })}</p>}
      {foreign.role === 'assistant' ? <MarkdownContent text={foreign.content} /> : <p className="whitespace-pre-wrap break-words text-sm">{foreign.content}</p>}
    </article>);
  }
  flush();
  return <section className="space-y-4">
    <header className="space-y-3">
      <h1 className="flex flex-wrap items-center gap-2 text-base font-medium">{intl.formatMessage({ id: 'memberThread.title' }, { name })}<Badge variant="secondary">{msg('crossChannel')}</Badge></h1>
      <details open className="rounded-xl bg-muted/40 p-3 text-sm">
        <summary className="cursor-pointer font-medium">{msg('about')}</summary>
        <p className="mt-2">{msg('description')}</p>
        <ul className="mt-2 space-y-1 text-xs text-muted-foreground">{history.surfaces.filter(surface => surface.channel !== 'webchat').map(surface => <li key={surface.channel}>{channelLabel(surface.channel)}：{conversationCutoff(surface.history_from, intl)}</li>)}</ul>
      </details>
    </header>
    {bindingsChanged && <p role="status" className="text-sm text-muted-foreground">{msg('bindingsChanged')}</p>}
    {history.next_before && <Button variant="outline" size="sm" disabled={loadingMore} aria-busy={loadingMore} onClick={() => void loadThread(history.thread_id, true)}>{msg('older')}</Button>}
    <div role="log" aria-label={msg('timeline')} aria-live="off" className="space-y-3">{rows.length ? rendered : <p className="py-8 text-sm text-muted-foreground">{intl.formatMessage({ id: 'memberThread.empty' }, { name })}</p>}</div>
    <p role="status" className="sr-only">{announcement}</p>
  </section>;
}

export function ThreadViewState({ threadId }: { threadId: string }) {
  const intl = useIntl();
  const status = useConversationsStore(s => s.threadStatus);
  const issue = useConversationsStore(s => s.threadIssue);
  const loadThread = useConversationsStore(s => s.loadThread);
  return <section className="mx-auto max-w-3xl space-y-3 p-6">
    {status !== 'error' ? <p role="status">{intl.formatMessage({ id: 'common.loading' })}</p> : <>
      <p role="alert">{intl.formatMessage({ id: issue === 'disabled' ? 'memberThread.disabled' : 'memberThread.error' })}</p>
      <Button variant="outline" onClick={() => void loadThread(threadId)}>{intl.formatMessage({ id: 'webchat.history.retry' })}</Button>
      <a href="/chat" className="ml-3 text-sm underline">{intl.formatMessage({ id: 'memberThread.back' })}</a>
    </>}
  </section>;
}
