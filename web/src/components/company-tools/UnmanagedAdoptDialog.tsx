import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { AlertTriangle, CheckCircle2, Loader2, RefreshCw, ShieldAlert, ShieldCheck } from 'lucide-react';
import {
  api,
  type CompanyToolsAdoptBatchResult,
  type CompanyToolsScanUnmanagedResult,
  type UnmanagedMcpGroup,
  type UnmanagedMcpVariant,
} from '@/lib/api';
import { isAdminRevokedError, subscribeAdminRevocation } from '@/lib/company-tools-admin-guard';
import { formatError } from '@/lib/toast';
import type { AgentLite } from '@/components/mcp/AgentSelect';
import {
  Badge,
  Button,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
} from '@/components/mds';

const POLICY_REASON_KEYS = new Set([
  'not_registered',
  'disabled',
  'not_assigned',
  'fingerprint',
  'registry_unreadable',
]);

function groupKey(group: Pick<UnmanagedMcpGroup, 'server' | 'kind'>): string {
  return `${group.server}::${group.kind}`;
}

function variantKey(group: Pick<UnmanagedMcpGroup, 'server' | 'kind'>, variantId: string): string {
  return `${groupKey(group)}::${variantId}`;
}

export function UnmanagedAdoptDialog({
  agents,
  onClose,
  onAdopted,
}: {
  agents: ReadonlyArray<AgentLite>;
  onClose: () => void;
  onAdopted: () => Promise<void>;
}) {
  const intl = useIntl();
  const t = (key: string, values?: Record<string, string | number>) =>
    intl.formatMessage({ id: `companyTools.${key}` }, values);

  const [scan, setScan] = useState<CompanyToolsScanUnmanagedResult | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [revoked, setRevoked] = useState(false);

  // Active group + variant selection for batch adoption (keyed by server::kind).
  const [selectedGroupKey, setSelectedGroupKey] = useState<string | null>(null);
  const [selectedVariantId, setSelectedVariantId] = useState<string | null>(null);
  const [selectedAgentIds, setSelectedAgentIds] = useState<string[]>([]);
  const [displayName, setDisplayName] = useState('');
  const [mode, setMode] = useState<'adopt_exact' | 'unify_from_agent'>('adopt_exact');
  const [sourceAgentId, setSourceAgentId] = useState<string>('');
  const [overwriteConfirmed, setOverwriteConfirmed] = useState(false);
  const [enableIfDisabled, setEnableIfDisabled] = useState(false);
  const [riskConfirmed, setRiskConfirmed] = useState(false);
  const [expandedVariants, setExpandedVariants] = useState<Record<string, boolean>>({});
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<CompanyToolsAdoptBatchResult | null>(null);

  const reqRef = useRef(0);

  const clearLocalState = useCallback(() => {
    reqRef.current += 1;
    setScan(null);
    setSelectedGroupKey(null);
    setSelectedVariantId(null);
    setSelectedAgentIds([]);
    setDisplayName('');
    setMode('adopt_exact');
    setSourceAgentId('');
    setOverwriteConfirmed(false);
    setEnableIfDisabled(false);
    setRiskConfirmed(false);
    setResult(null);
    setRevoked(true);
  }, []);

  useEffect(() => subscribeAdminRevocation(clearLocalState), [clearLocalState]);

  const agentLabel = useCallback(
    (id: string) => agents.find((a) => a.name === id)?.display_name || id,
    [agents],
  );

  const runScan = useCallback(async () => {
    const id = ++reqRef.current;
    setLoading(true);
    setError(null);
    setResult(null);
    setRiskConfirmed(false);
    setOverwriteConfirmed(false);
    setEnableIfDisabled(false);
    try {
      const res = await api.companyTools.scanUnmanaged();
      if (id !== reqRef.current) return;
      setScan(res);
      const firstAdoptableGroup = res.groups.find((g) => g.variants.some((v) => v.adoptable && v.scan.passed));
      if (firstAdoptableGroup) {
        const firstVariant = firstAdoptableGroup.variants.find((v) => v.adoptable && v.scan.passed)!;
        setSelectedGroupKey(groupKey(firstAdoptableGroup));
        setSelectedVariantId(firstVariant.variant_id);
        setSelectedAgentIds(firstVariant.agents.map((a) => a.agent_id));
        setSourceAgentId(firstVariant.agents[0]?.agent_id ?? '');
        setMode('adopt_exact');
      } else {
        setSelectedGroupKey(null);
        setSelectedVariantId(null);
        setSelectedAgentIds([]);
        setSourceAgentId('');
      }
    } catch (e) {
      if (id !== reqRef.current) return;
      if (isAdminRevokedError(e)) {
        clearLocalState();
      }
      setError(formatError(e));
    } finally {
      if (id === reqRef.current) setLoading(false);
    }
  }, [clearLocalState]);

  useEffect(() => {
    void runScan();
    return () => {
      reqRef.current += 1;
    };
  }, [runScan]);

  const activeGroup: UnmanagedMcpGroup | null = useMemo(
    () => scan?.groups.find((g) => groupKey(g) === selectedGroupKey) ?? null,
    [scan, selectedGroupKey],
  );

  const activeVariant: UnmanagedMcpVariant | null = useMemo(
    () => activeGroup?.variants.find((v) => v.variant_id === selectedVariantId) ?? null,
    [activeGroup, selectedVariantId],
  );

  // WYSIWYG: under unify_from_agent, preview the command of sourceAgentId's variant.
  const effectiveVariant: UnmanagedMcpVariant | null = useMemo(() => {
    if (!activeGroup) return null;
    if (mode === 'unify_from_agent' && sourceAgentId) {
      const sourceVariant = activeGroup.variants.find(
        (v) => v.adoptable && v.scan.passed && v.agents.some((a) => a.agent_id === sourceAgentId),
      );
      if (sourceVariant) return sourceVariant;
    }
    return activeVariant;
  }, [activeGroup, activeVariant, mode, sourceAgentId]);

  // All agents eligible for selection under the current mode.
  const selectableAgents = useMemo(() => {
    if (!activeGroup) return [];
    if (mode === 'unify_from_agent' && activeGroup.has_divergence) {
      return activeGroup.variants
        .filter((v) => v.adoptable && v.scan.passed)
        .flatMap((v) => v.agents);
    }
    if (!activeVariant || !activeVariant.adoptable || !activeVariant.scan.passed) return [];
    return activeVariant.agents;
  }, [activeGroup, activeVariant, mode]);

  const selectVariant = (group: UnmanagedMcpGroup, variant: UnmanagedMcpVariant) => {
    if (!variant.adoptable || !variant.scan.passed) return;
    setSelectedGroupKey(groupKey(group));
    setSelectedVariantId(variant.variant_id);
    setSelectedAgentIds(variant.agents.map((a) => a.agent_id));
    setSourceAgentId(variant.agents[0]?.agent_id ?? '');
    setMode('adopt_exact');
    setOverwriteConfirmed(false);
    setEnableIfDisabled(false);
    setRiskConfirmed(false);
    setResult(null);
    setError(null);
  };

  const toggleAgent = (group: UnmanagedMcpGroup, variant: UnmanagedMcpVariant, agentId: string) => {
    if (!variant.adoptable || !variant.scan.passed) return;
    const gKey = groupKey(group);
    if (selectedGroupKey !== gKey || (mode === 'adopt_exact' && selectedVariantId !== variant.variant_id)) {
      setSelectedGroupKey(gKey);
      setSelectedVariantId(variant.variant_id);
      setSelectedAgentIds([agentId]);
      setSourceAgentId(agentId);
      setMode('adopt_exact');
      setOverwriteConfirmed(false);
      setEnableIfDisabled(false);
      setRiskConfirmed(false);
      setResult(null);
      return;
    }
    if (mode === 'unify_from_agent' && agentId === sourceAgentId) {
      return;
    }
    setSelectedAgentIds((prev) =>
      prev.includes(agentId) ? prev.filter((id) => id !== agentId) : [...prev, agentId],
    );
    setRiskConfirmed(false);
  };

  const selectedTargets = useMemo(() => {
    const byId = new Map(selectableAgents.map((a) => [a.agent_id, a]));
    return selectedAgentIds
      .map((id) => byId.get(id))
      .filter((entry): entry is NonNullable<typeof entry> => Boolean(entry))
      .map((entry) => ({
        agent_id: entry.agent_id,
        raw_entry_sha256: entry.raw_entry_sha256,
      }));
  }, [selectableAgents, selectedAgentIds]);

  const hasDivergentTargets = Boolean(
    activeGroup?.has_divergence
    && mode === 'unify_from_agent'
    && selectedTargets.length > 0,
  );

  const hasDisabledTargets = useMemo(() => {
    const byId = new Map(selectableAgents.map((a) => [a.agent_id, a]));
    const anySelectedDisabled = selectedAgentIds.some((id) => byId.get(id)?.reason === 'disabled');
    const variantDisabled = Boolean(effectiveVariant?.block_reasons.includes('disabled'));
    return anySelectedDisabled || variantDisabled;
  }, [selectableAgents, selectedAgentIds, effectiveVariant]);

  const sourceIncludedInTargets = Boolean(
    sourceAgentId.trim().length > 0
    && selectedAgentIds.includes(sourceAgentId)
    && selectedTargets.some((target) => target.agent_id === sourceAgentId),
  );

  const canSubmit = Boolean(
    !revoked
    && !busy
    && scan?.registry_state === 'ok'
    && activeGroup
    && effectiveVariant
    && effectiveVariant.adoptable
    && effectiveVariant.scan.passed
    && selectedTargets.length > 0
    && riskConfirmed
    && (!hasDisabledTargets || enableIfDisabled)
    && (!hasDivergentTargets || (sourceIncludedInTargets && overwriteConfirmed)),
  );

  const submitAdopt = async () => {
    if (!canSubmit || !activeGroup) return;
    setBusy(true);
    setError(null);
    setResult(null);
    try {
      const response = await api.companyTools.adoptBatch({
        server: activeGroup.server,
        ...(displayName.trim() ? { display_name: displayName.trim() } : {}),
        confirmed: true,
        mode,
        targets: selectedTargets,
        source_agent_id: mode === 'unify_from_agent' ? sourceAgentId : null,
        overwrite_divergent_confirmed: hasDivergentTargets ? overwriteConfirmed : false,
        ...(hasDisabledTargets && enableIfDisabled ? { enable_if_disabled: true } : {}),
      });
      setResult(response);
      setRiskConfirmed(false);
      setEnableIfDisabled(false);
      await onAdopted();
      if (response.failed.length === 0) {
        const refreshed = await api.companyTools.scanUnmanaged();
        setScan(refreshed);
        const nextGroup = refreshed.groups.find((g) => g.variants.some((v) => v.adoptable && v.scan.passed));
        if (nextGroup) {
          const nextVariant = nextGroup.variants.find((v) => v.adoptable && v.scan.passed)!;
          setSelectedGroupKey(groupKey(nextGroup));
          setSelectedVariantId(nextVariant.variant_id);
          setSelectedAgentIds(nextVariant.agents.map((a) => a.agent_id));
          setSourceAgentId(nextVariant.agents[0]?.agent_id ?? '');
          setMode('adopt_exact');
        } else {
          setSelectedGroupKey(null);
          setSelectedVariantId(null);
          setSelectedAgentIds([]);
          setSourceAgentId('');
        }
      }
    } catch (e) {
      if (isAdminRevokedError(e)) {
        clearLocalState();
      }
      setError(formatError(e));
    } finally {
      setBusy(false);
    }
  };

  const reasonLabel = (reason: string) =>
    POLICY_REASON_KEYS.has(reason) ? t(`policyReason.${reason}`) : reason;

  return (
    <Dialog open onOpenChange={(open) => { if (!open && !busy) onClose(); }}>
      <DialogContent className="max-h-[90dvh] overflow-y-auto sm:max-w-3xl" showClose={false}>
        <DialogHeader>
          <DialogTitle>{t('unmanaged.dialogTitle')}</DialogTitle>
          <DialogDescription>{t('unmanaged.dialogDesc')}</DialogDescription>
        </DialogHeader>

        {revoked && (
          <div role="alert" className="rounded-lg border border-destructive/30 bg-destructive/5 p-3 text-sm text-destructive">
            {t('adminRevoked')}
          </div>
        )}

        {error && !revoked && (
          <div role="alert" className="rounded-lg border border-destructive/30 bg-destructive/5 p-3 text-sm text-destructive">
            {error}
          </div>
        )}

        {loading && !revoked && (
          <div role="status" className="flex items-center gap-2 py-6 text-sm text-muted-foreground">
            <Loader2 className="size-4 animate-spin motion-reduce:animate-none" />
            {t('unmanaged.scanning')}
          </div>
        )}

        {!loading && !revoked && scan && (
          <div className="space-y-4">
            {scan.registry_state !== 'ok' && (
              <div role="alert" className="flex items-start gap-2 rounded-lg border border-destructive/30 bg-destructive/5 p-3 text-sm text-destructive">
                <AlertTriangle className="mt-0.5 size-4 shrink-0" />
                <span>{t(`registry.${scan.registry_state}`)}</span>
              </div>
            )}

            <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-surface-border bg-surface-hover/50 px-3 py-2 text-xs text-muted-foreground">
              <span>
                {t('unmanaged.summaryLine', {
                  servers: scan.summary.distinct_servers,
                  agents: scan.summary.affected_agents,
                  instances: scan.summary.blocked_instances,
                })}
              </span>
              <Button variant="outline" size="xs" disabled={busy || loading} onClick={() => void runScan()}>
                <RefreshCw />
                {t('unmanaged.rescan')}
              </Button>
            </div>

            {scan.groups.length === 0 ? (
              <div role="status" className="rounded-lg border border-dashed border-surface-border p-6 text-center text-sm text-muted-foreground">
                {t('unmanaged.empty')}
              </div>
            ) : (
              <div className="space-y-3">
                {scan.groups.map((group) => {
                  const gKey = groupKey(group);
                  return (
                  <section
                    key={gKey}
                    className="space-y-3 rounded-xl border border-surface-border bg-surface p-4"
                  >
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="flex flex-wrap items-center gap-2">
                        <h3 className="font-mono text-sm font-semibold text-foreground">{group.server}</h3>
                        <Badge variant="secondary">{group.kind}</Badge>
                        {group.already_registered && (
                          <Badge variant="secondary">{t('unmanaged.alreadyRegistered')}</Badge>
                        )}
                        {group.has_divergence && (
                          <Badge variant="secondary" className="bg-amber-500/10 text-amber-800 dark:text-amber-300">
                            {t('unmanaged.divergenceBadge')}
                          </Badge>
                        )}
                      </div>
                    </div>

                    {group.has_divergence && (
                      <p className="rounded-lg border border-warning/30 bg-warning/5 p-2.5 text-xs text-foreground">
                        {t('unmanaged.divergenceWarning')}
                      </p>
                    )}

                    <div className="space-y-2.5">
                      {group.variants.map((variant) => {
                        const vKey = variantKey(group, variant.variant_id);
                        const isBlockedByScan = !variant.adoptable || !variant.scan.passed;
                        const isSelectedVariant =
                          selectedGroupKey === gKey && selectedVariantId === variant.variant_id;
                        const isExpanded = Boolean(expandedVariants[vKey]) || variant.agents.length <= 5;
                        const commandLine = [variant.command_display, ...variant.args_preview].join(' ').trim();
                        const envEntries = Object.entries(variant.env_status);
                        const selectedInVariant = variant.agents.filter((a) =>
                          selectedGroupKey === gKey && selectedAgentIds.includes(a.agent_id),
                        ).length;

                        return (
                          <div
                            key={variant.variant_id}
                            className={`space-y-2.5 rounded-lg border p-3 ${
                              isSelectedVariant
                                ? 'border-brand bg-brand/5'
                                : 'border-surface-border bg-surface'
                            }`}
                          >
                            <div className="flex flex-wrap items-start justify-between gap-2">
                              <div className="min-w-0 flex-1 space-y-1">
                                <div className="flex flex-wrap items-center gap-2">
                                  <code className="break-all rounded bg-muted px-1.5 py-0.5 font-mono text-xs text-foreground">
                                    {commandLine}
                                  </code>
                                  {variant.scan.passed && variant.adoptable ? (
                                    <Badge
                                      variant="secondary"
                                      className="bg-emerald-500/10 text-emerald-700 dark:text-emerald-400"
                                    >
                                      <ShieldCheck className="mr-1 size-3" />
                                      {t('unmanaged.scanPassed', { level: variant.scan.risk_level })}
                                    </Badge>
                                  ) : (
                                    <Badge
                                      variant="secondary"
                                      className="bg-destructive/10 text-destructive"
                                    >
                                      <ShieldAlert className="mr-1 size-3" />
                                      {t('unmanaged.scanBlocked', { level: variant.scan.risk_level })}
                                    </Badge>
                                  )}
                                </div>

                                <div className="flex flex-wrap items-center gap-1.5 text-xs text-muted-foreground">
                                  <span>{t('unmanaged.affectedCount', { count: variant.agents.length })}</span>
                                  {variant.block_reasons.map((reason) => (
                                    <Badge key={reason} variant="secondary" className="text-[11px]">
                                      {reasonLabel(reason)}
                                    </Badge>
                                  ))}
                                </div>

                                {envEntries.length > 0 && (
                                  <div className="flex flex-wrap items-center gap-1.5 text-xs text-muted-foreground">
                                    <span>{t('unmanaged.envMaskedLabel')}:</span>
                                    {envEntries.map(([envKey, envState]) => (
                                      <code
                                        key={envKey}
                                        className="rounded bg-muted px-1.5 py-0.5 font-mono text-[11px]"
                                      >
                                        {envKey}=[{t(`unmanaged.envState.${envState}`)}]
                                      </code>
                                    ))}
                                  </div>
                                )}

                                {variant.scan.findings.length > 0 && (
                                  <ul className="list-disc space-y-0.5 pl-4 text-xs text-destructive">
                                    {variant.scan.findings.map((finding, idx) => (
                                      <li key={`${finding.rule ?? 'finding'}-${idx}`}>
                                        [{finding.severity}] {finding.message}
                                      </li>
                                    ))}
                                  </ul>
                                )}
                              </div>

                              <Button
                                variant={isSelectedVariant ? 'brandSubtle' : 'outline'}
                                size="xs"
                                disabled={isBlockedByScan || busy}
                                onClick={() => selectVariant(group, variant)}
                              >
                                {isSelectedVariant
                                  ? t('unmanaged.selectedCount', { count: selectedInVariant })
                                  : t('unmanaged.selectGroup')}
                              </Button>
                            </div>

                            <div className="space-y-1.5 border-t border-surface-border pt-2">
                              <div className="flex items-center justify-between text-xs text-muted-foreground">
                                <span>{t('unmanaged.agentListLabel')}</span>
                                {variant.agents.length > 5 && (
                                  <button
                                    type="button"
                                    className="underline hover:text-foreground"
                                    onClick={() =>
                                      setExpandedVariants((prev) => ({ ...prev, [vKey]: !prev[vKey] }))
                                    }
                                  >
                                    {isExpanded ? t('unmanaged.collapseAgents') : t('unmanaged.expandAgents', { count: variant.agents.length })}
                                  </button>
                                )}
                              </div>

                              {isExpanded && (
                                <div className="grid max-h-40 gap-1 overflow-y-auto sm:grid-cols-2">
                                  {variant.agents.map((entry) => {
                                    const isLockedSource =
                                      selectedGroupKey === gKey
                                      && mode === 'unify_from_agent'
                                      && entry.agent_id === sourceAgentId;
                                    const checked =
                                      isLockedSource
                                      || (
                                        selectedGroupKey === gKey
                                        && (mode === 'unify_from_agent' || selectedVariantId === variant.variant_id)
                                        && selectedAgentIds.includes(entry.agent_id)
                                      );
                                    return (
                                      <label
                                        key={entry.agent_id}
                                        className="flex min-h-9 cursor-pointer items-center gap-2 rounded px-2 py-1 text-xs hover:bg-surface-hover"
                                      >
                                        <input
                                          type="checkbox"
                                          checked={checked}
                                          disabled={isBlockedByScan || busy || isLockedSource}
                                          onChange={() => toggleAgent(group, variant, entry.agent_id)}
                                        />
                                        <span className="truncate font-medium text-foreground">
                                          {agentLabel(entry.agent_id)}
                                        </span>
                                        <span className="truncate text-[11px] text-muted-foreground">
                                          ({reasonLabel(entry.reason)})
                                        </span>
                                        {isLockedSource && (
                                          <Badge variant="secondary" className="text-[10px]">
                                            {t('unmanaged.sourceAgentBadge')}
                                          </Badge>
                                        )}
                                      </label>
                                    );
                                  })}
                                </div>
                              )}
                            </div>
                          </div>
                        );
                      })}
                    </div>
                  </section>
                  );
                })}
              </div>
            )}

            {scan.unreadable_files.length > 0 && (
              <div className="rounded-lg border border-warning/30 bg-warning/5 p-3 text-xs">
                <p className="font-medium text-foreground">{t('unmanaged.unreadableTitle')}</p>
                <ul className="mt-1 list-disc pl-4 text-muted-foreground">
                  {scan.unreadable_files.map((item) => (
                    <li key={item.agent_id}>
                      {agentLabel(item.agent_id)}: {item.reason}
                    </li>
                  ))}
                </ul>
              </div>
            )}

            {activeGroup && effectiveVariant && effectiveVariant.adoptable && effectiveVariant.scan.passed && (
              <div className="space-y-3 rounded-xl border border-warning/40 bg-warning/5 p-4">
                <h4 className="text-sm font-semibold text-foreground">{t('unmanaged.confirmSectionTitle')}</h4>

                <div className="space-y-1.5">
                  <label htmlFor="unmanaged-display-name" className="text-xs font-medium text-muted-foreground">
                    {t('customLocal.displayNameLabel')}
                  </label>
                  <Input
                    id="unmanaged-display-name"
                    value={displayName}
                    disabled={busy}
                    placeholder={activeGroup.server}
                    onChange={(e) => setDisplayName(e.target.value)}
                  />
                </div>

                {activeGroup.has_divergence && (
                  <div className="space-y-2 rounded-lg border border-surface-border bg-surface p-3 text-xs">
                    <p className="font-medium text-foreground">{t('unmanaged.modeLabel')}</p>
                    <label className="flex items-center gap-2">
                      <input
                        type="radio"
                        name="adopt-mode"
                        checked={mode === 'adopt_exact'}
                        disabled={busy}
                        onChange={() => {
                          setMode('adopt_exact');
                          if (activeVariant) {
                            setSelectedAgentIds(activeVariant.agents.map((a) => a.agent_id));
                          }
                          setOverwriteConfirmed(false);
                          setRiskConfirmed(false);
                        }}
                      />
                      {t('unmanaged.modeExact')}
                    </label>
                    <label className="flex items-center gap-2">
                      <input
                        type="radio"
                        name="adopt-mode"
                        checked={mode === 'unify_from_agent'}
                        disabled={busy}
                        onChange={() => {
                          const nextSource = activeVariant?.agents[0]?.agent_id
                            ?? activeGroup.variants.find((v) => v.adoptable && v.scan.passed)?.agents[0]?.agent_id
                            ?? '';
                          setMode('unify_from_agent');
                          setSourceAgentId(nextSource);
                          if (nextSource) {
                            setSelectedAgentIds((prev) => (prev.includes(nextSource) ? prev : [...prev, nextSource]));
                          }
                          setOverwriteConfirmed(false);
                          setRiskConfirmed(false);
                        }}
                      />
                      {t('unmanaged.modeUnify')}
                    </label>
                    {mode === 'unify_from_agent' && (
                      <div className="space-y-2 pt-1">
                        <label className="block">
                          <span className="text-muted-foreground">{t('unmanaged.sourceAgentLabel')}</span>
                          <select
                            aria-label={t('unmanaged.sourceAgentLabel')}
                            value={sourceAgentId}
                            disabled={busy}
                            onChange={(e) => {
                              const nextSource = e.target.value;
                              setSourceAgentId(nextSource);
                              if (nextSource) {
                                setSelectedAgentIds((prev) =>
                                  prev.includes(nextSource) ? prev : [...prev, nextSource],
                                );
                              }
                              setRiskConfirmed(false);
                            }}
                            className="mt-1 w-full rounded-md border border-surface-border bg-surface px-2 py-1.5 text-xs text-foreground"
                          >
                            {selectableAgents.map((entry) => (
                              <option key={entry.agent_id} value={entry.agent_id}>
                                {agentLabel(entry.agent_id)}
                              </option>
                            ))}
                          </select>
                        </label>
                        <p className="text-[11px] text-muted-foreground">{t('unmanaged.sourceAgentIncludedHint')}</p>
                        <label className="flex items-start gap-2">
                          <input
                            type="checkbox"
                            checked={overwriteConfirmed}
                            disabled={busy}
                            onChange={(e) => setOverwriteConfirmed(e.target.checked)}
                          />
                          <span>{t('unmanaged.overwriteDivergentConfirm')}</span>
                        </label>
                      </div>
                    )}
                  </div>
                )}

                {hasDisabledTargets && (
                  <div className="space-y-1.5 rounded-lg border border-warning/40 bg-surface p-3 text-xs">
                    <p className="text-muted-foreground">{t('unmanaged.enableDisabledNotice')}</p>
                    <label className="flex items-start gap-2 font-medium text-foreground">
                      <input
                        type="checkbox"
                        checked={enableIfDisabled}
                        disabled={busy}
                        onChange={(e) => setEnableIfDisabled(e.target.checked)}
                      />
                      <span>{t('unmanaged.enableDisabledConfirm')}</span>
                    </label>
                  </div>
                )}

                <div className="space-y-1 text-xs text-foreground">
                  <p>
                    <span className="font-medium">{t('unmanaged.previewCommand')}: </span>
                    <code className="break-all font-mono">
                      {[effectiveVariant.command_display, ...effectiveVariant.args_preview].join(' ').trim()}
                    </code>
                  </p>
                  <p>
                    <span className="font-medium">{t('unmanaged.previewTargets')}: </span>
                    <span>
                      {selectedTargets.length > 0
                        ? selectedTargets.map((target) => agentLabel(target.agent_id)).join(', ')
                        : t('unmanaged.noneSelected')}
                    </span>
                  </p>
                  <p className="text-muted-foreground">{t('unmanaged.securityNotice')}</p>
                </div>

                <label className="flex min-h-11 cursor-pointer items-start gap-2.5 text-xs font-medium text-foreground">
                  <input
                    type="checkbox"
                    checked={riskConfirmed}
                    disabled={busy || selectedTargets.length === 0}
                    onChange={(e) => setRiskConfirmed(e.target.checked)}
                  />
                  <span>{t('unmanaged.confirmCheckbox')}</span>
                </label>
              </div>
            )}

            {result && (
              <div role="status" className="space-y-2 rounded-lg border border-surface-border bg-surface p-3 text-xs">
                <div className="flex items-center gap-2 font-medium text-foreground">
                  <CheckCircle2 className="size-4 text-success" />
                  <span>
                    {t('unmanaged.resultSummary', {
                      server: result.server,
                      succeeded: result.succeeded.length,
                      failed: result.failed.length,
                    })}
                  </span>
                </div>
                {result.failed.length > 0 && (
                  <ul className="list-disc space-y-1 pl-4 text-destructive">
                    {result.failed.map((item) => (
                      <li key={item.agent_id}>
                        {agentLabel(item.agent_id)} ({item.code}): {item.message}
                      </li>
                    ))}
                  </ul>
                )}
              </div>
            )}
          </div>
        )}

        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={onClose}>
            {t('close')}
          </Button>
          <Button disabled={!canSubmit} onClick={() => void submitAdopt()}>
            {busy ? t('saving') : t('unmanaged.approveButton', { count: selectedTargets.length })}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
