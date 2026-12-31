import type { ActionRule, ActionVerdict, ToolEffect, ThirdPartyPermissionRows, ThirdPartyPermissionRow } from '@/lib/api';
import { ACTION_VERDICTS, TOOL_EFFECTS } from './actionRules';
import { entryMatches, isProtectedEntry } from './toolPermissionModel';

/** RPC payloads may come from older gateways. Reject incomplete rows before
 * rendering or replaying edits; missing company flags must never enable tools. */
export function parsePermissionRows(raw: unknown): ThirdPartyPermissionRows {
  if (!raw || typeof raw !== 'object' || !('rows' in raw) || !Array.isArray(raw.rows)) {
    throw new Error('Invalid third-party permission rows');
  }
  const rows = raw.rows.map((value: unknown): ThirdPartyPermissionRow => {
    if (!value || typeof value !== 'object') throw new Error('Invalid third-party permission row');
    const row = value as ThirdPartyPermissionRow;
    if (typeof row.server !== 'string' || !/^[A-Za-z0-9_-]+$/.test(row.server)
      || typeof row.placeholder !== 'boolean'
      || (row.placeholder ? row.tool !== null : typeof row.tool !== 'string' || !row.tool)
      || (!row.placeholder && !TOOL_EFFECTS.includes(row.effect as ToolEffect))
      || !ACTION_VERDICTS.includes(row.verdict)
      || !['company_disabled', 'company_unreadable', 'fingerprint', 'rule_tool_exact',
        'rule_tool_wildcard', 'rule_effect', 'default_ask', 'none'].includes(row.reason)
      || typeof row.editable_use !== 'boolean' || typeof row.editable_ask !== 'boolean'
      || (row.default_policy != null && !['legacy', 'allow', 'ask_all'].includes(row.default_policy))) {
      throw new Error('Invalid third-party permission row');
    }
    return { ...row, description: typeof row.description === 'string' ? row.description : '',
      default_policy: row.default_policy ?? 'ask_all' };
  });
  const company = 'builtin_company_state' in raw && raw.builtin_company_state
    && typeof raw.builtin_company_state === 'object' ? raw.builtin_company_state : {};
  return { rows, builtin_company_state: {
    google_workspace: 'google_workspace' in company && company.google_workspace === true,
    github: 'github' in company && company.github === true,
  } };
}

export type RuleReason = 'rule_tool_exact' | 'rule_tool_wildcard' | 'rule_effect' | 'malformed' | 'none';
export interface Resolution {
  /** null means this layer has no verdict, before the server default. */
  decision: ActionVerdict | null;
  locked: boolean;
  reason: RuleReason;
}

function token(value: unknown): string {
  return typeof value === 'string' ? value.trim().replace(/[A-Z]/g, (c) => c.toLowerCase()) : '';
}

function normalizeTool(tool: string): string {
  const t = tool.trim();
  const dot = t.indexOf('.');
  return !t.startsWith('mcp__') && dot > 0 && dot < t.length - 1
    ? `mcp__${t.slice(0, dot)}__${t.slice(dot + 1)}` : t;
}

function parseRule(raw: unknown): ActionRule | undefined {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return;
  const r = raw as Record<string, unknown>;
  if (Object.keys(r).some((k) => !['tool', 'effect', 'verdict'].includes(k))) return;
  const verdict = token(r.verdict) as ActionVerdict;
  if (!ACTION_VERDICTS.includes(verdict)) return;
  if ('tool' in r && !('effect' in r) && typeof r.tool === 'string' && r.tool.trim()) {
    return { tool: normalizeTool(r.tool), verdict };
  }
  const effect = token(r.effect) as ToolEffect;
  if ('effect' in r && !('tool' in r) && TOOL_EFFECTS.includes(effect)) return { effect, verdict };
}

const rank = (v: ActionVerdict | null) => v === null ? -1 : ACTION_VERDICTS.indexOf(v);

/** Mirrors ActionRules::resolve, including malformed input and tool-over-effect precedence.
 * locked identifies a winning rule the table cannot remove (not the use-OFF action).
 * A malformed side-effect floor has its own reason, since it cannot be edited here.
 */
export function resolve(tool: string, effect: ToolEffect, raw: unknown): Resolution {
  const parsed = Array.isArray(raw) ? raw.map(parseRule) : [];
  const malformed = !Array.isArray(raw) || parsed.some((r) => !r);
  const rules = parsed.filter((r): r is ActionRule => !!r);
  const tools = rules.filter((r) => r.tool !== undefined && entryMatches(r.tool, tool));
  const hits = tools.length ? tools : rules.filter((r) => r.effect === effect);
  let decision: ActionVerdict | null = null;
  for (const r of hits) if (rank(r.verdict) > rank(decision)) decision = r.verdict;
  if (malformed && effect !== 'read' && effect !== 'draft' && rank(decision) < rank('ask')) {
    return { decision: 'ask', locked: true, reason: 'malformed' };
  }
  const winners = hits.filter((r) => r.verdict === decision);
  const reason: RuleReason = !winners.length ? 'none' : !tools.length ? 'rule_effect'
    : winners.some((r) => isProtectedEntry(r.tool!)) ? 'rule_tool_wildcard' : 'rule_tool_exact';
  return { decision, locked: reason === 'rule_effect' || reason === 'rule_tool_wildcard', reason };
}

export type CompanyBlock = 'company_disabled' | 'company_unreadable' | 'fingerprint';
export interface ThirdPartyTool {
  /** Full identity: mcp__<server>__<tool>. */
  tool: string;
  effect: ToolEffect;
  defaultPolicy?: 'legacy' | 'allow' | 'ask_all';
  companyBlock?: CompanyBlock;
}
export interface ThirdPartyRowState {
  decision: ActionVerdict;
  allowed: boolean;
  approval: boolean;
  reason: RuleReason | CompanyBlock | 'default_ask';
  editableUse: boolean;
  editableAsk: boolean;
}
export interface RuleChange {
  rules: readonly unknown[];
  locked: boolean;
}

const requiresDefaultApproval = (row: ThirdPartyTool) => (row.defaultPolicy ?? 'ask_all') === 'ask_all';

function effective(row: ThirdPartyTool, rules: unknown): ActionVerdict {
  return row.companyBlock ? 'block' : resolve(row.tool, row.effect, rules).decision
    ?? (requiresDefaultApproval(row) ? 'ask' : 'allow');
}

/** Only exact tool entries are added/deleted. Thus all other tool identities,
 * including tools absent from a stale snapshot, retain their verdicts.
 * The target may be relaxed only by deleting its exact rule or overriding default_ask.
 */
export function setPermission(
  row: ThirdPartyTool,
  rules: readonly unknown[],
  field: 'use' | 'ask',
  checked: boolean,
): RuleChange {
  const refuse = (): RuleChange => ({ rules, locked: true });
  if (row.companyBlock || rules.some((r) => !parseRule(r))) return refuse();
  // Qualifiers, globs and server-only references must never be write targets.
  if (!/^mcp__[A-Za-z0-9_-]+__[A-Za-z0-9_.-]+$/.test(row.tool)) return refuse();
  const before = effective(row, rules);
  const current = field === 'use' ? before !== 'block' : before === 'ask';
  if (current === checked) return { rules, locked: false };
  const resolution = resolve(row.tool, row.effect, rules);
  const exact = (raw: unknown, verdict: ActionVerdict) => {
    const r = parseRule(raw)!;
    return r.verdict === verdict && r.tool !== undefined && !isProtectedEntry(r.tool)
      && entryMatches(r.tool, row.tool);
  };
  let next: readonly unknown[];
  if (field === 'use') {
    next = checked ? rules.filter((r) => !exact(r, 'block'))
      : [...rules, { tool: row.tool, verdict: 'block' }];
  } else if (checked) {
    if (before === 'block') return refuse();
    next = [...rules, { tool: row.tool, verdict: 'ask' }];
  } else if (requiresDefaultApproval(row) && resolution.decision === null) {
    next = [...rules, { tool: row.tool, verdict: 'allow' }];
  } else {
    next = rules.filter((r) => !exact(r, 'ask'));
  }
  const after = effective(row, next);
  const effectDecision = resolve(row.tool, row.effect, rules.filter((r) => parseRule(r)?.effect !== undefined)).decision;
  if (rank(after) < rank(before) && rank(effectDecision) > rank(after)) return refuse();
  const desiredMatches = field === 'use' ? (checked ? after !== 'block' : after === 'block')
    : after === (checked ? 'ask' : 'allow');
  if (!desiredMatches) return refuse();
  return { rules: next, locked: false };
}

export function rowState(row: ThirdPartyTool, rules: readonly unknown[]): ThirdPartyRowState {
  const result = resolve(row.tool, row.effect, rules);
  const decision = effective(row, rules);
  return {
    decision, allowed: decision !== 'block', approval: decision === 'ask',
    reason: row.companyBlock ?? (result.decision === null && requiresDefaultApproval(row)
      ? 'default_ask' : result.reason),
    editableUse: !setPermission(row, rules, 'use', decision === 'block').locked,
    editableAsk: decision !== 'block' && !setPermission(row, rules, 'ask', decision !== 'ask').locked,
  };
}

/** A server with no snapshot can only be narrowed as a whole. Never remove or
 * expand existing rules, including rules for tools not yet discovered. */
export function blockServer(server: string, rules: readonly ActionRule[]): ActionRule[] {
  if (!/^[A-Za-z0-9_-]+$/.test(server)) return [...rules];
  const tool = `mcp__${server}__*`;
  if (rules.some((r) => r.tool === tool && r.verdict === 'block')) return [...rules];
  return [...rules, { tool, verdict: 'block' }];
}

/** Apply a target 3-state verdict (`allow` / `ask` / `block`) to a third-party
 *  tool while enforcing server `editable_use` / `editable_ask` flags and
 *  monotonic narrowing. Returns `{ locked: true }` if the transition is refused. */
export function applyThirdPartyMode(
  model: ThirdPartyTool,
  rules: readonly unknown[],
  serverFlags: { editableUse: boolean; editableAsk: boolean },
  target: ActionVerdict,
): RuleChange {
  const current = rowState(model, rules);
  if (target === current.decision) return { rules, locked: false };
  if (model.companyBlock) return { rules, locked: true };

  if (target === 'block') {
    if (!serverFlags.editableUse) return { rules, locked: true };
    return setPermission(model, rules, 'use', false);
  }

  let working = rules;
  if (current.decision === 'block') {
    if (!serverFlags.editableUse) return { rules, locked: true };
    const unblocked = setPermission(model, working, 'use', true);
    if (unblocked.locked) return { rules, locked: true };
    working = unblocked.rules;
  }

  const afterUnblock = rowState(model, working).decision;
  if (afterUnblock === target) return { rules: working, locked: false };
  if (!serverFlags.editableAsk) return { rules, locked: true };
  return setPermission(model, working, 'ask', target === 'ask');
}

export function isTableManagedRule(rule: ActionRule): boolean {
  return !!rule.tool && /^mcp__(?!duduclaw__)[A-Za-z0-9_-]+__[A-Za-z0-9_.-]+$/.test(rule.tool);
}
