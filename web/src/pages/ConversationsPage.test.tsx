import { describe, it, expect, beforeEach, vi } from 'vitest';
import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { IntlProvider } from 'react-intl';
import { MemoryRouter, Routes, Route, useSearchParams } from 'react-router';
import en from '@/i18n/en.json';
import '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { ConversationsPage } from './ConversationsPage';
import { api } from '@/lib/api';
import { useAgentsStore } from '@/stores/agents-store';
import { useAuthStore } from '@/stores/auth-store';
import { useChatStore } from '@/stores/chat-store';
import { useConnectionStore } from '@/stores/connection-store';
import { useConversationsStore } from '@/stores/conversations-store';

/** `n` webchat sessions, newest first, alternating between two employees. */
function fakeSessions(n: number) {
  return Array.from({ length: n }, (_, i) => ({
    session_id: `webchat:c${i}#agent:${i % 2 === 0 ? 'main' : 'sales'}#conv:${i}`,
    agent_id: i % 2 === 0 ? 'main' : 'sales',
    title: `對話 ${i + 1}`,
    last_active: new Date(Date.UTC(2026, 7, 4, 12, 0, 0) - i * 60_000).toISOString(),
    turns: 3,
    tokens: 100,
  }));
}

const AGENTS = [
  { name: 'main', display_name: '嘟嘟', role: 'main', status: 'active' },
  { name: 'sales', display_name: '業務小美', role: 'staff', status: 'active' },
];

beforeEach(() => {
  vi.restoreAllMocks();
  useConversationsStore.setState({ threads: [], threadsAvailable: false });
  vi.spyOn(api.agents, 'callable').mockResolvedValue({ agents: [{ ...AGENTS[1], via: 'binding', selectable: true }], default_agent: null } as never);
  // The page refreshes the roster on mount; without this the display names
  // would be replaced by raw ids and the label assertions would be vacuous.
  vi.spyOn(api.agents, 'list').mockResolvedValue({ agents: AGENTS } as never);
  useAuthStore.setState({ user: { display_name: 'Boss', role: 'admin' } as never });
  useConnectionStore.setState({ state: 'authenticated' as never });
  useChatStore.setState({ selectedAgentId: null, sessionId: null });
  useAgentsStore.setState({ agents: AGENTS as never, loaded: true } as never);
});

describe('ConversationsPage (full history, D17)', () => {
  it('pages through the history 20 rows at a time, newest first', async () => {
    const user = userEvent.setup();
    vi.spyOn(api.chatSessions, 'list').mockResolvedValue({ sessions: fakeSessions(25) } as never);
    renderWithProviders(<ConversationsPage />);

    await waitFor(() => expect(screen.getByText('對話 1')).toBeInTheDocument());
    expect(screen.getByText('對話 20')).toBeInTheDocument();
    expect(screen.queryByText('對話 21')).not.toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: /Next page/i }));
    expect(screen.getByText('對話 21')).toBeInTheDocument();
    expect(screen.queryByText('對話 1')).not.toBeInTheDocument();
  });

  it('filters by free text across title and employee name', async () => {
    const user = userEvent.setup();
    vi.spyOn(api.chatSessions, 'list').mockResolvedValue({ sessions: fakeSessions(4) } as never);
    renderWithProviders(<ConversationsPage />);
    await waitFor(() => expect(screen.getByText('對話 1')).toBeInTheDocument());

    // 業務小美 owns the odd-indexed sessions (對話 2 and 對話 4).
    await user.type(screen.getByRole('textbox'), '業務小美');
    await waitFor(() => expect(screen.queryByText('對話 1')).not.toBeInTheDocument());
    expect(screen.getByText('對話 2')).toBeInTheDocument();
    expect(screen.getByText('對話 4')).toBeInTheDocument();
  });

  it('lets an admin enumerate every employee', async () => {
    const list = vi
      .spyOn(api.chatSessions, 'list')
      .mockResolvedValue({ sessions: fakeSessions(2) } as never);
    renderWithProviders(<ConversationsPage />);
    await waitFor(() => expect(list).toHaveBeenCalledWith({ limit: 200 }));
  });

  it('scopes the listing for a non-admin, who may not enumerate everyone', async () => {
    // Non-admin history uses a visible assigned employee, never the main fallback.
    useAuthStore.setState({ user: { display_name: 'E', role: 'employee' } as never });
    useChatStore.setState({ selectedAgentId: 'sales' });
    const list = vi
      .spyOn(api.chatSessions, 'list')
      .mockResolvedValue({ sessions: fakeSessions(2) } as never);
    renderWithProviders(<ConversationsPage />);
    await waitFor(() => expect(list).toHaveBeenCalledWith({ agent_id: 'sales', limit: 200 }));
    expect(list).not.toHaveBeenCalledWith({ limit: 200 });

    // …and the filter must not advertise a breadth the RPC would refuse: it
    // names the employee actually in scope instead of "All AI staff".
    expect(screen.getByRole('combobox')).toHaveTextContent('業務小美');
    expect(screen.queryByText(/All AI staff/i)).not.toBeInTheDocument();
  });

  it('drops internal work sessions — only real conversations are listed', async () => {
    vi.spyOn(api.chatSessions, 'list').mockResolvedValue({
      sessions: [
        ...fakeSessions(1),
        {
          session_id: 'cron:daily-report',
          agent_id: 'main',
          title: '每日巡邏',
          last_active: new Date().toISOString(),
          turns: 1,
          tokens: 10,
        },
      ],
    } as never);
    renderWithProviders(<ConversationsPage />);
    await waitFor(() => expect(screen.getByText('對話 1')).toBeInTheDocument());
    expect(screen.queryByText('每日巡邏')).not.toBeInTheDocument();
  });

  it('says so plainly when a filter matches nothing', async () => {
    const user = userEvent.setup();
    vi.spyOn(api.chatSessions, 'list').mockResolvedValue({ sessions: fakeSessions(2) } as never);
    renderWithProviders(<ConversationsPage />);
    await waitFor(() => expect(screen.getByText('對話 1')).toBeInTheDocument());

    await user.type(screen.getByRole('textbox'), 'zzzz-no-such-thing');
    await waitFor(() =>
      expect(screen.getByText(/No conversations match/i)).toBeInTheDocument(),
    );
    // A filtered-empty view must offer a way out of the filter, not tell the
    // user to go start a conversation (2026-08-04 review, FINDING-5).
    expect(screen.getByText(/clear the filters/i)).toBeInTheDocument();
    expect(screen.queryByText(/Say something to an AI employee/i)).not.toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: /Clear filters/i }));
    await waitFor(() => expect(screen.getByText('對話 1')).toBeInTheDocument());
  });
});

// ── P11 (state-as-URL): search / employee scope / page are deep-linkable ──────

/** `renderWithProviders`'s router cannot seed a starting query string. */
function renderAt(path: string) {
  return render(
    <IntlProvider messages={en} locale="en" defaultLocale="en">
      <MemoryRouter initialEntries={[path]}>
        <Routes>
          <Route
            path="/conversations"
            element={
              <>
                <ConversationsPage />
                <SearchParamsProbe />
              </>
            }
          />
        </Routes>
      </MemoryRouter>
    </IntlProvider>,
  );
}

function SearchParamsProbe() {
  const [params] = useSearchParams();
  return <div data-testid="search-probe">{params.toString()}</div>;
}

describe('ConversationsPage — state as URL (P11)', () => {
  it('restores the page number from ?page= on a deep link', async () => {
    vi.spyOn(api.chatSessions, 'list').mockResolvedValue({ sessions: fakeSessions(25) } as never);
    renderAt('/conversations?page=2');

    await waitFor(() => expect(screen.getByText('對話 21')).toBeInTheDocument());
    // …and page 1 is genuinely not rendered, i.e. the deep link won, not the default.
    expect(screen.queryByText('對話 1')).not.toBeInTheDocument();
  });

  it('restores the search term from ?q= on a deep link', async () => {
    vi.spyOn(api.chatSessions, 'list').mockResolvedValue({ sessions: fakeSessions(4) } as never);
    renderAt('/conversations?q=業務小美');

    await waitFor(() => expect(screen.getByText('對話 2')).toBeInTheDocument());
    expect(screen.queryByText('對話 1')).not.toBeInTheDocument();
    expect(screen.getByRole('textbox')).toHaveValue('業務小美');
  });

  it('scopes the listing from ?agent= on a deep link', async () => {
    const list = vi
      .spyOn(api.chatSessions, 'list')
      .mockResolvedValue({ sessions: fakeSessions(2) } as never);
    renderAt('/conversations?agent=sales');
    await waitFor(() => expect(list).toHaveBeenCalledWith({ agent_id: 'sales', limit: 200 }));
  });

  it('writes the page back into the URL when paging forward', async () => {
    const user = userEvent.setup();
    vi.spyOn(api.chatSessions, 'list').mockResolvedValue({ sessions: fakeSessions(25) } as never);
    renderAt('/conversations');
    await waitFor(() => expect(screen.getByText('對話 1')).toBeInTheDocument());

    await user.click(screen.getByRole('button', { name: /Next page/i }));
    await waitFor(() => expect(screen.getByTestId('search-probe')).toHaveTextContent('page=2'));
  });

  it('drops the page param again when the filter changes (no stranded empty page)', async () => {
    const user = userEvent.setup();
    vi.spyOn(api.chatSessions, 'list').mockResolvedValue({ sessions: fakeSessions(25) } as never);
    renderAt('/conversations?page=2');
    await waitFor(() => expect(screen.getByText('對話 21')).toBeInTheDocument());

    await user.type(screen.getByRole('textbox'), '對話');
    await waitFor(() => expect(screen.getByTestId('search-probe')).not.toHaveTextContent('page='));
  });
});


describe('ConversationsPage — bound-history identity isolation', () => {
  const privateRow = {
    session_id: 'whatsapp:+886912345678', agent_id: 'sales',
    title: 'OWNER PRIVATE CUSTOMER TITLE', last_active: '2026-10-24T00:00:00Z',
    turns: 2, tokens: 0, channel: 'whatsapp',
  };
  const safeRows = [
    { ...privateRow, session_id: 'webchat:mine', title: 'MY OWN FULL TITLE', channel: 'webchat' },
    { ...privateRow, session_id: `view:v1:s:${'a'.repeat(64)}`, title: 'External conversation', read_only: true },
  ];
  function owner() {
    useAuthStore.setState({
      user: { id: 'same-user', display_name: 'Employee', role: 'employee', status: 'active' } as never,
      bindings: [{ user_id: 'same-user', agent_name: 'sales', access_level: 'owner', bound_at: '' }],
    });
    useChatStore.setState({ selectedAgentId: 'sales' });
  }
  function operator() {
    useAuthStore.setState({ bindings: [{ user_id: 'same-user', agent_name: 'sales', access_level: 'operator', bound_at: '' }] });
  }

  it('immediately hides an Owner list after a same-role binding downgrade and accepts the new scoped list', async () => {
    owner();
    let resolveScoped!: (value: unknown) => void;
    vi.spyOn(api.chatSessions, 'list')
      .mockResolvedValueOnce({ sessions: [privateRow] } as never)
      .mockImplementationOnce(() => new Promise(resolve => { resolveScoped = resolve; }) as never);
    renderWithProviders(<ConversationsPage />);
    await screen.findByText(privateRow.title);
    act(operator);
    expect(screen.queryByText(privateRow.title)).not.toBeInTheDocument();
    await waitFor(() => expect(resolveScoped).toBeTypeOf('function'));
    await act(async () => { resolveScoped({ sessions: safeRows }); });
    expect(await screen.findByText('MY OWN FULL TITLE')).toBeInTheDocument();
    expect(screen.getByText(en['boundHistory.label'])).toBeInTheDocument();
    expect(screen.queryByText(privateRow.title)).not.toBeInTheDocument();
  });

  it('cannot land a delayed Owner response after the same user becomes an Operator', async () => {
    owner();
    let resolveOwner!: (value: unknown) => void;
    vi.spyOn(api.chatSessions, 'list')
      .mockImplementationOnce(() => new Promise(resolve => { resolveOwner = resolve; }) as never)
      .mockResolvedValueOnce({ sessions: safeRows } as never);
    renderWithProviders(<ConversationsPage />);
    await waitFor(() => expect(resolveOwner).toBeTypeOf('function'));
    act(operator);
    await screen.findByText('MY OWN FULL TITLE');
    await act(async () => { resolveOwner({ sessions: [privateRow] }); });
    expect(screen.queryByText(privateRow.title)).not.toBeInTheDocument();
    expect(screen.getByText('MY OWN FULL TITLE')).toBeInTheDocument();
  });

  it('erases cached rows while revalidating on focus and keeps them erased on refusal', async () => {
    owner();
    let refuse!: (error: unknown) => void;
    vi.spyOn(api.chatSessions, 'list')
      .mockResolvedValueOnce({ sessions: [privateRow] } as never)
      .mockImplementationOnce(() => new Promise((_, reject) => { refuse = reject; }) as never);
    renderWithProviders(<ConversationsPage />);
    await screen.findByText(privateRow.title);
    act(() => { window.dispatchEvent(new Event('focus')); });
    expect(screen.queryByText(privateRow.title)).not.toBeInTheDocument();
    await waitFor(() => expect(refuse).toBeTypeOf('function'));
    await act(async () => { refuse(new Error('permission denied')); });
    expect(await screen.findByText(en['webchat.history.error'])).toBeInTheDocument();
    expect(screen.queryByText(privateRow.title)).not.toBeInTheDocument();
  });
});


it('opens exactly once for a title click, Enter, Space and a parent-row click', async () => {
  const user = userEvent.setup();
  vi.spyOn(api.chatSessions, 'list').mockResolvedValue({ sessions: fakeSessions(1) } as never);
  const originalResume = useConversationsStore.getState().resume;
  const resume = vi.fn().mockResolvedValue(true);
  useConversationsStore.setState({ resume });
  try {
    renderWithProviders(<ConversationsPage />);
    const title = await screen.findByRole('button', { name: /^對話 1$/ });
    await user.click(title);
    expect(resume).toHaveBeenCalledTimes(1);
    await user.keyboard('[Enter]');
    expect(resume).toHaveBeenCalledTimes(2);
    await user.keyboard(' ');
    expect(resume).toHaveBeenCalledTimes(3);
    const row = title.closest('[role="row"]');
    expect(row).not.toBeNull();
    await user.click(row!);
    expect(resume).toHaveBeenCalledTimes(4);
  } finally {
    act(() => { useConversationsStore.setState({ resume: originalResume }); });
  }
});

it('shows the server generic title, source and binding cutoff for own chat-app DMs', async () => {
  vi.spyOn(api.chatSessions, 'list').mockResolvedValue({ sessions: [{
    session_id: `view:v1:s:${'b'.repeat(64)}`, agent_id: 'sales', title: 'Telegram conversation',
    last_active: '2026-12-02T10:00:00Z', turns: 2, tokens: 0, channel: 'telegram',
    own_channel: true, read_only: true, continue_available: true, history_from: '2026-12-02T00:00:00Z',
  }] });
  renderWithProviders(<ConversationsPage />);
  expect(await screen.findByText('Telegram conversation')).toBeInTheDocument();
  expect(screen.getByText('Telegram')).toBeInTheDocument();
  expect(screen.getByText(/Only showing content since/)).toBeInTheDocument();
  expect(screen.queryByText(en['boundHistory.label'])).not.toBeInTheDocument();
});

it('uses the existing empty state when disabled own-channel history yields no rows', async () => {
  vi.spyOn(api.chatSessions, 'list').mockResolvedValue({ sessions: [] });
  renderWithProviders(<ConversationsPage />);
  expect(await screen.findByText(en['webchat.history.empty'])).toBeInTheDocument();
  expect(screen.queryByText('Telegram conversation')).not.toBeInTheDocument();
  expect(screen.queryByRole('button', { name: 'Continue on the web' })).not.toBeInTheDocument();
});


it('hides channel cells and uses matching responsive column templates for header and rows', async () => {
  vi.spyOn(api.chatSessions, 'list').mockResolvedValue({ sessions: fakeSessions(1) } as never);
  const { container } = renderWithProviders(<ConversationsPage />);
  await screen.findByText('對話 1');
  const header = container.querySelector('[data-slot="list-grid-header"]')!;
  const row = container.querySelector('[data-slot="list-grid-row"]')!;
  expect(header.children[2]).toHaveClass('hidden', '@2xl:flex');
  expect(row.children[2]).toHaveClass('hidden', '@2xl:flex');
  for (const token of header.classList) if (token.includes('grid-cols-')) expect(row).toHaveClass(token);
});

it('lists member threads across channels alongside ordinary conversations', async () => {
  vi.spyOn(api.chatSessions, 'list').mockResolvedValue({ sessions: fakeSessions(1) });
  useConversationsStore.setState({ threads: [{ thread_id: 'member-thread', agent_id: 'sales', last_active: '2026-12-09T00:00:00Z', surfaces: [{ channel: 'telegram', history_from: '2026-12-01T00:00:00Z' }, { channel: 'line', history_from: '2026-12-01T00:00:00Z' }] }] });
  vi.spyOn(useConversationsStore.getState(), 'fetchThreads').mockResolvedValue();
  renderWithProviders(<ConversationsPage />);
  await waitFor(() => expect(screen.getByText('Conversation with 業務小美')).toBeInTheDocument());
  expect(screen.getByText('Across channels')).toBeInTheDocument();
  expect(screen.getByText('對話 1')).toBeInTheDocument();
});

it('opens the member thread rather than resuming a channel session', async () => {
  const user = userEvent.setup();
  vi.spyOn(api.chatSessions, 'list').mockResolvedValue({ sessions: [] });
  const open = vi.spyOn(useConversationsStore.getState(), 'openThread').mockResolvedValue(true);
  const resume = vi.spyOn(useConversationsStore.getState(), 'resume');
  vi.spyOn(useConversationsStore.getState(), 'fetchThreads').mockResolvedValue();
  useConversationsStore.setState({ threads: [{ thread_id: 'member-thread', agent_id: 'sales', last_active: '2026-12-09T00:00:00Z', surfaces: [] }] });
  renderWithProviders(<ConversationsPage />);
  await user.click(await screen.findByRole('button', { name: 'Conversation with 業務小美' }));
  expect(open).toHaveBeenCalledWith('sales');
  expect(resume).not.toHaveBeenCalled();
});
