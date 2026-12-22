/**
 * Autopilot rule wire contract + the dashboard rule form's payload builder.
 *
 * Every constant here MIRRORS a Rust source of truth. When the server side
 * changes, change this file in the same commit:
 *
 *  - `SERVER_TRIGGER_EVENTS`  ← `AUTOPILOT_CREATE_TRIGGER_EVENTS` in
 *    `crates/duduclaw-gateway/src/handlers/task_json.rs` (what a NEW rule may
 *    use). A Rust test (`autopilot_validation_tests`) parses this array, so
 *    keep it a plain array literal of string literals.
 *  - `LEGACY_TRIGGER_EVENTS`  ← `AUTOPILOT_LEGACY_TRIGGER_EVENTS` (refused on
 *    create, still accepted when a stored rule is updated; display/edit only).
 *  - `CONDITION_OPS`          ← `autopilot_engine::CONDITION_OPS`
 *    (`crates/duduclaw-gateway/src/autopilot_engine.rs`).
 *  - `ACTION_REQUIRED_FIELDS` ← `validate_autopilot_action` in `task_json.rs`.
 *  - `NOTIFY_CHANNELS`        ← `AutopilotEngine::action_notify` +
 *    `channel_sender::resolve_channel_target` (webchat is refused there).
 *  - `TRIGGER_FIELD_SUGGESTIONS` ← `AutopilotEvent::to_fields` in
 *    `autopilot_engine.rs` (task / activity payloads come from
 *    `task_row_to_json` / `activity_row_to_json` in `task_json.rs`).
 *
 * Conditions: an empty set (`{}`, absent, `null`, or `{ "all": [] }`) means
 * "always matches when the trigger fires". Malformed conditions are refused
 * on save with a message naming the path (`validate_autopilot_conditions`).
 * The form sends an explicit `{ all: [...] }` / `{ any: [...] }` group.
 * Action templates interpolate `{field.subfield}` (single braces).
 */

// ── Wire types ──────────────────────────────────────────────

export const SERVER_TRIGGER_EVENTS = [
  'task_created',
  'task_updated',
  'task_status_changed',
  'activity_new',
  'channel_message',
  'agent_idle',
  'run_at_risk',
  'os_file',
  'os_frontmost',
  'tick',
  'security_event',
  'odoo_event',
  'odoo_assignee',
  'mcp_event',
  'drive_file',
  'approval_created',
  'approval_resolved',
  'vendor_budget_reached',
  'delivery_failed',
] as const;

/**
 * Accepted only on stored rules. `cron_tick` is never emitted, so a rule on
 * it never fires; scheduled work belongs to the cron scheduler (the 例行工作
 * page, `/routines`). Shown and editable on existing rules, never offered.
 */
export const LEGACY_TRIGGER_EVENTS = ['cron_tick'] as const;

/** A trigger a new rule may use. */
export type AutopilotCreateTriggerEvent = (typeof SERVER_TRIGGER_EVENTS)[number];
/** Any trigger a stored rule may carry. */
export type AutopilotTriggerEvent =
  | AutopilotCreateTriggerEvent
  | (typeof LEGACY_TRIGGER_EVENTS)[number];

/** Triggers the rule form offers. */
export const FORM_TRIGGER_EVENTS: readonly AutopilotCreateTriggerEvent[] = SERVER_TRIGGER_EVENTS;

export function isProtectedRuleTrigger(trigger: string): boolean {
  return trigger === 'odoo_assignee' || trigger === 'approval_created' || trigger === 'approval_resolved' || trigger === 'vendor_budget_reached' || trigger === 'delivery_failed';
}

export const CONDITION_OPS = [
  'eq',
  'neq',
  'in',
  'not_in',
  'gt',
  'gte',
  'lt',
  'lte',
  'contains',
  'starts_with',
] as const;

export type ConditionOp = (typeof CONDITION_OPS)[number];

export interface AutopilotConditionLeaf {
  field: string;
  op: string;
  value: unknown;
}

/** Engine condition tree: a leaf, an `all` / `any` group, or `null` (always). */
export type AutopilotCondition =
  | AutopilotConditionLeaf
  | { all: AutopilotCondition[] }
  | { any: AutopilotCondition[] }
  | Record<string, unknown>
  | null;

/** Action types the server accepts (`proactive_notify` is not offered in the form). */
export type AutopilotActionType = 'delegate' | 'notify' | 'run_skill' | 'proactive_notify' | 'create_task' | 'draft_mail' | 'webhook';

export interface AutopilotAction {
  type: AutopilotActionType | string;
  target_agent?: string;
  prompt?: string;
  skill_name?: string;
  channel?: string;
  chat_id?: string;
  text?: string;
  /** Legacy key written by the pre-v1.67.1 form; the server never read it. */
  agent_id?: string;
  /** Optional extras (`screen`, `context_ticks`, …) the form keeps verbatim. */
  [key: string]: unknown;
}

export interface ActiveWindow {
  days: number[];
  start: string;
  end: string;
  timezone: string | null;
}
export interface ParamDraft {
  name: string;
  value: string;
  type: 'text' | 'number' | 'id' | 'date';
}
export interface WebhookDestination {
  destination: string;
  revision: string;
  fields: string[];
  event: string;
  private: boolean;
}

export interface BuildContext {
  webhooks?: readonly WebhookDestination[];
  driveWatchIds?: readonly string[];
  companyZone?: string | null;
  templateFields?: readonly string[];
}

export interface AutopilotRule {
  id: string;
  name: string;
  enabled: boolean;
  trigger_event: AutopilotTriggerEvent | string;
  conditions: AutopilotCondition;
  action: AutopilotAction;
  created_at: string;
  last_triggered_at?: string | null;
  trigger_count: number;
  /** Present only for event-sequence rules; null otherwise. */
  sequence?: unknown;
  /** Provenance of rules induced from behaviour; null for hand-authored rules. */
  metadata?: unknown;
  active_window?: unknown;
  run_policy?: unknown;
  owner_department?: string | null;
  created_by_user_id?: string | null;
  updated_by_user_id?: string | null;
  updated_at?: string | null;
  creator_access_lost?: boolean | null;
}

export interface AutopilotCreateParams {
  owner_department?: string;
  active_window?: ActiveWindow | null;
  run_policy?: { outside_window: 'skip' } | null;
  name: string;
  trigger_event: AutopilotCreateTriggerEvent;
  conditions: AutopilotCondition;
  action: AutopilotAction;
}

export interface AutopilotUpdateFields {
  owner_department?: string;
  active_window?: ActiveWindow | null;
  run_policy?: { outside_window: 'skip' } | null;
  name?: string;
  trigger_event?: AutopilotTriggerEvent | string;
  conditions?: AutopilotCondition;
  action?: AutopilotAction;
  enabled?: boolean;
}

// ── Form vocabulary ─────────────────────────────────────────

export const FORM_ACTION_TYPES = ['delegate', 'notify', 'run_skill', 'create_task', 'draft_mail'] as const;
export type FormActionType = (typeof FORM_ACTION_TYPES)[number] | 'webhook';
export const PROTECTED_TRIGGER_ACTION_TYPES = ['delegate', 'run_skill', 'wait'] as const;

export const ACTION_REQUIRED_FIELDS: Record<FormActionType, readonly string[]> = {
  delegate: ['target_agent', 'prompt'],
  notify: ['channel', 'chat_id', 'text'],
  run_skill: ['target_agent', 'skill_name'],
  create_task: ['target_agent', 'title'],
  draft_mail: ['target_agent', 'provider', 'mailbox', 'to', 'subject', 'body'],
  webhook: [],
};

/** Every key the form owns on an action object; anything else is kept as-is. */
const FORM_OWNED_ACTION_KEYS = new Set([
  'type',
  'agent_id',
  'prompt_template',
  'description',
  'require_approval',
  'minutes',
  'params',
  ...Object.values(ACTION_REQUIRED_FIELDS).flat(),
]);

export const NOTIFY_CHANNELS = [
  'telegram',
  'line',
  'discord',
  'slack',
  'whatsapp',
  'feishu',
  'googlechat',
  'teams',
  'wecom',
  'dingtalk',
] as const;

/** Field names each event exposes to conditions (suggestions; any name is accepted). */
export const TRIGGER_FIELD_SUGGESTIONS: Record<AutopilotTriggerEvent, readonly string[]> = {
  task_created: ['task.title', 'task.priority', 'task.status', 'task.assigned_to', 'task.tags'],
  task_updated: ['task.title', 'task.priority', 'task.status', 'task.assigned_to', 'task.tags'],
  task_status_changed: ['from', 'to', 'task.priority', 'task.assigned_to', 'task.title'],
  activity_new: ['activity.type', 'activity.agent_id', 'activity.summary'],
  channel_message: ['text', 'channel', 'agent_id'],
  agent_idle: ['agent_id', 'idle_minutes'],
  cron_tick: ['now'],
  run_at_risk: ['agent_id', 'level', 'score', 'reasons'],
  os_file: ['agent_id', 'kind', 'extension', 'file_name', 'path'],
  os_frontmost: ['agent_id', 'app', 'window_title', 'prev_app'],
  tick: ['source'],
  security_event: ['severity', 'event_type', 'agent_id', 'source'],
  odoo_event: ['event_type', 'model', 'record_id'],
  drive_file: ['watch_id', 'kind', 'mime_type', 'file_id', 'name', 'modified_time', 'web_link'],
  approval_created: ['status', 'agent_id', 'approval_id', 'event_id'],
  approval_resolved: ['status', 'agent_id', 'approval_id', 'event_id'],
  odoo_assignee: ['model', 'record_id', 'kind', 'company_id', 'write_date'],
  vendor_budget_reached: ['vendor', 'month_key', 'event_id'],
  delivery_failed: ['source', 'event_id'],
  mcp_event: ['server', 'name', 'agent_id', 'lane', 'suspicious'],
};

/** Triggers whose interesting fields are defined by the operator's own data. */
export const FREE_FORM_FIELD_TRIGGERS: ReadonlySet<string> = new Set(['tick', 'odoo_event', 'mcp_event']);

// ── Form state ──────────────────────────────────────────────

export interface ConditionRow {
  field: string;
  op: ConditionOp;
  /** What the person typed (lists are comma separated). */
  valueText: string;
  /**
   * The exact value loaded from a saved rule. Kept until the person edits
   * this row's operator or value, so an untouched `"3"` stays a string.
   */
  typedValue?: unknown;
}

export interface RuleFormState {
  name: string;
  triggerEvent: string;
  match: 'all' | 'any';
  conditions: ConditionRow[];
  /** Set when the saved conditions cannot be shown as a flat list; never re-sent. */
  conditionsLocked: boolean;
  /** Set once the person changes any condition (edit mode sends conditions only then). */
  conditionsTouched: boolean;
  /** Unknown actions or step types stay locked and are never re-sent. */
  actionLocked: boolean;
  /** Event-sequence rules: trigger and conditions are not the form's to change. */
  sequenceRule: boolean;
  sequenceContentEvent?: string;
  steps: StepDraft[];
  /** Preserve the existing envelope and extensions even with a single step. */
  stepsEnvelope: boolean;
  windowTouched?: boolean;
  screen?: unknown;
  active_window?: unknown;
  run_policy?: unknown;
}

export interface StepDraft {
  destination?: string;
  revision?: string;
  fields?: string[];
  actionType: FormActionType | 'wait';
  targetAgent: string;
  provider: string;
  mailbox: string;
  to: string;
  subject: string;
  body: string;
  taskTitle: string;
  taskDescription: string;
  prompt: string;
  skillName: string;
  channel: string;
  chatId: string;
  text: string;
  minutes: number;
  requireApproval: boolean;
  params: ParamDraft[];
  paramsTouched?: boolean;
  /** Unowned fields travel with the step when reordered. */
  original?: AutopilotAction;
}

export function emptyStep(actionType: StepDraft['actionType'] = 'delegate', defaultAgent = ''): StepDraft {
  return {
    provider: 'codrive', mailbox: '', to: '', subject: '', body: '',
    actionType, targetAgent: defaultAgent, taskTitle: '', taskDescription: '', prompt: '', skillName: '',
    channel: 'telegram', chatId: '', text: '', minutes: 1, requireApproval: actionType === 'draft_mail', params: [],
  };
}

export function emptyRuleForm(defaultAgent = ''): RuleFormState {
  return {
    name: '', triggerEvent: 'task_created', match: 'all', conditions: [],
    conditionsLocked: false, conditionsTouched: false, actionLocked: false,
    sequenceRule: false, steps: [emptyStep('delegate', defaultAgent)], stepsEnvelope: false,
  };
}

// ── Value parsing ───────────────────────────────────────────

function sequenceContentEvent(sequence: unknown): string | undefined {
  if (!sequence || typeof sequence !== 'object') return undefined;
  const spec = sequence as Record<string, unknown>;
  if (spec.negate !== undefined && typeof spec.negate !== 'boolean') return undefined;
  const step = spec.negate ? spec.first : spec.then;
  if (!step || typeof step !== 'object' || !('event' in step) || typeof step.event !== 'string') return undefined;
  return step.event;
}

export function taskDescriptionLimit(state: RuleFormState): number {
  // Keep the largest fixed notice reserved for a malformed legacy sequence.
  return taskDescriptionBytes(state.sequenceRule ? state.sequenceContentEvent ?? 'mcp_event' : state.triggerEvent);
}

// Fixed UTF-8 bytes including both newlines, mirrored from the gateway.
// Dynamic perception warnings and expanded templates are checked at execution.
const utf8 = new TextEncoder();
export function taskDescriptionBytes(event: string): number {
  if (event === 'mcp_event') return 16_000 - 173;
  if (['drive_file', 'channel_message', 'odoo_event', 'task_created', 'task_updated',
    'task_status_changed', 'activity_new', 'tick'].includes(event)) return 16_000 - 168;
  return 16_000;
}

export type BuildIssue =
  | { kind: 'mailContent'; step: number }
  | { kind: 'taskContent'; step: number }
  | { kind: 'driveWatch' | 'driveKinds' | 'driveMime' }
  | { kind: 'windowTime' | 'windowDays' | 'windowZone' | 'windowZoneInvalid' }
  | { kind: 'paramCount' | 'paramName' | 'paramDuplicate' | 'paramSyntax' | 'paramLength'; step: number; row: number }
  | { kind: 'paramField'; step: number; row: number; name: string; path: string }
  | { kind: 'paramFieldsUnavailable'; step: number; row: number }
  | { kind: 'missing'; field: string; step?: number }
  | { kind: 'stepCount' | 'waitDuration' | 'waitOrder'; steps: number[] }
  | { kind: 'webhook' | 'approvalQueueStep'; step: number }
  | { kind: 'budgetScreen' | 'deliveryScreen' | 'odooAssignment' }
  | { kind: 'conditionField'; row: number }
  | { kind: 'conditionValue'; row: number }
  | { kind: 'conditionNumber'; row: number };

const NUMBER_RE = /^-?\d+(\.\d+)?$/;
const LIST_SPLIT_RE = /[,，、]/;

/** `"12"` → 12, `"true"` → true, anything else stays text. */
function coerceScalar(raw: string): unknown {
  const s = raw.trim();
  if (NUMBER_RE.test(s)) return Number(s);
  if (s === 'true') return true;
  if (s === 'false') return false;
  return s;
}

/** Parse one row's value for its operator; `undefined` + issue on bad input. */
export function parseConditionValue(
  op: ConditionOp,
  raw: string,
): { value: unknown } | { issue: 'conditionValue' | 'conditionNumber' } {
  const s = raw.trim();
  switch (op) {
    case 'gt':
    case 'gte':
    case 'lt':
    case 'lte': {
      if (!NUMBER_RE.test(s)) return { issue: 'conditionNumber' };
      return { value: Number(s) };
    }
    case 'in':
    case 'not_in': {
      const items = s
        .split(LIST_SPLIT_RE)
        .map((p) => p.trim())
        .filter((p) => p.length > 0);
      if (items.length === 0) return { issue: 'conditionValue' };
      return { value: items.map(coerceScalar) };
    }
    case 'contains':
    case 'starts_with':
      if (!s) return { issue: 'conditionValue' };
      return { value: s };
    default:
      if (!s) return { issue: 'conditionValue' };
      return { value: coerceScalar(s) };
  }
}

// ── Builders ────────────────────────────────────────────────

export function buildConditions(
  state: Pick<RuleFormState, 'match' | 'conditions'>,
): { conditions: AutopilotCondition; issues: BuildIssue[] } {
  const issues: BuildIssue[] = [];
  const leaves: AutopilotConditionLeaf[] = [];
  state.conditions.forEach((row, i) => {
    const field = row.field.trim();
    if (!field) {
      issues.push({ kind: 'conditionField', row: i });
      return;
    }
    if (row.typedValue !== undefined) {
      leaves.push({ field, op: row.op, value: row.typedValue });
      return;
    }
    const parsed = parseConditionValue(row.op, row.valueText);
    if ('issue' in parsed) {
      issues.push({ kind: parsed.issue, row: i });
      return;
    }
    leaves.push({ field, op: row.op, value: parsed.value });
  });
  const conditions: AutopilotCondition =
    state.match === 'any' ? { any: leaves } : { all: leaves };
  return { conditions, issues };
}

export const DRIVE_EVENT_KINDS = ['created', 'modified', 'removed'] as const;
export type DriveEventKind = (typeof DRIVE_EVENT_KINDS)[number];
export interface DriveWatchSummary {
  id: string;
  folder_id: string;
  folder_name: string;
  state: 'active' | 'paused';
  last_ok: string | null;
  last_error: string | null;
  error_code: string | null;
  backoff_secs: number;
  next_poll_at: number;
}
export function driveFolderId(input: string): string | null {
  const text = input.trim();
  const valid = (value: string) => /^[A-Za-z0-9_-]{1,256}$/.test(value);
  if (valid(text)) return text;
  try {
    const url = new URL(text);
    if (url.protocol !== 'https:' || url.hostname !== 'drive.google.com' || url.port || url.username || url.password) return null;
    const match = /^\/drive\/(?:u\/\d+\/)?folders\/([A-Za-z0-9_-]{1,256})\/?$/.exec(url.pathname);
    return match?.[1] ?? null;
  } catch { return null; }
}

export interface DriveWatchList {
  watches: DriveWatchSummary[];
  limit: number;
  connection_error: string | null;
}

/** Only edit the picker-shaped conjunction; preserve advanced saved trees. */
export function driveSelection(state: Pick<RuleFormState, 'match' | 'conditions' | 'conditionsLocked'>) {
  if (state.conditionsLocked || state.match !== 'all') return null;
  const rows = state.conditions;
  if (new Set(rows.map(row => row.field)).size !== rows.length || rows.some(row =>
    !((row.field === 'watch_id' && row.op === 'eq') || (row.field === 'kind' && row.op === 'in')
      || (row.field === 'mime_type' && row.op === 'starts_with')))) return null;
  const watch = rows.find(row => row.field === 'watch_id');
  const kind = rows.find(row => row.field === 'kind');
  const mime = rows.find(row => row.field === 'mime_type');
  const watchId = watch?.typedValue ?? watch?.valueText ?? '';
  const kinds = kind?.typedValue ?? (kind?.valueText ? kind.valueText.split(',').map(v => v.trim()) : []);
  const mimePrefix = mime?.typedValue ?? mime?.valueText ?? '';
  if (typeof watchId !== 'string' || typeof mimePrefix !== 'string' || !Array.isArray(kinds)
    || !kinds.every(k => DRIVE_EVENT_KINDS.includes(k))) return null;
  return { watchId, kinds: kinds as DriveEventKind[], mimePrefix };
}

export function driveConditionRows(watchId: string, kinds: readonly DriveEventKind[], mimePrefix = ''): ConditionRow[] {
  return [
    { field: 'watch_id', op: 'eq', valueText: watchId, typedValue: watchId },
    { field: 'kind', op: 'in', valueText: kinds.join(', '), typedValue: [...kinds] },
    ...(mimePrefix ? [{ field: 'mime_type', op: 'starts_with' as const, valueText: mimePrefix, typedValue: mimePrefix }] : []),
  ];
}

function validateDrive(state: RuleFormState, context: BuildContext): BuildIssue[] {
  if (state.triggerEvent !== 'drive_file' || state.sequenceRule) return [];
  const selection = driveSelection(state);
  const issues: BuildIssue[] = [];
  if (!selection || !context.driveWatchIds?.includes(selection.watchId)) issues.push({ kind: 'driveWatch' });
  if (!selection?.kinds.length) issues.push({ kind: 'driveKinds' });
  if (selection?.mimePrefix && !/^[a-zA-Z0-9!#$&^_.+-]+\/[a-zA-Z0-9!#$&^_.+-]*$/.test(selection.mimePrefix)) issues.push({ kind: 'driveMime' });
  return issues;
}

/** Build steps without moving per-step approval or extras onto the envelope. */
export function buildAction(
  state: RuleFormState,
  context: BuildContext = {},
): { action: AutopilotAction; issues: BuildIssue[] } {
  const issues: BuildIssue[] = [];
  const drafts = state.steps;
  const assignment = state.triggerEvent === 'odoo_assignee';
  if (assignment && state.sequenceRule) {
    issues.push({ kind: 'odooAssignment' });
  }
  if (drafts.length < 1 || drafts.length > 5) {
    issues.push({ kind: 'stepCount', steps: drafts.map((_, i) => i).filter(i => i >= 5) });
  }
  const waits = drafts.flatMap((s, i) => s.actionType === 'wait' ? [i] : []);
  const invalidWaits = waits.filter(i => !Number.isInteger(drafts[i].minutes) || drafts[i].minutes < 1 || drafts[i].minutes > 1440);
  if (waits.reduce((sum, i) => sum + drafts[i].minutes, 0) > 1440) invalidWaits.push(...waits);
  if (invalidWaits.length) issues.push({ kind: 'waitDuration', steps: [...new Set(invalidWaits)] });
  const invalidOrder = waits.filter(i => i === drafts.length - 1 || drafts[i + 1]?.actionType === 'wait' || drafts[i - 1]?.actionType === 'wait');
  if (invalidOrder.length) issues.push({ kind: 'waitOrder', steps: invalidOrder });

  const steps = drafts.map((step, index): AutopilotAction => {
    if (step.actionType === 'wait') return { type: 'wait', minutes: step.minutes };
    if (isProtectedRuleTrigger(state.triggerEvent) && (!PROTECTED_TRIGGER_ACTION_TYPES.some(type => type === step.actionType) || (!assignment && step.requireApproval))) {
      issues.push({ kind: 'approvalQueueStep', step: index });
    }
    if (step.actionType === 'webhook') {
      const { destination, revision, fields = [] } = step;
      const approved = context.webhooks?.find(d => d.destination === destination && d.revision === revision && d.event === state.triggerEvent);
      if (!approved || state.sequenceRule || step.requireApproval || !fields.length || fields.length > 32
        || fields.length !== new Set(fields).size || fields.some(field => !approved.fields.includes(field))) {
        issues.push({ kind: 'webhook', step: index });
      }
      return { type: 'webhook', destination, revision, fields };
    }
    const rest = Object.fromEntries(Object.entries(step.original ?? {}).filter(([key]) => {
      if (['provider', 'mailbox', 'to', 'subject', 'body'].includes(key)) {
        return step.actionType !== 'draft_mail' && step.original?.type !== 'draft_mail';
      }
      if (key === 'title' || key === 'description') {
        return step.actionType !== 'create_task' && step.original?.type !== 'create_task';
      }
      return !FORM_OWNED_ACTION_KEYS.has(key);
    }));
    const values: Record<string, string> = {
      provider: step.provider, mailbox: step.mailbox, to: step.to, subject: step.subject, body: step.body,
      target_agent: assignment ? '$odoo_assignee' : step.targetAgent === '$odoo_assignee' ? '' : step.targetAgent, prompt: step.prompt, skill_name: step.skillName,
      channel: step.channel, chat_id: step.chatId, text: step.text, title: step.taskTitle,
    };
    const action: AutopilotAction = { ...rest, type: step.actionType };
    for (const key of ACTION_REQUIRED_FIELDS[step.actionType]) {
      // Keep untouched wire strings exact, including whitespace.
      action[key] = step.original?.[key] === values[key] ? values[key] : values[key].trim();
      if (!values[key].trim()) issues.push({ kind: 'missing', field: key, step: index });
    }
    if (step.actionType === 'draft_mail') {
      const address = (value: string) => value.length <= 254 && /^[a-zA-Z0-9._+-]+@[a-zA-Z0-9_+-]+(?:\.[a-zA-Z0-9_+-]+)+$/u.test(value);
      if (!step.requireApproval || !['codrive', 'gmail'].includes(step.provider)
        || !address(step.mailbox) || !address(step.to) || /\p{Cc}/u.test(step.subject)
        || /\p{Cc}/u.test(step.body.replace(/[\n\t]/gu, ''))
        || Array.from(step.subject).length > 300 || Array.from(step.body).length > 20_000) {
        issues.push({ kind: 'mailContent', step: index });
      }
      action.require_approval = true;
    }
    if (step.actionType === 'create_task') {
      if (/\p{Cc}/u.test(step.taskTitle) || utf8.encode(step.taskTitle).length > 400
        || utf8.encode(step.taskDescription).length > taskDescriptionLimit(state)) {
        issues.push({ kind: 'taskContent', step: index });
      }
      if (step.taskDescription || step.original?.description !== undefined) action.description = step.taskDescription;
    }
    if (step.actionType === 'run_skill') {
      const rows = step.params;
      if (rows.length > 10) issues.push({ kind: 'paramCount', step: index, row: 10 });
      const names = new Set<string>();
      rows.forEach((row, i) => {
        const issue = (kind: 'paramName' | 'paramDuplicate' | 'paramSyntax' | 'paramLength') => issues.push({ kind, step: index, row: i });
        if (!/^[a-z][a-z0-9_]{0,31}$/.test(row.name)) issue('paramName');
        if (names.has(row.name)) issue('paramDuplicate');
        names.add(row.name);
        if ([...row.value].length > 500) issue('paramLength');
        const refs = [...row.value.matchAll(/\{\{([^{}]*)\}\}/g)];
        if (/[{}]/.test(row.value.replace(/\{\{[^{}]*\}\}/g, '')) || refs.some(m => !/^[a-z0-9_]{1,64}(\.[a-z0-9_]{1,64}){0,3}$/.test(m[1]))) issue('paramSyntax');
        for (const ref of refs) {
          if (!context.templateFields) {
            if (step.paramsTouched || Object.hasOwn(context, 'templateFields')) issues.push({ kind: 'paramFieldsUnavailable', step: index, row: i });
          } else if (!templateFieldAllowed(ref[1], context.templateFields)) {
            issues.push({ kind: 'paramField', step: index, row: i, name: row.name, path: ref[1] });
          }
        }
      });
      if (step.paramsTouched || !step.original?.params) {
        if (rows.length || step.original?.params) action.params = Object.fromEntries(rows.map(row => [row.name,
          row.value.includes('{{') || row.type !== 'text' ? { template: row.value, type: row.type } : row.value]));
      } else action.params = step.original.params;
    }
    if (step.actionType !== 'draft_mail' && (step.requireApproval || step.original?.require_approval === false)) action.require_approval = step.requireApproval;
    return action;
  });
  if (state.screen !== undefined) {
    if (state.triggerEvent === 'vendor_budget_reached') issues.push({ kind: 'budgetScreen' });
    if (state.triggerEvent === 'delivery_failed') issues.push({ kind: 'deliveryScreen' });
  }
  const useEnvelope = assignment || state.stepsEnvelope || state.triggerEvent === 'delivery_failed' || steps.length !== 1 || steps[0]?.type === 'wait'
    || steps[0]?.type === 'create_task' || steps[0]?.type === 'draft_mail' || steps[0]?.type === 'webhook'
    || drafts.some(s => s.requireApproval || s.original?.require_approval !== undefined || s.original?.params != null || s.params.length > 0)
    || state.active_window != null || state.run_policy != null;
  if (!useEnvelope) return { action: steps[0], issues };
  // screen belongs to the envelope, never copied to its single legacy step.
  if (!state.stepsEnvelope) for (const step of steps) delete step.screen;
  return {
    action: { type: 'steps', steps, ...(state.screen !== undefined ? { screen: state.screen } : {}) },
    issues,
  };
}

export function buildCreatePayload(
  state: RuleFormState,
  context: BuildContext = {},
): { payload: AutopilotCreateParams | null; issues: BuildIssue[] } {
  const issues: BuildIssue[] = [];
  if (!state.name.trim()) issues.push({ kind: 'missing', field: 'name' });
  const cond = buildConditions(state);
  const act = buildAction(state, context);
  issues.push(...cond.issues, ...act.issues, ...validateWindow(state, context), ...validateDrive(state, context));
  if (issues.length > 0) return { payload: null, issues };
  return {
    payload: {
      name: state.name.trim(),
      trigger_event: state.triggerEvent as AutopilotCreateTriggerEvent,
      conditions: cond.conditions,
      action: act.action,
      ...(state.windowTouched || state.active_window != null ? windowPayload(state) : {}),
    },
    issues,
  };
}

/** Key-order-independent JSON, for "did this change" checks. */
export function stableStringify(v: unknown): string {
  if (Array.isArray(v)) return `[${v.map(stableStringify).join(',')}]`;
  if (v && typeof v === 'object') {
    const entries = Object.keys(v as Record<string, unknown>)
      .sort()
      .map((k) => `${JSON.stringify(k)}:${stableStringify((v as Record<string, unknown>)[k])}`);
    return `{${entries.join(',')}}`;
  }
  return JSON.stringify(v ?? null);
}

/**
 * Build an `autopilot.update` field set holding only what changed. Fields the
 * form could not represent (locked conditions/action, sequence rules) are
 * never sent, so the server keeps them exactly as stored.
 */
export function buildUpdatePayload(
  state: RuleFormState,
  original: AutopilotRule,
  context: BuildContext = {},
): { fields: AutopilotUpdateFields | null; issues: BuildIssue[] } {
  const issues: BuildIssue[] = [];
  const fields: AutopilotUpdateFields = {};
  const name = state.name.trim();
  if (!name) issues.push({ kind: 'missing', field: 'name' });
  else if (name !== original.name) fields.name = name;

  if (!state.sequenceRule && state.triggerEvent !== original.trigger_event) {
    fields.trigger_event = state.triggerEvent;
  }

  if (!state.conditionsLocked && !state.sequenceRule && state.conditionsTouched) {
    const cond = buildConditions(state);
    issues.push(...cond.issues);
    if (stableStringify(cond.conditions) !== stableStringify(original.conditions)) {
      fields.conditions = cond.conditions;
    }
  }

  if (!state.actionLocked) {
    const act = buildAction(state, context);
    issues.push(...act.issues);
    if (stableStringify(act.action) !== stableStringify(original.action)) {
      fields.action = act.action;
    }
  }

  issues.push(...validateWindow(state, context));
  if (state.conditionsTouched || state.triggerEvent !== original.trigger_event) issues.push(...validateDrive(state, context));
  if (state.windowTouched) {
    Object.assign(fields, windowPayload(state));
  }
  if (issues.length > 0) return { fields: null, issues };
  return { fields, issues };
}

// ── Loading a saved rule ────────────────────────────────────

function isScalar(v: unknown): v is string | number | boolean {
  return typeof v === 'string' || typeof v === 'number' || typeof v === 'boolean';
}

function leafToRow(c: unknown): ConditionRow | null {
  if (!c || typeof c !== 'object' || Array.isArray(c)) return null;
  const obj = c as Record<string, unknown>;
  const keys = Object.keys(obj);
  if (keys.some((k) => k !== 'field' && k !== 'op' && k !== 'value')) return null;
  const field = obj.field;
  const op = (obj.op ?? 'eq') as string;
  if (typeof field !== 'string' || !field) return null;
  if (!(CONDITION_OPS as readonly string[]).includes(op)) return null;
  const value = obj.value;
  let valueText: string;
  if (isScalar(value)) valueText = String(value);
  else if (Array.isArray(value) && value.every(isScalar)) valueText = value.map(String).join(', ');
  else return null;
  return { field, op: op as ConditionOp, valueText, typedValue: value };
}

/** Saved conditions → flat rows, or `null` when they cannot be shown as such. */
export function conditionsToRows(
  conditions: AutopilotCondition | undefined,
): { match: 'all' | 'any'; rows: ConditionRow[] } | null {
  if (conditions == null) return { match: 'all', rows: [] };
  if (typeof conditions !== 'object' || Array.isArray(conditions)) return null;
  const obj = conditions as Record<string, unknown>;
  const keys = Object.keys(obj);
  // `{}` is the empty set: always matches, same as "no condition".
  if (keys.length === 0) return { match: 'all', rows: [] };
  for (const group of ['all', 'any'] as const) {
    if (keys.length === 1 && keys[0] === group) {
      const list = obj[group];
      if (!Array.isArray(list)) return null;
      const rows = list.map(leafToRow);
      if (rows.some((r) => r === null)) return null;
      return { match: group, rows: rows as ConditionRow[] };
    }
  }
  const single = leafToRow(obj);
  return single ? { match: 'all', rows: [single] } : null;
}

export function formStateFromRule(rule: AutopilotRule, defaultAgent = ''): RuleFormState {
  const base = emptyRuleForm(defaultAgent);
  const sequenceRule = rule.sequence != null;
  const parsed = conditionsToRows(rule.conditions);
  const action = rule.action ?? ({ type: '' } as AutopilotAction);
  const wireSteps = action.type === 'steps' ? action.steps : [action];
  const editable = Array.isArray(wireSteps) && wireSteps.every(step => step && typeof step === 'object'
    && ([...FORM_ACTION_TYPES, 'wait'].includes(step.type) || (step.type === 'webhook' && action.type === 'steps'
      && Object.keys(step).every(key => ['type', 'destination', 'revision', 'fields'].includes(key))
      && typeof step.destination === 'string' && /^[a-z0-9_]{1,64}$/.test(step.destination)
      && typeof step.revision === 'string' && /^[0-9a-f]{64}$/.test(step.revision)
      && Array.isArray(step.fields) && step.fields.every((field: unknown) => typeof field === 'string' && /^[a-z0-9_]{1,64}$/.test(field)))));
  const str = (v: unknown) => (typeof v === 'string' ? v : '');
  const steps: StepDraft[] = editable ? (wireSteps as AutopilotAction[]).map(step => ({
    ...emptyStep(step.type as StepDraft['actionType'], defaultAgent),
    targetAgent: str(step.target_agent) || str(step.agent_id) || defaultAgent,
    provider: str(step.provider), mailbox: str(step.mailbox), to: str(step.to), subject: str(step.subject), body: str(step.body),
    ...(step.type === 'webhook' ? { destination: str(step.destination), revision: str(step.revision), fields: step.fields as string[] } : {}),
    taskTitle: str(step.title), taskDescription: str(step.description),
    prompt: str(step.prompt) || str(step.prompt_template), skillName: str(step.skill_name),
    channel: str(step.channel) || 'telegram', chatId: str(step.chat_id), text: str(step.text),
    minutes: typeof step.minutes === 'number' ? step.minutes : 1,
    requireApproval: step.require_approval === true, original: step,
    params: Object.entries((step.params && typeof step.params === 'object' ? step.params : {}) as Record<string, unknown>).map(([name, value]) => {
      const spec = value && typeof value === 'object' ? value as { template?: string; type?: ParamDraft['type'] } : null;
      return { name, value: typeof value === 'string' ? value : spec?.template ?? String(value), type: spec?.type ?? 'text' };
    }),
  })) : base.steps;
  return {
    ...base,
    name: rule.name,
    triggerEvent: rule.trigger_event,
    match: parsed?.match ?? 'all',
    conditions: parsed?.rows ?? [],
    conditionsLocked: parsed === null,
    sequenceRule,
    sequenceContentEvent: sequenceContentEvent(rule.sequence),
    actionLocked: !editable,
    steps,
    stepsEnvelope: action.type === 'steps',
    screen: action.screen,
    active_window: rule.active_window,
    run_policy: rule.run_policy,
  };
}

/** Short "who/where" label for a rule's action in the list. */
export function ruleActionTarget(action: AutopilotAction | undefined): string {
  if (!action) return '';
  const str = (v: unknown) => (typeof v === 'string' ? v : '');
  if (action.type === 'notify' || action.type === 'proactive_notify') {
    return str(action.channel);
  }
  return str(action.target_agent) || str(action.agent_id);
}

export function templateFieldAllowed(path: string, fields: readonly string[]): boolean {
  return fields.includes(path) || fields.some(field => field.endsWith('.*')
    && path.startsWith(field.slice(0, -1)) && /^[a-z0-9_]{1,64}$/.test(path.slice(field.length - 1)));
}

function windowPayload(state: RuleFormState) {
  return { active_window: (state.active_window ?? null) as ActiveWindow | null,
    run_policy: state.active_window ? { outside_window: 'skip' as const } : null };
}
function validateWindow(state: RuleFormState, context: BuildContext): BuildIssue[] {
  const window = state.active_window as ActiveWindow | null | undefined;
  if (!window) return [];
  const issues: BuildIssue[] = [];
  if (!window.days?.length || window.days.some(day => !Number.isInteger(day) || day < 1 || day > 7)) issues.push({ kind: 'windowDays' });
  const time = /^(?:[01][0-9]|2[0-3]):[0-5][0-9]$/;
  if (!time.test(window.start) || !time.test(window.end) || window.start >= window.end) issues.push({ kind: 'windowTime' });
  if (!window.timezone && !context.companyZone) issues.push({ kind: 'windowZone' });
  if (window.timezone) {
    try { new Intl.DateTimeFormat('en', { timeZone: window.timezone }); }
    catch { issues.push({ kind: 'windowZoneInvalid' }); }
  }
  return issues;
}

export const EVENT_FIELD_LABELS: Record<string, string> = {
  'task.id': 'taskId', task_id: 'taskId', 'task.title': 'taskTitle',
  'task.description': 'description', 'task.status': 'status', 'task.priority': 'priority',
  'task.assigned_to': 'agent', 'task.created_by': 'creator', 'task.deadline_at': 'deadline', 'task.tags': 'tags',
  to: 'newStatus', from: 'oldStatus', agent_id: 'agent', 'activity.agent_id': 'agent',
  'activity.event_type': 'eventType', 'activity.summary': 'summary', text: 'text', channel: 'channel',
  idle_minutes: 'idleMinutes', level: 'level', score: 'score', file_name: 'fileName', extension: 'extension',
  kind: 'kind', app: 'app', window_title: 'windowTitle', source: 'source', ts: 'time',
  event_type: 'eventType', model: 'model', record_id: 'recordId', name: 'eventName', server: 'server',
  event_id: 'eventId', severity: 'severity',
};
export function eventFieldLabel(path: string, t: (id: string) => string): string {
  return EVENT_FIELD_LABELS[path] ? t(`autopilot.eventField.${EVENT_FIELD_LABELS[path]}`) : path.split('.').at(-1) ?? path;
}
export function paramPreview(value: string, label: (path: string) => string): string {
  return value.replace(/\{\{([^{}]+)\}\}/g, (_, path: string) => `〔${label(path)}〕`);
}
export function windowSummary(window: ActiveWindow, t: (id: string) => string, companyZone?: string | null): string {
  const days = [...new Set(window.days)].sort((a, b) => a - b);
  const label = (day: number) => t(`autopilot.window.weekday.${day}`);
  const consecutive = days.length > 1 && days.every((day, i) => i === 0 || day === days[i - 1] + 1);
  const shown = consecutive ? `${label(days[0])}${t('autopilot.window.through')}${label(days.at(-1)!)}` : days.map(label).join('、');
  return `${shown} ${window.start}–${window.end}${window.timezone && window.timezone !== companyZone ? ` · ${window.timezone}` : ''}`;
}
