import { describe, it, expect, vi, beforeEach } from 'vitest';
import { fireEvent, screen, waitFor, act } from '@testing-library/react';
import { useLocation } from 'react-router';
import { mockWsClient } from '@/test/mocks';
import { api } from '@/lib/api';
import { renderWithProviders } from '@/test/render';
import { CommandPalette } from './CommandPalette';
import { useCommandPaletteStore } from '@/stores/command-palette-store';
import { useAgentsStore } from '@/stores/agents-store';
import { useTasksStore } from '@/stores/tasks-store';
import { useAuthStore } from '@/stores/auth-store';
import { useSystemStore } from '@/stores/system-store';

/**
 * W3-3 (Stripe pattern B4): pasting an object id into the command palette
 * jumps straight to its detail view. `tasks`/`agents` are deliberately kept
 * empty in the local stores below so the palette's ordinary local-command
 * search cannot match — that forces every scenario through the actual
 * ID-lookup RPC fan-out (`api.tasks.list` / `approvals.list` /
 * `install_requests.list` / `chat.sessions.list`) instead of a store hit.
 */

function LocationProbe() {
  const location = useLocation();
  return <div data-testid="location-probe">{location.pathname}{location.search}</div>;
}

function renderPalette() {
  return renderWithProviders(
    <>
      <CommandPalette />
      <LocationProbe />
    </>,
  );
}

/** Route each RPC the id-lookup fan-out issues; defaults to "nothing here". */
function mockIdLookupCalls(overrides: Partial<Record<string, unknown>> = {}) {
  mockWsClient.call.mockImplementation((method: string) => {
    if (method in overrides) return Promise.resolve(overrides[method]);
    switch (method) {
      case 'tasks.list':
        return Promise.resolve({ tasks: [] });
      case 'approvals.list':
        return Promise.resolve({ approvals: [], count: 0 });
      case 'install_requests.list':
        return Promise.resolve({ requests: [], count: 0 });
      case 'chat.sessions.list':
        return Promise.resolve({ sessions: [] });
      default:
        return Promise.resolve({});
    }
  });
}

beforeEach(() => {
  vi.clearAllMocks();
  vi.spyOn(api.agents, 'callable').mockImplementation(async () => ({ agents: [{ name: 'sales', display_name: 'Sales', role: 'worker', via: 'binding', selectable: true }], unrestricted: useAuthStore.getState().user?.role === 'admin', default_agent: null }) as never);
  useCommandPaletteStore.setState({ open: true, recent: [] });
  useAgentsStore.setState({ agents: [], loading: false } as never);
  useTasksStore.setState({ tasks: [], loading: false } as never);
  useAuthStore.setState({ user: { display_name: 'Boss', role: 'admin' }, bindings: [] } as never);
  useSystemStore.setState({ status: null } as never);
  mockIdLookupCalls();
});

describe('CommandPalette — ID direct-jump (W3-3)', () => {
  it('shows the paste-an-id hint in the search placeholder', () => {
    renderPalette();
    expect(screen.getByPlaceholderText(/Paste an ID/i)).toBeInTheDocument();
  });

  it('does not offer or jump to a task when task entry points are hidden', async () => {
    mockIdLookupCalls({
      'tasks.list': {
        tasks: [
          {
            id: 'qzx_7231_vwnp',
            title: 'Ship the release',
            description: '',
            status: 'todo',
            priority: 'medium',
            assigned_to: null,
            created_by: 'user',
            created_at: '2026-08-01T00:00:00Z',
            updated_at: '2026-08-01T00:00:00Z',
            tags: [],
          },
        ],
      },
    });
    renderPalette();
    const input = screen.getByPlaceholderText(/Paste an ID/i);
    fireEvent.change(input, { target: { value: 'qzx_7231_vwnp' } });

    await waitFor(
      () => expect(screen.getByText('No match for "qzx_7231_vwnp"')).toBeInTheDocument(),
      { timeout: 3000 },
    );
    expect(screen.getByTestId('location-probe')).toHaveTextContent('/');
    expect(useCommandPaletteStore.getState().open).toBe(true);
    expect(mockWsClient.call.mock.calls.some(([method]) => method === 'tasks.list')).toBe(false);
  });

  it('jumps to /inbox?item=<id> when the pasted id matches an approval', async () => {
    mockIdLookupCalls({
      'approvals.list': {
        approvals: [
          {
            id: 'qzx_7231_vwnp',
            agent_id: 'nova',
            kind: 'tool_call',
            summary: 'Run a script',
            payload: {},
            created_at: '2026-08-01T00:00:00Z',
            ttl_seconds: 3600,
          },
        ],
        count: 1,
      },
    });
    renderPalette();
    const input = screen.getByPlaceholderText(/Paste an ID/i);
    fireEvent.change(input, { target: { value: 'qzx_7231_vwnp' } });

    await waitFor(
      () => expect(screen.getByTestId('location-probe')).toHaveTextContent('/inbox?item=qzx_7231_vwnp'),
      { timeout: 3000 },
    );
  });

  it('shows a "not found" state when every source misses', async () => {
    renderPalette();
    const input = screen.getByPlaceholderText(/Paste an ID/i);
    fireEvent.change(input, { target: { value: 'qzx_7231_vwnp' } });

    await waitFor(
      () => expect(screen.getByText('No match for "qzx_7231_vwnp"')).toBeInTheDocument(),
      { timeout: 3000 },
    );
    // Never navigated away.
    expect(screen.getByTestId('location-probe')).toHaveTextContent('/');
  });

  it('does not spend an RPC round-trip on an ordinary natural-language query', async () => {
    renderPalette();
    const input = screen.getByPlaceholderText(/Paste an ID/i);
    fireEvent.change(input, { target: { value: 'open tasks board' } });

    // Give any (incorrect) debounce a chance to fire, then confirm no
    // id-lookup RPC was issued for this phrase.
    await new Promise((r) => setTimeout(r, 300));
    const idLookupMethods = ['tasks.list', 'approvals.list', 'install_requests.list', 'chat.sessions.list'];
    for (const call of mockWsClient.call.mock.calls) {
      expect(idLookupMethods).not.toContain(call[0]);
    }
  });
});

/**
 * I-5 — cross-source content search (`search.query`). The admin scope in the
 * shared `beforeEach` above means these hits don't need an `agent_id` on the
 * request, so each test's `search.query` mock only needs to check `q`.
 */
describe('CommandPalette — content search (I-5)', () => {
  it('shows content-search hits grouped by source, below the (empty) local matches', async () => {
    mockIdLookupCalls({
      'search.query': {
        query: 'quarterly report',
        truncated: false,
        hits: [
          {
            source: 'conversation',
            id: 'sess-1:5',
            title: '報價單已經寄出了',
            snippet: '客服對話紀錄',
            agent_id: 'sales',
            timestamp: '2026-08-10T00:00:00Z',
            jump: { session_id: 'sess-1', message_id: 5, role: 'assistant' },
          },
          {
            source: 'artifact',
            id: 'report.docx',
            title: 'quarterly report.docx',
            snippet: 'declared',
            agent_id: 'sales',
            timestamp: '2026-08-11T00:00:00Z',
            jump: { agent_id: 'sales', archived_name: 'report.docx', task_id: 'task-42' },
          },
        ],
      },
    });
    renderPalette();
    fireEvent.change(screen.getByPlaceholderText(/Paste an ID/i), {
      target: { value: 'quarterly report' },
    });

    expect(await screen.findByText('quarterly report.docx')).toBeInTheDocument();
    expect(screen.getByText('報價單已經寄出了')).toBeInTheDocument();
    expect(screen.getByText('Content search · Conversations')).toBeInTheDocument();
    expect(screen.getByText('Content search · Files & deliverables')).toBeInTheDocument();
  });

  it('jumps an artifact hit to /files scoped to its agent and task', async () => {
    mockIdLookupCalls({
      'search.query': {
        query: 'q',
        truncated: false,
        hits: [
          {
            source: 'artifact',
            id: 'report.docx',
            title: 'quarterly report.docx',
            snippet: 'declared',
            agent_id: 'sales',
            timestamp: '2026-08-11T00:00:00Z',
            jump: { agent_id: 'sales', archived_name: 'report.docx', task_id: 'task-42' },
          },
        ],
      },
    });
    renderPalette();
    fireEvent.change(screen.getByPlaceholderText(/Paste an ID/i), { target: { value: 'quarterly' } });

    const row = await screen.findByText('quarterly report.docx');
    fireEvent.click(row);

    await waitFor(() =>
      expect(screen.getByTestId('location-probe')).toHaveTextContent('/files?agent=sales&task=task-42'),
    );
  });

  it('jumps a wiki hit to the memory page knowledge tab', async () => {
    mockIdLookupCalls({
      'search.query': {
        query: 'onboarding',
        truncated: false,
        hits: [
          {
            source: 'wiki',
            id: 'sop/onboarding.md',
            title: 'Onboarding SOP',
            snippet: 'Step 1: …',
            agent_id: 'hr',
            timestamp: null,
            jump: { agent_id: 'hr', path: 'sop/onboarding.md' },
          },
        ],
      },
    });
    renderPalette();
    fireEvent.change(screen.getByPlaceholderText(/Paste an ID/i), { target: { value: 'onboarding' } });

    const row = await screen.findByText('Onboarding SOP');
    fireEvent.click(row);

    await waitFor(() =>
      expect(screen.getByTestId('location-probe')).toHaveTextContent('/memory?tab=wiki'),
    );
  });

  it('never spends the search.query round trip for a non-admin viewer with no visible AI staff', async () => {
    useAuthStore.setState({ user: { display_name: 'Employee', role: 'employee' }, bindings: [] } as never);
    useAgentsStore.setState({ agents: [], loading: false } as never);
    renderPalette();
    fireEvent.change(screen.getByPlaceholderText(/Paste an ID/i), { target: { value: 'quarterly' } });

    await new Promise((r) => setTimeout(r, 400));
    expect(mockWsClient.call.mock.calls.map((c) => c[0])).not.toContain('search.query');
  });

  it('finds the profile files tab of each employee by the industry names agent.md / agents.md', async () => {
    useAgentsStore.setState({ agents: [{ name: 'alice', display_name: 'Alice', role: 'main' }], loading: false } as never);
    mockIdLookupCalls();
    renderPalette();
    fireEvent.change(screen.getByPlaceholderText(/Paste an ID/i), { target: { value: 'agents.md' } });
    const row = await screen.findByText(/Alice · Profile files/);
    fireEvent.click(row);
    await waitFor(() => expect(screen.getByTestId('location-probe')).toHaveTextContent('/agents/alice/files'));
  });
});


describe('CommandPalette restricted conversation results',()=>{
  const alias=`view:v1:s:${'b'.repeat(64)}`;
  const hit={source:'conversation',id:'opaque-ref',title:'Masked external match',snippet:'UniquePrivacyQuery',agent_id:'sales',timestamp:'2026-10-24T00:00:00Z',jump:{session_id:alias,channel:'whatsapp',read_only:true,ner:false}};
  function viewer(id='viewer-a'){
    useAuthStore.setState({user:{id,display_name:id,role:'employee',status:'active'},bindings:[{user_id:id,agent_name:'sales',access_level:'viewer',bound_at:''}]} as never);
    useAgentsStore.setState({agents:[{name:'sales',display_name:'Sales',role:'worker',status:'active'}],loaded:true} as never);
  }
  it('states the regex-only boundary before a masked search snippet is read',async()=>{
    viewer();mockIdLookupCalls({'search.query':{hits:[hit]}});renderPalette();
    fireEvent.change(screen.getByRole('combobox'),{target:{value:'UniquePrivacyQuery'}});
    expect(await screen.findByText(/AI detection is not installed/)).toBeInTheDocument();
  });
  it('drops delayed content from an earlier account even with the same role and employee',async()=>{
    viewer();let resolveOld!:(v:unknown)=>void;let calls=0;
    mockWsClient.call.mockImplementation((method:string)=>method==='search.query'?(++calls===1?new Promise(r=>{resolveOld=r;}):Promise.resolve({hits:[]})):Promise.resolve({sessions:[]}));
    renderPalette();fireEvent.change(screen.getByRole('combobox'),{target:{value:'UniquePrivacyQuery'}});
    await waitFor(()=>expect(resolveOld).toBeTypeOf('function'));
    act(()=>viewer('viewer-b'));
    await act(async()=>resolveOld({hits:[{...hit,title:'OLD ACCOUNT PRIVATE SEARCH'}]}));
    expect(screen.queryByText('OLD ACCOUNT PRIVATE SEARCH')).not.toBeInTheDocument();
  });
  it('opens a server-authorized opaque search hit even outside the recent session-list cap',async()=>{
    viewer();mockIdLookupCalls({'search.query':{hits:[hit]},'chat.sessions.list':{sessions:[]},'chat.sessions.history':{session_id:alias,agent_id:'sales',channel:'whatsapp',privacy_mode:'masked',read_only:true,ner:false,messages:[{role:'user',content:'[PHONE_1]',timestamp:'2026-10-24T00:00:00Z',tokens:0,parts:[{t:'mask',cat:'PHONE',n:1}]}]}});
    renderPalette();fireEvent.change(screen.getByRole('combobox'),{target:{value:'UniquePrivacyQuery'}});
    fireEvent.click(await screen.findByText('Masked external match'));
    await waitFor(()=>expect(screen.getByTestId('location-probe')).toHaveTextContent('/chat'));
  });

});


it('does not expose task board, goal navigation, or local task results', () => {
  useTasksStore.setState({ tasks: [{ id: 'local-task', title: 'Hidden assignment' }] as never });
  renderPalette();
  const input = screen.getByPlaceholderText(/Paste an ID/i);
  for (const query of ['Task Board', 'Goals', 'Hidden assignment']) {
    fireEvent.change(input, { target: { value: query } });
    expect(screen.queryByRole('option', { name: new RegExp(query) })).not.toBeInTheDocument();
  }
});


it('does not use the hidden task board as the Personal advanced-group shortcut', () => {
  useSystemStore.setState({ status: { edition_profile: 'personal' } as never });
  renderPalette();
  fireEvent.change(screen.getByPlaceholderText(/Paste an ID/i), { target: { value: 'Files' } });
  fireEvent.click(screen.getByRole('button', { name: 'Advanced' }));
  expect(screen.getByTestId('location-probe')).toHaveTextContent('/plans');
});

it.each([
  ['Automations', '/routines'],
  ['Team', '/org'],
])('lets an employee find %s through search', async (label, route) => {
  useAuthStore.setState({ user: { id: 'employee', display_name: 'Reader', role: 'employee' }, bindings: [] } as never);
  useSystemStore.setState({ status: { edition_profile: 'enterprise' } as never });
  renderPalette();
  fireEvent.change(screen.getByPlaceholderText(/Paste an ID/i), { target: { value: label } });
  const escapedLabel = label.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const options = await screen.findAllByRole('option', { name: new RegExp(`^${escapedLabel}`) });
  expect(options).toHaveLength(1);
  fireEvent.click(options[0]);
  expect(screen.getByTestId('location-probe')).toHaveTextContent(route);
});
