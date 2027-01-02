import type { TeamCreationStep } from './team-creation';
import type { DriveWatchList, DriveWatchSummary } from '@/lib/autopilot-rules';
import type { OdooAccess, OdooAccessPatch } from './odoo-access';
import type { AutopilotRun } from './autopilot-history';
import type { DeptGrantsMineResult, GrantGroup, MeGrantFields } from './dept-grants-types';
import type { ProtectedUpdateResult } from '@/lib/protected-update';
import { beginBrandRequest, loadPublicBrand, useBrandStore, type DistributorBrand } from '@/stores/brand-store';
import { client } from './ws-client';
import { callCompanyToolsAdminRpc } from './company-tools-admin-guard';
import type { SkillSignatureStatus } from './api-custom-skills';
import { notifyDisconnectForget } from './forget-receipts';
import { dashboardBaseUrl } from './dashboard-base';
import { callTaskRpc, type TaskAttachmentInput } from './task-rpc';
// v1.68 W2 — dashboard-switches RPC wire types.
import type {
  TickSourcesListResult,
  TickSourceUpsert,
  TickSourcesWriteResult,
  ConfigRawFile,
  ConfigRawGetResult,
  ConfigRawSetResult,
} from './config-rpc-types';
import {
  fanOutByAgent,
  mergeById,
  mergeFlowMetrics,
  byPinnedThenUpdated,
  byUpdatedDesc,
  byTimestampDesc,
  type PartialFanOut,
} from './agent-fanout';
import { migrateScanArgs, migrateApplyArgs } from './migrate';
import type {
  AgentFileDiffResponse,
  AgentFileGetResponse,
  AgentFileHistoryResponse,
  AgentFileKey,
  AgentFileListResponse,
  AgentRuntimeFilesResponse,
  AgentFilePendingResponse,
  AgentFileSaveParams,
  AgentFileSaveResponse,
  ContractReviewFollowUp,
} from './agent-files-types';
import type { RunDetail, RunSummary } from './run-transcript';
import type {
  AutopilotRule,
  AutopilotCreateParams,
  AutopilotUpdateFields,
} from './autopilot-rules';

export interface ModelTierLevel { id: string; label: string }
export interface ModelTiersSnapshot {
  levels: ModelTierLevel[];
  assign: Record<string, string>;
  seeded: boolean;
  hash: string;
}
export interface ModelTierCap {
  scope: 'user' | 'department';
  subject: string;
  level_id: string;
  set_by: string;
  set_at: string;
  affected_agent_count: number;
}

export interface MemberToolAccount {
  server: string;
  display_name: string | null;
  enabled: boolean;
  auth_mode: 'member' | 'company' | 'none';
  status: 'not_connected' | 'connected' | 'needs_reauth';
  connected: boolean;
  /** Already restricted to assigned employees the signed-in member can chat with. */
  agents: Array<{ agent_id: string; allowed: boolean }>;
}

export interface MemberToolConnectStart {
  authorize_url: string;
  state: string;
  redirect_uri: string;
  completion: 'redirect' | 'paste';
}

export type OrgChartScope = 'own' | 'department' | 'company';
export interface OrgChartSettings {
  member_scope: OrgChartScope;
  valid: boolean;
  hash: string | null;
}
export type ConfirmCategory = 'mail_external' | 'mail_internal' | 'chat_on_behalf' | 'odoo_message' | 'external_api' | 'delete' | 'purchase';
export type ConfirmMode = 'owner' | 'approver';
export type ConfirmPolicy = Record<ConfirmCategory, ConfirmMode> & {
  internal_domains: string[];
  agents: Record<string, Partial<Record<ConfirmCategory, ConfirmMode>>>;
};
export interface ConfirmPolicySnapshot {
  readable: boolean;
  hash: string | null;
  policy: ConfirmPolicy & { loosened_ack?: { by: string; at: string } };
  effective: ConfirmPolicy;
  mail_requester_approval: boolean;
  forbid_self_approval: boolean;
  fixed_categories: ConfirmCategory[];
}
export interface StandingSendSettings {
  enabled: boolean;
  max_daily_per_grant: number;
  max_grants_per_user: number;
  max_valid_days: number;
  enabled_ack?: { by: string; at: string };
}
export interface StandingSendSnapshot {
  enabled_by_display?: string | null;
  readable: boolean;
  hash: string | null;
  enabled: boolean;
  settings?: StandingSendSettings;
  risk_notice: string;
}
export interface StandingSendRequest { subject_mode: 'exact' | 'prefix'; daily_cap: number; valid_days: number }
export interface StandingSendOffer { max_daily_per_grant: number; max_valid_days: number; max_grants_per_user: number; limit_reached: boolean }
export interface StandingSendGrant {
  grant_id: string; owner_user_id: string; agent_id: string; source_id: string;
  owner_name: string | null; agent_name: string | null; source_name: string | null;
  source_kind: 'cron' | 'assign_schedule' | 'autopilot_rule'; skill_name: string | null;
  sender_account: string; recipients: { to: string[]; cc: string[]; bcc: string[] };
  mail_binding: { from: string; reply_to: string | null; sender: string | null; shape: string } | null;
  subject_mode: 'exact' | 'prefix'; subject_value: string; daily_cap: number; uses_today: number | null;
  expires_at: string; state: 'active' | 'suspended' | 'revoked' | 'expired'; suspend_reason: string | null;
}
export interface StandingSendList { grants: StandingSendGrant[]; enabled: boolean; readable: boolean; trial_supported?: boolean }
export interface BackgroundJobFailure {
  job: 'summary' | 'compression' | 'history_summary' | 'title';
  agent_id: string;
  agent_name: string | null;
  reason: string;
  count: number;
  last_time: number;
}

export type ChatLinkChannel = 'telegram' | 'googlechat';
export interface ChatLinkStatus {
  handshake_id: string;
  status: 'waiting' | 'matched' | 'confirmed' | 'rejected' | 'expired';
  channel: ChatLinkChannel;
  expires_at: number | string;
  display_name: string | null;
  masked_target: string | null;
}
export interface ChatLinkTarget {
  channel: ChatLinkChannel;
  account: string;
  agent_id: string;
  display_name: string;
  bot_username?: string | null;
  service_account_email?: string | null;
  project_number?: string | null;
}
export interface ChatLinkStart {
  handshake_id: string;
  code: string;
  expires_at: number | string;
  targets: ChatLinkTarget[];
}
export interface ChatLinkIdentity {
  channel: ChatLinkChannel;
  channel_user_id: string;
  verified: boolean;
  proof_status: 'self_confirmed' | 'admin_prefilled';
}
export interface ChatLinkList {
  identities: ChatLinkIdentity[];
  handshakes: ChatLinkStatus[];
  can_link: boolean;
  member_self_linking: { enabled: boolean; revision: number };
}

// Type definitions matching Rust types
export interface EgressShadowReport {
  days: 7 | 30;
  total: number;
  ticket_total: number;
  capped: boolean;
  by_employee: Array<{ key: string; count: number }>;
  by_tool: Array<{ key: string; count: number }>;
  by_source_class: Array<{ key: string; count: number }>;
  daily: Array<{ key: string; count: number }>;
  by_transport: Array<{ key: string; count: number }>;
}

export interface AgentInfo {
  name: string;
  display_name: string;
  role: 'main' | 'specialist' | 'worker';
  // Note: the backend also reports "archived" here, but archive state is read
  // from the dedicated `archived` boolean below (the narrow union keeps the many
  // status-driven components — poses, world stage, assignee — unchanged).
  status: 'active' | 'paused' | 'terminated';
  trigger: string;
  icon: string;
  reports_to: string;
  /** WP4 — archived (recoverable off-board). Hidden from the roster unless
   *  `agents.list` is called with `include_archived: true`. */
  archived?: boolean;
  /** WP4 — an uploaded avatar image exists on disk. The bytes are NOT in the
   *  list payload (kept light); resolve them via the lightweight `agents.avatar`
   *  RPC (see the `agent-avatar-store`). */
  has_avatar?: boolean;
  /** WP7 — the department this AI staff member belongs to (company → department
   *  → personal layering). Empty/absent = no department. */
  department?: string;
  /** Wardrobe (衣帽間) composition. `null`/absent = never dressed — surfaces
   *  render the seeded default look. Shape mirrors `lib/outfit.ts`. */
  outfit?: import('./outfit').AgentOutfit | null;
}

export interface AgentBudget {
  monthly_limit_cents: number;
  spent_cents: number;
  warn_threshold_percent: number;
  hard_stop: boolean;
  when_unavailable?: 'allow' | 'deny';
}

export interface AgentModel {
  stream_reply?: boolean;
  preferred: string;
  fallback: string;
  account_pool: string[];
  api_mode?: string;
  local?: { model: string; prefer_local: boolean; use_router: boolean } | null;
}

export interface AgentEvolution {
  gvu_enabled: boolean;
  cognitive_memory: boolean;
  max_silence_hours: number;
}

/** Where the right to call an AI staff member comes from (`agents.callable`). */
export type CallableVia = 'admin' | 'binding' | 'team' | 'default' | 'public';

/** One AI staff member the signed-in account may call from the chat: the
 *  WebChat `@` list and staff picker. Computed on the server with the same
 *  check every message goes through, so everything listed can be called. */
export interface CallableAgent {
  /** True only when the caller's own conversation is visible to a manager. */
  manager_may_read?: boolean;
  name: string;
  display_name: string;
  /** The exact `@…` text that calls this staff member. */
  call_text: string;
  department?: string;
  icon?: string;
  has_avatar?: boolean;
  trigger?: string;
  role?: string;
  status?: string;
  via: CallableVia;
  /** `team` only: the report whose AI staff this is. */
  via_user?: string;
  via_user_name?: string;
  depth?: number;
  /** Access the grant carries; `null` for the default / public staff. */
  level: 'owner' | 'operator' | 'viewer' | null;
  /** May hand this staff member a task. */
  assignable: boolean;
  /** May be picked as the conversation partner (the default staff member is
   *  reached by picking nobody; public staff only by `@`). */
  selectable: boolean;
}

/** Structural directory data only; listing a node grants no agent access. */
export type OrgChartAgent = Pick<AgentInfo, 'name' | 'role'> & Partial<Pick<AgentInfo,
  'display_name' | 'status' | 'icon' | 'reports_to' | 'department'>>;

/** RM-215 directory projections. Person rows deliberately have no account status. */
export interface ChartPersonStub {
  id: string;
  display_name: string;
  role: 'employee' | 'manager' | 'admin';
}
export interface ChartPerson extends ChartPersonStub {
  department: string | null;
  manager_id: string | null;
  is_self: boolean;
}
export type ChartAgentKind = 'avatar' | 'personal' | 'self_created' | 'shared';
export interface ChartAgent extends OrgChartAgent {
  kind: ChartAgentKind;
  owner_user_id?: string;
  responsible_user_ids: string[];
}
export type ChartAgentStub = Pick<OrgChartAgent, 'name' | 'role'>;
export interface OrgChartResult {
  scope: OrgChartScope | 'admin';
  scope_valid: boolean;
  departments: { name: string }[];
  people: ChartPerson[];
  people_stubs: ChartPersonStub[];
  agents: ChartAgent[];
  agent_stubs: ChartAgentStub[];
}
export interface OrgChartSettingsResult {
  member_scope: OrgChartScope;
  hash: string;
  audit_recorded: boolean;
}
export interface OrgChartSettingsUpdate {
  member_scope: OrgChartScope;
  expected_hash: string;
  acknowledge_risk?: true;
}
export type ManagerChangePreviewParams = { user_id: string } & (
  | { manager_user_id: string | null; department?: string | null }
  | { manager_user_id?: string | null; department: string | null }
);
export interface ManagerChangePreview {
  digest: string;
  call_access: {
    gained: { user_id: string; agent_name: string; level: 'owner' | 'operator' | 'viewer' }[];
    lost: { user_id: string; agent_name: string; level: 'owner' | 'operator' | 'viewer' }[];
  };
  history_oversight: {
    enabled: boolean;
    gained: { viewer_user_id: string; user_id: string; agent_name: string }[];
    lost: { viewer_user_id: string; user_id: string; agent_name: string }[];
  };
  department: { before: string | null; after: string | null; approval_routing_note: string };
}

export interface AgentDetail extends AgentInfo {
  timeout_authorization_ceiling_secs?: number;
  effective_max_turns?: number;
  max_turns_limit?: number;
  default_max_turns?: number;
  effective_timeout_secs?: number;
  effective_idle_timeout_secs?: number;
  default_idle_timeout_secs?: number;
  max_timeout_secs?: number;
  budget: AgentBudget;
  model: AgentModel;
  sandbox_enabled?: boolean;
  network_access?: boolean;
  heartbeat: {
    enabled: boolean;
    interval_seconds: number;
    last_run?: string;
    next_run?: string;
  };
  skills: string[];
  permissions: Record<string, boolean>;
  evolution?: AgentEvolution;
  proactive?: ProactiveSettings;
  /** WP4 — the uploaded avatar as an inline data URI, or null when none.
   *  `agents.inspect` returns this alongside the full detail; the avatar store
   *  uses the lighter `agents.avatar` RPC when it only needs the image. */
  avatar?: string | null;
  /** [capabilities] block — returned by agents.inspect so the capability editor
   *  (incl. the Progent policy rules) can prefill existing values. */
  capabilities?: AgentCapabilities;
  /** [os_watch] table — returned raw by agents.inspect so the OS-native watch
   *  editor can prefill the operator's own paths/ignore/debounce. Null/absent
   *  when the agent declares no `[os_watch]`. */
  os_watch?: OsWatchConfig | null;
  /** [runtime] block — returned by agents.inspect so the runtime editor can
   *  prefill existing values. Emits ONLY keys present in agent.toml, so an
   *  absent key means "never written" rather than a materialized default. */
  runtime?: {
    provider?: string;
    fallback?: string;
    /** Ordered additional services after `fallback`, matching settings JSON. */
    fallbacks?: string[];
    /** v1.84 (RM-205): the employee's own background-work service. */
    utility_provider?: string;
    timeout_secs?: number | null;
    idle_timeout_secs?: number | null;
    max_turns?: number | null;
    native_resume?: boolean;
  };
  /** [research] table — returned by agents.inspect so the automation tab's
   *  self-study toggle can prefill the agent's own value (belief loop ×
   *  goal contract gap 2, design-market-belief-loop-2026-08.md §3). Always
   *  present with concrete values (defaults `self_study: false`,
   *  `self_study_hour: 20`) — unlike `os_watch`, there is no "unset" state
   *  to distinguish from a default. */
  research?: {
    self_study: boolean;
    self_study_hour: number;
  };
}



export interface VoiceSettings {
  tts_command?: string;
  tts_provider: string;
  tts_voice: string;
}

export interface ProactiveSettings {
  enabled: boolean;
  /** @deprecated Legacy numeric pair — deliberately NOT read by the W2-4
   *  notification gate (`notify_governance.rs`); kept only because the
   *  typed `ProactiveConfig` struct still round-trips it. Use `quiet_hours`
   *  (the `HH:MM-HH:MM` string below) for anything suppression-related. */
  quiet_hours_start: number;
  /** @deprecated see `quiet_hours_start`. */
  quiet_hours_end: number;
  max_messages_per_hour: number;
  notify_channel: string;
  notify_chat_id: string;
  /** Optional thread/topic ID within the chat (Discord thread / TG topic). */
  notify_thread_id?: string;
  /** W2-8 — the agent's OWN raw `[proactive] quiet_hours` value
   *  (`HH:MM-HH:MM`), empty when unset. This — NOT `quiet_hours` below — is
   *  what an edit form must read/write: prefilling from the effective
   *  (fallen-back) value and saving it unchanged would silently pin the
   *  deployment-wide default into this one agent's config. Write via
   *  `agents.update` `proactive.quiet_hours`; empty string clears it. */
  quiet_hours_own?: string;
  /** Effective quiet-hours window (`HH:MM-HH:MM`) after the agent → global
   *  `config.toml [notify] quiet_hours` fallback (W2-4), or `null` when
   *  nothing is ever held back. Display-only — do not write this field
   *  back, see `quiet_hours_own`. */
  quiet_hours?: string | null;
  /** zh-TW sentence stating exactly what is deferred vs. delivered
   *  immediately during `quiet_hours` above (F10: a suppression rule the
   *  UI cannot state is a silent failure). Display-only, `null` when no
   *  window is in force. */
  quiet_hours_note?: string | null;
}

/** Connection state of an employee's own bot / app (B11). */
export type AgentOwnChannelState = 'not_configured' | 'connecting' | 'connected' | 'error';

/** `agents.channels.status` — an AI employee's own channel identities. */
export interface AgentOwnChannels {
  agent_id: string;
  telegram: {
    configured: boolean;
    state: AgentOwnChannelState;
    connected: boolean;
    bot_username: string | null;
    error: string | null;
    last_event: string | null;
    shared_bot_configured: boolean;
    can_edit: boolean;
  };
  googlechat: {
    configured: boolean;
    state: AgentOwnChannelState;
    connected: boolean;
    project_number: string | null;
    service_account_email: string | null;
    endpoint_path: string;
    project_id?: string | null;
    connection?: 'http' | 'pubsub';
    pubsub_subscription?: string | null;
    error: string | null;
    last_event: string | null;
    shared_app_configured: boolean;
    can_edit: boolean;
  };
}

export interface ChannelStatus {
  name: string;
  connected: boolean;
  last_connected?: string;
  error?: string;
}

/** W2-2 (E1) — a channel's behavior settings (`channels.config_get/set`). */
export interface ChannelConfigSettings {
  dm_reply_placement: 'main' | 'thread';
  /** Admin-only, Google Chat global scope. */
  shared_bot_binding?: boolean;
  unbound_reply?: string;
  mention_only: boolean;
  auto_thread: boolean;
  allowed_channels: string[];
  allowed_guilds: string[];
  agent_override: string;
  response_mode: 'embed' | 'plain' | 'auto';
  /** Stored as a string ("60"|"1440"|"4320"|"10080"); `null` = never set. */
  thread_archive_minutes: string | null;
}

/** W2-2 (E2) — a channel's access-control settings (`channels.access_get/set`). */
export interface ChannelAccessSettings {
  require_pairing: boolean;
  allowed_users: string[];
  blocked_users: string[];
  /** Who may run admin-gated chat commands (`!STOP` / `!STOP ALL` / `!RESUME`). */
  admin_users: string[];
}

export interface CliCredentialInfo {
  runtime: 'codex' | 'grok' | 'kimi' | 'copilot' | 'kiro' | 'cursor' | 'opencode';
  /** Display path of the credential store, e.g. "~/.grok/auth.json". */
  store: string;
  installed: boolean;
  present: boolean;
  /** Epoch seconds of the credential file's last write, when present. */
  modified_at: number | null;
}

export interface AccountModel {
  id: string;
  label: string;
  priority?: number;
  reasoning_levels?: string[];
}
export interface VendorBudgetSummary {
  vendor: string;
  spent_cents: number;
  budget_cents?: number | null;
  metered_accounts: number;
  subscription_tokens: number;
}
export interface AccountInfo {
  vendor?: string;
  billing?: 'metered' | 'subscription' | 'unknown';
  read_only?: boolean;
  cli_use?: boolean;
  probe_models?: boolean;
  models?: AccountModel[];
  probe?: { source: string; fetched_at?: string | null; attempted_at?: string | null; error?: string | null; http_status?: number | null };
  month_key?: string;
  budget_detail?: string | null;
  spent_this_month_cents?: number;
  tokens_this_month?: number;
  id: string;
  /** v1.68: `[[accounts]] tags` (matched by an employee's account pool). */
  tags?: string[];
  auth_method: 'apikey' | 'oauth';
  account_type?: string; // legacy alias
  /** LLM provider this account authenticates against ("anthropic", "openai",
   * "gemini", "deepseek", ...). Absent on accounts added before WP-A. */
  provider?: string;
  base_url?: string | null;
  allow_private_network?: boolean;
  priority: number;
  is_healthy: boolean;
  is_available: boolean;
  spent_this_month: number;
  monthly_budget_cents: number;
  total_requests: number;
  label: string;
  email: string;
  subscription: string;
  expires_at: string | null;
  days_until_expiry: number | null;
  /** Credential health as probed by the backend, independent of rotation
   * health/cooldown (`is_healthy`). Absent on older gateways that predate
   * the probe. */
  credential_state?: 'ok' | 'unverified' | 'broken' | 'auth_dead:invalid_token' | 'auth_dead:org_disabled';
  /** Short operator-facing zh-TW sentence explaining `credential_state`;
   * `null`/absent when there is nothing more to say. */
  credential_detail?: string | null;
}

export interface BudgetSummary {
  host_tokens_this_month?: Record<string, number>;
  budget_timezone?: string;
  month_key?: string;
  vendors?: VendorBudgetSummary[];
  total_budget_cents: number;
  total_spent_cents: number;
  accounts: AccountInfo[];
}

export interface DoctorCheck {
  name: string;
  status: 'pass' | 'warn' | 'fail';
  message: string;
  can_repair: boolean;
  repair_hint?: string;
  agent_id?: string;
}

/** Counts only. The gateway does not return file names or contents. */
export interface GrokLeftoverCounts {
  directories: number;
  files: number;
  bytes: number;
}

export interface GrokLeftoverScan {
  scan_id: string;
  rows: Array<{ agent_id: string; kind: string; counts: GrokLeftoverCounts }>;
  total: GrokLeftoverCounts;
  memory_unverified: boolean;
  links_refused: boolean;
  expires_in_seconds: number;
  /** False only when this admin has no second factor. Missing means TOTP is still required. */
  totp_configured?: boolean;
}

export interface GrokLeftoverStepUp {
  verified: boolean;
  step_up_csrf: number[];
  step_up: 'password';
}

export interface GrokLeftoverPurge {
  deleted: GrokLeftoverCounts;
  complete: boolean;
  memory_unverified: boolean;
  links_refused: boolean;
  /** Files were deleted, but the activity record could not be written. */
  audit_failed?: boolean;
}

/** Product form-factor, orthogonal to the license `edition` string. */
export type EditionProfile = 'personal' | 'enterprise';

export type IsolationComponentState = 'ready' | 'unavailable' | 'pending_integration';
export type IsolationReasonCode = 'binding_evidence_missing' | 'connector_setup_required' |
  'personal_binding_conflict' | 'revoked' | 'service_unavailable' |
  'workspace_broker_unavailable' | 'helper_launcher_unavailable' | 'helper_runtime_missing' |
  'helper_recording_unsupported';
export interface IsolationReason {
  code: IsolationReasonCode;
  /** Connector provider family (only for `connector_setup_required`). */
  provider?: string;
  /** Fixed launcher reason code (only for `helper_launcher_unavailable`). */
  reason?: string;
  /** Fixed helper runtime id (only for `helper_runtime_missing`). */
  runtime?: string;
}
export interface IsolationReadiness {
  required: boolean;
  /** Admission truth: every required component verified. */
  ready: boolean;
  /** Overall status over components and reasons (F3 gateways). */
  status?: 'ready' | 'action_required' | 'service_unavailable';
  /** Distinct reasons over all protected employees. */
  reasons?: IsolationReason[];
  /** Admins only: per-employee reasons. */
  employees?: Array<{ label: string; ready: boolean; reasons: IsolationReason[] }>;
  /** Informational host-wide reasons no protected employee's tools need now. */
  notices?: IsolationReason[];
  correlation_id?: string;
  components: Record<'launch_service' | 'sandbox' | 'network' | 'storage' |
    'parse_worker' | 'update_service' | 'mcp_boundary' | 'runtime_adapters', IsolationComponentState>;
}

export interface SystemStatus {
  /** Protected Linux TEAM evidence; absent/null on other installations. */
  isolation_readiness?: IsolationReadiness | null;
  mfa_policy?: import('./mfa-api').MfaPolicy;
  version: string;
  uptime_seconds: number;
  agents_count: number;
  channels_connected: number;
  gateway_address: string;
  /**
   * Product form-factor (personal|enterprise). Controls whether the dashboard
   * shows enterprise management surfaces. Absent on older gateways → treat as
   * enterprise (show everything) for backward compatibility.
   */
  edition_profile?: EditionProfile;
  /**
   * R2 (2026-08): whether this gateway is the DuDuClaw appliance image — a
   * direct forward of `duduclaw_core::is_appliance()`, the same authority
   * `device.status` gates on. Unlike `device.status` (admin + appliance
   * only), `system.status` carries no admin gate, so this is the one
   * appliance signal every authenticated role can read; `useIsAppliance`
   * reads this field. Absent on older gateways → treat as `false` (fail
   * closed, matches the hook's own fail-closed default).
   */
  is_appliance?: boolean;
  /**
   * 2026-09-29 audit (X1): `config.toml [decision] enabled`. `false` means the
   * operator retired the decision-twin line — every `/api/decision/*` route
   * already answers 404 — so the dashboard hides the Decision Lab nav row and
   * system card, and the page itself says who turned it off. Absent on older
   * gateways → treat as `true` (fail OPEN on purpose: this is presentation of
   * an operator preference, not access control, and the real gate is the
   * gateway's own 404 middleware). Read through `useDecisionEnabled`.
   */
  decision_enabled?: boolean;
  /** Task navigation preference for every role; absent means false. UX only. */
  task_entries?: boolean;
  /** @deprecated Use task_entries. Removed in v1.89.0. */
  employee_tasks?: boolean;
  /** v1.68 W2: whether this build was compiled with OpenTelemetry tracing
   *  (`otel` cargo feature). Absent on older gateways → treat as `false`. */
  otel_compiled?: boolean;
  /**
   * RM-155: macOS folder access (privacy consent) for the protected folders
   * this gateway uses. Present only while it is pending or denied; absent
   * means healthy (or not macOS). Drives `FolderAccessBanner`.
   */
  folder_access?: FolderAccessStatus;
  /**
   * RM-166: AI-employee identity verification. `grace` = an Admin turned on
   * a manual grace (unverified identities accepted until `grace_until`);
   * `error` = the setting cannot be read, so identities are refused. Sent to
   * admins only (absent for other roles and on older gateways). Drives
   * `IdentityTransitionBanner`.
   */
  identity_token?: IdentityTokenStatus;
}

export interface IdentityTokenStatus {
  mode: 'strict' | 'grace' | 'error';
  explicit_setting: boolean;
  grace_until: string | null;
  days_left: number | null;
  /** RM-166 round 2: the 30-day "strict mode is on" notice after this
   *  release first started on an existing install. Absent on older gateways. */
  notice_active?: boolean;
  notice_until?: string | null;
  /** Identity refusals by the file guard in the last 24 hours. */
  untrusted_refusals_24h: number;
  /** Longest manual grace `system.identity_grace_start` accepts (30). */
  manual_grace_max_days?: number;
}

/** Result of `system.identity_grace_start` / `system.identity_grace_end`. */
export interface IdentityGraceResult {
  grace_until?: string;
  changed?: boolean;
  restart_required?: boolean;
  identity_token: IdentityTokenStatus;
}

export type FolderAccessState = 'granted' | 'denied' | 'posix_denied' | 'pending_prompt' | 'unavailable';

export interface FolderAccessStatus {
  state: FolderAccessState;
  paths: { path_label: string; state: FolderAccessState }[];
  docs_url?: string;
}

/** Response of `system.autostart.status` / `system.autostart.set` — the
 *  login/boot registration state of the gateway (launchd LaunchAgent on macOS,
 *  systemd user unit on Linux, HKCU Run key on Windows). */
export interface AutostartStatus {
  supported: boolean;
  enabled: boolean;
  method: 'launchd' | 'systemd-user' | 'windows-run-key' | 'unsupported';
  /** Human-readable registration location (plist/unit path, registry key). */
  detail: string;
}

export interface LogEntry {
  level: 'trace' | 'debug' | 'info' | 'warn' | 'error';
  target: string;
  message: string;
  timestamp: string;
  agent_id?: string;
}

export interface MemoryEntry {
  id: string;
  agent_id: string;
  content: string;
  timestamp: string;
  tags: string[];
  /** Cognitive layer: `episodic` | `semantic` | `procedural`. */
  layer?: string;
  /** What produced this memory (e.g. `footprint_distill`, `micro_reflection`). */
  source_event?: string;
  /** Importance score 0–10 (decay resistance). */
  importance?: number;
  /** How many times this entry has been retrieved. */
  access_count?: number;
  /** RFC-3339 timestamp of the last recall, or null if never recalled. */
  last_accessed?: string | null;
  /**
   * 0–1 — how likely this memory is to still be retrievable right now. The
   * gateway computes it from the very same curve the archival job scores
   * against, so the freshness the page shows and the archival decision can
   * never disagree. Shown to users as a plain-language state, never as a number.
   */
  retrievability?: number;
  /**
   * How many days of silence it takes for this memory to fade to about a third
   * of its strength. Grows every time the memory is recalled.
   */
  stability_days?: number;
}

/** One band of the freshness histogram in `memory.decay_overview`. */
export interface MemoryFreshnessBucket {
  /** Stable wire key: `fresh` | `stable` | `fading` | `archiving`. */
  key: string;
  count: number;
  /** Inclusive lower bound of the band, for the legend. */
  min_retrievability: number;
}

/** One day of the memory-accumulation trend. */
export interface MemoryTrendPoint {
  /** `YYYY-MM-DD`. */
  date: string;
  /** Memories recorded that day. */
  added: number;
  /** Running pile size at the end of that day. */
  total: number;
}

export interface MemoryDecayOverview {
  total: number;
  scanned: number;
  /** True when the scan cap bound — the numbers describe a recent slice only. */
  truncated: boolean;
  buckets: MemoryFreshnessBucket[];
  /** Faintest first — the memories closest to being filed away. */
  fading_soon: MemoryEntry[];
  /** Most-recalled first; entries never recalled are excluded. */
  most_recalled: MemoryEntry[];
  trend: MemoryTrendPoint[];
  window_days: number;
  /** Retrievability at which the archival job files a memory away. */
  archive_threshold: number;
}

export interface KeyFactEntry {
  id: string;
  agent_id: string;
  fact: string;
  channel: string;
  chat_id: string;
  source_session: string;
  timestamp: string;
  access_count: number;
}

export interface WikiPageMeta {
  path: string;
  title: string;
  updated: string;
  tags: string[];
}

export interface WikiSearchHit {
  path: string;
  title: string;
  score: number;
  context_lines: string[];
}

/**
 * WP5c — one auto-filed knowledge page, as listed by the curation station's
 * 自動建檔 audit tab. `sources` carries the conversation chain that produced
 * the page; `revision_count` mirrors the page's in-body revision log.
 */
export interface AutoWikiPage {
  /** Missing on older gateways; treat as needing confirmation. */
  state?: 'needs_confirmation' | 'confirmed';
  path: string;
  title: string;
  updated: string;
  /** charter | sop | spec | policy | reference */
  doc_type: string;
  /** Localised label already resolved by the backend (章程 / 流程 / …). */
  doc_type_label: string;
  sources: string[];
  revision_count: number;
  trust: number;
}

export interface WikiLintReport {
  total_pages: number;
  index_entries: number;
  orphan_pages: string[];
  broken_links: [string, string][];
  stale_pages: string[];
  healthy: boolean;
}

export interface WikiStats {
  exists: boolean;
  total_pages: number;
  by_directory: Record<string, number>;
  most_recent?: {
    title: string;
    path: string;
    updated: string;
  };
}

export interface WikiTrustRow {
  page_path: string;
  agent_id: string;
  trust: number;
  citation_count: number;
  error_signal_count: number;
  success_signal_count: number;
  last_signal_at: string | null;
  last_verified: string | null;
  do_not_inject: boolean;
  locked: boolean;
  updated_at: string;
}

export interface WikiTrustHistoryRow {
  ts: string;
  old_trust: number;
  new_trust: number;
  applied_delta: number;
  trigger: string;
  conversation_id: string | null;
  composite_error: number | null;
  signal_kind: string;
}

export interface SharedWikiStats {
  exists: boolean;
  total_pages: number;
  by_author: Record<string, number>;
  by_directory: Record<string, number>;
  most_recent?: {
    title: string;
    path: string;
    updated: string;
    author: string | null;
  };
}

/** `tasks.goal_create` / `tasks.skill_assign` answer. */
export interface GoalCreateResult {
  task: TaskInfo;
  iteration_cap: number;
  dispatch_enabled: boolean;
  /** Echoes the request's `plan_first` — lets the caller show "計畫已
   *  生成，等待你核准" instead of the normal assign toast. */
  plan_first: boolean;
  /** How many files were saved with the task. */
  attachments_saved?: number;
}

export interface SkillInfo {
  can_manage?: boolean;
  can_restore?: boolean;
  name: string;
  agent_id?: string | null;
  content: string;
  /** Which layer the skill came from: company-wide / department / this staffer. */
  scope?: 'global' | 'department' | 'agent';
  security_status?: 'pass' | 'warn' | 'fail';
  /** Absent on older gateways and locally authored skills: show as unsigned. */
  signature_status?: SkillSignatureStatus;
  /** B8: localised name / description and tags from the frontmatter (search). */
  display_name?: string;
  description?: string;
  tags?: string[];
  /** B8: false when switched off for this employee (not loaded). */
  enabled?: boolean;
  /** B8: times the system activated it for this employee, and the latest. */
  use_count?: number;
  last_used_at?: string | null;
  /** B8: file modification time, Unix seconds. */
  modified_at?: number | null;
  /** B8 aggregate view, company-wide rows: employees that have it. */
  holders?: SkillHolder[];
  enabled_count?: number;
}

/** B8: one employee holding a company-wide skill. */
export interface SkillHolder {
  can_manage?: boolean;
  can_restore?: boolean;
  agent_id: string;
  display_name?: string;
  enabled: boolean;
  use_count: number;
  last_used_at?: string | null;
}

/** B8: whether an employee's skill switch file could be read. */
export interface SkillStateStatus {
  ok: boolean;
  error?: string;
}

/**
 * One directory the gateway actually walked while answering `skills.list`.
 *
 * Without this an empty list is unfalsifiable from the browser — "no skills
 * installed" and "the folder I expected isn't the folder that gets read" look
 * identical. The empty state prints these so a customer can self-diagnose.
 */
export interface SkillScanPath {
  layer: 'global' | 'department' | 'agent';
  path: string;
  exists: boolean;
  count: number;
}

/** One skill in the current account's recent submitted skills. */
export interface RecentSkill {
  name: string;
  display_name: string;
  description: string;
}

/** Aggregate (`skills.list` with no `agent_id`) — every layer, every staffer. */
export interface SkillsListAll {
  global_skills: SkillInfo[];
  agents: Array<{
    agent_id: string;
    display_name?: string;
    skills: SkillInfo[];
    skill_state?: SkillStateStatus;
    can_manage?: boolean;
  }>;
  scanned?: SkillScanPath[];
  /** Set when activation counts could not be read. */
  usage_error?: string | null;
  /** True when the oldest-used pairs were cut off by the server's cap. */
  usage_truncated?: boolean;
}

/** `skills.list {agent_id}`. */
export interface SkillsListOne {
  agent_id?: string;
  skills: SkillInfo[];
  scanned?: SkillScanPath[];
  skill_state?: SkillStateStatus;
  can_manage?: boolean;
  usage_error?: string | null;
  usage_truncated?: boolean;
}

export interface HeartbeatInfo {
  agent_id: string;
  enabled: boolean;
  interval_seconds: number;
  cron: string;
  last_run?: string;
  next_run?: string;
  total_runs: number;
  active_runs: number;
  max_concurrent: number;
}

export interface AuditEvent {
  timestamp: string;
  event_type: string;
  agent_id: string;
  severity: 'info' | 'warning' | 'critical';
  details: Record<string, unknown>;
}

// ── Credential hygiene (WP-K) ──
// `security.credential_hygiene` / `security.credential_cleanup` never return
// the secret value itself — only the TOML path, twin status and severity.
export interface CredentialFinding {
  /** Dotted/bracket TOML path, e.g. "accounts[0].oauth_token". Never a value. */
  path: string;
  /** True when an encrypted `<field>_enc` twin already exists — safe for
   *  `security.credential_cleanup` to auto-remove. False = manual only. */
  has_enc_twin: boolean;
  severity: 'info' | 'low' | 'medium' | 'high';
}
export interface CredentialHygieneReport {
  clean: boolean;
  count: number;
  findings: CredentialFinding[];
}
export interface CredentialCleanupResult {
  cleaned: boolean;
  removed_paths: string[];
  backup_path?: string;
  message?: string;
}

// ── Credential protection (B2c) ──
// `security.credential_protection*`: where the credentials that let an AI
// employee act as a specific person are protected. Never carries a key —
// only a non-secret key id.
export type CredentialProtectionLevel = 'file' | 'user_store' | 'process_isolated' | 'app_bound';
export type CredentialProtectionState =
  | 'not_enabled'
  | 'ready'
  | 'needs_authorization'
  | 'missing'
  | 'key_changed'
  | 'invalid'
  | 'unsupported'
  | 'unavailable';
export interface CredentialProtectionStatus {
  /** Effective level now (`file` unless `ready`). */
  level: CredentialProtectionLevel;
  /** What this platform's credential store gives once enabled. */
  platform_level: CredentialProtectionLevel;
  backend: 'macos_keychain' | 'windows_credential_manager' | 'container_root_key' | 'none';
  state: CredentialProtectionState;
  key_id: string | null;
  enabled_at: string | null;
  person_identity_allowed: boolean;
  /** Closed startup refusal code; never contains key material. */
  refusal_reason?: string | null;
  /** Non-secret root-key history; this is not the current protection state. */
  root_key_recovery?: {
    latest_revocation: { reason: string; detail: string | null; timestamp: string } | null;
    recovery: string;
  } | null;
  /** Root-managed native Linux policy; display only, never dashboard-writable. */
  engine_socket_policy?: {
    action: 'revoke' | 'warn';
    warning_active: boolean;
    detail: string | null;
    risk_zh: string;
    command_warn: string;
    command_revoke: string;
  } | null;
  /** zh-TW one-liner from the gateway (CLI uses the same text). */
  summary: string;
  detail: string;
}

// ── Credential inventory (WP-H1 P1) ──
// `security.credential_inventory` is the structured answer to "which settings
// use a secret:// reference, which are still plaintext or _enc". It is built
// from `describe()`, which never resolves a credential and never holds one, so
// there is no value in this payload to mask.
/** Where a credential's value comes from. `ambiguous` is a lone field that is
 *  either ciphertext or plaintext and cannot be told apart without decrypting
 *  (the legacy `[integrations.*] secret` shape). */
export type CredentialSourceKind =
  | 'unset'
  | 'inline'
  | 'legacy'
  | 'env'
  | 'keychain'
  | 'file'
  | 'vault'
  | 'onepassword'
  | 'infisical'
  | 'local'
  | 'ambiguous';
export interface CredentialEntry {
  /** TOML path of the logical field, e.g. "channels.telegram_bot_token" or
   *  "agents.<id>.channels.discord.bot_token". Never a value. */
  path: string;
  configured: boolean;
  source: CredentialSourceKind;
  /** Non-secret description: "encrypted(keyfile)", "env:TG_TOKEN",
   *  "keychain:duduclaw/telegram", "plaintext(legacy)". */
  source_label: string;
  /** False for external references — those rotate in their own backend. */
  writable: boolean;
  /** A plaintext twin sits next to an encrypted twin (design §1.5). */
  residue: boolean;
  source_kind?: string;
  holder?: string | null;
  service?: string | null;
  kind?: string | null;
}
export type ChatCredentialKind = 'password' | 'api_key' | 'oauth_token' | 'ssh_key' | 'certificate' | 'connection_string' | 'cookie' | 'other';
export type ChatCredentialStatus = 'active' | 'revoked' | 'rotated' | 'expired' | 'false_positive';
export interface ChatCredential {
  id: string;
  kind: ChatCredentialKind;
  account_hint: string | null;
  service: string | null;
  service_source: string | null;
  source_kind: string;
  source_ref: string;
  source_ordinal?: number;
  provided_by: string;
  status: ChatCredentialStatus;
  first_seen_at: string;
  last_seen_at: string;
  last_used_at: string | null;
  note: string | null;
  note_source?: string;
  holders: Array<{ holder_kind: string; holder_id: string; revoked_at?: string | null }>;
}
export interface CredentialAuditQuery {
  kind?: string;
  status?: string;
  service?: string;
  limit?: number;
  offset?: number;
  export?: boolean;
}
export interface SecurityAuditVerification {
  status: 'missing' | 'unverified' | 'current_segment_consistent' | 'broken';
  scope: 'current_segment';
  intact: boolean;
  lines_checked?: number;
  line_number?: number;
}

export interface CredentialAuditReport {
  credentials: ChatCredential[];
  mode: 'audit' | 'mask';
  total?: number;
}

export interface CredentialInventoryReport {
  entries: CredentialEntry[];
  total: number;
  configured: number;
  /** Fields sourced from an external `secret://` reference. */
  referenced: number;
  residue: number;
  plaintext: number;
}

// ── Delegation permissions (WP21 §2.8) ──
/** How the gateway decides whether one AI staffer may hand work to another.
 *  `none` (v1.82, RM-137): no AI employee delegates to another; an
 *  unrecognised value or an unreadable config is enforced as `none` too. */
export type DelegationPolicy = 'department' | 'hierarchy' | 'open' | 'none';

export type DelegationRole = 'admin' | 'manager';
export interface DelegationOneWayPair { from: string; to: string; direction: 'outgoing' | 'incoming' }

export interface AdminAiSettings {
  enabled: boolean;
  config_state?: 'ok' | 'unreadable' | 'malformed';
  enabled_ack?: { by: string; by_name?: string; at: string };
}

export interface AdminAiUpdate {
  enabled: boolean;
  acknowledge_risk?: boolean;
}

export interface DelegationWarning {
  code: string;
  message: string;
}

export interface DelegationSettings {
  hash: string;
  unrestricted_roles?: DelegationRole[];
  allow_one_way?: Array<[string, string]>;
  /** The policy the gateway enforces (an unrecognised value reads `none`). */
  policy: DelegationPolicy;
  /** The value as written in config.toml, when present (v1.82+). */
  configured_policy?: string | null;
  /** Unordered agent-id pairs — a pair permits delegation in both directions. */
  allow: Array<[string, string]>;
  /** Operator-facing notes about values the gateway had to fall back on. */
  warnings: DelegationWarning[];
}

/** `delegation.effective.config_error` categories (v1.82, RM-137). */
export type DelegationConfigError = 'unreadable' | 'unparsable' | 'permissions_unreadable' | 'unknown';

/** `delegation.effective` (v1.82, RM-137) — what applies to one employee. */
export interface DelegationEffective {
  unrestricted?: boolean;
  owner_role?: DelegationRole | 'employee' | null;
  owner_display_name?: string | null;
  /** Owner role lookup failed; role exceptions cannot be confirmed. */
  unrestricted_error?: 'users_unreadable' | null;
  allow_one_way?: DelegationOneWayPair[];
  inactive_allow_one_way?: DelegationOneWayPair[];
  agent_id: string;
  /** Effective for this employee: `none` when the global policy or its own switch stops it. */
  policy: DelegationPolicy;
  /** Whether `policy` comes from the global setting or the employee's own `can_send_cross_agent`. */
  source: 'global' | 'agent_permissions';
  global_policy: DelegationPolicy;
  configured_policy: string | null;
  /** Set when the configured policy value was not recognised (enforced as `none`). */
  policy_warning: DelegationWarning | null;
  /**
   * Set when config.toml or this employee's agent.toml could not be read or
   * parsed — a category only, never config text (it can quote raw config).
   */
  config_error: DelegationConfigError | null;
  /** The zh-TW detail of `config_error` — sent to an Admin viewer only; may quote raw config. */
  config_error_detail?: string | null;
  /**
   * How many `[delegation] allow` entries the gateway dropped as malformed.
   * The only allow-warning information a non-Admin viewer receives (the
   * texts quote the raw entries, which may name employees the viewer cannot
   * view); an Admin reviews them in Settings › Delegation (`delegation.get`).
   */
  allow_warning_count?: number;
  /** The warning texts themselves — sent to an Admin viewer only. */
  allow_warnings?: string[];
  may_delegate: boolean;
  may_create_agents: boolean;
  permissions: { can_send_cross_agent: boolean; can_create_agents: boolean };
  /** Pairs naming this employee that take part in decisions. */
  allow_pairs: Array<[string, string]>;
  /** Pairs naming this employee that are written but do not apply under `policy`. */
  inactive_allow_pairs: Array<[string, string]>;
  /**
   * RM-137 L1: how many pairs above name an employee the viewer cannot view;
   * that end is sent as `hidden_peer_placeholder` instead of its id.
   */
  hidden_allow_pairs?: number;
  hidden_inactive_allow_pairs?: number;
  /** The placeholder string the gateway uses for a masked peer (`*hidden*`). */
  hidden_peer_placeholder?: string;
}

/** v1.54 global `[task_forward_model]` switches (calibrated prediction + held-out learning gate). */
export interface TaskForwardModelSettings {
  /** Master switch — task-level prediction itself. */
  enabled: boolean;
  /** Score every prediction against the real outcome (Brier/RPS + Murphy). */
  calibration_enabled: boolean;
  /** Inductive lessons must earn adoption out-of-sample before injection. */
  held_out_gate_enabled: boolean;
}

// ── Unified audit log (merges security, tool_call, channel_failure, feedback) ──
export type UnifiedAuditSource = 'security' | 'tool_call' | 'channel_failure' | 'feedback';

export interface UnifiedAuditEvent {
  timestamp: string;
  source: UnifiedAuditSource;
  event_type: string;
  agent_id: string;
  severity: 'info' | 'warning' | 'critical';
  summary: string;
  details: Record<string, unknown>;
}

export interface UnifiedAuditResponse {
  events: UnifiedAuditEvent[];
  source_counts: Record<UnifiedAuditSource, number>;
  total: number;
}

// ── W3-1 human takeover (read-only) — `takeover.list`. Surfaced in the W3-4
// developer panel's 系統 tab so a manager watching the fleet can see who is
// currently holding a conversation without leaving the page they're on. No
// write twin by design (see the gateway dispatch comment on `takeover.list`) —
// starting/extending/ending a takeover is a channel-side act.
export interface TakeoverRecord {
  /** Channel session key — the same shape `chat.sessions.list` uses. */
  conversation: string;
  channel: string;
  /** Human-readable channel name (already localized server-side). */
  channel_label: string;
  chat_id: string;
  agent_id: string;
  /** Display name only — `holder_user_id` is deliberately never sent here. */
  holder_display: string;
  started_at: string;
  until: string;
  /** Whole minutes left, floored at 0 (never negative). */
  minutes_left: number;
  claimed_task_ids: string[];
}

export interface TakeoverListResponse {
  count: number;
  items: TakeoverRecord[];
}

export interface SkillIndexEntry {
  name: string;
  description: string;
  tags: string[];
  author: string;
  url: string;
  compatible: string[];
}

// ── Agent Reliability Dashboard (W20-P0) ─────────────────────────────────────

export interface ReliabilitySummary {
  /** Agent identifier. */
  agent_id: string;
  /** Measurement window in days (default 7). */
  window_days: number;
  /** Mean per-event-type success rate (0.0–1.0). */
  consistency_score: number;
  /** Overall success rate (0.0–1.0). */
  task_success_rate: number;
  /** Fraction of skill_activate events (0.0–1.0). */
  skill_adoption_rate: number;
  /** Fraction of llm_fallback_triggered events (0.0–1.0). */
  fallback_trigger_rate: number;
  /** Total events counted in the window. */
  total_events: number;
  /** RFC3339 timestamp when the summary was generated. */
  generated_at: string;
}

// ── Task Board types ────────────────────────────────────────

// Iterative Kanban (v1.45): `review` (goal-mode acceptance pending) and
// `revising` (judge-rejected, awaiting the next round) are now first-class
// board columns. `pending` / `cancelled` are transient/terminal states the
// backend may also return; the board simply doesn't give them a column.
export type TaskStatus =
  | 'todo'
  | 'in_progress'
  | 'review'
  | 'revising'
  | 'done'
  | 'blocked'
  | 'needs_human'
  | 'failed'
  | 'pending'
  | 'cancelled'
  // Discovery rows (`kind: "discovery"`) in `tasks.list`: waiting for the
  // operator's approval / waiting for a worker. Display-only — never written
  // by the UI (`WritableStatus` stays the four board statuses).
  | 'pending_approval'
  | 'queued';
export type TaskPriority = 'low' | 'medium' | 'high' | 'urgent';

/** H11 — why a goal task is parked `needs_human`. Mirrors the Rust
 *  `pause_reason::PauseReason` wire tokens exactly (that enum's
 *  `wire_tokens_are_pinned` test guards the other side of this contract).
 *  `'unknown'` is what every unclassified / legacy row resolves to. */
export type PauseReasonToken =
  | 'no_progress'
  | 'budget_exhausted'
  | 'blocked_needs_decision'
  | 'model_tier_exceeded'
  | 'infra'
  | 'restart'
  | 'operator_paused'
  | 'unknown';

export type CriteriaUnitStatus = 'planned' | 'covered' | 'blocked' | 'candidate';

export interface CriteriaLedgerUnit {
  id: string;
  /** Short handle shown to people: "C1".. */
  handle: string;
  text: string;
  status: CriteriaUnitStatus;
  evidence: string[];
  unresolved: string[];
  updated_round: number | null;
}

/** WP-G2 per-criterion acceptance ledger (null/absent = feature off for this task). */
export interface CriteriaLedger {
  mode: 'off' | 'report' | 'enforce';
  units: CriteriaLedgerUnit[];
  last_report_round: number | null;
  invalid_reports: number;
}

/** When a scheduled assignment fires, as the dashboard sends it
 *  (`tasks.goal_create` / `tasks.create` with `schedule`). Times are
 *  wall-clock in `schedule_timezone`; `cron` is Admin-only. */
export type AssignScheduleInput =
  | { kind: 'once'; at: string }
  | { kind: 'hourly'; minute?: number }
  | { kind: 'daily' | 'weekdays'; time: string }
  | { kind: 'weekly'; days: number[]; time: string }
  | { kind: 'cron'; expr: string };

/** The stored schedule (`assign_schedules.list`); `days` 1 = Monday … 7 = Sunday. */
export type AssignScheduleSpec =
  | { kind: 'once'; at: string }
  | { kind: 'hourly'; minute: number }
  | { kind: 'daily' | 'weekdays'; hour: number; minute: number }
  | { kind: 'weekly'; days: number[]; hour: number; minute: number }
  | { kind: 'cron'; expr: string };

/** One scheduled assignment. Every fire re-checks the creator's right. */
export interface AssignScheduleInfo {
  creator_access_lost?: boolean | null;
  can_manage?: boolean;
  id: string;
  agent_id: string;
  kind: 'task' | 'goal';
  title: string;
  description: string;
  schedule: AssignScheduleSpec;
  timezone: string | null;
  status: 'active' | 'paused' | 'done';
  /** `by_user` | `access_lost` | `agent_unavailable` | `create_failed` | `schedule_restricted`. */
  pause_reason: string | null;
  created_via: string;
  creator_user_id: string;
  /** Filled in an Admin's "everyone" listing for other people's rows. */
  creator_name: string | null;
  next_fire_at: string | null;
  last_fire_at: string | null;
  last_task_id: string | null;
  /** `created` | `skipped:<reason>` | `failed`. */
  last_outcome: string | null;
  fire_count: number;
  skip_count: number;
  created_at: string;
}

export interface TaskInfo {
  /** Set by the server when the reader may see only this card: the task's
   *  content is limited to an audience the reader is not in. */
  restricted?: boolean;
  /** Who the task was handed over for (`user:<account id>`), when a person
   *  assigned it; and where (`line`, `webchat`, `dashboard`, …). */
  on_behalf_of?: string | null;
  created_via?: string | null;
  /** Discovery is orchestrated separately from the ordinary goal worker. */
  kind?: 'task' | 'goal' | 'discovery';
  id: string;
  title: string;
  description: string;
  status: TaskStatus;
  priority: TaskPriority;
  assigned_to: string;
  created_by: string;
  created_at: string;
  updated_at: string;
  completed_at?: string;
  blocked_reason?: string;
  /** Latest judge feedback / escalation reason (populated for needs_human). */
  judge_feedback?: string;
  /** H11 — closed classification of WHY the task parked `needs_human`, as a
   *  stable token the UI maps to `goals.pauseReason.<token>`. The server
   *  always resolves it, so an unrecognised/legacy row arrives as
   *  `'unknown'` rather than absent. Only meaningful while
   *  `status === 'needs_human'`; cleared once a human resolves the pause. */
  pause_reason?: PauseReasonToken;
  pending_question?: { question: string; options: string[]; asked_at: string; expires_at: string } | null;
  /** I-1c "想一想": a generated execution plan awaiting human approval.
   *  Only meaningful while `status === 'needs_human'` — the server clears it
   *  after the first dispatch that follows approval, and scopes it to
   *  `needs_human` the same defensive way as `pause_reason`. */
  plan_pending?: string | null;
  /** Independent, display-only review JSON; never execution instructions. */
  plan_review?: string | null;
  parent_task_id?: string;
  tags: string[];
  message_id?: string;
  // ── Iterative Kanban (v1.45) ──────────────────────────────
  /** Judge-rejection round counter (0 = first attempt). */
  revision_round?: number;
  /** Set once `revision_round` reaches the soft cap — diminishing returns. */
  diminishing?: boolean;
  /** Cumulative agent processing seconds (the "agent clock"). */
  agent_seconds?: number;
  /** Lease deadline (RFC3339); a past value with an in_progress task = stale. */
  lease_expires_at?: string;
  // ── Goal-loop surface (2026-08-14 /goals page) ────────────
  /** True for autonomous goal tasks driven by the goal loop. */
  goal_mode?: boolean;
  cost_cap_cents?: number | null;
  effective_cost_cap_cents?: number | null;
  /** This goal's own run limit in seconds; null ⇒ the employee's own. */
  timeout_secs?: number | null;
  measured_spent_cents?: number | null;
  /** Acceptance contract the judge verifies against. */
  acceptance_criteria?: string | null;
  /** The current round's submitted result (judge input). */
  result_summary?: string | null;
  retry_count?: number;
  max_retries?: number;
  /** Worker lease holder, or the human decider after a takeover. */
  claimed_by?: string | null;
  /** Parsed `goal_state_json`: confirmed_facts / pending_hypotheses. */
  goal_state?: { confirmed_facts?: string[]; pending_hypotheses?: string[] } | null;
  // ── Goal assignment form v2 (design-market-belief-loop-2026-08.md §6,
  // G1, 2026-08-14) ─────────────────────────────────────────
  /** Per-goal wall-clock deadline (RFC3339), when the assign form set a
   *  `duration_hours`. `null` ⇒ only the global wall-clock budget applies. */
  deadline_at?: string | null;
  /** Per-goal risk boundary text the user explicitly typed into the assign
   *  form. `null` ⇒ the deployment baseline boundary applies instead. */
  risk_boundary?: string | null;
  // ── W2-3 reverse handoff (E8) ─────────────────────────────
  /** Originating channel of a `/goal` command (e.g. `telegram`), when known.
   *  `null`/absent for tasks not launched from a channel conversation. */
  channel?: string | null;
  /** Server-resolved "open in `channel`" URL, or `null` when nothing could
   *  be constructed for this platform (never a raw chat/message id — see
   *  `channel_link.rs`). Render the button ONLY when this is a non-empty
   *  string. */
  channel_link?: string | null;
  /** Verified originating WebChat session, returned only in the caller's own task list. */
  source_chat_session?: string | null;
  // ── I-3b task list operations (2026-08-15) ────────────────
  /** Recoverable off-board — hidden from every general listing
   *  (`tasks.list` / `tasks.list_page` with `archived` unset or `false`) by
   *  default. */
  archived?: boolean;
  /** Sorted first within `tasks.list_page` results (`ORDER BY pinned DESC`). */
  pinned?: boolean;
}

/** One judge-review round of a goal-mode task (Iterative Kanban timeline). */
export interface TaskIteration {
  round: number;
  dispatched_at: string;
  submitted_at?: string | null;
  judged_at?: string | null;
  verdict?: 'accepted' | 'rejected' | 'escalated' | null;
  judge_feedback?: string | null;
  feedback_class?: string | null;
  /** Per-aspect MAV panel results — null for deterministic rejections and
   *  rows judged before 2026-08-14. */
  aspects?: Array<{ name: string; pass: boolean; reason: string; criterion?: boolean }> | null;
  /** How many times this round was dispatched (stall re-dispatches). */
  dispatch_count?: number;
  /** Same-(state, action) repeat streak at dispatch time (≥2 = no progress). */
  repeat_streak?: number | null;
}

/** Per-agent flow metrics (Iterative Kanban analytics). */
export interface AgentFlowMetrics {
  agent_id: string;
  goal_tasks: number;
  finished: number;
  first_pass_yield: number;
  avg_rounds: number;
  avg_agent_seconds: number;
  avg_cycle_seconds: number;
  review_queue_depth: number;
}

/** Board-level + per-agent flow metrics returned by tasks.flow_metrics. */
export interface FlowMetrics {
  agents: AgentFlowMetrics[];
  review_queue_depth: number;
  review_wip_limit: number;
  accepts_last_7d: number;
  avg_daily_accepts_7d: number;
}

// RFC-24 Decision Continuity
export interface DecisionOption {
  key: string;
  content: string;
}

export interface DecisionInfo {
  id: string;
  question: string;
  options: DecisionOption[];
  created_at?: string | null;
}

export interface TaskCreateParams {
  title: string;
  description?: string;
  priority?: TaskPriority;
  /** Required: the gateway refuses `tasks.create` without it
   *  ("assigned_to is required", handlers/dispatch_org.rs) and checks the
   *  caller's Operator access on this agent. */
  assigned_to: string;
  tags?: string[];
  parent_task_id?: string;
}

export interface TaskUpdateParams {
  cost_cap_cents?: number;
  title?: string;
  description?: string;
  status?: TaskStatus;
  priority?: TaskPriority;
  assigned_to?: string;
  blocked_reason?: string;
  tags?: string[];
}

// ── Co-edited plan types (U4) ───────────────────────────────

export type PlanStatus = 'active' | 'done' | 'archived';
export type PlanStepStatus = 'todo' | 'doing' | 'done' | 'skipped';
export type PlanAssigneeKind = 'user' | 'agent';

/** A shared plan co-edited by the user and one AI employee. */
export interface PlanInfo {
  id: string;
  title: string;
  description: string;
  /** Owning AI employee. */
  agent_id: string;
  goal_id?: string | null;
  status: PlanStatus;
  created_by: string;
  created_at: string;
  updated_at: string;
  /** Progress counters — present on `plans.list` responses. */
  steps_total?: number;
  steps_done?: number;
}

export interface PlanStep {
  id: string;
  plan_id: string;
  text: string;
  assignee_kind: PlanAssigneeKind;
  /** User id (kind=user) or agent id (kind=agent). Empty = unassigned. */
  assignee: string;
  status: PlanStepStatus;
  step_order: number;
  created_at: string;
  updated_at: string;
}

export interface PlanCreateParams {
  title: string;
  agent_id: string;
  description?: string;
  goal_id?: string;
  steps?: Array<{ text: string; assignee_kind?: PlanAssigneeKind; assignee?: string }>;
}

export interface PlanStepUpdateParams {
  text?: string;
  status?: PlanStepStatus;
  assignee_kind?: PlanAssigneeKind;
  assignee?: string;
  /** Target display index — reorder. */
  position?: number;
}

// ── Activity Feed types ─────────────────────────────────────

export type ActivityType =
  | 'computer_session.started'
  | 'task_created'
  | 'task_completed'
  | 'task_blocked'
  | 'task_assigned'
  | 'agent_reply'
  | 'agent_created'
  | 'memory_distilled'
  | 'wiki_written'
  | 'skill_learned'
  | 'evolution_triggered'
  | 'autopilot_triggered'
  | 'autopilot_lag'
  // v1.82 approval gate (`autopilot_engine/approval_gate.rs`): a gated fire
  // waiting for an Admin, an approval-gate outcome an Admin must hear about
  // (blocked / approval error / expired / stale / breaker open / outcome
  // unknown), and a gated fire that ended without running (denied, or
  // skipped by an autonomy pause).
  | 'autopilot_awaiting_approval'
  | 'autopilot_approval_blocked'
  | 'autopilot_approval_settled'
  | 'error'
  // W2-8 — `channel_alerts.rs` (W2-4) writes these two Activity Feed rows
  // (a channel outage crossing the alert threshold, and its later
  // resolution). Both existed on the wire before this type declared them —
  // they rendered with the generic fallback icon until now.
  | 'channel_send_failure_alert'
  | 'channel_recovered'
  | 'quota_outage'
  | 'quota_outage_recovered'
  | 'auth_outage'
  | 'auth_outage_recovered'
  | 'company_tool_blocked'
  | 'company_tool_batch_adopted';

export interface ActivityEvent {
  id: string;
  type: ActivityType;
  agent_id: string;
  task_id?: string;
  summary: string;
  timestamp: string;
  metadata?: Record<string, unknown>;
}

// ── Work Timeline types (G11) ───────────────────────────────

/** Lane kinds the company timeline can carry. */
export type TimelineKind =
  | 'task'
  | 'delegation'
  | 'heartbeat'
  | 'skill'
  | 'autopilot'
  | 'governance'
  | 'problem'
  | 'activity';

/** One Gantt row of the company work timeline — derived server-side from real
 *  timestamps only. An instant is `ended_at === started_at` (rendered as a dot). */
export interface TimelineRow {
  agent_id: string;
  kind: TimelineKind;
  label: string;
  /** RFC3339. */
  started_at: string;
  /** null = still running (bar extends to now); `=== started_at` = instant. */
  ended_at: string | null;
  status: string;
  ref_id: string;
  /** Linked task; activity ref_id identifies the activity rather than the task. */
  task_id?: string | null;
  /** Last task update, not necessarily the moment its status changed. */
  updated_at?: string;
}

export interface TimelineListResult {
  rows: TimelineRow[];
  /** Server row cap; when `truncated` is true the window holds more than `cap` rows. */
  cap: number;
  truncated: boolean;
  from: string;
  to: string;
}

// ── Live Canvas types (G15) ─────────────────────────────────

/** One stored canvas version (current or historical). */
export interface CanvasInfo {
  /** Monotonic version number (server-assigned, per push). */
  seq: number;
  agent_id: string;
  title: string;
  /**
   * Server-sanitized HTML. Empty string ⇒ the agent cleared the canvas.
   * Render ONLY via a sandboxed iframe (see lib/canvas-doc.ts) — never
   * dangerouslySetInnerHTML.
   */
  html: string;
  /** Complete server document with CSP and base CSS; absent when cleared or on older gateways.
   * Use only as iframe srcdoc with sandbox="".
   */
  document?: string;
  updated_at: string;
}

/** History metadata — no HTML body (versions can be up to 256 KB each). */
export interface CanvasVersionMeta {
  seq: number;
  title: string;
  updated_at: string;
  /** Sanitized HTML size in bytes (0 ⇒ cleared tombstone). */
  bytes: number;
}

export interface CanvasGetResult {
  agent_id: string;
  /** null ⇒ the agent has never pushed (or the requested seq is gone). */
  canvas: CanvasInfo | null;
  /** Retained versions, newest first (≤ 5). */
  history: CanvasVersionMeta[];
}

// ── Task comment types (L2) ─────────────────────────────────

/** A human-authored comment on a task (distinct from system activity events). */
export interface TaskComment {
  id: string;
  task_id: string;
  /** Authoring user id (from the authenticated session). */
  author_user: string;
  body: string;
  created_at: string;
}

// ── Autopilot types ─────────────────────────────────────────

// The rule wire contract lives in `./autopilot-rules` (one module mirrors
// the gateway's trigger list, condition operators and action fields).
export type {
  AutopilotTriggerEvent,
  AutopilotActionType,
  AutopilotCondition,
  AutopilotConditionLeaf,
  AutopilotAction,
  AutopilotRule,
  AutopilotCreateParams,
  AutopilotUpdateFields,
} from './autopilot-rules';
export type { AutopilotHistoryResult } from './autopilot-history';
/** Safe member-facing rule projection returned by autopilot.affecting_me. */
export interface AutopilotNotifyDestination {
  channel: string;
  chat_id: string;
  kind: 'self' | 'agent';
  agent_id: string | null;
  label: string;
}

export interface AffectingAutopilotRule {
  id: string;
  name: string;
  enabled: boolean;
  trigger_event: string;
  conditions: AutopilotRule['conditions'];
  action_kinds: string[];
  target_agents: string[];
  actions: Array<{ type: string; target_agent: string; require_approval: boolean; prompt?: string; skill_name?: string }>;
  require_approval: boolean;
  owner_department: string | null;
  creator_access_lost: boolean | null;
  history: Array<{ triggered_at: string; result: string }>;
}

export interface AutopilotHistoryEntry {
  id: string;
  rule_id: string;
  rule_name: string;
  triggered_at: string;
  /** Every status the gateway writes (`./autopilot-history`); a newer
   *  gateway may send one this dashboard does not know — rendered raw. */
  result: import('./autopilot-history').AutopilotHistoryResult | (string & {});
  /** `Option<String>` on the gateway: serialized as `null` when absent. */
  details?: string | null;
}

// ── Resident sensing observability (WP4) ────────────────────
// Backend: `ticks.sources` / `ticks.recent` RPCs (handlers.rs). Field names
// intentionally mirror the wire shape 1:1 — no dashboard-side renaming.

export interface TickDroppedCounts {
  rate_cap: number;
  unchanged: number;
  oversize: number;
  fetch_error: number;
  /** websocket sources only — binary frames the text-only pipeline refuses. */
  non_text: number;
  /**
   * Payloads that resolved none of the source's configured `json_fields` —
   * a feed's control/heartbeat frames. Always present; 0 for a source that
   * declares no `json_fields`.
   */
  no_fields: number;
}

export interface TickSourceStatus {
  id: string;
  kind: 'http_poll' | 'command' | 'file_tail' | 'websocket';
  enabled: boolean;
  interval_secs: number;
  max_events_per_minute: number;
  last_tick_ts: string | null;
  events_per_minute_approx: number;
  events_emitted_total: number;
  dropped: TickDroppedCounts;
}

export interface TickScreenCounts {
  pass: number;
  drop: number;
  unavailable: number;
}

export interface TicksSourcesResult {
  enabled: boolean;
  allow_command_sources: boolean;
  /**
   * Named knob bundle from `config.toml [tick] preset`, or `null` when none is
   * configured (every per-source default is then the historical one).
   * Read-only on the dashboard — the config file owns it.
   */
  preset: 'conservative' | 'aggressive' | null;
  sources: TickSourceStatus[];
  screen: TickScreenCounts;
}

export interface TickRecordEntry {
  ts: string;
  fields: Record<string, unknown>;
  raw: string | null;
}

export interface TicksRecentResult {
  source: string;
  records: TickRecordEntry[];
}

// ── Skill Sharing types ─────────────────────────────────────

export interface SharedSkillInfo {
  name: string;
  description: string;
  shared_by: string;
  shared_at: string;
  adopted_by: string[];
  usage_count: number;
  tags: string[];
}

// RFC-26 Live Run Forking
export interface ForkSummary {
  fork_id: string;
  agent_id: string;
  merge_mode: string;
  resolved: boolean;
  winner: string | null;
  promoted: boolean;
  aggregate_spent_usd: number;
  created_at: string;
}

export interface ForkBranch {
  branch_id: string;
  steering: string | null;
  state: string;
  budget_usd: number;
  spent_usd: number;
  test_exit_code: number | null;
  output: string;
}

export interface ForkDetail {
  fork_id: string;
  agent_id: string;
  prompt: string;
  merge_mode: string;
  resolved: boolean;
  winner: string | null;
  promoted: boolean;
  branches: ForkBranch[];
}

/** Tri-state hardware fit for one quant (`localmodels.*`). */
export type MarketFit = 'comfortable' | 'tight' | 'too_big';

export interface MarketQuant {
  filename: string;
  quant: string;
  size_bytes: number;
  shards?: string[];
  imatrix: boolean;
  fit: MarketFit;
  /** MoE only: fit when experts are offloaded to system RAM (cpu_moe). */
  fit_offload?: MarketFit;
}

export interface MarketModel {
  repo: string;
  name: string;
  publisher: string;
  downloads: number;
  likes: number;
  gated: boolean;
  params_b?: number;
  architecture?: string;
  moe: boolean;
  active_params_b?: number;
  context_length?: number;
  has_chat_template: boolean;
  languages: string[];
  recommended?: MarketQuant;
  quants: MarketQuant[];
}

export interface MarketHardware {
  gpu_name: string;
  gpu_type: string;
  vram_available_mb: number;
  ram_total_mb: number;
  ram_available_mb: number;
}

export interface MarketInstallJob {
  id: number;
  repo: string;
  filename: string;
  state: 'queued' | 'downloading' | 'completed' | 'failed' | 'cancelled';
  downloaded_bytes: number;
  total_bytes: number;
  error?: string;
  dest?: string;
}

/** One curated GGUF from `inference.local.catalog`. `fit` and `installed`
 *  are computed per request for THIS machine, not stored in the table. */
export interface LocalCatalogModel {
  id: string;
  display_name: string;
  hf_repo: string;
  file: string;
  size_bytes: number;
  params_b: number;
  quant: string;
  min_ram_gb: number;
  recommended_for: string[];
  /** Repo, filename, byte size and ungated downloadability were checked
   *  against the live Hugging Face API on `verified_at`. */
  verified: boolean;
  verified_at: string;
  fit: MarketFit;
  installed: boolean;
}

/** `inference.local.status` — every state the banner needs, each read from
 *  a live probe or scan rather than asserted from configuration. */
export interface LocalInferenceStatus {
  /** Running on a DuDuClaw OS device that shipped the local model engine. */
  appliance: boolean;
  llama_server_present: boolean;
  endpoint: string;
  /** The local model service answered its liveness endpoint just now. */
  reachable: boolean;
  /** Model name the service reports serving; null when unreachable. */
  loaded_model: string | null;
  /** Model file the saved settings point at; null when never configured. */
  configured_model: string | null;
  models_dir: string;
  has_model: boolean;
  installed: Array<{ filename: string; size_bytes: number }>;
  downloads: MarketInstallJob[];
}

// ── Fine-tuning / post-training (`finetune.*`, WP-E) ─────────────────────
// Training never runs on this machine — the appliance has integrated
// graphics only. These types describe curating a dataset here, training it
// on a GPU elsewhere, and importing the result back.

export type FineTuneFormat = 'sharegpt' | 'alpaca';
export type FineTuneMethod = 'sft' | 'dpo';
export type FineTuneBackendId = 'dry_run' | 'remote_gpu_ssh' | 'together';

export interface FineTuneSources {
  agent_ids: string[];
  since: string | null;
  include_approvals: boolean;
  include_task_results: boolean;
}

export interface FineTuneDatasetCounts {
  conversations: number;
  task_results: number;
  approvals: number;
  sft_rows: number;
  preference_rows: number;
  bytes: number;
}

export interface FineTuneDatasetFile {
  name: string;
  rows: number;
  size_bytes: number;
}

export interface FineTuneDataset {
  id: string;
  name: string;
  format: FineTuneFormat;
  created_at: string;
  built_at?: string | null;
  sources: FineTuneSources;
  preference_pairs: boolean;
  counts: FineTuneDatasetCounts;
  files: FineTuneDatasetFile[];
}

export interface FineTuneRemoteGpu {
  host: string;
  user: string;
  key_path: string;
  workdir: string;
  python: string;
  llama_cpp_dir?: string | null;
}

export interface FineTuneJobConfig {
  dataset_id: string;
  backend: FineTuneBackendId;
  base_model: string;
  method: FineTuneMethod;
  template: string;
  lora_rank: number;
  lora_alpha: number;
  epochs: number;
  learning_rate: number;
  cutoff_len: number;
  per_device_batch_size: number;
  gradient_accumulation_steps: number;
  remote?: FineTuneRemoteGpu | null;
  together?: { model: string; suffix?: string | null } | null;
}

export interface FineTuneArtifact {
  name: string;
  path: string;
  size_bytes: number;
}

export interface FineTuneJob {
  id: string;
  config: FineTuneJobConfig & { id: string };
  /** No percentage exists on purpose — the gateway never invents progress. */
  state: 'planned' | 'preparing' | 'running' | 'succeeded' | 'failed' | 'cancelled';
  detail?: string | null;
  created_at: string;
  started_at?: string | null;
  finished_at?: string | null;
  remote_ref?: string | null;
  error?: string | null;
  artifacts: FineTuneArtifact[];
  /** Verbatim tail of the real training log. */
  log_tail: string[];
}

/** Per-agent forward-model aggregate (`forward.summary`). */
export interface ForwardAgentSummary {
  agent_id: string;
  total: number;
  settled: number;
  avg_brier: number | null;
  avg_composite_error: number | null;
  /** Settled rows by error category (negligible/moderate/significant/critical). */
  categories: Record<string, number>;
  /** Settled rows by observation fidelity (full/mcp_only/none). */
  fidelity: Record<string, number>;
  /** All rows by prediction source tier. */
  sources: Record<string, number>;
  last_settled_at: string | null;
}

/** One prediction row (`forward.recent`), newest first. */
export interface ForwardPredictionRow {
  prediction_id: string;
  task_id: string;
  agent_id: string;
  round: number;
  source: string;
  fidelity: string | null;
  category: string | null;
  brier: number | null;
  composite_error: number | null;
  created_at: string;
  settled_at: string | null;
  /** Compact predicted-vs-actual pair for the list view (v1.59). */
  expected_outcome?: string | null;
  observed_outcome?: string | null;
  expected_artifact?: string | null;
  observed_artifact?: string | null;
  /** Task board title resolved server-side; null when the task is gone. */
  task_title?: string | null;
}

/** Expected side of one forward-chain round (parsed prediction). */
export interface ForwardChainExpected {
  tool_classes: string[];
  call_band: [number, number];
  outcome: string;
  artifact: string;
  confidence: number;
}

/** Observed side of one forward-chain round (parsed observation). */
export interface ForwardChainObserved {
  tool_classes: string[];
  calls: number;
  errors: number;
  outcome: string;
  artifact: string;
  fidelity: string;
  window_start: string;
  window_end: string;
}

/** One round of a task's predict→act→observe→score loop (`forward.chain`). */
export interface ForwardChainRound {
  prediction_id: string;
  task_id: string;
  agent_id: string;
  round: number;
  source: string;
  state_key: string;
  created_at: string;
  settled_at: string | null;
  expected: ForwardChainExpected | null;
  observed: ForwardChainObserved | null;
  fidelity: string | null;
  category: string | null;
  composite_error: number | null;
  brier: number | null;
  /** Which dimension the prediction missed on — null for legacy rows. */
  error_breakdown: {
    tool_set_error: number;
    volume_error: number;
    outcome_error: number;
    outcome_error_applicable: boolean;
    artifact_error: number;
  } | null;
}

/** Query-time calibration verdict for one agent (`forward.calibration`). */
export interface ForwardCalibration {
  agent_id: string;
  n: number;
  hit_rate: number | null;
  avg_brier: number | null;
  brier_skill_score: number | null;
  reliability: number | null;
  resolution: number | null;
  uncertainty: number | null;
  bins: Array<{ p_mean: number; emp_rate: number; n: number }>;
  /** supported | candidate | indistinguishable_from_luck */
  label: string;
}

/** One learned state bucket (`forward.states`), most-sampled first. */
export interface ForwardStateRow {
  state_key: string;
  agent_id: string;
  n_samples: number;
  last_updated: string;
}

/** One belief entry (`belief.recent`) — external-world prediction
 *  bookkeeping, parallel to the task forward model above. */
export interface BeliefRow {
  belief_id: string;
  agent_id: string;
  subject: string;
  horizon: string;
  /** up | down | flat */
  direction: string;
  prob: number;
  rationale: string | null;
  ref_value: number | null;
  predicted_at: string;
  stats_injected: boolean;
  realized_value: number | null;
  realized_direction: string | null;
  /** hit | miss | flat_band | null (unsettled) */
  outcome: string | null;
  brier: number | null;
  settled_at: string | null;
  /** `agent+tick_verified` = cross-checked; anything else (incl. null on
   *  legacy rows) is the agent's own unverified report. */
  settle_source: string | null;
  source_goal_id: string | null;
}

/** Cross-checked settlements of one subject (`BeliefStats.per_subject[].verified`).
 *  Use `n` as the denominator of any proportion. */
export interface BeliefSubjectVerified {
  n: number;
  hits: number;
  mean_brier: number | null;
}

/** Self-reported (unverified) settlements of one subject: a count only. */
export interface BeliefSubjectSelfReported {
  n: number;
}

/** Per-subject rollup inside `BeliefStats.per_subject`. */
export interface BeliefSubjectStat {
  subject: string;
  verified: BeliefSubjectVerified;
  self_reported: BeliefSubjectSelfReported;
}

/** `calibrated` needs >= 30 verified settlements. */
export type BeliefCalibrationStatus =
  | 'no_verified_settlements'
  | 'insufficient_samples'
  | 'calibrated';

/** Calibration over cross-checked settlements ONLY. `n`/`hits` always
 *  present; every other field is null unless `calibration_status` is
 *  `calibrated`. */
export interface BeliefVerifiedStats {
  n: number;
  hits: number;
  hit_rate: number | null;
  hit_rate_wilson_low: number | null;
  mean_brier: number | null;
  overconfidence: number | null;
}

/** The agent's own unverified settlements. NOT calibration: `hit_rate` is
 *  descriptive and must not be shown as a score. */
export interface BeliefSelfReportedStats {
  n: number;
  hit_rate: number | null;
}

/** Per-agent belief stats (`belief.summary`). Calibration lives only under
 *  `verified`; there are no flat calibration fields on purpose. */
export interface BeliefStats {
  agent_id: string;
  /** Every submitted belief, settled or not. */
  n_submitted: number;
  /** Every settled belief: verified.n + self_reported.n. */
  n_settled_all: number;
  calibration_status: BeliefCalibrationStatus;
  verified: BeliefVerifiedStats;
  self_reported: BeliefSelfReportedStats;
  per_subject: BeliefSubjectStat[];
}

// ── Security Audit (secaudit dashboard, DESIGN-code-security-audit-2026-08
// §3.1) — reports written by `duduclaw secaudit --save`. Field names mirror
// `crates/duduclaw-cli/src/secaudit/schema.rs`'s snake_case JSON contract
// verbatim; the gateway passes the report through as JSON rather than
// re-typing it (see `secaudit_reports.rs`'s doc comment), so these
// interfaces are the dashboard's own mirror of that same contract. */

/** critical | high | medium | low | info counts (`Summary.by_severity`). */
export interface SecauditSeverityCounts {
  critical: number;
  high: number;
  medium: number;
  low: number;
  info: number;
}

/** One row of `secaudit.reports` — shallow summary only, tolerant of a
 *  broken file (`parse_error` set, every other field `null`/absent). */
export interface SecauditReportRow {
  file: string;
  /** RFC3339, filesystem mtime. */
  mtime: string;
  repo: string | null;
  started_at: string | null;
  /** quick | deep */
  profile_mode: string | null;
  total_findings: number | null;
  by_severity: SecauditSeverityCounts | null;
  engines_run_count: number | null;
  engines_missing_count: number | null;
  parse_error: string | null;
}

/** One piece of a finding's evidence chain
 *  (static_hit | ai_analysis | adversarial_review | poc_transcript). */
export interface SecauditEvidenceItem {
  kind: string;
  source: string;
  detail: string;
  recorded_at: string;
}

/** candidate | confirmed | refuted | needs_human | suppressed. Only the
 *  first three of "confirmed/refuted/suppressed" are operator-writable via
 *  `secaudit.finding_status`. */
export type SecauditFindingStatus = 'confirmed' | 'suppressed' | 'refuted';

export interface SecauditFinding {
  id: string;
  source_engine: string;
  /** secret | static_analysis | dependency_vulnerability | other */
  kind: string;
  /** critical | high | medium | low | info */
  severity: string;
  title: string;
  file: string;
  line: number | null;
  snippet: string;
  rule_id: string;
  evidence: SecauditEvidenceItem[];
  /** candidate | confirmed | refuted | needs_human | suppressed */
  status: string;
  // ── schema v2 (all optional; absent on v1 reports) ──
  root_fingerprint?: string;
  file_hash?: string | null;
  /** scanner_rule | model_self_reported | operator */
  severity_basis?: string;
  threat_model?: SecauditThreatModel | null;
  trace?: SecauditTraceStep[];
  conditions?: SecauditCondition[];
  blockers?: string[];
  validation_plan?: SecauditValidationPlan | null;
  precheck?: SecauditPrecheck | null;
}

export interface SecauditThreatModel {
  principal: string;
  input: string;
  control: string;
  boundary: string;
  affected: string;
  result: string;
}

export interface SecauditTraceStep {
  /** entrypoint | propagation | sink */
  kind: string;
  file: string;
  line: number;
  scope: string;
  description: string;
}

export interface SecauditCondition {
  /** authentication_level | authorization_role | user_interaction | … */
  kind: string;
  description: string;
}

export interface SecauditValidationPlan {
  local: string | null;
  deployment: string | null;
}

export interface SecauditPrecheck {
  passed: boolean;
  violations: string[];
}

/** budget_cannot_fund_reserves | validation_budget_exhausted |
 *  critic_budget_exhausted | engine_unavailable | interrupted */
export type SecauditIncompleteReason = string;

export interface SecauditModuleCoverage {
  module_path: string;
  /** covered | candidate | deferred | unreadable | llm_failed | parse_failed */
  status: string;
  reason: string | null;
  reviewed_paths: string[];
  truncated_paths: string[];
  candidate_ids: string[];
}

export interface SecauditPriorRun {
  report_file: string;
  carried_suppressed: number;
  carried_refuted: number;
  revalidated_prior_confirmed: number;
  changed_source: number;
}

export interface SecauditVerifier {
  /** same_agent | different_agent | not_run */
  independence: string;
  audit_agent: string | null;
  verifier_agent: string | null;
}

export interface SecauditCoverageSummary {
  modules_total: number;
  covered: number;
  candidate: number;
  deferred: number;
  failed: number;
  partial: boolean;
}

export interface SecauditEngineRun {
  engine: string;
  findings_count: number;
  duration_ms: number;
  parse_error: string | null;
  timed_out: boolean;
}

export interface SecauditEngineMissing {
  engine: string;
  reason: string;
}

/** Full `AuditReport` JSON (`secaudit.report`). */
export interface SecauditReport {
  repo: string;
  started_at: string;
  profile: { mode: string; intake: unknown | null };
  engines_run: SecauditEngineRun[];
  engines_missing: SecauditEngineMissing[];
  findings: SecauditFinding[];
  // ── schema v2 (all optional; absent on v1 reports) ──
  schema_version?: number;
  /** complete | incomplete */
  run_status?: string;
  incomplete_reason?: SecauditIncompleteReason | null;
  coverage?: SecauditModuleCoverage[];
  prior_run?: SecauditPriorRun | null;
  verifier?: SecauditVerifier;
  summary: {
    total_findings: number;
    by_severity: SecauditSeverityCounts;
    /** Model self-reported; excluded from `by_severity` and the gate. */
    needs_human_by_severity?: SecauditSeverityCounts;
    gate_includes_needs_human?: boolean;
    coverage?: SecauditCoverageSummary;
    precheck_refuted?: number;
    carried_from_prior?: number;
    engines_run_count: number;
    engines_missing_count: number;
    /** AI deep-audit + PoC counters (§3.2 steps 3-5) — additive fields, may
     *  be absent on a report written before those waves shipped. */
    ai_audit_candidates?: number;
    ai_audit_refuted?: number;
    ai_audit_needs_human?: number;
    poc_ran?: number;
  };
}

/** One recorded file effect from a task's rounds (`tasks.changes`).
 *  `path` carries the touched file — except for `op: 'shell'`, where it is the
 *  command itself (we never guess which files a shell line touched). */
export interface TaskChange {
  path: string;
  op: 'write' | 'edit' | 'delete' | 'shell';
  tool_name: string;
  timestamp: string;
  success: boolean;
  /** Masked excerpt produced by the audit layer; never re-read from disk. */
  snippet: string | null;
  source: 'native' | 'mcp_audit';
  round: number | null;
}

/** `tasks.changes` — the evidence behind the needs_human 「變更」tab. */
export interface TaskChanges {
  changes: TaskChange[];
  distinct_paths: number;
  truncated: boolean;
}

/** How a file in `attachments/` came to be there (I-2b provenance).
 *  · `declared` — the AI staff member handed it over explicitly
 *  · `swept`    — it produced the file but forgot to declare it; we recovered it
 *  · `produced` — a round wrote it, but no archived copy exists to download
 *  · `uploaded` — a human sent it in
 *  · `unknown`  — backfilled and the evidence could not place it（來源不明） */
export type ArtifactOrigin = 'declared' | 'swept' | 'produced' | 'uploaded' | 'unknown';

/** One deliverable of a task (`tasks.artifacts`). `attribution: 'inferred'`
 *  means only the time window ties it to this task — never presented as fact. */
export interface TaskArtifact {
  name: string;
  /** `/api/files/download?name=` key. `null` ⇒ written but never archived. */
  archived_name: string | null;
  agent_id: string;
  origin: ArtifactOrigin;
  attribution: 'exact' | 'inferred';
  produced_at: string;
  size: number | null;
  round: number | null;
  channel: string | null;
  source_path: string | null;
}

/** `tasks.artifacts` — what the task actually produced, for the 「產物」tab. */
export interface TaskArtifacts {
  artifacts: TaskArtifact[];
  truncated: boolean;
  /** How many rows are placed by the time window rather than by an id. */
  inferred_count: number;
}

/** Task-scoped team stages. Unknown usage stays null, never zero. */
export interface TaskRoleTurn {
  timestamp: string;
  round: number;
  role: 'planner' | 'executor' | 'verifier' | 'utility';
  runtime: string;
  provider: string;
  request_model: string | null;
  response_model: string | null;
  runtime_used: string | null;
  failover: boolean;
  outcome: 'completed' | 'empty' | 'failed' | 'skipped';
  observation_fidelity: string;
  usage_input_tokens: number | null;
  usage_output_tokens: number | null;
  usage_cache_read_tokens: number | null;
}

export interface TaskRoleTurns { turns: TaskRoleTurn[] }

export interface TaskAudienceRestriction {
  state: 'open' | 'limited' | 'unreadable';
  keys: string[];
  sources: Array<{ round: string; from_role: string; packet_id: string; keys: string[] }>;
}

/** `tasks.timeline` — one goal task's whole loop story. */
export interface GoalTimeline {
  task: TaskInfo;
  iterations: TaskIteration[];
  activity: ActivityEvent[];
  pending_kickoff: {
    id: string;
    summary: string;
    created_at: string;
    ttl_seconds: number;
  } | null;
  /** WP-G2 per-criterion ledger; null/absent renders the plain criteria text. */
  criteria_ledger?: CriteriaLedger | null;
  /** Whether team packets (written by AI role members) limit who may see
   *  this task, and which packet did it. */
  audience_restriction?: TaskAudienceRestriction;
  /** Execution transcripts recorded for this task's rounds (durable
   *  dispatch_runs linkage). */
  runs: Array<{
    id: string;
    round: number | null;
    status: string;
    started_at: string;
    ended_at: string;
    step_count: number;
  }>;
}

/** One AVO §2.4 stagnation signal — `kind` selects which of the optional
 *  numeric fields are populated (see `gvu::stagnation::StagnationSignal`). */
export interface EvolutionStagnationSignal {
  kind: 'consecutive_non_applied' | 'zero_apply_window' | 'repeated_rejection_reason';
  count?: number;
  threshold?: number;
  days?: number;
  trigger_count?: number;
  occurrences?: number;
  reason_prefix?: string;
}

export interface EvolutionStagnationSnapshot {
  agent_id: string;
  is_stagnant: boolean;
  signals: EvolutionStagnationSignal[];
  /** zh-TW human summary from the backend — kept for debugging/logs only;
   *  the UI renders `signals` through i18n instead so all three locales agree. */
  summary: string | null;
  checked_at: string;
}

export interface EvolutionTelemetrySummary {
  agent_id: string;
  days: number;
  total: number;
  /** stage ("verify" | "apply") -> layer/gate name -> rejection count. */
  by_stage_layer: Record<string, Record<string, number>>;
}

/** §C.9 outward status vocabulary for an experience rule (經驗法則). */
export type RuleStatusKey = 'observing' | 'trial' | 'active' | 'dormant' | 'retired';

/**
 * W3-2 — the gateway's zero-LLM plain-language rewrite of a rule.
 *
 * `sentence` is ready-to-show zh-TW; the `*_key` fields are stable machine
 * keys so the UI localizes rather than echoing the server's zh-TW label.
 * `fallback === true` means the templates could not produce a sentence and
 * `sentence` is the raw stored text — render it as such, never as a rewrite.
 */
export interface HumanizedRule {
  sentence: string;
  condition: string;
  action: string;
  purpose: string;
  purpose_key: PlaybookEntry['category'];
  status: string;
  status_key: RuleStatusKey;
  why: string;
  fallback: boolean;
  evidence: {
    eval_cases: number;
    failure_notes: number;
    applications: number;
    helpful: number;
    harmful: number;
    success_streak: number;
  };
}

export interface PlaybookEntry {
  id: string;
  content: string;
  category: 'repair' | 'optimize' | 'innovate' | 'regulatory' | 'explore';
  state: 'probation' | 'active' | 'stale' | 'retired';
  signals_match: string[];
  eval_cases: string[];
  success_streak: number;
  revision: number;
  helpful: number;
  harmful: number;
  net_score: number;
  origin: string;
  created_at: string;
  /** Optional so an older gateway (pre-W3-2) still type-checks. */
  humanized?: HumanizedRule;
}

export interface BrowserAuditEntry {
  id: string;
  timestamp: string;
  agent_id: string;
  action: string;
  url?: string;
  screenshot?: string;
  screenshot_path?: string;
  tier?: string;
  domain?: string;
  risk_level: 'low' | 'medium' | 'high';
  details: Record<string, unknown>;
}

export interface BrowserbaseSession {
  session_id: string;
  agent_id: string;
  status: 'active' | 'closed' | 'error' | 'running' | 'completed';
  created_at: string;
  url?: string;
  replay_url?: string;
}

export interface BrowserbaseCostSummary {
  total_sessions: number;
  active_sessions: number;
  estimated_cost_cents: number;
  total_cost_usd?: number;
  total_duration_seconds?: number;
  hours: number;
}

export interface ToolApproval {
  tool_name: string;
  agent_id: string;
  approved_at: string;
  expires_at?: string;
  session_scoped: boolean;
  duration_minutes?: number;
}

export interface BillingUsageMeter {
  used: number;
  limit: number;
}

export interface BillingUsage {
  plan: string;
  tier: string;
  conversations: BillingUsageMeter;
  agents: BillingUsageMeter;
  channels: BillingUsageMeter;
  inference_hours: BillingUsageMeter;
  reset_at: string;
}

export interface BillingInvoice {
  id: string;
  date: string;
  amount_cents: number;
  status: 'paid' | 'pending' | 'failed';
  description: string;
  pdf_url?: string;
}

/**
 * License snapshot returned by `license.status` RPC.
 *
 * Shape mirrors `crate::license_runtime::LicenseSnapshot` exactly — adjust
 * here and in the Rust struct in lockstep when extending. The snapshot
 * deliberately omits the raw Ed25519 signature; the dashboard never needs
 * it and serializing it would only invite copy-paste leaks.
 */
export interface LicenseSnapshot {
  /**
   * Active tier — `open_source` when no license is installed.
   *
   * Wire value comes from `LicenseTier`'s `#[serde(rename_all =
   * "snake_case")]` derive (`crates/duduclaw-license/src/tier.rs`), NOT its
   * unrelated `as_toml_key()` helper (which does produce `"opensource"`, no
   * underscore, but only for `features.toml` section lookups) — the two were
   * previously confused here and in `TIER_LABELS` (`license-labels.ts`),
   * silently falling back to the raw wire string instead of the friendly
   * label wherever the default tier renders.
   */
  tier:
    | 'open_source'
    | 'hobby'
    | 'solo'
    | 'studio'
    | 'business'
    | 'partner'
    | 'personal_pro_self_host'
    | 'self_host_pro'
    | 'oem';
  /** Always one of two stable strings — useful for UI conditionals. */
  mode: 'opensource' | 'commercial';
  /** False when no license.json exists; true otherwise. */
  installed: boolean;
  customer_id?: string | null;
  subscription_id?: string | null;
  /** RFC3339 timestamp. */
  expires_at?: string | null;
  /** Negative when already expired. */
  days_until_expiry?: number | null;
  /** RFC3339 timestamp of last successful phone-home. */
  last_phone_home?: string | null;
  days_since_phone_home?: number | null;
  /** `true` when the license fingerprint matches the current machine. */
  fingerprint_match?: boolean | null;
  /** Informational identity evidence, independent of validation failures. */
  fingerprint_strength?: 'hardware' | 'instance' | 'weak' | null;
  /** Admin-only validation failure reason; absent for a healthy or unlicensed host. */
  validation_warning?: string | null;
  rebind_state?: LicenseRebindState | null;
  binding_migration?: 'migrated' | 'pending_auto' | 'needs_approval' | null;
  /**
   * Admin-only class of the installed binding. Never the fingerprint itself.
   * Non-admins receive null from `license.status`.
   */
  binding_format?: 'macos_uuid_v2' | 'legacy_hash' | 'unbound' | 'other' | null;
  /** Admin-only. True when the last phone-home is past the plan interval. */
  phone_home_overdue?: boolean | null;
  /**
   * Admin-only days of offline grace left. Null when the plan has no grace
   * period. May be zero or negative once the window has passed.
   */
  grace_days_remaining?: number | null;
  /**
   * NFR (Not-For-Resale) internal-test license. Renders a badge that
   * must remain visible as the anti-resale watermark.
   */
  nfr?: boolean;
  /** Signed per-license AI employee quota; `null` = the tier default applies. */
  max_agents?: number | null;
  /**
   * AI employee cap actually enforced on this gateway. `null` when uncapped
   * (then `seat_unlimited` is `true`); absent on older gateways.
   */
  seat_limit?: number | null;
  /** `true` only when the gateway enforces no AI employee cap. */
  seat_unlimited?: boolean;
  /** Employees holding a seat (archived included); `null` when uncountable. */
  seats_used?: number | null;
  /** Active, unique Personal avatars excluded from seats_used. */
  avatars_exempt?: number | null;
}

/** Display-only hints from the issuer; never a grant of license permissions. */
export type LicenseRebindState =
  | 'pending' | 'pending_manufacturer' | 'rejected' | 'expired' | 'rate_limited'
  | 'nfr_reissue_required' | 'closed' | 'unavailable' | 'unresolved';

/** Result of `license.sync`: the refreshed snapshot plus what happened. */
export interface LicenseSyncResult extends LicenseSnapshot {
  sync: {
    outcome:
      | 'updated'
      | 'unchanged'
      | 'revoked'
      | 'pending_rebind'
      | 'binding_invalid'
      | 'rebind_requested'
      | 'no_license'
      | 'unreadable_license_file'
      | 'offline'
      | 'failed'
      | 'busy';
    /** zh-TW sentence from the gateway (fallback when no translation). */
    message: string;
    reason?: string;
    retry_after_secs?: number;
    state?: LicenseRebindState;
  };
  /** The plan now resolves a different edition than the one the service booted with. */
  restart_recommended: boolean;
}

// ── User management types ────────────────────────────────────

export interface InvitationContent {
  opening: string;
  steps: string;
  examples: [string, string, string];
  course_url: string;
}
export interface InvitationPreview {
  subject: string;
  text: string;
  html: string;
  examples: string[];
}
export type OnboardingStep = 'channel' | 'google' | 'example' | 'capabilities';
export type OnboardingStepStatus = 'pending' | 'done' | 'skipped';
export type SigninStepStatus = 'done' | 'recommended' | 'required' | 'unknown' | 'waiting_admin' | 'preparing' | 'blocked_domain' | 'pending' | 'admin_binds' | 'not_applicable' | 'needs_reverify' | 'invalid';
export type SigninSteps = Record<'mfa' | 'avatar' | 'google' | 'google_chat' | 'odoo', { status: SigninStepStatus; reason?: string }>;
export interface OnboardingProgress {
  enabled: boolean;
  dismissed: boolean;
  password_done: boolean;
  steps: Record<OnboardingStep, OnboardingStepStatus>;
  signin_steps?: SigninSteps;
  steps_remaining?: number;
  examples: string[];
}
export interface NewMemberInput {
  display_name: string;
  email: string;
  role: 'employee' | 'manager' | 'admin';
  department?: string;
  primary_agent_id?: string | null;
  avatar_agent_id?: string | null;
  bindings: Array<{ agent_name: string; access_level: 'operator' | 'viewer' }>;
  invite: boolean;
}
export interface CreateMemberResult {
  index: number;
  user?: UserInfo;
  invite?: UserInviteResult;
  error?: string;
}

export interface AvatarConflict { agent_id: string; user_ids: string[] }

export interface SigninAvatar {
  state: 'pending' | 'creating' | 'retrying' | 'waiting_admin' | 'done';
  reason: 'done' | 'name_taken' | 'policy_changed' | 'failed' | 'protected_mode' | 'template_changed' | 'template_invalid' | 'seats_full' | 'not_eligible' | 'unknown' | null;
  retry_allowed: boolean;
}

export interface MainAccessUser {
  user_id: string;
  display_name: string;
  email: string;
  role: UserInfo['role'];
  status: UserInfo['status'];
  granted_by_name: string | null;
  granted_at: string | null;
}

export interface MainAccess {
  hash: string;
  users: MainAccessUser[];
  risk_notice: string;
  effective: boolean;
  ineffective_reason?: string;
}

export interface MainAccessSetParams {
  expected_hash: string;
  user_ids: string[];
  acknowledged?: boolean;
}

export interface UserInfo {
  google_signin_linked?: boolean;
  google_signin_linked_at?: string | null;
  google_signin_last_signin_at?: string | null;
  has_password?: boolean;
  signin_avatar?: SigninAvatar | null;
  avatar_agent_id?: string | null;
  primary_agent_id?: string | null;
  id: string;
  email: string;
  display_name: string;
  role: 'admin' | 'manager' | 'employee';
  status: 'active' | 'suspended' | 'offboarded';
  /** Department this user belongs to (drives install-approval routing). */
  department?: string | null;
  /** Direct manager's user id (`users.list`); null/absent = none. */
  manager_user_id?: string | null;
  created_at: string;
  updated_at: string;
  last_login?: string;
}

export interface MemberNotification {
  id: string;
  kind: 'webchat_session';
  written_at: string;
  delivered_at: string;
  read_at: string | null;
}

export interface MemberNotificationReceipt {
  id: string;
  written_at: string;
  delivered_at: string | null;
  canceled_at: string | null;
  duplicate: boolean;
}

/** How the caller's own login email can be changed (`users.me`). */
export interface EmailSetup {
  /** The bootstrap owner is still on the placeholder `admin@local`. */
  placeholder: boolean;
  /** `users.change_email` and `users.change_password` need `current_password`. */
  password_required: boolean;
}

export interface UserAgentBinding {
  user_id: string;
  agent_name: string;
  access_level: 'owner' | 'operator' | 'viewer';
  bound_at: string;
}

export interface PrimaryAgentRepair { user_id: string; display_name: string; agent_id: string }
export interface PrimaryAgentRepairPreview {
  members: PrimaryAgentRepair[];
  preview_digest: string;
  excluded_personal_count: number;
  changed: boolean;
}

export interface UserDetail extends UserInfo {
  /** Server-computed eligibility; the invite RPC rechecks before issuing. */
  invite_eligible?: boolean;
  bindings: UserAgentBinding[];
  assignable_primary_agents?: string[];
  primary_personal_excluded?: boolean;
}

/** One AI employee a manager may call through a report (`users.my_team`). */
export interface TeamAgent {
  /** Server-computed advisory flag; disclosure is authorised again per read. */
  history_readable?: boolean;
  name: string;
  display_name: string;
  /** The text that calls exactly this employee in a conversation (`@名字`). */
  call_text: string;
  icon?: string;
  has_avatar?: boolean;
  status: string;
  /** Active (not paused / terminated): can take a conversation or new work. */
  operational: boolean;
  /** What the manager derives from the report's access: never above operator. */
  level: 'operator' | 'viewer';
  /** The caller may hand this employee a task. */
  assignable: boolean;
  /** Open tasks assigned to this employee; null when the count is unavailable. */
  active_tasks: number | null;
}

/** One person below the caller in the reporting tree (`users.my_team`). */
export interface TeamMember {
  id: string;
  display_name: string;
  role: UserInfo['role'];
  status: UserInfo['status'];
  department?: string | null;
  manager_user_id?: string | null;
  /** 1 = direct report. */
  depth: number;
  agents: TeamAgent[];
}

/** Metadata-only receipts for the authenticated account's own WebChat. */
export interface MyHistoryView {
  viewer_display_name: string | null;
  agent_display_name: string | null;
  timestamp: string;
  type: 'webchat';
}

export interface MyTeam {
  /** null = the activation window could not be read safely. */
  history_enabled?: boolean | null;
  manager: { id: string; display_name: string } | null;
  max_depth: number;
  members: TeamMember[];
}

export type TeamHistoryClass = 'own' | 'report_webchat' | 'external';
export type TeamHistoryPart = { t: 'text'; v: string } | { t: 'mask'; cat: string; n: number }
  | { t: 'attachment'; kind: string; name?: string };
export interface TeamHistorySession {
  session_id: string;
  class: TeamHistoryClass;
  channel: string | null;
  report: { user_id: string; display_name: string } | null;
  title: string;
  title_masked: boolean;
  last_active: string;
  turns: number;
  /** RM-173: archived (「已收起」) conversations stay listed, flagged. */
  archived?: boolean;
}
export interface TeamHistoryList {
  sessions: TeamHistorySession[];
  next_before?: string | null;
  ner: boolean;
  since: string;
}
export interface TeamHistoryTranscript {
  session_id: string;
  agent_id: string;
  class: TeamHistoryClass;
  read_only: true;
  ner: boolean;
  since: string;
  messages: Array<{ role: string; sender_label: string; parts: TeamHistoryPart[]; timestamp: string; notice_kind?: string | null }>;
  masked_counts: Record<string, number>;
  archived?: boolean;
}
export interface TeamHistorySettings {
  manager_team_history: boolean;
  since: string | null;
  /** RM-173 (absent on older gateways). Same value as `since`. */
  team_history_since?: string | null;
  team_history_since_floor?: string;
  /** Days without activity before archiving; 0 = never. */
  archive_after_days?: number;
  /** Days after archiving before deletion; 0 = never. */
  purge_after_days?: number;
}
/** RM-173: partial `users.org_settings.update`. Moving `team_history_since`
 *  earlier needs the admin's own `password` (+ `code` when MFA is on). */
export interface OrgSettingsUpdate {
  manager_team_history?: boolean;
  archive_after_days?: number;
  purge_after_days?: number;
  team_history_since?: string;
  password?: string;
  code?: string;
}

export interface AuditEntry {
  id: number;
  user_id?: string;
  action: string;
  target?: string;
  detail?: string;
  ip?: string;
  timestamp: string;
}

export interface OdooStatus {
  connected: boolean;
  edition?: string;
  version?: string;
  uid?: number;
  error?: string;
  schema?: OdooSchemaScanStatus;
  results?: { employee: string; status: 'ok' | 'failed'; message?: string; schema?: OdooSchemaScanStatus }[];
}

export interface OdooSchemaScanStatus {
  snapshot: { scanned_at: string; server_version: string; model_count: number; field_count: number; truncated: boolean } | null;
  last_error: string | null;
  diff?: OdooSchemaDiff | null;
}

export interface OdooSchemaDiff {
  added_models: string[];
  removed_models: string[];
  added_fields: unknown[];
  removed_fields: unknown[];
  version_changed: boolean;
  partial_comparison?: boolean;
}

export interface OdooSchemaScanResult {
  success: boolean;
  message?: string | null;
  diff?: OdooSchemaDiff | null;
  schema?: OdooSchemaScanStatus | null;
  results?: OdooSchemaEmployeeScanResult[];
}

export interface OdooSchemaEmployeeScanResult {
  employee: string;
  status: 'ok' | 'failed';
  message?: string;
  schema?: OdooSchemaScanStatus;
}

/** One model row from `odoo.discover_schema` (metadata only). */
export interface OdooSchemaModel {
  model: string;
  name: string;
  custom: boolean;
  field_count: number;
}

/** Result of an `odoo.discover_schema` scan. */
// ── Odoo website Live Chat bridge (`odoo.livechat.*`, Admin only) ──────

export type OdooLivechatVisitorKind = 'any' | 'logged_in' | 'anonymous';

/** One audience rule: every non-empty criterion must hold; first match wins. */
export interface OdooLivechatRule {
  name: string;
  agent: string;
  enabled: boolean;
  livechat_channel_ids: number[];
  chatbot_script_ids: number[];
  country_codes: string[];
  langs: string[];
  visitor: OdooLivechatVisitorKind;
  partner_tags: string[];
  keywords: string[];
}

/** `config.toml [odoo_livechat]` (the bot key is write-only, never returned). */
export interface OdooLivechatConfig {
  enabled: boolean;
  bot_username: string;
  livechat_channel_ids: number[];
  poll_interval_seconds: number;
  default_agent: string;
  greeting: string;
  handoff_user_ids: number[];
  handoff_keywords: string[];
  handoff_message: string;
  audience_rules: OdooLivechatRule[];
}

export interface OdooLivechatBridgeStatus {
  /** `off` | `connecting` | `online` | `error` */
  state: string;
  message: string;
  bot_name: string;
  bot_partner_id: number | null;
  /** `bus` (Odoo 17/18) or `mail` (Odoo 19+). */
  presence_api: string | null;
  last_poll_at: string | null;
  last_error_at: string | null;
}

export interface OdooLivechatSession {
  id: number;
  agent: string;
  rule: string | null;
  human: boolean;
  /** `operator_spoke` | `visitor_requested` | `operator_member` */
  human_reason: string | null;
  visitor_name: string;
  country: string | null;
  lang: string | null;
  logged_in: boolean;
  replies: number;
  first_seen: string;
  last_activity: string;
}

export interface OdooLivechatStatusResult {
  status: OdooLivechatBridgeStatus;
  sessions: OdooLivechatSession[];
}

export interface OdooLivechatGetResult extends OdooLivechatStatusResult {
  config: OdooLivechatConfig;
  bot_api_key_set: boolean;
  odoo_configured: boolean;
}

export interface OdooLivechatTestResult {
  bot: { uid: number; partner_id: number; name: string; im_status: string };
  odoo_generation: '17/18' | '19+';
  channels: Array<{ id: number; name: string; operator_ids: number[]; bot_is_operator: boolean }>;
  chatbot_scripts: Array<{ id: number; name: string }>;
  users: Array<{ id: number; name: string; login: string }>;
  /** Codes: `shares_main_user` | `not_operator` | `odoo19_admin_presence`. */
  warnings: string[];
}

export interface OdooDiscoverSchemaResult {
  success: boolean;
  message?: string;
  models?: OdooSchemaModel[];
  total_models?: number;
  truncated?: boolean;
  wiki_written?: boolean;
  wiki_note?: string;
}

export interface OdooModelAccess {
  read: boolean | null;
  create: boolean | null;
  write: boolean | null;
  unlink: boolean | null;
  checked_at: string;
}
export interface OdooPermissionOptions {
  models: { model: string; name: string; access?: OdooModelAccess | null }[];
  blocked_models: string[];
  read_only_models: string[];
  scan_available: boolean;
}

export interface OdooConfig {
  /** Admin opt-in, default false; changed via odoo.member_credentials.set_enabled. */
  member_credentials?: boolean;
  blocked_models?: string[];
  read_only_models?: string[];
  url: string;
  db: string;
  protocol: string;
  auth_method: string;
  username: string;
  poll_enabled: boolean;
  poll_interval_seconds: number;
  poll_models: string[];
  webhook_enabled: boolean;
  /** Admin-only: allow an Odoo server on an internal network address. */
  allow_private_network?: boolean;
  /**
   * Whether each write-only credential is on file. The values stay server-side;
   * these flags are what let the form say "已儲存（留空表示不變更）" instead of
   * showing the same dots whether or not anything was ever saved.
   */
  has_api_key?: boolean;
  has_password?: boolean;
  has_webhook_secret?: boolean;
  unblock_models?: string[];
  features_crm: boolean;
  features_sale: boolean;
  features_inventory: boolean;
  features_accounting: boolean;
  features_project: boolean;
  features_hr: boolean;
}

export interface OdooConfigUpdate {
  url: string;
  db: string;
  protocol: string;
  auth_method: string;
  username: string;
  api_key?: string;
  password?: string;
  poll_enabled: boolean;
  poll_interval_seconds: number;
  poll_models: string[];
  webhook_enabled: boolean;
  webhook_secret?: string;
  unblock_models?: string[];
  allow_private_network?: boolean;
  features_crm: boolean;
  features_sale: boolean;
  features_inventory: boolean;
  features_accounting: boolean;
  features_project: boolean;
  features_hr: boolean;
}

/** Optional inline params for `odoo.test` — when provided, the backend
 *  tests with these values instead of the saved config.toml.
 *  Omit credentials to fall back to the stored API key / password. */
export interface OdooTestParams {
  url: string;
  db: string;
  protocol: string;
  auth_method: string;
  username: string;
  api_key?: string;
  password?: string;
  allow_private_network?: boolean;
}

// ── Read-only SQL data sources (`db_sources.*`, WP-D §13.7) ──
/** Which SQL dialect a data source speaks. */
export type DbDriver = 'postgres' | 'mysql' | 'sqlite';

/** Where a data source's connection string lives. Never the value itself —
 *  same shape as the credential inventory's status, reusing its source kinds. */
export interface DbSourceUrlStatus {
  configured: boolean;
  source: CredentialSourceKind;
  /** Non-secret description, e.g. "encrypted(keyfile)" or "vault:crm-dsn". */
  source_label: string;
  /** False for external references — those rotate in their own backend. */
  writable: boolean;
  /** A plaintext twin sits next to an encrypted twin. */
  residue: boolean;
}

/** One configured source, as `db_sources.list` returns it. */
export interface DbSourceSummary {
  name: string;
  label: string;
  driver: DbDriver;
  /** Tables agents may read. `["*"]` means every table in the default schema. */
  allowed_tables: string[];
  max_rows: number;
  timeout_ms: number;
  url_status: DbSourceUrlStatus;
}

/** A `[db_sources.<name>]` block that failed to load, with the reason. */
export interface DbSourceLoadError {
  name: string;
  message: string;
}

export interface DbSourceListResult {
  sources: DbSourceSummary[];
  /** Blocks present in config.toml that did not validate. */
  errors: DbSourceLoadError[];
}

export interface DbSourceColumn {
  name: string;
  type: string;
}

export interface DbSourceTable {
  name: string;
  columns: DbSourceColumn[];
}

/** Write payload for `db_sources.upsert`. Provide exactly one of `url` /
 *  `url_secret_ref`, or neither to keep the stored credential. A literal
 *  PostgreSQL / MySQL DSN is encrypted server-side; a plaintext `url` is
 *  stored as-is only for SQLite, where it is a file path. */
export interface DbSourceUpsert {
  name: string;
  driver: DbDriver;
  url?: string;
  url_secret_ref?: string;
  allowed_tables?: string[];
  max_rows?: number;
  timeout_ms?: number;
  label?: string;
  /** Persist without a successful connection test. */
  skip_test?: boolean;
}

/** Inline params for `db_sources.test`. Pass `driver` (plus a credential) to
 *  test unsaved form values; pass only `name` to test what is stored. */
export interface DbSourceTestParams {
  name: string;
  driver?: DbDriver;
  url?: string;
  url_secret_ref?: string;
  allowed_tables?: string[];
  max_rows?: number;
  timeout_ms?: number;
  label?: string;
}

export interface DbSourceTestResult {
  success: boolean;
  message: string;
  tables: DbSourceTable[];
}

// ── Per-source AI-employee grants (`db_sources.grants.*`) ──
// A configured source is deny-by-default: an AI employee can only reach it
// once its id appears in that agent's own `capabilities.db_sources`. These
// two RPCs are the "who can use this source" side of that same relation,
// read/written from the source's point of view instead of the agent's —
// used by the redaction settings wizard/card so an operator never has to
// hand-edit an agent's config to grant one.

/** One configured source's current grant list, as `db_sources.grants.list`
 *  returns it. */
export interface DbSourceGrantSource {
  name: string;
  label: string;
  /** Agent ids currently allowed to use this source. */
  agents: string[];
}

/** One selectable AI employee in a grants picker. A narrower, dedicated
 *  shape rather than reusing `AgentInfo` — this comes back from an
 *  admin-only RPC whose only job is listing grant candidates. */
export interface DbSourceGrantAgent {
  id: string;
  display_name: string;
  role: string;
  status: string;
  archived: boolean;
}

export interface DbSourceGrantsListResult {
  sources: DbSourceGrantSource[];
  agents: DbSourceGrantAgent[];
  /** Agent id → db source ids that agent's own `capabilities.db_sources`
   *  still references but which no longer match any configured source
   *  (renamed or removed after the grant was made). Informational only —
   *  there is no fix-it action here; the fix path is that agent's own
   *  settings page. */
  stale: Record<string, string[]>;
  /** `[db_sources.<name>]` blocks that failed to load — same shape and
   *  meaning as `db_sources.list`'s `errors`, surfaced here too since this
   *  RPC reads the same config independently. A non-empty list here is not
   *  "no sources": `sources`/`agents` still carry whatever loaded fine. */
  errors: DbSourceLoadError[];
}

export interface DbSourceGrantsSetResult {
  ok: true;
  name: string;
  added: string[];
  removed: string[];
  unchanged: string[];
}

export interface McpServerDef {
  command: string;
  args: string[];
  env: Record<string, string>;
}

export interface McpLastStartResult {
  ok: boolean;
  tool_count?: number | null;
  reason_code?: string | null;
  time?: string;
}

export interface McpStartResult {
  ok: boolean;
  tool_count?: number | null;
  reason_code?: string | null;
  time?: string;
}

export type CompanyToolPolicyState =
  | 'enabled'
  | 'not_registered'
  | 'disabled'
  | 'not_assigned'
  | 'fingerprint'
  | 'registry_unreadable';

export interface McpServerEntry extends McpServerDef {
  name: string;
  source?: 'mcp_json' | 'agent_toml';
  read_only?: boolean;
  effective_runtimes?: string[];
  last_start?: McpLastStartResult | null;
  policy_state?: CompanyToolPolicyState;
  blocked?: boolean;
}

export interface McpAgentConfig {
  agent_id: string;
  /** The backend serializes servers as an array of named entries. */
  servers: McpServerEntry[];
}

export type CompanyToolAuthMode = 'member' | 'company' | 'none';
export interface CompanyToolSource {
  server: string;
  display_name: string | null;
  kind: 'stdio' | 'remote' | 'external';
  enabled: boolean;
  auth_mode: CompanyToolAuthMode;
  default_policy: 'ask_all' | 'legacy' | 'allow';
  origin: string;
  assigned_agents: string[];
  fingerprint_mismatch_agents: string[];
  cwd_needs_admin_review?: string[];
  current_fingerprints?: Record<string, string>;
  tools_seen_at: string | null;
  tool_count: number | null;
  member_connected_count?: number;
  platform_supported: boolean;
}
export interface CompanyToolCatalogItem {
  id: string;
  name: string;
  description: string;
  category: string;
  requires_oauth: boolean;
  required_env: string[];
  remote: boolean;
}
export interface CompanyToolsUnmanagedSummary {
  blocked_instances: number;
  affected_agents: number;
  distinct_servers: number;
  by_reason?: Partial<Record<Exclude<CompanyToolPolicyState, 'enabled'>, number>>;
}
export type CompanyToolEnvStatus = 'set' | 'not_set' | 'reference';
export interface CompanyToolScanFinding {
  severity: 'critical' | 'error' | 'warning' | 'info' | string;
  rule?: string;
  message: string;
}
export interface CompanyToolScanReport {
  passed: boolean;
  risk_level: 'low' | 'medium' | 'high' | 'critical' | string;
  findings: CompanyToolScanFinding[];
}
export interface UnmanagedMcpAgentEntry {
  agent_id: string;
  reason: Exclude<CompanyToolPolicyState, 'enabled'> | string;
  raw_entry_sha256: string;
  cwd_ok: boolean;
}
export interface UnmanagedMcpVariant {
  variant_id: string;
  command_display: string;
  args_preview: string[];
  env_status: Record<string, CompanyToolEnvStatus>;
  cwd_status: string;
  scan: CompanyToolScanReport;
  adoptable: boolean;
  block_reasons: string[];
  agents: UnmanagedMcpAgentEntry[];
}
export interface UnmanagedMcpGroup {
  server: string;
  kind: 'stdio' | 'remote' | 'external' | string;
  already_registered: boolean;
  has_divergence: boolean;
  variants: UnmanagedMcpVariant[];
}
export interface CompanyToolsScanUnmanagedResult {
  registry_state: CompanyToolsList['registry_state'];
  summary: CompanyToolsUnmanagedSummary;
  groups: UnmanagedMcpGroup[];
  unreadable_files: Array<{ agent_id: string; reason: string }>;
}
export interface CompanyToolsAdoptBatchTarget {
  agent_id: string;
  raw_entry_sha256: string;
}
export interface CompanyToolsAdoptBatchParams {
  server: string;
  display_name?: string;
  confirmed: true;
  mode: 'adopt_exact' | 'unify_from_agent';
  targets: CompanyToolsAdoptBatchTarget[];
  source_agent_id?: string | null;
  overwrite_divergent_confirmed?: boolean;
  enable_if_disabled?: boolean;
}
export interface CompanyToolsAdoptBatchFailure {
  agent_id: string;
  code: string;
  message: string;
}
export interface CompanyToolsAdoptBatchResult {
  success: boolean;
  server: string;
  succeeded: string[];
  failed: CompanyToolsAdoptBatchFailure[];
  probe_deferred?: boolean;
}
export interface CompanyToolsList {
  builtin: { name: 'google' | 'github' | 'odoo'; enabled: boolean }[];
  sources: CompanyToolSource[];
  catalog: CompanyToolCatalogItem[];
  registry_state: 'ok' | 'missing' | 'unreadable' | 'migration_failed';
  admin_error?: string | null;
  unmanaged_blocked_summary?: CompanyToolsUnmanagedSummary | null;
}
export interface CompanyToolEnableParams {
  server: string;
  kind?: CompanyToolSource['kind'];
  definition?: McpServerDef | { url: string; auth: McpRemoteAuth; bearer_token?: string; headers?: Record<string, string>; client_id?: string; client_secret?: string; server_stream?: boolean };
  display_name?: string;
  auth_mode?: CompanyToolAuthMode;
  acknowledge_shared_risk?: boolean;
  redirect_origin?: string;
  state?: string;
  url?: string;
}
export interface CompanyToolMutationResult {
  ok?: boolean;
  reason?: string;
  success?: boolean;
  probe?: { ok: boolean; reason?: string };
  status?: 'connected' | 'authorize';
  authorize_url?: string;
  state?: string;
}

export interface McpCatalogItem {
  id: string;
  name: string;
  description: string;
  category: string;
  /** Author is always populated by the backend; optional here for
   *  backward compatibility with any older JSON payloads. */
  author?: string;
  tags?: string[];
  featured?: boolean;
  requires_oauth: boolean;
  default_def: McpServerDef;
  required_env: string[];
  /** Set for a hosted remote server: connect it (URL + sign-in) instead of installing a package. */
  remote?: McpRemoteHint | null;
}

export interface McpRemoteHint {
  url_hint: string;
  auth: McpRemoteAuth;
  docs_url: string;
  /** Tool calls and their data pass through the provider's cloud. */
  third_party?: boolean;
}

export type McpRemoteAuth = 'oauth' | 'bearer' | 'none';

/** One MCP Registry search result (normalized server-side). */
export interface McpRegistryHit {
  name: string;
  title: string;
  description: string;
  version: string;
  package_kinds: string[];
  has_remotes: boolean;
  remote_kinds: string[];
  remote_needs_bearer: boolean;
  repository_url: string | null;
  website_url: string | null;
  required_env: { name: string; description: string; required: boolean; secret: boolean }[];
  installable: boolean;
  /** no_supported_transport | sse_remote_only | custom_headers (a required header DuDuClaw cannot send) | deprecated | deleted */
  reason: string | null;
  install_is_remote: boolean;
  /** Headers the remote declares (not Authorization); asked for when connecting. */
  remote_headers?: McpRegistryHeader[];
}

/** A request header a registry remote declares (2026-10-08). */
export interface McpRegistryHeader {
  name: string;
  description: string;
  required: boolean;
  secret: boolean;
}

export interface McpRegistrySearchResult {
  servers: McpRegistryHit[];
  next_cursor: string | null;
  cached: boolean;
}

/** A connected (or pending) remote MCP server; never carries a secret. */
export interface McpRemoteServerStatus {
  agent_id: string;
  server: string;
  auth: McpRemoteAuth;
  host: string;
  status: 'not_connected' | 'connected' | 'needs_reauth';
  access_expires_at: number | null;
  access_token_expired: boolean;
  has_refresh_token: boolean;
  installed: boolean;
  created_at: string;
  updated_at: string;
  /** Server-initiated GET stream opted in (2026-10-08). */
  server_stream?: boolean;
  /** Names of operator-supplied headers; values are never returned. */
  header_names?: string[];
}

/** One event name of a subscription: replay position held, gaps, server delivery status. */
export interface McpEventUpstream {
  name: string;
  upstream_id?: string | null;
  refresh_before?: string | null;
  last_error?: string | null;
  has_cursor?: boolean;
  /** The server (or a `gap` notice) said events were skipped. */
  truncated?: boolean;
  gap_at?: string | null;
  delivery_status?: {
    active: boolean;
    last_delivery_at?: string | null;
    last_error?: string | null;
    failed_since?: string | null;
    throttled?: boolean;
    retry_after_ms?: number | null;
  } | null;
  last_polled_at?: string | null;
  arguments?: Record<string, unknown>;
}

/** One event type from the server's `events/list`. */
export interface McpEventDescriptor {
  name: string;
  description: string;
  delivery: string[];
  input_schema: { properties?: Record<string, unknown> } | null;
  payload_schema: Record<string, unknown> | null;
}

/** An MCP Events subscription (2026-10-08). No secret is ever returned. */
export interface McpEventSubscription {
  id: string;
  agent_id: string;
  server: string;
  event_types: string[];
  mode: 'explore' | 'normal';
  /** How events arrive: the server calls our webhook, or the gateway polls. */
  delivery?: 'webhook' | 'poll';
  status: 'pending' | 'active' | 'failed' | 'terminated';
  callback_url: string | null;
  upstream: McpEventUpstream[];
  created_at: string;
  updated_at: string;
  rotated_at: string | null;
  last_delivery_at: string | null;
  deliveries: number;
}

/** One third-party MCP tool with the effect class DuDuClaw derives (2026-10-08). */
export interface McpToolEffect {
  name: string;
  description: string;
  annotations: { readOnlyHint?: boolean; destructiveHint?: boolean; idempotentHint?: boolean; openWorldHint?: boolean };
  effect: ToolEffect;
  verdict: 'allow' | 'ask' | 'block';
  explore_visible: boolean;
}

export interface McpServerToolEffects {
  server: string;
  seen_by: 'proxy' | 'bridge';
  observed_at: string;
  read_hint_trusted: boolean;
  tools: McpToolEffect[];
}

export type McpRemoteConnectResult =
  | { status: 'connected'; agent_id: string; server: string }
  | {
      status: 'authorize';
      authorize_url: string;
      /** `paste`: the dashboard address cannot receive the OAuth redirect; paste the address-bar URL into `remoteComplete`. */
      completion?: 'redirect' | 'paste';
      redirect_uri?: string;
      expires_in: number;
      agent_id: string;
      server: string;
    };

export interface McpScanFinding {
  category: string;
  severity: string;
  description: string;
  pattern?: string;
}

export interface McpScanResult {
  passed: boolean;
  risk_level: string;
  findings: McpScanFinding[];
}

export interface McpImportCandidate extends McpServerDef {
  name: string;
  description: string;
  scan: McpScanResult;
  passed: boolean;
}

export interface McpImportFetchResult {
  source_url: string;
  resolved_url: string;
  servers: McpImportCandidate[];
}

// ── Install approval requests (Skill / MCP two-stage signature chain) ──

export interface InstallRequestScanFinding {
  category: string;
  severity: string;
  description: string;
  pattern?: string;
}

export type InstallRequestStage =
  | 'awaiting_manager'
  | 'awaiting_admin'
  | 'approved'
  | 'denied'
  | 'expired';

export interface InstallRequestInfo {
  id: string;
  kind: 'skill' | 'mcp';
  title: string;
  description: string;
  requester_id: string;
  requester_email: string;
  requester_role: 'employee' | 'manager' | 'admin';
  requester_department?: string | null;
  risk_level: string;
  scan: InstallRequestScanFinding[];
  status: 'pending' | 'approved' | 'denied' | 'expired';
  stage: InstallRequestStage;
  manager_by: string | null;
  admin_by: string | null;
  decided_reason: string | null;
  executed: boolean;
  execute_error: string | null;
  created_at: string;
  ttl_seconds: number;
  /** Unix epoch (seconds) this request auto-expires at. `null` on an
   *  unparseable `created_at` — treat as "no countdown available". */
  expires_at?: number | null;
  // ── E8 reverse handoff, extended to install requests ─────────
  /** Originating/reachable channel for this request's sign-off
   *  conversation (e.g. `telegram`), when one could be resolved. `null`/
   *  absent when no card was ever recorded and no current-stage approver
   *  has a linked channel. */
  channel?: string | null;
  /** Server-resolved "open in `channel`" URL, or `null` when nothing could
   *  be constructed for this platform (never a raw chat/message id — see
   *  `channel_link.rs`). Render the button ONLY when this is a non-empty
   *  string. */
  channel_link?: string | null;
}

export interface InstallRequestFiled {
  request_id: string;
  status: 'pending';
  stage: InstallRequestStage;
  scan: InstallRequestScanFinding[];
}

export interface MarketplaceServer {
  id: string;
  name: string;
  description: string;
  category: string;
  author: string;
  tags: string[];
  featured: boolean;
  requires_oauth: boolean;
  required_env: string[];
  /** Agent ids that already have this server in their `.mcp.json` (backend-derived). */
  installed_by: string[];
}

export interface McpOAuthProvider {
  provider_id: string;
  /** Display name. Absent on older gateways — fall back to `provider_id`. */
  name?: string;
  auth_url: string;
  scopes: string[];
  configured: boolean;
  token_status: 'none' | 'authenticated' | 'expired';
  /** Legacy alias of `token_status` (older gateways sent only this one). */
  status?: 'none' | 'authenticated' | 'expired';
  expires_at: string | null;
  /**
   * The saved OAuth client id, in full. Client ids are public by design (they
   * travel in the authorization URL), and showing the real value is the whole
   * point: a field left on its placeholder is what makes a working integration
   * look like it lost its settings.
   */
  client_id?: string;
  /** Whether a client secret is on file. The value itself never leaves the gateway. */
  has_client_secret?: boolean;
  /** Tail-masked hint for the stored secret, e.g. `••••9f3c`. */
  client_secret_masked?: string;
  /** A refresh token is on file — an expired access token renews itself. */
  can_refresh?: boolean;
  /** Whether the stored access token is still within its lifetime. */
  access_token_valid?: boolean;
  /**
   * The exact redirect URI to register in the provider's console, derived
   * server-side from the live gateway port. Absent on older gateways — the UI
   * falls back to its built-in default, which is only correct on the default
   * port.
   */
  redirect_uri?: string;
}

/** Fields that can be updated on an agent via `agents.update`. All optional. */
/** RM-026 — one `agent_authority_changed` row, reduced to the permission keys. */
export interface PermissionHistoryEvent {
  timestamp: string;
  agent_id: string;
  /** User id of whoever saved the change. */
  actor: string;
  /** Display name of `actor` when the account still exists. */
  actor_name: string | null;
  changes: Array<{ key: string; before: unknown; after: unknown }>;
}

export interface PermissionHistoryPage {
  events: PermissionHistoryEvent[];
  next_cursor: string | null;
}

export interface AgentUpdateParams {
  // Identity
  display_name?: string;
  role?: string;
  status?: string;
  trigger?: string;
  icon?: string;
  reports_to?: string;
  /** WP7 — department (ASCII alphanumeric + `-`/`_`, 1..=64). Empty string
   *  clears it (the agent leaves its department). Admin-only server-side. */
  department?: string;
  // Model
  preferred?: string;
  fallback?: string;
  api_mode?: 'cli' | 'direct' | 'auto';
  // Budget
  monthly_limit_cents?: number;
  warn_threshold_percent?: number;
  hard_stop?: boolean;
  when_unavailable?: 'allow' | 'deny';
  // Heartbeat
  heartbeat_enabled?: boolean;
  heartbeat_interval?: number;
  heartbeat_cron?: string;
  // Permissions
  can_create_agents?: boolean;
  can_send_cross_agent?: boolean;
  can_modify_own_skills?: boolean;
  can_modify_own_soul?: boolean;
  can_schedule_tasks?: boolean;
  // Local model
  local_model?: string;
  // v1.68: local_backend / local_context_length / local_gpu_layers removed
  // (no runtime reader; deleted server-side).
  prefer_local?: boolean;
  use_router?: boolean;
  // Container
  timeout_ms?: number;
  sandbox_enabled?: boolean;
  network_access?: boolean;
  // Evolution
  gvu_enabled?: boolean;
  cognitive_memory?: boolean;
  max_active_skills?: number;
  max_silence_hours?: number;
  skill_token_budget?: number;
  skill_budget_unlimited?: boolean;

  // Proactive ([proactive] section, nested object) + timezone / max_turns.
  proactive?: Partial<ProactiveSettings> & {
    timezone?: string;
    max_turns?: number;
  };
  // Per-agent channels
  discord_bot_token?: string;
  telegram_bot_token?: string;
  slack_app_token?: string;
  slack_bot_token?: string;
  // Capabilities ([capabilities] section, nested object)
  capabilities?: AgentCapabilities;
  // v1.39 — OS-native filesystem watch ([os_watch] top-level table)
  os_watch?: OsWatchConfig;
  // Belief loop × goal contract gap 2 — self-study opt-in ([research] table)
  research?: {
    self_study?: boolean;
    /** Local wall-clock hour (0-23) past which the goal may fire. */
    self_study_hour?: number;
  };
  // RT — Runtime ([runtime] section, nested object)
  runtime?: AgentRuntime;
  // EVO — advanced evolution ([evolution.*] fields, nested object)
  evolution_advanced?: AgentEvolutionAdvanced;
  // ODO — per-agent [odoo] override (nested object). api_key/password write-only.
  odoo?: AgentOdooOverride;
  // G.8 — [model] extras
  account_pool?: string[];
  utility?: string;
  // G.8 — [heartbeat] extras
  heartbeat_max_concurrent_runs?: number;
  heartbeat_cron_timezone?: string;
  // G.8 — free-form scalar tables
  prompt?: Record<string, string | number | boolean>;
  /** `[prompt] reply_language`: `auto` | `zh-TW` | `zh-CN` | `en` | `ja-JP`;
   *  empty string clears the override (inherit the global default). */
  reply_language?: string;
  memory_language?: string;
}

// ── WP4: agent handoff (offboard with transfer) ─────────────────

export interface AgentHandoffParams {
  from_agent: string;
  to_agent: string;
  /** Move episodic + semantic memory + key facts. Default true. */
  memory?: boolean;
  /** Move the agent's private wiki pages. Default true. */
  wiki?: boolean;
  /** Reassign open tasks. Default true. */
  tasks?: boolean;
  /** Archive the source agent once the transfer completes. Default true. */
  auto_archive?: boolean;
}

/** Result of `agents.handoff`. `status` is COMPLETE only when every requested
 *  sub-move succeeded; otherwise PARTIAL with `errors[]` populated and
 *  `success: false`. Each sub-object is present only when its move was requested. */
export interface AgentHandoffResult {
  success: boolean;
  status: 'COMPLETE' | 'PARTIAL';
  from_agent: string;
  to_agent: string;
  memory?: { moved?: number; memories?: number; key_facts?: number; archived_rows?: number; error?: string };
  wiki?: { files_moved?: number; error?: string };
  tasks?: { reassigned?: number; error?: string };
  auto_archive?: { archived?: boolean; skipped?: string; error?: string };
  errors?: string[];
}

// ── ODO: per-agent [odoo] override ──────────────────────────────

/** The `odoo` object accepted by `agents.update`. All fields optional —
 *  the backend only writes fields that are present (partial update).
 *  `api_key` / `password` are WRITE-ONLY: never returned, only sent when
 *  the operator types a new value (sending the masked placeholder is a no-op). */
export interface AgentOdooOverride {
  profile?: string;
  allowed_models?: string[];
  /** Bare verb (read/write/create/unlink/execute) or `verb:model` (e.g. write:crm.lead). */
  allowed_actions?: string[];
  company_ids?: number[];
  url?: string;
  db?: string;
  username?: string;
  /** Write-only — encrypted server-side. */
  api_key?: string;
  /** Write-only — encrypted server-side. */
  password?: string;
}

// ── RT: per-agent [runtime] ─────────────────────────────────────

export type RuntimeProvider =
  | 'claude' | 'codex' | 'grok' | 'openai_compat'
  // v1.68 W1 — generic command-line runtimes from `runtime_catalog.rs`.
  | 'qwen' | 'kimi' | 'copilot' | 'kiro' | 'cursor' | 'vibe' | 'opencode';

/** The `runtime` object accepted by `agents.update`. All fields optional —
 *  the backend only writes fields that are present. An empty `fallback`
 *  string clears the fallback. */
export interface NativeResumeStatus {
  enabled: boolean;
  supported: boolean;
  unsupported_reason?: string;
  last_7d?: { turns: number; resumed: number; top_reasons: { reason: string; count: number }[] };
}

export interface AgentRuntime {
  /** Admin-only opt-in for sandboxed Codex/Grok employees. Default false. */
  native_resume?: boolean;
  provider?: RuntimeProvider;
  /** Per-run CLI / per-request OpenAI-compatible API limit for all runtimes including Claude, from 30 seconds to the global ceiling. Null clears it. */
  timeout_secs?: number | null;
  idle_timeout_secs?: number | null;
  max_turns?: number | null;
  /** A provider name, or '' to clear. Must be a valid provider when non-empty. */
  fallback?: string;
  fallbacks?: string[];
  /** v1.68 W1 — `[runtime] minimal_context` (精簡啟動內容). Default true. */
  minimal_context?: boolean;
  /** v1.84 (RM-205) — service for background work when the engine has no
   *  utility support. '' clears it. Admin-only. */
  utility_provider?: string;
}

/** v1.84 (RM-205) — where an employee's background work actually runs. */
export interface AgentUtilityRoute {
  provider: string | null;
  source: 'employee_engine' | 'employee_setting' | 'global_setting' | 'unavailable';
}

// ── BEGIN v1.68 W1: AI-employee edit page (agents.update / agents.inspect) ──
// Contract: commercial/docs/TODO-dashboard-switches-v1.68-2026-10.md
// (`agents.update` only writes the fields it receives; `agents.inspect`
// returns every section). Every field below is optional so an older gateway
// that does not return it simply leaves the control empty.

export interface BrainCatalog {
  runtimes: Array<{ id: string; effort_levels: AgentEffort[] }>;
  max_fallback_hops: number;
}

/** `[model] effort`. '' = not set (the runtime's own default). */
export type AgentEffort = '' | 'low' | 'medium' | 'high' | 'xhigh' | 'max';

/** The four team roles as `[team.roles.<role>]` keys. `utility` is the
 *  合成 role (`duduclaw_core::types::Role::Utility`). */
export type AgentTeamRoleKey = 'planner' | 'executor' | 'verifier' | 'utility';

export interface AgentTeamRoleSpec {
  runtime?: string;
  model?: string;
  effort?: string;
}

export interface AgentTeamSection {
  enabled?: boolean;
  roles?: Partial<Record<AgentTeamRoleKey, AgentTeamRoleSpec>>;
}

export interface AgentGuardrailsSection {
  enabled?: boolean;
  block_secrets?: boolean;
  block_injection_echo?: boolean;
  redact_pii?: boolean;
  deny_phrases?: string[];
}

export interface AgentMemorySection {
  language?: string;
  decision_continuity?: boolean;
  decision_ttl_days?: number;
}

/** Typed value kinds the advanced key/value editor can send. */
export type AgentKvType = 'string' | 'integer' | 'float' | 'boolean' | 'string_array';

/** One typed write from the advanced key/value editor. The server parses
 *  the whole result as `AgentConfig` before writing and rejects the save
 *  (with the parse error as the message) when it does not fit. */
export interface AgentKvEntry {
  section: string;
  key: string;
  value: string | number | boolean | string[];
  type: AgentKvType;
}

/** v1.68 `agents.update` additions (all optional, partial writes). */
export interface AgentUpdateParamsV168 {
  budget?: { daily_cap_cents?: number };
  model?: { stream_reply?: boolean; effort?: AgentEffort; effort_by_runtime?: Record<string, AgentEffort> };
  fork?: { enabled?: boolean };
  team?: AgentTeamSection;
  guardrails?: AgentGuardrailsSection;
  memory?: AgentMemorySection;
  night_engine?: { enabled?: boolean };
  /** Per-employee task suggestions in chat. */
  goal_intent?: { enabled?: boolean };
  /** v1.76 — `[channels] public_trigger` (admin-only). */
  channels?: { public_trigger?: boolean };
  advanced_kv?: AgentKvEntry[];
}

/** v1.68 `agents.inspect` additions. Older gateways omit them. */
export interface AgentDetailV168 {
  /** Dashboard form dirty paths only an admin may change (entries ending in
   *  "." are prefixes). Older gateways omit it; the page then uses
   *  `ADMIN_ONLY_FORM_PATHS_FALLBACK`. */
  admin_only_fields?: string[];
  native_resume?: NativeResumeStatus;
  webchat_stream_reply?: boolean;
  heartbeat?: {
    cron?: string;
    cron_timezone?: string;
    max_concurrent_runs?: number;
  };
  budget?: { daily_cap_cents?: number };
  model?: { stream_reply?: boolean; effort?: string; effort_by_runtime?: Record<string, AgentEffort>; utility?: string | null };
  settings?: { model?: { stream_reply?: boolean; effort?: AgentEffort; effort_by_runtime?: Record<string, AgentEffort> }; runtime?: AgentRuntime };
  permissions?: { permissions_enforced_since?: string | number | null };
  /** v1.82 (RM-137): the four gated `[permissions]` flags as the MCP gate
   *  applies them (an unwritten `can_create_agents` resolved by role; all
   *  false with `error` set when agent.toml cannot be read). Older gateways
   *  omit it. */
  effective_permissions?: {
    can_create_agents: boolean;
    can_send_cross_agent: boolean;
    can_schedule_tasks: boolean;
    can_modify_own_skills: boolean;
    error: string | null;
  };
  runtime?: { minimal_context?: boolean };
  /** v1.84 (RM-205). Older gateways omit it. */
  utility_route?: AgentUtilityRoute;
  /** v1.84: zh-TW notice when the engine ran with its own default model
   *  because the saved one is a Claude alias it cannot run. */
  engine_model_notice?: string | null;
  fork?: { enabled?: boolean };
  team?: AgentTeamSection & {
    roles?: Partial<Record<AgentTeamRoleKey | 'synthesizer', AgentTeamRoleSpec>>;
  };
  guardrails?: AgentGuardrailsSection;
  memory?: AgentMemorySection;
  night_engine?: { enabled?: boolean };
  /** Per-employee task suggestions in chat. */
  goal_intent?: { enabled?: boolean };
  /** v1.76 — `[channels] public_trigger`. Older gateways omit it. */
  channels?: { public_trigger?: boolean };
  evolution?: {
    max_active_skills?: number;
    skill_token_budget?: number;
    skill_budget_unlimited?: boolean;
    skill_synthesis_enabled?: boolean;
    skill_synthesis_threshold?: number;
    skill_synthesis_cooldown_hours?: number;
    skill_trial_ttl?: number;
    skill_graduation_min_lift?: number;
    external_factors?: Partial<Record<
      'user_feedback' | 'security_events' | 'channel_metrics' | 'business_context' | 'peer_signals',
      boolean
    >>;
  };
  container?: { timeout_ms?: number };

  odoo_api_key_set?: boolean;
  odoo_password_set?: boolean;
  odoo?: {
    profile?: string;
    allowed_models?: string[];
    unblock_models?: string[];
    allowed_actions?: string[];
    company_ids?: number[];
    url?: string;
    db?: string;
    username?: string;
  };
  proactive?: {
    timezone?: string;
    max_turns?: number;
  };
  /** Raw `[prompt]` table for the advanced key/value editor. */
  prompt?: Record<string, unknown>;
}
// ── END v1.68 W1 ──

/** Result of `runtime.detect` — which AI backends are installed + Claude OAuth. */
export interface RuntimeDetect {
  claude_cli: boolean;
  codex: boolean;
  /** Present since the R4 Grok runtime; older gateways omit it. */
  grok?: boolean;
  claude_oauth: boolean;
  /** A usable Claude subscription account in the gateway account pool. */
  claude_account_ready?: boolean;
  claude_subscription: string | null;
  /** Per-runtime rows; deprecation fields are absent on older gateways. */
  runtimes?: Array<{
    id?: string;
    version?: string | null;
    minimum_version?: string | null;
    update_required?: boolean;
    deprecated?: boolean;
    replacement?: string | null;
    remove_in?: string | null;
  }>;
}

/** Providers `runtime.install` knows how to install (hard-coded gateway whitelist). */
export type InstallableProvider = 'claude' | 'codex' | 'grok';

/**
 * Result of `runtime.install`. A decline is a normal answer, not an error: the
 * gateway hands back the exact command to paste so the user is never stuck.
 */
export type RuntimeInstallStart =
  | {
      started: true;
      provider: InstallableProvider;
      session_id: string;
      command: string;
      docs_url: string;
      timeout_secs: number;
    }
  | {
      started: false;
      provider: InstallableProvider;
      /** `already_installed` | `already_running` | `prerequisite_missing`
       *  | `posix_script_on_windows` | `install_target_not_on_probe_path`
       *  | `spawn_failed` */
      reason: string;
      command: string;
      prerequisite: string | null;
      docs_url: string;
    };

/** `runtime.install.output` event — one line of installer output. */
export interface RuntimeInstallOutput {
  session_id: string;
  provider: InstallableProvider;
  data: string;
}

/** `runtime.install.status` event — terminal result of one install run. */
export interface RuntimeInstallStatus {
  session_id: string;
  provider: InstallableProvider;
  status: 'succeeded' | 'failed' | 'timeout' | 'update_shadowed' | 'version_unverified';
  reason?: string | null;
  path?: string | null;
  version?: string | null;
  update_required?: boolean;
  exit_code: number | null;
  /** Authoritative: is the binary actually resolvable now? */
  detected: boolean;
  command: string;
  docs_url: string;
}

export interface AgentProfilePreview {
  id: string;
  name?: string;
  model?: string | null;
  tools?: string[] | null;
  disallowed_tools?: string[];
  reports_to?: string | null;
  files?: Array<{ path: string; sha256: string }>;
  metadata?: { description?: string };
  unmapped_fields?: Array<[string, string]>;
  persona: { soul: string; identity: string };
  user: string;
  rules: string;
  contract: string;
  settings?: Record<string, unknown>;
  input_guard: Array<{ section: string; blocked: boolean; matched_rules: string[]; score: number }>;
}

export type AgentProfileFormat = 'duduclaw' | 'openclaw' | 'hermes' | 'agents-md' | 'claude-subagent';
export interface AgentProfileExport {
  agent_id: string;
  format: AgentProfileFormat;
  include_user: boolean;
  files: Array<{ name: string; content: string }>;
}

// ── Expert packs (專家包) ─────────────────────────

/** One installed expert pack row from `experts.list` (admin-only). */
export interface ExpertPack {
  slug: string;
  /** Source format label (internal; UI shows a friendly badge instead). */
  kind: string;
  display_name: string;
  version: string;
  description: string;
  /** AI staffer ids created by this pack. */
  agents: string[];
  skills_count: number;
  wiki_count: number;
  installed_at: string;
  /** null ⇒ the pack ships no managed hooks. */
  hooks_status: 'disabled' | 'pending_approval' | 'enabled' | null;
  hooks_files: number;
  /** Imported skills held back for approval (scripts / another vendor's
   *  tools). null ⇒ none. */
  skills_status?: 'disabled' | 'pending_approval' | 'enabled' | null;
  skills_disabled?: number;
  /** Agent imports: source format code (`doubao`, `openclaw`, …). */
  source_format?: string;
}

/** One line of an import report (`experts.install` → `report.items`).
 *  `kind` / `status` are stable codes the UI translates; `name` / `detail`
 *  arrive human-readable (zh-TW). */
export interface ExpertImportItem {
  status: 'imported' | 'skipped' | 'conflict' | 'warning' | 'ignored';
  kind: string;
  /** Technical name (source file, skill id) — shown under "details". */
  name: string;
  /** zh-TW console text; the fallback when `code` is absent. */
  detail: string;
  /** Message code rendered in the viewer's language
   *  (`experts.report.msg.<code>`), with its parameters. */
  code?: string | null;
  params?: Record<string, unknown> | null;
}

/** The machine-readable report `duduclaw pack install --report-json` writes. */
export interface ExpertImportReport {
  dry_run: boolean;
  meta: Record<string, string>;
  /** Structured extras: `replace` (what a replace moves away), `replaced`. */
  details?: {
    replace?: ExpertReplaceInfo;
    replaced?: { agents: string[] };
    steps?: TeamCreationStep[];
    profile_confirmation?: string;
    profile_preview?: AgentProfilePreview[];
    profile_install_plan?: Record<string, unknown>;
  } | null;
  /** Set when the run failed. */
  error?: { code: string; params?: Record<string, unknown> | null; message?: string } | null;
  counts: Record<ExpertImportItem['status'], number>;
  items: ExpertImportItem[];
}

/** One file of an imported employee that changed since the import. */
export interface ExpertFileChange {
  path: string;
  change: 'modified' | 'added' | 'removed' | 'changed_after_import' | 'unknown';
}

/** What changed on one employee since it was imported. */
export interface ExpertAgentEdits {
  agent: string;
  display: string;
  /** `import`: compared with the import-time snapshot; `time`: older import, by modification time. */
  baseline: 'import' | 'time';
  changes: ExpertFileChange[];
  more: number;
}

/** The earlier import a re-import would replace. */
export interface ExpertReplaceInfo {
  slug: string;
  name: string;
  agents: string[];
  edited: boolean;
  edits: ExpertAgentEdits[];
  installed_at?: string;
}

/** How a re-import treats the earlier import (`experts.install` params). */
export type ExpertReimport =
  | { mode: 'replace'; slug: string; acceptEdits?: boolean }
  | { mode: 'copy' };

/** `experts.install` result. */
export interface ExpertInstallResult {
  /** false ⇒ the run failed; `error_code` says why and `report` shows how far it got. */
  success: boolean;
  output?: string;
  /** Plain zh-TW text (fallback only — render from `error_code`). */
  error?: string;
  /** Stable failure code (`import.unrecognized`, `import.timeout`, …). */
  error_code?: string;
  error_params?: Record<string, unknown> | null;
  dry_run?: boolean;
  /** Present for every install the pipeline completed (plan or real). */
  report?: ExpertImportReport | null;
}

/** One AI-team roster member (`experts.catalog` `members[]`, team entries
 *  only) — display_name/summary verbatim from `team.toml`, never re-authored
 *  client-side. */
export interface ExpertCatalogMember {
  role: 'front_desk' | 'worker';
  name: string;
  display_name: string;
  summary: string;
}

/** A position deliberately left to a human (`experts.catalog` `humans[]`). */
export interface ExpertCatalogHuman {
  title: string;
  summary: string;
}

/** A shared worker kit deliberately not deployed for this team
 *  (`experts.catalog` `excluded[]`). */
export interface ExpertCatalogExcludedKit {
  kit: string;
  reason: string;
}

/** One built-in industry pack row from `experts.catalog` (admin-only). */
export interface ExpertCatalogEntry {
  /** WP-ORG — `team` = industry team pack; `expert` = standalone expert pack. */
  kind?: 'team' | 'expert';
  /** Present on team entries only. */
  industry?: string;
  /** Catalog section slug (health/professional/retail/lifestyle/education/other). */
  category?: string;
  /** Distinct functional departments the roster lands in (zh-TW data strings). */
  departments?: string[];
  label: string;
  slug: string;
  description: string;
  agents_count: number;
  installed: boolean;
  /** P2-a — team roster (front desk + workers). Team entries only; standalone
   *  `expert` entries carry no per-member summary in their manifest. */
  members?: ExpertCatalogMember[];
  /** P2-a — positions kept human (team entries only). */
  humans?: ExpertCatalogHuman[];
  /** P2-a — shared kits deliberately excluded from this team (team entries only). */
  excluded?: ExpertCatalogExcludedKit[];
  /** P2-a — 2-3 concrete task examples; author-written in `team.toml`, or
   *  derived from real worker summaries when none are authored (never
   *  LLM-fabricated). */
  examples?: string[];
  /** P2-a — once installed, the agent id the "已加入" entry point should link
   *  into (`/agents/<name>`). `null`/absent when not installed, or when the
   *  install record has no resolvable agent. */
  lead_agent_name?: string | null;
}

// ── Inspiration gallery (靈感畫廊, P2-b, curated-only MVP) ───────────

/** One showcase card from `gallery.list` — a single team task example,
 *  fanned out from the same `team.toml` data `experts.catalog` reads (no
 *  new storage, nothing user-submitted in this wave). */
/** Agent Mail (P2-d) — one arrived message, as `mail.list` returns it. */
export interface MailMessage {
  mail_id: string;
  agent_id: string;
  from: string;
  subject: string;
  /** List view only: first ~160 chars. `mail.read` returns the full `body`. */
  snippet: string;
  received_at: string;
  /** Which transport delivered it (`gmail` / `dropfolder`). */
  source: string;
  read: boolean;
  archived: boolean;
  /** An AI staff member was woken for this mail (到達即觸發). */
  handled: boolean;
  /** The prompt-injection scanner flagged the content. Shown, never hidden. */
  flagged: boolean;
  risk_score: number;
}

/** Full message body, as `mail.read` returns it (and marks the mail read). */
export interface MailMessageFull extends Omit<MailMessage, 'snippet'> {
  body: string;
}

/** An outgoing draft awaiting (or past) human confirmation. */
export interface MailDraft {
  mail_id: string;
  agent_id: string;
  to: string;
  subject: string;
  body: string;
  created_at: string;
  /** Only pending messages can be approved for transmission. */
  status: 'draft' | 'pending' | 'sent' | 'rejected' | 'failed';
  draft_mailbox?: string | null;
  approval_id: string;
  in_reply_to?: string | null;
  /** Why it was rejected, or the transport error behind a `failed`. */
  note?: string | null;
  settled_at?: string | null;
}

/** Mailbox feature state — enough for the page to explain itself, never any
 *  credential (only whether sending is possible at all). */
export interface MailStatus {
  enabled: boolean;
  auto_trigger: boolean;
  gmail_enabled: boolean;
  dropfolder_enabled: boolean;
  poll_interval_secs: number;
  default_agent: string;
  smtp_configured: boolean;
  sender_allowlist_count: number;
  recipient_allowlist_count: number;
  inbound_dir: string;
  last_poll?: {
    checked_at: string;
    gmail_attempted: boolean;
    account_unavailable: number;
    transport_errors: number;
  } | null;
  last_poll_error?: boolean;
}

/** WP-7I — I-5 ⌘K content search. One cross-source hit from `search.query`.
 *  `jump` is intentionally loosely typed — its shape depends on `source`
 *  (matches the gateway's `search_index::SearchHit`, which documents each
 *  source's jump-target fields). */
export interface SearchHit {
  source: 'conversation' | 'artifact' | 'memory' | 'wiki' | 'shared_wiki';
  id: string;
  title: string;
  snippet: string;
  agent_id?: string | null;
  timestamp?: string | null;
  jump: Record<string, unknown>;
}

/** WP-7I — one entry from `presets.list` (agent preset P1, read-only). A
 *  preset that failed to parse still appears, carrying `error` instead of the
 *  usual metadata — the CLI's `duduclaw preset list` never silently drops a
 *  broken preset, and this mirrors that. */
export interface PresetSummary {
  id: string;
  version?: string;
  label?: string;
  description?: string;
  error?: string;
}

/** WP-7I — one agent's live preset binding + resolution outcome, as
 *  `presets.status` returns it. `state: 'unbound'` carries no other field;
 *  `'applied'` carries the resolved preset's identity plus which of the
 *  agent's own fields override it; `'unresolved'` carries why resolution
 *  failed (fail-closed — the agent still runs on its own `agent.toml`). */
export interface PresetResolution {
  state: 'unbound' | 'applied' | 'unresolved';
  preset_id?: string;
  version?: string;
  label?: string;
  changed_fields?: string[];
  reason?: string;
}

// ── WP-C: appliance device management ("裝置" page) ─────────────────────

/** Machine-readable code the gateway returns for every `device.*` RPC
 *  reached on a non-appliance install (`handlers.rs::DEVICE_NOT_APPLIANCE_ERROR_CODE`). */
export const DEVICE_NOT_APPLIANCE_ERROR_CODE = 'not_appliance';
/** Returned when a destructive `device.*` RPC is called without `confirm: true`. */
export const DEVICE_CONFIRM_REQUIRED_ERROR_CODE = 'confirm_required';

export interface DeviceLoadAverage {
  load1: number;
  load5: number;
  load15: number;
}

export interface DeviceMemInfo {
  total_mb: number;
  available_mb: number;
  used_mb: number;
}

export interface DeviceDiskUsage {
  total_mb: number;
  used_mb: number;
  available_mb: number;
}

export interface DeviceNetworkInterface {
  name: string;
  is_up: boolean;
  addresses: string[];
}

/** D4a `network.wifi_scan` — one nearby (or already-known) Wi-Fi network.
 *  `security` is a closed vocabulary (`"open" | "wep" | "psk" | "8021x" |
 *  "unknown"`, `crates/duduclaw-gateway/src/network/mod.rs`'s `WifiNetwork`
 *  doc), kept as `string` here rather than a TS union so an unrecognized
 *  future value degrades to an unstyled label instead of a type error.
 *  `known: true` means iwd already holds a stored credential for this SSID
 *  (a prior successful connect) — `os_wifi_connect`/`network.wifi_connect`
 *  can join it with no `psk` at all. */
export interface WifiNetwork {
  ssid: string;
  signal_bars: number;
  security: string;
  connected: boolean;
  known: boolean;
  hidden: boolean;
}

export interface WifiScanResult {
  networks: WifiNetwork[];
  scanning: boolean;
}

/** One `maintenance_windows` row (`DESIGN-maintenance-mode-2026-08.md` §2.4,
 *  SSH fields from `DESIGN-maintenance-ssh-account-2026-10.md` §4.1).
 *  `remaining_seconds` is `null` once revoked — mirrors the Rust
 *  `MaintenanceWindow::remaining_seconds` contract. `state` is `opening`
 *  while sysd has not yet confirmed the SSH open. */
export interface MaintenanceWindow {
  id: string;
  enabled_by: string;
  enabled_by_email: string;
  enabled_at: string;
  ttl_seconds: number;
  expires_at: string;
  sub_capabilities: string[];
  remaining_seconds: number | null;
  state?: 'opening' | 'open' | 'open_failed' | 'closed';
  ssh_key_type?: string | null;
  ssh_key_fingerprint?: string | null;
  ssh_key_label?: string | null;
  host_key_fingerprints?: string[];
  /** Only on a `maintenance.disable` reply: the SSH close was not confirmed. */
  close_error?: string | null;
}

/** One SSH session sysd currently sees. */
export interface MaintenanceSshSession {
  source: string | null;
  key_fingerprint: string | null;
  since_unix: number;
}

/** sysd's report of the last window it closed. `trigger` is one of
 *  `reboot` / `firewall_changed` / `deadline` / `fallback_timer` /
 *  `startup_cleanup` / `stop` / `other` / `unknown`. */
export interface MaintenanceSshLastClose {
  window_id: string | null;
  trigger: string;
  events_complete: boolean | null;
  events_lost: boolean;
}

/** `maintenance.status.ssh`: what sysd reports, asked on every status call.
 *  `supported` is `null` when it can't be told right now (sysd unreachable or
 *  its answer unreadable). `reason` is `off_appliance`, `sysd_unreachable`,
 *  `status_unreadable`, `status_failed`, `sysd_too_old`, `image_not_ready` or
 *  `null`. */
export interface MaintenanceSshStatus {
  supported: boolean | null;
  reachable: boolean;
  reason: string | null;
  ready?: boolean | null;
  key_installed: boolean | null;
  key_fingerprint: string | null;
  window_id: string | null;
  expires_in_s: number | null;
  fallback_timer_active: boolean | null;
  active_sessions: number;
  sessions: MaintenanceSshSession[];
  auth_failures: number | null;
  event_overflow: number;
  pending_cleanup: boolean;
  pending_audit: boolean;
  problems: string[];
  host_key_fingerprints: string[];
  last_close: MaintenanceSshLastClose | null;
}

/** `maintenance.status` payload. `ssh_observed_active` is a LIVE probe
 *  (the image's SSH unit or one of its sessions is active), deliberately separate from
 *  `window`'s ledger state — a mismatch (e.g. `active: false` but
 *  `ssh_observed_active: true`) means a close action failed and SSH is
 *  still actually reachable; see §6 fail-closed principle #2. `null` = no
 *  live signal available (off-appliance, sysd unreachable, or the probe
 *  itself failed). The SSH fields are optional so an older gateway's payload
 *  still type-checks. */
export interface MaintenanceStatus {
  active: boolean;
  window: MaintenanceWindow | null;
  ssh_observed_active: boolean | null;
  ssh?: MaintenanceSshStatus;
  close_unconfirmed?: boolean;
  push_channel_available?: boolean;
  reauth?: { locked: boolean; retry_after_seconds: number | null };
}

/** One line from `maintenance_audit.jsonl`, surfaced via `maintenance.history`.
 *  `kind` is listed in `KNOWN_AUDIT_KINDS` (`lib/maintenance-ssh.ts`). Extra
 *  fields vary by kind, so this is intentionally loose beyond the two
 *  always-present columns. */
export interface MaintenanceAuditEvent {
  ts_ms: number;
  kind: string;
  [key: string]: unknown;
}

/** `device.status` payload. Every field but `cpu_cores`/`network_interfaces`
 *  is `null` when the underlying sensor can't be read (off-appliance-Linux
 *  dev host, or hardware with no exposed sensor) — `null` is a normal, honest
 *  reading, not an error; the UI omits that row rather than showing 0/blank. */
export interface DeviceStatus {
  cpu_cores: number;
  load_average: DeviceLoadAverage | null;
  ram: DeviceMemInfo | null;
  disk: DeviceDiskUsage | null;
  temperature_c: number | null;
  uptime_secs: number | null;
  network_interfaces: DeviceNetworkInterface[];
}

/** Shape shared by every shell-out-backed `device.*` RPC
 *  (`update_status`/`update_apply`/`factory_reset`/`power`) — a normal `Ok`
 *  can still carry `success: false` (the command ran but exited non-zero). */
export interface DeviceOpResult {
  success: boolean;
  stdout: string;
  stderr: string;
}

/** `device.update_check` (H3d §11.5 item 1) — the REAL update source's
 *  answer, not `device.update_status`'s local-staging-only view. `available`
 *  is only ever derived from a signature-verified manifest fetched from
 *  `config.toml [os_update] source_url`; a network/verification failure
 *  surfaces as a rejected promise (`code: 'not_configured' |
 *  'verification_failed' | 'network_error' | 'io_error'`), never as a
 *  fabricated `available: false`. */
export interface DeviceUpdateCheckResult {
  available: boolean;
  current_version: string;
  latest_version: string;
}

export interface DeviceBackupResult {
  /** Pass straight to `GET /api/files/download?name=<filename>` to fetch it. */
  filename: string;
  stdout: string;
  stderr: string;
}

// ── WP-G1: scheduled backups + device-migration restore ────────────────

/** `device.backup_schedule_get` / `device.backup_schedule_set` payload. */
export interface DeviceBackupScheduleConfig {
  schedule_enabled: boolean;
  interval_hours: number;
  retention_count: number;
}

/** One row from `device.backup_list` — a file under the gateway's dedicated
 *  `<home>/backups/` directory (never the task/channel attachments dir). */
export interface DeviceBackupFileEntry {
  name: string;
  size: number;
  /** Unix epoch milliseconds. */
  mtime: number;
}

export interface DeviceBackupRestoreResult {
  staged: true;
  files_written: number;
  restart_required: true;
  notice?: string | null;
}

export interface GalleryCard {
  /** Deterministic (`<team-slug>-<example-index>`) — stable React key. */
  id: string;
  industry: string;
  /** Catalog section slug (health/professional/retail/lifestyle/education/other) —
   *  same values as `ExpertCatalogEntry.category`. */
  category: string;
  /** Distinct functional departments the team's roster lands in (zh-TW data strings). */
  departments: string[];
  team_slug: string;
  team_label: string;
  /** The task example itself — verbatim from `team.toml`, never rewritten. */
  example: string;
  team_installed: boolean;
  /** Once the team is installed, the agent id "做同款" should preselect. */
  lead_agent_name?: string | null;
}

/** One roster member in a generated draft preview. */
export interface ExpertDraftAgent {
  name: string;
  role: string;
  display_name: string;
  reports_to: string;
  soul_excerpt: string;
  /** Length of the member's role description (characters). */
  soul_chars?: number;
  /** true ⇒ this member's content failed and a stand-in was used. */
  placeholder?: boolean;
  /** Skills installed on THIS member. */
  skills?: Array<{ name: string; description: string }>;
  /** Behaviour red lines (also filter replies verbatim). */
  red_lines?: string[];
  must_always?: string[];
}

/** Something the installer is predicted to skip (`install_warnings`). */
export interface ExpertInstallWarning {
  kind: 'agent' | 'skill' | 'wiki' | 'contract' | 'name' | 'trigger';
  name: string;
  reason: 'conflict' | 'blocked';
  detail: string;
}

/** Preview of an LLM-generated expert-pack draft (`experts.generate`). */
export interface ExpertDraftPreview {
  slug: string;
  display_name: string;
  description: string;
  version: string;
  prompts: string[];
  channels: string[];
  agents: ExpertDraftAgent[];
  skills: string[];
  wiki_titles: string[];
  wiki_pages?: Array<{
    file: string;
    title: string;
    chars: number;
    /** Written with web search available: must be reviewed before install. */
    web_research?: boolean;
    /** Page text, sent only for pages that need review. */
    content?: string | null;
  }>;
  /** Partial-generation notes (members / knowledge base that fell back). */
  notes?: string[];
  install_warnings?: ExpertInstallWarning[];
}

export type ExpertJobStatus = 'running' | 'done' | 'partial' | 'failed' | 'cancelled';
export type ExpertStepStatus = 'pending' | 'running' | 'done' | 'failed';

/** Background generation job progress (`experts.generate_status`). */
export interface ExpertGenerationJob {
  status: ExpertJobStatus;
  kind: string;
  progress: {
    roster: ExpertStepStatus;
    members: Array<{ name: string; display_name: string; status: ExpertStepStatus; error?: string }>;
    wiki: ExpertStepStatus;
    assemble: ExpertStepStatus;
  };
  error?: string;
  notes?: string[];
  started_at: string;
  updated_at: string;
}

/** `experts.generate_status` (and the background start) envelope. The draft
 *  fields are present once the job finished with a usable draft. */
export interface ExpertDraftStatus {
  draft_id: string;
  status: ExpertJobStatus;
  job?: ExpertGenerationJob | null;
  rounds?: number;
  rounds_left?: number;
  notes?: string[];
  preview?: ExpertDraftPreview;
}

/** What `experts.install_draft` actually placed. */
export interface ExpertInstallPlacement {
  agents: Array<{
    name: string;
    /** Installed agent id (the whole team may be renamed on collision). */
    id?: string;
    display_name: string;
    /** The display name was changed to avoid another employee's name. */
    renamed?: boolean;
    installed: boolean;
    skills: Array<{ name: string; installed: boolean }>;
    /** null ⇒ the draft had no red lines for this member. */
    contract: boolean | null;
  }>;
  wiki: Array<{ file: string; status: 'installed' | 'conflict' | 'blocked' | 'skipped' }>;
  complete: boolean;
}

// ── EVO: per-agent advanced [evolution] ─────────────────────────

export interface EvolutionExternalFactors {
  user_feedback?: boolean;
  security_events?: boolean;
  channel_metrics?: boolean;
  business_context?: boolean;
  peer_signals?: boolean;
}

/** The `evolution_advanced` object accepted by `agents.update`. All fields
 *  optional. Thresholds are 0.0–1.0 floats; *_hours / *_daily / ttl are
 *  unsigned integers. */
export interface AgentEvolutionAdvanced {
  external_factors?: EvolutionExternalFactors;
  // Skill synthesis
  skill_synthesis_enabled?: boolean;
  skill_synthesis_threshold?: number;
  skill_synthesis_cooldown_hours?: number;
  skill_trial_ttl?: number;
  // Skill graduation
  skill_graduation_min_lift?: number;
}

// ── CT: per-agent advanced [container] ──────────────────────────

export interface ContainerMount {
  host: string;
  container: string;
  readonly: boolean;
}

export interface ContainerEnvVar {
  key: string;
  value: string;
}

// ── INF: inference.toml ─────────────────────────────────────────

export interface InferenceGeneration {
  max_tokens?: number;
  temperature?: number;
  top_p?: number;
  stop?: string[];
  /** @deprecated v1.68: no reader (removed llama.cpp backend); never sent. */
  gpu_layers?: number;
  /** @deprecated v1.68: no reader; never sent. */
  context_size?: number;
  /** v1.68: per-token logprob capture for the UCCI cascade (advanced). */
  capture_logprobs?: boolean;
  capture_top_logprobs?: boolean;
}

export interface InferenceRouter {
  enabled?: boolean;
  fast_threshold?: number;
  /** Must be < fast_threshold (validated server-side). */
  strong_threshold?: number;
  fast_model?: string;
  strong_model?: string;
  max_fast_prompt_tokens?: number;
  cloud_keywords?: string[];
  fast_keywords?: string[];
  // v1.68 (W2) advanced router keys.
  /** Lets the local tier use MCP tools. Unset ⇒ true. */
  local_tools?: boolean;
  ucci_fast_router?: string;
  ucci_strong_router?: string;
  ucci_shadow_strong?: boolean;
  ucci_shadow_max_inflight?: number;
  ucci_drop_stop_token?: boolean;
  ucci_observations?: string;
}

/** v1.68 (W2): typed `[llamafile]` (replaces the raw-section editor). */
export interface InferenceLlamafile {
  enabled?: boolean;
  dir?: string;
  default_file?: string;
  port?: number;
  host?: string;
  gpu_layers?: number;
  context_size?: number;
  extra_args?: string[];
}

/** `[openai_compat]` — the api_key is WRITE-ONLY. On read, the gateway returns
 *  `api_key_set: bool` plus a masked placeholder in `api_key` ("***set***").
 *  Only send a new `api_key` on update when the operator types one. */
export interface InferenceOpenAiCompat {
  base_url?: string;
  model?: string;
  /** On read: masked placeholder. On write: cleartext (encrypted server-side),
   *  '' clears it. Never send back the masked placeholder. */
  api_key?: string;
  /** Read-only flag indicating a secret is stored. */
  api_key_set?: boolean;
}

/** Generic pass-through backend sections — flat tables of scalars/arrays. */
export type InferenceBackendSection = Record<string, unknown>;

/** Full inference.toml shape returned by `inference.get`. The openai_compat
 *  api_key is masked. Unknown sub-sections surface generically. */
export interface InferenceConfig {
  enabled?: boolean;
  backend?: string;
  models_dir?: string;
  default_model?: string;
  auto_load?: boolean;
  generation?: InferenceGeneration;
  router?: InferenceRouter;
  openai_compat?: InferenceOpenAiCompat;
  llamafile?: InferenceBackendSection;
  embedding?: InferenceBackendSection;
  [key: string]: unknown;
}

/** Partial update payload for `inference.update`. Omit a section to leave it
 *  untouched. For openai_compat, omit `api_key` to keep the stored secret. */
export interface InferenceUpdate {
  enabled?: boolean;
  backend?: string;
  models_dir?: string;
  default_model?: string;
  auto_load?: boolean;
  generation?: InferenceGeneration;
  router?: InferenceRouter;
  openai_compat?: InferenceOpenAiCompat;
  /** v1.68: typed (was a free-form section). */
  llamafile?: InferenceLlamafile;
}

// ── IDR: [identity] identity resolution (RFC-21 §1) ─────────────

/** Which `duduclaw_identity` provider is active. */
export type IdentityProviderKind = 'wiki_cache' | 'notion' | 'chained';

export type IdentityProjectsKind = 'multi_select' | 'relation';

/** Maps DuDuClaw's logical fields onto Notion property names. */
export interface IdentityNotionFieldMap {
  name?: string;
  roles?: string;
  projects?: string;
  projects_kind?: IdentityProjectsKind;
  emails?: string;
  /** channel-wire-name → Notion property name. */
  channel_props?: Record<string, string>;
}

/** `[identity.notion]` — the api_key is WRITE-ONLY. On read the gateway returns
 *  `api_key_set: bool` plus a masked placeholder in `api_key` ("***set***"). */
export interface IdentityNotionConfig {
  database_id?: string;
  refresh_seconds?: number;
  /** On read: masked placeholder. On write: cleartext (encrypted server-side),
   *  '' clears it. Never send back the masked placeholder. */
  api_key?: string;
  /** Read-only flag indicating a secret is stored. */
  api_key_set?: boolean;
  field_map?: IdentityNotionFieldMap;
}

/** Full response of `identity.config_get`. The Notion api_key is masked. */
export interface IdentityConfig {
  provider: IdentityProviderKind;
  notion: IdentityNotionConfig;
  /** Where the wiki-cache provider reads people records from (display only). */
  wiki_cache?: { people_dir: string };
}

/** Partial update payload for `identity.config_set`. Omit `notion.api_key` to
 *  keep the stored secret; send '' to clear it. */
export interface IdentityConfigUpdate {
  provider?: IdentityProviderKind;
  notion?: IdentityNotionConfig;
}

/** Canonical person record returned by `identity.resolve`. */
export interface ResolvedPerson {
  person_id: string;
  display_name: string;
  roles: string[];
  project_ids: string[];
  emails: string[];
  channel_handles: Record<string, string>;
  source: string;
  fetched_at: string;
}

/** Response of `identity.resolve`. A miss is `found: false` (not an error). */
export interface IdentityResolveResult {
  found: boolean;
  provider: string;
  channel: string;
  is_project_member?: boolean;
  person?: ResolvedPerson;
}

// ── CAP: per-agent [capabilities] ───────────────────────────────

// 'native' (driving the host desktop) was removed server-side. It can still be
// returned for an employee saved with it; the dashboard shows it as removed
// and never offers it as a new choice.
export type ComputerUseMode = 'container' | 'native' | 'auto';

export interface ComputerUseConfig {
  persist_login?: boolean;
  allowed_apps?: string[];
  blocked_actions?: string[];
  max_session_minutes?: number;
  max_actions?: number;
  display_width?: number;
  display_height?: number;
  auto_confirm_trusted?: boolean;
  /** Minutes an idle session stays paused before it ends (0 = end at idle, max 240). */
  keep_alive_minutes?: number;
  /** Minutes without input after which a dashboard takeover returns control (1–60; 0 on disk = 10). */
  takeover_idle_minutes?: number;
}

/** One clause of a `ToolPolicy` rule — an argument match tested with `op`. */
export type ToolPolicyOp = 'equals' | 'contains' | 'starts_with';

export interface ToolPolicyWhen {
  /** Argument name to test on the tool call. */
  arg: string;
  op: ToolPolicyOp;
  value: string;
}

export type ToolPolicyEffect = 'allow' | 'forbid' | 'ask';

/** A single Progent-style tool-authorization rule. When `policy` is non-empty
 *  the agent runs in strict-allowlist mode (forbid > ask > allow; no allow
 *  match ⇒ deny). `effect: "ask"` escalates to human approval. `when` clauses
 *  are ANDed; absent/empty `when` matches any call to `tool`. `tool: "*"`
 *  matches every tool. */
export interface ToolPolicyRule {
  tool: string;
  effect: ToolPolicyEffect;
  when?: ToolPolicyWhen[];
}

/** How much the autonomous goal loop may drive an agent on its own
 *  (`agent.toml [capabilities] autonomy_level`, parsed by
 *  `goal_loop::AutonomyLevel`). From most human-driven to most autonomous:
 *  `operator` (the loop never touches this agent) → `collaborator` /
 *  `consultant` (a human must approve before the loop kicks a goal off) →
 *  `approver` (no kickoff gate; the default — pauses and waits when stuck) →
 *  `observer` (fully autonomous; a stuck task is just reported, never
 *  waited on). An unrecognized string fails closed to `approver` server-side. */
export type AutonomyLevel = 'operator' | 'collaborator' | 'consultant' | 'approver' | 'observer';

/** The `capabilities` object accepted by `agents.update`. All fields optional —
 *  the backend only writes fields that are present (partial update). */
export type ToolPruningMode = 'off' | 'shadow' | 'on';

export interface ToolPruningStatus {
  mode: ToolPruningMode;
  listed_count: number;
  prunable_names: string[];
  estimated_tokens: number;
  estimate: true;
}

export interface AgentCapabilities {
  tool_pruning?: ToolPruningMode;
  recipient_guard?: 'off' | 'shadow' | 'ask';
  recipients?: string[];
  computer_use?: boolean;
  computer_use_mode?: ComputerUseMode;
  browser_via_bash?: boolean;
  allowed_tools?: string[];
  denied_tools?: string[];
  wiki_visible_to?: string[];
  computer_use_config?: ComputerUseConfig;
  /** OS-level sandbox (macOS Seatbelt / Linux Landlock) for tool execution. */
  native_sandbox?: boolean;
  /** Progent tool-authorization policy. Empty/absent = not enforced. */
  policy?: ToolPolicyRule[];
  /** v1.39 — opt-in OS-native features (filesystem watchers via [os_watch]). */
  os_native?: boolean;
  /** WP3.3 — opt-in recording-to-skill capture (browser/desktop recording). */
  recording?: boolean;
  /** WP-10A — opt-in hand-off of the operator's own SSH/GPG identity (push +
   *  commit-signing credentials) to this agent's spawned CLI subprocess.
   *  Danger-zone capability: default false. */
  git_credentials?: boolean;
  /** O-4 — opt-in system-operator designation: master switch for the `os_*`
   *  system-operation tool face (device/system status, backup, power,
   *  update, factory reset, doctor). A materially higher trust tier than
   *  `os_native` (own-machine automation only) — this marks the agent as
   *  allowed to operate the whole host on the operator's behalf. Danger-zone
   *  capability: default false, denied at the dispatch gate even for an
   *  Admin-scoped agent until explicitly enabled here. */
  system_operator?: boolean;
  /** CD-1 — opt-in human-machine co-drive: master switch for the
   *  `codrive_run` MCP tool (GUI mouse/keyboard injection into a shared
   *  desktop via the duduclaw-comp compositor, human-supervised throughout).
   *  Danger-zone capability: default false, denied at the dispatch gate even
   *  for an Admin-scoped agent until explicitly enabled here. */
  codrive?: boolean;
  /** How much the autonomous goal loop may drive this agent on its own. */
  autonomy_level?: AutonomyLevel;
  /** Read-only SQL data sources (`db_sources.*` MCP tools, WP-D §13.7) this
   *  agent may use — deny-by-default: an id absent here is invisible to the
   *  agent even though the source is configured. `agents.update` replaces
   *  the set wholesale (`[]` revokes all); the server rejects any id not in
   *  the currently configured source list. */
  db_sources?: string[];
  // v1.68 W1 — tool-name lists (bare MCP tool names, exact match server-side).
  /** Always wait for a human before running these tools. */
  approval_required_tools?: string[];
  /** ActionGuard "always irreversible" — always ask a human. */
  irreversible_tools?: string[];
  /** ActionGuard "maybe irreversible" — the judge decides per call. */
  maybe_irreversible_tools?: string[];
  /** PORTICO — usable only with an active task-scoped grant. */
  scoped_tools?: string[];
  /** 2026-10 — allow / ask / block per effect class or per tool. Rules only
   *  add friction: they never lift an approval or a denial set above. */
  action_rules?: ActionRule[];
}

/** Side-effect class of a tool (`duduclaw_core::tool_effect::ToolEffect`). */
export type ToolEffect = 'read' | 'draft' | 'send' | 'publish' | 'purchase' | 'delete' | 'modify' | 'admin';

export type ActionVerdict = 'allow' | 'ask' | 'block';

/** One `[capabilities] action_rules` entry: exactly one of `effect` / `tool`. */
export interface ActionRule {
  effect?: ToolEffect;
  tool?: string;
  verdict: ActionVerdict;
}

/** v1.39 — top-level `[os_watch]` table (gated by `capabilities.os_native`).
 *  Paths are format-checked only; existence is verified at watcher start. */
export interface OsWatchConfig {
  paths?: string[];
  ignore?: string[];
  debounce_ms?: number;
  max_events_per_min?: number;
}

// ── OS: dashboard "OS" page (P4-3) — OS-native fleet status + settings ──

/** Machine-readable code the gateway returns when a write would push the
 *  number of OS-native agents past the edition quota. Stable string — the
 *  dashboard keys UI copy off it (never displays it directly). */
export const OS_NATIVE_QUOTA_ERROR_CODE = 'os_native_quota_exceeded';

export interface OsQuota {
  /** null ⇒ unlimited (Enterprise). */
  limit: number | null;
  used: number;
}

export interface OsAgentWatch {
  paths: string[];
  events: number;
  dropped: number;
}

export interface OsAgentFrontmost {
  /** 0 ⇒ polling not configured. */
  poll_secs: number;
  running: boolean;
}

export interface OsAgentProactive {
  enabled: boolean;
  base_threshold: number;
  max_per_hour: number;
}

/** One row of `os.status` — a fleet member's OS-native snapshot. */
export interface OsAgentStatus {
  /** Registry name — also what `os.settings.update` expects as `agent_id`. */
  agent_id: string;
  os_native: boolean;
  watch: OsAgentWatch;
  frontmost: OsAgentFrontmost;
  footprint: boolean;
  proactive: OsAgentProactive;
  /** PBD-induced (P4-1) autopilot rules that target this agent (best-effort). */
  induced_rules_count: number;
}

export interface OsStatusResult {
  edition: 'personal' | 'enterprise';
  quota: OsQuota;
  agents: OsAgentStatus[];
}

/** Partial update payload for `os.settings.update`. Mirrors the flat OS-page
 *  shape the gateway remaps onto `agents.update` internally. */
export interface OsSettingsUpdateParams {
  agent_id: string;
  os_native?: boolean;
  footprint?: boolean;
  /** 0 = disabled, 1-3600. */
  frontmost_poll_secs?: number;
  proactive?: {
    enabled?: boolean;
    /** 1-5. */
    base_threshold?: number;
    /** 0-1000. */
    max_per_hour?: number;
  };
  os_watch?: OsWatchConfig;
}

export interface OsSettingsUpdateResult {
  success: true;
  agent_id: string;
  hot_reloaded: boolean;
  os_watch_hot_reloaded: boolean;
  message: string;
}

export type OsGateDecision = 'allow' | 'suppress';

/** One `proactive_gate.jsonl` row (raw shape — the gate's own log format). */
export interface OsGateRow {
  ts: string;
  agent: string;
  event: string;
  score: number;
  threshold: number;
  interruptibility: number;
  decision: OsGateDecision;
  reason: string;
  latency_ms?: number;
  outcome?: string | null;
}

/** Four-quadrant (plus non-response / unknown) outcome tally for the
 *  proactivity confusion matrix. */
export interface OsGateQuadrants {
  correct_detection: number;
  false_alarm: number;
  missed_need: number;
  non_response: number;
  correct_silence: number;
  unknown: number;
}

export interface OsGateRecentResult {
  recent: OsGateRow[];
  quadrants: OsGateQuadrants;
}

export type OsEventKind = 'os_file' | 'os_frontmost' | string;

export interface OsEventRow {
  id: number;
  event: OsEventKind;
  ts: string;
  source: string | null;
  payload: Record<string, unknown>;
}

export interface OsEventsRecentResult {
  events: OsEventRow[];
}

/** `os.events.entry` live-push payload (P4-3+) — same shape as one
 *  `OsEventRow`, minus `id`: a live push races the async `events.db`
 *  persistence bridge, so there is no DB id to report yet. The caller
 *  synthesizes its own list key. */
export type OsEventPush = Omit<OsEventRow, 'id'>;

export type OsDoctorCheckId = 'notification' | 'frontmost' | 'calendar' | 'spotlight';
export type OsDoctorStatus = 'ok' | 'warn' | 'fail' | 'skip';

export interface OsDoctorCheck {
  id: OsDoctorCheckId;
  status: OsDoctorStatus;
  detail: string;
}

export interface OsDoctorRunResult {
  checks: OsDoctorCheck[];
}

// ── CON: per-agent CONTRACT.toml ────────────────────────────────

export interface ContractConfig {
  must_not: string[];
  must_always: string[];
  max_tool_calls_per_turn: number;
}

// ── RED: global [redaction] ─────────────────────────────────────

export type RedactionSourceMode = 'on' | 'off' | 'selective' | 'inherit';

/** One source's setting: mode + optional per-source field (category) filter.
 *  Both lists empty = redact every category the active profiles cover. */
export interface RedactionSourceSetting {
  mode: RedactionSourceMode;
  /** When non-empty, ONLY these categories are redacted for this source. */
  only_categories: string[];
  /** Categories never redacted for this source (wins over only_categories). */
  exclude_categories: string[];
}

export interface RedactionSources {
  user_input: RedactionSourceSetting;
  tool_results: RedactionSourceSetting;
  system_prompt: RedactionSourceSetting;
  sub_agent: RedactionSourceSetting;
  cron_context: RedactionSourceSetting;
}

/** One profile in the field-picker catalogue (built-in or custom). */
export interface RedactionProfileInfo {
  name: string;
  description: string;
  builtin: boolean;
  rule_count: number;
  /** PII categories (fields) this profile detects, e.g. "TW_ID", "EMAIL". */
  categories: string[];
  /** DESIGN-redaction-ner-and-custom-rules §13.2 — explicit negation of
   *  `builtin`, so the "我的規則" / imported-profile UI never has to derive
   *  it itself. Optional so an older gateway (pre-§13.2) still type-checks;
   *  callers should fall back to `!builtin` when absent. */
  custom?: boolean;
  /** The profile's `[meta] name` — a CUSTOM profile's only display name (no
   *  `redaction.profile.<name>` i18n entry exists for one). A BUILT-IN
   *  profile also carries this, but its curated, translated
   *  `redaction.profile.<name>` i18n string remains the one to render —
   *  `label` here is the untranslated TOML value, not a substitute. */
  label: string;
  /** DESIGN-redaction-ner-and-custom-rules-2026-09 §13.4 — `true` only for
   *  the built-in `ai_pii` profile (`type = "ner"`): its detection rule
   *  cannot even COMPILE until the local model is installed (§12.1's
   *  fail-closed poison semantics), so the dashboard renders it with the
   *  `redaction.model.status` three-state chip instead of the plain
   *  checkbox+categories row every other profile gets. Optional so an older
   *  gateway (pre-§13.4) still type-checks and every existing profile falls
   *  back to the plain row. */
  requires_model?: boolean;
}

export type RedactionConsistencyScope = 'employee' | 'organization';
export interface RedactionConsistency {
  categories: string[];
  scope: RedactionConsistencyScope;
  organization_ack?: { by: string; at: string } | null;
}
export interface RedactionConsistencyState {
  consistency: RedactionConsistency;
  effective_scope: RedactionConsistencyScope;
  hash: string;
  risk_notice: string;
}
export interface RedactionConsistencyInput {
  expected_hash: string;
  scope: RedactionConsistencyScope;
  categories: string[];
  acknowledge_risk?: string;
}
export interface RedactionConsistencyResult {
  success: boolean;
  applied: boolean;
  hash: string;
  consistency: RedactionConsistency;
}

export interface RedactionCheckCounts {
  checks: number;
  residual: number;
  canary: number;
  unredacted_tool_results: number;
}
export interface RedactionModelChecks {
  last_24_hours: RedactionCheckCounts;
  last_7_days: RedactionCheckCounts;
  recent: Array<{ ts: string; agent_id: string; source: string | null; tool: string | null; event: string; residual: number; canary: number; action: string | null }>;
  banner: { active: boolean; incident_id: string | null };
  coverage: 'retained_audit_files';
}

export type RedactionRestoreArgs = 'restore' | 'user_supplied' | 'passthrough' | 'deny';

export interface RedactionEgressRule {
  restore_form?: 'original' | 'normalized';
  restore_args: RedactionRestoreArgs;
  audit_reveal: boolean;
}

/** Who may restore a structured-field rule's tokens. Matches the Rust
 *  `RestoreScope` wire form (`{ kind: "owner" }` / `{ kind: "any_scope",
 *  scope }` / `{ kind: "all_scopes", scopes }`). */
export type RedactionRestoreScope =
  | { kind: 'owner' }
  | { kind: 'any_scope'; scope: string }
  | { kind: 'all_scopes'; scopes: string[] };

/** One structured-field rule from `[redaction.rules.*]`. Only `db_field` and
 *  `json_path` rules are listed / editable here — regex, keyword and identity
 *  rules stay TOML-only and are never returned by `redaction.get`. */
export interface RedactionFieldRule {
  id: string;
  kind: 'db_field' | 'json_path';
  category: string;
  restore_scope: RedactionRestoreScope;
  priority: number;
  cross_session_stable: boolean;
  /** db_field only — today always `"odoo"`. */
  connector?: string;
  /** db_field only — `"model.field"` / `"model.*"` entries. */
  fields?: string[];
  /** json_path only — exact tool name or a trailing-`*` prefix glob. */
  match_tool?: string | null;
  /** json_path only — top-level tool-argument equality gate. */
  match_args?: Record<string, string>;
  /** json_path only — path expressions. */
  paths?: string[];
  /** json_path only — object keys never tokenised under a matched node. */
  exclude_keys?: string[];
}

/** One entry of the data-source registry a `db_field` rule's source may name.
 *
 *  `builtin` entries (`odoo`, `duduclaw_db`, `duduclaw_files`) ship with the
 *  product and are neither editable nor removable. A built-in whose tools
 *  disagree on how the table is decided (Odoo does) reports `table`,
 *  `table_arg` and `table_result` as `null` and an empty `key_alias` — the
 *  simple form cannot express per-tool bindings, so it reports nothing it
 *  cannot prove. */
export interface RedactionDataSource {
  name: string;
  label: string;
  builtin: boolean;
  /** Tools that return this source's records — exact names or trailing-`*`. */
  tools: string[];
  /** Tool argument naming the table. Mutually exclusive with `table` /
   *  `table_result`. */
  table_arg: string | null;
  /** Fixed table for every bound tool. Mutually exclusive with `table_arg` /
   *  `table_result`. */
  table: string | null;
  /** JSON pointer into the tool *result* naming the table (`"/table"`), for
   *  tools asked for a path rather than a table (`csv_read` / `xlsx_read`).
   *  Mutually exclusive with `table_arg` / `table`. */
  table_result: string | null;
  /** Where records sit in the tool's JSON result. */
  record_paths: string[];
  /** Accept table / column names that are not SQL identifiers — file names and
   *  spreadsheet headers (`客戶清單.xlsx` / `地址`). */
  free_form_names: boolean;
  /** `column -> returned key`, only for tools that rename columns. */
  key_alias: Record<string, string>;
}

/** Write shape for one entry in `redaction.update`'s `data_sources` map. The
 *  map key is the name, so `name` / `builtin` are omitted from the body.
 *  Exactly one of `table_arg` / `table` / `table_result` must be given. */
export type RedactionDataSourceInput = {
  label?: string;
  tools: string[];
  table_arg?: string;
  table?: string;
  /** JSON pointer, must start with `/`. */
  table_result?: string;
  /** Omitted ⇒ `["$.rows[*]", "$[*]", "$"]`. */
  record_paths?: string[];
  /** Omitted ⇒ `false` (names must be lowercase SQL identifiers). */
  free_form_names?: boolean;
  key_alias?: Record<string, string>;
};

/** Gateway redaction poison state: redaction was configured but could not be
 *  started (unparseable `[redaction]`, a rule that will not compile, a broken
 *  key directory). `null` = healthy. Distinct from `enabled: false`. */
export interface RedactionPoison {
  reason: string;
  /** RFC-3339 timestamp of when the poison state was entered. */
  since: string;
}

export interface RedactionConfig {
  enabled: boolean;
  vault_ttl_hours: number;
  purge_after_expire_days: number;
  profiles: string[];
  sources: RedactionSources;
  tool_egress: Record<string, RedactionEgressRule>;
  /** Catalogue of selectable profiles + the fields each covers. */
  available_profiles: RedactionProfileInfo[];
  /** Editable structured-field rules (db_field / json_path only). */
  field_rules: RedactionFieldRule[];
  /** Data-source registry a `db_field` rule's source may name: the two
   *  built-ins first, then the operator's own entries in name order. */
  data_sources: RedactionDataSource[];
  /** Non-null when redaction failed to start — render the banner. */
  poisoned: RedactionPoison | null;
  /** DESIGN-redaction-ner-and-custom-rules §13.2 — category id → user-typed
   *  display name, merged from every loaded profile's `[meta.labels]` (the
   *  "我的規則" custom profile and any imported rule pack). Optional so an
   *  older gateway still type-checks; `categoryLabel()` treats a missing map
   *  the same as an empty one. */
  category_labels?: Record<string, string>;
}

/** Partial update payload for `redaction.update`. A `tool_egress` value of
 *  `null` removes that tool's rule. */
export interface RedactionUpdate {
  enabled?: boolean;
  vault_ttl_hours?: number;
  purge_after_expire_days?: number;
  profiles?: string[];
  sources?: Partial<RedactionSources>;
  tool_egress?: Record<string, RedactionEgressRule | null>;
  /** Upsert-merge keyed by rule id: `null` removes that rule, an absent id is
   *  left untouched. The whole rule set is dry-compiled before anything is
   *  written — a rejected edit changes nothing on disk. */
  field_rules?: Record<string, RedactionFieldRuleInput | null>;
  /** Upsert-merge keyed by source name: `null` removes that source, an absent
   *  name is left untouched. Built-in names are refused, and a source still
   *  named by a `db_field` rule cannot be removed. Sending this key
   *  dry-compiles the whole rule set before anything is written. */
  data_sources?: Record<string, RedactionDataSourceInput | null>;
}

/** Write shape for one rule in `redaction.update`'s `field_rules` map.
 *  The map key is the id, so `id` is omitted from the body. The discriminator
 *  may be spelled `kind` (as `redaction.get` renders it, so a fetched rule can
 *  be posted straight back) or `type` (as config.toml spells it); supplying
 *  both with different values is an error. */
export type RedactionFieldRuleInput = Omit<RedactionFieldRule, 'id' | 'kind'> & {
  kind?: RedactionFieldRule['kind'];
  type?: RedactionFieldRule['kind'];
};

/** One hit from `redaction.dry_run`. Deliberately carries NO original value
 *  (not even masked): the operator is checking coverage, and echoing the PII
 *  back would defeat the feature being verified. */
export interface RedactionDryRunHit {
  /** RFC-6901 pointer into the synthesised tool result. `#` separates the
   *  outer pointer from the pointer inside an embedded-JSON leaf. */
  pointer: string;
  rule_id: string;
  category: string;
  token: string;
}

export interface RedactionDryRunResult {
  hits: RedactionDryRunHit[];
  /** Tokens minted by this run (may differ from `hits.length` when one token
   *  appears at several pointers). */
  token_count: number;
  /** How many tokens round-tripped back to their original under owner restore. */
  restored_ok: number;
}

// ── "我的規則" custom rules + suggest-pattern + profile import ──────────────
// DESIGN-redaction-ner-and-custom-rules-2026-09 §13.2. These are separate
// from `RedactionFieldRule` (db_field / json_path, §13 table-field rules) —
// a custom rule is always `keyword` or `regex`, stored in the reserved
// `custom.toml` profile (or an imported `<slug>.toml` pack), and listed
// through its own `redaction.custom_rules.*` RPC family rather than living on
// `RedactionConfig.field_rules`.

/** One entry from `redaction.custom_rules.list` / the write-back of
 *  `upsert` / `set_enabled`. `example` is a representative value the
 *  backend synthesises for display — regex rules never echo the pattern
 *  itself as "the value", and keyword rules never dump the whole list — so
 *  the list row can show something concrete without a second round trip. */
export interface RedactionCustomRule {
  id: string;
  category: string;
  /** User-typed display name (also the value keyed by `category` in
   *  `RedactionConfig.category_labels`). */
  label: string;
  kind: 'keyword' | 'regex';
  /** Always an array — empty (never absent) for a `kind: "regex"` row. */
  keywords?: string[];
  /** `null` (not absent) for a `kind: "keyword"` row — the gateway always
   *  sends the key. */
  pattern?: string | null;
  example: string;
  enabled: boolean;
}

/** `upsert` / `set_enabled`'s actual write-back: the saved row plus the same
 *  save/apply verdict every other `redaction.*` mutation in this dashboard
 *  reports (`RedactionUpdate`'s `applied`/`warning`) — a rule can be written
 *  to `custom.toml` successfully yet fail to take effect live (e.g. it made
 *  the compiled rule set unloadable), and that must never render as a plain
 *  success. */
export type RedactionCustomRuleWriteResult = RedactionCustomRule & {
  applied: boolean;
  warning: string | null;
};

/** Write shape for `redaction.custom_rules.upsert`. Omitting `id` creates a
 *  new rule (the backend derives the id from `label`); omitting `category`
 *  lets the backend derive a fresh `CUSTOM_*` id from `label` instead of
 *  reusing an existing one. */
export interface RedactionCustomRuleUpsert {
  id?: string;
  label: string;
  category?: string;
  kind: 'keyword' | 'regex';
  keywords?: string[];
  pattern?: string;
  enabled?: boolean;
}

/** One entry of `redaction.dry_run`'s `draft_rules` — previews a rule that
 *  has NOT been saved. Compiled for that single call only (never written
 *  anywhere); a draft sharing `id` with an already-saved rule overrides it
 *  for the call, which is how the wizard previews an in-progress EDIT.
 *  Unlike `RedactionCustomRuleUpsert`, both `id` and `category` are
 *  REQUIRED — there is no server-side derivation step for a throwaway
 *  preview, so the caller must supply both up front (see
 *  `deriveDraftCategoryToken` in `redactionMyRules.ts` for the free-text
 *  case). `id` must match `^[a-z0-9][a-z0-9_-]{0,63}$` (lowercase — NOT the
 *  same shape as `category`). */
export interface RedactionDraftRule {
  id: string;
  label?: string;
  category: string;
  kind: 'keyword' | 'regex';
  keywords?: string[];
  pattern?: string;
}

export type RedactionSuggestPatternEngine = 'local' | 'cloud' | 'heuristic';

/** One example/counter-example's verdict from `redaction.suggest_pattern`. */
export interface RedactionSuggestPatternCheck {
  value: string;
  kind: 'example' | 'counter';
  matched: boolean;
  ok: boolean;
}

export interface RedactionSuggestPatternResult {
  /** `null` when NO engine (local, cloud, nor the heuristic fallback)
   *  produced a pattern that survives its own `checks` — an honest "found
   *  nothing" rather than inventing a pattern that would fail anyway.
   *  `all_ok` is always `false` in that case. */
  pattern: string | null;
  /** Which engine produced `pattern` — the dashboard renders this as
   *  "由本機模型協助" / "由雲端模型協助" / "未用 AI，可能較粗略" (§12.2). */
  engine: RedactionSuggestPatternEngine;
  checks: RedactionSuggestPatternCheck[];
  all_ok: boolean;
}

/** One skipped rule row from `redaction.profiles.import`'s report — a rule
 *  that failed to compile / validate and was left out rather than failing
 *  the whole import. */
export interface RedactionProfileImportSkipped {
  rule_id: string;
  line?: number;
  reason: string;
}

export interface RedactionProfileImportResult {
  name: string;
  imported: number;
  skipped: RedactionProfileImportSkipped[];
  categories: string[];
  /** Only present when the call was NOT `dry_run` — the same save/apply
   *  verdict as every other `redaction.*` mutation (see
   *  `RedactionCustomRuleWriteResult`'s doc comment). */
  applied?: boolean;
  warning?: string | null;
}

// ── AI 智慧偵測 (local NER model) — WP-N §13.4 ───────────────────────────
// The `ai_pii` profile's `type = "ner"` rule needs a ~917MB local ONNX model
// on disk before it can compile at all. These are the RPCs that manage that
// model's lifecycle — separate from `RedactionConfig`/`redaction.get`
// because the model's install/download state changes on its own clock (a
// background download), not on the config-save cycle.

export interface KokoroModelStatus {
  installed: boolean;
  size_bytes: number;
  missing_files: string[];
  ort_ok: boolean;
  state: 'absent' | 'downloading' | 'ready' | 'error';
  progress: { done_bytes: number; total_bytes: number; file: string } | null;
  error: string | null;
}

export type RedactionModelState = 'absent' | 'downloading' | 'ready' | 'loaded' | 'error';

/** Present only while `state === 'downloading'`. */
export interface RedactionModelProgress {
  done_bytes: number;
  total_bytes: number;
  /** Which manifest file is currently being fetched (model weights, ORT
   *  runtime library, tokenizer, …) — the manifest lists several files. */
  file: string;
}

export interface RedactionModelStatus {
  installed: boolean;
  /** HF revision (commit hash) of the installed model. `null` before install. */
  model_revision: string | null;
  /** Installed ONNX Runtime dynamic library version. `null` before install. */
  ort_version: string | null;
  /** Total on-disk size of the full model manifest, in bytes — present even
   *  when `state === "absent"` so the "未安裝 (917 MB)" chip can show a size
   *  before anything has been downloaded. */
  size_bytes: number;
  state: RedactionModelState;
  progress: RedactionModelProgress | null;
  /** Set when `state === "error"` — why the last install/download failed. */
  error: string | null;
  /** Rolling average / p50 over the last 100 inference calls (§13.4). `null`
   *  when `calls === 0` — never render a latency figure with no calls behind it. */
  avg_latency_ms: number | null;
  p50_latency_ms: number | null;
  calls: number;
  last_used_at: string | null;
}

/** `redaction.model.install`'s response. Idempotent — calling it while a
 *  download is already running (or the model is already installed) is safe
 *  and simply reports whether THIS call actually kicked off a new download. */
export interface RedactionModelInstallResult {
  started: boolean;
}

/** Vault counters from `redaction.stats`. `by_category` is a list of
 *  `[category, count]` tuples (e.g. `["EMAIL", 12]`). */
export interface RedactionVaultStats {
  total: number;
  active: number;
  expired: number;
  by_category: Array<[string, number]>;
}

/** Response of `redaction.stats`. When the redaction manager is off, the
 *  gateway returns a zeroed shape with `enabled: false`. */
export interface RedactionStats {
  vault: RedactionVaultStats;
  rule_count: number;
  config_enabled: boolean;
  vault_ttl_hours: number;
  /** Present only in the manager-absent fallback shape. */
  enabled?: boolean;
}

/** One audit line from `redaction.recent_audit`. The `event` tag discriminates
 *  the record (redact / restore_ok / restore_denied / …); fields vary per event
 *  so this is intentionally an open record. */
export interface RedactionAuditEntry {
  event: string;
  ts?: string;
  agent_id?: string;
  category?: string;
  token?: string;
  caller?: string;
  target?: string;
  tool?: string;
  reason?: string;
  [key: string]: unknown;
}

/** Response of `redaction.policy_status`. */
export interface RedactionPolicyStatus {
  config_enabled: boolean;
  vault_ttl_hours: number;
  purge_after_expire_days: number;
  rule_count: number;
  override_active: boolean;
  /** Non-null when redaction failed to start (present on both the live and
   *  the manager-absent response shapes). */
  poisoned: RedactionPoison | null;
}

/** Response of `redaction.override_status`. `record` carries the operator +
 *  reason when a force-reveal override is active. */
export interface RedactionOverrideStatus {
  active: boolean;
  banner: string | null;
  record: {
    started_at: string;
    operator: string;
    channels: string[];
    reason: string;
  } | null;
}

// ── EVO: evolution-event audit query (`audit.evolution_query`) ──────

/** One evolution event from `audit.evolution_query`. `event_type` and
 *  `outcome` are stringified enum labels; `metadata` is an open object. */
export interface EvolutionEvent {
  timestamp: string;
  event_type: string;
  agent_id: string | null;
  skill_id: string | null;
  generation: number | null;
  outcome: string;
  trigger_signal: string | null;
  metadata: Record<string, unknown>;
}

/** Filters accepted by `audit.evolution_query`. All optional. */
export interface EvolutionQueryFilter {
  agent_id?: string;
  event_type?: string;
  outcome?: string;
  skill_id?: string;
  since?: string;
  until?: string;
  limit?: number;
  offset?: number;
}

/** Response of `audit.evolution_query`. */
export interface EvolutionQueryResult {
  events: EvolutionEvent[];
  total: number;
  limit: number;
  offset: number;
}

// ── TOOLS: platform tool catalog (`tools.catalog`) ─────────────────

/** One entry in the global `tools.catalog` — a platform-wide capability
 *  available to agents. Not per-agent. */
export interface ToolCatalogEntry {
  name: string;
  description: string;
}

/** One entry in the built-in tool catalog (`tools.builtin_catalog`) — a
 *  concrete tool an agent can be granted/denied via `[capabilities]
 *  allowed_tools` / `denied_tools`. Sourced from `duduclaw_core::tool_catalog`,
 *  the single source of truth that mirrors `mcp_auth::tool_requires_scope`. */
export interface BuiltinToolEntry {
  /** Bare tool name, e.g. `office_script` or `Bash`. */
  name: string;
  /** The exact string to add to the allow/deny list. MCP tools are
   *  `mcp__duduclaw__<name>`; native Claude tools use the bare name. */
  qualified: string;
  description: string;
  /** MCP scope Display form (e.g. `skill:execute`), or `''` for native tools. */
  scope: string;
  /** UI grouping category (`channel` / `memory` / `wiki` / `office` / ...). */
  category: string;
  /** `mcp` for DuDuClaw MCP tools, `claude` for native Claude Code tools. */
  kind: string;
  /** T5 (2026-09-29): a deprecated alias of a merged entry point. Still
   *  callable and still in `tools/list`, but the picker must not offer it as a
   *  new choice — it only stays visible when already selected. The aliases were removed in
   *  v1.69.0, so no row carries this flag now; see `docs/guides/deprecations.md`. */
  deprecated?: boolean;
  /** 2026-10 — side-effect class the action rules match on. */
  effect?: ToolEffect;
}

export interface BuiltinCompanyState {
  google_workspace: boolean;
  github: boolean;
}

export interface ThirdPartyPermissionRow {
  server: string;
  tool: string | null;
  description: string;
  upstream_read_only_claim: boolean;
  effect: ToolEffect | null;
  verdict: ActionVerdict;
  reason: 'company_disabled' | 'company_unreadable' | 'fingerprint' | 'rule_tool_exact' | 'rule_tool_wildcard' | 'rule_effect' | 'default_ask' | 'none';
  editable_use: boolean;
  editable_ask: boolean;
  default_policy: 'legacy' | 'allow' | 'ask_all';
  seen_at: string | null;
  seen_by: 'agent' | 'company';
  placeholder: boolean;
}

export interface ThirdPartyPermissionRows {
  rows: ThirdPartyPermissionRow[];
  builtin_company_state: BuiltinCompanyState;
}

// ── SKS: global [skill_synthesis] auto-run (W19-P1) ─────────────

/** Skill-synthesis auto-run scheduler config from `skill_synthesis.get`. */
export interface SkillSynthesisConfig {
  /** Master switch — when false the scheduler never runs the pipeline. */
  auto_run: boolean;
  /** When true, score+log only (no Skill Bank writes). */
  dry_run: boolean;
  /** Interval between runs, in hours (>= 1). */
  interval_hours: number;
  /** Days of EvolutionEvents JSONL scanned per run (1-30). */
  lookback_days: number;
  /** Owner of synthesized skills; empty string = fall back to default_agent. */
  target_agent: string;
}

/** Partial update payload for `skill_synthesis.update`. */
export type SkillSynthesisUpdate = Partial<SkillSynthesisConfig>;

// ── MK: MCP API keys ────────────────────────────────────────────

export interface McpOAuthGrant {
  id: string;
  client_name: string;
  scopes: string[];
  issued_unix: number;
  last_used_unix: number | null;
}

/** RM-134: lifecycle state of a dashboard MCP key. */
export type McpKeyStatus = 'active' | 'disabled' | 'expired';

/** One key from `mcp_keys.list` (hashed store). Neither the key nor its
 *  digest is ever returned — only on the one-time `mcp_keys.create` response
 *  does the plaintext appear. Managed by `id`. */
export interface McpKeyEntry {
  id: string;
  name: string;
  /** `ddc_<env>_…<last 4>` — enough to recognise a key, never to use it. */
  hint: string;
  client_id: string;
  /** A key issued by client id is external; an AI employee's own key (and a
   *  migrated key) may be internal. */
  is_external: boolean;
  /** The client id is an AI employee. */
  employee_key: boolean;
  /** The employee (directory id) an AI employee's own key is bound to —
   *  fixed at creation. `null` for every other key. */
  agent_binding?: string | null;
  /** `live` | `employee_missing` | `employee_deleted` | `employee_unreadable`
   *  | `binding_invalid` | `employee_recreated` (the employee's folder is
   *  younger than the key: a later employee with the same id); `null` for an
   *  unbound key. */
  binding_status?: string | null;
  /** The bound employee no longer exists (removed, renamed, deleted or
   *  re-created under the same id): the key no longer works on the HTTP MCP
   *  server. A deleted employee's keys are revoked for good. */
  employee_missing?: boolean;
  /** `scopes_not_allowed_for_employee_key`: a migrated key of an AI employee
   *  whose scopes a per-employee key may not carry (e.g. `admin`); it was
   *  left unbound and must be re-issued. `null` otherwise. */
  needs_reissue?: string | null;
  scopes: string[];
  /** Stored scopes that never take effect for this external key (e.g. a
   *  migrated key that carried `odoo:read`). */
  ineffective_scopes: string[];
  created_by: string | null;
  created_by_name: string | null;
  created_at: string;
  /** `null` = no expiry. */
  expires_at: string | null;
  days_left: number | null;
  /** From the separate usage file (display only), read when listing. */
  last_used_at: string | null;
  disabled_at: string | null;
  disabled_by: string | null;
  disabled_by_name: string | null;
  status: McpKeyStatus;
  /** Active and expiring within 7 days. */
  expiring_soon: boolean;
  /** Moved from `config.toml [mcp_keys]` at upgrade. */
  migrated: boolean;
  expiry_reviewed: boolean;
}

export interface McpKeyListResult {
  keys: McpKeyEntry[];
  /** One-time "review the expiry of migrated keys" hint. */
  migration_hint: boolean;
  /** `[mcp_keys]` entries still waiting to be moved (accepted meanwhile). */
  legacy_pending: number;
  /** Display hints (`ddc_<env>_…<last 4>`) of `[mcp_keys]` entries the key
   *  store does not know: ignored, never authenticate. */
  ignored_legacy_entries: string[];
  /** The scopes an external integration key may carry (backend's list). */
  effective_scopes: string[];
  /** The scopes an AI employee's own (internal, per-agent) key may carry —
   *  never `admin`. */
  employee_key_scopes: string[];
  expiry_presets_days: number[];
}

/** The Admin's expiry choice. `never` requires the risk-notice confirmation. */
export type McpKeyExpiry =
  | { kind: 'days'; days: 30 | 90 | 365 }
  | { kind: 'date'; at: string }
  | { kind: 'never'; confirm: true };

export interface McpKeyCreateResult {
  success: boolean;
  /** Cleartext key — shown exactly once, never recoverable afterward. */
  key: string;
  key_info: McpKeyEntry;
  message: string;
}

// ── RM-064: read-only status credentials (external work-status query) ──

/** One `ddc_status_…` credential as listed. Never carries the secret. */
export type MemberKeyScope = 'tasks:read' | 'agents:status' | 'odoo:read' | 'odoo:write';
export interface MemberKeyPermissions {
  include_conversations: boolean;
  mcp_scopes: MemberKeyScope[];
}
export interface MemberKeyPolicy {
  allow_conversation_content: boolean;
  allow_mcp_scopes: MemberKeyScope[];
}
export type MemberKeyPolicyResult = ({ readable: true; enabled: boolean;
  available_mcp_scopes: MemberKeyScope[]; risk: { conversation: string; mcp_scopes: string };
} & MemberKeyPolicy) | { readable: false; message: string };
export type MemberKeyPolicyUpdate = Partial<MemberKeyPolicy> & { acknowledge_risk?: boolean };

export interface MemberKeyInfo extends MemberKeyPermissions {
  conversations_migrated: boolean;
  id: string;
  name: string;
  created_at: string;
  expires_at: string;
  last_used_at: string | null;
  revoked_at: string | null;
  active: boolean;
  user_id?: string;
  user_email?: string | null;
}
export interface MemberKeyCreated { key: MemberKeyInfo; secret: string }

export interface StatusTokenInfo {
  id: string;
  name: string;
  created_at: string;
  last_used_at: string | null;
  revoked_at: string | null;
  active: boolean;
}

/** `status_tokens.admin_list` row: the credential plus its owner. */
export interface StatusTokenAdminEntry extends StatusTokenInfo {
  user_id: string;
  /** `null` when the owner account no longer exists. */
  user_email: string | null;
  user_display_name: string | null;
}

export interface StatusTokenListResult {
  /** `[external_status] enabled`; while false, creation is refused and every
   *  credential is refused by the endpoint (existing ones are kept). */
  enabled: boolean;
  max_active: number;
  /** Path of the only endpoint the credential can call. */
  endpoint_path: string;
  tokens: StatusTokenInfo[];
}

export interface StatusTokenCreateResult {
  /** `ddc_status_…` — shown exactly once, never recoverable afterward. */
  secret: string;
  token: StatusTokenInfo;
  endpoint_path: string;
}

/** Stable `error.code` values of the status-credential RPCs. */
export type StatusTokenErrorCode =
  | 'external_status_disabled'
  | 'status_token_invalid_name'
  | 'status_token_limit_reached'
  | 'status_token_account_inactive'
  | 'status_token_not_found'
  | 'status_token_unavailable';

/** Body of `GET /api/v1/status/employees` (called by the external system,
 *  not by the dashboard — typed here for the account-page design). */
export interface ExternalEmployeeStatus {
  agent_id: string;
  display_name: string;
  /** todo + pending + in_progress + revising tasks. */
  in_progress: number;
  /** review + needs_human + pending_approval tasks, plus pending approvals. */
  awaiting_confirmation: number;
  done_today: number;
  done_7d: number;
  /** Title is masked and at most 60 characters. */
  latest_done: { title: string; completed_at: string } | null;
}

export interface ExternalStatusResponse {
  generated_at: string;
  employees: ExternalEmployeeStatus[];
}

/** An MCP scope wire string. RM-157: the key-creation picker no longer
 *  carries its own list — it renders `effective_scopes` (and, for an AI
 *  employee's Google key, `employee_key_scopes`) from `mcp_keys.list`, the
 *  backend's single source (`duduclaw_core::mcp_scopes`). Every scope keeps
 *  a translated `mcpKeys.scopeDesc.*` description (pinned by
 *  `McpKeysPage.test.tsx`). */
export type McpScope = string;

// ── COST: cache-efficiency telemetry (`cost.*`) ─────────────────

/** 200K-token price-cliff analysis from `cost.summary`. `warning` trips when
 *  requests are approaching / crossing the input-token threshold. */
export interface CostPriceCliff {
  threshold_input_tokens: number;
  requests_near_cliff: number;
  max_input_tokens: number;
  warning: boolean;
}

/** Response of `cost.summary`. `available:false` = telemetry not initialized;
 *  all numeric fields are then absent. Cost fields are in cents. */
export interface CostSummary {
  available: boolean;
  period?: string;
  total_requests?: number;
  total_input_tokens?: number;
  total_cache_read_tokens?: number;
  total_cache_creation_tokens?: number;
  total_output_tokens?: number;
  /** 0.0–1.0 mean cache efficiency. */
  avg_cache_efficiency?: number;
  /** 0.0–1.0 overall cache hit rate. */
  cache_hit_rate?: number;
  total_cost_millicents?: number;
  total_cache_savings_millicents?: number;
  price_cliff?: CostPriceCliff;
}

export type CacheHealth = 'healthy' | 'normal' | 'degraded';

export interface CostAgentRow {
  agent_id: string;
  cache_health: CacheHealth;
  total_requests: number;
  total_input_tokens?: number;
  total_cache_read_tokens?: number;
  total_cache_creation_tokens?: number;
  total_output_tokens?: number;
  avg_cache_efficiency: number;
  total_cost_millicents: number;
  total_cache_savings_millicents: number;
}

export interface CostAgentsResult {
  available: boolean;
  agents: CostAgentRow[];
}

export interface CostRecentRow {
  agent_id: string;
  request_type: string;
  model: string;
  input_tokens: number;
  cache_read_tokens: number;
  cache_creation_tokens?: number;
  output_tokens?: number;
  /** 0.0–1.0. */
  cache_efficiency: number;
  cost_millicents: number;
  cache_savings_millicents: number;
  created_at: string;
}

export interface DepartmentCostTotals {
  total_requests: number;
  total_input_tokens: number;
  total_output_tokens: number;
  total_cost_millicents: number;
  total_cache_savings_millicents: number;
  avg_cache_efficiency: number;
}

export interface DepartmentCostSummary {
  available: boolean;
  department: string;
  days: number;
  agents: (DepartmentCostTotals & { agent_id: string; display_name: string })[];
  totals: DepartmentCostTotals;
}

export interface CostRecentResult {
  available: boolean;
  records: CostRecentRow[];
}

// ── NOTIFY: notification governance action-rate telemetry (`notify.stats`, W2-4/W2-8) ──

/** One notification type's scorecard over the queried window (`notify_stats.rs`
 *  `NotifyTypeStat`). `notify_type` is a free-form `<family>.<what>` bucket
 *  (e.g. `decision.approval`, `evolution.stagnation`) — there is no fixed
 *  enum, new subsystems add new buckets over time. */
export interface NotifyTypeStat {
  type: string;
  /** Distinct pushes in the window. */
  pushed: number;
  /** Pushes that carried something to press — 0 for a plain FYI line, which
   *  by definition has nothing to act on. */
  actionable: number;
  /** Actionable pushes a person actually settled. */
  acted: number;
  /** `acted / actionable`, 0.0–1.0 (0 when nothing was actionable). */
  action_rate: number;
  /** The SRE 50% rule (P4-5): enough actionable samples (`min_sample`) AND
   *  fewer than half acted on. Never `true` for an all-FYI type — see
   *  `actionable`. */
  broken: boolean;
}

export interface NotifyStatsResponse {
  days: number;
  /** The action-rate threshold below which a type is flagged `broken` (0.5). */
  broken_threshold: number;
  /** Minimum actionable-push sample size before `broken` can ever be `true`. */
  min_sample: number;
  types: NotifyTypeStat[];
}

// ── MEM: temporal history / supersession chain (`memory.history/at`) ──

/** One version in a fact's supersession chain (`memory.history`). */
export interface MemoryChainEntry {
  id: string;
  content: string;
  valid_from: string | null;
  valid_until: string | null;
  superseded_by: string | null;
  supersedes: string | null;
  confidence: number | null;
  is_current: boolean;
}

/** Response of `memory.history`. An empty `chain` = no recorded history. */
export interface MemoryHistoryResult {
  subject: string;
  predicate: string;
  current_id: string | null;
  chain: MemoryChainEntry[];
}

/** A point-in-time record from `memory.at`. A miss is `found:false`. */
export interface MemoryAtRecord {
  id: string;
  content: string;
  valid_from: string | null;
  valid_until: string | null;
  [key: string]: unknown;
}

export interface MemoryAtResult {
  found: boolean;
  record?: MemoryAtRecord;
}

/** Selector for `memory.history` — either a fact key (subject+predicate) or a
 *  specific memory id. */
export interface MemoryHistoryQuery {
  subject?: string;
  predicate?: string;
  memory_id?: string;
}

// ── D6: SPO knowledge-graph curation (`memory.graph` / `memory.invalidate_origin`) ──

/** One entity node in the exported SPO graph. `degree` = incident valid edges. */
export interface MemoryGraphNode {
  entity: string;
  degree: number;
}

/** One labelled edge (SPO triple) with provenance for the curation viewer. */
export interface MemoryGraphEdge {
  subject: string;
  predicate: string | null;
  object: string | null;
  memory_id: string;
  /** Source-confidence tier (0–1) driving the node/edge colour. */
  origin_trust: number;
  /** Held for human review (excluded from retrieval until released). */
  quarantined: boolean;
}

/** Response of `memory.graph`. `truncated` = the newest-first cut kicked in. */
export interface MemoryGraphResult {
  nodes: MemoryGraphNode[];
  edges: MemoryGraphEdge[];
  truncated: boolean;
}

// ── ODO: per-agent Odoo credential override (`odoo.agent_config_*`) ──

/** Response of `odoo.agent_config_get`. `configured:false` = no override, the
 *  agent inherits the global config. `api_key`/`password` are never returned in
 *  cleartext — only the `*_set` booleans plus a masked placeholder. */
export type OdooPermissionOverride = 'inherit' | 'engine' | 'read_only';
export interface OdooAgentAccessSet {
  agent_id: string;
  permission_override?: OdooPermissionOverride;
  act_as_requester?: boolean;
  acknowledge_risk: boolean;
}
export interface OdooAgentAccessResult {
  success: boolean;
  agent_id: string;
  permission_override: OdooPermissionOverride;
  act_as_requester: boolean;
  hot_reloaded: boolean;
}

export interface OdooAgentConfig {
  permission_override: OdooPermissionOverride;
  act_as_requester: boolean;
  effective_unblock_models: string[];
  unblock_inherited: boolean;
  effective_blocked_models: string[];
  agent_id: string;
  configured: boolean;
  profile?: string;
  url?: string;
  db?: string;
  username?: string;
  allowed_models: string[];
  /** Absent/null inherits the global list; [] explicitly unblocks nothing. */
  unblock_models?: string[] | null;
  allowed_actions: string[];
  company_ids: number[];
  api_key_set: boolean;
  /** Masked placeholder ("***set***") when a key is stored, else absent. */
  api_key?: string;
  password_set: boolean;
}

/** Partial update payload for `odoo.agent_config_set`. `api_key`/`password`
 *  are write-only: send a new value to set, `''` to clear, omit to keep.
 *  Sending back the masked placeholder is rejected server-side (no-op). */
export interface OdooAgentConfigSet {
  agent_id: string;
  url?: string;
  db?: string;
  user?: string;
  api_key?: string;
  password?: string;
  profile?: string;
  allowed_models?: string[];
  unblock_models?: string[];
  allowed_actions?: string[];
  company_ids?: number[];
}

export interface OdooAgentConfigSetResult {
  success: boolean;
  changes: string[];
  hot_reloaded: boolean;
}

// ── KS: KILLSWITCH.toml ─────────────────────────────────────────

export interface KillswitchTriggers {
  max_replies_per_minute: number;
  max_consecutive_errors: number;
  error_rate_threshold: number;
  cost_limit_usd: number;
}

export interface KillswitchCircuitBreaker {
  frequency_window_secs: number;
  frequency_max_replies: number;
  similarity_threshold: number;
  token_explosion_multiplier: number;
  cooldown_secs: number;
  half_open_allow_count: number;
  /** Long window of the hard loop limit (seconds). */
  hard_window_secs: number;
  /** Messages per conversation in that window that trip the breaker. */
  hard_max_messages: number;
}

export interface KillswitchFailsafe {
  l1_auto_recover_secs: number;
  l2_auto_recover_secs: number;
  l3_auto_recover_secs: number;
  default_restricted_reply: string;
  default_halted_reply: string;
}

export interface KillswitchSafetyWords {
  stop: string[];
  stop_all: string[];
  resume: string[];
  status: string[];
}

export interface KillswitchDefensivePrompt {
  enabled: boolean;
  languages: string[];
}

export interface KillswitchConfig {
  triggers: KillswitchTriggers;
  circuit_breaker: KillswitchCircuitBreaker;
  failsafe: KillswitchFailsafe;
  safety_words: KillswitchSafetyWords;
  defensive_prompt: KillswitchDefensivePrompt;
  /** v1.68: which triggers are actually present in KILLSWITCH.toml (and so
   *  enforced). The `triggers` values are display defaults for the rest.
   *  Absent on older gateways (which enforced none of them). */
  triggers_enforced?: Partial<Record<keyof KillswitchTriggers, boolean>>;
}

export interface KillswitchUpdate {
  /** v1.68: send only the triggers to arm or change; `null` asks to remove one. */
  triggers?: Partial<{ [K in keyof KillswitchTriggers]: number | null }>;
  circuit_breaker?: Partial<KillswitchCircuitBreaker>;
  failsafe?: Partial<KillswitchFailsafe>;
  safety_words?: Partial<KillswitchSafetyWords>;
  defensive_prompt?: Partial<KillswitchDefensivePrompt>;
}

// ── SCP: wiki namespace policy (.scope.toml) ────────────────────

export type WikiScopeMode = 'agent_writable' | 'read_only' | 'operator_only';

export interface WikiScopeNamespace {
  namespace: string;
  mode: WikiScopeMode;
  /** Required (non-empty) when mode === 'read_only'. */
  synced_from: string | null;
}

// ── APR: HITL approval center (WP14-T14.7) ─────────────────────

/** Known approval kinds. Unknown kinds are surfaced verbatim as a fallback. */
export type ApprovalKind =
  | 'admin_ai_settings'
  | 'browser_action'
  | 'tool_call'
  | 'skill_activation'
  | 'strategic_plan'
  | 'agent_hire'
  | 'wiki_ingest'
  | (string & {});

/** D1/D2: the ActionGuard judge's forward-simulation narrative — "what will
 *  the world look like after this call runs", predicted before the decision
 *  is made. Only present for approval kinds that ran that judge (the
 *  overwhelming majority never do); absent/`null` means "no prediction was
 *  made", not "nothing will happen". */
export interface ApprovalSimulation {
  world_state_change: string;
  risk_points: string[];
}

/** Sanitized owner projection returned by me.approvals.get. */
export interface OwnerApprovalCard {
  standing_offer?: StandingSendOffer | null;
  id: string;
  agent_id: string;
  summary: string;
  status: string;
  expires_at: string;
  display: Record<string, string | string[] | Array<{ name: string; size: number | null }> | Array<{ label: string; value: string }>>;
  invalidated_reason?: string | null;
  answer?: string | null;
  digest: string;
  decided_by_display?: string | null;
  decided_at?: string | null;
}

export interface ApprovalItem {
  /** Digest of the decision payload; absent on older gateways. */
  digest?: string | null;
  request_kind?: 'approval' | 'question' | 'invalid';
  status?: 'pending' | 'approved' | 'denied' | 'expired' | 'answered' | 'invalidated';
  answer?: unknown;
  invalidated_reason?: string | null;
  /** Server-formatted decision attribution, omitted when not visible. */
  decided_by_display?: string | null;
  decided_at?: string | null;
  /** Sanitized server text; only used for admin AI settings receipts. */
  execution_result?: {
    outcome: 'complete' | 'partial' | 'voided';
    reason: string | null;
    completed: number | null;
    not_executed: number | null;
    message: string | null;
    items: Array<{ seq: number | null; result: string | null; error: string | null }>;
  } | null;
  id: string;
  agent_id: string;
  kind: ApprovalKind;
  summary: string;
  /** Opaque request payload — shape varies by kind. */
  payload: unknown;
  created_at: string;
  ttl_seconds: number;
  /** Unix epoch (seconds) this approval auto-denies at (`created_at +
   *  ttl_seconds`, computed server-side). `null` on an unparseable
   *  `created_at` — treat as "no countdown available", not "never expires". */
  expires_at?: number | null;
  /** Absent on older/other approval kinds — render nothing, not a placeholder. */
  simulation?: ApprovalSimulation | null;
  // ── W2-3 reverse handoff (E8) ─────────────────────────────
  /** The channel this approval's decision card was pushed to, when known. */
  channel?: string | null;
  /** Server-resolved "open in `channel`" URL, or `null` when nothing could
   *  be constructed for this platform (never a raw chat/message id — see
   *  `channel_link.rs`). Render the button ONLY when this is a non-empty
   *  string. */
  channel_link?: string | null;
  // ── F1b: bound-card authority ─────────────────────────────
  /** Whether the viewer may decide this card (fresh role, employee
   *  access, run audience; Admin for activations). Binding and answer
   *  are omitted when false. */
  may_decide?: boolean;
  /** Decided in the dashboard only; channel presses never decide it. */
  decided_in_dashboard_only?: boolean;
  /** The verified turn requester may decide this mail in its original conversation. */
  mail_requester_approval_eligible?: boolean;
  /** Activation submitted by the viewer (self-approval is allowed, shown). */
  submitter_is_viewer?: boolean;
  /** Activation card facts; null unless the viewer may decide. */
  workflow_activation?: {
    workflow_id?: string;
    revision?: number;
    effect_targets?: Array<{ step_id: string; tool: string; param: string | null; target: string | null }>;
    submitted_by?: string | null;
    /** U8: when the activation stops on its own once approved. */
    expires_at?: string | null;
    pricing?: { money_limits_effective: boolean; limits?: { max_runs_per_month: number; max_steps_per_run: number; max_reads_per_run: number; max_effects_per_run: number } } | null;
  } | null;
}

// ── BUD: budget incident console (WP14-T14.6) ──────────────────

export interface BudgetIncident {
  ts: string;
  agent_id: string;
  event: string;
  scope: string;
  spent_cents: number;
  cap_cents: number;
}

export interface BudgetByAgent {
  agent_id: string;
  open_events: number;
}

// ── LB: skill leaderboard (WP10-T10.1) ─────────────────────────

export interface SkillLeaderboardEntry {
  skill: string;
  display_name: string;
  estimated_minutes_saved: number;
  scope: string;
  owner: string;
}

// ── MIG: painless migration wizard (migrate.scan / migrate.apply) ──────────

/** Source platforms the migration wizard can import from. */
export type MigratePlatform = 'openclaw' | 'hermes' | 'paperclip';

/** Per-item outcome of a migration scan/apply. Reported honestly — SKIPPED and
 *  CONFLICT carry a reason and are never smoothed over in the UI. */
export type MigrateItemStatus = 'imported' | 'partial' | 'skipped' | 'conflict';

/** Overall verdict aggregating every item's status. */
export type MigrateVerdict = 'COMPLETE' | 'DEGRADED' | 'PARTIAL';

export interface MigrateItem {
  /** Item category, e.g. `agent`, `channel_token`, `skill`, `cron`, `model`. */
  kind: string;
  name: string;
  status: MigrateItemStatus;
  /** Why the item was skipped / partially imported / in conflict. Null when clean. */
  reason: string | null;
}

export interface MigrateSummary {
  imported: number;
  partial: number;
  skipped: number;
  conflict: number;
}

/** Result shape shared by `migrate.scan` (dry_run:true) and `migrate.apply`
 *  (dry_run:false, report_path populated). */
export interface MigrateResult {
  profile_preview?: AgentProfilePreview[];
  profile_confirmation?: string;
  platform: MigratePlatform;
  source: string;
  dry_run: boolean;
  items: MigrateItem[];
  summary: MigrateSummary;
  verdict: MigrateVerdict;
  notes: string[];
  /** Absolute path of the written report — only present after a real apply. */
  report_path: string | null;
}

/** Immutable software attribution returned by about.get. */
export interface SoftwareVendor { name_zh: string; name_en: string; url: string; }
export interface AboutResponse {
  vendor: SoftwareVendor;
  product_name: string;
  brand?: DistributorBrand | null;
  brand_revision?: string;
  version: string;
  tier: string;
  /**
   * Sanitized distributor-information HTML from a signed runtime document
   * or a distributor build, independent of license tier. Render only through DistributorNoticeCard
   * (sandboxed iframe), never into the dashboard DOM.
   */
  distributor_notice?: string;
}

// ── Distributor license management (owner-only) ──

/** A distributor account (owner bookkeeping). */
export interface DistributorProfile {
  id: string;
  name: string;
  contact: string;
  note: string;
  status: string;
  created_at: string;
  updated_at: string;
  /** Licenses issued to this distributor — populated by `distributor.list`. */
  licenses?: IssuedLicense[];
}

/** A license issued to a distributor. `license_blob` is only returned on issue. */
export interface IssuedLicense {
  id: string;
  distributor_id: string;
  subscription_id: string;
  customer_id: string;
  tier: string;
  machine_fingerprint: string;
  issued_at: string;
  expires_at: string;
  status: 'active' | 'revoked';
  revoked_at?: string | null;
  license_blob?: string;
  /** RFC3339 of the last successful control-plane refresh (P2 phone-home).
   *  `null`/absent until the distributor instance phones home at least once. */
  last_refresh_at?: string | null;
}

/** Aggregate counters shown on the distributor console. Rendered defensively
 *  (`?? 0`) since the exact backend field set may extend over time. */
export interface DistributorStats {
  total_distributors?: number;
  active_distributors?: number;
  total_licenses?: number;
  active_licenses?: number;
  revoked_licenses?: number;
}

export interface DistributorInput {
  name: string;
  contact?: string;
  note?: string;
}

export interface DistributorPatch {
  name?: string;
  contact?: string;
  note?: string;
  status?: string;
}

// API namespace
// ── WebChat session history (WP3 — resume past conversations) ───────────────

// ── Google credential paths (service account / Apps Script bridge) ────────

/** One configured-or-not credential section, plus its parse error if broken. */
export interface GoogleCredentialSection {
  configured: boolean;
  /** Present only for the service-account section. */
  key_file?: string;
  /** Present only for the service-account section. */
  subject?: string;
  /** Present only for the Apps Script section. */
  url?: string;
  /** Non-empty when the section exists but cannot be used. */
  error: string;
}

export interface GoogleServiceProbe {
  service: string;
  ok: boolean;
  verified: boolean;
  reason: string;
  enable_url?: string | null;
}

export interface GoogleCredentialsStatus {
  chat_read?: boolean;
  chat_send?: boolean;
  /** `config.toml [google] chat_identity_from_account` (RM-152, default off). */
  chat_identity_from_account?: boolean;
  /** `config.toml [integrations] google_workspace` — the master gate. */
  integration_enabled: boolean;
  /** Which path a real tool call would take right now. */
  effective: 'direct' | 'oauth' | 'service_account' | 'apps_script' | 'none';
  service_account: GoogleCredentialSection;
  apps_script: GoogleCredentialSection;
  /** Scope list to hand a Workspace admin for delegation. */
  required_scopes: string[];
}

// ── Per-employee Google identity (B2a) ──
// Which Google account each AI employee acts as. Never carries a key or a
// token: the delegation key is sealed in the gateway.
export type GoogleIdentityKind = 'home' | 'none' | 'external' | 'delegate_owner' | 'delegate' | 'owner' | 'user' | 'invalid';
export interface AgentGoogleIdentity {
  external_server?: string | null;
  agent_id: string;
  kind: GoogleIdentityKind;
  identity?: string | null;
  selected_person?: { user_id: string; name: string; login_email: string } | null;
  owners?: { user_id: string; name: string; email: string; is_primary: boolean }[] | null;
  bound_people?: { user_id: string; name: string; email: string }[] | null;
  allowed_channels?: string[] | null;
  /** The colleague's address for `delegate`. */
  email: string | null;
  /** The employee's `agent.toml` names an identity (vs the home default). */
  explicit: boolean;
  fallback: 'none' | 'home';
  requesters: 'bound_people' | 'owner_only' | 'anyone';
  /** `ready` means locally configured, not a successful unseal or Google probe. */
  state: 'home' | 'none' | 'external' | 'ready' | 'blocked' | 'configured' | 'needs_reconnect' | 'not_connected' | 'awaiting_consent' | 'consent_declined' | 'person_inactive' | 'no_owner' | 'ambiguous_owner';
  /** zh-TW reason when blocked. */
  message: string;
  /** Protected mode only: the D-5 standing of a tenant-source subject (`null` elsewhere). */
  tenant_subject?: GoogleTenantSubjectNotice | null;
}
/** SR4 round 3: the account an Admin attests a delegate subject belongs to. */
export interface GoogleTenantSubjectHolder {
  user_id: string;
  name: string;
  /** Account creation time (RFC 3339). */
  created_at: string;
  /** The account set this address as its own login email itself. */
  email_self_set: boolean;
}
export interface GoogleTenantSubjectNotice {
  state:
    | 'service_mailbox'
    | 'service_mailbox_conflict'
    | 'attested_person'
    | 'attestation_required'
    | 'ambiguous'
    | 'person_inactive'
    | 'not_admissible'
    | 'users_unavailable'
    | 'unavailable'
    | 'refused';
  /** zh-TW explanation. */
  message: string;
  subject?: string;
  kind?: 'delegate' | 'service_account';
  /** Present for `attestation_required` / `attested_person`. */
  holder?: GoogleTenantSubjectHolder;
}
/** `google.delegation.attest_subject` (Admin + step-up). */
export interface GoogleAttestSubjectInput {
  agent_id: string;
  subject: string;
  /** The holder shown to the Admin (`tenant_subject.holder.user_id`). */
  user_id: string;
  /** Required when `holder.email_self_set`. */
  acknowledge_self_set: boolean;
}
export interface GoogleDelegationKeyInfo {
  client_email: string;
  client_id: string | null;
  imported_at: string;
  key_id: string;
}
export interface GoogleDelegationStatus {
  step_up?: ProtectedStepUpState;
  protection: CredentialProtectionStatus;
  key: GoogleDelegationKeyInfo | null;
  key_error: string | null;
  settings: { default_identity: 'home' | 'none'; allowed_subject_domains: string[]; allowed_domains?: string[] } | null;
  settings_error: string | null;
  /** The home service account's subject (the default allowed domain). */
  home_subject: string | null;
  required_scopes: string[];
  admin_console_path: string;
  agents: AgentGoogleIdentity[];
  personal_connections?: { owner_id: string; account_email: string; status: 'connected' | 'needs_reconnect' | 'suspended' }[] | null;
}
export type DriveWriteAction = 'create' | 'modify' | 'move' | 'trash';
export type DriveWriteApproval = 'none' | 'member' | 'member_and_admin';
export interface DriveWriteForm {
  expected_hash: string;
  create: boolean;
  modify: boolean;
  move: boolean;
  trash: boolean;
  approval: Record<DriveWriteAction, DriveWriteApproval>;
  folders: string[];
}
export interface DriveWriteStatus {
  hash: string;
  configured: Record<DriveWriteAction, boolean>;
  effective: Record<DriveWriteAction, boolean>;
  approval: Record<DriveWriteAction, DriveWriteApproval>;
  folders: { id: string; name: string; kind: 'folder' | 'shared_drive' | 'unverified' }[];
  ack: { by_email: string; by_role: string; at: string } | null;
  integration_enabled: boolean;
  folder_list_empty_note: boolean;
  write_connections: { connected: number } | null;
  write_store_unreadable: boolean;
  home_write: { route_oauth: boolean; connected: boolean; status: string; account_email: string | null };
  identity_routes: unknown[];
}

export interface GoogleIdentityTestStep {
  id: string;
  label: string;
  ok: boolean;
  detail: string;
}

// ── v1.81 F5 part A: protected-mode admin page (`pages/protected/`) ──────────
// Wire shapes of the gateway-owned isolation RPCs
// (`handlers/isolation_employee_rpc.rs`, `handlers/isolation_connectors_rpc.rs`).
// Every mutation needs the five-minute dashboard step-up and the session-bound
// CSRF token the list RPCs return (`[u8; 32]` → a JSON number array). No
// response carries a secret, a tenant id or an email.
export interface ProtectedStepUpState {
  step_up_valid: boolean;
  csrf_token: number[] | null;
  mfa_enrolled: boolean;
}
export type ProtectedBinding = { type: 'personal'; owner_user_id: string } | { type: 'shared' };
export interface ProtectedEmployee {
  label: string;
  /** 32 lowercase hex chars; the immutable employee id. */
  employee_id: string;
  binding: ProtectedBinding;
  disabled: boolean;
}
export type ProtectedRequestStatus = 'pending' | 'applying' | 'applied' | 'failed' | 'rejected' | 'expired';
export interface ProtectedEmployeeRequest {
  request_id: string;
  label: string;
  display_name: string;
  created_at: string;
  status: ProtectedRequestStatus;
  /** `requested`: waiting for an admin to prepare it; `proposed`: on the approval card. */
  stage: 'requested' | 'proposed';
  owner_user_id: string;
}
export interface ProtectedEmployeeList extends ProtectedStepUpState {
  employees: ProtectedEmployee[];
  requests: ProtectedEmployeeRequest[];
}
export interface ProtectedProposeInput {
  label: string;
  display_name?: string;
  binding_kind: 'personal' | 'shared';
  /** Personal proposals only; creates and assigns a new exempt avatar. */
  as_avatar?: boolean;
  owner_id?: string;
  request_id?: string;
}
export interface ProtectedProposeResult {
  request_id: string;
  revision: number;
  label: string;
  status: ProtectedRequestStatus;
  approval_required: boolean;
  agent_created?: boolean;
}
export interface ProtectedTombstoneResult {
  label: string;
  tombstoned: boolean;
  readback_required: boolean;
  /** `sealed` | `oversize` | `invalid` | `absent` | `pending`. */
  seal: string;
  routes_revoked: number;
  pending_fences: string[];
  runs_stopped: boolean;
}
export type ProtectedConnectorKind = 'personal' | 'shared_tenant' | 'shared_home';
export interface ProtectedConnectorRoute {
  account: string;
  label: string;
  provider: string;
  kind: ProtectedConnectorKind;
  binding: ProtectedBinding;
  generation: number;
  active: boolean;
}
export interface ProtectedConnectorList extends ProtectedStepUpState {
  routes: ProtectedConnectorRoute[];
  next: string | null;
}
/** Reference-only details: there is no field for a token, password or URL. */
export interface ProtectedConnectorDetails {
  employee: string;
  source?: string;
  credential?: string;
  channel?: string;
  scope?: string;
  status_label?: string;
  token_ref?: 'none' | 'home' | 'agent';
  extra_id?: string;
}
export interface ProtectedConnectorProvisionInput {
  provider: string;
  kind: ProtectedConnectorKind;
  binding: 'personal' | 'shared';
  owner_user_id?: string;
  label: string;
  details?: ProtectedConnectorDetails;
}
export interface ProtectedImportResult {
  staged: number;
  unchanged: number;
  closed: number;
  unproven_personal: number;
  approval_required: boolean;
}
/** The tenant-source part of `google.delegation.get` (E4 settings included). */
export interface ProtectedTenantSourceView {
  key: GoogleDelegationKeyInfo | null;
  key_error: string | null;
  settings: { service_mailboxes?: string[]; tenant_scopes?: string[] } | null;
  settings_error: string | null;
  home_subject: string | null;
  required_scopes: string[];
  /** Per-employee identity rows (`tenant_subject` names who needs an Admin confirmation). */
  agents?: AgentGoogleIdentity[];
}
/** `website_credentials.list` metadata; the list never carries the password. */
export interface ProtectedWebsiteCredential {
  id: string;
  label: string;
  allowed_agents: string[];
}
// ── end v1.81 F5 part A types ────────────────────────────────────────────────
export interface GoogleIdentitySetInput {
  external_server?: string;
  agent_id: string;
  /** `home`, `none` or `delegate:<email>`. */
  identity: string;
  fallback?: 'none' | 'home';
  requesters?: 'bound_people' | 'owner_only' | 'anyone';
  confirm_anyone?: boolean;
  confirm_shared_access?: boolean;
}

export interface UserInviteResult {
  sent: boolean;
  reason?: string;
  link?: string;
}
export type UserInviteState = 'none' | 'pending' | 'expired' | 'used';

// ── RM-039 memory privacy ───────────────────────────────────
/** Built-in categories (all excluded by default); custom ones are lowercase identifiers. */
export type BuiltinMemoryPrivacyCategory = 'health' | 'family' | 'personal_finance' | 'salary';

/** `system.config` → `memory_privacy`. */
export interface MemoryPrivacySettings {
  excluded_categories: string[];
  /** Extra keywords per category; a non-built-in key defines a custom category. */
  custom_keywords: Record<string, string[]>;
  builtin_categories: BuiltinMemoryPrivacyCategory[];
  /** 'defaults' = no section; 'failed_closed' = config unreadable/invalid, defaults enforced. */
  load_state: 'defaults' | 'configured' | 'failed_closed';
}

/** `system.update_config { memory_privacy }` — each key given replaces that key; an omitted key keeps its current value. */
export interface MemoryPrivacyUpdate {
  excluded_categories?: string[];
  custom_keywords?: Record<string, string[]>;
}

export type MyMemorySourceKind = 'conversation' | 'profile' | 'explicit' | 'footprint' | 'reflexion' | 'other';

/** One `me.memory.list` row — a fact whose subject is the caller. */
export interface MyMemoryItem {
  id: string;
  /** Subject identifier, when provided by the memory renderer. */
  subject?: string;
  /** AI employee (namespace) that remembers it. */
  agent: string;
  /** Human-readable rendering of the fact. */
  text: string;
  /** RFC 3339. */
  created_at: string;
  source_kind: MyMemorySourceKind;
  /** True when the staff member explicitly asked for it to be remembered. */
  explicit: boolean;
}

export interface MyMemoryListResult {
  items: MyMemoryItem[];
  /** Opaque; pass back as `cursor` for the next page. `null` = last page. */
  next_cursor: string | null;
}

/** One read-only memory fact derived from the caller's own linked chat DMs. */
export interface MyConversationMemoryFact {
  id: string;
  content: string;
  agent_id: string;
  /** Source channel label supplied by the gateway. */
  channel: string;
  observed_at: string;
}

export interface MyConversationMemoryResult {
  facts: MyConversationMemoryFact[];
  /** Opaque cursor; pass through unchanged to fetch the next page. */
  next_cursor: string | null;
}

export interface MyMemoryForgetResult {
  forgotten: true;
  id: string;
  agent: string;
}

export interface DriveWriteConfirmation {
  id: string;
  expires_at: string;
  agent: string;
  employee: string;
  account: string;
  action: string;
  file_id: string;
  file_name: string;
  destination: string;
  destination_name: string;
  size: string;
  preview: string;
  attachment_name: string;
  rename_before: string;
  rename_after: string;
  parents_before: string;
  source_names: string;
}

export interface PersonalGoogleStatus {
  drive_write: { connected: boolean; status: string | null; account_email: string | null; granted_scopes: string[] };
  enabled_by_admin: boolean;
  authorization_requests?: { id: string; agent: string; purpose: string; status: string }[];
  notices?: { id: number; agent_id: string; actor_id: string; kind: string; timestamp: string }[];
  chat_read?: boolean;
  chat_send?: boolean;
  connection: { owner_id: string; account_email: string; granted_scopes: string[]; local_purposes?: string[]; status: 'connected' | 'needs_reconnect' | 'suspended'; connected_at: string } | null;
  login_email: string;
  client_configured: boolean;
  integration_enabled: boolean;
  requires_login: boolean;
  requests: { agent_id: string; allowed: boolean | null; requesters: 'anyone' | 'bound_people' | 'owner_only'; bound_people: { user_id: string; name: string; email: string }[]; channels: string[]; public_visitors_allowed: false }[];
  delegated: { agent_id: string; email: string }[];
  recent_usage: { timestamp: string; agent_id: string; tool_name: string; success: boolean }[];
}

export type GoogleCredentialsInput = (
  | { mode: 'service_account'; key_file: string; subject: string }
  /** Omit `secret` to keep the stored one while editing the URL. */
  | { mode: 'apps_script'; url: string; secret?: string }
  | { mode: 'none' | 'oauth'; testing?: boolean }
) & { replace_confirmed?: boolean };

/** One past WebChat session, as returned by `chat.sessions.list`
 *  (newest first, archived excluded). */
export interface ChatSessionSummary {
  /** Explicit source label for opaque, privacy-filtered session ids. */
  channel?: string;
  thread_id?: string;
  surfaces?: ThreadSurface[];
  read_only?: boolean;
  title_masked?: boolean;
  own_channel?: boolean;
  continue_available?: boolean;
  history_from?: string;
  session_id: string;
  agent_id: string;
  /** Auto-generated title following the discussion (background titler);
   *  falls back to the first user message. CJK-safe 80-char cap. May be empty. */
  title: string;
  /** RFC3339 timestamp of the last activity. */
  last_active: string;
  turns: number;
  tokens: number;
  /** Session lineage marker — opaque, not rendered by the dashboard. */
  lineage?: unknown;
  /** RM-173: present (true) on rows of an `archived: true` listing. */
  archived?: boolean;
  /** RM-173: why an archived row is archived — `user` (cleared by its user:
   *  `/new`, a channel reset) or `retention` (inactivity). Archived rows only. */
  archive_reason?: 'user' | 'retention';
}

export interface ChatSessionMessage {
  attachments?: unknown;
  /** Original user-message id for exact recovery after a lost acknowledgement. */
  client_msg_id?: string | null;
  notice_kind?: string | null;
  sender_label?: string;
  parts?: TeamHistoryPart[];
  artifact?: unknown;
  role: string;
  content: string;
  /** RFC3339 timestamp. */
  timestamp: string;
  tokens: number;
  /** Stored message row id (newer gateways). */
  id?: number;
}

export type ConversationCarry = 'transcript' | 'summary';
export interface ThreadSurface { channel: string; history_from: string }
export interface MemberThread {
  thread_id: string;
  agent_id: string;
  surfaces: ThreadSurface[];
  last_active: string;
}
export interface ThreadHistory {
  thread_id: string;
  agent_id: string;
  session_id: string;
  surfaces: ThreadSurface[];
  messages: (ChatSessionMessage & { id: number; surface: string; read_only: boolean; history_from: string })[];
  next_before: string | null;
}

export interface ContinuedConversation {
  session_id: string;
  channel: string;
}

export interface ChatSessionHistory {
  read_only?: boolean;
  privacy_mode?: 'own' | 'masked' | 'own_channel' | 'full_channel';
  own_channel?: boolean;
  continue_available?: boolean;
  history_from?: string;
  continued_from?: ContinuedConversation;
  channel?: string;
  ner?: boolean;
  session_id: string;
  agent_id: string;
  messages: ChatSessionMessage[];
}

// ── Industry template packs (premium roster staging, admin-only) ──────────

export interface TemplateIndustrySummary {
  industry: string;
  label: string;
  pack: string;
  worker_count: number;
}

export interface TemplatesIndustriesResponse {
  /** Premium templates unlocked by the active license. */
  unlocked: boolean;
  /** Template resources shipped with the install but locked by the license. */
  present_but_locked: boolean;
  /** Currently staged industry id, if any. */
  staged: string | null;
  /** The generic CEO role is available even without staging an industry. */
  ceo_available: boolean;
  industries: TemplateIndustrySummary[];
}

export type TemplateRoleKind = 'ceo' | 'front_desk' | 'worker';

export interface TemplateRoleSummary {
  role_id: string;
  kind: TemplateRoleKind;
  kit?: string;
  name: string;
  display_name: string;
  summary: string;
  /** An agent has already been created from this role. */
  created: boolean;
  overlay_count: number;
}

export interface TemplateRosterHuman {
  title: string;
  summary: string;
}

export interface TemplateRosterExcluded {
  kit: string;
  reason: string;
}

export interface TemplateRoster {
  industry: string | null;
  label: string | null;
  roles: TemplateRoleSummary[];
  /** Positions deliberately kept human (not deployed as AI staff). */
  humans: TemplateRosterHuman[];
  /** Kits deliberately excluded from deployment, with the reason. */
  excluded: TemplateRosterExcluded[];
}

export interface TemplateRoleDetail {
  role_id: string;
  kind: TemplateRoleKind;
  name: string;
  display_name: string;
  trigger: string;
  reports_to: string | null;
  summary: string;
  soul_md: string;
  contract_toml: string;
  agent_toml: string;
  has_extras: boolean;
}

export interface TemplateCreateAgentParams {
  role_id: string;
  industry?: string;
  name?: string;
  display_name?: string;
  trigger?: string;
  /** Omit ⇒ keep the template's wiring (workers report to the pack's front desk). */
  reports_to?: string;
  department?: string;
  /** Omit ⇒ template default. Backend validates TOML fields server-side. */
  soul_md?: string;
  contract_toml?: string;
  agent_toml?: string;
}

/** How a custom widget was authored. */
export type CustomWidgetOrigin = 'html' | 'ai';

/** Custom widget list row (html stripped; lazy-load via widgetsCustom.get). */
export interface CustomWidgetSummary {
  id: string;
  title: string;
  description: string;
  origin: CustomWidgetOrigin;
  created_by_user: string;
  shared: boolean;
  html_bytes: number;
  created_at: string;
  updated_at: string;
}

/** One entry of a saved home layout (WP15 personal dashboard). */
export interface DashboardLayoutWidget {
  id: string;
  hidden: boolean;
}
export interface DashboardLayout {
  schema: number;
  widgets: DashboardLayoutWidget[];
}

/** One row of `departments.list` — a department exists when any agent, wiki
 *  sub-tree, or skill sub-tree references it (WP7 derived design). */
export interface DepartmentInfo {
  name: string;
  agent_count: number;
  members: string[];
  wiki_pages: number;
  skills: number;
}

// ── Org chart editing (RM-027) ──────────────────────────────────────────────

/** One employee's org placement. `reports_to` empty = top level; `department` empty = none. */
export interface OrgPlacement {
  reports_to: string;
  department: string;
}

/**
 * Fields to change. Omit a field to keep its current value; `''` clears it
 * (top level / no department). At least one field is required.
 */
export interface OrgChangeFields {
  reports_to?: string;
  department?: string;
}

export interface ReachLine {
  user_id: string;
  display_name: string;
  department: string;
  groups: GrantGroup[];
  change: 'gains' | 'loses';
}

export interface ReachReview {
  reach: ReachLine[] | null;
  reach_digest: string | null;
  sentence?: string | null;
}

/** `org.propose_change` — a Manager's (or Admin's) proposal, waiting for an Admin. */
export interface OrgProposeResult extends Partial<ReachReview> {
  status: 'pending_approval';
  approval_id: string;
  agent_id: string;
  before: OrgPlacement;
  after: OrgPlacement;
  /** Fingerprint of the placement the proposal was made against. */
  base: string;
  /** RFC 3339, or null when unknown. */
  expires_at: string | null;
}

/** `org.apply_change` — an Admin's change, applied immediately. */
export interface OrgApplyResult extends Partial<ReachReview> {
  /** `mirror_synced`: nothing changed in the org data; only the employee-settings copy was re-synced. */
  status: 'applied' | 'mirror_synced';
  agent_id: string;
  /** Only for `applied`. */
  before?: OrgPlacement;
  /** Only for `applied`. */
  after?: OrgPlacement;
  /** Only for `mirror_synced`: the placement that was re-synced. */
  placement?: OrgPlacement;
  /** The new fingerprint (use it as `expected_base` for a follow-up change). */
  base: string;
  registry_reloaded: boolean;
  /** Waiting proposals for this employee that the change superseded (`applied` only). */
  withdrawn_pending?: string[];
}

/** One row of `org.pending_changes`. */
export interface OrgPendingChange extends Partial<ReachReview> {
  approval_id: string;
  agent_id: string;
  before: OrgPlacement;
  after: OrgPlacement;
  base: string;
  /** The placement moved since it was proposed — approving it will be refused. */
  stale: boolean;
  proposer: string;
  proposer_email: string;
  reason: string;
  created_at: string;
  expires_at: string | null;
}

/**
 * `error.code` values the org RPCs return as `{ code, message }` (other
 * refusals, e.g. permission, are plain strings). `stale_base` also carries
 * `current: OrgPlacement` and `current_base: string`; `pending_exists`
 * carries `approval_id`.
 */
export type OrgChangeErrorCode =
  | 'agent_not_found'
  | 'self_report'
  | 'target_not_found'
  | 'cycle'
  | 'invalid_department'
  | 'unknown_department'
  | 'no_change'
  | 'root_requires_admin'
  | 'pending_exists'
  | 'stale_base';

export interface TemplateCreateAgentResult {
  success: boolean;
  warning: string | null;
  agent: { name: string; role: string; role_id: string };
}

/** P2-A: one operator direction for a goal task's next round. */
export interface TaskSteeringEntry {
  steering_id: string;
  task_id: string;
  seq: number;
  body: string;
  submitted_by: string;
  /** `pending` | `delivering` | `applied` | `discarded` */
  state: string;
  applied_round: number | null;
  /** `task_finished` | `task_cancelled` when discarded. */
  discard_reason: string | null;
  /** The server's injection-scan result for the text (JSON). */
  guard_flags_json?: string;
  created_at: string;
}

/** P2-A: a stop request as the server reports it. */
export interface TaskStopStatus {
  root_task_id: string;
  /** `cancel_pending` | `stopped` | `stopped_uncertain` */
  state: string;
  affected_task_ids: string[];
  detail: {
    running_turns: number;
    team_rounds_running: number;
    operations_executing: number;
    operations_uncertain: number;
    approval_store_unavailable: boolean;
    unverified_work_possible: boolean;
    unverified_hold_until: string | null;
    dispatch_in_flight?: number;
    claims_running?: number;
    claims_unconfirmed?: number;
    tree_still_open?: number;
    tree_beyond_scan?: boolean;
  };
}

/** P9: one finished item in the employee digest. */
export interface DigestItem {
  kind: 'task' | 'goal' | string;
  id: string;
  title: string;
  completed_at: string | null;
  /** The `[n]` the channel message shows (0 = dashboard only). */
  no?: number;
}

/** P9: one file the employee handed over in the digest window. */
export interface DigestArtifact {
  agent_id: string;
  /** The `/api/files/download?name=` key. */
  archived_name: string;
  name: string;
  task_id: string | null;
  produced_at: string;
  no?: number;
}

/** The `feedback` map key of a delivered file (matches the server's `artifact_item_id`). */
export function digestArtifactKey(a: Pick<DigestArtifact, 'agent_id' | 'archived_name'>): string {
  return `artifact:${a.agent_id}/${a.archived_name}`;
}

export interface DigestAgent {
  agent_id: string;
  finished: DigestItem[];
  finished_total: number;
  activity_count: number;
  pending_approvals: number;
  runs_done: number;
  runs_not_done: number;
  spend_usd: number | null;
  artifacts?: DigestArtifact[];
  artifacts_total?: number;
}

export interface EmployeeDigest {
  date: string;
  since: string;
  generated_at: string;
  agents: DigestAgent[];
}

export type DeliverableVerdict = 'up' | 'down' | 'changes';

/** P5: a standing responsibility as the server stores it. */
export interface ResponsibilityRow {
  responsibility_id: string;
  owner_agent_id: string;
  created_by: string;
  objective: string;
  acceptance_template: string;
  /** JSON: `{event_names: string[], lane?: "explore"}` */
  scope_json: string;
  source_refs_json: string;
  notification_policy_json: string;
  schedule_json: string | null;
  occurrence_hours: number;
  occurrence_cost_cap_cents: number;
  budget_period: 'day' | 'week' | 'month' | string;
  budget_timezone: string;
  period_cost_limit_cents: number;
  period_occurrence_limit: number;
  min_wake_interval_secs: number;
  max_consecutive_failures: number;
  stop_at: string;
  /** `active` | `paused` | `budget_paused` | `failure_paused` | `disabled` | `expired` */
  state: string;
  state_reason: string | null;
  state_changed_by: string | null;
  state_changed_at: string | null;
  contract_revision: number;
  contract_hash: string;
  control_epoch: number;
  consecutive_failures: number;
  last_occurrence_at: string | null;
  created_at: string;
  updated_at: string;
}

export interface ResponsibilityOccurrence {
  responsibility_id: string;
  occurrence_key: string;
  task_id: string;
  contract_revision: number;
  control_epoch: number;
  period_key: string;
  reserved_cents: number;
  charged_cents: number | null;
  cost_basis: string | null;
  /** `null` while the run is open. */
  outcome: string | null;
  predecessor_task_id: string | null;
  created_at: string;
  settled_at: string | null;
}

export interface ResponsibilitySummary {
  responsibility: ResponsibilityRow;
  next_due_at: string | null;
  pending_fires: number;
  period_key: string | null;
  period_occurrences: number;
  /** `null` when cost telemetry could not be read. */
  period_spent: number | null;
  open_occurrence: ResponsibilityOccurrence | null;
  subscriptions: unknown[];
  cost_not_counted: string[];
}

export interface ResponsibilityStatus {
  enabled: boolean;
  dispatch_enabled: boolean;
  max_stop_at_days: number;
  lanes: string[];
}

/** Input of `responsibilities.create` (server validates every field). */
export interface ResponsibilityInput {
  owner_agent_id: string;
  objective: string;
  acceptance_template: string;
  source_refs?: string[];
  notification_policy?: { enabled: boolean; on: string[] } | null;
  schedule?: { cron: string; timezone: string } | null;
  event_subscriptions?: { event_name: string; filter?: unknown; timeout_at?: string | null }[];
  occurrence_hours: number;
  occurrence_cost_cap_cents: number;
  budget_period: 'day' | 'week' | 'month';
  budget_timezone: string;
  period_cost_limit_cents: number;
  period_occurrence_limit: number;
  min_wake_interval_secs: number;
  max_consecutive_failures?: number;
  stop_at: string;
  /** `"explore"` = every run is read-only (P5). */
  lane?: 'explore';
}

/** P5: answer of a responsibility control (`conflict` when it changed). */
export type ResponsibilityCas =
  | { responsibility: ResponsibilityRow; conflict?: undefined }
  | { conflict: true; current: ResponsibilityRow };

export interface ChatApprovalKind {
  key: string;
  label: { 'zh-TW': string; en: string; ja: string };
  impact: string;
}
export interface ChatAdminSettings {
  enabled: boolean;
  channels: ('telegram' | 'googlechat')[];
  step_up_methods: ('web' | 'dm_totp')[];
  card_valid_hours: number;
  readable: boolean;
  hash: string | null;
  enabled_ack: { by_name: string; at: string } | null;
  kinds: (ChatApprovalKind & { tier: 'T2'; step_up_required: boolean })[];
  t1_kinds: ChatApprovalKind[];
  admins: { user_id: string; name: string; proven_channels: string[]; has_totp: boolean }[];
  web_link_available: boolean;
  unsupported_channels_ignored: boolean;
}
export interface ChatAdminSetParams {
  expected_hash: string;
  enabled: boolean;
  channels: ChatAdminSettings['channels'];
  step_up_methods: ChatAdminSettings['step_up_methods'];
  card_valid_hours: number;
  step_up_exempt_kinds: string[];
  acknowledge_risk?: true;
  acknowledge_exempt_risk?: string[];
}

export interface SkillTrustPin {
  publisher: string;
  key_id: string;
  added_by: string;
  added_at: string;
  conflicting: boolean;
  in_trust_store: boolean;
}

export interface SkillTrustSettings {
  publishers: { publisher: string; built_in: boolean; keys: { public_key: string; key_id: string }[] }[];
  auto_approve: SkillTrustPin[];
  skill_ttl_days: number | null;
  recent_auto_approvals: {
    id: string; slug: string; decided_at: string; publisher: string; key_id: string;
    skills: { agent: string; name: string; digest: string }[];
  }[];
}

export interface MyOdooStatus {
  member_credentials_enabled: boolean;
  connected: boolean;
  state: 'ok' | 'needs_reverify' | 'invalid' | null;
  login: string | null;
  odoo_name: string | null;
  server: string | null;
  database: string | null;
  protocol?: 'json2';
  requires_new_key?: boolean;
  verified_at: string | null;
  last_used_at: string | null;
}

const odooStatus = () => client.call('me.odoo.status', {}) as Promise<MyOdooStatus>;

export interface SelfCreateSettings {
  enabled: boolean;
  per_member_limit: number;
  hourly_create_limit: number;
  account_pool: string[];
  valid: boolean;
}
export type SelfCreatePermission = 'can_send_cross_agent' | 'can_schedule_tasks' | 'can_modify_own_skills' | 'can_modify_own_soul';
export interface SelfCreateAdminSnapshot {
  settings: SelfCreateSettings;
  hash: string | null;
  openings: Array<{ template_key: string; revision: number | null; current_revision: number | null;
    status: 'open' | 'lapsed' | 'invalid'; kept_permissions: SelfCreatePermission[] | null;
    opened_by: string | null; opened_at: string | null }>;
  usage: Array<{ user_id: string; count: number }>;
}
export interface SelfCreatePreview {
  eligible: boolean;
  refusals: string[];
  forced_off: string[];
  forced_denied_tools_count: number;
  kept_permissions: SelfCreatePermission[];
  budget_monthly_limit_cents: number | null;
  revision: number;
}

export type OwnerAskRange = '7d' | '30d';
export interface OwnerAskStats {
  agent_id: string;
  asked: number;
  answered: number;
  option_answers: number;
  picked_default: number;
  timeout_default: number;
  timeout_paused: number;
  answer_rate: number | null;
  default_pick_rate: number | null;
  timeout_default_rate: number | null;
  median_answer_ms: number | null;
  median_answer_samples: number;
}
export interface OwnerAskStatsResponse {
  enabled: boolean;
  agents: OwnerAskStats[];
}
export interface OwnerAskQuestion {
  id: string;
  agent_id: string;
  kind?: 'chat' | 'goal' | 'schedule';
  ref_id?: string;
  session_id?: string;
  question: string;
  options: string[];
  default_index: number;
  /** Gateway UTC epoch milliseconds. */
  expires_at: number;
  state: 'waiting' | 'sending' | 'answered_option' | 'answered_text' | 'timeout_default' | 'timeout_paused' | 'cancelled' | 'answered_elsewhere';
  picked_index: number | null;
  free_text: boolean;
  timeout_action?: 'default' | 'pause';
  answered_surface?: string | null;
  resolved_at?: number | null;
}
export type OwnerAskAnswer = { id: string } & (
  | { picked_index: number; free_text?: never }
  | { free_text: string; picked_index?: never }
);

export const api = {
  ownerAsks: {
    get: (id: string) => client.call('owner_asks.get', { id }) as Promise<OwnerAskQuestion>,
    stats: (range: OwnerAskRange) =>
      client.call('owner_asks.stats', { range }) as Promise<OwnerAskStatsResponse>,
    answer: (params: OwnerAskAnswer) =>
      client.call('owner_asks.answer', params) as Promise<{
        id: string; session_id?: string; resumed?: boolean; accepted?: boolean;
        resume_pending?: boolean; message_id?: string | null;
      }>,
  },
  confirmPolicy: {
    get: () => client.call('approvals.confirm_policy.get', {}) as Promise<ConfirmPolicySnapshot>,
    set: (params: { expected_hash: string; policy: ConfirmPolicy; acknowledge_risk?: boolean }) =>
      client.call('approvals.confirm_policy.set', params) as Promise<{ success: boolean; hash: string }>,
  },
  standingSend: {
    list: (admin = false) => client.call(admin ? 'approvals.standing_send.list' : 'me.standing_sends.list', {}) as Promise<StandingSendList>,
    revoke: (grantId: string | null, admin = false) => client.call(admin ? 'approvals.standing_send.revoke' : 'me.standing_sends.revoke', grantId === null ? { all: true } : { grant_id: grantId }) as Promise<{ success: boolean; changed: number }>,
    reauthorize: (grantId: string) => client.call('me.standing_sends.reauthorize', { grant_id: grantId }) as Promise<{ success: boolean; changed: number }>,
    get: () => client.call('approvals.standing_send.get', {}) as Promise<StandingSendSnapshot>,
    set: (params: Omit<StandingSendSettings, 'enabled_ack'> & { expected_hash: string; acknowledge_risk?: boolean }) =>
      client.call('approvals.standing_send.set', params) as Promise<StandingSendSnapshot>,
  },

  selfCreate: {
    get: () => client.call('templates.self_create.get', {}) as Promise<SelfCreateAdminSnapshot>,
    setSettings: (params: Omit<SelfCreateSettings, 'valid'> & { expected_hash: string; acknowledge_risk?: true }) =>
      client.call('templates.self_create.set_settings', params) as Promise<{ hash: string }>,
    preview: (templateId: string, keptPermissions: SelfCreatePermission[] = []) =>
      client.call('templates.self_create.preview', { template_id: templateId, kept_permissions: keptPermissions }) as Promise<SelfCreatePreview>,
    open: (templateId: string, revision: number, keptPermissions: SelfCreatePermission[]) =>
      client.call('templates.self_create.open', { template_id: templateId, revision, kept_permissions: keptPermissions, acknowledge_risk: true }) as Promise<{ template_key: string; revision: number }>,
    close: (templateId: string) => client.call('templates.self_create.close', { template_id: templateId }) as Promise<{ closed: true }>,
  },
  skillTrust: {
    get: () => client.call('skill_trust.get', {}) as Promise<SkillTrustSettings>,
    pin: (params: { publisher: string; public_key: string; acknowledge_risk: true; password: string; code: string }) =>
      client.call('skill_trust.pin', params),
    unpin: (params: { publisher: string; key_id: string; disable_skills: boolean }) =>
      client.call('skill_trust.unpin', params) as Promise<{ removed: boolean; disabled: number }>,
  },
  chatAdmin: {
    get: () => client.call('approvals.chat_admin.get', {}) as Promise<ChatAdminSettings>,
    set: (params: ChatAdminSetParams) => client.call('approvals.chat_admin.set', { ...params }) as Promise<{ success: true; hash: string }>,
  },
  /** WebChat past-conversation browsing + resume (WP3). Goes through the
   *  dashboard RPC (authz enforced server-side — a non-admin caller must pass a
   *  visible `agent_id`; other agents' sessions are never returned). */
  chatThreads: {
    list: () => client.call('chat.threads.list', {}) as Promise<MemberThread[]>,
    open: (agentId: string) => client.call('chat.threads.open', { agent_id: agentId }) as Promise<Omit<ThreadHistory, 'messages' | 'next_before'>>,
    history: (threadId: string, before?: string) => client.call('chat.threads.history', {
      thread_id: threadId, limit: 50, ...(before ? { before } : {}),
    }) as Promise<ThreadHistory>,
  },
  memberNotifications: {
    list: (includeId?: string, beforeId?: string) =>
      client.call('member_notifications.list', {
        ...(includeId ? { include_id: includeId } : {}),
        ...(beforeId ? { before_id: beforeId } : {}),
      }) as Promise<{ items: MemberNotification[]; next_before: string | null }>,
    send: (recipientId: string, sourceAgent: string, eventKey: string) =>
      client.call('member_notifications.send', { recipient_id: recipientId, source_agent: sourceAgent, event_key: eventKey }) as Promise<MemberNotificationReceipt>,
    setRead: (id: string, read: boolean) =>
      client.call('member_notifications.set_read', { id, read }) as Promise<MemberNotification>,
    open: (id: string) =>
      client.call('member_notifications.open', { id }) as Promise<{ source: { kind: 'webchat_session'; session_id: string; agent_id: string } }>,
    cancel: (id: string) =>
      client.call('member_notifications.cancel', { id }) as Promise<{ canceled_at: string }>,
  },
  chatSessions: {
    continue: (sessionId: string, carry: ConversationCarry = 'transcript') =>
      client.call('chat.sessions.continue', { session_id: sessionId, carry }) as Promise<{ session_id: string; agent_id: string; continued_from: ContinuedConversation }>,
    /** `archived: true` (RM-173) lists only the caller's archived conversations. */
    list: (params: { agent_id?: string; limit?: number; archived?: boolean }) =>
      client.call('chat.sessions.list', params) as Promise<{ sessions: ChatSessionSummary[] }>,
    /** RM-173: restore one of the caller's own archived conversations. */
    restore: (sessionId: string) =>
      client.call('chat.sessions.restore', { session_id: sessionId }) as Promise<{ session_id: string; restored: boolean }>,
    history: (sessionId: string, limit?: number) =>
      client.call('chat.sessions.history', {
        session_id: sessionId,
        ...(limit != null ? { limit } : {}),
      }) as Promise<ChatSessionHistory>,
  },
  agents: {
    orgChart: () => client.call('agents.org_chart', {}) as Promise<{ agents: OrgChartAgent[] }>,
    exportProfile: (agentId: string, format: AgentProfileFormat, includeUser = false) =>
      client.call('agents.export_profile', { agent_id: agentId, format, include_user: includeUser }) as Promise<AgentProfileExport>,
    /** WP4 — pass `include_archived: true` to also list archived AI staff
     *  (hidden by default). */
    list: (params?: { include_archived?: boolean }) =>
      client.call('agents.list', params ?? {}) as Promise<{ agents: AgentDetail[] }>,
    /** AI staff the caller may call from the chat (own, team, default,
     *  public), with where each right comes from. */
    /** `sessionId`: the current WebChat conversation, so "default" in the
     *  list is the employee that answers there when nobody is called. */
    callable: (sessionId?: string | null) =>
      client.call('agents.callable', sessionId ? { session_id: sessionId } : {}) as Promise<{
        agents: CallableAgent[];
        unrestricted: boolean;
        default_agent: string | null;
      }>,
    status: (agentId: string) =>
      client.call('agents.status', { agent_id: agentId }) as Promise<AgentDetail>,
    create: (params: {
      name: string;
      display_name: string;
      /** Admin-only, atomically create a Personal avatar for an active member. */
      avatar_for_user?: string;
      role?: string;
      trigger?: string;
      /** Persona written to SOUL.md (canonical field). Scanned; a rejected
       *  persona or a failed write refuses the whole create. */
      soul_md?: string;
      /** Older alias of `soul_md`. Sending both with different text is an error. */
      soul?: string;
      /** Supervisor agent name — must already exist. Omit/empty ⇒ standalone. */
      reports_to?: string;
      /** WP7 department (ASCII alphanumeric + '-'/'_'). Omit/empty ⇒ none. */
      department?: string;
      /** Optional `[runtime]` written at create time (e.g. onboarding picks a
       *  non-Claude backend). Omit ⇒ defaults to Claude. */
      runtime?: AgentRuntime;
      /** Preferred model chosen in the create form (unified id). Omit ⇒ server
       *  falls back to a default for programmatic callers only. */
      model_preferred?: string;
    }) =>
      client.call('agents.create', params) as Promise<{
        success: boolean;
        agent: AgentInfo;
        /** Whether a persona (`soul_md` / `soul`) was written to SOUL.md. */
        persona_supplied?: boolean;
        /** Top-level request fields the gateway did not use (not rejected):
         *  at most 20 names, each at most 64 characters, one plain line. */
        ignored_fields?: string[];
        /** How many more ignored fields there were beyond `ignored_fields`. */
        ignored_fields_more?: number;
      }>,
    /** Fire-and-forget bus message to one agent. No dashboard surface calls
     *  this since UX plan I-1a: the employee-card 交辦 action now opens the
     *  /assign page, which files a trackable, judge-verified goal task instead.
     *  Kept as the thin wrapper for the RPC the gateway still serves. */
    delegate: (agentId: string, prompt: string) =>
      client.call('agents.delegate', { agent_id: agentId, prompt }) as Promise<{
        success: boolean;
        message_id: string;
      }>,
    pause: (agentId: string) =>
      client.call('agents.pause', { agent_id: agentId }) as Promise<{ success: boolean }>,
    resume: (agentId: string) =>
      client.call('agents.resume', { agent_id: agentId }) as Promise<{ success: boolean }>,
    toolPruningStatus: (agentId: string) =>
      client.call('agents.tool_pruning_status', { agent_id: agentId }) as Promise<ToolPruningStatus>,
    toolPruningRestore: (agentId: string) =>
      client.call('agents.tool_pruning_restore', { agent_id: agentId }) as Promise<ToolPruningStatus>,
    inspect: (agentId: string) =>
      client.call('agents.inspect', { agent_id: agentId }) as Promise<AgentDetail>,
    /** RM-026 — Admin-only. Permission changes of one employee, newest first;
     *  pass the previous page's `next_cursor` to load older rows. */
    permissionHistory: (agentId: string, opts: { limit?: number; cursor?: string } = {}) =>
      client.call('agents.permission_history', {
        agent_id: agentId,
        ...(opts.limit ? { limit: opts.limit } : {}),
        ...(opts.cursor ? { cursor: opts.cursor } : {}),
      }) as Promise<PermissionHistoryPage>,
    /** E1 — lightweight avatar-only fetch. Unlike `inspect` this does NOT run a
     *  telemetry aggregate or serialize SOUL/skills/model config; it reads only
     *  the uploaded `avatar.<ext>` bytes. Used by the avatar store for first-paint
     *  images (roster/sidebar/chat) so N staff members don't fire N heavy RPCs. */
    avatar: (agentId: string) =>
      client.call('agents.avatar', { agent_id: agentId }) as Promise<{
        agent_id: string;
        has_avatar: boolean;
        avatar: string | null;
      }>,
    update: (agentId: string, fields: AgentUpdateParams) =>
      client.call('agents.update', { agent_id: agentId, ...fields }) as Promise<{
        success: boolean;
        /** Save-time auto-align: provider the gateway rewrote `[runtime]` to
         *  (model↔provider family mismatch), or null when untouched. */
        runtime_provider_aligned?: string | null;
        /** Set ("deprecated_runtime") when the inferred runtime is deprecated and
         *  the gateway deliberately left `[runtime] provider` untouched. */
        runtime_provider_align_skipped?: string | null;
      }>,
    /** WP4 — soft-delete: the AI staff member is hidden from every list but its
     *  data is retained on disk (not recoverable via the UI). */
    remove: (agentId: string) =>
      client.call('agents.remove', { agent_id: agentId }) as Promise<{
        success: boolean;
        agent_id: string;
        status: 'deleted';
        data_retained: boolean;
      }>,
    /** WP4 — archive (recoverable off-board). Rejected for the main agent. */
    archive: (agentId: string) =>
      client.call('agents.archive', { agent_id: agentId }) as Promise<{
        success: boolean;
        agent_id: string;
        status: 'archived';
      }>,
    /** WP4 — restore an archived AI staff member. */
    unarchive: (agentId: string) =>
      client.call('agents.unarchive', { agent_id: agentId }) as Promise<{
        success: boolean;
        agent_id: string;
        status: string;
      }>,
    /** WP4 — hand off memory / wiki / open tasks to another AI staff member,
     *  then (by default) archive the source. Every sub-move is optional (all
     *  default true). A failure in any sub-move returns `status: "PARTIAL"`
     *  with a populated `errors[]` — never silently swallowed. */
    handoff: (params: AgentHandoffParams) =>
      client.call('agents.handoff', { ...params }) as Promise<AgentHandoffResult>,
    /** WP4 — upload an avatar image (png/jpeg/webp data URI, ≤512 KB). */
    /** Save the wardrobe composition; `outfit: null` clears back to the
     *  seeded default look. Purely cosmetic — never affects behaviour. */
    setOutfit: (agentId: string, outfit: import('./outfit').AgentOutfit | null) =>
      client.call('agents.set_outfit', { agent_id: agentId, outfit }) as Promise<{
        success: boolean;
        agent_id: string;
        outfit: import('./outfit').AgentOutfit | null;
      }>,
    setAvatar: (agentId: string, dataUri: string) =>
      client.call('agents.set_avatar', { agent_id: agentId, data_uri: dataUri }) as Promise<{
        success: boolean;
        agent_id: string;
        has_avatar: boolean;
        bytes: number;
      }>,
    /** WP4 — remove an agent's uploaded avatar (no-op-safe). */
    clearAvatar: (agentId: string) =>
      client.call('agents.clear_avatar', { agent_id: agentId }) as Promise<{
        success: boolean;
        agent_id: string;
        has_avatar: boolean;
      }>,
  },
  /** Industry template packs — stage a premium roster, then create AI staff
   *  from the staged roles one by one (all admin-only, license-gated). */
  templates: {
    industries: () =>
      client.call('templates.industries', {}) as Promise<TemplatesIndustriesResponse>,
    /** Stage an industry pack (prepares templates, creates NO agents). */
    stage: (industry: string) =>
      client.call('templates.stage', { industry }) as Promise<{
        success: boolean;
        roster: TemplateRoster;
      }>,
    /** Omit `industry` ⇒ the already-staged one; unstaged still returns CEO. */
    roster: (industry?: string) =>
      client.call('templates.roster', industry ? { industry } : {}) as Promise<TemplateRoster>,
    role: (roleId: string, industry?: string) =>
      client.call('templates.role', {
        role_id: roleId,
        ...(industry ? { industry } : {}),
      }) as Promise<TemplateRoleDetail>,
    createAgent: (params: TemplateCreateAgentParams) =>
      client.call('templates.create_agent', { ...params }) as Promise<TemplateCreateAgentResult>,
  },
  dashboard: {
    /** Widgets the current user may place on their home (fail-closed server-side). */
    widgetsCatalog: () =>
      client.call('dashboard.widgets.catalog') as Promise<{ widgets: Array<{ id: string; min_role: string }> }>,
    layoutGet: () =>
      client.call('dashboard.layout.get') as Promise<{ layout: DashboardLayout | null }>,
    layoutSet: (widgets: DashboardLayoutWidget[]) =>
      client.call('dashboard.layout.set', { widgets }) as Promise<{ success: boolean; layout: DashboardLayout }>,
    /** Read-only view of a SUBORDINATE's dashboard (manager+; strict-rank
     *  gate server-side). There is deliberately no set-for-others RPC. */
    layoutView: (userId: string) =>
      client.call('dashboard.layout.view', { user_id: userId }) as Promise<{
        user: { id: string; display_name: string; role: string };
        widgets: Array<{ id: string; min_role: string }>;
        layout: DashboardLayout | null;
        bound_agents: string[];
        /** Custom widgets on the target's layout, with html — the view-as
         *  grant covers rendering them read-only (they may be private). */
        custom_widgets: Array<{ id: string; title: string; html: string }>;
        read_only: true;
      }>,
  },
  widgetsCustom: {
    /** Widgets visible to me: my own + instance-shared. List is html-free.
     *  `max_per_user` is the operator-configured per-user cap (0 = unlimited). */
    list: () =>
      client.call('widgets.custom.list') as Promise<{
        widgets: CustomWidgetSummary[];
        max_per_user: number;
      }>,
    /** Full widget incl. html — lazy-loaded at render/edit time. */
    get: (id: string) =>
      client.call('widgets.custom.get', { id }) as Promise<CustomWidgetSummary & { html: string }>,
    create: (params: { title: string; description?: string; html: string; origin: CustomWidgetOrigin }) =>
      client.call('widgets.custom.create', { ...params }) as Promise<{ success: boolean; id: string }>,
    update: (id: string, params: { title?: string; description?: string; html?: string }) =>
      client.call('widgets.custom.update', { id, ...params }) as Promise<{ success: boolean }>,
    remove: (id: string) =>
      client.call('widgets.custom.remove', { id }) as Promise<{ success: boolean }>,
    share: (id: string, shared: boolean) =>
      client.call('widgets.custom.share', { id, shared }) as Promise<{ success: boolean; shared: boolean }>,
    /** Guided NL generation (P2). Returns draft html only — nothing is stored
     *  until the user previews and explicitly saves via create(). */
    generate: (params: {
      prompt: string;
      style?: string;
      data_sources?: string[];
      prior_html?: string;
      feedback?: string;
    }) =>
      client.call('widgets.custom.generate', { ...params }) as Promise<{ html: string }>,
  },
  departments: {
    list: () =>
      client.call('departments.list') as Promise<{ departments: DepartmentInfo[] }>,
    create: (name: string) =>
      client.call('departments.create', { name }) as Promise<{ success: boolean; name: string }>,
    remove: (name: string, force?: boolean) =>
      client.call('departments.remove', { name, ...(force ? { force } : {}) }) as Promise<{ success: boolean }>,
  },
  // Org chart editing (RM-027). Manager+: propose / pending; Admin: apply.
  org: {
    chart: () => client.call('org.chart', {}) as Promise<OrgChartResult>,
    chartSettings: {
      get: () => client.call('org.chart_settings.get') as Promise<OrgChartSettings>,
      set: (params: OrgChartSettingsUpdate) =>
        client.call('org.chart_settings.set', { ...params }) as Promise<OrgChartSettingsResult>,
    },
    /** File a change for an Admin to approve (Manager or above). */
    proposeChange: (agentId: string, fields: OrgChangeFields, reason?: string) =>
      client.call('org.propose_change', {
        agent_id: agentId,
        ...fields,
        ...(reason ? { reason } : {}),
      }) as Promise<OrgProposeResult>,
    /** Apply now (Admin only). `expectedBase` is the `base` the confirmation dialog showed. */
    applyChange: (agentId: string, fields: OrgChangeFields, expectedBase: string, reachDigest?: string | null) =>
      client.call('org.apply_change', {
        agent_id: agentId,
        ...fields,
        expected_base: expectedBase,
        ...(reachDigest ? { reach_digest: reachDigest } : {}),
      }) as Promise<OrgApplyResult>,
    /**
     * The employee's authoritative placement and its `base` (Manager or
     * above) — the "before" side of the confirmation dialog and the
     * `expectedBase` for applyChange. `agents.org_chart` shows the display
     * mirror, which can drift (`mirror_drift`).
     */
    placement: (agentId: string) =>
      client.call('org.placement', { agent_id: agentId }) as Promise<{
        agent_id: string;
        placement: OrgPlacement;
        source: 'authority' | 'mirror';
        mirror_drift: boolean;
        base: string;
      }>,
    /** Waiting org changes the caller may see (Manager or above). */
    pendingChanges: (agentId?: string) =>
      client.call('org.pending_changes', agentId ? { agent_id: agentId } : {}) as Promise<{
        count: number;
        pending: OrgPendingChange[];
      }>,
  },
  runtime: {
    /** Detect installed AI runtime CLIs + Claude OAuth — drives the onboarding
     *  "choose your AI backend" picker. Presence booleans only, no secrets. */
    detect: () =>
      client.call('runtime.detect') as Promise<RuntimeDetect>,
    /** Install a missing CLI on the gateway host (admin). `provider` is the
     *  ONLY parameter — the gateway maps it to a hard-coded command. Returns
     *  as soon as the child is spawned; progress arrives as
     *  `runtime.install.output` / `runtime.install.status` events. */
    install: (provider: InstallableProvider) =>
      client.call('runtime.install', { provider }) as Promise<RuntimeInstallStart>,
  },
  // Expert packs (專家包) — all admin-only, fail-closed server-side.
  experts: {
    list: () =>
      client.call('experts.list') as Promise<{ packs: ExpertPack[] }>,
    /** Install from a server-local path (use `POST /api/experts/upload` to
     *  stage a .zip first — see ExpertsPage). Long-running: security scans run
     *  inside the install pipeline. */
    install: (path: string, attachUnder?: string, dryRun?: boolean, reimport?: ExpertReimport, profileConfirmation?: string) =>
      client.call(
        'experts.install',
        {
          path,
          ...(attachUnder ? { attach_under: attachUnder } : {}),
          ...(dryRun ? { dry_run: true } : {}),
          ...(profileConfirmation ? { confirm_profile: profileConfirmation } : {}),
          ...(reimport?.mode === 'copy' ? { reimport: 'copy' } : {}),
          ...(reimport?.mode === 'replace'
            ? { reimport: 'replace', replace_slug: reimport.slug, ...(reimport.acceptEdits ? { accept_edits: true } : {}) }
            : {}),
        },
        false,
        320000,
      ) as Promise<ExpertInstallResult>,
    remove: (slug: string) =>
      client.call('experts.remove', { slug }) as Promise<{
        success: boolean;
        items: Array<{ status: string; kind: string; name: string; detail: string }>;
      }>,
    /** Apply the approval-center decision for a pack's hooks (approve → enable;
     *  deny/expire → stay disabled). */
    /** Apply the approval-center decision for an import's disabled skills. */
    skillsApply: (slug: string) =>
      client.call('experts.skills_apply', { slug }) as Promise<{
        status: 'enabled' | 'disabled' | 'pending_approval' | 'denied' | 'expired';
        count?: number;
        not_enabled?: string[];
        approval_id?: string;
      }>,
    hooksApply: (slug: string) =>
      client.call('experts.hooks_apply', { slug }) as Promise<{
        status: 'enabled' | 'disabled' | 'pending_approval' | 'denied' | 'expired';
        files?: number;
        approval_id?: string;
      }>,
    /** Built-in industry packs available for one-click install. Fail-safe:
     *  `deployed: false` when this install ships no premium templates. */
    catalog: () =>
      client.call('experts.catalog') as Promise<{
        deployed: boolean;
        unlocked: boolean;
        present_but_locked: boolean;
        packs: ExpertCatalogEntry[];
      }>,
    /** Convert (cached) + install one built-in industry pack. Long-running:
     *  the full install security pipeline runs inside. */
    installBuiltin: (target: { industry?: string; slug?: string }, attachUnder?: string) =>
      client.call(
        'experts.install_builtin',
        { ...target, ...(attachUnder ? { attach_under: attachUnder } : {}) },
        false,
        320000,
      ) as Promise<{
        success: boolean;
        slug: string;
        output?: string;
        error?: string;
        error_code?: string;
        report?: ExpertImportReport | null;
      }>,
    /** Start a staged LLM generation of a custom expert-pack draft in the
     *  background; poll `generateStatus` for progress and the preview. */
    generate: (req: {
      industry_hint?: string;
      description: string;
      team_size?: number;
      channels?: string[];
      research?: boolean;
    }) =>
      client.call('experts.generate', { ...req, background: true }) as Promise<ExpertDraftStatus>,
    /** Regenerate a draft with feedback in the background (max 5 total rounds). */
    generateRevise: (draftId: string, feedback: string) =>
      client.call('experts.generate_revise', {
        draft_id: draftId,
        feedback,
        background: true,
      }) as Promise<ExpertDraftStatus>,
    /** Progress of the draft's latest generation job (+ preview once done). */
    generateStatus: (draftId: string) =>
      client.call('experts.generate_status', { draft_id: draftId }) as Promise<ExpertDraftStatus>,
    /** Stop the draft's running generation job. */
    generateCancel: (draftId: string) =>
      client.call('experts.generate_cancel', { draft_id: draftId }) as Promise<{
        cancelled: boolean;
        state: 'cancelled' | 'installing' | 'not_running';
      }>,
    /** Install a generated draft via the full security-scanned pipeline.
     *  `reviewedWebPages` confirms the admin read the web-search pages (the
     *  gateway refuses such drafts without it). */
    installDraft: (draftId: string, attachUnder?: string, reviewedWebPages?: boolean) =>
      client.call(
        'experts.install_draft',
        {
          draft_id: draftId,
          ...(attachUnder ? { attach_under: attachUnder } : {}),
          ...(reviewedWebPages ? { reviewed_web_pages: true } : {}),
        },
        false,
        320000,
      ) as Promise<{
        success: boolean;
        output: string;
        placement?: ExpertInstallPlacement;
        error?: string;
        error_code?: string;
        report?: ExpertImportReport | null;
      }>,
  },
  gallery: {
    /** Curated inspiration-gallery cards. Fail-safe: `deployed: false` when
     *  this install ships no premium templates or no team ever authors/
     *  derives a non-empty example list. Same license gate as
     *  `experts.catalog` — `present_but_locked` when the tree is deployed
     *  but the license doesn't unlock it. */
    list: () =>
      client.call('gallery.list') as Promise<{
        deployed: boolean;
        unlocked: boolean;
        present_but_locked: boolean;
        cards: GalleryCard[];
      }>,
  },
  /** Agent Mail (P2-d) — the AI staff member's non-real-time mailbox.
   *  Manager-gated, same tier as the approval centre. `decide` does not send:
   *  it records the human decision, and the gateway's mail worker performs
   *  (or refuses) the transmission on its next pass. */
  /** P9 — the per-employee "while you were away" digest and feedback on
   *  finished work (Operator + task audience, checked server-side). */
  digest: {
    latest: () =>
      client.call('digest.latest') as Promise<{
        enabled: boolean;
        digest: EmployeeDigest | null;
        feedback: Record<string, DeliverableVerdict>;
      }>,
    feedback: (taskId: string, verdict: DeliverableVerdict, note?: string) =>
      client.call('digest.feedback', { task_id: taskId, verdict, ...(note ? { note } : {}) }) as Promise<{
        task_id: string;
        verdict: DeliverableVerdict;
      }>,
    feedbackArtifact: (
      artifact: { agent_id: string; archived_name: string },
      verdict: DeliverableVerdict,
      note?: string,
    ) =>
      client.call('digest.feedback', {
        artifact: { agent_id: artifact.agent_id, archived_name: artifact.archived_name },
        verdict,
        ...(note ? { note } : {}),
      }) as Promise<{ item_id: string; verdict: DeliverableVerdict }>,
  },
  /** P5 — standing responsibilities (P2-A backend). Every call is checked
   *  server-side against the caller's binding to the owner employee. */
  responsibilities: {
    status: () => client.call('responsibilities.status') as Promise<ResponsibilityStatus>,
    /** Non-admins fan out over their bound employees (the server requires
     *  `agent_id` from them). */
    list: (agentId?: string) =>
      fanOutByAgent<{ agent_id?: string }, { responsibilities: ResponsibilityRow[] }>(
        agentId ? { agent_id: agentId } : undefined,
        (p) =>
          client.call('responsibilities.list', p) as Promise<{ responsibilities: ResponsibilityRow[] }>,
        (rs) => ({ responsibilities: rs.flatMap((r) => r.responsibilities ?? []) }),
      ),
    get: (id: string) =>
      client.call('responsibilities.get', { responsibility_id: id }) as Promise<{
        summary: ResponsibilitySummary | null;
      }>,
    occurrences: (id: string) =>
      client.call('responsibilities.occurrences', { responsibility_id: id }) as Promise<{
        occurrences: ResponsibilityOccurrence[];
      }>,
    create: (input: ResponsibilityInput) =>
      client.call('responsibilities.create', input as unknown as Record<string, unknown>) as Promise<{
        responsibility: ResponsibilityRow;
        usage_warnings?: unknown[];
      }>,
    control: (
      action: 'pause' | 'resume' | 'disable' | 'enable' | 'clear_failures',
      id: string,
      expectedControlEpoch: number,
      reason?: string,
    ) =>
      client.call(`responsibilities.${action}`, {
        responsibility_id: id,
        expected_control_epoch: expectedControlEpoch,
        ...(reason ? { reason } : {}),
      }) as Promise<ResponsibilityCas>,
  },
  mail: {
    status: () => client.call('mail.status') as Promise<MailStatus>,
    list: (params: { agent_id?: string; include_archived?: boolean; limit?: number } = {}) =>
      client.call('mail.list', params) as Promise<{ count: number; messages: MailMessage[] }>,
    /** Reads one message in full — and marks it read as a side effect. */
    read: (mail_id: string) => client.call('mail.read', { mail_id }) as Promise<MailMessageFull>,
    archive: (mail_id: string) => client.call('mail.archive', { mail_id }) as Promise<{ ok: boolean }>,
    outbox: (params: { agent_id?: string; status?: MailDraft['status']; limit?: number } = {}) =>
      client.call('mail.outbox', params) as Promise<{ count: number; drafts: MailDraft[] }>,
    /** Confirm (`approve: true`) or refuse an outgoing draft. `note` is an
     *  optional human explanation — most useful on a refusal, so the AI
     *  employee's next draft can address why. Sent whenever non-empty
     *  regardless of the decision; the gateway is the authority on whether a
     *  given decision path persists it. */
    decide: (mail_id: string, approve: boolean, note?: string, stepUpCsrf?: number[]) =>
      client.call('mail.decide', {
        mail_id,
        approve,
        ...(note && note.trim() ? { note: note.trim() } : {}),
        // v1.81 P1 break-glass (`lib/break-glass.ts`).
        ...(stepUpCsrf ? { step_up_csrf: stepUpCsrf } : {}),
      }) as Promise<{
        ok: boolean;
        mail_id: string;
        approved: boolean;
        state: 'approved_queued' | 'rejected';
      }>,
  },
  channels: {
    status: () =>
      client.call('channels.status') as Promise<{ channels: ChannelStatus[] }>,
    // B11 — an AI employee's own Telegram bot / Google Chat app, managed from
    // the employee's page. Status + Telegram: the employee's owner or an
    // admin; Google Chat writes: admin only.
    agentStatus: (agentId: string) =>
      client.call('agents.channels.status', { agent_id: agentId }) as Promise<AgentOwnChannels>,
    agentTelegramSet: (agentId: string, token: string) =>
      client.call('agents.channels.telegram.set', { agent_id: agentId, token }) as Promise<{
        success: boolean;
        bot_username: string | null;
        verified: boolean;
        hot_started: boolean;
        replaces_shared_bot: boolean;
      }>,
    agentTelegramRemove: (agentId: string) =>
      client.call('agents.channels.telegram.remove', { agent_id: agentId }) as Promise<{ success: boolean }>,
    agentGoogleChatSet: (agentId: string, projectNumber: string, serviceAccountJson?: string, connection: 'http' | 'pubsub' = 'http', pubsubSubscription?: string) =>
      client.call('agents.channels.googlechat.set', {
        agent_id: agentId,
        project_number: projectNumber,
        connection,
        pubsub_subscription: connection === 'pubsub' ? pubsubSubscription ?? '' : '',
        ...(serviceAccountJson && serviceAccountJson.trim() ? { service_account_json: serviceAccountJson } : {}),
      }) as Promise<{
        success: boolean;
        endpoint_path: string;
        service_account_email: string | null;
        verified: boolean;
        error: string | null;
      }>,
    agentGoogleChatRemove: (agentId: string) =>
      client.call('agents.channels.googlechat.remove', { agent_id: agentId }) as Promise<{ success: boolean }>,
    add: (type: string, config: Record<string, string>, agent?: string) =>
      client.call('channels.add', { type, config, ...(agent ? { agent } : {}) }) as Promise<{
        success?: boolean;
        type?: string;
        /** False when the bot / webhook endpoint did not come up yet. */
        hot_started?: boolean;
        /** v1.68: true (or the keys) when the endpoint only exists after a restart. */
        restart_required?: boolean | string[];
        /** v1.68: why `hot_started` is false (`check_credentials` / `webhook_config_incomplete`). */
        not_started_reason?: string | null;
      }>,
    // W0-2: the gateway actually sends a test message when it can find a
    // destination (`mode: "live"`); when no destination is known yet it
    // honestly degrades to `mode: "credential_only"` (only verified the
    // token exists — never reported as a successful send).
    test: (type: string) =>
      client.call('channels.test', { type }) as Promise<{
        sent: boolean;
        mode: 'live' | 'credential_only';
        detail: string;
        services?: GoogleServiceProbe[];
      }>,
    remove: (type: string) =>
      client.call('channels.remove', { type }).then(notifyDisconnectForget),
    // WP1.1 (ecosystem): LINE OA add-friend link for the QR onboarding card /
    // printable poster. QR is rendered client-side from `add_friend_url`.
    lineAddFriend: () =>
      client.call('channels.line_add_friend', {}) as Promise<{
        add_friend_url: string;
        basic_id: string;
        display_name: string | null;
      }>,
    // WP9: mint a one-time Telegram deep-link/QR bind token so an employee can
    // bind the company's shared bot to a specific AI employee (agent).
    telegramBindToken: (agent: string, opts?: { ttl_minutes?: number; max_uses?: number }) =>
      client.call('channels.telegram_bind_token', { agent, ...(opts ?? {}) }) as Promise<{
        agent: string;
        token: string;
        bot_username: string;
        deep_link: string;
        expires_in_minutes: number;
        max_uses: number;
      }>,
    // W2-2 (E1) — behavior settings ("行為" tab). Reads/writes the same
    // `ChannelSettingsManager` the `channel_config` MCP tool uses.
    configGet: (channel: string, scopeId?: string) =>
      client.call('channels.config_get', {
        channel,
        ...(scopeId ? { scope_id: scopeId } : {}),
      }) as Promise<{
        success: boolean;
        channel: string;
        scope_id: string;
        settings: ChannelConfigSettings;
        /** Other known scopes (e.g. Discord guild ids) for this channel type. */
        scopes: string[];
      }>,
    configSet: (channel: string, settings: Partial<ChannelConfigSettings>, scopeId?: string) =>
      client.call('channels.config_set', {
        channel,
        ...(scopeId ? { scope_id: scopeId } : {}),
        settings,
      }) as Promise<{
        success: boolean;
        channel: string;
        scope_id: string;
        changes: Array<{ key: string; value: unknown }>;
      }>,
    // W2-2 (E2) — access-control settings ("存取" tab). Always the "global"
    // scope (the only scope the gateway's access gate actually reads).
    accessGet: (channel: string) =>
      client.call('channels.access_get', { channel }) as Promise<{
        success: boolean;
        channel: string;
        settings: ChannelAccessSettings;
      }>,
    accessSet: (channel: string, settings: Partial<ChannelAccessSettings>) =>
      client.call('channels.access_set', { channel, settings }) as Promise<{
        success: boolean;
        channel: string;
        scope_id: string;
        changes: Array<{ key: string; value: unknown }>;
      }>,
    // Approved pairing subjects (`/pair <code>` redemptions) — shared across
    // channel types, mirroring the `pairing_manage` MCP tool's storage.
    pairingList: () =>
      client.call('channels.pairing_list', {}) as Promise<{
        success: boolean;
        approved: string[];
      }>,
    pairingRevoke: (subject: string) =>
      client.call('channels.pairing_revoke', { subject }) as Promise<{
        success: boolean;
        subject: string;
        revoked: boolean;
      }>,
  },
  // Interactive CLI login ("Dashboard 一鍵登入") — drives a CLI's native login
  // in a PTY on the gateway and streams it back via `auth.cli_login.*` events.
  auth: {
    /** `acceptSubscriptionRisk` must be `true` (the user ticked
     *  `SubscriptionRiskDisclosure`); the gateway refuses with
     *  `subscription_risk_not_accepted` otherwise. */
    cliLoginStart: (
      runtime: 'claude' | 'codex' | 'grok' | 'kimi' | 'copilot' | 'kiro' | 'cursor' | 'opencode',
      acceptSubscriptionRisk: boolean,
    ) =>
      client.call('auth.cli_login.start', {
        runtime,
        accept_subscription_risk: acceptSubscriptionRisk,
      }) as Promise<{
        session_id: string;
        runtime: string;
        program: string;
        remote_safe: boolean;
        hint: string;
        status: string;
        output?: string;
      }>,
    cliLoginInput: (sessionId: string, data: string) =>
      client.call('auth.cli_login.input', { session_id: sessionId, data }) as Promise<{
        success: boolean;
      }>,
    cliLoginStatus: (sessionId: string) =>
      client.call('auth.cli_login.status', { session_id: sessionId }) as Promise<{
        session_id: string;
        status: 'running' | 'succeeded' | 'failed' | 'exited';
        output?: string;
      }>,
    cliLoginCancel: (sessionId: string) =>
      client.call('auth.cli_login.cancel', { session_id: sessionId }) as Promise<{
        success: boolean;
      }>,
    // Register the account a successful one-click login produced (scrapes the
    // long-lived OAuth token the CLI printed and writes it to config).
    cliLoginFinalize: (sessionId: string) =>
      client.call('auth.cli_login.finalize', { session_id: sessionId }) as Promise<{
        registered: boolean;
        account_id?: string;
        /** 'cli_store' = credentials persisted to the CLI's own store — a
         *  success for non-Claude CLIs (no [[accounts]] entry needed). */
        reason?: string;
        /** Present when reason === 'cli_store': the credential file path. */
        store?: string;
      }>,
  },

  accounts: {
    list: () =>
      client.call('accounts.list') as Promise<{ accounts: AccountInfo[] }>,
    refreshModels: (accountId?: string) =>
      client.call('accounts.refresh_models', accountId ? { account_id: accountId } : {}) as Promise<{ accounts: Record<string, unknown> }>,
    setVendorBudget: (vendor: string, monthlyCents: number | null) =>
      client.call('accounts.vendor_budget.set', { vendor, monthly_cents: monthlyCents }) as Promise<{ vendor: string; monthly_cents: number | null }>,
    budgetSummary: () =>
      client.call('accounts.budget_summary') as Promise<BudgetSummary>,
    // WP-D: "訂閱帳號" device-code-style setup wizard — a guided, single-
    // flight, pre-validated specialization of the auth.cliLogin* flow above,
    // scoped to Claude subscription accounts. See setup_token_wizard.rs.
    /** Gated like `auth.cliLoginStart`: pass `true` only after the user
     *  ticked `SubscriptionRiskDisclosure`. */
    setupTokenStart: (acceptSubscriptionRisk: boolean) =>
      client.call('accounts.setup_token_start', {
        accept_subscription_risk: acceptSubscriptionRisk,
      }) as Promise<{
        session_id: string;
        /** `null` until the CLI has printed it — poll `setupTokenStatus`. */
        auth_url: string | null;
        expires_in_seconds: number;
        program: string;
      }>,
    setupTokenStatus: (sessionId: string) =>
      client.call('accounts.setup_token_status', { session_id: sessionId }) as Promise<{
        session_id: string;
        status: 'running' | 'succeeded' | 'failed' | 'exited';
        auth_url: string | null;
        expires_in_seconds: number;
      }>,
    setupTokenCancel: (sessionId: string) =>
      client.call('accounts.setup_token_cancel', { session_id: sessionId }) as Promise<{
        success: boolean;
      }>,
    // Rejects with a structured `{code, message}` — code is one of
    // 'not_installed' | 'no_active_session' | 'expired' | 'invalid_code' |
    // 'timeout' | 'validation_failed' | 'already_submitting' | 'io_error'.
    setupTokenSubmit: (sessionId: string, code: string) =>
      client.call('accounts.setup_token_submit', { session_id: sessionId, code }) as Promise<{
        success: boolean;
        account_id: string;
      }>,
    /** CLI-store credentials (grok/codex/gemini) — subscription logins that
     *  live in the CLI's own credential file, not in rotator accounts. */
    cliCredentials: () =>
      client.call('accounts.cli_credentials') as Promise<{
        credentials: CliCredentialInfo[];
      }>,
    rotate: () =>
      client.call('accounts.rotate') as Promise<{ success: boolean }>,
    health: () =>
      client.call('accounts.health') as Promise<Record<string, unknown>>,
    updateBudget: (accountId: string, monthlyBudgetCents: number) =>
      client.call('accounts.update_budget', {
        account_id: accountId,
        monthly_budget_cents: monthlyBudgetCents,
      }) as Promise<{ success: boolean }>,
    add: (params: {
      id: string;
      type: string;
      /** One of `KNOWN_PROVIDER_IDS` (WP-A); server defaults to "anthropic" when omitted. */
      provider?: string;
      key: string;
      label?: string;
      base_url?: string;
      allow_private_network?: boolean;
      monthly_budget_cents?: number;
      priority: number;
      cli_use?: boolean;
      probe_models?: boolean;
      /** Required `true` when `type` is `'oauth'` (subscription token): the
       *  gateway refuses with `subscription_risk_not_accepted` otherwise. */
      accept_subscription_risk?: boolean;
    }) =>
      client.call('accounts.add', params) as Promise<{
        success: boolean;
        provider: string;
        /** `true` = credential probed OK before saving; `false` = saved but
         * the probe could not run (e.g. network); `null`/absent = provider
         * not probed. */
        verified?: boolean | null;
      }>,
    /** General account edit. Changing base_url requires a replacement key. */
    update: (params: {
      account_id: string;
      base_url?: string;
      allow_private_network?: boolean;
      key?: string;
      cli_use?: boolean;
      probe_models?: boolean;
      priority?: number;
      tags?: string[];
      profile?: string;
      email?: string;
      subscription?: string;
      label?: string;
      monthly_budget_cents?: number | null;
    }) =>
      client.call('accounts.update', params) as Promise<{ success: boolean; changes: string[] }>,
    remove: (accountId: string) =>
      client.call('accounts.remove', { account_id: accountId }) as Promise<{
        success: boolean;
        account_id: string;
      }>,
  },
  memory: {
    /**
     * WP15 — both memory reads come back pre-split by the gateway:
     * `entries` is what the user told the agent, `signals` is the platform's
     * own learning telemetry (prediction deviations, mood snapshots). The
     * split is done server-side so each list has its own row budget; see
     * `duduclaw_memory::is_system_signal` for the classification.
     */
    search: (agentId: string, query: string, limit = 20) =>
      client.call('memory.search', {
        agent_id: agentId,
        query,
        limit,
      }) as Promise<{ entries: MemoryEntry[]; signals?: MemoryEntry[] }>,
    browse: (agentId: string, limit = 20, stepUpCsrf?: number[]) =>
      client.call('memory.browse', {
        agent_id: agentId,
        limit,
        // v1.81 P1 break-glass (`lib/break-glass.ts`).
        ...(stepUpCsrf ? { step_up_csrf: stepUpCsrf } : {}),
      }) as Promise<{ entries: MemoryEntry[]; signals?: MemoryEntry[] }>,
    keyFacts: (agentId: string, limit = 50) =>
      client.call('memory.key_facts', {
        agent_id: agentId,
        limit,
      }) as Promise<{ entries: KeyFactEntry[] }>,
    /**
     * Read-only aggregate behind the memory-health view: how fresh this
     * agent's memories are overall, which ones are closest to being filed
     * away, which ones keep getting recalled, and how the pile has grown over
     * `days`. Derived from the same decay curve as the archival job.
     */
    decayOverview: (agentId: string, days = 30, topN = 5) =>
      client.call('memory.decay_overview', {
        agent_id: agentId,
        days,
        top_n: topN,
      }) as Promise<MemoryDecayOverview>,
    /** Supersession chain for a fact — by (subject, predicate) or memory_id. */
    history: (agentId: string, query: MemoryHistoryQuery) =>
      client.call('memory.history', {
        agent_id: agentId,
        ...query,
      }) as Promise<MemoryHistoryResult>,
    /** Point-in-time lookup: which value was valid for (subject, predicate) at `at`. */
    at: (agentId: string, subject: string, predicate: string, at: string) =>
      client.call('memory.at', {
        agent_id: agentId,
        subject,
        predicate,
        at,
      }) as Promise<MemoryAtResult>,
    /** D6 — export the agent's SPO knowledge graph for the curation viewer. */
    graph: (agentId: string, limit = 500) =>
      client.call('memory.graph', {
        agent_id: agentId,
        limit,
      }) as Promise<MemoryGraphResult>,
    /**
     * D6 — DESTRUCTIVE: expire every currently-valid fact from one source.
     * Dashboard-local only. `since` (RFC-3339) optionally bounds by learn time.
     */
    invalidateOrigin: (agentId: string, origin: string, since?: string) =>
      client.call('memory.invalidate_origin', {
        agent_id: agentId,
        origin,
        ...(since ? { since } : {}),
      }) as Promise<{ expired: number }>,
    /**
     * Forget one entry. Soft delete — the backend archives the row before
     * removing it from search / browse / prompt injection, so an operator can
     * still recover it. `forgotten:false` = the id was already gone.
     */
    forget: (agentId: string, memoryId: string) =>
      client.call('memory.forget', {
        agent_id: agentId,
        memory_id: memoryId,
      }) as Promise<{ success: boolean; forgotten: boolean }>,
  },
  wiki: {
    pages: (agentId: string) =>
      client.call('wiki.pages', { agent_id: agentId }) as Promise<{ pages: WikiPageMeta[]; exists: boolean }>,
    read: (agentId: string, pagePath: string) =>
      client.call('wiki.read', { agent_id: agentId, page_path: pagePath }) as Promise<{ content: string; path: string }>,
    search: (agentId: string, query: string, limit = 10) =>
      client.call('wiki.search', { agent_id: agentId, query, limit }) as Promise<{ hits: WikiSearchHit[] }>,
    /** WP5c — pages the AI filed on its own, with their conversation source chain. */
    autoPages: (agentId: string) =>
      client.call('wiki.auto_pages', { agent_id: agentId }) as Promise<{
        pages: AutoWikiPage[];
        exists: boolean;
      }>,
    /** Confirm an auto-filed page as curated knowledge (raises trust, starts injecting). */
    promote: (agentId: string, pagePath: string) =>
      client.call('wiki.promote', { agent_id: agentId, page_path: pagePath }) as Promise<{
        promoted: boolean;
        path: string;
      }>,
    /** Remove one auto-filed page and expire exactly its memory pointer. */
    archive: (agentId: string, pagePath: string) =>
      client.call('wiki.archive', { agent_id: agentId, page_path: pagePath }) as Promise<{
        archived: boolean;
        pointers_expired: number;
        path: string;
      }>,
    /** Copy an auto-filed page into the shared knowledge base. */
    share: (agentId: string, pagePath: string) =>
      client.call('wiki.share', { agent_id: agentId, page_path: pagePath }) as Promise<{
        shared: boolean;
        path: string;
      }>,
    lint: (agentId: string) =>
      client.call('wiki.lint', { agent_id: agentId }) as Promise<WikiLintReport>,
    stats: (agentId: string) =>
      client.call('wiki.stats', { agent_id: agentId }) as Promise<WikiStats>,
    trustAudit: (agentId: string, maxTrust = 0.3, limit = 50) =>
      client.call('wiki.trust_audit', { agent_id: agentId, max_trust: maxTrust, limit }) as Promise<{
        rows: WikiTrustRow[];
        available: boolean;
        note?: string;
      }>,
    trustHistory: (agentId: string, pagePath: string, limit = 50) =>
      client.call('wiki.trust_history', { agent_id: agentId, page_path: pagePath, limit }) as Promise<{
        rows: WikiTrustHistoryRow[];
        available: boolean;
      }>,
    trustOverride: (params: {
      agent_id: string;
      page_path: string;
      trust: number;
      lock?: boolean;
      do_not_inject?: boolean;
      reason?: string;
    }) =>
      client.call('wiki.trust_override', params) as Promise<{
        page_path: string;
        agent_id: string;
        old_trust: number;
        new_trust: number;
        applied_delta: number;
        locked: boolean;
        became_archived: boolean;
        became_recovered: boolean;
      }>,
  },
  sharedWiki: {
    pages: () =>
      client.call('shared_wiki.pages') as Promise<{ pages: WikiPageMeta[]; exists: boolean }>,
    read: (pagePath: string) =>
      client.call('shared_wiki.read', { page_path: pagePath }) as Promise<{ content: string; path: string }>,
    search: (query: string, limit = 10) =>
      client.call('shared_wiki.search', { query, limit }) as Promise<{ hits: WikiSearchHit[] }>,
    stats: () =>
      client.call('shared_wiki.stats') as Promise<SharedWikiStats>,
  },
  skills: {
    recent: (agentId?: string, assigning = false) =>
      client.call('skills.recent', { agent_id: agentId, assigning }) as Promise<{ skills: RecentSkill[] }>,
    list: (agentId: string) =>
      client.call('skills.list', { agent_id: agentId }) as Promise<SkillsListOne>,
    /** Aggregate across every layer and every staffer (no `agent_id`). */
    listAll: () => client.call('skills.list', {}) as Promise<SkillsListAll>,
    content: (agentId: string, skillName: string) =>
      client.call('skills.content', {
        agent_id: agentId,
        skill_name: skillName,
      }) as Promise<{ content: string }>,
    vet: (url: string) =>
      client.call('skills.vet', { url }) as Promise<{
        skill_name: string;
        content: string;
        vet_result: { passed: boolean; findings: Array<{ severity: string; category: string; description: string }>; score: number };
        passed: boolean;
      }>,
    install: (url: string, scope: string, content: string) =>
      client.call('skills.install', { url, scope, content }) as Promise<{
        success: boolean;
        skill_name: string;
        scope: string;
      }>,
    /** Non-admin: file a Skill install request for the manager→admin chain. */
    installRequest: (url: string, scope: string, content: string) =>
      client.call('skills.install_request', { url, scope, content }) as Promise<InstallRequestFiled>,
    /** WP10-T10.1 — approved skills ranked by estimated time saved. Any authed. */
    leaderboard: (limit?: number) =>
      client.call('skills.leaderboard', limit != null ? { limit } : {}) as Promise<{
        leaderboard: SkillLeaderboardEntry[];
        metric: string;
        note: string;
      }>,
  },
  /** Local-model marketplace (design: DESIGN-local-model-marketplace).
   *  Reads for any user; install/cancel/remove are manager+. */
  localmodels: {
    search: (intent: string) =>
      client.call('localmodels.search', { intent }) as Promise<{
        models: MarketModel[];
        hardware: MarketHardware;
      }>,
    quants: (repo: string) =>
      client.call('localmodels.quants', { repo }) as Promise<{ model: MarketModel }>,
    installed: () =>
      client.call('localmodels.installed') as Promise<{
        models: Array<{ filename: string; size_bytes: number }>;
      }>,
    install: (repo: string, filename: string, shards: string[], totalBytes: number) =>
      client.call('localmodels.install', {
        repo,
        filename,
        shards,
        total_bytes: totalBytes,
      }) as Promise<{ job_id: number }>,
    installStatus: () =>
      client.call('localmodels.install_status') as Promise<{ jobs: MarketInstallJob[] }>,
    cancel: (jobId: number) =>
      client.call('localmodels.cancel', { job_id: jobId }) as Promise<{ cancelled: boolean }>,
    remove: (filename: string) =>
      client.call('localmodels.remove', { filename }) as Promise<{ removed: boolean }>,
  },
  /**
   * 微調與後訓練 (`finetune.*`, WP-E). Curate here, train elsewhere, deploy
   * here — nothing in this family trains on the local machine.
   *
   * `export` and `create` against a remote backend refuse without
   * `acknowledged_data_leaves_device: true`; the refusal arrives as a
   * structured error with `code === 'data_leaves_device_not_acknowledged'`,
   * which the page turns into a consent step rather than an error toast.
   */
  finetune: {
    datasets: {
      list: () => client.call('finetune.datasets.list') as Promise<{ datasets: FineTuneDataset[] }>,
      create: (name: string, format: FineTuneFormat) =>
        client.call('finetune.datasets.create', { name, format }) as Promise<{
          dataset: FineTuneDataset;
        }>,
      remove: (datasetId: string) =>
        client.call('finetune.datasets.delete', { dataset_id: datasetId }) as Promise<{
          deleted: boolean;
        }>,
      build: (
        datasetId: string,
        sources: Partial<FineTuneSources>,
        format: FineTuneFormat,
        preferencePairs: boolean,
      ) =>
        client.call('finetune.datasets.build', {
          dataset_id: datasetId,
          sources,
          format,
          preference_pairs: preferencePairs,
        }) as Promise<{ dataset: FineTuneDataset }>,
      preview: (datasetId: string, n = 5) =>
        client.call('finetune.datasets.preview', { dataset_id: datasetId, n }) as Promise<{
          dataset: FineTuneDataset;
          train: unknown[];
          preference: unknown[];
        }>,
      /** Privacy-gated: pass `acknowledged` only after the user consented. */
      export: (datasetId: string, acknowledged: boolean) =>
        client.call('finetune.datasets.export', {
          dataset_id: datasetId,
          acknowledged_data_leaves_device: acknowledged,
        }) as Promise<{
          dataset_id: string;
          dir: string;
          path: string;
          size_bytes: number;
          files: Array<{ name: string; path: string; rows: number; size_bytes: number }>;
        }>,
    },
    jobs: {
      list: () => client.call('finetune.jobs.list') as Promise<{ jobs: FineTuneJob[] }>,
      /** Privacy-gated for every backend except `dry_run`. */
      create: (config: FineTuneJobConfig, acknowledged: boolean) =>
        client.call('finetune.jobs.create', {
          ...config,
          acknowledged_data_leaves_device: acknowledged,
        }) as Promise<{ job: FineTuneJob }>,
      status: (jobId: string) =>
        client.call('finetune.jobs.status', { job_id: jobId }) as Promise<{ job: FineTuneJob }>,
      cancel: (jobId: string) =>
        client.call('finetune.jobs.cancel', { job_id: jobId }) as Promise<{ job: FineTuneJob }>,
    },
    /** GGUF / LoRA → `<DUDUCLAW_HOME>/models`, i.e. the local-models list. */
    import: (pathOrUrl: string) =>
      client.call('finetune.import', { path_or_url: pathOrUrl }) as Promise<{
        filename: string;
        path: string;
        size_bytes: number;
        models_dir: string;
        note: string;
      }>,
  },
  /** v1.53/54 task forward-model + calibration views — generic, per-agent
   *  (the LWM trading experiment is just one producer of this store). */
  forward: {
    summary: (agentId?: string) =>
      client.call('forward.summary', { agent_id: agentId ?? '' }) as Promise<{
        agents: ForwardAgentSummary[];
        window_scanned: number;
        window_cap: number;
      }>,
    recent: (agentId?: string, limit = 50) =>
      client.call('forward.recent', { agent_id: agentId ?? '', limit }) as Promise<{
        predictions: ForwardPredictionRow[];
      }>,
    /** Every round of one task's predict→act→observe→score loop. */
    chain: (taskId: string) =>
      client.call('forward.chain', { task_id: taskId }) as Promise<{ rounds: ForwardChainRound[] }>,
    /** Query-time skill verdict (Brier / Murphy / reliability bins / label). */
    calibration: (agentId: string) =>
      client.call('forward.calibration', { agent_id: agentId }) as Promise<{
        calibration: ForwardCalibration;
      }>,
    /** Learned state buckets, most-sampled first. */
    states: (agentId?: string, limit = 20) =>
      client.call('forward.states', { agent_id: agentId ?? '', limit }) as Promise<{
        states: ForwardStateRow[];
      }>,
  },
  /** Belief Loop — external-world prediction bookkeeping,
   *  parallel to `api.forward` above (design-market-belief-loop-2026-08). */
  belief: {
    recent: (agentId?: string, limit = 50) =>
      client.call('belief.recent', { agent_id: agentId ?? '', limit }) as Promise<{
        beliefs: BeliefRow[];
      }>,
    summary: (agentId: string) =>
      client.call('belief.summary', { agent_id: agentId }) as Promise<{ stats: BeliefStats }>,
  },
  /** Security audit dashboard (DESIGN-code-security-audit-2026-08 §3.1) —
   *  reports written by `duduclaw secaudit --save`. Manager+ gated
   *  server-side (`require_manager!()`), same bar as `forward`/`belief`. */
  secaudit: {
    reports: () =>
      client.call('secaudit.reports') as Promise<{ reports: SecauditReportRow[] }>,
    report: (file: string) =>
      client.call('secaudit.report', { file }) as Promise<{ report: SecauditReport }>,
    /** Operator confirm/suppress/refute decision on one finding. Returns the
     *  server's updated finding object so the caller can reconcile its
     *  optimistic update rather than assume the write matched intent. */
    findingStatus: (file: string, findingId: string, status: SecauditFindingStatus) =>
      client.call('secaudit.finding_status', {
        file,
        finding_id: findingId,
        status,
      }) as Promise<{ success: boolean; file: string; finding: SecauditFinding }>,
  },
  evolution: {
    status: () =>
      client.call('evolution.status') as Promise<{
        enabled: boolean;
        mode: string;
        total_agents: number;
        gvu_enabled_count: number;
        /** AEE rounds recorded in the experiment log (all agents). */
        total_rounds: number;
        /** Of those, rounds that committed playbook deltas. */
        applied_rounds: number;
        agents: Array<{
          agent_id: string;
          gvu_enabled: boolean;
          cognitive_memory: boolean;
          max_silence_hours: number;
        }>;
      }>,
    /** AVO §2.4 stagnation detector snapshot. Empty `agentId` scopes to every
     *  registered agent (one snapshot per agent, in registry order). */
    stagnation: (agentId?: string) =>
      client.call('evolution.stagnation', { agent_id: agentId ?? '' }) as Promise<{
        snapshots: EvolutionStagnationSnapshot[];
      }>,
    /** WP0.6 Verifier rejection distribution over a trailing window. */
    telemetry: (agentId?: string, days = 7) =>
      client.call('evolution.telemetry', { agent_id: agentId ?? '', days }) as Promise<EvolutionTelemetrySummary>,
  },
  /** Playbook — gene-shaped experience entries the AEE evolution loop writes
   *  instead of rewriting SOUL.md (TODO-evolution-v3-2026-08.md §Phase 1). */
  playbook: {
    list: (agentId: string) =>
      client.call('playbook.list', { agent_id: agentId }) as Promise<{
        agent_id: string;
        entries: PlaybookEntry[];
      }>,
    /** Human-initiated terminal retirement of one entry. */
    retire: (agentId: string, id: string, reason?: string) =>
      client.call('playbook.retire', { agent_id: agentId, id, reason: reason ?? '' }) as Promise<{
        success: boolean;
        retired: boolean;
        reason?: string;
      }>,
    /** Lossless GEP-gene-shaped JSON export (local schema alignment, D5=B — no hub I/O). */
    export: (agentId: string) =>
      client.call('playbook.export', { agent_id: agentId }) as Promise<{
        agent_id: string;
        gene_schema: string;
        genes: unknown[];
      }>,
  },
  /** Delegation permissions (WP21 §2.8) — owner/admin only, gateway-side gated.
   *  `allow` holds unordered agent-id pairs; a pair means the two may hand work
   *  to each other in both directions. */
  adminAi: {
    get: () => client.call('admin_ai.get', {}) as Promise<AdminAiSettings>,
    set: (params: AdminAiUpdate) => client.call('admin_ai.set', { ...params }) as Promise<AdminAiSettings>,
  },
  delegation: {
    get: () =>
      client.call('delegation.get') as Promise<DelegationSettings>,
    set: (params: { expected_hash: string; policy?: DelegationPolicy; allow?: Array<[string, string]>; unrestricted_roles?: DelegationRole[]; allow_one_way?: Array<[string, string]>; acknowledge_risk?: boolean }) =>
      client.call('delegation.set', params) as Promise<{
        success: boolean;
        policy: DelegationPolicy;
        allow: Array<[string, string]>;
        applied: boolean;
        unrestricted_roles: DelegationRole[];
        allow_one_way: Array<[string, string]>;
      }>,
    /** Read-only effective delegation for one employee (Manager+ with view access). */
    effective: (agentId: string) =>
      client.call('delegation.effective', { agent_id: agentId }) as Promise<DelegationEffective>,
  },
  /** v1.54 校準式預測 + held-out 學習閘 全域開關 (admin only). */
  taskForwardModel: {
    get: () =>
      client.call('task_forward_model.get') as Promise<TaskForwardModelSettings>,
    set: (params: Partial<TaskForwardModelSettings>) =>
      client.call('task_forward_model.set', params) as Promise<
        TaskForwardModelSettings & { success: boolean; enabled_requires_restart: boolean }
      >,
  },
  system: {
    backgroundFailures: () =>
      client.call('system.background_failures', {}) as Promise<{ failures: BackgroundJobFailure[] }>,
    companyTimezone: () =>
      client.call('system.company_timezone', {}) as Promise<{
        timezone: string | null;
        status: 'set' | 'unset' | 'invalid';
        source: 'detected_at_upgrade' | null;
      }>,
    status: () =>
      client.call('system.status') as Promise<SystemStatus>,
    /** Login/boot autostart registration state (admin). */
    autostartStatus: () =>
      client.call('system.autostart.status') as Promise<AutostartStatus>,
    /** Register/unregister the gateway to start at login/boot (admin).
     *  Registration only — never starts or stops the running gateway. */
    autostartSet: (enabled: boolean) =>
      client.call('system.autostart.set', { enabled }) as Promise<AutostartStatus>,
    /** RM-166: accept unverified AI-employee identities for at most 30 days
     *  (admin). Needs the caller's own current password (step-up); audited. */
    identityGraceStart: (password: string, days?: number, code?: string) =>
      client.call('system.identity_grace_start', {
        password,
        ...(code ? { code } : {}),
        ...(days !== undefined ? { days } : {}),
      }) as Promise<IdentityGraceResult>,
    /** RM-166: end the identity grace now — strict mode again (admin). */
    identityGraceEnd: () =>
      client.call('system.identity_grace_end', {}) as Promise<IdentityGraceResult>,
    doctor: () =>
      // Extended timeout: the gateway runs live probes concurrently (MCP
      // server cold-start ~10s, grok -p ping ~15s+version 5s) — worst case
      // ~20s, above the 30s default's comfort zone once queueing is added.
      client.call('system.doctor', {}, false, 60000) as Promise<{
        checks: DoctorCheck[];
        summary: { pass: number; warn: number; fail: number };
      }>,
    doctorRepair: () =>
      client.call('system.doctor_repair'),
    /** Counts of Grok files left under DuDuClaw employee directories. No contents. */
    grokLeftoversScan: () =>
      client.call('system.grok_leftovers.scan', {}) as Promise<GrokLeftoverScan>,
    /** Password-only step-up. The gateway accepts this only when the admin has no MFA factor. */
    grokLeftoversStepUp: (password: string) =>
      client.call('system.grok_leftovers.step_up', { password }) as Promise<GrokLeftoverStepUp>,
    /** Deletes the scan's folders after a fresh admin step-up. */
    grokLeftoversPurge: (scanId: string, stepUpCsrf: number[]) =>
      client.call('system.grok_leftovers.purge', {
        scan_id: scanId,
        step_up_csrf: stepUpCsrf,
      }) as Promise<GrokLeftoverPurge>,
    version: () =>
      client.call('system.version') as Promise<{
        version: string;
        auto_update: boolean;
        edition: string;
        edition_profile?: EditionProfile;
      }>,
    config: () =>
      client.call('system.config') as Promise<{
        config?: string;
        /** Global utility provider, canonicalized; removed providers are retained for explicit repair. */
        utility_provider?: string;
        voice?: Partial<VoiceSettings> | null;
        transcription?: { engine: 'gemini' | 'google_stt' | 'whisper'; model: string | null; max_bytes: number; google_stt?: { project_id: string; location: string; bucket: string; language: string; model: string; diarization: boolean } } | null;
        transcription_error?: string | null;
        // Structured [gateway] allowed_origins for the remote-access allowlist UI.
        allowed_origins?: string[];
        // Structured [skills] gap_digest_enabled for the daily skill-gap digest toggle.
        gap_digest_enabled?: boolean;
        // Structured [memory] novelty_gate for the memory-dedup-gate toggle
        // (absent ⇒ true, matching the gateway's fail-closed default).
        novelty_gate_enabled?: boolean;
        // RM-039 structured [memory_privacy] (effective config; an invalid
        // or unreadable one reports the defaults with load_state 'failed_closed').
        memory_privacy?: MemoryPrivacySettings;
        // Structured [miniapp] enabled for the Telegram Mini App toggle (S20;
        // absent ⇒ false, matching `miniapp::enabled`'s opt-in default).
        miniapp_enabled?: boolean;
        // Structured [external_status] enabled (RM-064; absent ⇒ false).
        // Written back through `updateConfig({ external_status_enabled })`.
        external_status_enabled?: boolean;
        member_api_keys_enabled?: boolean;
        // Structured [notify] daily_digest for the daily-digest toggle
        // (W2-8; absent ⇒ false/"09:00", matching `DigestConfig::default()`).
        daily_digest_enabled?: boolean;
        daily_digest_at?: string;
      }>,
    setTranscriptionCredential: (googleSttKey: string) =>
      client.call('transcription_credentials.set', { google_stt_key: googleSttKey }) as Promise<{ success: boolean }>,
    clearTranscriptionCredential: () =>
      client.call('transcription_credentials.clear', {}) as Promise<{ success: boolean }>,
    updateConfig: (fields: Record<string, unknown>) =>
      client.call('system.update_config', fields) as Promise<{ success: boolean; changes: string[]; applied?: boolean; hot_reloaded?: string[]; /** v1.68: keys that only apply after a gateway restart. */ restart_required?: string[] }>,
    /** RM-039: replace `[memory_privacy]` (validated server-side; unknown categories are refused). */
    updateMemoryPrivacy: (settings: MemoryPrivacyUpdate) =>
      client.call('system.update_config', { memory_privacy: settings }) as Promise<{ success: boolean; changes: string[] }>,
    checkUpdate: () =>
      client.call('system.check_update') as Promise<{
        available: boolean;
        current_version: string;
        latest_version: string;
        release_notes: string;
        published_at: string;
        download_url: string;
        install_method: string;
        auto_update: boolean;
        /** Non-null when a newer binary is already on disk — restart to apply. */
        restart_pending_version?: string | null;
        /**
         * Which channel can actually install this update:
         * - `control_plane` — an enterprise update provider is configured.
         * - `github` — the public release channel (CE).
         * - `none` — enterprise binary with no update channel wired up: the new
         *   version is real, but nothing here can install it, so the install
         *   button must not be offered.
         */
        update_channel?: 'control_plane' | 'github' | 'none' | 'protected';
        /**
         * True when this gateway is running inside a container (`/.dockerenv`
         * or `DUDUCLAW_IN_CONTAINER`). The image is immutable — an in-process
         * binary swap never sticks — so the dashboard shows an `update.sh` /
         * image-rebuild guidance card instead of an install button. Absent on
         * older gateways ⇒ treated as `false`.
         */
        containerized?: boolean;
        /** macOS: running from the signed DuDuClaw Gateway.app (RM-155). */
        macos_bundle?: boolean;
        /** macOS bare standalone/npm install: offer `system.migrate_bundle`. */
        macos_bundle_migratable?: boolean;
        /** One-time notice after a migration (macOS asks for folder access once). */
        macos_bundle_notice?: string | null;
      }>,
    /**
     * macOS: move a bare install into DuDuClaw Gateway.app (same verification
     * as an update) and relaunch. Long timeout for the same reason as
     * `applyUpdate`.
     */
    migrateBundle: () =>
      client.call('system.migrate_bundle', {}, false, 600000) as Promise<{
        success: boolean;
        message: string;
        needs_restart: boolean;
        restart_hint?: string | null;
      }>,
    /**
     * Installing an update = download + checksum + signature + extract + swap,
     * and the download stage now retries transient failures twice (5s / 15s
     * back-off, `updater::DOWNLOAD_RETRY_DELAYS_SECS`) on top of a 300s HTTP
     * timeout per attempt. The default 30s RPC timeout would abandon a request
     * the gateway is still working on and paint the button red while the
     * install actually completed — the shape of the 2026-08-04 "failed once,
     * worked on retry" field report. 10 minutes covers the worst legitimate
     * case; the gateway's own timeouts still bound it from the other side.
     */
    applyUpdate: (requestId?: string) =>
      client.call('system.apply_update', requestId ? { request_id: requestId } : {}, false, 600000) as Promise<{
        success: boolean;
        message: string;
        needs_restart: boolean;
        restart_hint?: string | null;
        protected_request_id?: string;
        protected_state?: ProtectedUpdateResult['protected_state'];
      }>,
    protectedUpdateStatus: (requestId: string) =>
      client.call('system.protected_update_status', { request_id: requestId }) as Promise<ProtectedUpdateResult>,
    /**
     * Restart onto the binary already on disk (`restart_pending_version`).
     * Refused unless that version differs from the running one, and on
     * containers / desktop sidecars, which restart through their own owner.
     */
    restartPendingUpdate: () =>
      client.call('system.restart_pending_update', {}) as Promise<{
        success: boolean;
        version: string;
        needs_restart: boolean;
      }>,
  },
  cron: {
    list: () =>
      client.call('cron.list') as Promise<{
        tasks: Array<{
          id: string;
          name?: string;
          agent_id: string;
          cron: string;
          schedule?: string;
          creator_access_lost?: boolean | null;
          cron_timezone?: string | null;
          task?: string;
          enabled: boolean;
          can_trial?: boolean;
          last_run_at?: string | null;
          last_status?: string | null;
          skip_reason?: 'timezone_or_interval' | null;
          last_delivery_status?: string | null;
          last_delivery_reason?: string | null;
          queue_run_id?: string | null;
          queue_state?:
            | 'queued'
            | 'running'
            | 'completed'
            | 'failed'
            | 'queue_timed_out'
            | 'cancelled'
            | 'interrupted_by_restart'
            | null;
          queue_status?: string | null;
          queue_substatus?: string | null;
          enqueued_at?: string | null;
          started_at?: string | null;
          finished_at?: string | null;
          queue_position?: number | null;
          deferred_secs?: number | null;
        }>;
        queue_summary?: {
          max_concurrent: number;
          max_concurrent_cron: number;
          queued_count: number;
          running_count: number;
          deferred_count: number;
          oldest_queued_at?: string | null;
        } | null;
      }>,
    queueStatus: () =>
      client.call('cron.queue_status') as Promise<{
        max_concurrent: number;
        max_concurrent_cron: number;
        max_queue_wait_secs: number;
        max_queue_depth: number;
        max_defer_secs: number;
        interactive_priority: boolean;
        interactive_cron_concurrency: number;
        interactive_cooldown_secs: number;
        interactive_active_turns: number;
        interactive_busy: boolean;
        queued_count: number;
        running_count: number;
        deferred_count: number;
        oldest_queued_at?: string | null;
      }>,
    cancelQueued: (runId: string) =>
      client.call('cron.cancel_queued', { run_id: runId }) as Promise<{
        success: boolean;
        cancelled: boolean;
        run_id: string;
      }>,
    add: (params: { name: string; agent_id: string; cron: string; task?: string }) =>
      client.call('cron.add', params) as Promise<{ zone_note?: string | null }>,
    update: (
      id: string,
      params: {
        name?: string;
        agent_id?: string;
        cron?: string;
        task?: string;
        enabled?: boolean;
      }
    ) => client.call('cron.update', { id, ...params }),
    pause: (id: string) =>
      client.call('cron.pause', { id }),
    resume: (id: string) =>
      client.call('cron.resume', { id }),
    remove: (id: string) =>
      client.call('cron.remove', { id }),
    /** Trigger a single immediate ("test") execution of a routine.
     *  `requestId` identifies one press: a retry of the same press sends the
     *  same id and reconnects to the same run (required for a routine bound
     *  to a workflow). */
    runNow: (id: string, requestId: string, trial = false) =>
      client.call('cron.run_now', { id, request_id: requestId, ...(trial ? { trial: true } : {}) }) as Promise<{
        success: boolean;
        id: string;
        name: string;
        request_id?: string;
        run_id?: string | null;
        run_status?: string | null;
      }>,
    /** Built-in office scheduling templates for prefilling the create dialog. */
    templates: () =>
      client.call('cron.templates') as Promise<{
        templates: Array<{
          id: string;
          name: string;
          cron: string;
          description: string;
          prompt: string;
        }>;
      }>,
  },
  heartbeat: {
    status: () =>
      client.call('heartbeat.status') as Promise<{ heartbeats: HeartbeatInfo[] }>,
    trigger: (agentId: string) =>
      client.call('heartbeat.trigger', { agent_id: agentId }) as Promise<{ success: boolean }>,
  },
  credentials: {
    auditList: (params: CredentialAuditQuery = {}) =>
      client.call('credentials.audit_list', { ...params }) as Promise<CredentialAuditReport>,
    auditGet: (id: string) =>
      client.call('credentials.audit_get', { id }) as Promise<ChatCredential>,
    auditUpdate: (params: { id: string; service?: string; note?: string; status?: ChatCredentialStatus }) =>
      client.call('credentials.audit_update', params) as Promise<ChatCredential>,
  },
  security: {
    egressShadowReport: (days: 7 | 30 = 7) =>
      client.call('security.egress_shadow_report', { days }) as Promise<EgressShadowReport>,
    auditVerify: () =>
      client.call('security.audit_verify') as Promise<SecurityAuditVerification>,
    auditLog: (limit = 50) =>
      client.call('security.audit_log', { limit }) as Promise<{ events: AuditEvent[] }>,
    status: () =>
      client.call('security.status') as Promise<{
        // G2 (2026-09 feature audit): `credential_proxy` / `mount_guard`
        // removed — their Rust modules were deleted and the values measured
        // something other than what the names claimed.
        rbac: Array<{
          agent_id: string; role: string;
          tool_use: boolean; web_access: boolean;
          file_write: boolean; shell_exec: boolean; delegate: boolean;
        }>;
        rate_limiter: { requests_per_minute: number; concurrent_requests: number };
        soul_drift: Array<{ agent_id: string; soul_exists: boolean; gvu_enabled: boolean }>;
      }>,
    /** Read-only scan of config.toml for plaintext credentials — paths only,
     *  never values (WP-K). */
    credentialHygiene: () =>
      client.call('security.credential_hygiene') as Promise<CredentialHygieneReport>,
    /** Removes ONLY plaintext fields that already have a confirmed `_enc`
     *  twin; auto-backs up config.toml first. Fields with no twin are left
     *  for manual handling (see `CredentialFinding.has_enc_twin`). */
    credentialCleanup: () =>
      client.call('security.credential_cleanup') as Promise<CredentialCleanupResult>,
    /** Every credential field with its source verdict — no values, and no
     *  backend round-trips (WP-H1 P1). */
    credentialInventory: () =>
      client.call('security.credential_inventory') as Promise<CredentialInventoryReport>,
    /** B2c: where person-identity credentials are protected (no key material). */
    credentialProtection: () =>
      client.call('security.credential_protection') as Promise<CredentialProtectionStatus>,
    /** Create the protected key in the OS keychain. `reset` replaces a key
     *  that exists but cannot be used (voids credentials sealed with it). */
    credentialProtectionEnable: (reset = false) =>
      client.call('security.credential_protection_enable', { reset }) as Promise<CredentialProtectionStatus>,
    /** Remove the protected key; saved person credentials stop working. */
    credentialProtectionDisable: () =>
      client.call('security.credential_protection_disable', { confirm: true }) as Promise<CredentialProtectionStatus>,
  },
  audit: {
    unifiedLog: (params?: {
      limit?: number;
      sources?: UnifiedAuditSource[];
      severity_filter?: 'info' | 'warning' | 'critical';
      agent_id_filter?: string;
      tool_name_filter?: string;
    }) => client.call('audit.unified_log', params ?? {}) as Promise<UnifiedAuditResponse>,
    reliabilitySummary: (agentId: string, windowDays = 7) =>
      client.call('audit.reliability_summary', {
        agent_id: agentId,
        window_days: windowDays,
      }) as Promise<ReliabilitySummary>,
    evolutionQuery: (filter: EvolutionQueryFilter = {}) =>
      client.call('audit.evolution_query', { ...filter }) as Promise<EvolutionQueryResult>,
  },
  tools: {
    thirdPartyRows: (agentId: string) =>
      client.call('tools.third_party_rows', { agent_id: agentId }) as Promise<ThirdPartyPermissionRows>,
    refreshThirdPartyTools: (agentId: string, server: string) =>
      client.call('company_tools.refresh_tools', { agent_id: agentId, server }) as Promise<unknown>,
    catalog: () =>
      client.call('tools.catalog') as Promise<{ tools: ToolCatalogEntry[] }>,
    /** Built-in tool catalog for the capability editor picker. Readable by any
     *  authenticated user (same tier as `agents.list`). */
    builtinCatalog: () =>
      client.call('tools.builtin_catalog') as Promise<{ tools: BuiltinToolEntry[] }>,
  },
  skillMarket: {
    /** `total_indexed === 0` means the market index itself never loaded (the
     *  GitHub refresh is best-effort and swallows its error) — a very
     *  different message than "your query matched nothing". */
    search: (query: string) =>
      client.call('skills.search', { query }) as Promise<{
        skills: SkillIndexEntry[];
        source?: string;
        total_indexed?: number;
      }>,
  },
  modelTiers: {
    get: (locale: string) =>
      client.call('model_tiers.get', { locale }) as Promise<ModelTiersSnapshot>,
    save: (snapshot: Pick<ModelTiersSnapshot, 'levels' | 'assign'>, expectedHash: string, locale: string) =>
      client.call('model_tiers.set', { ...snapshot, expected_hash: expectedHash, locale }) as Promise<ModelTiersSnapshot>,
    caps: () => client.call('model_tiers.caps.list') as Promise<{ caps: ModelTierCap[] }>,
    setCap: (scope: ModelTierCap['scope'], subject: string, levelId: string | null) =>
      client.call('model_tiers.caps.set', { scope, subject, level_id: levelId }) as Promise<{ success: boolean }>,
    me: (locale: string) => client.call('me.model_cap', { locale }) as Promise<{ effective_cap: string | null; levels: ModelTierLevel[] }>,
  },
  models: {
    list: (agentId?: string) =>
      (agentId ? client.call('models.list', { agent_id: agentId }) : client.call('models.list')) as Promise<{
        models: Array<{
          id: string;
          label: string;
          type: 'cloud' | 'local';
          provider?: string;
          runtime?: string;
          reasoning_levels?: string[];
          vendor?: string;
          has_account?: boolean;
          account_count?: number;
          tier?: { id: string; label: string } | null;
          within_cap?: boolean;
          /** Registry output price per 1M tokens; null when unknown. */
          output_price?: { per_million_tokens: number; currency: string } | null;
          /** Discovery source: live_api / cli_catalog / cli_bundled / cli_probe / help_parse / pty_probe / fallback. */
          source?: string;
          /** RFC3339 timestamp of the last probe for this provider. */
          fetched_at?: string;
          file?: string;
          size_bytes?: number;
        }>;
        brain_catalog?: BrainCatalog;
        default_local: string | null;
        /** RFC3339 timestamp of the whole discovery run. */
        discovered_at?: string;
      }>,
    /** Force a live re-probe of every installed CLI/API, then return the fresh list. */
    refresh: () =>
      client.call('models.refresh') as Promise<{
        models: Array<{
          id: string;
          label: string;
          type: 'cloud' | 'local';
          provider?: string;
          runtime?: string;
          reasoning_levels?: string[];
          vendor?: string;
          has_account?: boolean;
          account_count?: number;
          tier?: { id: string; label: string } | null;
          within_cap?: boolean;
          output_price?: { per_million_tokens: number; currency: string } | null;
          source?: string;
          fetched_at?: string;
          file?: string;
          size_bytes?: number;
        }>;
        brain_catalog?: BrainCatalog;
        default_local: string | null;
        discovered_at?: string;
      }>,
  },
  logs: {
    subscribe: () =>
      client.call('logs.subscribe'),
    unsubscribe: () =>
      client.call('logs.unsubscribe'),
  },
  browser: {
    auditLog: (limit = 20, agentId?: string) =>
      client.call('browser.audit_log', { limit, agent_id: agentId }) as Promise<{ entries: BrowserAuditEntry[] }>,
    emergencyStop: (action: 'status' | 'stop' | 'resume') =>
      client.call('browser.emergency_stop', { action }) as Promise<{ status: 'normal' | 'stopped' | 'unknown' }>,
    toolApprove: (
      action: 'list' | 'approve' | 'revoke',
      params?: {
        agent_id?: string;
        tool_name?: string;
        duration_minutes?: number;
        session_scoped?: boolean;
      }
    ) =>
      client.call('browser.tool_approve', { action, ...params }) as Promise<{ approvals: ToolApproval[] }>,
    browserbaseSessions: (
      action: 'list' | 'create' | 'close',
      params?: { limit?: number; session_id?: string }
    ) =>
      client.call('browser.browserbase_sessions', { action, ...params }) as Promise<{ sessions: BrowserbaseSession[] }>,
    browserbaseCost: (hours = 24) =>
      client.call('browser.browserbase_cost', { hours }) as Promise<BrowserbaseCostSummary>,
  },
  analytics: {
    summary: (period: 'day' | 'week' | 'month') =>
      client.call('analytics.summary', { period }) as Promise<{
        total_conversations: number;
        total_messages: number;
        auto_reply_rate: number;
        avg_response_ms: number;
        p95_response_ms: number;
        zero_cost_ratio: number;
        estimated_savings_cents: number;
        period: string;
      }>,
    conversations: () =>
      client.call('analytics.conversations') as Promise<{
        daily: Array<{ date: string; count: number; auto_count: number }>;
      }>,
    costSavings: () =>
      client.call('analytics.cost_savings') as Promise<{
        monthly: Array<{ month: string; human_cost: number; agent_cost: number; savings: number }>;
      }>,
  },
  // Cache-efficiency telemetry (CostTelemetry). `available:false` on every
  // response when telemetry isn't initialized.
  cost: {
    departmentSummary: (department: string, days: 7 | 30 | 90 = 30) =>
      client.call('cost.department_summary', { department, days }) as Promise<DepartmentCostSummary>,
    departmentRecent: (department: string, limit = 50) =>
      client.call('cost.department_recent', { department, limit }) as Promise<CostRecentResult & { department: string }>,
    summary: (hours = 24) =>
      client.call('cost.summary', { hours }) as Promise<CostSummary>,
    agents: (hours = 24) =>
      client.call('cost.agents', { hours }) as Promise<CostAgentsResult>,
    recent: (limit = 20) =>
      client.call('cost.recent', { limit }) as Promise<CostRecentResult>,
  },
  // Notification governance action-rate telemetry (W2-4/W2-8). Manager+
  // (aggregates across every agent) — same gate as `/reports` itself.
  notify: {
    stats: (days = 30) =>
      client.call('notify.stats', { days }) as Promise<NotifyStatsResponse>,
  },
  billing: {
    usage: () =>
      client.call('billing.usage') as Promise<BillingUsage>,
    history: () =>
      client.call('billing.history') as Promise<{ invoices: BillingInvoice[] }>,
  },
  // WP14-T14.7 — HITL approval center. `list` is manager-gated; `decide` errors
  // on already-terminal requests or board-kind requests without admin scope.
  me: {
    tools: {
      list: () => client.call('me.tools.list', {}) as Promise<{ connections: MemberToolAccount[] }>,
      start: (server: string) => client.call('me.tools.connect_start', {
        server, redirect_origin: dashboardBaseUrl(),
      }) as Promise<MemberToolConnectStart>,
      finish: (server: string, state: string) => client.call('me.tools.connect_finish', { server, state }),
      paste: (server: string, url: string) => client.call('me.tools.connect_paste', { server, url }),
      disconnect: (server: string) => client.call('me.tools.disconnect', { server }) as Promise<{
        disconnected: true; provider_revocation: string;
      }>,
      consent: (server: string, agentId: string, allowed: boolean, confirmed: boolean) =>
        client.call('me.tools.consents.set', {
          server, agent_id: agentId, allowed, confirm_shared_access: confirmed,
        }),
    },
    approvals: {
      list: () => client.call('me.approvals.list', {}) as Promise<{ approvals: OwnerApprovalCard[] }>,
      get: (id: string) => client.call('me.approvals.get', { id }) as Promise<OwnerApprovalCard>,
      decide: (id: string, approve: boolean, expectedDigest: string, editNote?: string, standing?: StandingSendRequest) =>
        client.call('me.approvals.decide', {
          id, approve, expected_digest: expectedDigest,
          ...(editNote ? { edit_note: editNote } : {}),
          ...(standing ? { standing } : {}),
        }) as Promise<{ id: string; decided: 'approved' | 'denied' }>,
    },
  },
  approvals: {
    chatGet: (id: string) => client.call('approvals.get', { id }) as Promise<{ approvals: ApprovalItem[]; count: number }>,
    get: (id: string) => client.call('approvals.list', { id }) as Promise<{ approvals: ApprovalItem[]; count: number }>,
    /** `actionKind` (e.g. 'knowledge_quarantine') filters to one approval kind. */
    list: (agentId?: string, actionKind?: string, options?: { status?: 'pending' | 'decided'; limit?: number }) =>
      client.call('approvals.list', {
        ...(agentId ? { agent_id: agentId } : {}),
        ...(actionKind ? { action_kind: actionKind } : {}),
        ...options,
      }) as Promise<{
        approvals: ApprovalItem[];
        count: number;
      }>,
    /** `stepUpCsrf` (v1.81 P1 break-glass): an Admin deciding a Personal
     *  employee's card they do not own — see `lib/break-glass.ts`. */
    decide: (id: string, approve: boolean, reason?: string, expectedDigest?: string, stepUpCsrf?: number[], reachDigest?: string | null) =>
      client.call('approvals.decide', {
        id,
        approve,
        ...(expectedDigest ? { expected_digest: expectedDigest } : {}),
        ...(reachDigest ? { reach_digest: reachDigest } : {}),
        ...(reason ? { reason } : {}),
        ...(stepUpCsrf ? { step_up_csrf: stepUpCsrf } : {}),
      }) as Promise<{
        id: string;
        decided: 'approved' | 'denied';
        /** What the decision changed, shape varies by kind (e.g.
         *  `{ quarantine_promoted: n }` for a held knowledge conflict). */
        side_effect?: Record<string, unknown> | null;
      }>,
  },
  // W3-1 — read-only: conversations a human currently holds. See
  // `TakeoverListResponse` above for why there's no write twin.
  takeover: {
    list: () => client.call('takeover.list') as Promise<TakeoverListResponse>,
  },
  // WP14-T14.6 — budget incident console (manager-gated read).
  budget: {
    incidents: (limit?: number) =>
      client.call('budget.incidents', limit != null ? { limit } : {}) as Promise<{
        incidents: BudgetIncident[];
        by_agent: BudgetByAgent[];
      }>,
  },
  license: {
    /**
     * Read-only snapshot of the gateway LicenseRuntime. Returns
     * OpenSource defaults when no license is installed, so the caller
     * can render without conditional-loading the call.
     */
    status: (): Promise<LicenseSnapshot> =>
      client.call('license.status') as Promise<LicenseSnapshot>,
    /**
     * Admin-only: refresh the license from the vendor now (signed refresh,
     * rate-limited and single-flight on the gateway), then return the
     * snapshot plus the outcome. Seat limit and expiry apply immediately.
     */
    sync: async (): Promise<LicenseSyncResult> => {
      const result = await client.call('license.sync', {}) as LicenseSyncResult;
      if (result?.sync?.outcome === 'updated' || result?.sync?.outcome === 'revoked') {
        useBrandStore.getState().setBrand(null);
        await loadPublicBrand();
      }
      return result;
    },
    /** Machine fingerprint provided to the general distributor for licensing. */
    fingerprint: () =>
      client.call('license.fingerprint', {}) as Promise<{ fingerprint: string }>,
    /**
     * Install + hot-reload a license (admin-only). `key` accepts either the
     * base64 key blob or the full license JSON. Errors arrive as WsFrame
     * error strings, already localized zh-TW (bad signature / fingerprint
     * mismatch / expired / malformed). No gateway restart needed on success.
     */
    activate: async (key: string): Promise<{ success: boolean; status: LicenseSnapshot }> => {
      const result = await client.call('license.activate', { key }) as { success: boolean; status: LicenseSnapshot };
      if (result.success) {
        useBrandStore.getState().setBrand(null);
        await loadPublicBrand();
      }
      return result;
    },
  },
  companyTools: {
    list: () => callCompanyToolsAdminRpc<CompanyToolsList>('company_tools.list', {}),
    scanUnmanaged: (params?: { agent_id?: string; server?: string }) =>
      callCompanyToolsAdminRpc<CompanyToolsScanUnmanagedResult>(
        'company_tools.scan_unmanaged',
        params ? { ...params } : {},
      ),
    adoptBatch: (params: CompanyToolsAdoptBatchParams) =>
      callCompanyToolsAdminRpc<CompanyToolsAdoptBatchResult>(
        'company_tools.adopt_batch',
        { ...params },
        60000,
      ),
    enable: (params: CompanyToolEnableParams) =>
      callCompanyToolsAdminRpc<CompanyToolMutationResult>('company_tools.enable', { ...params }),
    disable: (server: string) =>
      callCompanyToolsAdminRpc<CompanyToolMutationResult>('company_tools.disable', { server }),
    assign: (server: string, agentId: string, definition?: McpServerDef) =>
      callCompanyToolsAdminRpc<CompanyToolMutationResult>('company_tools.assign', {
        server,
        agent_id: agentId,
        ...(definition ? { definition } : {}),
      }),
    unassign: (server: string, agentId: string) =>
      callCompanyToolsAdminRpc<CompanyToolMutationResult>('company_tools.unassign', { server, agent_id: agentId }),
    setAuthMode: (server: string, authMode: 'company' | 'member', acknowledgeSharedRisk = false) =>
      callCompanyToolsAdminRpc<CompanyToolMutationResult>('company_tools.set_auth_mode', {
        server,
        auth_mode: authMode,
        acknowledge_shared_risk: acknowledgeSharedRisk,
      }),
    reconfirm: (server: string, agentId: string, fingerprint: string) =>
      callCompanyToolsAdminRpc<CompanyToolMutationResult>('company_tools.reconfirm', {
        server,
        agent_id: agentId,
        fingerprint,
      }),
    refreshTools: (server: string, agentId: string) =>
      callCompanyToolsAdminRpc<CompanyToolMutationResult>('company_tools.refresh_tools', {
        server,
        agent_id: agentId,
      }),
    remove: (server: string) =>
      callCompanyToolsAdminRpc<CompanyToolMutationResult>('company_tools.remove', { server, confirmed: true }),
    rebuild: () =>
      callCompanyToolsAdminRpc<CompanyToolMutationResult>('company_tools.rebuild', { confirmed: true }),
  },
  marketplace: {
    list: () =>
      client.call('marketplace.list') as Promise<{ servers: MarketplaceServer[] }>,
    /** v1.68: `env` carries a typed value for every name in the item's
     *  `required_env` (the gateway refuses the install otherwise). */
    install: (id: string, agentId: string, env?: Record<string, string>) =>
      client.call('marketplace.install', {
        id,
        agent_id: agentId,
        ...(env && Object.keys(env).length > 0 ? { env } : {}),
      }) as Promise<{ success: boolean; agent_id: string }>,
  },
  odooAccess: {
    get: () => client.call('odoo.access_get', {}) as Promise<OdooAccess>,
    set: (patch: OdooAccessPatch) => client.call('odoo.access_set', { ...patch }) as Promise<OdooAccess>,
  },
  odoo: {
    permissionOptions: () => client.call('odoo.permission_options') as Promise<OdooPermissionOptions>,
    // The gateway scans each effective identity in bounded batches.
    scanSchema: () => client.call('odoo.schema_scan', {}, false, 3600000) as Promise<OdooSchemaScanResult>,
    status: () =>
      client.call('odoo.status') as Promise<OdooStatus>,
    config: () =>
      client.call('odoo.config') as Promise<OdooConfig | null>,
    configure: (config: OdooConfigUpdate) =>
      client.call('odoo.configure', { ...config }) as Promise<{ success: boolean }>,
    test: (params?: OdooTestParams) =>
      client.call('odoo.test', params ? { ...params } : {}) as Promise<{
        success: boolean;
        message: string;
      }>,
    /** Per-agent credential override. `configured:false` = inherits global. */
    agentAccessSet: (params: OdooAgentAccessSet) =>
      client.call('odoo.agent_access_set', { ...params }) as Promise<OdooAgentAccessResult>,
    agentConfigGet: (agentId: string) =>
      client.call('odoo.agent_config_get', { agent_id: agentId }) as Promise<OdooAgentConfig>,
    /** api_key/password write-only: new value sets, '' clears, omit keeps. */
    agentConfigSet: (params: OdooAgentConfigSet) =>
      client.call('odoo.agent_config_set', { ...params }) as Promise<OdooAgentConfigSetResult>,
    agentTest: (agentId: string) =>
      client.call('odoo.agent_test', { agent_id: agentId }) as Promise<{
        success: boolean;
        message: string;
      }>,
    /** Introspect models/fields, write a schema summary to the wiki, and
     *  return a lightweight model list. Metadata only — no business rows. */
    discoverSchema: (maxModels?: number) =>
      client.call(
        'odoo.discover_schema',
        maxModels ? { max_models: maxModels } : {},
      ) as Promise<OdooDiscoverSchemaResult>,
    /** Website Live Chat bridge settings + live status. */
    livechatGet: () => client.call('odoo.livechat.get') as Promise<OdooLivechatGetResult>,
    livechatStatus: () =>
      client.call('odoo.livechat.status') as Promise<OdooLivechatStatusResult>,
    /** `bot_api_key`: a new value sets it, omitted keeps the stored one. */
    livechatSet: (config: OdooLivechatConfig, botApiKey?: string, clearBotApiKey?: boolean) =>
      client.call('odoo.livechat.set', {
        config,
        ...(botApiKey ? { bot_api_key: botApiKey } : {}),
        ...(clearBotApiKey ? { clear_bot_api_key: true } : {}),
      }) as Promise<{ saved: boolean }>,
    /** Sign in as the bot and list channels / chatbots / users. Read-only. */
    livechatTest: (params: { bot_username?: string; bot_api_key?: string }) =>
      client.call('odoo.livechat.test', { ...params }) as Promise<OdooLivechatTestResult>,
    livechatResume: (sessionId: number) =>
      client.call('odoo.livechat.resume', { session_id: sessionId }) as Promise<{ resumed: boolean }>,
  },
  /** Read-only SQL data sources (`config.toml [db_sources.*]`). Admin only.
   *  The connection string is never returned — `url_status` says whether one
   *  is set and where it lives. */
  dbSources: {
    list: () => client.call('db_sources.list') as Promise<DbSourceListResult>,
    /** Connect + SELECT 1 + list tables. Writes nothing. */
    test: (params: DbSourceTestParams) =>
      client.call('db_sources.test', { ...params }) as Promise<DbSourceTestResult>,
    /** Create or replace a source. Refuses to save what it cannot connect to
     *  unless `skip_test` is set. */
    upsert: (params: DbSourceUpsert) =>
      client.call('db_sources.upsert', { ...params }) as Promise<{
        success: boolean;
        name: string;
      }>,
    remove: (name: string) =>
      client.call('db_sources.remove', { name }).then(notifyDisconnectForget) as Promise<{
        success: boolean;
        name: string;
        /** Agent ids whose grant to this source was revoked as a side effect
         *  of removing it (their `capabilities.db_sources` no longer lists
         *  it — nothing left for them to lose access to). */
        revoked_from: string[];
        /** Agent ids the revoke could NOT be written for (e.g. that agent's
         *  own config failed to save) — only present when non-empty. Those
         *  agents still had `revoked_from` intended for them, but their
         *  `capabilities.db_sources` may still list the now-deleted source. */
        revoke_failed?: string[];
      }>,
    /** Tables and columns the source exposes, for a table/column picker. */
    tables: (name: string) =>
      client.call('db_sources.tables', { name }) as Promise<{ tables: DbSourceTable[] }>,
    /** Which AI employees may use each configured source — the source-side
     *  view of the same deny-by-default relation `agents.update
     *  capabilities.db_sources` writes from the agent side. Admin only. */
    grants: {
      list: () => client.call('db_sources.grants.list') as Promise<DbSourceGrantsListResult>,
      /** Replace the full set of agents allowed to use one source. */
      set: (params: { name: string; agents: string[] }) =>
        client.call('db_sources.grants.set', { ...params }) as Promise<DbSourceGrantsSetResult>,
    },
  },
  identity: {
    configGet: () =>
      client.call('identity.config_get') as Promise<IdentityConfig>,
    configSet: (config: IdentityConfigUpdate) =>
      client.call('identity.config_set', { ...config }) as Promise<{
        success: boolean;
        changes: string[];
      }>,
    resolve: (identifier: string, channel?: string) =>
      client.call('identity.resolve', {
        identifier,
        ...(channel ? { channel } : {}),
      }) as Promise<IdentityResolveResult>,
  },
  /**
   * The two Google credential paths that need no per-customer OAuth client:
   * service-account domain-wide delegation and the Apps Script bridge. The
   * OAuth path keeps its own connect flow under `mcp.oauth.*`.
   *
   * `get` never returns the stored bridge secret — only whether one is set.
   */
  googleCredentials: {
    setChatSend: (enabled: boolean) => client.call('google.integration.set', { chat_send: enabled }) as Promise<{ chat_send: boolean; changed: boolean }>,
    setChatRead: (chatRead: boolean) => client.call('google.integration.set', { chat_read: chatRead }) as Promise<{ chat_read: boolean; changed: boolean }>,
    setChatIdentityFromAccount: (enabled: boolean) =>
      client.call('google.integration.set', { chat_identity_from_account: enabled }) as Promise<{ chat_identity_from_account: boolean; changed: boolean }>,
    get: () => client.call('google.credentials.get') as Promise<GoogleCredentialsStatus>,
    set: (params: GoogleCredentialsInput) =>
      client.call('google.credentials.set', params).then(notifyDisconnectForget) as Promise<{ ok: boolean; mode: string; staged?: boolean }>,
    test: () =>
      client.call('google.credentials.test', {}, false, 90000) as Promise<{
        ok: boolean;
        result?: 'complete' | 'partial' | 'failed';
        path: string;
        account?: string | null;
        detail: string;
        services?: GoogleServiceProbe[];
      }>,
    /**
     * Flip `config.toml [integrations] google_workspace` — the master gate
     * that decides whether the 19 Google tools reach agents at all. Separate
     * from the credential itself: a credential can test green while the gate
     * is shut, which is exactly the dead end this control exists to remove.
     */
    setIntegration: (enabled: boolean) =>
      client.call('google.integration.set', { enabled }) as Promise<{
        enabled: boolean;
        changed: boolean;
      }>,
  },
  googleDriveWrite: {
    get: () => client.call('google.drive_write.get', {}) as Promise<DriveWriteStatus>,
    set: (params: DriveWriteForm & { acknowledge_risk?: boolean }) =>
      client.call('google.drive_write.set', { ...params }) as Promise<DriveWriteStatus>,
    consentHomeStart: (params: { redirect_origin: string; acknowledge_google_data: boolean; acknowledge_write: boolean }) =>
      client.call('google.drive_write.consent_home_start', { ...params }) as Promise<{
        authorization_url: string; state: string; completion: 'redirect' | 'paste'; redirect_uri: string; expires_in: number;
      }>,
    consentHomePaste: (url: string) => client.call('google.drive_write.consent_home_paste', { url }),
    consentHomeDisconnect: () => client.call('google.drive_write.consent_home_disconnect', {}),
  },
  /** Per-employee Google identity (B2a). Writes are admin-only. */
  googleIdentity: {
    delegation: () => client.call('google.delegation.get') as Promise<GoogleDelegationStatus>,
    importKey: (keyJson: string) =>
      client.call('google.delegation.import_key', { key_json: keyJson }) as Promise<{ key: GoogleDelegationKeyInfo }>,
    removeKey: () => client.call('google.delegation.remove_key', { confirm: true }).then(notifyDisconnectForget) as Promise<{ removed: boolean }>,
    setSettings: (params: { allowed_subject_domains?: string[]; allowed_domains?: string[]; default_identity?: 'home' | 'none' }) =>
      client.call('google.delegation.settings_set', { ...params }) as Promise<{
        default_identity: 'home' | 'none';
        allowed_subject_domains: string[];
      }>,
    get: (agentId: string) =>
      client.call('agents.google_identity_get', { agent_id: agentId }) as Promise<AgentGoogleIdentity>,
    set: (params: GoogleIdentitySetInput) =>
      client.call('agents.google_identity_set', { ...params }) as Promise<AgentGoogleIdentity>,
    test: (agentId: string) =>
      client.call('google.identity.test', { agent_id: agentId }) as Promise<{
        agent_id: string;
        email: string | null;
        ok: boolean;
        steps: GoogleIdentityTestStep[];
      }>,
  },
  chatLink: {
    setMemberPolicy: (enabled: boolean, expectedRevision: number, acknowledgeRisk: boolean) => client.call('me.chat_link.settings.set', {
      enabled, expected_revision: expectedRevision, acknowledge_risk: acknowledgeRisk,
    }) as Promise<ChatLinkList['member_self_linking']>,
    start: (channel: ChatLinkChannel) => client.call('me.chat_link.start', { channel }) as Promise<ChatLinkStart>,
    status: (handshakeId: string) => client.call('me.chat_link.status', { handshake_id: handshakeId }) as Promise<ChatLinkStatus>,
    confirm: (handshakeId: string) => client.call('me.chat_link.confirm', { handshake_id: handshakeId }) as Promise<{ confirmed: true }>,
    reject: (handshakeId: string) => client.call('me.chat_link.reject', { handshake_id: handshakeId }) as Promise<{ rejected: true }>,
    cancel: (handshakeId: string) => client.call('me.chat_link.cancel', { handshake_id: handshakeId }) as Promise<{ cancelled: true }>,
    list: () => client.call('me.chat_link.list', {}) as Promise<ChatLinkList>,
    remove: (channel: ChatLinkChannel, channelUserId: string) => client.call('me.chat_link.remove', { channel, channel_user_id: channelUserId }) as Promise<{ revoked: true }>,
  },
  personalGoogle: {
    writeConnectStart: (acknowledgeGoogleData: boolean, acknowledgeWrite: boolean) => client.call('me.google.write_connect_start', { redirect_origin: window.location.origin, acknowledge_google_data: acknowledgeGoogleData, acknowledge_write: acknowledgeWrite }) as Promise<{ authorization_url: string; state: string; completion: 'redirect' | 'paste'; redirect_uri: string; expires_in: number }>,
    writeDisconnect: () => client.call('me.google.write_disconnect', { confirm: true }) as Promise<{ disconnected: true; provider_note?: string | null }>,
    writeConfirmations: () => client.call('me.google.write_confirmations', {}) as Promise<{ requests: DriveWriteConfirmation[] }>,
    writeConfirm: (id: string, approve: boolean) => client.call('me.google.write_confirm', { id, approve }) as Promise<{ decided: boolean }>,
    chatConfirmations: () => client.call('me.google.chat_confirmations', {}) as Promise<{ requests: { id: string; employee: string; account: string; space: string; thread: string | null; text_display: string; expires_at: string }[] }>,
    confirmChat: (id: string, approve: boolean) => client.call('me.google.chat_confirm', { id, approve }) as Promise<{ decided: boolean }>,
    status: () => client.call('me.google.status') as Promise<PersonalGoogleStatus>,
    start: (acknowledgeGoogleData: boolean, meetingRecordings = false, driveTools = false, chatSend = false) => client.call('me.google.connect_start', { redirect_origin: dashboardBaseUrl(), acknowledge_google_data: acknowledgeGoogleData, ...(meetingRecordings ? { meeting_recordings: true } : {}), ...(driveTools ? { drive_tools: true } : {}), ...(chatSend ? { chat_send: true } : {}) }) as Promise<{ authorization_url: string; state: string; completion: 'redirect' | 'paste'; redirect_uri: string; expires_in: number }>,
    finish: (state: string) => client.call('me.google.connect_finish', { state }),
    paste: (url: string) => client.call('me.google.connect_paste', { url }),
    disconnect: () => client.call('me.google.disconnect', { confirm: true }).then(notifyDisconnectForget) as Promise<{provider_revoked:boolean;provider_note:string|null}>,
    consent: (agentId: string, allowed: boolean) => client.call('me.google.consents.set', { agent_id: agentId, allowed, confirm_shared_access: allowed }),
    primaryOwner: (agentId: string, userId: string) => client.call('agents.primary_owner_set', { agent_id: agentId, user_id: userId }),
    disconnectUser: (userId: string) => client.call('users.google_disconnect', { user_id: userId, confirm: true }).then(notifyDisconnectForget),
  },
  /** RM-039 "my memory": what AI employees automatically remember about the caller. */
  myMemory: {
    list: (params: { cursor?: string | null; limit?: number } = {}) =>
      client.call('me.memory.list', {
        ...(params.cursor ? { cursor: params.cursor } : {}),
        ...(params.limit !== undefined ? { limit: params.limit } : {}),
      }) as Promise<MyMemoryListResult>,
    fromConversations: (params: { cursor?: string | null; limit?: number } = {}) =>
      client.call('me.memory.from_conversations', {
        ...(params.cursor ? { cursor: params.cursor } : {}),
        ...(params.limit !== undefined ? { limit: params.limit } : {}),
      }) as Promise<MyConversationMemoryResult>,
    forget: (id: string) =>
      client.call('me.memory.forget', { id }) as Promise<MyMemoryForgetResult>,
  },
  mcp: {
    list: () =>
      client.call('mcp.list') as Promise<{ agents: McpAgentConfig[]; catalog: McpCatalogItem[] }>,
    probe: (agentId: string, serverName: string) =>
      client.call('mcp.probe', { agent_id: agentId, server_name: serverName }) as Promise<McpStartResult>,
    update: (agentId: string, action: 'add' | 'edit' | 'remove', serverName: string, serverDef?: McpServerDef) =>
      client.call('mcp.update', {
        agent_id: agentId,
        action,
        server_name: serverName,
        ...(serverDef ? { server_def: serverDef } : {}),
      }).then(notifyDisconnectForget) as Promise<{ success: boolean; probe?: McpStartResult }>,
    oauthProviders: () =>
      client.call('mcp.oauth.providers') as Promise<{ providers: McpOAuthProvider[] }>,
    oauthStart: (providerId: string, clientId?: string, clientSecret?: string, acknowledgeGoogleData?: boolean) =>
      client.call('mcp.oauth.start', {
        provider_id: providerId,
        ...(clientId ? { client_id: clientId } : {}),
        ...(clientSecret ? { client_secret: clientSecret } : {}),
        ...(acknowledgeGoogleData === undefined ? {} : { acknowledge_google_data: acknowledgeGoogleData }),
      }) as Promise<{ auth_url: string; state: string }>,
    oauthStatus: (providerId: string) =>
      client.call('mcp.oauth.status', { provider_id: providerId }) as Promise<{
        /** Connection state — true while a refresh token can renew the access token. */
        authenticated: boolean;
        /** Whether the access token itself is still fresh (it lasts ~1h on Google). */
        access_token_valid?: boolean;
        can_refresh?: boolean;
        error_code?: 'access_denied' | 'admin_policy_enforced' | 'invalid_scope' | 'other' | null;
        needs_reconnect?: boolean;
        testing_warning?: boolean;
        testing?: boolean;
        connected_at?: string | null;
        expires_at: string | null;
        scopes?: string[];
      }>,
    oauthRevoke: (providerId: string) =>
      client.call('mcp.oauth.revoke', { provider_id: providerId }).then(notifyDisconnectForget) as Promise<{ success: boolean }>,
    importFetch: (url: string) =>
      client.call('mcp.import.fetch', { url }) as Promise<McpImportFetchResult>,
    importInstall: (params: {
      agent_id: string;
      server_name: string;
      server_def: McpServerDef;
      add_to_catalog?: boolean;
      description?: string;
      source_url?: string;
    }) =>
      client.call('mcp.import.install', params) as Promise<{
        success: boolean;
        agent_id: string;
        server_name: string;
        catalog_added: boolean;
        warning?: string;
      }>,
    /** Search the official MCP Registry (read-only, cached ~10 min server-side). */
    registrySearch: (query: string, cursor?: string | null) =>
      client.call('mcp.registry_search', {
        query,
        ...(cursor ? { cursor } : {}),
      }) as Promise<McpRegistrySearchResult>,
    /** Install a Registry server; non-admins get an install request instead. */
    registryInstall: (params: {
      name: string;
      version?: string;
      agent_id: string;
      remote?: boolean;
      server_name?: string;
      env?: Record<string, string>;
    }) =>
      client.call('mcp.registry_install', params) as Promise<{
        mode: 'installed' | 'requested';
        server_name?: string;
        agent_id?: string;
        remote: boolean;
        remote_needs_bearer: boolean;
        remote_headers?: McpRegistryHeader[];
        needs_connect?: boolean;
        request_id?: string;
        registry_name: string;
        registry_version: string;
      }>,
    /** Admin: connect a remote MCP server for an agent (OAuth returns an authorize URL). */
    remoteConnect: (params: {
      agent_id: string;
      name: string;
      url?: string;
      auth: McpRemoteAuth;
      bearer?: string;
      redirect_origin?: string;
      client_id?: string;
      client_secret?: string;
      /** Extra request headers, stored encrypted; omitted = keep the stored ones. */
      headers?: Record<string, string>;
      server_stream?: boolean;
    }) => client.call('mcp.remote_connect', params) as Promise<McpRemoteConnectResult>,
    /** Admin: finish a `completion: "paste"` sign-in with the URL from the browser's address bar. */
    remoteComplete: (callbackUrl: string) =>
      client.call('mcp.remote_complete', { callback_url: callbackUrl }) as Promise<{
        status: 'connected';
        agent_id: string;
        server: string;
      }>,
    /** Admin: connected remote servers (no secrets). */
    remoteStatus: (agentId?: string) =>
      client.call('mcp.remote_status', agentId ? { agent_id: agentId } : {}) as Promise<{
        servers: McpRemoteServerStatus[];
      }>,
    /** Admin: MCP Events subscriptions (no secrets). */
    eventsList: (agentId?: string) =>
      client.call('mcp.events_list', agentId ? { agent_id: agentId } : {}) as Promise<{
        subscriptions: McpEventSubscription[];
        public_base_url_set: boolean;
        public_base_url_problem: string | null;
      }>,
    /** Admin: subscribe a connected remote server's events. */
    eventsSubscribe: (params: {
      agent_id: string;
      server: string;
      event_types: string[];
      mode: 'explore' | 'normal';
      /** Default webhook. `auto` follows the server's own list. */
      delivery?: 'webhook' | 'poll' | 'auto';
      /** Subscription arguments per event name. */
      arguments?: Record<string, Record<string, unknown>>;
    }) => client.call('mcp.events_subscribe', params) as Promise<{ subscription: McpEventSubscription }>,
    /** Admin: the remote server's `events/list` (names, delivery modes, argument schemas). */
    eventsDiscover: (agentId: string, server: string) =>
      client.call('mcp.events_discover', { agent_id: agentId, server }) as Promise<{ events: McpEventDescriptor[] }>,
    eventsUnsubscribe: (id: string) =>
      client.call('mcp.events_unsubscribe', { id }) as Promise<{ success: boolean; upstream_acknowledged: boolean }>,
    eventsRotate: (id: string) =>
      client.call('mcp.events_rotate', { id }) as Promise<{ subscription: McpEventSubscription }>,
    /** Admin: third-party tools last listed for an agent, with derived effect class. */
    toolEffects: (agentId: string) =>
      client.call('mcp.tool_effects', { agent_id: agentId }) as Promise<{ servers: McpServerToolEffects[] }>,
    /** Admin: delete stored credentials; `forget` also removes the entry. */
    remoteDisconnect: (agentId: string, name: string, forget = false, forgetMemories = true) =>
      client.call('mcp.remote_disconnect', { agent_id: agentId, name, forget, forget_memories: forgetMemories }).then(notifyDisconnectForget) as Promise<{
        success: boolean;
        existed: boolean;
      }>,
    /** Non-admin: file an MCP install request for the manager→admin chain. */
    installRequest: (params: {
      agent_id: string;
      server_name: string;
      server_def: McpServerDef;
      add_to_catalog?: boolean;
      description?: string;
      source_url?: string;
    }) =>
      client.call('mcp.install_request', params) as Promise<InstallRequestFiled>,
  },
  installRequests: {
    /** Manager+: requests the caller can currently act on. */
    list: () =>
      client.call('install_requests.list') as Promise<{ requests: InstallRequestInfo[]; count: number }>,
    /** Any user: the caller's own requests + status. */
    mine: () =>
      client.call('install_requests.mine') as Promise<{ requests: InstallRequestInfo[]; count: number }>,
    /** Manager+: approve/deny; executes install on final approval. */
    decide: (id: string, approve: boolean, reason?: string) =>
      client.call('install_requests.decide', { id, approve, ...(reason ? { reason } : {}) }) as Promise<{
        status: string;
        stage?: string;
        executed?: boolean;
        detail?: unknown;
        warning?: string;
      }>,
  },
  /** Scheduled assignments: the caller's own; `scope: 'all'` lists
   *  everyone's for an Admin. */
  assignSchedules: {
    list: (scope: 'mine' | 'all' | 'accessible' = 'mine') =>
      client.call('assign_schedules.list', { scope }) as Promise<{
        schedules: AssignScheduleInfo[];
        max_active: number | null;
        min_interval_minutes: number | null;
      }>,
    pause: (id: string) =>
      client.call('assign_schedules.pause', { id }) as Promise<{ schedule: AssignScheduleInfo }>,
    resume: (id: string) =>
      client.call('assign_schedules.resume', { id }) as Promise<{ schedule: AssignScheduleInfo }>,
    remove: (id: string) =>
      client.call('assign_schedules.remove', { id }) as Promise<{ schedule: AssignScheduleInfo }>,
  },
  tasks: {
    list: (filters?: {
      status?: TaskStatus;
      agent_id?: string;
      priority?: TaskPriority;
      goal_mode?: boolean;
    }) =>
      // Non-admins must scope by agent_id (gateway `check_agent_filter!`):
      // an un-scoped listing fans out over the viewer's agents (L2).
      fanOutByAgent(
        filters,
        (p) => client.call('tasks.list', p) as Promise<{ tasks: TaskInfo[] }>,
        (rs) => ({ tasks: mergeById(rs.map((r) => r.tasks ?? []), byPinnedThenUpdated) }),
      ),
    create: (params: TaskCreateParams) =>
      client.call('tasks.create', { ...params }) as Promise<{ task: TaskInfo }>,
    /** `tasks.create` with `kind: "goal"`: an autonomous goal for `agent`.
     *  The gateway checks the caller may hand `agent` work (a direct
     *  Operator binding, Admin, or a report's employee for a manager). */
    createGoal: (params: { agent: string; description: string; acceptance_criteria?: string }) =>
      client.call('tasks.create', {
        kind: 'goal',
        assigned_to: params.agent,
        agent_id: params.agent,
        description: params.description,
        ...(params.acceptance_criteria ? { acceptance_criteria: params.acceptance_criteria } : {}),
      }) as Promise<{ task: TaskInfo }>,
    update: (taskId: string, fields: TaskUpdateParams) =>
      client.call('tasks.update', { task_id: taskId, ...fields }) as Promise<{ task: TaskInfo }>,
    remove: (taskId: string) =>
      client.call('tasks.remove', { task_id: taskId }) as Promise<{ success: boolean }>,
    assign: (taskId: string, agentId: string) =>
      client.call('tasks.assign', { task_id: taskId, agent_id: agentId }) as Promise<{ task: TaskInfo }>,
    // L2: post a comment on a task; author is the authenticated caller.
    comment: (taskId: string, body: string) =>
      client.call('tasks.comment', { task_id: taskId, body }) as Promise<{ comment: TaskComment }>,
    // L2: list a task's comments (oldest first).
    comments: (taskId: string) =>
      client.call('tasks.comments', { task_id: taskId }) as Promise<{ comments: TaskComment[] }>,
    // Iterative Kanban: a task's revision timeline (dispatched → submitted →
    // verdict per round).
    iterations: (taskId: string) =>
      client.call('tasks.iterations', { task_id: taskId }) as Promise<{ iterations: TaskIteration[] }>,
    // WP-F (P2-c): file-change evidence for the needs_human 「變更」tab —
    // what the task's rounds actually wrote/edited/deleted, newest first.
    changes: (taskId: string, limit?: number) =>
      client.call('tasks.changes', limit ? { task_id: taskId, limit } : { task_id: taskId }) as Promise<TaskChanges>,
    // I-2b: the deliverables a task produced — the 「產物」tab. Read-only.
    artifacts: (taskId: string, limit?: number) =>
      client.call('tasks.artifacts', limit ? { task_id: taskId, limit } : { task_id: taskId }) as Promise<TaskArtifacts>,
    roleTurns: (taskId: string) =>
      client.call('tasks.role_turns', { task_id: taskId }) as Promise<TaskRoleTurns>,
    // Iterative Kanban: per-agent + board flow metrics. Non-admins pass an
    // agent_id and see only that agent's slice.
    // Non-admins without an agent fan out over their bound agents (L2);
    // `null` = a non-admin with no agents (board renders without a gauge).
    flowMetrics: (agentId?: string) =>
      fanOutByAgent(
        agentId ? { agent_id: agentId } : undefined,
        (p) => client.call('tasks.flow_metrics', p) as Promise<FlowMetrics | null>,
        mergeFlowMetrics,
      ) as Promise<(FlowMetrics & PartialFanOut) | null>,
    // ── Goal-loop management (/goals page, 2026-08-14) ────────
    /** Assign an autonomous goal from the dashboard — same semantics as the
     *  channel `/goal` command (goal_mode task, judge loop, needs_human
     *  escalation). */
    goalCreate: (params: {
      agent_id: string;
      description: string;
      acceptance_criteria?: string;
      outcome?: string;
      priority?: TaskPriority;
      /** Goal assignment form v2: optional wall-clock budget in hours
       *  (1-720). Omitted / undefined ⇒ the global `[goal_loop]
       *  wall_clock_hours` default applies. */
      duration_hours?: number;
      cost_cap_cents?: number;
      /** Run limit in seconds (30-3600) for each run of this goal's rounds,
       *  replacing the employee's own limit. Above that limit: Admin only. */
      timeout_secs?: number;
      /** Goal assignment form v2: optional per-goal risk boundary text
       *  (≤2000 chars). Empty / undefined ⇒ the deployment baseline
       *  boundary (config `[goal_defaults] baseline_boundary`) applies. */
      risk_boundary?: string;
      /** Belief loop × goal contract gap 3
       *  (design-market-belief-loop-2026-08.md §3): opt into teaching the
       *  assigned agent to declare structured predictions (`belief_submit` /
       *  `belief_settle`) about the goal's measurable external indicators,
       *  folded into the judge's acceptance bar. Default `false`. */
      require_beliefs?: boolean;
      /** I-1c "想一想" (the /assign 複雜任務 tab's third mode): generate a
       *  short human-readable plan and park the task `needs_human` for
       *  approval instead of letting the goal loop execute immediately.
       *  Default `false` (the existing `直接做` behaviour). */
      plan_first?: boolean;
      /** Files handed over with the goal (交辦任務 page). Saved into the
       *  employee's file area; their paths are appended to the description.
       *  With files the request goes over HTTP (`lib/task-rpc`). */
      attachments?: TaskAttachmentInput[];
    }) =>
      callTaskRpc<GoalCreateResult>('tasks.goal_create', { ...params }),
    /** 交辦任務 page 「一般」 tab: hand a skill to the AI employee who last
     *  ran it. The gateway picks the runner (never this client) and refuses
     *  when nobody has the skill switched on or the caller may not assign to
     *  that employee. Same response shape as `goalCreate`, plus who runs it. */
    skillAssign: (params: {
      skill_name: string;
      skill_names?: string[];
      note?: string;
      attachments?: TaskAttachmentInput[];
    }) =>
      callTaskRpc<GoalCreateResult & {
        runner: { agent_id: string; display_name: string };
        skill: { name: string; display_name: string };
      }>('tasks.skill_assign', { ...params }),
    /** `tasks.goal_create` with a `schedule`: nothing starts now; the goal
     *  is created at each fire on the caller's behalf. */
    goalSchedule: (params: {
      agent_id: string;
      description: string;
      acceptance_criteria?: string;
      priority?: 'low' | 'medium' | 'high' | 'urgent';
      duration_hours?: number;
      cost_cap_cents?: number;
      timeout_secs?: number;
      risk_boundary?: string;
      require_beliefs?: boolean;
      plan_first?: boolean;
      schedule: AssignScheduleInput;
      schedule_timezone?: string;
      /** Saved once, when the schedule is created; every run points at the
       *  same saved copies. */
      attachments?: TaskAttachmentInput[];
    }) => callTaskRpc<{ schedule: AssignScheduleInfo; zone_note?: string | null }>('tasks.goal_create', { ...params }),
    /** One goal task's whole loop story: rounds, task-scoped activity,
     *  pending kickoff approval. */
    timeline: (taskId: string) =>
      client.call('tasks.timeline', { task_id: taskId }) as Promise<GoalTimeline>,
    /** needs_human intervention through the SAME path as channel buttons
     *  (fail-closed, clears stale claim/lease on retry, collapses cards). */
    goalDecide: async (taskId: string, action: 'retry' | 'done' | 'abort' | 'takeover', note?: string,
      expectedUpdatedAt?: string): Promise<{ ok: boolean; message: string; task: TaskInfo | null }> => {
      // Conversation cards pass the revision actually shown to the user. Older
      // action surfaces obtain a snapshot before calling the same checked RPC.
      const revision = expectedUpdatedAt ?? (await api.tasks.list()).tasks.find(task => task.id === taskId)?.updated_at;
      if (!revision) throw new Error('Task revision unavailable');
      return client.call('tasks.goal_decide', { task_id: taskId, action, note: note ?? '', expected_updated_at: revision }) as Promise<{
        ok: boolean; message: string; task: TaskInfo | null;
      }>;
    },
    goalAnswer: (taskId: string, answer: string, expectedUpdatedAt: string) =>
      client.call('tasks.goal_decide', { task_id: taskId, action: 'answer', answer, expected_updated_at: expectedUpdatedAt }) as Promise<{
        ok: boolean; task: TaskInfo | null;
      }>,
    /** I-3a "接著做": reopen a `done`/`failed`/`cancelled` goal task with a
     *  required follow-up message (new round, same acceptance criteria and
     *  risk boundary — still goes through the MAV judge). Separate from
     *  `goalDecide` because it acts on terminal statuses, not `needs_human`. */
    goalContinue: (taskId: string, message: string) =>
      client.call('tasks.goal_decide', { task_id: taskId, action: 'continue', message }) as Promise<{
        ok: boolean;
        message: string;
        task: TaskInfo | null;
      }>,
    // ── P2-A: operator direction for the next round, and stop ──
    /** Directions given to a running goal task, oldest first, plus the
     *  task's current authority revision (needed by `stop`). */
    steering: (taskId: string) =>
      client.call('tasks.steering', { task_id: taskId }) as Promise<{
        steering: TaskSteeringEntry[];
        authority_revision: number;
      }>,
    /** Give the employee one direction for its next round. `clientRequestId`
     *  makes a retried submit idempotent. */
    steer: (taskId: string, body: string, clientRequestId: string) =>
      client.call('tasks.steer', { task_id: taskId, body, client_request_id: clientRequestId }) as Promise<{
        steering: TaskSteeringEntry;
        duplicate: boolean;
      }>,
    /** Where a stop stands (`stop: null` when none was requested). */
    stopStatus: (taskId: string) =>
      client.call('tasks.stop_status', { task_id: taskId }) as Promise<{
        stop: TaskStopStatus | null;
        authority_revision: number;
      }>,
    /** Stop the task and its sub-tasks. Fails if the task changed since
     *  `expectedAuthorityRevision` was read. */
    stop: (taskId: string, expectedAuthorityRevision: number) =>
      client.call('tasks.stop', {
        task_id: taskId,
        expected_authority_revision: expectedAuthorityRevision,
      }) as Promise<{ stop: TaskStopStatus }>,
    // ── I-3b: task list operations (search/pin/archive/rename, 2026-08-15) ──
    // Thin wrappers over `tasks.archive`/`tasks.unarchive`/`tasks.pin`/
    // `tasks.unpin`/`tasks.rename` — the gateway implements each as a
    // convenience RPC delegating to `tasks.update` (same HS4 authorization,
    // same `{ task: TaskInfo }` response shape).
    archive: (taskId: string) =>
      client.call('tasks.archive', { task_id: taskId }) as Promise<{ task: TaskInfo }>,
    unarchive: (taskId: string) =>
      client.call('tasks.unarchive', { task_id: taskId }) as Promise<{ task: TaskInfo }>,
    pin: (taskId: string) =>
      client.call('tasks.pin', { task_id: taskId }) as Promise<{ task: TaskInfo }>,
    unpin: (taskId: string) =>
      client.call('tasks.unpin', { task_id: taskId }) as Promise<{ task: TaskInfo }>,
    rename: (taskId: string, title: string) =>
      client.call('tasks.rename', { task_id: taskId, title }) as Promise<{ task: TaskInfo }>,
    /** Paginated task listing with a total count — used by `/goals`'s 已結束／
     *  已封存 section to replace the old client-side `.slice(0, 20)` hard cut
     *  with real "load more" pagination. `archived` defaults to excluding
     *  archived rows server-side (see `list_tasks_paginated`), matching
     *  `tasks.list`'s existing default-hidden behaviour. */
    listPage: (params: {
      status?: TaskStatus;
      agent_id?: string;
      priority?: TaskPriority;
      goal_mode?: boolean;
      archived?: boolean;
      limit?: number;
      offset?: number;
      /** `'me'`: only tasks the signed-in account handed over (chat
       *  `/交辦`, the dashboard). No `agent_id` is needed then. */
      on_behalf_of?: 'me';
    }) =>
      client.call('tasks.list_page', params) as Promise<{
        tasks: TaskInfo[];
        total: number;
        limit: number;
        offset: number;
      }>,
  },
  // U4 co-edited plans — a shared, ordered step list per AI employee that both
  // the user (here) and the agent (plan_get / plan_update_step MCP) edit.
  plans: {
    list: (filters?: { agent_id?: string; status?: PlanStatus }) =>
      fanOutByAgent(
        filters,
        (p) => client.call('plans.list', p) as Promise<{ plans: PlanInfo[] }>,
        (rs) => ({ plans: mergeById(rs.map((r) => r.plans ?? []), byUpdatedDesc) }),
      ),
    get: (planId: string) =>
      client.call('plans.get', { plan_id: planId }) as Promise<{ plan: PlanInfo; steps: PlanStep[] }>,
    create: (params: PlanCreateParams) =>
      client.call('plans.create', { ...params }) as Promise<{ plan: PlanInfo; steps: PlanStep[] }>,
    update: (planId: string, fields: { title?: string; description?: string; status?: PlanStatus }) =>
      client.call('plans.update', { plan_id: planId, ...fields }) as Promise<{ plan: PlanInfo }>,
    remove: (planId: string) =>
      client.call('plans.remove', { plan_id: planId }) as Promise<{ success: boolean }>,
    addStep: (
      planId: string,
      params: { text: string; assignee_kind?: PlanAssigneeKind; assignee?: string; position?: number },
    ) => client.call('plans.add_step', { plan_id: planId, ...params }) as Promise<{ step: PlanStep }>,
    updateStep: (stepId: string, fields: PlanStepUpdateParams) =>
      client.call('plans.update_step', { step_id: stepId, ...fields }) as Promise<{ step: PlanStep }>,
    removeStep: (stepId: string) =>
      client.call('plans.remove_step', { step_id: stepId }) as Promise<{ success: boolean }>,
  },
  // RFC-24 Decision Continuity — an agent's still-open proposals awaiting a choice.
  decisions: {
    list: (agentId: string, limit?: number) =>
      client.call('decisions.list', { agent_id: agentId, limit }) as Promise<{
        decisions: DecisionInfo[];
      }>,
    dismiss: (agentId: string, decisionId: string) =>
      client.call('decisions.dismiss', {
        agent_id: agentId,
        decision_id: decisionId,
      }) as Promise<{ dismissed: boolean; decision_id: string }>,
  },
  activity: {
    /**
     * Activity feed. Non-admins without `agent_id` fan out over their bound
     * agents (see `agent-fanout.ts`); the merged result is each agent's newest
     * `limit` events re-sorted by `timestamp DESC` and cut to `limit`, with
     * `total` summed and `partial_error` set when some agents failed.
     *
     * Paging caveat: on that fanned-out path `offset` is forwarded to EVERY
     * agent, so `offset > 0` does not page the merged feed — it skips `offset`
     * rows per agent. Page only with an explicit `agent_id` (or as admin).
     * The `limit ?? 20` cut mirrors the server default in
     * `crates/duduclaw-gateway/src/handlers/activity_timeline_rpc.rs`.
     */
    list: (params?: { agent_id?: string; type?: ActivityType; limit?: number; offset?: number }) =>
      fanOutByAgent(
        params,
        (p) => client.call('activity.list', p) as Promise<{ events: ActivityEvent[]; total: number }>,
        (rs) => ({
          events: mergeById(rs.map((r) => r.events ?? []), byTimestampDesc).slice(0, params?.limit ?? 20),
          total: rs.reduce((n, r) => n + (r.total ?? 0), 0),
        }),
      ),
    subscribe: () =>
      client.call('activity.subscribe'),
    // No unsubscribe: the backend broadcasts activity events to every
    // authenticated WS client, so disconnecting the WS is the only way to
    // stop receiving them.
  },
  // G11 Work Timeline — company Gantt rows (tasks + activity + heartbeats).
  timeline: {
    list: (params?: { from?: string; to?: string; agent_id?: string }) =>
      client.call('timeline.list', params ?? {}) as Promise<TimelineListResult>,
  },
  // G12 Run inspector — per-run transcripts derived from session turns +
  // the MCP tool audit trail. Shapes live in lib/run-transcript.ts.
  runs: {
    list: (params?: { agent_id?: string; limit?: number }) =>
      client.call('runs.list', params ?? {}) as Promise<{ runs: RunSummary[] }>,
    get: (runId: string) =>
      client.call('runs.get', { run_id: runId }) as Promise<RunDetail>,
  },
  // G15 Live Canvas — agent-pushed HTML workspace. The HTML is sanitized
  // server-side at write time and MUST still be rendered only inside a fully
  // sandboxed iframe (`sandbox=""`, srcdoc) — see lib/canvas-doc.ts.
  canvas: {
    get: (agentId: string, seq?: number) =>
      client.call(
        'canvas.get',
        seq === undefined ? { agent_id: agentId } : { agent_id: agentId, seq },
      ) as Promise<CanvasGetResult>,
  },
  driveWatch: {
    list: () => client.call('drive_watch.list') as Promise<DriveWatchList>,
    add: (folderId: string) => client.call('drive_watch.add', { folder_id: folderId }) as Promise<{ id: string; watch: DriveWatchSummary }>,
    remove: (id: string) => client.call('drive_watch.remove', { id }) as Promise<{ id: string; removed: boolean }>,
    resume: (id: string) => client.call('drive_watch.resume', { id }) as Promise<{ id: string; watch: DriveWatchSummary }>,
  },
  autopilot: {
    notifyDestinations: (department: string) =>
      client.call('autopilot.notify_destinations', { owner_department: department }) as Promise<{ destinations: AutopilotNotifyDestination[] }>,
    affectingMe: (agentId?: string) =>
      client.call('autopilot.affecting_me', agentId ? { agent_id: agentId } : {}) as Promise<{ rules: AffectingAutopilotRule[] }>,
    templateFields: (triggerEvent: string, sequence?: unknown) =>
      client.call('autopilot.template_fields', { trigger_event: triggerEvent, ...(sequence != null ? { sequence } : {}) }) as Promise<{ fields: string[] }>,
    runs: {
      list: (ruleId: string, limit = 20) =>
        client.call('autopilot.runs.list', { rule_id: ruleId, limit }) as Promise<{ runs: AutopilotRun[] }>,
      cancel: (runId: string) =>
        client.call('autopilot.runs.cancel', { run_id: runId }) as Promise<{ cancelled: true; run_id: string }>,
    },
    list: () =>
      client.call('autopilot.list') as Promise<{ rules: AutopilotRule[]; webhook_destinations?: import('./autopilot-rules').WebhookDestination[] }>,
    create: (params: AutopilotCreateParams) =>
      client.call('autopilot.create', { ...params }) as Promise<{ rule: AutopilotRule }>,
    update: (ruleId: string, fields: AutopilotUpdateFields) =>
      client.call('autopilot.update', { rule_id: ruleId, ...fields }) as Promise<{ rule: AutopilotRule }>,
    remove: (ruleId: string) =>
      client.call('autopilot.remove', { rule_id: ruleId }) as Promise<{ success: boolean }>,
    history: (ruleId?: string, limit = 20) =>
      client.call('autopilot.history', { rule_id: ruleId, limit }) as Promise<{ entries: AutopilotHistoryEntry[] }>,
  },
  // Resident sensing observability (WP4) — read-only status for the
  // `[[tick.sources]]` config-driven ingest layer + its WP3 local screening.
  ticks: {
    sources: () =>
      client.call('ticks.sources') as Promise<TicksSourcesResult>,
    recent: (source: string, limit = 50) =>
      client.call('ticks.recent', { source, limit }) as Promise<TicksRecentResult>,
  },
  // RFC-26 Live Run Forking — read fork state from the cross-process ForkStore.
  fork: {
    list: (limit = 50) =>
      client.call('fork.list', { limit }) as Promise<{ forks: ForkSummary[] }>,
    inspect: (forkId: string) =>
      client.call('fork.inspect', { fork_id: forkId }) as Promise<ForkDetail>,
    resolve: (forkId: string, branchId: string) =>
      client.call('fork.resolve', { fork_id: forkId, branch_id: branchId }) as Promise<{
        fork_id: string;
        resolved: boolean;
        winner: string;
      }>,
  },
  sharedSkills: {
    list: () =>
      client.call('skills.shared') as Promise<{ skills: SharedSkillInfo[] }>,
    share: (agentId: string, skillName: string) =>
      client.call('skills.share', { agent_id: agentId, skill_name: skillName }) as Promise<{ success: boolean }>,
    adopt: (skillName: string, targetAgentId: string) =>
      client.call('skills.adopt', { skill_name: skillName, target_agent_id: targetAgentId }) as Promise<{ success: boolean }>,
  },
  contract: {
    /** Viewer+ (the editor stays read-only unless the caller owns the
     *  employee or is an admin). `hash` is the next `base_hash`. */
    get: (agentId: string) =>
      client.call('contract.get', { agent_id: agentId }) as Promise<
        ContractConfig & { agent_id: string; hash?: string }
      >,
    /** The employee's owner or an admin. Answers with the shared save
     *  envelope (`status` applied / needs_confirmation / blocked / …); a
     *  follow-up confirm or review request resends the SAME contract with
     *  `followUp` (action + analysis_id + reason). */
    update: (agentId: string, fields: ContractConfig, followUp?: ContractReviewFollowUp) =>
      client.call('contract.update', { agent_id: agentId, ...fields, ...(followUp ?? {}) }) as Promise<
        AgentFileSaveResponse & Partial<ContractConfig> & { success?: boolean }
      >,
  },
  /** People editing an AI employee's profile files (SOUL / IDENTITY /
   *  INSTRUCTIONS / CONTRACT; agent.toml read-only). Wire types live in
   *  `./agent-files-types`. */
  agentFiles: {
    /** `stepUpCsrf` on list / get / save: v1.81 P1 break-glass (`lib/break-glass.ts`). */
    list: (agentId: string, stepUpCsrf?: number[]) =>
      client.call('agent_files.list', {
        agent_id: agentId,
        ...(stepUpCsrf ? { step_up_csrf: stepUpCsrf } : {}),
      }) as Promise<AgentFileListResponse>,
    get: (agentId: string, file: AgentFileKey, versionId?: string, stepUpCsrf?: number[]) =>
      client.call('agent_files.get', {
        agent_id: agentId,
        file,
        ...(versionId ? { version_id: versionId } : {}),
        ...(stepUpCsrf ? { step_up_csrf: stepUpCsrf } : {}),
      }) as Promise<AgentFileGetResponse>,
    /** The generated CLI context files (read-only). */
    runtimeFiles: (agentId: string) =>
      client.call('agent_files.runtime_files', { agent_id: agentId }) as Promise<AgentRuntimeFilesResponse>,
    /** Compare `content` (or a stored `version_id`) against the current file
     *  (or `against`, another version id). */
    diff: (
      agentId: string,
      file: AgentFileKey,
      source: { content?: string; version_id?: string; against?: string },
    ) =>
      client.call('agent_files.diff', { agent_id: agentId, file, ...source }) as Promise<AgentFileDiffResponse>,
    history: (agentId: string, file: AgentFileKey) =>
      client.call('agent_files.history', { agent_id: agentId, file }) as Promise<AgentFileHistoryResponse>,
    save: (params: AgentFileSaveParams, stepUpCsrf?: number[]) =>
      client.call('agent_files.save', {
        ...params,
        ...(stepUpCsrf ? { step_up_csrf: stepUpCsrf } : {}),
      }) as Promise<AgentFileSaveResponse>,
    rollback: (
      params: { agent_id: string; file: AgentFileKey; version_id: string; base_hash: string } & Omit<
        ContractReviewFollowUp,
        'base_hash'
      >,
    ) => client.call('agent_files.rollback', { ...params }) as Promise<AgentFileSaveResponse>,
    withdraw: (approvalId: string) =>
      client.call('agent_files.withdraw', { approval_id: approvalId }) as Promise<{ withdrawn: boolean }>,
    /** Admins: what an `agent_file_change` approval asks for. */
    pendingGet: (approvalId: string) =>
      client.call('agent_files.pending_get', { approval_id: approvalId }) as Promise<AgentFilePendingResponse>,
  },
  voice: {
    kokoroStatus: () => client.call('voice.kokoro_status') as Promise<KokoroModelStatus>,
    kokoroInstall: () => client.call('voice.kokoro_install') as Promise<{ started: boolean }>,
  },
  redaction: {
    leakTest: {
      run: (input: { agent: string; tool: string; args: string[]; user_text: string | null; keep: boolean }, step_up_csrf: number[]) =>
        client.call('redaction.leak_test.run', { ...input, step_up_csrf }, false, 135000) as Promise<RedactionLeakTestSummary>,
    },
    canaries: {
      list: () => client.call('redaction.canaries.list') as Promise<{ count: number; ids: string[] }>,
      set: (values: string[]) => client.call('redaction.canaries.set', { values }) as Promise<{ ok: boolean; count: number }>,
      acknowledge: (incident_id: string) => client.call('redaction.canaries.acknowledge', { incident_id }) as Promise<{ ok: boolean }>,
    },
    modelChecks: {
      summary: () => client.call('redaction.model_checks.summary') as Promise<RedactionModelChecks>,
    },
    keys: {
      rotate: (subject: string, step_up_csrf: number[]) => client.call('redaction.keys.rotate', { subject, step_up_csrf }) as Promise<{ ok: boolean; subject: string; generation: number }>,
    },
    consistency: {
      get: () => client.call('redaction.consistency.get') as Promise<RedactionConsistencyState>,
      set: (fields: RedactionConsistencyInput, stepUpCsrf: number[]) =>
        client.call('redaction.consistency.set', { ...fields, step_up_csrf: stepUpCsrf }) as Promise<RedactionConsistencyResult>,
    },
    get: () => client.call('redaction.get') as Promise<RedactionConfig>,
    update: (fields: RedactionUpdate) =>
      client.call('redaction.update', { ...fields }) as Promise<{
        success: boolean;
        changes: string[];
        /** True when the live pipeline was hot-reloaded with the new config. */
        applied: boolean;
        /** Set when the config was saved but could not be applied live. */
        warning: string | null;
      }>,
    stats: () => client.call('redaction.stats') as Promise<RedactionStats>,
    recentAudit: (limit = 50) =>
      client.call('redaction.recent_audit', { limit }) as Promise<{
        entries: RedactionAuditEntry[];
      }>,
    policyStatus: () =>
      client.call('redaction.policy_status') as Promise<RedactionPolicyStatus>,
    /** Run a pasted JSON sample through the LIVE pipeline and report where it
     *  would be tokenised. Errors when redaction is disabled or poisoned. */
    dryRun: (sampleJson: string, tool = 'odoo_search', args: Record<string, unknown> = {}) =>
      client.call('redaction.dry_run', {
        sample_json: sampleJson,
        tool,
        args,
      }) as Promise<RedactionDryRunResult>,
    /** `redaction.dry_run` with `sample_text` (plain text — the gateway
     *  wraps it, so callers never hand-build `sample_json`) plus exactly one
     *  UNSAVED `draft_rules` entry, for the "我的規則" wizard's step 3
     *  「試一試」. Hits produced by the draft carry the draft's own `id` as
     *  `rule_id` — filter on that to separate "this rule" from every other
     *  already-active rule's real hits (see `RedactionDraftRule`'s doc
     *  comment). A blank `sampleText` is refused server-side. */
    dryRunDraft: (params: {
      sampleText: string;
      draftRule: RedactionDraftRule;
      tool?: string;
      args?: Record<string, unknown>;
    }) =>
      client.call('redaction.dry_run', {
        sample_text: params.sampleText,
        draft_rules: [params.draftRule],
        tool: params.tool ?? 'dashboard_my_rule_test',
        args: params.args ?? {},
      }) as Promise<RedactionDryRunResult>,
    overrideStatus: () =>
      client.call('redaction.override_status') as Promise<RedactionOverrideStatus>,
    // ── "我的規則" (§13.2) ──────────────────────────────────────────
    customRules: {
      list: () => client.call('redaction.custom_rules.list') as Promise<{ rules: RedactionCustomRule[] }>,
      /** Returns the saved rule (same shape as a `list` row) plus the
       *  save/apply verdict — check `.warning` before treating this as a
       *  plain success (see `RedactionCustomRuleWriteResult`'s doc comment). */
      upsert: (fields: RedactionCustomRuleUpsert) =>
        client.call('redaction.custom_rules.upsert', { ...fields }) as Promise<RedactionCustomRuleWriteResult>,
      remove: (id: string) =>
        client.call('redaction.custom_rules.remove', { id }) as Promise<{
          ok: boolean;
          removed: boolean;
          applied: boolean;
          warning: string | null;
        }>,
      setEnabled: (id: string, enabled: boolean) =>
        client.call('redaction.custom_rules.set_enabled', { id, enabled }) as Promise<RedactionCustomRuleWriteResult>,
    },
    /** Turn 2-5 real example values (+ 0-3 counter-examples) into a regex.
     *  Values never reach the audit log or config — only the produced
     *  pattern is ever persisted, and only after the caller saves it via
     *  `customRules.upsert`. Rate-limited server-side to 10/min. */
    suggestPattern: (examples: string[], counterExamples: string[] = []) =>
      client.call('redaction.suggest_pattern', {
        examples,
        counter_examples: counterExamples,
      }) as Promise<RedactionSuggestPatternResult>,
    profiles: {
      /** `dryRun: true` returns the preview report without writing
       *  anything to disk. */
      import: (toml: string, name?: string, dryRun = false) =>
        client.call('redaction.profiles.import', {
          toml,
          name,
          dry_run: dryRun,
        }) as Promise<RedactionProfileImportResult>,
      /** Custom profiles only — refused for any built-in name. */
      remove: (name: string) =>
        client.call('redaction.profiles.remove', { name }) as Promise<{
          ok: boolean;
          removed: boolean;
          applied: boolean;
          warning: string | null;
        }>,
    },
    // ── AI 智慧偵測 local model lifecycle (§13.4) ────────────────────────
    model: {
      status: () => client.call('redaction.model.status') as Promise<RedactionModelStatus>,
      /** Background, idempotent — see `RedactionModelInstallResult`'s doc
       *  comment. Poll `status()` afterwards to observe progress. */
      install: () => client.call('redaction.model.install') as Promise<RedactionModelInstallResult>,
      cancel: () => client.call('redaction.model.cancel') as Promise<{ ok: boolean }>,
      /** Deletes the model files only — never the shared ORT runtime library
       *  (§13.4: "刪模型檔，不刪 ORT 庫"). Not exposed in the screen-1 UI
       *  today; wired here so a future "移除模型" affordance is a pure UI
       *  addition. */
      remove: () => client.call('redaction.model.remove') as Promise<{ ok: boolean }>,
    },
  },
  skillSynthesis: {
    get: () => client.call('skill_synthesis.get') as Promise<SkillSynthesisConfig>,
    update: (fields: SkillSynthesisUpdate) =>
      client.call('skill_synthesis.update', { ...fields }) as Promise<{
        success: boolean;
        changes: string[];
      }>,
  },
  mcpOAuthGrants: {
    list: () => client.call('mcp_oauth_grants.list') as Promise<{ grants: McpOAuthGrant[] }>,
    revoke: (id: string) => client.call('mcp_oauth_grants.revoke', { id }) as Promise<{ success: boolean; revoked: boolean }>,
  },
  /** RM-134: dashboard MCP keys, managed by key id (Admin only). */
  mcpKeys: {
    list: () => client.call('mcp_keys.list') as Promise<McpKeyListResult>,
    /** Give `client_id` for an external integration key, or `agent_id` for
     *  an AI employee's own internal key (Personal-gated, never `admin`). */
    create: (params: {
      name: string;
      client_id?: string;
      agent_id?: string;
      scopes: string[];
      env?: 'prod' | 'staging' | 'dev';
      expiry: McpKeyExpiry;
    }) => client.call('mcp_keys.create', { ...params }) as Promise<McpKeyCreateResult>,
    rename: (id: string, name: string) =>
      client.call('mcp_keys.rename', { id, name }) as Promise<{ success: boolean; key_info: McpKeyEntry }>,
    setExpiry: (id: string, expiry: McpKeyExpiry) =>
      client.call('mcp_keys.set_expiry', { id, expiry }) as Promise<{ success: boolean; key_info: McpKeyEntry }>,
    disable: (id: string) =>
      client.call('mcp_keys.disable', { id }) as Promise<{ success: boolean; key_info: McpKeyEntry }>,
    enable: (id: string) =>
      client.call('mcp_keys.enable', { id }) as Promise<{ success: boolean; key_info: McpKeyEntry }>,
    remove: (id: string) =>
      client.call('mcp_keys.delete', { id }) as Promise<{ success: boolean; deleted: string }>,
    dismissMigrationHint: () =>
      client.call('mcp_keys.dismiss_migration_hint') as Promise<{ success: boolean }>,
  },
  myOdoo: {
    status: odooStatus,
    assignmentList: () => client.call('me.odoo.assignment_list', {}) as Promise<Array<{
      rule_id: string; generation: string; digest: string; allowed: boolean; preview: Record<string, unknown> | null;
    }>>,
    assignmentSet: (params: { rule_id: string; generation: string; digest: string; allow: boolean }) =>
      client.call('me.odoo.assignment_set', params) as Promise<{ allowed: boolean }>,
    connect: (params: { login: string; api_key: string }) => client.call('me.odoo.connect', params) as Promise<MyOdooStatus>,
    test: () => client.call('me.odoo.test', {}) as Promise<MyOdooStatus>,
    disconnect: () => client.call('me.odoo.disconnect', {}) as Promise<{ disconnected: true }>,
  },
  /** RM-064: the caller's own read-only status credentials. */
  memberKeys: {
    policyGet: () => client.call('member_keys.policy_get', {}) as Promise<MemberKeyPolicyResult>,
    policySet: (update: MemberKeyPolicyUpdate) => client.call('member_keys.policy_set', update),
    narrow: (id: string, permissions: Partial<MemberKeyPermissions>) => client.call('me.member_keys.narrow', { id, ...permissions }) as Promise<{ narrowed: true }>,
    adminNarrow: (id: string, permissions: Partial<MemberKeyPermissions>) => client.call('member_keys.admin_narrow', { id, ...permissions }) as Promise<{ narrowed: true }>,
    odooStatus,
    list: (cursor?: string, limit = 25) => client.call('me.member_keys.list', { limit, ...(cursor ? { cursor } : {}) }) as Promise<{ keys: MemberKeyInfo[]; next_cursor: string | null; max_active: number; max_total: number; reauthentication: 'password' | 'mfa'; policy: MemberKeyPolicy }>,
    create: (name: string, expires_in_days: number, proof: { password: string } | { code: string }, permissions?: MemberKeyPermissions) =>
      client.call('me.member_keys.create', { name, expires_in_days, ...proof, ...permissions }) as Promise<MemberKeyCreated>,
    revoke: (id: string) => client.call('me.member_keys.revoke', { id }) as Promise<{ revoked: boolean }>,
    adminList: (cursor?: string, limit = 25) => client.call('member_keys.admin_list', { limit, ...(cursor ? { cursor } : {}) }) as Promise<{ keys: MemberKeyInfo[]; next_cursor: string | null }>,
    adminRevoke: (id: string) => client.call('member_keys.admin_revoke', { id }) as Promise<{ revoked: boolean }>,
  },
  statusTokens: {
    list: () => client.call('me.status_tokens.list') as Promise<StatusTokenListResult>,
    create: (name: string) =>
      client.call('me.status_tokens.create', { name }) as Promise<StatusTokenCreateResult>,
    revoke: (id: string) =>
      client.call('me.status_tokens.revoke', { id }) as Promise<{ id: string; revoked: boolean }>,
    /** Admin only. */
    adminList: () =>
      client.call('status_tokens.admin_list') as Promise<{
        enabled: boolean;
        endpoint_path: string;
        tokens: StatusTokenAdminEntry[];
      }>,
    /** Admin only. */
    adminRevoke: (id: string) =>
      client.call('status_tokens.admin_revoke', { id }) as Promise<{ id: string; revoked: boolean }>,
  },
  killswitch: {
    get: () => client.call('killswitch.get') as Promise<KillswitchConfig>,
    update: (fields: KillswitchUpdate) =>
      client.call('killswitch.update', { ...fields }) as Promise<{
        success: boolean;
        changes: string[];
        message: string;
      }>,
  },
  wikiScope: {
    get: () =>
      client.call('wiki_scope.get') as Promise<{ namespaces: WikiScopeNamespace[] }>,
    /** Set (or, with remove=true, clear → agent_writable default) a namespace policy. */
    update: (params: {
      namespace: string;
      mode?: WikiScopeMode;
      synced_from?: string;
      remove?: boolean;
    }) =>
      client.call('wiki_scope.update', params) as Promise<{ success: boolean; change: string }>,
  },
  inference: {
    /** Read the full inference.toml. The openai_compat api_key is masked
     *  (`api_key_set` + a placeholder); treat it as write-only. */
    get: () => client.call('inference.get') as Promise<InferenceConfig>,
    /** Partial update. Omit a section to leave it untouched. For openai_compat,
     *  omit `api_key` to keep the stored secret; '' clears it. */
    update: (fields: InferenceUpdate) =>
      client.call('inference.update', { ...fields }) as Promise<{
        success: boolean;
        changes: string[];
        /** v1.68: the gateway dropped its cached engine, so the next reply uses the new settings. */
        engine_reset?: boolean;
      }>,
    /** WP-D: the appliance's built-in local model engine. Admin-gated — the
     *  responses expose the machine's memory profile and state-root layout. */
    local: {
      /** Curated, HF-verified GGUF list with a fit light for this machine. */
      catalog: () =>
        client.call('inference.local.catalog') as Promise<{
          models: LocalCatalogModel[];
          hardware: MarketHardware;
          appliance: boolean;
          endpoint: string;
          models_dir: string;
        }>,
      /** Start a background download; poll `status()` for progress. */
      download: (id: string) =>
        client.call('inference.local.download', { id }) as Promise<{
          job_id: number;
          id: string;
          filename: string;
          size_bytes: number;
        }>,
      /** Point the local model engine at one downloaded file and start it.
       *  `restarted: false` means the engine was not started (this host is
       *  not a DuDuClaw OS device, or the start failed) — `detail` says why. */
      serve: (modelFile: string, ctx?: number) =>
        client.call('inference.local.serve', {
          model_file: modelFile,
          ...(ctx != null ? { ctx } : {}),
        }) as Promise<{
          model_file: string;
          model_path: string;
          ctx: number;
          env_path: string;
          restarted: boolean;
          detail: string;
        }>,
      stop: () =>
        client.call('inference.local.stop') as Promise<{ stopped: boolean; detail: string }>,
      status: () => client.call('inference.local.status') as Promise<LocalInferenceStatus>,
    },
  },
  migrate: {
    /** Dry-run preview — reads the source platform and reports what WOULD be
     *  imported / skipped / conflicted. Writes nothing. manager-gated. */
    scan: (platform: MigratePlatform, source?: string) =>
      client.call('migrate.scan', migrateScanArgs(platform, source)) as Promise<MigrateResult>,
    /** Execute the migration — writes agents/tokens/skills/etc. and returns the
     *  same shape with `dry_run:false` + a `report_path`. May run up to 300s
     *  server-side, so a 300s response timeout is used. manager-gated. */
    apply: (platform: MigratePlatform, source?: string, rename?: boolean, profileConfirmation?: string) =>
      client.call(
        'migrate.apply',
        migrateApplyArgs(platform, source, rename, profileConfirmation),
        false,
        300000,
      ) as Promise<MigrateResult>,
  },
  invitation: {
    get: (locale: string) => client.call('invitation.get', { locale }) as Promise<{locale: string; content: InvitationContent}>,
    update: (locale: string, content: InvitationContent) => client.call('invitation.update', { locale, content }) as Promise<{locale: string; content: InvitationContent}>,
    preview: (params: { locale: string; content?: InvitationContent; display_name?: string }) =>
      client.call('invitation.preview', params) as Promise<InvitationPreview>,
  },
  onboarding: {
    get: (locale = 'zh-TW') => client.call('onboarding.get', { locale }) as Promise<OnboardingProgress>,
    update: (change: { step?: OnboardingStep; status?: 'done' | 'skipped'; dismissed?: true }, locale = 'zh-TW') =>
      client.call('onboarding.update', { ...change, locale }) as Promise<OnboardingProgress>,
  },
  mainAccess: {
    get: () => client.call('agents.main_access.get', {}) as Promise<MainAccess>,
    set: (params: MainAccessSetParams) =>
      client.call('agents.main_access.set', { ...params }) as Promise<MainAccess>,
  },
  users: {
    createMembers: (params: { members: NewMemberInput[]; public_url?: string; locale?: string }) =>
      client.call('users.create_members', params, false, 330000) as Promise<{ results: CreateMemberResult[] }>,
    invite: (userId: string, publicUrl: string) =>
      client.call('users.invite', { user_id: userId, public_url: publicUrl }) as Promise<UserInviteResult>,
    inviteStatus: () =>
      client.call('users.invite_status') as Promise<{ statuses: Record<string, UserInviteState> }>,
    list: () =>
      client.call('users.list') as Promise<{ users: UserDetail[] }>,
    /** Active users strictly below the caller's rank (manager+). Minimal
     *  fields — feeds the read-only dashboard viewer picker. */
    subordinates: () =>
      client.call('users.subordinates') as Promise<{
        users: Array<{ id: string; display_name: string; role: string }>;
      }>,
    create: (params: {
      email: string;
      display_name: string;
      password?: string;
      invite?: boolean;
      public_url?: string;
      role?: string;
      department?: string;
      /** Direct manager; omit for none. */
      manager_user_id?: string;
    }) =>
      client.call('users.create', params) as Promise<{ user: UserInfo; invite?: UserInviteResult }>,
    /** `department: ''` clears the user's department; omit to leave unchanged.
     *  `manager_user_id: null` (or `''`) clears the direct manager; omit to
     *  leave it unchanged. The gateway validates the reporting line and
     *  refuses with a coded error (`manager_cycle`, `manager_too_deep`,
     *  `manager_role`, `manager_has_reports`, …). */
    update: (params: {
      user_id: string;
      display_name?: string;
      role?: string;
      password?: string;
      department?: string;
      manager_user_id?: string | null;
      preview_digest?: string;
    }) =>
      client.call('users.update', params) as Promise<{ status: string }>,
    /** 我的團隊: everyone below the caller (manager+, Enterprise only) and the
     *  AI employees the caller may call through each of them. */
    managerChangePreview: (params: ManagerChangePreviewParams) =>
      client.call('users.manager_change_preview', { ...params }) as Promise<ManagerChangePreview>,
    myTeam: () => client.call('users.my_team') as Promise<MyTeam>,
    myHistoryViews: (before?: string) => client.call('users.my_history_views', { before, limit: 50 }) as Promise<{ views: MyHistoryView[]; next_before: string | null }>,
    teamHistory: {
      list: (params: { agent_id: string; report_user_id?: string; class?: TeamHistoryClass; before?: string; limit?: number }) =>
        client.call('users.team_history.list', params) as Promise<TeamHistoryList>,
      get: (sessionId: string, limit = 200) =>
        client.call('users.team_history.get', { session_id: sessionId, limit }) as Promise<TeamHistoryTranscript>,
      /** RM-173: un-archive (Admin, or a manager who can read it here). */
      restore: (sessionId: string) =>
        client.call('users.team_history.restore', { session_id: sessionId }) as Promise<{ session_id: string; restored: boolean }>,
    },
    orgSettings: {
      get: () => client.call('users.org_settings.get') as Promise<TeamHistorySettings>,
      update: (enabled: boolean) => client.call('users.org_settings.update', { manager_team_history: enabled }) as Promise<TeamHistorySettings>,
      /** RM-173: retention days and the team-history start date. */
      // Spread into a fresh object literal: an interface has no implicit
      // index signature, so it is not assignable to `Record<string, unknown>`.
      save: (change: OrgSettingsUpdate) => client.call('users.org_settings.update', { ...change }) as Promise<TeamHistorySettings>,
    },
    remove: (userId: string) =>
      client.call('users.remove', { user_id: userId }) as Promise<{ status: string }>,
    bindAgent: (userId: string, agentName: string, accessLevel: UserAgentBinding['access_level']) =>
      client.call('users.bind_agent', {
        user_id: userId,
        agent_name: agentName,
        access_level: accessLevel,
      }) as Promise<{ status: string }>,
    unbindAgent: (userId: string, agentName: string) =>
      client.call('users.unbind_agent', { user_id: userId, agent_name: agentName }) as Promise<{ status: string }>,
    offboard: (userId: string, transferTo?: string) =>
      client.call('users.offboard', { user_id: userId, transfer_to: transferTo }) as Promise<{
        status: string;
        transferred_agents: string[];
      }>,
    repairPrimaryAgents: (previewDigest?: string) =>
      client.call('users.repair_primary_agents', previewDigest !== undefined ? { preview_digest: previewDigest } : {}) as Promise<PrimaryAgentRepairPreview>,
    avatarConflicts: () =>
      client.call('users.avatar_conflicts') as Promise<{ conflicts: AvatarConflict[] }>,
    setAvatar: (userId: string, agentId: string | null, deleteAvatar = false) =>
      client.call('users.set_avatar', { user_id: userId, agent_id: agentId, ...(deleteAvatar ? { delete_avatar: true } : {}) }) as Promise<{ avatar_agent_id: string | null }>,
    setPrimaryAgent: (agentId: string | null, userId?: string) =>
      client.call('users.set_primary_agent', { agent_id: agentId, ...(userId ? { user_id: userId } : {}) }) as Promise<{ primary_agent_id: string | null }>,
    me: () =>
      client.call('users.me') as Promise<MeGrantFields & {
        user: UserInfo;
        bindings: UserAgentBinding[];
        org_people_count: number | null;
        /** Absent on gateways older than v1.73. */
        email_setup?: EmailSetup;
      }>,
    deptGrants: {
      reachPreview: (agentId: string, department: string) =>
        client.call('users.dept_grants.reach_preview', { agent_id: agentId, department }) as Promise<ReachReview>,
      list: () => client.call('users.dept_grants.list', {}) as Promise<DeptGrantEntry[]>,
      options: () => client.call('users.dept_grants.options', {}) as Promise<DeptGrantOptions>,
      set: (params: { user_id: string; department: string; groups: GrantGroup[]; acknowledged?: boolean }) =>
        client.call('users.dept_grants.set', params) as Promise<{ ok: true }>,
      mine: (group?: GrantGroup) =>
        client.call('users.dept_grants.mine', group ? { group } : {}) as Promise<DeptGrantsMineResult>,
    },
    /** Self-service: the logged-in user changes their OWN login email. */
    changeEmail: (email: string, currentPassword?: string) =>
      client.call('users.change_email', {
        email,
        ...(currentPassword ? { current_password: currentPassword } : {}),
      }) as Promise<{ status: 'changed' | 'unchanged'; email: string }>,
    // Self-service: the logged-in user changes their OWN password (works in the
    // single-owner edition where the Users page is hidden).
    changePassword: (currentPassword: string, newPassword: string) =>
      client.call('users.change_password', {
        current_password: currentPassword,
        new_password: newPassword,
      }) as Promise<{
        status: string;
        access_token?: string;
        refresh_token?: string;
        session_id?: string;
        idle_expires_at?: number;
        absolute_expires_at?: number;
      }>,
    auditLog: (params?: { user_id?: string; action?: string; limit?: number }) =>
      client.call('users.audit_log', params ?? {}) as Promise<{ entries: AuditEntry[] }>,
  },
  about: {
    /** Server-verified display brand on any licensed tier, immutable vendor attribution and version. */
    get: async (): Promise<AboutResponse> => {
      const apply = beginBrandRequest();
      const about = await client.call('about.get') as AboutResponse;
      apply(about.brand, about.brand_revision);
      return about;
    },
  },
  // ── Distributor management (owner instance only) ──────────────
  distributor: {
    /** Whether an issuer key is configured + aggregate stats. */
    status: () =>
      client.call('distributor.status') as Promise<{
        issuer_configured: boolean;
        issuer_key_id: string;
        /** P2: whether the /v1/license/refresh + /crl control-plane is live. */
        refresh_endpoint_active?: boolean;
        stats: DistributorStats;
      }>,
    list: () =>
      client.call('distributor.list') as Promise<{ distributors: DistributorProfile[] }>,
    add: (input: DistributorInput) =>
      client.call('distributor.add', { ...input }) as Promise<{ ok: boolean; distributor: DistributorProfile }>,
    update: (id: string, patch: DistributorPatch) =>
      client.call('distributor.update', { id, patch }) as Promise<{ ok: boolean }>,
    remove: (id: string) =>
      client.call('distributor.remove', { id }) as Promise<{ ok: boolean }>,
    /** Sign a distributor license for the authorized sales channel. */
    issue: (params: {
      distributor_id: string;
      machine_fingerprint: string;
      expires_days?: number;
      note?: string;
    }) =>
      client.call('distributor.issue', { ...params }) as Promise<{
        ok: boolean;
        license_blob: string;
        record: IssuedLicense;
      }>,
    /** Locally mark a license revoked. Remote propagation needs a CRL publish. */
    revoke: (licenseId: string) =>
      client.call('distributor.revoke', { license_id: licenseId }) as Promise<{
        ok: boolean;
        crl_note: string;
      }>,
  },
  // ── OS-native page (P4-3) ───────────────────────────────────────
  os: {
    /** Whole-fleet OS-native snapshot: edition, quota, per-agent status. */
    status: () => client.call('os.status') as Promise<OsStatusResult>,
    /** Per-agent OS-native settings write. Rejects with a structured
     *  `{ code: OS_NATIVE_QUOTA_ERROR_CODE, message }` error when the write
     *  would exceed the edition's OS-native seat quota. */
    settingsUpdate: (params: OsSettingsUpdateParams) =>
      client.call('os.settings.update', { ...params }) as Promise<OsSettingsUpdateResult>,
    /** Proactivity gate decision tail + four-quadrant outcome tally.
     *  `n` defaults to 50, clamped 1-200 server-side. */
    gateRecent: (params?: { n?: number; agent_id?: string }) =>
      client.call('os.gate.recent', params ?? {}) as Promise<OsGateRecentResult>,
    /** Most recent `os_*` perception events, newest first. `n` defaults to
     *  50, clamped 1-200 server-side. */
    eventsRecent: (params?: { n?: number }) =>
      client.call('os.events.recent', params ?? {}) as Promise<OsEventsRecentResult>,
    /** Opt this WebSocket connection into a live `os.events.entry` tail of
     *  os_file/os_frontmost events. Admin-gated, same as every other `os.*`
     *  RPC. Pair with `client.subscribe('os.events.entry', ...)`. */
    eventsSubscribe: () =>
      client.call('os.events.subscribe') as Promise<{ success: true; subscribed: true }>,
    /** Counterpart to `eventsSubscribe` — stops the live push for this
     *  connection. */
    eventsUnsubscribe: () =>
      client.call('os.events.unsubscribe') as Promise<{ success: true; subscribed: false }>,
    /** On-demand OS-native environment probes — the only expensive OS RPC
     *  (live notification / frontmost / calendar / mdfind checks). */
    doctorRun: () => client.call('os.doctor.run') as Promise<OsDoctorRunResult>,
  },
  // ── v1.68 W2 (dashboard switches) — BEGIN ──────────────────────────
  // `[[tick.sources]]` CRUD and the raw config editor. Contract:
  // commercial/docs/TODO-dashboard-switches-v1.68-2026-10.md. Both are
  // admin-only server-side; an older gateway answers "unknown method" and
  // the cards say so instead of pretending to work.
  tickSources: {
    list: () =>
      client.call('tick.sources.list') as Promise<TickSourcesListResult>,
    upsert: (source: TickSourceUpsert) =>
      client.call('tick.sources.upsert', { ...source }) as Promise<TickSourcesWriteResult>,
    remove: (id: string) =>
      client.call('tick.sources.remove', { id }) as Promise<TickSourcesWriteResult>,
  },
  configRaw: {
    get: (file: ConfigRawFile, includeUndeclaredFileSweep = false) =>
      client.call('config.raw.get', {
        file,
        ...(includeUndeclaredFileSweep ? { include_undeclared_file_sweep: true } : {}),
      }) as Promise<ConfigRawGetResult>,
    setUndeclaredFileSweep: (channel: string, enabled: boolean, baseHash: string) =>
      client.call('config.raw.set', {
        file: 'config',
        base_hash: baseHash,
        undeclared_file_sweep: { channel, enabled },
      }) as Promise<ConfigRawSetResult>,
    /** `acceptSubscriptionRisk` sends `accept_subscription_risk: true`, which
     *  the gateway requires when the edit adds an oauth `[[accounts]]` entry. */
    set: (file: ConfigRawFile, content: string, baseHash?: string, acceptSubscriptionRisk = false) =>
      client.call('config.raw.set', {
        file,
        content,
        ...(baseHash ? { base_hash: baseHash } : {}),
        ...(acceptSubscriptionRisk ? { accept_subscription_risk: true } : {}),
      }) as Promise<ConfigRawSetResult>,
  },
  // ── v1.68 W2 (dashboard switches) — END ────────────────────────────
  // ── I-5: ⌘K cross-source content search ─────────────────────────
  search: {
    /** One bounded query fanned out over conversations / artifacts / memory /
     *  knowledge (agent + shared wiki). Non-admin callers must pass
     *  `agent_id` (memory and agent-local wiki always require one — see the
     *  gateway doc comment on `handle_search_query`). `sources` narrows which
     *  surfaces are queried; omitted ⇒ every source. */
    query: (params: { q: string; agent_id?: string; limit?: number; sources?: string[] }) =>
      client.call('search.query', params) as Promise<{
        query: string;
        hits: SearchHit[];
        truncated: boolean;
      }>,
  },
  // ── Agent preset P1 (read-only dashboard card) ───────────────────
  presets: {
    /** Every preset under `~/.duduclaw/presets/`, read-only. A preset that
     *  failed to parse still appears with `.error` set. */
    list: () => client.call('presets.list') as Promise<{ presets: PresetSummary[] }>,
    /** One agent's current preset binding + live resolution outcome +
     *  which of its own `agent.toml` fields override the preset. */
    status: (agentId: string) =>
      client.call('presets.status', { agent_id: agentId }) as Promise<{
        agent_id: string;
        resolution: PresetResolution;
      }>,
  },
  // ── WP-C: appliance device management ("裝置" page) ────────────────
  // Every RPC is admin + appliance-only server-side (`require_admin!()` +
  // `require_appliance!()`); a non-appliance install rejects all of these
  // with the structured `not_appliance` error. `useIsAppliance` (R2,
  // 2026-08) no longer probes this admin-gated surface — it reads the
  // non-admin `is_appliance` field on `system.status` instead, so a
  // manager/employee viewer can also learn whether the box is an appliance.
  device: {
    status: () => client.call('device.status') as Promise<DeviceStatus>,
    /** Read-only interface list. Setting a static IP is not implemented yet
     *  (the gateway refuses any network-write-shaped param with
     *  `not_implemented` — this client never sends one). */
    network: () =>
      client.call('device.network') as Promise<{ interfaces: DeviceNetworkInterface[] }>,
    /** `systemd-sysupdate list --json=short`, forwarded verbatim in `.stdout`. */
    updateStatus: () => client.call('device.update_status') as Promise<DeviceOpResult>,
    /** H3d §11.5 item 1: checks the REAL update source (signed manifest,
     *  no download) — unlike `updateStatus` above, this can actually answer
     *  "is there something new upstream". A network/verification failure
     *  rejects the promise rather than reporting a fabricated "up to date". */
    updateCheck: () => client.call('device.update_check') as Promise<DeviceUpdateCheckResult>,
    /** Installs the newest available update. */
    updateApply: () => client.call('device.update_apply') as Promise<DeviceOpResult>,
    /** Always rejects `unsupported` this round (no verified appliance A/B
     *  rollback mechanism yet — see the gateway doc comment) — kept for the
     *  seam, never called from the UI, which shows the button disabled. */
    updateRollback: () => client.call('device.update_rollback', { confirm: true }) as Promise<DeviceOpResult>,
    /** Archives the device's writable data partition. Feed `.filename` to
     *  `GET /api/files/download?name=<filename>` to fetch it. */
    backupCreate: () => client.call('device.backup_create') as Promise<DeviceBackupResult>,
    /** Wipes device state and re-provisions on next boot. Irreversible.
     *  `clearNetwork` (D4a-8, default `false` — kept) additionally clears
     *  saved Wi-Fi credentials under `/data/network/iwd`. */
    factoryReset: (clearNetwork = false) =>
      client.call('device.factory_reset', {
        confirm: true,
        clear_network: clearNetwork,
      }) as Promise<DeviceOpResult>,
    power: (action: 'restart' | 'shutdown') =>
      client.call('device.power', { action, confirm: true }) as Promise<DeviceOpResult>,
    // ── WP-G1: scheduled backups + device-migration restore ──────────
    backupScheduleGet: () =>
      client.call('device.backup_schedule_get') as Promise<DeviceBackupScheduleConfig>,
    backupScheduleSet: (patch: Partial<DeviceBackupScheduleConfig>) =>
      client.call('device.backup_schedule_set', patch) as Promise<DeviceBackupScheduleConfig>,
    /** Lists files under the dedicated `<home>/backups/` directory. */
    backupList: () => client.call('device.backup_list') as Promise<{ files: DeviceBackupFileEntry[] }>,
    backupDelete: (name: string) =>
      client.call('device.backup_delete', { name }) as Promise<{ deleted: true }>,
    /** Stage an already-uploaded (`POST /api/device/backup-upload`) archive
     *  for restore on next boot. Nothing destructive happens until the
     *  gateway actually restarts. */
    backupRestore: (path: string) =>
      client.call('device.backup_restore', { path, confirm: true }) as Promise<DeviceBackupRestoreResult>,
  },
  // ── Maintenance Mode — Entry A (`DESIGN-maintenance-mode-2026-08.md` §2) ──
  // Admin + appliance-only, same gate as `device.*` above. `enable` requires
  // BOTH an exact type-to-confirm string AND the caller's own current
  // password (step-up re-auth) — see `MaintenanceModeCard.tsx`.
  maintenance: {
    enable: (params: {
      ttlHours: number;
      subCapabilities: string[];
      confirmText: string;
      reauthPassword: string;
      /** Required with the `ssh` sub-capability, refused without it. */
      sshPublicKey?: string;
    }) =>
      client.call('maintenance.enable', {
        ttl_hours: params.ttlHours,
        sub_capabilities: params.subCapabilities,
        confirm_text: params.confirmText,
        reauth_password: params.reauthPassword,
        ...(params.sshPublicKey !== undefined ? { ssh_public_key: params.sshPublicKey } : {}),
      }) as Promise<{ window: MaintenanceWindow }>,
    disable: (reason?: string) =>
      client.call('maintenance.disable', { reason }) as Promise<{ window: MaintenanceWindow | null }>,
    status: () => client.call('maintenance.status') as Promise<MaintenanceStatus>,
    history: (limit = 100, offset = 0) =>
      client.call('maintenance.history', { limit, offset }) as Promise<{ events: MaintenanceAuditEvent[] }>,
    /** Fired by the dashboard the moment an operator expands a `device.*`
     *  op's full raw output while `show_details` is unlocked — the
     *  per-access audit line §2.3 requires. `operation` is the RPC method
     *  name of the op whose detail was viewed (e.g. `"device.update_apply"`). */
    logAccess: (operation: string) =>
      client.call('maintenance.log_access', { operation }) as Promise<{ logged: true }>,
  },
  // ── D4a: network settings (Wi-Fi over iwd D-Bus) — admin + appliance-only,
  // same gate as `device.*` above. `wifiConnect` is the ONE call site in the
  // whole dashboard client allowed to carry a plaintext Wi-Fi passphrase —
  // see `WifiPasswordRequestCard.tsx` (T1,
  // `commercial/docs/DESIGN-agent-body-network-2026-08.md` §5.2/§12) for why
  // that card, and only that card, is ever expected to call it with a `psk`.
  network: {
    /** `rescan` defaults to `true` server-side when omitted; `false` reads
     *  iwd's already-known list without triggering a fresh radio scan. */
    wifiScan: (rescan?: boolean) =>
      client.call('network.wifi_scan', { rescan }) as Promise<WifiScanResult>,
    /**
     * `psk` omitted/undefined connects to an open network or one iwd already
     * holds a stored credential for (`WifiNetwork.known`) — never guessed,
     * never defaulted to an empty string. `source: 'operator_console_prompted'`
     * is the ONE non-default value the gateway's closed audit-source
     * allowlist recognizes (`wifi_connect_audit_source` in `handlers.rs`);
     * omitting it (every other caller) keeps the audit trail's pre-existing
     * `"dashboard"` label — passing anything else here would silently do the
     * same thing, so the type only offers the one meaningful value.
     */
    wifiConnect: (ssid: string, psk?: string, source?: 'operator_console_prompted') =>
      client.call('network.wifi_connect', { ssid, psk, source }) as Promise<{
        state: string;
        ssid: string;
      }>,
  },
  // ── v1.81 F5 part A: protected-mode admin page (Admin + current MFA). ──
  // Mutations take the CSRF token of the step-up proof; the server re-checks
  // Admin, the five-minute window and the token on every call.
  protectedMode: {
    /** Same proof as `migration.confirmations.step_up`; valid on both pages. */
    stepUp: (password: string, code: string) =>
      client.call('isolation.connector_step_up', { password, code }) as Promise<{ verified: boolean }>,
    employeeList: () =>
      client.call('isolation.employee_list', {}) as Promise<ProtectedEmployeeList>,
    propose: (input: ProtectedProposeInput, csrf: number[]) =>
      client.call('isolation.employee_propose', { ...input, csrf_token: csrf }) as Promise<ProtectedProposeResult>,
    tombstone: (label: string, employeeId: string, csrf: number[]) =>
      client.call('isolation.employee_tombstone', { label, employee_id: employeeId, csrf_token: csrf }) as Promise<ProtectedTombstoneResult>,
    purgeRequests: (csrf: number[]) =>
      client.call('isolation.employee_purge_requests', { csrf_token: csrf }) as Promise<{ purged: number; index_rows_removed: number }>,
    connectorList: (after?: string) =>
      client.call('isolation.connector_list', after ? { after } : {}) as Promise<ProtectedConnectorList>,
    provision: (input: ProtectedConnectorProvisionInput, csrf: number[]) =>
      client.call('isolation.connector_provision', { ...input, csrf_token: csrf }) as Promise<{
        account: string;
        details: boolean;
        readback_required: boolean;
      }>,
    revoke: (account: string, csrf: number[]) =>
      client.call('isolation.connector_revoke', { account, csrf_token: csrf }) as Promise<{
        account: string;
        active: boolean;
        readback_required: boolean;
      }>,
    importLegacy: (csrf: number[]) =>
      client.call('isolation.connector_import_legacy', { csrf_token: csrf }) as Promise<ProtectedImportResult>,
    tenantSource: () =>
      client.call('google.delegation.get') as Promise<ProtectedTenantSourceView>,
    attestSubject: (input: GoogleAttestSubjectInput, csrf: number[]) =>
      client.call('google.delegation.attest_subject', { ...input, csrf_token: csrf }) as Promise<{
        agent_id: string;
        subject: string;
        user_id: string;
        attested_at: string;
        email_self_set: boolean;
        acknowledged_self_set: boolean;
        attestation: string;
      }>,
    revokeAttestation: (agentId: string, csrf: number[]) =>
      client.call('google.delegation.revoke_attestation', { agent_id: agentId, csrf_token: csrf }) as Promise<{
        agent_id: string;
        revoked: boolean;
      }>,
    websiteCredentials: () =>
      client.call('website_credentials.list', {}) as Promise<{ credentials: ProtectedWebsiteCredential[] }>,
  },
  // ── end v1.81 F5 part A ──
};

/** Admin-only department management grants (Enterprise). */
export interface DeptGrantEntry {
  user_id: string;
  display_name: string;
  email: string;
  department: string;
  groups: GrantGroup[];
  granted_by: string;
  granted_at: string;
}

export interface DeptGrantOptions {
  departments: { name: string; agent_count: number }[];
  mirror_mismatch_count: number;
}

export interface RedactionLeakTestSummary {
  schema_version: number;
  passed: boolean;
  requests: number;
  mappings: number;
  checks: {
    canaries_absent: boolean;
    originals_absent: boolean;
    residuals_absent: boolean;
    reply_restored: boolean;
  };
}
