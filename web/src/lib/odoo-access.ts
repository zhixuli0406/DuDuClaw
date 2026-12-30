export type OdooPermissionMode = 'engine' | 'follow_odoo_account';

export type OdooModuleKey =
  | 'purchasing'
  | 'sales'
  | 'accounting'
  | 'hr'
  | 'admin_settings'
  | 'other';

export const ODOO_MODULE_KEYS: readonly OdooModuleKey[] = [
  'purchasing',
  'sales',
  'accounting',
  'hr',
  'admin_settings',
  'other',
] as const;

export type OdooCrudAction = 'read' | 'create' | 'write' | 'unlink';

export const ODOO_CRUD_ACTIONS: readonly OdooCrudAction[] = [
  'read',
  'create',
  'write',
  'unlink',
] as const;

export interface OdooModuleCrud {
  read: boolean;
  create: boolean;
  write: boolean;
  unlink: boolean;
}

export type OdooModulePermissions = Record<OdooModuleKey, OdooModuleCrud>;

export interface OdooAccessConfig {
  permission_mode: OdooPermissionMode;
  permission_mode_ack: { by: string; at: string } | null;
  company_key_agents: string[];
  company_key_agents_migrated: boolean;
  always_refuse: string[];
  attachment_max_mb: number;
  upgrade_notice_pending: boolean;
  module_permissions?: OdooModulePermissions | null;
  read_only_models?: string[];
}

export interface OdooAccessConfigV2 extends OdooAccessConfig {
  module_permissions: OdooModulePermissions | null;
  read_only_models: string[];
}

export type OdooAccess = { readable: false; message: string } | {
  readable: true;
  hash: string;
  config: OdooAccessConfig;
  defaults: { always_refuse: string[] };
  fixed_refusals: { code: string; reason: string }[];
  upgrade_notice_pending: boolean;
  employees: { id: string; display_name: string | null; has_own_account: boolean }[];
  follow_mode_impact: { avatars_with_personal_credentials: number; agents_acting_as_requester: number } | null;
  risk_text: { permission_mode: string; always_refuse: string; company_key_agents: string };
};

export interface OdooAccessPatch {
  expected_hash: string;
  permission_mode?: OdooPermissionMode;
  company_key_agents?: string[];
  always_refuse?: string[];
  attachment_max_mb?: number;
  acknowledge_risk: boolean;
  dismiss_upgrade_notice: boolean;
}

export interface OdooAccessPatchV2 extends OdooAccessPatch {
  module_permissions?: Partial<Record<OdooModuleKey, Partial<OdooModuleCrud>>>;
  read_only_models?: string[];
}

export type OdooHighRiskActionPolicy = 'deny' | 'require_approval' | 'allow_auto';

export const ODOO_HIGH_RISK_POLICIES: readonly OdooHighRiskActionPolicy[] = [
  'deny',
  'require_approval',
  'allow_auto',
] as const;

export type OdooHighRiskActionKey = 'post' | 'unpost' | 'confirm';

export const ODOO_HIGH_RISK_ACTION_KEYS: readonly OdooHighRiskActionKey[] = [
  'post',
  'unpost',
  'confirm',
] as const;

export interface OdooHighRiskActions {
  post: OdooHighRiskActionPolicy;
  unpost: OdooHighRiskActionPolicy;
  confirm: OdooHighRiskActionPolicy;
  auto_approve_max_amount?: number | null;
}

export interface OdooAccountingApprovalLinePreview {
  account: string;
  label: string;
  debit: string;
  credit: string;
}

export interface OdooAccountingApprovalDisplay {
  model: string;
  action_label: string;
  records: string[];
  partner?: string;
  currency?: string;
  total_amount?: string;
  writeoff_account?: string;
  writeoff_amount?: string;
  lines_preview?: OdooAccountingApprovalLinePreview[];
  fields: Array<{ label: string; value: string }>;
}

/** Fail-closed default module permissions matching Brief Gate section 2.1. */
export const DEFAULT_MODULE_PERMISSIONS: OdooModulePermissions = {
  purchasing: { read: true, create: false, write: false, unlink: false },
  sales: { read: true, create: false, write: false, unlink: false },
  accounting: { read: true, create: false, write: false, unlink: false },
  hr: { read: false, create: false, write: false, unlink: false },
  admin_settings: { read: false, create: false, write: false, unlink: false },
  other: { read: true, create: false, write: false, unlink: false },
};

/** High-risk accounting actions default to mandatory human approval. */
export const DEFAULT_HIGH_RISK_ACTIONS: OdooHighRiskActions = {
  post: 'require_approval',
  unpost: 'require_approval',
  confirm: 'require_approval',
  auto_approve_max_amount: null,
};

/** Common accounting and master data models for quick single-table read-only selection. */
export const COMMON_READ_ONLY_MODELS: readonly string[] = [
  'account.move',
  'account.move.line',
  'account.payment',
  'account.account',
  'account.tax',
  'res.partner',
] as const;

export const REFUSE_GROUPS = [
  { key: 'delete', rules: ['unlink:*'] },
  { key: 'system', rules: ['create:ir.*', 'write:ir.*', 'execute:ir.*'] },
  { key: 'users', rules: ['create:res.users', 'write:res.users'] },
  { key: 'groups', rules: ['create:res.groups', 'write:res.groups'] },
  { key: 'legacy', rules: ['method:execute_import', 'method:signal_workflow'] },
] as const;
export const REFUSE_ACTIONS = ['*', 'create', 'write', 'unlink', 'execute', 'activity', 'note', 'message', 'attach', 'method'] as const;

/** Mirrors RefuseRule::parse, including lowercase model segments and ASCII methods. */
export function validRefuseRule(verb: string, target: string): boolean {
  if (target !== target.trim()) return false;
  if (verb === 'method') return /^[A-Za-z0-9_]+$/.test(target);
  return (REFUSE_ACTIONS as readonly string[]).includes(verb) &&
    (target === '*' || /^[a-z0-9_]+(?:\.[a-z0-9_]+)*(?:\.\*)?$/.test(target));
}

/** Strict Odoo model name validator: lowercase ASCII letters, digits, underscores, dot-separated. */
export function validOdooModelName(model: string): boolean {
  if (model.length === 0 || model !== model.trim()) return false;
  return /^[a-z0-9_]+(?:\.[a-z0-9_]+)*$/.test(model);
}

/** Deduplicates and returns only valid Odoo model names while preserving order. */
export function normalizeReadOnlyModels(models: readonly string[]): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const raw of models) {
    const trimmed = raw.trim();
    if (!validOdooModelName(trimmed) || seen.has(trimmed)) continue;
    seen.add(trimmed);
    out.push(trimmed);
  }
  return out;
}

/** Returns a deep-cloned full module permissions object, filling missing entries fail-closed (false). */
export function normalizeModulePermissions(
  input: Partial<Record<OdooModuleKey, Partial<OdooModuleCrud>>> | null | undefined,
): OdooModulePermissions {
  const out = {} as OdooModulePermissions;
  for (const mod of ODOO_MODULE_KEYS) {
    const entry = input?.[mod];
    out[mod] = {
      read: entry?.read === true,
      create: entry?.create === true,
      write: entry?.write === true,
      unlink: entry?.unlink === true,
    };
  }
  return out;
}

/** Clones DEFAULT_MODULE_PERMISSIONS safely. */
export function cloneDefaultModulePermissions(): OdooModulePermissions {
  return normalizeModulePermissions(DEFAULT_MODULE_PERMISSIONS);
}

/** Computes fail-closed intersection of company and agent module permissions. */
export function intersectModulePermissions(
  company: OdooModulePermissions | null | undefined,
  agent: OdooModulePermissions | null | undefined,
): OdooModulePermissions {
  const c = company ? normalizeModulePermissions(company) : cloneDefaultModulePermissions();
  const a = agent ? normalizeModulePermissions(agent) : c;
  const out = {} as OdooModulePermissions;
  for (const mod of ODOO_MODULE_KEYS) {
    out[mod] = {
      read: c[mod].read && a[mod].read,
      create: c[mod].create && a[mod].create,
      write: c[mod].write && a[mod].write,
      unlink: c[mod].unlink && a[mod].unlink,
    };
  }
  return out;
}

/**
 * Returns true if any CRUD permission (read, create, write, or unlink) is being
 * granted compared to the previous state. When prev is null, compares against
 * DEFAULT_MODULE_PERMISSIONS to match backend OdooModulePermissions::default_matrix().
 */
export function isModulePermissionsWidening(
  prev: OdooModulePermissions | null | undefined,
  next: OdooModulePermissions,
): boolean {
  const baseline = prev ? normalizeModulePermissions(prev) : DEFAULT_MODULE_PERMISSIONS;
  for (const mod of ODOO_MODULE_KEYS) {
    const before = baseline[mod];
    const after = next[mod];
    for (const verb of ODOO_CRUD_ACTIONS) {
      if (after[verb] && !before[verb]) {
        return true;
      }
    }
  }
  return false;
}

/** Returns true specifically if accounting create/write/unlink is being granted. */
export function isAccountingWriteWidening(
  prev: OdooModulePermissions | null | undefined,
  next: OdooModulePermissions,
): boolean {
  const before = prev?.accounting;
  const after = next.accounting;
  return (after.create && !(before?.create === true))
    || (after.write && !(before?.write === true))
    || (after.unlink && !(before?.unlink === true));
}

const POLICY_RANK: Record<OdooHighRiskActionPolicy, number> = {
  deny: 0,
  require_approval: 1,
  allow_auto: 2,
};

/** Normalizes high-risk actions with fail-safe require_approval defaults. */
export function normalizeHighRiskActions(
  input: Partial<OdooHighRiskActions> | null | undefined,
): OdooHighRiskActions {
  const pick = (value: unknown): OdooHighRiskActionPolicy =>
    value === 'deny' || value === 'require_approval' || value === 'allow_auto'
      ? value
      : 'require_approval';
  const rawCap = input?.auto_approve_max_amount;
  const cap = typeof rawCap === 'number' && Number.isFinite(rawCap) && rawCap >= 0
    ? rawCap
    : null;
  return {
    post: pick(input?.post),
    unpost: pick(input?.unpost),
    confirm: pick(input?.confirm),
    auto_approve_max_amount: cap,
  };
}

/** Validates auto_approve_max_amount input: empty string means no cap (null); otherwise finite non-negative number. */
export function validateAutoApproveMaxAmount(raw: string): { valid: boolean; value: number | null } {
  const trimmed = raw.trim();
  if (trimmed === '') return { valid: true, value: null };
  if (!/^(?:\d+(?:\.\d+)?|\.\d+)$/.test(trimmed)) return { valid: false, value: null };
  const parsed = Number(trimmed);
  if (!Number.isFinite(parsed) || parsed < 0) return { valid: false, value: null };
  return { valid: true, value: parsed };
}

/**
 * Returns true if any high-risk action policy is loosened (e.g. to allow_auto or from deny to require_approval),
 * or if auto_approve_max_amount is raised or removed (null/0 treated as unlimited), matching backend OdooHighRiskActions::widens.
 */
export function isHighRiskActionWidening(
  prev: OdooHighRiskActions,
  next: OdooHighRiskActions,
): boolean {
  for (const key of ODOO_HIGH_RISK_ACTION_KEYS) {
    if (POLICY_RANK[next[key]] > POLICY_RANK[prev[key]]) {
      return true;
    }
  }
  const prevCap = prev.auto_approve_max_amount ?? null;
  const nextCap = next.auto_approve_max_amount ?? null;
  const prevHasLimit = prevCap !== null && prevCap > 0;
  const nextHasLimit = nextCap !== null && nextCap > 0;
  if (prevHasLimit && !nextHasLimit) return true;
  if (prevHasLimit && nextHasLimit && nextCap > prevCap) return true;
  return false;
}

export function refuseRows(rules: string[]) {
  const grouped = new Set<string>();
  const rows: { key: string; rules: string[]; group?: string }[] = [];
  for (const group of REFUSE_GROUPS) {
    const present = group.rules.filter(rule => rules.includes(rule));
    if (present.length) {
      rows.push({ key: group.key, rules: present, group: group.key });
      present.forEach(rule => grouped.add(rule));
    }
  }
  for (const rule of rules) if (!grouped.has(rule)) rows.push({ key: rule, rules: [rule] });
  return rows;
}
