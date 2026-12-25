import { orgErrorCode, orgErrorField } from '@/lib/org-change';
import type { ReachReview } from '@/lib/api';
import { formatDateTime, useCompanyTimeZone } from '@/lib/company-time';
import { useCallback, useEffect, useMemo, useRef, useState, type ComponentType, type ReactNode } from 'react';
import { useIntl } from 'react-intl';
import { useNavigate } from 'react-router';
import { useAuthStore } from '@/stores/auth-store';
import { hasMinRole } from '@/lib/roles';
import {
  ShieldCheck,
  ShieldAlert,
  CheckCircle2,
  XCircle,
  ChevronRight,
  ChevronDown,
  AlertTriangle,
  Compass,
  Hourglass,
} from 'lucide-react';
import { cn } from '@/lib/utils';
import {
  ActorAvatar,
  Badge,
  Button,
  Checkbox,
  Textarea,
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogDescription,
  DialogFooter,
  DialogClose,
} from '@/components/mds';
import { timeAgo, timeRemaining } from '@/lib/format';
import { toast, formatError, formatErrorDetail } from '@/lib/toast';
import type { ApprovalItem, ApprovalSimulation } from '@/lib/api';
import { expiryState } from '@/lib/inbox-model';
import { runtimeLabel } from '@/lib/discovery-api';
import { useNowTick } from '@/hooks/useNowTick';
import {
  approvalRisk,
  riskNeedsConfirm,
  extractPlanFacts,
  hasPlanFacts,
  type RiskLevel,
} from '@/lib/approval-risk';
import { decideApproval } from '@/lib/api-custom-skills';
import { ConfirmDialog } from '@/components/settings/controls';
import { parseSkillCreatePayload, type SkillCreatePayload } from '@/components/skills/skill-create-payload';
import { formatTimeSaved } from '@/components/skills/status-meta';
import { OpenInChannelButton } from './OpenInChannelButton';
import { pilotReviewDeepLink } from '@/lib/decision-review-link';
import { parseDiscoveryApproval, type DiscoveryApprovalSummary } from './discovery-approval-payload';
import { parseKnowledgeQuarantine, type KnowledgeQuarantineView } from './knowledge-quarantine';
import { WorkflowActivationFacts } from './WorkflowActivationFacts';
import { AgentFileChangeFacts } from './AgentFileChangeFacts';
import { OrgChangeFacts } from './OrgChangeFacts';
import {
  MAX_FROZEN_PAYLOAD_BYTES,
  parseAutopilotAction,
  payloadBytes,
  type AutopilotActionCard,
} from './autopilot-action-payload';
import { AdminAiSettingsView, parseAdminAiSettings } from './AdminAiSettingsView';
import { visibleEscapes } from '@/lib/visible-escapes';
import { extractExternalTargets, parseStructuredActionPreview } from './action-grant-preview';

// ── Local mds-token property primitives (replace the Calm Glass PropertyRow) ──

function Section({ title, children }: { title: ReactNode; children: ReactNode }) {
  return (
    <section className="space-y-1">
      <h3 className="text-xs font-medium uppercase tracking-wide text-muted-foreground">{title}</h3>
      <div className="space-y-0.5">{children}</div>
    </section>
  );
}

function Row({ label, icon: Icon, children }: { label: ReactNode; icon?: ComponentType<{ className?: string }>; children: ReactNode }) {
  return (
    <div className="flex items-start justify-between gap-3 py-1 text-sm">
      <span className="flex shrink-0 items-center gap-1.5 text-xs text-muted-foreground">
        {Icon && <Icon className="size-3.5 shrink-0" />}
        {label}
      </span>
      <span className="ml-auto flex min-w-0 items-center justify-end gap-1.5 text-right">{children}</span>
    </div>
  );
}

/** Inline monospace value. */
function Mono({ children, className }: { children: ReactNode; className?: string }) {
  return <span className={cn('font-mono text-xs text-muted-foreground', className)}>{children}</span>;
}

/** Action kinds with a hand-written plain-language description key. */
const DESCRIBED_KINDS = new Set([
  'browser_action',
  'tool_call',
  'skill_activation',
  'skill_create',
  'strategic_plan',
  'agent_hire',
  'wiki_ingest',
  'support_pilot_review',
  'discovery',
  'knowledge_quarantine',
  'workflow_activation',
  'memory_forget_source',
  'knowledge_add_source',
  'channel_ingress_admin',
  'responsibility_operator_change',
  'computer_workspace_admin',
  'agent_file_change',
  'org_change',
]);

/** D1/D2: `true` when there is an actual narrative or risk point to show —
 *  guards against rendering an empty section for a `simulation` object whose
 *  fields are both blank/empty (the judge ran but produced nothing usable). */
function hasSimulation(sim: ApprovalSimulation | null | undefined): sim is ApprovalSimulation {
  if (!sim) return false;
  return sim.world_state_change.trim() !== '' || sim.risk_points.length > 0;
}

/** P7: the single-use binding an employee tool-call approval carries
 *  (`payload.action_grant`), or `null` when the card has none. */
export interface ActionGrantView {
  tool: string;
  effect: string;
  argsSummary: string[];
  digest: string;
  fullArgs?: Record<string, unknown>;
  sources?: string[];
  reason?: string;
  recipientGuard: boolean;
  ruleMatches: ActionRuleMatch[];
}

type ActionRuleMatch = { verdict: 'allow' | 'ask' | 'block' } & (
  { tool: string } | { effect: string } | { malformed: true }
);

function isActionRuleMatch(value: unknown): value is ActionRuleMatch {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return false;
  const rule = value as Record<string, unknown>;
  if (Object.keys(rule).length !== 2 || typeof rule.verdict !== 'string' || !['allow', 'ask', 'block'].includes(rule.verdict)) return false;
  return (typeof rule.tool === 'string' && rule.tool.trim().length > 0)
    || (typeof rule.effect === 'string' && ['read', 'draft', 'send', 'publish', 'purchase', 'delete', 'modify', 'admin'].includes(rule.effect))
    || (rule.malformed === true && rule.verdict === 'ask');
}

export function parseActionGrant(payload: unknown): ActionGrantView | null {
  let p: unknown = payload;
  if (typeof p === 'string') {
    try {
      p = JSON.parse(p);
    } catch {
      return null;
    }
  }
  const g = (p as { action_grant?: Record<string, unknown> } | null)?.action_grant;
  if (!g || typeof g !== 'object') return null;
  const tool = typeof g.tool === 'string' ? g.tool : '';
  const digest = typeof g.args_digest === 'string' ? g.args_digest : '';
  if (!tool || !digest) return null;
  const record = p as Record<string, unknown>;
  const egress = record.egress_guard;
  const isEgress = !!egress && typeof egress === 'object';
  const recipientReason = record.recipient_guard ?? (isEgress ? (egress as Record<string, unknown>).recipient_guard : undefined);
  const recipientGuard = !!recipientReason && typeof recipientReason === 'object' && !Array.isArray(recipientReason);
  const showFull = isEgress || recipientGuard || ['send', 'publish', 'purchase'].includes(String(g.effect));
  const args = record.arguments;
  const sources = isEgress ? (egress as Record<string, unknown>).sources : undefined;
  return {
    fullArgs: showFull && args && typeof args === 'object' && !Array.isArray(args)
      ? args as Record<string, unknown> : undefined,
    sources: Array.isArray(sources) ? sources.filter((s): s is string => typeof s === 'string') : undefined,
    reason: isEgress && Array.isArray(sources) && sources.length > 0 ? 'egress_guard'
      : recipientGuard ? 'recipient_guard' : typeof record.reason === 'string' ? record.reason : undefined,
    recipientGuard,
    ruleMatches: Array.isArray(record.action_rule_matches) ? record.action_rule_matches.filter(isActionRuleMatch) : [],
    tool,
    effect: typeof g.effect === 'string' ? g.effect : '',
    argsSummary: Array.isArray(g.args_summary) ? g.args_summary.filter((x): x is string => typeof x === 'string') : [],
    digest,
  };
}

/** 3-node single-use ActionGrant trajectory: Pending -> Approved (1x) -> Consumed (1x). */
function ActionGrantTrajectory({
  stage,
  digest,
  t,
}: {
  stage: 'pending' | 'approved' | 'consumed' | 'terminated';
  digest: string;
  t: (id: string) => string;
}) {
  const steps = [
    { key: 'pending', label: t('approval.grant.stage.pending') },
    { key: 'approved', label: t('approval.grant.stage.approved') },
    { key: 'consumed', label: t('approval.grant.stage.consumed') },
  ] as const;

  return (
    <div
      data-testid="action-grant-trajectory"
      aria-label={t('approval.grant.stage.label')}
      className="rounded-md border border-surface-border bg-surface-soft px-2.5 py-2"
    >
      <ol className="flex flex-wrap items-center gap-1.5 text-xs">
        {steps.map((step, index) => {
          const isCurrent =
            (stage === 'pending' && index === 0) ||
            (stage === 'approved' && index === 1) ||
            (stage === 'consumed' && index === 2);
          const isCompleted =
            (stage === 'approved' && index < 1) || (stage === 'consumed' && index < 2);
          const isDimmed =
            stage === 'terminated' ||
            (stage === 'pending' && index > 0) ||
            (stage === 'approved' && index > 1);
          return (
            <li key={step.key} className="inline-flex items-center gap-1.5">
              {index > 0 && (
                <span aria-hidden="true" className="text-muted-foreground">
                  →
                </span>
              )}
              <span
                aria-current={isCurrent ? 'step' : undefined}
                data-stage-state={isCurrent ? 'current' : isCompleted ? 'completed' : 'upcoming'}
                className={cn(
                  'inline-flex items-center gap-1 rounded px-1.5 py-0.5 font-medium',
                  isCurrent && stage === 'pending' && 'bg-status-ask-bg text-status-ask-ink ring-1 ring-inset ring-status-ask-border',
                  (isCurrent || isCompleted) && (stage === 'approved' || stage === 'consumed') && 'bg-status-allow-bg text-status-allow-ink ring-1 ring-inset ring-status-allow-border',
                  isDimmed && 'text-muted-foreground',
                )}
              >
                <span className="font-mono tabular-nums">{index + 1}.</span>
                <span>{step.label}</span>
              </span>
            </li>
          );
        })}
        <li className="ml-auto font-mono text-xs tabular-nums text-muted-foreground">
          {digest.slice(0, 16)}
        </li>
      </ol>
    </div>
  );
}

function ActionGrantSection({ grant, expiresAt, t }: { grant: ActionGrantView; expiresAt: number | null; t: (id: string) => string }) {
  const intl = useIntl();
  useCompanyTimeZone();
  const preview = useMemo(() => parseStructuredActionPreview(grant), [grant]);

  return (
    <Section title={t('approval.grant.title')}>
      <div className="space-y-2.5 rounded-lg border border-surface-border bg-surface p-3 text-sm" data-testid="action-grant">
        <ActionGrantTrajectory stage="pending" digest={grant.digest} t={t} />
        <p className="text-xs text-muted-foreground">{t('approval.grant.singleUse')}</p>
        <Row label={t('approval.grant.tool')}>
          <Mono>{grant.tool}</Mono>
        </Row>
        {grant.effect && (
          <Row label={t('approval.grant.effect')}>
            <span>{t(['read', 'draft', 'send', 'publish', 'purchase', 'delete', 'modify', 'admin'].includes(grant.effect) ? `agents.actionRules.effect.${grant.effect}` : 'approval.plan.kind.unknown')}</span>
          </Row>
        )}
        <div className="pt-1">
          <p className="text-xs text-muted-foreground">{t('approval.grant.args')}</p>
          {grant.argsSummary.length === 0 ? (
            <p className="text-xs">{t('approval.grant.noArgs')}</p>
          ) : (
            <ul className="space-y-0.5">
              {grant.argsSummary.map((line, i) => (
                <li key={i}>
                  <Mono className="text-xs">{line}</Mono>
                </li>
              ))}
            </ul>
          )}
        </div>
        <div className="space-y-2 pt-2" data-testid={grant.fullArgs ? 'approval-full-content' : undefined}>
          {grant.fullArgs && preview && (
            <>
              {preview.kind === 'mail' && (
                <div
                  data-testid="action-grant-mail-preview"
                  className="space-y-2 rounded-md border border-surface-border bg-page-canvas p-3"
                >
                  <p className="text-xs font-medium text-foreground">{t('approval.grant.preview.mailTitle')}</p>
                  <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-xs">
                    {preview.to.length > 0 && (
                      <>
                        <dt className="text-muted-foreground">{t('approval.grant.preview.to')}</dt>
                        <dd className="min-w-0 break-all font-medium text-foreground">{preview.to.join(', ')}</dd>
                      </>
                    )}
                    {preview.cc.length > 0 && (
                      <>
                        <dt className="text-muted-foreground">{t('approval.grant.preview.cc')}</dt>
                        <dd className="min-w-0 break-all text-foreground">{preview.cc.join(', ')}</dd>
                      </>
                    )}
                    {preview.bcc.length > 0 && (
                      <>
                        <dt className="text-muted-foreground">{t('approval.grant.preview.bcc')}</dt>
                        <dd className="min-w-0 break-all text-foreground">{preview.bcc.join(', ')}</dd>
                      </>
                    )}
                    {preview.subject !== null && (
                      <>
                        <dt className="text-muted-foreground">{t('approval.grant.preview.subject')}</dt>
                        <dd className="min-w-0 break-words font-medium text-foreground">{preview.subject}</dd>
                      </>
                    )}
                    {preview.attachments.length > 0 && (
                      <>
                        <dt className="text-muted-foreground">{t('approval.grant.preview.attachments')}</dt>
                        <dd className="min-w-0 break-all text-foreground">{preview.attachments.join(', ')}</dd>
                      </>
                    )}
                  </dl>
                  {preview.body !== null && (
                    <div className="border-t border-surface-border pt-2">
                      <p className="mb-1 text-xs text-muted-foreground">{t('approval.grant.preview.body')}</p>
                      <p className="max-h-60 overflow-auto whitespace-pre-wrap break-words rounded bg-surface p-2 text-sm text-foreground">
                        {preview.body}
                      </p>
                    </div>
                  )}
                  {preview.extraFields.length > 0 && (
                    <div className="border-t border-surface-border pt-2">
                      <dl className="space-y-1 text-xs">
                        {preview.extraFields.map((field) => (
                          <div key={field.key} className="grid grid-cols-[auto_1fr] gap-x-2">
                            <dt className="font-mono text-muted-foreground">{field.key}:</dt>
                            <dd className="min-w-0 whitespace-pre-wrap break-all text-foreground">{field.value}</dd>
                          </div>
                        ))}
                      </dl>
                    </div>
                  )}
                  <p className="text-xs text-muted-foreground">{t('approval.grant.preview.mailOnceNote')}</p>
                </div>
              )}

              {preview.kind === 'webhook' && (
                <div
                  data-testid="action-grant-webhook-preview"
                  className="space-y-2 rounded-md border border-surface-border bg-page-canvas p-3"
                >
                  <p className="text-xs font-medium text-foreground">{t('approval.grant.preview.webhookTitle')}</p>
                  <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-xs">
                    <dt className="text-muted-foreground">{t('approval.grant.preview.endpoint')}</dt>
                    <dd className="min-w-0 break-all font-mono text-foreground">{preview.url}</dd>
                    {preview.method && (
                      <>
                        <dt className="text-muted-foreground">{t('approval.grant.preview.method')}</dt>
                        <dd className="font-mono text-foreground">{preview.method}</dd>
                      </>
                    )}
                  </dl>
                  {preview.fields.length > 0 && (
                    <div className="border-t border-surface-border pt-2">
                      <p className="mb-1 text-xs text-muted-foreground">{t('approval.grant.preview.fields')}</p>
                      <dl className="space-y-1 text-xs">
                        {preview.fields.map((field) => (
                          <div key={field.key} className="grid grid-cols-[auto_1fr] gap-x-2">
                            <dt className="font-mono text-muted-foreground">{field.key}:</dt>
                            <dd className="min-w-0 whitespace-pre-wrap break-all text-foreground">{field.value}</dd>
                          </div>
                        ))}
                      </dl>
                    </div>
                  )}
                  <p className="text-xs text-status-ask-ink">{t('approval.grant.preview.noRecallNote')}</p>
                </div>
              )}

              {preview.kind === 'generic' && (
                <div
                  data-testid="action-grant-generic-preview"
                  className="space-y-2 rounded-md border border-surface-border bg-page-canvas p-3"
                >
                  <div>
                    <p className="text-xs text-muted-foreground">{t('approval.grant.destination')}</p>
                    {preview.destinations.length > 0 ? (
                      preview.destinations.map(({ key, value }) => (
                        <p key={key} className="break-all text-sm text-foreground">
                          <span className="font-mono text-xs text-muted-foreground">{key}: </span>
                          {value}
                        </p>
                      ))
                    ) : (
                      <p className="text-xs text-muted-foreground">{t('approval.grant.destinationInContent')}</p>
                    )}
                  </div>
                  {preview.fields.length > 0 && (
                    <div className="border-t border-surface-border pt-2">
                      <p className="mb-1 text-xs text-muted-foreground">{t('approval.grant.fullContent')}</p>
                      <dl className="space-y-1 text-xs">
                        {preview.fields.map((field) => (
                          <div key={field.key} className="grid grid-cols-[auto_1fr] gap-x-2">
                            <dt className="font-mono text-muted-foreground">{field.key}:</dt>
                            <dd className="min-w-0 whitespace-pre-wrap break-all text-foreground">{field.value}</dd>
                          </div>
                        ))}
                      </dl>
                    </div>
                  )}
                </div>
              )}

              <details data-testid="action-grant-raw-args" className="rounded-md border border-surface-border bg-surface-soft/50">
                <summary className="cursor-pointer select-none px-2.5 py-1.5 text-xs font-medium text-muted-foreground hover:text-foreground">
                  {t('approval.grant.preview.rawToggle')}
                </summary>
                <pre
                  className="max-h-80 overflow-auto whitespace-pre-wrap break-all border-t border-surface-border bg-muted p-3 font-mono text-xs text-foreground"
                  tabIndex={0}
                >
                  {JSON.stringify(grant.fullArgs, null, 2)}
                </pre>
              </details>
            </>
          )}
          {grant.reason !== 'recipient_guard' && <p className="text-sm">{t('approval.grant.reason')}: {t(grant.reason === 'egress_guard' ? 'approval.grant.reasonEgress' : grant.reason === 'action_rule' ? 'approval.grant.reasonRule' : 'approval.grant.reasonRequired')}</p>}
          {grant.recipientGuard && <p className="text-sm">{t('approval.grant.reasonRecipient')}</p>}
          {!!grant.sources?.length && <ul className="list-inside list-disc text-xs">{grant.sources.map((source, i) => <li key={i} className="break-all">{source}</li>)}</ul>}
          {grant.ruleMatches.length > 0 && (
            <div>
              {grant.reason !== 'action_rule' && <p className="text-sm">{t('approval.grant.reasonRule')}</p>}
              <pre className="max-h-48 overflow-auto whitespace-pre-wrap break-all rounded-md bg-muted p-3 text-xs" data-testid="approval-action-rules" tabIndex={0}>
                {JSON.stringify(grant.ruleMatches, null, 2)}
              </pre>
            </div>
          )}
          {expiresAt != null && Number.isFinite(expiresAt) && (
            <p className="text-xs">{t('approval.grant.expires')}: <time dateTime={new Date(expiresAt * 1000).toISOString()}>{formatDateTime(expiresAt * 1000, { locale: intl.locale, year: 'numeric', month: 'numeric', day: 'numeric', hour: 'numeric', minute: 'numeric', second: 'numeric' })}</time></p>
          )}
        </div>
        <p className="text-xs text-muted-foreground">
          {t('approval.grant.digest')} <Mono className="text-xs tabular-nums">{grant.digest.slice(0, 16)}</Mono>
        </p>
      </div>
    </Section>
  );
}

/**
 * D1/D2 (WebDreamer arXiv:2411.06559): "if approved, what happens next" —
 * the ActionGuard judge's forward-simulation narrative, when the backend ran
 * it for this approval kind. Rendered before the decision buttons so it's
 * part of the evidence the operator reads BEFORE approving, mirroring the
 * channel-side trajectory line (`approval_notify::approval_body`). Absent
 * `simulation` (the overwhelming majority of approvals) renders nothing —
 * purely additive, no placeholder, no "not available" text.
 */
function SimulationSection({ simulation, t }: { simulation: ApprovalSimulation; t: (id: string) => string }) {
  return (
    <Section title={t('approval.simulation.title')}>
      <div className="space-y-2 rounded-lg bg-muted p-3">
        <div className="flex items-start gap-2">
          <Compass className="mt-0.5 size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
          {simulation.world_state_change.trim() !== '' && (
            <p className="min-w-0 flex-1 whitespace-pre-wrap text-sm text-foreground">
              {simulation.world_state_change}
            </p>
          )}
        </div>
        {simulation.risk_points.length > 0 && (
          <div className="pl-6">
            <p className="text-xs font-medium text-muted-foreground">{t('approval.simulation.risks')}</p>
            <ul className="mt-1 list-disc space-y-0.5 pl-4">
              {simulation.risk_points.map((point, i) => (
                <li key={i} className="text-xs text-muted-foreground">{point}</li>
              ))}
            </ul>
          </div>
        )}
      </div>
    </Section>
  );
}

/** L7: plain-language view of a Discovery run spec. Every value is payload
 *  DATA rendered as text; absent / wrong-typed fields simply have no row. */
function DiscoverySpecSection({
  spec,
  intl,
}: {
  spec: DiscoveryApprovalSummary;
  intl: ReturnType<typeof useIntl>;
}) {
  const t = (id: string, values?: Record<string, string | number>) => intl.formatMessage({ id }, values);
  const secs = spec.maxWallSecs;
  const nodesPerRound =
    spec.branchCount !== undefined && spec.refineCount !== undefined
      ? spec.branchCount * (spec.refineCount + 1)
      : undefined;
  return (
    <Section title={t('approval.discovery.title')}>
      {spec.runtime && <Row label={t('approval.discovery.runtime')}><Mono>{runtimeLabel(spec.runtime, intl)}</Mono></Row>}
      {spec.model && <Row label={t('approval.discovery.model')}><Mono>{spec.model}</Mono></Row>}
      {spec.evaluator && <Row label={t('approval.discovery.evaluator')}><Mono>{spec.evaluator}</Mono></Row>}
      {spec.branchCount !== undefined && (
        <Row label={t('approval.discovery.branches')}>{spec.branchCount}</Row>
      )}
      {spec.refineCount !== undefined && (
        <Row label={t('approval.discovery.refinements')}>{spec.refineCount}</Row>
      )}
      {spec.maxRounds !== undefined && <Row label={t('approval.discovery.rounds')}>{spec.maxRounds}</Row>}
      {spec.maxAgentCalls !== undefined && (
        <Row label={t('approval.discovery.maxAgentCalls')}>{spec.maxAgentCalls}</Row>
      )}
      {spec.maxUsd !== undefined && (
        <Row label={t('approval.discovery.budget')}>{t('approval.discovery.usd', { amount: spec.maxUsd })}</Row>
      )}
      {secs !== undefined && (
        <Row label={t('approval.discovery.timeLimit')}>
          {secs % 60 === 0 && secs > 0
            ? t('approval.discovery.minutes', { n: secs / 60 })
            : t('approval.discovery.seconds', { n: secs })}
        </Row>
      )}
      {nodesPerRound !== undefined && (
        <p className="pt-1 text-xs text-muted-foreground">
          {t('approval.discovery.nodesPerRound', { nodes: nodesPerRound })}
        </p>
      )}
    </Section>
  );
}

/** A held conversation statement that conflicts with a more reliable memory
 *  (`promote_on_approve`). Shows only what the server sent: the topic, the
 *  new statement (cut from the summary) and what each decision does. */
/**
 * One side of the conflict. Every string here comes from a chat user, so it
 * is rendered as a React text node only: no markdown, no HTML, no link
 * detection. The new statement is what gets written, so it is never clamped
 * or collapsed; long text wraps.
 */
function ConflictSide({
  tone,
  value,
  valueLabel,
  text,
  textLabel,
  note,
}: {
  tone: 'current' | 'new';
  value?: string;
  valueLabel: string;
  text?: string;
  textLabel: string;
  note?: string;
}) {
  if (!value && !text) return null;
  return (
    <div
      className={cn(
        'min-w-0 space-y-1.5 rounded-md p-2',
        tone === 'current' ? 'bg-muted' : 'border border-brand/30',
      )}
      data-conflict-side={tone}
    >
      {value && (
        <div className="space-y-0.5">
          <p className="text-xs text-muted-foreground">{valueLabel}</p>
          <p className="whitespace-pre-wrap break-words font-medium text-foreground">{value}</p>
        </div>
      )}
      {text && (
        <div className="space-y-0.5">
          <p className="text-xs text-muted-foreground">{textLabel}</p>
          <p className="whitespace-pre-wrap break-words text-foreground">{text}</p>
        </div>
      )}
      {note && <p className="text-xs text-muted-foreground">{note}</p>}
    </div>
  );
}

function KnowledgeConflictSection({
  view,
  t,
}: {
  view: KnowledgeQuarantineView;
  t: (id: string) => string;
}) {
  return (
    <Section title={t('approval.knowledge.conflict.title')}>
      <div className="space-y-2 rounded-lg border p-3 text-sm">
        <p className="text-muted-foreground">{t('approval.knowledge.conflict.explain')}</p>
        {view.subject && (
          <Row label={t('approval.knowledge.conflict.subject')}>
            <span className="break-words">{view.subject}</span>
          </Row>
        )}
        {(view.current || view.currentValue || view.statement || view.newValue) && (
          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
            <ConflictSide
              tone="current"
              value={view.currentValue}
              valueLabel={t('approval.knowledge.conflict.currentValue')}
              text={view.current}
              textLabel={t('approval.knowledge.conflict.current')}
              note={view.currentTruncated ? t('approval.knowledge.conflict.currentTruncated') : undefined}
            />
            <ConflictSide
              tone="new"
              value={view.newValue}
              valueLabel={t('approval.knowledge.conflict.newValue')}
              text={view.statement}
              textLabel={t('approval.knowledge.conflict.statement')}
            />
          </div>
        )}
        <ul className="list-disc space-y-0.5 pl-4 text-xs text-muted-foreground">
          <li>{t('approval.knowledge.conflict.onApprove')}</li>
          <li>{t('approval.knowledge.conflict.onReject')}</li>
        </ul>
      </div>
    </Section>
  );
}

function riskBadgeVariant(level: RiskLevel): 'destructive' | 'secondary' | 'outline' {
  return level === 'high' ? 'destructive' : level === 'medium' ? 'secondary' : 'outline';
}

/** Small risk pill shown at the plan-summary header (whole-action level only —
 *  never per-token, per arXiv:2605.28571 which found over-granular uncertainty
 *  breeds over-trust). */
function RiskBadge({ level, label }: { level: RiskLevel; label: string }) {
  const Icon = level === 'high' ? ShieldAlert : ShieldCheck;
  return (
    <Badge variant={riskBadgeVariant(level)} className="shrink-0">
      <Icon aria-hidden="true" />
      {label}
    </Badge>
  );
}

/**
 * ApprovalDetailPanel — the right-pane body shown when an approval row is opened
 * in the Inbox split (§5.6). Renders the request metadata + the raw payload so
 * the operator reviews the artifact that actually takes effect (security
 * convention 4), then approves / rejects inline.
 *
 * `skill_create` approvals get a dedicated view that surfaces the SKILL.md that
 * installs on approve + the safety report + the human fields, and decides
 * in-place (with a mandatory rejection reason). That path is self-contained — it
 * calls `approvals.decide` itself to carry the reason and read the `side_effect`
 * — so it does NOT delegate to `onApprove`/`onReject` (which would decide a
 * second time and hit the terminal-state guard). Instead it signals the parent
 * via `onDecided` so the row leaves the queue immediately.
 */
function QuestionRequestView({ approval }: { approval: ApprovalItem }) {
  const intl = useIntl();
  const [answer, setAnswer] = useState('');
  const command = `回答 ${approval.id} ${answer.trim() || '<答案>'}`;
  if (approval.status === 'answered') {
    return <div className="space-y-3 p-4"><h3>{intl.formatMessage({ id: 'approval.question.answered' })}</h3><p>{approval.summary}</p><p className="whitespace-pre-wrap">{typeof approval.answer === 'string' ? approval.answer : ''}</p></div>;
  }
  return (
    <div className="space-y-3 p-4">
      <h3 className="font-medium">{intl.formatMessage({ id: 'approval.question.title', defaultMessage: 'Question awaiting an answer' })}</h3>
      <p className="whitespace-pre-wrap text-sm">{approval.summary}</p>
      <p className="text-sm text-muted-foreground">{intl.formatMessage({ id: 'approval.question.hint', defaultMessage: 'Reply in the original conversation with the complete request ID. An answer does not authorize an action.' })}</p>
      <Textarea aria-label={intl.formatMessage({ id: 'approval.question.answer' })} value={answer} onChange={(e) => setAnswer(e.target.value)} />
      <code className="block break-all text-xs">{command}</code>
      <Button disabled={!answer.trim()} onClick={() => void navigator.clipboard.writeText(command)}>{intl.formatMessage({ id: 'approval.question.copy' })}</Button>
      <OpenInChannelButton channel={approval.channel} link={approval.channel_link} />
    </div>
  );
}

function ProcessedApprovalView({ approval, outcome }: { approval: ApprovalItem; outcome?: 'approved' | 'denied' }) {
  const intl = useIntl();
  useCompanyTimeZone();
  const t = (id: string) => intl.formatMessage({ id });
  const execution = approval.kind === 'admin_ai_settings' ? approval.execution_result : null;
  const actionGrant = useMemo(() => parseActionGrant(approval.payload), [approval.payload]);
  const status = outcome ?? approval.status;
  const labelKey = status === 'approved' ? 'inbox.status.approved'
    : status === 'denied' ? 'inbox.status.denied'
    : status === 'expired' ? 'inbox.status.expired'
    : status === 'answered' ? 'approval.question.answered' : 'inbox.processed.receipt';
  const adminAiResult = status === 'approved' ? 'approved'
    : ['admin_ai:expired', 'expired'].includes(approval.invalidated_reason ?? '') || status === 'expired' ? 'expired'
    : approval.invalidated_reason === 'restart_requires_reobserve' ? 'restart'
    : approval.invalidated_reason === 'admin_changed' ? 'adminChanged'
    : status === 'denied' ? 'denied' : 'invalidated';
  return (
    <div className="space-y-4">
      <Badge variant="secondary">{intl.formatMessage({ id: labelKey })}</Badge>
      {actionGrant && (
        <ActionGrantTrajectory
          stage={
            status === 'approved'
              ? approval.execution_result?.outcome === 'complete'
                ? 'consumed'
                : 'approved'
              : 'terminated'
          }
          digest={actionGrant.digest}
          t={t}
        />
      )}
      {execution ? <div className="space-y-2 text-sm">
        {execution.outcome === 'complete' && <p>{intl.formatMessage({ id: 'approval.adminAi.result.complete' }, { completed: execution.completed ?? '—' })}</p>}
        {execution.outcome === 'partial' && <>
          <p>{intl.formatMessage({ id: 'approval.adminAi.result.partial' }, { completed: execution.completed ?? '—', notExecuted: execution.not_executed ?? '—' })}</p>
          {execution.message && <p className="whitespace-pre-wrap break-words">{execution.message}</p>}
          {execution.items.map((item, index) => item.error ? <p key={index} className="whitespace-pre-wrap break-words">{intl.formatMessage({ id: 'approval.adminAi.result.itemError' }, { seq: item.seq ?? '—', error: item.error })}</p> : null)}
        </>}
        {execution.outcome === 'voided' && <p className="whitespace-pre-wrap break-words">{execution.message || intl.formatMessage({ id: 'approval.adminAi.result.voided' })}</p>}
      </div> : approval.kind === 'admin_ai_settings' && <p className="text-sm">{intl.formatMessage({ id: `approval.adminAi.result.${adminAiResult}` })}</p>}
      {approval.decided_at && <Row label={intl.formatMessage({ id: 'approval.decidedAt' })}>{formatDateTime(approval.decided_at, { locale: intl.locale })}</Row>}
      {typeof approval.decided_by_display === 'string' && approval.decided_by_display.trim() && (
        <Row label={intl.formatMessage({ id: 'approval.decidedBy' })}><span className="break-words">{approval.decided_by_display}</span></Row>
      )}
      <p className="whitespace-pre-wrap break-words text-sm">{approval.summary}</p>
      {typeof approval.answer === 'string' && <p className="whitespace-pre-wrap text-sm">{approval.answer}</p>}
      <OpenInChannelButton channel={approval.channel} link={approval.channel_link} />
    </div>
  );
}

export function ApprovalDetailPanel({
  approval,
  agentName,
  onApprove,
  onReject,
  onDecided,
  decideError,
  processed = false,
  outcome,
}: {
  approval: ApprovalItem;
  agentName?: string;
  /** `expectedDigest`: the review digest of the card the view rendered
   *  (autopilot actions always pass it; the parent sends it as
   *  `expected_digest`). */
  onApprove: (expectedDigest?: string, reachDigest?: string) => void;
  onReject: () => void;
  /** Called after a self-contained (skill_create) decision succeeds, so the
   *  parent can remove the decided row without issuing a second decide. */
  onDecided?: (outcome?: 'approved' | 'denied') => void;
  /** Set when the parent's last decide failed; the item is still pending. */
  decideError?: unknown;
  processed?: boolean;
  outcome?: 'approved' | 'denied';
}) {
  if (processed || (approval.status != null && approval.status !== 'pending')) {
    return <ProcessedApprovalView approval={approval} outcome={outcome} />;
  }
  if (approval.request_kind === 'question') {
    return <QuestionRequestView approval={approval} />;
  }
  // ── skill_create specialization ──
  if (approval.kind === 'skill_create') {
    const parsed = parseSkillCreatePayload(approval.payload);
    if (parsed) {
      return (
        <SkillCreateApprovalView
          approval={approval}
          agentName={agentName}
          payload={parsed}
          onDecided={onDecided}
        />
      );
    }
    // Missing artifact → fall through to the generic view.
  }
  if (approval.kind === 'admin_ai_settings') {
    const payload = parseAdminAiSettings(approval.payload);
    if (payload) return <AdminAiSettingsView approval={approval} payload={payload} onApprove={onApprove} onReject={onReject} decideError={decideError} />;
  }
  // ── v1.82 autopilot rule action: the complete frozen action, always ──
  if (approval.kind === 'autopilot_action') {
    return (
      <AutopilotActionApprovalView
        approval={approval}
        onApprove={onApprove}
        onReject={onReject}
        decideError={decideError}
      />
    );
  }

  return (
    <GenericApprovalView
      approval={approval}
      agentName={agentName}
      onApprove={onApprove}
      onReject={onReject}
      decideError={decideError}
    />
  );
}

/**
 * GenericApprovalView — evidence-based default approval card. Leads with a
 * plain-language plan summary ("what does this AI employee intend to do") + a
 * whole-action risk badge, so the operator reviews the plan before the decision
 * buttons become the visual focus (arXiv:2604.04918). Full payload is a
 * one-click, opt-in spot-check — not force-read (arXiv:2606.05391). High-risk
 * actions gate approve behind a confirmation dialog.
 */
function GenericApprovalView({
  approval,
  agentName,
  onApprove,
  onReject,
  decideError,
}: {
  approval: ApprovalItem;
  agentName?: string;
  onApprove: (expectedDigest?: string, reachDigest?: string) => void;
  onReject: () => void;
  decideError?: unknown;
}) {
  const intl = useIntl();
  const navigate = useNavigate();
  const t = (id: string) => intl.formatMessage({ id });

  const [spotCheck, setSpotCheck] = useState(false);
  const [confirmOpen, setConfirmOpen] = useState(false);
  // Synchronous key-bound verification state eliminates any async useEffect
  // race window when switching approvals or digests.
  const [verifiedKey, setVerifiedKey] = useState<string | null>(null);
  // org_change: a request made against an org position that has since moved
  // can only be rejected.
  const [orgStale, setOrgStale] = useState(false);
  const orgReachDigest = useRef<string | undefined>(undefined);
  const setOrgReachDigest = useCallback((digest: string | undefined) => {
    orgReachDigest.current = digest;
  }, []);
  const [reachOverride, setReachOverride] = useState<ReachReview>();
  useEffect(() => {
    if (approval.kind === 'org_change' && orgErrorCode(decideError) === 'reach_changed') {
      const current = orgErrorField<ReachReview>(decideError, 'current');
      if (current) setReachOverride(current);
    }
  }, [approval.kind, decideError]);
  const approveReviewed = () => approval.kind === 'org_change' ? onApprove(undefined, orgReachDigest.current) : onApprove();

  const risk = approvalRisk(approval.kind, approval.payload);
  const facts = extractPlanFacts(approval.payload);
  const described = DESCRIBED_KINDS.has(approval.kind);
  const knowledge = parseKnowledgeQuarantine(approval.kind, approval.payload, approval.summary);
  const knowledgeConflict = knowledge?.variant === 'conflict' ? knowledge : null;
  const disconnectPayload = approval.payload && typeof approval.payload === 'object'
    ? approval.payload as Record<string, unknown> : null;
  const disconnectForget = approval.kind === 'memory_forget_source'
    && disconnectPayload?.origin === 'connector_disconnect';
  const kindDesc = disconnectForget
    ? t('forget.approval.description')
    : knowledgeConflict
    ? t('approval.plan.kind.knowledge_quarantine.conflict')
    : described ? t(`approval.plan.kind.${approval.kind}`) : t('approval.plan.kind.unknown');
  const discoverySpec = approval.kind === 'discovery' ? parseDiscoveryApproval(approval.payload) : null;
  const actionGrant = useMemo(() => parseActionGrant(approval.payload), [approval.payload]);
  const externalTargets = useMemo(() => extractExternalTargets(actionGrant), [actionGrant]);
  const verifyKey = `${approval.id}:${actionGrant?.digest ?? ''}`;
  const externalVerified = verifiedKey === verifyKey;
  const approveLockedByExternal = externalTargets.requiresLock && !externalVerified;
  const reviewLink = approval.kind === 'support_pilot_review'
    ? pilotReviewDeepLink(approval.payload, approval.id) : null;
  // The Decision Lab deep link is admin-only (`RoleGuard minRole="admin"` on
  // `/app/system/decision-lab`), but this panel itself renders in `/inbox`
  // for every authenticated role. A non-admin reviewer who clicked it would
  // be silently bounced back to `/` by RoleGuard — so a non-admin sees a
  // plain-language note instead of a dead-end button.
  const currentUser = useAuthStore((s) => s.user);
  const isAdminReviewer = hasMinRole(currentUser?.role, 'admin');

  // TTL countdown. Prefers the server-computed `expires_at` epoch;
  // falls back to `created_at + ttl_seconds` for older cached responses that
  // predate that field. Ticks only while there is a deadline to track.
  const expiresAtEpoch =
    approval.expires_at ?? (approval.created_at
      ? Math.round(Date.parse(approval.created_at) / 1000) + approval.ttl_seconds
      : null);
  const tracksExpiry = expiresAtEpoch != null && !!approval.created_at;
  const now = useNowTick(tracksExpiry);
  const expiry = tracksExpiry
    ? expiryState({ timestamp: approval.created_at, expiresAt: expiresAtEpoch }, now)
    : null;
  // Internal admin settings identifiers must stay hidden even in the generic fallback.
  const payload = approval.kind === 'org_change' ? undefined : approval.kind === 'admin_ai_settings'
    ? JSON.stringify(approval.payload, (key, value) => key === 'id' || key === 'target' ? undefined : value, 2)
    : typeof approval.payload === 'string' ? approval.payload : JSON.stringify(approval.payload, null, 2);

  const requestApprove = () => {
    if (approveLockedByExternal) return;
    if (riskNeedsConfirm(risk)) setConfirmOpen(true);
    else approveReviewed();
  };

  return (
    <div className="flex h-full min-h-0 flex-1 flex-col">
      <div className="min-h-0 flex-1 space-y-4 overflow-y-auto pb-4">
      {/* ── Plan summary first (arXiv:2604.04918) ── */}
      <Section title={t('approval.plan.title')}>
        <div className="space-y-2 rounded-lg bg-muted p-3">
          <div className="flex items-start gap-2">
            <p className="min-w-0 flex-1 text-sm font-medium text-foreground">{kindDesc}</p>
            <RiskBadge level={risk} label={t(`approval.risk.${risk}`)} />
          </div>
          {/* A conflict whose statement we could read gets the plain view
              below instead of the server sentence (which carries internal
              detail); anything else keeps the summary as before. */}
          {!(knowledgeConflict && knowledgeConflict.statement) && (
            <p className="text-sm text-muted-foreground">{approval.summary}</p>
          )}
          {approval.agent_id && (
            <div className="flex items-center gap-1.5 pt-0.5 text-xs text-muted-foreground">
              <ActorAvatar actorType="agent" size="xs" name={agentName ?? approval.agent_id} />
              <span className="truncate">{agentName ?? approval.agent_id}</span>
            </div>
          )}
        </div>
      </Section>

      {(approval.mail_requester_approval_eligible === true || (approval.decided_in_dashboard_only === true && actionGrant?.tool === 'mail_send')) && (
        <p className="rounded-lg border p-3 text-sm" data-testid="approval-decision-authority">
          {t(approval.mail_requester_approval_eligible === true ? 'approval.authority.mailRequester' : 'approval.authority.dashboardAdmin')}
        </p>
      )}

      {actionGrant && <ActionGrantSection grant={actionGrant} expiresAt={expiresAtEpoch} t={t} />}

      {disconnectForget && <DisconnectForgetFacts payload={disconnectPayload} />}

      {discoverySpec && <DiscoverySpecSection spec={discoverySpec} intl={intl} />}

      {knowledgeConflict && <KnowledgeConflictSection view={knowledgeConflict} t={t} />}

      {approval.kind === 'workflow_activation' && <WorkflowActivationFacts approval={approval} />}

      {approval.kind === 'agent_file_change' && <AgentFileChangeFacts approval={approval} agentName={agentName} />}

      {approval.kind === 'org_change' && <OrgChangeFacts approval={approval} agentName={agentName} onStale={setOrgStale} onReachDigest={setOrgReachDigest} reachOverride={reachOverride} />}

      {reviewLink && <div className="space-y-1 rounded-lg border p-3">
        {isAdminReviewer ? (
          <>
            <Button variant="outline" onClick={() => navigate(reviewLink)}>{t('decisionLab.openExactReview')}</Button>
            <p className="text-xs text-muted-foreground">{t('decisionLab.reviewBeforeDeciding')}</p>
          </>
        ) : (
          <p className="text-xs text-muted-foreground">{t('approval.reviewLink.adminOnly')}</p>
        )}
      </div>}

      {/* W2-3 reverse handoff (E8): jump back to where this decision card
          was actually pushed. Renders nothing when unresolvable. */}
      {/* Knowledge reviews are decided here only; the chat message is just a
          pointer to the inbox, so there is nothing to jump back to. */}
      {!knowledge && <OpenInChannelButton channel={approval.channel} link={approval.channel_link} />}

      {/* ── Near-expiry warning — only shown in the last third of the
          TTL window, so it signals urgency instead of adding noise to every
          approval. Timing out is an auto-rejection, not a no-op — say so. ── */}
      {expiry?.nearExpiry && (
        <p className="flex items-start gap-2 rounded-lg border border-warning/30 bg-warning/10 px-3 py-2 text-xs text-foreground">
          <Hourglass className="mt-0.5 size-3.5 shrink-0 text-warning" aria-hidden="true" />
          {intl.formatMessage(
            { id: 'inbox.approval.nearExpiryBanner' },
            { time: timeRemaining(expiry.remainingMs) },
          )}
        </p>
      )}

      {/* ── D1/D2: forward-simulation narrative, when the judge ran it ── */}
      {hasSimulation(approval.simulation) && (
        <SimulationSection simulation={approval.simulation} t={t} />
      )}

      {/* ── Scope of impact (heuristic verification aid, arXiv:2606.05391) ── */}
      {hasPlanFacts(facts) && (
        <Section title={t('approval.plan.scope')}>
          {facts.scope && (
            <Row label={t('approval.plan.scopeLabel')}>
              <Mono>{facts.scope}</Mono>
            </Row>
          )}
          {facts.tools.length > 0 && (
            <Row label={t('approval.plan.tools')}>
              <span className="flex flex-wrap justify-end gap-1">
                {facts.tools.map((tool) => (
                  <Mono key={tool} className="rounded bg-muted px-1 text-xs">
                    {tool}
                  </Mono>
                ))}
              </span>
            </Row>
          )}
          {facts.targets.length > 0 && (
            <Row label={t('approval.plan.targets')}>
              <span className="flex flex-col items-end gap-0.5">
                {facts.targets.map((target) => (
                  <span key={target} className="max-w-full truncate text-xs" title={target}>
                    {target}
                  </span>
                ))}
              </span>
            </Row>
          )}
        </Section>
      )}

      {/* ── One-click spot-check — opt-in, not force-read (arXiv:2606.05391) ── */}
      <div className="space-y-2">
        <button
          type="button"
          onClick={() => setSpotCheck((v) => !v)}
          aria-expanded={spotCheck}
          className="flex w-full items-center gap-1.5 rounded-md px-1.5 py-1.5 text-left text-xs font-medium uppercase tracking-wide text-muted-foreground transition-colors hover:bg-surface-hover focus-visible:outline-none focus-visible:ring-3 focus-visible:ring-ring/50"
        >
          {spotCheck ? (
            <ChevronDown className="size-3.5 shrink-0" aria-hidden="true" />
          ) : (
            <ChevronRight className="size-3.5 shrink-0" aria-hidden="true" />
          )}
          {t('approval.spotCheck.toggle')}
        </button>
        {spotCheck && (
          <div className="space-y-3 pl-1.5">
            <div className="grid grid-cols-1 gap-0.5">
              <Row label={t('inbox.approval.kind')}>
                <span>{t(Object.hasOwn(intl.messages, `approvals.kind.${approval.kind}`) ? `approvals.kind.${approval.kind}` : 'approvals.kind.unknown')}</span>
              </Row>
              <Row label={t('inbox.approval.created')}>{timeAgo(approval.created_at)}</Row>
              {expiry && (
                <Row label={t('inbox.approval.ttl')}>
                  <span className={cn('tabular-nums', expiry.nearExpiry && 'font-medium text-warning')}>
                    {timeRemaining(expiry.remainingMs)}
                  </span>
                </Row>
              )}
            </div>
            <pre className="max-h-64 overflow-auto rounded-lg bg-muted p-2 text-xs leading-relaxed text-muted-foreground">
              {payload}
            </pre>
          </div>
        )}
      </div>

      {decideError != null && (
        <div
          role="alert"
          className="flex items-start gap-2 rounded-lg border border-destructive/40 bg-destructive/5 px-3 py-2 text-sm text-destructive"
        >
          <AlertTriangle className="mt-0.5 size-4 shrink-0" aria-hidden="true" />
          <div className="min-w-0 space-y-0.5">
            <p className="font-medium">{t('approval.decide.failed')}</p>
            <p className="whitespace-pre-wrap break-words">{orgErrorCode(decideError) === 'reach_changed' ? t('orgReach.changed') : formatErrorDetail(decideError) || formatError(decideError)}</p>
          </div>
        </div>
      )}

      {externalTargets.requiresLock && (
        <div
          data-testid="external-domain-lock"
          className="space-y-2 rounded-lg border border-status-ask-border bg-status-ask-bg p-3 text-xs text-status-ask-ink"
        >
          <div className="flex items-start gap-2">
            <AlertTriangle className="mt-0.5 size-4 shrink-0" aria-hidden="true" />
            <div className="min-w-0 flex-1 space-y-1">
              <p className="font-semibold">{t('approval.grant.externalLock.title')}</p>
              {externalTargets.domains.length > 0 && (
                <p className="break-all">
                  {t('approval.grant.externalLock.domains')}:{' '}
                  <span className="font-mono font-semibold">{externalTargets.domains.join(', ')}</span>
                </p>
              )}
            </div>
          </div>
          <label className="flex cursor-pointer items-start gap-2 pt-0.5 text-foreground">
            <Checkbox
              data-testid="external-domain-confirm"
              checked={externalVerified}
              onCheckedChange={(checked) => setVerifiedKey(checked ? verifyKey : null)}
              className="mt-0.5"
            />
            <span className="min-w-0 leading-snug">
              {externalTargets.domains.length > 0
                ? intl.formatMessage(
                    { id: 'approval.grant.externalLock.checkbox' },
                    { domains: externalTargets.domains.join(', ') },
                  )
                : t('approval.grant.externalLock.recipientCheckbox')}
            </span>
          </label>
        </div>
      )}

      </div>
      {/* Keep decisions visible while the evidence scrolls. */}
      <div data-testid="approval-actions" className="z-10 flex shrink-0 items-center gap-2 border-t border-surface-border bg-surface py-3">
        <Button
          variant="brand"
          onClick={requestApprove}
          disabled={(approval.kind === 'org_change' && orgStale) || approveLockedByExternal}
          className="flex-1"
        >
          {t('inbox.approval.approve')}
        </Button>
        <Button variant="destructive" onClick={onReject} className="flex-1">
          {t('inbox.approval.reject')}
        </Button>
      </div>

      {/* High-risk second confirmation. */}
      <Dialog open={confirmOpen} onOpenChange={setConfirmOpen}>
        <DialogContent className="sm:max-w-sm">
          <DialogHeader>
            <DialogTitle>{t('approval.confirm.title')}</DialogTitle>
            <DialogDescription>
              {intl.formatMessage({ id: 'approval.confirm.message' }, { summary: approval.summary })}
            </DialogDescription>
          </DialogHeader>
          <div className="flex items-start gap-2.5 px-0.5 text-sm text-muted-foreground">
            <AlertTriangle className="mt-0.5 size-4 shrink-0 text-destructive" aria-hidden="true" />
            <span>{approval.summary}</span>
          </div>
          <DialogFooter>
            <DialogClose render={<Button variant="outline">{t('common.cancel')}</Button>} />
            <Button
              variant="brand"
              onClick={() => {
                setConfirmOpen(false);
                approveReviewed();
              }}
            >
              {t('approval.confirm.approve')}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}

// ── v1.82 autopilot_action approval view ─────────────────────

/** Serialization slack between the gateway's canonical JSON and the
 *  browser's `JSON.stringify` when re-checking the size limit. */
const PAYLOAD_SLACK_BYTES = 1024;

/** A payload string with every hidden/control character shown as a visible
 *  `\u{…}` code (`visibleEscapes`). Never truncated. */
function Escaped({ value, mono }: { value: string; mono?: boolean }) {
  return (
    <span className={cn('min-w-0 whitespace-pre-wrap break-all text-right', mono && 'font-mono text-xs')}>
      {visibleEscapes(value).text}
    </span>
  );
}

function localTime(value: string | number | null | undefined, locale: string): string | null {
  if (value == null || value === '') return null;
  const date = typeof value === 'number' ? new Date(value * 1000) : new Date(value);
  return Number.isNaN(date.getTime()) ? null : formatDateTime(date, { locale, year: 'numeric', month: 'numeric', day: 'numeric', hour: 'numeric', minute: 'numeric', second: 'numeric' });
}

/**
 * The dedicated view of an `autopilot_action` card (H1): the complete frozen
 * action — full prompt (skill body included for `run_skill`) or full message
 * and its destination, target employee, lane, source employee, triggering
 * event reference, rule name and full revision digest, decision deadline and
 * latest execution time. Nothing is truncated: long content scrolls. Hidden
 * and control characters are shown as visible codes. Approve stays disabled
 * until the complete content is in the DOM, and sends the review digest of
 * exactly the card that was rendered.
 */
function AutopilotActionApprovalView({
  approval,
  onApprove,
  onReject,
  decideError,
}: {
  approval: ApprovalItem;
  onApprove: (expectedDigest?: string, reachDigest?: string) => void;
  onReject: () => void;
  decideError?: unknown;
}) {
  const intl = useIntl();
  useCompanyTimeZone();
  const t = (id: string, values?: Record<string, string | number>) => intl.formatMessage({ id }, values);
  const card: AutopilotActionCard | null = useMemo(() => parseAutopilotAction(approval.payload), [approval.payload]);
  const tooLarge = useMemo(
    () => payloadBytes(approval.payload) > MAX_FROZEN_PAYLOAD_BYTES + PAYLOAD_SLACK_BYTES,
    [approval.payload],
  );
  const content = useMemo(() => (card ? visibleEscapes(card.content) : null), [card]);
  const digest = typeof approval.digest === 'string' && approval.digest !== '' ? approval.digest : null;
  const contentRef = useRef<HTMLPreElement>(null);
  // The digest of the card whose complete content is in the DOM right now.
  const [renderedDigest, setRenderedDigest] = useState<string | null>(null);
  useEffect(() => {
    const shown = contentRef.current?.textContent ?? null;
    setRenderedDigest(card && content && !tooLarge && digest && shown === content.text ? digest : null);
  }, [card, content, tooLarge, digest]);
  const canApprove = renderedDigest !== null && renderedDigest === digest;
  const blockedReason = !card
    ? 'approval.autopilot.unavailable'
    : tooLarge
      ? 'approval.autopilot.tooLarge'
      : !digest
        ? 'approval.autopilot.noDigest'
        : !canApprove
          ? 'approval.autopilot.notReady'
          : null;
  const contentLabel = card
    ? card.actionType === 'notify' || card.actionType === 'proactive_notify'
      ? 'approval.autopilot.content.notify'
      : `approval.autopilot.content.${card.actionType}`
    : null;
  const decideBy = localTime(approval.expires_at ?? null, intl.locale);
  const latest = localTime(card?.latestExecutionAt ?? null, intl.locale);
  const windowMinutes = Math.round((card?.executionWindowSecs ?? 900) / 60);

  return (
    <div className="flex h-full min-h-0 flex-1 flex-col">
      <div className="min-h-0 flex-1 space-y-4 overflow-y-auto pb-4" data-testid="autopilot-action-view">
        <Section title={t('approval.autopilot.title')}>
          <div className="space-y-2 rounded-lg bg-muted p-3">
            <p className="text-sm text-foreground">{t('approval.autopilot.intro')}</p>
          </div>
        </Section>

        {card && content && !tooLarge ? (
          <>
            <Section title={t('approval.autopilot.rule')}>
              <Row label={t('approval.autopilot.rule')}><Escaped value={card.ruleName} /></Row>
              <Row label={t('approval.autopilot.ruleRevision')}><Escaped value={card.ruleHash} mono /></Row>
              <Row label={t('approval.autopilot.event')}><Escaped value={card.event} mono /></Row>
              <Row label={t('approval.autopilot.eventRef')}><Escaped value={card.eventRef} mono /></Row>
              {card.sourceAgent && (
                <Row label={t('approval.autopilot.sourceAgent')}><Escaped value={card.sourceAgent} mono /></Row>
              )}
            </Section>

            <Section title={t('approval.autopilot.actionType')}>
              <Row label={t('approval.autopilot.actionType')}>
                <span>{t(`approval.autopilot.action.${card.actionType}`)}</span>
              </Row>
              {card.targetAgent !== undefined && (
                <Row label={t('approval.autopilot.targetAgent')}><Escaped value={card.targetAgent} mono /></Row>
              )}
              {card.skillName !== undefined && (
                <Row label={t('approval.autopilot.skill')}><Escaped value={card.skillName} mono /></Row>
              )}
              {card.lane && <Row label={t('approval.autopilot.lane')}><Escaped value={card.lane} mono /></Row>}
              {card.channel !== undefined && (
                <Row label={t('approval.autopilot.channel')}><Escaped value={card.channel} mono /></Row>
              )}
              {card.chatId !== undefined && (
                <Row label={t('approval.autopilot.chatId')}><Escaped value={card.chatId} mono /></Row>
              )}
            </Section>

            <Section title={contentLabel ? t(contentLabel) : ''}>
              <pre
                ref={contentRef}
                data-testid="autopilot-action-content"
                className="max-h-96 overflow-auto whitespace-pre-wrap break-words rounded-md bg-muted p-3 text-xs"
                tabIndex={0}
              >
                {content.text}
              </pre>
              <p className="text-xs text-muted-foreground">
                {t('approval.autopilot.contentLength', { count: Array.from(card.content).length })}
              </p>
              {content.escaped > 0 && (
                <p
                  role="alert"
                  data-testid="autopilot-action-escaped"
                  className="flex items-start gap-2 rounded-lg border border-warning/30 bg-warning/10 px-3 py-2 text-xs text-foreground"
                >
                  <AlertTriangle className="mt-0.5 size-3.5 shrink-0 text-warning" aria-hidden="true" />
                  {t('approval.autopilot.escaped', { count: content.escaped, example: '\\u{202E}' })}
                </p>
              )}
            </Section>

            <Section title={t('approval.autopilot.latestExecution')}>
              {decideBy && <Row label={t('approval.autopilot.decideBy')}>{decideBy}</Row>}
              {latest && (
                <Row label={t('approval.autopilot.latestExecution')}>
                  <span data-testid="autopilot-latest-execution">{latest}</span>
                </Row>
              )}
              <p className="pt-1 text-xs text-muted-foreground">
                {t('approval.autopilot.window', { minutes: windowMinutes })}
              </p>
            </Section>
          </>
        ) : null}

        {blockedReason && (
          <p
            role={blockedReason === 'approval.autopilot.notReady' ? undefined : 'alert'}
            data-testid="autopilot-action-blocked"
            className="rounded-lg border p-3 text-sm"
          >
            {t(blockedReason)}
          </p>
        )}

        {decideError != null && (
          <div
            role="alert"
            className="flex items-start gap-2 rounded-lg border border-destructive/40 bg-destructive/5 px-3 py-2 text-sm text-destructive"
          >
            <AlertTriangle className="mt-0.5 size-4 shrink-0" aria-hidden="true" />
            <div className="min-w-0 space-y-0.5">
              <p className="font-medium">{t('approval.decide.failed')}</p>
              <p className="whitespace-pre-wrap break-words">{formatErrorDetail(decideError) || formatError(decideError)}</p>
            </div>
          </div>
        )}
      </div>
      <div data-testid="approval-actions" className="z-10 flex shrink-0 items-center gap-2 border-t border-surface-border bg-surface py-3">
        <Button
          variant="brand"
          onClick={() => {
            if (canApprove && renderedDigest) onApprove(renderedDigest);
          }}
          disabled={!canApprove}
          className="flex-1"
        >
          {t('inbox.approval.approve')}
        </Button>
        <Button variant="destructive" onClick={onReject} className="flex-1">
          {t('inbox.approval.reject')}
        </Button>
      </div>
    </div>
  );
}

function DisconnectForgetFacts({ payload }: { payload: Record<string, unknown> | null }) {
  const intl = useIntl();
  const rows = Array.isArray(payload?.counts_by_agent) ? payload.counts_by_agent : [];
  return (
    <div className="space-y-3 rounded-lg border p-3" data-testid="disconnect-forget-counts">
      <p className="text-sm">{intl.formatMessage({ id: 'forget.approval.scope' })}</p>
      {rows.map((row, index) => {
        if (!row || typeof row !== 'object' || !('agent_id' in row) || typeof row.agent_id !== 'string') return null;
        const values = row as Record<string, unknown>;
        const count = (key: string) => typeof values[key] === 'number' ? String(values[key]) : '—';
        return (
          <div key={`${row.agent_id}-${index}`} className="space-y-1 border-t pt-2 text-sm">
            <p className="font-medium">{row.agent_id}</p>
            <p>{intl.formatMessage({ id: 'forget.approval.counts' }, {
              memories: count('memories'), facts: count('key_facts'), archives: count('archive'),
              unattributed: count('unattributed'), system: count('system_kept'),
            })}</p>
            <p>{intl.formatMessage({ id: 'forget.approval.retainedShared' }, { count: count('retained_shared') })}</p>
          </div>
        );
      })}
      <p className="text-xs text-muted-foreground">{intl.formatMessage({ id: 'forget.receipts.outOfScope' })}</p>
    </div>
  );
}

// ── skill_create approval view ──────────────────────────────

type DecidedState = { kind: 'approved'; installed: string; selfApproved: boolean } | { kind: 'rejected' } | null;

function SkillCreateApprovalView({
  approval,
  agentName,
  payload,
  onDecided,
}: {
  approval: ApprovalItem;
  agentName?: string;
  payload: SkillCreatePayload;
  onDecided?: (outcome?: 'approved' | 'denied') => void;
}) {
  const intl = useIntl();
  const t = (id: string) => intl.formatMessage({ id });

  const [rejecting, setRejecting] = useState(false);
  const [reason, setReason] = useState('');
  const [busy, setBusy] = useState(false);
  const [decided, setDecided] = useState<DecidedState>(null);
  // skill_create's base risk is always 'high' (installs and runs code the
  // agent wrote), yet its 同意 button used to call `decideApproval` straight
  // off the click — bypassing the confirmation the generic approval view
  // already gates high-risk decisions behind (phase4 audit C06/C11 Blocker).
  const [confirmOpen, setConfirmOpen] = useState(false);

  const sr = payload.safety_report;
  const risk = approvalRisk(approval.kind, approval.payload);

  const handleApprove = async () => {
    if (busy) return;
    setBusy(true);
    try {
      const res = await decideApproval(approval.id, true);
      const se = res.side_effect ?? {};
      const installed = se.installed_skill ?? payload.slug;
      const selfApproved = se.self_approved === true;
      setDecided({ kind: 'approved', installed, selfApproved });
      toast.success(intl.formatMessage({ id: 'inbox.skillCreate.installedToast' }, { name: installed }));
      onDecided?.('approved');
    } catch (e) {
      toast.error(intl.formatMessage({ id: 'toast.error.actionFailed' }, { message: formatError(e) }));
    } finally {
      setBusy(false);
    }
  };

  const handleReject = async () => {
    if (busy || !reason.trim()) return;
    setBusy(true);
    try {
      const res = await decideApproval(approval.id, false, reason.trim());
      const rejectedId = res.side_effect?.custom_skill_rejected ?? payload.custom_skill_id;
      setDecided({ kind: 'rejected' });
      toast.success(intl.formatMessage({ id: 'inbox.skillCreate.rejectedToast' }, { id: rejectedId }));
      onDecided?.('denied');
    } catch (e) {
      toast.error(intl.formatMessage({ id: 'toast.error.actionFailed' }, { message: formatError(e) }));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="flex h-full min-h-0 flex-1 flex-col">
      <div className="min-h-0 flex-1 space-y-4 overflow-y-auto pb-4">
      <div className="flex items-start gap-2">
        <p className="min-w-0 flex-1 text-sm text-foreground">{approval.summary}</p>
        <RiskBadge level={risk} label={t(`approval.risk.${risk}`)} />
      </div>

      {/* Human-facing fields (given for context; the review target is the SKILL.md) */}
      <Section title={t('inbox.skillCreate.fields')}>
        <Row label={t('skills.new.form.displayName')}>{payload.display_name}</Row>
        <Row label={t('skills.custom.slug')}>
          <Mono>{payload.slug}</Mono>
        </Row>
        {payload.description_human && (
          <Row label={t('skills.new.form.description')}>
            <span className="whitespace-pre-wrap text-sm">{payload.description_human}</span>
          </Row>
        )}
        <Row label={t('skills.new.form.timeSaved')}>
          {formatTimeSaved(intl, payload.time_saved_value, payload.time_saved_unit)}
        </Row>
        <Row label={t('skills.custom.builtBy')}>
          <span className="flex items-center gap-1.5">
            <ActorAvatar actorType="agent" size="xs" name={agentName ?? payload.built_by_agent} />
            <span className="truncate">{payload.built_by_agent || agentName || approval.agent_id}</span>
          </span>
        </Row>
        <Row label={t('skills.custom.createdBy')}>{payload.created_by_user || '—'}</Row>
      </Section>

      {/* Safety report */}
      <Section title={t('inbox.skillCreate.safety')}>
        <div className="space-y-2">
          <div className="flex items-center gap-2 px-0.5">
            {sr?.passed ? (
              <ShieldCheck className="size-4 text-success" />
            ) : (
              <ShieldAlert className="size-4 text-warning" />
            )}
            <span className="text-sm text-foreground">{t('inbox.skillCreate.risk')}</span>
            <Badge variant={sr?.passed ? 'secondary' : 'outline'} className="ml-auto">
              {sr?.risk_level ? t(`approval.risk.${['clean', 'low'].includes(sr.risk_level.toLowerCase()) ? 'low' : sr.risk_level.toLowerCase() === 'medium' ? 'medium' : 'high'}`) : '—'}
            </Badge>
          </div>
          {sr && sr.findings.length > 0 ? (
            <ul className="space-y-1 px-0.5">
              {sr.findings.map((f, i) => (
                <li key={i} className="text-xs text-muted-foreground">
                  <span className="font-medium text-foreground">{t(`skills.install.severity.${['critical', 'high', 'medium', 'low', 'warning', 'info'].includes(f.severity.toLowerCase()) ? f.severity.toLowerCase() : 'info'}`)}</span>
                  {f.line_number != null && <span className="text-muted-foreground/70"> (L{f.line_number})</span>}
                  <span className="block text-muted-foreground/80">{f.description}</span>
                </li>
              ))}
            </ul>
          ) : (
            <p className="px-0.5 text-xs text-muted-foreground">{t('inbox.skillCreate.noFindings')}</p>
          )}
          {sr?.sandbox_trial && !sr.sandbox_trial.ran && (
            <p className="px-0.5 text-xs text-muted-foreground">{t('inbox.skillCreate.sandboxSkipped')}</p>
          )}
        </div>
      </Section>

      {/* The artifact that installs on approve — reviewed verbatim */}
      <Section title={t('inbox.skillCreate.skillMd')}>
        <pre className="max-h-72 overflow-auto rounded-lg bg-muted p-2 text-xs leading-relaxed text-muted-foreground">
          {payload.skill_md}
        </pre>
      </Section>

      </div>
      <div data-testid="approval-actions" className="z-10 shrink-0 border-t border-surface-border bg-surface py-3">
      {/* Decision */}
      {decided ? (
        <div
          className={cn(
            'flex items-start gap-2 rounded-lg border p-3 text-sm',
            decided.kind === 'approved'
              ? 'border-success/40 bg-success/10 text-success'
              : 'border-destructive/40 bg-destructive/10 text-destructive',
          )}
        >
          {decided.kind === 'approved' ? (
            <>
              <CheckCircle2 className="mt-0.5 size-4 shrink-0" />
              <span>
                {intl.formatMessage({ id: 'inbox.skillCreate.approvedDone' }, { name: decided.installed })}
                {decided.selfApproved && ` · ${t('inbox.skillCreate.selfApproved')}`}
              </span>
            </>
          ) : (
            <>
              <XCircle className="mt-0.5 size-4 shrink-0" />
              <span>{t('inbox.skillCreate.rejectedDone')}</span>
            </>
          )}
        </div>
      ) : rejecting ? (
        <div className="space-y-2">
          <Textarea
            className="h-20 resize-y"
            value={reason}
            onChange={(e) => setReason(e.target.value)}
            placeholder={t('inbox.skillCreate.reasonPlaceholder')}
            autoFocus
          />
          <div className="flex items-center gap-2">
            <Button variant="destructive" onClick={handleReject} disabled={busy || !reason.trim()} className="flex-1">
              {t('inbox.skillCreate.confirmReject')}
            </Button>
            <Button variant="ghost" onClick={() => setRejecting(false)} disabled={busy}>
              {t('common.cancel')}
            </Button>
          </div>
        </div>
      ) : (
        <div className="flex items-center gap-2">
          <Button variant="brand" onClick={() => setConfirmOpen(true)} disabled={busy} className="flex-1">
            {t('inbox.skillCreate.approve')}
          </Button>
          <Button variant="destructive" onClick={() => setRejecting(true)} disabled={busy} className="flex-1">
            {t('inbox.skillCreate.reject')}
          </Button>
        </div>
      )}

      </div>
      <ConfirmDialog
        open={confirmOpen}
        onClose={() => setConfirmOpen(false)}
        onConfirm={() => { setConfirmOpen(false); void handleApprove(); }}
        title={t('inbox.skillCreate.approve')}
        message={intl.formatMessage(
          { id: 'confirm.inbox.skillCreateApprove.message' },
          { name: payload.display_name || payload.slug },
        )}
        confirmLabel={t('inbox.skillCreate.approve')}
        busy={busy}
      />
    </div>
  );
}
