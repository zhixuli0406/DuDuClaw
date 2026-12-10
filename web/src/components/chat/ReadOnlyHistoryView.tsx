import { useEffect, useState } from 'react';
import { useNavigate } from 'react-router';
import { ContinueConversationDialog } from './ContinueConversationDialog';
import { conversationCutoff } from '@/lib/conversation-title';
import { useIntl } from 'react-intl';
import { AlertTriangle, Eye, Loader2, Plus, RefreshCw, ShieldCheck } from 'lucide-react';
import { Button } from '@/components/mds';
import { useConversationsStore } from '@/stores/conversations-store';
import { useAgentsStore } from '@/stores/agents-store';
import { noticeLabelId, noticeNameParts } from '@/lib/session-notice';
import { channelLabel } from '@/lib/session-channel';
import { MarkdownContent } from './MarkdownContent';
import { HistoryPart } from './HistoryPart';

/** A separate view keeps external transcripts out of the chat/composer,
 * voice, citation, action-card and resumable-session state. */
export function ReadOnlyHistoryView() {
  const intl = useIntl();
  const navigate = useNavigate();
  const [dialogOpen, setDialogOpen] = useState(false);
  const [opening, setOpening] = useState(false);
  const [openError, setOpenError] = useState(false);
  const threadsAvailable = useConversationsStore(s => s.threadsAvailable);
  const fetchThreads = useConversationsStore(s => s.fetchThreads);
  const openThread = useConversationsStore(s => s.openThread);
  useEffect(() => { void fetchThreads(); }, [fetchThreads]);
  const { viewLoading: loading, viewError: error, readOnlyView: data, refreshView, startNew, continuing, continueError, viewIssue } = useConversationsStore();
  const staff = useAgentsStore(s=>s.agents.find(a=>a.name===data?.agent_id));
  const masked = data?.privacy_mode !== 'own_channel' && data?.privacy_mode !== 'full_channel';
  const msg = (key: string) => intl.formatMessage({ id: `boundHistory.${key}` });
  return <section className="mx-auto flex h-full w-full max-w-4xl flex-col gap-5 overflow-y-auto p-6">
    <header className="flex flex-wrap items-center justify-between gap-3">
      <h1 className="flex items-center gap-2 text-base font-semibold"><Eye className="size-4" />{data ? (masked ? msg('title') : intl.formatMessage({ id: 'ownHistory.channelTitle' }, { channel: channelLabel(data.channel ?? '') })) : intl.formatMessage({ id: 'webchat.history.title' })}</h1>
      <div className="flex flex-wrap gap-2">
        {data?.own_channel === true && threadsAvailable && !masked && <Button size="sm" disabled={opening || continuing || loading} aria-busy={opening} onClick={async () => {
          setOpening(true); setOpenError(false);
          if (await openThread(data.agent_id)) navigate(`/chat?thread=${encodeURIComponent(useConversationsStore.getState().activeThreadId!)}`);
          else { setOpenError(true); setOpening(false); }
        }}>{intl.formatMessage({ id: opening ? 'memberThread.opening' : 'memberThread.open' })}</Button>}
        {data?.continue_available === true && !masked && <Button variant="outline" size="sm" disabled={continuing || loading || opening} aria-busy={continuing} onClick={() => setDialogOpen(true)}>{intl.formatMessage({ id: continuing ? 'ownHistory.continuing' : 'continueDialog.title' })}</Button>}
        <Button variant="outline" size="sm" onClick={() => void refreshView()} disabled={loading || continuing}><RefreshCw className="size-3.5" />{msg('refresh')}</Button><Button size="sm" onClick={startNew}><Plus className="size-3.5" />{msg('new')}</Button></div>
    </header>
    {(continueError || openError) && <p role="alert" className="text-sm text-destructive">{intl.formatMessage({ id: 'ownHistory.continueError' })}</p>}
    {dialogOpen && <ContinueConversationDialog open={dialogOpen} onOpenChange={setDialogOpen} />}
    {loading ? <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground"><Loader2 className="size-4 animate-spin" />{msg('loading')}</p>
      : error ? <p role="alert" className="rounded-xl border border-destructive/30 bg-destructive/5 p-4 text-sm">{viewIssue ? intl.formatMessage({ id: viewIssue === 'missing' ? 'ownHistory.missing' : 'ownHistory.changed' }) : msg('error')}</p>
      : data && <>
        <p className="text-sm text-muted-foreground">{staff?.display_name || data.agent_id} · {channelLabel(data.channel ?? '')}</p>
        <p className="rounded-xl bg-muted/40 p-4 text-sm text-muted-foreground">{masked ? msg('description') : intl.formatMessage({ id: 'ownHistory.description' }, { channel: channelLabel(data.channel ?? '') })}</p>
        {!masked && conversationCutoff(data.history_from, intl) && <p className="text-xs text-muted-foreground">{conversationCutoff(data.history_from, intl)}</p>}
        {data.messages.length === 0 && <p className="text-sm text-muted-foreground">{intl.formatMessage({ id: 'ownHistory.empty' })}</p>}
        {masked && data.ner === false && <p className="flex gap-2 rounded-xl border border-amber-500/25 bg-amber-500/5 p-4 text-sm"><ShieldCheck className="mt-0.5 size-4 shrink-0" />{msg('regexOnly')}</p>}
        <ol className="flex flex-col gap-4">{data.messages.map((row, index) => { const message = masked ? row : { ...row, parts: [{ t: 'text' as const, v: row.content }] }; return <li key={index} className={message.notice_kind === 'turn_failure' ? 'rounded-xl border border-destructive/20 bg-destructive/10 p-4 text-destructive' : 'rounded-xl border border-border/60 p-4'}>
          {message.notice_kind === 'turn_failure' ? <><div className="mb-2 flex flex-wrap justify-between gap-2 text-xs text-muted-foreground"><span>{msg('systemNotice')}</span></div><div className="flex items-start gap-1.5 whitespace-pre-wrap break-words text-sm"><AlertTriangle className="mt-0.5 size-3.5 shrink-0" aria-hidden="true" /><span>{message.parts?.map((part, n) => <HistoryPart key={n} part={part} showAttachmentNames={false} />)}</span></div></> : <>
          <div className="mb-2 flex flex-wrap justify-between gap-2 text-xs text-muted-foreground"><span>{(message.role==='assistant' && staff?.display_name) || message.sender_label || intl.formatMessage({ id: message.role === 'assistant' ? 'boundHistory.staff' : masked ? 'boundHistory.customer' : 'ownHistory.you' })}</span><time>{Number.isFinite(Date.parse(message.timestamp)) ? intl.formatDate(new Date(message.timestamp), { dateStyle: 'medium', timeStyle: 'short' }) : ''}</time></div>
          {noticeLabelId(message.notice_kind) && <div className="mb-1 text-xs font-medium text-muted-foreground">{intl.formatMessage({ id: noticeLabelId(message.notice_kind)! })}{noticeNameParts(message.notice_kind, message.parts ?? []).length > 0 && <>：{noticeNameParts(message.notice_kind, message.parts ?? []).map((part, n) => <HistoryPart key={n} part={part} showAttachmentNames={false} />)}</>}</div>}
          {message.role === 'assistant' ? (
            <div className="min-w-0 text-sm leading-relaxed">{message.parts?.map((part, n) => part.t === 'text'
              ? <MarkdownContent key={n} text={part.v} />
              : <HistoryPart key={n} part={part} showAttachmentNames={false} />)}</div>
          ) : <p className="whitespace-pre-wrap break-words text-sm leading-relaxed">{message.parts?.map((part, n) => <HistoryPart key={n} part={part} showAttachmentNames={false} />)}</p>}
        </>}</li>; })}</ol>
      </>}
  </section>;
}
