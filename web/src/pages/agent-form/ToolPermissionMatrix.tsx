import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useIntl } from 'react-intl';
import { AlertTriangle, ChevronRight, Lock, Search } from 'lucide-react';
import { api, type ActionRule, type BuiltinToolEntry, type ThirdPartyPermissionRows, type ThirdPartyPermissionRow } from '@/lib/api';
import {
  applyThirdPartyMode,
  rowState as thirdRowState,
  blockServer,
  parsePermissionRows,
  type ThirdPartyTool,
} from './thirdPartyPermissionModel';
import { ThreeStateToggle, type PermissionMode } from './ThreeStateToggle';
import { cn } from '@/lib/utils';
import {
  Badge,
  Button,
  Checkbox,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/mds';
import { fetchCatalog } from '@/components/shared/ToolCatalogPicker';
import { inputClass } from '@/components/shared/controlClass';
import {
  changedLists,
  computeNextLists,
  rowState,
  summarize,
  visibleTools,
  type Desired,
  type NextLists,
  type ToolLists,
} from './toolPermissionModel';

/** Groups expanded on first paint (the rest start collapsed; a search expands all). */
const INITIAL_OPEN_GROUPS = 3;

interface ToolPermissionMatrixProps {
  agentId?: string;
  agentName: string;
  allowedTools: ReadonlyArray<string>;
  deniedTools: ReadonlyArray<string>;
  approvalRequiredTools: ReadonlyArray<string>;
  actionRules?: ReadonlyArray<ActionRule>;
  /** Whether the agent runs inside the isolated task sandbox (`[container] sandbox_enabled`). */
  sandboxEnabled?: boolean;
  thirdPartyRefreshKey?: number;
  /** Only an admin may change anything; everyone else gets the read-only view. */
  isAdmin: boolean;
  /** Receives ONLY the lists that changed, as the `capabilities` payload keys. */
  onApply: (next: Partial<NextLists> & { action_rules?: ActionRule[] }) => void;
}

/**
 * Tool permission matrix with one row per catalog tool and a connected 3-state
 * segmented control (Allow / Ask / Block). Mapping rules live in
 * `toolPermissionModel.ts` and `thirdPartyPermissionModel.ts`. Edits stay in a
 * local draft until confirmed in the dialog.
 */
export function ToolPermissionMatrix({
  agentId,
  agentName,
  allowedTools,
  deniedTools,
  approvalRequiredTools,
  actionRules,
  sandboxEnabled = false,
  thirdPartyRefreshKey = 0,
  isAdmin,
  onApply,
}: ToolPermissionMatrixProps) {
  const intl = useIntl();
  const t = (id: string, values?: Record<string, string | number>) => intl.formatMessage({ id }, values);

  const [tools, setTools] = useState<BuiltinToolEntry[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [reloadKey, setReloadKey] = useState(0);
  const [query, setQuery] = useState('');
  const [closedGroups, setClosedGroups] = useState<Set<string>>(new Set());
  const [openedGroups, setOpenedGroups] = useState<Set<string>>(new Set());
  // Draft: only the fields the operator touched, keyed by qualified name.
  const [draft, setDraft] = useState<Map<string, Partial<Desired>>>(new Map());
  const [confirmOpen, setConfirmOpen] = useState(false);

  const requestEpoch = useRef(0);
  const [third, setThird] = useState<ThirdPartyPermissionRows | null>(null);
  const [thirdError, setThirdError] = useState(false);
  const [refreshing, setRefreshing] = useState<string | null>(null);
  const [ruleEdits, setRuleEdits] = useState<Array<{ row: ThirdPartyPermissionRow; mode: PermissionMode } | { server: string }>>([]);

  useEffect(() => {
    setRuleEdits([]);
  }, [isAdmin, agentId, reloadKey]);

  useEffect(() => {
    let alive = true;
    requestEpoch.current++;
    setRefreshing(null);
    setThird(null);
    setThirdError(false);
    if (isAdmin && agentId) {
      void (async () => {
        try {
          const data = parsePermissionRows(await api.tools.thirdPartyRows(agentId));
          if (alive) setThird(data);
        } catch { if (alive) setThirdError(true); }
      })();
    }
    return () => { alive = false; requestEpoch.current++; };
  }, [isAdmin, agentId, reloadKey, thirdPartyRefreshKey]);

  const asModel = (row: ThirdPartyPermissionRow): ThirdPartyTool => ({
    tool: `mcp__${row.server}__${row.tool}`,
    effect: row.effect ?? 'admin',
    defaultPolicy: row.default_policy ?? 'ask_all',
    companyBlock: row.reason === 'company_disabled' || row.reason === 'company_unreadable' || row.reason === 'fingerprint'
      ? row.reason : undefined,
  });
  // Replay edits against current form rules, so advanced edits cannot be overwritten
  // by an obsolete table draft. Every write goes through the shared model.
  let nextRules: readonly unknown[] = actionRules ?? [];
  if (isAdmin && third) for (const edit of ruleEdits) {
    if ('server' in edit) {
      const row = third.rows.find((r) => r.server === edit.server && r.placeholder);
      if (row && !asModel(row).companyBlock) nextRules = blockServer(edit.server, nextRules as ActionRule[]);
    } else {
      const row = third.rows.find((r) => r.server === edit.row.server && r.tool === edit.row.tool);
      if (!row) continue;
      nextRules = applyThirdPartyMode(
        asModel(row),
        nextRules,
        { editableUse: row.editable_use, editableAsk: row.editable_ask },
        edit.mode,
      ).rules;
    }
  }
  const rulesChanged = JSON.stringify(nextRules) !== JSON.stringify(actionRules ?? []);
  const thirdChanges = third?.rows.filter((row) => {
    if (row.placeholder) return ruleEdits.some((e) => 'server' in e && e.server === row.server) && rulesChanged;
    return thirdRowState(asModel(row), nextRules).decision !== thirdRowState(asModel(row), actionRules ?? []).decision;
  }) ?? [];
  const refresh = async (server: string) => {
    if (!isAdmin || !agentId || refreshing) return;
    const epoch = requestEpoch.current;
    setRefreshing(server);
    setThirdError(false);
    try {
      await api.tools.refreshThirdPartyTools(agentId, server);
      const data = parsePermissionRows(await api.tools.thirdPartyRows(agentId));
      if (epoch === requestEpoch.current) setThird(data);
    } catch {
      if (epoch === requestEpoch.current) {
        setThird(null);
        setRuleEdits([]);
        setThirdError(true);
      }
    }
    finally { if (epoch === requestEpoch.current) setRefreshing(null); }
  };

  useEffect(() => {
    let alive = true;
    setError(null);
    fetchCatalog()
      .then((list) => alive && setTools(list))
      .catch((e) => alive && setError(e instanceof Error ? e.message : String(e)));
    return () => {
      alive = false;
    };
  }, [reloadKey]);

  const lists: ToolLists = useMemo(
    () => ({ allowed: allowedTools, denied: deniedTools, approval: approvalRequiredTools, actionRules, companyState: isAdmin && agentId ? third?.builtin_company_state ?? { google_workspace: false, github: false } : undefined }),
    [allowedTools, deniedTools, approvalRequiredTools, actionRules, third, isAdmin, agentId],
  );

  const shown = useMemo(() => (tools ? visibleTools(tools, lists) : []), [tools, lists]);

  // Draft resolved against the CURRENT baseline: an entry that no longer
  // differs (e.g. 進階設定 made the same edit) simply drops out.
  const pending = useMemo(() => {
    const out = new Map<string, Desired>();
    for (const tool of shown) {
      const d = draft.get(tool.qualified);
      if (!d) continue;
      const base = rowState(tool, lists);
      const full = { allowed: d.allowed ?? base.allowed, approval: d.approval ?? base.approval };
      if (full.allowed !== base.allowed || full.approval !== base.approval) out.set(tool.qualified, full);
    }
    return out;
  }, [draft, shown, lists]);

  const summary = useMemo(() => summarize(shown, lists, pending), [shown, lists, pending]);
  const changedKeys = useMemo(() => new Set(summary.items.map((i) => i.tool.qualified)), [summary]);

  const rows = useMemo(() => {
    const q = query.trim().toLowerCase();
    const filtered = q
      ? shown.filter(
          (e) =>
            e.name.toLowerCase().includes(q) ||
            e.qualified.toLowerCase().includes(q) ||
            e.description.toLowerCase().includes(q),
        )
      : shown;
    const byCat = new Map<string, BuiltinToolEntry[]>();
    for (const e of filtered) {
      const arr = byCat.get(e.category) ?? [];
      arr.push(e);
      byCat.set(e.category, arr);
    }
    return Array.from(byCat.entries());
  }, [shown, query]);

  const effective = useCallback(
    (tool: BuiltinToolEntry) => {
      const base = rowState(tool, lists);
      const d = pending.get(tool.qualified);
      return { ...base, allowed: d?.allowed ?? base.allowed, approval: d?.approval ?? base.approval };
    },
    [lists, pending],
  );

  const patch = useCallback((qualified: string, change: Partial<Desired>) => {
    setDraft((prev) => {
      const next = new Map(prev);
      next.set(qualified, { ...(prev.get(qualified) ?? {}), ...change });
      return next;
    });
  }, []);

  const modeLabels = useMemo<Record<PermissionMode, string>>(
    () => ({
      allow: t('agents.perm.matrix.mode.allow'),
      ask: t('agents.perm.matrix.mode.ask'),
      block: t('agents.perm.matrix.mode.block'),
    }),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [intl],
  );

  const patchBuiltinMode = useCallback(
    (qualified: string, mode: PermissionMode) => {
      if (mode === 'block') {
        // Overwrite the draft entry without shallow-merging any prior draft
        // `approval` flag so blocking never pollutes or drops approval rules.
        setDraft((prev) => {
          const next = new Map(prev);
          next.set(qualified, { allowed: false });
          return next;
        });
      } else if (mode === 'ask') {
        patch(qualified, { allowed: true, approval: true });
      } else {
        patch(qualified, { allowed: true, approval: false });
      }
    },
    [patch],
  );

  const catLabel = (cat: string) => intl.formatMessage({ id: `agents.cap.toolCat.${cat}`, defaultMessage: cat });

  const patchThirdMode = (row: ThirdPartyPermissionRow, mode: PermissionMode) => {
    const base = thirdRowState(asModel(row), actionRules ?? []);
    setRuleEdits((prev) => {
      const rest = prev.filter(
        (edit) => 'server' in edit || edit.row.server !== row.server || edit.row.tool !== row.tool,
      );
      return mode === base.decision ? rest : [...rest, { row, mode }];
    });
  };
  const thirdSummary = thirdChanges.reduce((counts, row) => {
    const before = row.placeholder ? { allowed: true, approval: false } : thirdRowState(asModel(row), actionRules ?? []);
    const after = row.placeholder ? { allowed: false, approval: false } : thirdRowState(asModel(row), nextRules);
    if (before.allowed !== after.allowed) after.allowed ? counts.added++ : counts.removed++;
    if (before.approval !== after.approval) counts.approval++;
    return counts;
  }, { added: 0, removed: 0, approval: 0 });

  const readOnly = !isAdmin;
  const unsaved = summary.items.length + thirdChanges.length;

  const confirm = () => {
    if (!isAdmin) return;
    const next = computeNextLists(shown, lists, pending);
    const delta: Partial<NextLists> & { action_rules?: ActionRule[] } = changedLists(lists, next);
    if (rulesChanged && thirdChanges.length > 0) delta.action_rules = nextRules as ActionRule[];
    setConfirmOpen(false);
    setDraft(new Map());
    setRuleEdits([]);
    if (Object.keys(delta).length > 0) onApply(delta);
  };

  const stateText = (allowed: boolean, approval: boolean) =>
    !allowed ? t('agents.perm.state.denied') : approval ? t('agents.perm.state.approval') : t('agents.perm.state.allowed');

  if (error) {
    return (
      <div role="alert" className="space-y-2 rounded-lg border border-border px-4 py-6 text-center">
        <p className="text-sm font-medium text-foreground">{t('agents.perm.matrix.error.title')}</p>
        <p className="text-xs text-muted-foreground">{t('agents.perm.matrix.error.desc')}</p>
        <Button variant="outline" size="sm" onClick={() => setReloadKey((k) => k + 1)}>
          {t('agents.perm.matrix.retry')}
        </Button>
      </div>
    );
  }
  if (!tools) {
    return <p className="px-2 py-6 text-center text-xs text-muted-foreground">{t('agents.perm.matrix.loading')}</p>;
  }

  return (
    <div className="space-y-3">
      {readOnly && (
        <p className="flex items-start gap-2 rounded-md bg-secondary px-3 py-2 text-xs text-muted-foreground">
          <Lock className="mt-0.5 size-3.5 shrink-0" />
          {t('agents.perm.matrix.readonly')}
        </p>
      )}
      <div className="relative">
        <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted-foreground" />
        <input
          type="text"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          placeholder={t('agents.perm.matrix.search')}
          aria-label={t('agents.perm.matrix.search.aria')}
          className={cn(inputClass, 'pl-8')}
        />
      </div>

      <div className="overflow-hidden rounded-lg border border-border">
        <div className="grid grid-cols-[1fr_auto] items-center gap-3 border-b border-border bg-muted/40 px-3 py-2 text-xs font-medium text-muted-foreground">
          <span>{t('agents.perm.matrix.col.tool')}</span>
          <span className="text-right">{t('agents.perm.matrix.col.policy')}</span>
        </div>
        {rows.length === 0 && (
          <p className="px-3 py-6 text-center text-xs text-muted-foreground">{t('agents.perm.matrix.empty')}</p>
        )}
        {rows.map(([cat, entries], idx) => {
          const open = query.trim()
            ? true
            : openedGroups.has(cat) || (idx < INITIAL_OPEN_GROUPS && !closedGroups.has(cat));
          const states = entries.map((e) => effective(e));
          const allowedCount = states.filter((s) => s.allowed).length;
          const togglable = entries.filter((_, i) => !(states[i].allowLocked && !states[i].allowed));
          const allOn = togglable.length > 0 && togglable.every((e) => effective(e).allowed);
          const someOn = togglable.some((e) => effective(e).allowed);
          const flip = () => {
            for (const e of togglable) patch(e.qualified, { allowed: !allOn });
          };
          return (
            <div key={cat} className="border-b border-border last:border-b-0">
              <div className="grid grid-cols-[1fr_auto] items-center gap-3 bg-muted/20 px-3 py-1.5">
                <button
                  type="button"
                  aria-expanded={open}
                  onClick={() => {
                    if (query.trim()) return;
                    const setter = open ? setClosedGroups : setOpenedGroups;
                    const other = open ? setOpenedGroups : setClosedGroups;
                    setter((p) => new Set(p).add(cat));
                    other((p) => {
                      const n = new Set(p);
                      n.delete(cat);
                      return n;
                    });
                  }}
                  className="flex items-center gap-1.5 text-left text-xs font-semibold text-foreground"
                >
                  <ChevronRight className={cn('size-3.5 transition-transform', open && 'rotate-90')} />
                  {catLabel(cat)}
                  {((cat === 'google' && lists.companyState?.google_workspace === false)
                    || (cat === 'github' && lists.companyState?.github === false)) && (
                    <span className="text-muted-foreground">{t(third ? 'agents.perm.third.company_disabled' : 'agents.perm.third.company_unreadable')}</span>
                  )}
                  <span className="font-normal tabular-nums text-muted-foreground">
                    {t('agents.perm.matrix.group.count', { n: allowedCount, m: entries.length })}
                  </span>
                </button>
                <span className="flex justify-end">
                  {!readOnly && (
                    <Checkbox
                      checked={allOn}
                      disabled={togglable.length === 0}
                      indeterminate={someOn && !allOn}
                      onCheckedChange={flip}
                      aria-label={t('agents.perm.matrix.group.selectAll', { group: catLabel(cat) })}
                    />
                  )}
                </span>
              </div>
              {open &&
                entries.map((tool, i) => {
                  const s = states[i];
                  const changed = changedKeys.has(tool.qualified);
                  const mode: PermissionMode = !s.allowed ? 'block' : s.approval ? 'ask' : 'allow';
                  const useLocked = s.allowLocked && !s.allowed;
                  const approvalLocked = s.approvalLocked && s.approval;
                  const showBashBoundary = tool.name === 'Bash' && s.allowed && !sandboxEnabled;
                  return (
                    <div
                      key={tool.qualified}
                      data-changed={changed || undefined}
                      className={cn(
                        'border-t border-border/60 px-3 py-2',
                        changed && 'bg-primary/5',
                      )}
                    >
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <div className="min-w-0 flex-1 pr-2">
                          <div className="flex items-center gap-1.5">
                            <span className="truncate font-mono text-xs font-medium text-foreground">{tool.name}</span>
                            {changed && (
                              <Badge variant="secondary" className="shrink-0 px-1.5 py-0 text-xs">
                                {t('agents.perm.matrix.changed')}
                              </Badge>
                            )}
                          </div>
                          <p className="truncate text-xs text-muted-foreground">{tool.description}</p>
                        </div>
                        <ThreeStateToggle
                          value={mode}
                          ariaLabel={t('agents.perm.matrix.aria.policy', { tool: tool.name })}
                          labels={modeLabels}
                          readOnly={readOnly}
                          disabled={{
                            allow: useLocked || approvalLocked,
                            ask: useLocked,
                            block: useLocked,
                          }}
                          titles={{
                            allow: useLocked
                              ? t('agents.perm.matrix.allowLocked')
                              : approvalLocked
                                ? t('agents.perm.matrix.approvalLocked')
                                : undefined,
                            ask: useLocked ? t('agents.perm.matrix.allowLocked') : undefined,
                            block: useLocked ? t('agents.perm.matrix.allowLocked') : undefined,
                          }}
                          onChange={(nextMode) => patchBuiltinMode(tool.qualified, nextMode)}
                        />
                      </div>
                      {showBashBoundary && (
                        <div
                          role="note"
                          data-testid="bash-boundary-warning"
                          className="mt-2 flex items-start gap-2 rounded-md border border-status-ask-border bg-status-ask-bg px-2.5 py-2 text-xs text-status-ask-ink"
                        >
                          <AlertTriangle className="mt-0.5 size-3.5 shrink-0" aria-hidden="true" />
                          <p className="min-w-0 leading-relaxed">
                            <span className="font-semibold">{t('agents.perm.matrix.bashBoundary.title')}: </span>
                            {t('agents.perm.matrix.bashBoundary.body')}
                          </p>
                        </div>
                      )}
                    </div>
                  );
                })}
            </div>
          );
        })}
      </div>

      {!isAdmin && <p className="text-xs text-muted-foreground">{t('agents.perm.third.adminOnly')}</p>}
      {isAdmin && agentId && !third && !thirdError && <p role="status" className="text-xs text-muted-foreground">{t('agents.perm.matrix.loading')}</p>}
      {isAdmin && thirdError && <div role="alert" className="space-y-2 text-xs text-muted-foreground">
        <p>{t('agents.perm.third.error')}</p>
        <Button type="button" variant="outline" size="sm" onClick={() => setReloadKey((k) => k + 1)}>{t('agents.perm.matrix.retry')}</Button>
      </div>}
      {isAdmin && third && third.rows.length === 0 && <p role="status" className="text-xs text-muted-foreground">{t('agents.perm.matrix.empty')}</p>}
      {isAdmin && third && Array.from(new Set(third.rows.map((r) => r.server))).map((server) => {
        const entries = third.rows.filter((r) => r.server === server);
        const filtered = entries.filter((r) => `${server} ${r.tool ?? ''} ${r.description}`.toLowerCase().includes(query.trim().toLowerCase()));
        if (!filtered.length) return null;
        const companyReason = asModel(entries[0]).companyBlock;
        return <section key={server} aria-label={t('agents.perm.third.group', { server })} className="overflow-hidden rounded-lg border border-border">
          <div className="flex flex-wrap items-center justify-between gap-2 bg-muted/20 px-3 py-2 text-xs">
            <h3 className="font-semibold">{t('agents.perm.third.group', { server })}</h3>
            {companyReason && <span className="flex items-center gap-1 text-muted-foreground"><Lock className="size-3.5" />{t(`agents.perm.third.${companyReason}`)} <a className="underline" href="/manage/tools">{t('agents.perm.third.companyTools')}</a></span>}
          </div>
          {filtered.map((row) => {
            if (row.placeholder) return <div key="placeholder" className="space-y-2 px-3 py-3 text-xs">
              <p>{t('agents.perm.third.placeholder')}</p>
              <div className="flex flex-wrap gap-2">
                <Button type="button" size="sm" variant="outline" disabled={!!companyReason || !!refreshing} onClick={() => void refresh(server)}>{t(refreshing === server ? 'agents.perm.third.refreshing' : 'agents.perm.third.fetch')}</Button>
                <Button type="button" size="sm" variant="outline" disabled={!!companyReason || nextRules.some((r) => (r as ActionRule).tool === `mcp__${server}__*` && (r as ActionRule).verdict === 'block')} onClick={() => setRuleEdits((prev) => [...prev, { server }])}>{t('agents.perm.third.blockServer')}</Button>
              </div>
            </div>;
            const model = asModel(row);
            const baseRules = actionRules ?? [];
            const base = thirdRowState(model, baseRules);
            const state = thirdRowState(model, nextRules);
            const flags = { editableUse: row.editable_use, editableAsk: row.editable_ask };
            const canPick = (target: PermissionMode): boolean => {
              if (readOnly || companyReason) return false;
              if (target === base.decision) return true;
              const probe = applyThirdPartyMode(model, baseRules, flags, target);
              return !probe.locked && thirdRowState(model, probe.rules).decision === target;
            };
            const allowDisabled = !canPick('allow');
            const askDisabled = !canPick('ask');
            const blockDisabled = !canPick('block');
            const anyLocked = allowDisabled || askDisabled || blockDisabled;
            const changed = base.decision !== state.decision;
            const reason = companyReason ?? (state.reason !== 'none' && state.reason !== 'default_ask' ? state.reason : row.reason);
            const isDefaultAsk = !companyReason && (row.default_policy ?? 'ask_all') === 'ask_all';
            const lockText = t(`agents.perm.third.${reason === 'none' || reason === 'default_ask' || reason === 'rule_tool_exact' ? 'locked' : reason}`);
            return <div key={row.tool} data-changed={changed || undefined} className={cn('flex flex-wrap items-center justify-between gap-2 border-t border-border/60 px-3 py-2', changed && 'bg-primary/5')}>
              <div className="min-w-0 flex-1 pr-2">
                <div className="flex flex-wrap items-center gap-1.5">
                  <span className="break-all font-mono text-xs font-medium text-foreground">{row.tool}</span>
                  {isDefaultAsk && (
                    <span
                      data-testid="third-party-default-ask-badge"
                      className="rounded border border-status-ask-border bg-status-ask-bg px-1.5 py-0.5 text-xs font-medium text-status-ask-ink"
                    >
                      {t('agents.perm.third.defaultAskBadge')}
                    </span>
                  )}
                  {changed && <Badge variant="secondary">{t('agents.perm.matrix.changed')}</Badge>}
                </div>
                <p className="text-xs text-muted-foreground">{row.description}</p>
                {isDefaultAsk && row.upstream_read_only_claim && (
                  <p className="text-xs text-status-ask-ink">{t('agents.perm.third.readOnlyStillAsks')}</p>
                )}
                {anyLocked && <p className="flex items-center gap-1 text-xs text-muted-foreground"><Lock className="size-3 shrink-0" />{lockText}</p>}
              </div>
              <ThreeStateToggle
                value={state.decision}
                ariaLabel={t('agents.perm.matrix.aria.policy', { tool: `${server}.${row.tool}` })}
                labels={modeLabels}
                readOnly={readOnly || Boolean(companyReason)}
                disabled={{ allow: allowDisabled, ask: askDisabled, block: blockDisabled }}
                titles={{
                  allow: allowDisabled ? lockText : undefined,
                  ask: askDisabled ? lockText : undefined,
                  block: blockDisabled ? lockText : undefined,
                }}
                onChange={(nextMode) => patchThirdMode(row, nextMode)}
              />
            </div>;
          })}
        </section>;
      })}

      {!readOnly && unsaved > 0 && (
        <div className="sticky bottom-3 z-10 flex items-center justify-between gap-3 rounded-lg border border-border bg-surface-raised px-3 py-2 shadow-md">
          <span className="text-xs text-foreground">{t('agents.perm.matrix.unsaved', { n: unsaved })}</span>
          <span className="flex gap-2">
            <Button variant="ghost" size="sm" onClick={() => { setDraft(new Map()); setRuleEdits([]); }}>
              {t('agents.perm.matrix.discard')}
            </Button>
            <Button size="sm" onClick={() => setConfirmOpen(true)}>
              {t('agents.perm.matrix.save')}
            </Button>
          </span>
        </div>
      )}

      <Dialog open={confirmOpen} onOpenChange={setConfirmOpen}>
        <DialogContent className="sm:max-w-lg">
          <DialogHeader>
            <DialogTitle>{t('agents.perm.confirm.title')}</DialogTitle>
            <DialogDescription>{t('agents.perm.confirm.desc', { agent: agentName })}</DialogDescription>
          </DialogHeader>
          <div className="flex flex-wrap gap-2 text-xs">
            <Badge variant="secondary">{t('agents.perm.confirm.added', { n: summary.addedAllowed + thirdSummary.added })}</Badge>
            <Badge variant="secondary">{t('agents.perm.confirm.removed', { n: summary.removedAllowed + thirdSummary.removed })}</Badge>
            <Badge variant="secondary">{t('agents.perm.confirm.approval', { n: summary.approvalChanged + thirdSummary.approval })}</Badge>
          </div>
          <ul className="max-h-64 space-y-1.5 overflow-y-auto text-xs">
            {summary.items.map(({ tool, allowed, approval }) => {
              const s = effective(tool);
              const base = rowState(tool, lists);
              return (
                <li key={tool.qualified} className="rounded-md bg-muted/40 px-2.5 py-1.5">
                  <span className="font-mono font-medium text-foreground">{tool.name}</span>{' '}
                  <span className="text-muted-foreground">
                    {stateText(base.allowed, base.approval)} → {stateText(s.allowed, s.approval)}
                  </span>
                  <span className="sr-only">
                    {allowed ? (allowed.to ? t('agents.perm.confirm.tag.added') : t('agents.perm.confirm.tag.removed')) : ''}
                    {approval ? t('agents.perm.confirm.tag.approval') : ''}
                  </span>
                </li>
              );
            })}
            {thirdChanges.map((row) => <li key={`${row.server}.${row.tool}`} className="rounded-md bg-muted/40 px-2.5 py-1.5">
              <span className="font-mono">{row.server}.{row.tool ?? '*'}</span>{' '}
              {row.placeholder ? t('agents.perm.state.denied') : <span>{stateText(thirdRowState(asModel(row), actionRules ?? []).allowed, thirdRowState(asModel(row), actionRules ?? []).approval)} → {stateText(thirdRowState(asModel(row), nextRules).allowed, thirdRowState(asModel(row), nextRules).approval)}</span>}
            </li>)}
          </ul>
          <p className="text-xs text-muted-foreground">{t('agents.perm.confirm.note')}</p>
          <DialogFooter>
            <Button variant="ghost" onClick={() => setConfirmOpen(false)}>
              {t('agents.perm.confirm.back')}
            </Button>
            <Button onClick={confirm}>{t('agents.perm.confirm.ok')}</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}
