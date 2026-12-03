import type { ChartAgent, ChartAgentKind, ChartAgentStub, ChartPerson, ChartPersonStub, OrgChartResult } from './api';
import { buildOrgTree, MAX_ORG_DEPTH, type OrgNode } from './org-tree';

export interface CombinedAgentNode {
  agent: ChartAgent | ChartAgentStub;
  stub: boolean;
  reports: CombinedAgentNode[];
}
export interface CombinedPersonNode {
  person: ChartPerson | ChartPersonStub;
  stub: boolean;
  reports: CombinedPersonNode[];
  agents: CombinedAgentNode[];
}
export interface CombinedOrgTree {
  departments: { name: string; people: CombinedPersonNode[] }[];
  unassigned: CombinedPersonNode[];
  /** Includes visible owned AI whose owner is outside the full people projection. */
  sharedAgents: CombinedAgentNode[];
}

export function agentKindBadgeId(kind: ChartAgentKind): string {
  return `org.combined.kind.${kind}`;
}

/** Bounded AI forest: cycles and overflow become additional roots, never disappear. */
function agentForest(nodes: CombinedAgentNode[]): CombinedAgentNode[] {
  const byName = new Map(nodes.map(n => [n.agent.name, n]));
  const children = new Map<string, CombinedAgentNode[]>();
  const parent = (n: CombinedAgentNode) => 'reports_to' in n.agent ? n.agent.reports_to : undefined;
  for (const node of nodes) {
    const name = parent(node);
    if (!name || name === node.agent.name || !byName.has(name)) continue;
    const list = children.get(name) ?? [];
    list.push(node);
    children.set(name, list);
  }
  const placed = new Set<string>();
  const grow = (node: CombinedAgentNode, depth: number): CombinedAgentNode => {
    placed.add(node.agent.name);
    const reports: CombinedAgentNode[] = [];
    if (depth < MAX_ORG_DEPTH) {
      for (const child of children.get(node.agent.name) ?? []) {
        if (!placed.has(child.agent.name)) reports.push(grow(child, depth + 1));
      }
    }
    return { ...node, reports };
  };
  const roots: CombinedAgentNode[] = [];
  for (const node of nodes) {
    const name = parent(node);
    if ((!name || name === node.agent.name || !byName.has(name)) && !placed.has(node.agent.name)) roots.push(grow(node, 1));
  }
  for (const node of nodes) if (!placed.has(node.agent.name)) roots.push(grow(node, 1));
  return roots;
}

type PersonRow = {
  id: string;
  role: string;
  manager_user_id?: string | null;
  node: CombinedPersonNode;
};

/**
 * Department boundaries take precedence over reporting lines. Only actual ancestor
 * stubs may repeat across departments; full people and AI appear exactly once.
 * No relationship or owner is inferred from labels, bindings or hidden metadata.
 */
export function buildCombinedOrgTree(chart: OrgChartResult): CombinedOrgTree {
  const people = new Map(chart.people.map(p => [p.id, p]));
  const stubs = new Map(chart.people_stubs.filter(p => !people.has(p.id)).map(p => [p.id, p]));
  const owned = new Map<string, CombinedAgentNode[]>();
  const shared: CombinedAgentNode[] = [];
  const fullAgents = new Map(chart.agents.map(a => [a.name, a]));
  for (const agent of fullAgents.values()) {
    const node: CombinedAgentNode = { agent, stub: false, reports: [] };
    if (agent.kind !== 'shared' && agent.owner_user_id && people.has(agent.owner_user_id)) {
      const list = owned.get(agent.owner_user_id) ?? [];
      list.push(node);
      owned.set(agent.owner_user_id, list);
    } else shared.push(node);
  }
  for (const agent of new Map(chart.agent_stubs.map(a => [a.name, a])).values()) {
    if (!fullAgents.has(agent.name)) shared.push({ agent, stub: true, reports: [] });
  }
  const groups = new Map<string | null, ChartPerson[]>();
  for (const d of chart.departments) if (d.name && !groups.has(d.name)) groups.set(d.name, []);
  groups.set(null, []);
  for (const person of people.values()) {
    const key = person.department && groups.has(person.department) ? person.department : null;
    groups.get(key)!.push(person);
  }
  const usedStubs = new Set<string>();
  const forest = (members: ChartPerson[]): CombinedPersonNode[] => {
    const rows: PersonRow[] = members.map(person => ({ id: person.id, role: person.role,
      manager_user_id: person.manager_id,
      node: { person, stub: false, reports: [], agents: agentForest(owned.get(person.id) ?? []) },
    }));
    const localStubs = new Set<string>();
    for (const person of members) {
      const stub = person.manager_id ? stubs.get(person.manager_id) : undefined;
      if (!stub || localStubs.has(stub.id)) continue;
      localStubs.add(stub.id);
      usedStubs.add(stub.id);
      rows.push({ id: stub.id, role: stub.role, node: { person: stub, stub: true, reports: [], agents: [] } });
    }
    const tree = buildOrgTree(rows);
    const convert = (n: OrgNode<PersonRow>): CombinedPersonNode => ({ ...n.person.node, reports: n.reports.map(convert) });
    return [...tree.roots.map(convert), ...tree.unassigned.map(p => p.node)];
  };
  const departments: CombinedOrgTree['departments'] = [];
  for (const [name, members] of groups) {
    if (name !== null && members.length) departments.push({ name, people: forest(members) });
  }
  const unassigned = forest(groups.get(null)!);
  for (const stub of stubs.values()) {
    if (!usedStubs.has(stub.id)) unassigned.push({ person: stub, stub: true, reports: [], agents: [] });
  }
  return { departments, unassigned, sharedAgents: agentForest(shared) };
}
