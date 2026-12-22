/**
 * v1.82 (H1): the frozen action of an `autopilot_action` approval card —
 * exactly what runs once an Admin approves (`autopilot_approval.rs`
 * `FrozenDispatch::approval_payload`). Every string is kept COMPLETE: no
 * truncation anywhere (a benign prefix could hide what follows). The payload
 * is untrusted DATA: a field of the wrong type makes the whole card
 * unrenderable (`null`), and the view then refuses to offer Approve.
 */
export type AutopilotActionType = 'delegate' | 'run_skill' | 'notify' | 'proactive_notify' | 'create_task' | 'draft_mail';

export interface AutopilotActionCard {
  dispatchId: string;
  ruleId: string;
  ruleName: string;
  /** Full rule revision digest (never shortened). */
  ruleHash: string;
  event: string;
  eventRef: string;
  sourceAgent?: string;
  actionType: AutopilotActionType;
  targetAgent?: string;
  skillName?: string;
  lane?: string;
  channel?: string;
  chatId?: string;
  /** The complete prompt (skill body included for `run_skill`) or message. */
  content: string;
  frozenDigest: string;
  latestExecutionAt?: string;
  executionWindowSecs?: number;
}

/** Same hard limit the gateway applies when filing the card. */
export const MAX_FROZEN_PAYLOAD_BYTES = 64 * 1024;

function obj(v: unknown): Record<string, unknown> | null {
  return v != null && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
}

function str(v: unknown): string | null {
  return typeof v === 'string' ? v : null;
}

function optStr(v: unknown): string | undefined | null {
  if (v === undefined || v === null) return undefined;
  return typeof v === 'string' ? v : null;
}

/** Parse the card payload, or `null` when it cannot be shown completely. */
export function parseAutopilotAction(payload: unknown): AutopilotActionCard | null {
  let raw: unknown = payload;
  if (typeof raw === 'string') {
    try {
      raw = JSON.parse(raw);
    } catch {
      return null;
    }
  }
  const root = obj(raw);
  const dispatch = obj(root?.autopilot_dispatch);
  const action = obj(dispatch?.action);
  if (!root || !dispatch || !action) return null;
  const actionType = str(action.type);
  if (actionType !== 'delegate' && actionType !== 'run_skill' && actionType !== 'notify' && actionType !== 'proactive_notify' && actionType !== 'create_task' && actionType !== 'draft_mail') {
    return null;
  }
  const required = {
    dispatchId: str(dispatch.dispatch_id),
    ruleId: str(dispatch.rule_id),
    ruleName: str(dispatch.rule_name),
    ruleHash: str(dispatch.rule_hash),
    event: str(dispatch.event),
    eventRef: str(dispatch.event_ref),
    frozenDigest: str(root.frozen_digest),
  };
  if (Object.values(required).some((v) => v === null)) return null;
  const sourceAgent = optStr(dispatch.source_agent);
  const latestExecutionAt = optStr(root.latest_execution_at);
  const window = root.execution_window_secs;
  if (sourceAgent === null || latestExecutionAt === null) return null;
  const base = {
    dispatchId: required.dispatchId as string,
    ruleId: required.ruleId as string,
    ruleName: required.ruleName as string,
    ruleHash: required.ruleHash as string,
    event: required.event as string,
    eventRef: required.eventRef as string,
    frozenDigest: required.frozenDigest as string,
    sourceAgent,
    latestExecutionAt,
    executionWindowSecs: typeof window === 'number' && Number.isFinite(window) ? window : undefined,
  };
  if (actionType === 'delegate' || actionType === 'run_skill') {
    const targetAgent = str(action.target_agent);
    const prompt = str(action.prompt);
    const lane = optStr(action.lane);
    const skillName = actionType === 'run_skill' ? str(action.skill_name) : undefined;
    if (targetAgent === null || prompt === null || lane === null || skillName === null) return null;
    return { ...base, actionType, targetAgent, skillName, lane, content: prompt };
  }
  if (actionType === 'draft_mail') {
    const draft = obj(action.draft);
    const keys = ['provider', 'mailbox', 'to', 'target_agent', 'owner_user_id', 'subject', 'body', 'identity_digest', 'run_id'];
    if (!draft || Object.keys(action).length !== 2 || Object.keys(draft).length !== keys.length + 1
      || keys.some(k => !str(draft[k])?.trim()) || dispatch.single_use !== true
      || !Number.isSafeInteger(draft.step_index) || Number(draft.step_index) < 0 || Number(draft.step_index) > 4
      || !['codrive', 'gmail'].includes(String(draft.provider))
      || !/^[a-f0-9]{64}$/u.test(String(draft.identity_digest))
      || draft.owner_user_id === 'system' || keys.some(k => k !== 'body' && /\p{Cc}/u.test(String(draft[k])))
      || /\p{Cc}/u.test(String(draft.body).replace(/[\n\t]/gu, ''))
      || ['mailbox', 'to'].some(k => !/^[a-zA-Z0-9._+-]+@[a-zA-Z0-9_+-]+(?:\.[a-zA-Z0-9_+-]+)+$/u.test(String(draft[k])))) return null;
    return { ...base, actionType, targetAgent: String(draft.target_agent), content: JSON.stringify(draft, null, 2) };
  }
  if (actionType === 'create_task') {
    const targetAgent = str(action.target_agent);
    const owner_user_id = str(action.owner_user_id);
    const title = str(action.title);
    const description = str(action.description);
    if (!owner_user_id?.trim() || owner_user_id === 'system' || /\p{Cc}/u.test(owner_user_id)
      || !targetAgent || !title?.trim() || /\p{Cc}/u.test(title) || description === null) return null;
    return { ...base, actionType, targetAgent, content: JSON.stringify({ owner_user_id, title, description }, null, 2) };
  }
  const channel = str(action.channel);
  const chatId = str(action.chat_id);
  const text = str(action.text);
  if (channel === null || chatId === null || text === null) return null;
  return { ...base, actionType, channel, chatId, content: text };
}

/** UTF-8 byte length of the serialized payload (the gateway's limit unit). */
export function payloadBytes(payload: unknown): number {
  const text = typeof payload === 'string' ? payload : JSON.stringify(payload ?? null);
  return new TextEncoder().encode(text).length;
}
