import { ConfirmPolicySection } from '@/components/settings/sections/ConfirmPolicySection';
import { StandingSendSettingsSection } from '@/components/settings/sections/StandingSendSettingsSection';
import { ChatApprovalCard } from '@/components/settings/sections/ChatApprovalCard';
import { formatDateTime, useCompanyTimeZone } from '@/lib/company-time';
import { useEffect, useState, useCallback, useRef, type ReactNode } from 'react';
import { useIntl } from 'react-intl';
import { useNavigate } from 'react-router';
import { api, type AuditEvent, type KillswitchConfig, type EgressShadowReport } from '@/lib/api';
import { useConnectionStore } from '@/stores/connection-store';
import { useSystemStore } from '@/stores/system-store';
import { AdvancedSection, ConfirmDialog, OptionSelect, RiskConfirmDialog } from '@/components/settings/controls';
import { ChipEditor } from '@/components/shared/ChipEditor';
import { CredentialHygienePanel } from '@/components/CredentialHygienePanel';
import { CredentialAuditPanel } from '@/components/CredentialAuditPanel';
import { isNewFeature } from '@/apps/registry';
import { useAuthStore } from '@/stores/auth-store';
import { CredentialInventoryPanel } from '@/components/CredentialInventoryPanel';
import { CredentialProtectionPanel } from '@/components/CredentialProtectionPanel';
import { WebsiteCredentialsPanel } from '@/components/WebsiteCredentialsPanel';
import { AdminMfa } from '@/components/mfa/AdminMfa';
import { ForgetReceiptsPanel } from '@/components/ForgetReceiptsPanel';
import { RememberedSessionPolicy } from '@/components/mfa/RememberedSessionPolicy';
import { toast, formatError } from '@/lib/toast';
import {
  TRIGGER_KEYS,
  enforcedFrom,
  triggersPayload,
  type TriggerEnabled,
  type TriggerKey,
} from '@/lib/killswitch-triggers';
import type { KillswitchTriggers } from '@/lib/api';
import {
  Tabs,
  TabsList,
  TabsTab,
  TabsPanel,
  Card,
  CardHeader,
  CardTitle,
  CardDescription,
  CardContent,
  Badge,
  Button,
  Empty,
  Input,
  Switch,
  Table,
  TableHeader,
  TableBody,
  TableRow,
  TableHead,
  TableCell,
  ActorAvatar,
  Skeleton,
  SettingsSaveState,
  CrossLink,
  type SettingsSaveStatus,
} from '@/components/mds';
import { cn } from '@/lib/utils';
import { useConfigForm, vStr } from '@/components/settings/useConfigForm';
import {
  Shield,
  Users,
  AlertTriangle,
  FileWarning,
  History,
  OctagonX,
} from 'lucide-react';

interface SecurityStatus {
  // G2 (2026-09 feature audit): `credential_proxy` and `mount_guard` were
  // removed. The `duduclaw-security::credential_proxy` / `mount_guard`
  // modules behind those names were deleted (zero callers), and the numbers
  // the RPC returned described something else entirely — the "injected
  // secrets" count was the *gateway's own* env vars matching API_KEY/TOKEN/
  // SECRET, which the v1.61 spawn-env allowlist scrubs out of agent spawns,
  // and the "mount guard rules" were the first agent's container mounts
  // rendered as if they were a global policy.
  rbac: Array<{
    agent_id: string; role: string;
    tool_use: boolean; web_access: boolean;
    file_write: boolean; shell_exec: boolean; delegate: boolean;
  }>;
  egress_bash_exposure?: Array<{ agent_id: string; mode: 'ask' | 'block' }>;
  rate_limiter: { requests_per_minute: number; concurrent_requests: number };
  soul_drift: Array<{ agent_id: string; soul_exists: boolean; gvu_enabled: boolean }>;
}

export function SecurityPage() {
  const [legacyRevision, setLegacyRevision] = useState(0);
  const intl = useIntl();
  const navigate = useNavigate();
  const isAdmin = useAuthStore((s) => s.user?.role) === 'admin';
  const version = useSystemStore((s) => s.status?.version ?? null);
  // D9 (09-edition-split-features.md §4): a single operator still needs an
  // emergency brake and a way to see what happened, so kill switch + audit
  // log stay — folded into a page-internal collapsed section rather than
  // hidden. RBAC / credential proxy / mount guard are organisation-scale
  // views (which agent may do what across a team, whose secrets flow through
  // the proxy, which container mounts are shared) with no single-owner
  // counterpart, so those stay hidden on Personal.
  const isPersonal = useSystemStore((s) => s.status?.edition_profile) === 'personal';
  const [auditEvents, setAuditEvents] = useState<AuditEvent[]>([]);
  const [auditLoading, setAuditLoading] = useState(false);
  const [status, setStatus] = useState<SecurityStatus | null>(null);
  const connectionState = useConnectionStore((s) => s.state);

  const refreshSecurityStatus = useCallback(() => api.security.status().then(setStatus).catch(() => setStatus(null)), []);

  useEffect(() => {
    if (connectionState !== 'authenticated') return;
    setAuditLoading(true);
    api.security
      .auditLog(30)
      .then((res) => setAuditEvents(res?.events ?? []))
      .catch(() => setAuditEvents([]))
      .finally(() => setAuditLoading(false));

    void refreshSecurityStatus();
  }, [connectionState, refreshSecurityStatus]);

  return (
    <div className="mx-auto w-full max-w-[1200px] space-y-6">
      {/* Slim header */}
      <div className="flex items-center justify-between gap-3">
        <div className="flex min-w-0 items-center gap-2">
          <Shield className="size-5 text-muted-foreground" />
          <div>
            <h1 className="text-base font-medium">{intl.formatMessage({ id: 'nav.security' })}</h1>
            <p className="text-sm text-muted-foreground">{intl.formatMessage({ id: 'app.subtitle' })}</p>
          </div>
        </div>
      </div>

      {/* KPI overview — scalar security metrics (§5.5 divide group). Personal
          drops the two cells that are read-outs of the hidden credential-proxy
          / mount-guard cards below; the rate-limiter pair stays (it protects
          a single owner's own usage same as anyone else's). */}
      <div className={cn('grid gap-px overflow-hidden rounded-xl border border-surface-border bg-surface-border sm:grid-cols-2', !isPersonal && 'lg:grid-cols-4')}>
        <KpiCell
          label={intl.formatMessage({ id: 'security.reqPerMin' })}
          value={status?.rate_limiter?.requests_per_minute ?? 60}
        />
        <KpiCell
          label={intl.formatMessage({ id: 'security.concurrent' })}
          value={status?.rate_limiter?.concurrent_requests ?? 5}
        />
      </div>

      {/* Credential hygiene (WP-K) — visible to every edition. The 2026-08-15
          incident (a plaintext oauth_token sitting next to its already-
          authoritative _enc twin in [[accounts]]) is exactly as relevant to a
          single-owner Personal install as to an Enterprise one, so unlike the
          cards below it does not fold behind the Personal AdvancedSection. */}
      <CredentialHygienePanel onGoToAccounts={() => navigate('/app/system/accounts')} />
      <RememberedSessionPolicy />

      {/* Credential inventory (WP-H1 P1) — sits directly under hygiene because
          the two answer adjacent questions: hygiene says what is wrong, the
          inventory says where every credential comes from. Same reasoning for
          showing it to every edition. */}
      <Tabs defaultValue="inventory" variant="line">
        <TabsList>
          <TabsTab value="inventory">
            {intl.formatMessage({ id: 'security.credentialInventory.title' })}
          </TabsTab>
          {isAdmin && (
            <TabsTab value="credentialAudit">
              {intl.formatMessage({ id: 'security.credentialAudit.title' })}
              {isNewFeature('1.78.0', version) && (
                <Badge variant="secondary">{intl.formatMessage({ id: 'nav.badge.new' })}</Badge>
              )}
            </TabsTab>
          )}
        </TabsList>
        <TabsPanel value="inventory"><CredentialInventoryPanel /></TabsPanel>
        {isAdmin && <TabsPanel value="credentialAudit"><CredentialAuditPanel /></TabsPanel>}
      </Tabs>

      {/* Credential protection (B2c) — the one line "憑證保護：系統金鑰圈／檔案".
          Every edition: person identities by domain-wide delegation exist in
          both, so both need to see (and change) where they are protected. */}
      <CredentialProtectionPanel />

      {isAdmin && <WebsiteCredentialsPanel />}

      <EgressGuardSection key={legacyRevision} status={status} onSaved={refreshSecurityStatus} />
      {isAdmin && <ConfirmPolicySection onLegacySaved={() => setLegacyRevision((value) => value + 1)} />}
      {isAdmin && <StandingSendSettingsSection />}
      {isAdmin && <ChatApprovalCard />}

      <ForgetReceiptsPanel />

      {isPersonal && <AdminMfa />}

      {isPersonal ? (
        // Personal: everything left (audit log + kill switch) is an
        // emergency-brake surface, not a daily one — folded behind the
        // site-wide "advanced" disclosure so the page opens calm.
        <AdvancedSection
          storageKey="security.personal.emergency"
          label={intl.formatMessage({ id: 'security.personal.advancedLabel' })}
        >
          <div className="grid gap-6 lg:grid-cols-2">
            <AuditLogCard
              auditLoading={auditLoading}
              auditEvents={auditEvents}
              onViewFull={() => navigate('/manage/logs?source=security')}
            />
          </div>
          <KillswitchSection />
        </AdvancedSection>
      ) : (
        <>
          <div className="grid gap-6 lg:grid-cols-2">
            <AuditLogCard
              auditLoading={auditLoading}
              auditEvents={auditEvents}
              onViewFull={() => navigate('/manage/logs?source=security')}
            />

            {/* G2 (2026-09 feature audit): the Credential Proxy and Mount
                Guard cards were removed — see the `SecurityStatus` comment
                above for what the numbers behind them actually measured. */}

            {/* RBAC */}
            <SecurityCard
              icon={Users}
              title={intl.formatMessage({ id: 'security.rbac.title' })}
              description={intl.formatMessage({ id: 'security.rbac.desc' })}
              className="lg:col-span-2"
            >
              {/* G2 (2026-09 feature audit): the cross-link that used to sit
                  here pointed at the Governance page, whose policies had no
                  enforcer at all — it promised an edit surface that changed
                  nothing. Governance is gone; the real "which actions require
                  approval" setting is `agent.toml [capabilities]
                  approval_required_tools`, edited per AI employee. */}
              <Table>
                <TableHeader>
                  <TableRow>
                    <TableHead>{intl.formatMessage({ id: 'security.rbac.agent' })}</TableHead>
                    <TableHead className="text-center">{intl.formatMessage({ id: 'security.rbac.tool' })}</TableHead>
                    <TableHead className="text-center">{intl.formatMessage({ id: 'security.rbac.web' })}</TableHead>
                    <TableHead className="text-center">{intl.formatMessage({ id: 'security.rbac.file' })}</TableHead>
                    <TableHead className="text-center">{intl.formatMessage({ id: 'security.rbac.shell' })}</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {(status?.rbac ?? []).map((agent) => (
                    <TableRow key={agent.agent_id}>
                      <TableCell>
                        <span className="flex items-center gap-2">
                          <ActorAvatar actorType="agent" name={agent.agent_id} size="sm" />
                          <span className="font-mono text-xs text-foreground">{agent.agent_id}</span>
                          <span className="text-xs text-muted-foreground">({agent.role})</span>
                        </span>
                      </TableCell>
                      <PermCell allowed={agent.tool_use} />
                      <PermCell allowed={agent.web_access} />
                      <PermCell allowed={agent.file_write} />
                      <PermCell allowed={agent.shell_exec} />
                    </TableRow>
                  ))}
                  {(!status?.rbac || status.rbac.length === 0) && (
                    <TableRow>
                      <TableCell colSpan={5} className="py-4 text-center text-sm text-muted-foreground">
                        {intl.formatMessage({ id: 'common.noData' })}
                      </TableCell>
                    </TableRow>
                  )}
                </TableBody>
              </Table>
            </SecurityCard>
          </div>

          {/* Killswitch (KS) — editable, dangerous */}
          <KillswitchSection />
        </>
      )}
    </div>
  );
}

/** Audit Log card — shared by both the Enterprise grid and the Personal
 *  collapsed section (D9) so the two paths can never drift apart. */
function AuditLogCard({
  auditLoading,
  auditEvents,
  onViewFull,
}: {
  auditLoading: boolean;
  auditEvents: AuditEvent[];
  onViewFull: () => void;
}) {
  const intl = useIntl();
  return (
    <SecurityCard
      icon={History}
      title={intl.formatMessage({ id: 'security.audit.title' })}
      description={intl.formatMessage({ id: 'security.audit.desc' })}
    >
      <div className="space-y-3">
        {auditLoading ? (
          <div className="space-y-2">
            <Skeleton className="h-9 w-full" />
            <Skeleton className="h-9 w-full" />
            <Skeleton className="h-9 w-full" />
          </div>
        ) : auditEvents.length === 0 ? (
          <Empty icon={History} title={intl.formatMessage({ id: 'security.audit.empty' })} />
        ) : (
          <div className="max-h-64 space-y-2 overflow-y-auto">
            {auditEvents.map((evt, i) => (
              <AuditRow key={`${evt.timestamp}-${i}`} event={evt} />
            ))}
          </div>
        )}
        {/* UX audit §2-11 — this card is a fixed, unfilterable last-30-events
            slice; LogsPage's history tab is the full, filterable superset over
            the same `security` source. */}
        <div className="flex justify-end border-t border-surface-border pt-2">
          <CrossLink
            label={intl.formatMessage({ id: 'security.audit.viewFullLink' })}
            onClick={onViewFull}
          />
        </div>
      </div>
    </SecurityCard>
  );
}

// ── Killswitch editor (KS) ──────────────────────────────────────

function KillswitchSection() {
  const intl = useIntl();
  const connectionState = useConnectionStore((s) => s.state);
  const [config, setConfig] = useState<KillswitchConfig | null>(null);
  // v1.68: per-trigger "armed" state. Loaded from `triggers_enforced`; only
  // armed triggers are sent, and only when they changed.
  const [enabled, setEnabled] = useState<TriggerEnabled | null>(null);
  const initialRef = useRef<{ triggers: KillswitchTriggers; enabled: TriggerEnabled } | null>(null);
  const [enforcedKnown, setEnforcedKnown] = useState(false);
  const [saving, setSaving] = useState(false);
  const [saved, setSaved] = useState(false);
  const [confirmOpen, setConfirmOpen] = useState(false);
  const savedTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(() => () => { if (savedTimerRef.current) clearTimeout(savedTimerRef.current); }, []);

  const load = useCallback(async () => {
    try {
      const cfg = await api.killswitch.get();
      const en = enforcedFrom(cfg);
      setConfig(cfg);
      setEnabled(en);
      setEnforcedKnown(cfg.triggers_enforced != null);
      initialRef.current = { triggers: { ...cfg.triggers }, enabled: en };
    } catch (e) {
      toast.error(intl.formatMessage({ id: 'toast.error.loadFailed' }, { message: formatError(e) }));
    }
  }, [intl]);

  useEffect(() => {
    if (connectionState !== 'authenticated') return;
    load();
  }, [connectionState, load]);

  const handleSave = async () => {
    if (!config || !enabled || !initialRef.current) return;
    setSaving(true);
    try {
      const triggers = triggersPayload(initialRef.current.triggers, initialRef.current.enabled, config.triggers, enabled);
      const removed = TRIGGER_KEYS.filter((k) => triggers?.[k] === null);
      await api.killswitch.update({
        ...(triggers ? { triggers } : {}),
        circuit_breaker: config.circuit_breaker,
        safety_words: config.safety_words,
        defensive_prompt: config.defensive_prompt,
      });
      // Re-read what is really enforced. A gateway that cannot remove a
      // trigger keeps it armed — say so instead of showing it as off.
      const fresh = await api.killswitch.get();
      const freshEnabled = enforcedFrom(fresh);
      setConfig(fresh);
      setEnabled(freshEnabled);
      setEnforcedKnown(fresh.triggers_enforced != null);
      initialRef.current = { triggers: { ...fresh.triggers }, enabled: freshEnabled };
      if (removed.some((k) => freshEnabled[k])) {
        toast.error(intl.formatMessage({ id: 'killswitch.triggerRemoveUnsupported' }));
      }
      setSaved(true);
      savedTimerRef.current = setTimeout(() => setSaved(false), 2000);
    } catch (e) {
      toast.error(intl.formatMessage({ id: 'toast.error.saveFailed' }, { message: formatError(e) }));
    } finally {
      setSaving(false);
    }
  };

  const saveStatus: SettingsSaveStatus = saving ? 'saving' : saved ? 'saved' : 'idle';

  return (
    <>
    {/* Killswitch controls a gateway-wide behavioral kill circuit — visually
        isolate it like every other DangerZone control instead of the same
        neutral surface as the read-only cards above it (phase4 audit C07
        Blocker). */}
    <SecurityCard
      icon={OctagonX}
      title={intl.formatMessage({ id: 'killswitch.title' })}
      description={intl.formatMessage({ id: 'killswitch.desc' })}
      className="border-destructive/30 bg-destructive/5"
    >
      {!config ? (
        <p className="py-4 text-center text-sm text-muted-foreground">{intl.formatMessage({ id: 'common.loading' })}</p>
      ) : (
        <div className="space-y-6">
          {/* Triggers */}
          <div className="space-y-3">
            <h3 className="text-sm font-medium text-foreground">{intl.formatMessage({ id: 'killswitch.triggers' })}</h3>
            <p className="text-xs text-muted-foreground">{intl.formatMessage({ id: 'killswitch.triggers.armHint' })}</p>
            <div className="grid gap-4 sm:grid-cols-2">
              {TRIGGER_FIELDS.map((f) => (
                <TriggerField
                  key={f.key}
                  field={f}
                  value={config.triggers[f.key]}
                  armed={enabled?.[f.key] ?? false}
                  enforced={initialRef.current?.enabled[f.key] ?? false}
                  enforcedKnown={enforcedKnown}
                  onArm={(v) => enabled && setEnabled({ ...enabled, [f.key]: v })}
                  onValue={(n) => setConfig({ ...config, triggers: { ...config.triggers, [f.key]: n } })}
                />
              ))}
            </div>
          </div>

          {/* Circuit breaker — advanced thresholds */}
          <AdvancedSection storageKey="security.killswitch" label={intl.formatMessage({ id: 'killswitch.advanced' })}>
            <h3 className="text-sm font-medium text-foreground">{intl.formatMessage({ id: 'killswitch.circuitBreaker' })}</h3>
            <div className="grid gap-4 sm:grid-cols-2">
              <Field label={intl.formatMessage({ id: 'killswitch.frequencyWindowSecs' })} hint="1-86400">
                <Input type="number" min={1} max={86400} value={config.circuit_breaker.frequency_window_secs} onChange={(e) => setConfig({ ...config, circuit_breaker: { ...config.circuit_breaker, frequency_window_secs: Number(e.target.value) } })} />
              </Field>
              <Field label={intl.formatMessage({ id: 'killswitch.frequencyMaxReplies' })} hint="1-10000">
                <Input type="number" min={1} max={10000} value={config.circuit_breaker.frequency_max_replies} onChange={(e) => setConfig({ ...config, circuit_breaker: { ...config.circuit_breaker, frequency_max_replies: Number(e.target.value) } })} />
              </Field>
              <Field label={intl.formatMessage({ id: 'killswitch.similarityThreshold' })} hint="0.0-1.0">
                <Input type="number" min={0} max={1} step={0.01} value={config.circuit_breaker.similarity_threshold} onChange={(e) => setConfig({ ...config, circuit_breaker: { ...config.circuit_breaker, similarity_threshold: Number(e.target.value) } })} />
              </Field>
              <Field label={intl.formatMessage({ id: 'killswitch.tokenExplosionMultiplier' })} hint="1.0-1000.0">
                <Input type="number" min={1} max={1000} step={0.1} value={config.circuit_breaker.token_explosion_multiplier} onChange={(e) => setConfig({ ...config, circuit_breaker: { ...config.circuit_breaker, token_explosion_multiplier: Number(e.target.value) } })} />
              </Field>
              <Field label={intl.formatMessage({ id: 'killswitch.cooldownSecs' })} hint="0-86400">
                <Input type="number" min={0} max={86400} value={config.circuit_breaker.cooldown_secs} onChange={(e) => setConfig({ ...config, circuit_breaker: { ...config.circuit_breaker, cooldown_secs: Number(e.target.value) } })} />
              </Field>
              <Field label={intl.formatMessage({ id: 'killswitch.halfOpenAllowCount' })} hint="1-1000">
                <Input type="number" min={1} max={1000} value={config.circuit_breaker.half_open_allow_count} onChange={(e) => setConfig({ ...config, circuit_breaker: { ...config.circuit_breaker, half_open_allow_count: Number(e.target.value) } })} />
              </Field>
              <Field label={intl.formatMessage({ id: 'killswitch.hardWindowSecs' })} hint="1-86400">
                <Input data-testid="killswitch-hard-window" type="number" min={1} max={86400} value={config.circuit_breaker.hard_window_secs} onChange={(e) => setConfig({ ...config, circuit_breaker: { ...config.circuit_breaker, hard_window_secs: Number(e.target.value) } })} />
              </Field>
              <Field label={intl.formatMessage({ id: 'killswitch.hardMaxMessages' })} hint="1-100000">
                <Input data-testid="killswitch-hard-max" type="number" min={1} max={100000} value={config.circuit_breaker.hard_max_messages} onChange={(e) => setConfig({ ...config, circuit_breaker: { ...config.circuit_breaker, hard_max_messages: Number(e.target.value) } })} />
              </Field>
            </div>
          </AdvancedSection>

          {/* Safety words */}
          <div className="space-y-4 border-t border-surface-border pt-4">
            <h3 className="text-sm font-medium text-foreground">{intl.formatMessage({ id: 'killswitch.safetyWords' })}</h3>
            <div className="space-y-4">
              {(['stop', 'stop_all', 'resume', 'status'] as const).map((key) => (
                <Field key={key} label={intl.formatMessage({ id: `killswitch.safetyWords.${key}` })}>
                  <ChipEditor
                    values={config.safety_words[key]}
                    onChange={(v) => setConfig({ ...config, safety_words: { ...config.safety_words, [key]: v } })}
                    placeholder={key}
                    addLabel={intl.formatMessage({ id: 'common.add' })}
                  />
                </Field>
              ))}
            </div>
          </div>

          {/* Defensive prompt */}
          <div className="space-y-4 border-t border-surface-border pt-4">
            <h3 className="text-sm font-medium text-foreground">{intl.formatMessage({ id: 'killswitch.defensivePrompt' })}</h3>
            <div className="flex items-center justify-between py-1">
              <span className="text-sm text-foreground">{intl.formatMessage({ id: 'killswitch.defensivePrompt.enabled' })}</span>
              <Switch
                checked={config.defensive_prompt.enabled}
                onCheckedChange={(checked) => setConfig({ ...config, defensive_prompt: { ...config.defensive_prompt, enabled: checked } })}
              />
            </div>
            <Field label={intl.formatMessage({ id: 'killswitch.defensivePrompt.languages' })}>
              <ChipEditor
                values={config.defensive_prompt.languages}
                onChange={(v) => setConfig({ ...config, defensive_prompt: { ...config.defensive_prompt, languages: v } })}
                placeholder="zh-TW"
                addLabel={intl.formatMessage({ id: 'common.add' })}
              />
            </Field>
          </div>

          <div className="flex items-center justify-end gap-3 pt-2">
            <SettingsSaveState
              status={saveStatus}
              savingLabel={intl.formatMessage({ id: 'common.saving' })}
              savedLabel={intl.formatMessage({ id: 'common.saved' })}
              errorLabel={intl.formatMessage({ id: 'common.saveError' })}
            />
            <Button variant="destructive" onClick={() => setConfirmOpen(true)} disabled={saving}>
              {saving ? intl.formatMessage({ id: 'common.saving' }) : intl.formatMessage({ id: 'common.save' })}
            </Button>
          </div>
        </div>
      )}
    </SecurityCard>

    {/* Killswitch is a dangerous, gateway-wide behavioral control — gate Save
        behind an explicit destructive confirmation that spells out, in plain
        language, what the current threshold values actually do (phase4 audit
        — "no impact preview" on this control). */}
    <ConfirmDialog
      open={confirmOpen}
      onClose={() => setConfirmOpen(false)}
      onConfirm={() => { setConfirmOpen(false); handleSave(); }}
      title={intl.formatMessage({ id: 'killswitch.confirmTitle' })}
      message={
        config
          ? intl.formatMessage(
              { id: 'killswitch.confirmArmed' },
              {
                triggers:
                  TRIGGER_FIELDS.filter((f) => enabled?.[f.key])
                    .map((f) => `${intl.formatMessage({ id: f.labelId })} ${config.triggers[f.key]}`)
                    .join('、') || intl.formatMessage({ id: 'killswitch.confirmArmed.none' }),
                cooldown: config.circuit_breaker.cooldown_secs,
              },
            )
          : intl.formatMessage({
              id: 'killswitch.confirmSave',
              defaultMessage: 'Save kill-switch thresholds now? Most changes only take effect after a gateway restart.',
            })
      }
      confirmLabel={intl.formatMessage({ id: 'common.save' })}
      busy={saving}
    />
    </>
  );
}

// ── v1.68 trigger rows ──────────────────────────────────────────

interface TriggerFieldSpec {
  key: TriggerKey;
  labelId: string;
  helpId: string;
  min: number;
  max?: number;
  step?: number;
}

const TRIGGER_FIELDS: readonly TriggerFieldSpec[] = [
  { key: 'max_replies_per_minute', labelId: 'killswitch.maxRepliesPerMinute', helpId: 'killswitch.maxRepliesPerMinute.help', min: 1, max: 10000 },
  { key: 'max_consecutive_errors', labelId: 'killswitch.maxConsecutiveErrors', helpId: 'killswitch.maxConsecutiveErrors.help', min: 1, max: 1000 },
  { key: 'error_rate_threshold', labelId: 'killswitch.errorRateThreshold', helpId: 'killswitch.errorRateThreshold.help', min: 0, max: 1, step: 0.01 },
  { key: 'cost_limit_usd', labelId: 'killswitch.costLimitUsd', helpId: 'killswitch.costLimitUsd.help', min: 0, step: 0.01 },
];

/** One trigger: an explicit 啟用 checkbox, the value (disabled while off) and
 *  whether KILLSWITCH.toml enforces it right now. */
function TriggerField({
  field,
  value,
  armed,
  enforced,
  enforcedKnown,
  onArm,
  onValue,
}: {
  field: TriggerFieldSpec;
  value: number;
  armed: boolean;
  enforced: boolean;
  enforcedKnown: boolean;
  onArm: (v: boolean) => void;
  onValue: (n: number) => void;
}) {
  const intl = useIntl();
  const label = intl.formatMessage({ id: field.labelId });
  return (
    <div className="space-y-1.5" data-testid={`trigger-${field.key}`}>
      <div className="flex items-center justify-between gap-2">
        <label className="flex items-center gap-2 text-sm font-medium text-foreground">
          <input
            type="checkbox"
            className="size-4 accent-[var(--brand,currentColor)]"
            checked={armed}
            onChange={(e) => onArm(e.target.checked)}
            aria-label={intl.formatMessage({ id: 'killswitch.trigger.arm' }, { name: label })}
          />
          {label}
        </label>
        {enforcedKnown && (
          <span className={cn('text-xs', enforced ? 'text-destructive' : 'text-muted-foreground')}>
            {intl.formatMessage({ id: enforced ? 'killswitch.trigger.enforced' : 'killswitch.trigger.unset' })}
          </span>
        )}
      </div>
      <Input
        type="number"
        min={field.min}
        max={field.max}
        step={field.step}
        value={value}
        disabled={!armed}
        aria-label={label}
        onChange={(e) => onValue(Number(e.target.value))}
      />
      <p className="text-xs text-muted-foreground">{intl.formatMessage({ id: field.helpId })}</p>
    </div>
  );
}

// ── Shared building blocks ──────────────────────────────────────

/** Stacked label + control + hint block used throughout the killswitch editor. */
function Field({
  label,
  hint,
  children,
}: {
  label: string;
  hint?: string;
  children: ReactNode;
}) {
  return (
    <div className="space-y-1.5">
      <label className="text-sm font-medium text-foreground">{label}</label>
      {children}
      {hint && <p className="text-xs text-muted-foreground">{hint}</p>}
    </div>
  );
}

function KpiCell({ label, value }: { label: string; value: number }) {
  return (
    <div className="bg-card p-4">
      <p className="text-xs text-muted-foreground">{label}</p>
      <p className="mt-1 text-2xl font-semibold tabular-nums text-foreground">{value}</p>
    </div>
  );
}

function PermCell({ allowed }: { allowed: boolean }) {
  return (
    <TableCell className="text-center">
      {allowed ? (
        <span className="text-success">&#10003;</span>
      ) : (
        <span className="text-muted-foreground">&#10005;</span>
      )}
    </TableCell>
  );
}

function AuditRow({ event }: { event: AuditEvent }) {
  useCompanyTimeZone();
  const severityBadge: Record<string, { variant: 'secondary' | 'destructive'; className?: string }> = {
    info: { variant: 'secondary' },
    warning: { variant: 'secondary', className: 'bg-warning/15 text-warning' },
    critical: { variant: 'destructive' },
  };
  const severityIconColor: Record<string, string> = {
    info: 'text-muted-foreground',
    warning: 'text-warning',
    critical: 'text-destructive',
  };

  const SevIcon = event.severity === 'critical' ? AlertTriangle
    : event.severity === 'warning' ? FileWarning
    : Shield;

  const badge = severityBadge[event.severity] ?? severityBadge.info;
  const time = formatDateTime(event.timestamp, { year: 'numeric', month: 'numeric', day: 'numeric', hour: 'numeric', minute: 'numeric', second: 'numeric' });

  return (
    <div className="flex items-start gap-2 rounded-lg border border-surface-border bg-card p-2.5">
      <SevIcon className={cn('mt-0.5 size-4 shrink-0', severityIconColor[event.severity] ?? 'text-muted-foreground')} />
      <div className="min-w-0 flex-1 space-y-0.5">
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-xs font-medium text-foreground">
            {event.event_type}
          </span>
          <Badge variant={badge.variant} className={badge.className}>{event.severity}</Badge>
          {['engine_socket_policy_change_requested', 'engine_socket_policy_changed', 'engine_socket_warning_started', 'engine_socket_warning_ended'].includes(event.event_type)
            && (event.details?.policy_event_source === 'root' || event.details?.policy_event_source === 'runtime') && (
            <Badge variant="secondary">{String(event.details.policy_event_source)}</Badge>
          )}
          {event.agent_id && (
            <span className="flex items-center gap-1 text-xs text-muted-foreground">
              <ActorAvatar actorType="agent" name={event.agent_id} size="xs" />
              {event.agent_id}
            </span>
          )}
        </div>
        <p className="truncate font-mono text-xs text-muted-foreground">{time}</p>
      </div>
    </div>
  );
}

function SecurityCard({
  icon: Icon,
  title,
  description,
  children,
  className,
}: {
  icon: React.ComponentType<{ className?: string }>;
  title: string;
  description: string;
  children: React.ReactNode;
  className?: string;
}) {
  return (
    <Card className={className}>
      <CardHeader>
        <CardTitle className="flex items-center gap-2 text-sm font-medium">
          <Icon className="size-4 text-brand" />
          {title}
        </CardTitle>
        <CardDescription>{description}</CardDescription>
      </CardHeader>
      <CardContent>{children}</CardContent>
    </Card>
  );
}

// G2 (2026-09 feature audit): `StatusRow` and `RuleRow` were removed with the
// Credential Proxy and Mount Guard cards — they had no other call site.

function EgressGuardSection({ status, onSaved }: { status: SecurityStatus | null; onSaved: () => Promise<void> }) {
  const isAdmin = useAuthStore((s) => s.user?.role) === 'admin';
  const [mailRisk, setMailRisk] = useState(false);
  const intl = useIntl();
  const t = (id: string) => intl.formatMessage({ id });
  const form = useConfigForm((tables) => ({
    'security.egress_guard': tables.security?.egress_guard ?? 'shadow',
    'security.recipient_guard': tables.security?.recipient_guard ?? 'shadow',
    'security.mail_requester_approval': tables.security?.mail_requester_approval ?? true,
    'knowledge.owner_self_add': tables.knowledge?.owner_self_add ?? false,
  }));
  const mode = vStr(form.values, 'security.egress_guard');
  const modes = ['off', 'shadow', 'ask', 'block'];
  const recipientMode = vStr(form.values, 'security.recipient_guard');
  const recipientModes = ['off', 'shadow', 'ask'];
  return (
    <SecurityCard icon={Shield} title={t('security.egress.title')} description={t('security.egress.description')}>
      <div className="space-y-3">
        <label htmlFor="egress-guard-mode" className="text-sm">{t('security.egress.mode')}</label>
        <OptionSelect
          id="egress-guard-mode"
          value={modes.includes(mode) ? mode : 'block'}
          onChange={(value) => form.set('security.egress_guard', value)}
          options={modes.map((value) => ({ value, label: t(`security.egress.${value}`) }))}
          disabled={!form.loaded || form.saving || form.loadError != null}
        />
        <p className="text-xs text-muted-foreground">{t('security.egress.limits')}</p>
        <EgressShadowReportPanel />
        <label htmlFor="recipient-guard-mode" className="text-sm">{t('security.recipient.mode')}</label>
        <OptionSelect
          id="recipient-guard-mode"
          value={recipientModes.includes(recipientMode) ? recipientMode : 'ask'}
          onChange={(value) => form.set('security.recipient_guard', value)}
          options={recipientModes.map((value) => ({ value, label: t(`security.egress.${value}`) }))}
          disabled={!form.loaded || form.saving || form.loadError != null}
        />
        <p className="text-xs text-muted-foreground">{t('security.recipient.description')}</p>
        <div className="flex items-center justify-between gap-3">
          <label htmlFor="mail-requester-approval" className="text-sm">{t('security.mailRequester.label')}</label>
          <Switch
            id="mail-requester-approval"
            checked={form.values['security.mail_requester_approval'] === true}
            onCheckedChange={(value) => { if (value) setMailRisk(true); else form.set('security.mail_requester_approval', false); }}
            disabled={!form.loaded || form.saving || form.loadError != null}
          />
        </div>
        <p className="text-xs text-muted-foreground">{t('security.mailRequester.description')}</p>
        {isAdmin && <a href="#confirm-policy" className="text-sm underline underline-offset-4">{t('security.confirmPolicy.legacyLink')}</a>}
        <RiskConfirmDialog open={mailRisk} onClose={() => setMailRisk(false)} onConfirm={() => { form.set('security.mail_requester_approval', true); setMailRisk(false); }} title={t('security.confirmPolicy.riskTitle')} body={t('security.confirmPolicy.riskBody')} />

        {isAdmin && <><div className="flex items-center justify-between gap-3">
          <label htmlFor="knowledge-owner-self-add" className="text-sm">{t('kb.selfAdd.adminLabel')}</label>
          <Switch id="knowledge-owner-self-add" checked={form.values['knowledge.owner_self_add'] === true}
            onCheckedChange={(value) => form.set('knowledge.owner_self_add', value)}
            disabled={!form.loaded || form.saving || form.loadError != null} />
        </div>
        <p className="text-xs text-muted-foreground">{t('kb.selfAdd.adminDescription')}</p></>}
        {status?.egress_bash_exposure && status.egress_bash_exposure.length > 0 && (
          <div role="alert" className="space-y-2 rounded-lg border border-warning/30 bg-warning/10 p-3 text-sm">
            <p>{t('security.egress.bashWarning')}</p>
            <ul className="list-inside list-disc">
              {status.egress_bash_exposure.map((agent) => (
                <li key={agent.agent_id}>{agent.agent_id} · {t(`security.egress.${agent.mode}`)}</li>
              ))}
            </ul>
            <p className="text-xs text-muted-foreground">{t('security.egress.sandboxScope')}</p>
          </div>
        )}
        {!status?.egress_bash_exposure && (mode === 'ask' || mode === 'block' || !recipientModes.includes(recipientMode) || recipientMode === 'ask') && (
          <p role="alert" className="text-sm text-destructive">{t('security.egress.exposureUnavailable')}</p>
        )}
        {form.loadError != null && <p role="alert" className="text-sm text-destructive">{t('security.egress.loadFailed')}</p>}
        <Button size="sm" variant="brand" onClick={() => void form.save().then((saved) => { if (saved !== null) return onSaved(); })} disabled={!form.loaded || form.saving || form.loadError != null || form.dirtyKeys.length === 0}>
          {t(form.saving ? 'common.saving' : 'security.egress.save')}
        </Button>
      </div>
    </SecurityCard>
  );
}


function EgressShadowReportPanel() {
  const intl = useIntl();
  const connectionState = useConnectionStore((s) => s.state);
  const [days, setDays] = useState<7 | 30>(7);
  const [report, setReport] = useState<EgressShadowReport | null>(null);
  const [loading, setLoading] = useState(true);
  const [failed, setFailed] = useState(false);
  const t = (id: string) => intl.formatMessage({ id: `security.egress.${id}` });

  useEffect(() => {
    let active = true;
    setReport(null);
    setFailed(false);
    setLoading(true);
    if (connectionState !== 'authenticated') return () => { active = false; };
    api.security.egressShadowReport(days).then((value) => {
      if (!active) return;
      if (!value || typeof value.total !== 'number' || typeof value.ticket_total !== 'number'
        || ![value.by_employee, value.by_tool, value.by_source_class, value.by_transport, value.daily].every(Array.isArray)) {
        setFailed(true);
        return;
      }
      setReport(value);
    }).catch(() => { if (active) setFailed(true); })
      .finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [connectionState, days]);

  const breakdown = (title: string, rows: Array<{ key: string; count: number }>, employee = false, translate = false) => (
    <div className="min-w-0 space-y-2">
      <h4 className="text-sm font-medium">{t(title)}</h4>
      <ul className="space-y-1 text-sm">
        {rows.map((row) => (
          <li key={row.key} className="flex min-w-0 items-center gap-2">
            {employee && <ActorAvatar actorType="agent" size="xs" name={row.key} />}
            <span className="min-w-0 flex-1 truncate" title={row.key}>{translate ? intl.formatMessage({ id: `security.egress.class.${row.key}`, defaultMessage: t('class.other') }) : row.key}</span>
            <span className="font-mono tabular-nums">{intl.formatNumber(row.count)}</span>
          </li>
        ))}
      </ul>
    </div>
  );

  return (
    <section className="space-y-3 rounded-lg border border-border p-4" aria-label={t('reportTitle')}>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="text-sm font-medium">{t('reportTitle')}</h3>
        <label htmlFor="egress-shadow-days" className="sr-only">{t('period')}</label>
        <OptionSelect id="egress-shadow-days" value={String(days)}
          onChange={(value) => setDays(value === '30' ? 30 : 7)}
          options={[7, 30].map((value) => ({ value: String(value), label: intl.formatMessage({ id: 'security.egress.periodDays' }, { days: value }) }))} />
      </div>
      {loading && <p role="status" className="text-sm text-muted-foreground">{t('reportLoading')}</p>}
      {!loading && failed && <p role="alert" className="text-sm text-destructive">{t('reportFailed')}</p>}
      {!loading && report && (report.total === 0 ? (
        <Empty icon={History} title={t('reportEmpty')} description={t('reportEmptyDescription')} />
      ) : (
        <>
          <p className="text-sm font-medium">{intl.formatMessage({ id: 'security.egress.ticketEstimate' }, { days, count: report.ticket_total })}</p>
          <p className="text-xs text-muted-foreground">{t('reportCountNote')}</p>
          <p className="text-xs text-muted-foreground">{t('reportTrust')}</p>
          {report.capped && <p className="text-xs font-medium text-amber-700">{t('reportCapped')}</p>}
          <div className="grid gap-4 sm:grid-cols-2">
            {breakdown('byEmployee', report.by_employee, true)}
            {breakdown('byTool', report.by_tool)}
            {breakdown('bySource', report.by_source_class, false, true)}
            {breakdown('byTransport', report.by_transport, false, true)}
            {breakdown('daily', report.daily)}
          </div>
        </>
      ))}
    </section>
  );
}
