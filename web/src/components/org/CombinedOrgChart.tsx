import { useEffect, useRef, useState, type DragEvent, type KeyboardEvent, type ReactNode } from 'react';
import { useIntl } from 'react-intl';
import { Bot, ChevronDown, ChevronRight, UserRound, Users } from 'lucide-react';
import { useNavigate } from 'react-router';
import { canSelectAgent, useAgentGrantPresent } from '@/stores/callable-agents-store';
import { OrgNodePanel } from '@/components/agent';
import { PersonPlacementPanel, type PersonPlacementDraft } from './PersonPlacementPanel';
import { useAuthStore } from '@/stores/auth-store';
import { toast } from '@/lib/toast';
import { OrgChart } from '@/components/OrgChart';
import { CollectionPageState, ErrorState } from '@/components/mds';
import { usePanel } from '@/components/ui';
import type { ChartAgent, ChartPerson, OrgChartAgent, OrgChartResult } from '@/lib/api';
import { agentKindBadgeId, type CombinedAgentNode, type CombinedPersonNode } from '@/lib/org-combined';
import type { useOrgChart } from '@/stores/org-chart-store';

const VIEW_KEY = 'duduclaw.org-chart.view';
type View = 'combined' | 'ai';
const badgeClass = 'rounded-4xl border border-surface-border px-2 py-0.5 text-xs';

/** Nested tree with one tab stop and the WAI-ARIA tree keyboard bindings. */
function Tree({ label, children }: { label: string; children: ReactNode }) {
  const ref = useRef<HTMLUListElement>(null);
  useEffect(() => {
    const items = ref.current?.querySelectorAll<HTMLElement>('[role="treeitem"]');
    if (items?.length && !Array.from(items).some(item => item.tabIndex === 0)) items[0].tabIndex = 0;
  });
  return <ul ref={ref} role="tree" aria-label={label} className="space-y-3"
    onFocusCapture={event => {
      if (event.target.getAttribute('role') !== 'treeitem') return;
      ref.current?.querySelectorAll<HTMLElement>('[role="treeitem"]').forEach(item => { item.tabIndex = item === event.target ? 0 : -1; });
    }} onKeyDown={event => {
      if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) return;
      const items = Array.from(ref.current?.querySelectorAll<HTMLElement>('[role="treeitem"]') ?? []);
      const index = items.indexOf(event.target as HTMLElement);
      if (index < 0) return;
      event.preventDefault();
      const next = event.key === 'Home' ? 0 : event.key === 'End' ? items.length - 1 : Math.max(0, Math.min(items.length - 1, index + (event.key === 'ArrowDown' ? 1 : -1)));
      items[next]?.focus();
    }}>{children}</ul>;
}

function TreeItem({ label, stub, row, children, ownedAgents, onSelect, drag }: {
  label: string; stub?: boolean; row: ReactNode; children?: ReactNode; ownedAgents?: ReactNode; onSelect?: () => void;
  drag?: { onDragStart?: (event: DragEvent<HTMLDivElement>) => void; onDragOver?: (event: DragEvent<HTMLDivElement>) => void; onDrop?: (event: DragEvent<HTMLDivElement>) => void };
}) {
  const [open, setOpen] = useState(true);
  const expandable = !!children || !!ownedAgents;
  function onKeyDown(event: KeyboardEvent<HTMLLIElement>) {
    if (event.target !== event.currentTarget) return;
    if (event.key === 'ArrowRight') {
      event.preventDefault();
      if (!open) setOpen(true);
      else event.currentTarget.querySelector<HTMLElement>('[role="group"] > [role="treeitem"]')?.focus();
    } else if (event.key === 'ArrowLeft') {
      event.preventDefault();
      if (expandable && open) setOpen(false);
      else event.currentTarget.parentElement?.closest<HTMLElement>('[role="treeitem"]')?.focus();
    } else if (event.key === 'Enter' || event.key === ' ') {
      event.preventDefault();
      if (onSelect && !stub) onSelect();
      else if (expandable) setOpen(!open);
    }
  }
  return <li role="treeitem" aria-label={label} aria-expanded={expandable ? open : undefined}
    tabIndex={-1} onKeyDown={onKeyDown} className="min-w-0 rounded-xl outline-none focus-visible:ring-2 focus-visible:ring-ring">
    <div draggable={!!drag?.onDragStart} {...drag} className={`min-w-0 rounded-xl border p-2 text-sm ${stub ? 'border-dashed border-input text-muted-foreground' : 'border-surface-border bg-surface'}`}>
      <div className="flex min-h-11 min-w-0 items-center gap-2">
      {expandable && <button type="button" tabIndex={-1} aria-label={label} aria-expanded={open}
        className="flex min-h-11 min-w-11 items-center justify-center rounded-lg hover:bg-surface-hover"
        onClick={() => setOpen(!open)}>{open ? <ChevronDown className="size-4" /> : <ChevronRight className="size-4" />}</button>}
      {onSelect && !stub ? <button type="button" tabIndex={-1} onClick={onSelect}
        className="flex min-h-11 min-w-0 flex-1 flex-wrap items-center gap-2 rounded-lg text-left hover:bg-surface-hover">{row}</button>
        : <div className="flex min-w-0 flex-1 flex-wrap items-center gap-2">{row}</div>}
      </div>
      {ownedAgents && open && <ul role="group" className="mt-2 space-y-2">{ownedAgents}</ul>}
    </div>
    {children && open && <ul role="group" className="mt-2 space-y-2 sm:ml-3 sm:border-l sm:border-surface-border sm:pl-3">{children}</ul>}
  </li>;
}

export function CombinedOrgChart({ directory, onAgentClick, onReparent, pendingNames, selectedName, onPersonSelect }: {
  directory: ReturnType<typeof useOrgChart>;
  onAgentClick?: (name: string) => boolean;
  onReparent?: (name: string, manager: string) => void;
  pendingNames?: ReadonlySet<string>;
  selectedName?: string;
  onPersonSelect?: () => void;
}) {
  const intl = useIntl();
  const navigate = useNavigate();
  const isAdmin = useAuthStore(s => s.user?.role === 'admin');
  const dropNonce = useRef(0);
  const [selectedReadOnly, setSelectedReadOnly] = useState<ChartAgent | null>(null);
  const selectedAllowed = useAgentGrantPresent(selectedReadOnly?.name);
  const message = (id: string) => intl.formatMessage({ id });
  const { setPanel, clearPanel, setSheetOpen } = usePanel();
  const [view, setView] = useState<View>(() => {
    try { return localStorage.getItem(VIEW_KEY) === 'ai' ? 'ai' : 'combined'; } catch { return 'combined'; }
  });
  const { data, tree, status, error, refresh } = directory;
  // Scope changes and refreshes must not leave an old person's information open.
  useEffect(() => { setSelectedReadOnly(null); clearPanel(); setSheetOpen(false); }, [data, clearPanel, setSheetOpen]);
  useEffect(() => {
    if (!selectedReadOnly) return;
    setPanel({ title: selectedReadOnly.display_name || selectedReadOnly.name,
      content: <OrgNodePanel agent={selectedReadOnly} readOnly onOpenDetail={selectedAllowed ? () => {
        if (!canSelectAgent(selectedReadOnly.name)) return;
        clearPanel();
        navigate(`/agents/${encodeURIComponent(selectedReadOnly.name)}`);
      } : undefined} /> });
  }, [selectedReadOnly, selectedAllowed, setPanel, clearPanel, navigate]);
  const changeView = (next: View) => {
    setSelectedReadOnly(null);
    setView(next);
    clearPanel();
    setSheetOpen(false);
    try { localStorage.setItem(VIEW_KEY, next); } catch { /* Storage may be disabled. */ }
  };
  function selectPerson(person: ChartPerson, draft?: PersonPlacementDraft) {
    if (!data) return;
    onPersonSelect?.();
    setSelectedReadOnly(null);
    setPanel({ title: person.display_name, content: <PersonPlacementPanel
      key={`${person.id}:${draft?.nonce ?? 0}`} person={person} chart={data} draft={draft}
      onChanged={() => { clearPanel(); setSheetOpen(false); void refresh(); }} /> });
    setSheetOpen(true);
  }
  function startDrag(event: DragEvent<HTMLDivElement>, kind: 'person' | 'agent', id: string) {
    event.stopPropagation();
    event.dataTransfer.setData(`application/x-duduclaw-${kind}`, id);
    event.dataTransfer.effectAllowed = 'move';
  }
  function dropOnPerson(event: DragEvent<HTMLDivElement>, person: ChartPerson) {
    event.preventDefault();
    event.stopPropagation();
    if (event.dataTransfer.getData('application/x-duduclaw-agent')) {
      toast.info(message('org.personEdit.aiDrop'));
      return;
    }
    if (!isAdmin || useAuthStore.getState().user?.role !== 'admin') return;
    const source = data?.people.find(p => p.id === event.dataTransfer.getData('application/x-duduclaw-person'));
    if (!source || source.id === person.id) return;
    selectPerson(source, { manager: person.id, nonce: ++dropNonce.current });
  }
  function selectAgent(agent: ChartAgent) {
    if (onAgentClick && canSelectAgent(agent.name)) {
      setSelectedReadOnly(null);
      if (onAgentClick(agent.name)) return;
    }
    setSelectedReadOnly(agent);
    setSheetOpen(true);
  }
  function renderAgent(node: CombinedAgentNode): ReactNode {
    const agent = node.agent;
    const full = 'kind' in agent ? agent : null;
    const name = full?.display_name || agent.name;
    const responsible = full?.responsible_user_ids.map(id => [...(data?.people ?? []), ...(data?.people_stubs ?? [])].find(p => p.id === id)?.display_name).filter(Boolean).join(', ');
    return <TreeItem key={agent.name} label={name} stub={node.stub}
      onSelect={full ? () => selectAgent(full) : undefined}
      drag={full && onReparent && canSelectAgent(full.name) ? {
        onDragStart: event => startDrag(event, 'agent', full.name),
        onDragOver: event => { if (event.dataTransfer.types.includes('application/x-duduclaw-agent')) { event.preventDefault(); event.stopPropagation(); } },
        onDrop: event => {
          event.preventDefault(); event.stopPropagation();
          const source = event.dataTransfer.getData('application/x-duduclaw-agent');
          if (source !== full.name && data?.agents.some(a => a.name === source) && canSelectAgent(source)) onReparent(source, full.name);
        },
      } : undefined}
      row={<><Bot aria-hidden="true" className="size-4 shrink-0 text-brand" /><span className="min-w-0 break-words">{name}</span>
        <span className={badgeClass}>{full ? message(agentKindBadgeId(full.kind)) : agent.role}</span>
        {responsible && <span className="text-xs text-muted-foreground">{intl.formatMessage({ id: 'org.combined.responsible' }, { name: responsible })}</span>}</>}>
      {node.reports.length > 0 ? node.reports.map(renderAgent) : undefined}
    </TreeItem>;
  }
  function renderPerson(node: CombinedPersonNode): ReactNode {
    const person = node.person;
    return <TreeItem key={person.id} label={person.display_name} stub={node.stub}
      ownedAgents={node.agents.length > 0 ? node.agents.map(renderAgent) : undefined}
      onSelect={'department' in person && !node.stub ? () => selectPerson(person) : undefined}
      drag={'department' in person && !node.stub ? {
        onDragStart: isAdmin ? event => startDrag(event, 'person', person.id) : undefined,
        onDragOver: event => {
          if ((isAdmin && event.dataTransfer.types.includes('application/x-duduclaw-person')) || event.dataTransfer.types.includes('application/x-duduclaw-agent')) {
            event.preventDefault(); event.stopPropagation();
          }
        },
        onDrop: event => dropOnPerson(event, person),
      } : undefined}
      row={<><UserRound aria-hidden="true" className="size-4 shrink-0" /><span className="min-w-0 break-words">{person.display_name}</span>
        <span className={badgeClass}>{message(`users.org.role.${person.role}`)}</span></>}>
      {node.reports.length > 0 ? node.reports.map(renderPerson) : undefined}
    </TreeItem>;
  }
  const zone = (name: string, content: ReactNode) => <details key={name} open className="min-w-0 rounded-xl border border-surface-border bg-muted/50 p-3 sm:p-4">
    <summary className="mb-3 min-h-11 cursor-pointer content-center break-words text-sm font-medium focus-visible:outline-ring">{name}</summary>
    <Tree label={name}>{content}</Tree>
  </details>;
  return <div className="min-w-0 space-y-4">
    <fieldset className="min-w-0">
      <legend className="sr-only">{message('org.combined.view')}</legend>
      <div role="radiogroup" aria-label={message('org.combined.view')} className="inline-flex max-w-full flex-wrap gap-1 rounded-lg bg-muted p-1">
        {(['combined', 'ai'] as const).map(value => <label key={value} className={`flex min-h-11 cursor-pointer items-center rounded-lg px-3 text-sm has-focus-visible:ring-2 has-focus-visible:ring-ring ${view === value ? 'bg-surface text-foreground shadow-[var(--surface-shadow)]' : 'text-muted-foreground'}`}>
          <input className="sr-only" type="radio" name="org-chart-view" value={value} checked={view === value} onChange={() => changeView(value)} />
          {message(`org.combined.view.${value}`)}
        </label>)}
      </div>
    </fieldset>
    {data && <p className="text-sm text-muted-foreground" role="status">{!data.scope_valid ? message('org.combined.scopeFallback') : intl.formatMessage({ id: 'org.combined.scope' }, { scope: message(`org.combined.scope.${data.scope}`) })}</p>}
    {status === 'idle' || status === 'loading' ? <CollectionPageState state="loading" title={message('org.combined.loading')} />
      : status === 'too_large' ? <CollectionPageState state="empty" icon={Users} title={message('org.combined.tooLarge')} />
      : status === 'error' ? <ErrorState icon={Users} error={error} onRetry={() => void refresh()} />
      : data && tree ? <>
        {data.scope === 'own' && <div className="rounded-xl border border-surface-border bg-muted/50 p-4 text-sm">{message('org.combined.ownOnly')}</div>}
        {data.people.length === 0 && data.agents.length === 0 && data.people_stubs.length === 0 && data.agent_stubs.length === 0
          ? <CollectionPageState state="empty" icon={Users} title={message('org.combined.empty')} />
          : view === 'ai' ? <>
            {data.agents.length === 0 && data.agent_stubs.length === 0 ? <CollectionPageState state="empty" icon={Bot} title={message('org.combined.noAI')} /> : <>
              <div role="img" aria-label={message('org.combined.aiDiagram')} className="overflow-hidden rounded-xl border border-surface-border bg-surface p-2">
                <OrgChart agents={aiAgents(data)} onNodeClick={name => { const agent = data.agents.find(a => a.name === name); if (agent) selectAgent(agent); }}
                  onReparent={onReparent ? (name, manager) => { if (data.agents.some(a => a.name === name) && data.agents.some(a => a.name === manager)) onReparent(name, manager); } : undefined}
                  pendingNames={pendingNames} selectedName={selectedName} labels={{
                    main: message('orgchart.legend.main'), specialist: message('orgchart.legend.specialist'), worker: message('orgchart.legend.worker'), zoom: message('orgchart.zoom'),
                    pending: message('orgEdit.status.pending'), dropHint: manager => intl.formatMessage({ id: 'orgEdit.dropHint' }, { manager }),
                  }} />
              </div>
              <details className="rounded-xl border border-surface-border p-4"><summary className="min-h-11 cursor-pointer text-sm">{message('org.combined.textAlternative')}</summary>
                <ul className="space-y-2 text-sm">{aiAgents(data).map(a => <li key={a.name}>{a.display_name || a.name}{a.reports_to ? ` — ${intl.formatMessage({ id: 'org.combined.reportsTo' }, { name: aiAgents(data).find(p => p.name === a.reports_to)?.display_name || a.reports_to })}` : ''}</li>)}</ul>
              </details>
            </>}
          </> : <div className="grid min-w-0 grid-cols-1 items-start gap-4 lg:grid-cols-2">
            {tree.departments.map(d => zone(d.name, d.people.map(renderPerson)))}
            {tree.unassigned.length > 0 && zone(message('org.combined.unassigned'), tree.unassigned.map(renderPerson))}
            {tree.sharedAgents.length > 0 && zone(message('org.combined.sharedAgents'), tree.sharedAgents.map(renderAgent))}
          </div>}
      </> : null}
  </div>;
}

function aiAgents(data: OrgChartResult): OrgChartAgent[] {
  return [...data.agents, ...data.agent_stubs.map(a => ({ ...a, display_name: a.name }))];
}
