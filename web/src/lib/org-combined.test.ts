import { describe, expect, it } from 'vitest';
import type { OrgChartResult, ChartPerson, ChartAgent } from './api';
import { buildCombinedOrgTree, agentKindBadgeId, type CombinedPersonNode, type CombinedAgentNode } from './org-combined';
import { MAX_ORG_DEPTH } from './org-tree';

const person = (id: string, extra: Partial<ChartPerson> = {}): ChartPerson => ({
  id, display_name: id, role: 'employee', department: 'sales', manager_id: null, is_self: false, ...extra,
});
const agent = (name: string, extra: Partial<ChartAgent> = {}): ChartAgent => ({
  name, role: 'specialist', display_name: name, department: '', status: 'active', icon: '',
  reports_to: '', kind: 'shared', responsible_user_ids: [], ...extra,
});
const chart = (extra: Partial<OrgChartResult> = {}): OrgChartResult => ({
  scope: 'own', scope_valid: true, departments: [{ name: 'sales' }],
  people: [], people_stubs: [], agents: [], agent_stubs: [], ...extra,
});
function peopleIds(nodes: CombinedPersonNode[]): string[] {
  return nodes.flatMap(n => [n.person.id, ...peopleIds(n.reports)]);
}
function agentNames(nodes: CombinedAgentNode[]): string[] {
  return nodes.flatMap(n => [n.agent.name, ...agentNames(n.reports)]);
}

describe('buildCombinedOrgTree', () => {
  it('keeps an empty response empty and own-only single people visible', () => {
    expect(buildCombinedOrgTree(chart()).departments).toEqual([]);
    const tree = buildCombinedOrgTree(chart({ people: [person('me', { is_self: true })] }));
    expect(tree.departments[0].people[0].person).toMatchObject({ id: 'me', is_self: true });
  });
  it('groups exact department names and sends absent/unknown departments to unassigned', () => {
    const tree = buildCombinedOrgTree(chart({ people: [person('a'), person('b', { department: null }), person('c', { department: 'other' })] }));
    expect(peopleIds(tree.departments[0].people)).toEqual(['a']);
    expect(peopleIds(tree.unassigned)).toEqual(['b', 'c']);
  });
  it('keeps cross-department people in their own group without inventing parent metadata', () => {
    const tree = buildCombinedOrgTree(chart({ departments: [{ name: 'sales' }, { name: 'ops' }], people: [person('boss', { role: 'manager' }), person('child', { department: 'ops', manager_id: 'boss' })] }));
    expect(tree.departments.map(d => peopleIds(d.people))).toEqual([['boss'], ['child']]);
  });
  it('marks ancestor stubs and never attaches owned AI to a stub', () => {
    const tree = buildCombinedOrgTree(chart({ people: [person('me', { manager_id: 'boss' })], people_stubs: [{ id: 'boss', display_name: 'Boss', role: 'manager' }], agents: [agent('hidden-owner', { kind: 'personal', owner_user_id: 'boss' })], agent_stubs: [{ name: 'root', role: 'main' }] }));
    expect(tree.departments[0].people[0]).toMatchObject({ stub: true, reports: [{ stub: false, person: { id: 'me' } }] });
    expect(tree.sharedAgents.find(n => n.agent.name === 'root')?.stub).toBe(true);
    expect(agentNames(tree.sharedAgents)).toContain('hidden-owner');
  });
  it('places avatar, personal and self-created AI under visible owners; shared responsibility is only a label', () => {
    const agents = ['avatar', 'personal', 'self_created'].map(kind => agent(kind, { kind: kind as ChartAgent['kind'], owner_user_id: 'me' }));
    agents.push(agent('shared', { responsible_user_ids: ['me'] }), agent('report', { reports_to: 'shared' }));
    const tree = buildCombinedOrgTree(chart({ people: [person('me')], agents }));
    expect(tree.departments[0].people[0].agents.map(n => n.agent.name)).toEqual(['avatar', 'personal', 'self_created']);
    expect(agentNames(tree.sharedAgents)).toEqual(['shared', 'report']);
  });
  it('preserves every node with cycles, self loops and missing parents', () => {
    const tree = buildCombinedOrgTree(chart({ people: [person('a', { manager_id: 'b' }), person('b', { manager_id: 'a' }), person('c', { manager_id: 'missing' }), person('d', { manager_id: 'd' })], agents: [agent('a', { reports_to: 'b' }), agent('b', { reports_to: 'a' }), agent('c', { reports_to: 'missing' }), agent('d', { reports_to: 'd' })] }));
    expect(peopleIds(tree.departments[0].people).sort()).toEqual(['a', 'b', 'c', 'd']);
    expect(agentNames(tree.sharedAgents).sort()).toEqual(['a', 'b', 'c', 'd']);
  });
  it('bounds depth and retains overflow nodes', () => {
    const count = 30;
    const tree = buildCombinedOrgTree(chart({ people: Array.from({ length: count }, (_, i) => person(`${i}`, { manager_id: i ? `${i - 1}` : null })), agents: Array.from({ length: count }, (_, i) => agent(`${i}`, { reports_to: i ? `${i - 1}` : '' })) }));
    const personDepth = (ns: CombinedPersonNode[]): number => ns.length ? 1 + Math.max(...ns.map(n => personDepth(n.reports))) : 0;
    const aiDepth = (ns: CombinedAgentNode[]): number => ns.length ? 1 + Math.max(...ns.map(n => aiDepth(n.reports))) : 0;
    expect(peopleIds(tree.departments[0].people)).toHaveLength(count);
    expect(agentNames(tree.sharedAgents)).toHaveLength(count);
    expect(personDepth(tree.departments[0].people)).toBeLessThanOrEqual(MAX_ORG_DEPTH);
    expect(aiDepth(tree.sharedAgents)).toBeLessThanOrEqual(MAX_ORG_DEPTH);
  });
  it.each(['avatar', 'personal', 'self_created', 'shared'] as const)('maps %s to a translated badge', kind => {
    expect(agentKindBadgeId(kind)).toBe(`org.combined.kind.${kind}`);
  });
});
