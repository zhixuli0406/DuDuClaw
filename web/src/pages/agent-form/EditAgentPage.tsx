import { MainAccessSection } from './MainAccessSection';
import { ReachSummary } from '@/components/org/ReachSummary';
import type { ReachReview } from '@/lib/api';
import { useCompanyTimeZone } from '@/lib/company-time';
import { canSelectAgent } from '@/stores/callable-agents-store';
import { useSelectableAgents, useVisibleAgents } from '@/lib/data-scope';
import { useProductPolicy } from '@/lib/product-policy';
import { useEffect, useRef, useState, useCallback } from 'react';
import { useIntl } from 'react-intl';
import { useNavigate, useParams, useSearchParams } from 'react-router';
import { useAgentsStore } from '@/stores/agents-store';
import { useSystemStore } from '@/stores/system-store';
import { useAuthStore } from '@/stores/auth-store';
import { departmentsOf } from '@/lib/agents';
import {
  api,
  type AgentDetail,
  type AgentDetailV168,
  type AgentEffort,
  type AgentTeamRoleKey,
  type AgentUpdateParams,
  type ComputerUseMode,
  type ComputerUseConfig,
  type ContractConfig,
  type RuntimeProvider,
  type ChannelStatus,
  type DbSourceSummary,
} from '@/lib/api';
import { AddChannelDialog } from '@/components/channels/AddChannelDialog';
import { ModelSelect } from '@/components/shared/ModelSelect';
import { useAvailableModels } from '@/hooks/useAvailableModels';
import { normalizeActions } from '@/components/odoo/permissions';
import { OdooPermissionsEditor } from '@/components/odoo/OdooPermissionsEditor';
import { OdooPermissionSummary } from '@/components/odoo/OdooPermissionSummary';
import { OdooAgentHighRiskSection } from '@/components/odoo/OdooAgentHighRiskSection';
import { isCurrentUserAdmin, isPermissionDeniedError } from '@/lib/odoo-admin-guard';
import { ChipEditor } from '@/components/shared/ChipEditor';
import { AccountPoolSelect } from '@/components/shared/AccountPoolSelect';
import { ModelSettingsSection } from '@/components/brain/ModelSettingsSection';
import { AnswerStreamSettings } from '@/components/brain/AnswerStreamSettings';
import { EngineSettingsSection } from '@/components/brain/EngineSettingsSection';
import { ToolCatalogPicker } from '@/components/shared/ToolCatalogPicker';
import { CapabilityToggles } from '@/components/shared/CapabilityToggles';
import {
  MoneyField,
  DurationField,
  ScheduleBuilder,
  DangerZone,
  ConfirmDialog,
  RiskConfirmDialog,
  type SelectOption,
} from '@/components/settings/controls';
import { toast } from '@/lib/toast';
import { settingsRefusal } from '@/lib/settings-refusal';
import {
  Bot,
  Sparkles,
  Wrench,
  Plug,
  User,
  Cpu,
  Wallet,
  Repeat,
  Settings2,
  ChevronRight,
  ArrowRight,
  Plus,
  Pencil,
  TestTube,
  Trash2,
} from 'lucide-react';
import { cn } from '@/lib/utils';
import {
  Button,
  Empty,
  ErrorState,
  useErrorMessage,
  Spinner,
  Input,
  Textarea,
  BreadcrumbHeader,
  SettingsShell,
  SettingsTab,
  SettingsSection,
  SettingsCard,
  SettingsRow,
  SettingsSaveState,
  Checkbox,
  Tabs,
  TabsList,
  TabsTab,
  TabsPanel,
  type SettingsNavGroup,
  type SettingsSaveStatus,
} from '@/components/mds';
import {
  RUNTIME_PROVIDERS,
  COARSE_TOOL_RUNTIMES,
  UTILITY_CAPABLE_RUNTIMES,
  EFFORT_LEVELS,
  TEAM_ROLE_KEYS,
  DEFAULT_V168,
  AGENT_ROLES,
  AUTONOMY_LEVELS,
  DEFAULT_RUNTIME,
  DEFAULT_EVOLUTION_ADVANCED,
  DEFAULT_CAPABILITIES,
  DEFAULT_OS_WATCH,
  DEFAULT_RESEARCH,
  DEFAULT_ODOO,
  DEFAULT_ADVANCED,
} from './defaults';
import { KnowledgeBindingSection } from './KnowledgeBindingSection';
import { AgentOwnChannelsSection } from './AgentOwnChannelsSection';
import { ToolPolicyEditor } from './editors';
import {
  buildUpdatePayload,
  isAdminOnlyPath,
  teamRolesShareVendor,
  utilityModelMismatchesRuntime,
  effectiveRuntimeTimeout,
  runtimeTimeoutNeedsAdmin,
  DEFAULT_RUN_TIMEOUT_SECS,
  type OdooFormState,
  clampInt,
  permissionFormValues,
} from './editPayload';
import { ToolNameListField, TypedKvTable } from './v168-controls';
import { ActionRulesEditor } from './ActionRulesEditor';
import { ToolPermissionMatrix } from './ToolPermissionMatrix';
import { PermissionHistory } from './PermissionHistory';
import { RowText, RowNumber, RowSwitch, RowSelect, FieldBlock } from './form-rows';
import { isRemovedRuntime } from '@/lib/deprecated-runtimes';
import { buildDbSourceCapabilityRows, toggleDbSourceCapability } from './dbSourceCapability';
import { ChangeReviewDialog, type ChangeReviewState } from '@/components/agent-files/ChangeReviewDialog';
import { analysisUnavailable, responseNeedsDialog } from '@/components/agent-files/review-text';
import type { AgentFileSaveAction, AgentFileSaveResponse } from '@/lib/agent-files-types';
import { AgentSkillsPanel } from '@/components/skills/AgentSkillsPanel';
import { sortAgentsByName } from '@/lib/skill-library';

/**
 * W2-8 — client-side mirror of the gateway's `notify_governance::QuietWindow::
 * parse`: same `H:MM-H:MM`/`HH:MM-HH:MM` shape, same range check, same
 * degenerate-window (`start == end`) rejection. Kept intentionally narrower
 * than the backend's fail-open reader (which treats a malformed value as "no
 * quiet hours") — here an invalid-but-non-empty value should surface as a
 * visible inline error, not silently behave as if the field were blank.
 * Empty string is valid (means "not set").
 */
function isValidQuietHoursFormat(raw: string): boolean {
  const s = raw.trim();
  if (s === '') return true;
  const m = s.match(/^(\d{1,2}):(\d{2})-(\d{1,2}):(\d{2})$/);
  if (!m) return false;
  const h1 = Number(m[1]);
  const min1 = Number(m[2]);
  const h2 = Number(m[3]);
  const min2 = Number(m[4]);
  if (h1 > 23 || min1 > 59 || h2 > 23 || min2 > 59) return false;
  return !(h1 === h2 && min1 === min2);
}

/** Settings sub-tab whitelist (spec §5.3 式2/式3). `?tab=` is validated against
 *  this set; unknown values fall back to `general`. */
const SUBTABS = [
  'skills',
  'tools',
  'integration',
  'general',
  'brain',
  'budget',
  'automation',
  'advanced',
] as const;
type SubTab = (typeof SUBTABS)[number];

/**
 * WP-C (§2-2) — the former 模型 and 執行環境 tabs merged into one 腦袋與引擎 tab
 * ("which brain does this staff member run on, on whose account, via which
 * engine" is a single mental task, and splitting it across two non-adjacent
 * rail items with 預算 wedged between them was the audit's strongest scatter
 * evidence). Old `?tab=` values stay honoured so existing bookmarks and any
 * deep link written before the merge still land somewhere correct.
 */
const SUBTAB_ALIASES: Readonly<Record<string, SubTab>> = {
  model: 'brain',
  runtime: 'brain',
};

/** Resolve a raw `?tab=` value: whitelist → legacy alias → `general`. */
function resolveSubTab(raw: string): SubTab {
  if ((SUBTABS as readonly string[]).includes(raw)) return raw as SubTab;
  return SUBTAB_ALIASES[raw] ?? 'general';
}

/**
 * R-EDIT-SOURCE — the "the real switch for this lives over there" line that
 * every read-only mirror or adjacent-concept block gets. Plain text plus an
 * arrow; deliberately quiet so it reads as guidance, not as another control
 * competing with the fields above it.
 */
function CrossLink({ label, onClick }: { label: string; onClick: () => void }) {
  return (
    <button
      type="button"
      onClick={onClick}
      className="inline-flex items-center gap-1 text-xs font-medium text-brand underline-offset-2 transition-colors hover:underline"
    >
      {label}
      <ArrowRight className="size-3.5" />
    </button>
  );
}

/**
 * ODO — this page's local extension of the shared `DEFAULT_ODOO` (defaults.ts).
 * `unblock_models` and the two clear-secret toggles are additions this tab
 * needs — ported from the per-agent Odoo edit form that used to live on
 * `OdooPage.tsx` before WP-D made that copy read-only (single-writer:
 * `agents.update`'s `odoo` object, not the separate `odoo.agent_config_set`
 * RPC the old form used — same empty-string-clears semantics either way, see
 * `apply_odoo_to_table` in the gateway). Kept local rather than widening the
 * shared default, which nothing else consumes today but shouldn't gain
 * page-specific UI-only fields.
 */
const DEFAULT_ODOO_FORM: OdooFormState = {
  ...DEFAULT_ODOO,
  unblock_models: [],
  clear_api_key: false,
  clear_password: false,
};

/**
 * EditAgentPage — standalone route (/agents/:id/edit) for deep-editing an AI
 * employee. Rebuilt for WP2.3 as a Multica master-detail settings surface
 * (spec §5.3 式2 Capabilities/Settings): a BreadcrumbHeader over a two-pane
 * `SettingsShell` (grouped left rail → `max-w-3xl` scrolling content). Every
 * field from the former 1234-line two-level-tab form is preserved and regrouped
 * into nine sub-tabs across two rail groups (能力 / 設定).
 *
 * v1.68 W1: every section is prefilled from the one `agents.inspect` payload
 * and a save sends only the fields the operator edited (`dirtyRef` +
 * `buildUpdatePayload`), so an untouched or never-loaded saved value is never
 * overwritten. Admin-only fields are disabled and never sent for non-admins.
 */
export function EditAgentPage() {
  const intl = useIntl();
  const { id } = useParams();
  const user = useAuthStore(s => s.user);
  const bindings = useAuthStore(s => s.bindings);
  const visible = useVisibleAgents();
  const isPersonal = useSystemStore(s => s.status?.edition_profile) === 'personal';
  if (user?.role !== 'admin' && !isPersonal && !visible.some(a => a.name === id)) {
    return <div role="note" className="p-6 text-sm text-muted-foreground">{intl.formatMessage({ id: 'agents.teamReadOnly' })}</div>;
  }
  // Team access is display-only; do not mount editors or memory loaders.
  if (user?.role === 'manager' && !bindings.some(b => b.agent_name === id)) {
    return <div role="note" className="p-6 text-sm text-muted-foreground">{intl.formatMessage({ id: 'agents.teamReadOnly' })}</div>;
  }
  return <EditAgentPageContent />;
}

function EditAgentPageContent() {
  const companyTime = useCompanyTimeZone();
  const timezonePlaceholder = companyTime.status === 'set' ? companyTime.zone ?? 'Asia/Taipei' : 'Asia/Taipei';
  const policy = useProductPolicy();
  const intl = useIntl();
  const errorText = useErrorMessage();
  const navigate = useNavigate();
  const { id } = useParams<{ id: string }>();
  const [searchParams, setSearchParams] = useSearchParams();
  const { updateAgent, fetchAgents } = useAgentsStore();
  const agents = useSelectableAgents(false);
  const isPersonal = useSystemStore((s) => s.status?.edition_profile) === 'personal';

  // Sub-tab state lives in `?tab=` (replace + whitelist).
  const rawTab = searchParams.get('tab') ?? 'general';
  const tab: SubTab = resolveSubTab(rawTab);
  const setTab = useCallback(
    (next: string) => {
      const nextParams = new URLSearchParams(searchParams);
      nextParams.set('tab', next);
      setSearchParams(nextParams, { replace: true });
    },
    [searchParams, setSearchParams],
  );

  // ── Agent detail load (the dialog received it as a prop; the page owns it) ──
  const [agent, setAgent] = useState<(AgentDetail & AgentDetailV168) | null>(null);
  // Both of these were `formatError(e)` — the raw JS/API string rendered into
  // the page and into a toast (P05 Blocker, phase-4 audit). Keep the thrown
  // value; `ErrorState` / `useErrorMessage` do the plain-language translation.
  const [loadError, setLoadError] = useState<unknown>(null);
  const [loading, setLoading] = useState(true);
  const [reloadNonce, setReloadNonce] = useState(0);
  useEffect(() => {
    if (!id) return;
    let cancelled = false;
    setLoading(true);
    setLoadError(null);
    api.agents.inspect(id)
      .then((detail) => {
        if (cancelled) return;
        setAgent(detail);
        setLoading(false);
      })
      .catch((e: unknown) => {
        if (cancelled) return;
        setLoadError(e);
        setLoading(false);
      });
    return () => { cancelled = true; };
  }, [id, reloadNonce]);

  // Deep-link support: the 上級 dropdown lists existing agents — make sure the
  // roster is loaded even when this page is the first one visited.
  useEffect(() => {
    if (agents.length === 0) void fetchAgents();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // ── Autosave engine ────────────────────────────────────────────────
  // There is no manual 儲存 button: every user edit schedules a debounced,
  // single-flight save. `saveStatus` drives the header SettingsSaveState.
  const [saveStatus, setSaveStatus] = useState<SettingsSaveStatus>('idle');
  const [saveError, setSaveError] = useState<unknown>(null);
  // Monotonic change counter — bumped by every USER edit (never by the
  // programmatic agent-load / lazy prefills). A change reschedules the debounce;
  // the ref mirror is read synchronously by the single-flight loop.
  const [changeCounter, setChangeCounter] = useState(0);
  const changeCounterRef = useRef(0);
  const bumpChange = useCallback(() => {
    changeCounterRef.current += 1;
    setChangeCounter(changeCounterRef.current);
  }, []);
  // v1.68 W1 — per-field dirty map (a ref so it reads/resets synchronously
  // across the async save loop). Every USER edit adds its field path
  // (`form.display_name`, `caps.allowed_tools`, `v.team_roles.executor.model`,
  // `kv` …); a save sends exactly those paths and nothing else, so a value the
  // form never loaded or the operator never touched is never overwritten
  // (audit F1/F2/F6). `contractDirtyRef` gates the separate contract.update.
  const dirtyRef = useRef<Set<string>>(new Set());
  const contractDirtyRef = useRef(false);
  const markDirty = useCallback((path: string) => {
    dirtyRef.current.add(path);
    bumpChange();
  }, [bumpChange]);
  const markContractEdit = useCallback(() => {
    contractDirtyRef.current = true;
    bumpChange();
  }, [bumpChange]);
  // Single-flight guards: never two saves at once; one trailing save if edits
  // land while a save is in flight.
  const saveInFlightRef = useRef(false);
  const trailingSaveRef = useRef(false);
  const performSaveRef = useRef<() => Promise<void>>(async () => {});
  const savedResetTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  // Change 2 — one shared confirm dialog for high-risk (DangerZone) switches.
  // Turning a switch ON opens it; confirming runs `apply` (the normal updater,
  // so autosave fires too). Turning OFF applies immediately, no dialog.
  // `messageId` lets each call site override the generic "high risk setting"
  // copy with a sentence that names the actual consequence (phase4 audit —
  // six permission-expansion switches were sharing one canned warning with no
  // per-switch impact); omitting it keeps the old generic message.
  const [dangerConfirm, setDangerConfirm] = useState<{ label: string; apply: () => void; messageId?: string } | null>(null);
  const guardDanger = useCallback(
    (label: string, apply: (v: boolean) => void, messageId?: string) => (v: boolean) => {
      if (v === true) {
        setDangerConfirm({ label, apply: () => apply(true), messageId });
      } else {
        apply(false);
      }
    },
    [],
  );

  // (The former `runtime.detect` fetch lived here purely to feed the PTY-pool
  // default-enable effect removed further down; with that effect gone the call
  // had no remaining consumer, so it was dropped along with it.)
  // Departments pre-created in the registry (may have no members yet) — merged
  // into the free-input datalist alongside the in-use set below.
  const [registryDepartments, setRegistryDepartments] = useState<string[]>([]);
  useEffect(() => {
    let alive = true;
    api.departments
      .list()
      .then((r) => alive && setRegistryDepartments((r.departments ?? []).map((d) => d.name)))
      .catch(() => {/* list is manager+; degrade to in-use-only options */});
    return () => {
      alive = false;
    };
  }, []);

  // Available models (cloud + local) — live from the registry, deduped/cached.
  const {
    models: availableModels,
    loading: modelsLoading,
    error: modelsError,
    discoveredAt: modelsDiscoveredAt,
    refreshing: modelsRefreshing,
    refresh: modelsRefresh,
    brainCatalog,
  } = useAvailableModels(id);

  // Local form state — initialized from agent once the detail loads. Every
  // section below is prefilled from the one `agents.inspect` payload; a field
  // the gateway did not return (older gateway) keeps its default and is never
  // sent unless the operator edits it (see `dirtyRef`).
  const [form, setForm] = useState<AgentUpdateParams>({});

  // CAP — capabilities form (admin-only server-side; see `isAdmin`).
  const [caps, setCaps] = useState<typeof DEFAULT_CAPABILITIES>(DEFAULT_CAPABILITIES);
  // Raw allowed/denied/policy editors collapse by default — the plain-language
  // CapabilityToggles are the primary surface; auto-opened by the prefill when
  // the agent already has an allowlist or Progent policy.
  const [showAdvancedTools, setShowAdvancedTools] = useState(false);
  // RM-026 — the four raw permission blocks (allow list, deny list, action
  // rules, approval list) live in a collapsed 進階設定 under the 工具權限 table.
  // They read/write the same `caps`, so the table and these stay in sync.
  const [showPermAdvanced, setShowPermAdvanced] = useState(false);
  const [permTab, setPermTab] = useState<'matrix' | 'history'>('matrix');
  // Bumped when the table's change was sent, so the history tab reloads.
  const [permHistoryKey, setPermHistoryKey] = useState(0);
  const [thirdPartyRefreshKey, setThirdPartyRefreshKey] = useState(0);

  // DB — configured read-only SQL data sources, for the "可使用的資料庫來源"
  // checkbox list. `null` means either "not loaded yet" or "the operator
  // isn't an admin" (`db_sources.list` is admin-only server-side) — both
  // render as "hide the field entirely", never an error banner (WP-C).
  const [dbSourceOptions, setDbSourceOptions] = useState<DbSourceSummary[] | null>(null);
  const [dbSourceOptionsLoaded, setDbSourceOptionsLoaded] = useState(false);

  // OW — v1.39 OS-native [os_watch] form.
  const [osWatch, setOsWatch] = useState<typeof DEFAULT_OS_WATCH>(DEFAULT_OS_WATCH);

  // Belief loop × goal contract gap 2 — self-study [research] form.
  const [research, setResearch] = useState<typeof DEFAULT_RESEARCH>(DEFAULT_RESEARCH);

  // CON — contract form, loaded lazily via contract.get on first tab open
  const [contract, setContract] = useState<ContractConfig>({ must_not: [], must_always: [], max_tool_calls_per_turn: 0 });
  const [contractLoaded, setContractLoaded] = useState(false);
  // The two list editors keep the raw text while someone types, so a space
  // at the end of a line or a fresh empty line is not eaten by the parse.
  // Reset to `null` whenever the contract is (re)loaded from the server.
  const [contractDraft, setContractDraft] = useState<{ must_not: string; must_always: string } | null>(null);
  // The contract save answers with the shared review envelope. A held answer
  // (needs confirmation, blocked, conflict, rejected, sent for review) opens
  // ChangeReviewDialog; the follow-up resends the SAME contract that was
  // checked (`contractSentRef`), never whatever the editor holds by then.
  const contractHashRef = useRef<string | undefined>(undefined);
  const contractSentRef = useRef<ContractConfig | null>(null);
  const [contractReview, setContractReview] = useState<ChangeReviewState | null>(null);
  const contractReviewOpenRef = useRef(false);
  useEffect(() => { contractReviewOpenRef.current = contractReview !== null; }, [contractReview]);
  const [contractReviewBusy, setContractReviewBusy] = useState(false);
  const [contractReviewError, setContractReviewError] = useState<string | null>(null);
  // 'held': the last edit was not applied; 'pending': it waits for an admin.
  const [contractHeld, setContractHeld] = useState<'held' | 'pending' | null>(null);

  // RT — runtime form ([runtime] provider / fallback).
  const [runtime, setRuntime] = useState<typeof DEFAULT_RUNTIME>(DEFAULT_RUNTIME);

  // EVO — advanced evolution form.
  const [evoAdv, setEvoAdv] = useState<typeof DEFAULT_EVOLUTION_ADVANCED>(DEFAULT_EVOLUTION_ADVANCED);


  // ODO — per-agent Odoo override form. Non-secret fields prefill from
  // inspect; api_key/password stay write-only.
  const [odoo, setOdoo] = useState<OdooFormState>(DEFAULT_ODOO_FORM);
  const [odooEffective, setOdooEffective] = useState<import('@/lib/api').OdooAgentConfig | null>(null);
  useEffect(() => {
    let active = true;
    setOdooEffective(null);
    if (agent) {
      api.odoo.agentConfigGet(agent.name).then((config) => {
        if (active) setOdooEffective(config);
      }).catch(() => { if (active) setOdooEffective(null); });
    }
    return () => { active = false; };
  }, [agent]);

  // v1.68 W1 — the new per-employee controls (budget daily cap, effort,
  // minimal context, team roles, guardrails, decision continuity, night
  // engine, live forking).
  const [v168, setV168] = useState<typeof DEFAULT_V168>(DEFAULT_V168);

  // v1.68 W1 — the server's message when a save carrying typed key/value
  // entries was rejected (the gateway parses the result as `AgentConfig`).
  const [kvServerError, setKvServerError] = useState<string | null>(null);

  // Admin-only fields (org fields, the whole [capabilities] table, sandbox,
  // can_modify_own_soul): the gateway refuses and audits them for anyone
  // else, so the page disables them and never sends them for a non-admin.
  const isAdmin = useAuthStore((st) => st.user?.role === 'admin');
  const authUserId = useAuthStore((st) => st.user?.id ?? null);
  const authAttempt = useAuthStore((st) => st.authAttempt);
  const ownsModel = useAuthStore(st => (st.bindings ?? []).some(b => b.agent_name === id && b.access_level === 'owner'));
  const canEditModel = isAdmin || ownsModel;

  const [odooAccessBusy, setOdooAccessBusy] = useState(false);
  const [odooAccessError, setOdooAccessError] = useState<string | null>(null);
  const [odooAccessPending, setOdooAccessPending] = useState<Partial<Pick<import('@/lib/api').OdooAgentAccessSet, 'permission_override' | 'act_as_requester'>> | null>(null);
  const odooAccessSaving = useRef(false);
  const odooAccessAgent = useRef(agent?.name);
  odooAccessAgent.current = agent?.name;
  const clearOdooAccessCache = useCallback(() => {
    odooAccessSaving.current = false;
    setOdooEffective(null);
    setOdooAccessPending(null);
    setOdooAccessBusy(false);
  }, []);
  useEffect(() => { setOdooAccessPending(null); setOdooAccessError(null); }, [agent?.name]);
  useEffect(() => {
    if (!isAdmin) {
      clearOdooAccessCache();
      setOdooAccessError(null);
    } else {
      setOdooAccessPending(null);
      setOdooAccessError(null);
    }
  }, [isAdmin, authUserId, authAttempt, clearOdooAccessCache]);
  async function saveOdooAccess(patch: NonNullable<typeof odooAccessPending>, acknowledgeRisk: boolean) {
    if (!isCurrentUserAdmin()) {
      clearOdooAccessCache();
      setOdooAccessError(errorText({ code: 'forbidden' }));
      return;
    }
    if (!agent || !odooEffective || odooAccessSaving.current) return;
    const agentId = agent.name;
    odooAccessSaving.current = true;
    setOdooAccessBusy(true);
    setOdooAccessError(null);
    try {
      const result = await api.odoo.agentAccessSet({ agent_id: agentId, ...patch, acknowledge_risk: acknowledgeRisk });
      if (odooAccessAgent.current !== agentId || !isCurrentUserAdmin()) {
        if (!isCurrentUserAdmin()) clearOdooAccessCache();
        return;
      }
      setOdooEffective((current) => current ? { ...current, permission_override: result.permission_override, act_as_requester: result.act_as_requester } : current);
      setOdooAccessPending(null);
    } catch (err) {
      if (isPermissionDeniedError(err)) {
        clearOdooAccessCache();
        setOdooAccessError(settingsRefusal(err, errorText(err)));
        return;
      }
      if (odooAccessAgent.current === agentId) setOdooAccessError(settingsRefusal(err, errorText(err)));
    } finally {
      odooAccessSaving.current = false;
      setOdooAccessBusy(false);
    }
  }
  const [departmentReview, setDepartmentReview] = useState<{ department: string; review: ReachReview }>();
  const targetDepartment = form.department ?? '';
  useEffect(() => {
    setDepartmentReview(undefined);
    if (!isAdmin || isPersonal || !agent || targetDepartment === (agent.department ?? '')) return;
    let alive = true;
    const timer = setTimeout(() => {
      api.users.deptGrants.reachPreview(agent.name, targetDepartment)
        .then(review => { if (alive) setDepartmentReview({ department: targetDepartment, review }); })
        .catch(() => { if (alive) setDepartmentReview({ department: targetDepartment, review: { reach: null, reach_digest: null } }); });
    }, 300);
    return () => { alive = false; clearTimeout(timer); };
  }, [isAdmin, isPersonal, agent, targetDepartment]);

  const [savedRuntimeTimeout, setSavedRuntimeTimeout] = useState(300);
  const savedRuntimeTimeoutRef = useRef(300);
  const savedRuntimeIdleRef = useRef(900);
  const [runtimeDefaultIdle, setRuntimeDefaultIdle] = useState(900);
  const [runtimeTimeoutError, setRuntimeTimeoutError] = useState(false);
  const [runtimeEffectiveTimeout, setRuntimeEffectiveTimeout] = useState(DEFAULT_RUN_TIMEOUT_SECS);
  const [runtimeMaxTimeout, setRuntimeMaxTimeout] = useState(3600);
  const [runtimeTurnsLimit, setRuntimeTurnsLimit] = useState(200);
  const [runtimeDefaultTurns, setRuntimeDefaultTurns] = useState(50);
  const savedRuntimeTurnsRef = useRef(50);
  const isAdminRef = useRef(isAdmin);
  useEffect(() => { isAdminRef.current = isAdmin; }, [isAdmin]);
  // The gateway's own admin-only path list (`agents.inspect.admin_only_fields`);
  // `isAdminOnlyPath` falls back to the built-in table when it is absent.
  const adminOnlyFieldsRef = useRef<ReadonlyArray<string> | undefined>(undefined);
  useEffect(() => { adminOnlyFieldsRef.current = agent?.admin_only_fields; }, [agent]);
  // CON — the boundaries editor is writable for an admin or this employee's
  // owner; everyone else who can open the page sees it read-only.
  const bindings = useAuthStore((st) => st.bindings);
  const canEditContract =
    isAdmin || (bindings ?? []).some((b) => b.agent_name === id && b.access_level === 'owner');
  const canEditContractRef = useRef(canEditContract);
  useEffect(() => { canEditContractRef.current = canEditContract; }, [canEditContract]);

  // ── Channels (2026-08-13 unification) ──
  // The 整合 tab no longer keeps its own raw token fields — it shows this
  // agent's channels from the same `channels.status` source the 管理→通道
  // page reads, and adds/edits through the shared AddChannelDialog
  // (`channels.add`, which hot-starts the bot; the raw agents.update token
  // path never did). Global/webhook channels stay on the management page.
  const [agentChannels, setAgentChannels] = useState<ReadonlyArray<ChannelStatus>>([]);
  const [showAddChannel, setShowAddChannel] = useState(false);
  const [editChannelTarget, setEditChannelTarget] = useState<string | null>(null);
  const [removeChannelTarget, setRemoveChannelTarget] = useState<string | null>(null);
  const [removingChannel, setRemovingChannel] = useState(false);
  const fetchAgentChannels = useCallback(async () => {
    if (!id) return;
    try {
      const result = await api.channels.status();
      setAgentChannels((result?.channels ?? []).filter((ch) => ch.name.endsWith(`:${id}`)));
    } catch {
      // Non-fatal: the section renders its empty-state hint; the management
      // page is the place to debug a broken channels backend.
      setAgentChannels([]);
    }
  }, [id]);
  useEffect(() => { void fetchAgentChannels(); }, [fetchAgentChannels]);
  const testAgentChannel = useCallback(async (name: string) => {
    try {
      const result = await api.channels.test(name);
      // Same honesty rule as ChannelsPage: `sent` is the only real success;
      // `credential_only` must not render green.
      if (result.sent) toast.success(result.detail);
      else toast.error(result.detail);
    } catch {
      toast.error(intl.formatMessage({ id: 'channels.testFailed' }));
    }
  }, [intl]);
  const removeAgentChannel = useCallback(async (name: string) => {
    setRemovingChannel(true);
    try {
      await api.channels.remove(name);
      toast.success(intl.formatMessage({ id: 'channels.removed' }, { type: name }));
      setRemoveChannelTarget(null);
      await fetchAgentChannels();
    } catch (e) {
      toast.error(intl.formatMessage({ id: 'channels.removeFailed' }, { error: String(e) }));
    } finally {
      setRemovingChannel(false);
    }
  }, [intl, fetchAgentChannels]);

  // Advanced — G.8 scattered fields + the typed key/value editor.
  const [adv, setAdv] = useState<typeof DEFAULT_ADVANCED>(DEFAULT_ADVANCED);

  // Prefill every section from the single `agents.inspect` payload. A pure
  // prefill never marks anything dirty, so nothing here is ever written back
  // unless the operator edits it.
  useEffect(() => {
    if (!agent) return;
    // Determine current preferred/fallback as unified IDs. No hardcoded model
    // default — fall back to empty so ModelSelect prompts a live choice rather
    // than fabricating a model that may not exist for this deployment.
    const localModel = agent.model?.local?.model ?? '';
    const preferLocal = agent.model?.local?.prefer_local ?? false;
    const currentPreferred = preferLocal && localModel
      ? `local:${localModel}`
      : agent.model?.preferred ?? '';
    const ev = agent.evolution;
    const ct = agent.container;

    setForm({
      display_name: agent.display_name,
      role: agent.role,
      status: agent.status ?? 'active',
      trigger: agent.trigger,
      icon: agent.icon,
      reports_to: agent.reports_to,
      department: agent.department ?? '',
      preferred: currentPreferred,
      fallback: agent.model?.fallback ?? '',
      api_mode: (agent.model?.api_mode ?? 'cli') as 'cli' | 'direct' | 'auto',
      local_model: localModel,
      prefer_local: preferLocal,
      use_router: agent.model?.local?.use_router ?? false,
      // '' = no per-employee override (inherit the global reply language).
      reply_language:
        typeof agent.prompt?.reply_language === 'string' ? agent.prompt.reply_language : '',
      memory_language: agent.memory?.language ?? 'auto',
      monthly_limit_cents: agent.budget?.monthly_limit_cents ?? 5000,
      warn_threshold_percent: agent.budget?.warn_threshold_percent ?? 80,
      hard_stop: agent.budget?.hard_stop ?? true,
      when_unavailable: agent.budget?.when_unavailable ?? 'allow',
      heartbeat_enabled: agent.heartbeat?.enabled ?? false,
      heartbeat_interval: agent.heartbeat?.interval_seconds ?? 3600,
      // F1 — the saved cron (older gateways do not return it: the field then
      // shows empty and is only sent once the operator edits it).
      heartbeat_cron: agent.heartbeat?.cron ?? '',
      // RM-137: what the gateway applies (`effective_permissions`), not a
      // UI-side default — a missing `can_create_agents` is OFF for every
      // non-main employee. Display only; untouched switches are never sent.
      ...permissionFormValues(agent),
      gvu_enabled: ev?.gvu_enabled ?? true,
      max_active_skills: ev?.max_active_skills ?? 5,
      skill_token_budget: ev?.skill_token_budget ?? 0,
      skill_budget_unlimited: ev?.skill_budget_unlimited ?? false,
      max_silence_hours: ev?.max_silence_hours ?? 12,
      sandbox_enabled: agent.sandbox_enabled ?? false,
      network_access: agent.network_access ?? false,
      timeout_ms: ct?.timeout_ms ?? 1800000,
    });
    dirtyRef.current = new Set();
    setSaveError(null);
    setSaveStatus('idle');
    setKvServerError(null);

    const c = agent.capabilities;
    setCaps({
      ...DEFAULT_CAPABILITIES,
      ...(c ?? {}),
      recipient_guard: c?.recipient_guard ?? DEFAULT_CAPABILITIES.recipient_guard,
      recipients: Array.isArray(c?.recipients) ? c.recipients.filter((value) => typeof value === 'string') : [],
      computer_use_config: {
        ...DEFAULT_CAPABILITIES.computer_use_config,
        ...(c?.computer_use_config ?? {}),
        // 0 on disk means "the default" (10 minutes) for the takeover window.
        takeover_idle_minutes:
          c?.computer_use_config?.takeover_idle_minutes || DEFAULT_CAPABILITIES.computer_use_config.takeover_idle_minutes,
      },
    } as typeof DEFAULT_CAPABILITIES);
    // Auto-expand the advanced editors when the agent already carries
    // engineer-level config an operator would otherwise not see.
    setShowAdvancedTools((c?.allowed_tools?.length ?? 0) > 0 || (c?.policy?.length ?? 0) > 0);

    const ow = agent.os_watch;
    setOsWatch({
      paths: ow?.paths ?? DEFAULT_OS_WATCH.paths,
      ignore: ow?.ignore ?? DEFAULT_OS_WATCH.ignore,
      debounce_ms: ow?.debounce_ms ?? DEFAULT_OS_WATCH.debounce_ms,
      max_events_per_min: ow?.max_events_per_min ?? DEFAULT_OS_WATCH.max_events_per_min,
    });
    setResearch({
      self_study: agent.research?.self_study ?? DEFAULT_RESEARCH.self_study,
      self_study_hour: agent.research?.self_study_hour ?? DEFAULT_RESEARCH.self_study_hour,
    });
    setContract({ must_not: [], must_always: [], max_tool_calls_per_turn: 0 });
    setContractDraft(null);
    setContractLoaded(false);
    contractHashRef.current = undefined;
    setContractReview(null);
    setContractHeld(null);

    const rt = agent.runtime;
    setRuntimeTurnsLimit(agent.max_turns_limit ?? 200);
    setRuntimeDefaultTurns(agent.default_max_turns ?? 50);
    savedRuntimeTurnsRef.current = rt?.max_turns ?? agent.default_max_turns ?? 50;
    savedRuntimeTimeoutRef.current = agent.timeout_authorization_ceiling_secs
      ?? effectiveRuntimeTimeout(rt?.timeout_secs, 300, agent.max_timeout_secs ?? 3600);
    setRuntimeEffectiveTimeout(agent.effective_timeout_secs
      ?? effectiveRuntimeTimeout(rt?.timeout_secs, DEFAULT_RUN_TIMEOUT_SECS, agent.max_timeout_secs ?? 3600));
    setRuntimeMaxTimeout(agent.max_timeout_secs ?? 3600);
    setRuntimeDefaultIdle(agent.default_idle_timeout_secs ?? 900);
    savedRuntimeIdleRef.current = rt?.idle_timeout_secs ?? agent.default_idle_timeout_secs ?? 900;
    setSavedRuntimeTimeout(savedRuntimeTimeoutRef.current);
    setRuntime({
      provider: (rt?.provider as RuntimeProvider) ?? DEFAULT_RUNTIME.provider,
      native_resume: (agent.settings?.runtime?.native_resume ?? rt?.native_resume) === true,
      fallback: agent.settings?.runtime?.fallback ?? rt?.fallback ?? DEFAULT_RUNTIME.fallback,
      fallbacks: agent.settings?.runtime?.fallbacks ?? rt?.fallbacks ?? [],
      utility_provider: rt?.utility_provider ?? DEFAULT_RUNTIME.utility_provider,
      max_turns: rt?.max_turns ?? null,
      idle_timeout_secs: rt?.idle_timeout_secs ?? null,
      timeout_secs: effectiveRuntimeTimeout(rt?.timeout_secs, agent.effective_timeout_secs ?? DEFAULT_RUN_TIMEOUT_SECS, agent.max_timeout_secs ?? 3600),
    });

    const ef = ev?.external_factors ?? {};
    setEvoAdv({
      external_factors: { ...DEFAULT_EVOLUTION_ADVANCED.external_factors, ...ef },
      skill_synthesis_enabled: ev?.skill_synthesis_enabled ?? DEFAULT_EVOLUTION_ADVANCED.skill_synthesis_enabled,
      skill_synthesis_threshold: ev?.skill_synthesis_threshold ?? DEFAULT_EVOLUTION_ADVANCED.skill_synthesis_threshold,
      skill_synthesis_cooldown_hours: ev?.skill_synthesis_cooldown_hours ?? DEFAULT_EVOLUTION_ADVANCED.skill_synthesis_cooldown_hours,
      skill_trial_ttl: ev?.skill_trial_ttl ?? DEFAULT_EVOLUTION_ADVANCED.skill_trial_ttl,
      skill_graduation_min_lift: ev?.skill_graduation_min_lift ?? DEFAULT_EVOLUTION_ADVANCED.skill_graduation_min_lift,
    });

    const od = agent.odoo;
    setOdoo({
      ...DEFAULT_ODOO_FORM,
      profile: od?.profile ?? '',
      allowed_models: od?.allowed_models ?? [],
      unblock_models: od?.unblock_models ?? [],
      allowed_actions: od?.allowed_actions ?? [],
      company_ids: (od?.company_ids ?? []).join(', '),
      url: od?.url ?? '',
      db: od?.db ?? '',
      username: od?.username ?? '',
    });

    setAdv({
      ...DEFAULT_ADVANCED,
      account_pool: agent.model?.account_pool ?? [],
      utility: agent.model?.utility ?? '',
      heartbeat_max_concurrent_runs: agent.heartbeat?.max_concurrent_runs ?? DEFAULT_ADVANCED.heartbeat_max_concurrent_runs,
      heartbeat_cron_timezone: agent.heartbeat?.cron_timezone ?? '',
      proactive_timezone: agent.proactive?.timezone ?? '',
      proactive_max_turns: agent.proactive?.max_turns ?? null,
      proactive_notify_channel: agent.proactive?.notify_channel ?? '',
      proactive_notify_chat_id: agent.proactive?.notify_chat_id ?? '',
      proactive_notify_thread_id: agent.proactive?.notify_thread_id ?? '',
      // W2-8 — the agent's OWN raw value, never `agent.proactive.quiet_hours`
      // (which is the effective, possibly-fallen-back window — see
      // `ProactiveSettings.quiet_hours_own` for why saving THAT unchanged
      // would silently pin the deployment-wide default into this agent).
      proactive_quiet_hours: agent.proactive?.quiet_hours_own ?? '',
      // `[prompt]` is no longer editable through the typed key/value rows
      // (the gateway refuses it), so the editor starts empty.
      kv: [],
    });

    const roles = agent.team?.roles;
    const roleForm = (key: AgentTeamRoleKey) => {
      const r = roles?.[key] ?? (key === 'utility' ? roles?.synthesizer : undefined);
      return { runtime: r?.runtime ?? '', model: r?.model ?? '', effort: r?.effort ?? '' };
    };
    const g = agent.guardrails;
    const effort = agent.settings?.model?.effort ?? agent.model?.effort ?? '';
    setV168({
      daily_cap_cents: agent.budget?.daily_cap_cents ?? DEFAULT_V168.daily_cap_cents,
      stream_reply: (agent.settings?.model?.stream_reply ?? agent.model?.stream_reply) !== false,
      effort_by_runtime: agent.settings?.model?.effort_by_runtime ?? agent.model?.effort_by_runtime ?? {},
      effort: ((EFFORT_LEVELS as readonly string[]).includes(effort) ? effort : '') as AgentEffort,
      minimal_context: agent.runtime?.minimal_context ?? DEFAULT_V168.minimal_context,
      fork_enabled: agent.fork?.enabled ?? DEFAULT_V168.fork_enabled,
      team_enabled: agent.team?.enabled ?? DEFAULT_V168.team_enabled,
      team_roles: {
        planner: roleForm('planner'),
        executor: roleForm('executor'),
        verifier: roleForm('verifier'),
        utility: roleForm('utility'),
      },
      guardrails_enabled: g?.enabled ?? DEFAULT_V168.guardrails_enabled,
      guardrails_block_secrets: g?.block_secrets ?? DEFAULT_V168.guardrails_block_secrets,
      guardrails_block_injection_echo: g?.block_injection_echo ?? DEFAULT_V168.guardrails_block_injection_echo,
      guardrails_redact_pii: g?.redact_pii ?? DEFAULT_V168.guardrails_redact_pii,
      guardrails_deny_phrases: g?.deny_phrases ?? [],
      decision_continuity: agent.memory?.decision_continuity ?? DEFAULT_V168.decision_continuity,
      decision_ttl_days: agent.memory?.decision_ttl_days ?? DEFAULT_V168.decision_ttl_days,
      night_engine_enabled: agent.night_engine?.enabled ?? DEFAULT_V168.night_engine_enabled,
      goal_intent_enabled: agent.goal_intent?.enabled ?? DEFAULT_V168.goal_intent_enabled,
      public_trigger: agent.channels?.public_trigger ?? DEFAULT_V168.public_trigger,
    });
  }, [agent]);

  // CON — lazily load CONTRACT.toml when the 工具與權限 tab (which hosts the
  // contract editor) is first opened.
  useEffect(() => {
    if (tab !== 'tools' || !agent || contractLoaded) return;
    api.contract.get(agent.name).then((res) => {
      setContract({
        must_not: res.must_not ?? [],
        must_always: res.must_always ?? [],
        max_tool_calls_per_turn: res.max_tool_calls_per_turn ?? 0,
      });
      contractHashRef.current = res.hash || undefined;
      setContractDraft(null);
      setContractLoaded(true);
    }).catch((e) => {
      console.warn('[api]', e);
      toast.error(intl.formatMessage({ id: 'toast.error.loadFailed' }, { message: errorText(e) }));
      setContractLoaded(true);
    });
  }, [tab, agent, contractLoaded, intl]);

  // DB — load the configured source list once the 工具與權限 tab opens, for the
  // "可使用的資料庫來源" checkbox list (admin-gated; failure hides the field).
  useEffect(() => {
    if (tab !== 'tools' || dbSourceOptionsLoaded) return;
    let cancelled = false;
    api.dbSources.list().then((res) => {
      if (cancelled) return;
      // Defensive: never let a malformed/unexpected payload turn into
      // `undefined` here — that would read as "loaded" (only `null` means
      // "hide the field") and crash the row builder below.
      setDbSourceOptions(Array.isArray(res?.sources) ? res.sources : []);
      setDbSourceOptionsLoaded(true);
    }).catch(() => {
      if (cancelled) return;
      setDbSourceOptions(null);
      setDbSourceOptionsLoaded(true);
    });
    return () => { cancelled = true; };
  }, [tab, dbSourceOptionsLoaded]);

  // ── Field updaters — each records its own dirty path ──────────────────
  const updateCap = useCallback(<K extends keyof typeof DEFAULT_CAPABILITIES>(key: K, value: (typeof DEFAULT_CAPABILITIES)[K]) => {
    if (!isAdminRef.current) return;
    markDirty(`caps.${String(key)}`);
    setCaps((prev) => ({ ...prev, [key]: value }));
  }, [markDirty]);

  const updateCapConfig = useCallback(<K extends keyof Required<ComputerUseConfig>>(key: K, value: Required<ComputerUseConfig>[K]) => {
    if (!isAdminRef.current) return;
    markDirty(`caps.computer_use_config.${String(key)}`);
    setCaps((prev) => ({ ...prev, computer_use_config: { ...prev.computer_use_config, [key]: value } }));
  }, [markDirty]);

  // A non-admin editing an admin-only path is a no-op (the control is
  // disabled too); the save path drops such paths as a second line.
  const lockedPath = useCallback(
    (path: string) => !isAdminRef.current && isAdminOnlyPath(path, adminOnlyFieldsRef.current),
    [],
  );

  const updateOsWatch = useCallback(<K extends keyof typeof DEFAULT_OS_WATCH>(key: K, value: (typeof DEFAULT_OS_WATCH)[K]) => {
    if (lockedPath(`osWatch.${String(key)}`)) return;
    markDirty(`osWatch.${String(key)}`);
    setOsWatch((prev) => ({ ...prev, [key]: value }));
  }, [markDirty, lockedPath]);

  const updateResearch = useCallback(<K extends keyof typeof DEFAULT_RESEARCH>(key: K, value: (typeof DEFAULT_RESEARCH)[K]) => {
    markDirty(`research.${String(key)}`);
    setResearch((prev) => ({ ...prev, [key]: value }));
  }, [markDirty]);

  const updateRuntime = useCallback(<K extends keyof typeof DEFAULT_RUNTIME>(key: K, value: (typeof DEFAULT_RUNTIME)[K]) => {
    if (lockedPath(`runtime.${String(key)}`)) return;
    if (key === 'max_turns' && !isAdminRef.current && (typeof value === 'number' ? value : runtimeDefaultTurns) > savedRuntimeTurnsRef.current) return;
    if (key === 'idle_timeout_secs' && !isAdminRef.current) {
      const seconds = typeof value === 'number' ? value : runtimeDefaultIdle;
      const previous = savedRuntimeIdleRef.current;
      if (seconds !== previous && (seconds === 0 || (previous !== 0 && seconds > previous))) return;
    }
    if (key === 'timeout_secs') {
      const exceedsCeiling = !isAdminRef.current && runtimeTimeoutNeedsAdmin(savedRuntimeTimeoutRef.current, value);
      setRuntimeTimeoutError(exceedsCeiling);
      if (exceedsCeiling) return;
    }
    markDirty(`runtime.${String(key)}`);
    setRuntime((prev) => ({ ...prev, [key]: value }));
  }, [markDirty, lockedPath, runtimeDefaultTurns, runtimeDefaultIdle]);

  const updateEvoAdv = useCallback(<K extends keyof typeof DEFAULT_EVOLUTION_ADVANCED>(key: K, value: (typeof DEFAULT_EVOLUTION_ADVANCED)[K]) => {
    markDirty(`evo.${String(key)}`);
    setEvoAdv((prev) => ({ ...prev, [key]: value }));
  }, [markDirty]);

  const updateEvoFactor = useCallback((key: keyof typeof DEFAULT_EVOLUTION_ADVANCED.external_factors, value: boolean) => {
    markDirty(`evo.external_factors.${key}`);
    setEvoAdv((prev) => ({ ...prev, external_factors: { ...prev.external_factors, [key]: value } }));
  }, [markDirty]);

  const updateOdoo = useCallback(<K extends keyof OdooFormState>(key: K, value: OdooFormState[K]) => {
    if (lockedPath(`odoo.${String(key)}`)) return;
    markDirty(`odoo.${String(key)}`);
    setOdoo((prev) => ({ ...prev, [key]: value }));
  }, [markDirty, lockedPath]);

  const updateAdv = useCallback(<K extends keyof typeof DEFAULT_ADVANCED>(key: K, value: (typeof DEFAULT_ADVANCED)[K]) => {
    const path = key === 'kv' ? 'kv' : `adv.${String(key)}`;
    if (lockedPath(path)) return;
    markDirty(path);
    setAdv((prev) => ({ ...prev, [key]: value }));
  }, [markDirty, lockedPath]);

  const updateField = useCallback(<K extends keyof AgentUpdateParams>(key: K, value: AgentUpdateParams[K]) => {
    const path = `form.${String(key)}`;
    if (lockedPath(path)) return;
    markDirty(path);
    setForm((prev) => ({ ...prev, [key]: value }));
  }, [markDirty, lockedPath]);

  // v1.68 W1 — new-control updaters.
  const updateV = useCallback(<K extends keyof typeof DEFAULT_V168>(key: K, value: (typeof DEFAULT_V168)[K]) => {
    if (lockedPath(`v.${String(key)}`)) return;
    markDirty(`v.${String(key)}`);
    setV168((prev) => ({ ...prev, [key]: value }));
  }, [markDirty, lockedPath]);

  const updateTeamRole = useCallback((role: AgentTeamRoleKey, field: 'runtime' | 'model' | 'effort', value: string) => {
    markDirty(`v.team_roles.${role}.${field}`);
    setV168((prev) => ({
      ...prev,
      team_roles: { ...prev.team_roles, [role]: { ...prev.team_roles[role], [field]: value } },
    }));
  }, [markDirty]);

  // CON — contract editor updater. Marks the contract gate (not the section gate)
  // so a contract-only edit debounces into a lone contract.update.
  const editContract = useCallback((updater: (prev: ContractConfig) => ContractConfig) => {
    if (!canEditContractRef.current) return;
    markContractEdit();
    setContract(updater);
  }, [markContractEdit]);

  const editContractList = useCallback((field: 'must_not' | 'must_always', raw: string) => {
    if (!canEditContractRef.current) return;
    setContractDraft((d) => ({
      must_not: d?.must_not ?? contract.must_not.join('\n'),
      must_always: d?.must_always ?? contract.must_always.join('\n'),
      [field]: raw,
    }));
    editContract((p) => ({ ...p, [field]: raw.split('\n').map((x) => x.trim()).filter((x) => x !== '') }));
  }, [contract, editContract]);

  // CON — what a contract save answered. Returns true when the edit took
  // effect (or there was nothing to change).
  const takeContractAnswer = useCallback(
    (res: (Partial<AgentFileSaveResponse> & { success?: boolean }) | null | undefined, sent: ContractConfig, fromFollowUp: boolean): boolean => {
      // An older gateway answers `{ success: true }` without a status.
      const status = res?.status ?? 'applied';
      if (status === 'applied' || status === 'unchanged') {
        if (res?.hash) contractHashRef.current = res.hash;
        setContractHeld(null);
      } else {
        setContractHeld(status === 'pending_approval' ? 'pending' : 'held');
      }
      const full = { file: 'contract', agent_id: agent?.name ?? '', ...(res ?? {}), status } as AgentFileSaveResponse;
      if (fromFollowUp ? status !== 'unchanged' : responseNeedsDialog(full)) {
        contractSentRef.current = sent;
        setContractReviewError(null);
        setContractReview({ kind: 'response', response: full });
      }
      return status === 'applied' || status === 'unchanged';
    },
    [agent],
  );

  // performSave — one autosave pass. Consumes the dirty map up front (so
  // edits landing mid-save start a fresh map for the trailing pass), sends
  // exactly the dirty fields, and merges the consumed paths back on failure
  // so the next cycle retries them.
  const performSave = useCallback(async () => {
    if (!agent) return;
    const consumed = dirtyRef.current;
    // A contract answer waiting in the review dialog is never re-sent by the
    // autosave; the dialog's own buttons carry the follow-up.
    const doContract = contractDirtyRef.current && !contractReviewOpenRef.current;
    if (consumed.size === 0 && !doContract) return;
    dirtyRef.current = new Set();
    if (doContract) contractDirtyRef.current = false;
    // Never send admin-only fields for a non-admin (the gateway would refuse
    // the whole save); the controls are disabled anyway.
    const dirty = isAdminRef.current
      ? consumed
      : new Set([...consumed].filter((p) => !isAdminOnlyPath(p, agent.admin_only_fields)
        && !(p === 'runtime.max_turns' && (runtime.max_turns ?? runtimeDefaultTurns) > savedRuntimeTurnsRef.current)
        && !(p === 'runtime.timeout_secs' && runtimeTimeoutNeedsAdmin(savedRuntimeTimeoutRef.current, runtime.timeout_secs))));
    const savedPref = agent.model?.preferred ?? '';
    const savedFb = agent.model?.fallback ?? '';
    const { payload, hasChanges, includesKv } = buildUpdatePayload(
      { form, caps, osWatch, research, runtime, evoAdv, odoo, adv, v: v168 },
      dirty,
      {
        savedCloudPreferred: savedPref.startsWith('local:') ? '' : savedPref,
        savedCloudFallback: savedFb.startsWith('local:') ? '' : savedFb,
        hasSavedLocal: agent.model?.local != null,
        firstCloudModel: availableModels.find((m) => m.type === 'cloud')?.id ?? '',
      },
    );
    if (!hasChanges && !doContract) return;
    if (savedResetTimerRef.current) {
      clearTimeout(savedResetTimerRef.current);
      savedResetTimerRef.current = null;
    }
    setSaveStatus('saving');
    setSaveError(null);
    let sectionsSaved = false;
    let contractApplied = true;
    try {
      if (hasChanges) {
        if (!canSelectAgent(agent.name)) throw new Error(intl.formatMessage({ id: 'common.error' }));
        // updateAgent re-fetches the roster internally. Autosave never
        // navigates away — the header SettingsSaveState is the only feedback.
        if (payload.reports_to && !canSelectAgent(payload.reports_to)) throw new Error(intl.formatMessage({ id: 'common.error' }));
        const res = await updateAgent(agent.name, payload as AgentUpdateParams);
        if (payload.capabilities?.action_rules !== undefined) {
          if (!res?.success) throw new Error(intl.formatMessage({ id: 'common.error' }));
          setThirdPartyRefreshKey((key) => key + 1);
        }
        sectionsSaved = true;
        if (res?.success && payload.odoo?.allowed_actions) {
          const sentActions = payload.odoo.allowed_actions;
          setOdoo((current) => JSON.stringify(current.allowed_actions) === JSON.stringify(odoo.allowed_actions)
            ? { ...current, allowed_actions: sentActions } : current);
        }
        if (payload.runtime || res?.runtime_provider_aligned) {
          // Preserve the successful write even if the follow-up read fails or
          // an older gateway returns no authorization ceiling.
          if (payload.runtime && 'idle_timeout_secs' in payload.runtime) savedRuntimeIdleRef.current = payload.runtime.idle_timeout_secs ?? runtimeDefaultIdle;
          if (payload.runtime && 'max_turns' in payload.runtime) {
            savedRuntimeTurnsRef.current = payload.runtime.max_turns ?? runtimeDefaultTurns;
          }
          const sentTimeout = payload.runtime?.timeout_secs;
          if (sentTimeout !== undefined) {
            savedRuntimeTimeoutRef.current = effectiveRuntimeTimeout(sentTimeout, 300, runtimeMaxTimeout);
            setSavedRuntimeTimeout(savedRuntimeTimeoutRef.current);
            setRuntimeEffectiveTimeout(effectiveRuntimeTimeout(sentTimeout, runtimeEffectiveTimeout, runtimeMaxTimeout));
          }
          try {
            const detail = await api.agents.inspect(agent.name);
            setRuntimeDefaultIdle(detail.default_idle_timeout_secs ?? 900);
            savedRuntimeIdleRef.current = detail.runtime?.idle_timeout_secs ?? detail.default_idle_timeout_secs ?? 900;
            setRuntimeTurnsLimit(detail.max_turns_limit ?? 200);
            setRuntimeDefaultTurns(detail.default_max_turns ?? 50);
            savedRuntimeTurnsRef.current = detail.runtime?.max_turns ?? detail.default_max_turns ?? 50;
            const max = detail.max_timeout_secs ?? 3600;
            const effective = detail.effective_timeout_secs
              ?? effectiveRuntimeTimeout(sentTimeout ?? detail.runtime?.timeout_secs, DEFAULT_RUN_TIMEOUT_SECS, max);
            savedRuntimeTimeoutRef.current = detail.timeout_authorization_ceiling_secs
              ?? effectiveRuntimeTimeout(sentTimeout ?? detail.runtime?.timeout_secs, 300, max);
            setSavedRuntimeTimeout(savedRuntimeTimeoutRef.current);
            setRuntimeEffectiveTimeout(effective);
            setRuntimeMaxTimeout(max);
          } catch (error) {
            console.warn('Saved agent settings but could not refresh runtime limits', error);
          }
        }
        if (includesKv) setKvServerError(null);
        // Save-time auto-align: the gateway rewrote [runtime] provider to
        // match the model family — tell the operator instead of leaving a
        // silently-different config than what the form showed.
        if (res?.runtime_provider_aligned) {
          setRuntime((prev) => ({
            ...prev,
            provider: res.runtime_provider_aligned as RuntimeProvider,
          }));
          toast.info(
            intl.formatMessage(
              { id: 'agents.edit.runtimeAligned' },
              { provider: res.runtime_provider_aligned },
            ),
          );
        } else if (res?.runtime_provider_align_skipped) {
          // Deprecated runtime: the gateway left the provider alone, so the
          // employee may still be on a runtime that cannot run the model.
          toast.info(
            intl.formatMessage({ id: 'agents.edit.runtimeAlignSkipped' }),
            { durationMs: 12000 },
          );
        }
      }
      // CON — a dirty contract writes through its own RPC, which checks the
      // change first and may hold it for a confirmation or a review.
      if (doContract) {
        if (!canSelectAgent(agent.name)) throw new Error(intl.formatMessage({ id: 'common.error' }));
        const sent = contract;
        const baseHash = contractHashRef.current;
        const res = baseHash
          ? await api.contract.update(agent.name, sent, { base_hash: baseHash })
          : await api.contract.update(agent.name, sent);
        contractApplied = takeContractAnswer(res, sent, false);
      }
      if (contractApplied) {
        setSaveStatus('saved');
        // Fade the 'saved' badge back to idle after ~2s.
        savedResetTimerRef.current = setTimeout(() => setSaveStatus('idle'), 2000);
      } else {
        // Held for review: nothing to celebrate in the header.
        setSaveStatus('idle');
      }
    } catch (e) {
      // Re-arm the gates so the next edit's cycle retries the failed write.
      if (!sectionsSaved) {
        // A rejected typed key/value write is not retried automatically —
        // it would fail every later save too. Its message stays under the
        // editor until the operator changes a row (which re-marks it).
        for (const p of dirty) if (!(includesKv && p === 'kv')) dirtyRef.current.add(p);
        if (includesKv) setKvServerError(e instanceof Error ? e.message : String(e));
      }
      if (doContract) contractDirtyRef.current = true;
      setSaveStatus('error');
      setSaveError(e);
      toast.error(intl.formatMessage({ id: 'toast.error.saveFailed' }, { message: errorText(e) }));
    }
  }, [
    agent, form, availableModels, updateAgent, intl, errorText,
    caps, osWatch, research, runtime, runtimeDefaultIdle, runtimeDefaultTurns, runtimeMaxTimeout, runtimeEffectiveTimeout,
    evoAdv, odoo, adv, v168, contract, takeContractAnswer,
  ]);

  // CON — the review dialog's follow-up: resend the checked contract with
  // the person's decision. The server does not run the check again.
  const followUpContract = useCallback(
    async (action: Extract<AgentFileSaveAction, 'confirm' | 'request_approval'>, reason: string, acknowledgeRisk: boolean) => {
      const sent = contractSentRef.current;
      const held = contractReview?.kind === 'response' ? contractReview.response : null;
      if (!agent || !sent || !held) return;
      setContractReviewBusy(true);
      setContractReviewError(null);
      try {
        if (!canSelectAgent(agent.name)) throw new Error(intl.formatMessage({ id: 'common.error' }));
        const analysisId = held.review?.analysis_id ?? undefined;
        const res = await api.contract.update(agent.name, sent, {
          action,
          ...(analysisId ? { analysis_id: analysisId } : {}),
          reason,
          ...(acknowledgeRisk ? { acknowledge_risk: true } : {}),
          ...(contractHashRef.current ? { base_hash: contractHashRef.current } : {}),
        });
        takeContractAnswer(res, sent, true);
      } catch (e) {
        setContractReviewError(errorText(e));
      } finally {
        setContractReviewBusy(false);
      }
    },
    [agent, contractReview, takeContractAnswer, errorText],
  );

  // CON — someone else saved first: load what is there now.
  const reloadContract = useCallback(async () => {
    if (!agent) return;
    try {
      const res = await api.contract.get(agent.name);
      setContract({
        must_not: res.must_not ?? [],
        must_always: res.must_always ?? [],
        max_tool_calls_per_turn: res.max_tool_calls_per_turn ?? 0,
      });
      contractHashRef.current = res.hash || undefined;
      setContractDraft(null);
      contractDirtyRef.current = false;
      setContractHeld(null);
      setContractReview(null);
    } catch (e) {
      setContractReviewError(errorText(e));
    }
  }, [agent, errorText]);

  const onContractApplied = useCallback((res: AgentFileSaveResponse) => {
    toast.success(intl.formatMessage({ id: 'agentFiles.review.applied' }));
    setContractHeld(null);
    if (!analysisUnavailable(res.review)) setContractReview(null);
  }, [intl]);

  // Keep the ref pointed at the latest closure so the debounce timer and the
  // unmount flush always call the current-state save.
  useEffect(() => {
    performSaveRef.current = performSave;
  }, [performSave]);

  // RM-026 — a finished save may have written a permission change: reload the
  // 權限變更紀錄 tab so it shows up without a manual refresh.
  useEffect(() => {
    if (saveStatus === 'saved') setPermHistoryKey((k) => k + 1);
  }, [saveStatus]);

  // Single-flight save loop. Never two saves at once; if edits land while a save
  // is in flight (trailing flag) or the change counter advanced mid-save, run
  // one more pass. Consumes the trailing flag before each attempt.
  const runSaveCycle = useCallback(async () => {
    if (saveInFlightRef.current) {
      trailingSaveRef.current = true;
      return;
    }
    saveInFlightRef.current = true;
    try {
      let started: number;
      do {
        started = changeCounterRef.current;
        trailingSaveRef.current = false;
        await performSaveRef.current();
      } while (trailingSaveRef.current || changeCounterRef.current !== started);
    } finally {
      saveInFlightRef.current = false;
    }
  }, []);

  // Debounce: every USER edit bumps changeCounter, which reschedules this ~1s
  // timer. The programmatic agent-load / lazy prefills never bump it.
  useEffect(() => {
    if (changeCounter === 0) return;
    const timer = setTimeout(() => { void runSaveCycle(); }, 1000);
    return () => clearTimeout(timer);
  }, [changeCounter, runSaveCycle]);

  // Flush on exit: fire any pending debounced-but-unsaved edits best-effort.
  // No await is possible in a cleanup — just invoke the current save closure.
  useEffect(() => {
    return () => {
      if (savedResetTimerRef.current) clearTimeout(savedResetTimerRef.current);
      if (dirtyRef.current.size > 0 || contractDirtyRef.current) {
        void performSaveRef.current();
      }
    };
  }, []);

  if (loading) {
    return (
      <div className="flex items-center justify-center py-20" role="status" aria-live="polite">
        <Spinner className="size-6 text-muted-foreground" />
      </div>
    );
  }

  if (loadError != null) {
    return (
      <ErrorState
        icon={Bot}
        error={loadError}
        onRetry={() => setReloadNonce((n) => n + 1)}
        action={
          <Button variant="outline" size="sm" onClick={() => navigate('/agents')}>
            {intl.formatMessage({ id: 'agentDetail.back' })}
          </Button>
        }
      />
    );
  }

  if (!agent) {
    return (
      <Empty
        icon={Bot}
        title={intl.formatMessage({ id: 'agentDetail.notFound' })}
        action={
          <Button variant="outline" size="sm" onClick={() => navigate('/agents')}>
            {intl.formatMessage({ id: 'agentDetail.back' })}
          </Button>
        }
      />
    );
  }

  // Plain-language option sets (label + raw technical value).
  const roleOptions: SelectOption[] = AGENT_ROLES.map((r) => ({ value: r, label: intl.formatMessage({ id: `agents.role.${r}` }), raw: r }));
  const apiModeOptions: SelectOption[] = [
    { value: 'cli', label: intl.formatMessage({ id: 'agents.apiMode.cli' }), raw: 'cli' },
    { value: 'direct', label: intl.formatMessage({ id: 'agents.apiMode.direct' }), raw: 'direct' },
    { value: 'auto', label: intl.formatMessage({ id: 'agents.apiMode.auto' }), raw: 'auto' },
  ];
  // Per-employee reply language: '' inherits the global setting; `auto` follows
  // the user's input language even when a global language is pinned.
  const replyLanguageOptions: SelectOption[] = ['', 'auto', 'zh-TW', 'zh-CN', 'en', 'ja-JP'].map((code) => ({
    value: code,
    label: intl.formatMessage({
      id: code === '' ? 'agents.edit.replyLanguage.inherit'
        : code === 'auto' ? 'settings.general.defaultLanguage.followInput'
        : `settings.general.defaultLanguage.${code}`,
    }),
    raw: code,
  }));
  const memoryLanguageOptions: SelectOption[] = ['auto', 'zh-TW', 'zh-CN', 'en', 'ja-JP'].map((code) => ({
    value: code,
    label: intl.formatMessage({ id: code === 'auto' ? 'settings.general.memoryLanguage.auto' : `settings.general.defaultLanguage.${code}` }),
    raw: code,
  }));
  const providerOptions: SelectOption[] = RUNTIME_PROVIDERS.filter(p => policy.allows('runtimes', p)).map((p) => ({ value: p, label: intl.formatMessage({ id: `agents.runtime.provider.${p}` }), raw: p }));
  const fallbackChain = [runtime.fallback, ...runtime.fallbacks].filter(Boolean);
  const usesCoarseTools = [runtime.provider, ...fallbackChain].some(p => COARSE_TOOL_RUNTIMES.has(p));
  const updateFallbackChain = (chain: string[]) => {
    if (!isAdmin) return;
    markDirty('runtime.fallback');
    markDirty('runtime.fallbacks');
    setRuntime(prev => ({ ...prev, fallback: chain[0] ?? '', fallbacks: chain.slice(1) }));
  };
  const brainError = saveError && ['runtime.native_resume', 'runtime.fallback', 'runtime.fallbacks', 'v.effort', 'v.effort_by_runtime'].some(path => dirtyRef.current.has(path))
    ? settingsRefusal(saveError, intl.formatMessage({ id: 'brain.saveError' })) : undefined;
  // Show an old saved runtime for migration without offering it as a new choice.
  const withSavedRemoved = (opts: SelectOption[], saved: string | undefined): SelectOption[] =>
    saved && isRemovedRuntime(saved) && !opts.some((o) => o.value === saved)
      ? [...opts, { value: saved, label: `${intl.formatMessage({ id: `agents.runtime.provider.${saved}` })} (${intl.formatMessage({ id: 'common.removed' })})`, raw: saved }]
      : opts;
  const providerPickerOptions = withSavedRemoved(providerOptions, runtime.provider);
  // RM-205: background work (key facts, summaries, titles). Only engines with a
  // utility lane can take it; '' = 不使用其他服務.
  const utilityProviderOptions: SelectOption[] = [
    { value: '', label: intl.formatMessage({ id: 'agents.runtime.utility.none' }), raw: '' },
    ...providerOptions.filter((o) => UTILITY_CAPABLE_RUNTIMES.has(o.value)),
  ];
  const utilityRoute = agent?.utility_route;
  const utilityRouteText = utilityRoute
    ? (utilityRoute.source === 'unavailable' || !utilityRoute.provider
      ? intl.formatMessage({ id: 'agents.runtime.utility.skipped' })
      : intl.formatMessage({ id: 'agents.runtime.utility.using' }, {
        service: intl.formatMessage({ id: `agents.runtime.provider.${utilityRoute.provider}` }),
      }))
    : null;
  const showUtilitySelect = !UTILITY_CAPABLE_RUNTIMES.has(runtime.provider) || runtime.utility_provider !== '';
  // v1.68 W1 — 推理力度 ('' = not set, the runtime's own default).
  const effortOptions: SelectOption[] = [
    { value: '', label: intl.formatMessage({ id: 'agents.v168.effort.unset' }), raw: '' },
    ...EFFORT_LEVELS.map((e) => ({ value: e, label: intl.formatMessage({ id: `agents.v168.effort.${e}` }), raw: e })),
  ];
  // Team role runtime picker: '' = follow the employee's own runtime.
  const teamRuntimeOptions: SelectOption[] = [
    { value: '', label: intl.formatMessage({ id: 'agents.v168.team.followEmployee' }), raw: '' },
    ...providerOptions,
  ];
  const teamShareVendor = teamRolesShareVendor(v168.team_roles);
  // 'native' mode was removed: it is never offered as a new choice, but a saved
  // value stays visible and labelled (so the operator sees why computer use
  // does not start) and is kept until they pick another mode.
  const computerUseModeOptions: SelectOption[] = [
    { value: 'container', label: intl.formatMessage({ id: 'agents.cap.mode.container' }), raw: 'container' },
    { value: 'auto', label: intl.formatMessage({ id: 'agents.cap.mode.auto' }), raw: 'auto' },
    ...(caps.computer_use_mode === 'native'
      ? [{ value: 'native', label: intl.formatMessage({ id: 'agents.cap.mode.native' }), raw: 'native' }]
      : []),
  ];
  // Notify-target channels — the four 1:1-DM-capable channels the gateway's
  // push senders support (goal-loop buttons + skill digest).
  const notifyChannelOptions: SelectOption[] = [
    { value: '', label: intl.formatMessage({ id: 'agents.adv.notifyChannel.none' }), raw: '' },
    { value: 'telegram', label: 'Telegram', raw: 'telegram' },
    { value: 'discord', label: 'Discord', raw: 'discord' },
    { value: 'slack', label: 'Slack', raw: 'slack' },
    { value: 'line', label: 'LINE', raw: 'line' },
  ];
  const statusOptions: SelectOption[] = ['active', 'paused', 'terminated'].map((s) => ({ value: s, label: intl.formatMessage({ id: `status.${s}` }), raw: s }));

  // 上級 dropdown — existing agents (excluding self); keep the current value even
  // Labels may retain the current value; options require fresh grants.
  const reportsToOptions: SelectOption[] = [
    { value: '', label: intl.formatMessage({ id: 'agents.edit.reportsTo.none' }), raw: '' },
    ...sortAgentsByName(agents.filter((a) => a.name !== agent.name), intl.locale).map((a) => ({ value: a.name, label: a.display_name || a.name, raw: a.name })),
  ];

  // WP7 — in-use departments ∪ pre-created registry departments, for the
  // free-input datalist.
  const departmentOptions: string[] = Array.from(
    new Set([...departmentsOf(agents), ...registryDepartments]),
  ).sort();

  // Render-time twin of `lockedPath` (disables the control for a non-admin).
  const locked = (path: string) => !isAdmin && isAdminOnlyPath(path, agent?.admin_only_fields);

  // v1.68 W1 — one quiet line under every admin-only control for non-admins.
  const adminHint = !isAdmin ? (
    <p className="rounded-md bg-secondary px-3 py-2 text-xs text-muted-foreground">
      {intl.formatMessage({ id: 'agents.v168.adminOnly.hint' })}
    </p>
  ) : null;

  // Rail groups (spec §5.3): 能力 (skills/tools/integration) + 設定 (general/…).
  const navGroups: SettingsNavGroup[] = [
    {
      label: intl.formatMessage({ id: 'agents.edit.navGroup.capabilities' }),
      items: [
        { value: 'skills', label: intl.formatMessage({ id: 'agents.edit.nav.skills' }), icon: Sparkles },
        { value: 'tools', label: intl.formatMessage({ id: 'agents.edit.nav.tools' }), icon: Wrench },
        { value: 'integration', label: intl.formatMessage({ id: 'agents.edit.nav.integration' }), icon: Plug },
      ],
    },
    {
      label: intl.formatMessage({ id: 'agents.edit.navGroup.settings' }),
      items: [
        { value: 'general', label: intl.formatMessage({ id: 'agents.edit.nav.general' }), icon: User },
        { value: 'brain', label: intl.formatMessage({ id: 'agentForm.brain.nav' }), icon: Cpu },
        { value: 'budget', label: intl.formatMessage({ id: 'agents.edit.nav.budget' }), icon: Wallet },
        { value: 'automation', label: intl.formatMessage({ id: 'agents.edit.nav.automation' }), icon: Repeat },
        { value: 'advanced', label: intl.formatMessage({ id: 'agents.edit.nav.advanced' }), icon: Settings2 },
      ],
    },
  ];

  const t = (key: string) => intl.formatMessage({ id: key });

  return (
    <div className="-mx-4 -mt-4 -mb-20 flex min-h-0 flex-1 flex-col md:-mx-6 md:-mt-6 md:-mb-6">
      <BreadcrumbHeader
        segments={[
          { label: t('nav.agents'), onClick: () => navigate('/agents') },
          {
            label: agent.display_name || agent.name,
            onClick: () => navigate(`/agents/${encodeURIComponent(agent.name)}`),
          },
          { label: t('agents.edit') },
        ]}
        actions={
          <>
            <SettingsSaveState
              status={saveStatus}
              savingLabel={t('common.saving')}
              savedLabel={t('agents.edit.saved')}
              errorLabel={saveError != null ? errorText(saveError) : t('common.saveError')}
              className="mr-1"
            />
            <Button variant="ghost" size="sm" onClick={() => navigate('/agents')}>
              {t('common.back')}
            </Button>
          </>
        }
      />

      <SettingsShell value={tab} onValueChange={setTab} groups={navGroups}>
        {/* ── 技能 ─────────────────────────────────────────── */}
        <SettingsTab value="skills" title={t('agents.edit.nav.skills')} description={t('agents.edit.nav.skills.desc')}>
          <SettingsSection>
            <SettingsCard>
              <RowNumber label={t('agents.edit.maxActiveSkills')} value={form.max_active_skills ?? 5} min={1} max={20} onChange={(v) => updateField('max_active_skills', v)} />
              <RowSwitch label={t('agents.edit.canModifySkills')} description={t('agents.v168.perm.canModifySkills.help')} checked={form.can_modify_own_skills ?? false} disabled={locked('form.can_modify_own_skills')} onChange={(v) => updateField('can_modify_own_skills', v)} />
              <RowSwitch label={t('agents.adv.skillBudgetUnlimited')} description={form.skill_budget_unlimited ? t('agents.adv.skillBudgetUnlimitedWarning') : undefined} checked={form.skill_budget_unlimited ?? false} disabled={!isAdmin && !form.skill_budget_unlimited} onChange={(v) => updateField('skill_budget_unlimited', v)} />
              {!isAdmin && (
                <p className="rounded-md bg-secondary px-3 py-2 text-xs text-muted-foreground">
                  {t('agents.adv.skillBudgetUnlimited.ownerHint')}
                </p>
              )}
              <RowNumber label={t('agents.adv.skillTokenBudget')} value={form.skill_token_budget ?? 0} disabled={form.skill_budget_unlimited ?? false} min={0} onChange={(v) => updateField('skill_token_budget', v)} />
            </SettingsCard>
          </SettingsSection>

          <p className="px-1 text-xs text-muted-foreground">{t('agents.v168.skillScanAlways')}</p>

          {/* B8: which skills this employee loads — switches, use, removal. */}
          <SettingsSection title={t('skills.manage.panelTitle')}>
            <SettingsCard>
              <div className="p-4">
                <AgentSkillsPanel agentId={agent.name} agentName={agent.display_name || agent.name} />
              </div>
            </SettingsCard>
          </SettingsSection>

          <SettingsSection title={t('agents.evo.skillSynthesis')}>
            <SettingsCard>
              <RowSwitch label={t('agents.evo.enabled')} checked={evoAdv.skill_synthesis_enabled} onChange={(v) => updateEvoAdv('skill_synthesis_enabled', v)} />
              <RowNumber label={t('agents.evo.threshold')} description={t('agents.evo.synthesisThreshold.hint')} value={evoAdv.skill_synthesis_threshold} min={1} step={1} onChange={(v) => updateEvoAdv('skill_synthesis_threshold', Math.round(v))} />
              <RowNumber label={t('agents.evo.cooldownHours')} value={evoAdv.skill_synthesis_cooldown_hours} min={0} onChange={(v) => updateEvoAdv('skill_synthesis_cooldown_hours', v)} />
              <RowNumber label={t('agents.evo.trialTtl')} description={t('agents.evo.trialTtl.hint')} value={evoAdv.skill_trial_ttl} min={0} onChange={(v) => updateEvoAdv('skill_trial_ttl', v)} />
            </SettingsCard>
          </SettingsSection>

          <SettingsSection title={t('agents.evo.skillGraduation')}>
            <SettingsCard>
              <RowNumber label={t('agents.evo.minLift')} description="0.0-1.0" value={evoAdv.skill_graduation_min_lift} min={0} max={1} step={0.05} onChange={(v) => updateEvoAdv('skill_graduation_min_lift', v)} />
            </SettingsCard>
          </SettingsSection>

        </SettingsTab>

        {/* ── 工具與權限 ────────────────────────────────────── */}
        <SettingsTab value="tools" title={t('agents.edit.nav.tools')} description={t('agents.edit.nav.tools.desc')}>
          {adminHint}
          <SettingsSection title={t('agents.edit.section.permissions')}>
            <SettingsCard>
              <RowSwitch label={t('agents.edit.canSendCrossAgent')} description={t('agents.v168.perm.canSendCrossAgent.help')} checked={form.can_send_cross_agent ?? false} disabled={locked('form.can_send_cross_agent')} onChange={(v) => updateField('can_send_cross_agent', v)} />
              <RowSwitch label={t('agents.edit.canScheduleTasks')} description={t('agents.v168.perm.canScheduleTasks.help')} checked={form.can_schedule_tasks ?? false} disabled={locked('form.can_schedule_tasks')} onChange={(v) => updateField('can_schedule_tasks', v)} />
            </SettingsCard>
          </SettingsSection>

          {/* RM-026 — 工具權限 table + 權限變更紀錄. Sits outside the
              admin-only fieldset on purpose: a non-admin gets the read-only
              table (the component disables everything itself), and the
              history tab explains it is admin-only. */}
          <SettingsSection title={t('agents.perm.section.title')} description={t('agents.perm.section.desc')}>
            <Tabs value={permTab} onValueChange={(v) => setPermTab(v as 'matrix' | 'history')} variant="line">
              <TabsList>
                <TabsTab value="matrix">{t('agents.perm.tab.matrix')}</TabsTab>
                <TabsTab value="history">{t('agents.perm.tab.history')}</TabsTab>
              </TabsList>
              <TabsPanel value="matrix" className="pt-3">
                <ToolPermissionMatrix
                  agentId={agent.name}
                  agentName={agent.display_name || agent.name}
                  allowedTools={caps.allowed_tools}
                  deniedTools={caps.denied_tools}
                  approvalRequiredTools={caps.approval_required_tools}
                  actionRules={caps.action_rules}
                  thirdPartyRefreshKey={thirdPartyRefreshKey}
                  isAdmin={isAdmin}
                  onApply={(next) => {
                    if (next.action_rules) updateCap('action_rules', next.action_rules);
                    if (next.allowed_tools) updateCap('allowed_tools', next.allowed_tools);
                    if (next.denied_tools) updateCap('denied_tools', next.denied_tools);
                    if (next.approval_required_tools) updateCap('approval_required_tools', next.approval_required_tools);
                  }}
                />
              </TabsPanel>
              <TabsPanel value="history" className="pt-3">
                <PermissionHistory agentId={agent.name} isAdmin={isAdmin} refreshKey={permHistoryKey} />
              </TabsPanel>
            </Tabs>
          </SettingsSection>

          {/* 自主等級 — how much the autonomous goal loop may drive this agent
              on its own (`agent.toml [capabilities] autonomy_level`, read by
              `goal_loop::AutonomyLevel`). A single-select radio group (not a
              dropdown) so every level's plain-language consequence is visible
              at once, mirroring the 委派模式 pattern in DelegationTab. */}
          {/* v1.68 W1 — the whole [capabilities] table is admin-only. A
              disabled fieldset disables every native control inside; the
              updaters also refuse for non-admins. */}
          <fieldset disabled={!isAdmin} className="contents">
          <SettingsSection title={t('agents.autonomy.title')} description={t('agents.autonomy.desc')}>
            <SettingsCard>
              {AUTONOMY_LEVELS.map((level) => (
                <label
                  key={level}
                  className="flex cursor-pointer items-start gap-3 px-4 py-3.5 transition-colors hover:bg-surface-hover"
                >
                  <input
                    type="radio"
                    name="autonomy-level"
                    className="mt-1 accent-primary"
                    checked={caps.autonomy_level === level}
                    onChange={() => updateCap('autonomy_level', level)}
                  />
                  <span className="min-w-0 flex-1">
                    <span className="block text-sm font-medium text-foreground">
                      {t(`agents.autonomy.${level}`)}
                    </span>
                    <span className="mt-0.5 block text-xs text-muted-foreground">
                      {t(`agents.autonomy.${level}.help`)}
                    </span>
                  </span>
                </label>
              ))}
            </SettingsCard>
          </SettingsSection>

          {/* Plain-language feature switches — the primary capability surface
              for non-engineering operators. Compiles to denied_tools; the raw
              lists stay editable in the collapsed advanced section below. */}
          <SettingsSection title={t('agents.cap.toggles.title')} description={t('agents.cap.toggles.desc')}>
            <CapabilityToggles
              deniedTools={caps.denied_tools}
              allowedTools={caps.allowed_tools}
              onDeniedChange={(v) => updateCap('denied_tools', v)}
              onClearAllowlist={() => updateCap('allowed_tools', [])}
              disabled={!isAdmin}
            />
          </SettingsSection>

          {/* DB — read-only SQL data sources this agent may use. Deny-by-
              default server-side; a source not ticked here is invisible to
              this agent even though it's configured. Hidden entirely (no
              error banner) for a non-admin operator, since `db_sources.list`
              is admin-only and a permission error here isn't this tab's
              business to report. */}
          {dbSourceOptions !== null && (() => {
            const dbSourceRows = buildDbSourceCapabilityRows(dbSourceOptions, caps.db_sources);
            return (
              <SettingsSection title={t('agents.cap.dbSources')} description={t('agents.cap.dbSources.hint')}>
                <SettingsCard>
                  {dbSourceRows.length === 0 ? (
                    <p className="px-4 py-4 text-center text-xs text-muted-foreground">
                      {t('agents.cap.dbSources.empty')}
                    </p>
                  ) : (
                    dbSourceRows.map((row) => (
                      <label
                        key={row.id}
                        className="flex cursor-pointer items-center gap-3 px-4 py-3 hover:bg-surface-hover"
                      >
                        <Checkbox
                          disabled={!isAdmin}
                          checked={row.checked}
                          onCheckedChange={() => updateCap('db_sources', toggleDbSourceCapability(caps.db_sources, row.id))}
                        />
                        <span className="min-w-0 flex-1">
                          <span className="block text-sm text-foreground">{row.label}</span>
                          <code className="mt-0.5 block font-mono text-xs text-muted-foreground">{row.id}</code>
                        </span>
                        {row.missing && (
                          <span className="shrink-0 rounded-full bg-muted px-1.5 py-0.5 text-[11px] text-muted-foreground">
                            {t('agents.cap.dbSources.gone')}
                          </span>
                        )}
                      </label>
                    ))
                  )}
                </SettingsCard>
              </SettingsSection>
            );
          })()}

          {/* KB — which shared document collections this employee uses
              (narrowing only; the grants live on the collection itself). */}
          {id && <KnowledgeBindingSection agentId={id} />}

          <SettingsSection title={t('agents.edit.capabilities')} description={t('agents.cap.desc')}>
            <button
              type="button"
              onClick={() => setShowAdvancedTools((v) => !v)}
              className="inline-flex items-center gap-1.5 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground"
            >
              <ChevronRight className={cn('size-3.5 transition-transform', showAdvancedTools && 'rotate-90')} />
              {showAdvancedTools ? t('agents.cap.toggles.hideAdvanced') : t('agents.cap.toggles.showAdvanced')}
            </button>
            {showAdvancedTools && (
              <>
                <FieldBlock label={t('agents.cap.wikiVisibleTo')} description={t('agents.cap.wikiVisibleTo.hint')}>
                  <ChipEditor values={caps.wiki_visible_to} onChange={(v) => updateCap('wiki_visible_to', v)} placeholder="coder" addLabel={t('common.add')} />
                </FieldBlock>
                <SettingsCard>
                  <RowSwitch disabled={!isAdmin} label={t('agents.cap.nativeSandbox')} description={t('agents.cap.nativeSandbox.help')} checked={caps.native_sandbox} onChange={(v) => updateCap('native_sandbox', v)} />
                </SettingsCard>
                <FieldBlock label={t('agents.cap.policy')} description={t('agents.cap.policy.help')}>
                  <ToolPolicyEditor value={caps.policy} onChange={(v) => updateCap('policy', v)} />
                </FieldBlock>
              </>
            )}
          </SettingsSection>

          <SettingsSection title={t('agents.recipients.title')} description={t('agents.recipients.description')}>
            <SettingsCard>
              <RowSelect
                disabled={!isAdmin}
                label={t('security.recipient.mode')}
                description={t('agents.recipients.modeHelp')}
                value={['off', 'shadow', 'ask'].includes(caps.recipient_guard) ? caps.recipient_guard : 'ask'}
                onChange={(value) => updateCap('recipient_guard', value as 'off' | 'shadow' | 'ask')}
                options={['off', 'shadow', 'ask'].map((value) => ({
                  value,
                  label: t(value === 'off' ? 'agents.recipients.inherit' : `security.egress.${value}`),
                }))}
              />
            </SettingsCard>
            <FieldBlock label={t('agents.recipients.list')} description={t('agents.recipients.listHelp')}>
              <ChipEditor values={caps.recipients} onChange={(value) => updateCap('recipients', value)} placeholder="mail:ops@example.com" addLabel={t('common.add')} />
            </FieldBlock>
          </SettingsSection>

          {/* v1.68 W1 — tools that need a checkpoint before they run
              ([capabilities] irreversible_tools / maybe_irreversible_tools /
              scoped_tools; bare tool names). The plain approval list moved
              into 進階設定 below the 工具權限 table (RM-026). */}
          <SettingsSection title={t('agents.v168.toolGates.title')} description={t('agents.v168.toolGates.desc')}>
            <ToolNameListField label={t('agents.v168.toolGates.irreversible')} description={t('agents.v168.toolGates.irreversible.help')} values={caps.irreversible_tools} onChange={(v) => updateCap('irreversible_tools', v)} disabled={!isAdmin} />
            <ToolNameListField label={t('agents.v168.toolGates.maybe')} description={t('agents.v168.toolGates.maybe.help')} values={caps.maybe_irreversible_tools} onChange={(v) => updateCap('maybe_irreversible_tools', v)} disabled={!isAdmin} />
            <ToolNameListField label={t('agents.v168.toolGates.scoped')} description={t('agents.v168.toolGates.scoped.help')} values={caps.scoped_tools} onChange={(v) => updateCap('scoped_tools', v)} disabled={!isAdmin} />
            {usesCoarseTools && (
              <p className="rounded-md bg-warning/10 px-3 py-2 text-xs text-warning">{t('agents.v168.genericCli.note')}</p>
            )}
          </SettingsSection>
          </fieldset>

          {/* v1.68 W1 — [fork] enabled (live forking). */}
          <SettingsSection title={t('agents.v168.fork.title')}>
            <SettingsCard>
              <RowSwitch label={t('agents.v168.fork.enabled')} description={t('agents.v168.fork.enabled.help')} checked={v168.fork_enabled} onChange={(v) => updateV('fork_enabled', v)} />
            </SettingsCard>
          </SettingsSection>

          {/* v1.68 W1 — [guardrails] outbound reply scanning. */}
          <SettingsSection title={t('agents.v168.guardrails.title')} description={t('agents.v168.guardrails.desc')}>
            <SettingsCard>
              <RowSwitch label={t('agents.v168.guardrails.enabled')} checked={v168.guardrails_enabled} disabled={locked('v.guardrails_enabled')} onChange={(v) => updateV('guardrails_enabled', v)} />
              <RowSwitch label={t('agents.v168.guardrails.blockSecrets')} description={t('agents.v168.guardrails.blockSecrets.help')} checked={v168.guardrails_block_secrets} disabled={locked('v.guardrails_block_secrets')} onChange={(v) => updateV('guardrails_block_secrets', v)} />
              <RowSwitch label={t('agents.v168.guardrails.blockInjectionEcho')} description={t('agents.v168.guardrails.blockInjectionEcho.help')} checked={v168.guardrails_block_injection_echo} onChange={(v) => updateV('guardrails_block_injection_echo', v)} />
              <RowSwitch label={t('agents.v168.guardrails.redactPii')} description={t('agents.v168.guardrails.redactPii.help')} checked={v168.guardrails_redact_pii} onChange={(v) => updateV('guardrails_redact_pii', v)} />
            </SettingsCard>
            <FieldBlock label={t('agents.v168.guardrails.denyPhrases')} description={t('agents.v168.guardrails.denyPhrases.help')}>
              <ChipEditor values={v168.guardrails_deny_phrases} onChange={(v) => updateV('guardrails_deny_phrases', v)} placeholder={t('agents.v168.guardrails.denyPhrases.placeholder')} addLabel={t('common.add')} />
            </FieldBlock>
            {!v168.guardrails_enabled && (
              <p className="px-1 text-xs text-muted-foreground">{t('agents.v168.guardrails.offNote')}</p>
            )}
          </SettingsSection>

          <SettingsSection title={t('agents.contract.title')} description={t('agents.contract.desc')}>
            {!contractLoaded ? (
              <p className="py-8 text-center text-sm text-muted-foreground">{t('common.loading')}</p>
            ) : (
              <fieldset disabled={!canEditContract} className="contents">
                {!canEditContract && (
                  <p className="rounded-md bg-secondary px-3 py-2 text-xs text-muted-foreground">{t('agents.contract.readOnly')}</p>
                )}
                {contractHeld && (
                  <p role="status" className="rounded-md border border-warning/30 bg-warning/10 px-3 py-2 text-xs text-foreground">
                    {t(contractHeld === 'pending' ? 'agentFiles.review.heldPending' : 'agentFiles.review.held')}
                  </p>
                )}
                <FieldBlock label={t('agents.contract.mustNot')} description={t('agents.contract.mustNot.hint')}>
                  <Textarea
                    aria-label={t('agents.contract.mustNot')}
                    value={contractDraft?.must_not ?? contract.must_not.join('\n')}
                    onChange={(e) => editContractList('must_not', e.target.value)}
                    rows={4}
                    placeholder={t('agents.contract.mustNot.placeholder')}
                    className="resize-none font-mono"
                  />
                </FieldBlock>
                <FieldBlock label={t('agents.contract.mustAlways')} description={t('agents.contract.mustAlways.hint')}>
                  <Textarea
                    aria-label={t('agents.contract.mustAlways')}
                    value={contractDraft?.must_always ?? contract.must_always.join('\n')}
                    onChange={(e) => editContractList('must_always', e.target.value)}
                    rows={4}
                    placeholder={t('agents.contract.mustAlways.placeholder')}
                    className="resize-none font-mono"
                  />
                </FieldBlock>
                <SettingsCard>
                  <RowNumber label={t('agents.contract.maxToolCalls')} description={t('agents.contract.maxToolCalls.hint')} value={contract.max_tool_calls_per_turn} min={0} max={1000} onChange={(v) => editContract((p) => ({ ...p, max_tool_calls_per_turn: v }))} />
                </SettingsCard>
              </fieldset>
            )}
            <ChangeReviewDialog
              state={contractReview}
              isAdmin={isAdmin}
              busy={contractReviewBusy}
              error={contractReviewError}
              onConfirm={(reason, ack) => void followUpContract('confirm', reason, ack)}
              onRequestApproval={(reason) => void followUpContract('request_approval', reason, false)}
              onClose={() => { setContractReview(null); setContractReviewError(null); }}
              onReload={() => void reloadContract()}
              onApplied={onContractApplied}
            />
          </SettingsSection>

          <DangerZone title={t('agents.perm.danger.title')} description={t('agents.perm.danger.desc')}>
            <SettingsCard>
              <RowSwitch label={t('agents.edit.canCreateAgents')} description={t('agents.v168.perm.canCreateAgents.help')} checked={form.can_create_agents ?? false} disabled={locked('form.can_create_agents')} onChange={guardDanger(t('agents.edit.canCreateAgents'), (v) => updateField('can_create_agents', v), 'agents.edit.dangerConfirm.canCreateAgents')} />
              <RowSwitch label={t('agents.edit.canModifySoul')} description={t('agents.edit.canModifySoul.help')} checked={form.can_modify_own_soul ?? false} disabled={!isAdmin} onChange={guardDanger(t('agents.edit.canModifySoul'), (v) => updateField('can_modify_own_soul', v), 'agents.edit.dangerConfirm.canModifySoul')} />
            </SettingsCard>
          </DangerZone>

          <fieldset disabled={!isAdmin} className="contents">
          <DangerZone title={t('agents.cap.danger.title')} description={t('agents.cap.danger.desc')}>
            <SettingsCard>
              <RowSwitch disabled={!isAdmin} label={t('agents.cap.computerUse')} description={t('agents.cap.computerUse.help')} checked={caps.computer_use} onChange={guardDanger(t('agents.cap.computerUse'), (v) => updateCap('computer_use', v), 'agents.edit.dangerConfirm.computerUse')} />
              <RowSelect disabled={!isAdmin} label={t('agents.cap.computerUseMode')} description={t('agents.cap.computerUseMode.help')} value={caps.computer_use_mode} onChange={(v) => updateCap('computer_use_mode', v as ComputerUseMode)} options={computerUseModeOptions} />
              <RowSwitch disabled={!isAdmin} label={t('agents.cap.browserViaBash')} description={t('agents.cap.browserViaBash.help')} checked={caps.browser_via_bash} onChange={guardDanger(t('agents.cap.browserViaBash'), (v) => updateCap('browser_via_bash', v), 'agents.edit.dangerConfirm.browserViaBash')} />
              <RowSwitch disabled={!isAdmin} label={t('agents.cap.recording')} description={t('agents.cap.recording.help')} checked={caps.recording} onChange={guardDanger(t('agents.cap.recording'), (v) => updateCap('recording', v), 'agents.edit.dangerConfirm.recording')} />
              <RowSwitch disabled={!isAdmin} label={t('agents.cap.gitCredentials')} description={t('agents.cap.gitCredentials.help')} checked={caps.git_credentials} onChange={guardDanger(t('agents.cap.gitCredentials'), (v) => updateCap('git_credentials', v), 'agents.edit.dangerConfirm.gitCredentials')} />
              <RowSwitch disabled={!isAdmin} label={t('agents.cap.systemOperator')} description={t('agents.cap.systemOperator.help')} checked={caps.system_operator} onChange={guardDanger(t('agents.cap.systemOperator'), (v) => updateCap('system_operator', v), 'agents.edit.dangerConfirm.systemOperator')} />
              <RowSwitch disabled={!isAdmin} label={t('agents.cap.codrive')} description={t('agents.cap.codrive.help')} checked={caps.codrive} onChange={guardDanger(t('agents.cap.codrive'), (v) => updateCap('codrive', v), 'agents.edit.dangerConfirm.codrive')} />
            </SettingsCard>
            {caps.computer_use_mode === 'native' && (
              <p className="rounded-md bg-destructive/10 px-3 py-2 text-xs text-destructive">{t('agents.cap.nativeRemoved')}</p>
            )}
            {caps.system_operator && (
              <p className="rounded-md bg-destructive/10 px-3 py-2 text-xs text-destructive">{t('agents.cap.systemOperatorWarning')}</p>
            )}
            {caps.codrive && (
              <p className="rounded-md bg-destructive/10 px-3 py-2 text-xs text-destructive">{t('agents.cap.codriveWarning')}</p>
            )}
            <FieldBlock label={t('agents.cap.allowedApps')}>
              <ChipEditor values={caps.computer_use_config.allowed_apps ?? []} onChange={(v) => updateCapConfig('allowed_apps', v)} placeholder="Safari" addLabel={t('common.add')} />
            </FieldBlock>
            <FieldBlock label={t('agents.cap.blockedActions')}>
              <ChipEditor values={caps.computer_use_config.blocked_actions ?? []} onChange={(v) => updateCapConfig('blocked_actions', v)} placeholder="key:cmd+q" addLabel={t('common.add')} />
            </FieldBlock>
            <SettingsCard>
              <RowNumber label={t('agents.cap.maxSessionMinutes')} description="1-1440" value={caps.computer_use_config.max_session_minutes} min={1} max={1440} onChange={(v) => updateCapConfig('max_session_minutes', v)} />
              <RowNumber label={t('agents.cap.maxActions')} description="1-10000" value={caps.computer_use_config.max_actions} min={1} max={10000} onChange={(v) => updateCapConfig('max_actions', v)} />
              <RowNumber label={t('agents.cap.displayWidth')} description="320-7680" value={caps.computer_use_config.display_width} min={320} max={7680} onChange={(v) => updateCapConfig('display_width', v)} />
              <RowNumber label={t('agents.cap.displayHeight')} description="240-4320" value={caps.computer_use_config.display_height} min={240} max={4320} onChange={(v) => updateCapConfig('display_height', v)} />
              <RowNumber
                label={t('agents.cap.keepAliveMinutes')}
                description={t('agents.cap.keepAliveMinutes.help')}
                value={caps.computer_use_config.keep_alive_minutes}
                min={0}
                max={240}
                onChange={(v) => updateCapConfig('keep_alive_minutes', clampInt(v, 0, 240))}
              />
              <RowNumber
                label={t('agents.cap.takeoverIdleMinutes')}
                description={t('agents.cap.takeoverIdleMinutes.help')}
                value={caps.computer_use_config.takeover_idle_minutes}
                min={1}
                max={60}
                onChange={(v) => updateCapConfig('takeover_idle_minutes', clampInt(v, 1, 60))}
              />
              <RowSwitch disabled={!isAdmin} label={t('agents.cap.autoConfirmTrusted')} description={t('agents.cap.autoConfirmTrusted.help')} checked={caps.computer_use_config.auto_confirm_trusted ?? false} onChange={(v) => updateCapConfig('auto_confirm_trusted', v)} />
              <RowSwitch disabled={!isAdmin} label={t('browserLogin.persist')} description={t('browserLogin.persist.help')} checked={caps.computer_use_config.persist_login ?? false} onChange={(v) => updateCapConfig('persist_login', v)} />
            </SettingsCard>
          </DangerZone>
          </fieldset>

          {/* OW — v1.39 OS-native filesystem watch ([os_watch]) */}
          <SettingsSection title={t('agents.osWatch')} description={t('agents.osWatch.desc')}>
            <SettingsCard>
              <RowSwitch label={t('agents.cap.osNative')} description={t('agents.cap.osNative.help')} checked={caps.os_native} disabled={!isAdmin} onChange={(v) => updateCap('os_native', v)} />
            </SettingsCard>
            {caps.os_native && (
              <fieldset disabled={locked('osWatch.paths')} className="contents">
                <FieldBlock label={t('agents.osWatch.paths')} description={t('agents.osWatch.paths.help')}>
                  <ChipEditor values={osWatch.paths} onChange={(v) => updateOsWatch('paths', v)} placeholder="~/Downloads" addLabel={t('common.add')} />
                </FieldBlock>
                <FieldBlock label={t('agents.osWatch.ignore')} description={t('agents.osWatch.ignore.help')}>
                  <ChipEditor values={osWatch.ignore} onChange={(v) => updateOsWatch('ignore', v)} placeholder="*.part" addLabel={t('common.add')} />
                </FieldBlock>
                <SettingsCard>
                  <RowNumber label={t('agents.osWatch.debounceMs')} description={t('agents.osWatch.debounceMs.help')} value={osWatch.debounce_ms} min={1} max={3600000} onChange={(v) => updateOsWatch('debounce_ms', v)} />
                  <RowNumber label={t('agents.osWatch.maxEventsPerMin')} description={t('agents.osWatch.maxEventsPerMin.help')} value={osWatch.max_events_per_min} min={1} max={1000000} onChange={(v) => updateOsWatch('max_events_per_min', v)} />
                </SettingsCard>
                <p className="rounded-md bg-secondary px-3 py-2 text-xs text-muted-foreground">{t('agents.osWatch.hotReloadHint')}</p>
              </fieldset>
            )}
          </SettingsSection>

          {/* RM-026 — 進階設定: the four raw permission blocks (允許清單、封鎖清單、
              動作規則、審批清單), collapsed. Same `caps` as the 工具權限 table, so
              an edit here shows in the table at once and vice versa. */}
          <SettingsSection title={t('agents.perm.advanced.title')} description={t('agents.perm.advanced.desc')}>
            <button
              type="button"
              aria-expanded={showPermAdvanced}
              onClick={() => setShowPermAdvanced((v) => !v)}
              className="inline-flex items-center gap-1.5 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground"
            >
              <ChevronRight className={cn('size-3.5 transition-transform', showPermAdvanced && 'rotate-90')} />
              {showPermAdvanced ? t('agents.perm.advanced.hide') : t('agents.perm.advanced.show')}
            </button>
            {showPermAdvanced && (
              <fieldset disabled={!isAdmin} className="contents">
                <FieldBlock label={t('agents.cap.allowedTools')} description={t('agents.cap.allowedTools.hint')}>
                  <div className="space-y-2">
                    <ChipEditor values={caps.allowed_tools} onChange={(v) => updateCap('allowed_tools', v)} placeholder="Read" addLabel={t('common.add')} />
                    <ToolCatalogPicker triggerLabel={t('agents.cap.toolPicker.add')} selected={caps.allowed_tools} onChange={(v) => updateCap('allowed_tools', v)} />
                  </div>
                </FieldBlock>
                <FieldBlock label={t('agents.cap.deniedTools')} description={t('agents.cap.deniedTools.hint')}>
                  <div className="space-y-2">
                    <ChipEditor values={caps.denied_tools} onChange={(v) => updateCap('denied_tools', v)} placeholder="Bash" addLabel={t('common.add')} />
                    <ToolCatalogPicker triggerLabel={t('agents.cap.toolPicker.add')} selected={caps.denied_tools} onChange={(v) => updateCap('denied_tools', v)} />
                  </div>
                </FieldBlock>
                {/* 2026-10 — [capabilities] action_rules: allow / ask / block per
                    kind of action, plus per-tool overrides. */}
                <FieldBlock label={t('agents.actionRules.title')} description={t('agents.actionRules.desc')}>
                  <ActionRulesEditor rules={caps.action_rules} onChange={(v) => updateCap('action_rules', v)} disabled={!isAdmin} />
                </FieldBlock>
                <ToolNameListField label={t('agents.v168.toolGates.approval')} description={t('agents.v168.toolGates.approval.help')} values={caps.approval_required_tools} onChange={(v) => updateCap('approval_required_tools', v)} disabled={!isAdmin} />
              </fieldset>
            )}
          </SettingsSection>
        </SettingsTab>

        {/* ── 整合 ─────────────────────────────────────────── */}
        <SettingsTab value="integration" title={t('agents.edit.nav.integration')} description={t('agents.edit.nav.integration.desc')}>
          <SettingsSection title="Odoo" description={t('agents.odoo.desc')}>
            <fieldset disabled={locked('odoo.profile')} className="contents">
            {locked('odoo.profile') && adminHint}
            <SettingsCard>
              <RowText label={t('agents.odoo.profile')} description={t('agents.odoo.profile.hint')} value={odoo.profile} placeholder="default" onChange={(v) => updateOdoo('profile', v)} />
            </SettingsCard>
            {odooEffective && <OdooPermissionSummary actions={agent.odoo?.allowed_actions ?? []}
              effectiveBlockedModels={odooEffective.effective_blocked_models}
              unblockInherited={odooEffective.unblock_inherited} />}
            {isAdmin && <>
              <SettingsCard>
                <RowSelect label={t('agents.odoo.access.override')} description={t('agents.odoo.access.overrideHelp')}
                  value={odooEffective?.permission_override ?? 'inherit'} disabled={!odooEffective || odooAccessBusy}
                  options={(['inherit', 'engine', 'read_only'] as const).map((value) => ({ value, label: t(`agents.odoo.access.${value}`) }))}
                  onChange={(value) => {
                    if (!odooEffective || odooAccessBusy) return;
                    const next = value as import('@/lib/api').OdooPermissionOverride;
                    const rank = { inherit: 0, engine: 1, read_only: 2 };
                    if (next === odooEffective.permission_override) return;
                    setOdooAccessError(null);
                    if (rank[next] < rank[odooEffective.permission_override]) setOdooAccessPending({ permission_override: next });
                    else void saveOdooAccess({ permission_override: next }, false);
                  }} />
                <RowSwitch label={t('agents.odoo.access.requester')} description={t('agents.odoo.access.requesterHelp')}
                  checked={odooEffective?.act_as_requester ?? false} disabled={!odooEffective || odooAccessBusy}
                  onChange={(checked) => {
                    setOdooAccessError(null);
                    if (checked) setOdooAccessPending({ act_as_requester: true });
                    else void saveOdooAccess({ act_as_requester: false }, false);
                  }} />
              </SettingsCard>
              {odooAccessError && !odooAccessPending && <p role="alert" className="text-sm text-destructive">{odooAccessError}</p>}
              <RiskConfirmDialog open={odooAccessPending !== null} onClose={() => { if (!odooAccessBusy) { setOdooAccessPending(null); setOdooAccessError(null); } }}
                title={t(odooAccessPending?.act_as_requester ? 'agents.odoo.access.requester' : 'agents.odoo.access.override')}
                body={t(odooAccessPending?.act_as_requester ? 'agents.odoo.access.requesterHelp' : 'agents.odoo.access.loosenHelp')}
                acknowledgeLabel={t(odooAccessPending?.act_as_requester ? 'agents.odoo.access.requesterAck' : 'agents.odoo.access.loosenAck')}
                auditNote={t(odooAccessPending?.act_as_requester ? 'agents.odoo.access.requesterAudit' : 'agents.odoo.access.loosenAudit')}
                confirmLabel={t('common.save')} busy={odooAccessBusy} error={odooAccessError}
                onConfirm={() => { if (odooAccessPending) void saveOdooAccess(odooAccessPending, true); }} />
              {odooEffective && (
                <OdooAgentHighRiskSection
                  agentId={agent.name}
                  config={odooEffective}
                  disabled={odooAccessBusy}
                  onUpdated={(updater) => setOdooEffective((current) => (current ? updater(current) : current))}
                  onPermissionRevoked={clearOdooAccessCache}
                />
              )}
            </>}
            <OdooPermissionsEditor key={agent.name} value={odoo}
              defaultAccount={!odoo.url && !odoo.db && !odoo.username && !odoo.company_ids
                && !odoo.api_key && !odoo.password && !agent.odoo_api_key_set && !agent.odoo_password_set
                && (!odoo.profile || odoo.profile === 'default')}
              disabled={['allowed_models', 'allowed_actions', 'unblock_models'].some((key) => lockedPath(`odoo.${key}`))}
              onChange={(next) => {
                const changed = ['allowed_models', 'allowed_actions', 'unblock_models'].some((key) =>
                  JSON.stringify(next[key as keyof typeof next]) !== JSON.stringify(odoo[key as keyof typeof next]));
                if (!changed) return;
                // Permission saves normalize legacy read/search pairs together.
                if (JSON.stringify(normalizeActions(next.allowed_actions)) !== JSON.stringify(next.allowed_actions)) {
                  updateOdoo('allowed_actions', next.allowed_actions);
                }
                for (const key of ['allowed_models', 'allowed_actions', 'unblock_models'] as const) {
                  if (JSON.stringify(next[key]) !== JSON.stringify(odoo[key])) updateOdoo(key, next[key]);
                }
              }} />
            <SettingsCard>
              <RowText label={t('agents.odoo.companyIds')} description={t('agents.odoo.companyIds.hint')} value={odoo.company_ids} placeholder="1, 2" onChange={(v) => updateOdoo('company_ids', v)} />
              <RowText label="URL" value={odoo.url} placeholder="https://erp.example.com" onChange={(v) => updateOdoo('url', v)} />
              <RowText label="DB" value={odoo.db} onChange={(v) => updateOdoo('db', v)} />
              <RowText label={t('agents.odoo.username')} value={odoo.username} onChange={(v) => updateOdoo('username', v)} />
              <RowText label={t('agents.odoo.apiKey')} description={t('agents.odoo.secret.hint')} type="password" autoComplete="off" value={odoo.api_key} onChange={(v) => updateOdoo('api_key', v)} />
              <RowSwitch label={t('odoo.agent.clearSecret')} checked={odoo.clear_api_key} onChange={(v) => updateOdoo('clear_api_key', v)} />
              <RowText label={t('agents.odoo.password')} description={t('agents.odoo.secret.hint')} type="password" autoComplete="off" value={odoo.password} onChange={(v) => updateOdoo('password', v)} />
              <RowSwitch label={t('odoo.agent.clearSecret')} checked={odoo.clear_password} onChange={(v) => updateOdoo('clear_password', v)} />
            </SettingsCard>
            </fieldset>
          </SettingsSection>

          {/* v1.76 — [channels] public_trigger (admin-only: it widens who can
              reach this employee from LINE / Telegram / the web widget). */}
          <SettingsSection title={t('agents.publicTrigger.title')} description={t('agents.publicTrigger.desc')}>
            <SettingsCard>
              <fieldset disabled={!isAdmin} className="contents">
                <RowSwitch
                  label={t('agents.publicTrigger.enabled')}
                  description={t('agents.publicTrigger.enabled.help')}
                  checked={v168.public_trigger}
                  onChange={(v) => updateV('public_trigger', v)}
                />
              </fieldset>
            </SettingsCard>
          </SettingsSection>

          {id && <AgentOwnChannelsSection agentId={id} />}

          <SettingsSection title={t('agents.edit.group.integration')} description={t('agents.edit.channels.unified.desc')}>
            {agentChannels.length === 0 ? (
              <p className="rounded-md bg-secondary px-3 py-2 text-sm text-muted-foreground">
                {t('agents.edit.channels.empty')}
              </p>
            ) : (
              <SettingsCard>
                {agentChannels.map((ch) => (
                  <div key={ch.name} className="flex items-center justify-between gap-3 px-1 py-2.5">
                    <div className="flex min-w-0 items-center gap-2.5">
                      <span
                        className={cn(
                          'inline-block size-2 shrink-0 rounded-full',
                          ch.connected ? 'bg-success' : 'bg-destructive',
                        )}
                      />
                      <span className="truncate text-sm font-medium capitalize">{ch.name.split(':')[0]}</span>
                      {ch.error && <span className="truncate text-xs text-destructive">{ch.error}</span>}
                    </div>
                    <div className="flex shrink-0 gap-1">
                      <Button variant="ghost" size="sm" onClick={() => void testAgentChannel(ch.name)}>
                        <TestTube className="size-3.5" />
                        <span className="hidden sm:inline">{t('channels.test')}</span>
                      </Button>
                      <Button variant="ghost" size="sm" onClick={() => setEditChannelTarget(ch.name)}>
                        <Pencil className="size-3.5" />
                        <span className="hidden sm:inline">{t('common.edit')}</span>
                      </Button>
                      <Button variant="ghost" size="sm" onClick={() => setRemoveChannelTarget(ch.name)}>
                        <Trash2 className="size-3.5" />
                        <span className="hidden sm:inline">{t('channels.remove')}</span>
                      </Button>
                    </div>
                  </div>
                ))}
              </SettingsCard>
            )}
            <div className="flex flex-wrap items-center gap-2">
              <Button variant="outline" size="sm" onClick={() => setShowAddChannel(true)}>
                <Plus className="size-3.5" />
                {t('agents.edit.channels.add')}
              </Button>
              <Button variant="ghost" size="sm" onClick={() => navigate('/channels')}>
                {t('agents.edit.channels.manageAll')}
                <ArrowRight className="size-3.5" />
              </Button>
            </div>
            <p className="text-xs text-muted-foreground">{t('agents.edit.channels.globalHint')}</p>
          </SettingsSection>

          <AddChannelDialog
            open={showAddChannel}
            onClose={() => setShowAddChannel(false)}
            onCreated={() => void fetchAgentChannels()}
            lockedAgent={id}
          />
          <AddChannelDialog
            open={editChannelTarget !== null}
            onClose={() => setEditChannelTarget(null)}
            onCreated={() => void fetchAgentChannels()}
            fixedType={editChannelTarget ?? undefined}
            lockedAgent={id}
          />
          <ConfirmDialog
            open={removeChannelTarget !== null}
            onClose={() => setRemoveChannelTarget(null)}
            onConfirm={() => { if (removeChannelTarget) void removeAgentChannel(removeChannelTarget); }}
            title={intl.formatMessage({ id: 'channels.remove.confirmTitle' })}
            message={removeChannelTarget ? intl.formatMessage({ id: 'channels.confirmRemove' }, { type: removeChannelTarget }) : ''}
            confirmLabel={intl.formatMessage({ id: 'channels.remove' })}
            busy={removingChannel}
          />
        </SettingsTab>

        {/* ── 一般 ─────────────────────────────────────────── */}
        <SettingsTab value="general" title={t('agents.edit.nav.general')} description={t('agents.edit.nav.general.desc')}>
          <SettingsSection title={t('agents.edit.section.identity')}>
            <SettingsCard>
              <RowText label={t('agents.edit.displayName')} description={t('agents.edit.displayName.help')} value={form.display_name ?? ''} onChange={(v) => updateField('display_name', v)} />
              <RowText label={t('agents.edit.icon')} description={t('agents.edit.icon.help')} tier="code" value={form.icon ?? ''} onChange={(v) => updateField('icon', v)} />
              <RowSelect label={t('agents.edit.role')} description={t('agents.edit.role.help')} value={form.role ?? 'specialist'} onChange={(v) => updateField('role', v)} options={roleOptions} />
              <RowText label={t('agents.edit.trigger')} description={t('agents.edit.trigger.help')} value={form.trigger ?? ''} onChange={(v) => updateField('trigger', v)} />
              <RowSelect label={t('agents.edit.reportsTo')} description={t('agents.edit.reportsTo.help')} value={form.reports_to ?? ''} onChange={(v) => updateField('reports_to', v)} options={reportsToOptions} disabled={!isAdmin} />
              {!isPersonal && (
                <SettingsRow label={t('agents.department.label')} description={t('agents.department.help')} tier="text">
                  <Input
                    list="agent-department-options"
                    value={form.department ?? ''}
                    placeholder={t('agents.department.placeholder')}
                    disabled={!isAdmin}
                    onChange={(e) => updateField('department', e.target.value)}
                  />
                  {isAdmin && departmentReview?.department === targetDepartment && targetDepartment !== (agent?.department ?? '') && (
                    <ReachSummary reach={departmentReview.review.reach} applied />
                  )}
                  <datalist id="agent-department-options">
                    {departmentOptions.map((d) => (
                      <option key={d} value={d} />
                    ))}
                  </datalist>
                </SettingsRow>
              )}
              <RowSelect disabled={!isAdmin} label={t('agents.edit.replyLanguage')} description={t('agents.edit.replyLanguage.help')} value={form.reply_language ?? ''} onChange={(v) => updateField('reply_language', v)} options={replyLanguageOptions} />
              <RowSelect disabled={!isAdmin} label={t('settings.general.memoryLanguage')} description={t('settings.general.memoryLanguage.help')} value={form.memory_language ?? 'auto'} onChange={(v) => updateField('memory_language', v)} options={memoryLanguageOptions} />
              <RowSelect label={t('agents.adv.statusField')} value={form.status ?? 'active'} onChange={(v) => updateField('status', v)} options={statusOptions} />
            </SettingsCard>
            {adminHint}
          </SettingsSection>
          <MainAccessSection agentRole={agent.role ?? ''} agentName={agent.display_name || agent.name} />
        </SettingsTab>

        {/* ── 腦袋與引擎 (WP-C §2-2: 模型 ∪ 執行環境) ────────────
            One tab for one question: which brain does this staff member think
            with, on whose account, driven by which engine. The blocks below run
            in the order an operator answers it — model → engine → local
            inference → accounts → helper model → how it is actually run. */}
        <SettingsTab value="brain" title={t('agentForm.brain.nav')} description={t('agentForm.brain.desc')}>
          <ModelSettingsSection preferred={form.preferred ?? ''} fallback={form.fallback ?? ''}
            apiMode={form.api_mode ?? 'cli'} apiModeOptions={apiModeOptions}
            onPreferredChange={v => { if (canEditModel) updateField('preferred', v); }} onFallbackChange={v => { if (canEditModel) updateField('fallback', v); }}
            onApiModeChange={v => updateField('api_mode', v as 'cli' | 'direct' | 'auto')}
            readOnly={!canEditModel}
            error={saveError && ['form.preferred', 'form.fallback'].some(path => dirtyRef.current.has(path)) ? settingsRefusal(saveError, errorText(saveError)) : undefined}
            modelPicker={{ disabled: !canEditModel, models: availableModels, loading: modelsLoading, error: modelsError, discoveredAt: modelsDiscoveredAt, refreshing: modelsRefreshing, onRefresh: modelsRefresh }}
            effort={{ value: v168.effort, overrides: v168.effort_by_runtime, primary: runtime.provider, chain: fallbackChain, catalog: brainCatalog,
              models: availableModels, preferred: form.preferred ?? '', onChange: v => updateV('effort', v), onOverridesChange: v => updateV('effort_by_runtime', v), error: brainError }} />

          <EngineSettingsSection primary={runtime.provider} providerOptions={providerPickerOptions} disabled={locked('runtime.provider')}
            onPrimaryChange={v => {
              updateRuntime('provider', v as RuntimeProvider);
              if (fallbackChain.includes(v)) updateFallbackChain(fallbackChain.filter(p => p !== v));
            }}
            nativeResume={{ primary: runtime.provider, enabled: runtime.native_resume, readOnly: !isAdmin,
              status: agent.native_resume, onChange: value => updateRuntime('native_resume', value) }}
            fallback={{ primary: runtime.provider, chain: fallbackChain, providers: providerOptions, catalog: brainCatalog,
              readOnly: !isAdmin, onChange: updateFallbackChain, error: brainError }}
            footer={usesCoarseTools && <p className="rounded-md bg-warning/10 px-3 py-2 text-xs text-warning">{t('agents.v168.genericCli.note')}</p>}>
              {utilityRouteText && (
                <p className="px-3 py-2 text-xs text-muted-foreground" data-testid="utility-route">{utilityRouteText}</p>
              )}
              {showUtilitySelect && (
                <RowSelect label={t('agents.runtime.utility.label')} description={t('agents.runtime.utility.hint')} value={runtime.utility_provider} disabled={locked('runtime.utility_provider')} onChange={(v) => updateRuntime('utility_provider', v)} options={utilityProviderOptions} />
              )}
              {agent?.engine_model_notice && (
                <p role="status" className="px-3 py-2 text-xs text-warning">{agent.engine_model_notice}</p>
              )}
              <RowNumber label={t('agents.runtime.timeout')} description={<><span>{t(isAdmin ? 'agents.runtime.timeout.hint' : 'agents.runtime.timeout.lowerOnly')}</span> {intl.formatMessage({ id: isAdmin ? 'agents.runtime.timeout.effective' : 'agents.runtime.timeout.ownerCeiling' }, { value: runtimeEffectiveTimeout, max: runtimeMaxTimeout, ceiling: Math.min(savedRuntimeTimeout, runtimeMaxTimeout) })}</>} value={runtime.timeout_secs} min={30} max={isAdmin ? runtimeMaxTimeout : Math.min(savedRuntimeTimeout, runtimeMaxTimeout)} step={1} onChange={(v) => updateRuntime('timeout_secs', v)} />
              <SettingsRow label={t('agents.runtime.idleTimeout')} description={t('agents.runtime.idleTimeout.hint')} tier="text">
                <Input type="number" min={0} max={runtimeMaxTimeout} step={1}
                  aria-label={t('agents.runtime.idleTimeout')}
                  value={runtime.idle_timeout_secs ?? ''}
                  placeholder={String(runtimeDefaultIdle)}
                  onChange={(e) => updateRuntime('idle_timeout_secs', e.target.value === '' ? null : Number(e.target.value))} />
              </SettingsRow>
              <SettingsRow label={t('agents.runtime.maxTurns')} description={t('agents.runtime.maxTurns.hint')} tier="text">
                <Input type="number" aria-label={t('agents.runtime.maxTurns')} min={1}
                  max={isAdmin ? runtimeTurnsLimit : Math.min(savedRuntimeTurnsRef.current, runtimeTurnsLimit)}
                  placeholder={String(runtimeDefaultTurns)} value={runtime.max_turns ?? ''}
                  onChange={(e) => updateRuntime('max_turns', e.target.value === '' ? null : Number(e.target.value))} />
              </SettingsRow>
              {runtimeTimeoutError && <p role="alert" className="px-3 py-2 text-xs text-destructive">{intl.formatMessage({ id: 'agents.runtime.timeout.overCeiling' }, { ceiling: Math.min(savedRuntimeTimeout, runtimeMaxTimeout) })}</p>}
              <RowSwitch label={t('agents.v168.minimalContext')} description={t('agents.v168.minimalContext.help')} checked={v168.minimal_context} onChange={(v) => updateV('minimal_context', v)} />
          </EngineSettingsSection>

          <AnswerStreamSettings value={v168.stream_reply} companyEnabled={agent.webchat_stream_reply}
            onChange={value => updateV('stream_reply', value)}
            error={saveError && dirtyRef.current.has('v.stream_reply') ? errorText(saveError) : undefined} />

          {/* v1.68 W1 — 一員工四角色 ([team] enabled + [team.roles.*]). */}
          <SettingsSection title={t('agents.v168.team.title')} description={t('agents.v168.team.desc')}>
            <SettingsCard>
              <RowSwitch label={t('agents.v168.team.enabled')} description={t('agents.v168.team.enabled.help')} checked={v168.team_enabled} onChange={(v) => updateV('team_enabled', v)} />
            </SettingsCard>
            {TEAM_ROLE_KEYS.map((role) => (
              <FieldBlock key={role} label={t(`agents.v168.team.role.${role}`)} description={t(`agents.v168.team.role.${role}.help`)}>
                <SettingsCard>
                  <RowSelect label={intl.formatMessage({ id: 'agents.v168.team.runtime' }, { role: t(`agents.v168.team.role.${role}`) })} value={v168.team_roles[role].runtime} onChange={(v) => updateTeamRole(role, 'runtime', v)} options={teamRuntimeOptions} />
                  <RowText label={intl.formatMessage({ id: 'agents.v168.team.model' }, { role: t(`agents.v168.team.role.${role}`) })} value={v168.team_roles[role].model} placeholder={t('agents.v168.team.model.placeholder')} onChange={(v) => updateTeamRole(role, 'model', v)} />
                  <RowSelect label={intl.formatMessage({ id: 'agents.v168.team.effort' }, { role: t(`agents.v168.team.role.${role}`) })} value={v168.team_roles[role].effort} onChange={(v) => updateTeamRole(role, 'effort', v)} options={effortOptions} />
                </SettingsCard>
              </FieldBlock>
            ))}
            <p className="px-1 text-xs text-muted-foreground">{t('agents.v168.team.rule')}</p>
            {teamShareVendor && (
              <p role="alert" className="rounded-md bg-warning/10 px-3 py-2 text-xs text-warning">{t('agents.v168.team.sameVendor')}</p>
            )}
          </SettingsSection>

          <SettingsSection title={t('agentForm.brain.section.local')} description={t('agentForm.brain.section.local.desc')}>
            <SettingsCard>
              <RowSwitch label={t('agents.edit.confidenceRouter')} description={t('agents.edit.confidenceRouter.help')} checked={form.use_router ?? false} onChange={(v) => updateField('use_router', v)} />
            </SettingsCard>
            {/* v1.68: the 推理後端 / Context 長度 / GPU Layers rows are gone —
                `[model.local] backend/context_length/gpu_layers` had no runtime
                reader and were deleted server-side. */}
          </SettingsSection>

          {/* 帳號池 — picks from the accounts the deployment actually has
              (same RPC as 帳號管理), instead of the old free-text field that
              made the operator retype an id from another page. */}
          <SettingsSection title={t('agentForm.brain.section.accounts')} description={t('agentForm.brain.section.accounts.desc')}>
            <FieldBlock label={t('agents.adv.accountPool')} description={t('agentForm.brain.accountPool.hint')}>
              <fieldset disabled={locked('adv.account_pool')} className="contents">
                <AccountPoolSelect values={adv.account_pool} onChange={(v) => updateAdv('account_pool', v)} />
              </fieldset>
            </FieldBlock>
            <CrossLink label={t('agentForm.brain.accountPool.manageLink')} onClick={() => navigate('/app/system/accounts')} />
          </SettingsSection>

          <SettingsSection title={t('agentForm.brain.section.utility')} description={t('agentForm.brain.section.utility.desc')}>
            <FieldBlock label={t('agents.adv.utility')} description={t('agents.adv.utility.hint')}>
              <ModelSelect disabled={!canEditModel} value={adv.utility} onChange={(v) => updateAdv('utility', v)} models={availableModels} loading={modelsLoading} error={modelsError} discoveredAt={modelsDiscoveredAt} refreshing={modelsRefreshing} onRefresh={modelsRefresh} ariaLabel={t('agents.adv.utility')} />
            </FieldBlock>
            {utilityModelMismatchesRuntime(runtime.provider, adv.utility) && (
              <p role="alert" className="rounded-md bg-warning/10 px-3 py-2 text-xs text-warning">{t('agents.adv.utility.mismatch')}</p>
            )}
          </SettingsSection>

          <SettingsSection title={t('settings.container')}>
            <SettingsCard>
              <RowSwitch label={t('agents.edit.sandbox')} description={t('agents.edit.sandbox.help')} checked={form.sandbox_enabled ?? false} disabled={!isAdmin} onChange={(v) => updateField('sandbox_enabled', v)} />
              <SettingsRow label={t('agents.edit.taskTimeout')} description={t('agents.edit.taskTimeout.help')} tier="select-wide">
                <DurationField seconds={Math.round((form.timeout_ms ?? 1800000) / 1000)} onChange={(s) => updateField('timeout_ms', s * 1000)} units={['sec', 'min', 'hour']} min={0} />
              </SettingsRow>
            </SettingsCard>
            {(form.sandbox_enabled ?? false) && !(form.network_access ?? false) && (
              <p role="alert" className="rounded-md bg-warning/10 px-3 py-2 text-xs text-warning">{t('agents.edit.sandbox.needsNetwork')}</p>
            )}
          </SettingsSection>

          <DangerZone title={t('agents.container.danger.title')} description={t('agents.container.danger.desc')}>
            <SettingsCard>
              <RowSwitch label={t('agents.edit.networkAccess')} description={t('agents.edit.networkAccess.help')} checked={form.network_access ?? false} disabled={!isAdmin} onChange={guardDanger(t('agents.edit.networkAccess'), (v) => updateField('network_access', v), 'agents.edit.dangerConfirm.networkAccess')} />
            </SettingsCard>
          </DangerZone>
        </SettingsTab>

        {/* ── 預算 ─────────────────────────────────────────── */}
        <SettingsTab value="budget" title={t('agents.edit.nav.budget')} description={t('agents.edit.nav.budget.desc')}>
          {/* R-EDIT-SOURCE (§2-2/§2-4): two different ceilings share the word
              "budget" — this one caps what this single staff member may spend,
              the account's own ceiling lives on 帳號管理. Neither page used to
              mention the other, so an operator who capped the wrong one had no
              way to tell. */}
          <SettingsSection title={t('agents.edit.section.budget')} description={t('agentForm.brain.budget.layers')}>
            <SettingsCard>
              <SettingsRow label={t('agents.edit.budgetLimit')} description={t('agents.edit.budgetLimit.help')} tier="select">
                <MoneyField cents={form.monthly_limit_cents ?? 5000} onChange={(c) => updateField('monthly_limit_cents', c)} />
              </SettingsRow>
              <RowNumber label={t('agents.edit.warnThreshold')} description={t('agents.edit.warnThreshold.help')} value={form.warn_threshold_percent ?? 80} min={0} max={100} onChange={(v) => updateField('warn_threshold_percent', v)} />
              <RowSelect label={t('agents.edit.whenUnavailable')} description={t('agents.edit.whenUnavailable.help')} value={form.when_unavailable ?? 'allow'} onChange={(v) => updateField('when_unavailable', v as 'allow' | 'deny')} options={[{ value: 'allow', label: t('agents.edit.whenUnavailable.allow') }, { value: 'deny', label: t('agents.edit.whenUnavailable.deny') }]} />
              <RowSwitch label={t('agents.edit.hardStop')} description={t('agents.edit.hardStop.help')} checked={form.hard_stop ?? true} onChange={(v) => updateField('hard_stop', v)} />
              <SettingsRow label={t('agents.v168.dailyCap')} description={t('agents.v168.dailyCap.help')} tier="select">
                <MoneyField cents={v168.daily_cap_cents} onChange={(c) => updateV('daily_cap_cents', c)} />
              </SettingsRow>
            </SettingsCard>
            {v168.daily_cap_cents > 0 && !(form.hard_stop ?? true) && (
              <p className="rounded-md bg-warning/10 px-3 py-2 text-xs text-warning">{t('agents.v168.dailyCap.needsHardStop')}</p>
            )}
            <CrossLink label={t('agentForm.brain.budget.manageLink')} onClick={() => navigate('/app/system/accounts')} />
          </SettingsSection>
        </SettingsTab>

        {/* ── 自動化 ───────────────────────────────────────── */}
        <SettingsTab value="automation" title={t('agents.edit.nav.automation')} description={t('agents.edit.nav.automation.desc')}>
          <SettingsSection title={t('agents.edit.heartbeat')}>
            <SettingsCard>
              <RowSwitch label={t('agents.edit.heartbeatEnabled')} description={t('agents.edit.heartbeatEnabled.help')} checked={form.heartbeat_enabled ?? false} onChange={(v) => updateField('heartbeat_enabled', v)} />
              <SettingsRow label={t('agents.edit.heartbeatInterval')} description={t('agents.edit.heartbeatInterval.help')} tier="select-wide">
                <DurationField seconds={form.heartbeat_interval ?? 3600} onChange={(s) => updateField('heartbeat_interval', s)} units={['sec', 'min', 'hour']} min={60} />
              </SettingsRow>
              <RowNumber label={t('agents.adv.maxConcurrentRuns')} value={adv.heartbeat_max_concurrent_runs} min={1} max={64} onChange={(v) => updateAdv('heartbeat_max_concurrent_runs', v)} />
              <RowText label={t('agents.adv.cronTimezone')} description={intl.formatMessage({ id: 'agents.adv.timezone.exampleHint' }, { zone: timezonePlaceholder })} tier="select-wide" value={adv.heartbeat_cron_timezone} placeholder={timezonePlaceholder} onChange={(v) => updateAdv('heartbeat_cron_timezone', v)} />
            </SettingsCard>
            <FieldBlock label={t('agents.edit.heartbeatCron')} description={t('agents.edit.heartbeatCron.help')}>
              <ScheduleBuilder value={form.heartbeat_cron ?? ''} onChange={(c) => updateField('heartbeat_cron', c)} />
            </FieldBlock>
          </SettingsSection>

          <SettingsSection title={t('agents.adv.status')}>
            <SettingsCard>
              {/* Absent in agent.toml ⇒ shown empty ("unset"), never a fabricated 1. */}
              <SettingsRow label={t('agents.adv.proactiveMaxTurns')} tier="select">
                <Input
                  type="number"
                  min={1}
                  max={64}
                  aria-label={t('agents.adv.proactiveMaxTurns')}
                  placeholder={t('agents.v168.effort.unset')}
                  value={adv.proactive_max_turns ?? ''}
                  onChange={(e) => updateAdv('proactive_max_turns', e.target.value === '' ? null : Number(e.target.value))}
                />
              </SettingsRow>
              <RowText label={t('agents.adv.proactiveTimezone')} description={intl.formatMessage({ id: 'agents.adv.timezone.exampleHint' }, { zone: timezonePlaceholder })} tier="select-wide" value={adv.proactive_timezone} placeholder={timezonePlaceholder} onChange={(v) => updateAdv('proactive_timezone', v)} />
              <RowNumber label={t('agents.edit.maxSilenceHours')} value={form.max_silence_hours ?? 12} min={1} step={0.5} onChange={(v) => updateField('max_silence_hours', v)} />
            </SettingsCard>
          </SettingsSection>

          {/* [proactive] notify target — where goal-loop progress + daily skill
              suggestions get pushed. Prefilled from agents.inspect. */}
          <SettingsSection title={t('agents.adv.notifyTarget')} description={t('agents.adv.notifyTarget.desc')}>
            <SettingsCard>
              <RowSelect label={t('agents.adv.notifyChannel')} description={t('agents.adv.notifyChannel.help')} value={adv.proactive_notify_channel} onChange={(v) => updateAdv('proactive_notify_channel', v)} options={notifyChannelOptions} />
              <RowText label={t('agents.adv.notifyChatId')} description={t('agents.adv.notifyChatId.help')} value={adv.proactive_notify_chat_id} placeholder="123456789" onChange={(v) => updateAdv('proactive_notify_chat_id', v)} />
              <RowText label={t('agents.adv.notifyThreadId')} description={t('agents.adv.notifyThreadId.help')} value={adv.proactive_notify_thread_id} placeholder="" onChange={(v) => updateAdv('proactive_notify_thread_id', v)} />
            </SettingsCard>
          </SettingsSection>

          {/* W2-8 — quiet hours (F10: a suppression rule the UI cannot state
              is a silent failure). The field edits the agent's OWN raw value;
              the note beneath renders the backend's zh-TW sentence stating
              exactly what quiet hours defer and what still gets through. */}
          <SettingsSection title={t('agents.adv.quietHours')} description={t('agents.adv.quietHours.desc')}>
            <SettingsCard>
              <RowText
                label={t('agents.adv.quietHours.window')}
                description={t('agents.adv.quietHours.help')}
                tier="select-wide"
                value={adv.proactive_quiet_hours}
                placeholder="22:00-08:00"
                onChange={(v) => updateAdv('proactive_quiet_hours', v)}
              />
            </SettingsCard>
            {adv.proactive_quiet_hours.trim() !== '' && !isValidQuietHoursFormat(adv.proactive_quiet_hours) && (
              <p className="px-1 text-xs text-destructive">{t('agents.adv.quietHours.invalid')}</p>
            )}
            {agent.proactive?.quiet_hours_note && (
              <p className="px-1 text-xs text-muted-foreground">{agent.proactive.quiet_hours_note}</p>
            )}
          </SettingsSection>

          <SettingsSection title={t('agents.evo.desc')}>
            <SettingsCard>
              <RowSwitch label={t('agents.edit.gvuEnabled')} description={t('agents.edit.gvuEnabled.help')} checked={form.gvu_enabled ?? true} onChange={(v) => updateField('gvu_enabled', v)} />
              {/* WP5b / D7 — cognitive memory is now always-on infrastructure,
                  not a per-agent feature flag, so its toggle is gone. The
                  gateway no longer accepts `cognitive_memory` in agents.update
                  either: a stale `cognitive_memory = false` still sitting in an
                  agent.toml is IGNORED at read time (and logs one deprecation
                  warning), not rewritten. Nothing here needs to migrate it. */}
            </SettingsCard>
          </SettingsSection>

          {/* v1.68 W1 — [night_engine] enabled. */}
          <SettingsSection title={t('agents.v168.night.title')}>
            <SettingsCard>
              <RowSwitch label={t('agents.v168.night.enabled')} description={t('agents.v168.night.enabled.help')} checked={v168.night_engine_enabled} onChange={(v) => updateV('night_engine_enabled', v)} />
            </SettingsCard>
          </SettingsSection>

          <SettingsSection title={t('agents.v168.goalIntent.title')}>
            <SettingsCard>
              <RowSwitch label={t('agents.v168.goalIntent.enabled')} description={t('agents.v168.goalIntent.enabled.help')} checked={v168.goal_intent_enabled} onChange={(v) => updateV('goal_intent_enabled', v)} />
            </SettingsCard>
          </SettingsSection>

          {/* v1.68 W1 — [memory] decision_continuity / decision_ttl_days. */}
          <SettingsSection title={t('agents.v168.memory.title')}>
            <SettingsCard>
              <RowSwitch label={t('agents.v168.memory.decisionContinuity')} description={t('agents.v168.memory.decisionContinuity.help')} checked={v168.decision_continuity} onChange={(v) => updateV('decision_continuity', v)} />
              <RowNumber label={t('agents.v168.memory.decisionTtlDays')} description={t('agents.v168.memory.decisionTtlDays.help')} value={v168.decision_ttl_days} min={1} max={3650} onChange={(v) => updateV('decision_ttl_days', v)} />
            </SettingsCard>
          </SettingsSection>

          <SettingsSection title={t('agents.evo.externalFactors')}>
            <SettingsCard>
              <RowSwitch label={t('agents.evo.userFeedback')} checked={evoAdv.external_factors.user_feedback} onChange={(v) => updateEvoFactor('user_feedback', v)} />
              <RowSwitch label={t('agents.evo.securityEvents')} checked={evoAdv.external_factors.security_events} onChange={(v) => updateEvoFactor('security_events', v)} />
              <RowSwitch label={t('agents.evo.channelMetrics')} checked={evoAdv.external_factors.channel_metrics} onChange={(v) => updateEvoFactor('channel_metrics', v)} />
              <RowSwitch label={t('agents.evo.businessContext')} checked={evoAdv.external_factors.business_context} onChange={(v) => updateEvoFactor('business_context', v)} />
              <RowSwitch label={t('agents.evo.peerSignals')} checked={evoAdv.external_factors.peer_signals} onChange={(v) => updateEvoFactor('peer_signals', v)} />
            </SettingsCard>
          </SettingsSection>

          {/* Belief loop × goal contract gap 2 — nightly self-study opt-in.
              design-market-belief-loop-2026-08.md §3 「自主研究」. */}
          <SettingsSection title={t('agents.research.selfStudy')} description={t('agents.research.selfStudy.desc')}>
            <SettingsCard>
              <RowSwitch
                label={t('agents.research.selfStudyEnabled')}
                description={t('agents.research.selfStudyEnabled.help')}
                checked={research.self_study}
                onChange={(v) => updateResearch('self_study', v)}
              />
              <RowNumber
                label={t('agents.research.selfStudyHour')}
                description={t('agents.research.selfStudyHour.help')}
                value={research.self_study_hour}
                min={0}
                max={23}
                onChange={(v) => updateResearch('self_study_hour', v)}
              />
            </SettingsCard>
          </SettingsSection>
        </SettingsTab>

        {/* ── 進階 ─────────────────────────────────────────── */}
        <SettingsTab value="advanced" title={t('agents.edit.nav.advanced')} description={t('agents.edit.nav.advanced.desc')}>
          <SettingsSection title={t('agents.adv.modelExtras')} description={t('agents.adv.desc')}>
            <p className="rounded-md bg-warning/10 px-3 py-2 text-xs text-warning">{t('agents.adv.kv.warning')}</p>
            <TypedKvTable rows={adv.kv} onChange={(v) => { setKvServerError(null); updateAdv('kv', v); }} serverError={kvServerError} />
          </SettingsSection>
        </SettingsTab>
      </SettingsShell>

      {/* Change 2 — shared confirm for enabling any high-risk (DangerZone)
          switch. Confirm runs the captured `apply` (the normal updater, so
          autosave fires); cancel leaves the switch off. */}
      <ConfirmDialog
        open={dangerConfirm !== null}
        onClose={() => setDangerConfirm(null)}
        onConfirm={() => { dangerConfirm?.apply(); setDangerConfirm(null); }}
        title={t('agents.edit.dangerConfirm.title')}
        message={intl.formatMessage(
          { id: dangerConfirm?.messageId ?? 'agents.edit.dangerConfirm.message' },
          { label: dangerConfirm?.label ?? '' },
        )}
        confirmLabel={t('common.confirm')}
      />
    </div>
  );
}
