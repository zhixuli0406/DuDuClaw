import { describe, it, expect } from 'vitest';
import en from '@/i18n/en.json';
import zhTW from '@/i18n/zh-TW.json';
import jaJP from '@/i18n/ja-JP.json';
import authorityFields from './__fixtures__/authority-fields.json';
import type { AgentDetail, AgentDetailV168 } from '@/lib/api';
import {
  buildUpdatePayload,
  clampInt,
  isAdminOnlyPath,
  ADMIN_ONLY_FORM_PATHS_FALLBACK,
  KV_REFUSED_SECTIONS,
  kvRowsFromTable,
  parseKvRow,
  teamRolesShareVendor,
  utilityModelMismatchesRuntime,
  runtimeTimeoutNeedsAdmin,
  permissionFormValues,
  GATED_PERMISSION_KEYS,
  type EditFormState,
  type PayloadContext,
} from './editPayload';
import {
  DEFAULT_ADVANCED,
  DEFAULT_CAPABILITIES,
  DEFAULT_EVOLUTION_ADVANCED,
  DEFAULT_ODOO,
  DEFAULT_OS_WATCH,
  DEFAULT_RESEARCH,
  DEFAULT_RUNTIME,
  DEFAULT_V168,
} from './defaults';

const CTX: PayloadContext = {
  savedCloudPreferred: 'claude-sonnet',
  savedCloudFallback: '',
  hasSavedLocal: false,
  firstCloudModel: 'claude-haiku',
};

function state(over: Partial<EditFormState> = {}): EditFormState {
  return {
    form: {
      display_name: 'Bot',
      reports_to: 'boss',
      department: 'ops',
      heartbeat_cron: '*/5 * * * *',
      preferred: 'claude-sonnet',
      fallback: '',
      local_model: '',
    },
    caps: DEFAULT_CAPABILITIES,
    osWatch: DEFAULT_OS_WATCH,
    research: DEFAULT_RESEARCH,
    runtime: DEFAULT_RUNTIME,
    evoAdv: DEFAULT_EVOLUTION_ADVANCED,
    odoo: { ...DEFAULT_ODOO, unblock_models: [], clear_api_key: false, clear_password: false },
    adv: DEFAULT_ADVANCED,
    v: DEFAULT_V168,
    ...over,
  };
}

describe('buildUpdatePayload — only dirty fields are sent', () => {
  it('writes recipient settings only when edited and treats both as admin-only', () => {
    const caps = { ...DEFAULT_CAPABILITIES, recipient_guard: 'ask' as const, recipients: ['mail:ops@example.com'] };
    expect(buildUpdatePayload(state({ caps }), new Set(), CTX).payload).toEqual({});
    expect(buildUpdatePayload(state({ caps }), new Set(['caps.recipients', 'caps.recipient_guard']), CTX).payload)
      .toEqual({ capabilities: { recipients: ['mail:ops@example.com'], recipient_guard: 'ask' } });
    expect(isAdminOnlyPath('caps.recipients')).toBe(true);
    expect(isAdminOnlyPath('caps.recipient_guard')).toBe(true);
  });

  it('sends the unlimited skill flag only when edited and keeps the numeric budget', () => {
    const edited = state({ form: { skill_budget_unlimited: true, skill_token_budget: 0 } });
    expect(buildUpdatePayload(edited, new Set(), CTX).payload).toEqual({});
    expect(buildUpdatePayload(edited, new Set(['form.skill_budget_unlimited', 'form.skill_token_budget']), CTX).payload)
      .toEqual({ skill_budget_unlimited: true, skill_token_budget: 0 });
    expect(buildUpdatePayload(state({ form: { skill_budget_unlimited: false } }), new Set(['form.skill_budget_unlimited']), CTX).payload)
      .toEqual({ skill_budget_unlimited: false });
  });

  it('sends nothing when nothing is dirty', () => {
    const r = buildUpdatePayload(state(), new Set(), CTX);
    expect(r.hasChanges).toBe(false);
    expect(r.payload).toEqual({});
  });

  it('sends the unavailable-budget policy only when edited', () => {
    const s = state({ form: { when_unavailable: 'deny' } });
    expect(buildUpdatePayload(s, new Set(), CTX).payload).toEqual({});
    expect(buildUpdatePayload(s, new Set(['form.when_unavailable']), CTX).payload).toEqual({ when_unavailable: 'deny' });
    for (const locale of [en, zhTW, jaJP]) {
      for (const suffix of ['', '.help', '.allow', '.deny']) {
        expect((locale as Record<string, string>)[`agents.edit.whenUnavailable${suffix}`]).toBeTruthy();
      }
    }
  });

  it('sends memory language only when edited and requires admin', () => {
    const s = state({ form: { memory_language: 'zh-TW' } });
    expect(buildUpdatePayload(s, new Set(), CTX).payload).toEqual({});
    expect(buildUpdatePayload(s, new Set(['form.memory_language']), CTX).payload).toEqual({ memory_language: 'zh-TW' });
    expect(isAdminOnlyPath('form.memory_language')).toBe(true);
    for (const locale of [en, zhTW, jaJP]) {
      for (const key of ['settings.general.memoryLanguage', 'settings.general.memoryLanguage.help', 'settings.general.memoryLanguage.auto']) {
        expect((locale as Record<string, string>)[key]).toBeTruthy();
      }
    }
  });

  it('sends the per-employee reply language only when edited ("" clears = inherit global)', () => {
    const s = state({ form: { reply_language: 'zh-TW' } });
    expect(buildUpdatePayload(s, new Set(), CTX).payload).toEqual({});
    expect(buildUpdatePayload(s, new Set(['form.reply_language']), CTX).payload).toEqual({ reply_language: 'zh-TW' });
    const inherit = state({ form: { reply_language: '' } });
    expect(buildUpdatePayload(inherit, new Set(['form.reply_language']), CTX).payload).toEqual({ reply_language: '' });
    for (const locale of [en, zhTW, jaJP]) {
      for (const key of [
        'agents.edit.replyLanguage',
        'agents.edit.replyLanguage.help',
        'agents.edit.replyLanguage.inherit',
        'settings.general.defaultLanguage.zh-CN',
      ]) {
        expect((locale as Record<string, string>)[key]).toBeTruthy();
      }
    }
  });

  it('a display-name edit sends only display_name (no cron, no org fields, no local table)', () => {
    const r = buildUpdatePayload(state(), new Set(['form.display_name']), CTX);
    expect(r.payload).toEqual({ display_name: 'Bot' });
  });

  it('sends only edited step limits and preserves null as inherit', () => {
    for (const max_turns of [75, null]) {
      const r = buildUpdatePayload(state({ runtime: { ...DEFAULT_RUNTIME, max_turns } }), new Set(['runtime.max_turns']), CTX);
      expect(r.payload).toEqual({ runtime: { max_turns } });
    }
    expect(buildUpdatePayload(state(), new Set(), CTX).payload).toEqual({});
    for (const locale of [en, zhTW, jaJP]) {
      for (const key of ['agents.runtime.maxTurns', 'agents.runtime.maxTurns.hint',
        'settings.limits.default_max_turns', 'settings.limits.default_max_turns.help',
        'settings.limits.max_turns_limit', 'settings.limits.max_turns_limit.help']) {
        expect((locale as Record<string, string>)[key]).toBeTruthy();
      }
    }
  });

  it('sends only the runtime timeout when it is edited', () => {
    const r = buildUpdatePayload(
      state({ runtime: { ...DEFAULT_RUNTIME, timeout_secs: 600 } }),
      new Set(['runtime.timeout_secs']),
      CTX,
    );
    expect(r.payload).toEqual({ runtime: { timeout_secs: 600 } });
  });

  it('does not send an unset proactive max_turns', () => {
    const r = buildUpdatePayload(state(), new Set(['adv.proactive_max_turns']), CTX);
    expect(r.payload).toEqual({});
  });

  it('never sends the removed dead keys even if a stale dirty path exists', () => {
    const r = buildUpdatePayload(
      state(),
      new Set(['form.sticker_enabled', 'form.skill_security_scan', 'form.readonly_project', 'form.max_concurrent', 'adv.stagnation_enabled']),
      CTX,
    );
    expect(r.payload).toEqual({});
  });

  it('sends heartbeat_cron only when it was edited', () => {
    const r = buildUpdatePayload(state(), new Set(['form.heartbeat_cron']), CTX);
    expect(r.payload).toEqual({ heartbeat_cron: '*/5 * * * *' });
  });

  it('never writes local_backend / context_length / gpu_layers, and no prefer_local for a cloud-only employee', () => {
    const r = buildUpdatePayload(state(), new Set(['form.preferred']), CTX);
    expect(r.payload).toEqual({ preferred: 'claude-sonnet' });
  });

  it('decomposes a local preferred model into the local table', () => {
    const s = state({ form: { preferred: 'local:qwen3', fallback: '' } });
    const r = buildUpdatePayload(s, new Set(['form.preferred']), CTX);
    expect(r.payload).toEqual({ preferred: 'claude-sonnet', local_model: 'qwen3', prefer_local: true });
  });

  it('sends only the edited capability keys and computer_use_config keys', () => {
    const s = state({
      caps: {
        ...DEFAULT_CAPABILITIES,
        approval_required_tools: ['send_message'],
        computer_use_config: { ...DEFAULT_CAPABILITIES.computer_use_config, max_actions: 7 },
      },
    });
    const r = buildUpdatePayload(
      s,
      new Set(['caps.approval_required_tools', 'caps.computer_use_config.max_actions']),
      CTX,
    );
    expect(r.payload).toEqual({
      capabilities: { approval_required_tools: ['send_message'], computer_use_config: { max_actions: 7 } },
    });
  });

  it('sends the keep-alive and takeover windows only when edited, clamped to range', () => {
    const s = state({
      caps: {
        ...DEFAULT_CAPABILITIES,
        computer_use_config: { ...DEFAULT_CAPABILITIES.computer_use_config, keep_alive_minutes: 30, takeover_idle_minutes: 5 },
      },
    });
    const r = buildUpdatePayload(s, new Set(['caps.computer_use_config.keep_alive_minutes']), CTX);
    expect(r.payload).toEqual({ capabilities: { computer_use_config: { keep_alive_minutes: 30 } } });
    expect(clampInt(999, 0, 240)).toBe(240);
    expect(clampInt(-3, 0, 240)).toBe(0);
    expect(clampInt(0, 1, 60)).toBe(1);
    expect(clampInt(2.6, 1, 60)).toBe(3);
    expect(clampInt(Number.NaN, 1, 60)).toBe(1);
  });

  it('sends only edited odoo keys (no blanking profile/url when one allowlist changes)', () => {
    const s = state({
      odoo: { ...DEFAULT_ODOO, allowed_models: ['crm.lead'], unblock_models: [], clear_api_key: false, clear_password: false },
    });
    const r = buildUpdatePayload(s, new Set(['odoo.allowed_models']), CTX);
    expect(r.payload).toEqual({ odoo: { allowed_models: ['crm.lead'] } });
  });

  it('normalizes edited read/search rules and retains unknown entries exactly', () => {
    const s = state({ odoo: { ...DEFAULT_ODOO, allowed_actions: ['read', 'search:hr.employee', 'action:crm.lead', ' odd '], unblock_models: [], clear_api_key: false, clear_password: false } });
    expect(buildUpdatePayload(s, new Set(['odoo.allowed_actions']), CTX).payload).toEqual({ odoo: { allowed_actions: ['read', 'search', 'read:hr.employee', 'search:hr.employee', 'action:crm.lead', ' odd '] } });
  });

  it('does not send untouched empty Odoo lists and sends an intentional clear', () => {
    const s = state({ odoo: { ...DEFAULT_ODOO, unblock_models: [], clear_api_key: false, clear_password: false } });
    expect(buildUpdatePayload(s, new Set(['odoo.username']), CTX).payload).toEqual({ odoo: { username: '' } });
    expect(buildUpdatePayload(s, new Set(['odoo.allowed_models']), CTX).payload).toEqual({ odoo: { allowed_models: [] } });
  });

  it('sends goal intent only when its switch is edited', () => {
    const s = state({ v: { ...DEFAULT_V168, goal_intent_enabled: false } });
    expect(buildUpdatePayload(s, new Set(['v.goal_intent_enabled']), CTX).payload).toEqual({
      goal_intent: { enabled: false },
    });
    expect(buildUpdatePayload(s, new Set(), CTX).payload).not.toHaveProperty('goal_intent');
    expect(buildUpdatePayload(state(), new Set(), CTX).payload).not.toHaveProperty('goal_intent');
  });

  it('maps the v1.68 controls onto their sections', () => {
    const v = {
      ...DEFAULT_V168,
      daily_cap_cents: 250,
      effort: 'high' as const,
      minimal_context: false,
      fork_enabled: true,
      team_enabled: false,
      team_roles: { ...DEFAULT_V168.team_roles, verifier: { runtime: 'codex', model: 'gpt-5', effort: 'high' } },
      guardrails_enabled: true,
      guardrails_deny_phrases: ['secret'],
      decision_continuity: true,
      decision_ttl_days: 14,
      night_engine_enabled: true,
    };
    const dirty = new Set([
      'v.daily_cap_cents', 'v.effort', 'v.minimal_context', 'v.fork_enabled', 'v.team_enabled',
      'v.team_roles.verifier.runtime', 'v.team_roles.verifier.model', 'v.guardrails_enabled',
      'v.guardrails_deny_phrases', 'v.decision_continuity', 'v.decision_ttl_days', 'v.night_engine_enabled',
    ]);
    const r = buildUpdatePayload(state({ v }), dirty, CTX);
    expect(r.payload).toEqual({
      budget: { daily_cap_cents: 250 },
      model: { effort: 'high' },
      runtime: { minimal_context: false },
      fork: { enabled: true },
      team: { enabled: false, roles: { verifier: { runtime: 'codex', model: 'gpt-5' } } },
      guardrails: { enabled: true, deny_phrases: ['secret'] },
      memory: { decision_continuity: true, decision_ttl_days: 14 },
      night_engine: { enabled: true },
    });
  });

  it('sends typed key/value entries and skips invalid rows', () => {
    const adv = {
      ...DEFAULT_ADVANCED,
      kv: [
        { section: 'evolution', key: 'skill_synthesis_enabled', value: 'true', type: 'boolean' as const },
        { section: 'evolution', key: 'skill_synthesis_threshold', value: '4', type: 'integer' as const },
        { section: 'fork', key: 'default_budget_usd', value: '1.5', type: 'float' as const },
        { section: 'skills', key: 'recommended', value: 'a, b', type: 'string_array' as const },
        { section: 'evolution', key: 'bad', value: '4.2', type: 'integer' as const },
        // Refused section: skipped like any other invalid row.
        { section: 'prompt', key: 'cli_bare_mode', value: 'true', type: 'boolean' as const },
      ],
    };
    const r = buildUpdatePayload(state({ adv }), new Set(['kv']), CTX);
    expect(r.includesKv).toBe(true);
    expect(r.payload.advanced_kv).toEqual([
      { section: 'evolution', key: 'skill_synthesis_enabled', value: true, type: 'boolean' },
      { section: 'evolution', key: 'skill_synthesis_threshold', value: 4, type: 'integer' },
      { section: 'fork', key: 'default_budget_usd', value: 1.5, type: 'float' },
      { section: 'skills', key: 'recommended', value: ['a', 'b'], type: 'string_array' },
    ]);
  });
});

describe('typed key/value helpers', () => {
  it('reports which part of a row is wrong', () => {
    expect(parseKvRow({ section: 'Prompt!', key: 'k', value: 'v', type: 'string' })).toEqual({ kind: 'error', error: 'section' });
    expect(parseKvRow({ section: 'evolution', key: 'a-b', value: 'v', type: 'string' })).toEqual({ kind: 'error', error: 'key' });
    expect(parseKvRow({ section: 'evolution', key: 'Mode', value: 'v', type: 'string' })).toEqual({ kind: 'error', error: 'key' });
    expect(parseKvRow({ section: 'a.b.c.d', key: 'k', value: 'v', type: 'string' })).toEqual({ kind: 'error', error: 'section' });
    expect(parseKvRow({ section: 'evolution.noise_band', key: 'k', value: '1', type: 'integer' }).kind).toBe('ok');
    expect(parseKvRow({ section: 'sticker', key: 'k', value: 'v', type: 'string' })).toEqual({ kind: 'error', error: 'section' });
    expect(parseKvRow({ section: 'evolution', key: 'k', value: 'yes', type: 'boolean' })).toEqual({ kind: 'error', error: 'value' });
    expect(parseKvRow({ section: 'prompt', key: '', value: '', type: 'string' })).toEqual({ kind: 'empty' });
    for (const sec of ['ptc', 'cultural_context', 'capabilities', 'runtime', 'odoo', 'mcp', 'channels', 'agent', 'container', 'permissions',
      'prompt', 'prompt.sub', 'os_watch', 'budget']) {
      expect(parseKvRow({ section: sec, key: 'k', value: 'v', type: 'string' })).toEqual({ kind: 'error', error: 'section' });
    }
  });

  it('prefills rows with types inferred from the inspect table', () => {
    expect(kvRowsFromTable('prompt', { cli_bare_mode: true, minimal_core_kb: 4, mode: 'minimal', r: 0.5, l: ['x'] })).toEqual([
      { section: 'prompt', key: 'cli_bare_mode', value: 'true', type: 'boolean' },
      { section: 'prompt', key: 'minimal_core_kb', value: '4', type: 'integer' },
      { section: 'prompt', key: 'mode', value: 'minimal', type: 'string' },
      { section: 'prompt', key: 'r', value: '0.5', type: 'float' },
      { section: 'prompt', key: 'l', value: 'x', type: 'string_array' },
    ]);
  });
});

describe('admin-only paths and the team vendor rule', () => {
  it('classifies org, capability, sandbox and soul fields as admin-only', () => {
    for (const p of ['form.reports_to', 'form.department', 'form.can_modify_own_soul', 'form.sandbox_enabled',
      'form.network_access', 'caps.scoped_tools', 'caps.computer_use_config.max_actions']) {
      expect(isAdminOnlyPath(p)).toBe(true);
    }
    for (const p of ['form.display_name', 'v.fork_enabled', 'kv', 'runtime.minimal_context', 'v.minimal_context']) {
      expect(isAdminOnlyPath(p)).toBe(false);
    }
  });

  it('drops reply language from non-admin saves while preserving ordinary edits', () => {
    const s = state({ form: { reply_language: 'en', display_name: 'Renamed' } });
    const consumed = new Set(['form.reply_language', 'form.display_name']);
    for (const serverList of [undefined, authorityFields.fields.filter((f) => f.kind === 'change').flatMap((f) => f.form_paths)]) {
      const dirty = new Set([...consumed].filter((p) => !isAdminOnlyPath(p, serverList)));
      expect(buildUpdatePayload(s, dirty, CTX).payload).toEqual({ display_name: 'Renamed' });
    }
    expect(buildUpdatePayload(s, consumed, CTX).payload).toEqual({ reply_language: 'en', display_name: 'Renamed' });
  });

  it('keeps the fallback list equal to the shared authority table', () => {
    const changePaths = authorityFields.fields
      .filter((f) => f.kind === 'change')
      .flatMap((f) => f.form_paths);
    expect([...ADMIN_ONLY_FORM_PATHS_FALLBACK].sort()).toEqual([...changePaths].sort());
    expect([...KV_REFUSED_SECTIONS].sort()).toEqual([...authorityFields.kv_refused_sections].sort());
  });

  it('keeps unlimited skill content and the token budget in non-admin saves', () => {
    const s = state({ form: { skill_budget_unlimited: false, skill_token_budget: 1200 } });
    const consumed = new Set(['form.skill_budget_unlimited', 'form.skill_token_budget']);
    const serverPaths = authorityFields.fields.filter((f) => f.kind === 'change').flatMap((f) => f.form_paths);
    for (const serverList of [undefined, serverPaths]) {
      expect(isAdminOnlyPath('form.skill_budget_unlimited', serverList)).toBe(false);
      expect(isAdminOnlyPath('form.skill_budget_unlimited_extra', serverList)).toBe(false);
      const dirty = new Set([...consumed].filter((p) => !isAdminOnlyPath(p, serverList)));
      expect(buildUpdatePayload(s, dirty, CTX).payload).toEqual({ skill_budget_unlimited: false, skill_token_budget: 1200 });
    }
    expect(buildUpdatePayload(s, consumed, CTX).payload)
      .toEqual({ skill_budget_unlimited: false, skill_token_budget: 1200 });
  });

  it('treats the permission switches, guardrails and protected sections as admin-only', () => {
    for (const p of ['form.can_create_agents', 'form.can_send_cross_agent', 'form.can_schedule_tasks',
      'form.can_modify_own_skills', 'v.guardrails_enabled', 'v.guardrails_block_secrets',
      'odoo.profile', 'odoo.api_key', 'runtime.provider', 'runtime.fallback', 'osWatch.enabled', 'adv.account_pool']) {
      expect(isAdminOnlyPath(p)).toBe(true);
    }
  });

  it('never drops budget raises or the role, which the server judges', () => {
    for (const p of ['form.monthly_limit_cents', 'v.daily_cap_cents', 'form.hard_stop', 'form.role']) {
      expect(isAdminOnlyPath(p)).toBe(false);
    }
    const loosenPaths = authorityFields.fields
      .filter((f) => f.kind !== 'change')
      .flatMap((f) => f.form_paths);
    for (const p of loosenPaths) expect(isAdminOnlyPath(p)).toBe(false);
  });

  it('uses the server list when the gateway sends one', () => {
    const server = ['form.display_name', 'caps.'];
    expect(isAdminOnlyPath('form.display_name', server)).toBe(true);
    expect(isAdminOnlyPath('caps.allowed_tools', server)).toBe(true);
    // Not on the server list, so the fallback does not apply.
    expect(isAdminOnlyPath('form.reports_to', server)).toBe(false);
    // An empty server list falls back to the built-in table.
    expect(isAdminOnlyPath('form.reports_to', [])).toBe(true);
    expect(isAdminOnlyPath('form.display_name', [])).toBe(false);
  });

  it('flags executor and verifier on the same vendor', () => {
    const roles = { ...DEFAULT_V168.team_roles };
    expect(teamRolesShareVendor({ ...roles, executor: { runtime: 'claude', model: '', effort: '' }, verifier: { runtime: 'claude', model: '', effort: '' } })).toBe(true);
    expect(teamRolesShareVendor({ ...roles, executor: { runtime: 'claude', model: '', effort: '' }, verifier: { runtime: 'codex', model: '', effort: '' } })).toBe(false);
    expect(teamRolesShareVendor(roles)).toBe(false);
  });
});

describe('i18n catalogues', () => {
  it('have identical key sets in all three locales', () => {
    const keys = (o: Record<string, string>) => Object.keys(o).sort();
    expect(keys(zhTW)).toEqual(keys(en));
    expect(keys(jaJP)).toEqual(keys(en));
  });
});


describe('utility model/runtime warning', () => {
  it.each([
    ['codex', 'claude-haiku-4-5', true],
    ['grok', 'gpt-5.4', true],
    ['grok', 'claude-sonnet-4-6', true],
    ['grok', 'grok-4', false],
    ['grok', 'Grok 4', false],
    ['codex', 'openai/gpt-5.4', false],
    ['qwen', 'qwen3-coder-plus', false],
    ['qwen', 'claude-haiku-4-5', true],
    ['vibe', 'codestral-latest', false],
    ['claude', 'gpt-5.4', false],
    ['openai_compat', 'claude-haiku-4-5', false],
    ['copilot', 'claude-haiku-4-5', false],
    ['cursor', 'gpt-5.4', false],
    ['opencode', 'gemini-2.5-flash', false],
    ['codex', 'custom-model', false],
    ['codex', '', false],
    ['codex', '   ', false],
  ])('%s with %s warns = %s', (provider, model, expected) => {
    expect(utilityModelMismatchesRuntime(provider, model)).toBe(expected);
  });
});


describe('runtime timeout authority', () => {
  it.each([
    [undefined, 301, true], [undefined, 300, false], [900, 600, false],
    [900, null, false], [30, null, true], [4000, 3600, false], ['bad', 301, true],
  ])('compares effective values %s -> %s', (before, after, expected) => {
    expect(runtimeTimeoutNeedsAdmin(before, after)).toBe(expected);
  });
});

describe('permission switches show what the gateway applies (RM-137)', () => {
  it('prefers effective_permissions over the stored values', () => {
    const values = permissionFormValues({
      permissions: { can_create_agents: true, can_send_cross_agent: true, can_modify_own_soul: true },
      effective_permissions: {
        can_create_agents: false, can_send_cross_agent: false, can_schedule_tasks: true, can_modify_own_skills: true,
      },
    });
    expect(values).toEqual({
      can_create_agents: false, can_send_cross_agent: false, can_schedule_tasks: true,
      can_modify_own_skills: true, can_modify_own_soul: true,
    });
  });

  it('shows the gated switches OFF without effective_permissions (older gateway), never a stored or guessed ON', () => {
    expect(permissionFormValues({
      permissions: { can_send_cross_agent: true, can_create_agents: true, can_modify_own_soul: true },
    })).toEqual({
      can_create_agents: false, can_send_cross_agent: false, can_schedule_tasks: false,
      can_modify_own_skills: false, can_modify_own_soul: true,
    });
    expect(permissionFormValues({ permissions: { can_send_cross_agent: true }, effective_permissions: null })
      .can_send_cross_agent).toBe(false);
    expect(Object.values(permissionFormValues({}))).toEqual([false, false, false, false, false]);
    // A wrong-typed or missing flag is not a value, and does not fall back to the file.
    expect(permissionFormValues({ effective_permissions: { can_create_agents: 'yes' } }).can_create_agents).toBe(false);
    expect(permissionFormValues({
      permissions: { can_schedule_tasks: true },
      effective_permissions: { can_create_agents: true },
    })).toMatchObject({ can_create_agents: true, can_schedule_tasks: false });
  });

  it('accepts the agents.inspect detail type as is (TS: no weak-type mismatch)', () => {
    const detail: AgentDetail & AgentDetailV168 = {
      ...({} as AgentDetail),
      permissions: { can_send_cross_agent: true },
      effective_permissions: {
        can_create_agents: false, can_send_cross_agent: true, can_schedule_tasks: false,
        can_modify_own_skills: false, error: null,
      },
    };
    expect(permissionFormValues(detail).can_send_cross_agent).toBe(true);
  });

  it('an untouched form sends no permission even when the shown value differs from the file', () => {
    const shown = permissionFormValues({
      permissions: { can_create_agents: true },
      effective_permissions: { can_create_agents: false },
    });
    const s = state({ form: { ...state().form, ...shown } });
    const { payload, hasChanges } = buildUpdatePayload(s, new Set(), CTX);
    expect(hasChanges).toBe(false);
    for (const key of GATED_PERMISSION_KEYS) expect(payload).not.toHaveProperty(key);
    expect(payload).not.toHaveProperty('can_modify_own_soul');
  });
});

it('writes only a dirty idle timeout including explicit disable and clear', () => {
  for (const idle_timeout_secs of [60, 0, null] as const) {
    const r = buildUpdatePayload(state({ runtime: { ...DEFAULT_RUNTIME, idle_timeout_secs } }), new Set(['runtime.idle_timeout_secs']), CTX);
    expect(r.payload).toEqual({ runtime: { idle_timeout_secs } });
  }
});


describe('native conversation resume payload', () => {
  it('defaults off, preserves untouched values, and writes explicit opt-in and opt-out only', () => {
    expect(DEFAULT_RUNTIME.native_resume).toBe(false);
    for (const native_resume of [true, false]) {
      const s = state({ runtime: { ...DEFAULT_RUNTIME, native_resume } });
      expect(buildUpdatePayload(s, new Set(), CTX).payload).toEqual({});
      expect(buildUpdatePayload(s, new Set(['runtime.native_resume']), CTX).payload)
        .toEqual({ runtime: { native_resume } });
    }
  });
  it('requires admin even when an older gateway sends a list without the new field', () => {
    expect(isAdminOnlyPath('runtime.native_resume')).toBe(true);
    expect(isAdminOnlyPath('runtime.native_resume', ['runtime.provider'])).toBe(true);
  });
  it('provides the resume copy in all three languages', () => {
    for (const key of Object.keys(en).filter(key => key.startsWith('brain.resume.'))) {
      for (const locale of [en, zhTW, jaJP]) expect((locale as Record<string, string>)[key]).toBeTruthy();
    }
  });
});
