import { ThreadView, ThreadViewState } from '@/components/chat/ThreadView';
import { ContinuedConversation } from '@/components/chat/ContinuedConversation';
import { canSelectAgent, useSelectableCallableAgents } from '@/stores/callable-agents-store';
import { useVisibleAgents } from '@/lib/data-scope';
import { useCallableAgents } from '@/stores/callable-agents-store';
import { RecentSkillChips } from '@/components/skills/RecentSkillChips';
import { ChatWaitingNotice } from '@/components/chat/ChatWaitingNotice';
import { ReadOnlyHistoryView } from '@/components/chat/ReadOnlyHistoryView';
import { DataExportButton } from '@/components/DataExportButton';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { useLocation, useNavigate, useSearchParams } from 'react-router';
import { useChatStore, chatAccessMessageKey, type PendingAttachment } from '@/stores/chat-store';
import { takeChatAttachments } from '@/lib/chat-handoff';
import { useAuthStore } from '@/stores/auth-store';
import { useAgentsStore } from '@/stores/agents-store';
import { conversationIdentityKey, useConversationsStore } from '@/stores/conversations-store';
import { cn } from '@/lib/utils';
import { isImeComposing } from '@/lib/keyboard';
import { useUrlStateNullable } from '@/lib/use-url-state';
import { Plus, Paperclip, Eye, EyeOff, MessagesSquare, AlertTriangle } from 'lucide-react';
import { toast } from '@/lib/toast';
import {
  Button,
  SubmitButton,
} from '@/components/mds';
import {
  AttachmentChip,
  MessageBubble,
  MentionPopup,
  MENTION_LISTBOX_ID,
  mentionOptionId,
  EmployeeRow,
  ThinkingStatus,
  type EmployeeRowAgent,
  useChatFace,
  MicButton,
  VoicePlayToggle,
  TalkModeButton,
  TalkModeStatusPill,
  useTalkMode,
  ttsSynthesizeUrl,
  VoiceNotConfiguredError,
} from '@/components/chat';
import { TimelineMessages } from '@/components/chat/TimelineMessages';
import { CharacterAvatar } from '@/components/character';
import { AgentGlyph } from '@/lib/agent-glyph';
import { ProductLogo } from '@/components/brand';
import { ProductMascot as DuDu } from '@/components/brand/ProductLogo';
import { isImageMime, readAttachment } from '@/lib/attachments';
import {
  applyMention,
  assignableAgents,
  filterMentionCandidates,
  isAssignCommand,
  findActiveMention,
  mentionText,
  orderMentionCandidates,
  type MentionAgent,
} from '@/lib/mention';
import { PRODUCT_NAME, useEffectiveName } from '@/lib/product-identity';
import { ManagerReadNotice } from '@/components/chat/ManagerReadNotice';

export function WebChatPage() {
  const viewOnly = useConversationsStore(s => s.viewOnly);
  const [params] = useSearchParams();
  const threadId = params.get('thread');
  const activeThreadId = useConversationsStore(s => s.activeThreadId);
  const threadStatus = useConversationsStore(s => s.threadStatus);
  const loadThread = useConversationsStore(s => s.loadThread);
  const identity = useAuthStore(conversationIdentityKey);
  useEffect(() => {
    if (threadId && (useConversationsStore.getState().activeThreadId !== threadId || useConversationsStore.getState().threadStatus === 'idle')) void loadThread(threadId);
  }, [threadId, identity, loadThread]);
  useEffect(() => {
    const refresh = () => {
      void useConversationsStore.getState().fetch();
      const active = useConversationsStore.getState().activeThreadId;
      if (active) void useConversationsStore.getState().loadThread(active);
      if (useConversationsStore.getState().viewOnly) void useConversationsStore.getState().refreshView();
    };
    window.addEventListener('focus', refresh);
    return () => window.removeEventListener('focus', refresh);
  }, []);
  const viewingThread = threadId ?? activeThreadId;
  if (viewingThread && ((threadId && threadId !== activeThreadId) || threadStatus !== 'ready')) return <ThreadViewState threadId={viewingThread} />;
  return viewOnly ? <ReadOnlyHistoryView /> : <InteractiveWebChatPage />;
}

function InteractiveWebChatPage() {
  const activeThreadId = useConversationsStore(s => s.activeThreadId);
  const intl = useIntl();
  const user = useAuthStore(s => s.user);
  const chatSessionId = useChatStore((s) => s.sessionId);
  const { agents: callable, refresh: loadCallable, unrestricted } = useCallableAgents(chatSessionId);
  const assignedOnly = !unrestricted;
  const {
    messages,
    timeline,
    thinking,
    isStreaming,
    activeMessageId,
    lastCompletedReplyId,
    cancel,
    phase,
    viseme,
    agentName,
    agentIcon,
    selectedAgentId,
    resumedExplicitly,
    resolvedAgent,
    assignmentError,
    supportsVision,
    model,
    connectionState,
    reconnectExhausted,
    connectionLimitReason,
    reconnect,
    isRecording,
    ttsEnabled,
    setTtsEnabled,
    sessionsRevision,
    connect,
    send,
    selectAgent,
  } = useChatStore();

  const agents = useVisibleAgents(true, chatSessionId);
  const staffGrants = useSelectableCallableAgents(chatSessionId);
  const agentsLoaded = useAgentsStore((s) => s.loaded);
  const fetchAgents = useAgentsStore((s) => s.fetchAgents);

  const [searchParams] = useSearchParams();
  // P11 (state-as-URL): who you are talking to is page state, so it round-trips
  // through `?agent=<id>` instead of being read once at mount and then lost on
  // the next refresh.
  const [, setAgentParam] = useUrlStateNullable('agent');
  const navigate = useNavigate();
  const [input, setInput] = useState('');
  const [prefilledDraft, setPrefilledDraft] = useState<string | null>(null);
  const chosenMentions = useRef(new Map<string, string>());
  // `@` autocomplete: caret position, highlighted row, and whether Escape
  // closed the popup for the mention being typed.
  const [caret, setCaret] = useState(0);
  const [mentionIndex, setMentionIndex] = useState(0);
  const [mentionDismissed, setMentionDismissed] = useState(false);
  const [attachments, setAttachments] = useState<PendingAttachment[]>([]);
  const [pttCapturing, setPttCapturing] = useState(false);
  const messagesEndRef = useRef<HTMLDivElement>(null);
  const followReplyRef = useRef(true);
  const focusedTaskLocation = useRef<string | null>(null);
  const inputRef = useRef<HTMLTextAreaElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);

  const hasImageAttachment = attachments.some((a) => isImageMime(a.mime));
  const showVisionWarning = hasImageAttachment && !supportsVision;

  // Connect on mount; preselect the conversation partner from `?agent=<id>`.
  useEffect(() => {
    if (connectionState === 'disconnected') connect();
    if (!agentsLoaded) fetchAgents();
    // Keep the session alive across unmounts — no disconnect here.
  }, []); // eslint-disable-line react-hooks/exhaustive-deps

  // Direct entry to a fresh chat uses the account preference. Non-admin
  // enterprise users get their primary from the server's assignment resolver.
  useEffect(() => {
    if (assignedOnly) return;
    const preselect = searchParams.get('agent');
    if (preselect) selectAgent(preselect);
  }, [assignedOnly, searchParams, selectAgent]);

  const primaryApplied = useRef(false);
  useEffect(() => {
    if (assignedOnly || !agentsLoaded || !user || primaryApplied.current) return;
    primaryApplied.current = true;
    if (resumedExplicitly || messages.length || selectedAgentId || searchParams.get('agent')) return;
    const primary = agents.find(agent => agent.name === (user?.avatar_agent_id ?? user?.primary_agent_id));
    if (primary && primary.role !== 'main') {
      selectAgent(primary.name);
      setAgentParam(primary.name);
    }
  }, [assignedOnly, agentsLoaded, agents, user?.avatar_agent_id, user?.primary_agent_id, resumedExplicitly, messages.length, selectedAgentId, searchParams, selectAgent, setAgentParam, user]);

  // 問一問 handoff (UX plan I-1b): the 交辦任務 page passes its draft through
  // router state rather than the URL (a goal paragraph does not belong in a
  // query string), and its files as a one-time key into `chat-handoff` (they
  // are too large for history state). Seeded into the composer as text and
  // pending attachments, never auto-sent — the user still reads it and
  // presses send — and consumed once so a back-navigation or a refresh cannot
  // resurrect an already-sent draft.
  const location = useLocation();
  useEffect(() => {
    const state = location.state as { draft?: unknown; attachmentsKey?: unknown } | null;
    const draft = typeof state?.draft === 'string' && state.draft.trim().length > 0 ? state.draft : null;
    const handed = takeChatAttachments(state?.attachmentsKey);
    if (!draft && handed.length === 0) return;
    if (draft) setPrefilledDraft(draft);
    if (handed.length > 0) setAttachments((prev) => [...prev, ...handed]);
    navigate(location.pathname + location.search, { replace: true, state: null });
    inputRef.current?.focus();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [location.key]);

  // Handoff text waits for this surface's fresh grants, just like a picker.
  useEffect(() => {
    if (prefilledDraft === null || staffGrants.loading) return;
    let draft = prefilledDraft;
    const known = [...(callable ?? []), ...useAgentsStore.getState().agents, ...(staffGrants.agents ?? [])];
    const mentions = known.flatMap(a => ['call_text' in a ? a.call_text : undefined, `@${a.display_name}`, `@${a.name}`]
      .filter((call): call is string => !!call).map(call => ({ name: a.name, call })));
    mentions.sort((a, b) => b.call.length - a.call.length);
    const accepted = new Map<string, string>();
    const alternatives = [...new Set(mentions.map(m => m.call))]
      .map(call => call.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'));
    const pattern = new RegExp(`(^|[\\s(])(${[...alternatives.map(call => `${call}(?=\\s|$)`), '[@＠]\\S+'].join('|')})`, 'g');
    draft = draft.replace(pattern, (_whole, prefix: string, call: string) => {
      const match = mentions.find(m => m.call === call && canSelectAgent(m.name, chatSessionId));
      if (!match) return prefix;
      accepted.set(match.name, call);
      return prefix + call;
    });
    setInput(prev => {
      if (prev) return prev;
      for (const [name, call] of accepted) chosenMentions.current.set(name, call);
      return draft;
    });
    setPrefilledDraft(null);
  }, [prefilledDraft, staffGrants.loading, staffGrants.agents, callable, chatSessionId]);

  // Auto-scroll to bottom on new content.
  useEffect(() => {
    const focusTaskId = (location.state as { focusTaskId?: unknown } | null)?.focusTaskId;
    if (typeof focusTaskId === 'string' && focusedTaskLocation.current !== location.key) {
      const cards = Array.from(document.querySelectorAll<HTMLElement>('[data-task-id]'));
      const card = cards.filter(el => el.dataset.taskId === focusTaskId).at(-1);
      if (card) {
        focusedTaskLocation.current = location.key;
        card.scrollIntoView({ block: 'center' });
        return;
      }
    }
    if (!followReplyRef.current) return;
    messagesEndRef.current?.scrollIntoView({ behavior: window.matchMedia?.('(prefers-reduced-motion: reduce)').matches ? 'instant' : 'smooth' });
  }, [messages, isStreaming, timeline.items, location.state, location.key]);

  // Auto-grow the composer textarea up to a cap.
  useEffect(() => {
    const el = inputRef.current;
    if (!el) return;
    el.style.height = 'auto';
    el.style.height = `${Math.min(el.scrollHeight, 160)}px`;
  }, [input]);



  // The chosen partner (an AI staff member) or DuDu (the office assistant).
  const partner = useMemo(() => {
    if (!selectedAgentId) return null;
    return (
      agents.find((a) => a.name === selectedAgentId)
      ?? null
    );
  }, [agents, callable, selectedAgentId]);
  const mainAgentId = useMemo(
    () => agents.find((a) => a.role === 'main')?.name ?? callable?.find((a) => a.role === 'main')?.name ?? null,
    [agents, callable],
  );
  const historyAgentId = assignedOnly ? resolvedAgent?.id ?? null : selectedAgentId ?? mainAgentId;
  const assignmentBlocked = assignedOnly && (!resolvedAgent || assignmentError !== null);
  const assignmentMessageKey = assignmentError
    ? chatAccessMessageKey(assignmentError.code, assignmentError.reason) ?? 'webchat.assignment.none'
    : resolvedAgent === undefined ? 'webchat.assignment.loading' : 'webchat.assignment.none';
  const assignmentMessage = intl.formatMessage({ id: assignmentMessageKey });

  useEffect(() => {
    if (!assignedOnly || callable === null) return;
    if (callable !== null && selectedAgentId && !agents.some(a => a.name === selectedAgentId)) selectAgent(null);
    const requested = searchParams.get('agent');
    if (requested && (requested !== resolvedAgent?.id || !agents.some(a => a.name === requested))) {
      setAgentParam(null);
    }
  }, [assignedOnly, searchParams, resolvedAgent?.id, agents, callable, selectedAgentId, selectAgent, setAgentParam]);

  // The main agent is already represented by the leading DuDu chip (which routes
  // to it), so it gets no duplicate employee chip in the row. Only staff the
  // server accepts as an explicit partner get a chip (own and team staff).
  const staffAgents = useMemo<readonly EmployeeRowAgent[]>(() => {
    if (staffGrants.agents) {
      return staffGrants.agents
        .filter((a) => a.selectable && a.role !== 'main')
        .map((a) => ({
          name: a.name,
          display_name: a.display_name,
          status: (a.status ?? 'active') as EmployeeRowAgent['status'],
          manager_may_read: a.manager_may_read === true,
        }));
    }
    return [];
  }, [staffGrants.agents]);

  /**
   * Every user-driven partner switch goes through here so the store and the URL
   * never disagree (P11). Selecting DuDu drops the param rather than writing an
   * empty one.
   */
  const handleSelectAgent = useCallback(
    (id: string | null) => {
      if (id && !canSelectAgent(id, chatSessionId)) return;
      selectAgent(id);
      setAgentParam(id);
      if (activeThreadId) navigate(id ? `/chat?agent=${encodeURIComponent(id)}` : '/chat');
    },
    [selectAgent, setAgentParam, chatSessionId, activeThreadId, navigate],
  );

  // A restored/preselected selection (e.g. `?agent=<main>`) may point at the main
  // agent, whose chip no longer exists — normalize it back to DuDu so the
  // highlighted entry is always present (and the URL follows).
  useEffect(() => {
    if (!assignedOnly && mainAgentId && selectedAgentId === mainAgentId) handleSelectAgent(null);
  }, [assignedOnly, mainAgentId, selectedAgentId, handleSelectAgent]);

  // ── Conversation history ────────────────────────────────────────────────────
  //
  // The list itself moved out on 2026-08-04 (D17) — it duplicated the sidebar
  // 對話紀錄 zone, and everything older now lives on `/conversations`. What
  // stays here is the refresh: a completed turn must make the just-created
  // conversation appear in those two places without a manual reload.
  const loadSessions = useConversationsStore((s) => s.fetch);
  const startNewConversation = useConversationsStore((s) => s.startNew);

  useEffect(() => {
    if (connectionState === 'connected') void loadSessions();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [historyAgentId, connectionState]);

  // Refresh the list whenever a reply lands (`sessionsRevision` bumps once per
  // completed turn) so a just-created conversation appears — and stays
  // resumable — without a manual reload.
  useEffect(() => {
    if (sessionsRevision > 0 && connectionState === 'connected') void loadSessions();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessionsRevision]);

  const productName = useEffectiveName();
  const partnerName = assignedOnly && resumedExplicitly
    ? partner?.display_name ?? intl.formatMessage({ id: 'webchat.assignment.title' })
    : assignedOnly
    ? resolvedAgent?.name ?? intl.formatMessage({ id: 'webchat.assignment.title' })
    : partner?.display_name ?? (agentName === PRODUCT_NAME ? productName : agentName);

  const avatarAgentId = assignedOnly && !resumedExplicitly ? resolvedAgent?.id ?? null : partner?.name ?? null;

  // Recording drives the `listening` face just like typing does.
  const face = useChatFace(phase, input.trim().length > 0 || isRecording, messages.length > 0);

  // Leading avatar for assistant bubbles — the partner's identity.
  const leadingAvatar = avatarAgentId ? (
    <CharacterAvatar agentId={avatarAgentId} name={partnerName} size={26} variant="avatar" animated={false} />
  ) : (
    <DuDu face="idle" size={24} animated={false} label="DuDu" />
  );

  // A reply from a different staff member than the current partner (the
  // message called them by `@`) shows who answered.
  const otherAnswerer = (msg: { agentId?: string }) =>
    msg.agentId && msg.agentId !== historyAgentId ? msg.agentId : null;
  const assistantAvatar = (msg: { agentId?: string; agentName?: string }) => {
    const other = otherAnswerer(msg);
    return other ? (
      <CharacterAvatar agentId={other} name={msg.agentName ?? other} size={26} variant="avatar" animated={false} />
    ) : (
      leadingAvatar
    );
  };
  const answeredByLabel = (msg: { agentId?: string; agentName?: string; role: string }) =>
    msg.role === 'assistant' && otherAnswerer(msg)
      ? intl.formatMessage(
          { id: 'webchat.mention.answeredBy', defaultMessage: '{name} 回覆' },
          { name: msg.agentName ?? msg.agentId },
        )
      : undefined;

  const empty = messages.length === 0;

  const renderMessage = (msg: (typeof messages)[number]) => msg.noticeKind === 'continued_from'
    ? <ContinuedConversation key={msg.id} content={msg.content} /> : (
    <div key={msg.id} className="space-y-1">
      <MessageBubble
        message={msg}
        onRetry={() => { setInput(msg.content); inputRef.current?.focus(); }}
        leading={msg.role === 'assistant' ? assistantAvatar(msg) : undefined}
        label={answeredByLabel(msg)}
      />
    </div>
  );

  const newConversation = () => {
    startNewConversation();
    setAgentParam(useChatStore.getState().selectedAgentId);
    if (activeThreadId) navigate('/chat');
  };

  // `@` list: exactly the staff this account may call (`agents.callable`),
  // grouped mine / team / public; the gateway re-checks every send. Opening
  // the popup refreshes the list so an org change shows up without a reload.
  const activeMention = useMemo(() => findActiveMention(input, caret), [input, caret]);
  const mentionTyping = activeMention !== null;
  const mentionGrants = useSelectableCallableAgents(chatSessionId, mentionTyping && !mentionDismissed);
  useEffect(() => {
    if (mentionTyping) loadCallable();
  }, [mentionTyping, loadCallable]);
  // After `/交辦` (or `/assign`) the list offers only staff who can take a
  // task; the gateway checks the right again when the command arrives.
  const assigning = isAssignCommand(input);
  const mentionSource = useMemo<readonly MentionAgent[]>(() => {
    const visible = new Set((mentionGrants.agents ?? []).filter(a => a.selectable).map(a => a.name));
    const all = (mentionGrants.unrestricted ? mentionGrants.agents ?? [] : (mentionGrants.agents ?? []).filter(a => visible.has(a.name))) as readonly MentionAgent[];
    return assigning ? assignableAgents(all) : all;
  }, [mentionGrants.agents, mentionGrants.unrestricted, assigning]);
  const mentionCandidates = useMemo(
    () => (activeMention ? orderMentionCandidates(filterMentionCandidates(mentionSource, activeMention.query)) : []),
    [activeMention, mentionSource],
  );
  const mentionOpen = activeMention !== null && !mentionDismissed && (agentsLoaded || callable !== null);
  const safeMentionIndex = mentionCandidates.length ? Math.min(mentionIndex, mentionCandidates.length - 1) : 0;

  const pickMention = (agent: MentionAgent) => {
    if (!activeMention || !mentionSource.some(a => a.name === agent.name)) return;
    const call = mentionText(agent, mentionSource);
    chosenMentions.current.set(agent.name, call);
    const next = applyMention(input, activeMention, call);
    setInput(next.text);
    setCaret(next.caret);
    setMentionIndex(0);
    requestAnimationFrame(() => {
      const el = inputRef.current;
      if (!el) return;
      el.focus();
      el.setSelectionRange(next.caret, next.caret);
    });
  };

  const handleSend = () => {
    const text = input.trim();
    for (const [name, call] of chosenMentions.current) {
      if (text.includes(call) && !canSelectAgent(name, chatSessionId)) return;
    }
    if (selectedAgentId && !canSelectAgent(selectedAgentId, chatSessionId)) return;
    if (mentionTyping && !mentionSource.length) return;
    if ((!text && attachments.length === 0) || connectionState !== 'connected' || assignmentBlocked) return;
    if (send(text, attachments) === false) return;
    chosenMentions.current.clear();
    setInput('');
    setAttachments([]);
    inputRef.current?.focus();
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (mentionOpen && !isImeComposing(e)) {
      if (e.key === 'Escape') {
        e.preventDefault();
        setMentionDismissed(true);
        return;
      }
      if (mentionCandidates.length > 0) {
        if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
          e.preventDefault();
          const step = e.key === 'ArrowDown' ? 1 : -1;
          setMentionIndex((safeMentionIndex + step + mentionCandidates.length) % mentionCandidates.length);
          return;
        }
        if ((e.key === 'Enter' && !e.shiftKey) || e.key === 'Tab') {
          e.preventDefault();
          pickMention(mentionCandidates[safeMentionIndex]);
          return;
        }
      }
    }
    // Ignore Enter while a CJK IME is composing (注音/拼音): the first Enter
    // confirms candidate selection, not send — otherwise a half-composed message
    // is dispatched. See `isImeComposing`.
    if (e.key === 'Enter' && !e.shiftKey && !isImeComposing(e)) {
      e.preventDefault();
      handleSend();
    }
  };

  const handleTranscript = (text: string) => {
    setInput((prev) => (prev ? `${prev.trimEnd()} ${text}` : text));
    inputRef.current?.focus();
  };

  // Talk Mode (G13): continuous voice loop. Transcripts go through the same
  // `send()` path as typed messages.
  const talk = useTalkMode({
    onNotConfigured: (msg) => {
      toast.error(msg || intl.formatMessage({ id: 'voice.stt.notConfigured', defaultMessage: '尚未設定語音轉文字，請至設定 → 語音' }));
    },
    onError: (msg) => {
      toast.error(intl.formatMessage({ id: 'voice.stt.failed', defaultMessage: '語音辨識失敗：{message}' }, { message: msg }));
    },
    onTtsFailed: () => {
      toast.error(intl.formatMessage({ id: 'voice.talk.ttsFailed', defaultMessage: '語音朗讀失敗，已繼續聆聽' }));
    },
    onEngageFailed: (msg) => {
      if (msg === 'unsupported') return;
      toast.error(intl.formatMessage({ id: 'voice.talk.engageFailed', defaultMessage: '無法啟動對話模式：{message}' }, { message: msg }));
    },
  });

  // Esc exits Talk Mode from anywhere on the page.
  useEffect(() => {
    if (!talk.active) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        talk.stop();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [talk.active, talk.stop]);

  // Reply playback: when the toggle is on, speak each freshly-completed reply.
  const lastSpokenRef = useRef<string | null>(null);
  const completedReply = messages.find(message => message.id === lastCompletedReplyId);
  useEffect(() => {
    if (!ttsEnabled) return;
    if (talk.active) return;
    const latest = completedReply;
    if (!latest || latest.role !== 'assistant' || !latest.content.trim()) return;
    if (lastSpokenRef.current === latest.id) return;
    lastSpokenRef.current = latest.id;

    let cancelled = false;
    let objectUrl: string | null = null;
    (async () => {
      try {
        objectUrl = await ttsSynthesizeUrl(latest.content);
        if (cancelled) {
          URL.revokeObjectURL(objectUrl);
          return;
        }
        const audio = new Audio(objectUrl);
        audio.onended = () => objectUrl && URL.revokeObjectURL(objectUrl);
        await audio.play().catch(() => {
          /* autoplay may be blocked until first user gesture — ignore */
        });
      } catch (err) {
        if (objectUrl) URL.revokeObjectURL(objectUrl);
        if (err instanceof VoiceNotConfiguredError) {
          toast.error(err.message || intl.formatMessage({ id: 'voice.tts.notConfigured', defaultMessage: '尚未啟用語音朗讀，請至設定 → 語音' }));
          setTtsEnabled(false);
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [ttsEnabled, completedReply, setTtsEnabled, intl, talk.active]);

  const handleFilesSelected = async (fileList: FileList | null) => {
    if (!fileList || fileList.length === 0) return;
    const next: PendingAttachment[] = [];
    for (const file of Array.from(fileList)) {
      const result = await readAttachment(file);
      if (result.ok) {
        next.push(result.attachment);
      } else if (result.reason === 'too-large') {
        toast.error(intl.formatMessage({ id: 'webchat.attachTooLarge', defaultMessage: '{name} 超過 20MB 上限' }, { name: result.name }));
      } else {
        toast.error(intl.formatMessage({ id: 'webchat.attachReadFailed', defaultMessage: '無法讀取 {name}' }, { name: result.name }));
      }
    }
    if (next.length > 0) setAttachments((prev) => [...prev, ...next]);
    if (fileInputRef.current) fileInputRef.current.value = '';
  };

  const removeAttachment = (index: number) => {
    setAttachments((prev) => prev.filter((_, i) => i !== index));
  };

  const canSend =
    (input.trim().length > 0 || attachments.length > 0) && connectionState === 'connected' && !assignmentBlocked;

  const suggestions = useMemo(
    () => [
      intl.formatMessage({ id: 'webchat.suggest.1', defaultMessage: '今天有哪些待辦？' }),
      intl.formatMessage({ id: 'webchat.suggest.2', defaultMessage: '幫我整理這週的重點' }),
      intl.formatMessage({ id: 'webchat.suggest.3', defaultMessage: '幫我想想下一步' }),
    ],
    [intl],
  );

  // ── Conversation status dot ───────────────────────────────────────────────────
  const statusTone =
    connectionState === 'connected' ? 'bg-success' : connectionState !== 'disconnected' ? 'bg-warning' : 'bg-destructive';
  const statusText =
    connectionState === 'connected'
      ? intl.formatMessage({ id: 'webchat.connected', defaultMessage: 'Connected' })
      : connectionState === 'reconnecting'
        ? intl.formatMessage({ id: 'webchat.reconnecting' })
      : connectionState === 'connecting'
        ? intl.formatMessage({ id: 'webchat.connecting', defaultMessage: 'Connecting…' })
        : intl.formatMessage({ id: 'webchat.disconnected', defaultMessage: 'Disconnected' });

  // ── Right column: the conversation ────────────────────────────────────────────
  const chatColumn = (
    <div className="flex h-full min-h-0 flex-col">
      {/* Session header — partner identity + status + companion + actions. */}
      <div className="flex h-12 shrink-0 items-center gap-2 border-b border-surface-border px-3">
        {avatarAgentId ? (
          <CharacterAvatar agentId={avatarAgentId} name={partnerName} size={26} variant="avatar" animated={false} />
        ) : agentIcon?.trim() ? (
          <AgentGlyph
            icon={agentIcon}
            className="text-xl leading-none"
            iconClassName="size-5 text-muted-foreground"
          />
        ) : (
          // No agent icon (the server resolved no agent): show the product
          // mark instead of AgentGlyph's 🐾 per-agent placeholder.
          <ProductLogo size={28} />
        )}
        <div className="min-w-0">
          <div className="flex items-center gap-1.5">
            <span className="truncate text-sm font-medium text-foreground">{partnerName}</span>
          </div>
        </div>
        <span
          className="flex shrink-0 items-center gap-1.5 text-xs text-muted-foreground"
          role="img"
          aria-label={statusText}
          title={statusText}
        >
          <span className={cn('size-1.5 rounded-full', statusTone)} aria-hidden="true" />
          <span className="hidden sm:inline">{statusText}</span>
        </span>
        <div className="ml-auto flex items-center gap-0.5">
          {!assignmentBlocked && <DataExportButton dataset="conversations" agentId={(assignedOnly ? historyAgentId : selectedAgentId) ?? undefined} />}
          <VoicePlayToggle />
          {/* 對話紀錄 lives in the sidebar (newest five) and on its own page —
              the page-local duplicate list was removed 2026-08-04 (D17), so
              this is the way back to older threads from here. */}
          <Button
            variant="ghost"
            size="icon-sm"
            onClick={() => navigate('/conversations')}
            title={intl.formatMessage({ id: 'nav.conversations' })}
            aria-label={intl.formatMessage({ id: 'nav.conversations' })}
          >
            <MessagesSquare />
          </Button>
          <Button
            variant="ghost"
            size="icon-sm"
            onClick={newConversation}
            title={intl.formatMessage({ id: 'webchat.reset', defaultMessage: 'New conversation' })}
            aria-label={intl.formatMessage({ id: 'webchat.reset', defaultMessage: 'New conversation' })}
          >
            <Plus />
          </Button>
        </div>
      </div>

      {/* Staff strip — pick who you are talking to. Previously the top of the
          removed left column; it is conversation chrome, not history chrome. */}
      {!assignedOnly && staffAgents.length > 0 && (
        <div className="shrink-0 border-b border-surface-border">
          <EmployeeRow agents={staffAgents} selectedId={selectedAgentId} onSelect={handleSelectAgent} defaultManagerMayRead={callable?.find(a => a.name === mainAgentId)?.manager_may_read === true} />
        </div>
      )}

      {assignmentBlocked && !empty && <p role="alert" className="px-4 py-3 text-sm text-muted-foreground">{assignmentMessage}</p>}

      {/* Conversation */}
      <div className="min-h-0 flex-1 overflow-y-auto px-4 py-4" onScroll={event => {
        const node = event.currentTarget;
        followReplyRef.current = node.scrollHeight - node.scrollTop - node.clientHeight < 80;
      }}>
        <div className="mx-auto max-w-3xl space-y-3">
          {activeThreadId ? <ThreadView messages={messages} renderWeb={rows => <TimelineMessages messages={rows} timeline={timeline} thinking={thinking}
            isStreaming={isStreaming} activeMessageId={activeMessageId} renderMessage={renderMessage} />} /> : empty ? (
            <div className="flex flex-col items-center justify-center gap-4 py-12 text-center">
              {avatarAgentId ? (
                <CharacterAvatar agentId={avatarAgentId} name={partnerName} size={88} variant="bust" />
              ) : (
                <DuDu face={face} viseme={viseme} size={80} label={`DuDu, ${face}`} />
              )}
              <div>
                <h3 className="text-base font-medium text-foreground">{partnerName}</h3>
                <p className="mt-0.5 text-sm text-muted-foreground">
                  {assignmentBlocked ? assignmentMessage : intl.formatMessage({ id: 'webchat.welcome', defaultMessage: 'Hi! How can I help you today?' })}
                </p>
              </div>
              {!assignmentBlocked && <RecentSkillChips value={input} onChange={setInput}
                agentId={historyAgentId ?? undefined} disabled={connectionState !== 'connected'}
                onPick={() => inputRef.current?.focus()} />}
              <div className="flex flex-wrap justify-center gap-2">
                {!assignmentBlocked && suggestions.map((s) => (
                  <button
                    key={s}
                    type="button"
                    onClick={() => {
                      setInput(s);
                      inputRef.current?.focus();
                    }}
                    className="rounded-4xl border border-border px-3 py-1 text-xs text-muted-foreground transition-colors hover:bg-muted hover:text-foreground"
                  >
                    {s}
                  </button>
                ))}
              </div>
            </div>
          ) : (
            <>
              <TimelineMessages messages={messages} timeline={timeline} thinking={thinking}
                isStreaming={isStreaming} activeMessageId={activeMessageId} renderMessage={renderMessage} />
              {isStreaming && <ThinkingStatus thinking={thinking} />}

            </>
          )}

          <ChatWaitingNotice />
          <div ref={messagesEndRef} />
        </div>
      </div>

      {/* Composer — pinned to the bottom. */}
      <div className="shrink-0 border-t border-surface-border px-4 py-3">
        <div className="mx-auto max-w-3xl space-y-2">
          {(connectionState === 'reconnecting' || connectionState === 'disconnected' || reconnectExhausted || connectionLimitReason !== null) && (
            <div className="flex items-center justify-between gap-3 rounded-md border border-surface-border bg-secondary px-3 py-2 text-sm" role="status">
              <span>{connectionLimitReason === 'global'
                ? intl.formatMessage({ id: 'webchat.limitGlobalReached' })
                : connectionLimitReason === 'user'
                  ? intl.formatMessage({ id: 'webchat.limitUserReached' })
                  : reconnectExhausted
                    ? intl.formatMessage({ id: 'webchat.reconnectExhausted' })
                    : `${statusText} ${intl.formatMessage({ id: 'webchat.draftKept' })}`}</span>
              <Button variant="outline" size="sm" onClick={reconnect}>
                {intl.formatMessage({ id: 'webchat.reconnect' })}
              </Button>
            </div>
          )}
          {/* Capability + model + Talk Mode live state */}
          <div className="flex items-center gap-2 text-xs text-muted-foreground">
            {supportsVision ? (
              <span className="inline-flex items-center gap-1" title={intl.formatMessage({ id: 'webchat.visionOnTip' })}>
                <Eye className="size-3.5 text-success" />
                {intl.formatMessage({ id: 'webchat.visionOn', defaultMessage: '支援圖片' })}
              </span>
            ) : (
              <span className="inline-flex items-center gap-1" title={intl.formatMessage({ id: 'webchat.visionOffTip' })}>
                <EyeOff className="size-3.5" />
                {intl.formatMessage({ id: 'webchat.visionOff', defaultMessage: '僅文件' })}
              </span>
            )}
            {model && <span className="font-mono tabular-nums opacity-70">· {model}</span>}
            <TalkModeStatusPill status={talk.status} className="ml-auto" />
          </div>

          {showVisionWarning && (
            <div className="flex items-start gap-1.5 rounded-lg border border-warning/30 bg-warning/10 px-3 py-2 text-xs text-warning">
              <AlertTriangle className="mt-0.5 size-3.5 shrink-0" aria-hidden="true" />
              <span>
                {intl.formatMessage({
                  id: 'webchat.visionWarning',
                  defaultMessage: '目前模型不支援圖片理解 — 圖片仍會送出,但模型可能無法看見內容。',
                })}
              </span>
            </div>
          )}

          {attachments.length > 0 && (
            <div className="flex flex-wrap gap-1.5">
              {attachments.map((a, i) => (
                <AttachmentChip key={i} name={a.name} mime={a.mime} onRemove={() => removeAttachment(i)} />
              ))}
            </div>
          )}

          <div className="flex items-end gap-1.5">
            <input ref={fileInputRef} type="file" multiple className="hidden" onChange={(e) => handleFilesSelected(e.target.files)} />
            <Button
              variant="ghost"
              size="icon"
              onClick={() => fileInputRef.current?.click()}
              disabled={connectionState !== 'connected' || assignmentBlocked}
              title={intl.formatMessage({ id: 'webchat.attach', defaultMessage: '上傳檔案' })}
              aria-label={intl.formatMessage({ id: 'webchat.attach', defaultMessage: '上傳檔案' })}
            >
              <Paperclip />
            </Button>
            <MicButton
              onTranscript={handleTranscript}
              disabled={connectionState !== 'connected' || talk.active || assignmentBlocked}
              onCapturingChange={setPttCapturing}
            />
            <TalkModeButton handle={talk} disabled={connectionState !== 'connected' || pttCapturing || assignmentBlocked} />
            <div className="relative flex-1">
            {mentionOpen && (
              <MentionPopup
                candidates={mentionCandidates}
                activeIndex={safeMentionIndex}
                onPick={pickMention}
                onHover={setMentionIndex}
              />
            )}
            <span className="sr-only" aria-live="polite">
              {mentionOpen
                ? intl.formatMessage(
                    { id: 'webchat.mention.count', defaultMessage: '{count} 位可以呼叫的 AI 員工' },
                    { count: mentionCandidates.length },
                  )
                : ''}
            </span>
            <textarea
              ref={inputRef}
              value={input}
              onChange={(e) => {
                setInput(e.target.value);
                setCaret(e.target.selectionStart ?? e.target.value.length);
                setMentionDismissed(false);
                setMentionIndex(0);
              }}
              onSelect={(e) => setCaret(e.currentTarget.selectionStart ?? 0)}
              onBlur={() => setMentionDismissed(true)}
              onFocus={() => setMentionDismissed(false)}
              role="combobox"
              aria-expanded={mentionOpen && mentionCandidates.length > 0}
              aria-haspopup="listbox"
              aria-autocomplete="list"
              aria-controls={mentionOpen && mentionCandidates.length > 0 ? MENTION_LISTBOX_ID : undefined}
              aria-activedescendant={
                mentionOpen && mentionCandidates.length > 0 ? mentionOptionId(safeMentionIndex) : undefined
              }
              onKeyDown={handleKeyDown}
              placeholder={intl.formatMessage({ id: 'webchat.placeholder', defaultMessage: 'Type a message…' })}
              rows={1}
              className={cn(
                'min-h-8 w-full resize-none rounded-lg border border-input bg-transparent px-3 py-1.5 text-sm',
                'placeholder:text-muted-foreground focus-visible:border-ring focus-visible:outline-none focus-visible:ring-3 focus-visible:ring-ring/50',
                'dark:bg-input/30',
              )}
              disabled={connectionState !== 'connected' || assignmentBlocked}
            />
            </div>
            {isStreaming && activeMessageId && <SubmitButton
              state="streaming"
              aria-label={intl.formatMessage({ id: 'webchat.stop' })}
              onClick={() => cancel()}
              disabled={connectionState !== 'connected' || assignmentBlocked}
            />}
            <SubmitButton
              state="idle"
              aria-label={intl.formatMessage({ id: 'webchat.send' })}
              onClick={handleSend}
              disabled={!canSend}
              title={intl.formatMessage({ id: 'webchat.hint', defaultMessage: 'Enter to send, Shift+Enter for newline' })}
            />
          </div>
          <ManagerReadNotice visible={callable?.find(a => a.name === historyAgentId)?.manager_may_read === true} />
        </div>
      </div>
    </div>
  );

  // Single column since 2026-08-04 (D17): the page-local history list duplicated
  // the sidebar 對話紀錄 zone, so the split view went with it. The conversation
  // now gets the full width, which is what a chat surface wanted anyway.
  return (
    <div className="-mx-4 -mt-4 flex min-h-0 flex-1 md:-mx-6 md:-mt-6 md:-mb-6">
      <div className="w-full">{chatColumn}</div>
    </div>
  );
}
