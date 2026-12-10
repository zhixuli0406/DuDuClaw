import { describe, expect, it } from 'vitest';
import type { ToolEffect } from '@/lib/api';
import cases from '../../../../crates/duduclaw-core/tests/fixtures/action_rules_resolve_cases.json';
import { resolve, rowState, setPermission, blockServer, isTableManagedRule, parsePermissionRows, type ThirdPartyTool } from './thirdPartyPermissionModel';

const row: ThirdPartyTool = { tool: 'mcp__crm__put', effect: 'modify', defaultPolicy: 'legacy' };

describe('shared ActionRules resolution fixture', () => {
  for (const c of cases) {
    it(c.name, () => {
      expect(resolve(c.tool, c.effect as ToolEffect, c.rules)).toEqual({
        decision: c.decision, locked: c.locked, reason: c.reason,
      });
    });
  }
});

describe('third-party permission writes', () => {
  it('requires approval when the default policy is missing', () => {
    const incomplete = { ...row, defaultPolicy: undefined };
    expect(rowState(incomplete, [])).toMatchObject({ decision: 'ask', reason: 'default_ask' });
    expect(setPermission(incomplete, [], 'ask', false)).toEqual({
      rules: [{ tool: row.tool, verdict: 'allow' }], locked: false,
    });
  });

  it('normalizes absent company state without enabling company integrations', () => {
    expect(parsePermissionRows({ rows: [] })).toEqual({
      rows: [], builtin_company_state: { google_workspace: false, github: false },
    });
  });

  it('never_writes_rule_that_loosens_effect_block', () => {
    for (const field of ['use', 'ask'] as const) {
      for (const checked of [true, false]) {
        const rules = [{ effect: 'modify', verdict: 'block' }];
        const next = setPermission(row, rules, field, checked);
        expect(resolve(row.tool, row.effect, next.rules).decision).toBe('block');
        expect(next.rules).toEqual(rules);
      }
    }
    // Removing an exact block must not expose a looser wildcard over an effect block.
    const rules = [
      { effect: 'modify', verdict: 'block' },
      { tool: 'crm.*', verdict: 'allow' },
      { tool: row.tool, verdict: 'block' },
    ];
    expect(setPermission(row, rules, 'use', true)).toEqual({ rules, locked: true });
  });

  it('untick_use_always_appends_exact_block', () => {
    for (const rules of [[], [{ tool: 'crm.*', verdict: 'allow' }], [{ effect: 'modify', verdict: 'ask' }]]) {
      const next = setPermission(row, rules, 'use', false);
      expect(next).toEqual({ rules: [...rules, { tool: row.tool, verdict: 'block' }], locked: false });
      expect(rules).not.toContainEqual({ tool: row.tool, verdict: 'block' });
      expect(resolve(row.tool, row.effect, next.rules).decision).toBe('block');
    }
  });

  it('ask_all_untick_writes_exact_allow', () => {
    const askRow: ThirdPartyTool = { ...row, defaultPolicy: 'ask_all' };
    expect(rowState(askRow, []).reason).toBe('default_ask');
    const next = setPermission(askRow, [], 'ask', false);
    expect(next).toEqual({ rules: [{ tool: row.tool, verdict: 'allow' }], locked: false });
    expect(rowState(askRow, next.rules).decision).toBe('allow');
    // An explicit ask cannot be replaced with allow just because the default is ask_all.
    const explicit = [{ tool: row.tool, verdict: 'ask' }];
    expect(setPermission(askRow, explicit, 'ask', false)).toEqual({ rules: explicit, locked: true });
  });

  it('wildcard_rule_locks_row', () => {
    for (const tool of ['*', 'crm.*', 'mcp__crm', 'mcp__crm__pu*']) {
      const asks = [{ tool, verdict: 'ask' }];
      expect(rowState(row, asks).editableAsk).toBe(false);
      expect(setPermission(row, asks, 'ask', false)).toEqual({ rules: asks, locked: true });
      const blocks = [{ tool, verdict: 'block' }];
      expect(rowState(row, blocks).editableUse).toBe(false);
      expect(setPermission(row, blocks, 'use', true)).toEqual({ rules: blocks, locked: true });
    }
  });

  it('round trips exact rules without changing other tools or rule order', () => {
    const rules = [{ tool: 'other.put', verdict: 'ask' }, { effect: 'send', verdict: 'block' }];
    for (const field of ['use', 'ask'] as const) {
      const next = setPermission(row, rules, field, field === 'ask');
      expect(next.locked).toBe(false);
      expect(setPermission(row, next.rules, field, field === 'use').rules).toEqual(rules);
      for (const tool of ['mcp__crm__get', 'mcp__other__put', 'mcp__new__unseen']) {
        expect(resolve(tool, 'modify', next.rules)).toEqual(resolve(tool, 'modify', rules));
      }
    }
  });

  it('removes dotted exact rules and preserves unrelated entries verbatim', () => {
    const rules = [{ tool: ' crm.put ', verdict: ' BLOCK ' }, { tool: 'other.*', verdict: 'ask' }];
    expect(setPermission(row, rules, 'use', true)).toEqual({ rules: [rules[1]], locked: false });
  });

  it('locks company failures and malformed edits', () => {
    for (const companyBlock of ['company_disabled', 'company_unreadable', 'fingerprint'] as const) {
      const blocked = { ...row, companyBlock };
      expect(rowState(blocked, [])).toMatchObject({ decision: 'block', reason: companyBlock, editableUse: false, editableAsk: false });
      expect(setPermission(blocked, [], 'use', false).locked).toBe(true);
    }
    const malformed = [{ tool: row.tool, verdict: 'allow' }, 42];
    expect(setPermission(row, malformed, 'ask', false)).toEqual({ rules: malformed, locked: true });
  });

  it('locks effect asks and qualified entries rather than dropping them', () => {
    for (const rules of [[{ effect: 'modify', verdict: 'ask' }], [{ tool: `${row.tool}(x)`, verdict: 'ask' }]]) {
      expect(setPermission(row, rules, 'ask', false)).toEqual({ rules, locked: true });
    }
    expect(rowState(row, [{ effect: 'modify', verdict: 'block' }]).editableAsk).toBe(false);
  });
});


describe('table-managed rules', () => {
  it('blocks an unfetched server without touching other rules', () => {
    const rules = [{ tool: 'mcp__other__*', verdict: 'ask' as const }];
    const next = blockServer('crm', rules);
    expect(next).toEqual([...rules, { tool: 'mcp__crm__*', verdict: 'block' }]);
    expect(resolve('mcp__crm__unknown', 'modify', next).decision).toBe('block');
    expect(blockServer('crm', next)).toEqual(next);
    expect(blockServer('crm*', rules)).toEqual(rules);
    expect(rules).toHaveLength(1);
  });

  it('marks exact third-party rules without adding metadata to rules', () => {
    expect(isTableManagedRule({ tool: 'mcp__crm__put', verdict: 'block' })).toBe(true);
    expect(isTableManagedRule({ tool: 'mcp__crm__*', verdict: 'block' })).toBe(false);
    expect(isTableManagedRule({ tool: 'mcp__duduclaw__read_file', verdict: 'ask' })).toBe(false);
    expect(isTableManagedRule({ effect: 'modify', verdict: 'block' })).toBe(false);
  });
});
