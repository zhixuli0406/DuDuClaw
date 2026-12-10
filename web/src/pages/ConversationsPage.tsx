import { conversationTitle, conversationCutoff } from '@/lib/conversation-title';
import { formatDateTime, useCompanyTimeZone } from '@/lib/company-time';
import { useSelectableCallableAgents } from '@/stores/callable-agents-store';
import { useSelectableAgents, useVisibleAgents } from '@/lib/data-scope';
import { useEffect, useMemo, useRef, useState } from 'react';
import { useNavigate } from 'react-router';
import { useIntl } from 'react-intl';
import { MessagesSquare, Plus, Search, ChevronLeft, ChevronRight } from 'lucide-react';
import { api, type ChatSessionSummary } from '@/lib/api';
import { toast } from '@/lib/toast';
import { timeAgo } from '@/lib/format';
import { sessionChannel, isConversationSession } from '@/lib/session-channel';
import { hasMinRole } from '@/lib/roles';
import { useUrlNumberState, useUrlState } from '@/lib/use-url-state';
import { useAgentsStore } from '@/stores/agents-store';
import { useAuthStore } from '@/stores/auth-store';
import { useChatStore } from '@/stores/chat-store';
import { useConnectionStore } from '@/stores/connection-store';
import { conversationIdentityKey, threadConversationRows, useConversationsStore } from '@/stores/conversations-store';
import {
  ActorAvatar,
  Badge,
  Button,
  CollectionPageHeader,
  CollectionPageState,
  Input,
  ListGridContainer,
  ListGridHeader,
  ListGridHeaderCell,
  ListGridRow,
  ListGridCell,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
  toCompactAction,
} from '@/components/mds';

/**
 * The full conversation history page (2026-08-04, D17). The sidebar zone shows
 * the five most recent threads and links here for everything else; the chat page
 * no longer carries its own list, so this is the one place that answers "where
 * is that conversation from last week".
 *
 * Listing is `chat.sessions.list`, which is fail-closed server-side: admins may
 * enumerate every AI employee, everyone else must name one. The RPC has no
 * offset parameter, so it hands back one newest-first page (200 max) and the
 * search / employee filter / paging below are client-side over that window —
 * honest about its limit rather than pretending to be infinite.
 */

/** Server cap for one listing call (`CHAT_SESSIONS_LIST_MAX_LIMIT`). */
const FETCH_LIMIT = 200;
/** Rows per page. */
const PAGE_SIZE = 20;

const RESPONSIVE_COLUMNS = '!grid-cols-[minmax(0,2.2fr)_minmax(0,1fr)_minmax(0,0.5fr)_minmax(0,0.9fr)] @2xl:!grid-cols-[minmax(0,2.2fr)_minmax(0,1fr)_minmax(0,0.7fr)_minmax(0,0.5fr)_minmax(0,0.9fr)]';
const COLUMNS = 'minmax(0,2.2fr) minmax(0,1fr) minmax(0,0.7fr) minmax(0,0.5fr) minmax(0,0.9fr)';

type LoadState = 'loading' | 'ready' | 'error';

export function ConversationsPage() {
  useCompanyTimeZone();
  const intl = useIntl();
  const navigate = useNavigate();

  const role = useAuthStore((s) => s.user?.role);
  const subject = useAuthStore(conversationIdentityKey);
  const userStatus = useAuthStore((s) => s.user?.status);
  const selectionGrants = useSelectableCallableAgents();
  const canListAll = hasMinRole(role, 'admin');
  const agents = useVisibleAgents();
  const selectableAgents = useSelectableAgents();
  const fetchAgents = useAgentsStore((s) => s.fetchAgents);
  const connectionState = useConnectionStore((s) => s.state);
  const activeThreadId = useConversationsStore(s => s.activeThreadId);
  const activeSessionId = useChatStore((s) => s.sessionId);
  const selectedAgentId = useChatStore((s) => s.selectedAgentId);
  const resolvedAgentId = useChatStore((s) => s.resolvedAgent?.id);
  const resume = useConversationsStore((s) => s.resume);
  const threads = useConversationsStore(s => s.threads);
  const fetchThreads = useConversationsStore(s => s.fetchThreads);
  const openThread = useConversationsStore(s => s.openThread);
  const startNew = useConversationsStore((s) => s.startNew);

  const [listing, setListing] = useState<{
    key: string; sessions: readonly ChatSessionSummary[]; state: LoadState;
  } | null>(null);
  // P11 (state-as-URL): search / employee scope / page all live in the query
  // string, so a filtered listing is bookmarkable and survives a refresh.
  const [query, setQuery] = useUrlState('q', '');
  const [requestedAgent, setAgentFilter] = useUrlState('agent', 'all');
  const agentFilter = canListAll || agents.some(a => a.name === requestedAgent) ? requestedAgent : 'all';
  useEffect(() => {
    if (requestedAgent !== agentFilter) setAgentFilter(agentFilter);
  }, [requestedAgent, agentFilter, setAgentFilter]);
  // The URL carries the 1-based page the user sees; the slice math stays 0-based.
  const [pageParam, setPageParam] = useUrlNumberState('page', 1, { min: 1 });
  const page = pageParam - 1;
  const setPage = (next: number) => setPageParam(next + 1);
  /** Bumped by the retry button so a failed listing can be re-attempted. */
  const [reloadNonce, setReloadNonce] = useState(0);

  const mainAgentId = useMemo(
    () => agents.find((a) => a.role === 'main')?.name ?? null,
    [agents],
  );
  // The scope a non-admin listing falls back to when no employee is picked.
  const defaultAgentId = (agents.some(a => a.name === selectedAgentId) ? selectedAgentId : null)
    ?? (agents.some(a => a.name === resolvedAgentId) ? resolvedAgentId : null)
    ?? mainAgentId;
  const scopedAgentId = agentFilter !== 'all' ? agentFilter : canListAll ? null : defaultAgentId;
  const listKey = JSON.stringify([subject, connectionState, scopedAgentId, reloadNonce]);
  const currentKey = useRef(listKey);
  currentKey.current = listKey;
  const requestEpoch = useRef(0);
  // Scope changes hide old rows during render, before effects can run.
  const current = listing?.key === listKey ? listing : null;
  const sessions = useMemo(() => [...(current?.sessions ?? []), ...threadConversationRows(threads)
    .filter(thread => !scopedAgentId || thread.agent_id === scopedAgentId)
    .map(thread => ({ ...thread, title: agents.find(a => a.name === thread.agent_id)?.display_name || thread.agent_id }))]
    .sort((a, b) => Date.parse(b.last_active) - Date.parse(a.last_active)), [current, threads, scopedAgentId, agents]);
  const state = current?.state ?? 'loading';

  useEffect(() => {
    if (connectionState === 'authenticated') { fetchAgents(); void fetchThreads(); }
  }, [connectionState, fetchAgents, fetchThreads, subject, reloadNonce]);

  useEffect(() => {
    const ticket = ++requestEpoch.current;
    const key = listKey;
    const isCurrent = () => ticket === requestEpoch.current && key === currentKey.current;
    if (connectionState !== 'authenticated' || (userStatus && userStatus !== 'active')) {
      setListing({ key, sessions: [], state: 'ready' });
      return;
    }
    if (!canListAll && !scopedAgentId) {
      setListing({ key, sessions: [], state: 'ready' });
      return;
    }
    setListing({ key, sessions: [], state: 'loading' });
    api.chatSessions
      .list(scopedAgentId ? { agent_id: scopedAgentId, limit: FETCH_LIMIT } : { limit: FETCH_LIMIT })
      .then((res) => {
        if (!isCurrent()) return;
        setListing({ key, sessions: (res?.sessions ?? []).filter((s) => isConversationSession(s.session_id, s.channel)), state: 'ready' });
      })
      .catch(() => {
        if (isCurrent()) setListing({ key, sessions: [], state: 'error' });
      });
    return () => { ++requestEpoch.current; };
  }, [connectionState, userStatus, canListAll, scopedAgentId, listKey]);

  useEffect(() => {
    const refresh = () => setReloadNonce((n) => n + 1);
    window.addEventListener('focus', refresh);
    return () => window.removeEventListener('focus', refresh);
  }, []);

  const agentLabel = (agentId: string) =>
    agents.find((a) => a.name === agentId)?.display_name ?? agentId;

  const untitled = intl.formatMessage({ id: 'webchat.history.untitled' });

  const filtered = useMemo(() => {
    const needle = query.trim().toLowerCase();
    if (!needle) return sessions;
    return sessions.filter((s) => {
      const channel = sessionChannel(s.session_id, s.channel);
      const haystack = [
        conversationTitle(s, intl),
        agentLabel(s.agent_id),
        s.agent_id,
        channel?.label ?? '',
      ]
        .join(' ')
        .toLowerCase();
      return haystack.includes(needle);
    });
    // `agents` participates through agentLabel; re-run when the roster lands.
  }, [sessions, query, agents, untitled]);

  // A *changed* filter puts you back on the first page — otherwise a narrowed
  // filter can strand the view on an empty page 4. Deliberately keyed on the
  // filters only (not `sessions`): the first listing landing must not stomp a
  // deep-linked `?page=3`, and `safePage` below already clamps a page that the
  // current result count can no longer fill.
  const filterKey = `${query}\u0000${agentFilter}`;
  const lastFilterKey = useRef(filterKey);
  useEffect(() => {
    if (lastFilterKey.current === filterKey) return;
    lastFilterKey.current = filterKey;
    if (pageParam !== 1) setPageParam(1);
  }, [filterKey, pageParam, setPageParam]);

  const pageCount = Math.max(1, Math.ceil(filtered.length / PAGE_SIZE));
  const safePage = Math.min(page, pageCount - 1);
  const visible = filtered.slice(safePage * PAGE_SIZE, safePage * PAGE_SIZE + PAGE_SIZE);

  const open = async (session: ChatSessionSummary) => {
    if (!(await (session.thread_id ? openThread(session.agent_id) : resume(session)))) {
      toast.error(intl.formatMessage({ id: 'webchat.history.loadFailed' }));
      return;
    }
    navigate(session.thread_id ? `/chat?thread=${encodeURIComponent(session.thread_id)}` : '/chat');
  };

  // `'all'` is the untouched state for everyone: an admin sees every employee,
  // a non-admin sees the one the server scopes them to. Either way it is not a
  // narrowing the user chose, so it must not read as "your filter hid things".
  const isFiltered = query.trim() !== '' || agentFilter !== 'all';
  const clearFilters = () => {
    setQuery('');
    setAgentFilter('all');
  };

  const newConversation = (
    <Button
      variant="brand"
      size="sm"
      onClick={() => {
        startNew();
        navigate('/chat');
      }}
    >
      <Plus />
      {intl.formatMessage({ id: 'nav.newChat' })}
    </Button>
  );

  // Escapes the shell's ambient padding so the header and the row grid span the
  // full width, matching every other collection page (AgentsPage / PlansPage).
  return (
    <div className="-mx-4 -mt-4 flex flex-col md:-mx-6 md:-mt-6">
      <CollectionPageHeader
        icon={MessagesSquare}
        title={intl.formatMessage({ id: 'nav.conversations' })}
        count={filtered.length}
        description={intl.formatMessage({ id: 'conversations.description' })}
        action={newConversation}
        actionCompact={toCompactAction(newConversation)}
      />

      {/* Filter bar — free-text search + employee scope. */}
      <div className="flex flex-wrap items-center gap-2 border-b border-surface-border px-5 py-2.5">
        <div className="relative min-w-0 flex-1 sm:max-w-xs">
          <Search className="pointer-events-none absolute left-2.5 top-1/2 size-4 -translate-y-1/2 text-muted-foreground" />
          <Input
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder={intl.formatMessage({ id: 'conversations.search.placeholder' })}
            aria-label={intl.formatMessage({ id: 'conversations.search.placeholder' })}
            className="pl-8"
            autoComplete="off"
            spellCheck={false}
          />
        </div>
        {/* "所有 AI 員工" is only offered to viewers who may actually enumerate
            everyone. For anyone else the listing is scoped server-side to one
            employee, so the trigger names that employee instead of promising a
            breadth the RPC would refuse (2026-08-04 review, FINDING-4). */}
        <Select value={agentFilter} onValueChange={(v) => { if ((v === 'all' && selectionGrants.unrestricted) || selectableAgents.some(a => a.name === v)) setAgentFilter(String(v)); }}>
          <SelectTrigger className="w-48" aria-label={intl.formatMessage({ id: 'conversations.filter.agent' })}>
            <SelectValue>
              {agentFilter !== 'all'
                ? agentLabel(agentFilter)
                : canListAll
                  ? intl.formatMessage({ id: 'conversations.filter.allAgents' })
                  : defaultAgentId
                    ? agentLabel(defaultAgentId)
                    : intl.formatMessage({ id: 'conversations.filter.agent' })}
            </SelectValue>
          </SelectTrigger>
          <SelectContent>
            {canListAll && selectionGrants.unrestricted && (
              <SelectItem value="all">
                {intl.formatMessage({ id: 'conversations.filter.allAgents' })}
              </SelectItem>
            )}
            {selectableAgents.map((a) => (
              <SelectItem key={a.name} value={a.name}>
                {a.display_name || a.name}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </div>

      {state === 'loading' ? (
        <CollectionPageState state="loading" title={intl.formatMessage({ id: 'common.loading' })} />
      ) : state === 'error' ? (
        <CollectionPageState
          state="error"
          icon={MessagesSquare}
          title={intl.formatMessage({ id: 'webchat.history.error' })}
          action={
            <Button variant="outline" size="sm" onClick={() => setReloadNonce((n) => n + 1)}>
              {intl.formatMessage({ id: 'webchat.history.retry' })}
            </Button>
          }
        />
      ) : filtered.length === 0 ? (
        // Two different empty states: "you have no history" wants to know how
        // history gets made; "your filter matched nothing" wants the filter
        // undone. Telling the second one to go start a conversation is wrong
        // advice (2026-08-04 review, FINDING-5).
        isFiltered ? (
          <CollectionPageState
            state="empty"
            icon={MessagesSquare}
            title={intl.formatMessage({ id: 'conversations.empty.filtered' })}
            description={intl.formatMessage({ id: 'conversations.empty.filtered.desc' })}
            action={
              <Button variant="outline" size="sm" onClick={clearFilters}>
                {intl.formatMessage({ id: 'conversations.filter.clear' })}
              </Button>
            }
          />
        ) : (
          <CollectionPageState
            state="empty"
            icon={MessagesSquare}
            title={intl.formatMessage({ id: 'webchat.history.empty' })}
            description={intl.formatMessage({ id: 'conversations.empty.desc' })}
          />
        )
      ) : (
        <>
          <ListGridContainer
            columns={COLUMNS}
            className="min-h-[40vh]"
            header={
              <ListGridHeader className={RESPONSIVE_COLUMNS}>
                <ListGridHeaderCell>
                  {intl.formatMessage({ id: 'conversations.col.title' })}
                </ListGridHeaderCell>
                <ListGridHeaderCell>
                  {intl.formatMessage({ id: 'conversations.col.agent' })}
                </ListGridHeaderCell>
                <ListGridHeaderCell hideBelow>
                  {intl.formatMessage({ id: 'conversations.col.channel' })}
                </ListGridHeaderCell>
                <ListGridHeaderCell className="justify-end">
                  {intl.formatMessage({ id: 'conversations.col.turns' })}
                </ListGridHeaderCell>
                <ListGridHeaderCell className="justify-end">
                  {intl.formatMessage({ id: 'conversations.col.lastActive' })}
                </ListGridHeaderCell>
              </ListGridHeader>
            }
          >
            {visible.map((s) => {
              const channel = sessionChannel(s.session_id, s.channel);
              const title = conversationTitle(s, intl);
              const owner = agentLabel(s.agent_id);
              return (
                <ListGridRow
                  className={RESPONSIVE_COLUMNS}
                  key={s.session_id}
                  selected={s.thread_id ? s.thread_id === activeThreadId : s.session_id === activeSessionId}
                  onClick={() => void open(s)}
                >
                  <ListGridCell>
                    <button
                      type="button"
                      className="min-w-0 truncate text-left text-sm text-foreground hover:underline focus-visible:outline-none focus-visible:ring-3 focus-visible:ring-ring/50"
                      title={title}
                    >
                      {title}
                      {s.own_channel && conversationCutoff(s.history_from, intl) && <span className="block truncate text-xs text-muted-foreground" title={conversationCutoff(s.history_from, intl)!}>{conversationCutoff(s.history_from, intl)}</span>}
                    </button>
                  </ListGridCell>
                  <ListGridCell className="gap-2">
                    <ActorAvatar actorType="agent" size="xs" name={owner} />
                    <span className="truncate text-sm text-muted-foreground" title={owner}>
                      {owner}
                    </span>
                  </ListGridCell>
                  <ListGridCell hideBelow>
                    {s.thread_id ? <Badge variant="secondary">{intl.formatMessage({ id: 'memberThread.crossChannel' })}</Badge> : channel && <Badge variant="secondary">{channel.label}</Badge>}
                  </ListGridCell>
                  <ListGridCell className="justify-end">
                    <span className="font-mono text-xs tabular-nums text-muted-foreground">
                      {s.thread_id ? '—' : s.turns}
                    </span>
                  </ListGridCell>
                  <ListGridCell className="justify-end">
                    <span
                      className="truncate text-xs text-muted-foreground"
                      title={formatDateTime(s.last_active, { year: 'numeric', month: 'numeric', day: 'numeric', hour: 'numeric', minute: 'numeric', second: 'numeric' })}
                    >
                      {timeAgo(s.last_active)}
                    </span>
                  </ListGridCell>
                </ListGridRow>
              );
            })}
          </ListGridContainer>

          {pageCount > 1 && (
            <div className="flex items-center justify-end gap-2 border-t border-surface-border px-5 py-2.5">
              <span className="font-mono text-xs tabular-nums text-muted-foreground">
                {intl.formatMessage(
                  { id: 'conversations.page' },
                  { page: safePage + 1, total: pageCount },
                )}
              </span>
              <Button
                variant="outline"
                size="icon-sm"
                disabled={safePage === 0}
                onClick={() => setPage(Math.max(0, safePage - 1))}
                aria-label={intl.formatMessage({ id: 'conversations.page.prev' })}
              >
                <ChevronLeft />
              </Button>
              <Button
                variant="outline"
                size="icon-sm"
                disabled={safePage >= pageCount - 1}
                onClick={() => setPage(Math.min(pageCount - 1, safePage + 1))}
                aria-label={intl.formatMessage({ id: 'conversations.page.next' })}
              >
                <ChevronRight />
              </Button>
            </div>
          )}
        </>
      )}
    </div>
  );
}
