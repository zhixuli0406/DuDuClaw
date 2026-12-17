import { describe, it, expect } from 'vitest';
import {
  CONDITION_OPS,
  taskDescriptionBytes,
  taskDescriptionLimit,
  FORM_ACTION_TYPES,
  PROTECTED_TRIGGER_ACTION_TYPES,
  FORM_TRIGGER_EVENTS,
  LEGACY_TRIGGER_EVENTS,
  SERVER_TRIGGER_EVENTS,
  buildAction,
  emptyStep,
  buildCreatePayload,
  buildUpdatePayload,
  conditionsToRows,
  emptyRuleForm,
  driveConditionRows,
  formStateFromRule,
  parseConditionValue,
  type AutopilotRule,
  type FormActionType,
  type RuleFormState,
} from './autopilot-rules';

// ── A TypeScript replica of the gateway's write-time checks ──────────────
// `validate_autopilot_trigger_event` + `validate_autopilot_action`
// (crates/duduclaw-gateway/src/handlers/task_json.rs) and the condition
// shapes `autopilot_engine::evaluate` understands. If these drift from the
// Rust side, update both together.
// AUTOPILOT_CREATE_TRIGGER_EVENTS / AUTOPILOT_LEGACY_TRIGGER_EVENTS.
const SERVER_CREATE_TRIGGERS = [
  'task_created', 'task_updated', 'task_status_changed', 'activity_new',
  'channel_message', 'agent_idle', 'run_at_risk', 'os_file',
  'os_frontmost', 'tick', 'security_event', 'odoo_event', 'odoo_assignee', 'mcp_event', 'drive_file',
  'approval_created', 'approval_resolved', 'vendor_budget_reached', 'delivery_failed',
];
const SERVER_LEGACY_TRIGGERS = ['cron_tick'];
const SERVER_KNOWN_TRIGGERS = [...SERVER_CREATE_TRIGGERS, ...SERVER_LEGACY_TRIGGERS];
const SERVER_REQUIRED: Record<string, string[]> = {
  delegate: ['target_agent', 'prompt'],
  notify: ['channel', 'chat_id', 'text'],
  run_skill: ['target_agent', 'skill_name'],
  proactive_notify: ['channel', 'chat_id', 'text'],
  create_task: ['target_agent', 'title'],
  draft_mail: ['target_agent', 'provider', 'mailbox', 'to', 'subject', 'body'],
};
const ENGINE_OPS = ['eq', 'neq', 'in', 'not_in', 'gt', 'gte', 'lt', 'lte', 'contains', 'starts_with'];
const DRIVE_WATCH_IDS = ['fixture-watch'];

function serverAccepts(payload: Record<string, unknown>): string | null {
  if (typeof payload.name !== 'string' || !payload.name) return 'name is required';
  const ev = payload.trigger_event as string;
  if (!SERVER_KNOWN_TRIGGERS.includes(ev)) return `unknown trigger_event '${ev}'`;
  if (ev === 'drive_file') {
    if (payload.owner_department != null || payload.sequence != null) return 'drive_file scope or sequence';
    const conditions = payload.conditions as Record<string, unknown> | null;
    if (!conditions || Object.keys(conditions).length !== 1 || !Array.isArray(conditions.all)) {
      return 'drive_file requires a single all group';
    }
    const seen = new Set<string>();
    for (const item of conditions.all) {
      if (!item || typeof item !== 'object' || Array.isArray(item)) return 'invalid drive_file condition';
      const leaf = item as Record<string, unknown>;
      if (Object.keys(leaf).length !== 3 || !['field', 'op', 'value'].every(key => key in leaf)) {
        return 'invalid drive_file leaf';
      }
      const { field, op, value } = leaf;
      if (typeof field !== 'string' || seen.has(field)) return 'duplicate drive_file field';
      seen.add(field);
      if (field === 'watch_id' && op === 'eq') {
        if (typeof value !== 'string' || !value.trim() || !DRIVE_WATCH_IDS.includes(value)) return 'unknown watch';
      } else if (field === 'kind' && op === 'in') {
        if (!Array.isArray(value) || !value.length || new Set(value).size !== value.length
          || !value.every(kind => ['created', 'modified', 'removed'].includes(kind))) return 'invalid kinds';
      } else if (field === 'mime_type' && op === 'starts_with') {
        if (typeof value !== 'string' || !/^[a-zA-Z0-9!#$&^_.+-]+\/[a-zA-Z0-9!#$&^_.+-]*$/.test(value)) return 'invalid MIME prefix';
      } else return 'unsupported drive_file condition';
    }
    if (!seen.has('watch_id') || !seen.has('kind')) return 'missing drive_file condition';
  }
  const action = payload.action as Record<string, unknown>;
  if (!action || typeof action !== 'object') return 'action must be a JSON object';
  const steps = action.type === 'steps' ? action.steps : [action];
  if (!Array.isArray(steps) || steps.length < 1 || steps.length > 5) return 'invalid steps';
  for (const step of steps) {
    if (step.type === 'draft_mail' && (action.type !== 'steps' || step.require_approval !== true)) return 'draft requires approval';
    if (step.type === 'create_task' && action.type !== 'steps') return 'create_task must be a step';
    const req = SERVER_REQUIRED[step.type as string];
    if (!req) return `unknown action.type '${String(step.type)}'`;
    for (const k of req) {
      if (typeof step[k] !== 'string' || !step[k]) {
        return `action.${k} is required for type '${String(step.type)}'`;
      }
    }
  }
  return null;
}

/** True when the engine would ever evaluate this condition to something useful. */
function engineShapeOk(c: unknown): boolean {
  if (c === null) return true;
  if (typeof c !== 'object' || Array.isArray(c)) return false;
  const o = c as Record<string, unknown>;
  if (Array.isArray(o.all)) return o.all.every(engineShapeOk);
  if (Array.isArray(o.any)) return o.any.every(engineShapeOk);
  // A bare `{}` never matches in the engine.
  return typeof o.field === 'string' && o.field.length > 0 && ENGINE_OPS.includes(o.op as string);
}

function filledForm(trigger: string, actionType: FormActionType): RuleFormState {
  return {
    ...emptyRuleForm('sales-lead'),
    name: `rule ${trigger} ${actionType}`,
    triggerEvent: trigger,
    ...(trigger === 'drive_file' ? {
      conditions: driveConditionRows(DRIVE_WATCH_IDS[0], ['created', 'modified'], 'application/'),
    } : {}),
    steps: [{ ...emptyStep(actionType, 'sales-lead'),
      provider: 'codrive', mailbox: 'sales@example.test', to: 'customer@example.test', subject: 'Update', body: 'Review',
      taskTitle: 'Follow up', taskDescription: 'Review the existing task',
      prompt: 'Handle {task.title}',
      skillName: 'weekly-report',
      channel: 'line',
      chatId: 'C1234567890',
      text: 'Heads up: {text}',
    }],
  };
}

describe('mirrored server constants', () => {
  it('trigger list matches the gateway create list exactly; cron_tick is legacy only', () => {
    expect([...SERVER_TRIGGER_EVENTS]).toEqual(SERVER_CREATE_TRIGGERS);
    expect([...LEGACY_TRIGGER_EVENTS]).toEqual(SERVER_LEGACY_TRIGGERS);
  });
  it('condition operators match autopilot_engine::CONDITION_OPS', () => {
    expect([...CONDITION_OPS]).toEqual(ENGINE_OPS);
  });
  it('the form never offers schedule or the never-emitted cron_tick', () => {
    expect(FORM_TRIGGER_EVENTS).not.toContain('schedule');
    expect(FORM_TRIGGER_EVENTS).not.toContain('cron_tick');
    for (const ev of FORM_TRIGGER_EVENTS) expect(SERVER_KNOWN_TRIGGERS).toContain(ev);
  });
});

describe('protected event actions', () => {
  it.each(['delegate', 'run_skill'] as const)('binds %s only at runtime for Odoo', type => {
    const form = filledForm('odoo_assignee', type);
    form.steps[0].targetAgent = 'unrelated';
    const result = buildCreatePayload(form);
    expect(result.issues).toEqual([]);
    expect(result.payload?.action).toMatchObject({ type: 'steps', steps: [{ type, target_agent: '$odoo_assignee' }] });
    form.steps.unshift(emptyStep('wait', 'unrelated'));
    form.steps[1].requireApproval = true;
    form.screen = { mode: 'local' };
    expect(buildCreatePayload(form).payload?.action).toMatchObject({
      screen: { mode: 'local' }, steps: [{ type: 'wait' }, { type, target_agent: '$odoo_assignee', require_approval: true }],
    });
    form.steps.push(filledForm('odoo_assignee', 'delegate').steps[0]);
    expect(buildCreatePayload(form).issues).toEqual([]);
    form.steps.push(filledForm('odoo_assignee', 'notify').steps[0]);
    expect(buildCreatePayload(form).payload).toBeNull();
  });

  it('never reuses the dynamic selector as a static employee', () => {
    const form = filledForm('odoo_event', 'delegate');
    form.steps[0].targetAgent = '$odoo_assignee';
    expect(buildCreatePayload(form).payload).toBeNull();
  });
  it('limits the step picker to employee queues and waits', () => {
    expect([...PROTECTED_TRIGGER_ACTION_TYPES]).toEqual(['delegate', 'run_skill', 'wait']);
  });

  it.each(['approval_created', 'approval_resolved', 'vendor_budget_reached', 'delivery_failed'])(
    '%s allows a wait before delegation but refuses another approval or a task later in the workflow',
    trigger => {
      const form = filledForm(trigger, 'delegate');
      form.steps.unshift(emptyStep('wait', 'sales-lead'));
      expect(buildAction(form).issues).toEqual([]);
      form.steps[1].requireApproval = true;
      expect(buildAction(form).issues).toEqual([{ kind: 'approvalQueueStep', step: 1 }]);
      form.steps[1] = filledForm(trigger, 'create_task').steps[0];
      expect(buildAction(form).issues).toEqual([{ kind: 'approvalQueueStep', step: 1 }]);
    },
  );

  it.each([
    ['vendor_budget_reached', 'budgetScreen'], ['delivery_failed', 'deliveryScreen'],
  ])('rejects a retained screen on a %s rule', (trigger, kind) => {
    const form = filledForm(trigger, 'delegate');
    form.screen = { mode: 'local' };
    expect(buildAction(form).issues).toEqual([{ kind }]);
  });
});

describe('buildCreatePayload — every offered trigger × action', () => {
  for (const trigger of FORM_TRIGGER_EVENTS) {
    for (const actionType of FORM_ACTION_TYPES) {
      it(`${trigger} → ${actionType} is accepted by the server`, () => {
        const { payload, issues } = buildCreatePayload(filledForm(trigger, actionType), { driveWatchIds: DRIVE_WATCH_IDS });
        if (['odoo_assignee', 'approval_created', 'approval_resolved', 'vendor_budget_reached', 'delivery_failed'].includes(trigger)
          && (actionType === 'notify' || actionType === 'create_task' || actionType === 'draft_mail')) {
          expect(payload).toBeNull();
          expect(issues).toEqual([{ kind: 'approvalQueueStep', step: 0 }]);
          return;
        }
        expect(issues).toEqual([]);
        expect(payload).not.toBeNull();
        expect(serverAccepts(payload as unknown as Record<string, unknown>)).toBeNull();
        expect(engineShapeOk(payload!.conditions)).toBe(true);
        // Never the legacy keys the server ignored.
        expect(payload!.action).not.toHaveProperty('agent_id');
        expect(payload!.action).not.toHaveProperty('prompt_template');
      });
    }
  }

  it('produces the exact delegate shape the team templates use', () => {
    const { payload } = buildCreatePayload(filledForm('task_created', 'delegate'));
    expect(payload).toEqual({
      name: 'rule task_created delegate',
      trigger_event: 'task_created',
      conditions: { all: [] },
      action: { type: 'delegate', target_agent: 'sales-lead', prompt: 'Handle {task.title}' },
    });
  });

  it('produces the exact notify shape', () => {
    const { payload } = buildCreatePayload(filledForm('channel_message', 'notify'));
    expect(payload?.action).toEqual({
      type: 'notify', channel: 'line', chat_id: 'C1234567890', text: 'Heads up: {text}',
    });
  });

  it('produces the exact run_skill shape', () => {
    const { payload } = buildCreatePayload(filledForm('agent_idle', 'run_skill'));
    expect(payload?.action).toEqual({
      type: 'run_skill', target_agent: 'sales-lead', skill_name: 'weekly-report',
    });
  });

  it('expresses a resident-sensing condition on a free-form field', () => {
    const form: RuleFormState = {
      ...filledForm('tick', 'delegate'),
      conditions: [
        { field: 'source', op: 'eq', valueText: 'twse-2330' },
        { field: 'pct_price', op: 'gt', valueText: '2' },
      ],
    };
    const { payload } = buildCreatePayload(form);
    expect(payload?.conditions).toEqual({
      all: [
        { field: 'source', op: 'eq', value: 'twse-2330' },
        { field: 'pct_price', op: 'gt', value: 2 },
      ],
    });
  });

  it('expresses an Odoo condition with any-match and a list', () => {
    const form: RuleFormState = {
      ...filledForm('odoo_event', 'notify'),
      match: 'any',
      conditions: [
        { field: 'event_type', op: 'in', valueText: 'odoo.sale.order_confirmed, odoo.crm.lead_created' },
        { field: 'stage_id', op: 'eq', valueText: '3' },
      ],
    };
    const { payload } = buildCreatePayload(form);
    expect(payload?.conditions).toEqual({
      any: [
        { field: 'event_type', op: 'in', value: ['odoo.sale.order_confirmed', 'odoo.crm.lead_created'] },
        { field: 'stage_id', op: 'eq', value: 3 },
      ],
    });
  });

  it('reports missing required fields instead of sending', () => {
    const form = filledForm('task_created', 'notify');
    form.name = '';
    form.steps[0].chatId = '  ';
    const { payload, issues } = buildCreatePayload(form);
    expect(payload).toBeNull();
    expect(issues).toEqual([
      { kind: 'missing', field: 'name' },
      { kind: 'missing', field: 'chat_id', step: 0 },
    ]);
  });

  it('reports bad condition rows', () => {
    const form: RuleFormState = {
      ...filledForm('tick', 'delegate'),
      conditions: [
        { field: '', op: 'eq', valueText: 'x' },
        { field: 'pct_price', op: 'gt', valueText: 'two' },
        { field: 'source', op: 'eq', valueText: '' },
      ],
    };
    expect(buildCreatePayload(form).issues).toEqual([
      { kind: 'conditionField', row: 0 },
      { kind: 'conditionNumber', row: 1 },
      { kind: 'conditionValue', row: 2 },
    ]);
  });
});

describe('parseConditionValue', () => {
  it('coerces numbers and booleans for equality, keeps text for contains', () => {
    expect(parseConditionValue('eq', '42')).toEqual({ value: 42 });
    expect(parseConditionValue('eq', 'true')).toEqual({ value: true });
    expect(parseConditionValue('eq', 'high')).toEqual({ value: 'high' });
    expect(parseConditionValue('contains', '42')).toEqual({ value: '42' });
    expect(parseConditionValue('not_in', 'a，b、c')).toEqual({ value: ['a', 'b', 'c'] });
    expect(parseConditionValue('lte', '-1.5')).toEqual({ value: -1.5 });
  });
});

// A rule exactly as the pharmacy team template / OS page creates it, plus the
// optional extras a hand-written rule may carry (`screen`, `context_ticks`).
const TEMPLATE_RULE: AutopilotRule = {
  id: 'r1',
  name: 'pharmacy-adverse-reaction-notify',
  enabled: true,
  trigger_event: 'channel_message',
  conditions: {
    any: [
      { field: 'text', op: 'contains', value: '呼吸困難' },
      { field: 'text', op: 'contains', value: '意識改變' },
    ],
  },
  action: {
    type: 'notify',
    channel: 'line',
    chat_id: 'C999',
    text: '疑似嚴重藥品不良反應',
    screen: { mode: 'local', prompt: 'is it urgent?' },
  },
  created_at: '2026-10-01T00:00:00Z',
  trigger_count: 4,
  sequence: null,
  metadata: null,
};

describe('round-trip of a template-created rule', () => {
  it('loads into the form and saves back with nothing changed', () => {
    const state = formStateFromRule(TEMPLATE_RULE);
    expect(state.conditionsLocked).toBe(false);
    expect(state.actionLocked).toBe(false);
    expect(state.match).toBe('any');
    expect(state.conditions.map((c) => c.valueText)).toEqual(['呼吸困難', '意識改變']);
    const { fields, issues } = buildUpdatePayload(state, TEMPLATE_RULE);
    expect(issues).toEqual([]);
    expect(fields).toEqual({});
  });

  it('editing the text keeps unknown-but-valid action keys', () => {
    const state = formStateFromRule(TEMPLATE_RULE);
    state.steps[0].text = '請藥師立即接手';
    const { fields } = buildUpdatePayload(state, TEMPLATE_RULE);
    expect(fields).toEqual({
      action: {
        type: 'notify',
        channel: 'line',
        chat_id: 'C999',
        text: '請藥師立即接手',
        screen: { mode: 'local', prompt: 'is it urgent?' },
      },
    });
    expect(serverAccepts({ ...TEMPLATE_RULE, ...fields })).toBeNull();
  });

  it('an untouched string value that looks numeric stays a string', () => {
    const rule: AutopilotRule = {
      ...TEMPLATE_RULE,
      conditions: { all: [{ field: 'agent_id', op: 'eq', value: '007' }] },
    };
    const state = { ...formStateFromRule(rule), conditionsTouched: true, match: 'all' as const };
    const { fields } = buildUpdatePayload(state, rule);
    // Same conditions → nothing to send.
    expect(fields).toEqual({});
  });

  it('nested or unknown condition shapes are locked and never re-sent', () => {
    const rule: AutopilotRule = {
      ...TEMPLATE_RULE,
      conditions: { all: [{ any: [{ field: 'a', op: 'eq', value: 1 }] }] },
    };
    const state = formStateFromRule(rule);
    expect(state.conditionsLocked).toBe(true);
    const { fields } = buildUpdatePayload({ ...state, name: 'renamed', conditionsTouched: true }, rule);
    expect(fields).toEqual({ name: 'renamed' });
  });

  it('an empty set ({} / null) is "no condition" and stays editable', () => {
    expect(conditionsToRows({})).toEqual({ match: 'all', rows: [] });
    expect(conditionsToRows(null)).toEqual({ match: 'all', rows: [] });
    const rule: AutopilotRule = { ...TEMPLATE_RULE, conditions: {} };
    const state = formStateFromRule(rule);
    expect(state.conditionsLocked).toBe(false);
    // Untouched → not re-sent.
    expect(buildUpdatePayload(state, rule).fields).toEqual({});
    // Adding a condition sends it.
    const edited: RuleFormState = {
      ...state,
      conditionsTouched: true,
      conditions: [{ field: 'text', op: 'contains', valueText: 'refund' }],
    };
    expect(buildUpdatePayload(edited, rule).fields).toEqual({
      conditions: { all: [{ field: 'text', op: 'contains', value: 'refund' }] },
    });
  });

  it('a stored cron_tick rule keeps its trigger when edited', () => {
    const rule: AutopilotRule = { ...TEMPLATE_RULE, trigger_event: 'cron_tick' };
    const state = { ...formStateFromRule(rule), name: 'renamed' };
    expect(buildUpdatePayload(state, rule).fields).toEqual({ name: 'renamed' });
  });

  it('sequence rules keep trigger and conditions; proactive_notify keeps its action', () => {
    const rule: AutopilotRule = {
      ...TEMPLATE_RULE,
      trigger_event: 'task_created',
      sequence: { first: { event: 'task_created' }, then: { event: 'task_status_changed' }, within_secs: 60 },
      action: { type: 'proactive_notify', channel: 'line', chat_id: 'C1', text: 'x' },
    };
    const state = formStateFromRule(rule);
    expect(state.sequenceRule).toBe(true);
    expect(state.actionLocked).toBe(true);
    const { fields } = buildUpdatePayload(
      { ...state, triggerEvent: 'tick', conditionsTouched: true, name: 'n2' },
      rule,
    );
    expect(fields).toEqual({ name: 'n2' });
  });

  it('switching action type drops the old type\'s fields but keeps extras', () => {
    const state: RuleFormState = {
      ...formStateFromRule(TEMPLATE_RULE),
      steps: [{ ...formStateFromRule(TEMPLATE_RULE).steps[0],
        actionType: 'delegate', targetAgent: 'pharmacy-care', prompt: 'Follow up: {text}',
      }],
    };
    const { fields } = buildUpdatePayload(state, TEMPLATE_RULE);
    expect(fields?.action).toEqual({
      type: 'delegate',
      target_agent: 'pharmacy-care',
      prompt: 'Follow up: {text}',
      screen: { mode: 'local', prompt: 'is it urgent?' },
    });
  });
});


describe('editable steps', () => {
  const delegate = { type: 'delegate', target_agent: 'sales-lead', prompt: 'Follow up', require_approval: true };
  const skill = { type: 'run_skill', target_agent: 'sales-lead', skill_name: 'report', params: { note: '{{task.title}}', count: 3 } };
  const rule: AutopilotRule = {
    ...TEMPLATE_RULE,
    active_window: { days: [1, 2], start: '09:00', end: '18:00', timezone: 'Asia/Taipei' },
    run_policy: { mode: 'skip' },
    action: { type: 'steps', screen: { mode: 'local' }, steps: [delegate, { type: 'wait', minutes: 30 }, skill] },
  };

  it('parses and serializes an ordered steps rule with per-step approval', () => {
    const form = formStateFromRule(rule);
    expect(form.actionLocked).toBe(false);
    expect(form.steps.map(s => [s.actionType, s.requireApproval])).toEqual([
      ['delegate', true], ['wait', false], ['run_skill', false],
    ]);
    expect(buildAction(form)).toEqual({ action: rule.action, issues: [] });
    expect(buildUpdatePayload(form, rule)).toEqual({ fields: {}, issues: [] });
  });

  it('preserves extensions, params, screen and step extras when editing and moving steps', () => {
    const form = formStateFromRule(rule);
    expect(form.active_window).toEqual(rule.active_window);
    expect(form.run_policy).toEqual(rule.run_policy);
    form.name = 'Edited';
    form.steps[0].prompt = 'New prompt';
    form.steps = [form.steps[2], form.steps[1], form.steps[0]];
    const result = buildUpdatePayload(form, rule);
    expect(result.issues).toEqual([]);
    expect(result.fields).toEqual({ name: 'Edited', action: {
      type: 'steps', screen: rule.action.screen,
      steps: [skill, { type: 'wait', minutes: 30 }, { ...delegate, prompt: 'New prompt' }],
    } });
    expect(result.fields).not.toHaveProperty('active_window');
    expect(result.fields).not.toHaveProperty('run_policy');
  });

  it('keeps an untouched legacy action exact, and wraps it only for new capabilities', () => {
    const legacy = { ...TEMPLATE_RULE, action: { ...delegate, require_approval: undefined } };
    delete legacy.action.require_approval;
    const form = formStateFromRule(legacy);
    expect(buildAction(form).action).toEqual(legacy.action);
    form.steps[0].requireApproval = true;
    expect(buildAction(form).action).toEqual({ type: 'steps', steps: [{ ...legacy.action, require_approval: true }] });
  });

  it.each(['active_window', 'run_policy', 'params'] as const)('keeps a single action wrapped for %s', key => {
    const original = { ...TEMPLATE_RULE, ...(key !== 'params' ? { [key]: {} } : {}),
      action: key === 'params' ? skill : TEMPLATE_RULE.action };
    expect(buildAction(formStateFromRule(original)).action.type).toBe('steps');
  });

  it('keeps a single-step envelope and false approval on the step', () => {
    const original = { ...rule, action: { type: 'steps', steps: [{ ...skill, require_approval: false }] } };
    expect(buildAction(formStateFromRule(original)).action).toEqual(original.action);
    expect(buildAction(formStateFromRule(original)).action).not.toHaveProperty('require_approval');
  });

  it('keeps truly unknown actions locked', () => {
    const original = { ...rule, action: { type: 'steps', steps: [{ type: 'future_action' }] } };
    const form = formStateFromRule(original);
    expect(form.actionLocked).toBe(true);
    expect(buildUpdatePayload({ ...form, name: 'Renamed' }, original).fields).toEqual({ name: 'Renamed' });
  });

  const actionStep = () => ({ ...emptyStep('delegate', 'sales-lead'), prompt: 'Follow up' });
  const wait = (minutes: number) => ({ ...emptyStep('wait'), minutes });
  it.each([
    ['no steps', [], 'stepCount'],
    ['too many steps', Array.from({ length: 6 }, actionStep), 'stepCount'],
    ['wait over limit', [wait(1441), actionStep()], 'waitDuration'],
    ['zero wait', [wait(0), actionStep()], 'waitDuration'],
    ['fractional wait', [wait(1.5), actionStep()], 'waitDuration'],
    ['empty wait', [wait(NaN), actionStep()], 'waitDuration'],
    ['total wait over limit', [wait(800), actionStep(), wait(800), actionStep()], 'waitDuration'],
    ['consecutive waits', [wait(1), wait(1), actionStep()], 'waitOrder'],
    ['last wait', [actionStep(), wait(1)], 'waitOrder'],
    ['only waits', [wait(1)], 'waitOrder'],
  ])('refuses %s', (_, steps, kind) => {
    const form = { ...emptyRuleForm(), name: 'Test', steps: steps as ReturnType<typeof emptyStep>[] };
    const result = buildCreatePayload(form);
    expect(result.payload).toBeNull();
    expect(result.issues).toEqual(expect.arrayContaining([expect.objectContaining({ kind })]));
  });

  it('accepts exactly five steps and 24 hours of waiting; wait has only two keys', () => {
    const form = { ...emptyRuleForm(), name: 'Test', steps: [actionStep(), wait(700), actionStep(), wait(740), actionStep()] };
    form.steps[1].requireApproval = true;
    const result = buildCreatePayload(form);
    expect(result.issues).toEqual([]);
    expect((result.payload?.action.steps as unknown[])[1]).toEqual({ type: 'wait', minutes: 700 });
  });
});

describe('execution windows and skill parameters', () => {
  const window = { days: [1, 2, 3, 4, 5], start: '09:00', end: '18:00', timezone: null };
  const context = { companyZone: 'Asia/Taipei', templateFields: ['task.id', 'task.title'] };
  it('round trips a company-zone window and sets the skip policy', () => {
    const form = { ...filledForm('task_created', 'run_skill'), active_window: window, windowTouched: true };
    const { payload, issues } = buildCreatePayload(form, context);
    expect(issues).toEqual([]);
    expect(payload).toMatchObject({ active_window: window, run_policy: { outside_window: 'skip' } });
    const rule = { ...TEMPLATE_RULE, ...payload } as AutopilotRule;
    expect(formStateFromRule(rule).active_window).toEqual(window);
    expect(buildUpdatePayload(formStateFromRule(rule), rule, context)).toEqual({ fields: {}, issues: [] });
  });
  it.each([['18:00', '18:00'], ['19:00', '09:00']])('rejects a window from %s to %s', (start, end) => {
    const form = { ...filledForm('task_created', 'delegate'), active_window: { ...window, start, end } };
    expect(buildCreatePayload(form, context).issues).toContainEqual({ kind: 'windowTime' });
  });
  it('rejects no days, no company zone and an invalid explicit zone', () => {
    const form = { ...filledForm('task_created', 'delegate'), active_window: { ...window, days: [] } };
    expect(buildCreatePayload(form).issues).toEqual(expect.arrayContaining([{ kind: 'windowDays' }, { kind: 'windowZone' }]));
    const invalidForm = { ...form, active_window: { ...window, timezone: 'Invalid/Zone' } };
    expect(buildCreatePayload(invalidForm).issues).toContainEqual({ kind: 'windowZoneInvalid' });
  });
  it('clears the window and policy together', () => {
    const rule = { ...TEMPLATE_RULE, active_window: window, run_policy: { outside_window: 'skip' } };
    const form = { ...formStateFromRule(rule), active_window: null, windowTouched: true };
    expect(buildUpdatePayload(form, rule, context).fields).toMatchObject({ active_window: null, run_policy: null });
  });
  it('serializes plain text, templates and typed literals', () => {
    const form = filledForm('task_created', 'run_skill');
    form.steps[0].params = [
      { name: 'plain', value: 'hello', type: 'text' },
      { name: 'title', value: '{{task.title}}', type: 'text' },
      { name: 'count', value: '3', type: 'number' },
    ];
    const result = buildAction(form, context);
    expect(result.issues).toEqual([]);
    expect(result.action.steps).toEqual([expect.objectContaining({ params: { plain: 'hello', title: { template: '{{task.title}}', type: 'text' }, count: { template: '3', type: 'number' } } })]);
  });
  it('rejects invalid names, duplicates, over ten rows and unavailable fields', () => {
    const form = filledForm('task_created', 'run_skill');
    form.steps[0].params = Array.from({ length: 11 }, () => ({ name: 'Bad', value: '{{order.id}}', type: 'text' }));
    const issues = buildAction(form, context).issues;
    expect(issues).toContainEqual({ kind: 'paramCount', step: 0, row: 10 });
    expect(issues).toContainEqual({ kind: 'paramName', step: 0, row: 0 });
    expect(issues).toContainEqual({ kind: 'paramDuplicate', step: 0, row: 1 });
    expect(issues).toContainEqual({ kind: 'paramField', step: 0, row: 0, name: 'Bad', path: 'order.id' });
  });
  it('rejects malformed references and failed field loading', () => {
    const form = filledForm('task_created', 'run_skill');
    form.steps[0].paramsTouched = true;
    form.steps[0].params = [{ name: 'note', value: '{{ task.title }}', type: 'text' }];
    expect(buildAction(form, context).issues).toContainEqual({ kind: 'paramSyntax', step: 0, row: 0 });
    form.steps[0].params[0].value = '{{task.title}}';
    expect(buildAction(form).issues).toContainEqual({ kind: 'paramFieldsUnavailable', step: 0, row: 0 });
  });
});

describe('create_task content', () => {
  it('round trips exact UTF-8 limits, optional description and approval', () => {
    const limit = taskDescriptionBytes('task_created');
    expect(limit).toBe(15832);
    const state = filledForm('task_created', 'create_task');
    const title = '任'.repeat(132) + '🐾';
    const description = '文'.repeat(Math.floor(limit / 3)) + 'x'.repeat(limit % 3);
    Object.assign(state.steps[0], { taskTitle: title, taskDescription: description, requireApproval: true });
    const step = { type: 'create_task', target_agent: 'sales-lead', title, description, require_approval: true };
    const action = { type: 'steps', steps: [step] };
    expect(buildCreatePayload(state).payload?.action).toEqual(action);
    const saved = { ...TEMPLATE_RULE, action };
    const reopened = formStateFromRule(saved);
    expect(buildUpdatePayload(reopened, saved).fields).toEqual({});
    reopened.steps[0].taskDescription += 'x';
    expect(buildUpdatePayload(reopened, saved).fields).toBeNull();
    reopened.steps[0].taskDescription = '';
    expect(buildUpdatePayload(reopened, saved).fields?.action).toEqual({
      type: 'steps', steps: [{ ...step, description: '' }],
    });
    state.steps[0].taskDescription = '';
    expect(buildCreatePayload(state).payload).not.toBeNull();
  });

  it.each([['mcp_event', 15827], ['drive_file', 15832], ['agent_idle', 16000]] as const)(
    'reserves the fixed notice for %s', (event, bytes) => {
      const state = filledForm(event, 'create_task');
      state.steps[0].taskDescription = 'x'.repeat(bytes);
      expect(buildAction(state).issues).toEqual([]);
      state.steps[0].taskDescription += 'x';
      expect(buildAction(state).issues).toContainEqual({ kind: 'taskContent', step: 0 });
    },
  );

  it.each(['', '   ', 'a\nb', '\ttitle', 'a\u0085b', '任'.repeat(133) + 'xx'])('rejects invalid title %s', title => {
    const state = filledForm('task_created', 'create_task');
    state.steps[0].taskTitle = title;
    expect(buildCreatePayload(state).payload).toBeNull();
  });
});

describe('sequence task description budget', () => {
  it.each([
    ['agent_idle', 'task_created', false, 15832],
    ['task_created', 'mcp_event', false, 15827],
    ['mcp_event', 'agent_idle', true, 15827],
    ['task_updated', 'mcp_event', true, 15832],
    ['agent_idle', 'task_created', true, 16000],
    ['mcp_event', 'agent_idle', false, 16000],
  ] as const)('uses first=%s then=%s negate=%s', (first, then, negate, bytes) => {
    const sequence = { first: { event: first }, then: { event: then }, within_secs: 60, negate };
    const saved: AutopilotRule = { ...TEMPLATE_RULE, trigger_event: 'cron_tick', sequence,
      action: buildAction(filledForm('task_created', 'create_task')).action };
    const state = formStateFromRule(saved);
    expect(taskDescriptionLimit(state)).toBe(bytes);
    expect(state.triggerEvent).toBe('cron_tick');
    state.steps[0].taskDescription = '文'.repeat(Math.floor(bytes / 3)) + 'x'.repeat(bytes % 3);
    const updated = buildUpdatePayload(state, saved);
    expect(updated.issues).toEqual([]);
    expect(updated.fields?.action).toBeDefined();
    expect(updated.fields).not.toHaveProperty('trigger_event');
    expect(updated.fields).not.toHaveProperty('sequence');
    state.steps[0].taskDescription += 'x';
    expect(buildUpdatePayload(state, saved)).toEqual({ fields: null, issues: [{ kind: 'taskContent', step: 0 }] });
  });
});

describe('draft_mail', () => {
  it.each(['codrive', 'gmail'])('pins the %s mailbox and per-message approval', provider => {
    const state = filledForm('task_created', 'draft_mail');
    Object.assign(state.steps[0], { provider, body: '完整內容\n第二行' });
    const { action, issues } = buildAction(state);
    expect(issues).toEqual([]);
    expect(action).toMatchObject({ type: 'steps', steps: [{ provider, require_approval: true, mailbox: 'sales@example.test',
      to: 'customer@example.test', body: '完整內容\n第二行' }] });
    for (const change of [{ provider: 'other' }, { requireApproval: false }, { mailbox: '' },
      { to: 'two@example.test,another@example.test' }, { subject: 'a\nb' }, { body: '  ' }]) {
      expect(buildAction({ ...state, steps: [{ ...state.steps[0], ...change }] }).issues.length).toBeGreaterThan(0);
    }
  });
});
